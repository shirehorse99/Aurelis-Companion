//! Headless Household DVR: scheduled captures, metadata persistence, stream pump and range streaming.

use crate::guide_store::describe_err;
use crate::bundle_store::write_atomic;
use crate::state::{AppState, WallClock};
use axum::body::Body;
use axum::extract::{Path as UrlPath, Request, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Extension;
use futures_util::StreamExt;
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::Sha256;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio_util::io::ReaderStream;

pub const DIR_NAME: &str = "dvr";
pub const FILES_DIR: &str = "files";
pub const RECORDINGS_FILE: &str = "recordings.json";
pub const STREAM_TOKEN_VALIDITY_MS: i64 = 24 * 3600 * 1000; // 24 hours
pub const AUTO_PRUNE_WATERMARK_MB: u64 = 5120; // 5 GB floor before auto-pruning old unprotected captures
pub const DEFAULT_PADDING_BEFORE_MS: i64 = 60_000; // 60 seconds
pub const DEFAULT_PADDING_AFTER_MS: i64 = 120_000; // 120 seconds

type HmacSha256 = Hmac<Sha256>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RecordingStatus {
    Scheduled,
    Recording,
    Finished,
    Partial,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordingEntry {
    pub id: String,
    pub channel_id: String,
    pub channel_name: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub stream_url: String,
    pub scheduled_start_ms: i64,
    pub scheduled_end_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actual_start_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actual_end_ms: Option<i64>,
    pub status: RecordingStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_name: Option<String>,
    #[serde(default)]
    pub bytes_written: u64,
    pub scheduled_by_device: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_reason: Option<String>,
    pub created_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub playback_url: Option<String>,
    #[serde(default)]
    pub protected: bool,
    #[serde(default)]
    pub padding_before_ms: i64,
    #[serde(default)]
    pub padding_after_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catchup_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub series_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub episode_number: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub episode_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub programme_year: Option<String>,
}

/// Conflict resolution strategy for overlapping recordings
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConflictStrategy {
    /// Reject the new recording (default)
    Reject,
    /// Trim the new recording to avoid overlap
    TrimNew,
    /// Trim the existing recording to make room
    TrimExisting,
    /// Split the new recording into two parts (before and after overlap)
    SplitNew,
    /// Cancel the existing recording
    CancelExisting,
    /// Cancel both recordings
    CancelBoth,
}

impl Default for ConflictStrategy {
    fn default() -> Self {
        Self::Reject
    }
}

/// Information about a scheduling conflict
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConflictInfo {
    pub existing_recording_id: String,
    pub existing_title: String,
    pub existing_channel_id: String,
    pub existing_channel_name: String,
    pub existing_start_ms: i64,
    pub existing_end_ms: i64,
    pub existing_padding_before_ms: i64,
    pub existing_padding_after_ms: i64,
    pub overlap_start_ms: i64,
    pub overlap_end_ms: i64,
    pub overlap_duration_ms: i64,
    pub suggested_trim_new_start_ms: Option<i64>,
    pub suggested_trim_new_end_ms: Option<i64>,
    pub suggested_trim_existing_start_ms: Option<i64>,
    pub suggested_trim_existing_end_ms: Option<i64>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckConflictRequest {
    pub channel_id: String,
    pub start_ms: i64,
    pub end_ms: i64,
    pub padding_before_ms: i64,
    pub padding_after_ms: i64,
    pub exclude_recording_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolveConflictRequest {
    pub strategy: ConflictStrategy,
    pub new_recording: ScheduleRequest,
    pub conflict_info: ConflictInfo,
}

/// Recurrence pattern for series recordings
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "type")]
pub enum RecurrencePattern {
    /// Record daily
    Daily,
    /// Record on specific weekdays (1=Mon, 7=Sun)
    Weekly { days: Vec<u8> },
    /// Record weekdays only (Mon-Fri)
    Weekdays,
    /// Record weekends only (Sat-Sun)
    Weekends,
    /// Custom cron-like expression (future extensibility)
    #[serde(skip)]
    Custom(String),
}

impl Default for RecurrencePattern {
    fn default() -> Self {
        Self::Weekly { days: vec![] }
    }
}

/// Series recording rule - links EPG series to recurring recordings
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SeriesRecordingRule {
    pub id: String,
    pub channel_id: String,
    pub channel_name: String,
    pub series_title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub episode_number: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub episode_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub programme_year: Option<String>,
    pub stream_url: String,
    pub recurrence: RecurrencePattern,
    #[serde(default)]
    pub new_episodes_only: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_date_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_date_ms: Option<i64>,
    pub padding_before_ms: i64,
    pub padding_after_ms: i64,
    pub created_at_ms: i64,
    pub created_by_device: String,
    #[serde(default)]
    pub active: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SeriesScheduleRequest {
    pub channel_id: String,
    pub channel_name: String,
    pub series_title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub episode_number: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub episode_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub programme_year: Option<String>,
    pub stream_url: String,
    pub recurrence: RecurrencePattern,
    #[serde(default)]
    pub new_episodes_only: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_date_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_date_ms: Option<i64>,
    #[serde(default)]
    pub padding_before_ms: i64,
    #[serde(default)]
    pub padding_after_ms: i64,
    pub device_name: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScheduleRequest {
    pub channel_id: String,
    pub channel_name: String,
    pub title: String,
    #[serde(default)]
    pub description: Option<String>,
    pub stream_url: String,
    pub start_ms: i64,
    pub end_ms: i64,
    pub device_name: String,
    #[serde(default)]
    pub padding_before_ms: i64,
    #[serde(default)]
    pub padding_after_ms: i64,
    #[serde(default)]
    pub epg_programme_id: Option<String>,
}

/// External Scheduler API request/response types
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalScheduleRequest {
    pub channel_id: String,
    pub channel_name: String,
    pub title: String,
    #[serde(default)]
    pub description: Option<String>,
    pub stream_url: String,
    pub start_ms: i64,
    pub end_ms: i64,
    #[serde(default)]
    pub device_name: Option<String>,
    #[serde(default)]
    pub padding_before_ms: Option<i64>,
    #[serde(default)]
    pub padding_after_ms: Option<i64>,
    #[serde(default)]
    pub protected: Option<bool>,
    #[serde(default)]
    pub catchup_url: Option<String>,
    #[serde(default)]
    pub series_title: Option<String>,
    #[serde(default)]
    pub episode_number: Option<String>,
    #[serde(default)]
    pub episode_title: Option<String>,
    #[serde(default)]
    pub programme_year: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ExternalListFilter {
    #[serde(default)]
    pub status: Option<RecordingStatus>,
    #[serde(default)]
    pub channel_id: Option<String>,
    #[serde(default)]
    pub from_ms: Option<i64>,
    #[serde(default)]
    pub to_ms: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiskInfo {
    pub used_bytes: u64,
    pub used_mb: u64,
    pub free_mb: u64,
    pub pressure: DiskPressure,
}

#[derive(Serialize, Deserialize)]
struct StoredRecordings {
    version: u32,
    recordings: Vec<RecordingEntry>,
}

const SERIES_RULES_FILE: &str = "series_rules.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DiskPressure {
    /// Plenty of space available
    Normal,
    /// Below warning threshold (default: 5GB) - start considering pruning
    Warning,
    /// Below critical threshold (default: 2GB) - aggressive pruning
    Critical,
    /// Below emergency threshold (default: 1GB) - emergency pruning (including protected if needed)
    Emergency,
}

/// Recording lifecycle event for notifications
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RecordingEvent {
    /// Recording started
    Started {
        id: String,
        title: String,
        channel_name: String,
        scheduled_start_ms: i64,
        actual_start_ms: i64,
    },
    /// Recording finished successfully
    Finished {
        id: String,
        title: String,
        channel_name: String,
        scheduled_start_ms: i64,
        actual_start_ms: i64,
        actual_end_ms: i64,
        bytes_written: u64,
    },
    /// Recording failed
    Failed {
        id: String,
        title: String,
        channel_name: String,
        scheduled_start_ms: i64,
        error: String,
    },
    /// Recording was cancelled
    Cancelled {
        id: String,
        title: String,
        channel_name: String,
        scheduled_start_ms: i64,
        reason: Option<String>,
    },
    /// Recording was pruned (deleted to free space)
    Pruned {
        id: String,
        title: String,
        channel_name: String,
        scheduled_start_ms: i64,
    },
}

/// Callback type for recording event notifications
pub type RecordingEventCallback = Arc<dyn Fn(RecordingEvent) + Send + Sync>;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredSeriesRules {
    version: u32,
    rules: Vec<SeriesRecordingRule>,
}

pub struct DvrStore {
    dir: PathBuf,
    files_dir: PathBuf,
    recordings: Mutex<HashMap<String, RecordingEntry>>,
    series_rules: Mutex<HashMap<String, SeriesRecordingRule>>,
    gate: tokio::sync::Mutex<()>,
    wall: WallClock,
    total_bytes: AtomicU64,
    event_callback: Mutex<Option<RecordingEventCallback>>,
}

fn generate_id() -> String {
    let mut bytes = [0u8; 16];
    rand::RngCore::fill_bytes(&mut rand::thread_rng(), &mut bytes);
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

impl DvrStore {
    pub fn open(data_dir: &Path, wall: WallClock) -> Arc<DvrStore> {
        let dir = data_dir.join(DIR_NAME);
        let files_dir = dir.join(FILES_DIR);
        let _ = std::fs::create_dir_all(&files_dir);

        let mut recordings = HashMap::new();
        let mut total_bytes = 0u64;

        let index_path = dir.join(RECORDINGS_FILE);
        if let Ok(content) = std::fs::read_to_string(&index_path) {
            if let Ok(stored) = serde_json::from_str::<StoredRecordings>(&content) {
                for mut entry in stored.recordings {
                    let file = files_dir.join(format!("{}.ts", entry.id));
                    if let Ok(meta) = std::fs::metadata(&file) {
                        let actual_len = meta.len();
                        entry.bytes_written = actual_len;
                        total_bytes += actual_len;
                    }
                    recordings.insert(entry.id.clone(), entry);
                }
            }
        }

        // Load series rules
        let mut series_rules = HashMap::new();
        let series_path = dir.join(SERIES_RULES_FILE);
        if let Ok(content) = std::fs::read_to_string(&series_path) {
            if let Ok(stored) = serde_json::from_str::<StoredSeriesRules>(&content) {
                for rule in stored.rules {
                    series_rules.insert(rule.id.clone(), rule);
                }
            }
        }

        Arc::new(DvrStore {
            dir,
            files_dir,
            recordings: Mutex::new(recordings),
            series_rules: Mutex::new(series_rules),
            gate: tokio::sync::Mutex::new(()),
            wall,
            total_bytes: AtomicU64::new(total_bytes),
            event_callback: Mutex::new(None),
        })
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<String, RecordingEntry>> {
        self.recordings.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn persist_locked(&self, map: &HashMap<String, RecordingEntry>) -> Result<(), String> {
        let mut list: Vec<RecordingEntry> = map.values().cloned().collect();
        list.sort_by_key(|r| r.scheduled_start_ms);
        let stored = StoredRecordings { version: 1, recordings: list };
        let bytes = serde_json::to_vec_pretty(&stored).map_err(|e| format!("serialization error: {e}"))?;
        write_atomic(&self.dir, RECORDINGS_FILE, &bytes)
    }

    fn persist_series_rules_locked(&self, map: &HashMap<String, SeriesRecordingRule>) -> Result<(), String> {
        let mut list: Vec<SeriesRecordingRule> = map.values().cloned().collect();
        list.sort_by_key(|r| r.created_at_ms);
        let stored = StoredSeriesRules { version: 1, rules: list };
        let bytes = serde_json::to_vec_pretty(&stored).map_err(|e| format!("serialization error: {e}"))?;
        write_atomic(&self.dir, SERIES_RULES_FILE, &bytes)
    }

    /// Set the callback for recording event notifications
    pub fn set_event_callback(&self, callback: RecordingEventCallback) {
        let mut lock = self.event_callback.lock().unwrap_or_else(|e| e.into_inner());
        *lock = Some(callback);
    }

    /// Remove the event callback
    pub fn clear_event_callback(&self) {
        let mut lock = self.event_callback.lock().unwrap_or_else(|e| e.into_inner());
        *lock = None;
    }

    /// Emit a recording event to the callback if set
    fn emit_event(&self, event: RecordingEvent) {
        let lock = self.event_callback.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(cb) = lock.as_ref() {
            cb(event);
        }
    }

    fn lock_series(&self) -> MutexGuard<'_, HashMap<String, SeriesRecordingRule>> {
        self.series_rules.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn schedule(&self, req: ScheduleRequest, free_disk_mb: u64) -> Result<RecordingEntry, (StatusCode, String)> {
        let now = (self.wall)();
        if req.end_ms <= req.start_ms {
            return Err((StatusCode::BAD_REQUEST, "recording end time must be after start time".to_string()));
        }
        if req.end_ms <= now {
            return Err((StatusCode::BAD_REQUEST, "recording is already in the past".to_string()));
        }
        if free_disk_mb < crate::host::MIN_FREE_DISK_MB {
            return Err((
                StatusCode::SERVICE_UNAVAILABLE,
                format!("Companion free disk ({free_disk_mb} MB) is below 2048 MB floor"),
            ));
        }

        let mut lock = self.lock();

        // Check for conflicting overlap on the same channel
        for existing in lock.values() {
            if existing.channel_id == req.channel_id
                && matches!(existing.status, RecordingStatus::Scheduled | RecordingStatus::Recording)
            {
                let overlap = !(req.end_ms <= existing.scheduled_start_ms || req.start_ms >= existing.scheduled_end_ms);
                if overlap {
                    return Err((
                        StatusCode::CONFLICT,
                        format!("channel '{}' is already scheduled during that time window", req.channel_name),
                    ));
                }
            }
        }

        let id = generate_id();
        let file_name = format!("{id}.ts");
        
        // Apply padding defaults if not provided
        let padding_before = if req.padding_before_ms > 0 { req.padding_before_ms } else { DEFAULT_PADDING_BEFORE_MS };
        let padding_after = if req.padding_after_ms > 0 { req.padding_after_ms } else { DEFAULT_PADDING_AFTER_MS };
        
        let entry = RecordingEntry {
            id: id.clone(),
            channel_id: req.channel_id,
            channel_name: req.channel_name,
            title: req.title,
            description: req.description,
            stream_url: req.stream_url,
            scheduled_start_ms: req.start_ms,
            scheduled_end_ms: req.end_ms,
            actual_start_ms: None,
            actual_end_ms: None,
            status: RecordingStatus::Scheduled,
            file_name: Some(file_name),
            bytes_written: 0,
            scheduled_by_device: req.device_name,
            failure_reason: None,
            created_at_ms: now,
            playback_url: None,
            protected: false,
            padding_before_ms: padding_before,
            padding_after_ms: padding_after,
            catchup_url: None,
            series_title: None,
            episode_number: None,
            episode_title: None,
            programme_year: None,
        };

        lock.insert(id, entry.clone());
        if let Err(e) = self.persist_locked(&lock) {
            return Err((StatusCode::INTERNAL_SERVER_ERROR, format!("failed to persist recording: {e}")));
        }

        Ok(entry)
    }

    /// Schedule a recording from an EPG programme.
    /// This applies padding and validates the programme exists in the guide.
    pub fn schedule_from_epg(
        &self,
        channel_id: &str,
        channel_name: &str,
        programme: &xmltv_parser::EntryOut,
        stream_url: String,
        device_name: String,
        padding_before_ms: i64,
        padding_after_ms: i64,
        free_disk_mb: u64,
    ) -> Result<RecordingEntry, (StatusCode, String)> {
        let now = (self.wall)();
        if free_disk_mb < crate::host::MIN_FREE_DISK_MB {
            return Err((
                StatusCode::SERVICE_UNAVAILABLE,
                format!("Companion free disk ({free_disk_mb} MB) is below 2048 MB floor"),
            ));
        }

        let start_ms = programme.start_time;
        let end_ms = programme.end_time;
        
        if end_ms <= start_ms {
            return Err((StatusCode::BAD_REQUEST, "programme end time must be after start time".to_string()));
        }
        if end_ms <= now {
            return Err((StatusCode::BAD_REQUEST, "programme is already in the past".to_string()));
        }

        // Apply padding
        let padded_start = start_ms.saturating_sub(padding_before_ms);
        let padded_end = end_ms.saturating_add(padding_after_ms);

        // Check for conflicts
        let mut lock = self.lock();
        for existing in lock.values() {
            if existing.channel_id == channel_id
                && matches!(existing.status, RecordingStatus::Scheduled | RecordingStatus::Recording)
            {
                let overlap = !(padded_end <= existing.scheduled_start_ms || padded_start >= existing.scheduled_end_ms);
                if overlap {
                    return Err((
                        StatusCode::CONFLICT,
                        format!("channel '{}' is already scheduled during that time window", channel_name),
                    ));
                }
            }
        }

        let id = generate_id();
        let file_name = format!("{id}.ts");
        
        let padding_before = if padding_before_ms > 0 { padding_before_ms } else { DEFAULT_PADDING_BEFORE_MS };
        let padding_after = if padding_after_ms > 0 { padding_after_ms } else { DEFAULT_PADDING_AFTER_MS };
        
        // Note: catchup_url would need to come from channel configuration
        // For now, set to None - can be enhanced later with channel-specific catchup URL
        let catchup_url = None;
        
        let entry = RecordingEntry {
            id: id.clone(),
            channel_id: channel_id.to_string(),
            channel_name: channel_name.to_string(),
            title: programme.title.clone(),
            description: programme.description.clone(),
            stream_url,
            scheduled_start_ms: start_ms,
            scheduled_end_ms: end_ms,
            actual_start_ms: None,
            actual_end_ms: None,
            status: RecordingStatus::Scheduled,
            file_name: Some(file_name),
            bytes_written: 0,
            scheduled_by_device: device_name,
            failure_reason: None,
            created_at_ms: (self.wall)(),
            playback_url: None,
            protected: false,
            padding_before_ms: padding_before,
            padding_after_ms: padding_after,
            catchup_url,
            series_title: None,
            episode_number: None,
            episode_title: None,
            programme_year: None,
        };

        lock.insert(id, entry.clone());
        if let Err(e) = self.persist_locked(&lock) {
            return Err((StatusCode::INTERNAL_SERVER_ERROR, format!("failed to persist recording: {e}")));
        }

        Ok(entry)
    }

    /// Schedule a series recording rule.
    /// This creates a rule that will match future EPG programmes and schedule recordings.
    pub fn schedule_series(&self, req: SeriesScheduleRequest, free_disk_mb: u64) -> Result<SeriesRecordingRule, (StatusCode, String)> {
        let now = (self.wall)();
        if free_disk_mb < crate::host::MIN_FREE_DISK_MB {
            return Err((
                StatusCode::SERVICE_UNAVAILABLE,
                format!("Companion free disk ({free_disk_mb} MB) is below 2048 MB floor"),
            ));
        }

        let mut lock = self.lock_series();

        let id = generate_id();
        let padding_before = if req.padding_before_ms > 0 { req.padding_before_ms } else { DEFAULT_PADDING_BEFORE_MS };
        let padding_after = if req.padding_after_ms > 0 { req.padding_after_ms } else { DEFAULT_PADDING_AFTER_MS };

        let rule = SeriesRecordingRule {
            id: id.clone(),
            channel_id: req.channel_id,
            channel_name: req.channel_name,
            series_title: req.series_title,
            episode_number: req.episode_number,
            episode_title: req.episode_title,
            programme_year: req.programme_year,
            stream_url: req.stream_url,
            recurrence: req.recurrence,
            new_episodes_only: req.new_episodes_only,
            start_date_ms: req.start_date_ms,
            end_date_ms: req.end_date_ms,
            padding_before_ms: padding_before,
            padding_after_ms: padding_after,
            created_at_ms: now,
            created_by_device: req.device_name,
            active: true,
        };

        lock.insert(id, rule.clone());
        if let Err(e) = self.persist_series_rules_locked(&lock) {
            return Err((StatusCode::INTERNAL_SERVER_ERROR, format!("failed to persist series rule: {e}")));
        }

        Ok(rule)
    }

    pub fn list_series_rules(&self) -> Vec<SeriesRecordingRule> {
        let lock = self.lock_series();
        let mut list: Vec<SeriesRecordingRule> = lock.values().cloned().collect();
        list.sort_by_key(|r| r.created_at_ms);
        list
    }

    pub fn get_series_rule(&self, id: &str) -> Option<SeriesRecordingRule> {
        self.lock_series().get(id).cloned()
    }

    pub fn delete_series_rule(&self, id: &str) -> Result<(), (StatusCode, String)> {
        let mut lock = self.lock_series();
        if lock.remove(id).is_none() {
            return Err((StatusCode::NOT_FOUND, "series rule not found".to_string()));
        }
        let _ = self.persist_series_rules_locked(&lock);
        Ok(())
    }

    /// Check for conflicts with a proposed recording time
    pub fn check_conflicts(&self, req: &CheckConflictRequest) -> Vec<ConflictInfo> {
        let lock = self.lock();
        let padded_start = req.start_ms.saturating_sub(req.padding_before_ms);
        let padded_end = req.end_ms.saturating_add(req.padding_after_ms);
        
        let mut conflicts = Vec::new();
        
        for existing in lock.values() {
            if existing.channel_id != req.channel_id {
                continue;
            }
            if !matches!(existing.status, RecordingStatus::Scheduled | RecordingStatus::Recording) {
                continue;
            }
            if let Some(exclude_id) = &req.exclude_recording_id {
                if existing.id == *exclude_id {
                    continue;
                }
            }
            
            let existing_padded_start = existing.scheduled_start_ms.saturating_sub(existing.padding_before_ms);
            let existing_padded_end = existing.scheduled_end_ms.saturating_add(existing.padding_after_ms);
            
            let overlap_start = padded_start.max(existing_padded_start);
            let overlap_end = padded_end.min(existing_padded_end);
            
            if overlap_start < overlap_end {
                let overlap_duration = overlap_end - overlap_start;
                
                // Calculate suggested trim times
                let suggested_trim_new_start = if overlap_start == padded_start {
                    Some(overlap_end)
                } else {
                    None
                };
                let suggested_trim_new_end = if overlap_end == padded_end {
                    Some(overlap_start)
                } else {
                    None
                };
                let suggested_trim_existing_start = if overlap_start == existing_padded_start {
                    Some(overlap_end)
                } else {
                    None
                };
                let suggested_trim_existing_end = if overlap_end == existing_padded_end {
                    Some(overlap_start)
                } else {
                    None
                };
                
                conflicts.push(ConflictInfo {
                    existing_recording_id: existing.id.clone(),
                    existing_title: existing.title.clone(),
                    existing_channel_id: existing.channel_id.clone(),
                    existing_channel_name: existing.channel_name.clone(),
                    existing_start_ms: existing.scheduled_start_ms,
                    existing_end_ms: existing.scheduled_end_ms,
                    existing_padding_before_ms: existing.padding_before_ms,
                    existing_padding_after_ms: existing.padding_after_ms,
                    overlap_start_ms: overlap_start,
                    overlap_end_ms: overlap_end,
                    overlap_duration_ms: overlap_duration,
                    suggested_trim_new_start_ms: suggested_trim_new_start,
                    suggested_trim_new_end_ms: suggested_trim_new_end,
                    suggested_trim_existing_start_ms: suggested_trim_existing_start,
                    suggested_trim_existing_end_ms: suggested_trim_existing_end,
                });
            }
        }
        
        conflicts
    }

    /// Resolve a conflict by applying the specified strategy
    pub fn resolve_conflict(&self, req: &ResolveConflictRequest, free_disk_mb: u64) -> Result<RecordingEntry, (StatusCode, String)> {
        let conflicts = self.check_conflicts(&CheckConflictRequest {
            channel_id: req.new_recording.channel_id.clone(),
            start_ms: req.new_recording.start_ms,
            end_ms: req.new_recording.end_ms,
            padding_before_ms: req.new_recording.padding_before_ms,
            padding_after_ms: req.new_recording.padding_after_ms,
            exclude_recording_id: None,
        });
        
        // Verify the conflict matches
        if !conflicts.iter().any(|c| c.existing_recording_id == req.conflict_info.existing_recording_id) {
            return Err((StatusCode::NOT_FOUND, "Conflict no longer exists".to_string()));
        }
        
        let existing = match self.lock().get(&req.conflict_info.existing_recording_id).cloned() {
            Some(e) => e,
            None => return Err((StatusCode::NOT_FOUND, "Existing recording not found".to_string())),
        };
        
        match req.strategy {
            ConflictStrategy::Reject => {
                Err((StatusCode::CONFLICT, format!("Channel '{}' is already scheduled during that time window", existing.channel_name)))
            }
            ConflictStrategy::TrimNew => {
                // Trim new recording to end before overlap starts
                let new_end = req.conflict_info.overlap_start_ms;
                if new_end <= req.new_recording.start_ms {
                    return Err((StatusCode::BAD_REQUEST, "Trimmed recording would have zero or negative duration".to_string()));
                }
                let mut new_req = req.new_recording.clone();
                new_req.end_ms = new_end;
                self.schedule(new_req, free_disk_mb)
            }
            ConflictStrategy::TrimExisting => {
                // Trim existing recording to end before new recording starts
                let existing_end = req.conflict_info.overlap_start_ms;
                if existing_end <= existing.scheduled_start_ms {
                    return Err((StatusCode::BAD_REQUEST, "Trimmed recording would have zero or negative duration".to_string()));
                }
                let mut lock = self.lock();
                if let Some(entry) = lock.get_mut(&existing.id) {
                    entry.scheduled_end_ms = existing_end;
                    entry.padding_after_ms = 0; // Remove padding since we're trimming
                    let _ = self.persist_locked(&lock);
                }
                // Now schedule the new one
                self.schedule(req.new_recording.clone(), free_disk_mb)
            }
            ConflictStrategy::SplitNew => {
                // Create two recordings: before and after the overlap
                let before_end = req.conflict_info.overlap_start_ms;
                let after_start = req.conflict_info.overlap_end_ms;
                
                if before_end <= req.new_recording.start_ms && after_start >= req.new_recording.end_ms {
                    return Err((StatusCode::BAD_REQUEST, "Overlap covers entire recording, cannot split".to_string()));
                }
                
                let mut results = Vec::new();
                
                // Before part
                if before_end > req.new_recording.start_ms {
                    let mut before_req = req.new_recording.clone();
                    before_req.end_ms = before_end;
                    before_req.title = format!("{} (Part 1)", before_req.title);
                    let result = self.schedule(before_req, free_disk_mb)?;
                    results.push(result);
                }
                
                // After part
                if after_start < req.new_recording.end_ms {
                    let mut after_req = req.new_recording.clone();
                    after_req.start_ms = after_start;
                    after_req.title = format!("{} (Part 2)", after_req.title);
                    let result = self.schedule(after_req, free_disk_mb)?;
                    results.push(result);
                }
                
                // Return the first part (or the only part)
                results.into_iter().next()
                    .ok_or((StatusCode::BAD_REQUEST, "Failed to create split recordings".to_string()))
            }
            ConflictStrategy::CancelExisting => {
                // Delete the existing recording
                self.delete(&existing.id)?;
                // Schedule the new one
                self.schedule(req.new_recording.clone(), free_disk_mb)
            }
            ConflictStrategy::CancelBoth => {
                // Delete the existing recording
                self.delete(&existing.id)?;
                // Don't schedule the new one
                Err((StatusCode::CONFLICT, "Both recordings cancelled due to conflict".to_string()))
            }
        }
    }

    pub fn list(&self) -> Vec<RecordingEntry> {
        let lock = self.lock();
        let mut list: Vec<RecordingEntry> = lock.values().cloned().collect();
        list.sort_by_key(|r| r.scheduled_start_ms);
        list
    }

    pub fn get(&self, id: &str) -> Option<RecordingEntry> {
        self.lock().get(id).cloned()
    }

    pub fn delete(&self, id: &str) -> Result<(), (StatusCode, String)> {
        let mut lock = self.lock();
        let entry = match lock.get(id) {
            Some(e) => e.clone(),
            None => return Err((StatusCode::NOT_FOUND, "recording not found".to_string())),
        };

        if entry.status == RecordingStatus::Recording {
            // If recording is active, transition to Cancelled
            let now = (self.wall)();
            if let Some(e) = lock.get_mut(id) {
                e.status = RecordingStatus::Cancelled;
                e.actual_end_ms = Some(now);
            }
            let _ = self.persist_locked(&lock);
            return Ok(());
        }

        // Remove from memory
        lock.remove(id);
        let _ = self.persist_locked(&lock);

        // Delete underlying file
        let path = self.files_dir.join(format!("{id}.ts"));
        if let Ok(meta) = std::fs::metadata(&path) {
            self.total_bytes.fetch_sub(meta.len(), Ordering::Relaxed);
            let _ = std::fs::remove_file(path);
        }

        Ok(())
    }

    pub fn set_protected(&self, id: &str, protected: bool) -> Result<bool, (StatusCode, String)> {
        let mut lock = self.lock();
        match lock.get_mut(id) {
            Some(entry) => {
                entry.protected = protected;
                if let Err(e) = self.persist_locked(&lock) {
                    return Err((StatusCode::INTERNAL_SERVER_ERROR, format!("failed to persist: {e}")));
                }
                Ok(protected)
            }
            None => Err((StatusCode::NOT_FOUND, "recording not found".to_string())),
        }
    }

    pub fn prune_oldest_unprotected(&self, target_free_mb: u64, current_free_mb: u64) -> usize {
        if current_free_mb >= target_free_mb {
            return 0;
        }
        let needed_bytes = (target_free_mb.saturating_sub(current_free_mb)) * 1024 * 1024;
        let mut freed_bytes = 0u64;
        let mut pruned_count = 0usize;
        let mut pruned_events = Vec::new();

        {
            let mut lock = self.lock();
            let mut candidates: Vec<(String, i64, u64, String, String)> = lock.values()
                .filter(|r| !r.protected && matches!(r.status, RecordingStatus::Finished | RecordingStatus::Partial | RecordingStatus::Failed | RecordingStatus::Cancelled))
                .map(|r| (r.id.clone(), r.scheduled_start_ms, r.bytes_written, r.title.clone(), r.channel_name.clone()))
                .collect();

            candidates.sort_by_key(|(_, start, _, _, _)| *start);

            for (id, _, bytes, title, channel_name) in candidates {
                if freed_bytes >= needed_bytes {
                    break;
                }
                lock.remove(&id);
                let path = self.files_dir.join(format!("{id}.ts"));
                if let Ok(meta) = std::fs::metadata(&path) {
                    let file_len = meta.len();
                    self.total_bytes.fetch_sub(file_len, Ordering::Relaxed);
                    freed_bytes += file_len;
                    let _ = std::fs::remove_file(path);
                } else {
                    freed_bytes += bytes;
                }
                // Collect Pruned event to emit after lock is released
                pruned_events.push(RecordingEvent::Pruned {
                    id: id.clone(),
                    title,
                    channel_name,
                    scheduled_start_ms: 0,
                });
                pruned_count += 1;
            }

            if pruned_count > 0 {
                let _ = self.persist_locked(&lock);
            }
        } // lock dropped here

        // Emit events after lock is released
        for event in pruned_events {
            self.emit_event(event);
        }
        pruned_count
    }

    /// Check current disk pressure level based on free space
    pub fn check_disk_pressure(&self, free_mb: u64) -> DiskPressure {
        const EMERGENCY_MB: u64 = 1024;    // 1 GB
        const CRITICAL_MB: u64 = 2048;     // 2 GB
        const WARNING_MB: u64 = 5120;      // 5 GB
        
        if free_mb < EMERGENCY_MB {
            DiskPressure::Emergency
        } else if free_mb < CRITICAL_MB {
            DiskPressure::Critical
        } else if free_mb < WARNING_MB {
            DiskPressure::Warning
        } else {
            DiskPressure::Normal
        }
    }

    /// Auto-prune based on disk pressure level
    /// Returns (pruned_count, bytes_freed, pressure_level)
    pub fn auto_prune_for_pressure(&self, free_mb: u64) -> (usize, u64, DiskPressure) {
        let pressure = self.check_disk_pressure(free_mb);
        
        if pressure == DiskPressure::Normal {
            return (0, 0, pressure);
        }

        // Target free space based on pressure level
        let target_mb: u64 = match pressure {
            DiskPressure::Warning => 5120,   // Target 5 GB
            DiskPressure::Critical => 2048,  // Target 2 GB
            DiskPressure::Emergency => 4096, // Target 4 GB aggressively
            DiskPressure::Normal => return (0, 0, pressure),
        };

        let mut freed_bytes = 0u64;
        let mut pruned_count = 0usize;
        let needed_bytes = target_mb.saturating_sub(free_mb) * 1024 * 1024;
        let mut pruned_events = Vec::new();

        {
            let mut lock = self.lock();
            
            // Build candidates: unprotected finished/partial/failed/cancelled recordings
            // Sort by: oldest first, then largest first (to free space quickly)
            let mut candidates: Vec<(String, i64, u64, bool, String, String)> = lock.values()
                .filter(|r| matches!(r.status, RecordingStatus::Finished | RecordingStatus::Partial | RecordingStatus::Failed | RecordingStatus::Cancelled))
                .map(|r| (r.id.clone(), r.scheduled_start_ms, r.bytes_written, r.protected, r.title.clone(), r.channel_name.clone()))
                .collect();

            // Sort by protection status (unprotected first), then by age (oldest first), then by size (largest first)
            candidates.sort_by(|a, b| {
                // Unprotected first
                if a.3 != b.3 {
                    return a.3.cmp(&b.3); // false (unprotected) < true (protected)
                }
                // Oldest first
                a.1.cmp(&b.1).then_with(|| b.2.cmp(&a.2)) // Then largest first
            });

            for (id, _, bytes, protected, title, channel_name) in candidates {
                if freed_bytes >= needed_bytes && pressure != DiskPressure::Emergency {
                    break;
                }
                
                // In emergency, prune even protected recordings if still needed
                if protected && pressure != DiskPressure::Emergency {
                    continue;
                }

                lock.remove(&id);
                let path = self.files_dir.join(format!("{id}.ts"));
                if let Ok(meta) = std::fs::metadata(&path) {
                    let file_len = meta.len();
                    self.total_bytes.fetch_sub(file_len, Ordering::Relaxed);
                    freed_bytes += file_len;
                    let _ = std::fs::remove_file(path);
                } else {
                    freed_bytes += bytes;
                }
                // Collect Pruned event to emit after lock is released
                pruned_events.push(RecordingEvent::Pruned {
                    id: id.clone(),
                    title,
                    channel_name,
                    scheduled_start_ms: 0,
                });
                pruned_count += 1;
            }

            if pruned_count > 0 {
                let _ = self.persist_locked(&lock);
            }
        } // lock dropped here

        // Emit events after lock is released
        for event in pruned_events {
            self.emit_event(event);
        }

        (pruned_count, freed_bytes, pressure)
    }

    pub fn update_status(&self, id: &str, status: RecordingStatus, bytes: Option<u64>, error: Option<String>) {
        let mut event_to_emit: Option<RecordingEvent> = None;
        
        {
            let mut lock = self.lock();
            if let Some(entry) = lock.get_mut(id) {
                let old_status = entry.status;
                entry.status = status;
                let now = (self.wall)();
                if status == RecordingStatus::Recording && entry.actual_start_ms.is_none() {
                    entry.actual_start_ms = Some(now);
                }
                if matches!(status, RecordingStatus::Finished | RecordingStatus::Partial | RecordingStatus::Failed | RecordingStatus::Cancelled) {
                    entry.actual_end_ms = Some(now);
                }
                if let Some(b) = bytes {
                    entry.bytes_written = b;
                }
                if let Some(err) = error {
                    entry.failure_reason = Some(err);
                }
                // Drop mutable reference to entry before calling persist_locked
                drop(entry);
                let _ = self.persist_locked(&lock);
                
                // Emit event for status changes
                event_to_emit = match (old_status, status) {
                    (RecordingStatus::Scheduled, RecordingStatus::Recording) => {
                        Some(RecordingEvent::Started {
                            id: id.to_string(),
                            title: lock.get(id).map(|e| e.title.clone()).unwrap_or_default(),
                            channel_name: lock.get(id).map(|e| e.channel_name.clone()).unwrap_or_default(),
                            scheduled_start_ms: lock.get(id).map(|e| e.scheduled_start_ms).unwrap_or(0),
                            actual_start_ms: lock.get(id).and_then(|e| e.actual_start_ms).unwrap_or(now),
                        })
                    }
                    (_, RecordingStatus::Finished | RecordingStatus::Partial) if old_status != status => {
                        let entry_ref = lock.get(id);
                        Some(RecordingEvent::Finished {
                            id: id.to_string(),
                            title: entry_ref.map(|e| e.title.clone()).unwrap_or_default(),
                            channel_name: entry_ref.map(|e| e.channel_name.clone()).unwrap_or_default(),
                            scheduled_start_ms: entry_ref.map(|e| e.scheduled_start_ms).unwrap_or(0),
                            actual_start_ms: entry_ref.and_then(|e| e.actual_start_ms).unwrap_or(0),
                            actual_end_ms: entry_ref.and_then(|e| e.actual_end_ms).unwrap_or(now),
                            bytes_written: entry_ref.map(|e| e.bytes_written).unwrap_or(0),
                        })
                    }
                    (_, RecordingStatus::Failed) if old_status != status => {
                        let entry_ref = lock.get(id);
                        Some(RecordingEvent::Failed {
                            id: id.to_string(),
                            title: entry_ref.map(|e| e.title.clone()).unwrap_or_default(),
                            channel_name: entry_ref.map(|e| e.channel_name.clone()).unwrap_or_default(),
                            scheduled_start_ms: entry_ref.map(|e| e.scheduled_start_ms).unwrap_or(0),
                            error: entry_ref.and_then(|e| e.failure_reason.clone()).unwrap_or_else(|| "Unknown error".to_string()),
                        })
                    }
                    (_, RecordingStatus::Cancelled) if old_status != status => {
                        let entry_ref = lock.get(id);
                        Some(RecordingEvent::Cancelled {
                            id: id.to_string(),
                            title: entry_ref.map(|e| e.title.clone()).unwrap_or_default(),
                            channel_name: entry_ref.map(|e| e.channel_name.clone()).unwrap_or_default(),
                            scheduled_start_ms: entry_ref.map(|e| e.scheduled_start_ms).unwrap_or(0),
                            reason: entry_ref.and_then(|e| e.failure_reason.clone()),
                        })
                    }
                    _ => None,
                };
            }
        } // lock dropped here
        
        // Emit event after lock is released
        if let Some(event) = event_to_emit {
            self.emit_event(event);
        }
    }

    pub fn update_bytes(&self, id: &str, bytes: u64) {
        let mut lock = self.lock();
        if let Some(entry) = lock.get_mut(id) {
            entry.bytes_written = bytes;
            let _ = self.persist_locked(&lock);
        }
    }

    pub fn finish_recording(&self, id: &str, status: RecordingStatus, bytes: u64, error: Option<String>) {
        let mut event_to_emit: Option<RecordingEvent> = None;
        
        {
            let mut lock = self.lock();
            if let Some(entry) = lock.get_mut(id) {
                let old_status = entry.status;
                let old_bytes = entry.bytes_written;
                entry.status = status;
                entry.bytes_written = bytes;
                entry.actual_end_ms = Some((self.wall)());
                if let Some(err) = error {
                    entry.failure_reason = Some(err);
                }
                if bytes > old_bytes {
                    self.total_bytes.fetch_add(bytes - old_bytes, Ordering::Relaxed);
                }
                // Drop mutable reference to entry before calling persist_locked
                drop(entry);
                let _ = self.persist_locked(&lock);
                
                // Emit event for status changes
                event_to_emit = match (old_status, status) {
                    (_, RecordingStatus::Finished | RecordingStatus::Partial) if old_status != status => {
                        let entry_ref = lock.get(id);
                        Some(RecordingEvent::Finished {
                            id: id.to_string(),
                            title: entry_ref.map(|e| e.title.clone()).unwrap_or_default(),
                            channel_name: entry_ref.map(|e| e.channel_name.clone()).unwrap_or_default(),
                            scheduled_start_ms: entry_ref.map(|e| e.scheduled_start_ms).unwrap_or(0),
                            actual_start_ms: entry_ref.and_then(|e| e.actual_start_ms).unwrap_or(0),
                            actual_end_ms: entry_ref.and_then(|e| e.actual_end_ms).unwrap_or((self.wall)()),
                            bytes_written: entry_ref.map(|e| e.bytes_written).unwrap_or(0),
                        })
                    }
                    (_, RecordingStatus::Failed) if old_status != status => {
                        let entry_ref = lock.get(id);
                        Some(RecordingEvent::Failed {
                            id: id.to_string(),
                            title: entry_ref.map(|e| e.title.clone()).unwrap_or_default(),
                            channel_name: entry_ref.map(|e| e.channel_name.clone()).unwrap_or_default(),
                            scheduled_start_ms: entry_ref.map(|e| e.scheduled_start_ms).unwrap_or(0),
                            error: entry_ref.and_then(|e| e.failure_reason.clone()).unwrap_or_else(|| "Unknown error".to_string()),
                        })
                    }
                    (_, RecordingStatus::Cancelled) if old_status != status => {
                        let entry_ref = lock.get(id);
                        Some(RecordingEvent::Cancelled {
                            id: id.to_string(),
                            title: entry_ref.map(|e| e.title.clone()).unwrap_or_default(),
                            channel_name: entry_ref.map(|e| e.channel_name.clone()).unwrap_or_default(),
                            scheduled_start_ms: entry_ref.map(|e| e.scheduled_start_ms).unwrap_or(0),
                            reason: entry_ref.and_then(|e| e.failure_reason.clone()),
                        })
                    }
                    _ => None,
                };
            }
        } // lock dropped here
        
        if let Some(event) = event_to_emit {
            self.emit_event(event);
        }
    }

    pub fn file_path(&self, id: &str) -> PathBuf {
        self.files_dir.join(format!("{id}.ts"))
    }

    #[cfg(test)]
    pub fn set_clock(&mut self, wall: WallClock) {
        self.wall = wall;
    }

    pub fn used_bytes(&self) -> u64 {
        self.total_bytes.load(Ordering::Relaxed)
    }

    pub fn used_mb(&self) -> u64 {
        self.used_bytes().div_ceil(1024 * 1024)
    }

    pub async fn reset(&self) -> Result<(), String> {
        let _guard = self.gate.lock().await;
        {
            let mut lock = self.lock();
            lock.clear();
        }
        self.total_bytes.store(0, Ordering::Relaxed);
        let _ = tokio::fs::remove_dir_all(&self.dir).await;
        let _ = tokio::fs::create_dir_all(&self.files_dir).await;
        Ok(())
    }

    pub fn generate_stream_token(&self, secret: &[u8; 32], id: &str, expires_at_ms: i64) -> String {
        let mut mac = HmacSha256::new_from_slice(secret).expect("HMAC can take 32-byte key");
        mac.update(format!("{id}:{expires_at_ms}").as_bytes());
        let result = mac.finalize().into_bytes();
        crate::auth::b64(&result)
    }

    pub fn verify_stream_token(
        &self,
        secret: &[u8; 32],
        id: &str,
        token: &str,
        expires_at_ms: i64,
        now_ms: i64,
    ) -> bool {
        if now_ms > expires_at_ms {
            return false;
        }
        let Some(given_bytes) = crate::auth::unb64(token) else {
            return false;
        };
        let mut mac = HmacSha256::new_from_slice(secret).expect("HMAC can take 32-byte key");
        mac.update(format!("{id}:{expires_at_ms}").as_bytes());
        mac.verify_slice(&given_bytes).is_ok()
    }

    /// External Scheduler API: Schedule a recording from external system
    /// Returns the created recording entry or error
    pub fn external_schedule(&self, req: ExternalScheduleRequest, free_disk_mb: u64) -> Result<RecordingEntry, (StatusCode, String)> {
        let now = (self.wall)();
        if req.end_ms <= req.start_ms {
            return Err((StatusCode::BAD_REQUEST, "recording end time must be after start time".to_string()));
        }
        if req.end_ms <= now {
            return Err((StatusCode::BAD_REQUEST, "recording is already in the past".to_string()));
        }
        if free_disk_mb < crate::host::MIN_FREE_DISK_MB {
            return Err((
                StatusCode::SERVICE_UNAVAILABLE,
                format!("Companion free disk ({free_disk_mb} MB) is below 2048 MB floor"),
            ));
        }

        let mut lock = self.lock();
        
        // Check for conflicts
        let padded_start = req.start_ms.saturating_sub(req.padding_before_ms.unwrap_or(DEFAULT_PADDING_BEFORE_MS));
        let padded_end = req.end_ms.saturating_add(req.padding_after_ms.unwrap_or(DEFAULT_PADDING_AFTER_MS));
        
        for existing in lock.values() {
            if existing.channel_id == req.channel_id
                && matches!(existing.status, RecordingStatus::Scheduled | RecordingStatus::Recording)
            {
                let overlap = !(padded_end <= existing.scheduled_start_ms || padded_start >= existing.scheduled_end_ms);
                if overlap {
                    return Err((
                        StatusCode::CONFLICT,
                        format!("channel '{}' is already scheduled during that time window", req.channel_name),
                    ));
                }
            }
        }

        let id = generate_id();
        let file_name = format!("{id}.ts");
        
        let padding_before = req.padding_before_ms.unwrap_or(DEFAULT_PADDING_BEFORE_MS);
        let padding_after = req.padding_after_ms.unwrap_or(DEFAULT_PADDING_AFTER_MS);
        
        let entry = RecordingEntry {
            id: id.clone(),
            channel_id: req.channel_id,
            channel_name: req.channel_name,
            title: req.title,
            description: req.description,
            stream_url: req.stream_url,
            scheduled_start_ms: req.start_ms,
            scheduled_end_ms: req.end_ms,
            actual_start_ms: None,
            actual_end_ms: None,
            status: RecordingStatus::Scheduled,
            file_name: Some(file_name),
            bytes_written: 0,
            scheduled_by_device: req.device_name.unwrap_or_else(|| "external".to_string()),
            failure_reason: None,
            created_at_ms: now,
            playback_url: None,
            protected: req.protected.unwrap_or(false),
            padding_before_ms: padding_before,
            padding_after_ms: padding_after,
            catchup_url: req.catchup_url,
            series_title: req.series_title,
            episode_number: req.episode_number,
            episode_title: req.episode_title,
            programme_year: req.programme_year,
        };

        lock.insert(id, entry.clone());
        if let Err(e) = self.persist_locked(&lock) {
            return Err((StatusCode::INTERNAL_SERVER_ERROR, format!("failed to persist recording: {e}")));
        }

        Ok(entry)
    }

    /// External Scheduler API: Get recording by ID
    pub fn external_get(&self, id: &str) -> Option<RecordingEntry> {
        self.lock().get(id).cloned()
    }

    /// External Scheduler API: List recordings with optional filters
    pub fn external_list(&self, filter: ExternalListFilter) -> Vec<RecordingEntry> {
        let lock = self.lock();
        lock.values()
            .filter(|r| {
                if let Some(status) = filter.status {
                    if r.status != status {
                        return false;
                    }
                }
                if let Some(channel_id) = &filter.channel_id {
                    if r.channel_id != *channel_id {
                        return false;
                    }
                }
                if let Some(from_ms) = filter.from_ms {
                    if r.scheduled_end_ms < from_ms {
                        return false;
                    }
                }
                if let Some(to_ms) = filter.to_ms {
                    if r.scheduled_start_ms > to_ms {
                        return false;
                    }
                }
                true
            })
            .cloned()
            .collect()
    }

    /// External Scheduler API: Cancel a scheduled recording
    pub fn external_cancel(&self, id: &str) -> Result<(), (StatusCode, String)> {
        let mut lock = self.lock();
        match lock.get_mut(id) {
            Some(entry) => {
                if !matches!(entry.status, RecordingStatus::Scheduled) {
                    return Err((StatusCode::BAD_REQUEST, "only scheduled recordings can be cancelled".to_string()));
                }
                entry.status = RecordingStatus::Cancelled;
                entry.actual_end_ms = Some((self.wall)());
                let _ = self.persist_locked(&lock);
                Ok(())
            }
            None => Err((StatusCode::NOT_FOUND, "recording not found".to_string())),
        }
    }

    /// External Scheduler API: Delete a recording (removes file and entry)
    pub fn external_delete(&self, id: &str) -> Result<(), (StatusCode, String)> {
        let mut lock = self.lock();
        if lock.remove(id).is_none() {
            return Err((StatusCode::NOT_FOUND, "recording not found".to_string()));
        }
        let path = self.files_dir.join(format!("{id}.ts"));
        if let Ok(meta) = std::fs::metadata(&path) {
            self.total_bytes.fetch_sub(meta.len(), Ordering::Relaxed);
            let _ = std::fs::remove_file(path);
        }
        let _ = self.persist_locked(&lock);
        Ok(())
    }

    /// External Scheduler API: Get disk usage info
    pub fn external_disk_info(&self, free_mb: u64) -> DiskInfo {
        let used_bytes = self.total_bytes.load(Ordering::Relaxed);
        let pressure = self.check_disk_pressure(free_mb);
        DiskInfo {
            used_bytes,
            used_mb: used_bytes.div_ceil(1024 * 1024),
            free_mb,
            pressure,
        }
    }
}

// ---- Background stream capture and scheduler loop ---------------------------------------------

pub async fn run_dvr_scheduler(state: Arc<AppState>) {
    let mut interval = tokio::time::interval(Duration::from_secs(15));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        interval.tick().await;

        if state.is_paused() {
            continue;
        }

        let now = state.wall_ms();
        let free_disk_mb = state.facts().disk_free_mb;

        // Auto-pruning: if free disk drops below 5120 MB (5 GB), prune oldest unprotected recordings
        if free_disk_mb < AUTO_PRUNE_WATERMARK_MB {
            let pruned = state.dvr.prune_oldest_unprotected(AUTO_PRUNE_WATERMARK_MB, free_disk_mb);
            if pruned > 0 {
                eprintln!("dvr: auto-pruned {pruned} old unprotected recordings to restore free space");
            }
        }

        let recordings = state.dvr.list();

        for entry in recordings {
            if entry.status == RecordingStatus::Scheduled {
                // If past scheduled end, mark missed/failed
                if entry.scheduled_end_ms <= now {
                    state.dvr.update_status(
                        &entry.id,
                        RecordingStatus::Failed,
                        Some(0),
                        Some("missed: Companion was offline or unreachable during scheduled window".to_string()),
                    );
                    continue;
                }

                // If due to start (within 30s before start or currently in progress)
                if entry.scheduled_start_ms <= now + 30_000 {
                    if free_disk_mb < crate::host::MIN_FREE_DISK_MB {
                        state.dvr.update_status(
                            &entry.id,
                            RecordingStatus::Failed,
                            Some(0),
                            Some(format!("cancelled: free disk ({free_disk_mb} MB) below 2048 MB floor")),
                        );
                        continue;
                    }

                    let s = state.clone();
                    let e = entry.clone();
                    tokio::spawn(async move {
                        capture_stream(s, e).await;
                    });
                }
            }
        }
    }
}

/// How long a connect may take, and how long a live stream may go silent, before the capture
/// treats it as dropped and reconnects.
const CAPTURE_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const CAPTURE_IDLE_TIMEOUT: Duration = Duration::from_secs(20);
/// Waits between reconnects (the last repeats) so a dead provider is not hammered.
const CAPTURE_RETRY_WAITS_S: &[u64] = &[5, 15, 30, 60];
/// More time than this missing in drops marks the recording Partial rather than Finished.
const CAPTURE_GAP_PARTIAL_MS: i64 = 60_000;

/// Records `entry.stream_url` until the scheduled end.
///
/// A live stream never ends, so the client has no total timeout: the old 15-second total
/// timeout cut every recording 15 s in (25 Nov 2026: two Channel 4 recordings, 7 MB each, both
/// "Partial: stream disconnected"). Instead a silent stream counts as dropped, and a drop is
/// reconnected and appended to the same file until the end, as an MPEG-TS stream allows.
async fn capture_stream(state: Arc<AppState>, entry: RecordingEntry) {
    state.dvr.update_status(&entry.id, RecordingStatus::Recording, None, None);

    let file_path = state.dvr.file_path(&entry.id);
    let file = match tokio::fs::OpenOptions::new().create(true).write(true).truncate(true).open(&file_path).await {
        Ok(f) => f,
        Err(e) => {
            state.dvr.finish_recording(&entry.id, RecordingStatus::Failed, 0, Some(format!("failed to open file: {e}")));
            return;
        }
    };

    let client = match reqwest::Client::builder()
        .connect_timeout(CAPTURE_CONNECT_TIMEOUT)
        .read_timeout(CAPTURE_IDLE_TIMEOUT)
        .build()
    {
        Ok(c) => c,
        Err(e) => {
            state.dvr.finish_recording(&entry.id, RecordingStatus::Failed, 0, Some(format!("HTTP client error: {e}")));
            return;
        }
    };

    let mut writer = tokio::io::BufWriter::new(file);
    let mut written = 0u64;
    let mut last_progress = tokio::time::Instant::now();
    let mut fatal: Option<String> = None;
    let mut drops = 0u32;
    let mut gap_ms = 0i64;
    let mut last_error: Option<String> = None;
    let mut dropped_at: Option<i64> = None;

    'connect: loop {
        if state.wall_ms() >= entry.scheduled_end_ms {
            break;
        }
        if state.dvr.get(&entry.id).is_some_and(|curr| curr.status == RecordingStatus::Cancelled) {
            fatal = Some("cancelled".into());
            break;
        }
        let attempt_error = match client.get(&entry.stream_url).send().await {
            Ok(r) if r.status().is_success() => {
                if let Some(at) = dropped_at.take() {
                    gap_ms += state.wall_ms() - at;
                }
                let mut stream = r.bytes_stream();
                let mut error = None;
                while let Some(chunk_res) = stream.next().await {
                    if state.wall_ms() >= entry.scheduled_end_ms {
                        break 'connect;
                    }
                    if state.dvr.get(&entry.id).is_some_and(|curr| curr.status == RecordingStatus::Cancelled) {
                        fatal = Some("cancelled".into());
                        break 'connect;
                    }
                    if written % (8 * 1024 * 1024) < 65536 {
                        if let Ok(free) = crate::host::free_disk_bytes(&state.config.data_dir) {
                            if free < crate::store::FREE_DISK_FLOOR_BYTES {
                                fatal = Some("disk floor reached during capture".into());
                                break 'connect;
                            }
                        }
                    }
                    match chunk_res {
                        Ok(chunk) => {
                            if let Err(e) = writer.write_all(&chunk).await {
                                eprintln!("dvr write error {}: {e}", entry.id);
                                fatal = Some(format!("disk write error: {e}"));
                                break 'connect;
                            }
                            written += chunk.len() as u64;
                            if last_progress.elapsed().as_secs() >= 5 {
                                let _ = writer.flush().await;
                                state.dvr.update_bytes(&entry.id, written);
                                last_progress = tokio::time::Instant::now();
                            }
                        }
                        Err(e) => {
                            error = Some(format!("stream dropped: {}", describe_err(e)));
                            break;
                        }
                    }
                }
                error.unwrap_or_else(|| "the provider ended the stream".into())
            }
            // A refusal of the first connection is final (wrong URL, no subscription); later
            // it is usually the provider's connection limit, so keep trying until the end.
            Ok(r) if written == 0 && drops == 0 => {
                fatal = Some(stream_refusal(r.status()));
                break;
            }
            Ok(r) => stream_refusal(r.status()),
            Err(e) if written == 0 && drops == 0 => {
                fatal = Some(format!("stream connection failed: {}", describe_err(e)));
                break;
            }
            Err(e) => format!("stream connection failed: {}", describe_err(e)),
        };
        drops += 1;
        eprintln!("dvr {}: {attempt_error}; reconnecting (drop {drops})", entry.id);
        last_error = Some(attempt_error);
        dropped_at.get_or_insert(state.wall_ms());
        let _ = writer.flush().await;
        state.dvr.update_bytes(&entry.id, written);
        let wait = CAPTURE_RETRY_WAITS_S[(drops as usize - 1).min(CAPTURE_RETRY_WAITS_S.len() - 1)];
        let remaining = entry.scheduled_end_ms - state.wall_ms();
        if remaining <= 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis((wait * 1000).min(remaining as u64))).await;
    }
    if let Some(at) = dropped_at {
        gap_ms += state.wall_ms().min(entry.scheduled_end_ms) - at;
    }

    let _ = writer.flush().await;

    let (final_status, reason) = capture_outcome(fatal, written, drops, gap_ms, last_error);
    state.dvr.finish_recording(&entry.id, final_status, written, reason);
}

/// The status and printable reason a capture ends with.
fn capture_outcome(
    fatal: Option<String>,
    written: u64,
    drops: u32,
    gap_ms: i64,
    last_error: Option<String>,
) -> (RecordingStatus, Option<String>) {
    let drop_note = (drops > 0).then(|| format!(
        "{drops} stream drop{}, {} s missing; last: {}",
        if drops == 1 { "" } else { "s" },
        gap_ms.max(0) / 1000,
        last_error.as_deref().unwrap_or("unknown"),
    ));
    match fatal {
        Some(reason) if reason == "cancelled" => (RecordingStatus::Cancelled, Some(reason)),
        Some(reason) => {
            let status = if written > 0 { RecordingStatus::Partial } else { RecordingStatus::Failed };
            let reason = match drop_note { Some(note) => format!("{reason} ({note})"), None => reason };
            (status, Some(reason))
        }
        None if written == 0 => (RecordingStatus::Failed, Some(drop_note.unwrap_or_else(|| "no data received".into()))),
        None if gap_ms > CAPTURE_GAP_PARTIAL_MS => (RecordingStatus::Partial, drop_note),
        None => (RecordingStatus::Finished, drop_note),
    }
}

// ---- HTTP Handlers ----------------------------------------------------------------------------

fn json_resp(status: StatusCode, body: serde_json::Value) -> Response {
    (status, [(header::CONTENT_TYPE, "application/json")], body.to_string()).into_response()
}

pub async fn schedule_route(
    State(state): State<Arc<AppState>>,
    Extension(session): Extension<crate::auth::Session>,
    body: axum::body::Bytes,
) -> Response {
    let req: ScheduleRequest = match serde_json::from_slice(&body) {
        Ok(r) => r,
        Err(e) => return session.sealed_reason(StatusCode::BAD_REQUEST, &format!("invalid request JSON: {e}")),
    };

    let free_disk_mb = state.facts().disk_free_mb;
    match state.dvr.schedule(req, free_disk_mb) {
        Ok(entry) => session.sealed_json(StatusCode::CREATED, &serde_json::to_value(&entry).unwrap_or_default()),
        Err((status, reason)) => session.sealed_reason(status, &reason),
    }
}

pub async fn schedule_from_epg_route(
    State(state): State<Arc<AppState>>,
    Extension(session): Extension<crate::auth::Session>,
    body: axum::body::Bytes,
) -> Response {
    #[derive(serde::Deserialize)]
    struct ScheduleFromEpgRequest {
        channel_id: String,
        channel_name: String,
        programme: xmltv_parser::EntryOut,
        device_name: String,
        stream_url: String,
        #[serde(default)]
        padding_before_ms: i64,
        #[serde(default)]
        padding_after_ms: i64,
    }

    let req: ScheduleFromEpgRequest = match serde_json::from_slice(&body) {
        Ok(r) => r,
        Err(e) => return session.sealed_reason(StatusCode::BAD_REQUEST, &format!("invalid request JSON: {e}")),
    };

    let free_disk_mb = state.facts().disk_free_mb;
    let padding_before = if req.padding_before_ms > 0 { req.padding_before_ms } else { DEFAULT_PADDING_BEFORE_MS };
    let padding_after = if req.padding_after_ms > 0 { req.padding_after_ms } else { DEFAULT_PADDING_AFTER_MS };

    match state.dvr.schedule_from_epg(
        &req.channel_id,
        &req.channel_name,
        &req.programme,
        req.stream_url,
        req.device_name,
        padding_before,
        padding_after,
        free_disk_mb,
    ) {
        Ok(entry) => session.sealed_json(StatusCode::CREATED, &serde_json::to_value(&entry).unwrap_or_default()),
        Err((status, reason)) => session.sealed_reason(status, &reason),
    }
}

pub async fn check_conflicts_route(
    State(state): State<Arc<AppState>>,
    Extension(session): Extension<crate::auth::Session>,
    body: axum::body::Bytes,
) -> Response {
    let req: CheckConflictRequest = match serde_json::from_slice(&body) {
        Ok(r) => r,
        Err(e) => return session.sealed_reason(StatusCode::BAD_REQUEST, &format!("invalid request JSON: {e}")),
    };

    let conflicts = state.dvr.check_conflicts(&req);
    session.sealed_json(StatusCode::OK, &serde_json::to_value(&conflicts).unwrap_or_default())
}

pub async fn resolve_conflict_route(
    State(state): State<Arc<AppState>>,
    Extension(session): Extension<crate::auth::Session>,
    body: axum::body::Bytes,
) -> Response {
    let req: ResolveConflictRequest = match serde_json::from_slice(&body) {
        Ok(r) => r,
        Err(e) => return session.sealed_reason(StatusCode::BAD_REQUEST, &format!("invalid request JSON: {e}")),
    };

    let free_disk_mb = state.facts().disk_free_mb;
    match state.dvr.resolve_conflict(&req, free_disk_mb) {
        Ok(entry) => session.sealed_json(StatusCode::CREATED, &serde_json::to_value(&entry).unwrap_or_default()),
        Err((status, reason)) => session.sealed_reason(status, &reason),
    }
}

pub async fn schedule_series_route(
    State(state): State<Arc<AppState>>,
    Extension(session): Extension<crate::auth::Session>,
    body: axum::body::Bytes,
) -> Response {
    let req: SeriesScheduleRequest = match serde_json::from_slice(&body) {
        Ok(r) => r,
        Err(e) => return session.sealed_reason(StatusCode::BAD_REQUEST, &format!("invalid request JSON: {e}")),
    };

    let free_disk_mb = state.facts().disk_free_mb;
    match state.dvr.schedule_series(req, free_disk_mb) {
        Ok(rule) => session.sealed_json(StatusCode::CREATED, &serde_json::to_value(&rule).unwrap_or_default()),
        Err((status, reason)) => session.sealed_reason(status, &reason),
    }
}

pub async fn list_series_rules_route(
    State(state): State<Arc<AppState>>,
    Extension(session): Extension<crate::auth::Session>,
) -> Response {
    let list = state.dvr.list_series_rules();
    session.sealed_json(StatusCode::OK, &serde_json::to_value(&list).unwrap_or_default())
}

pub async fn delete_series_rule_route(
    State(state): State<Arc<AppState>>,
    Extension(session): Extension<crate::auth::Session>,
    UrlPath(id): UrlPath<String>,
) -> Response {
    match state.dvr.delete_series_rule(&id) {
        Ok(()) => session.sealed_json(StatusCode::OK, &json!({ "deleted": true })),
        Err((status, reason)) => session.sealed_reason(status, &reason),
    }
}

pub async fn list_route(
    State(state): State<Arc<AppState>>,
    Extension(session): Extension<crate::auth::Session>,
) -> Response {
    let mut list = state.dvr.list();
    let now = state.wall_ms();
    let expires = now + STREAM_TOKEN_VALIDITY_MS;
    let secret = session.secret;

    for entry in &mut list {
        if matches!(entry.status, RecordingStatus::Recording | RecordingStatus::Finished | RecordingStatus::Partial) {
            let token = state.dvr.generate_stream_token(&secret, &entry.id, expires);
            let encoded_token = urlencoding_simple(&token);
            entry.playback_url = Some(format!("/v1/dvr/stream/{}?token={}&expires={}", entry.id, encoded_token, expires));
        }
    }

    session.sealed_json(StatusCode::OK, &serde_json::to_value(&list).unwrap_or_default())
}

pub async fn delete_route(
    State(state): State<Arc<AppState>>,
    Extension(session): Extension<crate::auth::Session>,
    UrlPath(id): UrlPath<String>,
) -> Response {
    match state.dvr.delete(&id) {
        Ok(()) => session.sealed_json(StatusCode::OK, &serde_json::json!({ "deleted": true })),
        Err((status, reason)) => session.sealed_reason(status, &reason),
    }
}

#[derive(Deserialize)]
pub struct ProtectRequest {
    pub protected: bool,
}

pub async fn protect_route(
    State(state): State<Arc<AppState>>,
    Extension(session): Extension<crate::auth::Session>,
    UrlPath(id): UrlPath<String>,
    body: axum::body::Bytes,
) -> Response {
    let req: ProtectRequest = match serde_json::from_slice(&body) {
        Ok(r) => r,
        Err(e) => return session.sealed_reason(StatusCode::BAD_REQUEST, &format!("invalid request JSON: {e}")),
    };

    match state.dvr.set_protected(&id, req.protected) {
        Ok(p) => session.sealed_json(StatusCode::OK, &serde_json::json!({ "protected": p })),
        Err((status, reason)) => session.sealed_reason(status, &reason),
    }
}

fn parse_query(query_str: Option<&str>) -> (Option<String>, Option<i64>) {
    let mut token = None;
    let mut expires = None;
    if let Some(q) = query_str {
        for pair in q.split('&') {
            if let Some((k, v)) = pair.split_once('=') {
                if k == "token" {
                    let dec = v.replace("%2B", "+").replace("%2F", "/").replace("%3D", "=");
                    token = Some(dec);
                } else if k == "expires" {
                    expires = v.parse::<i64>().ok();
                }
            }
        }
    }
    (token, expires)
}

fn urlencoding_simple(s: &str) -> String {
    s.replace('+', "%2B").replace('/', "%2F").replace('=', "%3D")
}

pub async fn stream_route(
    State(state): State<Arc<AppState>>,
    UrlPath(id): UrlPath<String>,
    req: Request,
) -> Response {
    let (token_opt, expires_opt) = parse_query(req.uri().query());
    // Validate stream token or household auth
    let authorized = match (token_opt, expires_opt) {
        (Some(token), Some(expires)) => {
            if let Some(secret) = state.auth.household_secret() {
                state.dvr.verify_stream_token(&secret, &id, &token, expires, state.wall_ms())
            } else {
                false
            }
        }
        _ => false,
    };

    if !authorized {
        return json_resp(StatusCode::UNAUTHORIZED, serde_json::json!({ "reason": "invalid or expired stream token" }));
    }

    let file_path = state.dvr.file_path(&id);
    let mut file = match tokio::fs::File::open(&file_path).await {
        Ok(f) => f,
        Err(_) => return json_resp(StatusCode::NOT_FOUND, serde_json::json!({ "reason": "recording stream not found" })),
    };

    let total_len = match file.metadata().await {
        Ok(m) => m.len(),
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };

    if total_len == 0 {
        return (
            StatusCode::OK,
            [
                (header::CONTENT_TYPE, "video/mp2t"),
                (header::CONTENT_LENGTH, "0"),
                (header::ACCEPT_RANGES, "bytes"),
            ],
            Body::empty(),
        )
            .into_response();
    }

    // Check Range header
    let range_header = req.headers().get(header::RANGE).and_then(|v| v.to_str().ok()).map(str::to_string);
    if let Some(range_str) = range_header.as_deref() {
        if let Some(parsed) = parse_range_spec(range_str, total_len) {
            let (start, end) = parsed;
            let length = end - start + 1;

            if file.seek(std::io::SeekFrom::Start(start)).await.is_err() {
                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
            }

            let stream = ReaderStream::new(file.take(length));
            let content_range = format!("bytes {start}-{end}/{total_len}");

            return (
                StatusCode::PARTIAL_CONTENT,
                [
                    (header::CONTENT_TYPE, "video/mp2t"),
                    (header::CONTENT_RANGE, content_range.as_str()),
                    (header::CONTENT_LENGTH, length.to_string().as_str()),
                    (header::ACCEPT_RANGES, "bytes"),
                ],
                Body::from_stream(stream),
            )
                .into_response();
        } else {
            // Invalid range
            return (
                StatusCode::RANGE_NOT_SATISFIABLE,
                [(header::CONTENT_RANGE, format!("bytes */{total_len}"))],
                Body::empty(),
            )
                .into_response();
        }
    }

    // Full body stream
    let stream = ReaderStream::new(file);
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "video/mp2t"),
            (header::CONTENT_LENGTH, total_len.to_string().as_str()),
            (header::ACCEPT_RANGES, "bytes"),
        ],
        Body::from_stream(stream),
    )
        .into_response()
}

fn parse_range_spec(spec: &str, total: u64) -> Option<(u64, u64)> {
    let s = spec.strip_prefix("bytes=")?;
    let mut parts = s.split('-');
    let start_str = parts.next()?.trim();
    let end_str = parts.next()?.trim();

    if start_str.is_empty() {
        // Suffix range: bytes=-500 (last 500 bytes)
        let suffix: u64 = end_str.parse().ok()?;
        if suffix == 0 || suffix > total {
            Some((0, total - 1))
        } else {
            Some((total - suffix, total - 1))
        }
    } else {
        let start: u64 = start_str.parse().ok()?;
        if start >= total {
            return None;
        }
        let end = if end_str.is_empty() {
            total - 1
        } else {
            let explicit_end: u64 = end_str.parse().ok()?;
            explicit_end.min(total - 1)
        };
        if start > end {
            return None;
        }
        Some((start, end))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestDir(PathBuf);
    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn temp_dir() -> TestDir {
        static N: AtomicU64 = AtomicU64::new(0);
        let p = std::env::temp_dir().join(format!("aurelis-dvr-test-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        let _ = std::fs::create_dir_all(&p);
        TestDir(p)
    }

    fn test_store(dir: &Path) -> Arc<DvrStore> {
        let wall: WallClock = Arc::new(|| 1_000_000);
        DvrStore::open(dir, wall)
    }

    #[test]
    fn schedule_validates_times_and_overlap() {
        let tmp = temp_dir();
        let store = test_store(&tmp.0);

        // End before start
        let req_invalid = ScheduleRequest {
            channel_id: "bbc1".into(),
            channel_name: "BBC One".into(),
            title: "News".into(),
            description: None,
            stream_url: "http://iptv/bbc1.ts".into(),
            start_ms: 2_000_000,
            end_ms: 1_500_000,
            device_name: "Living Room TV".into(),
            epg_programme_id: None,
            padding_before_ms: 0,
            padding_after_ms: 0,
        };
        let err = store.schedule(req_invalid, 10_000).unwrap_err();
        assert_eq!(err.0, StatusCode::BAD_REQUEST);

        // Schedule valid
        let req1 = ScheduleRequest {
            channel_id: "bbc1".into(),
            channel_name: "BBC One".into(),
            title: "News 1".into(),
            description: None,
            stream_url: "http://iptv/bbc1.ts".into(),
            start_ms: 1_100_000,
            end_ms: 1_200_000,
            device_name: "Living Room TV".into(),
            epg_programme_id: None,
            padding_before_ms: 0,
            padding_after_ms: 0,
        };
        let entry1 = store.schedule(req1, 10_000).unwrap();
        assert_eq!(entry1.status, RecordingStatus::Scheduled);
        assert_eq!(entry1.channel_id, "bbc1");

        // Schedule conflicting overlap on same channel
        let req_overlap = ScheduleRequest {
            channel_id: "bbc1".into(),
            channel_name: "BBC One".into(),
            title: "News Conflict".into(),
            description: None,
            stream_url: "http://iptv/bbc1.ts".into(),
            start_ms: 1_150_000,
            end_ms: 1_250_000,
            device_name: "Bedroom TV".into(),
            epg_programme_id: None,
            padding_before_ms: 0,
            padding_after_ms: 0,
        };
        let err_overlap = store.schedule(req_overlap, 10_000).unwrap_err();
        assert_eq!(err_overlap.0, StatusCode::CONFLICT);

        // Schedule non-overlapping on same channel succeeds
        let req2 = ScheduleRequest {
            channel_id: "bbc1".into(),
            channel_name: "BBC One".into(),
            title: "News 2".into(),
            description: None,
            stream_url: "http://iptv/bbc1.ts".into(),
            start_ms: 1_200_000,
            end_ms: 1_300_000,
            device_name: "Living Room TV".into(),
            epg_programme_id: None,
            padding_before_ms: 0,
            padding_after_ms: 0,
        };
        let entry2 = store.schedule(req2, 10_000).unwrap();
        assert_eq!(entry2.channel_id, "bbc1");

        // Overlap on different channel succeeds
        let req_diff = ScheduleRequest {
            channel_id: "itv1".into(),
            channel_name: "ITV 1".into(),
            title: "Movie".into(),
            description: None,
            stream_url: "http://iptv/itv1.ts".into(),
            start_ms: 1_150_000,
            end_ms: 1_250_000,
            device_name: "Bedroom TV".into(),
            epg_programme_id: None,
            padding_before_ms: 0,
            padding_after_ms: 0,
        };
        assert!(store.schedule(req_diff, 10_000).is_ok());
    }

    #[test]
    fn schedule_enforces_disk_floor() {
        let tmp = temp_dir();
        let store = test_store(&tmp.0);

        let req = ScheduleRequest {
            channel_id: "bbc1".into(),
            channel_name: "BBC One".into(),
            title: "News".into(),
            description: None,
            stream_url: "http://iptv/bbc1.ts".into(),
            start_ms: 1_100_000,
            end_ms: 1_200_000,
            device_name: "Living Room TV".into(),
            epg_programme_id: None,
            padding_before_ms: 0,
            padding_after_ms: 0,
        };
        // 1000 MB free < 2048 MB floor
        let err = store.schedule(req, 1000).unwrap_err();
        assert_eq!(err.0, StatusCode::SERVICE_UNAVAILABLE);
        assert!(err.1.contains("2048 MB"));
    }

    #[test]
    fn persistence_and_reload() {
        let tmp = temp_dir();
        let wall: WallClock = Arc::new(|| 1_000_000);
        let store = DvrStore::open(&tmp.0, wall.clone());

        let req = ScheduleRequest {
            channel_id: "bbc1".into(),
            channel_name: "BBC One".into(),
            title: "Tonight".into(),
            description: Some("Evening news".into()),
            stream_url: "http://iptv/bbc1.ts".into(),
            start_ms: 1_500_000,
            end_ms: 1_600_000,
            device_name: "Living Room TV".into(),
            epg_programme_id: None,
            padding_before_ms: 0,
            padding_after_ms: 0,
        };
        let entry = store.schedule(req, 10_000).unwrap();

        // Re-open from disk
        let reopened = DvrStore::open(&tmp.0, wall);
        let list = reopened.list();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].id, entry.id);
        assert_eq!(list[0].title, "Tonight");
        assert_eq!(list[0].description.as_deref(), Some("Evening news"));
    }

    #[test]
    fn stream_token_generation_and_verification() {
        let tmp = temp_dir();
        let store = test_store(&tmp.0);
        let secret = [7u8; 32];
        let id = "test-rec-123";
        let expires = 2_000_000;

        let token = store.generate_stream_token(&secret, id, expires);
        assert!(store.verify_stream_token(&secret, id, &token, expires, 1_500_000));

        // Expired token rejected
        assert!(!store.verify_stream_token(&secret, id, &token, expires, 2_000_001));

        // Wrong secret rejected
        let wrong_secret = [9u8; 32];
        assert!(!store.verify_stream_token(&wrong_secret, id, &token, expires, 1_500_000));

        // Tampered ID rejected
        assert!(!store.verify_stream_token(&secret, "other-id", &token, expires, 1_500_000));
    }

    #[test]
    fn range_spec_parser() {
        assert_eq!(parse_range_spec("bytes=0-499", 1000), Some((0, 499)));
        assert_eq!(parse_range_spec("bytes=500-", 1000), Some((500, 999)));
        assert_eq!(parse_range_spec("bytes=-200", 1000), Some((800, 999)));
        assert_eq!(parse_range_spec("bytes=0-2000", 1000), Some((0, 999)));
        assert_eq!(parse_range_spec("bytes=1500-", 1000), None);
        assert_eq!(parse_range_spec("bytes=800-400", 1000), None);
    }

    #[test]
    fn protect_and_auto_prune() {
        let tmp = temp_dir();
        let store = test_store(&tmp.0);

        let mut entries = Vec::new();
        for i in 1..=3 {
            let req = ScheduleRequest {
                channel_id: format!("ch{i}"),
                channel_name: format!("Channel {i}"),
                title: format!("Show {i}"),
                description: None,
                stream_url: "http://stream".into(),
                start_ms: 1_000_000 + i * 100_000,
                end_ms: 1_000_000 + i * 100_000 + 50_000,
                device_name: "TV".into(),
                epg_programme_id: None,
                padding_before_ms: 0,
                padding_after_ms: 0,
            };
            let e = store.schedule(req, 10_000).unwrap();
            entries.push(e);
        }

        for e in &entries {
            store.finish_recording(&e.id, RecordingStatus::Finished, 100 * 1024 * 1024, None);
        }

        assert!(store.set_protected(&entries[0].id, true).unwrap());
        assert!(store.get(&entries[0].id).unwrap().protected);

        let pruned = store.prune_oldest_unprotected(5120, 2000);
        assert_eq!(pruned, 2);

        let surviving = store.get(&entries[0].id);
        assert!(surviving.is_some());
        assert!(surviving.unwrap().protected);

        assert!(store.get(&entries[1].id).is_none());
        assert!(store.get(&entries[2].id).is_none());
    }

    #[test]
    fn capture_outcome_names_drops_and_only_long_gaps_are_partial() {
        let (status, reason) = capture_outcome(None, 5_000_000, 0, 0, None);
        assert_eq!(status, RecordingStatus::Finished);
        assert_eq!(reason, None);
        let (status, reason) = capture_outcome(None, 5_000_000, 1, 4_000, Some("stream dropped: reset".into()));
        assert_eq!(status, RecordingStatus::Finished);
        assert_eq!(reason.as_deref(), Some("1 stream drop, 4 s missing; last: stream dropped: reset"));
        let (status, _) = capture_outcome(None, 5_000_000, 3, 90_000, Some("stream HTTP 509".into()));
        assert_eq!(status, RecordingStatus::Partial);
        let (status, reason) = capture_outcome(Some("stream HTTP 404 Not Found".into()), 0, 0, 0, None);
        assert_eq!(status, RecordingStatus::Failed);
        assert_eq!(reason.as_deref(), Some("stream HTTP 404 Not Found"));
        let (status, _) = capture_outcome(Some("cancelled".into()), 10, 0, 0, None);
        assert_eq!(status, RecordingStatus::Cancelled);
        let (status, reason) = capture_outcome(None, 0, 2, 30_000, Some("stream connection failed: refused".into()));
        assert_eq!(status, RecordingStatus::Failed);
        assert!(reason.unwrap().contains("2 stream drops"));
    }

    /// The 25 Nov 2026 failure: a live stream was cut 15 s in by a total request timeout.
    /// Streams for 18 s, drops once, then streams again; run with `--ignored` (it takes ~24 s).
    #[tokio::test]
    #[ignore]
    async fn capture_records_past_fifteen_seconds_and_reconnects_after_a_drop() {
        use crate::state::{test_config, test_state};
        let served = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let counter = served.clone();
        let app = axum::Router::new().route("/live.ts", axum::routing::get(move || {
            let n = counter.fetch_add(1, Ordering::SeqCst);
            async move {
                // The first connection streams for 17 s, then the "provider" drops it.
                let started = tokio::time::Instant::now();
                let body = futures_util::stream::unfold(0u32, move |i| async move {
                    if n == 0 && started.elapsed() >= Duration::from_secs(17) { return None; }
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    Some((Ok::<_, std::io::Error>(axum::body::Bytes::from(vec![0x47u8; 188 * 10])), i + 1))
                });
                axum::body::Body::from_stream(body)
            }
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let dir = temp_dir();
        let mut config = test_config();
        config.data_dir = dir.0.clone();
        let state = Arc::new(test_state(config));
        let now = state.wall_ms();
        let entry = state.dvr.schedule(ScheduleRequest {
            channel_id: "c4".into(),
            channel_name: "Channel 4".into(),
            title: "Test".into(),
            description: None,
            stream_url: format!("http://{addr}/live.ts"),
            start_ms: now,
            end_ms: now + 24_000,
            device_name: "test".into(),
            epg_programme_id: None,
            padding_before_ms: 0,
            padding_after_ms: 0,
        }, 100_000).unwrap();
        capture_stream(state.clone(), entry.clone()).await;
        let done = state.dvr.get(&entry.id).unwrap();
        assert_eq!(done.status, RecordingStatus::Finished, "{:?}", done.failure_reason);
        assert!(served.load(Ordering::SeqCst) >= 2, "never reconnected");
        // ~18 s before the drop plus the time after the reconnect: well past the old 15 s cut.
        let ran_ms = done.actual_end_ms.unwrap() - done.actual_start_ms.unwrap();
        assert!(ran_ms >= 23_000 && done.bytes_written > 0, "ran {ran_ms} ms, {} bytes", done.bytes_written);
        assert!(done.failure_reason.as_deref().is_some_and(|r| r.starts_with("1 stream drop")), "{:?}", done.failure_reason);
    }
}

/// A provider's refusal in words a viewer can read: "the provider refused the stream (HTTP 454)",
/// never reqwest's "<unknown status code>" for a code outside the standard list.
fn stream_refusal(status: reqwest::StatusCode) -> String {
    match status.canonical_reason() {
        Some(reason) => format!("the provider refused the stream (HTTP {} {reason})", status.as_u16()),
        None => format!("the provider refused the stream (HTTP {})", status.as_u16()),
    }
}

#[cfg(test)]
#[test]
fn a_refusal_reads_plainly() {
    assert_eq!(stream_refusal(reqwest::StatusCode::from_u16(454).unwrap()), "the provider refused the stream (HTTP 454)");
    assert_eq!(stream_refusal(reqwest::StatusCode::NOT_FOUND), "the provider refused the stream (HTTP 404 Not Found)");
}

