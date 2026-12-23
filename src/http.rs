//! HTTP surface: auth middleware, REST control, SSE events and the `/live.mp3`
//! MP3 stream fed by the [`Mp3Bus`](crate::audio::Mp3Bus).

use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::Router;
use axum::body::Body;
use axum::extract::{DefaultBodyLimit, Path, Query, Request, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use bytes::Bytes;
use futures_util::{Stream, StreamExt};
use serde::Deserialize;
use serde_json::{Value, json};
use subtle::ConstantTimeEq;
use tokio::sync::mpsc;
use tokio_stream::wrappers::{BroadcastStream, ReceiverStream};

use crate::musickit::{
    ControlRequest, HubState, MusicKitService, PlayRequest, QueueEditRequest, TonearmError,
};
use crate::refs::BrowseCategory;

/// Shared hub state: [`MusicKitService`] is already `Arc`-shaped internally.
pub type AppState = Arc<MusicKitService>;

/// Request-body cap for `POST /mcp`: bodies over 64 KiB are rejected with
/// `413 Payload Too Large` before the JSON extractor buffers them.
pub(crate) const MCP_MAX_BODY_BYTES: usize = 64 * 1024;

pub fn router(service: Arc<MusicKitService>) -> Router {
    let state: AppState = Arc::clone(&service);
    Router::new()
        // Unauthenticated probes.
        .route("/healthz", get(healthz))
        .route("/readyz", get(readyz))
        // Observability + audio.
        .route("/metrics", get(metrics))
        .route("/live.mp3", get(live_mp3).head(live_mp3_head))
        .route("/live.flac", get(live_flac).head(live_flac_head))
        // quasar-bridge aliases.
        .route("/state", get(state_json))
        .route("/play", post(play))
        .route("/control", post(control))
        // Versioned API.
        .route("/v1/state", get(state_json))
        .route("/v1/events", get(events))
        .route("/v1/play", post(play))
        .route("/v1/control", post(control))
        .route("/v1/browse/{category}", get(browse))
        .route(
            "/v1/queue",
            get(queue_list)
                .post(queue_add)
                .patch(queue_edit)
                .delete(queue_clear),
        )
        .route("/v1/queue/{index}", delete(queue_remove_index))
        .route("/v1/rate", post(rate))
        .route("/v1/library/add", post(library_add))
        .route("/v1/playlists/add", post(playlist_add))
        .route("/v1/search", get(search))
        .route("/v1/voice", post(voice_webhook))
        .route(
            "/mcp",
            post(crate::mcp::mcp_endpoint).layer(DefaultBodyLimit::max(MCP_MAX_BODY_BYTES)),
        )
        .layer(middleware::from_fn_with_state(
            Arc::clone(&state),
            require_auth,
        ))
        .with_state(state)
}

// -------------------------------------------------------------- middleware

/// Bearer-token gate. `/healthz` and `/readyz` stay open.
///
/// - Admin routes (`/v1/*`, `/mcp`, `/metrics`, `/play`, `/control`, `/state`)
///   accept only `Authorization: Bearer <TONEARM_API_TOKEN>` (case-insensitive
///   scheme, constant-time compare).
/// - `/live.mp3` accepts `Authorization: Bearer <TONEARM_API_TOKEN>`,
///   `Authorization: Bearer <TONEARM_STREAM_TOKEN>`, or `?token=<TONEARM_STREAM_TOKEN>`.
///   The admin `api_token` is never accepted in query parameters.
/// - Without a token (loopback or explicit `allow_insecure_lan`), browser
///   cross-origin `Origin` headers and reverse-proxied `X-Forwarded-For` /
///   `Forwarded` headers on loopback are rejected to block DNS rebinding and
///   accidental proxy exposure.
async fn require_auth(State(state): State<AppState>, request: Request, next: Next) -> Response {
    let path = request.uri().path();
    if path == "/healthz" || path == "/readyz" {
        return next.run(request).await;
    }
    let config = state.config();
    let is_loopback = config.bind.ip().is_loopback();
    let api_token = config
        .api_token
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty());
    let stream_token = config
        .stream_token
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty());

    let bearer = extract_bearer(request.headers().get(header::AUTHORIZATION));

    if path == "/live.mp3" || path == "/live.flac" {
        let query_tok = request
            .uri()
            .query()
            .and_then(|qs| qs.split('&').find_map(|kv| kv.strip_prefix("token=")));
        if let Some(st) = stream_token
            && (bearer.is_some_and(|v| constant_time_eq(v, st))
                || query_tok.is_some_and(|v| constant_time_eq(v, st)))
        {
            return next.run(request).await;
        }
        if let Some(at) = api_token {
            if bearer.is_some_and(|v| constant_time_eq(v, at)) {
                return next.run(request).await;
            }
            return unauthorized();
        }
        if stream_token.is_some() {
            return unauthorized();
        }
    }

    match api_token {
        None if is_loopback => {
            if is_loopback_host(request.headers().get(header::HOST))
                && !has_proxy_headers(request.headers())
                && is_allowed_unauth_origin(request.headers().get(header::ORIGIN), true)
            {
                next.run(request).await
            } else {
                unauthorized()
            }
        }
        None if config.allow_insecure_lan => {
            if is_allowed_unauth_origin(request.headers().get(header::ORIGIN), false) {
                next.run(request).await
            } else {
                unauthorized()
            }
        }
        None => unauthorized(),
        Some(token) => match bearer {
            Some(value) if constant_time_eq(value, token) => next.run(request).await,
            _ => unauthorized(),
        },
    }
}

