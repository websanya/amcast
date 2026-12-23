//! Embedded Streamable HTTP MCP server for tonearm.
//!
//! Speaks JSON-RPC 2.0 (protocolVersion `2025-03-26`) on `POST /mcp`, which
//! `http.rs` mounts behind the `require_auth` middleware. One request in, one
//! response out: notifications get `202 Accepted` with an empty body, every
//! other call gets a `result` / `error` envelope.
//!
//! Client input is never `unwrap()`ed: all argument extraction funnels
//! through the typed `arg_*` helpers, and tool-level failures are reported
//! as MCP `isError` results instead of HTTP 500s.

use axum::Json;
use axum::body::Body;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};

use crate::http::AppState;
use crate::musickit::{ControlRequest, HubState, PlayRequest};

/// MCP protocol version negotiated in `initialize` (2025-06-18 drops JSON-RPC batch).
const PROTOCOL_VERSION: &str = "2025-06-18";
const SERVER_NAME: &str = "tonearm";
const SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");

/// The single resource exposed under `resources/list`.
const NOW_PLAYING_URI: &str = "tonearm://now-playing";

/// JSON-RPC 2.0 and MCP error codes used by this server.
const CODE_PARSE_ERROR: i64 = -32700;
const CODE_INVALID_REQUEST: i64 = -32600;
const CODE_METHOD_NOT_FOUND: i64 = -32601;
const CODE_INVALID_PARAMS: i64 = -32602;
const CODE_RESOURCE_NOT_FOUND: i64 = -32002;

/// The seven tools advertised by `tools/list` and accepted by `tools/call`.
const TOOL_NAMES: [&str; 7] = [
    "tonearm_play",
    "tonearm_control",
    "tonearm_rate",
    "tonearm_library",
    "tonearm_browse",
    "tonearm_search",
    "tonearm_now_playing",
];

// Static categories accepted by `tonearm_browse` live in
// `crate::refs::STATIC_BROWSE_CATEGORIES`; parametric categories
// (`curator:<kind>:<id>`, `radio-show:<stationId>`, `episodes:<stationId>`)
// are validated by `crate::refs::BrowseCategory::parse`.

// ---------------------------------------------------------------- envelopes

/// A JSON-RPC error carrying its reserved code.
#[derive(Debug)]
struct RpcError {
    code: i64,
    message: String,
}

impl RpcError {
    fn invalid_request(message: impl Into<String>) -> Self {
        Self {
            code: CODE_INVALID_REQUEST,
            message: message.into(),
        }
    }

    fn method_not_found(method: &str) -> Self {
        Self {
            code: CODE_METHOD_NOT_FOUND,
            message: format!("method not found: {method}"),
        }
    }

    fn invalid_params(message: impl Into<String>) -> Self {
        Self {
            code: CODE_INVALID_PARAMS,
            message: message.into(),
        }
    }
}

/// A validated JSON-RPC 2.0 request envelope.
#[derive(Debug)]
struct RpcRequest {
    /// `None` for notifications (no `id` key at all).
    id: Option<Value>,
    notification: bool,
    method: String,
    params: Value,
}

/// Validates the envelope: object payload, `jsonrpc == "2.0"`, string
/// `method`, structured `params`, scalar `id`.
fn parse_request(payload: &Value) -> Result<RpcRequest, RpcError> {
    let Some(obj) = payload.as_object() else {
        return Err(RpcError::invalid_request("payload must be a JSON object"));
    };
    if obj.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Err(RpcError::invalid_request("expected \"jsonrpc\": \"2.0\""));
    }
    let Some(method) = obj.get("method").and_then(Value::as_str) else {
        return Err(RpcError::invalid_request("missing \"method\""));
    };
    let notification = !obj.contains_key("id");
    let id_value = obj.get("id");
    if !matches!(id_value, None | Some(Value::String(_) | Value::Number(_))) {
        return Err(RpcError::invalid_request(
            "\"id\" must be a string or number",
        ));
    }
    let id = id_value.cloned();
    let params = match obj.get("params") {
        None => Value::Null,
        Some(p) if p.is_object() || p.is_array() => p.clone(),
        Some(_) => {
            return Err(RpcError::invalid_request(
                "\"params\" must be an object or array",
            ));
        }
    };
    Ok(RpcRequest {
        id,
        notification,
        method: method.to_string(),
        params,
    })
}

// ---------------------------------------------------------------- endpoint

