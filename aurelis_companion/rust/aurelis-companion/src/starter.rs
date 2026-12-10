//! The household's starter channel list: category, country, dial number and name for each
//! channel of the current lineup, and nothing else — no ids, streams, logins or viewing data.
//! Saved from the editor, served to televisions (`GET /v1/lineup/starter`) as the arbiter's
//! starting point beneath each box's own edits, and downloadable / loadable as a file.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const FILE: &str = "starter_list.json";
pub const MAX_ENTRIES: usize = 20_000;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct StarterEntry {
    pub name: String,
    pub category: String,
    #[serde(default)]
    pub country: Option<String>,
    #[serde(default)]
    pub number: Option<i32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct StarterList {
    pub version: u32,
    pub saved_at_ms: i64,
    pub entries: Vec<StarterEntry>,
}

pub fn path(dir: &Path) -> PathBuf {
    dir.join(FILE)
}

/// The list from the current lineup: hidden and adult channels left out, one entry per
/// name+country (a channel's quality variants share it), ordered by category then number then name.
pub fn from_lineup(channels: &[crate::lineup::ChannelSummary], now_ms: i64) -> StarterList {
    let mut seen = std::collections::HashSet::new();
    let mut entries: Vec<StarterEntry> = channels
        .iter()
        .filter(|c| c.hidden != Some(true) && crate::lineup::aurelis_group_key(crate::lineup::resolve_aurelis_category(c)) != Some("ADULT"))
        .filter_map(|c| {
            let name = c.name.trim();
            if name.is_empty() {
                return None;
            }
            let country = c.country_code.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_uppercase);
            if !seen.insert((name.to_lowercase(), country.clone())) {
                return None;
            }
            Some(StarterEntry {
                name: name.to_string(),
                // The group key ("NEWS", "SPORT_EXTRA") the televisions' categories are named by;
                // a household category keeps its own key.
                category: {
                    let label = crate::lineup::resolve_aurelis_category(c);
                    crate::lineup::aurelis_group_key(label).map(str::to_string).unwrap_or_else(|| label.to_string())
                },
                country,
                number: c.channel_number.filter(|n| *n > 0),
            })
        })
        .collect();
    entries.sort_by(|a, b| (&a.category, a.number.unwrap_or(i32::MAX), &a.name).cmp(&(&b.category, b.number.unwrap_or(i32::MAX), &b.name)));
    StarterList { version: 1, saved_at_ms: now_ms, entries }
}

/// Checks a list read from a file or the disk; Err says what is wrong with it.
pub fn validate(list: &StarterList) -> Result<(), String> {
    if list.version != 1 {
        return Err(format!("this is a version {} list; this Companion reads version 1", list.version));
    }
    if list.entries.is_empty() {
        return Err("the list has no channels".into());
    }
    if list.entries.len() > MAX_ENTRIES {
        return Err(format!("the list has {} channels, more than {MAX_ENTRIES}", list.entries.len()));
    }
    if let Some(bad) = list.entries.iter().position(|e| e.name.trim().is_empty() || e.category.trim().is_empty()) {
        return Err(format!("channel {} has no name or no category", bad + 1));
    }
    Ok(())
}

pub fn load(dir: &Path) -> Option<StarterList> {
    let bytes = std::fs::read(path(dir)).ok()?;
    match serde_json::from_slice::<StarterList>(&bytes) {
        Ok(list) if validate(&list).is_ok() => Some(list),
        Ok(list) => {
            eprintln!("starter list: stored list refused, {}", validate(&list).unwrap_err());
            None
        }
        Err(e) => {
            eprintln!("starter list: stored list unreadable, {e}");
            None
        }
    }
}

pub fn save(dir: &Path, list: &StarterList) -> Result<(), String> {
    validate(list)?;
    let json = serde_json::to_vec_pretty(list).map_err(|e| e.to_string())?;
    let tmp = path(dir).with_extension("json.tmp");
    std::fs::write(&tmp, json).map_err(|e| format!("cannot write the starter list: {e}"))?;
    std::fs::rename(&tmp, path(dir)).map_err(|e| format!("cannot store the starter list: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lineup::ChannelSummary;

    fn ch(id: &str, name: &str, country: &str, n: Option<i32>, hidden: bool) -> ChannelSummary {
        let mut c: ChannelSummary = serde_json::from_value(serde_json::json!({"id": id, "name": name, "updatedAtMs": 0})).unwrap();
        c.country_code = Some(country.into());
        c.channel_number = n;
        c.hidden = Some(hidden);
        c.genre = Some("News".into());
        c
    }

    #[test]
    fn the_list_holds_names_categories_and_numbers_only_once_each() {
        let list = from_lineup(
            &[ch("a", "BBC News", "gb", Some(501), false), ch("b", "BBC News", "GB", Some(502), false), ch("c", "Secret", "GB", None, true)],
            7,
        );
        assert_eq!(list.entries.len(), 1);
        let e = &list.entries[0];
        assert_eq!((e.name.as_str(), e.country.as_deref(), e.number), ("BBC News", Some("GB"), Some(501)));
        let json = serde_json::to_string(&list).unwrap();
        assert!(!json.contains("\"a\"") && !json.contains("id"), "no channel ids are stored: {json}");
    }

    #[test]
    fn a_list_round_trips_through_the_disk_and_a_bad_one_is_refused() {
        let dir = std::env::temp_dir().join(format!("starter-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let list = StarterList { version: 1, saved_at_ms: 1, entries: vec![StarterEntry { name: "ITV1".into(), category: "Entertainment".into(), country: Some("GB".into()), number: Some(103) }] };
        save(&dir, &list).unwrap();
        assert_eq!(load(&dir), Some(list));
        assert!(save(&dir, &StarterList { version: 1, saved_at_ms: 1, entries: vec![] }).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
