//! MusicKit service layer: the state machine sitting between the HTTP hub,
//! the headless Chrome tab (CDP) and the MP3 bus.
//!
//! [`MusicKitService`] owns the play lock, the generation counter that
//! invalidates stale timers, the in-memory [`HubState`] snapshot and the
//! watchdog that keeps an idle hub from burning CPU for nobody.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::broadcast;
use tokio::task::JoinHandle;

use crate::audio::{FlacBus, Mp3Bus, set_monitor_mute};
use crate::cdp::CdpClient;
use crate::config::Config;
use crate::facet::PlayFacets;
use crate::refs::SemanticRef;
use crate::supervisor::ChromeSupervisor;

/// The MusicKit runtime injected into the Music tab. The supervisor reads the
/// same file from disk at startup (`SupervisorConfig::musickit_js`).
pub const RUNTIME_JS: &str = include_str!("../js/musickit_runtime.js");

/// How often the watchdog ticks.
const WATCHDOG_TICK: Duration = Duration::from_secs(5);

/// Player states after which no more audio will ever arrive
/// (paused=3, stopped=4, ended=5, completed=10).
const TERMINAL_STATES: [i64; 4] = [3, 4, 5, 10];

/// Failure classification shared with the HTTP layer.
#[derive(Debug, thiserror::Error)]
pub enum TonearmError {
    #[error("bad request: {0}")]
    BadRef(String),
    #[error("not authorized")]
    NotAuthorized,
    #[error("not found")]
    NotFound,
    #[error("preview only: {0}")]
    PreviewOnly(String),
    #[error("storefront mismatch: {0}")]
    StorefrontMismatch(String),
    #[error("playback failed: {0}")]
    PlaybackFailed(String),
    #[error("conflict: {0}")]
    Conflict(String),
    #[error("{0}")]
    Other(String),
}

/// `POST /v1/play` body. At most one of `ref` / `url` / `id` is meaningful;
/// they are merged into the params object handed to the JS runtime.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct PlayRequest {
    /// Semantic ref, e.g. `mix:essentials`, `station:artist:<name>`.
    #[serde(rename = "ref", alias = "ref_str", default)]
    pub ref_str: Option<String>,
    /// Free-text search query.
    #[serde(default)]
    pub query: Option<String>,
    /// Optional search kind (`song`, `album`, `playlist`, `artist`, `library`).
    #[serde(default)]
    pub kind: Option<String>,
    /// Optional shuffle toggle.
    #[serde(default)]
    pub shuffle: bool,
    /// Optional version hint (`acoustic`, `live`, `remix`, `instrumental`).
    #[serde(default)]
    pub version: Option<String>,
    /// Resume current queue or play favorites when query/ref is empty.
    #[serde(default)]
    pub resume_or_fav: bool,
    /// Direct Apple Music URL.
    #[serde(default)]
    pub url: Option<String>,
    /// Bare catalog/library id.
    #[serde(default)]
    pub id: Option<String>,
    /// Canonical EN search candidates (voice compositional facets).
    #[serde(default)]
    pub queries: Vec<String>,
    /// Compositional facets extracted from the voice query.
    #[serde(default)]
    pub facets: Option<PlayFacets>,
}

/// `POST /v1/play` success body.
#[derive(Debug, Clone, Serialize)]
pub struct PlayResponse {
    pub ok: bool,
    pub label: Option<String>,
    pub now: Value,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub is_live: bool,
    pub cut_seq: u64,
    pub stream_url: String,
    pub flac_cut_seq: u64,
    pub flac_stream_url: String,
}

/// `POST /v1/control` body.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ControlRequest {
    /// pause | resume | stop | next | prev | seek0 | seek | shuffle | repeat | autoplay | state | love | dislike | unrate | sleep_timer
    #[serde(default)]
    pub action: String,
    /// sleep_timer: minutes of sleep (0 or absent cancels).
    #[serde(default)]
    pub minutes: Option<u32>,
    /// seek: absolute position in seconds.
    #[serde(default)]
    pub position: Option<f64>,
    /// seek: relative delta in seconds.
    #[serde(default)]
    pub delta: Option<f64>,
    /// shuffle / repeat / autoplay value (`on`, `off`, `toggle`, `one`, `all`, `none`).
    #[serde(default)]
    pub value: Option<String>,
}

/// `PATCH /v1/queue` body (`remove`, `move`, `clear`).
#[derive(Debug, Clone, Deserialize)]
pub struct QueueEditRequest {
    pub op: String,
    #[serde(default)]
    pub index: Option<usize>,
    #[serde(default)]
    pub from: Option<usize>,
    #[serde(default)]
    pub to: Option<usize>,
    #[serde(default, alias = "expectedId")]
    pub expected_id: Option<String>,
}