/// axum handler for `POST /mcp`.
pub async fn mcp_endpoint(
    State(state): State<AppState>,
    payload: Result<Json<Value>, axum::extract::rejection::JsonRejection>,
) -> Response {
    // `Json` buffers the body behind the router's `DefaultBodyLimit` cap, so
    // deserialization is bounded: an oversized body never reaches
    // `serde_json` and instead surfaces as `413 Payload Too Large`.
    let value = match payload {
        Ok(Json(v)) => v,
        Err(axum::extract::rejection::JsonRejection::BytesRejection(rej)) => {
            return rej.into_response();
        }
        Err(axum::extract::rejection::JsonRejection::MissingJsonContentType(rej)) => {
            return rej.into_response();
        }
        Err(_) => return rpc_error_response(None, CODE_PARSE_ERROR, "parse error: invalid JSON"),
    };

    // Per Streamable HTTP MCP spec, JSON-RPC responses sent by clients
    // (objects with `result` or `error` and no `method`) receive 202 Accepted.
    if let Some(obj) = value.as_object()
        && obj.get("jsonrpc").and_then(Value::as_str) == Some("2.0")
        && !obj.contains_key("method")
        && (obj.contains_key("result") || obj.contains_key("error"))
    {
        return accepted_response();
    }

    let request = match parse_request(&value) {
        Ok(request) => request,
        Err(err) => return rpc_error_response(None, err.code, &err.message),
    };

    if request.notification {
        // Only actual MCP notifications (`notifications/*`) are accepted without an id.
        if !request.method.starts_with("notifications/") {
            return rpc_error_response(
                None,
                CODE_INVALID_REQUEST,
                "non-notification methods require an \"id\"",
            );
        }
        return accepted_response();
    }

    let id = request.id.clone();
    match handle_request(&state, &request).await {
        Ok(result) => rpc_success_response(id, result),
        Err(err) => rpc_error_response(id, err.code, &err.message),
    }
}

async fn handle_request(state: &AppState, req: &RpcRequest) -> Result<Value, RpcError> {
    match req.method.as_str() {
        "initialize" => Ok(initialize_result()),
        "ping" | "notifications/initialized" | "notifications/cancelled" => Ok(json!({})),
        "tools/list" => Ok(json!({ "tools": tool_definitions() })),
        "tools/call" => call_tool(state, &req.params).await,
        "resources/list" => Ok(resources_list_result()),
        "resources/read" => resources_read(state, &req.params),
        method => Err(RpcError::method_not_found(method)),
    }
}

// ------------------------------------------------------------- result data

fn initialize_result() -> Value {
    json!({
        "protocolVersion": PROTOCOL_VERSION,
        "capabilities": {
            "tools": {},
            "resources": {},
        },
        "serverInfo": {
            "name": SERVER_NAME,
            "version": SERVER_VERSION,
        },
    })
}

fn resources_list_result() -> Value {
    json!({
        "resources": [
            {
                "uri": NOW_PLAYING_URI,
                "name": "Now Playing",
                "description": "Current playback state and live MP3 stream URL",
                "mimeType": "application/json",
            }
        ],
    })
}

fn resources_read(state: &AppState, params: &Value) -> Result<Value, RpcError> {
    let Some(uri) = params.get("uri").and_then(Value::as_str) else {
        return Err(RpcError::invalid_params("params.uri is required"));
    };
    if uri != NOW_PLAYING_URI {
        return Err(RpcError {
            code: CODE_RESOURCE_NOT_FOUND,
            message: format!("unknown resource uri: {uri}"),
        });
    }
    let value = now_playing_value(&state.snapshot_state());
    Ok(json!({
        "contents": [
            {
                "uri": NOW_PLAYING_URI,
                "mimeType": "application/json",
                "text": serde_json::to_string(&value).unwrap_or_default(),
            }
        ],
    }))
}

/// The JSON body shared by `tonearm_now_playing` and `resources/read`.
fn now_playing_value(snap: &HubState) -> Value {
    json!({
        "active": snap.active,
        "playing": snap.playing,
        "title": snap.title,
        "artist": snap.artist,
        "label": snap.label,
        "is_live": snap.is_live,
        "cut_seq": snap.cut_seq,
        "stream_url": snap.stream_url,
        "flac_cut_seq": snap.flac_cut_seq,
        "flac_stream_url": snap.flac_stream_url,
        "clients": snap.clients,
    })
}

// ------------------------------------------------------------ tool catalog

