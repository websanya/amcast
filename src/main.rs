//! tonearm binary: wires config, the Chrome supervisor, the MusicKit service,
//! the watchdog and the HTTP surface together, then tears everything down in
//! order on shutdown.

mod audio;
mod cdp;
mod config;
mod facet;
mod http;
mod mcp;
mod musickit;
mod refs;
mod session;
mod supervisor;
mod voice;

use std::sync::Arc;

use clap::Parser;

use config::Config;
use musickit::MusicKitService;
use supervisor::{ChromeSupervisor, SupervisorConfig};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let config = Config::parse();
    config.validate()?;

    // Optional lexicon overrides (--lexicon-dir / TONEARM_LEXICON_DIR).
    if let Some(dir) = config.lexicon_dir.as_deref() {
        match facet::load_lexicon_overrides(dir) {
            Ok(count) if count > 0 => {
                tracing::info!(count, dir = %dir.display(), "loaded lexicon overrides");
            }
            Ok(_) => {
                tracing::debug!(dir = %dir.display(), "lexicon override dir is empty");
            }
            Err(err) => {
                tracing::warn!(error = %err, dir = %dir.display(), "lexicon overrides not loaded");
            }
        }
    }

    // The Chrome profile holds the Apple ID session; keep it owner-only.
    std::fs::create_dir_all(&config.chrome_profile)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(
            &config.chrome_profile,
            std::fs::Permissions::from_mode(0o700),
        )?;
    }

    let supervisor = Arc::new(ChromeSupervisor::new(SupervisorConfig {
        chrome_bin: config.chrome_bin.clone(),
        user_data_dir: config.chrome_profile.clone(),
        remote_debugging_port: config.cdp_port,
        sink: config.pulse_sink.clone(),
        bitrate_kbps: config.bitrate_kbps,
        music_url: config.start_url.clone(),
        musickit_js: musickit::RUNTIME_JS.to_string(),
    }));

    let service = Arc::new(MusicKitService::new(
        config.clone(),
        Arc::clone(&supervisor),
    ));

    if config.prewarm {
        let warm = Arc::clone(&supervisor);
        tokio::spawn(async move {
            match warm.ensure_started().await {
                Ok(()) => tracing::info!("prewarm: pipeline up"),
                Err(err) => tracing::warn!(error = %err, "prewarm failed"),
            }
        });
    }

    let _watchdog = MusicKitService::spawn_watchdog(Arc::clone(&service));

    if config.nightly_hour < 24 {
        let _nightly = ChromeSupervisor::spawn_nightly_restart(
            Arc::clone(&supervisor),
            config.nightly_hour,
            config.nightly_minute,
            service.play_lock(),
        );
    }

    let listener = tokio::net::TcpListener::bind(config.bind).await?;
    tracing::info!(
        addr = %config.bind,
        stream = %service.stream_url(),
        "tonearm listening"
    );

    axum::serve(listener, http::router(Arc::clone(&service)))
        .with_graceful_shutdown(shutdown_signal())
        .await?;

    // HTTP is down; drain the player, then the pipeline.
    service.shutdown().await;
    supervisor.shutdown().await;
    tracing::info!("tonearm stopped");
    Ok(())
}

/// Resolves on Ctrl-C or SIGTERM.
async fn shutdown_signal() {
    #[cfg(unix)]
    {
        let terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .map(|mut sig| async move {
                sig.recv().await;
            });
        match terminate {
            Ok(fut) => {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = fut => {}
                }
            }
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    "SIGTERM listener unavailable, waiting for Ctrl-C only"
                );
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
    tracing::info!("shutdown signal received");
}
