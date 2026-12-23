//! The chunk buses and the PulseAudio capture pipeline feeding them.
//!
//! [`Mp3Bus`] is a bounded ring of sequence-stamped MP3 chunks with
//! resume-points; [`FlacBus`] puts the same ring shape plus the 42-byte
//! STREAMINFO header in front of whole FLAC frames. [`start_capture`]
//! captures a sink monitor once with `parec` and fans the raw PCM out to
//! two `ffmpeg` encoders (MP3 + FLAC) living in one process group.
//!
//! `/live.flac` semantics, honestly: the FLAC frames are ffmpeg's encoding
//! of the captured PCM (48 kHz, 16-bit stereo monitor mix) — lossless with
//! respect to that PCM and free of lossy MP3 re-compression, but the
//! monitor mix is whatever the sink actually plays (PulseAudio may
//! rescale/resample it), so it is not a promise of bit-perfect Apple Music
//! ALAC source.

use std::collections::VecDeque;
use std::process::{Command as SyncCommand, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use bytes::Bytes;
use nix::sys::signal::{Signal, killpg};
use nix::unistd::Pid;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command as AsyncCommand};
use tokio::sync::Notify;
use tokio::task::JoinHandle;

/// How many MP3 frames the ring keeps around (~12s at 48kHz/24ms per frame).
pub const RING_MAXLEN: usize = 512;
/// A resume point is honoured within ~10s of the live edge.
pub const RESYNC_WINDOW: u64 = 420;

struct BusState {
    ring: VecDeque<(u64, Bytes)>,
    seq: u64,
    cut_seq: u64,
    stream_epoch: u64,
}

/// Thread-safe fan-out bus of MP3 chunks.
pub struct Mp3Bus {
    inner: Mutex<BusState>,
    active_clients: AtomicUsize,
    notify: Notify,
}

impl Mp3Bus {
    /// A fresh bus, as an [`Arc`]: every [`Mp3StreamGuard`] keeps the bus
    /// alive for as long as a client holds it.
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(BusState {
                ring: VecDeque::with_capacity(RING_MAXLEN),
                seq: 0,
                cut_seq: 0,
                stream_epoch: 0,
            }),
            active_clients: AtomicUsize::new(0),
            notify: Notify::new(),
        })
    }

    /// Locks the bus state, recovering from a poisoned lock: a panic while
    /// holding it must not brick the bus.
    fn state(&self) -> MutexGuard<'_, BusState> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Appends one MP3 chunk and wakes every waiting subscriber.
    pub fn push(&self, chunk: Bytes) {
        if chunk.is_empty() {
            return;
        }
        {
            let mut state = self.state();
            state.seq += 1;
            let seq = state.seq;
            state.ring.push_back((seq, chunk));
            while state.ring.len() > RING_MAXLEN {
                state.ring.pop_front();
            }
        }
        self.notify.notify_waiters();
    }

    /// Records a discontinuity at the live position; returns the cut seq.
    pub fn mark_cut(&self) -> u64 {
        let mut state = self.state();
        state.cut_seq = state.seq;
        state.cut_seq
    }

    /// Ends every client stream (their [`Mp3StreamGuard::recv`] goes `None`);
    /// returns how many clients were closed.
    pub fn close_streams(&self) -> u64 {
        let closed = self.active_clients.load(Ordering::Acquire) as u64;
        {
            let mut state = self.state();
            state.stream_epoch += 1;
            state.cut_seq = state.seq;
            state.ring.clear();
        }
        self.notify.notify_waiters();
        closed
    }

    /// The seq of the most recent cut (0 when nothing was cut yet).
    pub fn current_cut(&self) -> u64 {
        self.state().cut_seq
    }

    pub fn active_clients(&self) -> usize {
        self.active_clients.load(Ordering::Acquire)
    }

    /// A RAII subscription. `from_seq` is honoured only when it lies inside
    /// the ring *and* within [`RESYNC_WINDOW`] of the live edge; otherwise the
    /// subscriber starts at a fresh cut, or at the live edge.
    pub fn subscribe(self: &Arc<Self>, from_seq: Option<u64>) -> Mp3StreamGuard {
        let (start, epoch) = {
            let state = self.state();
            let seq = state.seq;
            let oldest = state.ring.front().map_or(seq + 1, |(s, _)| *s);
            let start = match from_seq {
                Some(from) if oldest <= from && from <= seq && seq - from <= RESYNC_WINDOW => from,
                _ => {
                    let cut = state.cut_seq;
                    if cut > 0 && seq.saturating_sub(cut) <= RESYNC_WINDOW {
                        cut
                    } else {
                        seq
                    }
                }
            };
            (start, state.stream_epoch)
        };
        self.active_clients.fetch_add(1, Ordering::AcqRel);
        Mp3StreamGuard {
            bus: Arc::clone(self),
            delivered: start,
            epoch,
        }
    }
}

enum Poll {
    Chunk(Bytes),
    Closed,
    Empty,
}

/// One subscriber of an [`Mp3Bus`]; decrements the active-client count on
/// drop.
pub struct Mp3StreamGuard {
    bus: Arc<Mp3Bus>,
    delivered: u64,
    epoch: u64,
}

impl Mp3StreamGuard {
    /// The bus seq consumed so far (the resume point at subscribe time).
    #[allow(dead_code)]
    pub fn seq(&self) -> u64 {
        self.delivered
    }

    /// The next chunk after the current position, or `None` once the stream
    /// is closed.
    pub async fn recv(&mut self) -> Option<Bytes> {
        loop {
            match self.poll() {
                Poll::Chunk(chunk) => return Some(chunk),
                Poll::Closed => return None,
                Poll::Empty => {}
            }
            // `notified()` snapshots the notify_waiters counter, so every push
            // from this point on wakes us; the re-check closes the race where
            // a push lands between `poll` and `notified`.
            let notify = Arc::clone(&self.bus);
            let future = notify.notify.notified();
            tokio::pin!(future);
            match self.poll() {
                Poll::Chunk(chunk) => return Some(chunk),
                Poll::Closed => return None,
                Poll::Empty => {}
            }
            future.as_mut().await;
        }
    }

