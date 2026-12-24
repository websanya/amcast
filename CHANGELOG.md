# Changelog

All notable changes to `tonearm` are documented in this file.

## [0.3.0] - 2026-12-24

### Added
- Added `GET /live.flac` and `HEAD /live.flac` (`audio/flac`) streaming captured 48 kHz 16-bit stereo PulseAudio sink PCM as FLAC to avoid a second lossy encode (AAC to MP3). Web MusicKit JS v3 still decodes AAC 256 kbps, so this is not Apple Music Lossless (ALAC) or Dolby Atmos. Shares `TONEARM_STREAM_TOKEN` auth with `/live.mp3`, adds `flac_stream_url` and `flac_cut_seq` to `/v1/play`, `/v1/state`, MCP `tonearm_play`, MCP `tonearm_now_playing`, and resource `tonearm://now-playing`, and adds `tonearm_stream_clients{format="mp3"|"flac"}` in `/metrics` alongside `tonearm_active_clients`.
- Added non-disruptive queue edits via `PATCH /v1/queue` (`op` values `move` with `from` and `to`, `remove` with `index`, or `clear`, plus optional `expectedId` / `expected_id` returning `409 Conflict` on mismatch), `DELETE /v1/queue/{index}`, and `DELETE /v1/queue`. MCP `tonearm_library` adds `queue_remove`, `queue_move`, `queue_clear`, `position` (`next` or `later`) on `queue_add`, and `expected_id` on `queue_remove` and `queue_move`.
- Added storefront-aware compositional facet search with built-in `ru`, `en`, and `pt` (`pt-BR`) lexicons (`lexicon/ru.json`, `lexicon/en.json`, `lexicon/pt.json`), diacritic folding, custom JSON overrides via `--lexicon-dir` / `TONEARM_LEXICON_DIR`, `station:genre:<slug>` semantic refs with genre radio voice routing, and pt-BR play commands in `POST /v1/voice` (for example «apple music toca ...», «toca ... no apple music»).
- Added all 9 static browse categories (`mixes`, `stations`, `radio`, `replay`, `charts`, `history`, `moods`, `playlists`, `genres`) plus parametric `curator:apple-curators:<id>`, `curator:curators:<id>`, `radio-show:<stationId>`, and `episodes:<stationId>` across `GET /v1/browse/{category}` and MCP `tonearm_browse`, plus `browseRef` on curator search hits.
- Added storefront session sync persisted in `<profile_dir>/tonearm-session.json` and `/readyz` returning `503` on `preview_only`, `not_authorized`, `storefront_unknown`, or `storefront_mismatch` with automatic self-heal on full playback.

### Fixed
- Fixed MusicKit JS v3 live queue inspection (`items`, `length`, `position`).

## [0.2.1] - 2026-12-22

### Security
- Bounded `POST /mcp` request bodies to 64 KiB (`413 Payload Too Large`) and switched to a typed Axum `Json` extractor (`415 Unsupported Media Type` on missing `application/json`) before JSON-RPC deserialization.
- Added direct GitHub Security Advisory reporting URL to `SECURITY.md`.

## [0.2.0] - 2026-12-20

### Added
- Built-in Streamable HTTP MCP server (`POST /mcp`, JSON-RPC 2.0, MCP `2025-06-18`) exposing 7 tools (`tonearm_play`, `tonearm_control`, `tonearm_rate`, `tonearm_library`, `tonearm_browse`, `tonearm_search`, `tonearm_now_playing`) and resource `tonearm://now-playing`.
- Fast voice command webhook (`POST /v1/voice`) with RU/EN parser and `dry_run` preflight (~1 ms) for thin smart-speaker clients (`quasar-bridge`, HA Assist, Wyoming) without LLM round-trips.
- Dedicated read-only `TONEARM_STREAM_TOKEN` scoped strictly to `/live.mp3` so the admin `TONEARM_API_TOKEN` is never embedded in stream URLs.
- Browser `Origin` and loopback `X-Forwarded-For` / `Forwarded` protection against DNS rebinding and accidental proxy exposure.
- Integration guides in `docs/integrations/` (`home-assistant.md`, `snapcast-mpd.md`, `mcp.md`, `quasar-bridge.md`), `SUPPORT.md`, and issue templates.

### Changed
- Renamed project from `amcast` to `tonearm` across binary, crate, environment variables (`TONEARM_*`), systemd unit, and GitHub Pages landing.
- Replaced abridged license file with the full canonical Apache-2.0 text for clean SPDX detection.

## [0.1.0] - 2026-12-19

### Added
- Standalone Rust (`edition = 2024`, `unsafe_code = "forbid"`) headless Apple Music HTTP/Icecast and REST/SSE bridge.
- Modular ES2022 MusicKit JS v3 runtime (`js/musickit_runtime.js`, embedded via `include_str!`).
- Canonical language-agnostic `semantic ref` API (`mix:*`, `station:*`, `radio:*`, `replay:*`, `chart:*`, `history:*`, `mood:*`, `catalog:*`, `library:*`).
- Zero-copy `Bytes` MP3 ring buffer with `cut_seq` track-start markers, MPEG frame alignment, `Accept-Ranges: none`, and RAII active-client watchdog.
- Chrome `--headless=new` supervisor (no Xvfb) with safe `killpg` process-group cleanup and scheduled nightly soft restart.
- Fail-closed bearer-token authentication with constant-time comparison, DNS-rebinding Host guard on loopback, `/healthz`, `/readyz`, and Prometheus `/metrics`.
- User-side `Dockerfile`, hardened `compose.yaml`, and systemd unit.
