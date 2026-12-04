//! Diagnostics and self-checks for Aurelis Companion
//! Provides health checks, startup validation, and runtime diagnostics.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use axum::{
    extract::{Extension, Json, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::RwLock;
use tracing::{error, info, warn};

use crate::state::AppState;

/// Health status of a component
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum ComponentHealth {
    Healthy,
    Degraded,
    Unhealthy,
    Unknown,
}

/// Diagnostic check result
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagnosticCheck {
    pub name: String,
    pub status: ComponentHealth,
    pub message: String,
    pub details: Option<serde_json::Value>,
    pub duration_ms: u64,
    pub timestamp_ms: i64,
}

/// Overall system health
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemHealth {
    pub status: ComponentHealth,
    pub version: String,
    pub uptime_ms: u64,
    pub checks: Vec<DiagnosticCheck>,
    pub timestamp_ms: i64,
}

/// Diagnostic context for tracking issues
#[derive(Debug, Clone)]
pub struct DiagnosticContext {
    pub start_time: Instant,
    pub checks_history: Arc<RwLock<Vec<DiagnosticCheck>>>,
}

impl DiagnosticContext {
    pub fn new() -> Self {
        Self {
            start_time: Instant::now(),
            checks_history: Arc::new(RwLock::new(Vec::new())),
        }
    }

    pub async fn record_check(&self, check: DiagnosticCheck) {
        let mut history = self.checks_history.write().await;
        history.push(check.clone());
        // Keep last 100 checks
        let len = history.len();
        if len > 100 {
            history.drain(0..len - 100);
        }
    }

    pub async fn get_recent_checks(&self, limit: usize) -> Vec<DiagnosticCheck> {
        let history = self.checks_history.read().await;
        let len = history.len();
        if len == 0 {
            return Vec::new();
        }
        let start = len.saturating_sub(limit);
        history[start..].iter().rev().cloned().collect()
    }

    pub fn uptime_ms(&self) -> u64 {
        self.start_time.elapsed().as_millis() as u64
    }
}

/// Run a diagnostic check with timing
macro_rules! diagnostic_check {
    ($name:expr, $check:expr) => {{
        let start = Instant::now();
        let (status, message, details) = $check;
        let duration = start.elapsed().as_millis() as u64;
        let timestamp = chrono::Utc::now().timestamp_millis();
        DiagnosticCheck {
            name: $name.to_string(),
            status,
            message,
            details,
            duration_ms: duration,
            timestamp_ms: timestamp,
        }
    }};
}

/// Run all diagnostic checks
pub async fn run_diagnostics(state: &Arc<AppState>, context: &DiagnosticContext) -> SystemHealth {
    let mut checks = Vec::new();

    // 1. Core availability
    checks.push(diagnostic_check!("core.availability", {
        let card = state.card();
        let healthy = !state.is_paused() && card.state == "available";
        (
            if healthy { ComponentHealth::Healthy } else { ComponentHealth::Unhealthy },
            (if healthy { "Core services available".to_string() } else { format!("Core degraded: state={}, paused={}", card.state, state.is_paused()) }),
            Some(json!({ "card_state": card.state, "paused": state.is_paused() })),
        )
    }));

    // 2. Disk space
    checks.push(diagnostic_check!("storage.disk_space", {
        let facts = state.facts();
        let free_gb = facts.disk_free_mb / 1024;
        let status = if free_gb < 1 { ComponentHealth::Unhealthy } else if free_gb < 5 { ComponentHealth::Degraded } else { ComponentHealth::Healthy };
        (
            status,
            format!("Free disk: {} GB", free_gb),
            Some(json!({ "free_mb": facts.disk_free_mb })),
        )
    }));

    // 3. Household bundle
    checks.push(diagnostic_check!("bundle.household", {
        match state.bundle.get().await {
            Ok(Some((bytes, meta))) => (
                ComponentHealth::Healthy,
                format!("Bundle held: {} bytes, owner: {}", bytes.len(), (if meta.companion_owned { "companion" } else { "box" })),
                Some(json!({ "bytes": bytes.len(), "owner": (if meta.companion_owned { "companion" } else { "box" }), "captured_at_ms": meta.captured_at_ms })),
            ),
            Ok(None) => (
                ComponentHealth::Degraded,
                "No household bundle held yet".to_string(),
                Some(json!({ "held": false })),
            ),
            Err(e) => (
                ComponentHealth::Unhealthy,
                format!("Bundle read error: {}", e),
                Some(json!({ "error": e.to_string() })),
            ),
        }
    }));

    // 4. DVR scheduler
    checks.push(diagnostic_check!("dvr.scheduler", {
        let recordings = state.dvr.list();
        let scheduled = recordings.iter().filter(|r| matches!(r.status, crate::dvr::RecordingStatus::Scheduled)).count();
        let recording = recordings.iter().filter(|r| matches!(r.status, crate::dvr::RecordingStatus::Recording)).count();
        (
            ComponentHealth::Healthy,
            format!("{} scheduled, {} recording", scheduled, recording),
            Some(json!({ "total": recordings.len(), "scheduled": scheduled, "recording": recording })),
        )
    }));

    // 5. Guide store
    checks.push(diagnostic_check!("guide.store", {
        // Use parse_rows to get all sources with their status
        let guide_store = &state.guides;
        let blob_store = &state.stores.guide;
        let rows = guide_store.parse_rows(blob_store);
        let ok_count = rows.iter().filter(|(_, _, s)| s == "ok").count();
        let total = rows.len();
        let status = if ok_count == total && !rows.is_empty() { ComponentHealth::Healthy } else if ok_count > 0 { ComponentHealth::Degraded } else { ComponentHealth::Unhealthy };
        let sources_map: HashMap<_, _> = rows.into_iter().map(|(id, name, status)| (id, json!({ "name": name, "status": status }))).collect();
        (
            status,
            format!("{}/{} sources OK", ok_count, total),
            Some(json!({ "sources": sources_map })),
        )
    }));

    // 6. Pairing/device registry - count paired devices from inner state
    checks.push(diagnostic_check!("pairing.devices", {
        let (paired, fingerprint) = state.pairing_status();
        let paired_count = if paired { 1 } else { 0 };
        (
            if paired_count > 0 { ComponentHealth::Healthy } else { ComponentHealth::Degraded },
            format!("{} paired households", paired_count),
            Some(json!({ "paired": paired_count, "fingerprint": fingerprint })),
        )
    }));

    // 7. Keysafe
    checks.push(diagnostic_check!("keysafe.status", {
        let keysafe = &state.keysafe;
        let entries = keysafe.list();
        let locked = keysafe.is_locked();
        (
            if locked { ComponentHealth::Degraded } else { ComponentHealth::Healthy },
            format!("Keysafe: {} entries, {}", entries.len(), if locked { "locked" } else { "unlocked" }),
            Some(json!({ "entries": entries.len(), "locked": locked })),
        )
    }));

    // 8. Home Assistant integration
    checks.push(diagnostic_check!("ha.integration", {
        let ha = &state.ha;
        let enabled = ha.is_enabled();
        let has_creds = ha.has_ha_credentials();
        let status = if !enabled { ComponentHealth::Unknown } else if has_creds { ComponentHealth::Healthy } else { ComponentHealth::Degraded };
        (
            status,
            format!("HA: enabled={}, credentials={}", enabled, has_creds),
            Some(json!({ "enabled": enabled, "has_credentials": has_creds })),
        )
    }));

    // 9. Memory/heap (if available)
    checks.push(diagnostic_check!("runtime.memory", {
        // Approximate from facts
        let facts = state.facts();
        let free_mb = facts.free_ram_mb;
        let status = if free_mb < 100 { ComponentHealth::Unhealthy } else if free_mb < 500 { ComponentHealth::Degraded } else { ComponentHealth::Healthy };
        (
            status,
            format!("Free RAM: {} MB", free_mb),
            Some(json!({ "free_mb": free_mb, "total_mb": facts.ram_mb })),
        )
    }));

    // Determine overall status
    let overall = if checks.iter().any(|c| c.status == ComponentHealth::Unhealthy) {
        ComponentHealth::Unhealthy
    } else if checks.iter().any(|c| c.status == ComponentHealth::Degraded) {
        ComponentHealth::Degraded
    } else {
        ComponentHealth::Healthy
    };

    // Record checks
    for check in &checks {
        context.record_check(check.clone()).await;
    }

    SystemHealth {
        status: overall,
        version: env!("CARGO_PKG_VERSION").to_string(),
        uptime_ms: context.uptime_ms(),
        checks,
        timestamp_ms: chrono::Utc::now().timestamp_millis(),
    }
}

/// Startup validation - runs critical checks at boot
pub async fn startup_validation(state: &Arc<AppState>) -> Result<(), Vec<String>> {
    let mut errors = Vec::new();
    let mut warnings = Vec::new();

    // Check household secret exists
    if state.auth.household_secret().is_none() {
        errors.push("Household secret not configured (unpaired)".to_string());
    }

    // Check data directory writable
    let data_dir = state.config.data_dir.clone();
    let test_file = data_dir.join(".write_test");
    if tokio::fs::write(&test_file, b"test").await.is_err() {
        errors.push("Data directory not writable".to_string());
    } else {
        let _ = tokio::fs::remove_file(&test_file).await;
    }

    // Check minimum disk space (1GB)
    let facts = state.facts();
    if facts.disk_free_mb < 1024 {
        errors.push(format!("Insufficient disk space: {} MB free (need 1024+)", facts.disk_free_mb));
    } else if facts.disk_free_mb < 5120 {
        warnings.push(format!("Low disk space: {} MB free (recommend 5120+)", facts.disk_free_mb));
    }

    // Check RAM
    if facts.free_ram_mb < 200 {
        warnings.push(format!("Low free RAM: {} MB", facts.free_ram_mb));
    }

    // Load household bundle
    if let Err(e) = state.bundle.get().await {
        if !e.to_string().contains("no household settings are held") {
            warnings.push(format!("Bundle read warning: {}", e));
        }
    }

    if !errors.is_empty() {
        for e in &errors {
            error!("Startup validation FAILED: {}", e);
        }
        Err(errors)
    } else {
        for w in &warnings {
            warn!("Startup validation WARNING: {}", w);
        }
        info!("Startup validation passed (warnings: {})", warnings.len());
        Ok(())
    }
}

/// HTTP handler for detailed health check
pub async fn health_detailed(State(state): State<Arc<AppState>>, Extension(context): Extension<Arc<DiagnosticContext>>) -> Response {
    let health = run_diagnostics(&state, &context).await;
    let status = match health.status {
        ComponentHealth::Healthy => StatusCode::OK,
        ComponentHealth::Degraded => StatusCode::OK, // Still serving
        ComponentHealth::Unhealthy => StatusCode::SERVICE_UNAVAILABLE,
        ComponentHealth::Unknown => StatusCode::SERVICE_UNAVAILABLE,
    };
    (status, Json(health)).into_response()
}

/// HTTP handler for diagnostic history
pub async fn diagnostics_history(Extension(context): Extension<Arc<DiagnosticContext>>) -> Response {
    let checks = context.get_recent_checks(50).await;
    Json(serde_json::json!({ "checks": checks })).into_response()
}

/// HTTP handler for component-specific check
pub async fn diagnostics_component(
    State(state): State<Arc<AppState>>,
    Extension(context): Extension<Arc<DiagnosticContext>>,
    axum::extract::Path(component): axum::extract::Path<String>,
) -> Response {
    let health = run_diagnostics(&state, &context).await;
    let check = health.checks.into_iter().find(|c| c.name == component);
    match check {
        Some(c) => Json(c).into_response(),
        None => (StatusCode::NOT_FOUND, Json(json!({ "error": "component not found" }))).into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::time::Duration;

    #[tokio::test]
    async fn test_diagnostic_context() {
        let ctx = DiagnosticContext::new();
        tokio::time::sleep(Duration::from_millis(10)).await;
        assert!(ctx.uptime_ms() >= 10);
    }
}