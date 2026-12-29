//! One connection to the provider for every recording of the same stream.
//!
//! Programmes that follow each other on a channel are recorded with a few extra minutes at each end, so
//! two recordings of one channel run side by side for those minutes. A connection each would be one more
//! than many accounts allow, and a recording whose first connection is refused is over before it starts.
//! The first recording opens the stream, the next one joins it, and it stays open until the last has left.

use axum::body::Bytes;
use futures_util::StreamExt;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::sync::mpsc;

/// How long a connect may take, and how long a live stream may go silent, before it counts as dropped.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const IDLE_TIMEOUT: Duration = Duration::from_secs(20);
/// What one recording may be behind the stream, in pieces as they came.
const BEHIND: usize = 256;
/// A recording that takes nothing for this long (its disk has stopped) is let go of, so that it cannot
/// hold up another recording of the same channel. It sees a drop, and reconnects like after any other.
const STUCK: Duration = Duration::from_secs(10);
/// The length of a packet of an MPEG transport stream, and the byte each one starts with.
const PACKET: usize = 188;
const SYNC: u8 = 0x47;

type Piece = Result<Bytes, String>;

#[derive(Default)]
pub struct LiveFeeds {
    inner: Mutex<Inner>,
    /// Built once: it takes a second or more on a busy computer, and a programme does not wait.
    client: std::sync::OnceLock<reqwest::Client>,
}

#[derive(Default)]
struct Inner {
    /// Who is being sent each stream that is open, by its address.
    open: HashMap<String, Vec<Listener>>,
    /// Held while an address is being connected to, so that two recordings do not both do it.
    connecting: HashMap<String, Arc<tokio::sync::Mutex<()>>>,
    next: u64,
}

struct Listener {
    number: u64,
    tx: mpsc::Sender<Piece>,
    /// Whether it has been sent anything: the first piece it is given has to begin with a whole packet.
    begun: bool,
}

/// One recording's share of a stream. Dropping it leaves the stream.
pub struct Share {
    rx: mpsc::Receiver<Piece>,
}

impl Share {
    /// The next piece, an error when the stream has dropped, or nothing once it is over.
    pub async fn next(&mut self) -> Option<Piece> {
        self.rx.recv().await
    }
}

impl LiveFeeds {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Joins the stream if a recording has it open already, and opens it if not. The error is why not,
    /// in words that can be shown.
    pub async fn open(self: &Arc<Self>, url: &str) -> Result<Share, String> {
        let gate = self.lock().connecting.entry(url.to_string()).or_default().clone();
        let turn = gate.lock().await;
        let answer = match self.join(url) {
            Some(share) => Ok(share),
            None => self.connect(url).await,
        };
        drop(turn);
        drop(gate);
        // Nobody else is waiting for it: the map holds the only one left.
        self.lock().connecting.retain(|_, g| Arc::strong_count(g) > 1);
        answer
    }

    fn join(&self, url: &str) -> Option<Share> {
        let mut inner = self.lock();
        inner.next += 1;
        let number = inner.next;
        let listeners = inner.open.get_mut(url)?;
        let (tx, rx) = mpsc::channel(BEHIND);
        listeners.push(Listener { number, tx, begun: false });
        Some(Share { rx })
    }

