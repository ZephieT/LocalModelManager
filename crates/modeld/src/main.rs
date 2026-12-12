//! modeld: headless Local Model Manager daemon.
//! Runs the gateway, management API and web UI without the desktop shell.

use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt().with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"))).init();
    if std::env::args().any(|a| a == "--version" || a == "-V") {
        println!("modeld {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    lmm_core::run(shutdown_signal()).await
}

/// Ctrl-C, or SIGTERM from `kill`, launchd or systemd: either way the models are unloaded first.
async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        match signal(SignalKind::terminate()) {
            Ok(mut term) => {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = term.recv() => {}
                }
            }
            Err(_) => {
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
