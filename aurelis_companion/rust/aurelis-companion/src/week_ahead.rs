//! Paired TVs provide eligible local airings. The Companion lays out the edition, preserves
//! the house's filed copy across simultaneous submissions and serves it via the sealed AI store.
use crate::{ai_store, auth::Session, state::AppState};
use axum::{body::Bytes, extract::State, http::StatusCode, response::Response, Extension};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

static PRESS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn assemble(mut issue: Value, previous: Option<&Value>, now: i64) -> Result<Value, &'static str> {
    let start = issue["weekStartMs"].as_i64().ok_or("missing start")?;
    let end = issue["weekEndMs"].as_i64().ok_or("missing end")?;
    if !(start..end).contains(&now)
        || end.saturating_sub(start) > 18 * 86400000
        || !issue["cover"].is_object()
    {
        return Err("issue outside its publication window");
    }
    let mut filed = HashMap::new();
    if let Some(old) = previous.filter(|v| v["pressKey"] == issue["pressKey"]) {
        for s in old["sections"].as_array().into_iter().flatten() {
            for item in s["items"].as_array().into_iter().flatten() {
                if let Some(id) = item["id"].as_str() {
                    filed.insert(id, item);
                }
            }
        }
        if old["cover"]["deskWrote"] == true
            && old["cover"]["id"] == issue["cover"]["id"]
            && issue["cover"]["deskWrote"] != true
        {
            issue["cover"] = old["cover"].clone();
        }
    }
    for section in issue["sections"].as_array_mut().ok_or("missing sections")? {
        let desk = matches!(section["kind"].as_str(), Some("MOVIES" | "SPORT"));
        let items = section["items"].as_array_mut().ok_or("missing items")?;
        for item in items.iter_mut() {
            if let Some(old) = item["id"].as_str().and_then(|id| filed.get(id)) {
                if old["title"] != item["title"] || old["airingStartsMs"] != item["airingStartsMs"]
                {
                    continue;
                }
                if old["deskWrote"] == true && item["deskWrote"] != true {
                    for k in ["headline", "paragraphs", "deskWrote"] {
                        item[k] = old[k].clone();
                    }
                }
                if old["review"].is_string() && item["review"].is_null() {
                    for k in ["review", "reviewer"] {
                        item[k] = old[k].clone();
                    }
                }
            }
        }
        if desk {
            items.sort_by_key(|i| (!i["review"].is_string(), i["deskWrote"] != true));
            let mut titles = HashSet::new();
            items.retain(|i| {
                i["title"]
                    .as_str()
                    .is_some_and(|t| titles.insert(t.trim().to_lowercase()))
            });
            items.truncate(6);
        }
    }
    for day in issue
        .get_mut("bigDays")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
    {
        for band in ["highlights", "primeTime"] {
            for line in day[band].as_array_mut().ok_or("missing listing band")? {
                let slots = line["slots"].as_array_mut().ok_or("missing slots")?;
                slots.retain(|s| {
                    s["startMs"]
                        .as_i64()
                        .zip(s["endMs"].as_i64())
                        .is_some_and(|(a, b)| a < b)
                });
                slots.sort_by_key(|s| s["startMs"].as_i64());
                slots.dedup_by_key(|s| s["startMs"].as_i64());
            }
        }
    }
    Ok(issue)
}

pub async fn press(
    State(state): State<Arc<AppState>>,
    Extension(session): Extension<Session>,
    body: Bytes,
) -> Response {
    let reject = |why: &str| session.sealed_reason(StatusCode::BAD_REQUEST, why);
    let Ok(mut input) = serde_json::from_slice::<Value>(&body) else {
        return reject("invalid issue");
    };
    let Some(key) = input["key"]
        .as_str()
        .filter(|s| s.starts_with("weekly-press:v1:") && s.len() < 256)
        .map(str::to_owned)
    else {
        return reject("invalid issue key");
    };
    let _lock = PRESS.lock().await;
    let now = state.wall_ms();
    let previous = ai_store::get(&state.stores.ai, &key)
        .await
        .ok()
        .flatten()
        .and_then(|(v, _)| serde_json::from_str::<Value>(v.as_str()?).ok());
    let Ok(issue) = assemble(input["issue"].take(), previous.as_ref(), now) else {
        return reject("incomplete or expired issue");
    };
    let value = Value::String(issue.to_string());
    if let Err(e) = ai_store::put(&state.stores.ai, &key, &value, now).await {
        return reject(&e.reason);
    }
    session.sealed_json(StatusCode::OK, &json!({"value":value}))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn collates_reviews_and_keeps_filed_copy() {
        let mut draft = json!({"weekStartMs":1,"weekEndMs":100,"pressKey":"GB","cover":{},
            "sections":[{"kind":"MOVIES","items":[{"id":"a","title":"A"},{"id":"b","title":"B","review":"r"},{"title":"B"}]}],
            "bigDays":[{"highlights":[{"slots":[{"startMs":8,"endMs":9},{"startMs":3,"endMs":4},{"startMs":3,"endMs":5}]}],"primeTime":[]}]});
        assert!(assemble(draft.clone(), None, 100).is_err());
        let first = assemble(draft.clone(), None, 20).unwrap();
        assert_eq!(first["sections"][0]["items"].as_array().unwrap().len(), 2);
        assert_eq!(first["sections"][0]["items"][0]["title"], "B");
        assert_eq!(
            first["bigDays"][0]["highlights"][0]["slots"][0]["startMs"],
            3
        );
        draft["sections"][0]["items"][0]["deskWrote"] = json!(true);
        draft["sections"][0]["items"][0]["headline"] = json!("Filed");
        let result = assemble(first, Some(&draft), 30).unwrap();
        assert_eq!(result["sections"][0]["items"][1]["headline"], "Filed");
    }
}
