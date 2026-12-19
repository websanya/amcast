# tonearm

[Project page](https://websanya.github.io/tonearm/) | [Русская версия](README.ru.md) ([страница проекта](https://websanya.github.io/tonearm/ru/))

Headless Apple Music HTTP/Icecast audio and REST/SSE bridge powered by official Google Chrome (`--headless=new`), Widevine CDM, and MusicKit JS v3. Written in Rust (`edition = 2024`, `unsafe_code = "forbid"`).

Stream your personal Apple Music subscription to Snapcast, Home Assistant, Sonos, MPD, Chromecast, or rooted smart speakers (such as `quasar-bridge`) from a Linux x86_64 server, with zero Android `.wvd` key extraction and zero `Xvfb`.

> **Disclaimer & Terms of Service**
> `tonearm` is an unofficial, open-source project for personal, non-commercial interoperability with your own active Apple Music subscription. It is not affiliated with, endorsed by, or sponsored by Apple Inc. Apple Music is a trademark of Apple Inc.
>
> `tonearm` does **not** bypass DRM, extract Widevine keys, bundle tokens, or record/download audio to disk. Playback runs exclusively inside unmodified Google Chrome with its built-in Widevine CDM, and audio is captured from an OS PulseAudio/PipeWire null-sink in real time. Note that headless or automated playback is not officially supported by Apple Media Services Terms and Conditions: Apple may change web APIs, invalidate sessions, or restrict accounts at any time. Use at your own risk.

## Why tonearm?

| Feature | tonearm | Music Assistant | Cider 2 | OwnTone |
| --- | --- | --- | --- | --- |
| Open source | Yes (Apache-2.0) | Yes (Apache-2.0) | No (paid GUI) | Yes (GPL-2.0) |
| Headless Linux server | Yes (`--headless=new`) | Yes | No (desktop GUI) | Yes |
| No `.wvd` / `pywidevine` extraction | Yes (stock Chrome) | Uses `pywidevine` + CDM blobs | N/A | N/A |
| Standalone `/live.mp3` HTTP/Icecast stream | Yes (multi-client ring buffer) | Internal only | No | Local / Spotify |
| Language-agnostic `semantic ref` REST + SSE API | Yes | Home Assistant focused | Local GUI RPC | DAAP / MPD |
| Idle footprint (warm Chrome, measured on x86_64) | ~1% CPU, ~290 MB PSS | Python server | Desktop Electron | ~20 MB |

## Features

- **Zero-copy MP3 ring buffer (`/live.mp3`)** with `cut_seq` clean track-start markers, MPEG frame sync alignment, `Accept-Ranges: none`, and RAII active-client tracking.
- **Full Apple Music API v1 coverage via canonical `semantic ref`:**
  - Weekly personal mixes: `mix:essentials`, `mix:new-music`, `mix:heavy-rotation`, `mix:get-up`, `mix:chill`, `mix:friends`
  - Personal and algorithmic stations: `station:personal`, `station:discovery`, `station:artist:<name|id>`, `station:song:<name|id>`
  - Live Apple Music Radio: `radio:apple-music-1`, `radio:hits`, `radio:country`, `radio:club`, `radio:chill`, `radio:musica-uno`
  - Apple Music Replay: `replay:latest`, `replay:2024`, `replay:all-time`
  - Charts, history, and moods: `chart:top100:global`, `chart:top100:country`, `chart:city:<name>`, `chart:genre:<name|id>`, `history:recent-tracks`, `history:heavy-rotation`, `history:recently-added`, `mood:workout|focus|sleep|party|road-trip|relax|kids`
  - Direct catalog and library refs: `catalog:<type>:<id>`, `library:<type>:<id>`, plus free-text search with `kind`, `shuffle`, and `version` hints (`acoustic`, `live`, `remix`, `instrumental`)
- **Player, queue, and library endpoints:**
  - `POST /v1/play`, `POST /v1/control` (`pause`, `stop`, `resume`, `next`, `prev`, `seek0`, `seek`, `shuffle`, `repeat`, `autoplay`, `sleep_timer`, `state`)
  - `GET /v1/queue`, `POST /v1/queue` (`playNext` / `playLater`)
  - `POST /v1/rate` (`1`, `-1`, `0`), `POST /v1/library/add`, `POST /v1/playlists/add`
  - `GET /v1/browse/{mixes|stations|radio|replay|charts|genres}`, `GET /v1/search`
  - `GET /v1/state`, `GET /v1/events` (SSE), `GET /healthz`, `GET /readyz`, `GET /metrics` (Prometheus)
- **Self-healing lifecycle:** automatic active-client watchdog (auto-pauses Chrome when 0 listeners remain for 20s, auto-resumes on reconnect), scheduled nightly soft Chrome restart (default 04:30), safe `killpg` process-group teardown on `SIGTERM`.
- **Fail-closed security defaults:** loopback bind by default (`127.0.0.1:18102`), DNS-rebinding `Host` check on loopback, mandatory `TONEARM_API_TOKEN` on non-loopback binds (constant-time verification), CDP strictly on `127.0.0.1:9222`, `0700` Chrome profile directory.

## Known Limitations

- **Audio quality:** Web MusicKit JS v3 streams at **AAC 256 kbps** (transcoded to 320 kbps MP3 for universal player compatibility). Lossless ALAC and Dolby Atmos are not available in web sessions.
- **Architecture:** Official `google-chrome-stable` with Widevine CDM is only distributed for **Linux x86_64**.
- **Single stream:** Apple Music individual plans allow one active playback stream per Apple ID. If you start playback on your phone, the watchdog detects the external stop and closes `/live.mp3` cleanly.
- **Docker images:** Google Chrome and Widevine CDM terms prohibit redistributing Chrome binaries in public container registries. Build the image locally with the provided `Dockerfile` (which installs Chrome directly from Google's official apt repository), or run the `tonearm` binary with systemd alongside host-installed Chrome.

## Quick Start

### 1. Local Docker build

```bash
cp .env.example .env  # set TONEARM_API_TOKEN
docker compose up -d --build
```

### 2. One-time Apple ID sign-in

Sign in once to `https://music.apple.com` in the persistent Chrome profile (for example via SSH port-forward `ssh -L 9222:127.0.0.1:9222 <server>` and `chrome://inspect`). Session cookies persist in `TONEARM_CHROME_PROFILE` (`0700`).

### 3. Play via HTTP API

```bash
# Browse available personal mixes
curl -sS -H "Authorization: Bearer $TONEARM_API_TOKEN" \
  http://127.0.0.1:18102/v1/browse/mixes

# Start your Personal Station
curl -sS -X POST -H "Authorization: Bearer $TONEARM_API_TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"ref":"station:personal"}' \
  http://127.0.0.1:18102/v1/play

# Play the live MP3 stream in any Icecast-compatible player
ffplay "http://127.0.0.1:18102/live.mp3?token=$TONEARM_API_TOKEN"
```

## Integrations & other projects

- [Home Assistant integration](docs/integrations/home-assistant.md)
- [Snapcast, MPD, VLC, `mpv`, and ESP32](docs/integrations/snapcast-mpd.md)
- [Built-in MCP server (`/mcp`)](docs/integrations/mcp.md)
- [Yandex Station & `quasar-bridge` (`/v1/voice` & `/mcp`)](docs/integrations/quasar-bridge.md)
- Also by websanya: [station-suite](https://websanya.github.io/station-suite/) (smart-speaker LED/telemetry + MCP), [tg-mtproto-rss](https://websanya.github.io/tg-mtproto-rss/) (passive Rust MTProto-to-RSS bridge), [all projects](https://websanya.github.io/).

## License

Apache-2.0. See [LICENSE](LICENSE).
