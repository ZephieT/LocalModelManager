//! Core of Local Model Manager: model and engine detection, process management,
//! the unified gateway and the management API.

mod clients;
pub mod config;
pub mod detect;
pub mod drain;
pub mod engine;
pub mod events;
mod firewall;
mod ids;
#[cfg(windows)]
mod job;
pub mod jobs;
pub mod manager;
pub mod monitor;
mod network;
mod open_webui;
mod opencode;
pub mod orphans;
pub mod other_programs;
mod pairing;
pub mod process;
pub mod prompt_cache;
mod reasoning;
mod remote;
pub mod requests;
pub mod server;
mod sharing;
pub mod tune;
pub mod updates;
pub mod wizard;

use std::sync::Arc;

use anyhow::{Context, Result};

pub use manager::Manager;

/// Version of the contract clients and other Managers rely on: the gateway's
/// requests and answers, the shared catalog and the management API. Separate
/// from the app version and from the config files' schema version. Within one
/// version, changes are additive and readers ignore fields they don't know.
/// 1 is what 1.1.x served without saying so.
pub const API_VERSION: u32 = 2;

/// Starts the manager, scans the machine and serves the gateway until `shutdown`
/// resolves. Unloads every managed model before returning.
pub async fn run(shutdown: impl std::future::Future<Output = ()> + Send + 'static) -> Result<()> {
    let mgr = Manager::new(config::config_dir()).await?;
    serve(mgr, shutdown).await
}

pub async fn serve(mgr: Arc<Manager>, shutdown: impl std::future::Future<Output = ()> + Send + 'static) -> Result<()> {
    let listener = bind(&mgr).await?;
    serve_on(listener, mgr, shutdown).await
}

/// The shell can reuse a daemon from this release with the same config.
pub async fn compatible_gateway(mgr: &Manager) -> bool {
    let port = mgr.config.read().await.gateway_port;
    let url = format!("http://127.0.0.1:{port}/lmm/status");
    let Ok(response) = mgr.http.get(&url).timeout(std::time::Duration::from_secs(2)).send().await else {
        return false;
    };
    if response.url().as_str() != url || !response.status().is_success() {
        return false;
    }
    let Ok(status) = response.json::<serde_json::Value>().await else {
        return false;
    };
    status["version"] == env!("CARGO_PKG_VERSION") && status["config_dir"].as_str() == mgr.config_dir.to_str()
}

/// Opens the gateway's listening socket.
pub async fn bind(mgr: &Manager) -> Result<tokio::net::TcpListener> {
    let bind = "127.0.0.1";
    let port = mgr.config.read().await.gateway_port;
    tokio::net::TcpListener::bind((bind, port)).await.with_context(|| format!("cannot listen on {bind}:{port}; is another copy running?"))
}

pub async fn serve_on(
    listener: tokio::net::TcpListener,
    mgr: Arc<Manager>,
    shutdown: impl std::future::Future<Output = ()> + Send + 'static,
) -> Result<()> {
    let addr = listener.local_addr()?;
    anyhow::ensure!(addr.ip().is_loopback(), "management listener must use loopback");
    mgr.config.write().await.gateway_port = addr.port();
    let (bind, port) = (addr.ip(), addr.port());
    tracing::info!("gateway on http://{bind}:{port}  (OpenAI: /v1, Ollama: /api, UI: /)");
    mgr.requests.begin().await;
    tokio::spawn(manager::Manager::idle_sweeper(mgr.clone()));
    tokio::spawn(monitor::sampler(mgr.clone()));
    tokio::spawn(manager::Manager::stray_watch(mgr.clone()));
    tokio::spawn(clients::watch(mgr.clone()));
    let lan = tokio::spawn(sharing::watch(mgr.clone()));
    let remotes = tokio::spawn(remote::watch(mgr.clone()));
    let app = server::router(mgr.clone());
    let mgr_for_shutdown = mgr.clone();
    let stop = async move {
        shutdown.await;
        // Open event streams never end by themselves; graceful shutdown waits for them.
        mgr_for_shutdown.events.close();
        lan.abort();
        remotes.abort();
        mgr_for_shutdown.sharing.lock().await.shutdown();
    };
    axum::serve(listener, app.into_make_service_with_connect_info::<std::net::SocketAddr>()).with_graceful_shutdown(stop).await?;
    tracing::info!("stopping models");
    mgr.unload_all().await;
    mgr.requests.finish().await;
    Ok(())
}
