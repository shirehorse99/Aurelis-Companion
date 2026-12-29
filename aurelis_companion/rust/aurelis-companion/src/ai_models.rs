//! The free-model board (owner, 11 Dec 2026): once a day, which free model each AI provider should
//! be asked, checked against the provider's own live list, shown on the Companion's "AI models" tab
//! and handed to every television.
//!
//! Who reads which list. The Companion holds no AI keys — they live on the televisions, inside a
//! household bundle it keeps sealed — so it reads only the list that needs none: OpenRouter's public
//! catalogue, with its prices. The household master reads the keyed providers' own model lists (a
//! list request, never a chat call, so no allowance is spent) and reports the model ids here.
//!
//! What "best" means. [`PREFERENCE`] is a hand-written order per provider, most generous free
//! allowance first (CLAUDE.md, owner 9 Nov 2026: "lets choose most generous always"). The board
//! recommends the first name the provider's live list still offers. A name the provider has
//! withdrawn (Groq's `llama-3.3-70b-versatile`, 16 Aug 2026) therefore stops being recommended the
//! day it disappears, and the next one on the order takes over. A provider whose list could not be
//! read gets no recommendation: the televisions keep their own default, and the tab says why.

use crate::auth::Session;
use crate::state::AppState;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::Response;
use axum::Extension;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const PATH: &str = "/v1/ai/models";
const FILE: &str = "ai_models.json";
/// A day between checks, and a list older than two days is not used for a recommendation.
pub const CHECK_EVERY_MS: i64 = 24 * 3_600_000;
pub const STALE_AFTER_MS: i64 = 2 * CHECK_EVERY_MS;
const OPENROUTER_MODELS: &str = "https://openrouter.ai/api/v1/models";

/// Most generous free allowance first. Change an entry only with the provider's own page open,
/// and note the date beside it, as `AiModelNameGuardTest` does on the television.
pub const PREFERENCE: &[(&str, &[&str])] = &[
    // console.groq.com/docs/models (3 and 10 Oct 2026): gpt-oss-120b replaced llama-3.3-70b.
    // 24 Dec 2026: gpt-oss-120b is the production model (GA, not Preview) and stays first.
    // qwen/qwen3.8-27b is stronger (AA 20.1 against 3.8) but is a Preview model — Groq calls
    // it evaluation-only and may withdraw it — so it is second, not the default.
    ("groq", &["openai/gpt-oss-120b", "qwen/qwen3.8-27b", "openai/gpt-oss-20b"]),
    // 21 Dec 2026: 3.8 Flash is the free default (AA 40.9), but the free tier is 20
    // requests a day; 3.5 Flash-Lite is 500 a day and the app falls back to it on a 429 or
    // 5xx. 4 Hydrogen (AA 51) and Helium (AA 55) are stronger but also 20 a day.
    // 26 Dec 2026: Gemma 4 31B (`gemma-4-31b-it`) is free-tier only — 262K context, 30 a
    // minute and 14,400 a day, with no paid tier — but much weaker than 3.8. It comes last:
    // a day where 3.8, Lite, Hydrogen and Helium have all gone still has a model.
    ("gemini", &["gemini-3.8-flash", "gemini-3.5-flash-lite", "gemini-4-hydrogen", "gemini-helium", "gemma-4-31b-it"]),
    ("glm", &["glm-4.7-flash"]),
    // The free router picks among OpenRouter's free models itself.
    ("openrouter", &["openrouter/free"]),
    // The television's defaults (AiEnrichmentConfig.defaultModelFor, 20 Dec 2026). Mistral was
    // removed from the app that day (owner); its list is no longer asked for. NIM's first
    // choice is Kimi K3.1 Pro (AA 43.2), the strongest free model there; MiniMax M3.1 Flash
    // (AA 29.1), Step 5 Preview (AA 28.5, 600B total / 27B active, 1M context, vision) and
    // Inkling 2 Small (AA 27.9) follow, then GLM 5.3 Flash (AA 25.9). Qwen4 35B is gone: it
    // left NIM's free list on 27 Dec 2026 (free-llm.com changelog), so it is no longer a free
    // fallback and is not on the board. All the rest are free on NIM's developer tier; the
    // order is strongest-first so a withdrawn model falls to the next one before the next check.
    ("nvidia", &[
        "moonshotai/kimi-k3.1-pro",
        "minimaxai/minimax-m3.1-flash",
        "stepfun-ai/step-5-preview",
        "thinkingmachines/inkling-2-small",
        "z-ai/glm-5.3-flash",
    ]),
    ("cohere", &["command-a-03-2025"]),
    // 27 Dec 2026: Gemma 4 26B-A4B (AA 25.7, 256K) is the best free
    // Workers AI model: 9,091 neurons per M input and 27,273 per M output, against
    // Qwen 3.8 27B's 40,909/290,909 on the same 10,000-neuron free day. GLM 4.7 Flash
    // (5,500/36,400) is second, then Qwen 3.8 27B last: it costs several times more
    // neurons per M for a lower index (20.1).
    // 29 Dec 2026: GLM 5.3 Flash is deliberately not here. Cloudflare's own model page
    // says it is not available through standard Workers Free billing — it needs the Workers
    // Paid plan or prepaid AI Gateway credits — so recommending it would send a household
    // from a free model straight to a billed one. See the changelog entry "Select models
    // now require the Workers Paid plan".
    ("cloudflare", &[
        "@cf/google/gemma-4-26b-a4b-it",
        "@cf/zai-org/glm-4.7-flash",
        "@cf/qwen/qwen3.8-27b",
    ]),
];

