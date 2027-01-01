//! Opt-in inference for other devices: on private IPv4 interfaces and, when switched on,
//! this computer's Tailscale and private IPv6 addresses (see `network`). The management
//! router is never mounted on these listeners, even when this machine is the caller.
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tokio::sync::oneshot;

use crate::{
    clients::{self, ClientModel},
    config,
    network::{Interfaces, Network},
    pairing::{Moment, Pairing},
    server, Manager,
};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct SharedModel {
    pub file: PathBuf,
    pub engine: String,
    pub program: PathBuf,
    pub prefix: Vec<String>,
}

// Only the approved identity is persisted. Recompute client capabilities
// from the running instance or its current launch plan on each discovery.
type Candidates = BTreeMap<String, (SharedModel, ClientModel)>;

#[derive(Clone, Default, Serialize, Deserialize)]
pub(crate) struct Preferences {
    enabled: bool,
    // Reusing a catalog id for another file/program must not inherit consent.
    models: BTreeMap<String, SharedModel>,
    #[serde(default)]
    devices: BTreeMap<String, Device>,
    /// Also listen on this computer's Tailscale address.
    #[serde(default)]
    tailscale: bool,
    /// Also listen on private IPv6 addresses.
    #[serde(default)]
    ipv6: bool,
}

#[derive(Clone, Serialize, Deserialize)]
struct Device {
    name: String,
    models: BTreeSet<String>,
    digest: [u8; 32],
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DeviceEdit {
    name: String,
    models: BTreeSet<String>,
}

#[derive(Clone)]
pub(crate) enum Principal {
    Shared([u8; 32]),
    Device(String),
}

tokio::task_local! {
    pub(crate) static PRINCIPAL: Principal;
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Update {
    pub enabled: bool,
    pub models: Option<BTreeSet<String>>,
    #[serde(default)]
    pub tailscale: Option<bool>,
    #[serde(default)]
    pub ipv6: Option<bool>,
}

/// Why `POST /pair` gave no key. A missing, expired, used and wrong code all look the same.
#[derive(Debug, PartialEq)]
pub(crate) enum PairError {
    Rejected,
    Unavailable,
}

#[derive(Default)]
pub(crate) struct Sharing {
    prefs: Preferences,
    key: Option<String>,
    listeners: BTreeMap<IpAddr, (Network, oneshot::Sender<()>)>,
    errors: Vec<String>,
    recent: VecDeque<Visit>,
    pairing: Option<Pairing>,
    interfaces: Interfaces,
}

#[derive(Serialize)]
pub(crate) struct Access {
    pub device: Option<String>,
    started_ms: u64,
    address: IpAddr,
    api: &'static str,
    inference: bool,
    model: Option<String>,
    effort: Option<String>,
    pub status: Option<u16>,
    pub result: &'static str,
}

pub(crate) type Visit = Arc<Mutex<Access>>;

tokio::task_local! {
    pub(crate) static VISIT: Visit;
}

/// Identifies the shared device behind the current request. Devices that use the
/// common key are told apart by address.
pub(crate) fn caller() -> Result<String> {
    let address = VISIT.try_with(|visit| visit.lock().unwrap().address).ok();
    PRINCIPAL
        .try_with(|p| match p {
            Principal::Device(id) => format!("device:{id}"),
            Principal::Shared(_) => format!("address:{}", address.map(|a| a.to_string()).unwrap_or_default()),
        })
        .map_err(|_| crate::manager::ModelUnavailable.into())
}

/// Who the request being handled comes from. The shared listener sets the scopes this
/// reads, so without them it is this computer.
pub(crate) fn requester() -> crate::requests::Caller {
    match PRINCIPAL.try_with(Clone::clone) {
        Err(_) => crate::requests::Caller::local(),
        Ok(principal) => crate::requests::Caller {
            origin: "lan",
            device_id: match principal {
                Principal::Device(id) => Some(id),
                Principal::Shared(_) => None,
            },
            device: VISIT.try_with(|visit| visit.lock().unwrap().device.clone()).ok().flatten(),
        },
    }
}

// Only copy catalog identifiers and validated options, never arbitrary request fields.
pub(crate) fn record_model(id: &str, effort: Option<&str>) {
    let _ = VISIT.try_with(|visit| {
        let mut row = visit.lock().unwrap();
        row.model = Some(id.to_owned());
        row.effort = effort.map(str::to_owned);
    });
}

// The default Windows config directory can roam. Protect the key for
// the current Windows user even if the file is copied elsewhere.
#[cfg(windows)]
fn windows_key(mut data: Vec<u8>, protect: bool) -> Result<Vec<u8>> {
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB};
    let input = CRYPT_INTEGER_BLOB { cbData: data.len().try_into()?, pbData: data.as_mut_ptr() };
    let mut output = CRYPT_INTEGER_BLOB::default();
    // SAFETY: input remains valid for the call. DPAPI owns the output
    // allocation until we copy it and release it with LocalFree.
    unsafe {
        let ok = if protect {
            CryptProtectData(&input, null(), null(), null(), null(), CRYPTPROTECT_UI_FORBIDDEN, &mut output)
        } else {
            CryptUnprotectData(&input, null_mut(), null(), null(), null(), CRYPTPROTECT_UI_FORBIDDEN, &mut output)
        };
        ensure!(ok != 0 && !output.pbData.is_null(), "cannot access Windows key protection");
        let result = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        LocalFree(output.pbData.cast());
        Ok(result)
    }
}

fn new_key() -> Result<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|_| anyhow::anyhow!("cannot generate key"))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

