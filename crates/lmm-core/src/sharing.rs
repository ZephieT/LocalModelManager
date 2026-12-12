//! Opt-in inference on private IPv4 interfaces. The management router is
//! never mounted on these listeners, even when this machine is the caller.
use std::collections::{BTreeMap, BTreeSet};
use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use subtle::ConstantTimeEq;
use tokio::sync::oneshot;

use crate::{config, server, Manager};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct SharedModel {
    pub file: PathBuf,
    pub engine: String,
    pub program: PathBuf,
    pub prefix: Vec<String>,
}

#[derive(Default, Serialize, Deserialize)]
pub(crate) struct Preferences {
    enabled: bool,
    // Reusing a catalog id for another file/program must not inherit consent.
    models: BTreeMap<String, SharedModel>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Update {
    pub enabled: bool,
    pub models: Option<BTreeSet<String>>,
}

#[derive(Default)]
pub(crate) struct Sharing {
    prefs: Preferences,
    key: Option<String>,
    listeners: BTreeMap<Ipv4Addr, oneshot::Sender<()>>,
    errors: Vec<String>,
}

fn addresses() -> BTreeSet<Ipv4Addr> {
    let networks = sysinfo::Networks::new_with_refreshed_list();
    networks
        .values()
        .flat_map(|n| n.ip_networks())
        .filter_map(|n| match n.addr {
            std::net::IpAddr::V4(ip) if ip.is_private() => Some(ip),
            _ => None,
        })
        .collect()
}

fn key_file(dir: &Path, create: bool, rotate: bool) -> Result<String> {
    let path = dir.join("sharing.key");
    if rotate || (create && !path.try_exists()?) {
        let mut bytes = [0u8; 32];
        getrandom::fill(&mut bytes).map_err(|_| anyhow::anyhow!("cannot generate key"))?;
        let key: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        config::atomic_write(&path, key.as_bytes())?;
    }
    let metadata = path.symlink_metadata()?;
    ensure!(metadata.is_file() && metadata.len() == 64, "invalid key file");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        ensure!(metadata.permissions().mode() & 0o077 == 0, "key must be private");
    }
    let key = std::fs::read_to_string(path)?;
    ensure!(key.bytes().all(|b| b.is_ascii_hexdigit()), "invalid key");
    Ok(key)
}

impl Sharing {
    pub fn read(dir: &Path) -> Self {
        let prefs = match config::read_json::<Preferences>(&dir.join("sharing.json")) {
            Ok(prefs) => prefs.unwrap_or_default(),
            Err(_) => return Self { errors: vec!["configuration".into()], ..Self::default() },
        };
        let mut state = Self { prefs, ..Self::default() };
        if state.prefs.enabled && (state.prefs.models.is_empty() || !config::issues(dir).is_empty()) {
            state.stop("configuration");
        } else if state.prefs.enabled || dir.join("sharing.key").exists() {
            let _ = state.ensure_key(dir, false, false);
        }
        state
    }

    fn stop(&mut self, reason: &str) {
        self.prefs.enabled = false;
        self.listeners.clear();
        self.key = None;
        self.errors = vec![reason.to_string()];
    }

    fn ensure_key(&mut self, dir: &Path, create: bool, rotate: bool) -> Result<()> {
        match key_file(dir, create, rotate) {
            Ok(key) => {
                self.key = Some(key);
                Ok(())
            }
            Err(e) => {
                self.stop("key");
                Err(e)
            }
        }
    }

    pub fn authenticate(&self, presented: &str) -> bool {
        self.prefs.enabled && self.key.as_ref().is_some_and(|key| bool::from(key.as_bytes().ct_eq(presented.as_bytes())))
    }

    // Reject new calls immediately on a damaged file, even between network refreshes.
    pub fn ready(&mut self, dir: &Path) -> bool {
        if !self.prefs.enabled {
            return false;
        }
        if !config::issues(dir).is_empty() {
            self.stop("configuration");
            return false;
        }
        // Rotation via the management API updates disk and memory under the
        // same lock. An unexpected external replacement requires a local check.
        match key_file(dir, false, false) {
            Ok(key) if self.key.as_ref() == Some(&key) => true,
            _ => {
                self.stop("key");
                false
            }
        }
    }

    pub fn authorized(&self, id: &str) -> Option<SharedModel> {
        if !self.prefs.enabled || self.key.is_none() {
            return None;
        }
        self.prefs.models.get(id).cloned()
    }

    pub fn reveal(&mut self, dir: &Path, rotate: bool) -> Result<String> {
        ensure!(rotate || self.prefs.enabled, "sharing disabled");
        self.ensure_key(dir, false, rotate)?;
        if rotate {
            self.errors.clear();
        }
        self.key.clone().ok_or_else(|| anyhow::anyhow!("key unavailable"))
    }

    pub fn update(&mut self, dir: &Path, request: Update, candidates: &BTreeMap<String, SharedModel>) -> Result<()> {
        let mut models = self.prefs.models.clone();
        if let Some(ids) = request.models {
            models.clear();
            for id in ids {
                let candidate = candidates.get(&id).ok_or_else(|| anyhow::anyhow!("not shareable"))?;
                models.insert(id, candidate.clone());
            }
        }
        if request.enabled {
            ensure!(!models.is_empty(), "select a model");
            if !config::issues(dir).is_empty() {
                self.stop("configuration");
                anyhow::bail!("configuration needs repair");
            }
            self.ensure_key(dir, true, false)?;
        }
        let prefs = Preferences { enabled: request.enabled, models };
        if let Err(e) = config::save_json(&dir.join("sharing.json"), &prefs) {
            self.stop("configuration");
            return Err(e);
        }
        self.prefs = prefs;
        self.errors.clear();
        if !self.prefs.enabled {
            self.listeners.clear();
        }
        Ok(())
    }

