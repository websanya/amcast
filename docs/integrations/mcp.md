# Built-in MCP server (`/mcp`)

`tonearm` ships with a Streamable HTTP JSON-RPC 2.0 MCP endpoint at `POST /mcp`, protected by the same fail-closed Bearer token middleware as the REST API.

## Available MCP tools

| Tool | Purpose |
|---|---|
| `tonearm_play` | Start playback by semantic `ref` (`mix:essentials`, `station:personal`, `station:genre:lo-fi`, `replay:2026`, `mood:focus`, etc.) or free-text `query` with optional `kind` and `shuffle`. Returns track metadata, `stream_url`, `flac_stream_url`, and `flac_cut_seq`. `/live.flac` encodes captured 48 kHz 16-bit stereo PulseAudio sink PCM as FLAC (web MusicKit JS v3 still decodes AAC 256 kbps, not ALAC or Dolby Atmos). |
| `tonearm_control` | Run `pause`, `resume`, `stop`, `next`, `prev`, `seek0`, `seek`, `shuffle`, `repeat`, `autoplay`, or `sleep_timer`. |
| `tonearm_rate` | Rate the current track (`love`, `dislike`, or `clear`). |
| `tonearm_library` | Add the current track to the library (`library_add`), append to a playlist (`playlist_add`), or inspect and edit the live queue (`queue_list`, `queue_add` with `position` `next` or `later`, `queue_remove`, `queue_move`, `queue_clear` which clears the queue). `queue_remove` and `queue_move` accept an optional `expected_id` and return `409 Conflict` on mismatch. |
| `tonearm_browse` | List the 9 static categories (`mixes`, `stations`, `radio`, `replay`, `charts`, `history`, `moods`, `playlists`, `genres`) plus parametric `curator:apple-curators:<id>`, `curator:curators:<id>`, `radio-show:<stationId>`, and `episodes:<stationId>`. |
| `tonearm_search` | Search Apple Music catalog without interrupting current playback. |
| `tonearm_now_playing` | Instant snapshot of current playback state, title, artist, `stream_url`, `flac_stream_url`, and `flac_cut_seq`. |

## Resource

- `tonearm://now-playing` returns a JSON snapshot of the active track, player state, `stream_url` (`/live.mp3`), and `flac_stream_url` (`/live.flac`).

## Client configuration example

Point any Streamable HTTP MCP client (Claude Desktop, Home Assistant MCP, `quasar-bridge`, OpenClaw, or custom agents) at `http://<host>:18102/mcp` with header `Authorization: Bearer <TONEARM_API_TOKEN>`.

Smoke test with `curl`:

```bash
curl -s -X POST http://127.0.0.1:18102/mcp \
  -H "Authorization: Bearer $TONEARM_API_TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}'
```