fn key_file(dir: &Path, create: bool, rotate: bool) -> Result<String> {
    let path = dir.join("sharing.key");
    if rotate || (create && !path.try_exists()?) {
        let data = new_key()?.into_bytes();
        #[cfg(windows)]
        let data = windows_key(data, true)?;
        config::atomic_write(&path, &data)?;
    }
    let metadata = path.symlink_metadata()?;
    ensure!(metadata.is_file() && (1..=4096).contains(&metadata.len()), "invalid key file");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        ensure!(metadata.permissions().mode() & 0o077 == 0, "key must be private");
    }
    let data = std::fs::read(path)?;
    #[cfg(windows)]
    let data = windows_key(data, false)?;
    ensure!(data.len() == 64, "invalid key length");
    let key = String::from_utf8(data)?;
    ensure!(key.bytes().all(|b| b.is_ascii_hexdigit()), "invalid key");
    Ok(key)
}

impl Sharing {
    pub fn begin_visit(&mut self, address: IpAddr, path: &str, inference: bool) -> Visit {
        let api = if path == "/pair" {
            "Pairing"
        } else if path.starts_with("/opencode/") {
            "OpenCode"
        } else if path.starts_with("/variants/") {
            "Variants"
        } else if path.starts_with("/api/") {
            "Ollama"
        } else if path.starts_with("/v1/messages") {
            "Anthropic"
        } else {
            "OpenAI"
        };
        let visit = Arc::new(Mutex::new(Access {
            device: None,
            started_ms: crate::monitor::now_ms(),
            address,
            api,
            inference,
            model: None,
            effort: None,
            status: None,
            result: "pending",
        }));
        self.recent.push_front(visit.clone());
        self.recent.truncate(50);
        visit
    }

    pub fn visits(&self) -> Vec<Value> {
        self.recent
            .iter()
            .map(|v| {
                let mut row = v.lock().unwrap();
                if row.result == "pending" && Arc::strong_count(v) == 1 {
                    row.result = "stopped";
                }
                json!(*row)
            })
            .collect()
    }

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
        self.pairing = None;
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

    pub fn authenticate(&self, presented: &str) -> Option<Principal> {
        if !self.prefs.enabled || presented.len() != 64 {
            return None;
        }
        let digest: [u8; 32] = Sha256::digest(presented).into();
        if bool::from(self.key.as_ref()?.as_bytes().ct_eq(presented.as_bytes())) {
            return Some(Principal::Shared(digest));
        }
        self.prefs.devices.iter().find(|(_, d)| bool::from(d.digest.ct_eq(&digest))).map(|(id, _)| Principal::Device(id.clone()))
    }

    pub fn device_name(&self, principal: &Principal) -> Option<String> {
        match principal {
            Principal::Device(id) => self.prefs.devices.get(id).map(|d| d.name.clone()),
            Principal::Shared(_) => None,
        }
    }

    fn permits(&self, principal: &Principal, model: &str) -> bool {
        match principal {
            Principal::Shared(hash) => self.key.as_ref().is_some_and(|key| bool::from(hash.ct_eq(&Sha256::digest(key)))),
            Principal::Device(id) => self.prefs.devices.get(id).is_some_and(|d| d.models.contains(model)),
        }
    }