fn extract_bearer(header: Option<&HeaderValue>) -> Option<&str> {
    let raw = header?.to_str().ok()?.trim();
    let (scheme, token) = raw.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("bearer") {
        return None;
    }
    let tok = token.trim();
    (!tok.is_empty()).then_some(tok)
}

fn has_proxy_headers(headers: &HeaderMap) -> bool {
    headers.contains_key("x-forwarded-for") || headers.contains_key(header::FORWARDED)
}

fn is_allowed_unauth_origin(origin: Option<&HeaderValue>, allow_loopback: bool) -> bool {
    let Some(raw) = origin.and_then(|v| v.to_str().ok()) else {
        return true; // Non-browser clients (curl, speakers, HA, MCP) omit Origin.
    };
    if !allow_loopback {
        return false;
    }
    let o = raw.trim().to_ascii_lowercase();
    o.starts_with("http://127.0.0.1")
        || o.starts_with("http://localhost")
        || o.starts_with("http://[::1]")
}

fn is_loopback_host(host: Option<&HeaderValue>) -> bool {
    let Some(raw) = host.and_then(|v| v.to_str().ok()) else {
        return true; // HTTP/1.0 without Host on loopback
    };
    let h = raw.trim().to_ascii_lowercase();
    h == "127.0.0.1"
        || h.starts_with("127.0.0.1:")
        || h == "localhost"
        || h.starts_with("localhost:")
        || h == "[::1]"
        || h.starts_with("[::1]:")
}

fn constant_time_eq(a: &str, b: &str) -> bool {
    a.as_bytes().ct_eq(b.as_bytes()).unwrap_u8() == 1
}

// --------------------------------------------------------------- endpoints

async fn healthz() -> Response {
    json_reply(StatusCode::OK, json!({"ok": true}))
}

async fn readyz(State(state): State<AppState>) -> Response {
    let cdp_up = state.cdp().is_up().await;
    let health = state.session_health();
    if cdp_up && health.ready {
        json_reply(StatusCode::OK, json!({"ok": true, "ready": true}))
    } else {
        let error = if !cdp_up {
            "cdp not reachable".to_string()
        } else {
            health
                .error
                .clone()
                .unwrap_or_else(|| "session not ready".to_string())
        };
        json_reply(
            StatusCode::SERVICE_UNAVAILABLE,
            json!({
                "ok": false,
                "ready": false,
                "storefront": health.storefront,
                "account_storefront": health.account_storefront,
                "authorized": health.authorized,
                "preview_only": health.preview_only,
                "error": error,
            }),
        )
    }
}

