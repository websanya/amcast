//! Keeps the headless Chrome + capture pipeline alive: starts it, restarts it
//! nightly, tears it down cleanly.

use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use jiff::{ToSpan, Zoned};
use nix::sys::signal::{Signal, killpg};
use nix::unistd::Pid;
use tokio::process::{Child, Command};
use tokio::sync::{Mutex, MutexGuard};
use tokio::task::JoinHandle;

use crate::audio::{
    CaptureHandle, FlacBus, Mp3Bus, ensure_pulse_sink, set_monitor_mute, start_capture,
    unload_pulse_module,
};
use crate::cdp::CdpClient;

/// Static knobs of the pipeline; everything else is derived at runtime.
pub struct SupervisorConfig {
    /// Chrome binary; defaults to `google-chrome-stable` from `PATH`.
    pub chrome_bin: Option<String>,
    pub user_data_dir: PathBuf,
    pub remote_debugging_port: u16,
    /// Null sink Chrome routes its audio into and parec captures from.
    pub sink: String,
    pub bitrate_kbps: u32,
    pub music_url: String,
    /// Embedded MusicKit runtime JS injected into the Music tab once per page load.
    pub musickit_js: String,
}

impl Default for SupervisorConfig {
    fn default() -> Self {
        Self {
            chrome_bin: None,
            user_data_dir: PathBuf::from("/var/lib/tonearm/chrome-profile"),
            remote_debugging_port: 9222,
            sink: "tonearm".to_string(),
            bitrate_kbps: 320,
            music_url: "https://music.apple.com/search".to_string(),
            musickit_js: crate::musickit::RUNTIME_JS.to_string(),
        }
    }
}

pub struct ChromeSupervisor {
    cfg: SupervisorConfig,
    cdp: CdpClient,
    bus: Arc<Mp3Bus>,
    flac_bus: Arc<FlacBus>,
    state: Mutex<RuntimeState>,
    /// Last known session health; not ready until a session check ran.
    session_health: Arc<std::sync::RwLock<crate::session::SessionHealth>>,
}

#[derive(Default)]
struct RuntimeState {
    chrome: Option<ChromeChild>,
    capture: Option<CaptureHandle>,
    pulse_module: Option<String>,
}

/// A spawned Chrome plus the id of the process group it leads.
struct ChromeChild {
    child: Child,
    pgid: u32,
}

impl ChromeSupervisor {
    pub fn new(cfg: SupervisorConfig) -> Self {
        let cdp = CdpClient::new("127.0.0.1", cfg.remote_debugging_port);
        Self {
            cfg,
            cdp,
            bus: Mp3Bus::new(),
            flac_bus: FlacBus::new(),
            state: Mutex::new(RuntimeState::default()),
            session_health: Arc::new(std::sync::RwLock::new(
                crate::session::SessionHealth::default(),
            )),
        }
    }

    /// The MP3 bus stream clients; it outlives individual Chrome restarts.
    pub fn bus(&self) -> &Arc<Mp3Bus> {
        &self.bus
    }

    /// The FLAC bus stream clients; it outlives individual Chrome restarts.
    pub fn flac_bus(&self) -> &Arc<FlacBus> {
        &self.flac_bus
    }

    pub fn cdp(&self) -> &CdpClient {
        &self.cdp
    }