    fn poll(&mut self) -> Poll {
        let state = self.bus.state();
        if state.stream_epoch != self.epoch {
            return Poll::Closed;
        }
        // Our position fell off the ring: resync onto the oldest survivor
        // instead of stalling a lagging client forever.
        if let Some(&(front, _)) = state.ring.front()
            && front > self.delivered + 1
        {
            self.delivered = front - 1;
        }
        let Some((seq, chunk)) = state.ring.iter().find(|(s, _)| *s > self.delivered) else {
            return Poll::Empty;
        };
        self.delivered = *seq;
        Poll::Chunk(chunk.clone())
    }
}

impl Drop for Mp3StreamGuard {
    fn drop(&mut self) {
        self.bus.active_clients.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Thread-safe fan-out bus of whole FLAC frames (RFC 9639) plus the 42-byte
/// STREAMINFO stream header, feeding `/live.flac`.
///
/// Wraps an [`Mp3Bus`] ring — frames ride the same seq/cut/resume machinery —
/// and adds the header slot. Frames are ffmpeg's FLAC encoding of the
/// captured 48 kHz/16-bit stereo monitor PCM: lossless w.r.t. that PCM and
/// free of MP3 re-compression, but the PCM is the sink monitor mix, not a
/// guarantee about the original (possibly ALAC) source.
pub struct FlacBus {
    inner: Arc<Mp3Bus>,
    header: Mutex<Option<Bytes>>,
    header_notify: Notify,
}

impl FlacBus {
    /// A fresh FLAC bus (with its own backing chunk ring), as an [`Arc`].
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: Mp3Bus::new(),
            header: Mutex::new(None),
            header_notify: Notify::new(),
        })
    }

    /// The 42-byte STREAMINFO header, once [`FlacBus::set_header`] ran.
    pub fn header(&self) -> Option<Bytes> {
        self.header
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Stores the STREAMINFO header and wakes every [`FlacBus::wait_header`].
    pub fn set_header(&self, header: Bytes) {
        {
            let mut guard = self
                .header
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *guard = Some(header);
        }
        self.header_notify.notify_waiters();
    }

    /// Drops the stored STREAMINFO header (the stream ended): clients that
    /// already hold it keep their copy, new subscribers see `None`.
    pub fn clear_header(&self) {
        let mut guard = self
            .header
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = None;
    }

    /// The STREAMINFO header, waiting up to `timeout` for
    /// [`FlacBus::set_header`]; `None` on timeout.
    pub async fn wait_header(&self, timeout: Duration) -> Option<Bytes> {
        loop {
            if let Some(header) = self.header() {
                return Some(header);
            }
            let future = self.header_notify.notified();
            tokio::pin!(future);
            // Re-check after snapshotting the notify counter: a set_header
            // that landed in between already woke us.
            if let Some(header) = self.header() {
                return Some(header);
            }
            match tokio::time::timeout(timeout, future).await {
                Ok(()) => {}
                Err(_) => return None,
            }
        }
    }

    /// Appends one whole FLAC frame and wakes every waiting subscriber.
    pub fn push(&self, frame: Bytes) {
        self.inner.push(frame);
    }

    /// Records a discontinuity at the live position; returns the cut seq.
    pub fn mark_cut(&self) -> u64 {
        self.inner.mark_cut()
    }

    /// Ends every client stream; returns how many clients were closed.
    pub fn close_streams(&self) -> u64 {
        self.inner.close_streams()
    }

    /// The seq of the most recent cut (0 when nothing was cut yet).
    pub fn current_cut(&self) -> u64 {
        self.inner.current_cut()
    }

    pub fn active_clients(&self) -> usize {
        self.inner.active_clients()
    }

    /// A RAII subscription to the frame ring; the guard also exposes the
    /// STREAMINFO header via [`FlacStreamGuard::header`].
    pub fn subscribe(self: &Arc<Self>, from_seq: Option<u64>) -> FlacStreamGuard {
        FlacStreamGuard {
            bus: Arc::clone(self),
            stream: self.inner.subscribe(from_seq),
        }
    }
}

/// One subscriber of a [`FlacBus`]: whole FLAC frames plus the stream header.
pub struct FlacStreamGuard {
    bus: Arc<FlacBus>,
    stream: Mp3StreamGuard,
}

impl FlacStreamGuard {
    /// The 42-byte STREAMINFO header of the live stream, once known.
    #[allow(dead_code)]
    pub fn header(&self) -> Option<Bytes> {
        self.bus.header()
    }

    /// The bus seq consumed so far (the resume point at subscribe time).
    #[allow(dead_code)]
    pub fn seq(&self) -> u64 {
        self.stream.seq()
    }

    /// The next whole FLAC frame, or `None` once the stream is closed.
    pub async fn recv(&mut self) -> Option<Bytes> {
        self.stream.recv().await
    }
}

/// Zero-copy slice of `chunk` starting at the first MPEG frame sync (`0xFF`
/// followed by a byte whose top three bits are set); empty when the chunk
/// holds no sync.
pub fn align_mp3_frame(chunk: Bytes) -> Bytes {
    match find_frame_sync(&chunk) {
        Some(offset) => chunk.slice(offset..),
        None => Bytes::new(),
    }
}

fn find_frame_sync(data: &[u8]) -> Option<usize> {
    data.windows(2)
        .position(|w| w[0] == 0xFF && (w[1] & 0xE0) == 0xE0)
}