async fn metrics(State(state): State<AppState>) -> Response {
    let snap = state.snapshot_state();
    let body = format!(
        "# HELP tonearm_active_clients Number of HTTP stream clients attached to /live.mp3 and /live.flac.\n\
         # TYPE tonearm_active_clients gauge\n\
         tonearm_active_clients {clients}\n\
         # HELP tonearm_stream_seq Sequence of the most recent stream cut.\n\
         # TYPE tonearm_stream_seq gauge\n\
         tonearm_stream_seq {cut}\n\
         # HELP tonearm_playing 1 while the hub reports playback active.\n\
         # TYPE tonearm_playing gauge\n\
         tonearm_playing {playing}\n\
         # HELP tonearm_stream_clients Active stream clients per audio format.\n\
         # TYPE tonearm_stream_clients gauge\n\
         tonearm_stream_clients{{format=\"mp3\"}} {mp3_clients}\n\
         tonearm_stream_clients{{format=\"flac\"}} {flac_clients}\n",
        clients = snap.clients,
        cut = snap.cut_seq,
        playing = u8::from(snap.playing),
        mp3_clients = state.bus().active_clients(),
        flac_clients = state.flac_bus().active_clients(),
    );
    let mut res = Response::new(Body::from(body));
    res.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; version=0.0.4; charset=utf-8"),
    );
    res
}

#[derive(Debug, Deserialize)]
pub struct LiveQuery {
    /// Bus sequence to resume from (honoured inside the resync window).
    #[serde(default)]
    pub from: Option<u64>,
}

fn stream_headers() -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("audio/mpeg"));
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-cache, no-store"),
    );
    headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("none"));
    headers.insert(
        HeaderName::from_static("icy-name"),
        HeaderValue::from_static("Apple Music"),
    );
    headers
}

async fn live_mp3(State(state): State<AppState>, Query(q): Query<LiveQuery>) -> Response {
    // A client attaching here is listening: undo a watchdog pause in the
    // background instead of serving silence.
    if state.snapshot_state().paused_by.as_deref() == Some("watchdog") {
        let service = Arc::clone(&state);
        tokio::spawn(async move {
            service.resume().await;
        });
    }

    let (tx, rx) = mpsc::channel::<Result<Bytes, Infallible>>(4);
    let bus = state.bus().clone();
    let from = q.from;
    tokio::spawn(async move {
        // The guard owns the client count for as long as the task lives.
        let mut guard = bus.subscribe(from);
        let mut first = true;
        loop {
            tokio::select! {
                () = tx.closed() => break,
                maybe = guard.recv() => {
                    let Some(mut chunk) = maybe else { break };
                    if first {
                        chunk = crate::audio::align_mp3_frame(chunk);
                        first = false;
                        if chunk.is_empty() {
                            continue;
                        }
                    }
                    if tx.send(Ok(chunk)).await.is_err() {
                        break; // client went away
                    }
                }
            }
        }
    });

    let mut res = Response::new(Body::from_stream(ReceiverStream::new(rx)));
    *res.status_mut() = StatusCode::OK;
    *res.headers_mut() = stream_headers();
    res
}

async fn live_mp3_head() -> Response {
    let mut res = Response::new(Body::empty());
    *res.status_mut() = StatusCode::OK;
    *res.headers_mut() = stream_headers();
    res
}

fn flac_stream_headers() -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("audio/flac"));
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-cache, no-store"),
    );
    headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("none"));
    headers.insert(
        HeaderName::from_static("icy-name"),
        HeaderValue::from_static("Apple Music"),
    );
    headers
}

async fn live_flac(State(state): State<AppState>, Query(q): Query<LiveQuery>) -> Response {
    // A client attaching here is listening: undo a watchdog pause in the
    // background instead of serving silence.
    if state.snapshot_state().paused_by.as_deref() == Some("watchdog") {
        let service = Arc::clone(&state);
        tokio::spawn(async move {
            service.resume().await;
        });
    }

    let flac_bus = state.flac_bus().clone();
    let from = q.from;
    // Subscribe first so active_clients increments immediately and the
    // idle watchdog cannot pause us while waiting for the stream header.
    let mut guard = flac_bus.subscribe(from);
    let Some(hdr) = flac_bus.wait_header(Duration::from_secs(5)).await else {
        drop(guard);
        let mut res = json_reply(
            StatusCode::SERVICE_UNAVAILABLE,
            json!({"error": "stream_not_ready"}),
        );
        res.headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from_static("2"));
        return res;
    };

    let (tx, rx) = mpsc::channel::<Result<Bytes, Infallible>>(4);
    tokio::spawn(async move {
        if tx.send(Ok(hdr)).await.is_err() {
            return; // client went away
        }
        loop {
            tokio::select! {
                () = tx.closed() => break,
                maybe = guard.recv() => {
                    let Some(chunk) = maybe else { break };
                    if tx.send(Ok(chunk)).await.is_err() {
                        break; // client went away
                    }
                }
            }
        }
    });

    let mut res = Response::new(Body::from_stream(ReceiverStream::new(rx)));
    *res.status_mut() = StatusCode::OK;
    *res.headers_mut() = flac_stream_headers();
    res
}