    /// Checks a device's name and models. `id` is the device being changed, if any.
    fn check_edit(&self, id: Option<&str>, edit: DeviceEdit, candidates: &Candidates) -> Result<DeviceEdit> {
        let name = edit.name.trim();
        ensure!(!name.is_empty() && name.chars().count() <= 48 && !name.chars().any(char::is_control), "invalid name");
        self.check_name(id, name)?;
        ensure!(
            !edit.models.is_empty()
                && edit
                    .models
                    .iter()
                    .all(|model| { candidates.get(model).is_some_and(|(candidate, _)| self.prefs.models.get(model) == Some(candidate)) }),
            "invalid selection"
        );
        Ok(DeviceEdit { name: name.into(), models: edit.models })
    }

    fn check_name(&self, id: Option<&str>, name: &str) -> Result<()> {
        ensure!(id.is_some() || self.prefs.devices.len() < 64, "device limit");
        ensure!(!self.prefs.devices.iter().any(|(other, d)| Some(other.as_str()) != id && d.name == name), "duplicate name");
        Ok(())
    }

    fn save_devices(&mut self, dir: &Path, change: impl FnOnce(&mut BTreeMap<String, Device>)) -> Result<()> {
        let mut prefs = self.prefs.clone();
        change(&mut prefs.devices);
        config::save_json(&dir.join("sharing.json"), &prefs)?;
        self.prefs = prefs;
        Ok(())
    }

    /// Adds a device with a new key. Only the key's digest is kept.
    fn add_device(&mut self, dir: &Path, name: String, models: BTreeSet<String>) -> Result<(String, String)> {
        let key = new_key()?;
        let id = uuid::Uuid::new_v4().to_string();
        let device = Device { name, models, digest: Sha256::digest(&key).into() };
        self.save_devices(dir, |devices| {
            devices.insert(id.clone(), device);
        })?;
        Ok((id, key))
    }

    pub fn edit_device(&mut self, dir: &Path, id: Option<String>, edit: Option<DeviceEdit>, candidates: &Candidates) -> Result<Value> {
        ensure!(self.ready(dir), "sharing unavailable");
        if let Some(id) = &id {
            ensure!(self.prefs.devices.contains_key(id), "unknown device");
        }
        let edit = edit.map(|edit| self.check_edit(id.as_deref(), edit, candidates)).transpose()?;
        let (id, key) = match (id, edit) {
            (None, None) => anyhow::bail!("nothing to add"),
            (None, Some(edit)) => {
                let (id, key) = self.add_device(dir, edit.name, edit.models)?;
                (id, Some(key))
            }
            (Some(id), edit) => {
                self.save_devices(dir, |devices| match edit {
                    Some(edit) => {
                        if let Some(device) = devices.get_mut(&id) {
                            (device.name, device.models) = (edit.name, edit.models);
                        }
                    }
                    None => {
                        devices.remove(&id);
                    }
                })?;
                (id, None)
            }
        };
        Ok(json!({"id":id,"key":key}))
    }

    /// Makes a code for one new device with this name and these models. Replaces a pending one.
    pub fn start_pairing(&mut self, dir: &Path, edit: DeviceEdit, candidates: &Candidates) -> Result<Value> {
        ensure!(self.ready(dir), "sharing unavailable");
        let edit = self.check_edit(None, edit, candidates)?;
        let (mut pairing, code) = Pairing::new(edit.name, edit.models)?;
        let mut answer = pairing.view(Moment::now());
        self.pairing = Some(pairing);
        answer["code"] = json!(code);
        Ok(answer)
    }

    pub fn pairing(&mut self) -> Value {
        json!({"pairing": self.pairing.as_mut().map(|p| p.view(Moment::now()))})
    }

    /// With an id, only that pairing: a page that closes must not end a newer code.
    pub fn cancel_pairing(&mut self, id: Option<&str>) {
        if self.pairing.as_ref().is_some_and(|p| id.is_none_or(|id| p.id() == id)) {
            self.pairing = None;
        }
    }