impl QueueEditRequest {
    pub fn validate(&self) -> Result<Value, TonearmError> {
        let op = self.op.trim().to_lowercase();
        match op.as_str() {
            "remove" => {
                let index = self.index.ok_or_else(|| {
                    TonearmError::BadRef("queue remove requires index".to_string())
                })?;
                let mut obj = json!({ "op": "remove", "index": index });
                if let Some(eid) = self
                    .expected_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    obj["expectedId"] = json!(eid);
                }
                Ok(obj)
            }
            "move" => {
                let from = self.from.ok_or_else(|| {
                    TonearmError::BadRef("queue move requires from and to".to_string())
                })?;
                let to = self.to.ok_or_else(|| {
                    TonearmError::BadRef("queue move requires from and to".to_string())
                })?;
                let mut obj = json!({ "op": "move", "from": from, "to": to });
                if let Some(eid) = self
                    .expected_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    obj["expectedId"] = json!(eid);
                }
                Ok(obj)
            }
            "clear" => Ok(json!({ "op": "clear" })),
            other => Err(TonearmError::BadRef(format!("unknown queue op: {other}"))),
        }
    }
}

/// In-memory hub snapshot; [`MusicKitService::snapshot_state`] hands it out
/// without touching CDP.
#[derive(Debug, Clone, Default, Serialize)]
pub struct HubState {
    pub active: bool,
    pub playing: bool,
    pub paused_by: Option<String>,
    pub label: Option<String>,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub is_live: bool,
    pub cut_seq: u64,
    pub stream_url: Option<String>,
    pub flac_cut_seq: u64,
    pub flac_stream_url: Option<String>,
    pub clients: usize,
    pub updated_unix: i64,
}

/// Arc-shared hub state. `play_gen` and `status` sit behind `Arc` so the
/// spawned sleep-timer and watchdog tasks can reach them through `&self`.
pub struct MusicKitService {
    config: Config,
    supervisor: Arc<ChromeSupervisor>,
    cdp: Arc<CdpClient>,
    bus: Arc<Mp3Bus>,
    flac_bus: Arc<FlacBus>,
    play_lock: Arc<tokio::sync::Mutex<()>>,
    /// Bumped by every player-facing action; stale timers compare against it.
    play_gen: Arc<AtomicU64>,
    status: Arc<std::sync::RwLock<HubState>>,
    events_tx: broadcast::Sender<Value>,
    sleep_timer: tokio::sync::Mutex<Option<JoinHandle<()>>>,
}

