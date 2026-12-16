//! Keysafe: encrypted vault for API keys, secrets, sources, and sensitive settings.
//! Uses the household secret for encryption. Requires explicit unlock to write.

use companion_protocol::seal::{seal, open};
use crate::household::Household;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

const KEYSAFE_FILE: &str = "keysafe.json";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KeysafeEntry {
    pub key: String,
    pub value: String,
    pub category: String,      // "api_key", "source", "credential", "setting"
    pub description: String,
    pub is_placeholder: bool,  // true = blank/default, needs unlock to replace
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KeysafeData {
    version: u32,
    entries: HashMap<String, KeysafeEntry>,
    locked: bool,              // when locked, writes to placeholder entries are rejected
}

impl Default for KeysafeData {
    fn default() -> Self {
        Self {
            version: 1,
            entries: HashMap::new(),
            locked: true, // start locked
        }
    }
}

pub struct Keysafe {
    dir: PathBuf,
    data: Mutex<KeysafeData>,
    household: Option<Household>,
    wall: crate::state::WallClock,
}

impl Keysafe {
    pub fn new(data_dir: &Path, household: Option<Household>, wall: crate::state::WallClock) -> Self {
        let dir = data_dir.join("keysafe");
        let _ = std::fs::create_dir_all(&dir);
        
        let path = dir.join(KEYSAFE_FILE);
        let data = if let Ok(content) = std::fs::read_to_string(&path) {
            serde_json::from_str::<KeysafeData>(&content).unwrap_or_default()
        } else {
            KeysafeData::default()
        };

        // Initialize with default placeholders if empty
        let mut data = data;
        if data.entries.is_empty() {
            Self::seed_defaults(&mut data);
        }
        Self::migrate_legacy_keys(&mut data);

        Self {
            dir,
            data: Mutex::new(data),
            household,
            wall,
        }
    }

    /// Renames keys written by an earlier build under a different name.
    ///
    /// `google_ai_key` became `gemini_api_key` (16 Dec 2026). An old vault keeps the name it
    /// saved until this runs; if the new name already holds a value, that one wins and the old
    /// entry is dropped. Idempotent: once renamed there is nothing left to move.
    fn migrate_legacy_keys(data: &mut KeysafeData) {
        const LEGACY: [(&str, &str); 1] = [("google_ai_key", "gemini_api_key")];
        for (old_key, new_key) in LEGACY {
            let Some(old) = data.entries.remove(old_key) else { continue };
            match data.entries.get_mut(new_key) {
                Some(current) if !current.value.trim().is_empty() => { /* keep the newer value */ }
                Some(current) => {
                    current.value = old.value;
                    current.is_placeholder = old.is_placeholder;
                    current.updated_at_ms = old.updated_at_ms;
                }
                None => {
                    data.entries.insert(
                        new_key.to_string(),
                        KeysafeEntry { key: new_key.to_string(), ..old },
                    );
                }
            }
        }
    }

    fn seed_defaults(data: &mut KeysafeData) {
        let now = 0i64;
        let defaults = vec![
            ("betfair_app_key", "api_key", "Betfair API Application Key", ""),
            ("betfair_session_token", "credential", "Betfair Session Token (auto-refreshed)", ""),
            ("iptv_provider_url", "source", "IPTV Provider M3U/XSPF URL", ""),
            ("iptv_provider_username", "credential", "IPTV Provider Username", ""),
            ("iptv_provider_password", "credential", "IPTV Provider Password", ""),
            ("epg_source_url", "source", "XMLTV EPG Source URL", ""),
            ("epg_source_username", "credential", "EPG Source Username", ""),
            ("epg_source_password", "credential", "EPG Source Password", ""),
            ("tmdb_api_key", "api_key", "TMDB API Key for artwork/metadata", ""),
            ("tvdb_api_key", "api_key", "TVDB API Key for metadata", ""),
            ("fanart_api_key", "api_key", "Fanart.tv API Key", ""),
            ("gemini_api_key", "api_key", "Gemini API Key (Google AI Studio)", ""),
            ("openai_api_key", "api_key", "OpenAI API Key", ""),
            ("anthropic_api_key", "api_key", "Anthropic API Key", ""),
            ("weather_api_key", "api_key", "Weather API Key", ""),
            ("news_api_key", "api_key", "News API Key", ""),
        ];

        for (key, category, desc, value) in defaults {
            data.entries.insert(key.to_string(), KeysafeEntry {
                key: key.to_string(),
                value: value.to_string(),
                category: category.to_string(),
                description: desc.to_string(),
                is_placeholder: value.is_empty(),
                updated_at_ms: now,
            });
        }
    }

    /// Load keysafe from disk, decrypting with household secret
    pub fn load(dir: &Path, household: &Household) -> Result<Self, String> {
        let path = dir.join("keysafe").join(KEYSAFE_FILE);
        let content = std::fs::read_to_string(&path)
            .map_err(|e| format!("cannot read keysafe: {e}"))?;
        
        let sealed = serde_json::from_str::<Vec<u8>>(&content)
            .map_err(|e| format!("keysafe is not valid sealed data: {e}"))?;
        
        let plain = open(&sealed, &household.secret)
            .ok_or_else(|| format!("keysafe decryption failed"))?;
        
        let data: KeysafeData = serde_json::from_slice(&plain)
            .map_err(|e| format!("keysafe JSON invalid: {e}"))?;
        let mut data = data;
        Self::migrate_legacy_keys(&mut data);

        Ok(Self {
            dir: dir.join("keysafe"),
            data: Mutex::new(data),
            household: Some(household.clone()),
            wall: Arc::new(|| 0), // placeholder
        })
    }

    /// Save keysafe to disk, encrypting with household secret
    pub fn save(&self) -> Result<(), String> {
        let household = self.household.as_ref()
            .ok_or("keysafe requires household to be paired")?;
        
        let data = self.data.lock().unwrap();
        let plain = serde_json::to_vec(&*data)
            .map_err(|e| format!("serialization failed: {e}"))?;
        
        let sealed = seal(&plain, &household.secret);
        
        let path = self.dir.join(KEYSAFE_FILE);
        let tmp = self.dir.join(format!("{KEYSAFE_FILE}.tmp"));
        
        std::fs::write(&tmp, serde_json::to_string(&sealed).unwrap())
            .map_err(|e| format!("write tmp failed: {e}"))?;
        std::fs::rename(&tmp, &path)
            .map_err(|e| format!("rename failed: {e}"))?;
        
        Ok(())
    }

    /// Unlock the keysafe for writing (requires explicit action)
    pub fn unlock(&self) {
        self.data.lock().unwrap().locked = false;
    }

    /// Lock the keysafe after writing
    pub fn lock(&self) {
        self.data.lock().unwrap().locked = true;
    }

    /// Check if keysafe is locked
    pub fn is_locked(&self) -> bool {
        self.data.lock().unwrap().locked
    }

    /// Get a value (works when locked)
    pub fn get(&self, key: &str) -> Option<String> {
        self.data.lock().unwrap().entries.get(key).map(|e| e.value.clone())
    }

    /// Get full entry metadata (works when locked)
    pub fn get_entry(&self, key: &str) -> Option<KeysafeEntry> {
        self.data.lock().unwrap().entries.get(key).cloned()
    }

    /// List all entries (works when locked)
    pub fn list(&self) -> Vec<KeysafeEntry> {
        self.data.lock().unwrap().entries.values().cloned().collect()
    }

    /// List entries by category
    pub fn list_by_category(&self, category: &str) -> Vec<KeysafeEntry> {
        self.data.lock().unwrap()
            .entries.values()
            .filter(|e| e.category == category)
            .cloned()
            .collect()
    }

    /// Set a value - requires unlock, and if is_placeholder, requires explicit confirmation
    pub fn set(&self, key: &str, value: String, force: bool) -> Result<(), String> {
        let mut data = self.data.lock().unwrap();
        
        if data.locked {
            return Err("Keysafe is locked. Call unlock() first.".into());
        }

        let now = (self.wall)();
        
        if let Some(entry) = data.entries.get_mut(key) {
            if entry.is_placeholder && !force {
                return Err(format!(
                    "'{}' is a placeholder. Use force=true to replace, or leave blank to keep placeholder.", 
                    key
                ));
            }
            entry.value = value;
            entry.is_placeholder = false;
            entry.updated_at_ms = now;
        } else {
            // New entry
            data.entries.insert(key.to_string(), KeysafeEntry {
                key: key.to_string(),
                value,
                category: "custom".to_string(),
                description: "User added".to_string(),
                is_placeholder: false,
                updated_at_ms: now,
            });
        }
        Ok(())
    }

    /// Set multiple values at once (for bulk import)
    pub fn set_batch(&self, entries: HashMap<String, String>, force: bool) -> Result<(), String> {
        let mut data = self.data.lock().unwrap();
        
        if data.locked {
            return Err("Keysafe is locked. Call unlock() first.".into());
        }

        let now = (self.wall)();
        
        for (key, value) in entries {
            if let Some(entry) = data.entries.get_mut(&key) {
                if entry.is_placeholder && !force {
                    return Err(format!(
                        "'{}' is a placeholder. Use force=true to replace.", 
                        key
                    ));
                }
                entry.value = value;
                entry.is_placeholder = false;
                entry.updated_at_ms = now;
            } else {
                data.entries.insert(key.clone(), KeysafeEntry {
                    key: key.clone(),
                    value,
                    category: "custom".to_string(),
                    description: "User added".to_string(),
                    is_placeholder: false,
                    updated_at_ms: now,
                });
            }
        }
        Ok(())
    }

    /// Reset a key back to placeholder (blank)
    pub fn reset_to_placeholder(&self, key: &str) -> Result<(), String> {
        let mut data = self.data.lock().unwrap();
        
        if data.locked {
            return Err("Keysafe is locked. Call unlock() first.".into());
        }

        if let Some(entry) = data.entries.get_mut(key) {
            entry.value = String::new();
            entry.is_placeholder = true;
            entry.updated_at_ms = (self.wall)();
            Ok(())
        } else {
            Err(format!("Key '{}' not found", key))
        }
    }

    /// Export all non-placeholder values (for backup/migration)
    pub fn export_values(&self) -> HashMap<String, String> {
        self.data.lock().unwrap()
            .entries.iter()
            .filter(|(_, e)| !e.value.is_empty())
            .map(|(k, e)| (k.clone(), e.value.clone()))
            .collect()
    }

    /// Import values (for restore/migration)
    pub fn import_values(&self, values: HashMap<String, String>) -> Result<(), String> {
        self.set_batch(values, true)
    }
}

// ---- HTTP Handlers ----------------------------------------------------------------------------

use crate::auth::Session;
use crate::state::AppState;
use axum::{
    extract::{Path as UrlPath, State},
    http::StatusCode,
    Extension,
};
use axum::body::Bytes;
use serde_json::{json, Value};
use std::sync::Arc as StdArc;

pub async fn list_route(
    State(state): State<StdArc<AppState>>,
    Extension(session): Extension<Session>,
) -> crate::Response {
    let list = state.keysafe.list();
    session.sealed_json(StatusCode::OK, &json!(list))
}

pub async fn get_route(
    State(state): State<StdArc<AppState>>,
    Extension(session): Extension<Session>,
    UrlPath(key): UrlPath<String>,
) -> crate::Response {
    match state.keysafe.get_entry(&key) {
        Some(entry) => session.sealed_json(StatusCode::OK, &json!(entry)),
        None => session.sealed_reason(StatusCode::NOT_FOUND, "Key not found"),
    }
}

#[derive(serde::Deserialize)]
struct SetRequest {
    value: String,
    #[serde(default)]
    force: bool,
}

pub async fn set_route(
    State(state): State<StdArc<AppState>>,
    Extension(session): Extension<Session>,
    UrlPath(key): UrlPath<String>,
    body: Bytes,
) -> crate::Response {
    let req: SetRequest = match serde_json::from_slice(&body) {
        Ok(r) => r,
        Err(e) => return session.sealed_reason(StatusCode::BAD_REQUEST, &format!("invalid JSON: {e}")),
    };

    state.keysafe.unlock();
    match state.keysafe.set(&key, req.value, req.force) {
        Ok(()) => {
            state.keysafe.lock();
            if let Err(e) = state.keysafe.save() {
                return session.sealed_reason(StatusCode::INTERNAL_SERVER_ERROR, &format!("save failed: {e}"));
            }
            session.sealed_json(StatusCode::OK, &json!({ "ok": true }))
        }
        Err(e) => {
            state.keysafe.lock();
            session.sealed_reason(StatusCode::BAD_REQUEST, &e)
        }
    }
}

pub async fn delete_route(
    State(state): State<StdArc<AppState>>,
    Extension(session): Extension<Session>,
    UrlPath(key): UrlPath<String>,
) -> crate::Response {
    state.keysafe.unlock();
    match state.keysafe.reset_to_placeholder(&key) {
        Ok(()) => {
            state.keysafe.lock();
            if let Err(e) = state.keysafe.save() {
                return session.sealed_reason(StatusCode::INTERNAL_SERVER_ERROR, &format!("save failed: {e}"));
            }
            session.sealed_json(StatusCode::OK, &json!({ "ok": true }))
        }
        Err(e) => {
            state.keysafe.lock();
            session.sealed_reason(StatusCode::NOT_FOUND, &e)
        }
    }
}

pub async fn unlock_route(
    State(state): State<StdArc<AppState>>,
    Extension(session): Extension<Session>,
) -> crate::Response {
    state.keysafe.unlock();
    session.sealed_json(StatusCode::OK, &json!({ "unlocked": true }))
}

pub async fn lock_route(
    State(state): State<StdArc<AppState>>,
    Extension(session): Extension<Session>,
) -> crate::Response {
    state.keysafe.lock();
    session.sealed_json(StatusCode::OK, &json!({ "locked": true }))
}

pub async fn export_route(
    State(state): State<StdArc<AppState>>,
    Extension(session): Extension<Session>,
) -> crate::Response {
    let values = state.keysafe.export_values();
    session.sealed_json(StatusCode::OK, &json!(values))
}

#[derive(serde::Deserialize)]
struct ImportRequest {
    values: HashMap<String, String>,
}

pub async fn import_route(
    State(state): State<StdArc<AppState>>,
    Extension(session): Extension<Session>,
    body: Bytes,
) -> crate::Response {
    let req: ImportRequest = match serde_json::from_slice(&body) {
        Ok(r) => r,
        Err(e) => return session.sealed_reason(StatusCode::BAD_REQUEST, &format!("invalid JSON: {e}")),
    };

    state.keysafe.unlock();
    match state.keysafe.import_values(req.values) {
        Ok(()) => {
            state.keysafe.lock();
            if let Err(e) = state.keysafe.save() {
                return session.sealed_reason(StatusCode::INTERNAL_SERVER_ERROR, &format!("save failed: {e}"));
            }
            session.sealed_json(StatusCode::OK, &json!({ "ok": true }))
        }
        Err(e) => {
            state.keysafe.lock();
            session.sealed_reason(StatusCode::BAD_REQUEST, &e)
        }
    }
}

pub async fn list_category_route(
    State(state): State<StdArc<AppState>>,
    Extension(session): Extension<Session>,
    UrlPath(category): UrlPath<String>,
) -> crate::Response {
    let list = state.keysafe.list_by_category(&category);
    session.sealed_json(StatusCode::OK, &json!(list))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::household::TempDir;
    use crate::state::frozen_clock;

    #[test]
    fn keysafe_create_and_load() {
        let dir = TempDir::new();
        let household = Household::create(&dir.0, [1u8; 32]).unwrap();
        let clock: crate::state::WallClock = Arc::new(|| 1000);
        
        let ks = Keysafe::new(&dir.0, Some(household.clone()), clock);
        ks.unlock();
        ks.set("test_key", "test_value".into(), true).unwrap();
        ks.lock();
        ks.save().unwrap();

        let ks2 = Keysafe::load(&dir.0, &household).unwrap();
        assert_eq!(ks2.get("test_key"), Some("test_value".into()));
    }

    #[test]
    fn placeholder_blocks_write_unless_forced() {
        let dir = TempDir::new();
        let household = Household::create(&dir.0, [1u8; 32]).unwrap();
        let clock: crate::state::WallClock = Arc::new(|| 1000);
        
        let ks = Keysafe::new(&dir.0, Some(household.clone()), clock);
        
        // Placeholder exists (e.g., betfair_app_key)
        assert!(ks.get_entry("betfair_app_key").unwrap().is_placeholder);
        
        ks.unlock();
        // Should fail without force
        assert!(ks.set("betfair_app_key", "new_value".into(), false).is_err());
        // Should succeed with force
        assert!(ks.set("betfair_app_key", "new_value".into(), true).is_ok());
        ks.lock();
    }

    #[test]
    fn locked_keysafe_rejects_writes() {
        let dir = TempDir::new();
        let household = Household::create(&dir.0, [1u8; 32]).unwrap();
        let clock: crate::state::WallClock = Arc::new(|| 1000);
        
        let ks = Keysafe::new(&dir.0, Some(household.clone()), clock);
        ks.unlock();
        ks.set("custom_key", "value".into(), true).unwrap();
        ks.lock();
        
        // Now locked - should reject
        assert!(ks.set("custom_key", "new_value".into(), true).is_err());
    }

    #[test]
    fn reset_to_placeholder_clears_value() {
        let dir = TempDir::new();
        let household = Household::create(&dir.0, [1u8; 32]).unwrap();
        let clock: crate::state::WallClock = Arc::new(|| 1000);
        
        let ks = Keysafe::new(&dir.0, Some(household.clone()), clock);
        ks.unlock();
        ks.set("test_key", "value".into(), true).unwrap();
        ks.reset_to_placeholder("test_key").unwrap();
        ks.lock();
        
        let entry = ks.get_entry("test_key").unwrap();
        assert_eq!(entry.value, "");
        assert!(entry.is_placeholder);
    }

    #[test]
    fn legacy_google_ai_key_is_renamed_to_gemini_api_key_on_load() {
        let dir = TempDir::new();
        let household = Household::create(&dir.0, [1u8; 32]).unwrap();
        let clock: crate::state::WallClock = Arc::new(|| 1000);

        // An old vault that stored the Gemini key under the pre-16-Dec name.
        let ks = Keysafe::new(&dir.0, Some(household.clone()), clock.clone());
        ks.unlock();
        ks.set("google_ai_key", "AIza-legacy-key".into(), true).unwrap();
        ks.lock();
        ks.save().unwrap();

        let ks2 = Keysafe::load(&dir.0, &household).unwrap();
        assert_eq!(ks2.get("gemini_api_key"), Some("AIza-legacy-key".into()));
        assert!(ks2.get("google_ai_key").is_none());
        assert!(!ks2.get_entry("gemini_api_key").unwrap().is_placeholder);
    }

    #[test]
    fn an_existing_gemini_api_key_wins_over_the_legacy_name() {
        let dir = TempDir::new();
        let household = Household::create(&dir.0, [1u8; 32]).unwrap();
        let clock: crate::state::WallClock = Arc::new(|| 1000);

        let ks = Keysafe::new(&dir.0, Some(household.clone()), clock);
        ks.unlock();
        ks.set("google_ai_key", "AIza-old".into(), true).unwrap();
        ks.set("gemini_api_key", "AIza-new".into(), true).unwrap();
        ks.lock();
        ks.save().unwrap();

        let ks2 = Keysafe::load(&dir.0, &household).unwrap();
        assert_eq!(ks2.get("gemini_api_key"), Some("AIza-new".into()));
        assert!(ks2.get("google_ai_key").is_none());
    }
}