fn tool_definitions() -> Value {
    json!([
        {
            "name": "tonearm_play",
            "description": "Start or resume playback on the tonearm hub. Provide a semantic ref (mix:*, station:*, radio:*, replay:*, chart:*, history:*, mood:*, catalog:*, library:*), a free-text query, or both; empty input resumes the queue or favorites.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "ref": {
                        "type": "string",
                        "description": "Semantic ref: mix:*, station:*, radio:*, replay:*, chart:*, history:*, mood:*, catalog:* or library:*"
                    },
                    "query": { "type": "string", "description": "Free-text search query" },
                    "kind": {
                        "type": "string",
                        "enum": ["song", "album", "playlist", "artist", "library"]
                    },
                    "shuffle": { "type": "boolean" },
                    "version": {
                        "type": "string",
                        "enum": ["acoustic", "live", "remix", "instrumental"]
                    },
                    "resume_or_fav": {
                        "type": "boolean",
                        "description": "Resume the current queue or play favorites"
                    }
                },
                "required": [],
                "additionalProperties": false
            }
        },
        {
            "name": "tonearm_control",
            "description": "Control playback: pause, resume, skip, seek, toggle shuffle/repeat/autoplay, read the player state, or arm a sleep timer.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": [
                            "pause", "resume", "stop", "next", "prev", "seek0", "seek",
                            "shuffle", "repeat", "autoplay", "state", "sleep_timer"
                        ]
                    },
                    "value": {
                        "type": "string",
                        "description": "shuffle/repeat/autoplay value: on, off, toggle, one, all, none"
                    },
                    "delta": { "type": "number", "description": "Relative seek delta in seconds" },
                    "minutes": {
                        "type": "integer",
                        "minimum": 0,
                        "description": "sleep_timer: minutes of sleep (0 or absent cancels)"
                    }
                },
                "required": ["action"],
                "additionalProperties": false
            }
        },
        {
            "name": "tonearm_rate",
            "description": "Rate the current track: love, dislike, or clear the rating.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "rating": { "type": "string", "enum": ["love", "dislike", "clear"] },
                    "skip_on_dislike": {
                        "type": "boolean",
                        "default": true,
                        "description": "Skip to the next track when disliking"
                    }
                },
                "required": ["rating"],
                "additionalProperties": false
            }
        },
        {
            "name": "tonearm_library",
            "description": "Library and queue operations: add to the library or a playlist, list the queue, or enqueue a track.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "op": {
                        "type": "string",
                        "enum": [
                            "library_add",
                            "playlist_add",
                            "queue_list",
                            "queue_add",
                            "queue_remove",
                            "queue_move",
                            "queue_clear"
                        ]
                    },
                    "playlist": { "type": "string", "description": "Playlist name for playlist_add" },
                    "id": { "type": "string", "description": "Catalog or library id" },
                    "ref": { "type": "string", "description": "Semantic ref for queue_add" },
                    "query": { "type": "string", "description": "Search query for queue_add" },
                    "position": { "type": "string", "enum": ["next", "later"], "description": "Insert position for queue_add" },
                    "index": { "type": "integer", "minimum": 0, "description": "Queue item index for queue_remove" },
                    "from": { "type": "integer", "minimum": 0, "description": "Source queue index for queue_move" },
                    "to": { "type": "integer", "minimum": 0, "description": "Destination queue index for queue_move" },
                    "expected_id": { "type": "string", "description": "Optional item id guard for queue_remove/queue_move (409 on mismatch)" },
                    "limit": { "type": "integer", "minimum": 1, "description": "Queue page size for queue_list" }
                },
                "required": ["op"],
                "additionalProperties": false
            }
        },
        {
            "name": "tonearm_browse",
            "description": "Browse a catalog category: mixes, stations, radio shows, replay, charts, history, moods or playlists.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "category": {
                        "type": "string",
                        "description": "Browse category: static mixes|stations|radio|replay|charts|history|moods|playlists|genres, or parametric curator:<kind>:<id>, radio-show:<stationId>, episodes:<stationId>",
                        "anyOf": [{"enum": crate::refs::STATIC_BROWSE_CATEGORIES},
                            {"pattern": "^(curator:(apple-curators|curators):|radio-show:|episodes:)[A-Za-z0-9][A-Za-z0-9._-]{0,63}$"}]
                    }
                },
                "required": ["category"],
                "additionalProperties": false
            }
        },
        {
            "name": "tonearm_search",
            "description": "Search Apple Music for songs, albums, playlists or artists.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Search query" },
                    "types": { "type": "string", "description": "Comma-separated result types" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 25 }
                },
                "required": ["query"],
                "additionalProperties": false
            }
        },
        {
            "name": "tonearm_now_playing",
            "description": "Current hub state: what is playing, whether it is live, and the /live.mp3 and /live.flac stream URLs (PCM captured from the playback sink, not a lossless Apple Music source).",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "required": [],
                "additionalProperties": false
            }
        }
    ])
}

// ------------------------------------------------------------- tools/call

/// Outcome of a single `tools/call` execution, ready to be wrapped in the
/// MCP ToolResult envelope.
struct ToolOutcome {
    text: String,
    structured: Option<Value>,
    is_error: bool,
}

fn tool_ok(value: Value) -> ToolOutcome {
    ToolOutcome {
        text: serde_json::to_string(&value).unwrap_or_default(),
        structured: Some(value),
        is_error: false,
    }
}