    /// The last known session health (storefront / preview state).
    pub fn session_health(&self) -> crate::session::SessionHealth {
        self.session_health
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Mark the session unhealthy after a runtime error detected by the
    /// injected JS (e.g. preview-only playback or storefront mismatch) so
    /// `/readyz` stops claiming ready=true immediately instead of waiting
    /// for the next nightly restart.
    pub fn mark_session_unhealthy(&self, preview_only: bool, error: String) {
        let mut health = self
            .session_health
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        health.ready = false;
        if preview_only {
            health.preview_only = true;
        }
        health.error = Some(error);
    }

    /// Mark the session healthy again: a successful full playback proves the
    /// session recovered, so transient boot failures self-heal instead of
    /// pinning `/readyz` to 503 until the nightly restart.
    pub fn mark_session_healthy(&self) {
        let mut health = self
            .session_health
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !health.ready || health.preview_only || health.error.is_some() {
            health.ready = true;
            health.preview_only = false;
            health.error = None;
        }
    }

    /// Brings the whole stack up (idempotent while Chrome + capture are alive).
    pub async fn ensure_started(&self) -> Result<()> {
        let mut state = self.state.lock().await;
        let capture_alive = state.capture.as_mut().is_some_and(|c| c.is_alive());
        let chrome_alive = match state.chrome.as_mut() {
            Some(ch) => matches!(ch.child.try_wait(), Ok(None)),
            None => self.cdp.is_up().await,
        };
        if capture_alive && chrome_alive {
            return Ok(());
        }
        // Restart capture-only only when we already had a capture handle
        // (warm pipeline). Cold start with an external Chrome still on CDP
        // (`capture` is None) must run `start_locked` for ensure_tab + session.
        if chrome_alive && let Some(mut capture) = state.capture.take() {
            tracing::warn!("capture died, restarting capture only");
            capture.stop().await;
            self.flac_bus.clear_header();
            self.flac_bus.close_streams();
            let sink = self.cfg.sink.clone();
            match tokio::task::spawn_blocking(move || ensure_pulse_sink(&sink))
                .await
                .context("pulse sink check")??
            {
                None => {
                    self.bus.mark_cut();
                    state.capture = Some(start_capture(
                        &self.cfg.sink,
                        self.cfg.bitrate_kbps,
                        self.bus.clone(),
                        self.flac_bus.clone(),
                    )?);
                    return Ok(());
                }
                // Sink was recreated: Chrome needs a full restart too.
                Some(module) => state.pulse_module = Some(module),
            }
        }
        if state.capture.is_some() || state.chrome.is_some() {
            tracing::warn!(
                "pipeline unhealthy (chrome_alive={chrome_alive}, capture_alive={capture_alive}), restarting"
            );
            self.teardown_locked(&mut state).await;
        }
        if let Err(err) = self.start_locked(&mut state).await {
            self.teardown_locked(&mut state).await;
            return Err(err).context("starting the tonearm pipeline");
        }
        Ok(())
    }

    async fn start_locked(&self, state: &mut MutexGuard<'_, RuntimeState>) -> Result<()> {
        tracing::info!(
            sink = %self.cfg.sink,
            port = self.cfg.remote_debugging_port,
            "starting tonearm pipeline"
        );
        // 1. Pulse null sink for Chrome's audio (blocking pactl off executor).
        let sink = self.cfg.sink.clone();
        if let Some(module) = tokio::task::spawn_blocking(move || ensure_pulse_sink(&sink))
            .await
            .context("joining pulse sink setup")??
        {
            state.pulse_module = Some(module);
        }
        // 2. Headless Chrome in its own process group (reuse if already listening on CDP).
        if !self.cdp.is_up().await {
            state.chrome = Some(spawn_chrome(&self.cfg)?);
        }
        // 3. Wait for the DevTools endpoint.
        if !self.cdp.wait_up(Duration::from_secs(20)).await {
            bail!("chrome DevTools endpoint did not come up within 20s");
        }
        // 4. MP3 capture from the sink monitor into the bus.
        let capture = start_capture(
            &self.cfg.sink,
            self.cfg.bitrate_kbps,
            self.bus.clone(),
            self.flac_bus.clone(),
        )?;
        state.capture = Some(capture);
        // 5. Music tab: pin the persisted storefront when the start URL is
        //    storefront-agnostic, then inject the runtime and check the session.
        let persisted = crate::session::load_persisted(&self.cfg.user_data_dir);
        let initial_url =
            crate::session::resolve_initial_url(&self.cfg.music_url, persisted.as_ref());
        self.cdp.ensure_tab(&initial_url).await?;
        self.cdp.ensure_runtime(&self.cfg.musickit_js).await?;
        // 6. Session health. A not-ready session only warns: Chrome stays up
        //    so /readyz can report the real reason (503 with detail).
        let health = crate::session::ensure_session(
            &self.cdp,
            &self.cfg.music_url,
            &self.cfg.musickit_js,
            &self.cfg.user_data_dir,
        )
        .await;
        if health.ready {
            tracing::info!("session ready");
        } else {
            tracing::warn!(
                error = health.error.as_deref().unwrap_or("session not ready"),
                "session not ready, pipeline stays up"
            );
        }
        *self
            .session_health
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = health;
        tracing::info!("tonearm pipeline up");
        Ok(())
    }

    async fn teardown_locked(&self, state: &mut MutexGuard<'_, RuntimeState>) {
        // Mute first so the teardown captures no more audio.
        let _ = set_monitor_mute(&self.cfg.sink, true);
        *self
            .session_health
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) =
            crate::session::SessionHealth::default();
        if let Some(mut capture) = state.capture.take() {
            capture.stop().await;
        }
        self.flac_bus.clear_header();
        self.flac_bus.close_streams();
        if let Some(chrome) = state.chrome.take() {
            stop_chrome(chrome).await;
        }
        if let Some(module) = state.pulse_module.take() {
            unload_pulse_module(&module);
        }
    }

