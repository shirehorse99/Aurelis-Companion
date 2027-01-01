//! The guide of an aerial, from the household's HDHomeRun tuner: the listings its maker publishes for it, and the
//! broadcaster's own week, heard by holding a tuner that nobody is using on one frequency for up to a minute.
//!
//! Every television did this for itself, each borrowing a tuner every half hour and hearing thirty seconds of it
//! (owner, 1 Jan 2027: "i notice that only two are stored but we have more sources than 2"). It is the same guide for
//! all of them, so it is read here once and for longer, and kept (`guide_pieces.rs`).
//!
//! Nobody is to lose a tuner to this. Nothing is read unless the box says that none is in use and it has more than
//! one, nor when an aerial recording is about to begin; and the tuner goes back at once when somebody takes another.

use crate::guide_store::{describe_err, http_client, one_line};
use crate::stream_relay::at_home;
use crate::ts_tables::Tables;
use serde::Deserialize;
use serde_json::Value;
use std::sync::OnceLock;
use std::time::Duration;
use tokio::time::Instant;

/// The maker's guide for a box that says who it is. `my.hdhomerun.com` refuses what this one answers.
pub const MAKERS_GUIDE: &str = "https://api.hdhomerun.com/api/guide";
const PAGE_TIMEOUT: Duration = Duration::from_secs(8);
const MAX_PAGE: usize = 8 * 1024 * 1024;
const MAX_LISTINGS: usize = 32 * 1024 * 1024;

/// How long a tuner is held.
#[derive(Debug, Clone, Copy)]
pub struct Pace {
    /// The far end of the week comes round slowly: half a minute left parts of it out.
    pub listen: Duration,
    /// Nothing new for this long and it has all come round.
    pub all_heard: Duration,
    /// How often the box is asked whether somebody else has taken a tuner meanwhile.
    pub look_every: Duration,
    /// The box may be silent for this long before the tuner goes back: nobody can be seen to want one meanwhile.
    pub silence: Duration,
    /// Cut short before this it is no guide for the house. Every television listens for as long as this by itself.
    pub enough: Duration,
}

impl Default for Pace {
    fn default() -> Pace {
        let s = Duration::from_secs;
        Pace { listen: s(60), all_heard: s(20), look_every: s(2), silence: s(20), enough: s(30) }
    }
}

/// A multiplex sends megabytes a second. Less than this in all is no reception.
const TOO_LITTLE: usize = 256 * 1024;

/// Why there is nothing, and how long it is before asking again is any use.
#[derive(Debug, Clone, PartialEq)]
pub struct Failure {
    pub why: String,
    pub rest_ms: i64,
    /// Whoever was asked has said no: a television is not to ask it either.
    pub leave_alone: bool,
    /// A television may well be able to, so it is left to them.
    pub theirs: bool,
}

impl Failure {
    pub fn now(why: impl Into<String>) -> Failure {
        Failure { why: why.into(), rest_ms: 0, leave_alone: false, theirs: false }
    }
    /// A tuner was taken, for nothing: it is not taken again for every television that asks next.
    pub fn in_vain(why: impl Into<String>) -> Failure {
        Failure { why: why.into(), rest_ms: 25 * 60_000, leave_alone: false, theirs: false }
    }
    pub fn refused(why: impl Into<String>, rest_ms: i64) -> Failure {
        Failure { why: why.into(), rest_ms, leave_alone: true, theirs: false }
    }
    /// What keeps the Companion from it does not keep a television from it, so nothing old is given out in its place.
    pub fn theirs(self) -> Failure {
        Failure { theirs: true, ..self }
    }
}

/// A tuner on the household's own network. Only its own pages and its own stream are ever asked for.
#[derive(Debug, Clone, PartialEq)]
pub struct Tuner {
    pub host: String,
}

/// What the box says of itself. `auth` opens its maker's guide, and is never printed.
pub struct Box_ {
    pub name: String,
    auth: Option<String>,
}

#[derive(Deserialize)]
struct Discover {
    #[serde(default, rename = "FriendlyName")]
    name: String,
    #[serde(default, rename = "DeviceID")]
    id: String,
    #[serde(default, rename = "DeviceAuth")]
    auth: Option<String>,
    #[serde(default, rename = "LineupURL")]
    lineup: Option<String>,
}

