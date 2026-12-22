//! `/v1/picture/get`: pictures fetched through the Companion once and kept for the household.
//!
//! Off by default: the card's `pictureStore` capability is false until the household turns it on
//! (and the picture folder is on suitable storage), and while it is false the answer is a sealed 404
//! carrying the card's decline reason. When it is on, a picture is fetched on first request, stored
//! under `picture:<sha256(url)>` with its content type, and served from the store ever after.
//! Only `image/*` replies up to 20 MB are kept. Logs name the host and 12 hex characters of the
//! URL's hash, never the URL.
//!
//! A request that names the box the picture is drawn in (`width`, `height`, `fit`) gets a copy that size
//! (`crate::picture_size`), made once and kept beside the original. Anything that cannot be made smaller
//! goes out as it came, so a size never costs a television its picture.

use crate::auth::Session;
use crate::picture_size::{self, Want};
use crate::guide_store::{check_fetchable, describe_err, fetch_allowed, one_line, picture_http_client, sealed_body, sha_hex, url_tag, UrlKind};
use crate::state::{now_ms, AppState};
use crate::store::{BlobStore, Meta};
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::Response;
use axum::Extension;
use futures_util::TryStreamExt;
use serde_json::Value;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::io::{AsyncRead, ReadBuf};

pub const PICTURE_TIMEOUT: Duration = Duration::from_secs(30);
pub const MAX_PICTURE_BYTES: u64 = 20 * 1024 * 1024;
/// A picture is kept at most 90 days, then fetched again if it is still wanted. TMDB's terms allow a
/// cache of at most six months (docs/LEGAL_SOURCE_AUDIT_2026-10-09.md); 90 days keeps well inside it.
pub const MAX_PICTURE_AGE_MS: i64 = 90 * 24 * 3600 * 1000;
/// How often the held pictures are checked for age.
pub const AGE_SWEEP_EVERY: Duration = Duration::from_secs(24 * 3600);
const CONCURRENT_FETCHES: usize = 4;
/// Shrinking is a tenth of a second's work and up to 200 MB each.
const CONCURRENT_SHRINKS: usize = 4;
/// Pictures known to be no better smaller, by their sized key; forgotten at a restart.
const MAX_AS_THEY_ARE: usize = 20_000;

fn gate() -> &'static tokio::sync::Semaphore {
    static GATE: std::sync::OnceLock<tokio::sync::Semaphore> = std::sync::OnceLock::new();
    GATE.get_or_init(|| tokio::sync::Semaphore::new(CONCURRENT_FETCHES))
}

fn shrinkers() -> &'static tokio::sync::Semaphore {
    static GATE: std::sync::OnceLock<tokio::sync::Semaphore> = std::sync::OnceLock::new();
    GATE.get_or_init(|| tokio::sync::Semaphore::new(CONCURRENT_SHRINKS))
}

fn as_they_are() -> std::sync::MutexGuard<'static, std::collections::HashSet<String>> {
    static KNOWN: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<String>>> = std::sync::OnceLock::new();
    KNOWN.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner())
}

pub fn picture_key(url: &str) -> String {
    format!("picture:{}", sha_hex(url))
}

pub fn sized_key(url: &str, want: Want) -> String {
    format!("{}:{}", picture_key(url), want.tag())
}

/// Makes the copy of `url` for `want` out of the held original, and says which key to serve.
async fn sized(store: &BlobStore, url: &str, want: Want) -> String {
    let (original, key) = (picture_key(url), sized_key(url, want));
    if as_they_are().contains(&key) {
        return original;
    }
    let Some((meta, mut file)) = store.get(&original).await else { return original };
    let mut bytes = Vec::new();
    if let Err(e) = tokio::io::AsyncReadExt::read_to_end(&mut file, &mut bytes).await {
        eprintln!("picture store: {}: not shrunk, the held copy could not be read: {e}", url_tag(url));
        return original;
    }
    let Ok(_permit) = shrinkers().acquire().await else { return original };
    let before = bytes.len();
    let made = match tokio::task::spawn_blocking(move || picture_size::fit(&bytes, want)).await {
        Ok(made) => made,
        Err(e) => Err(format!("the work stopped: {e}")),
    };
    match made {
        Ok(Some((small, kind))) => {
            // As old as its original, so both reach the age limit together.
            let kept = Meta { stored_at_ms: meta.stored_at_ms, content_type: Some(kind.to_string()), ..Meta::default() };
            match store.put_bytes(&key, &small, kept).await {
                Ok(()) => {
                    saved_bytes().fetch_add((before - small.len()) as u64, std::sync::atomic::Ordering::Relaxed);
                    return key;
                }
                Err(r) if r.reason.starts_with("stored, but") => return key,
                Err(r) => eprintln!("picture store: {}: the smaller copy was not kept: {}", url_tag(url), r.reason),
            }
            return original;
        }
        Ok(None) => {}
        Err(why) => eprintln!("picture store: {}: sent as it came, {why}", url_tag(url)),
    }
    let mut known = as_they_are();
    if known.len() >= MAX_AS_THEY_ARE {
        known.clear();
    }
    known.insert(key);
    original
}

