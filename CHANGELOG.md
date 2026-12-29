# Changelog

All notable changes to Aurelis Companion are documented here.

## [Unreleased]

- **Cloudflare's board no longer offers GLM 5.3 Flash.** Its model page says the model needs the
  Workers Paid plan or prepaid AI Gateway credits, so it is not a free fallback and must not be
  recommended as one. The free board is now Gemma 4 26B-A4B, GLM 4.7 Flash and Qwen 3.8 27B, in
  that order; the board test asserts GLM 5.3 Flash is absent.
- **NVIDIA's board drops Qwen4 35B and adds Step 5 Preview.** Qwen4 35B left NIM's free list on
  27 Dec, so it is no longer a free fallback. Step 5 Preview — 600B total / 27B active, 1M context,
  vision, reasoning and tool calling — is free on the developer tier and scores 28.5, so it goes
  third, between MiniMax M3.1 Flash (29.1) and Inkling 2 Small (27.9). The order is now Kimi K3.1
  Pro (43.2), MiniMax (29.1), Step 5 (28.5), Inkling (27.9) and GLM 5.3 Flash (25.9).
- **Cloudflare's board puts GLM 5.3 Flash ahead of Qwen 3.8.** On the same 10,000-neuron free day
  GLM 5.3 Flash costs 13,636/45,455 neurons per M against Qwen 3.8's 40,909/290,909, and scores
  25.9 against 20.1. Gemma 4 26B-A4B (9,091/27,273, 25.7) stays first and GLM 4.7 Flash
  (5,500/36,400) second; Qwen is now last.
- **Groq's default model is now `openai/gpt-oss-120b`, the production model, not `qwen/qwen3.8-27b`.** Both are free at 100 requests a day, but Groq labels Qwen a Preview model and may withdraw it. The board recommends gpt-oss first and keeps Qwen as the preview upgrade.
- **Cloudflare's free default moves to Gemma 4 26B-A4B.** The board and the televisions ask for `@cf/google/gemma-4-26b-a4b-it` first, GLM 4.7 Flash second, GLM 5.3 Flash third and Qwen 3.8 27B last. Gemma is 9,091/27,273 neurons per M tokens at AA 25.7 and 256K, against Qwen's 40,909/290,909 at 20.1 on the same 10,000-neuron free day; GLM 4.7 Flash (5,500/36,400) is the second choice and GLM 5.3 Flash (13,636/45,455, AA 25.9) the third.

## [0.2.26] - 2026-12-05

- Keep Norway distinct from No country when channel names contain No Event or No Guarantee.
- Display and assign dial numbers only after a channel has a country.

## [0.2.25] - 2026-12-05

- Add a TV parental PIN option for custom categories and Adult. A compatible Aurelis TV build enforces these settings using its existing parental PIN.

## [0.2.24] - 2026-12-05

- Keep Spreadsheet view in sync with Sports Extra country, folder membership, and saved folder and channel order.
- Link straight from a Sports Extra folder to its spreadsheet and refresh returning spreadsheet tabs with no pending edits.

## [0.2.23] - 2026-12-05

- Move categories up and down in the Channels sidebar and save the order per country.

## [0.2.22] - 2026-12-05

- Reorder Sports Extra folders independently within each country.

## [0.2.21] - 2026-12-05

- Apply a Sports Extra folder country to every channel in the folder.
- Show all unassigned Sports Extra channels in each folder picker.
- Fix drop placement in channel ordering and support dragging by the handle on touch screens.

## [0.2.20] - 2026-12-05

- Show only the selected Sports Extra folder and accept channel drops on the folder list.
- Classify adult channel banks as Adult and exclude them from Sports Extra.

## [0.2.19] - 2026-12-05

- Use country dropdowns in Sports Extra, Channels, and Spreadsheet view.
- Make Sports Extra edit fields readable in light and dark mode.
- Let a Sports Extra folder supply a country for its unclassified channels.

## [0.2.17] - 2026-12-05

- Show the total channel count beside Sports Extra in the Channels view.
- Tighten browser request checks and restrict the lineup WebSocket to operators.
- Bound request buffering and stream probes, and keep staging files inside their storage directory.
- Keep dynamic request paths and Home Assistant URLs out of request logs.

## [0.2.16] - 2026-12-05

- Remove the duplicate Sports Extra link from Channels navigation.

## [0.2.15] - 2026-12-05

- Assign Sports Extra folders to countries and browse their names from Channels.
- Edit channel details or drag channels between folders on the Sports Extra page.
- Search for unassigned channels and add a selection to a folder together.

## [0.2.14] - 2026-12-05

### Fixed

- Sports Extra opens the New Folder dialog and saves folders through Home Assistant.
- Empty Sports Extra folders stay visible after reloading.

## [0.1.38] - 2026-12-03
### Added
- Structured JSON logging via `tracing` + `tracing-subscriber` (configurable via `RUST_LOG`)
- Health check endpoint (`GET /healthz`) for container orchestration
- Prometheus metrics endpoint (`/metrics`) with counters, gauges, histograms
- Rate limiting middleware using governor crate (pairing: 10/min, public: 60/min, probe: 120/min)
- Circuit breaker pattern for AI providers (configurable thresholds, half-open state)
- WebSocket support for lineup editor real-time updates (`/ws/lineup`)
- OpenTelemetry OTLP tracing support (activates with `OTEL_EXPORTER_OTLP_ENDPOINT`)
- Request/response logging middleware (method, path, status, duration)

### Changed
- Dockerfile updated to Rust 1.100, removed `--locked` flag
- All feature flags now in config schema: `dvr`, `timeshift`, `transcode`, `stage`, `homeassistant`, `hass_url`, `hass_token`
- Secrets via environment variables (`HASS_URL`, `HASS_TOKEN`) taking precedence over options.json

### Fixed
- Metrics registry initialization (register before wrapping in Arc)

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