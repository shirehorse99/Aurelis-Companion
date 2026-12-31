//! One connection to the provider for everything that is done here with the same stream.
//!
//! Two recordings of one channel run side by side for the extra minutes each has at its ends, and a
//! television may be watching the channel as well. A connection each would be more than many accounts
//! allow, and the one that is refused is a recording lost (Sky Documentaries, 30 Dec 2026: "why isnt the
//! same stream being used if on the same channel - no need for second connection"). So recordings and
//! the relay the televisions watch through both come here for a stream: the first one opens it, the next
//! joins it, and it stays open until the last has left. What is being recorded is also said here
//! ([`LiveFeeds::recording`]), so that a television playing it straight from the provider can be asked to
//! come through as well (`tuner.rs`).
//!
//! What has come lately is kept for a television that joins to watch ([`LiveFeeds::join_with_lately`]). A
//! picture can only start at a whole one, and some providers send ten seconds at once every ten seconds:
//! joining with nothing in hand was ten seconds of still picture, and two more stops after it (31 Dec 2026).

use axum::body::Bytes;
use futures_util::StreamExt;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, watch, Notify};

/// How long a connect may take, and how long a live stream may go silent, before it counts as dropped.
/// A television waits for its picture on the same connect, and goes elsewhere when it fails.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(8);
const IDLE_TIMEOUT: Duration = Duration::from_secs(20);
/// What one of them may be behind the stream, in pieces as they came.
const BEHIND: usize = 256;
/// One that takes nothing for this long (its disk has stopped) is let go of, so that it cannot hold up
/// the others. It sees a drop, and reconnects like after any other.
const STUCK: Duration = Duration::from_secs(10);
/// How long leaving waits for the provider's connection to be closed.
const CLOSES_WITHIN: Duration = Duration::from_secs(2);
/// How much of a stream is kept for one that joins it, by when it came and by its size. The time is two of
/// the longest waits between pieces that have been seen, so that one whole wait is always covered.
const LATELY: Duration = Duration::from_secs(20);
const LATELY_BYTES: usize = 32 * 1024 * 1024;
/// The length of a packet of an MPEG transport stream, and the byte each one starts with.
const PACKET: usize = 188;
const SYNC: u8 = 0x47;
/// What a provider is told is asking when the television that made the booking did not say: some answer
/// only players they know, and the relay has always given this one.
const USER_AGENT: &str = "VLC/3.0.18 LibVLC/3.0.18";

type Piece = Result<Bytes, String>;

/// The stream an address is of. An Xtream provider gives one stream under `/live/user/pass/7.ts` and
/// `/user/pass/7`, and two televisions may have read the two from different lists.
pub fn stream_of(url: &str) -> String {
    let url = url.trim();
    let Some((scheme, rest)) = url.split_once("://") else { return url.to_string() };
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    let parts: Vec<&str> = path.strip_prefix("live/").unwrap_or(path).split('/').collect();
    let number = parts.last().map(|n| n.strip_suffix(".ts").unwrap_or(n)).unwrap_or_default();
    if parts.len() == 3 && !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()) {
        return format!("{}://{}/{}/{}/{number}", scheme.to_ascii_lowercase(), host.to_ascii_lowercase(), parts[0], parts[1]);
    }
    url.to_string()
}

/// Whose connections an address uses: the provider's host, and the login where the address shows one.
fn account_of(url: &str) -> (String, Option<String>) {
    let stream = stream_of(url);
    let host = crate::stream_relay::host_of(&stream);
    let path = stream.split_once("://").map_or("", |(_, rest)| rest.split_once('/').map_or("", |(_, path)| path));
    let user = match path.split('/').collect::<Vec<_>>()[..] {
        [user, _, number] if number.bytes().all(|b| b.is_ascii_digit()) => Some(user.to_string()),
        // From its archive: /timeshift/user/pass/120/2026-12-30:21-00/7.ts
        ["timeshift", user, _, _, _, _] => Some(user.to_string()),
        _ => None,
    };
    (host, user)
}

/// Whether two addresses use one account's connections. Two of one provider whose logins cannot be told
/// count as one: a connection thought to be free that is not costs somebody their picture.
pub fn same_account(a: &str, b: &str) -> bool {
    let ((host, user), (other_host, other_user)) = (account_of(a), account_of(b));
    !host.is_empty() && host == other_host && (user == other_user || user.is_none() || other_user.is_none())
}

