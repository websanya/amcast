# tonearm

tonearm is a standalone Rust daemon that runs official MusicKit JS v3 inside headless Chrome via CDP, captures the 48 kHz 16-bit stereo PulseAudio sink PCM, and serves /live.mp3 plus /live.flac over HTTP. The MP3 stream is Icecast-compatible, and the native HTTP FLAC stream avoids a second lossy encode (AAC to MP3); web source stays AAC 256 kbps. It exposes a language-agnostic REST/SSE API with queue editing and parametric browse, a built-in /mcp server, and a ~100 ms /v1/voice webhook for smart speakers, Home Assistant, Snapcast, MPD, and ESP32 receivers.

tonearm does not bypass DRM and does not repack Chrome or Widevine. Playback goes through official MusicKit JS v3 with your own Apple Music subscription. Automating the web player remains an unofficial scenario for personal, non-commercial use only, the Terms of Service risk sits with you, and the project is not affiliated with Apple.

## Design choices

- Headless Chrome + MusicKit JS v3 via CDP. Runs the official MusicKit JS v3 web player inside headless Chrome over CDP (flag --headless=new), with no Xvfb and no repacked Chrome or Widevine binaries.
- Icecast-compatible /live.mp3 and native HTTP FLAC /live.flac. Captures the 48 kHz 16-bit stereo PulseAudio sink PCM and serves /live.mp3 with MPEG frame alignment and monotonic cut_seq, plus native HTTP FLAC at /live.flac under the same TONEARM_STREAM_TOKEN to avoid a second lossy encode (AAC to MP3). MusicKit JS v3 still decodes AAC 256 kbps.
- Semantic refs, queue editing, and REST API. Targets are semantic refs such as mix:*, station:*, radio:*, replay:*, chart:*, history:*, mood:*, catalog:*, and library:* with no language binding. PATCH /v1/queue edits the queue with an optional expectedId 409 guard, plus DELETE /v1/queue clears it. Curator, radio-show, and episodes are parametric browse categories, and facet search ships built-in RU, EN, and PT lexicons with custom overrides via --lexicon-dir.
- Built-in /mcp and /v1/voice. Streamable HTTP MCP server (/mcp with queue_move, queue_remove, queue_clear, parametric browse, and tonearm://now-playing), plus a ~100 ms /v1/voice webhook with genre radio voice routing and pt-BR voice commands.
- Observability. /healthz and /readyz probes, tonearm_stream_clients{format="mp3"|"flac"} Prometheus metrics on /metrics, and a nightly soft Chrome restart keep long sessions healthy. /readyz returns 503 when the session is preview-only, unauthorized, or on the wrong storefront.
- Fail-closed security. Rust edition 2024 with unsafe_code = forbid, separate admin Bearer auth and read-only stream token, Host/Origin rebinding guards, and a local Dockerfile.

## How it compares

| Criterion | tonearm | AirPlay | Music Assistant |
|---|---|---|---|
| Headless Linux / no iPhone | Yes | No, needs iOS or macOS | Depends on provider |
| Stream for any player | /live.mp3 and /live.flac | AirPlay receivers only | MA internal stack |
| Semantic refs and REST/SSE | Yes, mix:*, station:*, replay:* | No | Internal API |
| Quality and latency | MP3 320 kbps or FLAC of sink PCM (web AAC 256 kbps), a few seconds | ALAC/AAC | Depends on source |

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

/live.mp3 gives MP3 320 kbps, and /live.flac encodes the captured 48 kHz 16-bit stereo PulseAudio sink PCM as FLAC to avoid a second lossy encode (AAC to MP3). Buffer delay is a few seconds, and there is still no ALAC or Atmos because MusicKit JS v3 decodes AAC 256 kbps.

### Why is there no prebuilt image in GHCR?

Chrome and Widevine licenses forbid redistribution, so the repository ships only tonearm code under Apache-2.0 plus a local Dockerfile. You build the image yourself.

### Can I expose it to the internet and download tracks?

No. Keep it on LAN or a VPN, one account means one stream. tonearm is neither a track downloader nor a ripper, it is a playback bridge.

Source: https://github.com/websanya/tonearm