fn tool_err(message: impl Into<String>) -> ToolOutcome {
    ToolOutcome {
        text: message.into(),
        structured: None,
        is_error: true,
    }
}

fn tool_result_json(outcome: &ToolOutcome) -> Value {
    let mut map = serde_json::Map::new();
    map.insert(
        "content".to_string(),
        json!([{ "type": "text", "text": outcome.text }]),
    );
    if let Some(structured) = &outcome.structured {
        let obj = if structured.is_object() {
            structured.clone()
        } else {
            json!({ "data": structured })
        };
        map.insert("structuredContent".to_string(), obj);
    }
    map.insert("isError".to_string(), json!(outcome.is_error));
    Value::Object(map)
}

async fn call_tool(state: &AppState, params: &Value) -> Result<Value, RpcError> {
    let Some(name) = params.get("name").and_then(Value::as_str) else {
        return Err(RpcError::invalid_params("params.name is required"));
    };
    if !TOOL_NAMES.contains(&name) {
        return Err(RpcError::invalid_params(format!("unknown tool: {name}")));
    }
    let arguments = match params.get("arguments") {
        Some(v) if v.is_object() => v.clone(),
        Some(_) => {
            return Err(RpcError::invalid_params(
                "params.arguments must be an object",
            ));
        }
        None => json!({}),
    };
    Ok(tool_result_json(&run_tool(state, name, &arguments).await))
}

async fn run_tool(state: &AppState, name: &str, args: &Value) -> ToolOutcome {
    match name {
        "tonearm_play" => tonearm_play(state, args).await,
        "tonearm_control" => tonearm_control(state, args).await,
        "tonearm_rate" => tonearm_rate(state, args).await,
        "tonearm_library" => tonearm_library(state, args).await,
        "tonearm_browse" => tonearm_browse(state, args).await,
        "tonearm_search" => tonearm_search(state, args).await,
        "tonearm_now_playing" => tonearm_now_playing(state),
        other => tool_err(format!("unknown tool: {other}")),
    }
}

async fn tonearm_play(state: &AppState, args: &Value) -> ToolOutcome {
    let ref_str = arg_str(args, "ref");
    let query = arg_str(args, "query");
    let resume_or_fav =
        arg_bool(args, "resume_or_fav").unwrap_or_else(|| ref_str.is_none() && query.is_none());
    let req = PlayRequest {
        ref_str,
        query,
        kind: arg_str(args, "kind"),
        shuffle: arg_bool(args, "shuffle").unwrap_or(false),
        version: arg_str(args, "version"),
        resume_or_fav,
        url: None,
        id: None,
        queries: Vec::new(),
        facets: None,
    };
    match state.play(req).await {
        Ok(resp) => {
            let text = match (&resp.title, &resp.artist) {
                (Some(title), Some(artist)) => format!("Playing: {title} — {artist}"),
                (Some(title), None) => format!("Playing: {title}"),
                (None, Some(artist)) => format!("Playing: {artist}"),
                (None, None) => "Playback started".to_string(),
            };
            ToolOutcome {
                text,
                structured: Some(json!({
                    "title": resp.title,
                    "artist": resp.artist,
                    "label": resp.label,
                    "is_live": resp.is_live,
                    "cut_seq": resp.cut_seq,
                    "stream_url": resp.stream_url,
                    "flac_cut_seq": resp.flac_cut_seq,
                    "flac_stream_url": resp.flac_stream_url,
                })),
                is_error: false,
            }
        }
        Err(err) => tool_err(err.to_string()),
    }
}

async fn tonearm_control(state: &AppState, args: &Value) -> ToolOutcome {
    let Some(action) = arg_str(args, "action") else {
        return tool_err("missing required argument: action");
    };
    let minutes = match args.get("minutes") {
        None | Some(Value::Null) => None,
        Some(v) => match parse_minutes_arg(v) {
            Some(m) => Some(m),
            None => return tool_err("minutes must be an integer between 0 and 1440"),
        },
    };
    let req = ControlRequest {
        action,
        minutes,
        position: None,
        delta: arg_f64(args, "delta").map(|d| d.clamp(-3600.0, 3600.0)),
        value: arg_str(args, "value"),
    };
    match state.control(req).await {
        Ok(value) => tool_ok(value),
        Err(err) => tool_err(err.to_string()),
    }
}

fn parse_minutes_arg(v: &Value) -> Option<u32> {
    if let Some(u) = v.as_u64() {
        return (u <= 1440).then_some(u as u32);
    }
    if let Some(f) = v.as_f64()
        && f.is_finite()
        && (0.0..=1440.0).contains(&f)
        && f.fract() == 0.0
    {
        return Some(f as u32);
    }
    None
}

