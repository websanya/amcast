# Changelog

All notable changes to `amcast` are documented in this file.

## [0.1.0] - 2026-12-19

### Added
- Standalone Rust (`edition = 2024`, `unsafe_code = "forbid"`) headless Apple Music HTTP/Icecast & REST/SSE bridge.
- Modular ES2022 MusicKit JS v3 runtime (`js/musickit_runtime.js`, embedded via `include_str!`).
- Canonical language-agnostic `semantic ref` API (`mix:*`, `station:*`, `radio:*`, `replay:*`, `chart:*`, `history:*`, `mood:*`, `catalog:*`, `library:*`).
- Zero-copy `Bytes` MP3 ring-buffer with `cut_seq` track-start markers, MPEG frame alignment, `Accept-Ranges: none`, and RAII active-client watchdog.
- Chrome `--headless=new` supervisor (no Xvfb) with safe `killpg` process-group cleanup and scheduled nightly soft restart.
- Fail-closed bearer-token authentication with constant-time comparison, DNS-rebinding Host guard on loopback, `/healthz`, `/readyz`, and Prometheus `/metrics`.
- User-side `Dockerfile`, hardened `compose.yaml`, and `deploy/amcast.service` systemd unit.
