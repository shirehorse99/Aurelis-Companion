//! Headless Household DVR: scheduled captures, metadata persistence, stream pump and range streaming.

use crate::bundle_store::write_atomic;
use crate::downloads::Source;
use crate::live_feed::stream_of;
use crate::state::{AppState, WallClock};
use crate::tuner::Standing;
use axum::body::Body;
use axum::extract::{Path as UrlPath, Request, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Extension;
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::Sha256;
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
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
    /// The folder the file is in, when it is not the Companion's own (a USB drive or network
    /// folder from `recording_dirs`). Absent for every recording made before places existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
    /// Set when this is a finished programme being fetched from the provider's archive rather than
    /// recorded as it goes out (`downloads.rs`). Its times are the programme's own, long past, so
    /// nothing that goes by the clock may act on it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub download: Option<crate::downloads::Download>,
    /// The programme's own times, without the minutes recorded either side: what a guide marks, and
    /// where a finished file's programme should begin and end. Absent from bookings made before 0.2.62.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub programme_start_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub programme_end_ms: Option<i64>,
    /// Where the advert breaks are in a recording, which is never cut. Absent until it has been looked
    /// through, and always for a download, whose breaks are taken out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub advert_breaks: Option<crate::downloads::Marks>,
    /// Where else the channel can be had, best first, for when the address it was booked at refuses.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<Source>,
    /// Why nothing is coming in just now though it is being recorded, in words for the viewer. It keeps
    /// asking until the programme is over.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting: Option<String>,
    /// Deleted while it was being recorded or fetched: it goes, file and all, as soon as whoever is writing it
    /// has stopped, and is listed no longer from the moment it was asked.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub deleting: bool,
}

/// The channel a booking is for, as whoever asks knows it. A television numbers its channels itself, so
/// the same one has another id in the next room.
struct Channel<'a> {
    id: &'a str,
    name: &'a str,
    stream_url: &'a str,
}

impl Channel<'_> {
    fn is(&self, other: &Channel) -> bool {
        self.id == other.id
            || (!self.stream_url.is_empty() && stream_of(self.stream_url) == stream_of(other.stream_url))
            || named(self.name).is_some_and(|name| named(other.name) == Some(name))
    }
}

/// A channel's name without what a provider adds to it, its country and whether it runs an hour late
/// beside it: "UK: Sky Documentaries HD" and "Sky Documentaries" may be two countries' channels, and
/// recording one twice costs less than not recording the other.
fn named(name: &str) -> Option<(String, String, bool)> {
    use aurelis_heuristics::channel_name_keys as keys;
    let key = keys::normalize_for_plan_match(name);
    let country = name.split_once([':', '|']).map(|(c, _)| c.trim().to_ascii_uppercase()).filter(|c| (2..=3).contains(&c.len())).unwrap_or_default();
    (!key.is_empty()).then(|| (key, if country == "GB" { "UK".into() } else { country }, keys::is_timeshift(name)))
}

/// One address a recording can be made from.
#[derive(Debug, Clone, PartialEq)]
struct Address {
    /// Unknown for a booking whose television did not say.
    provider_id: Option<String>,
    max_connections: u32,
    headers: std::collections::BTreeMap<String, String>,
    url: String,
}

/// A programme's own times, without the minutes recorded either side: what is listed, or the whole
/// booking when only that is known.
fn own_times(start_ms: i64, end_ms: i64, programme_start_ms: Option<i64>, programme_end_ms: Option<i64>) -> (i64, i64) {
    let from = programme_start_ms.unwrap_or(start_ms).max(start_ms);
    let to = programme_end_ms.unwrap_or(end_ms).min(end_ms);
    if from < to { (from, to) } else { (start_ms, end_ms) }
}

impl RecordingEntry {
    fn own_times(&self) -> (i64, i64) {
        own_times(self.scheduled_start_ms, self.scheduled_end_ms, self.programme_start_ms, self.programme_end_ms)
    }

    /// Where it can be recorded from: the address it was booked at, then the channel's others, best first.
    fn addresses(&self) -> Vec<Address> {
        let mut all: Vec<Address> = Vec::new();
        for (source, url) in self.sources.iter().flat_map(|s| s.urls.iter().map(move |u| (s, u))) {
            if !all.iter().any(|a| stream_of(&a.url) == stream_of(url)) {
                all.push(Address { provider_id: Some(source.provider_id.clone()), max_connections: source.max_connections, headers: source.headers.clone(), url: url.clone() });
            }
        }
        if !self.stream_url.is_empty() {
            let booked = match all.iter().position(|a| stream_of(&a.url) == stream_of(&self.stream_url)) {
                Some(i) => all.remove(i),
                None => Address { provider_id: None, max_connections: 0, headers: Default::default(), url: self.stream_url.clone() },
            };
            all.insert(0, booked);
        }
        all
    }

    /// Whether this already records what is on `channel` between `from` and `to`: the only reason to
    /// refuse a booking. A channel shows one thing at a time, so two bookings are the same programme when
    /// at least half of the shorter one is shared. Anything less is the next programme: the minutes added
    /// at each end, or two guides that put the join a little apart. Three episodes in a row lost the
    /// middle one to its neighbours' extra minutes (Sky Documentaries, 29 Dec 2026).
    fn is_same_airing(&self, channel: &Channel, (from, to): (i64, i64)) -> bool {
        if self.download.is_some() || !matches!(self.status, RecordingStatus::Scheduled | RecordingStatus::Recording)
            || !channel.is(&Channel { id: &self.channel_id, name: &self.channel_name, stream_url: &self.stream_url }) {
            return false;
        }
        let (start, end) = self.own_times();
        let shared = end.min(to) - start.max(from);
        shared > 0 && shared * 2 >= (end - start).min(to - from)
    }
}

/// The addresses a television sent that can be asked at all.
fn usable(mut sources: Vec<Source>) -> Vec<Source> {
    let web = |u: &String| reqwest::Url::parse(u.trim()).is_ok_and(|u| matches!(u.scheme(), "http" | "https") && u.has_host());
    for source in &mut sources {
        source.urls.retain(web);
    }
    sources.retain(|s| !s.urls.is_empty());
    sources
}

/// What a refusal begins with when the programme is being recorded here already. The televisions go by
/// these words (`CompanionDvrClient.ALREADY_BOOKED`): anything else refused, they may record themselves.
pub const ALREADY_BOOKED: &str = "already booked";

fn already_booked(there: &RecordingEntry) -> String {
    let by = there.scheduled_by_device.trim();
    let by = if by.is_empty() { String::new() } else { format!(", by {by}") };
    format!("{ALREADY_BOOKED}: the Companion has {} on {} at that time{by}", there.title, there.channel_name)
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
    #[serde(default)]
    pub programme_start_ms: Option<i64>,
    #[serde(default)]
    pub programme_end_ms: Option<i64>,
    #[serde(default)]
    pub sources: Vec<Source>,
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

/// One place recordings may be written, as the status page shows it.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordingPlace {
    pub path: String,
    /// A short name to show: "Companion" for its own folder, else the folder's last part.
    pub name: String,
    /// Size of the disk the place is on, in MB, when it can be told.
    pub disk_total_mb: Option<u64>,
    /// The Companion's own folder (always there) rather than one from `recording_dirs`.
    pub own: bool,
    pub free_mb: Option<u64>,
    pub used_mb: u64,
    /// The `recording_max_gb` limit, in MB, when one is set.
    pub limit_mb: Option<u64>,
    pub recordings: usize,
    /// Why nothing new can be written here, when that is so.
    pub problem: Option<String>,
}

fn describe_place(path: &Path, own: bool) -> RecordingPlace {
    let problem = if !path.is_dir() {
        Some("not found: is the drive or network folder mounted in Home Assistant?".to_string())
    } else {
        let probe = path.join(".aurelis-write-test");
        match std::fs::write(&probe, b"") {
            Ok(()) => {
                let _ = std::fs::remove_file(&probe);
                None
            }
            Err(e) => Some(format!("cannot be written to: {e}")),
        }
    };
    let free_mb = crate::host::free_disk_bytes(path).ok().map(|b| b / (1024 * 1024));
    // What may be used, after the disk floor every place keeps.
    let free_mb = free_mb.map(|f| f.saturating_sub(crate::host::MIN_FREE_DISK_MB));
    let problem = problem.or_else(|| (free_mb == Some(0)).then(|| format!("low: under {} MB free on its disk", crate::host::MIN_FREE_DISK_MB)));
    let name = if own {
        "Companion".to_string()
    } else {
        path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.display().to_string())
    };
    let disk_total_mb = crate::host::total_disk_bytes(path).ok().map(|b| b / (1024 * 1024));
    RecordingPlace { path: path.display().to_string(), name, disk_total_mb, own, free_mb, used_mb: 0, limit_mb: None, recordings: 0, problem }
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
    /// Extra places a new recording may go, from `recording_dirs`.
    places: Vec<PathBuf>,
    /// The most each place may hold, from `recording_max_gb` (None: no limit but the disk).
    max_mb: Option<u64>,
    recordings: Mutex<HashMap<String, RecordingEntry>>,
    series_rules: Mutex<HashMap<String, SeriesRecordingRule>>,
    gate: tokio::sync::Mutex<()>,
    wall: WallClock,
    /// Who has a recording's file open, and when it was last asked for.
    readers: Mutex<HashMap<String, (std::sync::Weak<()>, i64)>>,
    event_callback: Mutex<Option<RecordingEventCallback>>,
    /// The streams being recorded now, each opened once however many recordings want it.
    pub feeds: Arc<crate::live_feed::LiveFeeds>,
}