async fn tonearm_rate(state: &AppState, args: &Value) -> ToolOutcome {
    let Some(rating) = arg_str(args, "rating") else {
        return tool_err("missing required argument: rating");
    };
    let value: i8 = match rating.as_str() {
        "love" => 1,
        "dislike" => -1,
        "clear" => 0,
        other => return tool_err(format!("unknown rating: {other}")),
    };
    let skip = arg_bool(args, "skip_on_dislike").unwrap_or(true);
    match state.rate(value, skip).await {
        Ok(value) => tool_ok(value),
        Err(err) => tool_err(err.to_string()),
    }
}

async fn tonearm_library(state: &AppState, args: &Value) -> ToolOutcome {
    let Some(op) = arg_str(args, "op") else {
        return tool_err("missing required argument: op");
    };
    let playlist = arg_str(args, "playlist");
    let id = arg_str(args, "id");
    let result = match op.as_str() {
        "library_add" => state.library_add(id).await,
        "playlist_add" => match playlist {
            Some(playlist) => state.playlist_add(playlist, id).await,
            None => return tool_err("playlist is required for op 'playlist_add'"),
        },
        "queue_list" => {
            state
                .queue(arg_usize(args, "limit").unwrap_or(50).min(500))
                .await
        }
        "queue_add" => {
            let mut body = json!({});
            for key in ["playlist", "id", "ref", "query"] {
                if let Some(value) = arg_str(args, key) {
                    body[key] = json!(value);
                }
            }
            if let Some(position) = arg_str(args, "position") {
                if position != "next" && position != "later" {
                    return tool_err("position must be 'next' or 'later'");
                }
                body["position"] = json!(position);
            }
            state.queue_add(body).await
        }
        "queue_remove" => {
            let Some(index) = arg_usize(args, "index") else {
                return tool_err("queue_remove requires integer argument: index");
            };
            state
                .queue_edit(crate::musickit::QueueEditRequest {
                    op: "remove".into(),
                    index: Some(index),
                    from: None,
                    to: None,
                    expected_id: arg_str(args, "expected_id"),
                })
                .await
        }
        "queue_move" => {
            let Some(from) = arg_usize(args, "from") else {
                return tool_err("queue_move requires integer argument: from");
            };
            let Some(to) = arg_usize(args, "to") else {
                return tool_err("queue_move requires integer argument: to");
            };
            state
                .queue_edit(crate::musickit::QueueEditRequest {
                    op: "move".into(),
                    index: None,
                    from: Some(from),
                    to: Some(to),
                    expected_id: arg_str(args, "expected_id"),
                })
                .await
        }
        "queue_clear" => {
            state
                .queue_edit(crate::musickit::QueueEditRequest {
                    op: "clear".into(),
                    index: None,
                    from: None,
                    to: None,
                    expected_id: None,
                })
                .await
        }
        other => return tool_err(format!("unknown op: {other}")),
    };
    match result {
        Ok(value) => tool_ok(value),
        Err(err) => tool_err(err.to_string()),
    }
}

async fn tonearm_browse(state: &AppState, args: &Value) -> ToolOutcome {
    let Some(category) = arg_str(args, "category") else {
        return tool_err("missing required argument: category");
    };
    // P2: static categories OR parametric curator/radio-show/episodes forms;
    // fail-fast on unknown static categories too.
    let canonical = match crate::refs::BrowseCategory::parse(&category) {
        Ok(cat) => cat.canonical(),
        Err(err) => return tool_err(format!("invalid category: {err}")),
    };
    match state.browse(&canonical).await {
        Ok(value) => tool_ok(value),
        Err(err) => tool_err(err.to_string()),
    }
}

async fn tonearm_search(state: &AppState, args: &Value) -> ToolOutcome {
    let Some(query) = arg_str(args, "query") else {
        return tool_err("missing required argument: query");
    };
    let types = arg_str(args, "types");
    let limit = arg_usize(args, "limit").map(|l| l.clamp(1, 25));
    match state.search(&query, types.as_deref(), limit).await {
        Ok(value) => tool_ok(value),
        Err(err) => tool_err(err.to_string()),
    }
}

fn tonearm_now_playing(state: &AppState) -> ToolOutcome {
    tool_ok(now_playing_value(&state.snapshot_state()))
}

// ------------------------------------------------------------- arg helpers

fn arg_str(args: &Value, key: &str) -> Option<String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn arg_bool(args: &Value, key: &str) -> Option<bool> {
    args.get(key).and_then(Value::as_bool)
}

fn arg_f64(args: &Value, key: &str) -> Option<f64> {
    args.get(key).and_then(Value::as_f64)
}

fn arg_usize(args: &Value, key: &str) -> Option<usize> {
    args.get(key)
        .and_then(Value::as_u64)
        .and_then(|v| usize::try_from(v).ok())
}