const BITRATES_V1_LAYER3: [u32; 14] = [
    32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320,
];
const BITRATES_V2_LAYER3: [u32; 14] = [8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160];

/// Exact byte length of the MPEG layer-III frame starting at `header`, or
/// `None` when it is not a valid L3 frame header.
fn mp3_frame_len(header: [u8; 4]) -> Option<usize> {
    let [b0, b1, b2, _b3] = header;
    if b0 != 0xFF || (b1 & 0xE0) != 0xE0 {
        return None;
    }
    let version = (b1 >> 3) & 0x03; // 3 = MPEG1, 2 = MPEG2, 0 = MPEG2.5
    let layer = (b1 >> 1) & 0x03; //   1 = Layer III
    let bitrate_index = (b2 >> 4) & 0x0F;
    let rate_index = (b2 >> 2) & 0x03;
    let padding = (b2 >> 1) & 0x01;
    if version == 1 || layer != 1 || bitrate_index == 0 || bitrate_index == 15 || rate_index == 3 {
        return None;
    }
    let bitrates = if version == 3 {
        &BITRATES_V1_LAYER3
    } else {
        &BITRATES_V2_LAYER3
    };
    let samplerates = match version {
        3 => [44_100u32, 48_000, 32_000],
        2 => [22_050, 24_000, 16_000],
        _ => [11_025, 12_000, 8_000],
    };
    let bitrate = bitrates[bitrate_index as usize - 1] * 1_000;
    let samplerate = samplerates[rate_index as usize];
    let base = if version == 3 { 144 } else { 72 };
    Some(base * bitrate as usize / samplerate as usize + padding as usize)
}