/// Whether two addresses are certain to use one account's connections: the login is in one of them, or it is a
/// box at home, which has none. A website that only hosts streams, for anybody, is nobody's account.
pub fn certainly_same_account(a: &str, b: &str) -> bool {
    let shows_whose = |url: &str| account_of(url).1.is_some() || crate::stream_relay::at_home(&account_of(url).0);
    same_account(a, b) && (shows_whose(a) || shows_whose(b))
}

#[derive(Default)]
pub struct LiveFeeds {
    inner: Mutex<Inner>,
    /// Built once: it takes a second or more on a busy computer, and a programme does not wait.
    client: std::sync::OnceLock<reqwest::Client>,
}

#[derive(Default)]
struct Inner {
    /// What is open, by its stream.
    open: HashMap<String, Feed>,
    /// Held while a stream is being connected to, so that two do not both do it.
    connecting: HashMap<String, Arc<tokio::sync::Mutex<()>>>,
    /// What is being recorded, connected or not.
    recording: BTreeMap<u64, Recorded>,
    next: u64,
}

struct Feed {
    listeners: Vec<Listener>,
    content_type: Arc<str>,
    /// Told when one leaves, so that the last one's leaving closes the connection there and then: a
    /// television goes to the provider itself next, and a slow channel sends a piece every ten seconds.
    left: Arc<Notify>,
    /// True once the provider's connection is closed.
    closed: watch::Receiver<bool>,
    lately: Lately,
}

/// The newest part of a stream, in the pieces it came in.
#[derive(Default)]
struct Lately {
    pieces: VecDeque<Came>,
    bytes: usize,
}

struct Came {
    came: Instant,
    /// Where the first whole packet in it begins.
    whole_from: usize,
    bytes: Bytes,
}

impl Lately {
    fn add(&mut self, came: Instant, whole_from: usize, bytes: Bytes) {
        self.bytes += bytes.len();
        self.pieces.push_back(Came { came, whole_from, bytes });
        while self.pieces.len() > 1 && (self.bytes > LATELY_BYTES || self.pieces.front().is_some_and(|p| came.duration_since(p.came) > LATELY)) {
            self.bytes -= self.pieces.pop_front().map_or(0, |p| p.bytes.len());
        }
    }

    /// All of it, from a whole packet on, each piece with when it came.
    fn all(&self) -> Vec<(Instant, Bytes)> {
        let mut out: Vec<(Instant, Bytes)> = Vec::new();
        for p in &self.pieces {
            if !out.is_empty() {
                out.push((p.came, p.bytes.clone()));
            } else if p.whole_from < p.bytes.len() {
                out.push((p.came, p.bytes.slice(p.whole_from..)));
            }
        }
        out
    }
}

struct Listener {
    number: u64,
    tx: mpsc::Sender<Piece>,
    /// Whether it has been sent anything: the first piece it is given has to begin with a whole packet.
    begun: bool,
}

/// Something being recorded, and the address it is being recorded from.
#[derive(Debug, Clone, PartialEq)]
pub struct Recorded {
    pub title: String,
    pub url: String,
}

/// Says that a stream is being recorded, for as long as it is held.
pub struct Recording {
    feeds: Arc<LiveFeeds>,
    number: u64,
}

impl Drop for Recording {
    fn drop(&mut self) {
        self.feeds.lock().recording.remove(&self.number);
    }
}

/// One share of a stream. Dropping it leaves the stream.
pub struct Share {
    feeds: Arc<LiveFeeds>,
    stream: String,
    number: u64,
    rx: mpsc::Receiver<Piece>,
    closed: watch::Receiver<bool>,
    /// What the provider says it is sending.
    pub content_type: Arc<str>,
}

impl Share {
    /// The next piece, an error when the stream has dropped, or nothing once it is over.
    pub async fn next(&mut self) -> Option<Piece> {
        self.rx.recv().await
    }

    /// Leaves, and returns once the provider's connection is closed, or at once when others still have it.
    pub async fn leave(self) {
        let mut closed = self.closed.clone();
        if self.feeds.leave(&self.stream, self.number) {
            let _ = tokio::time::timeout(CLOSES_WITHIN, closed.wait_for(|closed| *closed)).await;
        }
    }
}