/// Bytes the smaller copies made since the start are lighter than their originals.
pub fn saved_bytes() -> &'static std::sync::atomic::AtomicU64 {
    static SAVED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    &SAVED
}

/// Whether nothing is left to do for `url` at `want`'s size.
pub fn ready(store: &BlobStore, url: &str, want: Option<Want>) -> bool {
    let Some(want) = want else { return store.meta(&picture_key(url)).is_some() };
    let key = sized_key(url, want);
    store.meta(&key).is_some() || (as_they_are().contains(&key) && store.meta(&picture_key(url)).is_some())
}

/// Has the picture here, at `want`'s size if it names one. Gives the key to serve, or why there is none.
pub async fn hold(state: &Arc<AppState>, store: &BlobStore, url: &str, want: Option<Want>) -> Result<String, String> {
    let key = picture_key(url);
    let old = |k: &str| store.meta(k).is_some_and(|m| now_ms().saturating_sub(m.stored_at_ms) > MAX_PICTURE_AGE_MS);
    if old(&key) || want.is_some_and(|w| old(&sized_key(url, w))) {
        // Past the age limit: never served; fetched again below.
        store.expire_older_than(now_ms() - MAX_PICTURE_AGE_MS).await;
    }
    if let Some(ready) = want.map(|w| sized_key(url, w)).filter(|k| store.meta(k).is_some()) {
        return Ok(ready);
    }
    if store.meta(&key).is_none() {
        fetch_through(state, store, url, &key).await?;
    }
    match want {
        // A paused or busy Companion hands over what it has and takes on no more work.
        Some(want) if fetch_allowed(state, |c| c.picture_store, "pictureStore").is_ok() => Ok(sized(store, url, want).await),
        _ => Ok(key),
    }
}

/// Fails the read once more than `limit` bytes have passed, so the store aborts and says why.
struct Limited<R> {
    inner: R,
    seen: u64,
    limit: u64,
}

impl<R: AsyncRead + Unpin> AsyncRead for Limited<R> {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<std::io::Result<()>> {
        let before = buf.filled().len();
        let polled = Pin::new(&mut self.inner).poll_read(cx, buf);
        if let Poll::Ready(Ok(())) = &polled {
            self.seen += (buf.filled().len() - before) as u64;
            if self.seen > self.limit {
                buf.set_filled(before); // an error must not leave bytes behind
                return Poll::Ready(Err(std::io::Error::other(format!("the picture is over the {} MB limit", self.limit / (1024 * 1024)))));
            }
        }
        polled
    }
}

fn refuse(session: &Session, status: StatusCode, reason: &str) -> Response {
    session.sealed_reason(status, reason)
}

