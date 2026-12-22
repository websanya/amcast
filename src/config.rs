use clap::Parser;
use std::net::SocketAddr;
use std::path::PathBuf;

#[derive(Debug, Clone, Parser)]
#[command(
    name = "tonearm",
    version,
    about = "Headless Apple Music HTTP/Icecast audio & REST/SSE bridge via Chrome and MusicKit JS v3"
)]
pub struct Config {
    /// Listen address for HTTP API and /live.mp3 stream (loopback by default).
    #[arg(long, env = "TONEARM_BIND", default_value = "127.0.0.1:18102")]
    pub bind: SocketAddr,

    /// Optional public base URL used when generating stream_url (defaults to http://<bind>).
    #[arg(long, env = "TONEARM_PUBLIC_URL")]
    pub public_url: Option<String>,

    /// Bearer token required for non-loopback binds (fail-closed if omitted on non-loopback).
    #[arg(long, env = "TONEARM_API_TOKEN")]
    pub api_token: Option<String>,

    /// Optional read-only token scoped exclusively to `/live.mp3` (safe for query URLs on speakers).
    #[arg(long, env = "TONEARM_STREAM_TOKEN")]
    pub stream_token: Option<String>,

    /// Allow unauthenticated access on non-loopback binds (use ONLY on trusted private LAN/WireGuard).
    #[arg(long, env = "TONEARM_ALLOW_INSECURE_LAN", default_value_t = false)]
    pub allow_insecure_lan: bool,

    /// Chrome DevTools Protocol port (always bound strictly to 127.0.0.1).
    #[arg(long, env = "TONEARM_CDP_PORT", default_value_t = 9222)]
    pub cdp_port: u16,

    /// Persistent Chrome user-data-dir storing the user's Apple ID session (0700).
    #[arg(
        long,
        env = "TONEARM_CHROME_PROFILE",
        default_value = "/var/lib/tonearm/chrome-profile"
    )]
    pub chrome_profile: PathBuf,

    /// Path to google-chrome-stable binary (auto-detected if omitted).
    #[arg(long, env = "TONEARM_CHROME_BIN")]
    pub chrome_bin: Option<String>,

    /// Optional directory with lexicon override JSON files (merged ahead of the built-ins).
    #[arg(long, env = "TONEARM_LEXICON_DIR")]
    pub lexicon_dir: Option<PathBuf>,

    /// PulseAudio / PipeWire null-sink name.
    #[arg(long, env = "TONEARM_PULSE_SINK", default_value = "apple_music")]
    pub pulse_sink: String,

    /// MP3 stream bitrate in kbps (128, 192, 256, 320).
    #[arg(long, env = "TONEARM_BITRATE_KBPS", default_value_t = 320)]
    pub bitrate_kbps: u32,

    /// Initial Apple Music URL to load in headless Chrome.
    #[arg(
        long,
        env = "TONEARM_START_URL",
        default_value = "https://music.apple.com/search"
    )]
    pub start_url: String,

    /// Idle watchdog pause threshold in seconds when 0 HTTP stream clients are connected.
    #[arg(long, env = "TONEARM_IDLE_PAUSE_SECS", default_value_t = 20)]
    pub idle_pause_secs: u64,

    /// Nightly soft Chrome restart hour (local time, 0-23). Set >=24 to disable.
    #[arg(long, env = "TONEARM_NIGHTLY_HOUR", default_value_t = 4)]
    pub nightly_hour: u32,

    /// Nightly soft Chrome restart minute (local time, 0-59).
    #[arg(long, env = "TONEARM_NIGHTLY_MINUTE", default_value_t = 30)]
    pub nightly_minute: u32,

    /// Prewarm Chrome and audio capture pipeline immediately on startup.
    #[arg(long, env = "TONEARM_PREWARM", default_value_t = true)]
    pub prewarm: bool,
}

impl Config {
    pub fn stream_base_url(&self) -> String {
        if let Some(ref pub_url) = self.public_url {
            return pub_url.trim_end_matches('/').to_string();
        }
        format!("http://{}", self.bind)
    }

    pub fn validate(&self) -> anyhow::Result<()> {
        let is_loopback = self.bind.ip().is_loopback();
        let has_token = self
            .api_token
            .as_deref()
            .is_some_and(|t| !t.trim().is_empty());
        if !is_loopback && !has_token && !self.allow_insecure_lan {
            anyhow::bail!(
                "refusing to bind {} without TONEARM_API_TOKEN (set --api-token or --allow-insecure-lan for private WireGuard/LAN)",
                self.bind
            );
        }
        if !(64..=320).contains(&self.bitrate_kbps) {
            anyhow::bail!("bitrate_kbps must be between 64 and 320");
        }
        Ok(())
    }
}