impl Drop for Share {
    fn drop(&mut self) {
        self.feeds.leave(&self.stream, self.number);
    }
}

impl LiveFeeds {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Joins the stream if it is open here already, and opens it if not. The error is why not, in words
    /// that can be shown.
    pub async fn open(self: &Arc<Self>, url: &str, headers: &BTreeMap<String, String>) -> Result<Share, String> {
        let stream = stream_of(url);
        let gate = self.lock().connecting.entry(stream.clone()).or_default().clone();
        let turn = gate.lock().await;
        let answer = match self.join(&stream) {
            Some(share) => Ok(share),
            None => self.connect(url, stream, headers).await,
        };
        drop(turn);
        drop(gate);
        // Nobody else is waiting for it: the map holds the only one left.
        self.lock().connecting.retain(|_, g| Arc::strong_count(g) > 1);
        answer
    }

    fn join(self: &Arc<Self>, stream: &str) -> Option<Share> {
        self.join_from(stream, false).map(|(_, share)| share)
    }

    /// Joins the stream `url` is of if it is open here already, for a picture: with what has come lately, and
    /// when each piece came, before the first piece that is still to come.
    pub fn join_with_lately(self: &Arc<Self>, url: &str) -> Option<(Vec<(Instant, Bytes)>, Share)> {
        self.join_from(&stream_of(url), true)
    }

    fn join_from(self: &Arc<Self>, stream: &str, lately: bool) -> Option<(Vec<(Instant, Bytes)>, Share)> {
        let mut inner = self.lock();
        inner.next += 1;
        let number = inner.next;
        let feed = inner.open.get_mut(stream)?;
        let (tx, rx) = mpsc::channel(BEHIND);
        let before = if lately { feed.lately.all() } else { Vec::new() };
        // With what came before in hand, the next piece carries straight on from it.
        feed.listeners.push(Listener { number, tx, begun: !before.is_empty() });
        Some((before, Share { feeds: self.clone(), stream: stream.to_string(), number, rx, closed: feed.closed.clone(), content_type: feed.content_type.clone() }))
    }

    /// Whether that was the last one, whose leaving closes the connection.
    fn leave(&self, stream: &str, number: u64) -> bool {
        let mut inner = self.lock();
        let Some(feed) = inner.open.get_mut(stream) else { return false };
        let before = feed.listeners.len();
        feed.listeners.retain(|l| l.number != number);
        if feed.listeners.len() == before {
            return false;
        }
        feed.left.notify_one();
        feed.listeners.is_empty()
    }

    pub fn client(&self) -> Result<reqwest::Client, String> {
        if let Some(built) = self.client.get() {
            return Ok(built.clone());
        }
        // A live stream never ends, so there is no total timeout; a silent one counts as dropped.
        let built = reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .read_timeout(IDLE_TIMEOUT)
            .build()
            .map_err(|e| format!("HTTP client error: {e}"))?;
        Ok(self.client.get_or_init(|| built).clone())
    }

    /// Whether this stream is open here, for whatever reason: joining it asks the provider nothing.
    pub fn has_open(&self, url: &str) -> bool {
        self.lock().open.contains_key(&stream_of(url))
    }

    /// Says that `url` is being recorded from now until what is returned is dropped.
    pub fn recording(self: &Arc<Self>, url: &str, title: &str) -> Recording {
        let mut inner = self.lock();
        inner.next += 1;
        let number = inner.next;
        inner.recording.insert(number, Recorded { title: title.to_string(), url: url.to_string() });
        Recording { feeds: self.clone(), number }
    }

    pub fn is_recorded(&self, url: &str) -> bool {
        let stream = stream_of(url);
        self.lock().recording.values().any(|r| stream_of(&r.url) == stream)
    }

    /// What is being recorded over the same account as `url`: one for each connection, since recordings
    /// of the same stream share theirs.
    pub fn recorded_on_account_of(&self, url: &str) -> Vec<Recorded> {
        let mut lines: Vec<Recorded> = Vec::new();
        for r in self.lock().recording.values().filter(|r| same_account(&r.url, url)) {
            if !lines.iter().any(|l| stream_of(&l.url) == stream_of(&r.url)) {
                lines.push(r.clone());
            }
        }
        lines
    }