/// Fetches and stores one picture. `Err` is a reason for the 502.
async fn fetch_through(state: &Arc<AppState>, store: &BlobStore, url: &str, key: &str) -> Result<(), String> {
    fetch_allowed(state, |c| c.picture_store, "pictureStore").map_err(|why| format!("not fetching new pictures now ({why})"))?;
    let client = picture_http_client()?;
    let _permit = gate().acquire().await.map_err(|e| format!("the fetch queue failed: {e}"))?;
    let started = now_ms();
    let resp = client.get(url).timeout(PICTURE_TIMEOUT).send().await.map_err(describe_err)?;
    let code = resp.status();
    if !code.is_success() {
        return Err(format!("the picture's server answered HTTP {}", code.as_u16()));
    }
    let content_type = resp.headers().get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).map(|s| one_line(s.trim(), 120));
    let Some(content_type) = content_type.filter(|c| c.to_ascii_lowercase().starts_with("image/")) else {
        return Err(format!("refused: the reply is not an image (Content-Type was '{}')", content_type_for_reason(&resp)));
    };
    let hint = resp.content_length();
    if hint.is_some_and(|n| n > MAX_PICTURE_BYTES) {
        return Err(format!("refused: the picture is {} bytes and at most {MAX_PICTURE_BYTES} (20 MB) are kept", hint.unwrap_or(0)));
    }
    let reader = tokio_util::io::StreamReader::new(resp.bytes_stream().map_err(|e| std::io::Error::other(describe_err(e))));
    let reader = Limited { inner: reader, seen: 0, limit: MAX_PICTURE_BYTES };
    let meta = Meta { stored_at_ms: started, content_type: Some(content_type), ..Meta::default() };
    match store.put_sized(key, reader, hint, meta).await {
        Ok(()) => Ok(()),
        Err(r) if r.reason.starts_with("stored, but") => {
            eprintln!("picture store: {}", r.reason);
            Ok(())
        }
        Err(r) => Err(r.reason),
    }
}

/// Deletes the pictures held past [MAX_PICTURE_AGE_MS]; run at start and every [AGE_SWEEP_EVERY].
pub async fn sweep_expired(store: &BlobStore, now_ms: i64) -> usize {
    let n = store.expire_older_than(now_ms - MAX_PICTURE_AGE_MS).await;
    if n > 0 {
        eprintln!("picture store: {n} picture(s) older than 90 days deleted");
    }
    n
}

fn content_type_for_reason(resp: &reqwest::Response) -> String {
    resp.headers().get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).map(|s| one_line(s, 60)).unwrap_or_else(|| "missing".to_string())
}

