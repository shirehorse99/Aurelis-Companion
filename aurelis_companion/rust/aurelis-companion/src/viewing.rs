//! `/v1/viewing/report`: what the household watched, on every television, by profile.
//!
//! Each television keeps its own viewing log, so a profile's taste was split between boxes: one held
//! 531 sessions and another 3 (22 Dec 2026). A television sends its whole window, which replaces what it
//! sent before, and is answered with everybody else's. Sent whole, the same report twice changes nothing
//! and a row erased on the television is gone here at its next report. A profile deleted on one television
//! stays deleted: its rows are refused from every other one too.
//!
//! It stays in this house: sealed on the wire, kept in the paired household's store and emptied by
//! unpairing. No AI job reads it.
use crate::{ai_store, auth::Session, state::AppState};
use axum::{body::Bytes, extract::State, http::StatusCode, response::Response, Extension};
use serde_json::{json, Map, Value};
use std::sync::Arc;

const KEY: &str = "viewing:v1";
/// Profile ids are never used twice, so a deleted one can be refused for good.
const DELETED: &str = "viewing-deleted:v1";
const MAX_DELETED: usize = 100;
const WINDOW_MS: i64 = 90 * 86_400_000;
/// Newest first. Eight televisions' worth fits the store's 1 MiB limit.
const MAX_ROWS: usize = 1_500;
const MAX_TOTAL_BYTES: usize = 900 * 1024;
const MAX_TITLE: usize = 160;

/// One television asks at a time: the record is read, changed and written back.
static BOOK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// The row as kept: `[profile, title, section, category, hour, startedAt, dwell, programmeStart]`.
fn clean(row: &Value, now: i64) -> Option<Value> {
    let r = row.as_array().filter(|r| r.len() == 8)?;
    let text = |i: usize| r[i].as_str().map(|s| s.chars().take(MAX_TITLE).collect::<String>());
    let (profile, title) = (text(0)?, text(1)?);
    let (hour, started, dwell) = (r[4].as_i64()?, r[5].as_i64()?, r[6].as_i64()?);
    let sound = !profile.is_empty() && !title.is_empty() && (0..24).contains(&hour) && dwell > 0;
    if !sound || started > now || started < now - WINDOW_MS {
        return None;
    }
    Some(json!([profile, title, text(2), text(3), hour, started, dwell, r[7].as_i64()]))
}

fn started(row: &Value) -> i64 {
    row[5].as_i64().unwrap_or(0)
}

/// Puts `mine` in place of what this television sent before, drops what is too old and every row of a
/// profile in `forget`, and gives back the other televisions' rows, newest first.
fn merge(book: &mut Map<String, Value>, from: &str, mine: &[Value], forget: &[String], now: i64) -> Vec<Value> {
    let mut rows: Vec<Value> = mine.iter().filter_map(|r| clean(r, now)).collect();
    rows.sort_by_key(|r| -started(r));
    rows.truncate(MAX_ROWS);
    book.insert(from.to_string(), Value::Array(rows));
    for held in book.values_mut() {
        if let Some(list) = held.as_array_mut() {
            list.retain(|r| started(r) >= now - WINDOW_MS && !forget.iter().any(|p| r[0] == p.as_str()));
        }
    }
    book.retain(|_, held| held.as_array().is_some_and(|l| !l.is_empty()));
    // Too much to keep: the oldest tenth goes from the fullest television until it fits.
    while serde_json::to_vec(&*book).map(|b| b.len()).unwrap_or(0) > MAX_TOTAL_BYTES {
        let Some(list) = book.values_mut().filter_map(Value::as_array_mut).max_by_key(|l| l.len()) else { break };
        let keep = list.len() * 9 / 10;
        list.truncate(keep);
    }
    let mut others: Vec<Value> = book.iter().filter(|(k, _)| *k != from).filter_map(|(_, v)| v.as_array()).flatten().cloned().collect();
    others.sort_by_key(|r| -started(r));
    others
}

