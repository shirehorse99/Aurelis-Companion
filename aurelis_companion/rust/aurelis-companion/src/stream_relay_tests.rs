//! The relay as a television meets it: a provider on one side, signed addresses on the other.
use super::*;
use crate::household::{Household, TempDir};
use crate::state::{test_config, test_state};
use futures_util::StreamExt;

const SECRET: [u8; 32] = [7u8; 32];
/// Long after these tests are run.
const EXPIRES: i64 = 9_000_000_000_000;

struct Provider {
    base: String,
    open: Arc<AtomicUsize>,
    asked: Arc<AtomicUsize>,
    most: Arc<AtomicUsize>,
}

struct Open(Arc<AtomicUsize>);
impl Drop for Open {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Sends any channel as numbered pieces, faster than a real one: every piece differs, so a
/// lost or repeated one shows.
async fn provider() -> Provider {
    let (open, asked, most) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let (o, a, m) = (open.clone(), asked.clone(), most.clone());
    let app = axum::Router::new().fallback(move || {
        a.fetch_add(1, Ordering::SeqCst);
        m.fetch_max(o.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
        let held = Open(o.clone());
        async move {
            Body::from_stream(futures_util::stream::unfold((0u32, held), |(n, held)| async move {
                tokio::time::sleep(Duration::from_millis(5)).await;
                Some((Ok::<_, std::io::Error>(piece(n)), (n + 1, held)))
            }))
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    Provider { base, open, asked, most }
}

/// 80 KB that says which one it is, over and over.
fn piece(n: u32) -> Bytes {
    Bytes::from(n.to_be_bytes().repeat(20_000))
}

struct Rig {
    _dir: TempDir,
    state: Arc<AppState>,
    base: String,
    http: reqwest::Client,
}

async fn rig(kept: bool) -> Rig {
    let dir = TempDir::new();
    Household::create(&dir.0, SECRET).expect("household");
    let mut config = test_config();
    config.data_dir = dir.0.clone();
    config.timeshift_enabled = kept;
    let state = Arc::new(test_state(config));
    let app = crate::router(state.clone()).into_make_service_with_connect_info::<std::net::SocketAddr>();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    Rig { _dir: dir, state, base, http: reqwest::Client::new() }
}

fn encoded(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

impl Rig {
    fn address(&self, path: &str, channel: &str, more: &str) -> String {
        let token = self.state.stream_relay.generate_stream_token(&SECRET, &url_hash(channel), EXPIRES);
        format!("{}/v1/relay/{path}?url={}&token={}&expires={EXPIRES}{more}", self.base, encoded(channel), encoded(&token))
    }

    async fn open(&self, path: &str, channel: &str, more: &str) -> reqwest::Response {
        self.http.get(self.address(path, channel, more)).send().await.unwrap()
    }

    async fn info(&self, channel: &str, player: &str) -> serde_json::Value {
        serde_json::from_str(&self.open("timeshift/info", channel, &format!("&player={player}")).await.text().await.unwrap()).unwrap()
    }
}

/// Reads until it has `bytes`, and checks that the numbers in them run on without a gap from `from`.
async fn read_on(body: &mut (impl StreamExt<Item = reqwest::Result<Bytes>> + Unpin), held: &mut Vec<u8>, bytes: usize) {
    while held.len() < bytes {
        let more = tokio::time::timeout(Duration::from_secs(5), body.next()).await.expect("more within 5 s").expect("not ended").unwrap();
        held.extend_from_slice(&more);
    }
}

fn check_unbroken(held: &[u8]) -> u32 {
    let first = u32::from_be_bytes(held[..4].try_into().unwrap());
    for (i, four) in held.chunks_exact(4).enumerate() {
        assert_eq!(u32::from_be_bytes(four.try_into().unwrap()), first + (i / 20_000) as u32, "at byte {}", i * 4);
    }
    first
}

async fn soon(what: &str, mut is: impl FnMut() -> bool) {
    for _ in 0..200 {
        if is() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("not within 4 s: {what}");
}

#[tokio::test]
async fn a_television_that_stops_reading_loses_nothing() {
    let (p, r) = (provider().await, rig(true).await);
    let channel = format!("{}/one.ts?user=a+b&pass=c%26d", p.base);
    let res = r.open("live", &channel, "&player=tv-1").await;
    assert_eq!(res.status(), 200);
    let (mut body, mut held) = (res.bytes_stream(), Vec::new());
    read_on(&mut body, &mut held, 100_000).await;
    // Paused: far more goes by than any buffer on the way holds.
    let relay = r.state.stream_relay.get_relay(&url_hash(&channel)).unwrap();
    let kept = relay.timeshift.clone().unwrap();
    soon("16 MB went by", || kept.info().total_bytes > 16_000_000).await;
    assert_eq!(relay.active_subscribers.load(Ordering::SeqCst), 1, "a paused television is still watching");
    read_on(&mut body, &mut held, 17_000_000).await;
    assert_eq!(check_unbroken(&held), 0);
    assert_eq!(p.asked.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn two_televisions_share_one_connection() {
    let (p, r) = (provider().await, rig(true).await);
    let channel = format!("{}/one.ts", p.base);
    let mut a = r.open("live", &channel, "&player=tv-1").await.bytes_stream();
    let mut held = Vec::new();
    read_on(&mut a, &mut held, 200_000).await;
    let mut b = r.open("live", &channel, "&player=tv-2").await.bytes_stream();
    let mut other = Vec::new();
    read_on(&mut b, &mut other, 200_000).await;
    read_on(&mut a, &mut held, 600_000).await;
    check_unbroken(&held);
    check_unbroken(&other);
    assert_eq!(p.asked.load(Ordering::SeqCst), 1);
    assert_eq!(r.state.stream_relay.active_summaries()[0].upstream_streams_saved, 1);
}

/// Owner's accounts allow one or two connections. The next channel must not find the last one's still open.
#[tokio::test]
async fn the_last_channel_is_closed_before_the_next_is_opened() {
    let (p, r) = (provider().await, rig(true).await);
    let mut keep = Vec::new();
    for n in 0..5 {
        let res = r.open("live", &format!("{}/{n}.ts", p.base), "&player=tv-1").await;
        assert_eq!(res.status(), 200);
        let (mut body, mut held) = (res.bytes_stream(), Vec::new());
        read_on(&mut body, &mut held, 50_000).await;
        assert_eq!(check_unbroken(&held), 0, "each from its own beginning");
        // The player has not hung up on the old one: some take seconds to.
        keep.push(body);
    }
    assert_eq!(p.asked.load(Ordering::SeqCst), 5);
    assert_eq!(p.most.load(Ordering::SeqCst), 1, "never two at once");
    // And the old ones have been told.
    let mut first = keep.remove(0);
    tokio::time::timeout(Duration::from_secs(2), async { while let Some(Ok(_)) = first.next().await {} }).await.expect("ended");
}

#[tokio::test]
async fn going_back_and_to_live_again_asks_the_provider_nothing() {
    let (p, r) = (provider().await, rig(true).await);
    let channel = format!("{}/one.ts", p.base);
    let mut body = r.open("live", &channel, "&player=tv-1").await.bytes_stream();
    let mut held = Vec::new();
    read_on(&mut body, &mut held, 400_000).await;
    let info = r.info(&channel, "tv-1").await;
    assert_eq!(info["available"], true);
    // It has been watching from the beginning.
    assert_eq!(info["playerStartMs"], info["startMs"]);
    assert!((0..60_000).contains(&info["playerForMs"].as_i64().unwrap()));
    assert!(r.info(&channel, "somebody-else").await.get("playerStartMs").is_none());
    let mut back = r.open("timeshift", &channel, "&player=tv-1&from_ms=0").await.bytes_stream();
    let mut again = Vec::new();
    read_on(&mut back, &mut again, 400_000).await;
    assert_eq!(check_unbroken(&again), 0);
    let mut live = r.open("live", &channel, "&player=tv-1").await.bytes_stream();
    let mut now = Vec::new();
    read_on(&mut live, &mut now, 100_000).await;
    assert_eq!(p.asked.load(Ordering::SeqCst), 1);
    let relay = r.state.stream_relay.get_relay(&url_hash(&channel)).unwrap();
    soon("one watching", || relay.active_subscribers.load(Ordering::SeqCst) == 1).await;
}

#[tokio::test]
async fn leaving_closes_the_providers_connection_before_it_answers() {
    let (p, r) = (provider().await, rig(true).await);
    let channel = format!("{}/one.ts", p.base);
    let mut a = r.open("live", &channel, "&player=tv-1").await.bytes_stream();
    let mut held = Vec::new();
    read_on(&mut a, &mut held, 50_000).await;
    let mut b = r.open("live", &channel, "&player=tv-2").await.bytes_stream();
    read_on(&mut b, &mut Vec::new(), 50_000).await;
    assert_eq!(r.open("leave", &channel, "&player=tv-1").await.status(), 200);
    assert_eq!(p.open.load(Ordering::SeqCst), 1, "somebody else is watching it");
    assert_eq!(r.open("leave", &channel, "&player=tv-2").await.status(), 200);
    soon("closed", || p.open.load(Ordering::SeqCst) == 0).await;
    assert!(r.state.stream_relay.active_summaries().is_empty());
}

#[tokio::test]
async fn a_television_that_hangs_up_frees_the_connection_within_seconds() {
    let (p, r) = (provider().await, rig(true).await);
    let channel = format!("{}/one.ts", p.base);
    let mut a = r.open("live", &channel, "&player=tv-1").await.bytes_stream();
    read_on(&mut a, &mut Vec::new(), 50_000).await;
    drop(a);
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(p.open.load(Ordering::SeqCst), 1, "a player that comes straight back finds it still there");
    tokio::time::sleep(Duration::from_millis(3_500)).await;
    assert_eq!(p.open.load(Ordering::SeqCst), 0);
}

/// `.246`, 24 Dec 2026: the third of three quick jumps closed the old stream and needed four and a half seconds to open
/// the new one. By then the channel had been let go, and half an hour of it.
#[tokio::test]
async fn a_slow_jump_finds_what_was_kept() {
    let (p, r) = (provider().await, rig(true).await);
    let channel = format!("{}/one.ts", p.base);
    let mut a = r.open("live", &channel, "&player=tv-1").await.bytes_stream();
    read_on(&mut a, &mut Vec::new(), 50_000).await;
    let start = r.info(&channel, "tv-1").await["startMs"].as_i64().unwrap();
    drop(a);
    tokio::time::sleep(Duration::from_millis(4_500)).await;
    let mut b = r.open("timeshift", &channel, &format!("&player=tv-1&from_ms={start}")).await.bytes_stream();
    let mut held = Vec::new();
    read_on(&mut b, &mut held, 50_000).await;
    assert_eq!(check_unbroken(&held), 0, "from the start of what was kept");
    assert_eq!(p.asked.load(Ordering::SeqCst), 1, "the provider was not asked again");
}

#[test]
fn a_channel_nobody_reads_is_given_up_unless_somebody_is_on_the_way_back() {
    let s = Duration::from_secs;
    assert!(!is_given_up(s(2), true, None));
    assert!(is_given_up(s(3), true, None));
    assert!(!is_given_up(s(3), true, Some(s(4))), "part way through a jump");
    assert!(is_given_up(s(15), true, Some(s(16))), "it never came");
    assert!(!is_given_up(s(5), false, None), "one that gave no name has longer");
    assert!(is_given_up(s(12), false, None));
}

/// `.246`, 24 Dec 2026: going back to live, the player closed its connection and then said that it was
/// leaving. By then nobody knew it here, and the aerial tuner it wanted was held for three seconds more.
#[tokio::test]
async fn one_that_hung_up_before_it_said_so_is_let_go_of_all_the_same() {
    let (p, r) = (provider().await, rig(true).await);
    let channel = format!("{}/one.ts", p.base);
    let mut a = r.open("live", &channel, "&player=tv-1").await.bytes_stream();
    read_on(&mut a, &mut Vec::new(), 50_000).await;
    drop(a);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(p.open.load(Ordering::SeqCst), 1);
    let said = std::time::Instant::now();
    assert_eq!(r.open("leave", &channel, "&player=tv-1").await.status(), 200);
    soon("closed", || p.open.load(Ordering::SeqCst) == 0).await;
    assert!(said.elapsed() < Duration::from_secs(1), "{:?}", said.elapsed());

    // Somebody else's channel is not closed by one that has left it already.
    let mut b = r.open("live", &channel, "&player=tv-2").await.bytes_stream();
    read_on(&mut b, &mut Vec::new(), 50_000).await;
    assert_eq!(r.open("leave", &channel, "&player=tv-1").await.status(), 200);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(p.open.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_channel_that_is_not_kept_still_goes_through() {
    let (p, r) = (provider().await, rig(false).await);
    let channel = format!("{}/one.ts", p.base);
    let mut a = r.open("live", &channel, "").await.bytes_stream();
    let mut held = Vec::new();
    read_on(&mut a, &mut held, 400_000).await;
    check_unbroken(&held);
    assert_eq!(r.info(&channel, "tv-1").await["available"], false);
    assert_eq!(r.open("timeshift", &channel, "&from_ms=0").await.status(), 409);
}

/// 23 Dec 2026: the lease signed the address and the relay checked its fingerprint, so a second
/// television on the same channel was always refused.
#[tokio::test]
async fn the_address_a_shared_lease_gives_is_let_in() {
    let (p, r) = (provider().await, rig(true).await);
    let channel = format!("{}/a+channel%40home?user=a+b", p.base);
    let ask = |device: &str| crate::tuner::TunerLeaseRequest {
        device_id: device.into(),
        device_name: device.into(),
        provider_id: "p".into(),
        stream_url: channel.clone(),
        channel_name: "One".into(),
        max_connections: 1,
    };
    assert!(r.state.tuner.acquire(ask("a"), &SECRET, Some(&r.state.stream_relay)).await.granted);
    // The first television's comes through here, as it does once it has been paused.
    let _first = r.open("live", &channel, "&player=tv-1").await;
    let lease = r.state.tuner.acquire(ask("b"), &SECRET, Some(&r.state.stream_relay)).await;
    assert!(lease.shared);
    let res = r.http.get(format!("{}{}", r.base, lease.relay_url.unwrap())).send().await.unwrap();
    assert_eq!(res.status(), 200);
}

#[tokio::test]
async fn a_request_that_is_not_the_households_is_refused() {
    let (p, r) = (provider().await, rig(true).await);
    let channel = format!("{}/one.ts", p.base);
    let good = r.address("live", &channel, "");
    for (bad, status) in [
        (good.replace("token=", "token=AAAA"), 401),
        (good.replace(&EXPIRES.to_string(), "999999"), 401),
        (good.split("&token").next().unwrap().to_string(), 401),
        (format!("{}/v1/relay/live", r.base), 400),
        (good.replace("one", "two"), 401),
    ] {
        assert_eq!(r.http.get(&bad).send().await.unwrap().status(), status);
    }
    assert_eq!(p.asked.load(Ordering::SeqCst), 0);
}

/// The same line is in the television's `CompanionClientTest`: two sides that sign differently are
/// refused without a word on the screen.
#[test]
fn the_signature_both_sides_make() {
    let mgr = StreamRelayManager::new(Arc::new(|| 0), None, false, 0, Default::default());
    let token = mgr.generate_stream_token(&SECRET, &url_hash("http://provider.example/live/a+user/p%40ss/1.ts"), 1_800_000_000_000);
    assert_eq!(token.trim_end_matches('='), "IUETwbcbjOYo1ctYTkSNXSp535Le6qsxqL6xe45ELEc");
}

/// A provider that sends the same few words for every channel, as this kind.
async fn page(kind: &'static str, words: &'static str) -> String {
    let app = axum::Router::new().fallback(move || async move { ([(header::CONTENT_TYPE, kind)], words) });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    base
}

#[tokio::test]
async fn a_playlist_is_left_to_the_television_and_counts_against_nobody() {
    let r = rig(true).await;
    for (kind, words) in [("application/vnd.apple.mpegurl", "x"), ("text/plain", "\n#EXTM3U\n1.ts"), ("text/html; charset=utf-8", "no")] {
        let channel = format!("{}/one", page(kind, words).await);
        let answer = r.open("live", &channel, "&player=tv-1").await;
        assert_eq!(answer.status(), StatusCode::BAD_GATEWAY, "{kind}");
        let why = answer.text().await.unwrap();
        assert!(why.contains("only the television can follow") || why.contains("sent a page"), "{why}");
    }
    assert!(r.state.stream_relay.stepped_aside().is_none());
    assert!(r.state.stream_relay.cooldown_reason("127.0.0.1").is_none());
    assert_eq!(not_a_stream("video/mp2t", &[0x47, 0, 0]), None);
    assert_eq!(not_a_stream("application/octet-stream", b""), None);
}

/// The first number in the next piece this address gives.
async fn first_number(r: &Rig, path: &str, channel: &str, more: &str) -> u32 {
    let mut body = r.open(path, channel, more).await.bytes_stream();
    let mut held = Vec::new();
    read_on(&mut body, &mut held, 160_000).await;
    check_unbroken(&held)
}

#[tokio::test]
async fn a_broken_connection_carries_on_and_a_new_opening_does_as_it_is_told() {
    let (p, r) = (provider().await, rig(true).await);
    let channel = format!("{}/one.ts", p.base);
    let mut body = r.open("timeshift", &channel, "&player=tv-1&opening=1&from_ms=0").await.bytes_stream();
    let mut held = Vec::new();
    read_on(&mut body, &mut held, 8_000_000).await;
    let relay = r.state.stream_relay.get_relay(&url_hash(&channel)).unwrap();
    let ts = relay.timeshift.clone().unwrap();
    // As if it had been going for a good while: what the player had got to is what counts.
    let reached = r.state.stream_relay.players().get("tv-1").unwrap().reached.load(Ordering::SeqCst);
    assert!(reached >= 8_000_000, "{reached}");
    assert!(ts.at_of(reached).unwrap() >= ts.at_of(0).unwrap());
    // The same opening again is asked for where it broke off, whether or not the end was noticed.
    let (at, stuck) = r.state.stream_relay.come_back("tv-1", Some("1"), &url_hash(&channel)).expect("where it was");
    assert_eq!(stuck, 1);
    assert!(at >= ts.at_of(reached).unwrap() - NOT_YET_SHOWN_MS);
    // It hung up first, and came back after: the same.
    drop(body);
    let mut body = r.open("timeshift", &channel, "&player=tv-1&opening=2&from_ms=0").await.bytes_stream();
    let mut held = Vec::new();
    read_on(&mut body, &mut held, 1_000_000).await;
    drop(body);
    soon("the hang-up noticed", || r.state.stream_relay.players().is_empty()).await;
    assert!(r.state.stream_relay.come_back("tv-1", Some("2"), &url_hash(&channel)).is_some());
    assert!(r.state.stream_relay.come_back("tv-1", Some("2"), &url_hash(&channel)).is_none(), "asked for once");
    // Another opening, or another channel, begins where it says.
    assert_eq!(first_number(&r, "timeshift", &channel, "&player=tv-1&opening=3&from_ms=0").await, 0);
    assert_eq!(first_number(&r, "timeshift", &channel, "&player=tv-1&opening=4&from_ms=0").await, 0);
}

#[test]
fn an_address_is_read_as_java_writes_it() {
    let a = asked(Some("url=http%3A%2F%2Fp.example%2Fa%2Bb%2Fc%2540d.ts%3Fx%3D1%26y%3D2&token=ab%2Bc%2Fd&expires=5&player=tv-1&from_ms=77&channel_name=Sky+News"));
    assert_eq!(a.url.as_deref(), Some("http://p.example/a+b/c%40d.ts?x=1&y=2"));
    assert_eq!(a.token.as_deref(), Some("ab+c/d"));
    assert_eq!((a.expires, a.from_ms, a.player.as_deref(), a.channel_name.as_deref()), (Some(5), Some(77), Some("tv-1"), Some("Sky News")));
    // A token sent with its plus sign bare.
    assert_eq!(asked(Some("token=ab+c")).token.as_deref(), Some("ab+c"));
}

#[test]
fn only_a_box_in_the_house_is_at_home() {
    assert!(at_home("192.168.3.20") && at_home("10.0.0.4") && at_home("169.254.1.1"));
    assert!(!at_home("93.184.216.34") && !at_home("provider.example"));
}

/// Owner, 31 Dec 2026: "why isnt the same stream being used if on the same channel - no need for second
/// connection". The provider here allows one: a second would be refused, and the recording lost.
#[tokio::test]
async fn a_television_watching_what_is_to_be_recorded_shares_its_only_connection_with_it() {
    use crate::dvr::recorder::{book, provider, soon};
    use crate::tuner::{TunerHeartbeatRequest, TunerLeaseRequest};
    let (p, r) = (provider(1).await, rig(true).await);
    let channel = p.channel(7);
    let ask = |device: &str| TunerLeaseRequest {
        device_id: device.into(), device_name: device.into(), provider_id: "p".into(), stream_url: channel.clone(), channel_name: "Sky Documentaries".into(), max_connections: 1,
    };
    // The lounge plays it straight from the provider, as televisions do.
    let direct = r.http.get(&channel).send().await.unwrap();
    assert_eq!(direct.status(), 200);
    let lease = r.state.tuner.acquire(ask("lounge"), &SECRET, Some(&r.state.stream_relay)).await;
    assert!(lease.granted && !lease.shared);

    let entry = book(&r.state, &channel, vec![], 6_000);
    let recording = tokio::spawn(crate::dvr::capture_stream(r.state.clone(), entry.clone(), None));
    let now = || r.state.dvr.get(&entry.id).unwrap();
    soon("it waits for the lounge", || now().waiting.as_deref() == Some("waiting for lounge to share its connection")).await;
    let beat = r.state.tuner.heartbeat(TunerHeartbeatRequest { lease_id: lease.lease_id.unwrap(), device_id: "lounge".into(), straight: false }).await;
    assert!(beat.come_through && !beat.open_here, "the recording cannot begin until the lounge lets go");
    // It lets go of the provider, and comes through here.
    drop(direct);
    soon("the provider's connection is closed", || p.open.load(Ordering::SeqCst) == 0).await;
    let lease = r.state.tuner.acquire(ask("lounge"), &SECRET, Some(&r.state.stream_relay)).await;
    let mut picture = r.http.get(format!("{}{}", r.base, lease.relay_url.unwrap())).send().await.unwrap().bytes_stream();
    let mut held = Vec::new();
    read_on(&mut picture, &mut held, 20 * 188).await;
    soon("the recording has it too", || now().waiting.is_none() && r.state.dvr.feeds.has_open(&channel)).await;

    // The bedroom turns it on as well.
    let bedroom = r.state.tuner.acquire(ask("bedroom"), &SECRET, Some(&r.state.stream_relay)).await;
    assert!(bedroom.shared && !bedroom.spare);
    let mut second = r.http.get(format!("{}{}", r.base, bedroom.relay_url.unwrap())).send().await.unwrap().bytes_stream();
    read_on(&mut second, &mut Vec::new(), 20 * 188).await;

    recording.await.unwrap();
    assert_eq!(now().status, crate::dvr::RecordingStatus::Finished, "{:?}", now().failure_reason);
    assert!(now().bytes_written > 0);
    // The recording is over, and the lounge is still watching.
    held.clear();
    read_on(&mut picture, &mut held, 20 * 188).await;
    assert_eq!((p.most.load(Ordering::SeqCst), p.refused.load(Ordering::SeqCst)), (1, 0), "one connection for all three, and nobody refused");
}

/// The recording was there first, and the relay has stepped aside after refusals: what is coming in already is still shared.
#[tokio::test]
async fn a_channel_being_recorded_is_watched_over_the_recordings_connection() {
    use crate::dvr::recorder::{book, provider, soon};
    let (p, r) = (provider(1).await, rig(true).await);
    let channel = p.channel(7);
    let entry = book(&r.state, &channel, vec![], 3_000);
    let recording = tokio::spawn(crate::dvr::capture_stream(r.state.clone(), entry.clone(), None));
    soon("it is coming in", || r.state.dvr.feeds.has_open(&channel)).await;
    for _ in 0..REFUSALS_TO_STEP_ASIDE {
        r.state.stream_relay.note_refusal("HTTP 401");
    }
    assert!(r.state.stream_relay.stepped_aside().is_some());
    let answer = r.open("live", &channel, "&player=tv-1").await;
    assert_eq!(answer.status(), 200);
    read_on(&mut answer.bytes_stream(), &mut Vec::new(), 20 * 188).await;
    recording.await.unwrap();
    assert_eq!((p.asked.load(Ordering::SeqCst), p.most.load(Ordering::SeqCst)), (1, 1));
}

/// Sends `stream` at once every `every` ms, in `lumps` parts, to one viewer at a time.
async fn lumpy(stream: Vec<u8>, lumps: usize, every: u64) -> (String, Arc<AtomicUsize>) {
    let asked = Arc::new(AtomicUsize::new(0));
    let (a, size) = (asked.clone(), stream.len().div_ceil(lumps * 188) * 188);
    let stream = Bytes::from(stream);
    let app = axum::Router::new().fallback(move || {
        let refused = a.fetch_add(1, Ordering::SeqCst) > 0;
        let stream = stream.clone();
        async move {
            if refused {
                return Err(StatusCode::UNAUTHORIZED);
            }
            Ok(Body::from_stream(futures_util::stream::unfold(0usize, move |at| {
                let stream = stream.clone();
                async move {
                    if at > 0 { tokio::time::sleep(Duration::from_millis(every)).await; }
                    if at >= stream.len() { std::future::pending::<()>().await; }
                    let to = (at + size).min(stream.len());
                    Some((Ok::<_, std::io::Error>(stream.slice(at..to)), to))
                }
            })))
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/live/me/pw/7.ts", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (base, asked)
}

/// 31 Dec 2026, `.246`: a television that joined a recording stood still for ten seconds, and twice more after it.
/// The provider sent ten seconds at a time, and there was nothing to show until the next ten came.
#[tokio::test]
async fn a_television_that_joins_a_recording_has_a_picture_at_once_and_enough_of_it() {
    use crate::dvr::recorder::{book, soon};
    let stream = crate::adverts::tests::made(40.0, &[]);
    let of_a_second = stream.len() / 40;
    for kept in [true, false] {
        let r = rig(kept).await;
        let (channel, asked) = lumpy(stream.clone(), 20, 2_000).await;
        let entry = book(&r.state, &channel, vec![], 60_000);
        let recording = tokio::spawn(crate::dvr::capture_stream(r.state.clone(), entry.clone(), None));
        soon("it is coming in", || r.state.dvr.feeds.has_open(&channel)).await;
        tokio::time::sleep(Duration::from_millis(6_300)).await;

        let from = Instant::now();
        let answer = r.open("live", &channel, "&player=tv-1").await;
        assert_eq!(answer.status(), 200);
        let (mut picture, mut held) = (answer.bytes_stream(), Vec::new());
        // The next piece is 1.7 seconds away.
        read_on(&mut picture, &mut held, of_a_second * 5 / 2).await;
        assert!(from.elapsed() < Duration::from_millis(1_000), "kept {kept}: {:?}", from.elapsed());
        if kept {
            // What came before the television did is kept as of then: how far behind live it is depends on it.
            let begun = r.state.stream_relay.get_relay(&url_hash(&channel)).unwrap().timeshift.as_ref().unwrap().epoch_ms().unwrap();
            assert!((6_000..12_000).contains(&(r.state.wall_ms() - begun)), "{} ms", r.state.wall_ms() - begun);
        }
        let had = held.len();
        read_on(&mut picture, &mut held, had + of_a_second * 3).await;
        // What is in the stream is told first when it begins at a whole picture; from there on nothing is missing.
        let runs_on = |held: &[u8]| (0..stream.len() / 188).any(|n| stream[n * 188..].starts_with(held));
        assert!((0..4).any(|told| runs_on(&held[told * 188..])), "kept {kept}: something is missing, or came twice");
        assert_eq!(asked.load(Ordering::SeqCst), 1);
        r.state.dvr.delete(&entry.id).unwrap();
        recording.await.unwrap();
    }
}