fn generate_id() -> String {
    let mut bytes = [0u8; 16];
    rand::RngCore::fill_bytes(&mut rand::thread_rng(), &mut bytes);
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

impl DvrStore {
    pub fn open(data_dir: &Path, wall: WallClock) -> Arc<DvrStore> {
        Self::open_with_places(data_dir, Vec::new(), None, wall)
    }

    pub fn open_with_places(data_dir: &Path, places: Vec<PathBuf>, max_mb: Option<u64>, wall: WallClock) -> Arc<DvrStore> {
        let dir = data_dir.join(DIR_NAME);
        let files_dir = dir.join(FILES_DIR);
        let _ = std::fs::create_dir_all(&files_dir);

        let mut recordings = HashMap::new();

        let index_path = dir.join(RECORDINGS_FILE);
        if let Ok(content) = std::fs::read_to_string(&index_path) {
            if let Ok(stored) = serde_json::from_str::<StoredRecordings>(&content) {
                for mut entry in stored.recordings {
                    let file = entry.location.as_deref().map(PathBuf::from).unwrap_or_else(|| files_dir.clone()).join(format!("{}.ts", entry.id));
                    if let Ok(meta) = std::fs::metadata(&file) {
                        entry.bytes_written = meta.len();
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

        let store = Arc::new(DvrStore {
            dir,
            files_dir,
            places,
            max_mb,
            recordings: Mutex::new(recordings),
            series_rules: Mutex::new(series_rules),
            gate: tokio::sync::Mutex::new(()),
            wall,
            readers: Mutex::new(HashMap::new()),
            event_callback: Mutex::new(None),
            feeds: Default::default(),
        });
        // Deleted as they were being recorded, and the Companion stopped before they had gone.
        let left: Vec<String> = store.lock().values().filter(|e| e.deleting).map(|e| e.id.clone()).collect();
        for id in left {
            store.delete_stopped(&id, &store.pieces_on_disk(&id));
        }
        store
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
        if free_disk_mb < crate::host::MIN_FREE_DISK_MB && self.places.is_empty() {
            return Err((
                StatusCode::SERVICE_UNAVAILABLE,
                format!("Companion free disk ({free_disk_mb} MB) is below 2048 MB floor"),
            ));
        }

        // Chosen before the lock: describing the places reads the recordings too.
        let location = self.pick_place(0).map_err(|why| (StatusCode::INSUFFICIENT_STORAGE, why))?;
        let mut lock = self.lock();

        if let Some(there) = lock.values().find(|e| e.is_same_airing(&Channel { id: &req.channel_id, name: &req.channel_name, stream_url: &req.stream_url }, own_times(req.start_ms, req.end_ms, req.programme_start_ms, req.programme_end_ms))) {
            return Err((StatusCode::CONFLICT, already_booked(there)));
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
            location: location.clone(),
            programme_start_ms: req.programme_start_ms.filter(|t| (req.start_ms..req.end_ms).contains(t)),
            programme_end_ms: req.programme_end_ms.filter(|t| *t > req.start_ms && *t <= req.end_ms),
            advert_breaks: None,
            download: None,
            sources: usable(req.sources),
            waiting: None,
            deleting: false,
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
        if free_disk_mb < crate::host::MIN_FREE_DISK_MB && self.places.is_empty() {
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

        // Chosen before the lock: describing the places reads the recordings too.
        let location = self.pick_place(0).map_err(|why| (StatusCode::INSUFFICIENT_STORAGE, why))?;
        let mut lock = self.lock();
        if let Some(there) = lock.values().find(|e| e.is_same_airing(&Channel { id: channel_id, name: channel_name, stream_url: &stream_url }, (start_ms, end_ms))) {
            return Err((StatusCode::CONFLICT, already_booked(there)));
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
            location: location.clone(),
            download: None,
            programme_start_ms: None,
            programme_end_ms: None,
            advert_breaks: None,
            sources: Vec::new(),
            waiting: None,
            deleting: false,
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
        if free_disk_mb < crate::host::MIN_FREE_DISK_MB && self.places.is_empty() {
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

    /// Bookings that already record the programme proposed (`is_same_airing`).
    pub fn check_conflicts(&self, req: &CheckConflictRequest) -> Vec<ConflictInfo> {
        let lock = self.lock();
        let mut conflicts = Vec::new();
        
        for existing in lock.values() {
            if !existing.is_same_airing(&Channel { id: &req.channel_id, name: "", stream_url: "" }, (req.start_ms, req.end_ms)) {
                continue;
            }
            if let Some(exclude_id) = &req.exclude_recording_id {
                if existing.id == *exclude_id {
                    continue;
                }
            }
            
            // The programmes themselves: the minutes recorded either side may overlap, and are kept.
            let (existing_start, existing_end) = existing.own_times();
            let overlap_start = req.start_ms.max(existing_start);
            let overlap_end = req.end_ms.min(existing_end);
            
            if overlap_start < overlap_end {
                let overlap_duration = overlap_end - overlap_start;
                
                // Calculate suggested trim times
                let suggested_trim_new_start = if overlap_start == req.start_ms {
                    Some(overlap_end)
                } else {
                    None
                };
                let suggested_trim_new_end = if overlap_end == req.end_ms {
                    Some(overlap_start)
                } else {
                    None
                };
                let suggested_trim_existing_start = if overlap_start == existing_start {
                    Some(overlap_end)
                } else {
                    None
                };
                let suggested_trim_existing_end = if overlap_end == existing_end {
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
                // `schedule` takes the lock itself: held on to here, no recording could be reached again.
                drop(lock);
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
        let mut list: Vec<RecordingEntry> = lock.values().filter(|e| !e.deleting).cloned().collect();
        list.sort_by_key(|r| r.scheduled_start_ms);
        list
    }

    /// Deletes one that was stopped to be deleted, with every `file` it was being recorded into. Until 31 Dec
    /// 2026 "Stop and delete" stopped it and left it there, 407 MB of it, under a tab for conflicts.
    fn delete_stopped(&self, id: &str, files: &[PathBuf]) {
        for file in files {
            let _ = std::fs::remove_file(file);
        }
        let _ = self.delete(id);
        eprintln!("dvr {id}: stopped and deleted");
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
            // Whoever is recording it sees this within a second, stops, and deletes it for good
            // (`capture_stream`, `downloads::fetch`). It is listed no longer from now on.
            let now = (self.wall)();
            if let Some(e) = lock.get_mut(id) {
                e.status = RecordingStatus::Cancelled;
                e.deleting = true;
                e.actual_end_ms = Some(now);
            }
            let _ = self.persist_locked(&lock);
            return Ok(());
        }

        // Remove from memory
        let location = lock.remove(id).and_then(|e| e.location);
        let _ = self.persist_locked(&lock);

        // Delete underlying file
        let path = self.path_in(location.as_deref(), id);
        let _ = std::fs::remove_file(path);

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

    /// The provider moved: a recording still to come is made at the channel's address as it is now. Changed where it stands, so
    /// nothing else about the booking can be lost, and never one that has begun (owner, 26 Dec 2026: "companion should change
    /// immediately if any source changes").
    ///
    /// The channel's other addresses come the same way, and may come once it has begun: they are what it turns to when the one
    /// it is using refuses.
    pub fn move_address(&self, id: &str, stream_url: &str, sources: Option<Vec<Source>>) -> Result<(), (StatusCode, String)> {
        let there = reqwest::Url::parse(stream_url.trim()).ok().filter(|u| matches!(u.scheme(), "http" | "https") && u.has_host());
        if there.is_none() {
            return Err((StatusCode::BAD_REQUEST, "the new address is not a web address".to_string()));
        }
        let mut lock = self.lock();
        let entry = lock.get_mut(id).ok_or((StatusCode::NOT_FOUND, "recording not found".to_string()))?;
        let same = stream_of(&entry.stream_url) == stream_of(stream_url);
        let allowed = match entry.status {
            RecordingStatus::Scheduled => true,
            RecordingStatus::Recording => same,
            _ => false,
        };
        if !allowed || entry.download.is_some() {
            return Err((StatusCode::CONFLICT, "only a recording still to come can be given another address".to_string()));
        }
        let before = (entry.stream_url.clone(), entry.sources.clone());
        entry.stream_url = stream_url.trim().to_string();
        if let Some(sources) = sources {
            entry.sources = usable(sources);
        }
        if let Err(e) = self.persist_locked(&lock) {
            if let Some(entry) = lock.get_mut(id) {
                (entry.stream_url, entry.sources) = before;
            }
            return Err((StatusCode::INTERNAL_SERVER_ERROR, format!("failed to persist: {e}")));
        }
        Ok(())
    }

    /// Why nothing is coming in for a recording, or that it is again.
    fn say_waiting(&self, id: &str, why: Option<String>) {
        let mut lock = self.lock();
        let Some(entry) = lock.get_mut(id).filter(|e| e.waiting != why) else { return };
        entry.waiting = why;
        let _ = self.persist_locked(&lock);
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
                let location = lock.remove(&id).and_then(|e| e.location);
                let path = self.path_in(location.as_deref(), &id);
                if let Ok(meta) = std::fs::metadata(&path) {
                    freed_bytes += meta.len();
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

                let location = lock.remove(&id).and_then(|e| e.location);
                let path = self.path_in(location.as_deref(), &id);
                if let Ok(meta) = std::fs::metadata(&path) {
                    freed_bytes += meta.len();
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
        // Deleted while its end was being seen to: that would have brought it back.
        if self.get(id).is_some_and(|e| e.deleting) {
            return self.delete_stopped(id, &[]);
        }
        let mut event_to_emit: Option<RecordingEvent> = None;
        
        {
            let mut lock = self.lock();
            if let Some(entry) = lock.get_mut(id) {
                let old_status = entry.status;
                entry.status = status;
                entry.bytes_written = bytes;
                // One cut off by a restart may be closed long after its programme ended.
                entry.actual_end_ms = Some((self.wall)().min(entry.scheduled_end_ms));
                entry.waiting = None;
                if let Some(err) = error {
                    entry.failure_reason = Some(err);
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
        let location = self.lock().get(id).and_then(|e| e.location.clone());
        self.path_in(location.as_deref(), id)
    }

    fn path_in(&self, location: Option<&str>, id: &str) -> PathBuf {
        location.map(PathBuf::from).unwrap_or_else(|| self.files_dir.clone()).join(format!("{id}.ts"))
    }

    /// Every place a recording may be written, with what can be said about it now: the Companion's
    /// own folder first, then each of `recording_dirs`.
    pub fn places(&self) -> Vec<RecordingPlace> {
        let mut out = vec![describe_place(&self.files_dir, true)];
        out.extend(self.places.iter().map(|p| describe_place(p, false)));
        let lock = self.lock();
        for place in &mut out {
            let here: Vec<&RecordingEntry> = lock
                .values()
                .filter(|e| match (&e.location, place.own) {
                    (None, true) => true,
                    (Some(l), false) => Path::new(l) == Path::new(&place.path),
                    _ => false,
                })
                .collect();
            place.recordings = here.len();
            place.used_mb = here.iter().map(|e| e.bytes_written).sum::<u64>().div_ceil(1024 * 1024);
            if let Some(max) = self.max_mb {
                // The limit is room as much as the disk is: free is whichever runs out first.
                let room = max.saturating_sub(place.used_mb);
                place.free_mb = Some(place.free_mb.map_or(room, |f| f.min(room)));
                place.limit_mb = Some(max);
                if room == 0 && place.problem.is_none() {
                    place.problem = Some(format!("full: holds {} MB of its {} MB limit", place.used_mb, max));
                }
            }
        }
        out
    }

    /// Where a new recording goes: the usable place with the most free space. `None` is the
    /// Companion's own folder; a place that cannot be written to is passed over.
    /// When no place can take it, the reason names each place and why.
    ///
    /// `need_mb` is what the recording is expected to take: a place with that much room is
    /// preferred, and with none, the place with the most room (a recording that runs short there
    /// moves on while it records).
    fn pick_place(&self, need_mb: u64) -> Result<Option<String>, String> {
        let places = self.places();
        let usable = || places.iter().filter(|p| p.problem.is_none());
        let roomy = usable().filter(|p| p.free_mb.unwrap_or(0) >= need_mb).max_by_key(|p| p.free_mb.unwrap_or(0));
        match roomy.or_else(|| usable().max_by_key(|p| p.free_mb.unwrap_or(0))) {
            Some(p) => Ok((!p.own).then(|| p.path.clone())),
            None => Err(format!(
                "no recording place has room: {}",
                places.iter().map(|p| format!("{} {}", p.path, p.problem.as_deref().unwrap_or(""))).collect::<Vec<_>>().join("; "),
            )),
        }
    }

    /// Before a recording starts: keep its place if that place can take `need_mb`, else move it to
    /// one that can. A place that is merely tight is kept when nowhere is better. `Err` when no
    /// place can be written to at all.
    pub fn prepare_place(&self, id: &str, need_mb: u64) -> Result<(), String> {
        let current = self.lock().get(id).and_then(|e| e.location.clone());
        let places = self.places();
        let here = places.iter().find(|p| match (&current, p.own) {
            (None, true) => true,
            (Some(l), false) => Path::new(l) == Path::new(&p.path),
            _ => false,
        });
        if here.is_some_and(|p| p.problem.is_none() && p.free_mb.unwrap_or(0) >= need_mb) {
            return Ok(());
        }
        let chosen = self.pick_place(need_mb)?;
        if chosen != current {
            let mut lock = self.lock();
            if let Some(e) = lock.get_mut(id) {
                eprintln!("dvr {id}: moved from {} to {} before it started (needs about {need_mb} MB)", current.as_deref().unwrap_or("the Companion's folder"), chosen.as_deref().unwrap_or("the Companion's folder"));
                e.location = chosen;
                let _ = self.persist_locked(&lock);
            }
        }
        Ok(())
    }

    /// Puts a finished programme in the queue to be fetched. Asking twice for one that is waiting,
    /// under way or already here gives back that one; one that failed or came short starts afresh.
    pub fn queue_download(&self, req: crate::downloads::DownloadRequest) -> Result<RecordingEntry, (StatusCode, String)> {
        let now = (self.wall)();
        if req.end_ms <= req.start_ms {
            return Err((StatusCode::BAD_REQUEST, "the programme's end must be after its start".into()));
        }
        if req.end_ms > now {
            return Err((StatusCode::BAD_REQUEST, "the programme has not finished yet".into()));
        }
        if req.sources.is_empty() {
            return Err((StatusCode::BAD_REQUEST, "no provider was named that has it".into()));
        }
        let before: Vec<RecordingEntry> = self.lock().values()
            .filter(|e| e.download.is_some() && e.channel_id == req.channel_id && e.scheduled_start_ms == req.start_ms)
            .cloned().collect();
        if let Some(e) = before.iter().find(|e| matches!(e.status, RecordingStatus::Scheduled | RecordingStatus::Recording | RecordingStatus::Finished)) {
            return Ok(e.clone());
        }
        let need_mb = expected_mb(req.start_ms, req.end_ms);
        let location = self.download_place(need_mb).map_err(|why| (StatusCode::INSUFFICIENT_STORAGE, why))?;
        // One that brought nothing gives way to this one. A part that did arrive is somebody's, and stays.
        for e in before.iter().filter(|e| e.status == RecordingStatus::Failed) {
            let _ = self.delete(&e.id);
        }
        let id = generate_id();
        let entry = RecordingEntry {
            id: id.clone(),
            channel_id: req.channel_id,
            channel_name: req.channel_name,
            title: req.title,
            description: req.description,
            stream_url: String::new(),
            scheduled_start_ms: req.start_ms,
            scheduled_end_ms: req.end_ms,
            actual_start_ms: Some(req.start_ms),
            actual_end_ms: None,
            status: RecordingStatus::Scheduled,
            file_name: Some(format!("{id}.ts")),
            bytes_written: 0,
            scheduled_by_device: req.device_name,
            failure_reason: None,
            created_at_ms: now,
            playback_url: None,
            protected: false,
            padding_before_ms: 0,
            padding_after_ms: 0,
            catchup_url: None,
            series_title: None,
            episode_number: None,
            episode_title: None,
            programme_year: None,
            location,
            download: Some(crate::downloads::Download {
                sources: req.sources, got_ms: 0, note: None, retry_at_ms: 0, attempts: 0, source: 0, url: 0, adverts: None,
            }),
            programme_start_ms: Some(req.start_ms),
            programme_end_ms: Some(req.end_ms),
            advert_breaks: None,
            sources: Vec::new(),
            waiting: None,
            deleting: false,
        };
        let mut lock = self.lock();
        lock.insert(id, entry.clone());
        self.persist_locked(&lock).map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, format!("failed to persist the download: {e}")))?;
        Ok(entry)
    }

    /// Where a download of `need_mb` may go. Its own folder has to keep `DOWNLOAD_SPARE_MB` over:
    /// below that the scheduler deletes the oldest recordings, and nobody asked for that.
    fn download_place(&self, need_mb: u64) -> Result<Option<String>, String> {
        let places = self.places();
        let room = |p: &RecordingPlace| p.free_mb.unwrap_or(0).saturating_sub(if p.own { DOWNLOAD_SPARE_MB } else { 0 });
        let best = places.iter().filter(|p| p.problem.is_none()).max_by_key(|p| room(p));
        match best {
            Some(p) if room(p) >= need_mb => Ok((!p.own).then(|| p.path.clone())),
            _ => Err(format!(
                "not enough room on the Companion: it may need {:.1} GB and there is {:.1} GB to spare",
                need_mb as f64 / 1024.0, best.map_or(0, room) as f64 / 1024.0,
            )),
        }
    }

    /// Asked again as a download starts: hours may have passed in the queue. What has already come
    /// stays where it is.
    pub fn room_for_download(&self, id: &str, programme_ms: i64) -> Result<(), String> {
        let Some(entry) = self.get(id) else { return Ok(()) };
        if entry.bytes_written > 0 {
            return Ok(());
        }
        let location = self.download_place(expected_mb(0, programme_ms))?;
        if let Some(e) = self.lock().get_mut(id) {
            e.location = location;
        }
        Ok(())
    }

    /// Whether there is room beside a finished file for the one that will take its place.
    pub fn room_to_cut(&self, id: &str) -> Result<(), String> {
        let size = std::fs::metadata(self.file_path(id)).map_err(|e| format!("its file could not be found: {e}"))?.len() / (1024 * 1024);
        let dir = self.place_dir(id);
        let spare = self.places().iter().find(|p| Path::new(&p.path) == dir)
            .map_or(0, |p| p.free_mb.unwrap_or(0).saturating_sub(if p.own { DOWNLOAD_SPARE_MB } else { 0 }));
        if spare < size {
            return Err(format!("not enough room to make the new file: it needs {:.1} GB and there is {:.1} GB to spare", size as f64 / 1024.0, spare as f64 / 1024.0));
        }
        Ok(())
    }

    /// Files left half written by a restart.
    pub fn clear_unfinished_cuts(&self) {
        for dir in std::iter::once(&self.files_dir).chain(self.places.iter()) {
            for file in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                if file.path().extension().is_some_and(|e| e == CUT) {
                    let _ = std::fs::remove_file(file.path());
                }
            }
        }
    }

    /// Held by whoever is being sent a recording, for as long as they are.
    pub fn reading(&self, id: &str) -> Arc<()> {
        let mut readers = self.readers.lock().unwrap_or_else(|e| e.into_inner());
        let held = readers.get(id).and_then(|r| r.0.upgrade()).unwrap_or_default();
        readers.insert(id.to_string(), (Arc::downgrade(&held), (self.wall)()));
        held
    }

    /// Whether somebody is watching a recording: being sent it now, or in the last quarter of an hour,
    /// since a player that is paused asks for nothing.
    pub fn in_use(&self, id: &str) -> bool {
        let readers = self.readers.lock().unwrap_or_else(|e| e.into_inner());
        readers.get(id).is_some_and(|(held, at)| held.strong_count() > 0 || (self.wall)() - at < 15 * 60_000)
    }

    /// Changes what is known of a download, writing it down only when it changed.
    pub fn note_download(&self, id: &str, change: impl FnOnce(&mut crate::downloads::Download)) {
        let mut lock = self.lock();
        let Some(d) = lock.get_mut(id).and_then(|e| e.download.as_mut()) else { return };
        let before = d.clone();
        change(d);
        if *d != before {
            let _ = self.persist_locked(&lock);
        }
    }

    #[cfg(test)]
    pub fn put(&self, entry: RecordingEntry) {
        self.lock().insert(entry.id.clone(), entry);
    }

    /// Writes down where the advert breaks are in a recording, or why that is not known.
    pub fn note_breaks(&self, id: &str, marks: crate::downloads::Marks) {
        let mut lock = self.lock();
        let Some(e) = lock.get_mut(id) else { return };
        e.advert_breaks = Some(marks);
        let _ = self.persist_locked(&lock);
    }

    pub fn download_progress(&self, id: &str, bytes: u64, got_ms: i64) {
        let mut lock = self.lock();
        let Some(e) = lock.get_mut(id) else { return };
        e.bytes_written = bytes;
        if let Some(d) = e.download.as_mut() {
            d.got_ms = got_ms;
        }
        let _ = self.persist_locked(&lock);
    }

    pub fn finish_download(&self, id: &str, status: RecordingStatus, why: Option<String>) {
        let Some(entry) = self.get(id) else { return };
        self.note_download(id, |d| {
            d.note = None;
            d.sources.clear();
        });
        self.finish_recording(id, status, entry.bytes_written, why);
    }

    /// While recording into `dir`: `Some(why)` when that place has run low or reached its limit.
    pub fn place_low(&self, dir: &Path) -> Option<String> {
        self.places().into_iter().find(|p| Path::new(&p.path) == dir).and_then(|p| p.problem)
    }

    /// A place other than `dir` with room for `need_mb` (or the most room), for a recording that
    /// has to move on. `None` is the Companion's own folder.
    pub fn place_other_than(&self, dir: &Path, need_mb: u64) -> Option<PathBuf> {
        let places = self.places();
        let others = || places.iter().filter(|p| p.problem.is_none() && Path::new(&p.path) != dir);
        others()
            .filter(|p| p.free_mb.unwrap_or(0) >= need_mb)
            .max_by_key(|p| p.free_mb.unwrap_or(0))
            .or_else(|| others().max_by_key(|p| p.free_mb.unwrap_or(0)))
            .map(|p| PathBuf::from(&p.path))
    }

    /// The folder a recording's file is in now.
    pub fn place_dir(&self, id: &str) -> PathBuf {
        self.file_path(id).parent().map(Path::to_path_buf).unwrap_or_else(|| self.files_dir.clone())
    }

    /// What is on disk of a recording, in the order it was recorded: its own file, then the pieces
    /// it went on in when a place ran short.
    fn pieces_on_disk(&self, id: &str) -> Vec<PathBuf> {
        let first = self.file_path(id);
        let prefix = format!("{id}.part");
        let mut parts: Vec<(u32, PathBuf)> = std::iter::once(&self.files_dir)
            .chain(self.places.iter())
            .filter_map(|dir| std::fs::read_dir(dir).ok())
            .flat_map(|files| files.flatten().map(|f| f.path()))
            .filter_map(|path| {
                let n = path.file_name()?.to_str()?.strip_prefix(&prefix)?.strip_suffix(".ts")?.parse().ok()?;
                Some((n, path))
            })
            .collect();
        parts.sort();
        std::iter::once(first).filter(|p| p.exists()).chain(parts.into_iter().map(|(_, p)| p)).collect()
    }

    /// After a recording was joined into `dir`: record that its file now lives there.
    pub fn set_place(&self, id: &str, dir: &Path) {
        let mut lock = self.lock();
        if let Some(e) = lock.get_mut(id) {
            e.location = (dir != self.files_dir).then(|| dir.display().to_string());
            let _ = self.persist_locked(&lock);
        }
    }

    #[cfg(test)]
    pub fn set_clock(&mut self, wall: WallClock) {
        self.wall = wall;
    }

    /// Added up from the recordings each time. A total kept beside them went wrong: a recording that had just
    /// finished was hardly in it, and deleting that one took all of it off, to below nothing.
    pub fn used_bytes(&self) -> u64 {
        self.lock().values().map(|e| e.bytes_written).sum()
    }

    pub fn used_mb(&self) -> u64 {
        self.used_bytes().div_ceil(1024 * 1024)
    }

    pub async fn reset(&self) -> Result<(), String> {
        let _guard = self.gate.lock().await;
        {
            let mut lock = self.lock();
            // Files kept on another drive are not under this store's own folder.
            for e in lock.values() {
                if let Some(l) = &e.location {
                    let _ = std::fs::remove_file(Path::new(l).join(format!("{}.ts", e.id)));
                }
            }
            lock.clear();
        }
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
        if free_disk_mb < crate::host::MIN_FREE_DISK_MB && self.places.is_empty() {
            return Err((
                StatusCode::SERVICE_UNAVAILABLE,
                format!("Companion free disk ({free_disk_mb} MB) is below 2048 MB floor"),
            ));
        }

        // Chosen before the lock: describing the places reads the recordings too.
        let location = self.pick_place(0).map_err(|why| (StatusCode::INSUFFICIENT_STORAGE, why))?;
        let mut lock = self.lock();
        
        if let Some(there) = lock.values().find(|e| e.is_same_airing(&Channel { id: &req.channel_id, name: &req.channel_name, stream_url: &req.stream_url }, (req.start_ms, req.end_ms))) {
            return Err((StatusCode::CONFLICT, already_booked(there)));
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
            location: location.clone(),
            download: None,
            programme_start_ms: None,
            programme_end_ms: None,
            advert_breaks: None,
            sources: Vec::new(),
            waiting: None,
            deleting: false,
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
            .filter(|r| !r.deleting)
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
        self.delete(id)
    }

    /// External Scheduler API: Get disk usage info
    pub fn external_disk_info(&self, free_mb: u64) -> DiskInfo {
        let used_bytes = self.used_bytes();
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
    let mut picked_up = false;

    loop {
        interval.tick().await;

        if state.is_paused() {
            continue;
        }

        if !std::mem::replace(&mut picked_up, true) {
            pick_up_cut_off(&state);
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
            if entry.status == RecordingStatus::Scheduled && entry.download.is_none() {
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
                    // A place that is low, full or too small for this recording gives way to one
                    // that has room; with nowhere to write at all, it fails and says why.
                    let need = expected_mb(now.max(entry.scheduled_start_ms), entry.scheduled_end_ms);
                    if let Err(why) = state.dvr.prepare_place(&entry.id, need) {
                        state.dvr.update_status(&entry.id, RecordingStatus::Failed, Some(0), Some(format!("cancelled: {why}")));
                        continue;
                    }

                    let s = state.clone();
                    let e = entry.clone();
                    tokio::spawn(async move {
                        capture_stream(s, e, None).await;
                    });
                }
            }
        }
    }
}

/// A recording this Companion was making when it stopped.
pub(crate) struct CutOff {
    /// What it had written, in order.
    pieces: Vec<PathBuf>,
    /// When it last wrote.
    at_ms: i64,
}

/// Carries on with every recording a restart cut off, or closes it when its programme is over.
///
/// Called once, before anything is captured, so whatever still says it is recording is not. Until
/// 0.2.57 nothing did this: an update at 21:47 on 22 Dec 2026 ended a recording that ran until
/// later, and it said "Recording" from then on.
fn pick_up_cut_off(state: &Arc<AppState>) {
    for entry in state.dvr.list().into_iter().filter(|e| e.status == RecordingStatus::Recording && e.download.is_none()) {
        let pieces = state.dvr.pieces_on_disk(&entry.id);
        let wrote = pieces.last().and_then(|p| std::fs::metadata(p).ok()?.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok());
        let at_ms = wrote.map(|d| d.as_millis() as i64).or(entry.actual_start_ms).unwrap_or(entry.scheduled_start_ms).min(state.wall_ms());
        eprintln!("dvr {}: cut off by a restart {} s ago; picking it up", entry.id, (state.wall_ms() - at_ms) / 1000);
        tokio::spawn(capture_stream(state.clone(), entry, Some(CutOff { pieces, at_ms })));
    }
}

/// What a recording is expected to take, for choosing where it goes: 4 GB an hour, a high-bitrate
/// HD channel. An estimate, so a place is checked again while the recording runs.
const ESTIMATE_MB_PER_HOUR: i64 = 4096;

/// What a download leaves free in the Companion's own folder, over the 2 GB floor already taken off:
/// together they are the 5 GB below which the oldest recordings are deleted.
const DOWNLOAD_SPARE_MB: u64 = 3072;
/// The ending of a file being written to take a finished one's place, without its adverts.
pub const CUT: &str = "cut";

fn expected_mb(from_ms: i64, to_ms: i64) -> u64 {
    ((to_ms - from_ms).max(0) * ESTIMATE_MB_PER_HOUR / 3_600_000) as u64
}

/// Waits between reconnects (the last repeats) so a dead provider is not hammered.
const CAPTURE_RETRY_WAITS_MS: &[u64] = if cfg!(test) { &[300, 600] } else { &[5_000, 15_000, 30_000, 60_000] };
/// More time than this missing in drops marks the recording Partial rather than Finished.
const CAPTURE_GAP_PARTIAL_MS: i64 = 60_000;

/// A stream that has come in for this long since its last drop starts its waits from the shortest again.
const FLOWING_AGAIN: Duration = Duration::from_secs(60);
/// How long a recording waits for the next piece before it looks up whether it is over, or wanted no longer. Some
/// channels send one every ten seconds.
const LOOKS_UP: Duration = Duration::from_secs(1);
/// How long a recording waits for a television to come over to the shared connection when the provider has
/// no other: a television is told within fifteen seconds and takes two or three over it.
const SHARE_WAIT: Duration = if cfg!(test) { Duration::from_secs(3) } else { Duration::from_secs(25) };

/// The addresses worth asking, in the order to ask them: one that is open here already, then those with a
/// connection to spare, then those that have none. `only` keeps to the one it was coming from.
async fn where_from(state: &Arc<AppState>, entry: &RecordingEntry, only: Option<&Address>) -> VecDeque<(Address, Standing)> {
    // Read again each time: a television may have sent the channel's other addresses since.
    let mut all = state.dvr.get(&entry.id).unwrap_or_else(|| entry.clone()).addresses();
    if let Some(only) = only.filter(|a| all.contains(a)) {
        all = vec![only.clone()];
    }
    let mut asked = Vec::with_capacity(all.len());
    for at in all {
        let standing = state.tuner.standing(at.provider_id.as_deref(), at.max_connections, &at.url).await;
        asked.push((at, standing));
    }
    asked.sort_by_key(|(_, standing)| match standing {
        Standing::Open => 0,
        Standing::Free | Standing::Watched { full: false, .. } => 1,
        Standing::Watched { full: true, .. } => 2,
        Standing::Full(_) => 3,
    });
    asked.into()
}

fn still_wanted(state: &Arc<AppState>, entry: &RecordingEntry) -> bool {
    state.wall_ms() < entry.scheduled_end_ms && !deleted(state, entry)
}

/// Whether it has been deleted, or everything has, while it is being recorded.
fn deleted(state: &Arc<AppState>, entry: &RecordingEntry) -> bool {
    state.dvr.get(&entry.id).is_none_or(|e| e.status != RecordingStatus::Recording)
}

/// Waits for a television to bring its connection here, where the recording joins it. One that cannot (an
/// older Aurelis, a VPN) is not waited for longer than that: the provider is asked all the same.
async fn wait_to_share(state: &Arc<AppState>, entry: &RecordingEntry, at: &Address, by: &str) {
    let by = if by.trim().is_empty() { "a television" } else { by };
    state.dvr.say_waiting(&entry.id, Some(format!("waiting for {by} to share its connection")));
    let until = tokio::time::Instant::now() + SHARE_WAIT;
    while tokio::time::Instant::now() < until && still_wanted(state, entry) {
        tokio::time::sleep(Duration::from_millis(500)).await;
        if !matches!(state.tuner.standing(at.provider_id.as_deref(), at.max_connections, &at.url).await, Standing::Watched { full: true, .. }) {
            return;
        }
    }
}

/// Rests before the provider is asked again, for less when there is no need to: somebody else has opened
/// the stream here, or a connection that was taken is free.
async fn rest(state: &Arc<AppState>, entry: &RecordingEntry, for_ms: u64) {
    let taken = |s: &Standing| matches!(s, Standing::Full(_) | Standing::Watched { full: true, .. });
    let before = where_from(state, entry, None).await;
    let until = tokio::time::Instant::now() + Duration::from_millis(for_ms);
    while tokio::time::Instant::now() < until && still_wanted(state, entry) {
        let over = Duration::from_millis((entry.scheduled_end_ms - state.wall_ms()).max(0) as u64);
        tokio::time::sleep(over.min(until - tokio::time::Instant::now()).min(Duration::from_secs(1))).await;
        let now = where_from(state, entry, None).await;
        let freed = |(at, s): &(Address, Standing)| !taken(s) && before.iter().any(|(b, then)| b == at && taken(then));
        if now.iter().any(|on| on.1 == Standing::Open || freed(on)) {
            return;
        }
    }
}

/// Records a channel until the scheduled end.
///
/// Nothing but the viewer, a full disk or the end of the programme ends it. A provider that refuses is
/// asked again, at the channel's other addresses first: a refusal is usually its connection limit, which
/// passes, and until 31 Dec 2026 the first one was final (three programmes in one evening, HTTP 401).
///
/// A live stream never ends, so the client has no total timeout: the old 15-second total
/// timeout cut every recording 15 s in (25 Nov 2026: two Channel 4 recordings, 7 MB each, both
/// "Partial: stream disconnected"). Instead a silent stream counts as dropped, and a drop is
/// reconnected and appended to the same file until the end, as an MPEG-TS stream allows. One that
/// was `cut` off by a restart is a drop like any other. Recordings of the same stream share one
/// connection (`live_feed.rs`): the extra minutes of two in a row are recorded at the same time.
pub(crate) async fn capture_stream(state: Arc<AppState>, entry: RecordingEntry, cut: Option<CutOff>) {
    state.dvr.update_status(&entry.id, RecordingStatus::Recording, None, None);

    let file_path = state.dvr.file_path(&entry.id);
    // Where the capture is writing now, and the earlier pieces when it has had to move on.
    let resuming = cut.is_some();
    let (mut pieces, cut_at) = cut.map(|c| (c.pieces, Some(c.at_ms))).unwrap_or_default();
    let already: u64 = pieces.iter().filter_map(|p| std::fs::metadata(p).ok()).map(|m| m.len()).sum();
    let mut current_path = pieces.pop().unwrap_or(file_path);
    let mut place_dir = current_path.parent().map(Path::to_path_buf).unwrap_or_else(|| state.dvr.place_dir(&entry.id));
    let opened = tokio::fs::OpenOptions::new().create(true).write(true).append(resuming).truncate(!resuming).open(&current_path).await;
    let file = match opened {
        Ok(f) => f,
        Err(e) => {
            // What an earlier run recorded is still there, whatever became of this one.
            let status = if already > 0 { RecordingStatus::Partial } else { RecordingStatus::Failed };
            state.dvr.finish_recording(&entry.id, status, already, Some(format!("failed to open file: {e}")));
            return;
        }
    };

    let mut writer = tokio::io::BufWriter::new(file);
    let mut written = already;
    let mut last_progress = tokio::time::Instant::now();
    let mut fatal: Option<String> = None;
    let mut drops = u32::from(resuming);
    let mut gap_ms = 0i64;
    let mut last_error = resuming.then(|| "the Companion restarted while recording".to_string());
    let mut dropped_at = cut_at;

    let mut tries = 0usize;
    let mut to_try: VecDeque<(Address, Standing)> = VecDeque::new();
    // Where it has been coming from, and that it is being recorded from there.
    let mut from: Option<Address> = None;
    let mut _claim: Option<crate::live_feed::Recording> = None;

    'connect: loop {
        if state.wall_ms() >= entry.scheduled_end_ms {
            break;
        }
        if deleted(&state, &entry) {
            fatal = Some("cancelled".into());
            break;
        }
        if to_try.is_empty() {
            // The one it was coming from is asked first by itself: another provider's copy of the channel
            // is laid out differently, so the file changes part way through.
            to_try = where_from(&state, &entry, from.as_ref().filter(|_| tries < 1)).await;
        }
        let Some((at, standing)) = to_try.pop_front() else {
            fatal = Some("the booking has no address to record from".into());
            break;
        };
        // From now on a television playing it straight from the provider is asked to come through here.
        _claim = Some(state.dvr.feeds.recording(&at.url, &entry.title));
        if let Standing::Watched { by, full: true } = &standing {
            wait_to_share(&state, &entry, &at, by).await;
            if !still_wanted(&state, &entry) {
                continue;
            }
        }
        let attempt_error = match state.dvr.feeds.open(&at.url, &at.headers).await {
            Ok(mut stream) => {
                let mut error = None;
                let mut flowing: Option<tokio::time::Instant> = None;
                loop {
                    let next = tokio::time::timeout(LOOKS_UP, stream.next()).await;
                    if state.wall_ms() >= entry.scheduled_end_ms {
                        break 'connect;
                    }
                    if deleted(&state, &entry) {
                        fatal = Some("cancelled".into());
                        break 'connect;
                    }
                    let chunk_res = match next {
                        Ok(Some(piece)) => piece,
                        Ok(None) => break,
                        Err(_) => continue,
                    };
                    if written % (8 * 1024 * 1024) < 65536 {
                        // The place has run low or reached its limit: carry on in another place
                        // with room, and join the pieces when the recording ends.
                        if let Some(why) = state.dvr.place_low(&place_dir) {
                            let need = written / (1024 * 1024) + expected_mb(state.wall_ms(), entry.scheduled_end_ms);
                            match state.dvr.place_other_than(&place_dir, need) {
                                Some(next) => {
                                    let _ = writer.flush().await;
                                    let next_path = next.join(format!("{}.part{}.ts", entry.id, pieces.len() + 1));
                                    match tokio::fs::OpenOptions::new().create(true).write(true).truncate(true).open(&next_path).await {
                                        Ok(f) => {
                                            eprintln!("dvr {}: {} {why}; continuing in {}", entry.id, place_dir.display(), next.display());
                                            pieces.push(std::mem::replace(&mut current_path, next_path));
                                            writer = tokio::io::BufWriter::new(f);
                                            place_dir = next;
                                        }
                                        Err(e) => {
                                            fatal = Some(format!("{} {why}, and {} could not be opened: {e}", place_dir.display(), next.display()));
                                            break 'connect;
                                        }
                                    }
                                }
                                // Only past its own limit, and nowhere better: the limit is a
                                // preference, so keep recording. Low on disk is not.
                                None if why.starts_with("full") => {}
                                None => {
                                    fatal = Some(format!("{} {why}; no other recording place has room", place_dir.display()));
                                    break 'connect;
                                }
                            }
                        }
                    }
                    match chunk_res {
                        Ok(chunk) => {
                            if flowing.is_none() {
                                if let Some(why) = crate::stream_relay::not_a_stream(&stream.content_type, &chunk) {
                                    error = Some(why.to_string());
                                    break;
                                }
                                if let Some(at) = dropped_at.take() {
                                    gap_ms += (state.wall_ms() - at).max(0);
                                    eprintln!("dvr {}: coming in, {} s missing so far", entry.id, gap_ms / 1000);
                                }
                                flowing = Some(tokio::time::Instant::now());
                                from = Some(at.clone());
                                to_try.clear();
                                state.dvr.say_waiting(&entry.id, None);
                            }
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
                            error = Some(e);
                            break;
                        }
                    }
                }
                if flowing.is_some_and(|since| since.elapsed() >= FLOWING_AGAIN) {
                    tries = 0;
                }
                error.unwrap_or_else(|| "the provider ended the stream".into())
            }
            Err(why) => why,
        };
        if dropped_at.is_none() {
            drops += 1;
            // It may be asked for up to half a minute early, and nothing is missing until it is due.
            dropped_at = Some(state.wall_ms().max(entry.scheduled_start_ms));
            let _ = writer.flush().await;
            state.dvr.update_bytes(&entry.id, written);
        }
        eprintln!("dvr {}: {attempt_error}; {} more to try before a rest", entry.id, to_try.len());
        state.dvr.say_waiting(&entry.id, Some(attempt_error.clone()));
        last_error = Some(attempt_error);
        if !to_try.is_empty() {
            continue;
        }
        let wait = CAPTURE_RETRY_WAITS_MS[tries.min(CAPTURE_RETRY_WAITS_MS.len() - 1)];
        tries += 1;
        rest(&state, &entry, wait).await;
    }
    if let Some(at) = dropped_at {
        gap_ms += (state.wall_ms().min(entry.scheduled_end_ms) - at).max(0);
    }

    let _ = writer.flush().await;
    drop(writer);

    // Whatever ended it, one that is to be deleted has nothing more to say.
    if state.dvr.get(&entry.id).is_none_or(|e| e.deleting) {
        pieces.push(current_path);
        return state.dvr.delete_stopped(&entry.id, &pieces);
    }

    let (final_status, mut reason) = capture_outcome(fatal, written, drops, gap_ms, last_error);
    if !pieces.is_empty() {
        // Recorded in more than one place: one file again, in the last place.
        pieces.push(current_path);
        let dest = place_dir.join(format!("{}.ts", entry.id));
        match join_pieces(&pieces, &dest).await {
            Ok(()) => {
                state.dvr.set_place(&entry.id, &place_dir);
                eprintln!("dvr {}: joined {} pieces into {}", entry.id, pieces.len(), dest.display());
            }
            Err(e) => {
                let note = format!("recorded in {} pieces ({}), which could not be joined: {e}", pieces.len(), pieces.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(", "));
                reason = Some(match reason { Some(r) => format!("{r}; {note}"), None => note });
            }
        }
    }
    state.dvr.finish_recording(&entry.id, final_status, written, reason);
}

/// Joins `pieces`, in order, into `dest`, then removes them. The first piece may be `dest` itself's
/// name in another folder; the join is written beside `dest` and renamed, so a failed join leaves
/// every piece where it was.
async fn join_pieces(pieces: &[PathBuf], dest: &Path) -> Result<(), String> {
    use tokio::io::AsyncWriteExt;
    let joining = dest.with_extension("joining");
    let mut out = tokio::fs::File::create(&joining).await.map_err(|e| format!("{}: {e}", joining.display()))?;
    for piece in pieces {
        let mut input = tokio::fs::File::open(piece).await.map_err(|e| format!("{}: {e}", piece.display()))?;
        if let Err(e) = tokio::io::copy(&mut input, &mut out).await {
            let _ = tokio::fs::remove_file(&joining).await;
            return Err(format!("copying {}: {e}", piece.display()));
        }
    }
    out.flush().await.map_err(|e| e.to_string())?;
    drop(out);
    tokio::fs::rename(&joining, dest).await.map_err(|e| format!("{}: {e}", dest.display()))?;
    for piece in pieces {
        if piece != dest {
            let _ = tokio::fs::remove_file(piece).await;
        }
    }
    Ok(())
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
        None if written == 0 => (RecordingStatus::Failed, Some(match last_error {
            Some(why) => format!("{why}; it was asked again until the programme ended"),
            None => "no data received".into(),
        })),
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
        // The provider's addresses carry the account; a television has no use for them here.
        if let Some(d) = &mut entry.download {
            d.sources.clear();
        }
        // A booking still to come keeps its own: the television that looks after bookings compares them
        // with where the channel is now.
        if entry.status != RecordingStatus::Scheduled {
            entry.sources.clear();
        }
        if matches!(entry.status, RecordingStatus::Recording | RecordingStatus::Finished | RecordingStatus::Partial) {
            let token = state.dvr.generate_stream_token(&secret, &entry.id, expires);
            let encoded_token = urlencoding_simple(&token);
            entry.playback_url = Some(format!("/v1/dvr/stream/{}?token={}&expires={}", entry.id, encoded_token, expires));
        }
    }

    session.sealed_json(StatusCode::OK, &serde_json::to_value(&list).unwrap_or_default())
}

/// Every recording place, for a television's Recordings screen.
pub async fn places_route(
    State(state): State<Arc<AppState>>,
    Extension(session): Extension<crate::auth::Session>,
) -> Response {
    let places = state.dvr.places();
    session.sealed_json(StatusCode::OK, &serde_json::to_value(&places).unwrap_or_default())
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

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AddressRequest {
    pub stream_url: String,
    /// Absent from a television that knows of only the one.
    #[serde(default)]
    pub sources: Option<Vec<Source>>,
}

pub async fn address_route(
    State(state): State<Arc<AppState>>,
    Extension(session): Extension<crate::auth::Session>,
    UrlPath(id): UrlPath<String>,
    body: axum::body::Bytes,
) -> Response {
    // Not the parser's own words: they may quote the address, and it carries the login.
    let Ok(req) = serde_json::from_slice::<AddressRequest>(&body) else {
        return session.sealed_reason(StatusCode::BAD_REQUEST, "provide 'streamUrl'");
    };
    match state.dvr.move_address(&id, &req.stream_url, req.sources) {
        Ok(()) => {
            tracing::info!("recording {id}: told where its channel is now");
            session.sealed_json(StatusCode::OK, &serde_json::json!({ "moved": true }))
        }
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

            let stream = held_open(ReaderStream::new(file.take(length)), state.dvr.reading(&id));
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
    let stream = held_open(ReaderStream::new(file), state.dvr.reading(&id));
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

/// The bytes of `stream`, with `held` let go only when the last of them has been sent.
fn held_open<S: futures_util::Stream>(stream: S, held: Arc<()>) -> impl futures_util::Stream<Item = S::Item> {
    futures_util::StreamExt::map(stream, move |bytes| {
        let _ = &held;
        bytes
    })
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
    use std::sync::atomic::{AtomicU64, Ordering};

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

    fn later_request(title: &str) -> ScheduleRequest {
        ScheduleRequest {
            channel_id: "bbc1".into(), channel_name: "BBC One".into(), title: title.into(), description: None,
            stream_url: "http://iptv/bbc1.ts".into(), start_ms: 2_000_000, end_ms: 3_000_000,
            device_name: "Living Room TV".into(), epg_programme_id: None, programme_start_ms: None, programme_end_ms: None, sources: Vec::new(), padding_before_ms: 0, padding_after_ms: 0,
        }
    }

    #[test]
    fn a_recording_goes_to_an_extra_place_and_is_found_and_deleted_there() {
        let tmp = temp_dir();
        let usb = temp_dir();
        let wall: WallClock = Arc::new(|| 1_000_000);
        let store = DvrStore::open_with_places(&tmp.0, vec![usb.0.clone()], None, wall);
        let places = store.places();
        assert_eq!(places.len(), 2);
        assert!(places.iter().all(|p| p.problem.is_none()), "{places:?}");
        let rec = store.schedule(later_request("News"), 10_000).unwrap();
        // Same disk in the test, so free space ties; either way the file is where the entry says.
        let path = store.file_path(&rec.id);
        let expected_dir = rec.location.clone().map(PathBuf::from).unwrap_or_else(|| tmp.0.join(DIR_NAME).join(FILES_DIR));
        assert_eq!(path, expected_dir.join(format!("{}.ts", rec.id)));
        std::fs::write(&path, b"video").unwrap();
        assert_eq!(store.places().iter().map(|p| p.recordings).sum::<usize>(), 1);
        store.delete(&rec.id).unwrap();
        assert!(!path.exists(), "the file is deleted from the place it was in");
    }

    #[test]
    fn a_place_at_its_size_limit_is_full_and_says_so() {
        let tmp = temp_dir();
        let wall: WallClock = Arc::new(|| 1_000_000);
        let store = DvrStore::open_with_places(&tmp.0, Vec::new(), Some(1), wall);
        let first = store.schedule(later_request("News"), 10_000).unwrap();
        std::fs::write(store.file_path(&first.id), vec![0u8; 2 * 1024 * 1024]).unwrap();
        store.update_bytes(&first.id, 2 * 1024 * 1024);
        let own = store.places().remove(0);
        assert!(own.problem.as_deref().unwrap_or("").starts_with("full"), "{own:?}");
        let mut req = later_request("Film");
        req.start_ms = 4_000_000;
        req.end_ms = 5_000_000;
        let err = store.schedule(req, 10_000).unwrap_err();
        assert_eq!(err.0, StatusCode::INSUFFICIENT_STORAGE);
        assert!(err.1.contains("full"), "{}", err.1);
    }

    #[test]
    fn a_recording_moves_before_it_starts_when_its_place_is_full() {
        let tmp = temp_dir();
        let usb = temp_dir();
        let wall: WallClock = Arc::new(|| 1_000_000);
        // A 1 MB limit; the first recording is set while both places are empty.
        let store = DvrStore::open_with_places(&tmp.0, vec![usb.0.clone()], Some(1), wall);
        let filler = store.schedule(later_request("Filler"), 10_000).unwrap();
        std::fs::write(store.file_path(&filler.id), vec![0u8; 2 * 1024 * 1024]).unwrap();
        store.update_bytes(&filler.id, 2 * 1024 * 1024);
        let full_dir = store.place_dir(&filler.id);
        let mut req = later_request("News");
        req.start_ms = 4_000_000;
        req.end_ms = 5_000_000;
        let rec = store.schedule(req, 10_000).unwrap();
        assert_ne!(store.place_dir(&rec.id), full_dir, "set in the place that still had room");
        // Fill the second place too, then the first frees up: the recording moves back at its start.
        std::fs::write(store.file_path(&rec.id), vec![0u8; 2 * 1024 * 1024]).unwrap();
        store.update_bytes(&rec.id, 2 * 1024 * 1024);
        store.delete(&filler.id).unwrap();
        store.prepare_place(&rec.id, 0).unwrap();
        assert_eq!(store.place_dir(&rec.id), full_dir, "moved to the place with room before starting");
    }

    #[tokio::test]
    async fn pieces_recorded_in_two_places_are_joined_in_order() {
        let a = temp_dir();
        let b = temp_dir();
        let first = a.0.join("rec.ts");
        let second = b.0.join("rec.part1.ts");
        std::fs::write(&first, b"head-").unwrap();
        std::fs::write(&second, b"tail").unwrap();
        let dest = b.0.join("rec.ts");
        join_pieces(&[first.clone(), second.clone()], &dest).await.unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"head-tail");
        assert!(!first.exists() && !second.exists(), "the pieces are removed once joined");
    }

    #[test]
    fn a_missing_place_says_why_and_is_passed_over() {
        let tmp = temp_dir();
        let gone = tmp.0.join("not-mounted");
        let wall: WallClock = Arc::new(|| 1_000_000);
        let store = DvrStore::open_with_places(&tmp.0, vec![gone.clone()], None, wall);
        let missing = store.places().into_iter().find(|p| !p.own).unwrap();
        assert!(missing.problem.as_deref().unwrap_or("").contains("not found"));
        let rec = store.schedule(later_request("News"), 10_000).unwrap();
        assert_eq!(rec.location, None, "an unmounted place is never chosen");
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
            epg_programme_id: None, programme_start_ms: None, programme_end_ms: None, sources: Vec::new(),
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
            epg_programme_id: None, programme_start_ms: None, programme_end_ms: None, sources: Vec::new(),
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
            epg_programme_id: None, programme_start_ms: None, programme_end_ms: None, sources: Vec::new(),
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
            epg_programme_id: None, programme_start_ms: None, programme_end_ms: None, sources: Vec::new(),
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
            epg_programme_id: None, programme_start_ms: None, programme_end_ms: None, sources: Vec::new(),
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
            epg_programme_id: None, programme_start_ms: None, programme_end_ms: None, sources: Vec::new(),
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
            epg_programme_id: None, programme_start_ms: None, programme_end_ms: None, sources: Vec::new(),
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
    fn a_booking_follows_its_provider_to_a_new_address_and_keeps_everything_else() {
        let tmp = temp_dir();
        let store = test_store(&tmp.0);
        let mut req = later_request("News");
        req.padding_before_ms = 60_000;
        let booked = store.schedule(req, 10_000).unwrap();
        store.set_protected(&booked.id, true).unwrap();
        store.move_address(&booked.id, " https://new.example:8274/live/u/p/7.ts ", None).unwrap();

        let kept = test_store(&tmp.0).external_get(&booked.id).expect("kept over a restart");
        assert_eq!(kept.stream_url, "https://new.example:8274/live/u/p/7.ts");
        let mut as_it_was = serde_json::to_value(&booked).unwrap();
        as_it_was["streamUrl"] = json!("https://new.example:8274/live/u/p/7.ts");
        as_it_was["protected"] = json!(true);
        assert_eq!(serde_json::to_value(&kept).unwrap(), as_it_was);

        for wrong in ["", "pvr://x", "new.example/7.ts"] {
            assert_eq!(store.move_address(&booked.id, wrong, None).unwrap_err().0, StatusCode::BAD_REQUEST, "{wrong}");
        }
        assert_eq!(store.move_address("nobody", "http://a.example/1", None).unwrap_err().0, StatusCode::NOT_FOUND);
        store.finish_recording(&booked.id, RecordingStatus::Finished, 1, None);
        assert_eq!(store.move_address(&booked.id, "http://a.example/1", None).unwrap_err().0, StatusCode::CONFLICT);
        assert_eq!(store.external_get(&booked.id).unwrap().stream_url, "https://new.example:8274/live/u/p/7.ts");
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
                epg_programme_id: None, programme_start_ms: None, programme_end_ms: None, sources: Vec::new(),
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
        assert_eq!(reason.as_deref(), Some("stream connection failed: refused; it was asked again until the programme ended"));
    }

    /// The 25 Nov 2026 failure: a live stream was cut 15 s in by a total request timeout.
    /// A recording marked as under way in a store nobody is writing to: what a restart leaves.
    async fn cut_off_recording(end_in_ms: i64) -> (TestDir, Arc<AppState>, RecordingEntry) {
        use crate::state::{test_config, test_state};
        let app = axum::Router::new().route("/live.ts", axum::routing::get(|| async {
            axum::body::Body::from_stream(futures_util::stream::unfold(0u32, |i| async move {
                tokio::time::sleep(Duration::from_millis(50)).await;
                Some((Ok::<_, std::io::Error>(axum::body::Bytes::from_static(b"new")), i + 1))
            }))
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let dir = temp_dir();
        let mut config = test_config();
        config.data_dir = dir.0.clone();
        let state = Arc::new(test_state(config));
        let now = state.wall_ms();
        let mut request = later_request("Midsomer Murders");
        (request.start_ms, request.end_ms) = (now, now + 60_000);
        (request.padding_before_ms, request.padding_after_ms) = (0, 0);
        request.stream_url = format!("http://{addr}/live.ts");
        let entry = state.dvr.schedule(request, 100_000).unwrap();
        state.dvr.update_status(&entry.id, RecordingStatus::Recording, None, None);
        if let Some(e) = state.dvr.lock().get_mut(&entry.id) {
            e.scheduled_start_ms = now - 3_600_000;
            e.scheduled_end_ms = now + end_in_ms;
        }
        std::fs::write(state.dvr.file_path(&entry.id), b"before").unwrap();
        let entry = state.dvr.get(&entry.id).unwrap();
        (dir, state, entry)
    }

    async fn closed(state: &Arc<AppState>, id: &str) -> RecordingEntry {
        for _ in 0..100 {
            let e = state.dvr.get(id).unwrap();
            if e.status != RecordingStatus::Recording { return e; }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("still recording");
    }

    #[tokio::test]
    async fn a_recording_a_restart_cut_off_carries_on_in_the_same_file() {
        // Three seconds, or a busy computer has not connected before the programme is over (26 Dec 2026).
        let (_dir, state, entry) = cut_off_recording(3_000).await;
        pick_up_cut_off(&state);
        let done = closed(&state, &entry.id).await;
        let held = std::fs::read(state.dvr.file_path(&entry.id)).unwrap();
        assert!(held.starts_with(b"beforenew") && held.len() as u64 == done.bytes_written, "{} bytes, said {}", held.len(), done.bytes_written);
        assert_eq!(done.status, RecordingStatus::Finished, "{:?}", done.failure_reason);
        assert!(done.failure_reason.as_deref().is_some_and(|r| r.contains("the Companion restarted while recording")), "{:?}", done.failure_reason);
    }

    #[tokio::test]
    async fn a_recording_whose_programme_ended_while_the_companion_was_away_is_closed_as_partial() {
        let (_dir, state, entry) = cut_off_recording(-60_000).await;
        // It last wrote five minutes before the end.
        let last = std::time::SystemTime::now() - Duration::from_secs(360);
        std::fs::File::options().write(true).open(state.dvr.file_path(&entry.id)).unwrap().set_modified(last).unwrap();
        pick_up_cut_off(&state);
        let done = closed(&state, &entry.id).await;
        assert_eq!(done.status, RecordingStatus::Partial);
        assert_eq!(done.bytes_written, 6, "what it had is kept");
        assert_eq!(done.actual_end_ms, Some(entry.scheduled_end_ms), "not the hour it was tidied up");
        let why = done.failure_reason.unwrap();
        assert!(why.starts_with("1 stream drop, 30") || why.starts_with("1 stream drop, 29"), "{why}");
    }

    #[test]
    fn pieces_are_found_in_the_order_they_were_recorded() {
        let (dir, more) = (temp_dir(), temp_dir());
        let store = DvrStore::open_with_places(&dir.0, vec![more.0.clone()], None, Arc::new(|| 0));
        for (folder, name) in [(&more.0, "x.part2.ts"), (&store.files_dir, "x.part10.ts"), (&store.files_dir, "x.ts"), (&more.0, "x.part1.ts"), (&more.0, "y.part1.ts")] {
            std::fs::write(folder.join(name), b"1").unwrap();
        }
        let names: Vec<String> = store.pieces_on_disk("x").iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect();
        assert_eq!(names, ["x.ts", "x.part1.ts", "x.part2.ts", "x.part10.ts"]);
        assert!(store.pieces_on_disk("z").is_empty());
    }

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
            epg_programme_id: None, programme_start_ms: None, programme_end_ms: None, sources: Vec::new(),
            padding_before_ms: 0,
            padding_after_ms: 0,
        }, 100_000).unwrap();
        capture_stream(state.clone(), entry.clone(), None).await;
        let done = state.dvr.get(&entry.id).unwrap();
        assert_eq!(done.status, RecordingStatus::Finished, "{:?}", done.failure_reason);
        assert!(served.load(Ordering::SeqCst) >= 2, "never reconnected");
        // ~18 s before the drop plus the time after the reconnect: well past the old 15 s cut.
        let ran_ms = done.actual_end_ms.unwrap() - done.actual_start_ms.unwrap();
        assert!(ran_ms >= 23_000 && done.bytes_written > 0, "ran {ran_ms} ms, {} bytes", done.bytes_written);
        assert!(done.failure_reason.as_deref().is_some_and(|r| r.starts_with("1 stream drop")), "{:?}", done.failure_reason);
    }

    /// A booking as a television makes it: the programme's own times, and the minutes either side.
    fn booking(title: &str, from_min: i64, to_min: i64, before: i64, after: i64, own_times: bool) -> ScheduleRequest {
        let mut r = later_request(title);
        (r.start_ms, r.end_ms) = ((from_min - before) * 60_000, (to_min + after) * 60_000);
        r.programme_start_ms = own_times.then_some(from_min * 60_000);
        r.programme_end_ms = own_times.then_some(to_min * 60_000);
        r
    }

    /// 29 Dec 2026: episodes at 21:00, 22:00 and 23:00, a minute early and ten late, and the one booked
    /// last was refused because of its neighbours' extra minutes.
    #[test]
    fn programmes_in_a_row_are_all_booked_in_any_order() {
        let day = [("One", 6000), ("Two", 6060), ("Three", 6120)];
        for own_times in [true, false] {
            for order in [[0, 2, 1], [0, 1, 2], [2, 1, 0], [1, 0, 2]] {
                let tmp = temp_dir();
                let store = test_store(&tmp.0);
                for i in order {
                    let (title, at) = day[i];
                    let made = store.schedule(booking(title, at, at + 60, 1, 10, own_times), 100_000);
                    assert!(made.is_ok(), "{title}, own times {own_times}, order {order:?}: {made:?}");
                }
                assert_eq!(store.list().len(), 3);
            }
        }
    }

    #[test]
    fn a_neighbour_is_not_the_same_programme_and_a_second_booking_of_one_is() {
        let tmp = temp_dir();
        let store = test_store(&tmp.0);
        store.schedule(booking("The Film", 6000, 6060, 1, 10, true), 100_000).unwrap();
        // The same from another television, with other minutes, or from a guide a little out.
        for again in [booking("The Film", 6000, 6060, 5, 30, true), booking("The Film", 6000, 6060, 0, 0, false), booking("New: The Film", 6005, 6065, 1, 10, true)] {
            let (code, why) = store.schedule(again, 100_000).unwrap_err();
            assert_eq!(code, StatusCode::CONFLICT);
            assert!(why.starts_with(ALREADY_BOOKED) && why.contains("The Film"), "{why}");
        }
        // Ten minutes of weather with ten minutes added, and one whose guide starts it four minutes early.
        store.schedule(booking("Weather", 6060, 6070, 1, 10, true), 100_000).unwrap();
        store.schedule(booking("The News", 6066, 6096, 1, 10, true), 100_000).unwrap();
        // Asking first gives the same answer as booking.
        let ask = |from: i64, to: i64| store.check_conflicts(&CheckConflictRequest {
            channel_id: later_request("x").channel_id, start_ms: from * 60_000, end_ms: to * 60_000,
            padding_before_ms: 60_000, padding_after_ms: 600_000, exclude_recording_id: None,
        }).len();
        assert_eq!((ask(6000, 6060), ask(6096, 6126)), (1, 0));
    }

    /// Every way of booking goes by the one rule, or the next way added brings the fault back.
    #[test]
    fn only_one_rule_refuses_a_booking() {
        let source = include_str!("dvr.rs").split("mod tests {").next().unwrap();
        assert_eq!(source.matches("is_same_airing(").count(), 5, "the rule, three ways to book and one to ask");
        assert!(!source.contains("let overlap = "), "a booking is refused by is_same_airing only");
    }

    #[test]
    fn shortening_a_booking_for_a_new_one_leaves_the_store_usable() {
        let tmp = temp_dir();
        let store = test_store(&tmp.0);
        store.schedule(booking("Long", 6000, 6120, 0, 0, true), 100_000).unwrap();
        let new_recording = booking("Within", 6030, 6060, 0, 0, true);
        let conflict_info = store.check_conflicts(&CheckConflictRequest {
            channel_id: new_recording.channel_id.clone(), start_ms: new_recording.start_ms, end_ms: new_recording.end_ms,
            padding_before_ms: 0, padding_after_ms: 0, exclude_recording_id: None,
        }).remove(0);
        let (tx, rx) = std::sync::mpsc::channel();
        let there = store.clone();
        std::thread::spawn(move || {
            let req = ResolveConflictRequest { conflict_info, strategy: ConflictStrategy::TrimExisting, new_recording };
            let _ = tx.send(there.resolve_conflict(&req, 100_000).map(|e| e.title));
        });
        let made = rx.recv_timeout(Duration::from_secs(10)).expect("waiting for itself");
        assert_eq!(made.unwrap(), "Within");
        assert_eq!(store.list().len(), 2);
    }

    /// Two in a row on a provider that allows one connection: both are whole, and it is asked once.
    #[tokio::test]
    async fn extra_minutes_that_overlap_are_recorded_twice_from_one_connection() {
        use crate::state::{test_config, test_state};
        let asked = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let counter = asked.clone();
        let app = axum::Router::new().route("/live.ts", axum::routing::get(move || {
            let first = counter.fetch_add(1, Ordering::SeqCst) == 0;
            async move {
                if !first { return Err(StatusCode::FORBIDDEN); }
                Ok(axum::body::Body::from_stream(futures_util::stream::unfold((), |_| async {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    Some((Ok::<_, std::io::Error>(axum::body::Bytes::from(vec![0x47u8; 188])), ()))
                })))
            }
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/live.ts", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let dir = temp_dir();
        let mut config = test_config();
        config.data_dir = dir.0.clone();
        let state = Arc::new(test_state(config));
        let now = state.wall_ms();
        let book = |title: &str, from: i64, to: i64, own: (i64, i64)| {
            let mut r = later_request(title);
            (r.start_ms, r.end_ms, r.stream_url) = (now + from, now + to, url.clone());
            (r.programme_start_ms, r.programme_end_ms) = (Some(now + own.0), Some(now + own.1));
            state.dvr.schedule(r, 100_000).unwrap()
        };
        let one = book("One", 0, 6_000, (0, 5_000));
        let two = book("Two", 1_000, 8_000, (5_000, 8_000));
        let first = tokio::spawn(capture_stream(state.clone(), one.clone(), None));
        // The second begins once the first is receiving, however long a busy computer takes over that.
        while !state.dvr.feeds.has_open(&url) { tokio::time::sleep(Duration::from_millis(10)).await; }
        capture_stream(state.clone(), two.clone(), None).await;
        first.await.unwrap();
        for id in [&one.id, &two.id] {
            let done = state.dvr.get(id).unwrap();
            assert_eq!((done.status, done.failure_reason.as_deref()), (RecordingStatus::Finished, None), "{}", done.title);
            assert!(done.bytes_written > 0);
        }
        assert_eq!(asked.load(Ordering::SeqCst), 1);
    }
}

#[cfg(test)]
#[path = "recorder_tests.rs"]
pub(crate) mod recorder;

/// A provider's refusal in words a viewer can read: "the provider refused the stream (HTTP 454)",
/// never reqwest's "<unknown status code>" for a code outside the standard list.
pub(crate) fn stream_refusal(status: reqwest::StatusCode) -> String {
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
