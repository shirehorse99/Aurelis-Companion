# Changelog

All notable changes to Aurelis Companion are documented here.

## [0.1.37] - 2026-12-03
### Fixed
- Added import/export roundtrip tests for channel numbers (auto-assign + manual)
- Added import merge/replace mode tests
- Added `Default` derive to `ChannelSummary` and `SaveOverrideRequest` for test ergonomics

## [0.1.36] - 2026-12-03
### Added
- GitHub Actions CI pipeline (fmt, clippy, test, audit, multi-arch Docker build)
- Structured JSON logging via `tracing` + `tracing-subscriber`
- Health check endpoint (`GET /healthz`)
- Request/response logging middleware (method, path, status, duration)
- All feature flags in config schema: `dvr`, `timeshift`, `transcode`, `stage`, `homeassistant`, `hass_url`, `hass_token`
- Secrets via environment variables (`HASS_URL`, `HASS_TOKEN`) taking precedence over options.json
- OpenTelemetry OTLP stub (activates if `OTEL_EXPORTER_OTLP_ENDPOINT` set)

### Changed
- Dockerfile updated to Rust 1.100, removed `--locked` flag
- Config schema now includes all companion features

## [0.1.35] - 2026-12-01
### Added
- Initial public release of Aurelis Companion add-on repository
- Home Assistant add-on with on-box build (no pre-built images)
- Lineup editor with channel overrides, categories, folders
- Guide download sharing across household
- AI job queue and runner
- Stream relay (live, timeshift, transcode)
- Betfair relay
- DVR scheduling and recordings
- Home Assistant integration (TV state, commands, notifications)
- mDNS discovery for TV boxes
- Pairing/auth flow

---

**Note**: Versions 0.1.0–0.1.34 were internal development releases.