/// Providers whose model list nobody reads: Cohere's is not in the OpenAI shape, and
/// Cloudflare's address needs the account. The tab says so instead of "no list yet".
const UNLISTED: &[&str] = &["cohere", "cloudflare"];

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ModelRow {
    pub id: String,
    /// US dollars per token as the provider prints them ("0" when free); None when it prints none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_price: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completion_price: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<u64>,
}

impl ModelRow {
    pub fn is_free(&self) -> bool {
        let zero = |p: &Option<String>| p.as_deref().and_then(|s| s.parse::<f64>().ok()) == Some(0.0);
        zero(&self.prompt_price) && zero(&self.completion_price)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderList {
    pub provider: String,
    /// "companion" or the reporting television's name.
    pub read_by: String,
    pub checked_at_ms: i64,
    pub models: Vec<ModelRow>,
    /// Why the list could not be read; the models are then the last good list's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Board {
    lists: BTreeMap<String, ProviderList>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Recommendation {
    pub model: String,
    pub why: String,
}

pub struct ModelBoard {
    path: PathBuf,
    board: Mutex<Board>,
}

impl ModelBoard {
    pub fn open(dir: &Path) -> ModelBoard {
        let path = dir.join(FILE);
        let mut board: Board = std::fs::read(&path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        // A provider taken out of the app (Mistral, 16 Dec 2026) leaves its last list behind.
        board.lists.retain(|p, _| PREFERENCE.iter().any(|(k, _)| k == p));
        ModelBoard { path, board: Mutex::new(board) }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Board> {
        self.board.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn lists(&self) -> Vec<ProviderList> {
        self.lock().lists.values().cloned().collect()
    }

    pub fn checked_at(&self, provider: &str) -> Option<i64> {
        self.lock().lists.get(provider).map(|l| l.checked_at_ms)
    }

    /// Keeps a fresh list; a failed read keeps the last good models beside the reason.
    pub fn record(&self, mut list: ProviderList) {
        let mut b = self.lock();
        if list.error.is_some() && list.models.is_empty() {
            if let Some(old) = b.lists.get(&list.provider) {
                list.models = old.models.clone();
            }
        }
        b.lists.insert(list.provider.clone(), list);
        if let Ok(bytes) = serde_json::to_vec(&*b) {
            if let Err(e) = std::fs::write(&self.path, bytes) {
                eprintln!("AI models: could not keep the board: {e}");
            }
        }
    }

    pub fn recommendations(&self, now_ms: i64) -> BTreeMap<String, Recommendation> {
        recommend(&self.lock().lists, now_ms)
    }
}

/// The first name on each provider's order that its live list still offers. No fresh, error-free
/// list → no recommendation for that provider.
pub fn recommend(lists: &BTreeMap<String, ProviderList>, now_ms: i64) -> BTreeMap<String, Recommendation> {
    let mut out = BTreeMap::new();
    for (provider, order) in PREFERENCE {
        let Some(list) = lists.get(*provider) else { continue };
        if list.error.is_some() || now_ms - list.checked_at_ms > STALE_AFTER_MS {
            continue;
        }
        // The router is not a catalogue entry; it stands while the catalogue has free models.
        let offered = |name: &str| {
            if name == "openrouter/free" {
                list.models.iter().any(ModelRow::is_free)
            } else {
                list.models.iter().any(|m| m.id == name)
            }
        };
        if let Some((rank, name)) = order.iter().enumerate().find(|(_, n)| offered(n)) {
            let why = if rank == 0 {
                "first choice, offered today".to_owned()
            } else {
                format!("{} is no longer offered; next on the order", order[..rank].join(", "))
            };
            out.insert((*provider).to_owned(), Recommendation { model: (*name).to_owned(), why });
        }
    }
    out
}

/// OpenRouter's public catalogue: every model with its prices. Needs no key.
pub fn parse_openrouter(body: &[u8]) -> Result<Vec<ModelRow>, String> {
    let v: Value = serde_json::from_slice(body).map_err(|e| format!("not JSON: {e}"))?;
    let data = v.get("data").and_then(Value::as_array).ok_or("no 'data' list")?;
    Ok(data
        .iter()
        .filter_map(|m| {
            let id = m.get("id")?.as_str()?.to_owned();
            let price = |k: &str| m.get("pricing").and_then(|p| p.get(k)).and_then(Value::as_str).map(str::to_owned);
            Some(ModelRow {
                id,
                prompt_price: price("prompt"),
                completion_price: price("completion"),
                context: m.get("context_length").and_then(Value::as_u64),
            })
        })
        .collect())
}

async fn read_openrouter(client: &reqwest::Client) -> Result<Vec<ModelRow>, String> {
    let resp = client.get(OPENROUTER_MODELS).timeout(Duration::from_secs(30)).send().await.map_err(|e| format!("no answer: {e}"))?;
    let code = resp.status();
    let body = resp.bytes().await.map_err(|e| format!("body not read: {e}"))?;
    if !code.is_success() {
        return Err(format!("HTTP {}: {}", code.as_u16(), String::from_utf8_lossy(&body[..body.len().min(200)])));
    }
    parse_openrouter(&body)
}

/// Checks OpenRouter's catalogue once a day (gated: not while paused, not within a day of the last).
pub fn spawn(state: Arc<AppState>) {
    tokio::spawn(async move {
        let client = match reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .user_agent(concat!("AurelisCompanion/", env!("CARGO_PKG_VERSION")))
            .build()
        {
            Ok(c) => c,
            Err(e) => {
                eprintln!("AI models: check not started: {e}");
                return;
            }
        };
        tokio::time::sleep(Duration::from_secs(120)).await;
        let mut tick = tokio::time::interval(Duration::from_secs(3600));
        loop {
            tick.tick().await;
            let now = state.wall_ms();
            if state.is_paused() || state.ai_models.checked_at("openrouter").is_some_and(|at| now - at < CHECK_EVERY_MS) {
                continue;
            }
            let list = match read_openrouter(&client).await {
                Ok(models) => {
                    eprintln!("AI models: OpenRouter lists {} models, {} free", models.len(), models.iter().filter(|m| m.is_free()).count());
                    ProviderList { provider: "openrouter".into(), read_by: "companion".into(), checked_at_ms: now, models, error: None }
                }
                Err(why) => {
                    eprintln!("AI models: OpenRouter's list not read: {why}");
                    ProviderList { provider: "openrouter".into(), read_by: "companion".into(), checked_at_ms: now, models: vec![], error: Some(why) }
                }
            };
            state.ai_models.record(list);
        }
    });
}

/// GET: what the televisions should ask. POST: a television's reading of a keyed provider's list.
pub async fn get_route(State(state): State<Arc<AppState>>, Extension(session): Extension<Session>) -> Response {
    let now = state.wall_ms();
    let lists = state.ai_models.lists();
    let checked: BTreeMap<String, i64> = lists.iter().map(|l| (l.provider.clone(), l.checked_at_ms)).collect();
    session.sealed_json(StatusCode::OK, &json!({
        "recommended": state.ai_models.recommendations(now),
        "checkedAtMs": checked,
    }))
}

pub async fn post_route(State(state): State<Arc<AppState>>, Extension(session): Extension<Session>, body: Bytes) -> Response {
    let Ok(v) = serde_json::from_slice::<Value>(&body) else {
        return session.sealed_reason(StatusCode::BAD_REQUEST, "the body is not JSON");
    };
    let Some(provider) = v.get("provider").and_then(Value::as_str).map(str::trim).filter(|p| PREFERENCE.iter().any(|(k, _)| k == p) && *p != "openrouter") else {
        return session.sealed_reason(StatusCode::BAD_REQUEST, "'provider' must be groq, gemini, glm or nvidia");
    };
    let models: Vec<ModelRow> = v.get("models").and_then(Value::as_array).map(|a| {
        a.iter().filter_map(Value::as_str).map(str::trim).filter(|s| !s.is_empty() && s.len() < 200)
            .take(500).map(|id| ModelRow { id: id.to_owned(), ..Default::default() }).collect()
    }).unwrap_or_default();
    let error = v.get("error").and_then(Value::as_str).map(|s| s.chars().take(300).collect::<String>());
    if models.is_empty() && error.is_none() {
        return session.sealed_reason(StatusCode::BAD_REQUEST, "'models' is empty and no 'error' says why");
    }
    let read_by = v.get("device").and_then(Value::as_str).unwrap_or("a television").chars().take(60).collect();
    eprintln!("AI models: {provider} list from {read_by}: {} models{}", models.len(), error.as_deref().map(|e| format!(", not read: {e}")).unwrap_or_default());
    state.ai_models.record(ProviderList { provider: provider.to_owned(), read_by, checked_at_ms: state.wall_ms(), models, error });
    session.sealed_json(StatusCode::OK, &json!({ "recommended": state.ai_models.recommendations(state.wall_ms()) }))
}

fn age(now: i64, at: i64) -> String {
    let mins = (now - at).max(0) / 60_000;
    match mins {
        0 => "just now".into(),
        1..=59 => format!("{mins} min ago"),
        60..=2879 => format!("{} h ago", mins / 60),
        _ => format!("{} days ago", mins / 1440),
    }
}

fn per_million(price: &Option<String>) -> String {
    match price.as_deref().and_then(|s| s.parse::<f64>().ok()) {
        Some(p) if p == 0.0 => "free".into(),
        Some(p) => format!("${:.2}", p * 1_000_000.0),
        None => "—".into(),
    }
}

/// A provider by the name it goes by.
pub fn provider_name(key: &str) -> &str {
    match key {
        "groq" => "Groq",
        "gemini" => "Gemini",
        "glm" => "GLM",
        "openrouter" => "OpenRouter",
        "nvidia" => "NVIDIA",
        "cohere" => "Cohere",
        "cloudflare" => "Cloudflare",
        "mistral" => "Mistral",
        "deepseek" => "DeepSeek",
        "openai" => "OpenAI",
        other => other,
    }
}

/// The "AI models" tab: Companion only.
pub fn render(board: &ModelBoard, now: i64) -> String {
    use crate::page_shell::{self, Tab};
    use crate::status_page::escape;
    let recs = board.recommendations(now);
    let lists: BTreeMap<String, ProviderList> = board.lists().into_iter().map(|l| (l.provider.clone(), l)).collect();
    let mut h = page_shell::open(Tab::AiModels, ".why{color:var(--muted);font-size:.86rem}", "");
    h.push_str(&page_shell::heading("AI models", "Which model each provider is asked for. The lists are checked once a day: OpenRouter's is read here, the others by the household's main television, which holds their keys. Only the models' names come here.", ""));
    h.push_str("<section>");
    h.push_str("<h2>What the televisions are told to ask</h2><div class=\"scroll\"><table><thead><tr><th>Provider</th><th>Model</th><th>Why</th><th>List read</th></tr></thead><tbody>");
    for (provider, _) in PREFERENCE {
        let list = lists.get(*provider);
        let (model, why) = match (recs.get(*provider), list) {
            (Some(r), _) => (escape(&r.model), escape(&r.why)),
            (None, None) if UNLISTED.contains(provider) => ("—".into(), "its model list is not read; the television keeps its own default".into()),
            (None, None) => ("—".into(), "no list yet: the television keeps its own default".into()),
            (None, Some(l)) => ("—".into(), escape(&match &l.error {
                Some(e) => format!("list not read ({e}); the television keeps its own default"),
                None if now - l.checked_at_ms > STALE_AFTER_MS => "list older than two days; the television keeps its own default".into(),
                None => "none of the ranked models is offered; the television keeps its own default".into(),
            })),
        };
        let read = list.map(|l| format!("{} by {}", age(now, l.checked_at_ms), escape(&l.read_by))).unwrap_or_else(|| "never".into());
        h.push_str(&format!("<tr><td>{}</td><td><code>{model}</code></td><td class=\"why\">{why}</td><td>{read}</td></tr>", escape(provider_name(provider))));
    }
    h.push_str("</tbody></table></div></section>");
    if let Some(or) = lists.get("openrouter") {
        let mut free: Vec<&ModelRow> = or.models.iter().filter(|m| m.is_free()).collect();
        free.sort_by(|a, b| b.context.cmp(&a.context).then_with(|| a.id.cmp(&b.id)));
        h.push_str(&format!("<section><h2>OpenRouter: {} free models today</h2>", free.len()));
        h.push_str("<p class=\"why\">Prices are OpenRouter's own, per million tokens. The free router chooses among these.</p>");
        h.push_str("<div class=\"scroll\"><table><thead><tr><th>Model</th><th class=\"num\">Context</th><th class=\"num\">Input</th><th class=\"num\">Output</th></tr></thead><tbody>");
        for m in free {
            h.push_str(&format!("<tr><td><code>{}</code></td><td class=\"num\">{}</td><td class=\"num\">{}</td><td class=\"num\">{}</td></tr>",
                escape(&m.id), m.context.map(|c| format!("{}k", c / 1000)).unwrap_or_else(|| "—".into()),
                per_million(&m.prompt_price), per_million(&m.completion_price)));
        }
        h.push_str("</tbody></table></div></section>");
    }
    for (provider, list) in &lists {
        if provider == "openrouter" || list.models.is_empty() {
            continue;
        }
        h.push_str(&format!("<section><h2>{}: {} models listed</h2><p class=\"why\">This provider's list carries no prices; its free tier is its account's own.</p><details><summary>Show them</summary><p>", escape(provider), list.models.len()));
        let ids: Vec<String> = list.models.iter().map(|m| format!("<code>{}</code>", escape(&m.id))).collect();
        h.push_str(&ids.join(" · "));
        h.push_str("</p></details></section>");
    }
    h.push_str(page_shell::CLOSE);
    h
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(provider: &str, ids: &[&str], at: i64) -> ProviderList {
        ProviderList {
            provider: provider.into(),
            read_by: "test".into(),
            checked_at_ms: at,
            models: ids.iter().map(|i| ModelRow { id: (*i).into(), ..Default::default() }).collect(),
            error: None,
        }
    }

    #[test]
    fn a_withdrawn_model_gives_way_to_the_next_on_the_order() {
        let mut lists = BTreeMap::new();
        lists.insert("groq".into(), list("groq", &["openai/gpt-oss-20b", "whisper-large-v3"], 0));
        let r = recommend(&lists, 1000);
        assert_eq!(r["groq"].model, "openai/gpt-oss-20b");
        assert!(r["groq"].why.contains("no longer offered"));
    }

    #[test]
    fn a_failed_stale_or_empty_list_recommends_nothing() {
        let mut lists = BTreeMap::new();
        let mut failed = list("gemini", &["gemini-3.5-flash-lite"], 0);
        failed.error = Some("HTTP 401".into());
        lists.insert("gemini".into(), failed);
        lists.insert("groq".into(), list("groq", &["openai/gpt-oss-120b"], 0));
        lists.insert("nvidia".into(), list("nvidia", &["some/other-model"], 0));
        let r = recommend(&lists, STALE_AFTER_MS + 1);
        assert!(r.is_empty(), "{r:?}");
        let r = recommend(&lists, 1000);
        assert_eq!(r.keys().collect::<Vec<_>>(), vec!["groq"]);
    }

    #[test]
    fn openrouter_prices_are_read_and_the_router_stands_while_free_models_exist() {
        let body = br#"{"data":[{"id":"a/free-one:free","context_length":131072,"pricing":{"prompt":"0","completion":"0"}},
            {"id":"b/paid","context_length":8000,"pricing":{"prompt":"0.000001","completion":"0.000002"}}]}"#;
        let models = parse_openrouter(body).unwrap();
        assert_eq!(models.len(), 2);
        assert!(models[0].is_free() && !models[1].is_free());
        assert_eq!(per_million(&models[1].prompt_price), "$1.00");
        let mut lists = BTreeMap::new();
        lists.insert("openrouter".into(), ProviderList { provider: "openrouter".into(), read_by: "companion".into(), checked_at_ms: 0, models, error: None });
        assert_eq!(recommend(&lists, 1)["openrouter"].model, "openrouter/free");
    }

    #[test]
    fn gemini_order_starts_with_3_8_and_keeps_lite_as_fallback() {
        let gemini = PREFERENCE
            .iter()
            .find(|(provider, _)| *provider == "gemini")
            .map(|(_, order)| *order)
            .expect("gemini must be on the board");
        assert_eq!(gemini[0], "gemini-3.8-flash");
        assert_eq!(gemini[1], "gemini-3.5-flash-lite");
        assert!(gemini.contains(&"gemini-4-hydrogen"));
        assert!(gemini.contains(&"gemini-helium"));
        // 26 Dec 2026: Gemma 4 31B-it is the last free overflow, not a replacement for 3.8.
        assert_eq!(gemini.last().copied(), Some("gemma-4-31b-it"));
    }

    #[test]
    fn nvidia_order_puts_kimi_first_and_drops_the_model_that_left_the_free_list() {
        let nvidia = PREFERENCE
            .iter()
            .find(|(provider, _)| *provider == "nvidia")
            .map(|(_, order)| *order)
            .expect("nvidia must be on the board");
        assert_eq!(nvidia[0], "moonshotai/kimi-k3.1-pro");
        assert_eq!(nvidia[1], "minimaxai/minimax-m3.1-flash");
        // 28 Dec 2026: Step 5 Preview (AA 28.5, 600B/27B, 1M, vision) is free on NIM's
        // developer tier and sits between MiniMax (29.1) and Inkling 2 Small (27.9).
        assert_eq!(nvidia[2], "stepfun-ai/step-5-preview");
        assert!(nvidia.contains(&"thinkingmachines/inkling-2-small"));
        assert!(nvidia.contains(&"z-ai/glm-5.3-flash"));
        // 27 Dec 2026: Qwen4 35B left NIM's free list, so it is not a free fallback.
        assert!(!nvidia.contains(&"qwen/qwen4-35b-a3b"), "Qwen4 35B is no longer free on NIM");
        // Strength order, not catalogue order: Step 5 (28.5) before Inkling (27.9), and
        // Inkling before GLM 5.3 (25.9).
        let at = |model: &str| nvidia.iter().position(|m| *m == model).expect("model must be on the board");
        assert!(at("stepfun-ai/step-5-preview") < at("thinkingmachines/inkling-2-small"));
        assert!(at("thinkingmachines/inkling-2-small") < at("z-ai/glm-5.3-flash"));
    }

    #[test]
    fn cloudflare_order_starts_with_the_cheaper_strong_model_and_keeps_qwen() {
        let cf = PREFERENCE
            .iter()
            .find(|(provider, _)| *provider == "cloudflare")
            .map(|(_, order)| *order)
            .expect("cloudflare must be on the board");
        // 27 Dec 2026: Gemma 4 26B-A4B (AA 25.7, 256K) is cheaper per neuron than Qwen
        // 3.8 27B (AA 20.1, 262K) by 4.4x on input and 10.7x on output, on the same
        // 10,000-neuron free day. GLM 4.7 Flash sits between them.
        assert_eq!(cf[0], "@cf/google/gemma-4-26b-a4b-it");
        assert_eq!(cf[1], "@cf/zai-org/glm-4.7-flash");
        // 29 Dec 2026: GLM 5.3 Flash is absent because Cloudflare's model page says
        // it needs the Workers Paid plan or prepaid AI Gateway credits, so it is not a free
        // fallback and must not be recommended as one.
        assert_eq!(cf[2], "@cf/qwen/qwen3.8-27b");
        assert_eq!(cf.len(), 3);
        assert!(!cf.contains(&"@cf/zai-org/glm-5.3-flash"), "GLM 5.3 Flash is Workers Paid-only");
        let at = |model: &str| cf.iter().position(|m| *m == model).expect("model must be on the board");
        assert!(at("@cf/zai-org/glm-4.7-flash") < at("@cf/qwen/qwen3.8-27b"));
    }

    #[test]
    fn groq_order_starts_with_the_production_model_not_the_preview() {
        let groq = PREFERENCE
            .iter()
            .find(|(provider, _)| *provider == "groq")
            .map(|(_, order)| *order)
            .expect("groq must be on the board");
        assert_eq!(groq[0], "openai/gpt-oss-120b");
        assert_eq!(groq[1], "qwen/qwen3.8-27b");
    }

    #[test]
    fn a_failed_read_keeps_the_last_good_models_with_its_reason() {
        let dir = std::env::temp_dir().join(format!("aimodels-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let board = ModelBoard::open(&dir);
        board.record(list("groq", &["openai/gpt-oss-120b"], 0));
        board.record(ProviderList { provider: "groq".into(), read_by: "t".into(), checked_at_ms: 5, models: vec![], error: Some("HTTP 503".into()) });
        let l = board.lists().into_iter().find(|l| l.provider == "groq").unwrap();
        assert_eq!(l.models.len(), 1);
        assert_eq!(l.error.as_deref(), Some("HTTP 503"));
        let page = render(&board, 10);
        assert!(page.contains("list not read (HTTP 503)"), "{page}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
