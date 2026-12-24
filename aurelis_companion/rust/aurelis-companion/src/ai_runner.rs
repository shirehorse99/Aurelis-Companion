//! The AI job runner: makes the provider calls televisions handed over, by the rules
//! `AiChatClient` follows on the box (CLAUDE.md, "Free AI always, paid last resort").
//!
//! * Attempts are walked in the television's order (it already put the most generous free
//!   provider first). One HTTP call at a time, each with a 60 s limit.
//! * A busy or timed-out provider (`FailureClass::Retry`) rests, for **every** job and not only the
//!   one that met it: 30 s, 60 s, 2 min … (at most 15 min), or as long as the provider itself says.
//!   One that kept us the whole minute rests from 3 min to 30. The walk goes on to the next free
//!   provider. On 24 Dec 2026 each piece found out for itself, a minute at a time, that OpenRouter
//!   was not answering, and 55 pieces stood in the queue.
//! * Pieces take turns: one that was asked and not answered goes to the back, behind everything that
//!   was waiting by then and ahead of everything handed over later, so nothing waits for the queue to
//!   run dry. (It used to: new work kept a pass from ending, and a piece due again at 19:00 had not
//!   been asked at 21:32.) A piece at its press goes to the front at once.
//! * A job with no other free provider awake may ask a resting one that works again within three
//!   minutes: a rest spares the queue a minute somebody else can use, and there is nobody else.
//! * Before anything is paid for, a job waits once for a resting free provider and asks it again.
//! * Out of credit (402, exhausted 429) or a refused key (401/403) parks that provider and key for
//!   six hours, for every job; the walk moves on.
//! * A paid attempt is sent only when the job allows paying **and** its free-slot wait (at least
//!   3 h, from the television's `dueAtMs`) has passed. The Companion never widens what a job allowed.
//! * Any 2xx answers the job with the provider's raw body; the television parses it.
//!
//! Keys exist only in memory, opened from the sealed job for the pass. What is recorded for an
//! attempt is the provider's words with every key of the job replaced and then scrubbed; log lines
//! name the provider, label, outcome and HTTP code only.

use crate::ai_failure::{classify, stated_wait_ms, FailureClass};
use crate::ai_jobs::{AttemptOutcome, AttemptRecord, JobHeader, JobResult, JobStore, Outcome, RunnableJob};
use crate::glm_jwt::glm_token;
use crate::guide_store::{describe_err, iso_utc, sha_hex};
use crate::state::{AppState, WallClock};
use serde_json::Value;
use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

/// How often the runner looks for work.
pub const PASS_EVERY: Duration = Duration::from_secs(15);
/// Jev answers in under a second and a page waits 45 s for it, so its checks have a queue of their
/// own. In one queue with the writing they stood behind up to a minute a column, and on 22 Dec 2026
/// nearly every check came back after its page had printed.
pub const CHECKS_EVERY: Duration = Duration::from_secs(2);

/// The two queues: fact checks, and everything that is written.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Lane {
    Checks,
    Writing,
    /// Both in one pass, for tests of a single job.
    #[cfg(test)]
    All,
}

impl Lane {
    fn takes(self, header: &JobHeader) -> bool {
        match self {
            Lane::Checks => header.decision_only,
            Lane::Writing => !header.decision_only,
            #[cfg(test)]
            Lane::All => true,
        }
    }
}
/// The limit on one provider call.
pub const CALL_TIMEOUT: Duration = Duration::from_secs(60);
/// How long a provider out of credit, or refusing its key, is left alone.
pub const PARK_MS: u64 = 6 * 3_600_000;
pub const BACKOFF_FIRST_MS: u64 = 30_000;
pub const BACKOFF_CAP_MS: u64 = 15 * 60_000;
/// A provider that kept us for the whole of [`CALL_TIMEOUT`] and gave nothing costs the queue a
/// minute each time, so it rests longer: three minutes, as on the televisions
/// (`AiChatClient.RATE_LIMIT_COOLDOWN_MS`), doubling to half an hour.
pub const SILENT_FIRST_MS: u64 = 3 * 60_000;
pub const SILENT_CAP_MS: u64 = 30 * 60_000;
/// A provider that has answered within this long is one that works, and its silence a quiet spell.
pub const WORKS_FOR_MS: u64 = 3_600_000;
/// The longest a provider that works is left alone while there is nobody else to ask. A rest spares
/// the queue a minute that somebody else could use; with nobody else, it only makes the queue stand.
pub const ALONE_CAP_MS: u64 = 3 * 60_000;
/// Jev has a queue to itself and a page waits 45 s for it, so its rests are short.
pub const CHECKS_REST_FIRST_MS: u64 = 5_000;
pub const CHECKS_REST_CAP_MS: u64 = 2 * 60_000;
/// The shortest rest, whatever a provider says: a pass never asks one twice in the same instant.
const REST_LEAST_MS: u64 = 1_000;
/// A pass hands back to its loop after this long, between jobs, so that the activity list, a new
/// pairing and the switches are looked at however much is waiting. The next pass starts at once.
pub const PASS_LONGEST_MS: u64 = 60_000;
/// The largest provider reply kept (a chat answer is kilobytes; this is a guard).
pub const MAX_REPLY_BYTES: usize = 4 * 1024 * 1024;
const KEY_REMOVED: &str = "[key removed]";

/// What one HTTP call came back with. `http_code` is `None` when no reply arrived at all.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SendOutcome {
    pub http_code: Option<u16>,
    pub body: String,
    pub timed_out: bool,
    /// The provider's `Retry-After`, in milliseconds, when it sent one in seconds.
    pub retry_after_ms: Option<u64>,
    /// The reply was larger than [`MAX_REPLY_BYTES`] and was not read; `body` says so. Asking
    /// again would bring the same reply, so the attempt fails.
    pub oversized: bool,
}

/// Makes one provider call. Production uses [`ReqwestSender`]; tests use a fake.
pub trait Sender: Send + Sync {
    fn send(&self, url: &str, headers: &[(String, String)], body: &str, timeout: Duration) -> impl Future<Output = SendOutcome> + Send;
}

/// Whether the household already holds an answer for a job's cache key: asked before any paid
/// attempt, so a question answered elsewhere in the house is never bought again.
pub trait HouseAnswers: Send + Sync {
    fn holds(&self, cache_key: &str) -> impl Future<Output = bool> + Send;
}

/// The Companion's own AI store, keyed exactly as televisions offer their answers
/// (`CompanionAiLookup.offer`: the outbound key, which is the job's `cacheKey`).
impl HouseAnswers for crate::store::BlobStore {
    async fn holds(&self, cache_key: &str) -> bool {
        match crate::ai_store::get(self, cache_key).await {
            Ok(Some((v, _))) => match v {
                Value::Null => false,
                Value::String(s) => !s.trim().is_empty(),
                _ => true,
            },
            _ => false,
        }
    }
}

/// No household store to ask (tests of the walk alone).
#[cfg(test)]
pub struct NoHouse;

#[cfg(test)]
impl HouseAnswers for NoHouse {
    async fn holds(&self, _cache_key: &str) -> bool {
        false
    }
}

/// The reason a job ends when, at its paid step, the household already holds its answer.
pub const ANSWERED_ELSEWHERE: &str = "answered elsewhere in the house: the Companion's AI store already holds this answer, so no paid provider was asked";

/// The real thing: rustls, no redirects (an auth header must never follow a provider elsewhere).
pub struct ReqwestSender {
    client: reqwest::Client,
}

impl ReqwestSender {
    pub fn new() -> Result<ReqwestSender, String> {
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(concat!("AurelisCompanion/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| format!("the HTTP client could not be built: {e}"))?;
        Ok(ReqwestSender { client })
    }
}

impl Sender for ReqwestSender {
    async fn send(&self, url: &str, headers: &[(String, String)], body: &str, timeout: Duration) -> SendOutcome {
        let mut req = self.client.post(url).timeout(timeout).body(body.to_string());
        for (k, v) in headers {
            req = req.header(k.as_str(), v.as_str());
        }
        let resp = match req.send().await {
            Ok(r) => r,
            Err(e) => {
                let timed_out = e.is_timeout();
                let body = if timed_out { format!("no reply within {} s", timeout.as_secs()) } else { format!("could not reach the provider: {}", describe_err(e)) };
                return SendOutcome { http_code: None, body, timed_out, ..Default::default() };
            }
        };
        let code = resp.status().as_u16();
        let retry_after_ms = resp
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<u64>().ok())
            .map(|secs| secs.saturating_mul(1000));
        let too_large = |n: String| SendOutcome {
            http_code: Some(code),
            body: format!("the reply was {n} bytes; the largest kept is {MAX_REPLY_BYTES}"),
            timed_out: false,
            retry_after_ms,
            oversized: true,
        };
        // Refused before reading when the provider says how big it is; otherwise read in chunks
        // and stop at the limit, so a large body is never held whole.
        if let Some(len) = resp.content_length().filter(|n| *n > MAX_REPLY_BYTES as u64) {
            return too_large(len.to_string());
        }
        let mut resp = resp;
        let mut got: Vec<u8> = Vec::new();
        loop {
            match resp.chunk().await {
                Ok(Some(chunk)) => {
                    if got.len() + chunk.len() > MAX_REPLY_BYTES {
                        return too_large(format!("more than {MAX_REPLY_BYTES}"));
                    }
                    got.extend_from_slice(&chunk);
                }
                Ok(None) => break,
                Err(e) => {
                    let timed_out = e.is_timeout();
                    let body = if timed_out { format!("the reply did not finish within {} s", timeout.as_secs()) } else { format!("the reply was cut off: {}", describe_err(e)) };
                    return SendOutcome { http_code: None, body, timed_out, ..Default::default() };
                }
            }
        }
        SendOutcome { http_code: Some(code), body: String::from_utf8_lossy(&got).into_owned(), timed_out: false, retry_after_ms, oversized: false }
    }
}

/// One provider attempt as the television described it. Held in memory for one pass only.
struct Attempt {
    provider: String,
    model: String,
    /// A missing `free` is read as paid: the Companion never widens what a job allowed.
    free: bool,
    kind: String,
    url: String,
    scheme: String,
    key: String,
    body: String,
}

fn parse_attempts(plain: &[u8]) -> Result<Vec<Attempt>, String> {
    let v: Value = serde_json::from_slice(plain).map_err(|e| format!("the opened job is not valid JSON: {e}"))?;
    let list = v.get("attempts").and_then(Value::as_array).filter(|a| !a.is_empty()).ok_or("the opened job holds no attempts")?;
    let text = |a: &Value, k: &str| a.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let mut out = Vec::with_capacity(list.len());
    for (i, a) in list.iter().enumerate() {
        let auth = a.get("auth").cloned().unwrap_or(Value::Null);
        let attempt = Attempt {
            provider: text(a, "provider"),
            model: text(a, "model"),
            free: a.get("free").and_then(Value::as_bool).unwrap_or(false),
            kind: text(a, "kind"),
            url: text(a, "url"),
            scheme: text(&auth, "scheme"),
            key: text(&auth, "key"),
            body: text(a, "body"),
        };
        if attempt.provider.is_empty() || attempt.url.is_empty() || attempt.key.is_empty() {
            return Err(format!("attempt {i} of the opened job is incomplete"));
        }
        out.push(attempt);
    }
    Ok(out)
}

/// A park is per provider and key, so a rotated key is tried again at once. The key itself is
/// never held here: only its SHA-256.
fn park_key(a: &Attempt) -> String {
    format!("{}:{}", a.provider, sha_hex(&a.key))
}

/// The headers for one call; a GLM token is made now, for the clock at send time.
fn headers_for(a: &Attempt, now_ms: u64) -> Vec<(String, String)> {
    let mut h = vec![("Content-Type".to_string(), "application/json".to_string()), ("Accept-Language".to_string(), "en-US,en".to_string())];
    match a.scheme.as_str() {
        "glm-jwt" => h.push(("Authorization".to_string(), format!("Bearer {}", glm_token(&a.key, now_ms)))),
        "goog-api-key" => h.push(("x-goog-api-key".to_string(), a.key.clone())),
        _ => h.push(("Authorization".to_string(), format!("Bearer {}", a.key))),
    }
    h
}

/// Replaces every key of the job (and each half of an `id.secret` key, and any token made from
/// one) wherever a provider echoed it. The store scrubs again on top of this.
fn without_keys(text: &str, secrets: &[String]) -> String {
    let mut out = text.to_string();
    let mut all: Vec<&str> = secrets.iter().map(String::as_str).filter(|s| s.len() >= 4).collect();
    // Longest first, so a whole key goes before a half of it.
    all.sort_by_key(|s| std::cmp::Reverse(s.len()));
    for s in all {
        if out.contains(s) {
            out = out.replace(s, KEY_REMOVED);
        }
    }
    out
}

fn secrets_of(attempts: &[Attempt]) -> Vec<String> {
    let mut out = Vec::new();
    for a in attempts {
        out.push(a.key.clone());
        if let Some((id, secret)) = a.key.split_once('.') {
            for half in [id, secret] {
                if half.len() >= 8 {
                    out.push(half.to_string());
                }
            }
        }
    }
    out
}

/// `09:30 UTC`.
fn hh_mm(ms: u64) -> String {
    format!("{} UTC", &iso_utc(ms as i64)[11..16])
}

#[derive(Clone, Copy)]
struct Park {
    until_ms: u64,
    why: &'static str,
}

/// A provider that was busy, or did not answer: nobody asks it again before `until_ms`.
#[derive(Clone, Copy)]
struct Rest {
    until_ms: u64,
    /// When it may be asked again by a piece that has no other free provider to ask.
    alone_until_ms: u64,
    /// Failures in a row, for the ladder; an answer ends the count.
    failures: u32,
    http_code: Option<u16>,
    /// It refused at once and named no time, so a piece at its press may knock again before paying.
    may_knock: bool,
}

impl Rest {
    fn why(&self) -> String {
        match self.http_code {
            Some(code) => format!("busy (HTTP {code})"),
            None => "no reply".to_string(),
        }
    }
}

#[derive(Default)]
struct Wait {
    next_try_ms: u64,
    /// When this job last had its turn: it stands behind everything that was waiting by then.
    turn_ms: Option<u64>,
    /// Allowed to pay, it met a resting free provider and waits for the whole of that one rest.
    patient_until_ms: Option<u64>,
    /// Attempts (by index) the provider refused as a request (a plain failure, e.g. a 400 for an
    /// unknown model), with what it said: sending them again would bring the same answer.
    failed: HashMap<usize, String>,
}

/// What the runner remembers between passes, in memory only: parked and resting provider keys and
/// each job's next-try time. A restart forgets them all, so a job is simply tried again at once.
#[derive(Default)]
pub struct RunnerMemory {
    parks: Mutex<HashMap<String, Park>>,
    rests: Mutex<HashMap<String, Rest>>,
    /// When each provider key last answered.
    answers: Mutex<HashMap<String, u64>>,
    waits: Mutex<HashMap<String, Wait>>,
}

impl RunnerMemory {
    fn parks(&self) -> MutexGuard<'_, HashMap<String, Park>> {
        self.parks.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn rests(&self) -> MutexGuard<'_, HashMap<String, Rest>> {
        self.rests.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn answers(&self) -> MutexGuard<'_, HashMap<String, u64>> {
        self.answers.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn waits(&self) -> MutexGuard<'_, HashMap<String, Wait>> {
        self.waits.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn ready(&self, id: &str, now_ms: u64) -> bool {
        self.waits().get(id).map_or(true, |w| now_ms >= w.next_try_ms)
    }

