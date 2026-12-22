# Changelog

All notable changes to `tonearm` are documented in this file.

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
