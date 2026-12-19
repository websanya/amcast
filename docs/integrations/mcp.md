# Built-in MCP server (`/mcp`)

`tonearm` ships with a Streamable HTTP JSON-RPC 2.0 MCP endpoint at `POST /mcp`, protected by the same fail-closed Bearer token middleware as the REST API.

## Available MCP tools

| Tool | Purpose |
|---|---|
| `tonearm_play` | Start playback by semantic `ref` (`mix:essentials`, `station:personal`, `replay:2026`, `mood:focus`, etc.) or free-text `query` with optional `kind` and `shuffle`. Returns track metadata and `stream_url`. |
| `tonearm_control` | Run `pause`, `resume`, `stop`, `next`, `prev`, `seek0`, `seek`, `shuffle`, `repeat`, `autoplay`, or `sleep_timer`. |
| `tonearm_rate` | Rate the current track (`love`, `dislike`, or `clear`). |
| `tonearm_library` | Add the current track to the library (`library_add`), append to a playlist (`playlist_add`), or read/append to the queue (`queue_list`, `queue_add`). |
| `tonearm_browse` | List available `mixes`, `stations`, `radio`, `replay`, `charts`, `history`, `moods`, or `playlists`. |
| `tonearm_search` | Search Apple Music catalog without interrupting current playback. |
| `tonearm_now_playing` | Instant snapshot of current playback state, title, artist, and `stream_url`. |

## Resource

- `tonearm://now-playing`: JSON snapshot of the active track, player state, and stream URL.

## Client configuration example

Point any Streamable HTTP MCP client (Claude Desktop, Home Assistant MCP, `quasar-bridge`, OpenClaw, or custom agents) at `http://<host>:18102/mcp` with header `Authorization: Bearer <TONEARM_API_TOKEN>`.

Smoke test with `curl`:

```bash
curl -s -X POST http://127.0.0.1:18102/mcp \
  -H "Authorization: Bearer $TONEARM_API_TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}'
```