    async fn connect(self: &Arc<Self>, url: &str, stream: String, headers: &BTreeMap<String, String>) -> Result<Share, String> {
        let mut request = self.client()?.get(url).header("Accept", "*/*");
        if !headers.keys().any(|name| name.eq_ignore_ascii_case("user-agent")) {
            request = request.header("User-Agent", USER_AGENT);
        }
        for (name, value) in headers {
            request = request.header(name, value);
        }
        let response = request.send().await
            .map_err(|e| format!("the provider could not be reached: {}", crate::guide_store::describe_err(e)))?;
        if !response.status().is_success() {
            return Err(crate::dvr::stream_refusal(response.status()));
        }
        let content_type = response.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or_default().into();
        let (left, (closing, closed)) = (Arc::new(Notify::new()), watch::channel(false));
        self.lock().open.insert(stream.clone(), Feed { listeners: Vec::new(), content_type, left: left.clone(), closed, lately: Lately::default() });
        let share = self.join(&stream).ok_or("the stream closed as it opened")?;
        tokio::spawn(self.clone().pass_on(stream, response, left, closing));
        Ok(share)
    }

    /// Sends what the provider sends to everyone who has joined, until it stops or the last one leaves.
    async fn pass_on(self: Arc<Self>, name: String, response: reqwest::Response, left: Arc<Notify>, closing: watch::Sender<bool>) {
        let mut stream = response.bytes_stream();
        let mut sent = 0usize;
        let mut in_packets = false;
        let why = loop {
            let piece = tokio::select! {
                piece = stream.next() => piece,
                _ = left.notified() => {
                    if self.close_if_empty(&name) {
                        break None;
                    }
                    continue;
                }
            };
            let piece = match piece {
                Some(Ok(piece)) if piece.is_empty() => continue,
                Some(Ok(piece)) => piece,
                Some(Err(e)) => break Some(format!("the provider's stream dropped: {}", crate::guide_store::describe_err(e))),
                None => break Some("the provider ended the stream".to_string()),
            };
            if sent == 0 {
                in_packets = piece[0] == SYNC;
            }
            // One that joins now starts at the next whole packet, or its file would begin mid-picture.
            let skip = if in_packets { (PACKET - sent % PACKET) % PACKET } else { 0 };
            sent += piece.len();
            let going_to: Vec<(u64, mpsc::Sender<Piece>, Bytes)> = {
                let mut inner = self.lock();
                let Some(feed) = inner.open.get_mut(&name) else { break None };
                feed.lately.add(Instant::now(), skip, piece.clone());
                feed.listeners.iter_mut().filter_map(|l| {
                    let theirs = if l.begun { piece.clone() } else if skip < piece.len() { piece.slice(skip..) } else { return None };
                    l.begun = true;
                    Some((l.number, l.tx.clone(), theirs))
                }).collect()
            };
            for (number, tx, theirs) in going_to {
                if tx.send_timeout(Ok(theirs), STUCK).await.is_err() {
                    self.leave(&name, number);
                }
            }
        };
        // Closed before anybody is told, since the next thing they may do is go to the provider.
        drop(stream);
        let others = why.as_ref().and_then(|_| self.lock().open.remove(&name)).map(|f| f.listeners).unwrap_or_default();
        closing.send_replace(true);
        for l in others {
            let _ = l.tx.send_timeout(Err(why.clone().unwrap_or_default()), STUCK).await;
        }
    }

