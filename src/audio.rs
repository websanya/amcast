//! The MP3 chunk bus and the PulseAudio capture pipeline feeding it.
//!
//! [`Mp3Bus`] is a bounded ring of sequence-stamped MP3 chunks with
//! resume-points; [`start_capture`] fills it from a `parec | ffmpeg` pipeline
//! capturing a sink monitor.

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
use tokio::io::{AsyncBufReadExt, AsyncReadExt};
use tokio::process::{Child, ChildStderr, ChildStdout, Command as AsyncCommand};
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

/// Owns one `parec | ffmpeg` pipeline; stopping it kills the whole group.
pub struct CaptureHandle {
    pgid: u32,
    parec: Child,
    ffmpeg: Child,
    reader: JoinHandle<()>,
    stderr_drainer: Option<JoinHandle<()>>,
}

impl CaptureHandle {
    /// Process-group id of the pipeline (== the parec pid).
    #[allow(dead_code)]
    pub fn pgid(&self) -> u32 {
        self.pgid
    }

    pub fn is_alive(&mut self) -> bool {
        matches!(self.ffmpeg.try_wait(), Ok(None)) && matches!(self.parec.try_wait(), Ok(None))
    }

    /// SIGTERM the group, wait up to 2 s, SIGKILL survivors, reap, and stop
    /// the readers.
    pub async fn stop(&mut self) {
        let pgid = Pid::from_raw(self.pgid as i32);
        let _ = killpg(pgid, Signal::SIGTERM);
        let clean = matches!(
            tokio::time::timeout(Duration::from_secs(2), self.ffmpeg.wait()).await,
            Ok(Ok(_)),
        );
        if !clean {
            let _ = killpg(pgid, Signal::SIGKILL);
        }
        let _ = self.ffmpeg.wait().await;
        let _ = self.parec.wait().await;
        self.reader.abort();
        let _ = (&mut self.reader).await;
        if let Some(drainer) = self.stderr_drainer.take() {
            drainer.abort();
            let _ = drainer.await;
        }
    }
}

/// Spawns `parec | ffmpeg` capturing `{sink_name}.monitor` as raw s16le
/// 48 kHz stereo and encoding it to MP3 into `bus`.
pub fn start_capture(
    sink_name: &str,
    bitrate_kbps: u32,
    bus: Arc<Mp3Bus>,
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
    let parec_stdout: Stdio = parec
        .stdout
        .take()
        .context("parec stdout was not piped")?
        .try_into()?;
    let mut ffmpeg = AsyncCommand::new("ffmpeg")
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
        .stdin(parec_stdout)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(pgid as i32)
        .kill_on_drop(true)
        .spawn()
        .context("spawning ffmpeg")?;

    let stdout = ffmpeg
        .stdout
        .take()
        .context("ffmpeg stdout was not piped")?;
    let reader = tokio::spawn(read_mp3_stream(stdout, bus));
    let stderr_drainer = ffmpeg
        .stderr
        .take()
        .map(|stderr| tokio::spawn(drain_stderr(stderr)));
    Ok(CaptureHandle {
        pgid,
        parec,
        ffmpeg,
        reader,
        stderr_drainer,
    })
}

const CHUNK: usize = 4096;
/// A carry bigger than this means the stream never produced a sync point.
const MAX_CARRY: usize = 1 << 20;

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
}