pub async fn get_route(State(state): State<Arc<AppState>>, Extension(session): Extension<Session>, body: Bytes) -> Response {
    let bad = |m: &str| refuse(&session, StatusCode::BAD_REQUEST, m);
    let Ok(v) = serde_json::from_slice::<Value>(&body) else { return bad("request body is not JSON") };
    let Some(url) = v.get("url").and_then(Value::as_str) else { return bad("'url' must be text") };
    let want = match Want::of(&v) {
        Ok(w) => w,
        Err(why) => return bad(&why),
    };

    let card = state.card();
    let store = match state.stores.picture.as_ref().filter(|_| card.capabilities.picture_store) {
        Some(s) => s,
        None => {
            let why = card.declined.get("pictureStore").cloned().unwrap_or_else(|| "the picture store is not available".to_string());
            return refuse(&session, StatusCode::NOT_FOUND, &format!("the picture store is off: {why}"));
        }
    };
    // The same rule as a guide address, checked before any connection: no streams, http(s) only.
    match reqwest::Url::parse(url) {
        Ok(u) => {
            if let Err(why) = check_fetchable(&u, UrlKind::Picture) {
                return bad(&format!("refused: {why}"));
            }
        }
        Err(_) => return bad("'url' must be an http or https address"),
    }
    if let Some(want) = want {
        state.broadcasters.asked_size(want);
    }
    // The work carries on when the television has stopped waiting (it gives a picture under two seconds,
    // and says how long in `waitMs`), so the copy is here for the next to ask.
    let (s, u) = (state.clone(), url.to_string());
    let work = tokio::spawn(async move {
        let store = s.stores.picture.as_ref().ok_or("the picture store is not available")?;
        hold(&s, store, &u, want).await
    });
    let patience = v.get("waitMs").and_then(Value::as_u64).map_or(PICTURE_TIMEOUT * 2, Duration::from_millis);
    let held = match tokio::time::timeout(patience, work).await {
        Ok(done) => done.unwrap_or_else(|e| Err(format!("the picture's work stopped: {e}"))),
        // Held whole and still being shrunk: the whole one now is better than none.
        Err(_) if store.meta(&picture_key(url)).is_some() => Ok(picture_key(url)),
        Err(_) => return refuse(&session, StatusCode::GATEWAY_TIMEOUT, "the picture is still being fetched, and will be here for the next to ask"),
    };
    let key = match held {
        Ok(key) => key,
        Err(why) => {
            eprintln!("picture store: {}: {why}", url_tag(url));
            return refuse(&session, StatusCode::BAD_GATEWAY, &why);
        }
    };
    match store.get(&key).await {
        Some((meta, file)) => {
            let mut res = Response::new(sealed_body(file, &session.secret));
            let ct = meta.content_type.as_deref().and_then(|c| HeaderValue::from_str(c).ok()).unwrap_or_else(|| HeaderValue::from_static("application/octet-stream"));
            res.headers_mut().insert(header::CONTENT_TYPE, ct);
            res
        }
        None => refuse(&session, StatusCode::BAD_GATEWAY, "the picture was stored but could not be read back (it may have been evicted); ask again"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::guide_store::testkit::*;
    use serde_json::json;
    use std::sync::atomic::Ordering;

    fn on() -> Rig {
        rig_with(|c| c.picture_store_enabled = true)
    }

    #[tokio::test]
    async fn picture_fetched_through_then_served_from_store() {
        let (base, origin) = origin().await;
        let r = on();
        let url = format!("{base}/pic.png?token=secret-token");
        for _ in 0..2 {
            let (s, headers, body) = r.authed_raw("/v1/picture/get", &json!({"url": url})).await;
            assert_eq!(s, StatusCode::OK);
            assert_eq!(headers[header::CONTENT_TYPE], "image/png", "the original content type comes back");
            assert_eq!(open_stream(&body), vec![0x89u8, b'P', b'N', b'G', 1, 2, 3]);
        }
        assert_eq!(origin.picture_hits.load(Ordering::SeqCst), 1, "the second ask is served from the store");
        let meta = r.state.stores.picture.as_ref().unwrap().meta(&picture_key(&url)).unwrap();
        assert_eq!(meta.content_type.as_deref(), Some("image/png"));
    }

    /// A photograph of 1280 by 720, as a site would send it.
    fn photograph() -> Vec<u8> {
        let img = image::RgbImage::from_fn(1280, 720, |x, y| image::Rgb([(x / 5) as u8, (y / 3) as u8, ((x * y) >> 11) as u8]));
        let mut out = std::io::Cursor::new(Vec::new());
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 95).encode_image(&img).unwrap();
        out.into_inner()
    }

    async fn gallery() -> (String, Arc<std::sync::atomic::AtomicUsize>) {
        let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (h, photo) = (hits.clone(), photograph());
        let app = axum::Router::new().route("/photo.jpg", axum::routing::get(move || {
            h.fetch_add(1, Ordering::SeqCst);
            let photo = photo.clone();
            async move { ([(header::CONTENT_TYPE, "image/jpeg")], photo) }
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });
        (base, hits)
    }

    #[tokio::test]
    async fn a_card_is_sent_a_copy_its_own_size_and_the_picture_is_fetched_once() {
        let (base, hits) = gallery().await;
        let r = on();
        let url = format!("{base}/photo.jpg");
        let size = |b: &[u8]| image::load_from_memory(b).map(|i| (i.width(), i.height())).unwrap();
        let mut weights = Vec::new();
        for (ask, expected) in [
            (json!({"url": url, "width": 320, "height": 180, "fit": "cover"}), (320, 180)),
            (json!({"url": url, "width": 320, "height": 180, "fit": "cover"}), (320, 180)),
            (json!({"url": url, "width": 640, "height": 360, "fit": "cover"}), (640, 360)),
            (json!({"url": url}), (1280, 720)),
        ] {
            let (s, headers, body) = r.authed_raw("/v1/picture/get", &ask).await;
            assert_eq!(s, StatusCode::OK);
            assert_eq!(headers[header::CONTENT_TYPE], "image/jpeg");
            let bytes = open_stream(&body);
            assert_eq!(size(&bytes), expected, "{ask}");
            weights.push(bytes.len());
        }
        assert!(weights[0] < weights[2] && weights[2] < weights[3], "{weights:?}");
        assert_eq!(hits.load(Ordering::SeqCst), 1, "one fetch, however many sizes");
    }

    #[tokio::test]
    async fn a_television_that_will_not_wait_is_told_so_and_the_picture_is_there_next_time() {
        let photo = photograph();
        let app = axum::Router::new().route("/slow.jpg", axum::routing::get(move || {
            let photo = photo.clone();
            async move {
                tokio::time::sleep(Duration::from_millis(400)).await;
                ([(header::CONTENT_TYPE, "image/jpeg")], photo)
            }
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/slow.jpg", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });
        let r = on();
        let ask = json!({"url": url, "width": 320, "height": 180, "fit": "cover", "waitMs": 100});
        let (s, v) = r.authed("/v1/picture/get", &ask).await;
        assert_eq!(s, StatusCode::GATEWAY_TIMEOUT, "{v}");
        assert!(v["reason"].as_str().unwrap().contains("still being fetched"), "{v}");
        let want = Want { width: 320, height: 180, cover: true };
        for _ in 0..100 {
            if r.state.stores.picture.as_ref().unwrap().meta(&sized_key(&url, want)).is_some() { break; }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let (s, _, body) = r.authed_raw("/v1/picture/get", &ask).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(image::load_from_memory(&open_stream(&body)).unwrap().width(), 320);
    }

    #[tokio::test]
    async fn a_picture_that_cannot_be_shrunk_goes_out_as_it_came_and_a_nonsense_size_is_refused() {
        let (base, _) = origin().await;
        let r = on();
        let url = format!("{base}/pic.png");
        for _ in 0..2 {
            let (s, _, body) = r.authed_raw("/v1/picture/get", &json!({"url": url, "width": 320, "height": 180, "fit": "cover"})).await;
            assert_eq!(s, StatusCode::OK);
            assert_eq!(open_stream(&body), vec![0x89u8, b'P', b'N', b'G', 1, 2, 3], "not a real picture, and still not a missing one");
        }
        let (s, v) = r.authed("/v1/picture/get", &json!({"url": url, "width": 0, "height": 180})).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");
    }

    #[tokio::test]
    async fn picture_store_off_returns_404_with_reason() {
        let (base, origin) = origin().await;
        let r = rig();
        let (s, v) = r.authed("/v1/picture/get", &json!({"url": format!("{base}/pic.png")})).await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        assert!(v["reason"].as_str().unwrap().contains("switched off in the Companion's options (pictures)"), "{v}");
        assert_eq!(origin.picture_hits.load(Ordering::SeqCst), 0, "nothing is fetched while it is off");
    }

    #[tokio::test]
    async fn only_images_are_kept_and_the_refusal_says_why() {
        let (base, _) = origin().await;
        let r = on();
        let (s, v) = r.authed("/v1/picture/get", &json!({"url": format!("{base}/page")})).await;
        assert_eq!(s, StatusCode::BAD_GATEWAY);
        assert!(v["reason"].as_str().unwrap().contains("not an image") && v["reason"].as_str().unwrap().contains("text/html"), "{v}");
        assert_eq!(r.state.stores.picture.as_ref().unwrap().used_bytes(), 0);
        let (s, v) = r.authed("/v1/picture/get", &json!({"url": format!("{base}/missing.png")})).await;
        assert_eq!(s, StatusCode::BAD_GATEWAY);
        assert!(v["reason"].as_str().unwrap().contains("HTTP 404"), "{v}");
        assert_eq!(r.authed("/v1/picture/get", &json!({"url": "ftp://x.example/a.png"})).await.0, StatusCode::BAD_REQUEST);
        assert_eq!(r.authed("/v1/picture/get", &json!({})).await.0, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn busy_serves_held_pictures_and_declines_new_ones_with_the_reason() {
        let (base, origin) = origin().await;
        let r = on();
        let held = format!("{base}/pic.png");
        assert_eq!(r.authed_raw("/v1/picture/get", &json!({"url": held})).await.0, StatusCode::OK);
        r.state.set_paused(true);
        assert_eq!(r.authed_raw("/v1/picture/get", &json!({"url": held})).await.0, StatusCode::OK, "held pictures are served while busy");
        let (s, v) = r.authed("/v1/picture/get", &json!({"url": format!("{base}/pic.png?other=1")})).await;
        assert_eq!(s, StatusCode::BAD_GATEWAY, "{v}");
        assert!(v["reason"].as_str().unwrap().contains("paused on the status page"), "{v}");
        assert_eq!(origin.picture_hits.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_picture_over_the_limit_is_refused_while_streaming() {
        let mut limited = Limited { inner: &[0u8; 100][..], seen: 0, limit: 50 };
        let mut sink = Vec::new();
        let e = tokio::io::AsyncReadExt::read_to_end(&mut limited, &mut sink).await.unwrap_err();
        assert!(e.to_string().contains("limit"), "{e}");
    }

    #[tokio::test]
    async fn unpair_wipes_only_the_companions_subfolder_of_the_picture_folder() {
        use crate::household::TempDir;
        let pics = TempDir::new();
        let r = rig_with({
            let p = pics.0.clone();
            move |c| c.picture_dir = Some(p)
        });
        let ours = pics.0.join(crate::store::PICTURE_SUBDIR);
        std::fs::create_dir_all(ours.join("ab")).unwrap();
        std::fs::write(ours.join("ab").join("blob"), b"x").unwrap();
        std::fs::write(pics.0.join("family-photos.jpg"), b"not ours").unwrap();
        std::fs::create_dir_all(pics.0.join("holiday")).unwrap();
        let (s, v) = r.authed("/v1/unpair", &json!({})).await;
        assert_eq!((s, &v["wiped"]), (StatusCode::OK, &json!(true)));
        assert!(!ours.exists(), "the Companion's own subfolder is gone");
        assert!(pics.0.join("family-photos.jpg").exists(), "the operator's own file survives");
        assert!(pics.0.join("holiday").is_dir(), "so does the operator's own folder");
    }

    #[tokio::test]
    async fn with_a_picture_dir_the_store_lives_in_its_subfolder() {
        use crate::household::TempDir;
        let pics = TempDir::new();
        let r = rig_with({
            let p = pics.0.clone();
            move |c| {
                c.picture_dir = Some(p);
                c.picture_store_enabled = true;
            }
        });
        // The test host cannot tell what storage the folder is on, so the capability is off here; the
        // store itself is still opened under the subfolder.
        assert!(pics.0.join(crate::store::PICTURE_SUBDIR).is_dir());
        assert!(r.state.stores.picture.is_some());
        assert!(!pics.0.join("tmp").exists() && !pics.0.join(crate::store::INDEX_FILE).exists(), "nothing is written beside the operator's files");
    }

    #[tokio::test]
    async fn stream_like_picture_urls_are_refused_before_connecting() {
        let (base, origin) = origin().await;
        let r = on();
        for path in ["/live/u/p/1.png", "/seg.ts"] {
            let (s, v) = r.authed("/v1/picture/get", &json!({"url": format!("{base}{path}")})).await;
            assert_eq!(s, StatusCode::BAD_REQUEST, "{path}: {v}");
            let reason = v["reason"].as_str().unwrap();
            assert!(reason.contains("looks like a stream") && !reason.contains("127.0.0.1"), "{reason}");
        }
        assert_eq!(origin.picture_hits.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn a_picture_older_than_90_days_is_fetched_again() {
        let (base, origin) = origin().await;
        let r = on();
        let url = format!("{base}/pic.png");
        let (s, _, _) = r.authed_raw("/v1/picture/get", &json!({"url": url})).await;
        assert_eq!(s, StatusCode::OK);
        let store = r.state.stores.picture.as_ref().unwrap();
        let key = picture_key(&url);
        store.edit_meta(&key, |m| m.stored_at_ms = now_ms() - MAX_PICTURE_AGE_MS - 60_000);
        let (s, _, body) = r.authed_raw("/v1/picture/get", &json!({"url": url})).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(open_stream(&body), vec![0x89u8, b'P', b'N', b'G', 1, 2, 3]);
        assert_eq!(origin.picture_hits.load(Ordering::SeqCst), 2, "a copy past 90 days is not served; it is fetched again");
        assert!(now_ms() - store.meta(&key).unwrap().stored_at_ms < 60_000, "the new copy is dated now");
    }

    #[tokio::test]
    async fn the_age_sweep_drops_pictures_past_90_days() {
        let (base, _origin) = origin().await;
        let r = on();
        let old = format!("{base}/pic.png");
        let fresh = format!("{base}/pic.png?fresh=1");
        for url in [&old, &fresh] {
            let (s, _, _) = r.authed_raw("/v1/picture/get", &json!({"url": url})).await;
            assert_eq!(s, StatusCode::OK);
        }
        let store = r.state.stores.picture.as_ref().unwrap();
        store.edit_meta(&picture_key(&old), |m| m.stored_at_ms = now_ms() - MAX_PICTURE_AGE_MS - 60_000);
        let old_path = store.path_of(&picture_key(&old));
        assert!(old_path.exists());
        assert_eq!(sweep_expired(store, now_ms()).await, 1);
        assert!(store.meta(&picture_key(&old)).is_none(), "the old picture is forgotten");
        assert!(!old_path.exists(), "and its file deleted");
        assert!(store.meta(&picture_key(&fresh)).is_some(), "a fresh picture stays");
    }
}