    fn close_if_empty(&self, name: &str) -> bool {
        let mut inner = self.lock();
        if inner.open.get(name).is_some_and(|f| !f.listeners.is_empty()) {
            return false;
        }
        inner.open.remove(name);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    fn none() -> BTreeMap<String, String> {
        BTreeMap::new()
    }

    /// A provider that allows one connection: a second is refused while the first is open.
    async fn provider(piece: &'static [u8]) -> (String, Arc<AtomicU32>, Arc<AtomicU32>) {
        struct Line(Arc<AtomicU32>);
        impl Drop for Line {
            fn drop(&mut self) { self.0.fetch_sub(1, Ordering::SeqCst); }
        }
        let (asked, open) = (Arc::new(AtomicU32::new(0)), Arc::new(AtomicU32::new(0)));
        let (a, o) = (asked.clone(), open.clone());
        let app = axum::Router::new().route("/live.ts", axum::routing::get(move || {
            let (a, o) = (a.clone(), o.clone());
            async move {
                a.fetch_add(1, Ordering::SeqCst);
                if o.fetch_add(1, Ordering::SeqCst) > 0 {
                    o.fetch_sub(1, Ordering::SeqCst);
                    return Err(axum::http::StatusCode::FORBIDDEN);
                }
                Ok(axum::body::Body::from_stream(futures_util::stream::unfold(Line(o), move |line| async move {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                    Some((Ok::<_, std::io::Error>(Bytes::from_static(piece)), line))
                })))
            }
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (format!("http://{address}/live.ts"), asked, open)
    }

    async fn until(what: &str, mut is: impl FnMut() -> bool) {
        for _ in 0..500 {
            if is() { return; }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("never: {what}");
    }

    #[tokio::test]
    async fn the_second_recording_joins_and_outlives_the_first_on_one_connection() {
        let (url, asked, open) = provider(b"abc").await;
        let feeds = Arc::new(LiveFeeds::default());
        let mut first = feeds.open(&url, &none()).await.unwrap();
        assert!(first.next().await.unwrap().is_ok());
        let mut second = feeds.open(&url, &none()).await.expect("the provider would have refused a second connection");
        assert!(second.next().await.unwrap().is_ok());
        drop(first);
        for _ in 0..50 {
            assert!(second.next().await.unwrap().is_ok(), "the first one leaving must not be noticed");
        }
        assert_eq!(asked.load(Ordering::SeqCst), 1);
        drop(second);
        until("the connection closes when the last one leaves", || open.load(Ordering::SeqCst) == 0).await;
        assert!(feeds.lock().open.is_empty() && feeds.lock().connecting.is_empty());
        assert!(feeds.open(&url, &none()).await.is_ok(), "and it can be opened again");
    }

    /// 31 Dec 2026, `.246`: a picture that joined a recording had nothing in hand, and stood still for ten seconds.
    #[tokio::test]
    async fn a_picture_that_joins_is_handed_what_came_lately_and_then_every_piece_once() {
        // Numbered packets, in pieces of a packet and a half.
        let app = axum::Router::new().route("/live.ts", axum::routing::get(|| async {
            axum::body::Body::from_stream(futures_util::stream::unfold(0u32, |n| async move {
                tokio::time::sleep(Duration::from_millis(1)).await;
                let packet = |n: u32| { let mut p = [0u8; PACKET]; p[0] = SYNC; p[1..5].copy_from_slice(&n.to_be_bytes()); p };
                let half = PACKET / 2;
                let both = if n % 3 == 0 { [&packet(n / 3 * 2)[..], &packet(n / 3 * 2 + 1)[..half]].concat() } else { packet(n / 3 * 2 + 1)[half..].to_vec() };
                Some((Ok::<_, std::io::Error>(Bytes::from(both)), if n % 3 == 0 { n + 1 } else { n + 2 }))
            }))
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/live.ts", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let feeds = Arc::new(LiveFeeds::default());
        assert!(feeds.join_with_lately(&url).is_none(), "it opens nothing");
        let mut recording = feeds.open(&url, &none()).await.unwrap();
        for joins in 0..20 {
            for _ in 0..20 + joins { recording.next().await.unwrap().unwrap(); }
            let (lately, mut share) = feeds.join_with_lately(&url).unwrap();
            assert!(lately.len() >= 10 && lately.is_sorted_by_key(|(came, _)| *came));
            let mut held: Vec<u8> = lately.iter().flat_map(|(_, b)| b.to_vec()).collect();
            for _ in 0..5 { held.extend_from_slice(&share.next().await.unwrap().unwrap()); }
            let numbers: Vec<u32> = held.chunks_exact(PACKET).map(|p| { assert_eq!(p[0], SYNC); u32::from_be_bytes(p[1..5].try_into().unwrap()) }).collect();
            assert!(numbers.windows(2).all(|w| w[1] == w[0] + 1), "one missing, or twice: {numbers:?}");
        }
    }

    #[test]
    fn what_is_kept_of_a_stream_is_the_newest_and_no_more_than_it_may_be() {
        let (mut lately, start) = (Lately::default(), Instant::now());
        for s in 0..60 {
            lately.add(start + Duration::from_secs(s), 0, Bytes::from(vec![s as u8; 1000]));
        }
        assert_eq!(lately.all().iter().map(|(_, b)| b[0]).collect::<Vec<_>>(), (39..60).collect::<Vec<u8>>());
        assert_eq!(lately.bytes, 21_000);
        lately.add(start + Duration::from_secs(60), 0, Bytes::from(vec![1; LATELY_BYTES - 5_500]));
        assert_eq!((lately.all().len(), lately.bytes), (6, LATELY_BYTES - 500), "by its size as well");
        // The first piece in it is cut to where a packet begins, or left out when none does.
        let mut lately = Lately::default();
        for (whole_from, piece) in [(9, "abc"), (2, "defg"), (0, "hi")] {
            lately.add(start, whole_from, Bytes::from(piece));
        }
        assert_eq!(lately.all().iter().map(|(_, b)| b.clone()).collect::<Vec<_>>(), ["fg", "hi"]);
    }

    #[tokio::test]
    async fn two_that_ask_at_the_same_moment_share_one_connection() {
        let (url, asked, _) = provider(b"abc").await;
        let feeds = Arc::new(LiveFeeds::default());
        let nothing = none();
        let (a, b) = tokio::join!(feeds.open(&url, &nothing), feeds.open(&url, &nothing));
        assert!(a.is_ok() && b.is_ok());
        assert_eq!(asked.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_file_that_starts_half_way_through_starts_with_a_whole_packet() {
        // Pieces of 100 bytes: only every 47th begins where a packet does.
        static STREAM: [u8; 188 * 100] = { let mut s = [0u8; 188 * 100]; let mut i = 0; while i < s.len() { s[i] = SYNC; i += 188; } s };
        let app = axum::Router::new().route("/live.ts", axum::routing::get(|| async {
            axum::body::Body::from_stream(futures_util::stream::unfold(0usize, |at| async move {
                tokio::time::sleep(Duration::from_millis(5)).await;
                Some((Ok::<_, std::io::Error>(Bytes::from_static(&STREAM[at..at + 100])), (at + 100) % STREAM.len()))
            }))
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/live.ts", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let feeds = Arc::new(LiveFeeds::default());
        let mut first = feeds.open(&url, &none()).await.unwrap();
        for joins in 0..5 {
            for _ in 0..=joins { first.next().await.unwrap().unwrap(); }
            let mut late = feeds.open(&url, &none()).await.unwrap();
            let mut held = Vec::new();
            while held.len() < 188 * 3 { held.extend_from_slice(&late.next().await.unwrap().unwrap()); }
            assert!([0, 188, 376].iter().all(|&i| held[i] == SYNC), "join {joins}");
        }
    }

    #[tokio::test]
    async fn a_drop_is_told_to_everyone_and_a_refusal_says_what_was_answered() {
        let app = axum::Router::new()
            .route("/short.ts", axum::routing::get(|| async {
                axum::body::Body::from_stream(futures_util::stream::unfold(0, |i| async move {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    (i < 5).then_some((Ok::<_, std::io::Error>(Bytes::from_static(b"x")), i + 1))
                }))
            }))
            .route("/no.ts", axum::routing::get(|| async { axum::http::StatusCode::FORBIDDEN }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let feeds = Arc::new(LiveFeeds::default());
        let mut both = [feeds.open(&format!("{base}/short.ts"), &none()).await.unwrap(), feeds.open(&format!("{base}/short.ts"), &none()).await.unwrap()];
        for share in &mut both {
            let last = loop { if let Err(why) = share.next().await.unwrap() { break why; } };
            assert_eq!(last, "the provider ended the stream");
        }
        let why = feeds.open(&format!("{base}/no.ts"), &none()).await.err().unwrap();
        assert!(why.contains("HTTP 403"), "{why}");
    }

    /// A television goes from here to the provider itself, which allows one connection: "left" has to
    /// mean closed, on a channel that sends nothing for a while too.
    #[tokio::test]
    async fn leaving_closes_the_connection_before_it_returns_though_nothing_is_coming() {
        let closed = Arc::new(AtomicU32::new(0));
        struct Line(Arc<AtomicU32>);
        impl Drop for Line {
            fn drop(&mut self) { self.0.fetch_add(1, Ordering::SeqCst); }
        }
        let c = closed.clone();
        let app = axum::Router::new().route("/live.ts", axum::routing::get(move || {
            let line = Line(c.clone());
            async move {
                axum::body::Body::from_stream(futures_util::stream::unfold((0, line), |(n, line)| async move {
                    if n > 0 { std::future::pending::<()>().await; }
                    Some((Ok::<_, std::io::Error>(Bytes::from_static(b"abc")), (n + 1, line)))
                }))
            }
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/live.ts", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let feeds = Arc::new(LiveFeeds::default());
        let mut one = feeds.open(&url, &none()).await.unwrap();
        let two = feeds.open(&url, &none()).await.unwrap();
        one.next().await.unwrap().unwrap();
        two.leave().await;
        assert!(feeds.has_open(&url), "the other one still has it");
        let started = std::time::Instant::now();
        one.leave().await;
        assert!(started.elapsed() < Duration::from_secs(1) && !feeds.has_open(&url));
        until("the provider sees it closed", || closed.load(Ordering::SeqCst) == 1).await;
    }

    #[tokio::test]
    async fn the_provider_is_told_what_the_booking_says_and_a_player_it_knows_otherwise() {
        let seen: Arc<Mutex<Vec<(String, String)>>> = Default::default();
        let s = seen.clone();
        let app = axum::Router::new().fallback(move |headers: axum::http::HeaderMap| {
            let of = |n: &str| headers.get(n).and_then(|v| v.to_str().ok()).unwrap_or_default().to_string();
            s.lock().unwrap().push((of("user-agent"), of("referer")));
            async { "x" }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let feeds = Arc::new(LiveFeeds::default());
        feeds.open(&format!("{base}/1"), &none()).await.unwrap();
        let theirs = BTreeMap::from([("user-agent".to_string(), "Box/1".to_string()), ("Referer".to_string(), "http://a.example/".to_string())]);
        feeds.open(&format!("{base}/2"), &theirs).await.unwrap();
        assert_eq!(*seen.lock().unwrap(), [(USER_AGENT.to_string(), String::new()), ("Box/1".to_string(), "http://a.example/".to_string())]);
    }

    #[test]
    fn one_stream_is_known_by_either_of_its_addresses_and_no_other() {
        let one = stream_of("http://tv.example:8080/live/me/secret/7.ts");
        assert_eq!(one, stream_of("HTTP://TV.example:8080/me/secret/7"));
        for other in ["http://tv.example:8080/live/me/secret/71.ts", "http://tv.example:8080/live/you/secret/7.ts", "http://tv.example:8080/live/me/secret/7.m3u8",
            "http://tv.example/live/me/secret/7.ts", "http://tv.example:8080/play?id=7", "http://tv.example:8080/movie/me/secret/7.ts"] {
            assert_ne!(one, stream_of(other), "{other}");
        }
        // The part after the question mark may be all that tells two channels apart.
        assert_ne!(stream_of("http://x.example/play?id=7"), stream_of("http://x.example/play?id=8"));
        let me = "http://tv.example:8080/live/me/secret/7.ts";
        for (other, same) in [("http://tv.example:8080/me/secret/9", true), ("http://tv.example:8080/timeshift/me/secret/60/2026-12-30:21-00/7.ts", true),
            ("http://tv.example:8080/live/you/secret/7.ts", false), ("http://tv.example:8080/play?id=7", true), ("http://x.example/live/me/secret/7.ts", false)] {
            assert_eq!(same_account(me, other), same, "{other}");
        }
    }

    #[test]
    fn recordings_of_one_stream_count_as_one_line_until_the_last_is_over() {
        let feeds = Arc::new(LiveFeeds::default());
        let (a, b) = ("http://tv.example/live/me/pw/7.ts", "http://tv.example/live/me/pw/8.ts");
        let one = feeds.recording(a, "One");
        let two = feeds.recording("http://tv.example/me/pw/7", "Two");
        let three = feeds.recording(b, "Three");
        let titles = || feeds.recorded_on_account_of(b).into_iter().map(|r| r.title).collect::<Vec<_>>();
        assert_eq!(titles(), ["One", "Three"]);
        drop(one);
        assert!(feeds.is_recorded(a));
        assert_eq!(titles(), ["Two", "Three"]);
        drop((two, three));
        assert!(!feeds.is_recorded(a) && titles().is_empty());
        assert!(feeds.recorded_on_account_of("http://other.example/live/me/pw/7.ts").is_empty());
    }
}
