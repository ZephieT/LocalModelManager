//! Model discovery for explicitly configured OpenAI-compatible services.
//! Only other Managers advertise a live catalog. Never probe arbitrary
//! additional endpoints or send a key to a URL supplied by the catalog.
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use crate::clients::ClientModel;
use crate::config::RemoteServer;
use crate::detect::running::{check_service, ServiceStatus};
use crate::Manager;

#[derive(Clone, PartialEq)]
pub(crate) struct Catalog {
    pub status: ServiceStatus,
    pub manager: bool,
    /// The other Manager's API version; 1 when its catalog doesn't say (1.1.x).
    pub api_version: Option<u32>,
    pub models: Vec<(String, Option<ClientModel>)>,
}

/// How another Manager's API version relates to ours. Both directions keep working:
/// changes within the contract are additive, and fields a side doesn't know are ignored.
pub(crate) fn compatibility(theirs: u32) -> &'static str {
    match theirs.cmp(&crate::API_VERSION) {
        std::cmp::Ordering::Equal => "same",
        std::cmp::Ordering::Less => "older",
        std::cmp::Ordering::Greater => "newer",
    }
}

impl Catalog {
    pub async fn fetch(mgr: &Manager, server: &RemoteServer, known: bool) -> Self {
        let base = server.base_url.trim_end_matches('/');
        let mut req = mgr.http.get(format!("{base}/models")).timeout(Duration::from_secs(3));
        if let Some(key) = &server.api_key {
            req = req.bearer_auth(key);
        }
        let (_, ids, data) = match check_service(req).await {
            Ok(reply) => reply,
            Err(status) => return Self { status, manager: known || server.lmm_catalog, api_version: None, models: vec![] },
        };
        let manager = data["lmm_catalog"] == 1;
        let api_version = manager.then(|| data["lmm_api"].as_u64().and_then(|v| u32::try_from(v).ok()).unwrap_or(1));
        let invalid = Self { status: ServiceStatus::InvalidResponse, manager: true, api_version: None, models: vec![] };
        if !manager && server.lmm_catalog {
            return invalid;
        }
        let mut models = Vec::with_capacity(ids.len());
        for (index, id) in ids.into_iter().enumerate() {
            let info = if manager {
                let Some(model) = ClientModel::remote(&data["data"][index]) else { return invalid };
                Some(model)
            } else {
                None
            };
            models.push((id, info));
        }
        Self { status: ServiceStatus::Online, manager, api_version, models }
    }
}

pub(crate) async fn watch(mgr: Arc<Manager>) {
    loop {
        tokio::time::sleep(Duration::from_secs(10)).await;
        let servers = mgr.config.read().await.remote_servers.clone();
        let mut changes = HashMap::new();
        for server in &servers {
            let current = mgr.remotes.read().await.get(&server.name).filter(|c| c.manager).cloned();
            let Some(current) = current else { continue };
            let next = Catalog::fetch(&mgr, server, true).await;
            if next != current {
                changes.insert(server.name.clone(), (current, next));
            }
        }
        if changes.is_empty() {
            continue;
        }
        // A user may have rescanned, removed a server or replaced its key while
        // the HTTP request was in flight. Do not resurrect that old connection.
        let _settings = mgr.settings_lock.lock().await;
        if mgr.config.read().await.remote_servers != servers {
            continue;
        }
        let mut remotes = mgr.remotes.write().await;
        let mut changed = false;
        for (name, (previous, next)) in changes {
            if remotes.get(&name) == Some(&previous) {
                remotes.insert(name, next);
                changed = true;
            }
        }
        if changed {
            let found = mgr.running_found.read().await.clone();
            mgr.register_external(&servers, &found, &remotes).await;
            mgr.clients_changed.notify_one();
            drop(remotes);
            mgr.events.emit(crate::events::Draft::new("models_changed", "a connected server's model list changed").reason("remote"));
        }
    }
}