    pub fn status(&self, candidates: &BTreeMap<String, SharedModel>, port: u16) -> Value {
        let models: Vec<_> = candidates.iter().filter(|(id, model)| self.prefs.models.get(*id) == Some(*model)).map(|(id, _)| id).collect();
        let urls: Vec<_> = self.listeners.keys().map(|ip| format!("http://{ip}:{port}")).collect();
        json!({"enabled":self.prefs.enabled, "addresses":urls, "models":models,
            "available": candidates.keys().collect::<Vec<_>>(), "key_ready":self.key.is_some(),
            "errors":self.errors, "unavailable_count":self.prefs.models.len()-models.len()})
    }

    /// Dropping a sender closes just that listener. Existing streams drain,
    /// but all new requests (including keep-alive) still pass the live guard.
    pub async fn refresh(&mut self, mgr: &Arc<Manager>) {
        if !self.ready(&mgr.config_dir) {
            return;
        }
        let desired = addresses();
        self.listeners.retain(|ip, stop| desired.contains(ip) && !stop.is_closed());
        self.errors.clear();
        if desired.is_empty() {
            self.errors.push("no_network".into());
        }
        let port = mgr.config.read().await.gateway_port;
        for ip in desired {
            if self.listeners.contains_key(&ip) {
                continue;
            }
            let listener = match tokio::net::TcpListener::bind((ip, port)).await {
                Ok(socket) => socket,
                Err(e) => {
                    self.errors.push(format!("{ip}:{port} ({})", e.kind()));
                    continue;
                }
            };
            let router = server::lan_router(mgr.clone());
            let (tx, rx) = oneshot::channel();
            self.listeners.insert(ip, tx);
            tokio::spawn(async move {
                let service = router.into_make_service_with_connect_info::<SocketAddr>();
                if let Err(e) = axum::serve(listener, service)
                    .with_graceful_shutdown(async {
                        let _ = rx.await;
                    })
                    .await
                {
                    tracing::warn!("LAN listener stopped: {e}");
                }
            });
        }
    }

    pub fn pause_after_repair(&mut self, dir: &Path) -> Result<()> {
        self.shutdown();
        if dir.join("sharing.json").is_file() && !config::issues(dir).iter().any(|i| i.name == "sharing.json") {
            config::save_json(&dir.join("sharing.json"), &self.prefs)?;
        }
        Ok(())
    }

    pub fn shutdown(&mut self) {
        self.prefs.enabled = false;
        self.listeners.clear();
    }
}

pub(crate) async fn watch(mgr: Arc<Manager>) {
    loop {
        mgr.sharing.lock().await.refresh(&mgr).await;
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

pub(crate) async fn candidate(mgr: &Manager, id: &str) -> Option<SharedModel> {
    let params = mgr.effective_params(id, None).await;
    let (spec, _, _) = mgr.plan_launch(id, &params, 0).await.ok()?;
    let model = spec.shared_model?;
    let instances = mgr.instances.read().await;
    if instances.get(id).is_some_and(|i| i.shared_model.as_ref() != Some(&model)) {
        return None;
    }
    Some(model)
}

pub(crate) async fn candidates(mgr: &Manager) -> BTreeMap<String, SharedModel> {
    let mut result = BTreeMap::new();
    let entries = mgr.catalog.read().await.clone();
    for entry in entries.into_iter().filter(|e| !e.is_draft && e.path.is_some() && !e.engines.is_empty()) {
        if let Some(model) = candidate(mgr, &entry.id).await {
            result.insert(entry.id, model);
        }
    }
    result
}

pub(crate) async fn visible(mgr: &Manager) -> Vec<(String, String)> {
    let mut result = Vec::new();
    let models = mgr.sharing.lock().await.prefs.models.clone();
    for (id, approved) in models {
        if candidate(mgr, &id).await.as_ref() == Some(&approved) && mgr.sharing.lock().await.authorized(&id).as_ref() == Some(&approved) {
            result.push((id, approved.engine));
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sharing_requires_consent_and_a_private_persistent_key() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let mut state = Sharing::read(dir);
        let choices = BTreeMap::from([(
            "test".into(),
            SharedModel { file: dir.join("model.gguf"), program: dir.join("llama-server"), engine: "llamacpp".into(), prefix: vec![] },
        )]);
        assert!(state.update(dir, Update { enabled: true, models: None }, &choices).is_err());
        assert!(!dir.join("sharing.key").exists());
        state.update(dir, Update { enabled: true, models: Some(BTreeSet::from(["test".into()])) }, &choices).unwrap();
        let original = state.reveal(dir, false).unwrap();
        assert_eq!(original.len(), 64);
        assert!(!state.status(&choices, 11500).to_string().contains(&original));
        assert!(state.authorized("test").is_some());
        assert!(state.authorized("other").is_none());
        state.update(dir, Update { enabled: false, models: None }, &choices).unwrap();
        assert!(!state.authenticate(&original));
        state.update(dir, Update { enabled: true, models: None }, &choices).unwrap();
        assert!(state.authenticate(&original));
        let next = state.reveal(dir, true).unwrap();
        assert!(!state.authenticate(&original));
        assert!(Sharing::read(dir).authenticate(&next));
        std::fs::write(dir.join("sharing.key"), "truncated").unwrap();
        assert!(state.reveal(dir, false).is_err());
        assert!(!state.prefs.enabled);
        assert!(!Sharing::read(dir).authenticate(&next));
    }
}
