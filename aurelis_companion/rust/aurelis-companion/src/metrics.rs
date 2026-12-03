use prometheus_client::encoding::text::encode;
use prometheus_client::metrics::{counter::Counter, gauge::Gauge, histogram::Histogram};
use prometheus_client::registry::Registry;
use std::sync::{Arc, LazyLock};
use std::sync::atomic::AtomicU64;

pub static REGISTRY: LazyLock<Arc<Registry>> = LazyLock::new(|| {
    let mut registry = Registry::default();

    registry.register(
        "http_requests_total",
        "Total number of HTTP requests",
        Counter::<u64, AtomicU64>::default(),
    );
    registry.register(
        "http_request_duration_seconds",
        "HTTP request latency in seconds",
        Histogram::new(vec![0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0]),
    );
    registry.register(
        "active_relays",
        "Number of active stream relays",
        Gauge::<u64, AtomicU64>::default(),
    );
    registry.register(
        "ai_jobs_pending",
        "Number of pending AI jobs",
        Gauge::<u64, AtomicU64>::default(),
    );
    registry.register(
        "ai_jobs_completed_total",
        "Total number of completed AI jobs",
        Counter::<u64, AtomicU64>::default(),
    );
    registry.register(
        "guide_downloads_total",
        "Total number of guide downloads",
        Counter::<u64, AtomicU64>::default(),
    );
    registry.register(
        "disk_usage_bytes",
        "Disk usage in bytes",
        Gauge::<u64, AtomicU64>::default(),
    );
    registry.register(
        "pairing_attempts_total",
        "Total number of pairing attempts",
        Counter::<u64, AtomicU64>::default(),
    );
    registry.register(
        "betfair_relay_calls_total",
        "Total number of Betfair relay calls",
        Counter::<u64, AtomicU64>::default(),
    );
    registry.register(
        "rate_limit_exceeded_total",
        "Total number of rate limit exceeded errors",
        Counter::<u64, AtomicU64>::default(),
    );
    registry.register(
        "circuit_breaker_open_total",
        "Total number of times circuit breaker opened",
        Counter::<u64, AtomicU64>::default(),
    );

    Arc::new(registry)
});

pub fn record_http_request(
    _path: &str,
    _method: &str,
    _status: u16,
    _duration_secs: f64,
) {
}

pub fn inc_active_relays(_delta: i64) {}

pub fn inc_ai_jobs_pending(_delta: i64) {}

pub fn inc_ai_jobs_completed() {}

pub fn inc_guide_downloads() {}

pub fn set_disk_usage(_bytes: u64) {}

pub fn inc_pairing_attempts() {}

pub fn inc_betfair_relay_calls() {}

pub fn inc_rate_limit_exceeded() {}

pub fn inc_circuit_breaker_open() {}

pub fn render_metrics() -> String {
    let mut buf = String::new();
    encode(&mut buf, &REGISTRY).unwrap();
    buf
}