    /// Full stop: mutes, kills the capture pipeline and the Chrome tree,
    /// unloads the Pulse module and ends every client stream.
    pub async fn shutdown(&self) {
        let mut state = self.state.lock().await;
        self.teardown_locked(&mut state).await;
        self.bus.close_streams();
        self.flac_bus.close_streams();
        tracing::info!("tonearm pipeline shut down");
    }

    /// Restarts Chrome softly at `hour:minute` local time every day. The
    /// play lock is held while music plays, so the restart parks on it and
    /// only runs once the player pauses; it stays held through the restart.
    pub fn spawn_nightly_restart(
        supervisor: Arc<Self>,
        hour: u32,
        minute: u32,
        play_lock: Arc<Mutex<()>>,
    ) -> JoinHandle<()> {
        tokio::spawn(async move {
            let (hour, minute) = (hour.min(23), minute.min(59));
            loop {
                tokio::time::sleep(duration_until(hour, minute)).await;
                let _paused = play_lock.lock().await;
                tracing::info!(hour, minute, "nightly chrome restart");
                supervisor.restart_chrome().await;
            }
        })
    }

    async fn restart_chrome(&self) {
        // Mark a discontinuity so reconnecting clients resync at the cut.
        self.bus.mark_cut();
        self.flac_bus.mark_cut();
        let _ = set_monitor_mute(&self.cfg.sink, true);
        {
            let mut state = self.state.lock().await;
            if let Some(mut capture) = state.capture.take() {
                capture.stop().await;
            }
            self.flac_bus.clear_header();
            self.flac_bus.close_streams();
            if let Some(chrome) = state.chrome.take() {
                stop_chrome(chrome).await;
            }
        }
        let result = self.ensure_started().await;
        let _ = set_monitor_mute(&self.cfg.sink, false);
        if let Err(err) = result {
            tracing::error!(err = %err, "nightly chrome restart failed");
        }
    }
}

fn spawn_chrome(cfg: &SupervisorConfig) -> Result<ChromeChild> {
    let bin = cfg.chrome_bin.as_deref().unwrap_or("google-chrome-stable");
    let child = Command::new(bin)
        .arg(format!("--user-data-dir={}", cfg.user_data_dir.display()))
        .arg(format!(
            "--remote-debugging-port={}",
            cfg.remote_debugging_port
        ))
        .arg("--remote-debugging-address=127.0.0.1")
        .arg("--headless=new")
        .arg("--autoplay-policy=no-user-gesture-required")
        .arg("--disable-gpu")
        .arg("--disable-extensions")
        .arg("--disable-sync")
        .arg("--blink-settings=imagesEnabled=false")
        .arg("--disable-background-timer-throttling")
        .arg("--disable-renderer-backgrounding")
        .arg("--disable-backgrounding-occluded-windows")
        .arg("--window-size=320,240")
        .env("PULSE_SINK", &cfg.sink)
        // process_group(0): chrome leads a fresh group, so killpg reaches the
        // whole renderer tree. This is tokio's safe wrapper over std's
        // CommandExt::process_group (which is `unsafe fn` in std itself).
        .process_group(0)
        .kill_on_drop(true)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| format!("spawning {bin}"))?;
    let pgid = child
        .id()
        .context("chrome pid unavailable right after spawn")?;
    Ok(ChromeChild { child, pgid })
}

/// SIGTERM the whole Chrome tree, wait briefly, SIGKILL whatever survives.
async fn stop_chrome(mut chrome: ChromeChild) {
    let pgid = Pid::from_raw(chrome.pgid as i32);
    let _ = killpg(pgid, Signal::SIGTERM);
    let clean = matches!(
        tokio::time::timeout(Duration::from_secs(3), chrome.child.wait()).await,
        Ok(Ok(_)),
    );
    if !clean {
        let _ = killpg(pgid, Signal::SIGKILL);
        let _ = chrome.child.wait().await;
    }
}

/// Wall-clock seconds (>= 1) until the next local `hour:minute`.
fn duration_until(hour: u32, minute: u32) -> Duration {
    let now = Zoned::now();
    let h = i8::try_from(hour.min(23)).unwrap_or(4);
    let m = i8::try_from(minute.min(59)).unwrap_or(30);
    let today = now
        .with()
        .hour(h)
        .minute(m)
        .second(0)
        .subsec_nanosecond(0)
        .build()
        .unwrap_or_else(|_| now.clone());
    let target = if today > now {
        today
    } else {
        today.checked_add(1.day()).unwrap_or(today)
    };
    let secs = target.timestamp().as_second() - now.timestamp().as_second();
    Duration::from_secs(secs.max(1) as u64)
}