pub async fn report(State(state): State<Arc<AppState>>, Extension(session): Extension<Session>, body: Bytes) -> Response {
    let reject = |why: &str| session.sealed_reason(StatusCode::BAD_REQUEST, why);
    let Ok(input) = serde_json::from_slice::<Value>(&body) else {
        return reject("the viewing report is not JSON");
    };
    let Some(from) = input["box"].as_str().filter(|s| !s.is_empty() && s.len() <= 64) else {
        return reject("'box' must name the television");
    };
    let Some(mine) = input["rows"].as_array() else {
        return reject("'rows' must be a list");
    };
    let _one = BOOK.lock().await;
    let now = state.wall_ms();
    let mut book = match ai_store::get(&state.stores.ai, KEY).await {
        Ok(Some((Value::Object(held), _))) => held,
        Ok(_) => Map::new(),
        Err(why) => {
            eprintln!("viewing: {why}; starting again");
            Map::new()
        }
    };
    let mut deleted: Vec<String> = match ai_store::get(&state.stores.ai, DELETED).await {
        Ok(Some((held, _))) => serde_json::from_value(held).unwrap_or_default(),
        _ => Vec::new(),
    };
    for p in input["forget"].as_array().into_iter().flatten().filter_map(Value::as_str).filter(|p| p.len() <= 64) {
        if !deleted.iter().any(|d| d == p) {
            deleted.push(p.to_string());
        }
    }
    let spare = deleted.len().saturating_sub(MAX_DELETED);
    deleted.drain(..spare);
    let others = merge(&mut book, from, mine, &deleted, now);
    let televisions = book.len();
    let saved = match ai_store::put(&state.stores.ai, DELETED, &json!(deleted), now).await {
        Ok(()) => ai_store::put(&state.stores.ai, KEY, &Value::Object(book), now).await,
        refused => refused,
    };
    if let Err(e) = saved {
        eprintln!("viewing: {}", e.reason);
        return session.sealed_reason(StatusCode::INSUFFICIENT_STORAGE, &e.reason);
    }
    session.sealed_json(StatusCode::OK, &json!({ "rows": others, "televisions": televisions }))
}

#[cfg(test)]
mod tests {
    use super::*;
    const NOW: i64 = 1_797_000_000_000;

    fn row(profile: &str, title: &str, started: i64) -> Value {
        json!([profile, title, "DRAMAS", null, 21, started, 3_600_000, started])
    }

    #[test]
    fn each_television_is_answered_with_the_others_rows_only() {
        let mut book = Map::new();
        assert!(merge(&mut book, "a", &[row("p", "Vera", NOW - 10), row("p", "Luther", NOW - 5)], &[], NOW).is_empty());
        let others = merge(&mut book, "b", &[row("p", "Silo", NOW - 7)], &[], NOW);
        assert_eq!(others.iter().map(|r| r[1].as_str().unwrap()).collect::<Vec<_>>(), ["Luther", "Vera"]);
        assert_eq!(merge(&mut book, "a", &[], &[], NOW).len(), 1, "an empty report takes that television's rows out");
        assert_eq!(book.len(), 1);
    }

    #[test]
    fn a_report_replaces_the_last_one() {
        let mut book = Map::new();
        for _ in 0..3 {
            merge(&mut book, "a", &[row("p", "Vera", NOW - 10)], &[], NOW);
        }
        assert_eq!(book["a"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn a_deleted_profile_goes_from_every_television() {
        let mut book = Map::new();
        merge(&mut book, "a", &[row("gone", "Vera", NOW - 10), row("p", "Silo", NOW - 9)], &[], NOW);
        let others = merge(&mut book, "b", &[], &["gone".to_string()], NOW);
        assert_eq!(others.len(), 1);
        assert!(!Value::Object(book).to_string().contains("Vera"));
    }

    #[test]
    fn old_future_and_broken_rows_are_left_out() {
        let mut book = Map::new();
        let bad = [row("p", "Old", NOW - WINDOW_MS - 1), row("p", "Tomorrow", NOW + 1), row("", "Nobody", NOW - 1), row("p", "", NOW - 1), json!(["p", "Short"]), json!("x")];
        merge(&mut book, "a", &bad, &[], NOW);
        assert!(book.is_empty());
    }

    #[test]
    fn the_record_always_fits_its_store() {
        let mut book = Map::new();
        let long = "x".repeat(400);
        for tv in 0..9 {
            let rows: Vec<Value> = (0..2_000).map(|i| row("p", &long, NOW - i)).collect();
            merge(&mut book, &format!("tv{tv}"), &rows, &[], NOW);
        }
        assert!(serde_json::to_vec(&book).unwrap().len() <= MAX_TOTAL_BYTES);
        assert_eq!(book.len(), 9, "every television keeps some");
    }
}