/// Never follows a redirect: a box cannot send the Companion anywhere else.
fn client() -> Result<&'static reqwest::Client, Failure> {
    static CLIENT: OnceLock<Result<reqwest::Client, String>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(4))
                .read_timeout(Duration::from_secs(6))
                .redirect(reqwest::redirect::Policy::none())
                .user_agent(concat!("AurelisCompanion/", env!("CARGO_PKG_VERSION")))
                .build()
                .map_err(|e| format!("the HTTP client could not be built: {e}"))
        })
        .as_ref()
        .map_err(|e| Failure::now(e.clone()))
}

/// The whole of an answer of at most `most` bytes, or its HTTP status.
pub async fn body_of(req: reqwest::RequestBuilder, most: usize) -> Result<Vec<u8>, (Option<u16>, String)> {
    let mut resp = req.send().await.map_err(|e| (None, describe_err(e)))?;
    let code = resp.status();
    if !code.is_success() {
        return Err((Some(code.as_u16()), format!("HTTP {}", code.as_u16())));
    }
    let mut body = Vec::new();
    while let Some(piece) = resp.chunk().await.map_err(|e| (None, describe_err(e)))? {
        if body.len() + piece.len() > most {
            return Err((None, format!("the answer passed {} MB", most >> 20)));
        }
        body.extend_from_slice(&piece);
    }
    Ok(body)
}

impl Tuner {
    pub fn at(host: &str) -> Result<Tuner, String> {
        let host = host.trim();
        // A test's stand-in has one port for both of a tuner's.
        if at_home(host) || (cfg!(test) && host.starts_with("127.0.0.1:")) {
            Ok(Tuner { host: host.to_string() })
        } else {
            Err("a tuner is named by its address on the home network".to_string())
        }
    }

    async fn page(&self, page: &str) -> Result<Vec<u8>, Failure> {
        body_of(client()?.get(format!("http://{}{page}", self.host)).timeout(PAGE_TIMEOUT), MAX_PAGE)
            .await
            .map_err(|(_, why)| Failure::now(format!("the tuner did not answer: {why}")))
    }

    fn stream(&self, frequency: u64) -> String {
        let port = if self.host.contains(':') { "" } else { ":5004" };
        format!("http://{}{port}/auto/ch{frequency}", self.host)
    }

    pub async fn who(&self) -> Result<Box_, Failure> {
        let d: Discover = serde_json::from_slice(&self.page("/discover.json").await?).map_err(|_| Failure::now("what is at that address is not an HDHomeRun tuner"))?;
        if d.id.is_empty() || d.lineup.is_none() {
            return Err(Failure::now("what is at that address is not an HDHomeRun tuner"));
        }
        let name = one_line(d.name.trim(), 60);
        Ok(Box_ { name: if name.is_empty() { "HDHomeRun".to_string() } else { name }, auth: d.auth.filter(|a| !a.trim().is_empty()) })
    }

    /// How many tuners the box has, and how many are in use by anybody, as it says itself.
    async fn in_use(&self) -> Result<(usize, usize), Failure> {
        let tuners: Vec<Value> = serde_json::from_slice(&self.page("/status.json").await?).map_err(|_| Failure::now("the tuner did not say what it is doing"))?;
        let text = |t: &Value, k: &str| t[k].as_str().is_some_and(|s| !s.trim().is_empty());
        // A target, a channel or anything being sent: taken, by whatever app.
        let busy = tuners.iter().filter(|t| text(t, "TargetIP") || text(t, "VctNumber") || t["NetworkRate"].as_f64().is_some_and(|r| r > 0.0)).count();
        Ok((tuners.len(), busy))
    }

    /// The frequency of the first channel in the box's list. Its own scan wrote it down, so nothing is tuned to learn it.
    async fn frequency(&self) -> Result<u64, Failure> {
        let list: Vec<Value> = serde_json::from_slice(&self.page("/lineup.json?tuning").await?).map_err(|_| Failure::now("the tuner's channel list could not be read"))?;
        list.iter().find_map(|c| c["Frequency"].as_u64().filter(|f| *f > 0)).ok_or_else(|| Failure::now("the tuner does not say which frequency its channels are on"))
    }