    /// A device's key for the right code. Whatever happens, a right code is used up. The
    /// models still are what the user approved: any change to the selection ends the pairing.
    pub fn redeem(&mut self, dir: &Path, code: &str) -> Result<String, PairError> {
        // Without a code to compare there is nothing to do, so strangers cause no more work.
        if !self.pairing.as_mut().is_some_and(|p| p.is_waiting(Moment::now())) || !self.ready(dir) {
            return Err(PairError::Rejected);
        }
        let (name, models) = self.pairing.as_mut().and_then(|p| p.redeem(code, Moment::now())).ok_or(PairError::Rejected)?;
        let added = self.check_name(None, &name).and_then(|()| self.add_device(dir, name, models));
        added.map(|(_, key)| key).map_err(|e| {
            tracing::warn!("cannot add a paired device: {e}");
            if let Some(pairing) = &mut self.pairing {
                pairing.fail();
            }
            PairError::Unavailable
        })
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

    fn authorized(&self, id: &str, principal: Option<&Principal>) -> Option<SharedModel> {
        if !self.prefs.enabled || self.key.is_none() {
            return None;
        }
        if principal.is_some_and(|p| !self.permits(p, id)) {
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

    pub fn update(&mut self, dir: &Path, request: Update, candidates: &Candidates) -> Result<()> {
        let mut models = self.prefs.models.clone();
        if let Some(ids) = request.models {
            models.clear();
            for id in ids {
                let (candidate, _) = candidates.get(&id).ok_or_else(|| anyhow::anyhow!("not shareable"))?;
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
        let mut devices = self.prefs.devices.clone();
        for device in devices.values_mut() {
            device.models.retain(|id| models.get(id).is_some_and(|model| self.prefs.models.get(id) == Some(model)));
        }
        let prefs = Preferences {
            enabled: request.enabled,
            devices,
            tailscale: request.tailscale.unwrap_or(self.prefs.tailscale),
            ipv6: request.ipv6.unwrap_or(self.prefs.ipv6),
            models,
        };
        if !prefs.enabled || prefs.models != self.prefs.models {
            self.pairing = None;
        }
        if let Err(e) = config::save_json(&dir.join("sharing.json"), &prefs) {
            self.stop("configuration");
            return Err(e);
        }
        self.prefs = prefs;
        self.errors.clear();
        if !self.prefs.enabled {
            self.listeners.clear();
            self.recent.clear();
        }
        Ok(())
    }

    /// `firewall` is what the system says (see `firewall::state`). A request that came from
    /// another device at home proves more than that, so then other devices do get through.
    /// One over Tailscale doesn't: Tailscale brings its own firewall rule.
    pub fn status(&self, candidates: &Candidates, port: u16, firewall: Option<&'static str>) -> Value {
        let reached = self.recent.iter().any(|v| {
            let address = v.lock().unwrap().address;
            matches!(address, IpAddr::V4(ip) if ip.is_private()) && !self.listeners.contains_key(&address)
        });
        let firewall = firewall.map(|state| if self.prefs.enabled && reached { "allowed" } else { state });
        let mut models = Vec::new();
        let mut capabilities = BTreeMap::new();
        for (id, (model, info)) in candidates {
            if self.prefs.models.get(id) == Some(model) {
                models.push(id);
            }
            capabilities.insert(id, json!({"name":info.name,"context":info.context,"efforts":info.efforts(),"vision":info.vision}));
        }
        let mut listening: Vec<_> = self.listeners.iter().map(|(ip, (network, _))| (*network, *ip)).collect();
        listening.sort();
        let url = |ip: IpAddr| format!("http://{}", SocketAddr::new(ip, port));
        let urls: Vec<_> = listening.iter().map(|(_, ip)| url(*ip)).collect();
        let listening: Vec<_> = listening.iter().map(|(network, ip)| json!({"url":url(*ip),"network":network})).collect();
        let devices: Vec<_> = self
            .prefs
            .devices
            .iter()
            .map(|(id, d)| {
                let granted: Vec<_> = models.iter().filter(|model| d.models.contains(**model)).collect();
                json!({"id":id,"name":d.name,"models":granted})
            })
            .collect();
        json!({"enabled":self.prefs.enabled, "addresses":urls, "listening":listening,
            "tailscale":self.prefs.tailscale, "ipv6":self.prefs.ipv6, "models":models, "devices":devices,
            "available": candidates.keys().collect::<Vec<_>>(), "capabilities":capabilities, "key_ready":self.key.is_some(),
            "errors":self.errors, "firewall":firewall, "unavailable_count":self.prefs.models.len()-models.len()})
    }

    /// Whether a network is part of sharing now. Requests are checked against this too, so
    /// switching a network off also ends connections that are still open.
    pub fn wants(&self, network: Network) -> bool {
        self.prefs.enabled
            && match network {
                Network::Lan => true,
                Network::Tailscale => self.prefs.tailscale,
                Network::Ipv6 => self.prefs.ipv6,
            }
    }

    /// Whether a peer that came in through this network's listener is served now.
    pub fn serves(&self, network: Network, peer: IpAddr) -> bool {
        self.wants(network) && !(network == Network::Tailscale && self.interfaces.is_carrier(peer))
    }

    /// Whether this computer listens on `host` itself.
    pub fn is_own(&self, host: IpAddr) -> bool {
        self.listeners.contains_key(&host)
    }

    /// Dropping a sender closes just that listener. Existing streams drain,
    /// but all new requests (including keep-alive) still pass the live guard.
    pub async fn refresh(&mut self, mgr: &Arc<Manager>) {
        if !self.ready(&mgr.config_dir) {
            return;
        }
        self.interfaces = Interfaces::read();
        let mut desired = self.interfaces.addresses.clone();
        desired.retain(|_, network| self.wants(*network));
        self.listeners.retain(|ip, (network, stop)| desired.get(ip) == Some(network) && !stop.is_closed());
        self.errors.clear();
        if desired.is_empty() {
            self.errors.push("no_network".into());
        }
        for (network, error) in [(Network::Tailscale, "no_tailscale"), (Network::Ipv6, "no_ipv6")] {
            if self.wants(network) && !desired.values().any(|n| *n == network) {
                self.errors.push(error.into());
            }
        }
        let port = mgr.config.read().await.gateway_port;
        for (ip, network) in desired {
            if self.listeners.contains_key(&ip) {
                continue;
            }
            let listener = match tokio::net::TcpListener::bind((ip, port)).await {
                Ok(socket) => socket,
                Err(e) => {
                    self.errors.push(format!("{} ({})", SocketAddr::new(ip, port), e.kind()));
                    continue;
                }
            };
            let router = server::lan_router(mgr.clone(), server::Door { address: ip, network });
            let (tx, rx) = oneshot::channel();
            self.listeners.insert(ip, (network, tx));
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

    pub fn pause_after_repair(&mut self, dir: &Path, restored_sharing: bool) -> Result<()> {
        self.shutdown();
        if restored_sharing {
            // A backup may predate a revocation, or switching a network off.
            self.prefs.devices.clear();
            self.prefs.tailscale = false;
            self.prefs.ipv6 = false;
        }
        if dir.join("sharing.json").is_file() && !config::issues(dir).iter().any(|i| i.name == "sharing.json") {
            config::save_json(&dir.join("sharing.json"), &self.prefs)?;
        }
        Ok(())
    }

    pub fn shutdown(&mut self) {
        self.prefs.enabled = false;
        self.pairing = None;
        self.listeners.clear();
    }
}

pub(crate) async fn watch(mgr: Arc<Manager>) {
    loop {
        mgr.sharing.lock().await.refresh(&mgr).await;
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

async fn candidate(mgr: &Manager, id: &str) -> Option<(SharedModel, ClientModel)> {
    let params = mgr.effective_params(id, None).await;
    let (spec, _, _) = mgr.plan_launch(id, &params, 0).await.ok()?;
    let model = spec.shared_model?;
    let entry = mgr.entry(id).await?;
    let instances = mgr.instances.read().await;
    let info = match instances.get(id) {
        Some(i) if i.shared_model.as_ref() != Some(&model) => return None,
        Some(i) if !i.failed.load(std::sync::atomic::Ordering::Relaxed) => ClientModel::running(i)?,
        _ => ClientModel::new(&entry, spec.context, &spec.engine_id, &spec.args, &spec.efforts),
    };
    drop(instances);
    Some((model, clients::with_saved_output(mgr, id, info).await))
}

/// Model ids that shared devices know: the approved models and the devices' model lists.
pub(crate) fn published_ids(dir: &Path) -> Vec<String> {
    let Ok(Some(prefs)) = config::read_json::<Preferences>(&dir.join("sharing.json")) else { return vec![] };
    let mut ids: Vec<String> = prefs.models.into_keys().collect();
    ids.extend(prefs.devices.into_values().flat_map(|d| d.models));
    ids
}

pub(crate) async fn candidates(mgr: &Manager) -> Candidates {
    let mut result = BTreeMap::new();
    let entries = mgr.catalog.read().await.clone();
    for entry in entries.into_iter().filter(|e| !e.is_draft && e.path.is_some() && !e.engines.is_empty()) {
        if let Some(model) = candidate(mgr, &entry.id).await {
            result.insert(entry.id, model);
        }
    }
    result
}

pub(crate) async fn approved(mgr: &Manager, id: &str) -> Option<(SharedModel, ClientModel)> {
    let principal = PRINCIPAL.try_with(Clone::clone).ok()?;
    let result = checked_candidate(mgr, id, Some(&principal)).await?;
    let _ = VISIT.try_with(|visit| {
        let mut row = visit.lock().unwrap();
        if row.inference {
            row.model = Some(id.to_owned());
        }
    });
    Some(result)
}

async fn checked_candidate(mgr: &Manager, id: &str, principal: Option<&Principal>) -> Option<(SharedModel, ClientModel)> {
    let approved = mgr.sharing.lock().await.authorized(id, principal)?;
    let (model, info) = candidate(mgr, id).await?;
    if model != approved || mgr.sharing.lock().await.authorized(id, principal)? != model {
        return None;
    }
    Some((model, info))
}

pub(crate) async fn visible(mgr: &Manager) -> Vec<(String, String, ClientModel)> {
    let mut result = Vec::new();
    let ids: Vec<_> = mgr.sharing.lock().await.prefs.models.keys().cloned().collect();
    for id in ids {
        if let Some((model, info)) = approved(mgr, &id).await {
            result.push((id, model.engine, info));
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn change(enabled: bool, models: Option<&[&str]>) -> Update {
        Update { enabled, models: models.map(|m| m.iter().map(|id| id.to_string()).collect()), tailscale: None, ipv6: None }
    }

    fn choices(dir: &Path) -> Candidates {
        ["test", "other"]
            .map(|id| {
                let model = SharedModel {
                    file: dir.join(id).with_extension("gguf"),
                    program: dir.join("llama-server"),
                    engine: "llamacpp".into(),
                    prefix: vec![],
                };
                (id.to_string(), (model, ClientModel { name: id.into(), ..Default::default() }))
            })
            .into()
    }

    fn pair(state: &mut Sharing, dir: &Path, name: &str) -> Result<String> {
        let edit = DeviceEdit { name: name.into(), models: BTreeSet::from(["test".into()]) };
        Ok(state.start_pairing(dir, edit, &choices(dir))?["code"].as_str().unwrap().to_owned())
    }

    #[test]
    fn a_pairing_code_adds_exactly_the_device_the_user_named() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let mut state = Sharing::read(dir);
        assert!(pair(&mut state, dir, "study").is_err(), "not while sharing is off");
        assert_eq!(state.redeem(dir, "00000000"), Err(PairError::Rejected));
        state.update(dir, change(true, Some(&["test", "other"])), &choices(dir)).unwrap();
        let code = pair(&mut state, dir, " study ").unwrap();

        // Neither the state nor the file ever shows the code; the file never shows the key.
        assert!(!state.pairing().to_string().contains(&code));
        assert!(!state.status(&choices(dir), 11500, None).to_string().contains(&code));
        assert_eq!(state.redeem(dir, &format!("{code}0")), Err(PairError::Rejected));
        assert_eq!(state.pairing()["pairing"]["tries_left"], 4);
        let key = state.redeem(dir, &code).unwrap();
        let file = std::fs::read_to_string(dir.join("sharing.json")).unwrap();
        assert!(!file.contains(&key) && !file.contains(&code));
        assert_eq!(state.pairing()["pairing"]["state"], "done");
        assert_eq!(state.redeem(dir, &code), Err(PairError::Rejected), "only once");

        // A device like any other: its models and nothing else, until it is revoked.
        let mut state = Sharing::read(dir);
        let principal = state.authenticate(&key).unwrap();
        assert_eq!(state.device_name(&principal).as_deref(), Some("study"));
        assert!(state.authorized("test", Some(&principal)).is_some());
        assert!(state.authorized("other", Some(&principal)).is_none());
        assert!(state.authenticate(&code).is_none(), "the code is no key");
        assert!(pair(&mut state, dir, "study").is_err(), "the name is taken");
        let id = state.prefs.devices.keys().next().unwrap().clone();
        state.edit_device(dir, Some(id), None, &choices(dir)).unwrap();
        assert!(state.authenticate(&key).is_none());
    }

    #[test]
    fn a_pending_code_ends_with_what_it_was_made_for() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let mut state = Sharing::read(dir);
        state.update(dir, change(true, Some(&["test"])), &choices(dir)).unwrap();

        // Changing a network keeps it, changing the models or switching off doesn't.
        let code = pair(&mut state, dir, "a").unwrap();
        state.update(dir, Update { tailscale: Some(true), ..change(true, None) }, &choices(dir)).unwrap();
        assert_eq!(state.pairing()["pairing"]["state"], "waiting");
        state.update(dir, change(true, Some(&["test", "other"])), &choices(dir)).unwrap();
        assert!(state.pairing()["pairing"].is_null());
        assert_eq!(state.redeem(dir, &code), Err(PairError::Rejected));

        let code = pair(&mut state, dir, "a").unwrap();
        state.update(dir, change(false, None), &choices(dir)).unwrap();
        state.update(dir, change(true, None), &choices(dir)).unwrap();
        assert_eq!(state.redeem(dir, &code), Err(PairError::Rejected));

        // A new code replaces the old one, and a page only cancels its own.
        let old = pair(&mut state, dir, "a").unwrap();
        let old_id = state.pairing()["pairing"]["id"].as_str().unwrap().to_owned();
        let new = pair(&mut state, dir, "b").unwrap();
        state.cancel_pairing(Some(&old_id));
        assert_eq!(state.pairing()["pairing"]["name"], "b");
        if old != new {
            assert_eq!(state.redeem(dir, &old), Err(PairError::Rejected));
        }
        state.cancel_pairing(None);
        assert_eq!(state.redeem(dir, &new), Err(PairError::Rejected));

        // The name was taken while the code was waiting: no key, and the page doesn't say it worked.
        let code = pair(&mut state, dir, "taken").unwrap();
        let edit = DeviceEdit { name: "taken".into(), models: BTreeSet::from(["test".into()]) };
        state.edit_device(dir, None, Some(edit), &choices(dir)).unwrap();
        assert_eq!(state.redeem(dir, &code), Err(PairError::Unavailable));
        assert_eq!(state.pairing()["pairing"]["state"], "failed");
        assert_eq!(state.redeem(dir, &code), Err(PairError::Rejected));

        // A damaged file stops sharing, and with it the code.
        let code = pair(&mut state, dir, "c").unwrap();
        std::fs::write(dir.join("sharing.json"), "{").unwrap();
        assert_eq!(state.redeem(dir, &code), Err(PairError::Rejected));
        assert!(state.pairing()["pairing"].is_null());
    }

    #[test]
    fn extra_networks_are_off_until_switched_on() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        // A file from before these switches existed, with sharing on.
        let mut state = Sharing::read(dir);
        state.update(dir, change(true, Some(&["test"])), &choices(dir)).unwrap();
        let path = dir.join("sharing.json");
        let mut old: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        for field in ["tailscale", "ipv6"] {
            assert_eq!(old.as_object_mut().unwrap().remove(field), Some(json!(false)));
        }
        config::atomic_write(&path, &serde_json::to_vec(&old).unwrap()).unwrap();
        let mut state = Sharing::read(dir);
        let wants = |s: &Sharing| [Network::Lan, Network::Tailscale, Network::Ipv6].map(|n| s.wants(n));
        assert_eq!(wants(&state), [true, false, false]);

        // One switch at a time; leaving them out changes nothing.
        state.update(dir, Update { tailscale: Some(true), ..change(true, None) }, &choices(dir)).unwrap();
        assert_eq!(wants(&state), [true, true, false]);
        state.update(dir, change(true, None), &choices(dir)).unwrap();
        assert_eq!(wants(&Sharing::read(dir)), [true, true, false]);
        state.update(dir, change(false, None), &choices(dir)).unwrap();
        assert_eq!(wants(&state), [false; 3], "nothing without sharing");
        state.update(dir, Update { tailscale: Some(false), ipv6: Some(true), ..change(true, None) }, &choices(dir)).unwrap();
        assert_eq!(wants(&state), [true, false, true]);

        // The home network comes first, also when another address sorts lower.
        for (ip, network) in [("100.64.0.5", Network::Tailscale), ("192.168.1.2", Network::Lan), ("fd00::5", Network::Ipv6)] {
            state.listeners.insert(ip.parse().unwrap(), (network, oneshot::channel().0));
        }
        let status = state.status(&choices(dir), 11500, None);
        assert_eq!(status["addresses"], json!(["http://192.168.1.2:11500", "http://100.64.0.5:11500", "http://[fd00::5]:11500"]));
        assert_eq!(status["listening"][1], json!({"url":"http://100.64.0.5:11500","network":"tailscale"}));
        assert!(state.is_own("fd00::5".parse().unwrap()) && !state.is_own("fd00::6".parse().unwrap()));

        // A restored backup may be older than switching a network off.
        state.pause_after_repair(dir, true).unwrap();
        state.update(dir, change(true, None), &choices(dir)).unwrap();
        assert_eq!(wants(&state), [true, false, false]);
    }

    #[test]
    fn sharing_requires_consent_and_a_private_persistent_key() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let mut state = Sharing::read(dir);
        let choices = BTreeMap::from([(
            "test".into(),
            (
                SharedModel { file: dir.join("model.gguf"), program: dir.join("llama-server"), engine: "llamacpp".into(), prefix: vec![] },
                ClientModel { name: "test".into(), ..Default::default() },
            ),
        )]);
        assert!(state.update(dir, change(true, None), &choices).is_err());
        assert!(!dir.join("sharing.key").exists());
        state.update(dir, change(true, Some(&["test"])), &choices).unwrap();
        let original = state.reveal(dir, false).unwrap();
        // Upgrade a pre-device sharing file without replacing its credential.
        let path = dir.join("sharing.json");
        let mut legacy: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        legacy.as_object_mut().unwrap().remove("devices");
        config::atomic_write(&path, &serde_json::to_vec(&legacy).unwrap()).unwrap();
        let mut state = Sharing::read(dir);
        assert!(state.authenticate(&original).is_some());
        let edit = DeviceEdit { name: "test client".into(), models: BTreeSet::from(["test".into()]) };
        let device = state.edit_device(dir, None, Some(edit), &choices).unwrap();
        let token = device["key"].as_str().unwrap();
        assert!(!std::fs::read_to_string(&path).unwrap().contains(token));
        let mut state = Sharing::read(dir);
        let principal = state.authenticate(token).unwrap();
        assert!(state.authorized("test", Some(&principal)).is_some());
        assert_eq!(original.len(), 64);
        #[cfg(windows)]
        assert_ne!(std::fs::read(dir.join("sharing.key")).unwrap(), original.as_bytes());
        assert!(!state.status(&choices, 11500, None).to_string().contains(&original));
        assert!(state.authorized("test", None).is_some());
        assert!(state.authorized("other", None).is_none());
        // This computer's own requests don't pass the firewall, so only another device's count.
        let firewall = |s: &Sharing| s.status(&choices, 11500, Some("not_allowed"))["firewall"].clone();
        let own = IpAddr::from([192, 168, 1, 2]);
        state.listeners.insert(own, (Network::Lan, oneshot::channel().0));
        state.begin_visit(own, "/v1/models", false);
        state.begin_visit(IpAddr::from([100, 64, 0, 9]), "/v1/models", false);
        assert_eq!(firewall(&state), "not_allowed", "Tailscale has its own rule");
        state.begin_visit(IpAddr::from([192, 168, 1, 3]), "/v1/models", false);
        assert_eq!(firewall(&state), "allowed");
        assert!(state.status(&choices, 11500, None)["firewall"].is_null());
        state.update(dir, change(false, None), &choices).unwrap();
        assert_eq!(firewall(&state), "not_allowed", "turned off, the visits are cleared");
        assert!(state.authenticate(&original).is_none());
        state.update(dir, change(true, None), &choices).unwrap();
        assert!(state.authenticate(&original).is_some());
        let next = state.reveal(dir, true).unwrap();
        assert!(state.authenticate(token).is_some());
        state.edit_device(dir, Some(device["id"].as_str().unwrap().into()), None, &choices).unwrap();
        assert!(state.authorized("test", Some(&principal)).is_none());
        assert!(Sharing::read(dir).authenticate(token).is_none());
        assert!(state.authenticate(&original).is_none());
        assert!(Sharing::read(dir).authenticate(&next).is_some());
        std::fs::write(dir.join("sharing.key"), "truncated").unwrap();
        assert!(state.reveal(dir, false).is_err());
        assert!(!state.prefs.enabled);
        assert!(Sharing::read(dir).authenticate(&next).is_none());
    }
}