impl MusicKitService {
    pub fn new(config: Config, supervisor: Arc<ChromeSupervisor>) -> Self {
        let (events_tx, _) = broadcast::channel(256);
        let bus = supervisor.bus().clone();
        let flac_bus = supervisor.flac_bus().clone();
        let cdp = Arc::new(supervisor.cdp().clone());
        Self {
            config,
            supervisor,
            cdp,
            bus,
            flac_bus,
            play_lock: Arc::new(tokio::sync::Mutex::new(())),
            play_gen: Arc::new(AtomicU64::new(0)),
            status: Arc::new(std::sync::RwLock::new(HubState::default())),
            events_tx,
            sleep_timer: tokio::sync::Mutex::new(None),
        }
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    pub fn cdp(&self) -> &CdpClient {
        &self.cdp
    }

    pub fn bus(&self) -> &Arc<Mp3Bus> {
        &self.bus
    }

    pub fn flac_bus(&self) -> &Arc<FlacBus> {
        &self.flac_bus
    }

    /// Combined live-stream clients across the MP3 and FLAC buses.
    pub fn active_stream_clients(&self) -> usize {
        self.bus.active_clients() + self.flac_bus.active_clients()
    }

    /// Session health reported by the supervisor (storefront / preview state).
    pub fn session_health(&self) -> crate::session::SessionHealth {
        self.supervisor.session_health()
    }

    /// The shared play lock (also handed to the nightly Chrome restart).
    pub fn play_lock(&self) -> Arc<tokio::sync::Mutex<()>> {
        Arc::clone(&self.play_lock)
    }

    pub fn subscribe_events(&self) -> broadcast::Receiver<Value> {
        self.events_tx.subscribe()
    }

    /// Absolute URL clients should attach to for live audio.
    pub fn stream_url(&self) -> String {
        format!("{}/live.mp3", self.config.stream_base_url())
    }

    /// Stream URL pinned to `cut_seq`. Never embeds the admin `api_token`;
    /// only appends the dedicated read-only `stream_token` when configured.
    pub fn stream_url_at(&self, cut_seq: u64) -> String {
        let base = self.stream_url();
        match self
            .config
            .stream_token
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
        {
            Some(tok) => format!("{base}?from={cut_seq}&token={tok}"),
            None => format!("{base}?from={cut_seq}"),
        }
    }

    /// Absolute URL clients should attach to for the FLAC live stream.
    pub fn flac_stream_url(&self) -> String {
        format!("{}/live.flac", self.config.stream_base_url())
    }

    /// FLAC stream URL pinned to `flac_cut_seq`. Same token rule as
    /// `stream_url_at`: only the dedicated read-only `stream_token`, never
    /// the admin `api_token`.
    pub fn flac_stream_url_at(&self, flac_cut_seq: u64) -> String {
        let base = self.flac_stream_url();
        match self
            .config
            .stream_token
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
        {
            Some(tok) => format!("{base}?from={flac_cut_seq}&token={tok}"),
            None => format!("{base}?from={flac_cut_seq}"),
        }
    }

    /// Instant in-memory snapshot — no CDP round-trip.
    pub fn snapshot_state(&self) -> HubState {
        let mut st = self
            .status
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        st.clients = self.active_stream_clients();
        st
    }

    // ---------------------------------------------------------------- play

    /// Validates the semantic ref, then drives `window.__tonearm.play`.
    ///
    /// The sink monitor is muted before the eval so navigation churn is not
    /// broadcast; on success the bus is cut, the monitor unmuted and the hub
    /// state updated. `not_found` / `not_authorized` leave the previous track
    /// (and its state) untouched.
    pub async fn play(&self, req: PlayRequest) -> Result<PlayResponse, TonearmError> {
        let label = match req.ref_str.as_deref().map(str::trim) {
            Some(r) if !r.is_empty() => Some(
                SemanticRef::parse(r)
                    .map_err(|e| TonearmError::BadRef(e.to_string()))?
                    .canonical(),
            ),
            _ => None,
        };

        let _guard = self.play_lock.lock().await;
        let play_gen_id = self.play_gen.fetch_add(1, Ordering::SeqCst) + 1;
        self.supervisor
            .ensure_started()
            .await
            .map_err(|e| TonearmError::Other(format!("pipeline: {e}")))?;

        // Mute the monitor *before* the eval: whatever Chrome does while it
        // navigates must not reach the stream.
        set_monitor_mute(&self.config.pulse_sink, true);

        let mut params = json!({});
        if let Some(label) = &label {
            params["ref"] = json!(label);
        }
        if let Some(q) = req
            .query
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            params["query"] = json!(q);
        }
        if let Some(k) = req.kind.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            params["kind"] = json!(k);
        }
        if req.shuffle {
            params["shuffle"] = json!(true);
        }
        if let Some(v) = req
            .version
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            params["version"] = json!(v);
        }
        if req.resume_or_fav {
            params["resumeOrFav"] = json!(true);
        }
        if let Some(url) = req.url.as_deref().map(str::trim).filter(|u| !u.is_empty()) {
            params["url"] = json!(url);
        }
        if let Some(id) = req.id.as_deref().map(str::trim).filter(|i| !i.is_empty()) {
            params["id"] = json!(id);
        }
        if !req.queries.is_empty() {
            params["queries"] = json!(req.queries);
        }
        if let Some(ref f) = req.facets {
            params["facets"] = json!(f);
        }

        let value = match self
            .eval(
                &format!("window.__tonearm.play({params})"),
                Duration::from_secs(30),
            )
            .await
        {
            Ok(v) => v,
            Err(err) => {
                self.restore_mute();
                return Err(err);
            }
        };

        if value.get("ok").and_then(Value::as_bool) != Some(true) {
            let code = value
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("error");
            let detail = error_detail(&value, code);
            self.restore_mute();
            return match code {
                "not_found" | "notfound" => Err(TonearmError::NotFound),
                "not_authorized" | "notauthorized" | "unauthorized" => {
                    Err(TonearmError::NotAuthorized)
                }
                "preview_only" => {
                    // Only latch unhealthy when the page itself reports
                    // preview-only, never for a single short preview track.
                    let session_preview = value
                        .get("detail")
                        .and_then(|d| d.get("sessionPreviewOnly"))
                        .and_then(Value::as_bool)
                        == Some(true);
                    if session_preview {
                        self.supervisor.mark_session_unhealthy(true, detail.clone());
                    }
                    Err(TonearmError::PreviewOnly(detail))
                }
                "storefront_mismatch" => {
                    self.supervisor
                        .mark_session_unhealthy(false, detail.clone());
                    Err(TonearmError::StorefrontMismatch(detail))
                }
                "playback_failed" => Err(TonearmError::PlaybackFailed(detail)),
                other => Err(TonearmError::Other(other.to_string())),
            };
        }

        // Success: cut the bus so clients resync at the discontinuity, then
        // unmute and publish the new state. A successful full playback also
        // proves the session is healthy — transient boot failures self-heal.
        let cut_seq = self.bus.mark_cut();
        let flac_cut_seq = self.flac_bus.mark_cut();
        set_monitor_mute(&self.config.pulse_sink, false);
        self.supervisor.mark_session_healthy();

        let title = json_str(&value, "title");
        let artist = json_str(&value, "artist");
        let is_live = value
            .get("isLive")
            .or_else(|| value.get("is_live"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let now = value.get("now").cloned().unwrap_or(Value::Null);
        let stream_url = self.stream_url_at(cut_seq);
        let flac_stream_url = self.flac_stream_url_at(flac_cut_seq);

        {
            let mut st = self
                .status
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            st.active = true;
            st.playing = true;
            st.paused_by = None;
            st.label = label.clone();
            st.title = title.clone();
            st.artist = artist.clone();
            st.is_live = is_live;
            st.cut_seq = cut_seq;
            st.stream_url = Some(stream_url.clone());
            st.flac_cut_seq = flac_cut_seq;
            st.flac_stream_url = Some(flac_stream_url.clone());
            st.updated_unix = now_unix();
        }
        let _ = self.events_tx.send(json!({
            "type": "state",
            "source": "play",
            "gen": play_gen_id,
            "state": self.snapshot_state(),
        }));

        Ok(PlayResponse {
            ok: true,
            label,
            now,
            title,
            artist,
            is_live,
            cut_seq,
            stream_url,
            flac_cut_seq,
            flac_stream_url,
        })
    }

    // ------------------------------------------------------------- control

    /// Drives `window.__tonearm.control`.
    ///
    /// pause/stop tear the local state down *first* (gen bump, sleep-timer
    /// cancel, monitor mute, stream close) and only then ask Chrome, so a
    /// late sleep timer or a dead capture can never resurrect the hub.
    pub async fn control(&self, req: ControlRequest) -> Result<Value, TonearmError> {
        let action = req.action.trim().to_ascii_lowercase();
        match action.as_str() {
            "pause" | "stop" => {
                let stopped = action == "stop";
                let play_gen_id = self.play_gen.fetch_add(1, Ordering::SeqCst) + 1;
                self.cancel_sleep_timer().await;
                set_monitor_mute(&self.config.pulse_sink, true);
                self.bus.close_streams();
                self.flac_bus.close_streams();
                let _guard = self.play_lock.lock().await;
                {
                    let mut st = self
                        .status
                        .write()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    st.playing = false;
                    st.paused_by = Some(action.clone());
                    if stopped {
                        st.active = false;
                        st.stream_url = None;
                        st.flac_stream_url = None;
                    }
                    st.updated_unix = now_unix();
                }
                let _ = self.events_tx.send(json!({
                    "type": "state",
                    "source": "control",
                    "gen": play_gen_id,
                    "state": self.snapshot_state(),
                }));
                match self.call_control(&action, &req).await {
                    Ok(value) => Ok(value),
                    Err(err) => {
                        tracing::warn!(error = %err, "local {action} applied, CDP control failed");
                        Ok(json!({
                            "ok": true,
                            "action": action,
                            "cdp_error": err.to_string(),
                        }))
                    }
                }
            }
            "sleep_timer" => {
                let minutes = req.minutes.unwrap_or(0).min(24 * 60);
                let mut timer = self.sleep_timer.lock().await;
                if let Some(handle) = timer.take() {
                    handle.abort();
                }
                if minutes == 0 {
                    return Ok(json!({
                        "ok": true,
                        "action": "sleep_timer",
                        "sleeping": false,
                    }));
                }
                let armed_gen = self.play_gen.load(Ordering::SeqCst);
                let sink = self.config.pulse_sink.clone();
                let bus = Arc::clone(&self.bus);
                let status = Arc::clone(&self.status);
                let events_tx = self.events_tx.clone();
                let play_gen = Arc::clone(&self.play_gen);
                let play_lock = Arc::clone(&self.play_lock);
                let cdp = Arc::clone(&self.cdp);
                let flac_bus = Arc::clone(&self.flac_bus);
                let handle = tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_secs(u64::from(minutes) * 60)).await;
                    let _guard = play_lock.lock().await;
                    if play_gen.load(Ordering::SeqCst) != armed_gen {
                        return;
                    }
                    set_monitor_mute(&sink, true);
                    bus.close_streams();
                    flac_bus.close_streams();
                    let _ = cdp
                        .eval_json(
                            r#"window.__tonearm.control("pause", {})"#,
                            Duration::from_secs(10),
                        )
                        .await;
                    let snapshot = {
                        let mut st = status
                            .write()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        st.playing = false;
                        st.paused_by = Some("sleep_timer".to_string());
                        st.updated_unix = now_unix();
                        st.clone()
                    };
                    tracing::info!(minutes, "sleep timer fired, pausing");
                    let _ = events_tx.send(json!({
                        "type": "state",
                        "source": "sleep_timer",
                        "state": snapshot,
                    }));
                });
                *timer = Some(handle);
                Ok(json!({
                    "ok": true,
                    "action": "sleep_timer",
                    "sleeping": true,
                    "minutes": minutes,
                }))
            }
            "resume" | "next" | "prev" | "seek0" | "seek" => {
                let play_gen_id = self.play_gen.fetch_add(1, Ordering::SeqCst) + 1;
                let _guard = self.play_lock.lock().await;
                self.supervisor
                    .ensure_started()
                    .await
                    .map_err(|e| TonearmError::Other(format!("pipeline: {e}")))?;
                set_monitor_mute(&self.config.pulse_sink, false);
                let value = match self.call_control(&action, &req).await {
                    Ok(v) => v,
                    Err(err) => {
                        self.restore_mute();
                        return Err(err);
                    }
                };
                {
                    let mut st = self
                        .status
                        .write()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    st.active = true;
                    st.playing = true;
                    st.paused_by = None;
                    st.cut_seq = self.bus.current_cut();
                    st.flac_cut_seq = self.flac_bus.current_cut();
                    if let Some(t) = json_str(&value, "title") {
                        st.title = Some(t);
                    }
                    if let Some(a) = json_str(&value, "artist") {
                        st.artist = Some(a);
                    }
                    if let Some(l) = json_str(&value, "label") {
                        st.label = Some(l);
                    }
                    st.updated_unix = now_unix();
                }
                let _ = self.events_tx.send(json!({
                    "type": "state",
                    "source": "control",
                    "gen": play_gen_id,
                    "state": self.snapshot_state(),
                }));
                Ok(value)
            }
            "shuffle" | "repeat" | "autoplay" | "state" => {
                self.supervisor
                    .ensure_started()
                    .await
                    .map_err(|e| TonearmError::Other(format!("pipeline: {e}")))?;
                let value = self.call_control(&action, &req).await?;
                Ok(value)
            }
            "love" => self.rate(1, true).await,
            "dislike" => self.rate(-1, true).await,
            "unrate" => self.rate(0, false).await,
            other => Err(TonearmError::BadRef(format!("unknown action: {other}"))),
        }
    }

    /// Background resume used by `/live.mp3` when a client re-attaches after
    /// a watchdog pause.
    pub async fn resume(&self) {
        let _guard = self.play_lock.lock().await;
        self.play_gen.fetch_add(1, Ordering::SeqCst);
        if let Err(err) = self.supervisor.ensure_started().await {
            tracing::warn!(error = %err, "watchdog resume: pipeline not ready");
            return;
        }
        set_monitor_mute(&self.config.pulse_sink, false);
        let req = ControlRequest {
            action: "resume".to_string(),
            ..Default::default()
        };
        match self.call_control("resume", &req).await {
            Ok(_) => {
                {
                    let mut st = self
                        .status
                        .write()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    st.active = true;
                    st.playing = true;
                    st.paused_by = None;
                    st.updated_unix = now_unix();
                }
                let _ = self.events_tx.send(json!({
                    "type": "state",
                    "source": "resume",
                    "state": self.snapshot_state(),
                }));
            }
            Err(err) => {
                tracing::warn!(error = %err, "watchdog resume: CDP control failed");
                self.restore_mute();
            }
        }
    }

    /// Final teardown driven by `main` after the HTTP server stopped: cancel
    /// the sleep timer, stop playback, close client streams. The Chrome and
    /// Pulse teardown itself is `ChromeSupervisor::shutdown`.
    pub async fn shutdown(&self) {
        self.play_gen.fetch_add(1, Ordering::SeqCst);
        self.cancel_sleep_timer().await;
        set_monitor_mute(&self.config.pulse_sink, true);
        self.bus.close_streams();
        self.flac_bus.close_streams();
        {
            let mut st = self
                .status
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            st.active = false;
            st.playing = false;
            st.paused_by = Some("shutdown".to_string());
            st.updated_unix = now_unix();
        }
        let _ = self.events_tx.send(json!({
            "type": "state",
            "source": "shutdown",
            "state": self.snapshot_state(),
        }));
    }

    // -------------------------------------------------------- media queries

    pub async fn browse(&self, category: &str) -> Result<Value, TonearmError> {
        // P2: parametric categories (curator:<kind>:<id>, radio-show:<id>,
        // episodes:<id>) are validated here so the CDP eval only ever sees a
        // canonical, explicitly-validated category string.
        let canonical = crate::refs::BrowseCategory::parse(category)
            .map_err(|e| TonearmError::BadRef(e.to_string()))?
            .canonical();
        let cat = serde_json::to_string(&canonical).unwrap_or_else(|_| "\"\"".to_string());
        self.eval(
            &format!("window.__tonearm.browse({cat})"),
            Duration::from_secs(20),
        )
        .await
    }

    pub async fn queue(&self, limit: usize) -> Result<Value, TonearmError> {
        self.eval(
            &format!("window.__tonearm.queue({limit})"),
            Duration::from_secs(10),
        )
        .await
    }

    pub async fn queue_add(&self, body: Value) -> Result<Value, TonearmError> {
        self.eval(
            &format!("window.__tonearm.queueAdd({body})"),
            Duration::from_secs(10),
        )
        .await
    }

    pub async fn queue_edit(&self, req: QueueEditRequest) -> Result<Value, TonearmError> {
        let payload = req.validate()?;
        let _guard = self.play_lock.lock().await;
        let value = self
            .eval(
                &format!("window.__tonearm.queueEdit({payload})"),
                Duration::from_secs(10),
            )
            .await?;
        if value.get("ok").and_then(Value::as_bool) == Some(false) {
            let err = value
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("queue_edit_failed");
            match err {
                "queue_conflict" => return Err(TonearmError::Conflict(err.to_string())),
                "musickit_not_ready" => {
                    return Err(TonearmError::PlaybackFailed(err.to_string()));
                }
                "queue_edit_unsupported" | "position_unknown" | "queue_move_failed" => {
                    return Err(TonearmError::Other(err.to_string()));
                }
                "index_out_of_range"
                | "cannot_remove_current_item"
                | "cannot_move_current_item"
                | "cannot_modify_history_item"
                | "invalid_queue_op" => return Err(TonearmError::BadRef(err.to_string())),
                _ => return Err(TonearmError::Other(err.to_string())),
            }
        }
        Ok(value)
    }

    pub async fn rate(&self, value: i8, skip_on_dislike: bool) -> Result<Value, TonearmError> {
        self.eval(
            &format!("window.__tonearm.rate({value}, {skip_on_dislike})"),
            Duration::from_secs(10),
        )
        .await
    }

    pub async fn library_add(&self, cid: Option<String>) -> Result<Value, TonearmError> {
        let id = cid.as_deref().map(str::trim).filter(|s| !s.is_empty());
        let id_js = serde_json::to_string(&id).unwrap_or_else(|_| "null".to_string());
        self.eval(
            &format!("window.__tonearm.libraryAdd({id_js})"),
            Duration::from_secs(10),
        )
        .await
    }

    pub async fn playlist_add(
        &self,
        playlist: String,
        cid: Option<String>,
    ) -> Result<Value, TonearmError> {
        let id = cid.as_deref().map(str::trim).filter(|s| !s.is_empty());
        let pl_js = serde_json::to_string(&playlist).unwrap_or_else(|_| "\"\"".to_string());
        let id_js = serde_json::to_string(&id).unwrap_or_else(|_| "null".to_string());
        self.eval(
            &format!("window.__tonearm.playlistAdd({pl_js}, {id_js})"),
            Duration::from_secs(10),
        )
        .await
    }

    pub async fn search(
        &self,
        q: &str,
        types: Option<&str>,
        limit: Option<usize>,
    ) -> Result<Value, TonearmError> {
        let types = types.map(str::trim).filter(|s| !s.is_empty());
        let q_js = serde_json::to_string(q).unwrap_or_else(|_| "\"\"".to_string());
        let t_js = serde_json::to_string(&types).unwrap_or_else(|_| "null".to_string());
        let l_js = serde_json::to_string(&limit).unwrap_or_else(|_| "null".to_string());
        self.eval(
            &format!("window.__tonearm.search({q_js}, {t_js}, {l_js})"),
            Duration::from_secs(20),
        )
        .await
    }

    // ------------------------------------------------------------- watchdog

    /// Every [`WATCHDOG_TICK`]:
    /// - active+playing with zero stream clients for longer than
    ///   `idle_pause_secs` -> pause (`paused_by = "watchdog"`);
    /// - active+playing with clients attached -> poll the player and, on two
    ///   consecutive terminal states, close the streams and go inactive.
    pub fn spawn_watchdog(this: Arc<Self>) -> JoinHandle<()> {
        tokio::spawn(async move {
            let mut idle_since: Option<Instant> = None;
            let mut terminal_streak: u32 = 0;
            let mut tick = tokio::time::interval(WATCHDOG_TICK);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tick.tick().await;
                let snapshot = this.snapshot_state();
                if !snapshot.active || !snapshot.playing {
                    idle_since = None;
                    terminal_streak = 0;
                    continue;
                }
                if this.active_stream_clients() == 0 {
                    terminal_streak = 0;
                    let since = *idle_since.get_or_insert_with(Instant::now);
                    if since.elapsed() >= Duration::from_secs(this.config.idle_pause_secs) {
                        tracing::info!(
                            idle_secs = this.config.idle_pause_secs,
                            "watchdog: no stream clients, pausing"
                        );
                        this.watchdog_pause().await;
                        idle_since = None;
                    }
                    continue;
                }
                idle_since = None;

                // Clients are attached: verify the player really still plays.
                let Ok(value) = this
                    .cdp
                    .eval_json(
                        "window.__tonearm.state ? window.__tonearm.state() : null",
                        Duration::from_secs(5),
                    )
                    .await
                else {
                    continue;
                };
                let state = value.get("state").and_then(Value::as_i64).unwrap_or(1);
                if TERMINAL_STATES.contains(&state) {
                    terminal_streak += 1;
                    if terminal_streak >= 2 {
                        tracing::info!(state, "watchdog: terminal player state, closing streams");
                        this.watchdog_terminal(state).await;
                        terminal_streak = 0;
                    }
                } else {
                    terminal_streak = 0;
                }
            }
        })
    }

    // --------------------------------------------------------------- helpers

    async fn eval(&self, expression: &str, timeout: Duration) -> Result<Value, TonearmError> {
        self.cdp
            .ensure_runtime(RUNTIME_JS)
            .await
            .map_err(|e| TonearmError::Other(format!("cdp runtime: {e}")))?;
        self.cdp
            .eval_json(expression, timeout)
            .await
            .map_err(|e| TonearmError::Other(format!("cdp: {e}")))
    }

    async fn call_control(
        &self,
        action: &str,
        req: &ControlRequest,
    ) -> Result<Value, TonearmError> {
        let mut params = json!({});
        if let Some(minutes) = req.minutes {
            params["minutes"] = json!(minutes);
        }
        if let Some(position) = req.position {
            params["position"] = json!(position);
        }
        if let Some(delta) = req.delta {
            params["delta"] = json!(delta);
        }
        if let Some(ref val) = req.value {
            params["value"] = json!(val);
            params["mode"] = json!(val);
        }
        let act_json = serde_json::to_string(action).unwrap_or_else(|_| "\"state\"".to_string());
        self.eval(
            &format!("window.__tonearm.control({act_json}, {params})"),
            Duration::from_secs(15),
        )
        .await
    }

    async fn cancel_sleep_timer(&self) {
        let mut timer = self.sleep_timer.lock().await;
        if let Some(handle) = timer.take() {
            handle.abort();
        }
    }

    /// Unmute only while something is actually playing; a paused hub stays
    /// silent.
    fn restore_mute(&self) {
        let playing = self.status.read().map(|st| st.playing).unwrap_or(false);
        set_monitor_mute(&self.config.pulse_sink, !playing);
    }

    async fn watchdog_pause(&self) {
        let _guard = self.play_lock.lock().await;
        if self.active_stream_clients() > 0 {
            return;
        }
        self.play_gen.fetch_add(1, Ordering::SeqCst);
        self.cancel_sleep_timer().await;
        set_monitor_mute(&self.config.pulse_sink, true);
        self.bus.close_streams();
        self.flac_bus.close_streams();
        let req = ControlRequest {
            action: "pause".to_string(),
            ..Default::default()
        };
        let _ = self.call_control("pause", &req).await;
        {
            let mut st = self
                .status
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            st.playing = false;
            st.paused_by = Some("watchdog".to_string());
            st.updated_unix = now_unix();
        }
        let _ = self.events_tx.send(json!({
            "type": "state",
            "source": "watchdog",
            "state": self.snapshot_state(),
        }));
    }

    async fn watchdog_terminal(&self, state: i64) {
        self.play_gen.fetch_add(1, Ordering::SeqCst);
        self.cancel_sleep_timer().await;
        set_monitor_mute(&self.config.pulse_sink, true);
        self.bus.close_streams();
        self.flac_bus.close_streams();
        {
            let mut st = self
                .status
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            st.playing = false;
            st.active = false;
            st.paused_by = Some(format!("terminal:{state}"));
            st.stream_url = None;
            st.flac_stream_url = None;
            st.updated_unix = now_unix();
        }
        let _ = self.events_tx.send(json!({
            "type": "state",
            "source": "watchdog",
            "state": self.snapshot_state(),
        }));
    }
}