/// Makes sure the PulseAudio daemon runs and the null sink exists. Returns
/// the id of the freshly loaded `module-null-sink`, or `None` when the sink
/// was already there.
pub fn ensure_pulse_sink(sink_name: &str) -> Result<Option<String>> {
    if !pulse_running() {
        let status = SyncCommand::new("pulseaudio")
            .arg("--start")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .context("running pulseaudio --start")?;
        if !status.success() {
            bail!("pulseaudio --start failed");
        }
        // Give the daemon a moment to come up before querying it.
        for _ in 0..20 {
            if pulse_running() {
                break;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    }
    if list_sinks()?.iter().any(|name| name == sink_name) {
        return Ok(None);
    }
    let sink_arg = format!("sink_name={sink_name}");
    let props_arg = format!("sink_properties=device.description={sink_name}");
    let out = SyncCommand::new("pactl")
        .args([
            "load-module",
            "module-null-sink",
            sink_arg.as_str(),
            props_arg.as_str(),
            "rate=48000",
            "format=s16le",
            "channels=2",
        ])
        .output()
        .context("running pactl load-module")?;
    if !out.status.success() {
        bail!(
            "pactl load-module failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    let module = String::from_utf8_lossy(&out.stdout).trim().to_string();
    tracing::debug!(sink = sink_name, module = %module, "loaded null sink");
    Ok(Some(module))
}

/// Mutes/unmutes the sink's monitor source; true when pactl accepted it.
pub fn set_monitor_mute(sink_name: &str, mute: bool) -> bool {
    let monitor = format!("{sink_name}.monitor");
    let flag = if mute { "1" } else { "0" };
    SyncCommand::new("pactl")
        .args(["set-source-mute", monitor.as_str(), flag])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Unloads a module loaded by [`ensure_pulse_sink`].
pub fn unload_pulse_module(module_id: &str) {
    let ok = SyncCommand::new("pactl")
        .args(["unload-module", module_id])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !ok {
        tracing::warn!(module = module_id, "pactl unload-module failed");
    }
}

fn pulse_running() -> bool {
    SyncCommand::new("pulseaudio")
        .arg("--check")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Names of the currently loaded sinks (second column of
/// `pactl list short sinks`).
fn list_sinks() -> Result<Vec<String>> {
    let out = SyncCommand::new("pactl")
        .args(["list", "short", "sinks"])
        .output()
        .context("running pactl list short sinks")?;
    if !out.status.success() {
        return Ok(Vec::new());
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|line| line.split('\t').nth(1))
        .map(str::to_string)
        .collect())
}

/// Owns one `parec | ffmpeg(mp3) + ffmpeg(flac)` pipeline; stopping it kills
/// the whole process group.
pub struct CaptureHandle {
    pgid: u32,
    parec: Child,
    ffmpeg_mp3: Child,
    ffmpeg_flac: Child,
    pump: JoinHandle<()>,
    mp3_reader: JoinHandle<()>,
    flac_reader: JoinHandle<()>,
    stderr_drainers: Vec<JoinHandle<()>>,
}

impl CaptureHandle {
    /// Process-group id of the pipeline (== the parec pid).
    #[allow(dead_code)]
    pub fn pgid(&self) -> u32 {
        self.pgid
    }

    /// True only while parec *and* both encoders run, so the supervisor
    /// restarts the whole pipeline when any single leg crashes.
    pub fn is_alive(&mut self) -> bool {
        matches!(self.parec.try_wait(), Ok(None))
            && matches!(self.ffmpeg_mp3.try_wait(), Ok(None))
            && matches!(self.ffmpeg_flac.try_wait(), Ok(None))
    }

    /// SIGTERM the group, wait up to 2 s, SIGKILL survivors, reap all three
    /// children, and stop every task.
    pub async fn stop(&mut self) {
        let pgid = Pid::from_raw(self.pgid as i32);
        let _ = killpg(pgid, Signal::SIGTERM);
        // Grace period: all three legs must exit on SIGTERM alone within
        // 2 s; SIGKILL (a no-op once the group is gone) reaps survivors.
        let clean = tokio::time::timeout(Duration::from_secs(2), async {
            tokio::join!(
                self.ffmpeg_mp3.wait(),
                self.ffmpeg_flac.wait(),
                self.parec.wait()
            )
        })
        .await
        .is_ok();
        if !clean {
            let _ = killpg(pgid, Signal::SIGKILL);
            let _ = tokio::join!(
                self.ffmpeg_mp3.wait(),
                self.ffmpeg_flac.wait(),
                self.parec.wait()
            );
        }
        self.pump.abort();
        let _ = (&mut self.pump).await;
        self.mp3_reader.abort();
        let _ = (&mut self.mp3_reader).await;
        self.flac_reader.abort();
        let _ = (&mut self.flac_reader).await;
        for drainer in self.stderr_drainers.drain(..) {
            drainer.abort();
            let _ = drainer.await;
        }
    }
}

/// Spawns one `parec` capturing `{sink_name}.monitor` as raw s16le 48 kHz
/// stereo and fans the PCM out to two `ffmpeg` encoders: MP3 chunks into
/// `mp3_bus` and whole FLAC frames (plus the STREAMINFO header) into
/// `flac_bus`. All three live in one process group, so `stop` kills them
/// together.
pub fn start_capture(
    sink_name: &str,
    bitrate_kbps: u32,
    mp3_bus: Arc<Mp3Bus>,
    flac_bus: Arc<FlacBus>,
) -> Result<CaptureHandle> {
    let monitor = format!("{sink_name}.monitor");
    let mut parec = AsyncCommand::new("parec")
        .args([
            "--device",
            monitor.as_str(),
            "--rate",
            "48000",
            "--format",
            "s16le",
            "--channels",
            "2",
            "--raw",
            "--latency-msec=80",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .kill_on_drop(true)
        .spawn()
        .context("spawning parec")?;
    // parec leads a fresh process group; its pid doubles as the group id so
    // the whole pipeline can be signalled as one unit.
    let pgid = parec
        .id()
        .context("parec exited before its pid could be read")?;

    let bitrate = format!("{bitrate_kbps}k");
    let parec_stdout = parec.stdout.take().context("parec stdout was not piped")?;

    let mut ffmpeg_mp3 = AsyncCommand::new("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "s16le",
            "-ar",
            "48000",
            "-ac",
            "2",
            "-i",
            "pipe:0",
            "-c:a",
            "libmp3lame",
            "-b:a",
            bitrate.as_str(),
            "-f",
            "mp3",
            "pipe:1",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(pgid as i32)
        .kill_on_drop(true)
        .spawn()
        .context("spawning ffmpeg (mp3)")?;
    let mut ffmpeg_flac = AsyncCommand::new("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "s16le",
            "-ar",
            "48000",
            "-ac",
            "2",
            "-i",
            "pipe:0",
            "-c:a",
            "flac",
            "-compression_level",
            "5",
            "-frame_size",
            "1152",
            "-f",
            "flac",
            "pipe:1",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(pgid as i32)
        .kill_on_drop(true)
        .spawn()
        .context("spawning ffmpeg (flac)")?;

    let mp3_in = ffmpeg_mp3
        .stdin
        .take()
        .context("ffmpeg (mp3) stdin was not piped")?;
    let flac_in = ffmpeg_flac
        .stdin
        .take()
        .context("ffmpeg (flac) stdin was not piped")?;
    let mp3_out = ffmpeg_mp3
        .stdout
        .take()
        .context("ffmpeg (mp3) stdout was not piped")?;
    let flac_out = ffmpeg_flac
        .stdout
        .take()
        .context("ffmpeg (flac) stdout was not piped")?;

    let pump = tokio::spawn(pump_pcm(parec_stdout, mp3_in, flac_in));
    let mp3_reader = tokio::spawn(read_mp3_stream(mp3_out, mp3_bus));
    let flac_reader = tokio::spawn(read_flac_stream(flac_out, flac_bus));
    let mut stderr_drainers = Vec::new();
    for child in [&mut ffmpeg_mp3, &mut ffmpeg_flac] {
        if let Some(stderr) = child.stderr.take() {
            stderr_drainers.push(tokio::spawn(drain_stderr(stderr)));
        }
    }
    Ok(CaptureHandle {
        pgid,
        parec,
        ffmpeg_mp3,
        ffmpeg_flac,
        pump,
        mp3_reader,
        flac_reader,
        stderr_drainers,
    })
}

const CHUNK: usize = 4096;
/// A carry bigger than this means the stream never produced a sync point.
const MAX_CARRY: usize = 1 << 20;
/// Cap on the undrained FLAC frame buffer: metadata that never completes,
/// or frames that never get confirmed, must not grow forever.
const FLAC_MAX_CARRY: usize = 64 * 1024;

/// Feeds one `parec` stdout into both encoder stdins; exits when parec EOFs
/// or both encoders have closed their stdin.
async fn pump_pcm(mut src: ChildStdout, mut mp3_in: ChildStdin, mut flac_in: ChildStdin) {
    let mut buf = [0u8; CHUNK];
    let mut mp3_alive = true;
    let mut flac_alive = true;
    loop {
        let read = match src.read(&mut buf).await {
            Ok(0) => break, // parec exited
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => {
                tracing::warn!(error = %e, "pcm pump read failed");
                break;
            }
        };
        let chunk = &buf[..read];
        if mp3_alive && mp3_in.write_all(chunk).await.is_err() {
            tracing::warn!("mp3 encoder closed its stdin");
            mp3_alive = false;
        }
        if flac_alive && flac_in.write_all(chunk).await.is_err() {
            tracing::warn!("flac encoder closed its stdin");
            flac_alive = false;
        }
        if !mp3_alive && !flac_alive {
            break;
        }
    }
}

async fn read_mp3_stream(mut stdout: ChildStdout, bus: Arc<Mp3Bus>) {
    let mut buf = [0u8; CHUNK];
    // Partial frames straddling read boundaries wait here until complete.
    let mut carry: Vec<u8> = Vec::with_capacity(CHUNK * 2);
    loop {
        let read = match stdout.read(&mut buf).await {
            Ok(0) => break, // ffmpeg exited
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => {
                tracing::warn!(error = %e, "capture read failed");
                break;
            }
        };
        carry.extend_from_slice(&buf[..read]);
        drain_frames(&mut carry, &bus);
    }
}

fn drain_frames(carry: &mut Vec<u8>, bus: &Mp3Bus) {
    let mut consumed = 0usize;
    loop {
        let rest = &carry[consumed..];
        let Some(rel) = find_frame_sync(rest) else {
            // Keep at most 1 trailing byte in case it is 0xFF of a split sync.
            if rest.len() > 1 {
                consumed = carry.len() - 1;
            }
            break;
        };
        consumed += rel;
        if carry.len() - consumed < 4 {
            break;
        }
        match header_at(carry, consumed).and_then(mp3_frame_len) {
            Some(len) => {
                let end = consumed + len;
                if end > carry.len() {
                    break;
                }
                bus.push(Bytes::copy_from_slice(&carry[consumed..end]));
                consumed = end;
            }
            None => {
                // False sync word: advance 1 byte and keep scanning.
                consumed += 1;
            }
        }
    }
    if consumed > 0 {
        carry.drain(..consumed);
    }
    if carry.len() > MAX_CARRY {
        carry.clear();
    }
}

fn header_at(carry: &[u8], offset: usize) -> Option<[u8; 4]> {
    let head = carry.get(offset..offset + 4)?;
    Some([head[0], head[1], head[2], head[3]])
}

/// Reads the FLAC encoder's stdout: first the STREAMINFO metadata block (any
/// extra metadata blocks are stripped), then whole RFC 9639 frames into the
/// bus.
async fn read_flac_stream(mut stdout: ChildStdout, bus: Arc<FlacBus>) {
    let mut buf = [0u8; CHUNK];
    // Partial frames and not-yet-complete metadata wait here.
    let mut carry: Vec<u8> = Vec::with_capacity(CHUNK * 2);
    let mut meta_done = false;
    loop {
        let read = match stdout.read(&mut buf).await {
            Ok(0) => break, // ffmpeg exited
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => {
                tracing::warn!(error = %e, "flac capture read failed");
                break;
            }
        };
        carry.extend_from_slice(&buf[..read]);
        if !meta_done && carry.len() > FLAC_MAX_CARRY {
            tracing::warn!("flac capture: metadata header exceeded limit");
            break;
        }
        if meta_done {
            drain_flac_frames(&mut carry, &bus);
        } else {
            match parse_flac_stream_header(&carry) {
                Ok(Some((header, end))) => {
                    bus.set_header(header);
                    carry.drain(..end);
                    meta_done = true;
                    // The first buffer may already carry whole frames.
                    drain_flac_frames(&mut carry, &bus);
                }
                Ok(None) => {} // metadata incomplete; wait for more bytes
                Err(()) => {
                    tracing::warn!("flac capture: stream does not start with fLaC");
                    break;
                }
            }
        }
    }
    // Stream over (EOF or error): let connected FLAC clients exit at once;
    // new ones get a 503 until the pipeline restarts.
    bus.clear_header();
    bus.close_streams();
}

/// First offset >= `from` where a valid FLAC frame header starts.
fn find_flac_frame_start(data: &[u8], from: usize) -> Option<usize> {
    let mut p = from;
    while p + 6 <= data.len() {
        if data[p] == 0xFF
            && (data[p + 1] & 0xFE) == 0xF8
            && parse_flac_frame_header(&data[p..]).is_some()
        {
            return Some(p);
        }
        p += 1;
    }
    None
}

/// Splits `carry` into whole RFC 9639 frames and pushes each complete one
/// (header + payload + trailing CRC-16) to `bus`.
///
/// A frame is confirmed when the next valid frame header is found and the
/// CRC-16 stored in its two preceding bytes matches the frame body; a
/// candidate failing that check was a false sync inside a payload, so the
/// scan simply moves on from it while keeping the current frame start.
fn drain_flac_frames(carry: &mut Vec<u8>, bus: &FlacBus) {
    let mut pos = 0usize; // everything before pos is consumed
    let mut start: Option<(usize, usize)> = None; // (offset, hdr_len)
    let mut scan = 0usize; // next offset to scan for candidates
    while let Some(cand) = find_flac_frame_start(carry, scan) {
        let Some((s, hdr_len)) = start else {
            let hdr_len = parse_flac_frame_header(&carry[cand..]).unwrap_or(0);
            start = Some((cand, hdr_len));
            scan = cand + 1;
            continue;
        };
        if cand < s + hdr_len + 2 {
            scan = cand + 1;
            continue;
        }
        let crc_off = cand - 2;
        let expect = u16::from_be_bytes([carry[crc_off], carry[crc_off + 1]]);
        if crc16_flac(&carry[s..crc_off]) == expect {
            bus.push(Bytes::copy_from_slice(&carry[s..cand]));
            pos = cand;
            start = None;
            scan = cand;
        } else {
            scan = cand + 1;
        }
    }
    if pos > 0 {
        carry.drain(..pos);
    }
    if carry.len() > FLAC_MAX_CARRY {
        carry.clear();
    }
}

/// Splits the leading metadata of a FLAC stream into the canonical 42-byte
/// `fLaC` + STREAMINFO header and the offset where the frame stream starts.
///
/// Extra metadata blocks (VORBIS_COMMENT, PADDING, ...) are stripped: the
/// returned header is always `fLaC` + a last-block STREAMINFO (34 bytes).
/// `Ok(None)` means "more bytes needed"; `Err(())` means "not FLAC".
fn parse_flac_stream_header(data: &[u8]) -> Result<Option<(Bytes, usize)>, ()> {
    if data.len() < 4 {
        return Ok(None);
    }
    if &data[..4] != b"fLaC" {
        return Err(());
    }
    let mut offset = 4usize;
    let mut streaminfo: Option<[u8; 34]> = None;
    loop {
        if offset + 4 > data.len() {
            return Ok(None);
        }
        let hdr = [
            data[offset],
            data[offset + 1],
            data[offset + 2],
            data[offset + 3],
        ];
        let is_last = hdr[0] & 0x80 != 0;
        let block_type = hdr[0] & 0x7F;
        let len = ((hdr[1] as usize) << 16) | ((hdr[2] as usize) << 8) | hdr[3] as usize;
        if offset + 4 + len > data.len() {
            return Ok(None);
        }
        if streaminfo.is_none() {
            // The first metadata block must be STREAMINFO.
            if block_type != 0 || len != 34 {
                return Err(());
            }
            streaminfo = Some(data[offset + 4..offset + 4 + 34].try_into().unwrap());
        }
        offset += 4 + len;
        if is_last {
            break;
        }
    }
    let payload = streaminfo.expect("first block checked");
    let mut header = Vec::with_capacity(42);
    header.extend_from_slice(b"fLaC");
    header.extend_from_slice(&[0x80, 0x00, 0x00, 0x22]);
    header.extend_from_slice(&payload);
    Ok(Some((Bytes::from(header), offset)))
}

/// Length of the FLAC frame header at the start of `data` (including the
/// CRC-8 byte), or `None` when it is not a valid frame header or the bytes
/// are not all there yet.
fn parse_flac_frame_header(data: &[u8]) -> Option<usize> {
    if data.len() < 6 {
        return None;
    }
    if data[0] != 0xFF || (data[1] & 0xFE) != 0xF8 {
        return None;
    }
    let bs_code = data[2] >> 4;
    let sr_code = data[2] & 0x0F;
    let ch_code = data[3] >> 4;
    let ss_code = (data[3] >> 1) & 0x07;
    let reserved_bit = data[3] & 0x01;
    if bs_code == 0 || sr_code == 15 || ch_code > 10 || ss_code == 3 || reserved_bit != 0 {
        return None;
    }
    // Frame/sample number: UTF-8-like coded number, 1..=7 bytes.
    let lead = data[4];
    let num_len = match lead.leading_ones() {
        0 => 1,
        n @ 2..=7 => n as usize,
        _ => return None,
    };
    for i in 1..num_len {
        let b = data.get(4 + i)?;
        if b & 0xC0 != 0x80 {
            return None;
        }
    }
    let mut header_end = 4 + num_len;
    if bs_code == 6 {
        header_end += 1;
    }
    if bs_code == 7 {
        header_end += 2;
    }
    if sr_code == 12 {
        header_end += 1;
    }
    if sr_code == 13 || sr_code == 14 {
        header_end += 2;
    }
    let crc = data.get(header_end)?;
    if crc8_flac(&data[..header_end]) != *crc {
        return None;
    }
    Some(header_end + 1)
}

/// CRC-8 (poly 0x07, init 0x00) as used by FLAC frame headers.
fn crc8_flac(bytes: &[u8]) -> u8 {
    let mut crc = 0u8;
    for &b in bytes {
        crc ^= b;
        for _ in 0..8 {
            crc = if crc & 0x80 != 0 {
                (crc << 1) ^ 0x07
            } else {
                crc << 1
            };
        }
    }
    crc
}

/// CRC-16 (poly 0x8005, init 0x0000) as used by FLAC frame tails.
fn crc16_flac(bytes: &[u8]) -> u16 {
    let mut crc = 0u16;
    for &b in bytes {
        crc ^= (b as u16) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 {
                (crc << 1) ^ 0x8005
            } else {
                crc << 1
            };
        }
    }
    crc
}

async fn drain_stderr(stderr: ChildStderr) {
    let mut lines = tokio::io::BufReader::new(stderr).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        tracing::warn!(target: "tonearm::ffmpeg", "{line}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A syntactically valid MPEG1 Layer III frame: 0xFF 0xFB (MPEG1, L3)
    /// plus 0x90 (128 kbps, 44.1 kHz, no padding), zero-filled payload.
    fn l3_frame(len: usize) -> Vec<u8> {
        let mut frame = vec![0u8; len];
        frame[0] = 0xFF;
        frame[1] = 0xFB;
        frame[2] = 0x90;
        frame
    }

    #[test]
    fn align_mp3_frame_skips_leading_junk_zero_copy() {
        let chunk = Bytes::from(vec![0x11u8, 0x22, 0xFF, 0xFB, 0x90, 0x42]);
        let aligned = align_mp3_frame(chunk.clone());
        assert_eq!(aligned, Bytes::from_static(b"\xff\xfb\x90\x42"));
        // Zero-copy: the slice points two bytes into the original allocation.
        assert_eq!(aligned.as_ptr() as usize, chunk.as_ptr() as usize + 2);
    }

    #[test]
    fn align_mp3_frame_requires_full_sync_bits() {
        // 0xFF 0x7F fails the 0xE0 mask; the real sync starts at byte 2.
        let chunk = Bytes::from(vec![0xFFu8, 0x7F, 0xFF, 0xFB, 0x90]);
        assert_eq!(align_mp3_frame(chunk), Bytes::from_static(b"\xff\xfb\x90"));
    }

    #[test]
    fn align_mp3_frame_without_sync_is_empty() {
        let chunk = Bytes::from(vec![0x00u8; 16]);
        assert!(align_mp3_frame(chunk).is_empty());
    }

    #[test]
    fn mp3_frame_len_matches_the_spec_formula() {
        // MPEG1 L3, 128 kbps, 44.1 kHz -> 144 * 128000 / 44100 = 417 bytes.
        let frame = l3_frame(16);
        let header: [u8; 4] = frame[..4].try_into().unwrap();
        assert_eq!(mp3_frame_len(header), Some(417));
    }

    #[test]
    fn mark_cut_records_the_live_position() {
        let bus = Mp3Bus::new();
        bus.push(Bytes::from_static(b"pre-1"));
        bus.push(Bytes::from_static(b"pre-2"));
        assert_eq!(bus.mark_cut(), 2);
        assert_eq!(bus.current_cut(), 2);
    }

    #[tokio::test]
    async fn subscribers_resume_at_a_fresh_cut() {
        let bus = Mp3Bus::new();
        bus.push(Bytes::from_static(b"pre"));
        bus.mark_cut();
        bus.push(Bytes::from_static(b"post"));
        let mut guard = bus.subscribe(None);
        assert_eq!(guard.seq(), 1); // resume point == the cut
        let chunk = guard.recv().await.unwrap();
        assert_eq!(chunk, Bytes::from_static(b"post"));
    }

    #[tokio::test]
    async fn stale_from_seq_falls_back_to_live_edge() {
        let bus = Mp3Bus::new();
        let total = RESYNC_WINDOW + 10;
        for _ in 0..total {
            bus.push(Bytes::from_static(b"x"));
        }
        // from=5 sits outside RESYNC_WINDOW behind the live edge.
        let mut guard = bus.subscribe(Some(5));
        assert_eq!(guard.seq(), total);
        bus.push(Bytes::from_static(b"live"));
        let chunk = guard.recv().await.unwrap();
        assert_eq!(chunk, Bytes::from_static(b"live"));
    }

    #[tokio::test]
    async fn close_streams_ends_every_guard() {
        let bus = Mp3Bus::new();
        let mut guard = bus.subscribe(None);
        assert_eq!(bus.active_clients(), 1);
        assert_eq!(bus.close_streams(), 1);
        assert!(guard.recv().await.is_none());
        drop(guard);
        assert_eq!(bus.active_clients(), 0);
    }

    #[tokio::test]
    async fn guards_are_raii_counted() {
        let bus = Mp3Bus::new();
        let a = bus.subscribe(None);
        let b = bus.subscribe(None);
        assert_eq!(bus.active_clients(), 2);
        {
            let _c = bus.subscribe(None);
            assert_eq!(bus.active_clients(), 3);
        }
        drop(a);
        drop(b);
        assert_eq!(bus.active_clients(), 0);
    }

    #[tokio::test]
    async fn recv_wakes_on_a_later_push() {
        let bus = Mp3Bus::new();
        let mut guard = bus.subscribe(None);
        let receiver = tokio::spawn(async move { guard.recv().await });
        // Park the receiver on the notify before pushing.
        tokio::task::yield_now().await;
        bus.push(Bytes::from_static(b"late"));
        let chunk = receiver.await.unwrap().unwrap();
        assert_eq!(chunk, Bytes::from_static(b"late"));
    }

    /// A synthetic but CRC-valid FLAC frame: fixed header (block size code 4,
    /// 48 kHz code 4, stereo, 16-bit) + 1-byte frame number + CRC-8 + zero
    /// payload + trailing CRC-16. The false sync is injected *before* the
    /// CRC-16 is computed, so the frame stays CRC-valid.
    fn flac_test_frame(frame_no: u8, inject_false_sync: bool) -> Vec<u8> {
        let mut f = vec![0xFF, 0xF8, 0x44, 0x88, frame_no];
        f.push(crc8_flac(&f));
        f.extend_from_slice(&[0u8; 16]);
        if inject_false_sync {
            f[6] = 0xFF;
            f[7] = 0xF8;
        }
        let crc16 = crc16_flac(&f);
        f.extend_from_slice(&crc16.to_be_bytes());
        f
    }

    /// RFC 9639 UTF-8-like coded frame number: 1..=7 bytes, six bits per
    /// continuation byte under an UTF-8-style lead byte.
    fn encode_flac_utf8(mut n: u64) -> Vec<u8> {
        let len = if n < 0x80 {
            1
        } else if n < 0x800 {
            2
        } else if n < 0x10000 {
            3
        } else if n < 0x200000 {
            4
        } else if n < 0x4000000 {
            5
        } else if n < 0x80000000 {
            6
        } else {
            7
        };
        if len == 1 {
            return vec![n as u8];
        }
        let lead = match len {
            2 => 0xC0,
            3 => 0xE0,
            4 => 0xF0,
            5 => 0xF8,
            6 => 0xFC,
            _ => 0xFE,
        };
        let mut out = vec![0u8; len];
        for i in (0..len).rev() {
            let bits = (n & 0x3F) as u8;
            n >>= 6;
            out[i] = if i == 0 { bits | lead } else { bits | 0x80 };
        }
        out
    }

    /// A synthetic CRC-valid FLAC frame with an arbitrary UTF-8-coded frame
    /// number: fixed header + coded number + CRC-8 + zero payload + CRC-16.
    fn flac_frame_with_number(frame_no: u64) -> Vec<u8> {
        let mut f = vec![0xFF, 0xF8, 0x44, 0x88];
        f.extend_from_slice(&encode_flac_utf8(frame_no));
        f.push(crc8_flac(&f));
        f.extend_from_slice(&[0u8; 16]);
        let crc16 = crc16_flac(&f);
        f.extend_from_slice(&crc16.to_be_bytes());
        f
    }

    #[test]
    fn parse_flac_header_strips_extra_metadata_blocks() {
        let mut stream = b"fLaC".to_vec();
        // STREAMINFO: type 0, len 34, not last.
        stream.extend_from_slice(&[0x00, 0x00, 0x00, 0x22]);
        stream.extend_from_slice(&[0xA5u8; 34]);
        // VORBIS_COMMENT: type 4, len 11.
        let comment = b"artist=test";
        stream.push(0x04);
        stream.extend_from_slice(&(comment.len() as u32).to_be_bytes()[1..]);
        stream.extend_from_slice(comment);
        // PADDING: type 1, len 2, last block.
        stream.extend_from_slice(&[0x81, 0x00, 0x00, 0x02, 0x00, 0x00]);
        let (header, end) = parse_flac_stream_header(&stream).unwrap().unwrap();
        assert_eq!(header.len(), 42);
        assert_eq!(&header[..4], &b"fLaC"[..]);
        assert_eq!(header[4], 0x80); // STREAMINFO block marked last
        assert_eq!(&header[5..8], &[0x00u8, 0x00, 0x22][..]);
        assert_eq!(&header[8..], &[0xA5u8; 34][..]);
        // fLaC + (4+34) + (4+11) + (4+2) = 63.
        assert_eq!(end, 63);
        // Truncated metadata: wait for more bytes instead of failing.
        assert!(parse_flac_stream_header(&stream[..20]).unwrap().is_none());
        // Not FLAC at all.
        assert!(parse_flac_stream_header(b"RIFF\x00\x00\x00\x00").is_err());
    }

    #[tokio::test]
    async fn flac_crc8_and_crc16_validate_real_frame_and_reject_false_sync() {
        let f1 = flac_test_frame(0x00, true);
        let f2 = flac_test_frame(0x01, false);
        let bus = FlacBus::new();
        let mut guard = bus.subscribe(None);
        let mut carry: Vec<u8> = Vec::new();
        carry.extend_from_slice(&f1);
        carry.extend_from_slice(&f2);
        drain_flac_frames(&mut carry, &bus);
        assert_eq!(guard.recv().await.unwrap(), Bytes::from(f1.clone()));
        // Frame 2 stays in the carry until a frame 3 confirms it.
        assert_eq!(carry, f2);
        bus.close_streams();
        assert!(guard.recv().await.is_none());
    }

    #[tokio::test]
    async fn flac_bus_header_and_cut_subscription() {
        let bus = FlacBus::new();
        assert!(bus.header().is_none());
        assert!(bus.wait_header(Duration::from_millis(10)).await.is_none());
        let mut header = b"fLaC".to_vec();
        header.extend_from_slice(&[0x80, 0x00, 0x00, 0x22]);
        header.extend_from_slice(&[0x00u8; 34]);
        let header = Bytes::from(header);
        bus.set_header(header.clone());
        assert_eq!(
            bus.wait_header(Duration::from_millis(50)).await,
            Some(header.clone())
        );
        bus.push(Bytes::from_static(b"pre"));
        bus.mark_cut();
        let frame = Bytes::from_static(b"frame1");
        bus.push(frame.clone());
        let mut guard = bus.subscribe(None);
        assert_eq!(guard.seq(), bus.current_cut());
        assert_eq!(guard.header(), Some(header));
        assert_eq!(guard.recv().await.unwrap(), frame);
        bus.close_streams();
        assert!(guard.recv().await.is_none());
    }

    #[tokio::test]
    async fn flac_utf8_coded_numbers_across_boundaries() {
        // Continuation-style leads and the 8-byte 0xFF are rejected even
        // when the following bytes look like valid continuations.
        for bad_lead in [0x80u8, 0xBF] {
            let mut f = vec![0xFF, 0xF8, 0x44, 0x88, bad_lead, 0x80];
            f.push(crc8_flac(&f));
            assert!(
                parse_flac_frame_header(&f).is_none(),
                "lead {bad_lead:#04x}"
            );
        }
        let mut f = vec![0xFF, 0xF8, 0x44, 0x88, 0xFF];
        f.extend_from_slice(&[0x80; 7]);
        f.push(crc8_flac(&f));
        assert!(parse_flac_frame_header(&f).is_none());

        // Frames across every 127 -> 128-style boundary, all CRC-valid.
        let numbers = [0u64, 127, 128, 2047, 2048, 65535, 65536];
        let mut stream = Vec::new();
        let mut frames = Vec::new();
        for &n in &numbers {
            let f = flac_frame_with_number(n);
            assert!(parse_flac_frame_header(&f).is_some(), "frame {n}");
            stream.extend_from_slice(&f);
            frames.push(f);
        }
        // A trailing frame confirms the last real frame out of the carry.
        let tail = flac_frame_with_number(999_999);
        stream.extend_from_slice(&tail);

        let bus = FlacBus::new();
        let mut guard = bus.subscribe(None);
        let mut carry = stream;
        drain_flac_frames(&mut carry, &bus);
        for expected in &frames {
            let got = guard.recv().await.unwrap();
            assert_eq!(got, Bytes::from(expected.clone()));
        }
        // The tail frame waits in the carry for a successor.
        assert_eq!(carry, tail);

        // 300 sequential frames crossing the 127 -> 128 boundary, fed in
        // 4096-byte chunks: the last frame stays unconfirmed, so exactly
        // 299 come out of the bus.
        let mut stream = Vec::new();
        for n in 0..300u64 {
            stream.extend_from_slice(&flac_frame_with_number(n));
        }
        let bus = FlacBus::new();
        let mut guard = bus.subscribe(None);
        let mut carry = Vec::new();
        for chunk in stream.chunks(4096) {
            carry.extend_from_slice(chunk);
            drain_flac_frames(&mut carry, &bus);
        }
        let mut count = 0usize;
        while let Ok(Some(_)) = tokio::time::timeout(Duration::from_millis(100), guard.recv()).await
        {
            count += 1;
        }
        assert_eq!(count, 299);
    }
}
