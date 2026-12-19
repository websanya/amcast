# tonearm

tonearm is a standalone Rust daemon that runs official MusicKit JS v3 inside headless Chrome via CDP, streams MPEG-aligned live MP3 over HTTP/Icecast (/live.mp3), and exposes a language-agnostic REST/SSE API, a built-in /mcp server, and a ~100 ms /v1/voice webhook for smart speakers, Home Assistant, Snapcast, MPD, and ESP32 receivers.

tonearm does not bypass DRM and does not repack Chrome or Widevine. Playback goes through official MusicKit JS v3 with your own Apple Music subscription. Automating the web player remains an unofficial scenario for personal, non-commercial use only, the Terms of Service risk sits with you, and the project is not affiliated with Apple.

## Design choices

- Headless Chrome + MusicKit JS v3 via CDP. Runs the official MusicKit JS v3 web player inside headless Chrome over CDP (flag --headless=new), with no Xvfb and no repacked Chrome or Widevine binaries.
- Icecast-compatible /live.mp3. Serves live MP3 at /live.mp3 with MPEG frame alignment, monotonic cut_seq, and Accept-Ranges none, so MPD, VLC, Snapcast, and speakers play it as a plain stream.
- Semantic refs REST API. Targets are semantic refs such as mix:*, station:*, radio:*, replay:*, chart:*, history:*, mood:*, catalog:*, and library:*, with no language binding, so one client config works in any locale.
- Built-in /mcp and /v1/voice. Streamable HTTP MCP server (/mcp with 7 tools and tonearm://now-playing) for AI agents, plus a ~100 ms /v1/voice webhook for thin smart-speaker clients without LLM round-trips.
- Observability. /healthz and /readyz probes, Prometheus metrics on /metrics, and a nightly soft Chrome restart keep long sessions healthy without host reboots.
- Fail-closed security. Rust edition 2024 with unsafe_code = forbid, separate admin Bearer auth and read-only stream token, Host/Origin rebinding guards, and a local Dockerfile.

## How it compares

| Criterion | tonearm | AirPlay | Music Assistant |
|---|---|---|---|
| Headless Linux / no iPhone | Yes | No, needs iOS or macOS | Depends on provider |
| Stream for any player | HTTP/MP3 /live.mp3 | AirPlay receivers only | MA internal stack |
| Semantic refs and REST/SSE | Yes, mix:*, station:*, replay:* | No | Internal API |
| Quality and latency | Lossy MP3, a few seconds | ALAC/AAC | Depends on source |

## Quick start

```bash
docker build -t tonearm .
docker compose up -d

curl -X POST http://127.0.0.1:18102/v1/play \
  -H "Authorization: Bearer $TONEARM_API_TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"ref": "mix:essentials"}'
```

## Frequently asked questions

### Is this legal and does it bypass DRM?

No DRM circumvention happens. Playback runs through official MusicKit JS v3 with your own Apple Music subscription, and automating the web player stays an unofficial scenario for personal, non-commercial use only. The Terms of Service risk sits with you, and the project is not affiliated with Apple.

### What audio quality and latency do I get?

A lossy MP3 stream after a second encode, with a few seconds of buffer delay. No Lossless and no Atmos, because the browser playback path re-encodes the audio.

### Why is there no prebuilt image in GHCR?

Chrome and Widevine licenses forbid redistribution, so the repository ships only tonearm code under Apache-2.0 plus a local Dockerfile. You build the image yourself.

### Can I expose it to the internet and download tracks?

No. Keep it on LAN or a VPN, one account means one stream. tonearm is neither a track downloader nor a ripper, it is a playback bridge.

Source: https://github.com/websanya/tonearm