fn json_str(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_string)
}

fn now_unix() -> i64 {
    jiff::Timestamp::now().as_second()
}

/// Extract a JS error `detail` safely: a string detail passes through, any
/// other JSON value (object/array/number/bool) is serialized compactly, and a
/// missing/unusable detail falls back to the error code itself.
fn error_detail(value: &Value, code: &str) -> String {
    match value.get("detail") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Object(_) | Value::Array(_) | Value::Number(_) | Value::Bool(_)) => {
            serde_json::to_string(&value["detail"]).unwrap_or_else(|_| code.to_string())
        }
        _ => code.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_detail_handles_string_and_object() {
        let s = json!({ "error": "preview_only", "detail": "plain detail" });
        assert_eq!(error_detail(&s, "preview_only"), "plain detail");

        let obj = json!({
            "error": "preview_only",
            "detail": {
                "storefront": "tr",
                "pageUrl": "https://music.apple.com/tr/search",
                "duration": 30,
                "catalogDurationMs": 220000
            }
        });
        let d = error_detail(&obj, "preview_only");
        assert!(d.contains("\"storefront\":\"tr\""), "got: {d}");
        assert!(d.contains("\"catalogDurationMs\":220000"), "got: {d}");

        let missing = json!({ "error": "playback_failed" });
        assert_eq!(error_detail(&missing, "fallback_code"), "fallback_code");
    }

    #[test]
    fn queue_edit_remove_requires_index() {
        let req = QueueEditRequest {
            op: "remove".into(),
            index: None,
            from: None,
            to: None,
            expected_id: None,
        };
        assert!(matches!(req.validate(), Err(TonearmError::BadRef(_))));
    }

    #[test]
    fn queue_edit_move_requires_from_and_to() {
        let req = QueueEditRequest {
            op: "move".into(),
            index: None,
            from: Some(1),
            to: None,
            expected_id: None,
        };
        assert!(matches!(req.validate(), Err(TonearmError::BadRef(_))));
        let req = QueueEditRequest {
            op: "move".into(),
            index: None,
            from: None,
            to: Some(2),
            expected_id: None,
        };
        assert!(matches!(req.validate(), Err(TonearmError::BadRef(_))));
    }

    #[test]
    fn queue_edit_unknown_op_rejected() {
        let req = QueueEditRequest {
            op: "shuffle".into(),
            index: None,
            from: None,
            to: None,
            expected_id: None,
        };
        assert!(matches!(req.validate(), Err(TonearmError::BadRef(_))));
    }

    #[test]
    fn queue_edit_expected_id_serializes() {
        let req = QueueEditRequest {
            op: "remove".into(),
            index: Some(2),
            from: None,
            to: None,
            expected_id: Some("123".into()),
        };
        assert_eq!(
            req.validate().unwrap(),
            json!({ "op": "remove", "index": 2, "expectedId": "123" })
        );
        let req = QueueEditRequest {
            op: "move".into(),
            index: None,
            from: Some(0),
            to: Some(2),
            expected_id: Some("123".into()),
        };
        assert_eq!(
            req.validate().unwrap(),
            json!({ "op": "move", "from": 0, "to": 2, "expectedId": "123" })
        );
    }

    #[test]
    fn queue_edit_valid_ops() {
        let req = QueueEditRequest {
            op: " REMOVE ".into(),
            index: Some(3),
            from: None,
            to: None,
            expected_id: None,
        };
        assert_eq!(
            req.validate().unwrap(),
            json!({ "op": "remove", "index": 3 })
        );
        let req = QueueEditRequest {
            op: "move".into(),
            index: None,
            from: Some(0),
            to: Some(2),
            expected_id: None,
        };
        assert_eq!(
            req.validate().unwrap(),
            json!({ "op": "move", "from": 0, "to": 2 })
        );
        let req = QueueEditRequest {
            op: "CLEAR".into(),
            index: None,
            from: None,
            to: None,
            expected_id: None,
        };
        assert_eq!(req.validate().unwrap(), json!({ "op": "clear" }));
    }
}