    fn client(&self) -> Result<reqwest::Client, String> {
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

    /// Whether a recording has this stream open.
    #[cfg(test)]
    pub fn has_open(&self, url: &str) -> bool {
        self.lock().open.contains_key(url)
    }

    async fn connect(self: &Arc<Self>, url: &str) -> Result<Share, String> {
        let response = self.client()?.get(url).send().await
            .map_err(|e| format!("stream connection failed: {}", crate::guide_store::describe_err(e)))?;
        if !response.status().is_success() {
            return Err(crate::dvr::stream_refusal(response.status()));
        }
        self.lock().open.insert(url.to_string(), Vec::new());
        let share = self.join(url).ok_or("the stream closed as it opened")?;
        tokio::spawn(self.clone().pass_on(url.to_string(), response));
        Ok(share)
    }

    /// Sends what the provider sends to every recording of it, until it stops or the last one leaves.
    async fn pass_on(self: Arc<Self>, url: String, response: reqwest::Response) {
        let mut stream = response.bytes_stream();
        let mut sent = 0usize;
        let mut in_packets = false;
        let why = loop {
            let piece = match stream.next().await {
                Some(Ok(piece)) if piece.is_empty() => continue,
                Some(Ok(piece)) => piece,
                Some(Err(e)) => break format!("stream dropped: {}", crate::guide_store::describe_err(e)),
                None => break "the provider ended the stream".to_string(),
            };
            if sent == 0 {
                in_packets = piece[0] == SYNC;
            }
            // One that joins now starts at the next whole packet, or its file would begin mid-picture.
            let skip = if in_packets { (PACKET - sent % PACKET) % PACKET } else { 0 };
            sent += piece.len();
            let going_to: Vec<(u64, mpsc::Sender<Piece>, Bytes)> = {
                let mut inner = self.lock();
                let Some(listeners) = inner.open.get_mut(&url) else { return };
                listeners.iter_mut().filter_map(|l| {
                    let theirs = if l.begun { piece.clone() } else if skip < piece.len() { piece.slice(skip..) } else { return None };
                    l.begun = true;
                    Some((l.number, l.tx.clone(), theirs))
                }).collect()
            };
            let mut gone = Vec::new();
            for (number, tx, theirs) in going_to {
                if tx.send_timeout(Ok(theirs), STUCK).await.is_err() {
                    gone.push(number);
                }
            }
            if !gone.is_empty() {
                let mut inner = self.lock();
                let Some(listeners) = inner.open.get_mut(&url) else { return };
                listeners.retain(|l| !gone.contains(&l.number));
                if listeners.is_empty() {
                    inner.open.remove(&url);
                    return;
                }
            }
        };
        let left = self.lock().open.remove(&url).unwrap_or_default();
        for l in left {
            let _ = l.tx.send_timeout(Err(why.clone()), STUCK).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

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
        let mut first = feeds.open(&url).await.unwrap();
        assert!(first.next().await.unwrap().is_ok());
        let mut second = feeds.open(&url).await.expect("the provider would have refused a second connection");
        assert!(second.next().await.unwrap().is_ok());
        drop(first);
        for _ in 0..50 {
            assert!(second.next().await.unwrap().is_ok(), "the first one leaving must not be noticed");
        }
        assert_eq!(asked.load(Ordering::SeqCst), 1);
        drop(second);
        until("the connection closes when the last one leaves", || open.load(Ordering::SeqCst) == 0).await;
        assert!(feeds.lock().open.is_empty() && feeds.lock().connecting.is_empty());
        assert!(feeds.open(&url).await.is_ok(), "and it can be opened again");
    }

    #[tokio::test]
    async fn two_that_ask_at_the_same_moment_share_one_connection() {
        let (url, asked, _) = provider(b"abc").await;
        let feeds = Arc::new(LiveFeeds::default());
        let (a, b) = tokio::join!(feeds.open(&url), feeds.open(&url));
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
        let mut first = feeds.open(&url).await.unwrap();
        for joins in 0..5 {
            for _ in 0..=joins { first.next().await.unwrap().unwrap(); }
            let mut late = feeds.open(&url).await.unwrap();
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
        let mut both = [feeds.open(&format!("{base}/short.ts")).await.unwrap(), feeds.open(&format!("{base}/short.ts")).await.unwrap()];
        for share in &mut both {
            let last = loop { if let Err(why) = share.next().await.unwrap() { break why; } };
            assert_eq!(last, "the provider ended the stream");
        }
        let why = feeds.open(&format!("{base}/no.ts")).await.err().unwrap();
        assert!(why.contains("HTTP 403"), "{why}");
    }
}