async fn live_flac_head() -> Response {
    let mut res = Response::new(Body::empty());
    *res.status_mut() = StatusCode::OK;
    *res.headers_mut() = flac_stream_headers();
    res
}

async fn state_json(State(state): State<AppState>) -> Json<HubState> {
    Json(state.snapshot_state())
}

async fn events(
    State(state): State<AppState>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>> + Send> {
    let rx = state.subscribe_events();
    let stream = BroadcastStream::new(rx)
        .filter_map(|item| std::future::ready(item.ok()))
        .map(|value| Event::default().json_data(value).unwrap_or_default())
        .map(Ok::<Event, Infallible>);
    Sse::new(stream).keep_alive(KeepAlive::default())
}

async fn play(State(state): State<AppState>, Json(req): Json<PlayRequest>) -> Response {
    match state.play(req).await {
        Ok(resp) => Json(resp).into_response(),
        Err(err) => error_response(&err),
    }
}

async fn control(State(state): State<AppState>, Json(req): Json<ControlRequest>) -> Response {
    match state.control(req).await {
        Ok(value) => json_reply(StatusCode::OK, value),
        Err(err) => error_response(&err),
    }
}

async fn browse(State(state): State<AppState>, Path(category): Path<String>) -> Response {
    // P2: explicit validation before the service layer; invalid parametric
    // categories answer 400 instead of leaking into CDP.
    if let Err(err) = BrowseCategory::parse(&category) {
        return json_reply(
            StatusCode::BAD_REQUEST,
            json!({"error": "bad_category", "message": err.to_string()}),
        );
    }
    match state.browse(&category).await {
        Ok(value) => json_reply(StatusCode::OK, value),
        Err(err) => error_response(&err),
    }
}

#[derive(Debug, Deserialize)]
pub struct QueueQuery {
    #[serde(default)]
    pub limit: Option<usize>,
}

async fn queue_list(State(state): State<AppState>, Query(q): Query<QueueQuery>) -> Response {
    let limit = q.limit.unwrap_or(50).min(500);
    match state.queue(limit).await {
        Ok(value) => json_reply(StatusCode::OK, value),
        Err(err) => error_response(&err),
    }
}

async fn queue_add(State(state): State<AppState>, Json(body): Json<Value>) -> Response {
    match state.queue_add(body).await {
        Ok(value) => json_reply(StatusCode::OK, value),
        Err(err) => error_response(&err),
    }
}

async fn queue_edit(State(state): State<AppState>, Json(req): Json<QueueEditRequest>) -> Response {
    match state.queue_edit(req).await {
        Ok(value) => json_reply(StatusCode::OK, value),
        Err(err) => error_response(&err),
    }
}

async fn queue_clear(State(state): State<AppState>) -> Response {
    let req = QueueEditRequest {
        op: "clear".to_string(),
        index: None,
        from: None,
        to: None,
        expected_id: None,
    };
    match state.queue_edit(req).await {
        Ok(value) => json_reply(StatusCode::OK, value),
        Err(err) => error_response(&err),
    }
}

async fn queue_remove_index(State(state): State<AppState>, Path(index): Path<usize>) -> Response {
    let req = QueueEditRequest {
        op: "remove".to_string(),
        index: Some(index),
        from: None,
        to: None,
        expected_id: None,
    };
    match state.queue_edit(req).await {
        Ok(value) => json_reply(StatusCode::OK, value),
        Err(err) => error_response(&err),
    }
}

#[derive(Debug, Deserialize)]
pub struct RateBody {
    /// -1 dislike, 0 neutral, 1 like.
    pub value: i8,
    #[serde(default)]
    pub skip_on_dislike: Option<bool>,
}

async fn rate(State(state): State<AppState>, Json(body): Json<RateBody>) -> Response {
    match state
        .rate(body.value, body.skip_on_dislike.unwrap_or(false))
        .await
    {
        Ok(value) => json_reply(StatusCode::OK, value),
        Err(err) => error_response(&err),
    }
}

#[derive(Debug, Deserialize)]
pub struct LibraryAddBody {
    #[serde(alias = "cid", default)]
    pub id: Option<String>,
}

async fn library_add(State(state): State<AppState>, Json(body): Json<LibraryAddBody>) -> Response {
    match state.library_add(body.id).await {
        Ok(value) => json_reply(StatusCode::OK, value),
        Err(err) => error_response(&err),
    }
}

#[derive(Debug, Deserialize)]
pub struct PlaylistAddBody {
    pub playlist: String,
    #[serde(alias = "cid", default)]
    pub id: Option<String>,
}

async fn playlist_add(
    State(state): State<AppState>,
    Json(body): Json<PlaylistAddBody>,
) -> Response {
    match state.playlist_add(body.playlist, body.id).await {
        Ok(value) => json_reply(StatusCode::OK, value),
        Err(err) => error_response(&err),
    }
}

#[derive(Debug, Deserialize)]
pub struct SearchQuery {
    pub q: String,
    #[serde(default)]
    pub types: Option<String>,
    #[serde(default)]
    pub limit: Option<usize>,
}

async fn search(State(state): State<AppState>, Query(q): Query<SearchQuery>) -> Response {
    let lim = q.limit.map(|l| l.clamp(1, 25));
    match state.search(&q.q, q.types.as_deref(), lim).await {
        Ok(value) => json_reply(StatusCode::OK, value),
        Err(err) => error_response(&err),
    }
}

async fn voice_webhook(
    State(state): State<AppState>,
    Json(req): Json<crate::voice::VoiceRequest>,
) -> Json<crate::voice::VoiceResponse> {
    Json(crate::voice::handle_voice(&state, req).await)
}

// ----------------------------------------------------------------- helpers

fn json_reply(status: StatusCode, value: Value) -> Response {
    let mut res = Json(value).into_response();
    *res.status_mut() = status;
    res
}

fn error_response(err: &TonearmError) -> Response {
    match err {
        TonearmError::BadRef(msg) => json_reply(
            StatusCode::BAD_REQUEST,
            json!({"error": "bad_ref", "message": msg}),
        ),

        TonearmError::NotAuthorized => {
            json_reply(StatusCode::UNAUTHORIZED, json!({"error": "not_authorized"}))
        }
        TonearmError::NotFound => json_reply(StatusCode::NOT_FOUND, json!({"error": "not_found"})),
        TonearmError::PreviewOnly(msg) => json_reply(
            StatusCode::SERVICE_UNAVAILABLE,
            json!({"ok": false, "error": msg, "code": "preview_only"}),
        ),
        TonearmError::StorefrontMismatch(msg) => json_reply(
            StatusCode::SERVICE_UNAVAILABLE,
            json!({"ok": false, "error": msg, "code": "storefront_mismatch"}),
        ),
        TonearmError::PlaybackFailed(msg) => json_reply(
            StatusCode::SERVICE_UNAVAILABLE,
            json!({"ok": false, "error": msg, "code": "playback_failed"}),
        ),
        TonearmError::Conflict(msg) => json_reply(
            StatusCode::CONFLICT,
            json!({"error": "conflict", "message": msg}),
        ),
        TonearmError::Other(msg) => json_reply(
            StatusCode::BAD_GATEWAY,
            json!({"error": "upstream", "message": msg}),
        ),
    }
}

fn unauthorized() -> Response {
    let mut res = Response::new(Body::from(r#"{"error":"unauthorized"}"#));
    *res.status_mut() = StatusCode::UNAUTHORIZED;
    res.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    res
}