    /// The maker's listings for this box, as they come.
    pub async fn listings(&self, guide: &str) -> Result<(Box_, Vec<u8>), Failure> {
        let who = self.who().await?;
        let auth = who.auth.as_deref().ok_or_else(|| Failure::now("the tuner has no listings of its maker's to fetch"))?;
        let url = reqwest::Url::parse_with_params(guide, [("DeviceAuth", auth)]).map_err(|_| Failure::now("the maker's guide has no address"))?;
        let client = http_client().map_err(Failure::now)?;
        match body_of(client.get(url).timeout(Duration::from_secs(40)), MAX_LISTINGS).await {
            Ok(body) => Ok((who, body)),
            Err((Some(code @ (401 | 403 | 429)), _)) => Err(Failure::refused(format!("HDHomeRun's guide said no (HTTP {code})"), 3_600_000)),
            Err((_, why)) => Err(Failure::now(format!("HDHomeRun's guide: {why}"))),
        }
    }

    /// The broadcaster's own guide, off the air. `due` says why a tuner may be wanted in a moment, if it may.
    pub async fn listen(&self, due: Option<String>, pace: Pace) -> Result<(Box_, Tables), Failure> {
        let who = self.who().await.map_err(Failure::theirs)?;
        if let Some(why) = due {
            return Err(Failure::now(why));
        }
        match self.in_use().await.map_err(Failure::theirs)? {
            (_, busy) if busy > 0 => return Err(Failure::now("a tuner is in use, and the guide waits until none is")),
            // Held for a minute here, its only tuner would be missed. A television takes it for seconds.
            (0 | 1, _) => return Err(Failure::now("the box has one tuner, and that is kept for watching")),
            _ => {}
        }
        let at = self.stream(self.frequency().await.map_err(Failure::theirs)?);
        let mut stream = tokio::time::timeout(PAGE_TIMEOUT, client()?.get(at).send()).await
            .map_err(|_| Failure::now("the tuner did not begin to send").theirs())?
            .map_err(|e| Failure::now(format!("the tuner did not begin to send: {}", describe_err(e))).theirs())?;
        if !stream.status().is_success() {
            return Err(Failure::now(format!("the tuner would not tune (HTTP {})", stream.status().as_u16())));
        }
        let (mut tables, mut came) = (Tables::default(), 0);
        let (begun, mut news) = (Instant::now(), Instant::now());
        let wanted = self.another_is_taken(pace);
        tokio::pin!(wanted);
        let stopped = loop {
            tokio::select! {
                biased;
                why = &mut wanted => break Some(why),
                _ = tokio::time::sleep_until((begun + pace.listen).min(news + pace.all_heard)) => break None,
                piece = stream.chunk() => match piece {
                    Ok(Some(p)) => {
                        came += p.len();
                        if tables.accept(&p) {
                            news = Instant::now();
                        }
                    }
                    Ok(None) => break Some(Failure::in_vain("the tuner stopped sending").theirs()),
                    Err(e) => break Some(Failure::in_vain(format!("the tuner stopped sending: {}", describe_err(e))).theirs()),
                },
            }
        };
        // Gives the tuner back.
        drop(stream);
        if let Some(why) = stopped {
            let (held, counts) = (begun.elapsed(), begun.elapsed() >= pace.enough && !tables.is_empty());
            println!("aerial guide: {} after {} s and {} KB; {}", why.why, held.as_secs(), came / 1024, if counts { "what was heard by then counts" } else { "too little to be a guide for the house" });
            if !counts {
                return Err(why);
            }
        }
        if came < TOO_LITTLE {
            return Err(Failure::in_vain("the aerial sent next to nothing: there may be no reception"));
        }
        if tables.is_empty() {
            return Err(Failure::refused("the broadcaster sends no guide that can be read", 24 * 3_600_000));
        }
        Ok((who, tables))
    }

    /// Ends when somebody else is using a tuner besides this, or the box has not said for too long.
    async fn another_is_taken(&self, pace: Pace) -> Failure {
        let mut said = Instant::now();
        loop {
            tokio::time::sleep(pace.look_every).await;
            match self.in_use().await {
                Ok((_, busy)) if busy > 1 => return Failure::now("somebody wanted a tuner"),
                Ok(_) => said = Instant::now(),
                Err(f) if said.elapsed() >= pace.silence => {
                    return Failure::in_vain(format!("the box did not say for {} s whether anybody wanted a tuner: {}", said.elapsed().as_secs(), f.why)).theirs();
                }
                Err(_) => {}
            }
        }
    }
}
