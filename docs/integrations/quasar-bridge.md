# Yandex Station and `quasar-bridge` integration

`tonearm` keeps all music logic outside `quasar-bridge`, matching the upstream design philosophy of keeping the speaker proxy lean. Two connection modes are available.

## Option 1: Fast native UX via `/v1/voice` (~0.1s, no LLM)

Use the thin external-media branch (`websanya/quasar-bridge`, branch `external-media`), which adds a ~150-line vendor-neutral HTTP webhook client to `quasar-bridge` without hardcoding any music provider.

1. Run `tonearm` on your Linux server or mini-PC (LAN or WireGuard, reachable from the speaker).
2. Set two environment variables in `/data/opt/quasar-bridge/runtime.env` on the speaker:

```bash
QUASAR_EXTERNAL_MEDIA_URL=http://10.66.66.1:18102/v1/voice
QUASAR_EXTERNAL_MEDIA_TOKEN=your-strong-bearer-token
```

3. Restart `quasar-bridge`. Voice commands such as «Включи в эпл мьюзик мой микс», «Включи мою станцию в Apple Music», «Включи радио джаз на эпл мьюзик», «Включи радио лоуфай на эпл мьюзик», «Следующий трек», «Поставь лайк», «Добавь в медиатеку», «Что дальше в очереди», and «Таймер сна на 30 минут» execute directly in ~100 ms without waiting for an LLM round-trip. Genre radio phrases route to `station:genre:<slug>` refs. The webhook also parses pt-BR play commands such as «apple music toca ...» and «toca ... no apple music».

For FLAC-capable clients, an optional `/live.flac` endpoint serves a FLAC encoding of the captured 48 kHz 16-bit stereo PulseAudio sink PCM (the web MusicKit JS v3 source is still AAC 256 kbps, so it is not Apple Music Lossless ALAC or Dolby Atmos). Keep `/live.mp3` as the default for broad compatibility.

## Option 2: Stock `quasar-bridge` via `/mcp` (no fork)

Add `tonearm` to `mcp_servers` in `config.json`:

```json
{
  "mcp_servers": [
    {
      "name": "tonearm",
      "url": "http://10.66.66.1:18102/mcp",
      "bearer_token_env": "TONEARM_API_TOKEN"
    }
  ]
}
```

Current stock `quasar-bridge v0.8.2` caveats in MCP mode:
- Requests pass through the LLM (+1 to 2 seconds latency).
- Stock `play_sound` sends MP3 streams as `Track` instead of `FmRadio`, mutes the TTS reply, and does not register playback controls (`pause`, `stop`, `next`, `like`) in `MusicPlayback`.

A small upstream PR for stock `quasar-bridge` can lift these limitations for any external audio MCP server.