// ---------------------------------------------------------- HTTP responses

fn json_reply(status: StatusCode, value: Value) -> Response {
    let mut res = Json(value).into_response();
    *res.status_mut() = status;
    res
}

fn rpc_success_body(id: Option<Value>, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn rpc_error_body(id: Option<Value>, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": code, "message": message },
    })
}

fn rpc_success_response(id: Option<Value>, result: Value) -> Response {
    json_reply(StatusCode::OK, rpc_success_body(id, result))
}

/// JSON-RPC errors ride HTTP 200 (the error lives in the envelope).
fn rpc_error_response(id: Option<Value>, code: i64, message: &str) -> Response {
    json_reply(StatusCode::OK, rpc_error_body(id, code, message))
}

fn accepted_response() -> Response {
    let mut res = Response::new(Body::empty());
    *res.status_mut() = StatusCode::ACCEPTED;
    res
}

// ------------------------------------------------------------------ tests

#[cfg(test)]
mod tests {
    use super::*;

    fn find_tool<'a>(tools: &'a [Value], name: &str) -> Option<&'a Value> {
        tools
            .iter()
            .find(|t| t.get("name").and_then(Value::as_str) == Some(name))
    }

    #[test]
    fn parse_request_accepts_valid_requests() {
        let req = parse_request(&json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "ping",
            "params": {},
        }))
        .expect("valid request");
        assert!(!req.notification);
        assert_eq!(req.method, "ping");
        assert_eq!(req.id, Some(json!(7)));
        assert_eq!(req.params, json!({}));

        // String id and missing params.
        let req = parse_request(&json!({
            "jsonrpc": "2.0",
            "id": "call-1",
            "method": "tools/list",
        }))
        .expect("valid request");
        assert_eq!(req.id, Some(json!("call-1")));
        assert_eq!(req.params, Value::Null);
    }

    #[test]
    fn parse_request_rejects_invalid_envelopes() {
        let bad = [
            json!(["jsonrpc", "2.0"]), // batch: not a single object
            json!("ping"),
            json!(42),
            json!({ "id": 1, "method": "ping" }), // no jsonrpc
            json!({ "jsonrpc": "2.0", "id": 1 }), // no method
            json!({ "jsonrpc": "1.0", "id": 1, "method": "ping" }),
            json!({ "jsonrpc": "2.0", "id": [1], "method": "ping" }),
            json!({ "jsonrpc": "2.0", "id": 1, "method": "ping", "params": "nope" }),
        ];
        for payload in bad {
            let err = parse_request(&payload).expect_err("must be rejected");
            assert_eq!(err.code, CODE_INVALID_REQUEST, "accepted: {payload}");
        }
    }

    #[test]
    fn parse_request_detects_notifications() {
        let note = parse_request(&json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized",
        }))
        .expect("notification");
        assert!(note.notification);
        assert_eq!(note.id, None);

        // MCP forbids null ids; they must be rejected with -32600.
        let err = parse_request(&json!({
            "jsonrpc": "2.0",
            "id": null,
            "method": "ping",
        }))
        .expect_err("null id must be rejected");
        assert_eq!(err.code, CODE_INVALID_REQUEST);
    }

    #[test]
    fn browse_category_validation_is_shared_contract() {
        // Known static categories pass through; unknown statics fail fast.
        for name in crate::refs::STATIC_BROWSE_CATEGORIES {
            assert_eq!(
                crate::refs::BrowseCategory::parse(name)
                    .unwrap()
                    .canonical(),
                name
            );
        }
        assert!(crate::refs::BrowseCategory::parse("bogus").is_err());
        assert!(crate::refs::BrowseCategory::parse("radio-show").is_err());
        // Parametric forms validate and round-trip.
        assert_eq!(
            crate::refs::BrowseCategory::parse("curator:apple-curators:1")
                .unwrap()
                .canonical(),
            "curator:apple-curators:1"
        );
        assert_eq!(
            crate::refs::BrowseCategory::parse("radio-show:ra.1")
                .unwrap()
                .canonical(),
            "radio-show:ra.1"
        );
        assert_eq!(
            crate::refs::BrowseCategory::parse("episodes:ra.1")
                .unwrap()
                .canonical(),
            "episodes:ra.1"
        );
        assert!(crate::refs::BrowseCategory::parse("curator:musicians:1").is_err());
        assert!(crate::refs::BrowseCategory::parse("radio-show:").is_err());
    }

    #[test]
    fn tools_list_exposes_seven_tools() {
        let tools = tool_definitions();
        let arr = tools.as_array().expect("tools array");
        assert_eq!(arr.len(), 7);
        assert_eq!(arr.len(), TOOL_NAMES.len());
        for name in TOOL_NAMES {
            let tool = find_tool(arr, name).expect("tool listed");
            assert_eq!(tool["name"], json!(name));
            assert!(
                tool.get("description")
                    .and_then(Value::as_str)
                    .is_some_and(|d| !d.is_empty())
            );
            let schema = &tool["inputSchema"];
            assert_eq!(schema["type"], json!("object"));
            assert!(schema["properties"].is_object());
        }
        // now-playing takes no arguments at all.
        let np = find_tool(arr, "tonearm_now_playing").expect("now playing");
        assert!(
            np["inputSchema"]["properties"]
                .as_object()
                .is_some_and(|m| m.is_empty())
        );
    }

    #[test]
    fn tool_schemas_declare_required_arguments() {
        let tools = tool_definitions();
        let arr = tools.as_array().expect("tools array");

        let control = find_tool(arr, "tonearm_control").expect("control");
        assert_eq!(control["inputSchema"]["required"], json!(["action"]));
        assert_eq!(
            control["inputSchema"]["properties"]["action"]["enum"]
                .as_array()
                .map(Vec::len),
            Some(12)
        );

        let rate = find_tool(arr, "tonearm_rate").expect("rate");
        assert_eq!(rate["inputSchema"]["required"], json!(["rating"]));
        assert_eq!(
            rate["inputSchema"]["properties"]["skip_on_dislike"]["default"],
            json!(true)
        );

        let search = find_tool(arr, "tonearm_search").expect("search");
        assert_eq!(search["inputSchema"]["required"], json!(["query"]));
        assert_eq!(
            search["inputSchema"]["properties"]["limit"]["maximum"],
            json!(25)
        );

        let browse = find_tool(arr, "tonearm_browse").expect("browse");
        assert_eq!(browse["inputSchema"]["required"], json!(["category"]));
        assert_eq!(
            browse["inputSchema"]["properties"]["category"]["anyOf"][0]["enum"]
                .as_array()
                .map(Vec::len),
            Some(crate::refs::STATIC_BROWSE_CATEGORIES.len())
        );

        let library = find_tool(arr, "tonearm_library").expect("library");
        assert_eq!(library["inputSchema"]["required"], json!(["op"]));
        let ops = library["inputSchema"]["properties"]["op"]["enum"]
            .as_array()
            .expect("op enum");
        for op in ["queue_remove", "queue_move", "queue_clear"] {
            assert!(ops.contains(&json!(op)), "tonearm_library missing op {op}");
        }
        let lib_props = library["inputSchema"]["properties"]
            .as_object()
            .expect("library properties");
        for key in ["position", "index", "from", "to"] {
            assert!(lib_props.contains_key(key), "tonearm_library missing {key}");
        }

        let play = find_tool(arr, "tonearm_play").expect("play");
        let props = play["inputSchema"]["properties"]
            .as_object()
            .expect("properties");
        for key in [
            "ref",
            "query",
            "kind",
            "shuffle",
            "version",
            "resume_or_fav",
        ] {
            assert!(props.contains_key(key), "tonearm_play missing {key}");
        }
        assert!(
            play["inputSchema"]["required"]
                .as_array()
                .is_some_and(|r| r.is_empty())
        );
    }

    #[test]
    fn initialize_and_resources_shape() {
        let init = initialize_result();
        assert_eq!(init["protocolVersion"], json!(PROTOCOL_VERSION));
        assert_eq!(init["protocolVersion"], json!("2025-06-18"));
        assert_eq!(init["serverInfo"]["name"], json!(SERVER_NAME));
        assert_eq!(
            init["serverInfo"]["version"],
            json!(env!("CARGO_PKG_VERSION"))
        );
        assert!(init["capabilities"]["tools"].is_object());
        assert!(init["capabilities"]["resources"].is_object());

        let list = resources_list_result();
        let resources = list["resources"].as_array().expect("resources");
        assert_eq!(resources.len(), 1);
        assert_eq!(resources[0]["uri"], json!(NOW_PLAYING_URI));
        assert_eq!(resources[0]["name"], json!("Now Playing"));
        assert_eq!(resources[0]["mimeType"], json!("application/json"));
    }

    #[test]
    fn rpc_envelopes_carry_correct_codes_and_status() {
        let ok = rpc_success_body(Some(json!(3)), json!({ "ok": true }));
        assert_eq!(ok["jsonrpc"], json!("2.0"));
        assert_eq!(ok["id"], json!(3));
        assert_eq!(ok["result"], json!({ "ok": true }));

        let err = rpc_error_body(Some(json!(3)), CODE_METHOD_NOT_FOUND, "nope");
        assert_eq!(err["jsonrpc"], json!("2.0"));
        assert_eq!(err["id"], json!(3));
        assert_eq!(err["error"]["code"], json!(CODE_METHOD_NOT_FOUND));
        assert_eq!(err["error"]["message"], json!("nope"));
        assert!(err.get("result").is_none());

        // JSON-RPC errors ride HTTP 200; only notifications use 202.
        let res = rpc_error_response(Some(json!(3)), CODE_INVALID_REQUEST, "bad");
        assert_eq!(res.status(), StatusCode::OK);
        let ok_res = rpc_success_response(Some(json!(3)), json!({}));
        assert_eq!(ok_res.status(), StatusCode::OK);
        assert_eq!(accepted_response().status(), StatusCode::ACCEPTED);
    }

    #[test]
    fn tool_results_flag_errors() {
        let ok = tool_result_json(&tool_ok(json!({ "ok": true })));
        assert_eq!(ok["isError"], json!(false));
        assert_eq!(ok["content"][0]["type"], json!("text"));
        assert_eq!(ok["structuredContent"], json!({ "ok": true }));

        let bad = tool_result_json(&tool_err("boom"));
        assert_eq!(bad["isError"], json!(true));
        assert_eq!(bad["content"][0]["text"], json!("boom"));
        assert!(bad.get("structuredContent").is_none());
    }

    // -------------------------------------------------- HTTP-level tests

    /// Hub state for the endpoint tests: the `ping` and parse-error paths
    /// never touch the MusicKit backend.
    fn test_state() -> AppState {
        use clap::Parser;
        let mut config = crate::config::Config::parse_from(["tonearm"]);
        config.api_token = None;
        config.stream_token = None;
        config.allow_insecure_lan = false;
        let supervisor = std::sync::Arc::new(crate::supervisor::ChromeSupervisor::new(
            crate::supervisor::SupervisorConfig {
                chrome_bin: config.chrome_bin.clone(),
                user_data_dir: config.chrome_profile.clone(),
                remote_debugging_port: config.cdp_port,
                sink: config.pulse_sink.clone(),
                bitrate_kbps: config.bitrate_kbps,
                music_url: config.start_url.clone(),
                musickit_js: crate::musickit::RUNTIME_JS.to_string(),
            },
        ));
        std::sync::Arc::new(crate::musickit::MusicKitService::new(config, supervisor))
    }

    /// POST `body` at the real `http::router` over loopback TCP (`axum::serve`,
    /// same middleware and 64 KiB route-level `DefaultBodyLimit` cap) and
    /// return the status plus the decoded JSON envelope when the response body
    /// is JSON.
    async fn call_mcp(body: Vec<u8>) -> (StatusCode, Option<Value>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind ephemeral loopback port");
        let addr = listener.local_addr().expect("local addr");
        let app = crate::http::router(test_state());
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let client = reqwest::Client::new();
        let res = client
            .post(format!("http://{addr}/mcp"))
            .header(axum::http::header::CONTENT_TYPE, "application/json")
            .body(body)
            .send()
            .await
            .expect("HTTP request to test router");
        let status = StatusCode::from_u16(res.status().as_u16()).expect("valid status code");
        let bytes = res.bytes().await.expect("response body");
        server.abort();
        (status, serde_json::from_slice::<Value>(&bytes).ok())
    }

    #[tokio::test]
    async fn malformed_json_body_is_a_parse_error_over_http_200() {
        let (status, value) = call_mcp(b"{not json".to_vec()).await;
        assert_eq!(status, StatusCode::OK);
        let value = value.expect("JSON error envelope");
        assert_eq!(value["jsonrpc"], json!("2.0"));
        assert_eq!(value["error"]["code"], json!(CODE_PARSE_ERROR));
        assert_eq!(value["error"]["code"], json!(-32700));
    }

    #[tokio::test]
    async fn body_over_the_limit_is_rejected_with_413() {
        let body = vec![b'x'; crate::http::MCP_MAX_BODY_BYTES + 1];
        let (status, _) = call_mcp(body).await;
        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    }

    #[tokio::test]
    async fn missing_json_content_type_returns_415() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind ephemeral loopback port");
        let addr = listener.local_addr().expect("local addr");
        let app = crate::http::router(test_state());
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let res = reqwest::Client::new()
            .post(format!("http://{addr}/mcp"))
            .header(axum::http::header::CONTENT_TYPE, "text/plain")
            .body(r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#)
            .send()
            .await
            .expect("HTTP request");
        assert_eq!(res.status().as_u16(), 415);
        server.abort();
    }

    #[tokio::test]
    async fn ping_returns_the_empty_result_envelope() {
        let body = serde_json::to_vec(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "ping",
        }))
        .expect("serialize request");
        let (status, value) = call_mcp(body).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            value,
            Some(json!({ "jsonrpc": "2.0", "id": 1, "result": {} }))
        );
    }
}