    fn parked(&self, key: &str, now_ms: u64) -> Option<Park> {
        let mut parks = self.parks();
        match parks.get(key).copied() {
            Some(p) if now_ms < p.until_ms => Some(p),
            Some(_) => {
                parks.remove(key);
                None
            }
            None => None,
        }
    }

    fn park(&self, key: String, until_ms: u64, why: &'static str) {
        self.parks().insert(key, Park { until_ms, why });
    }

    /// The rest this provider is taking, if it is not over.
    fn resting(&self, key: &str, now_ms: u64) -> Option<Rest> {
        self.rests().get(key).copied().filter(|r| now_ms < r.until_ms)
    }

    /// Lays a provider off for everybody: as long as it asked for itself, or the next step of the
    /// ladder for how it failed.
    fn rest(&self, key: &str, now_ms: u64, http_code: Option<u16>, silent: bool, checks: bool, asked_for_ms: Option<u64>) -> Rest {
        let mut rests = self.rests();
        let failures = rests.get(key).map_or(0, |r| r.failures).saturating_add(1);
        let (first, cap) = match (checks, silent) {
            (true, _) => (CHECKS_REST_FIRST_MS, CHECKS_REST_CAP_MS),
            (false, true) => (SILENT_FIRST_MS, SILENT_CAP_MS),
            (false, false) => (BACKOFF_FIRST_MS, BACKOFF_CAP_MS),
        };
        let ladder = first.saturating_mul(1u64 << (failures - 1).min(20)).min(cap);
        let length = asked_for_ms.map_or(ladder, |ms| ms.min(PARK_MS)).max(REST_LEAST_MS);
        let works = self.answers().get(key).is_some_and(|at| now_ms.saturating_sub(*at) < WORKS_FOR_MS);
        let alone = if works && asked_for_ms.is_none() {
            length.min(BACKOFF_FIRST_MS.saturating_mul(1u64 << (failures - 1).min(20)).min(ALONE_CAP_MS))
        } else {
            length
        };
        let rest = Rest { until_ms: now_ms + length, alone_until_ms: now_ms + alone, failures, http_code, may_knock: !silent && asked_for_ms.is_none() };
        rests.insert(key.to_string(), rest);
        rest
    }

    /// It answered: the next failure is a first one again.
    fn awake(&self, key: &str, now_ms: u64) {
        self.rests().remove(key);
        self.answered(key, now_ms);
    }

    /// It is known to have answered at `at_ms`.
    fn answered(&self, key: &str, at_ms: u64) {
        let mut answers = self.answers();
        let last = answers.entry(key.to_string()).or_default();
        *last = at_ms.max(*last);
    }

    /// Whether a job that may pay still waits for a free provider that is only resting: for the whole
    /// of the first such rest it meets (`until_ms`), however often the provider is tried meanwhile.
    fn is_patient(&self, id: &str, now_ms: u64, until_ms: u64) -> bool {
        now_ms < *self.waits().entry(id.to_string()).or_default().patient_until_ms.get_or_insert(until_ms)
    }

    fn turn(&self, id: &str) -> Option<u64> {
        self.waits().get(id).and_then(|w| w.turn_ms)
    }

    fn failed_earlier(&self, id: &str, index: usize) -> Option<String> {
        self.waits().get(id).and_then(|w| w.failed.get(&index).cloned())
    }

    fn remember_failed(&self, id: &str, index: usize, said: &str) {
        self.waits().entry(id.to_string()).or_default().failed.insert(index, said.to_string());
    }

    /// The job waits until `at_ms`. It has had its turn if somebody was `asked`; one that nobody could
    /// be asked for keeps its place, so what is tried next is another piece and not the last one again.
    fn wait_until(&self, id: &str, now_ms: u64, at_ms: u64, asked: bool) -> u64 {
        let mut waits = self.waits();
        let w = waits.entry(id.to_string()).or_default();
        if asked {
            w.turn_ms = Some(now_ms);
        }
        w.next_try_ms = at_ms.max(now_ms + REST_LEAST_MS);
        w.next_try_ms
    }

    /// The job is at its press: looked at in this pass, whatever it was waiting for.
    fn hurry(&self, id: &str) {
        if let Some(w) = self.waits().get_mut(id) {
            w.next_try_ms = 0;
        }
    }

    fn forget(&self, id: &str) {
        self.waits().remove(id);
    }

    /// Unpair or a new household: nothing remembered about the old one applies.
    pub fn clear(&self) {
        self.parks().clear();
        self.rests().clear();
        self.answers().clear();
        self.waits().clear();
    }
}

/// What one pass did.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct RunReport {
    pub taken: usize,
    pub sent: usize,
    pub answered: usize,
    pub failed: usize,
    pub expired: usize,
    pub waiting: usize,
    /// The pass stopped for its length with work still ready: the next one starts at once.
    pub more: bool,
    activity: Vec<(i64, String)>,
}

impl RunReport {
    fn note(&mut self, clock: &WallClock, line: String) {
        log(line.clone());
        self.activity.push((clock(), line));
    }
}

fn now_of(clock: &WallClock) -> u64 {
    clock().max(0) as u64
}

fn log_line(provider: &str, label: &str, outcome: &str, code: Option<u16>) -> String {
    let code = code.map(|c| c.to_string()).unwrap_or_else(|| "none".to_string());
    format!("ai runner: {provider} for '{label}': {outcome} (HTTP {code})")
}

/// The most output a provider accepts in `max_tokens`. The television builds each attempt with
/// 8,192 tokens of headroom on top of its own budget (`AiChatClient.companionBudget`), and a
/// provider with a smaller limit refuses the whole request rather than writing less. Cohere's
/// Command A writes at most 8,000 (17 Dec 2026: every Cohere attempt came back HTTP 400).
const MAX_OUTPUT_TOKENS: &[(&str, u64)] = &[("cohere", 8_000)];

/// The request body as this provider will take it: `max_tokens` lowered to its limit, nothing
/// else touched. A body that is not JSON, or has no `max_tokens`, is sent as it came.
fn fit_to_provider(provider: &str, body: &str) -> String {
    let Some(&(_, limit)) = MAX_OUTPUT_TOKENS.iter().find(|(p, _)| *p == provider) else { return body.to_string() };
    let Ok(mut v) = serde_json::from_str::<serde_json::Value>(body) else { return body.to_string() };
    match v.get("max_tokens").and_then(|m| m.as_u64()) {
        Some(asked) if asked > limit => {
            v["max_tokens"] = serde_json::json!(limit);
            v.to_string()
        }
        _ => body.to_string(),
    }
}

/// The first 200 characters of the runner's own no-reply reason (timeout, DNS, connect), on one
/// line. Never a provider's words: those stay on the status page and in the job's record.
fn short_reason(said: &str) -> String {
    said.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(200).collect()
}

/// Every line the runner prints goes through here: provider, label, outcome and HTTP code, or a
/// fixed sentence of the runner's own — never a provider's words. Tests read what was printed.
fn log(line: String) {
    #[cfg(test)]
    tests::LOGGED.lock().unwrap_or_else(|e| e.into_inner()).push(line.clone());
    println!("{line}");
}

/// One pass over the runnable jobs, in turn, one call at a time. (Production
/// passes go through [`run_once_while`], which also stops for a pause.)
#[cfg(test)]
pub async fn run_once<S: Sender>(memory: &RunnerMemory, store: &JobStore, secret: &[u8; 32], sender: &S, clock: &WallClock) -> RunReport {
    run_once_while(memory, store, secret, sender, &NoHouse, clock, Lane::All, || true).await
}

/// As [`run_once`], over the jobs of one `lane`, asking `go` before each job: a pause (or the runner switched off) stops the
/// pass between jobs rather than at the next one. A job whose wait ends while the pass runs is
/// taken again in its turn; what bounds a pass is [`PASS_LONGEST_MS`], never the queue running dry.
#[allow(clippy::too_many_arguments)]
pub async fn run_once_while<S: Sender, H: HouseAnswers>(memory: &RunnerMemory, store: &JobStore, secret: &[u8; 32], sender: &S, house: &H, clock: &WallClock, lane: Lane, go: impl Fn() -> bool) -> RunReport {
    let mut report = RunReport::default();
    let began = now_of(clock);
    while go() {
        let now = now_of(clock);
        if report.taken > 0 && now.saturating_sub(began) >= PASS_LONGEST_MS {
            report.more = true;
            break;
        }
        if lane != Lane::Checks {
            store.take_hurried().iter().for_each(|id| memory.hurry(id));
        }
        let Some(job) = store.next_runnable_where(now, |id, header| lane.takes(header) && memory.ready(id, now), |id| memory.turn(id)) else { break };
        report.taken += 1;
        run_job(memory, store, secret, sender, house, clock, job, &mut report).await;
    }
    report
}

fn earliest(slot: &mut Option<(u64, String)>, at: u64, why: String) {
    if slot.as_ref().map_or(true, |(t, _)| at < *t) {
        *slot = Some((at, why));
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_job<S: Sender, H: HouseAnswers>(memory: &RunnerMemory, store: &JobStore, secret: &[u8; 32], sender: &S, house: &H, clock: &WallClock, job: RunnableJob, report: &mut RunReport) {
    let id = job.id.clone();
    let header: JobHeader = job.header.clone();
    let label = header.label.clone();
    // `logged` is what may be printed: the provider, outcome and code, or a fixed sentence of our
    // own. `why` (the provider's words) goes only to the store, which scrubs it.
    let fail = |report: &mut RunReport, why: String, logged: String| {
        report.note(clock, logged);
        store.finish(&id, Outcome::Failed(why));
        memory.forget(&id);
        report.failed += 1;
    };
    let Some(plain) = job.open(secret) else {
        let why = "the sealed job could not be opened with this household's secret".to_string();
        return fail(report, why.clone(), format!("ai runner: job '{label}' failed: {why}"));
    };
    let attempts = match parse_attempts(&plain) {
        Ok(a) => a,
        Err(why) => return fail(report, why, format!("ai runner: job '{label}' failed: the opened job could not be read")),
    };
    drop(plain);
    let secrets = secrets_of(&attempts);
    let paid_from = header.due_at_ms.saturating_add(header.free_slot_wait_ms);
    let before_expiry = |t: u64| header.expires_at_ms == 0 || t < header.expires_at_ms;
    // What the last provider asked said, and who it was (for the log).
    let mut last_reason: Option<String> = None;
    let mut last_heard: (String, Option<u16>) = (String::new(), None);
    // The earliest time a skipped attempt could be sent (a park ends, the paid wait is over), and why.
    let mut wake: Option<(u64, String)> = None;
    let mut paid_not_allowed = false;
    let mut paid_wait_past_expiry = false;
    // The earliest a resting provider may be asked again; and, among the free ones, whether there is one.
    let mut rested: Option<(u64, String)> = None;
    let mut free_resting: Option<u64> = None;
    let mut asked = false;
    // No free provider is awake for this piece, so asking one that works costs nobody anything. (A page
    // is waiting for a piece at its press, which does not spend another minute on a quiet one.)
    let started = now_of(clock);
    let alone = !header.pay_now
        && !attempts.iter().enumerate().any(|(i, a)| {
            let pk = park_key(a);
            a.free && memory.parked(&pk, started).is_none() && memory.resting(&pk, started).is_none() && memory.failed_earlier(&id, i).is_none()
        });

    for (index, a) in attempts.iter().enumerate() {
        let now = now_of(clock);
        if header.expires_at_ms > 0 && now >= header.expires_at_ms {
            let why = match &last_reason {
                Some(r) => format!("expired before it could be answered (last: {r})"),
                None => "expired before it could be answered".to_string(),
            };
            report.note(clock, log_line(&a.provider, &label, "expired", None));
            store.finish(&id, Outcome::Expired(why));
            memory.forget(&id);
            report.expired += 1;
            return;
        }
        let record = |outcome: AttemptOutcome, http_code: Option<u16>, detail: Option<String>| {
            let detail = detail.map(|d| without_keys(&d, &secrets));
            store.record_attempt(&id, AttemptRecord { provider: a.provider.clone(), free: a.free, at_ms: now, outcome, http_code, detail });
        };
        let pk = park_key(a);
        if let Some(p) = memory.parked(&pk, now) {
            let why = format!("parked until {} ({})", hh_mm(p.until_ms), p.why);
            record(AttemptOutcome::Skipped, None, Some(why.clone()));
            last_reason = Some(format!("{}: {why}", a.provider));
            if before_expiry(p.until_ms) {
                earliest(&mut wake, p.until_ms, format!("waiting for {}: {why}", a.provider));
            }
            continue;
        }
        if let Some(said) = memory.failed_earlier(&id, index) {
            record(AttemptOutcome::Skipped, None, Some(format!("failed earlier: {said}")));
            last_reason = Some(format!("{}: {said}", a.provider));
            continue;
        }
        if !a.free && !header.paid_allowed {
            record(AttemptOutcome::Skipped, None, Some("this job does not allow a paid provider".to_string()));
            paid_not_allowed = true;
            continue;
        }
        // When this piece may ask a resting provider again. A paid one always rests in full.
        let rest_over = |rest: &Rest| if a.free && !header.pay_now { rest.alone_until_ms } else { rest.until_ms };
        // Busy a moment ago, for this piece or another: not asked, and not worth a line in the record.
        if let Some(rest) = memory.resting(&pk, now).filter(|rest| !(header.pay_now && rest.may_knock) && !(alone && now >= rest_over(rest))) {
            if a.free {
                free_resting = Some(free_resting.map_or(rest.until_ms, |t| t.min(rest.until_ms)));
            }
            earliest(&mut rested, rest_over(&rest), format!("{}: {}", a.provider, rest.why()));
            continue;
        }
        if !a.free {
            if now < paid_from {
                let why = format!("waiting for a free provider until {}", hh_mm(paid_from));
                if free_resting.is_none() {
                    record(AttemptOutcome::Skipped, None, Some(why.clone()));
                }
                if before_expiry(paid_from) {
                    earliest(&mut wake, paid_from, why);
                } else {
                    paid_wait_past_expiry = true;
                }
                continue;
            }
            // Patience before money: a free provider that is only resting is waited for, one rest long.
            if free_resting.is_some_and(|until| !header.pay_now && memory.is_patient(&id, now, until)) {
                continue;
            }
            // Never buy what the house already holds: another television (or an earlier answer)
            // may have put it in the AI store since this job was handed over.
            if house.holds(&header.cache_key).await {
                record(AttemptOutcome::Skipped, None, Some(ANSWERED_ELSEWHERE.to_string()));
                report.note(clock, format!("ai runner: job '{label}' answered elsewhere in the house; no paid call"));
                store.finish(&id, Outcome::Failed(ANSWERED_ELSEWHERE.to_string()));
                memory.forget(&id);
                report.failed += 1;
                return;
            }
        }

        let headers = headers_for(a, now);
        let mut call_secrets = secrets.clone();
        call_secrets.extend(headers.iter().filter(|(k, _)| k == "Authorization").map(|(_, v)| v.trim_start_matches("Bearer ").to_string()));
        let body = fit_to_provider(&a.provider, &a.body);
        let out = sender.send(&a.url, &headers, &body, CALL_TIMEOUT).await;
        drop(headers);
        report.sent += 1;
        asked = true;
        let at = now_of(clock);
        last_heard = (a.provider.clone(), out.http_code);

        if let (Some(code @ 200..=299), false) = (out.http_code, out.oversized) {
            memory.awake(&pk, at);
            report.note(clock, log_line(&a.provider, &label, "answered", Some(code)));
            record(AttemptOutcome::Answered, Some(code), None);
            store.finish(&id, Outcome::Done(JobResult { provider: a.provider.clone(), model: a.model.clone(), kind: a.kind.clone(), http_code: code, body: out.body, answered_at_ms: at }));
            memory.forget(&id);
            report.answered += 1;
            return;
        }

        let words = without_keys(&out.body, &call_secrets);
        let said = match out.http_code {
            Some(code) => format!("HTTP {code}: {words}"),
            None => words,
        };
        // Ruling R6: no reply at all (DNS, connect, reset, timeout) is asked again with back-off;
        // a reply too large to keep fails, since asking again brings the same reply.
        let class = if out.oversized {
            FailureClass::Failed
        } else if out.http_code.is_none() {
            FailureClass::Retry
        } else {
            classify(out.http_code, &out.body, out.timed_out)
        };
        match class {
            FailureClass::Retry => {
                report.note(clock, log_line(&a.provider, &label, "busy", out.http_code));
                if out.http_code.is_none() {
                    // No reply: these are the runner's own words (timeout, DNS, connect), so print them.
                    report.note(clock, format!("ai runner: {} gave no reply: {}", a.provider, short_reason(&said)));
                }
                record(AttemptOutcome::Retry, out.http_code, Some(said.clone()));
                last_reason = Some(format!("{}: {said}", a.provider));
                // It rests for the whole queue, and the walk goes on: a free provider below costs
                // nothing (owner, 16 Dec 2026), and a paid one asks above whether to wait first.
                let asked_for = out.retry_after_ms.or_else(|| stated_wait_ms(&out.body));
                // The jobs remember who answered across a restart, which this memory does not.
                if let Some(t) = store.last_answer(&a.provider) {
                    memory.answered(&pk, t);
                }
                let rest = memory.rest(&pk, at, out.http_code, out.timed_out, header.decision_only, asked_for);
                if a.free {
                    free_resting = Some(free_resting.map_or(rest.until_ms, |t| t.min(rest.until_ms)));
                }
                earliest(&mut rested, rest_over(&rest), format!("{}: {said}", a.provider));
            }
            class @ (FailureClass::Park | FailureClass::AuthPark) => {
                let why = if class == FailureClass::Park { "out of credit" } else { "the key was refused" };
                let until = at + PARK_MS;
                memory.park(pk, until, why);
                report.note(clock, log_line(&a.provider, &label, "parked", out.http_code));
                record(AttemptOutcome::Parked, out.http_code, Some(format!("{said} — parked until {}", hh_mm(until))));
                last_reason = Some(format!("{}: {said}", a.provider));
            }
            FailureClass::Failed => {
                memory.remember_failed(&id, index, &said);
                report.note(clock, log_line(&a.provider, &label, "failed", out.http_code));
                record(AttemptOutcome::Failed, out.http_code, Some(said.clone()));
                last_reason = Some(format!("{}: {said}", a.provider));
            }
        }
    }

    let now = now_of(clock);
    if let Some((again, heard)) = rested {
        // A park may end, or the paid wait be over, before the provider is rested.
        let next = memory.wait_until(&id, now, wake.as_ref().map_or(again, |(t, _)| again.min(*t)), asked);
        store.requeue(&id, &format!("waiting to ask again at {} after {heard}", hh_mm(next)));
        report.waiting += 1;
        return;
    }
    if let Some((t, why)) = wake {
        memory.wait_until(&id, now, t, asked);
        store.requeue(&id, &why);
        report.waiting += 1;
        return;
    }
    let why = last_reason
        .or_else(|| paid_wait_past_expiry.then(|| "still waiting for the three-hour free-slot wait at expiry".to_string()))
        .or_else(|| paid_not_allowed.then(|| "paid providers were not allowed for this job".to_string()))
        .unwrap_or_else(|| "every attempt was skipped".to_string());
    let logged = if last_heard.0.is_empty() { format!("ai runner: job '{label}' failed: no provider could be asked") } else { log_line(&last_heard.0, &label, "failed", last_heard.1) };
    fail(report, why, logged);
}

/// Starts the runner's two queues. Each keeps its own back-offs and parks; Jev shares no provider
/// with the writing.
pub fn spawn(state: Arc<AppState>) {
    spawn_lane(state.clone(), Lane::Writing, PASS_EVERY);
    spawn_lane(state, Lane::Checks, CHECKS_EVERY);
}

/// One queue: a pass every `every` while the card offers the runner, the household is paired
/// and the operator has not paused the Companion (asked again between jobs).
fn spawn_lane(state: Arc<AppState>, lane: Lane, every: Duration) {
    tokio::spawn(async move {
        let sender = match ReqwestSender::new() {
            Ok(s) => s,
            Err(why) => {
                eprintln!("AI runner not started: {why}");
                state.push_job(&format!("AI runner not started: {why}"));
                return;
            }
        };
        let memory = RunnerMemory::default();
        let clock: WallClock = {
            let s = state.clone();
            Arc::new(move || s.wall_ms())
        };
        let allowed = |s: &AppState| s.card().capabilities.ai_runner && !s.is_paused();
        let mut household: Option<String> = None;
        let mut more = false;
        let mut tick = tokio::time::interval(every);
        // A pass that ran long (a minute per slow provider) is followed by a full interval, not a burst.
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            // A pass that stopped for its length has work waiting: no pause between the two.
            if !std::mem::take(&mut more) {
                tick.tick().await;
            }
            if !allowed(&state) {
                continue;
            }
            let Some(secret) = state.auth.household_secret() else {
                continue;
            };
            let fingerprint = crate::household::fingerprint(&secret);
            if household.as_deref() != Some(fingerprint.as_str()) {
                memory.clear();
                household = Some(fingerprint);
            }
            let report = run_once_while(&memory, &state.ai_jobs, &secret, &sender, &state.stores.ai, &clock, lane, || allowed(&state)).await;
            more = report.more;
            for (at, line) in report.activity {
                state.push_job_at(at, &line);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai_jobs::{parse_job, JobState};
    use crate::household::{Household, TempDir};
    use crate::state::{test_config, test_state};
    use companion_protocol::seal;
    use serde_json::json;
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicI64, Ordering};

    const SECRET: [u8; 32] = [7u8; 32];
    const T0: i64 = 1_800_000_000_000;
    const FREE_KEY: &str = "gsk-free-key-that-must-never-be-printed";
    const OTHER_FREE_KEY: &str = "sk-or-second-free-key-never-printed";
    const PAID_KEY: &str = "sk-paid-key-that-must-never-be-printed";
    const GLM_KEY: &str = "glmid1234.glmsecretabcdefgh";
    const GROQ: &str = "https://api.groq.example/openai/v1/chat/completions";
    const ROUTER: &str = "https://openrouter.example/api/v1/chat/completions";
    const PAID: &str = "https://api.paid.example/v1/chat/completions";
    const GLM: &str = "https://open.bigmodel.example/api/paas/v4/chat/completions";
    const HOUR: i64 = 3_600_000;

    /// Every line the runner printed, from every test (they run in parallel, so a test looks for
    /// its own lines and asserts what must be true of all of them).
    pub static LOGGED: Mutex<Vec<String>> = Mutex::new(Vec::new());

    #[derive(Debug, Clone)]
    struct Call {
        url: String,
        headers: Vec<(String, String)>,
        body: String,
        at_ms: i64,
    }

    /// Replies from a script, per URL; an unscripted URL gets a 400 so a test notices.
    struct FakeSender {
        now: Arc<AtomicI64>,
        replies: Mutex<HashMap<String, VecDeque<SendOutcome>>>,
        calls: Mutex<Vec<Call>>,
        /// Moves the clock on by this much during every call (a slow provider).
        each_call_takes_ms: AtomicI64,
        /// Providers that answer in five seconds, but for these spells (from, until) when they keep us
        /// for the whole minute and give nothing.
        spells: Mutex<HashMap<String, Vec<(i64, i64)>>>,
    }

    impl FakeSender {
        fn new(now: Arc<AtomicI64>) -> FakeSender {
            FakeSender { now, replies: Mutex::new(HashMap::new()), calls: Mutex::new(Vec::new()), each_call_takes_ms: AtomicI64::new(0), spells: Mutex::new(HashMap::new()) }
        }
        fn reply(&self, url: &str, code: u16, body: &str) {
            self.replies.lock().unwrap().entry(url.to_string()).or_default().push_back(SendOutcome { http_code: Some(code), body: body.to_string(), ..Default::default() });
        }
        /// The provider keeps us for the whole minute and gives nothing.
        fn silent(&self, url: &str) {
            self.replies.lock().unwrap().entry(url.to_string()).or_default().push_back(SendOutcome { http_code: None, body: "no reply within 60 s".into(), timed_out: true, ..Default::default() });
        }
        /// It answers whatever it is sent, but for these spells.
        fn answers_but_for(&self, url: &str, spells: &[(i64, i64)]) {
            self.spells.lock().unwrap().insert(url.to_string(), spells.to_vec());
        }
        fn calls(&self) -> Vec<Call> {
            self.calls.lock().unwrap().clone()
        }
        fn calls_to(&self, url: &str) -> usize {
            self.calls().iter().filter(|c| c.url == url).count()
        }
    }

    impl Sender for FakeSender {
        async fn send(&self, url: &str, headers: &[(String, String)], body: &str, timeout: Duration) -> SendOutcome {
            assert_eq!(timeout, CALL_TIMEOUT);
            self.calls.lock().unwrap().push(Call { url: url.into(), headers: headers.to_vec(), body: body.into(), at_ms: self.now.load(Ordering::SeqCst) });
            if let Some(spells) = self.spells.lock().unwrap().get(url) {
                let at = self.now.load(Ordering::SeqCst);
                let silent = spells.iter().any(|(from, until)| (*from..*until).contains(&at));
                self.now.fetch_add(if silent { 60_000 } else { 5_000 }, Ordering::SeqCst);
                return if silent {
                    SendOutcome { http_code: None, body: "no reply within 60 s".into(), timed_out: true, ..Default::default() }
                } else {
                    SendOutcome { http_code: Some(200), body: "{}".into(), ..Default::default() }
                };
            }
            self.now.fetch_add(self.each_call_takes_ms.load(Ordering::SeqCst), Ordering::SeqCst);
            self.replies
                .lock()
                .unwrap()
                .get_mut(url)
                .and_then(VecDeque::pop_front)
                .unwrap_or(SendOutcome { http_code: Some(400), body: format!("unscripted call to {url}"), ..Default::default() })
        }
    }

    struct Rig {
        _dir: TempDir,
        store: JobStore,
        now: Arc<AtomicI64>,
        clock: WallClock,
        sender: FakeSender,
        memory: RunnerMemory,
    }

    fn rig() -> Rig {
        let dir = TempDir::new();
        let now = Arc::new(AtomicI64::new(T0));
        let clock: WallClock = {
            let n = now.clone();
            Arc::new(move || n.load(Ordering::SeqCst))
        };
        let store = JobStore::open(&dir.0, clock.clone());
        Rig { _dir: dir, store, sender: FakeSender::new(now.clone()), now, clock, memory: RunnerMemory::default() }
    }

    fn attempt(provider: &str, url: &str, free: bool, scheme: &str, key: &str) -> Value {
        json!({"provider":provider,"model":"m-1","free":free,"kind":"openai","url":url,
               "auth":{"scheme":scheme,"key":key},"body":format!("{{\"provider\":\"{provider}\"}}")})
    }

    fn job(paid_allowed: bool, attempts: Vec<Value>) -> Value {
        json!({"cacheKey":"out:v2:week-ahead:2026-11-18","label":"week-ahead","dueAtMs":T0,"expiresAtMs":T0 + 24 * HOUR,
               "paidAllowed":paid_allowed,"freeSlotWaitMs":10_800_000,"attempts":attempts})
    }

    impl Rig {
        fn submit(&self, job: &Value) -> String {
            submit_to(&self.store, job)
        }
        fn advance(&self, ms: i64) {
            self.now.fetch_add(ms, Ordering::SeqCst);
        }
        async fn pass(&self) -> RunReport {
            run_once(&self.memory, &self.store, &SECRET, &self.sender, &self.clock).await
        }
    }

    fn submit_to(store: &JobStore, job: &Value) -> String {
        let plain = job.to_string().into_bytes();
        let header = parse_job(&plain).expect("valid job");
        store.submit(seal::seal(&plain, &SECRET), &header).expect("kept").id
    }

    fn outcomes(store: &JobStore, id: &str) -> Vec<(String, AttemptOutcome, Option<u16>)> {
        store.get(id).unwrap().attempts.iter().map(|a| (a.provider.clone(), a.outcome, a.http_code)).collect()
    }

    fn header<'a>(call: &'a Call, name: &str) -> Option<&'a str> {
        call.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }

    /// A check used to wait for every column ahead of it.
    #[tokio::test]
    async fn a_fact_check_does_not_stand_in_the_writers_queue() {
        let r = rig();
        let column = r.submit(&job(false, vec![attempt("groq", GROQ, true, "bearer", "k")]));
        let mut check = job(true, vec![attempt("jev", "https://api.typesafe.ai/v1/systemone", false, "bearer", "k")]);
        check["cacheKey"] = json!("jev:press:1");
        check["freeSlotWaitMs"] = json!(0);
        check["attempts"][0]["kind"] = json!("jev");
        let check = r.submit(&check);
        r.sender.reply("https://api.typesafe.ai/v1/systemone", 200, r#"{"answers":{"s1":{"type":"noul","noul":0.9}}}"#);
        r.sender.reply(GROQ, 200, r#"{"choices":[{"message":{"content":"A column."}}]}"#);

        let pass = |lane| run_once_while(&r.memory, &r.store, &SECRET, &r.sender, &NoHouse, &r.clock, lane, || true);
        assert_eq!(pass(Lane::Checks).await.taken, 1);
        assert_eq!(r.store.get(&check).unwrap().state, JobState::Done);
        assert_eq!(r.store.get(&column).unwrap().state, JobState::Queued, "the writing is the other queue's");
        assert_eq!(pass(Lane::Writing).await.taken, 1);
        assert_eq!(r.store.get(&column).unwrap().state, JobState::Done);
    }

    #[tokio::test]
    async fn free_attempt_answers_and_job_is_done() {
        let r = rig();
        let id = r.submit(&job(true, vec![attempt("groq", GROQ, true, "bearer", FREE_KEY), attempt("paid", PAID, false, "bearer", PAID_KEY)]));
        let raw = r#"{"choices":[{"message":{"content":"Hello"}}],"usage":{"total_tokens":9}}"#;
        r.sender.reply(GROQ, 200, raw);
        let report = r.pass().await;
        assert_eq!((report.taken, report.sent, report.answered), (1, 1, 1));
        let s = r.store.get(&id).unwrap();
        assert_eq!(s.state, JobState::Done);
        let result = s.result.expect("result");
        assert_eq!((result.provider.as_str(), result.model.as_str(), result.kind.as_str(), result.http_code), ("groq", "m-1", "openai", 200));
        assert_eq!(result.body, raw, "the raw body is kept as the provider sent it");
        assert_eq!(outcomes(&r.store, &id), vec![("groq".into(), AttemptOutcome::Answered, Some(200))]);
        let calls = r.sender.calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].body, "{\"provider\":\"groq\"}");
        assert_eq!(header(&calls[0], "Authorization"), Some(format!("Bearer {FREE_KEY}").as_str()));
        assert_eq!(header(&calls[0], "Content-Type"), Some("application/json"));
        assert_eq!(header(&calls[0], "Accept-Language"), Some("en-US,en"));
        // A finished job is not taken again.
        assert_eq!(r.pass().await.taken, 0);
    }

    #[tokio::test]
    async fn a_piece_at_its_press_pays_once_the_free_ones_are_busy() {
        let r = rig();
        let mut j = job(true, vec![attempt("groq", GROQ, true, "bearer", FREE_KEY), attempt("paid", PAID, false, "bearer", PAID_KEY)]);
        let id = r.submit(&j);
        r.sender.reply(GROQ, 503, "overloaded");
        r.pass().await;
        assert_eq!(r.pass().await.taken, 0, "backing off, as an ordinary job does");
        // The television says it is the press.
        j["payNow"] = json!(true);
        assert_eq!(r.submit(&j), id);
        r.sender.reply(GROQ, 503, "overloaded");
        r.sender.reply(PAID, 200, "{\"ok\":1}");
        let report = r.pass().await;
        assert_eq!((report.sent, report.answered), (2, 1), "free first, then paid, in one pass");
        assert_eq!(r.store.get(&id).unwrap().result.unwrap().provider, "paid");
    }

    #[tokio::test]
    async fn busy_free_provider_is_asked_again_before_paid() {
        let r = rig();
        let id = r.submit(&job(true, vec![attempt("groq", GROQ, true, "bearer", FREE_KEY), attempt("paid", PAID, false, "bearer", PAID_KEY)]));
        r.sender.reply(GROQ, 503, "overloaded");
        r.sender.reply(GROQ, 200, "{\"ok\":1}");
        let first = r.pass().await;
        assert_eq!((first.sent, first.waiting), (1, 1));
        assert_eq!(r.store.get(&id).unwrap().state, JobState::Queued);
        // Not before its back-off is up.
        r.advance(29_000);
        assert_eq!(r.pass().await.taken, 0);
        r.advance(1_000);
        let second = r.pass().await;
        assert_eq!(second.answered, 1);
        assert_eq!(r.store.get(&id).unwrap().state, JobState::Done);
        assert_eq!(r.sender.calls_to(GROQ), 2);
        assert_eq!(r.sender.calls_to(PAID), 0, "paid is never sent while a free provider may still answer");
        assert_eq!(outcomes(&r.store, &id), vec![("groq".into(), AttemptOutcome::Retry, Some(503)), ("groq".into(), AttemptOutcome::Answered, Some(200))]);
    }

    #[tokio::test]
    async fn rate_limited_free_provider_goes_straight_down_to_the_next_free_one() {
        let r = rig();
        const OTHER: &str = "https://free-two.example/v1/chat/completions";
        let id = r.submit(&job(false, vec![attempt("groq", GROQ, true, "bearer", FREE_KEY), attempt("other", OTHER, true, "bearer", FREE_KEY)]));
        r.sender.reply(GROQ, 429, "rate limit");
        r.sender.reply(OTHER, 200, "{\"ok\":1}");
        let first = r.pass().await;
        assert_eq!(first.answered, 1, "answered in the same pass, no wait");
        assert_eq!(r.sender.calls_to(GROQ), 1);
        assert_eq!(r.store.get(&id).unwrap().state, JobState::Done);
    }

    #[tokio::test]
    async fn a_free_provider_that_does_not_reply_hands_down_to_the_next_free_one() {
        let r = rig();
        const OTHER: &str = "https://free-two.example/v1/chat/completions";
        let id = r.submit(&job(false, vec![attempt("openrouter", GROQ, true, "bearer", FREE_KEY), attempt("glm", OTHER, true, "bearer", FREE_KEY)]));
        r.sender.replies.lock().unwrap().entry(GROQ.into()).or_default().push_back(SendOutcome { http_code: None, body: "no reply".into(), timed_out: true, ..Default::default() });
        r.sender.reply(OTHER, 200, "{\"ok\":1}");
        assert_eq!(r.pass().await.answered, 1, "answered in the same pass by the free provider below");
        assert_eq!(r.store.get(&id).unwrap().state, JobState::Done);
    }

    #[test]
    fn cohere_is_asked_for_no_more_than_it_can_write() {
        let fitted: serde_json::Value = serde_json::from_str(&fit_to_provider("cohere", r#"{"model":"command-a-03-2025","max_tokens":12288}"#)).unwrap();
        assert_eq!(fitted["max_tokens"], 8_000);
        assert_eq!(fitted["model"], "command-a-03-2025");
        let small = r#"{"max_tokens":4000}"#;
        assert_eq!(fit_to_provider("cohere", small), small, "a budget under the limit is left alone");
        let other = r#"{"max_tokens":12288}"#;
        assert_eq!(fit_to_provider("groq", other), other, "other providers are untouched");
    }

    #[tokio::test]
    async fn back_off_climbs_and_honours_retry_after() {
        let r = rig();
        let id = r.submit(&job(false, vec![attempt("groq", GROQ, true, "bearer", FREE_KEY)]));
        r.sender.replies.lock().unwrap().entry(GROQ.into()).or_default().push_back(SendOutcome { http_code: Some(429), body: "slow down".into(), retry_after_ms: Some(120_000), ..Default::default() });
        r.pass().await;
        r.advance(119_000);
        assert_eq!(r.pass().await.taken, 0, "Retry-After is honoured");
        r.advance(1_000);
        r.sender.replies.lock().unwrap().entry(GROQ.into()).or_default().push_back(SendOutcome { http_code: None, body: "could not reach the provider".into(), ..Default::default() });
        r.pass().await;
        // Second pass ended by a busy provider: 60 s.
        r.advance(59_000);
        assert_eq!(r.pass().await.taken, 0);
        r.advance(1_000);
        r.sender.reply(GROQ, 200, "{}");
        assert_eq!(r.pass().await.answered, 1);
        assert_eq!(r.store.get(&id).unwrap().state, JobState::Done);
    }

    #[tokio::test]
    async fn exhausted_429_parks_six_hours_and_moves_to_next_free() {
        let r = rig();
        let attempts = vec![attempt("glm", GROQ, true, "bearer", FREE_KEY), attempt("openrouter", ROUTER, true, "bearer", OTHER_FREE_KEY)];
        let id = r.submit(&job(false, attempts.clone()));
        r.sender.reply(GROQ, 429, r#"{"error":{"code":"1113","message":"insufficient balance"}}"#);
        r.sender.reply(ROUTER, 200, "{\"a\":1}");
        let report = r.pass().await;
        assert_eq!((report.sent, report.answered), (2, 1));
        assert_eq!(outcomes(&r.store, &id), vec![("glm".into(), AttemptOutcome::Parked, Some(429)), ("openrouter".into(), AttemptOutcome::Answered, Some(200))]);
        assert_eq!(r.store.get(&id).unwrap().result.unwrap().provider, "openrouter");

        // A second job inside the six hours skips the parked provider without asking it.
        let mut second = job(false, attempts.clone());
        second["cacheKey"] = json!("out:v2:other");
        r.advance(6 * HOUR - 60_000);
        second["dueAtMs"] = json!(r.now.load(Ordering::SeqCst));
        let id2 = r.submit(&second);
        r.sender.reply(ROUTER, 200, "{\"b\":2}");
        r.pass().await;
        assert_eq!(r.sender.calls_to(GROQ), 1, "parked provider not asked within six hours");
        let skipped = &r.store.get(&id2).unwrap().attempts[0];
        assert_eq!(skipped.outcome, AttemptOutcome::Skipped);
        let until = hh_mm((T0 + 6 * HOUR) as u64);
        assert!(skipped.detail.as_deref().unwrap().contains(&until), "skip names the park's end: {:?}", skipped.detail);

        // After six hours it is asked again.
        r.advance(60_000);
        let mut third = job(false, attempts);
        third["cacheKey"] = json!("out:v2:third");
        third["dueAtMs"] = json!(r.now.load(Ordering::SeqCst));
        r.submit(&third);
        r.sender.reply(GROQ, 200, "{}");
        r.pass().await;
        assert_eq!(r.sender.calls_to(GROQ), 2);
    }

    #[tokio::test]
    async fn auth_failure_parks_and_moves_on() {
        let r = rig();
        let id = r.submit(&job(false, vec![attempt("groq", GROQ, true, "bearer", FREE_KEY), attempt("openrouter", ROUTER, true, "bearer", OTHER_FREE_KEY)]));
        r.sender.reply(GROQ, 401, "invalid api key");
        r.sender.reply(ROUTER, 403, "forbidden");
        let report = r.pass().await;
        assert_eq!((report.sent, report.failed), (2, 1), "both keys refused: the job fails, it does not loop");
        let s = r.store.get(&id).unwrap();
        assert_eq!(s.state, JobState::Failed);
        assert_eq!(outcomes(&r.store, &id), vec![("groq".into(), AttemptOutcome::Parked, Some(401)), ("openrouter".into(), AttemptOutcome::Parked, Some(403))]);
        assert!(s.reason.as_deref().unwrap().contains("openrouter"), "reason names the last refusal: {:?}", s.reason);
        assert!(s.attempts[0].detail.as_deref().unwrap().contains("401"));
        // Nothing more is sent for it.
        r.advance(HOUR);
        r.pass().await;
        assert_eq!(r.sender.calls().len(), 2);
    }

    #[tokio::test]
    async fn paid_waits_three_hours_from_due() {
        let r = rig();
        let id = r.submit(&job(true, vec![attempt("groq", GROQ, true, "bearer", FREE_KEY), attempt("paid", PAID, false, "bearer", PAID_KEY)]));
        r.sender.reply(GROQ, 400, "model not found");
        r.pass().await;
        assert_eq!(r.sender.calls_to(PAID), 0);
        let s = r.store.get(&id).unwrap();
        assert_eq!(s.state, JobState::Queued, "waiting for the paid slot, not failed");
        let skip = s.attempts.last().unwrap();
        assert_eq!((skip.provider.as_str(), skip.outcome), ("paid", AttemptOutcome::Skipped));
        let due_plus_3h = hh_mm((T0 + 3 * HOUR) as u64);
        assert_eq!(skip.detail.as_deref(), Some(format!("waiting for a free provider until {due_plus_3h}").as_str()));

        assert_eq!(s.reason.as_deref(), Some(format!("waiting for a free provider until {due_plus_3h}").as_str()), "a waiting job says why");

        // At due + 2 h 59 min, with the runner's memory gone (as after a restart), the job is
        // taken and the paid gate itself refuses.
        r.advance(3 * HOUR - 60_000);
        r.memory.clear();
        r.sender.reply(GROQ, 400, "model not found");
        assert_eq!(r.pass().await.taken, 1, "the job is looked at, not held by a wake time");
        assert_eq!(r.sender.calls_to(PAID), 0, "paid not sent at due + 2h59m");
        assert_eq!(r.store.get(&id).unwrap().attempts.last().unwrap().outcome, AttemptOutcome::Skipped);
        // At due + 3 h the free provider (which failed as a request) is passed over, then paid is sent.
        r.advance(60_000);
        r.sender.reply(PAID, 200, "{\"paid\":true}");
        r.pass().await;
        assert_eq!(r.sender.calls_to(PAID), 1);
        assert_eq!(r.sender.calls_to(GROQ), 2, "a request that failed is not sent again at every wake");
        assert_eq!(r.sender.calls().last().unwrap().at_ms, T0 + 3 * HOUR);
        let s = r.store.get(&id).unwrap();
        let n = s.attempts.len();
        assert_eq!((s.attempts[n - 2].provider.as_str(), s.attempts[n - 2].outcome), ("groq", AttemptOutcome::Skipped));
        assert!(s.attempts[n - 2].detail.as_deref().unwrap().starts_with("failed earlier: HTTP 400"), "{:?}", s.attempts[n - 2].detail);
        assert_eq!((s.state, s.result.unwrap().provider.as_str()), (JobState::Done, "paid"));
    }

    #[tokio::test]
    async fn paid_never_sent_when_not_allowed() {
        let r = rig();
        let id = r.submit(&job(false, vec![attempt("groq", GROQ, true, "bearer", FREE_KEY), attempt("paid", PAID, false, "bearer", PAID_KEY)]));
        r.sender.reply(GROQ, 400, "bad request");
        r.advance(4 * HOUR);
        r.pass().await;
        assert_eq!(r.sender.calls_to(PAID), 0);
        let s = r.store.get(&id).unwrap();
        assert_eq!(s.state, JobState::Failed);
        assert_eq!(s.attempts.last().unwrap().detail.as_deref(), Some("this job does not allow a paid provider"));
        assert!(s.reason.as_deref().unwrap().contains("groq"), "{:?}", s.reason);
    }

    #[tokio::test]
    async fn an_attempt_without_free_is_treated_as_paid() {
        let r = rig();
        let mut a = attempt("mystery", PAID, true, "bearer", PAID_KEY);
        a.as_object_mut().unwrap().remove("free");
        r.submit(&job(false, vec![a]));
        r.pass().await;
        assert_eq!(r.sender.calls().len(), 0);
    }

    #[tokio::test]
    async fn glm_attempt_gets_a_fresh_token_at_send_time() {
        let r = rig();
        r.submit(&job(false, vec![attempt("glm", GLM, true, "glm-jwt", GLM_KEY)]));
        r.advance(5 * 60_000);
        r.sender.reply(GLM, 200, "{}");
        r.pass().await;
        let call = &r.sender.calls()[0];
        let sent = header(call, "Authorization").unwrap();
        assert_eq!(sent, format!("Bearer {}", glm_token(GLM_KEY, call.at_ms as u64)));
        assert_ne!(sent, format!("Bearer {}", glm_token(GLM_KEY, T0 as u64)), "made at send time, not at hand-off");
        assert!(!sent.contains("glmsecret"));
    }

    #[tokio::test]
    async fn gemini_key_goes_in_its_own_header() {
        let r = rig();
        r.submit(&job(false, vec![attempt("gemini", GROQ, true, "goog-api-key", FREE_KEY)]));
        r.sender.reply(GROQ, 200, "{}");
        r.pass().await;
        let call = &r.sender.calls()[0];
        assert_eq!(header(call, "x-goog-api-key"), Some(FREE_KEY));
        assert_eq!(header(call, "Authorization"), None);
    }

    #[tokio::test]
    async fn job_past_expiry_is_expired_with_reason() {
        let r = rig();
        let id = r.submit(&job(false, vec![attempt("groq", GROQ, true, "bearer", FREE_KEY)]));
        r.advance(24 * HOUR);
        r.pass().await;
        assert!(r.sender.calls().is_empty(), "an expired job is never sent");
        let s = r.store.get(&id).unwrap();
        assert_eq!(s.state, JobState::Expired);
        assert!(s.reason.as_deref().unwrap_or("").contains("expired"), "{:?}", s.reason);
    }

    #[tokio::test]
    async fn a_window_that_closes_mid_run_expires_the_job() {
        let r = rig();
        let id = r.submit(&job(false, vec![attempt("groq", GROQ, true, "bearer", FREE_KEY), attempt("openrouter", ROUTER, true, "bearer", OTHER_FREE_KEY)]));
        r.advance(24 * HOUR - 30_000);
        r.sender.each_call_takes_ms.store(60_000, Ordering::SeqCst);
        r.sender.reply(GROQ, 400, "bad request");
        let report = r.pass().await;
        assert_eq!((report.sent, report.expired), (1, 1));
        assert_eq!(r.sender.calls_to(ROUTER), 0, "nothing is sent after the window closes");
        let s = r.store.get(&id).unwrap();
        assert_eq!(s.state, JobState::Expired);
        assert!(s.reason.as_deref().unwrap().contains("groq"), "the reason says what was last heard: {:?}", s.reason);
    }

    #[tokio::test]
    async fn a_busy_provider_gives_way_to_the_next_free_one_at_once() {
        // Owner, 16-17 Dec 2026: a busy free provider hands over to the next free one in the same
        // pass. Asking it again first is kept for when nothing free is left below.
        let r = rig();
        let id = r.submit(&job(false, vec![attempt("groq", GROQ, true, "bearer", FREE_KEY), attempt("openrouter", ROUTER, true, "bearer", OTHER_FREE_KEY)]));
        r.sender.reply(GROQ, 503, "busy");
        r.sender.reply(ROUTER, 200, "{}");
        r.pass().await;
        let s = r.store.get(&id).unwrap();
        assert_eq!((s.state, s.result.unwrap().provider.as_str()), (JobState::Done, "openrouter"));
    }

    #[tokio::test]
    async fn a_job_whose_only_provider_is_parked_waits_for_the_park_to_end() {
        let r = rig();
        r.memory.park(format!("groq:{}", sha_hex(FREE_KEY)), (T0 + HOUR) as u64, "out of credit");
        let id = r.submit(&job(false, vec![attempt("groq", GROQ, true, "bearer", FREE_KEY)]));
        r.pass().await;
        assert_eq!(r.store.get(&id).unwrap().state, JobState::Queued);
        r.advance(HOUR - 1);
        assert_eq!(r.pass().await.taken, 0);
        r.advance(1);
        r.sender.reply(GROQ, 200, "{}");
        r.pass().await;
        assert_eq!(r.store.get(&id).unwrap().state, JobState::Done);
    }

    #[tokio::test]
    async fn network_error_is_retried_not_failed() {
        let r = rig();
        let id = r.submit(&job(false, vec![attempt("groq", GROQ, true, "bearer", FREE_KEY), attempt("openrouter", ROUTER, true, "bearer", OTHER_FREE_KEY)]));
        let unreachable = || SendOutcome { http_code: None, body: "could not reach the provider: dns error".into(), ..Default::default() };
        r.sender.replies.lock().unwrap().entry(GROQ.into()).or_default().push_back(unreachable());
        r.pass().await;
        let s = r.store.get(&id).unwrap();
        assert_eq!(s.state, JobState::Queued, "no reply is asked again, not failed");
        assert_eq!(s.attempts[0].outcome, AttemptOutcome::Retry);
        assert!(s.reason.as_deref().unwrap().contains("waiting to ask again"), "{:?}", s.reason);
        assert_eq!(r.sender.calls_to(ROUTER), 1, "the free provider below was asked in the same pass");
        r.advance(30_000);
        r.sender.reply(GROQ, 200, "{}");
        r.pass().await;
        assert_eq!(r.store.get(&id).unwrap().state, JobState::Done);

        // A provider that never answers: the job ends at expiry with the last thing heard.
        let mut second = job(false, vec![attempt("groq", GROQ, true, "bearer", FREE_KEY)]);
        second["cacheKey"] = json!("out:v2:unreachable");
        second["dueAtMs"] = json!(r.now.load(Ordering::SeqCst));
        second["expiresAtMs"] = json!(r.now.load(Ordering::SeqCst) + 10 * 60_000);
        let id2 = r.submit(&second);
        for _ in 0..20 {
            r.sender.replies.lock().unwrap().entry(GROQ.into()).or_default().push_back(unreachable());
            r.pass().await;
            r.advance(60_000);
        }
        r.memory.clear();
        r.pass().await;
        let s = r.store.get(&id2).unwrap();
        assert_eq!(s.state, JobState::Expired);
        assert!(s.attempts.iter().all(|a| a.outcome == AttemptOutcome::Retry), "{:?}", s.attempts);
    }

    #[tokio::test]
    async fn a_job_ended_by_paid_rules_alone_says_why() {
        let r = rig();
        let id = r.submit(&job(false, vec![attempt("paid", PAID, false, "bearer", PAID_KEY)]));
        r.pass().await;
        let s = r.store.get(&id).unwrap();
        assert_eq!((s.state, s.reason.as_deref()), (JobState::Failed, Some("paid providers were not allowed for this job")));

        let mut short = job(true, vec![attempt("paid", PAID, false, "bearer", PAID_KEY)]);
        short["cacheKey"] = json!("out:v2:short");
        short["expiresAtMs"] = json!(T0 + 2 * HOUR);
        let id2 = r.submit(&short);
        r.pass().await;
        let s = r.store.get(&id2).unwrap();
        assert_eq!((s.state, s.reason.as_deref()), (JobState::Failed, Some("still waiting for the three-hour free-slot wait at expiry")));
        assert!(r.sender.calls().is_empty());
    }

    #[tokio::test]
    async fn a_pause_stops_the_pass_between_jobs() {
        let r = rig();
        for k in ["a", "b", "c"] {
            let mut j = job(false, vec![attempt("groq", GROQ, true, "bearer", FREE_KEY)]);
            j["cacheKey"] = json!(format!("out:v2:{k}"));
            r.submit(&j);
        }
        let asked = std::sync::atomic::AtomicUsize::new(0);
        let report = run_once_while(&r.memory, &r.store, &SECRET, &r.sender, &NoHouse, &r.clock, Lane::All, || asked.fetch_add(1, Ordering::SeqCst) < 1).await;
        assert_eq!(report.taken, 1, "paused after the first job");
    }

    #[tokio::test]
    async fn queued_job_shows_what_it_waits_for_on_the_status_page() {
        let dir = TempDir::new();
        Household::create(&dir.0, SECRET).expect("household");
        let mut config = test_config();
        config.data_dir = dir.0.clone();
        let now = Arc::new(AtomicI64::new(T0));
        let clock: WallClock = {
            let n = now.clone();
            Arc::new(move || n.load(Ordering::SeqCst))
        };
        let state = test_state(config).with_wall_clock(clock.clone());
        let sender = FakeSender::new(now.clone());
        submit_to(&state.ai_jobs, &job(true, vec![attempt("paid", PAID, false, "bearer", PAID_KEY)]));
        run_once(&RunnerMemory::default(), &state.ai_jobs, &SECRET, &sender, &clock).await;
        let page = crate::status_page::render(&state.page_view(), true);
        let want = format!("Waiting for a free provider until {}", hh_mm((T0 + 3 * HOUR) as u64));
        assert!(page.contains("queued") && page.contains(&want), "{page}");
    }

    #[tokio::test]
    async fn a_job_that_will_not_open_fails_with_a_reason() {
        let r = rig();
        let plain = job(false, vec![attempt("groq", GROQ, true, "bearer", FREE_KEY)]).to_string().into_bytes();
        let id = r.store.submit(seal::seal(&plain, &[1u8; 32]), &parse_job(&plain).unwrap()).unwrap().id;
        r.pass().await;
        let s = r.store.get(&id).unwrap();
        assert_eq!(s.state, JobState::Failed);
        assert!(s.reason.unwrap().contains("could not be opened"));
    }

    #[tokio::test]
    async fn logs_and_status_never_carry_the_key() {
        let dir = TempDir::new();
        Household::create(&dir.0, SECRET).expect("household");
        let mut config = test_config();
        config.data_dir = dir.0.clone();
        let now = Arc::new(AtomicI64::new(T0));
        let clock: WallClock = {
            let n = now.clone();
            Arc::new(move || n.load(Ordering::SeqCst))
        };
        let state = test_state(config).with_wall_clock(clock.clone());
        let sender = FakeSender::new(now.clone());
        let id = submit_to(&state.ai_jobs, &job(true, vec![
            attempt("groq", GROQ, true, "bearer", FREE_KEY),
            attempt("glm", GLM, true, "glm-jwt", GLM_KEY),
            attempt("openrouter", ROUTER, true, "bearer", OTHER_FREE_KEY),
        ]));
        // Providers echo what they were sent, in every way they do.
        sender.reply(GROQ, 401, &format!("Incorrect API key provided: {FREE_KEY}. You can find your key at …"));
        let token = glm_token(GLM_KEY, T0 as u64);
        sender.reply(GLM, 400, &format!("bad token {token} for glmid1234 with glmsecretabcdefgh"));
        sender.reply(ROUTER, 400, &format!("{{\"error\":\"no such model\",\"echo\":\"{OTHER_FREE_KEY}\"}}"));
        let memory = RunnerMemory::default();
        let secret = state.auth.household_secret().expect("paired");
        run_once(&memory, &state.ai_jobs, &secret, &sender, &clock).await;

        let status = serde_json::to_string(&state.ai_jobs.get(&id).unwrap()).unwrap();
        let page = crate::status_page::render(&state.page_view(), true);
        let mut on_disk = String::new();
        for e in std::fs::read_dir(dir.0.join(crate::ai_jobs::DIR_NAME)).unwrap() {
            let p = e.unwrap().path();
            on_disk.push_str(&String::from_utf8_lossy(&std::fs::read(&p).unwrap()));
        }
        for text in [&status, &page, &on_disk] {
            for secret in [FREE_KEY, OTHER_FREE_KEY, GLM_KEY, "glmsecretabcdefgh", token.as_str()] {
                assert!(!text.contains(secret), "a key leaked: {secret} in {text}");
            }
        }
        assert!(status.contains("401"), "the provider's refusal is still recorded: {status}");
        assert!(page.contains("The Week Ahead") && page.contains("failed"), "{page}");
        let logged = LOGGED.lock().unwrap().clone();
        for line in &logged {
            for secret in [FREE_KEY, OTHER_FREE_KEY, GLM_KEY, "glmsecretabcdefgh", token.as_str(), "no such model", "Incorrect API key"] {
                assert!(!line.contains(secret), "a log line carries a key or a provider's words: {line}");
            }
        }
        for want in [
            "ai runner: groq for 'week-ahead': parked (HTTP 401)",
            "ai runner: glm for 'week-ahead': failed (HTTP 400)",
        ] {
            assert!(logged.iter().any(|l| l == want), "missing log line {want}: {logged:?}");
        }
        // The job's end is logged by provider and code only, not with its reason.
        assert!(logged.iter().filter(|l| l.as_str() == "ai runner: openrouter for 'week-ahead': failed (HTTP 400)").count() >= 2, "{logged:?}");
    }

    #[test]
    fn without_keys_replaces_whole_keys_before_halves() {
        let s = without_keys("a glmid1234.glmsecretabcdefgh b glmsecretabcdefgh", &secrets_of(&[Attempt {
            provider: "glm".into(),
            model: String::new(),
            free: true,
            kind: "openai".into(),
            url: GLM.into(),
            scheme: "glm-jwt".into(),
            key: GLM_KEY.into(),
            body: String::new(),
        }]));
        assert_eq!(s, "a [key removed] b [key removed]");
    }
    /// A household store for the walk: holds the answers whose keys it was given.
    struct HeldKeys(std::collections::HashSet<String>);

    impl HouseAnswers for HeldKeys {
        async fn holds(&self, cache_key: &str) -> bool {
            self.0.contains(cache_key)
        }
    }

    #[tokio::test]
    async fn paid_step_finds_the_answer_held_in_the_house_and_buys_nothing() {
        let r = rig();
        let id = r.submit(&job(true, vec![attempt("groq", GROQ, true, "bearer", FREE_KEY), attempt("paid", PAID, false, "bearer", PAID_KEY)]));
        r.advance(3 * HOUR);
        r.sender.reply(GROQ, 400, "model not found");
        let house = HeldKeys(["out:v2:week-ahead:2026-11-18".to_string()].into_iter().collect());
        let report = run_once_while(&r.memory, &r.store, &SECRET, &r.sender, &house, &r.clock, Lane::All, || true).await;
        assert_eq!(r.sender.calls_to(PAID), 0, "the house holds the answer: nothing is bought");
        assert_eq!(r.sender.calls_to(GROQ), 1, "free providers are still asked first");
        assert_eq!(report.failed, 1);
        let s = r.store.get(&id).unwrap();
        assert_eq!(s.state, JobState::Failed);
        assert_eq!(s.reason.as_deref(), Some(ANSWERED_ELSEWHERE));
        let last = s.attempts.last().unwrap();
        assert_eq!((last.provider.as_str(), last.outcome, last.detail.as_deref()), ("paid", AttemptOutcome::Skipped, Some(ANSWERED_ELSEWHERE)));
    }

    #[tokio::test]
    async fn paid_step_still_buys_when_the_house_holds_another_key() {
        let r = rig();
        let id = r.submit(&job(true, vec![attempt("groq", GROQ, true, "bearer", FREE_KEY), attempt("paid", PAID, false, "bearer", PAID_KEY)]));
        r.advance(3 * HOUR);
        r.sender.reply(GROQ, 400, "model not found");
        r.sender.reply(PAID, 200, "{\"paid\":true}");
        let house = HeldKeys(["out:v2:week-ahead:2026-11-17".to_string()].into_iter().collect());
        run_once_while(&r.memory, &r.store, &SECRET, &r.sender, &house, &r.clock, Lane::All, || true).await;
        assert_eq!(r.sender.calls_to(PAID), 1);
        assert_eq!(r.store.get(&id).unwrap().state, JobState::Done);
    }

    #[tokio::test]
    async fn the_companions_ai_store_is_looked_up_under_the_jobs_cache_key() {
        let state = test_state(test_config());
        let key = "out:v2:week-ahead:2026-11-18";
        assert!(!state.stores.ai.holds(key).await, "an empty store holds nothing");
        // As a television offers it (CompanionAiLookup.offer → /v1/ai/put): the outbound key, a text value.
        crate::ai_store::put(&state.stores.ai, key, &Value::String("The week ahead.".into()), T0).await.expect("stored");
        assert!(state.stores.ai.holds(key).await);
        assert!(!state.stores.ai.holds("out:v2:week-ahead:2026-11-19").await);
        crate::ai_store::put(&state.stores.ai, "out:v2:blank", &Value::String("  ".into()), T0).await.expect("stored");
        assert!(!state.stores.ai.holds("out:v2:blank").await, "a blank answer is no answer");
    }

    /// A piece of its own: `key` names it, handed over now.
    fn piece(r: &Rig, key: &str, paid_allowed: bool, attempts: Vec<Value>) -> Value {
        let now = r.now.load(Ordering::SeqCst);
        let mut j = job(paid_allowed, attempts);
        j["cacheKey"] = json!(format!("out:v2:{key}"));
        j["dueAtMs"] = json!(now);
        j["expiresAtMs"] = json!(now + 24 * HOUR);
        j
    }

    /// 24 Dec 2026: new work kept a pass from ending, and nothing was asked twice in one pass, so a
    /// piece due again at 19:00 had not been asked at 21:32. Whatever arrives, a piece that was asked
    /// is asked again before anything handed over after its turn.
    #[tokio::test]
    async fn a_piece_is_asked_again_before_whatever_is_handed_over_after_it() {
        let r = rig();
        r.sender.each_call_takes_ms.store(60_000, Ordering::SeqCst);
        const OLD: &str = "https://the-old-piece.example/v1";
        r.submit(&piece(&r, "old", false, vec![attempt("old", OLD, true, "bearer", OTHER_FREE_KEY)]));
        r.sender.reply(OLD, 503, "overloaded");
        r.sender.reply(OLD, 200, "{}");
        let n = std::cell::Cell::new(0usize);
        let handed_over = std::cell::RefCell::new(HashMap::<String, i64>::new());
        for _ in 0..200 {
            // Two pieces arrive for every one that is asked: the queue never runs dry.
            run_once_while(&r.memory, &r.store, &SECRET, &r.sender, &NoHouse, &r.clock, Lane::Writing, || {
                for _ in 0..2 {
                    n.set(n.get() + 1);
                    let url = format!("https://new.example/{}", n.get());
                    handed_over.borrow_mut().insert(url.clone(), r.now.load(Ordering::SeqCst));
                    r.sender.reply(&url, 200, "{}");
                    r.submit(&piece(&r, &format!("new:{}", n.get()), false, vec![attempt("groq", &url, true, "bearer", FREE_KEY)]));
                }
                n.get() < 200
            })
            .await;
            if n.get() >= 200 {
                break;
            }
        }
        let calls = r.sender.calls();
        let turns: Vec<usize> = calls.iter().enumerate().filter(|(_, c)| c.url == OLD).map(|(i, _)| i).collect();
        assert_eq!(turns.len(), 2, "asked again although new work never stopped coming");
        let first_turn_over = calls[turns[0]].at_ms + 60_000;
        for between in &calls[turns[0] + 1..turns[1]] {
            let at = handed_over.borrow()[&between.url];
            assert!(at < first_turn_over, "{} was handed over {} s after the old piece's turn and went first", between.url, (at - first_turn_over) / 1000);
        }
        assert!(calls.len() > turns[1] + 1, "the queue was still full when it was asked again");
    }

    /// The same fault from the page's side: a piece already tried was not looked at again at its press.
    #[tokio::test]
    async fn a_piece_whose_press_comes_is_the_very_next_one() {
        let r = rig();
        r.sender.each_call_takes_ms.store(60_000, Ordering::SeqCst);
        let mut press = piece(&r, "press", true, vec![attempt("openrouter", ROUTER, true, "bearer", OTHER_FREE_KEY), attempt("paid", PAID, false, "bearer", PAID_KEY)]);
        r.submit(&press);
        r.sender.silent(ROUTER);
        r.sender.reply(PAID, 200, "{}");
        r.pass().await;
        for i in 0..30 {
            r.sender.reply(GROQ, 200, "{}");
            r.submit(&piece(&r, &format!("other:{i}"), false, vec![attempt("groq", GROQ, true, "bearer", FREE_KEY)]));
        }
        r.pass().await;
        let before = r.sender.calls_to(GROQ);
        press["payNow"] = json!(true);
        r.submit(&press);
        r.pass().await;
        assert_eq!(r.sender.calls()[1 + before].url, PAID, "nothing goes before it, and the silent provider does not cost it another minute");
    }

    /// OpenRouter finished 3 of 14 answers on 24 Dec 2026, and every piece waited a minute to learn it.
    #[tokio::test]
    async fn one_piece_finds_a_provider_silent_and_the_rest_of_the_queue_knows() {
        let r = rig();
        let ids: Vec<String> = (0..10)
            .map(|i| {
                r.sender.reply(GLM, 200, "{}");
                r.submit(&piece(&r, &format!("p{i}"), false, vec![attempt("openrouter", ROUTER, true, "bearer", OTHER_FREE_KEY), attempt("glm", GLM, true, "bearer", FREE_KEY)]))
            })
            .collect();
        r.sender.silent(ROUTER);
        assert_eq!(r.pass().await.answered, 10);
        assert_eq!(r.sender.calls_to(ROUTER), 1, "one minute lost, not ten");
        assert!(ids.iter().all(|id| r.store.get(id).unwrap().state == JobState::Done));
        // It is still the first choice once it has rested, and an answer ends the count.
        r.advance(SILENT_FIRST_MS as i64);
        r.submit(&piece(&r, "later", false, vec![attempt("openrouter", ROUTER, true, "bearer", OTHER_FREE_KEY), attempt("glm", GLM, true, "bearer", FREE_KEY)]));
        r.sender.reply(ROUTER, 200, "{}");
        r.pass().await;
        assert_eq!((r.sender.calls_to(ROUTER), r.sender.calls_to(GLM)), (2, 10));
    }

    #[test]
    fn rests_grow_with_each_failure_and_an_answer_ends_them() {
        let m = RunnerMemory::default();
        let mut now = 1_000_000u64;
        let mut lengths = |code: Option<u16>, silent: bool, checks: bool, n: usize| -> Vec<u64> {
            m.awake("k", 0);
            m.answers().clear();
            (0..n)
                .map(|_| {
                    let rest = m.rest("k", now, code, silent, checks, None);
                    assert!(m.resting("k", rest.until_ms - 1).is_some() && m.resting("k", rest.until_ms).is_none());
                    let length = rest.until_ms - now;
                    now = rest.until_ms;
                    length / 1000
                })
                .collect()
        };
        assert_eq!(lengths(Some(503), false, false, 7), [30, 60, 120, 240, 480, 900, 900]);
        assert_eq!(lengths(None, true, false, 6), [180, 360, 720, 1440, 1800, 1800]);
        // A page waits 45 s for a fact check.
        assert_eq!(lengths(None, true, true, 7), [5, 10, 20, 40, 80, 120, 120]);
        // The provider's own word is taken, up to six hours, and never as "at once".
        assert_eq!(m.rest("said", 0, Some(429), false, false, Some(864_000)).until_ms, 864_000);
        assert_eq!(m.rest("said", 0, Some(429), false, false, Some(u64::MAX)).until_ms, PARK_MS);
        assert_eq!(m.rest("said", 0, Some(429), false, false, Some(0)).until_ms, REST_LEAST_MS);
    }

    /// How soon a provider may be asked again by a piece that has nobody else.
    #[test]
    fn with_nobody_else_only_one_that_works_is_asked_again_sooner() {
        let alone = |answered_at: Option<u64>, now: u64, code: Option<u16>, silent: bool, checks: bool, said: Option<u64>| -> Vec<u64> {
            let m = RunnerMemory::default();
            if let Some(t) = answered_at {
                m.awake("k", t);
            }
            (0..6).map(|_| (m.rest("k", now, code, silent, checks, said).alone_until_ms - now) / 1000).collect()
        };
        let now = 10 * WORKS_FOR_MS;
        assert_eq!(alone(Some(now - 60_000), now, None, true, false, None), [30, 60, 120, 180, 180, 180]);
        assert_eq!(alone(Some(now - 60_000), now, Some(503), false, false, None), [30, 60, 120, 180, 180, 180]);
        // It said how long itself, it has not answered for an hour, or it never has: the whole rest.
        assert_eq!(alone(Some(now - 60_000), now, Some(429), false, false, Some(864_000)), [864; 6]);
        assert_eq!(alone(Some(now - WORKS_FOR_MS), now, None, true, false, None), [180, 360, 720, 1440, 1800, 1800]);
        assert_eq!(alone(None, now, None, true, false, None), [180, 360, 720, 1440, 1800, 1800]);
        // Never longer than the rest itself: a fact check's are short already.
        assert_eq!(alone(Some(now - 60_000), now, None, true, true, None), [5, 10, 20, 40, 80, 120]);
    }

    /// Both are the words of 24 Dec 2026. Each was asked for every piece all day.
    #[tokio::test]
    async fn a_spent_allowance_is_left_alone_until_it_has_something_again() {
        const COHERE: &str = "https://api.cohere.example/v1/chat/completions";
        let r = rig();
        let three = || vec![attempt("groq", GROQ, true, "bearer", FREE_KEY), attempt("cohere", COHERE, true, "bearer", PAID_KEY), attempt("glm", GLM, true, "bearer", OTHER_FREE_KEY)];
        r.sender.reply(GROQ, 429, "Rate limit reached on requests per day (RPD): Limit 100, Used 100, Requested 1. Please try again in 14m24s. Need more tokens? Upgrade at https://console.groq.com/settings/billing");
        r.sender.reply(COHERE, 429, "You are using a Trial key, which is limited to 1000 API calls / month. You can continue to use the Trial key for free or upgrade");
        for minute in 0..14 {
            r.sender.reply(GLM, 200, "{}");
            r.submit(&piece(&r, &format!("m{minute}"), false, three()));
            r.pass().await;
            r.advance(60_000);
        }
        assert_eq!((r.sender.calls_to(GROQ), r.sender.calls_to(COHERE), r.sender.calls_to(GLM)), (1, 1, 14));
        // Groq lets one more through when it said it would.
        r.advance(24_000);
        r.sender.reply(GROQ, 200, "{}");
        r.submit(&piece(&r, "then", false, three()));
        r.pass().await;
        assert_eq!((r.sender.calls_to(GROQ), r.sender.calls_to(GLM)), (2, 14));
    }

    /// Patience before money, now that one piece may meet a rest another piece caused.
    #[tokio::test]
    async fn a_resting_free_provider_is_waited_for_once_before_anything_is_paid() {
        let r = rig();
        let both = || vec![attempt("groq", GROQ, true, "bearer", FREE_KEY), attempt("paid", PAID, false, "bearer", PAID_KEY)];
        let late = r.submit(&piece(&r, "late", true, both()));
        r.advance(3 * HOUR);
        r.submit(&piece(&r, "meets-it-first", false, vec![attempt("groq", GROQ, true, "bearer", FREE_KEY)]));
        r.memory.rest(&format!("groq:{}", sha_hex(FREE_KEY)), (T0 + 3 * HOUR) as u64, Some(503), false, false, None);
        r.pass().await;
        assert!(r.sender.calls().is_empty(), "allowed to pay, but the free one is only resting");
        r.advance(30_000);
        r.sender.reply(GROQ, 503, "overloaded");
        r.sender.reply(PAID, 200, "{}");
        r.pass().await;
        assert_eq!((r.sender.calls_to(GROQ), r.sender.calls_to(PAID)), (1, 1), "asked again, still busy: now it may pay, once");
        assert_eq!(r.store.get(&late).unwrap().result.unwrap().provider, "paid");
    }

    /// The activity list, a new pairing and the switches are looked at between passes.
    #[tokio::test]
    async fn a_pass_hands_back_after_a_minute_and_the_next_carries_on() {
        let r = rig();
        r.sender.each_call_takes_ms.store(25_000, Ordering::SeqCst);
        for i in 0..7 {
            r.sender.reply(GROQ, 200, "{}");
            r.submit(&piece(&r, &format!("p{i}"), false, vec![attempt("groq", GROQ, true, "bearer", FREE_KEY)]));
        }
        let (a, b, c) = (r.pass().await, r.pass().await, r.pass().await);
        assert_eq!([(a.taken, a.more), (b.taken, b.more), (c.taken, c.more)], [(3, true), (3, true), (1, false)]);
    }

    #[tokio::test]
    async fn waiting_adds_no_lines_to_a_pieces_record() {
        let r = rig();
        let id = r.submit(&piece(&r, "p", false, vec![attempt("groq", GROQ, true, "bearer", FREE_KEY), attempt("cohere", ROUTER, true, "bearer", OTHER_FREE_KEY)]));
        r.memory.park(format!("cohere:{}", sha_hex(OTHER_FREE_KEY)), (T0 + 20 * HOUR) as u64, "out of credit");
        for _ in 0..12 {
            r.sender.reply(GROQ, 503, "overloaded");
            r.pass().await;
            r.advance(15 * 60_000);
        }
        let got = outcomes(&r.store, &id);
        assert_eq!(got.iter().filter(|(p, ..)| p == "groq").count(), 12, "each time it was asked is there");
        assert_eq!(got.iter().filter(|(p, ..)| p == "cohere").count(), 1, "being passed over is said once: {got:?}");
        assert!(r.store.get(&id).unwrap().reason.unwrap().contains("waiting to ask again at"));
    }

    const MIN: i64 = 60_000;
    const ALWAYS: (i64, i64) = (0, i64::MAX);

    /// A piece whose calls can be told from another's.
    fn marked(r: &Rig, key: &str, paid_allowed: bool, mut attempts: Vec<Value>) -> Value {
        attempts.iter_mut().for_each(|a| a["body"] = json!(format!("{{\"piece\":\"{key}\"}}")));
        piece(r, key, paid_allowed, attempts)
    }

    fn router_then_glm() -> Vec<Value> {
        vec![attempt("openrouter", ROUTER, true, "bearer", OTHER_FREE_KEY), attempt("glm", GLM, true, "bearer", FREE_KEY)]
    }

    /// The runner's own loop: a pass every quarter of a minute, or at once when the last had more to do.
    async fn run_until(r: &Rig, memory: &RunnerMemory, until: i64) {
        while r.now.load(Ordering::SeqCst) < until {
            if !run_once(memory, &r.store, &SECRET, &r.sender, &r.clock).await.more {
                r.advance(PASS_EVERY.as_millis() as i64);
            }
        }
    }

    /// 24 Dec 2026, 22:12: GLM wrote eleven pieces in three minutes and was the only one answering. Then
    /// it went quiet, and with nobody else to ask the queue stood still for longer after each try. However
    /// long a provider that works is quiet, the queue goes on within four minutes of its coming back.
    #[tokio::test]
    async fn the_only_provider_that_answers_is_soon_asked_again_after_a_quiet_spell() {
        for quiet_min in [1i64, 3, 5, 9, 14, 22, 31, 44] {
            let r = rig();
            let (from, back) = (T0 + 3 * MIN, T0 + (3 + quiet_min) * MIN);
            r.sender.answers_but_for(ROUTER, &[ALWAYS]);
            r.sender.answers_but_for(GLM, &[(from, back)]);
            for i in 0..60 {
                r.submit(&marked(&r, &format!("p{i}"), false, router_then_glm()));
            }
            run_until(&r, &r.memory, back + 5 * MIN).await;
            let asked: Vec<Call> = r.sender.calls().into_iter().filter(|c| c.url == GLM).collect();
            assert!(asked.iter().any(|c| c.at_ms < from), "it had been answering");
            let again = asked.iter().find(|c| c.at_ms >= back).unwrap_or_else(|| panic!("quiet for {quiet_min} min: not asked within 5 min of coming back"));
            assert!(again.at_ms - back <= 4 * MIN, "quiet for {quiet_min} min: asked {} s after it was back", (again.at_ms - back) / 1000);
            // A turn is being asked, so no piece is tried twice while others have had no turn at all.
            let quiet: Vec<&String> = asked.iter().filter(|c| (from..back).contains(&c.at_ms)).map(|c| &c.body).collect();
            assert_eq!(quiet.iter().collect::<std::collections::HashSet<_>>().len(), quiet.len(), "one slow piece kept its place at the front: {quiet:?}");
        }
    }

    /// The other half of the rule: while somebody else is writing, each try costs them a minute.
    #[tokio::test]
    async fn a_quiet_provider_takes_few_minutes_from_one_that_is_writing() {
        let r = rig();
        r.sender.answers_but_for(ROUTER, &[(T0 + 1, i64::MAX)]);
        r.sender.answers_but_for(GLM, &[]);
        for i in 0..60 {
            r.submit(&marked(&r, &format!("p{i}"), false, router_then_glm()));
            run_until(&r, &r.memory, T0 + (i + 1) * MIN).await;
        }
        assert_eq!(r.sender.calls()[0].url, ROUTER, "it answered once, so it is one that works");
        let lost = r.sender.calls_to(ROUTER) - 1;
        assert!(lost <= 5, "{lost} minutes of the hour lost on it");
        assert!(r.store.counts().done >= 59, "{:?}", r.store.counts());
    }

    /// A provider nobody has had an answer from is not asked more often for being the last one left: each
    /// try is taken from its free allowance.
    #[tokio::test]
    async fn one_that_has_never_answered_is_not_asked_more_often_for_being_the_last() {
        let r = rig();
        r.sender.answers_but_for(ROUTER, &[ALWAYS]);
        for i in 0..20 {
            r.submit(&marked(&r, &format!("p{i}"), false, vec![attempt("openrouter", ROUTER, true, "bearer", OTHER_FREE_KEY)]));
        }
        run_until(&r, &r.memory, T0 + HOUR).await;
        assert!(r.sender.calls_to(ROUTER) <= 5, "asked {} times", r.sender.calls_to(ROUTER));
    }

    /// An update restarts the Companion, and one put in during a quiet spell must not forget who works.
    #[tokio::test]
    async fn a_restart_does_not_forget_which_provider_works() {
        let r = rig();
        r.sender.answers_but_for(GLM, &[(T0 + MIN, T0 + 30 * MIN)]);
        r.submit(&marked(&r, "before", false, vec![attempt("glm", GLM, true, "bearer", FREE_KEY)]));
        run_until(&r, &r.memory, T0 + 2 * MIN).await;
        for i in 0..20 {
            r.submit(&marked(&r, &format!("p{i}"), false, vec![attempt("glm", GLM, true, "bearer", FREE_KEY)]));
        }
        run_until(&r, &RunnerMemory::default(), T0 + 35 * MIN).await;
        let again = r.sender.calls().into_iter().find(|c| c.at_ms >= T0 + 30 * MIN).expect("asked again");
        assert!(again.at_ms <= T0 + 34 * MIN, "asked {} s after it was back", (again.at_ms - T0 - 30 * MIN) / 1000);
    }

    /// Trying a free provider sooner must never mean paying sooner.
    #[tokio::test]
    async fn asking_a_free_provider_sooner_never_brings_money_forward() {
        let r = rig();
        let both = || vec![attempt("glm", GLM, true, "bearer", FREE_KEY), attempt("paid", PAID, false, "bearer", PAID_KEY)];
        let quiet_from = T0 + 3 * HOUR;
        r.sender.answers_but_for(GLM, &[(quiet_from, i64::MAX)]);
        r.sender.answers_but_for(PAID, &[]);
        r.advance(3 * HOUR - MIN);
        r.submit(&marked(&r, "works", false, vec![attempt("glm", GLM, true, "bearer", FREE_KEY)]));
        r.pass().await;
        r.now.store(quiet_from, Ordering::SeqCst);
        let mut late = marked(&r, "late", true, both());
        late["dueAtMs"] = json!(T0);
        r.submit(&late);
        run_until(&r, &r.memory, quiet_from + 20 * MIN).await;
        let calls = r.sender.calls();
        let paid = calls.iter().position(|c| c.url == PAID).expect("it may pay in the end");
        assert!(calls[paid].at_ms - quiet_from >= MIN + SILENT_FIRST_MS as i64, "paid {} s after the first try", (calls[paid].at_ms - quiet_from) / 1000);
        assert!(calls[..paid].iter().filter(|c| c.at_ms >= quiet_from).count() >= 2, "and the free one was asked again first");
        assert_eq!(calls.iter().filter(|c| c.url == PAID).count(), 1);
    }

    /// A page is waiting: the piece does not spend another minute on a provider known to be quiet.
    #[tokio::test]
    async fn a_piece_at_its_press_spends_no_minute_on_a_quiet_provider() {
        let r = rig();
        r.sender.answers_but_for(GLM, &[(T0 + MIN, i64::MAX)]);
        r.sender.answers_but_for(PAID, &[]);
        r.submit(&marked(&r, "works", false, vec![attempt("glm", GLM, true, "bearer", FREE_KEY)]));
        run_until(&r, &r.memory, T0 + 2 * MIN).await;
        r.submit(&marked(&r, "finds-out", false, vec![attempt("glm", GLM, true, "bearer", FREE_KEY)]));
        r.pass().await;
        r.advance(45_000);
        let before = r.sender.calls().len();
        let mut press = marked(&r, "press", true, vec![attempt("glm", GLM, true, "bearer", FREE_KEY), attempt("paid", PAID, false, "bearer", PAID_KEY)]);
        press["payNow"] = json!(true);
        r.submit(&press);
        r.pass().await;
        assert_eq!(r.sender.calls()[before].url, PAID);
    }

    /// A press that has nobody to pay waits for the free one without being looked at every second.
    #[tokio::test]
    async fn a_press_with_nobody_to_pay_waits_quietly() {
        let r = rig();
        r.sender.answers_but_for(GLM, &[(T0 + MIN, i64::MAX)]);
        r.submit(&marked(&r, "works", false, vec![attempt("glm", GLM, true, "bearer", FREE_KEY)]));
        run_until(&r, &r.memory, T0 + 2 * MIN).await;
        // The paid provider has no credit left.
        r.sender.reply(PAID, 402, "insufficient balance");
        let mut press = marked(&r, "press", true, vec![attempt("glm", GLM, true, "bearer", FREE_KEY), attempt("paid", PAID, false, "bearer", PAID_KEY)]);
        press["payNow"] = json!(true);
        r.submit(&press);
        r.pass().await;
        assert_eq!((r.sender.calls_to(GLM), r.sender.calls_to(PAID)), (2, 1));
        let mut taken = 0;
        for _ in 0..100 {
            taken += r.pass().await.taken;
            r.advance(1_000);
        }
        assert!(taken <= 1, "looked at {taken} times in 100 s");
    }
}
