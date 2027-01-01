//! Central state: catalog, engines, running instances, profiles and jobs.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, bail, Result};
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, RwLock};

use crate::clients::ClientModel;
use crate::config::{self, AppConfig, LoadParams, ModelProfile, Profiles, RemoteServer};
use crate::detect::models::FolderReport;
use crate::detect::running::probe_ports;
use crate::detect::{self, CatalogEntry, Hardware, ModelFormat, RunningServer};
use crate::engine::{self, EngineStatus, InstalledEngine, LaunchSpec};
use crate::events::Draft;
use crate::monitor::Monitor;
use crate::other_programs::{Admission, OtherProgram};
use crate::process::{self, LogBuffer, ProcHandle};
use crate::remote::Catalog;
use crate::sharing::{SharedModel, Sharing};

pub(crate) mod residency;
pub(crate) mod side;

pub use residency::ModelPinned;

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(tag = "state", content = "detail", rename_all = "lowercase")]
pub enum InstanceState {
    Loading,
    Ready,
    Failed(String),
    Stopping,
}

pub struct Instance {
    pub model_id: String,
    pub engine_id: String,
    pub port: Option<u16>,
    pub base_url: String,
    pub api_key: Option<String>,
    /// APIs the upstream serves natively ("openai", "anthropic").
    pub api: Vec<String>,
    pub managed: bool,
    pub(crate) client_model: Option<ClientModel>,
    pub(crate) shared_model: Option<SharedModel>,
    remote_load: bool,
    /// Who loaded it and how long it may stay idle.
    pub(crate) residency: residency::Residency,
    in_use: AtomicU64,
    pub state: RwLock<InstanceState>,
    pub upstream_model: RwLock<String>,
    pub proc_: Option<Arc<ProcHandle>>,
    pub logs: LogBuffer,
    pub command_line: String,
    pub params: LoadParams,
    pub est_memory_bytes: u64,
    /// The part of that estimate that is prompt cache nobody asked for by name.
    unasked_cache: u64,
    /// A small embedding model that stays beside the chat model (see `side`).
    pub(crate) side: bool,
    /// Set once the engine failed; a failed model holds no memory.
    pub failed: AtomicBool,
    pub started_at: u64,
    pub last_used: AtomicU64,
    pub requests: AtomicU64,
    pub warnings: Vec<Warning>,
    /// Context length the engine was started with, if known.
    pub context: Option<u64>,
    /// Where `context` came from (see LaunchSpec::context_source).
    pub context_source: &'static str,
    /// Requests that can run at the same time (parallel slots), if known.
    pub slots: Option<u64>,
    /// Model files the engine maps into memory; their pages in memory count as its memory.
    pub mapped_files: Vec<std::path::PathBuf>,
    pub monitor: Arc<crate::monitor::Monitor>,
}

/// Something the user should know about a loaded model or the machine.
/// `code` is stable for clients; `message` is English text for logs and API users.
#[derive(Debug, Clone, Serialize, PartialEq, Default)]
pub struct Warning {
    pub code: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub needed_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit_bytes: Option<u64>,
    /// The process the warning is about (stray_engine).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    /// The model or engine the warning is about.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    /// Memory the thing the warning is about holds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bytes: Option<u64>,
    /// Extra text for the UI (for example the model file of a stray engine).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// How a load may make room for itself.
#[derive(Debug, Clone, Copy, Default, Deserialize)]
#[serde(default)]
pub struct LoadOptions {
    /// Load even when the memory estimate is over the budget.
    pub force: bool,
    /// Unload other models (least recently used first) until this one fits.
    pub make_room: bool,
    /// Also unload pinned models when they are in the way (the user confirmed it).
    pub replace_pinned: bool,
}

pub struct LoadOutcome {
    pub instance: Arc<Instance>,
    /// Models unloaded to make room, in the order they were stopped.
    pub unloaded: Vec<String>,
}

/// Returned (inside anyhow) when a model doesn't fit the memory budget.
#[derive(Debug, Clone, Serialize)]
pub struct NotEnoughMemory {
    pub model_id: String,
    pub needed_bytes: u64,
    pub in_use_bytes: u64,
    pub budget_bytes: u64,
    /// Loaded models whose unloading would make it fit (empty when even that is not enough).
    pub would_unload: Vec<String>,
    /// The part of `in_use_bytes` that tuning trials and engine tests hold. They can't be
    /// unloaded, but end by themselves or when the user cancels them.
    pub reserved_bytes: u64,
    /// Other programs holding models, already taken off `budget_bytes`. Local clients only.
    pub other_programs: Vec<OtherProgram>,
}

impl std::fmt::Display for NotEnoughMemory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "not enough memory budget: {} needs about {:.1} GiB, {:.1} GiB of {:.1} GiB is in use. ",
            self.model_id,
            self.needed_bytes as f64 / GIB,
            self.in_use_bytes as f64 / GIB,
            self.budget_bytes as f64 / GIB
        )?;
        if self.would_unload.is_empty() && self.reserved_bytes > 0 {
            write!(
                f,
                "A tuning run or engine test holds {:.1} GiB of it; wait until it ends or cancel it, or load with force.",
                self.reserved_bytes as f64 / GIB
            )
        } else if self.would_unload.is_empty() {
            write!(f, "It doesn't fit even with nothing else loaded; lower ctx_size or use a smaller KV cache type, or load with force.")
        } else {
            write!(f, "Unloading {} would make room (load with make_room), or load with force.", self.would_unload.join(", "))
        }?;
        if !self.other_programs.is_empty() {
            write!(f, " The budget leaves out what other programs hold: {}.", crate::other_programs::describe(&self.other_programs))?;
        }
        Ok(())
    }
}

impl std::error::Error for NotEnoughMemory {}

#[derive(Debug, Clone, Serialize)]
pub struct InstanceView {
    pub model_id: String,
    pub engine: String,
    pub managed: bool,
    pub port: Option<u16>,
    pub base_url: String,
    #[serde(flatten)]
    pub state: InstanceState,
    pub upstream_model: String,
    pub command_line: String,
    pub est_memory_bytes: u64,
    pub started_at: u64,
    pub last_used: u64,
    pub requests: u64,
    pub warnings: Vec<Warning>,
    /// Requests running right now.
    pub active: u64,
    /// Generation speed of the last request that reported one (tokens per second).
    pub last_gen_tps: Option<f64>,
    /// Context length: what the engine reports once ready, else what it was started with.
    pub context: Option<u64>,
    /// "set", "fit", "auto" or "engine" (see LaunchSpec::context_source).
    pub context_source: &'static str,
    /// A small embedding model that stays beside the chat model.
    pub beside: bool,
}

/// Elsewhere mapped model files are file cache, already in the available count.
/// On a Mac the GPU wires them once the model is loaded, so they count as used
/// and come back when the engine stops (measured: wired 16.5 to 3.3 GiB).
fn reclaimable_bytes(resident: u64, mapped: u64, estimate: u64, mapped_is_used: bool) -> u64 {
    let resident = if mapped_is_used { resident } else { resident.saturating_sub(mapped) };
    resident.min(estimate)
}

impl Instance {
    /// Memory this model counts against the budget: none once it has failed. A prompt
    /// cache left at its default counts as far as it has really filled up.
    pub fn held_memory(&self) -> u64 {
        if self.failed.load(Ordering::Relaxed) {
            return 0;
        }
        let least = self.est_memory_bytes.saturating_sub(self.unasked_cache);
        self.monitor.memory_bytes().unwrap_or(0).clamp(least, self.est_memory_bytes)
    }

    /// The most this model may come to hold.
    fn full_memory(&self) -> u64 {
        if self.failed.load(Ordering::Relaxed) {
            0
        } else {
            self.est_memory_bytes
        }
    }

    /// Memory the OS gets back when this engine stops, never more than the
    /// estimate. 0 before the first measurement.
    pub fn reclaimable(&self) -> u64 {
        reclaimable_bytes(
            self.monitor.memory_bytes().unwrap_or(0),
            self.monitor.mapped_bytes(),
            self.held_memory(),
            cfg!(target_os = "macos"),
        )
    }

    pub async fn view(&self) -> InstanceView {
        InstanceView {
            model_id: self.model_id.clone(),
            engine: self.engine_id.clone(),
            managed: self.managed,
            port: self.port,
            base_url: self.base_url.clone(),
            state: self.state.read().await.clone(),
            upstream_model: self.upstream_model.read().await.clone(),
            command_line: self.command_line.clone(),
            est_memory_bytes: self.est_memory_bytes,
            started_at: self.started_at,
            last_used: self.last_used.load(Ordering::Relaxed),
            requests: self.requests.load(Ordering::Relaxed),
            warnings: self.warnings.clone(),
            active: self.monitor.active(),
            last_gen_tps: self.monitor.last_gen_tps(),
            context: self.monitor.engine_context().flatten().or(self.context),
            context_source: self.context_source,
            beside: self.side,
        }
    }
    /// Notes what the engine came to. False once the model is being unloaded: the engine
    /// then ends because it was told to, which is neither ready nor a failure.
    async fn reached(&self, next: InstanceState) -> bool {
        let mut state = self.state.write().await;
        if *state == InstanceState::Stopping {
            return false;
        }
        *state = next;
        true
    }

    pub fn touch(&self) {
        self.last_used.store(now(), Ordering::Relaxed);
        self.requests.fetch_add(1, Ordering::Relaxed);
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Job {
    pub id: String,
    pub kind: String,
    pub model_id: String,
    pub status: String,
    pub progress: Vec<String>,
    pub result: Option<serde_json::Value>,
    pub error: Option<String>,
    pub started_at: u64,
    /// Where a speed test or tuning job stands, for clients that show more than `progress`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<serde_json::Value>,
    /// Set for jobs the user can cancel.
    #[serde(skip)]
    pub(crate) cancel: Option<crate::jobs::CancelFlag>,
}

/// Memory figures in messages are binary gigabytes, as the OS shows memory.
const GIB: f64 = 1073741824.0;

fn pressure_budget(ceiling: u64, available: u64, reclaimable: u64) -> u64 {
    // Leave one GiB for the OS under pressure, as in the automatic context fit.
    ceiling.min(available.saturating_add(reclaimable).saturating_sub(1 << 30))
}

#[test]
fn pressure_budget_counts_only_reclaimable_bytes_and_keeps_a_reserve() {
    let gib = 1 << 30;
    assert_eq!(pressure_budget(20 * gib, gib / 8, 0), 0);
    assert_eq!(pressure_budget(20 * gib, 2 * gib, 12 * gib), 13 * gib);
    assert_eq!(pressure_budget(20 * gib, 11 * gib, 12 * gib), 20 * gib);
}

/// Parallel request slots from the load parameters (llama.cpp's parallel, splash's max_concurrent_requests).
fn slots_of(params: &LoadParams) -> Option<u64> {
    ["parallel", "max_concurrent_requests"].iter().find_map(|k| params.int(k)).filter(|n| *n > 0)
}

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

#[derive(Debug)]
pub struct ModelBusy;

impl std::fmt::Display for ModelBusy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("model is serving another request")
    }
}

impl std::error::Error for ModelBusy {}

#[derive(Debug)]
pub struct ModelUnavailable;

impl std::fmt::Display for ModelUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("model not available")
    }
}

impl std::error::Error for ModelUnavailable {}

/// Acquired under load_lock before waiting for readiness, then moved into the
/// response pump. Drop also runs on timeout, cancellation and upstream failure.
pub struct RequestLease(Arc<Instance>);

impl RequestLease {
    fn acquire(instance: Arc<Instance>) -> Self {
        instance.in_use.fetch_add(1, Ordering::AcqRel);
        Self(instance)
    }
}

impl std::ops::Deref for RequestLease {
    type Target = Instance;
    fn deref(&self) -> &Instance {
        &self.0
    }
}

impl Drop for RequestLease {
    fn drop(&mut self) {
        self.0.last_used.store(now(), Ordering::Relaxed);
        self.0.in_use.fetch_sub(1, Ordering::Release);
    }
}

pub struct Manager {
    pub(crate) settings_lock: Mutex<()>,
    pub(crate) sharing: Mutex<Sharing>,
    pub config_dir: PathBuf,
    pub config: RwLock<AppConfig>,
    pub hardware: Hardware,
    pub engines: RwLock<Vec<InstalledEngine>>,
    pub engine_status: RwLock<Vec<EngineStatus>>,
    pub(crate) discovered: RwLock<Vec<detect::programs::Discovery>>,
    pub catalog: RwLock<Vec<CatalogEntry>>,
    pub(crate) folders: RwLock<Vec<FolderReport>>,
    pub running_found: RwLock<Vec<RunningServer>>,
    pub(crate) remotes: RwLock<HashMap<String, Catalog>>,
    pub profiles: RwLock<Profiles>,
    pub instances: RwLock<HashMap<String, Arc<Instance>>>,
    pub jobs: RwLock<HashMap<String, Job>>,
    /// Serializes load/unload so two requests can't start the same model twice.
    pub load_lock: Mutex<()>,
    pub(crate) client_lock: Mutex<()>,
    pub(crate) clients_changed: tokio::sync::Notify,
    pub http: reqwest::Client,
    /// What the manager did and why; read by `GET /lmm/events`.
    pub events: crate::events::Events,
    /// Who used which model, how much and how fast; read by `/lmm/usage` and the monitor.
    pub requests: crate::requests::RequestLog,
    /// Closed while an in-app update waits to restart the app.
    pub gate: crate::drain::Gate,
    /// Set when the models stop for good.
    quitting: AtomicBool,
    job_seq: AtomicU64,
    /// When this manager process started, as the OS reports it (written to running.json).
    own_start: u64,
    /// Engine processes nobody manages, found every ten seconds.
    strays: std::sync::RwLock<Vec<crate::orphans::Stray>>,
    /// Engines a previous run left behind that this run stopped at startup, and when.
    cleaned: std::sync::Mutex<(Vec<crate::orphans::RunningRecord>, u64)>,
    /// Memory of engines started outside the model list (auto-tuning trials, engine tests).
    reserved: Arc<AtomicU64>,
    /// When an engine was last stopped (see `settle_memory`).
    last_stop: std::sync::Mutex<Option<std::time::Instant>>,
    /// Other programs that hold models in memory.
    pub(crate) others: crate::other_programs::Tracker,
    /// Published model ids and the aliases of renamed or moved models (model-ids.json).
    pub(crate) ids: std::sync::Mutex<crate::ids::ModelIds>,
    /// Held from `settle_ids` to `commit_ids`, so two scans don't overwrite each other's ids.
    pub(crate) ids_lock: Mutex<()>,
}

/// Memory an engine outside the model list holds against the budget until this drops.
pub(crate) struct Reservation(Arc<AtomicU64>, u64);

impl Drop for Reservation {
    fn drop(&mut self) {
        self.0.fetch_sub(self.1, Ordering::AcqRel);
    }
}

/// Why an engine outside the model list wasn't started.
pub(crate) fn unlisted_over_budget(required: u64) -> anyhow::Error {
    anyhow!("needs about {:.1} GiB, more than the memory budget that loaded models and other programs leave", required as f64 / GIB)
}

/// Talks to engines and to the servers the gateway forwards to. Follows no redirect: such a
/// server could otherwise send a request on to this computer's own management API, which
/// trusts what comes from this computer.
fn http_client() -> reqwest::Result<reqwest::Client> {
    reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none()).connect_timeout(Duration::from_secs(5)).build()
}

impl Manager {
    pub async fn new(config_dir: PathBuf) -> Result<Arc<Self>> {
        let config = config::load_config(&config_dir)?;
        // Engines an earlier run left running (it crashed or was killed) go first, so
        // the scan below doesn't take them for servers the user started.
        let cleaned = tokio::task::spawn_blocking({
            let dir = config_dir.clone();
            move || crate::orphans::clean_stale(&dir)
        })
        .await
        .unwrap_or_default();
        let profiles = config::load_profiles(&config_dir).unwrap_or_else(|e| {
            tracing::warn!("Cannot read profiles.json: {e}");
            Profiles::default()
        });
        let http = http_client()?;
        let config_dir_for_ids = config_dir.clone();
        let requests = crate::requests::RequestLog::open(&config_dir);
        let m = Arc::new(Self {
            settings_lock: Mutex::new(()),
            sharing: Mutex::new(Sharing::read(&config_dir)),
            hardware: detect::detect_hardware(),
            config: RwLock::new(config),
            config_dir,
            engines: RwLock::new(vec![]),
            engine_status: RwLock::new(vec![]),
            discovered: RwLock::new(vec![]),
            catalog: RwLock::new(vec![]),
            folders: RwLock::new(vec![]),
            running_found: RwLock::new(vec![]),
            remotes: RwLock::new(HashMap::new()),
            profiles: RwLock::new(profiles),
            instances: RwLock::new(HashMap::new()),
            jobs: RwLock::new(HashMap::new()),
            load_lock: Mutex::new(()),
            client_lock: Mutex::new(()),
            clients_changed: tokio::sync::Notify::new(),
            http,
            events: crate::events::Events::new(),
            requests,
            gate: Default::default(),
            quitting: AtomicBool::new(false),
            job_seq: AtomicU64::new(1),
            own_start: tokio::task::spawn_blocking(crate::orphans::own_start).await.unwrap_or(0),
            strays: Default::default(),
            cleaned: std::sync::Mutex::new((cleaned, now())),
            reserved: Arc::default(),
            last_stop: Default::default(),
            others: Default::default(),
            ids: std::sync::Mutex::new(crate::ids::ModelIds::load(&config_dir_for_ids)),
            ids_lock: Mutex::new(()),
        });
        m.rescan().await;
        m.scan_strays().await;
        Ok(m)
    }

    /// Reads config.toml and settings.json again (after the app changed settings.json).
    pub async fn reload_config(&self) -> Result<()> {
        let cfg = config::load_config(&self.config_dir)?;
        *self.config.write().await = cfg;
        Ok(())
    }

    pub(crate) async fn scan_catalog(cfg: &AppConfig, installed: &[InstalledEngine]) -> Result<(Vec<CatalogEntry>, Vec<FolderReport>)> {
        let extra_dirs: Vec<std::path::PathBuf> = installed.iter().flat_map(|e| e.model_dirs.clone()).collect();
        let (mut catalog, folders) = tokio::task::spawn_blocking({
            let cfg = cfg.clone();
            move || detect::models::scan_with_report(&cfg, &extra_dirs)
        })
        .await?;
        let paths: std::collections::HashMap<String, std::path::PathBuf> =
            catalog.iter().filter_map(|e| e.path.clone().map(|p| (e.id.clone(), p))).collect();
        for e in catalog.iter_mut() {
            e.engines = match &e.preferred_engine {
                Some(p) => vec![p.clone()],
                None => {
                    let cands: Vec<(String, std::path::PathBuf)> =
                        e.draft_candidates.iter().filter_map(|id| paths.get(id).map(|p| (id.clone(), p.clone()))).collect();
                    engine::rank_engines(&engine::engines_for(e.format, installed), installed, &cands)
                }
            };
        }
        Ok((catalog, folders))
    }

    /// Re-detects engines, model files and running servers.
    pub async fn rescan(&self) {
        let cfg = self.config.read().await.clone();
        let (installed, status) = engine::detect_engines(&cfg, &self.config_dir).await;
        let discovery = tokio::task::spawn_blocking(detect::programs::discover);
        let Ok((mut catalog, folders)) = Self::scan_catalog(&cfg, &installed).await else {
            tracing::warn!("Model directory scan failed; keeping the previous catalog");
            return;
        };
        let ids_guard = self.ids_lock.lock().await;
        let ids = self.settle_ids(&mut catalog).await;
        let mut skip: Vec<u16> = vec![cfg.gateway_port];
        skip.extend(self.instances.read().await.values().filter_map(|i| i.port));
        let (found, probes) = probe_ports(&cfg.probe_ports, &skip).await;
        let mut discovered = discovery.await.unwrap_or_else(|err| {
            tracing::warn!("Optional engine discovery failed: {err}");
            Vec::new()
        });
        discovered.retain(|p| !status.iter().any(|e| e.id == p.id || e.path.as_ref() == Some(&p.path)));
        for program in &mut discovered {
            if let Some(status) = program.base_url.as_ref().and_then(|url| probes.get(url)) {
                program.service_status = Some(*status);
            }
        }
        *self.discovered.write().await = discovered;
        *self.engines.write().await = installed;
        *self.engine_status.write().await = status;
        *self.catalog.write().await = catalog;
        *self.folders.write().await = folders;
        self.commit_ids(ids).await;
        drop(ids_guard);
        self.attach_external(&cfg, &found).await;
        *self.running_found.write().await = found;
        self.clients_changed.notify_one();
        self.events.emit(Draft::new("models_changed", "models, engines and running servers were detected again").reason("rescan"));
    }

    /// Registers models of servers we didn't start, so the gateway can forward to them.
    pub(crate) async fn attach_external(&self, cfg: &AppConfig, found: &[RunningServer]) {
        let mut remotes = HashMap::new();
        for server in &cfg.remote_servers {
            let known = self.remotes.read().await.get(&server.name).is_some_and(|c| c.manager);
            remotes.insert(server.name.clone(), Catalog::fetch(self, server, known).await);
        }
        self.register_external(&cfg.remote_servers, found, &remotes).await;
        *self.remotes.write().await = remotes;
    }

    pub(crate) async fn register_external(&self, servers: &[RemoteServer], found: &[RunningServer], remotes: &HashMap<String, Catalog>) {
        let detected = found.iter().filter(|s| !servers.iter().any(|r| r.base_url.trim_end_matches('/') == s.base_url)).map(|s| {
            let models = s.models.iter().map(|id| (id.clone(), None)).collect::<Vec<_>>();
            (&s.kind, s.base_url.as_str(), None, models)
        });
        let configured = servers.iter().filter_map(|r| {
            let models = remotes.get(&r.name)?.models.clone();
            Some((&r.name, r.base_url.trim_end_matches('/'), r.api_key.clone(), models))
        });
        let mut used: std::collections::HashSet<_> = self.catalog.read().await.iter().map(|e| e.id.clone()).collect();
        let mut inst = self.instances.write().await;
        let mut external = std::collections::HashSet::new();
        for (kind, base, key, models) in detected.chain(configured) {
            for (m, remote_model) in models {
                let mut id = detect::models::slugify(&m);
                if !used.insert(id.clone()) {
                    id = format!("{id}@{}", detect::models::slugify(kind));
                    if !used.insert(id.clone()) {
                        continue;
                    }
                }
                external.insert(id.clone());
                let engine_id = format!("external:{kind}");
                if let Some(existing) = inst.get(&id) {
                    if existing.managed
                        || (existing.base_url == base
                            && existing.api_key == key
                            && existing.engine_id == engine_id
                            && existing.client_model == remote_model
                            && *existing.upstream_model.read().await == m)
                    {
                        continue;
                    }
                }
                let context = remote_model.as_ref().and_then(|info| info.context);
                inst.insert(
                    id.clone(),
                    Arc::new(Instance {
                        monitor: Arc::new(Monitor::recording(self.requests.clone(), &id, &engine_id, LogBuffer::default())),
                        model_id: id,
                        engine_id,
                        port: None,
                        base_url: base.to_owned(),
                        api_key: key.clone(),
                        api: vec!["openai".into()],
                        managed: false,
                        client_model: remote_model,
                        in_use: AtomicU64::new(0),
                        shared_model: None,
                        remote_load: false,
                        residency: Default::default(),
                        state: RwLock::new(InstanceState::Ready),
                        upstream_model: RwLock::new(m.clone()),
                        proc_: None,
                        logs: LogBuffer::default(),
                        command_line: String::new(),
                        params: LoadParams::default(),
                        est_memory_bytes: 0,
                        unasked_cache: 0,
                        side: false,
                        failed: AtomicBool::new(false),
                        started_at: now(),
                        last_used: AtomicU64::new(0),
                        requests: AtomicU64::new(0),
                        warnings: vec![],
                        context,
                        context_source: "engine",
                        slots: None,
                        mapped_files: vec![],
                    }),
                );
            }
        }
        inst.retain(|id, i| i.managed || external.contains(id));
    }

    /// Gives published models their ids back after a scan and pins newly published ids:
    /// shared models, models with saved settings or past speed tests, and every model while a client sync
    /// is on. Returns the new id map; `commit_ids` saves it once the catalog is used.
    pub(crate) async fn settle_ids(&self, catalog: &mut [CatalogEntry]) -> (crate::ids::ModelIds, Vec<crate::ids::Aliased>) {
        let mut ids = self.ids.lock().unwrap().clone();
        let mut published: Vec<String> = crate::sharing::published_ids(&self.config_dir);
        published.extend(self.profiles.read().await.keys().cloned());
        published.extend(crate::tune::history::model_ids(&self.config_dir));
        if let Ok(settings) = config::load_settings(&self.config_dir) {
            published.extend(settings.launch_scripts.into_keys());
            published.extend(settings.residency.pinned);
        }
        // Clients know the ids they have used, and the usage history follows a renamed file.
        published.extend(self.requests.models().await.unwrap_or_default());
        let syncing = crate::clients::RECORDS.iter().any(|f| self.config_dir.join(f).exists());
        let before = self.catalog.read().await.clone();
        if syncing {
            published.extend(before.iter().chain(catalog.iter()).filter(|e| !e.is_draft).map(|e| e.id.clone()));
        }
        // First the ids as clients know them (the catalog before this scan), so a
        // model shared just now keeps its id even if this scan would give it another.
        ids.pin(&before, published.iter().map(String::as_str), now());
        let aliased = ids.apply(catalog, now());
        ids.pin(catalog, published.iter().map(String::as_str), now());
        catalog.sort_by(|a, b| a.is_draft.cmp(&b.is_draft).then(a.id.cmp(&b.id)));
        (ids, aliased)
    }

    pub(crate) async fn commit_ids(&self, (ids, aliased): (crate::ids::ModelIds, Vec<crate::ids::Aliased>)) {
        {
            let mut current = self.ids.lock().unwrap();
            if *current == ids {
                return;
            }
            if let Err(e) = ids.save(&self.config_dir) {
                tracing::warn!("Cannot save {}: {e}", crate::ids::FILE);
                return;
            }
            *current = ids;
        }
        for a in aliased {
            self.events.emit(
                Draft::new("model_id_aliased", format!("{} is now {}; the old id still works", a.old, a.new))
                    .model(&a.new)
                    .data(serde_json::json!({"alias": a.old})),
            );
        }
    }

    /// The current id for an id a client sent: itself, or what a renamed or moved
    /// model is called now. Unknown ids come back unchanged.
    pub async fn resolve_id(&self, id: &str) -> String {
        let catalog = self.catalog.read().await;
        let instances = self.instances.read().await;
        let current = |x: &str| catalog.iter().any(|e| e.id == x) || instances.contains_key(x);
        if current(id) {
            return id.to_owned();
        }
        self.ids.lock().unwrap().resolve(id, current).unwrap_or_else(|| id.to_owned())
    }

    /// Old ids that still lead to `id`.
    pub fn aliases_of(&self, id: &str) -> Vec<String> {
        self.ids.lock().unwrap().aliases_of(id)
    }

    /// When each model last had a request, by its present id. A renamed model keeps its
    /// requests under the old one.
    pub async fn last_used(&self) -> HashMap<String, u64> {
        let mut found = HashMap::new();
        for (id, ms) in self.requests.last_used().await.unwrap_or_default() {
            let newest = found.entry(self.resolve_id(&id).await).or_insert(ms);
            *newest = ms.max(*newest);
        }
        found
    }

    pub async fn entry(&self, id: &str) -> Option<CatalogEntry> {
        self.catalog.read().await.iter().find(|e| e.id == id).cloned()
    }

    /// Saved settings, also those saved under an old id of a renamed or moved model.
    pub async fn profile(&self, id: &str) -> ModelProfile {
        let profiles = self.profiles.read().await;
        if let Some(p) = profiles.get(id) {
            return p.clone();
        }
        self.aliases_of(id).iter().find_map(|old| profiles.get(old).cloned()).unwrap_or_default()
    }

    pub async fn set_profile(&self, id: &str, p: ModelProfile) -> Result<()> {
        let mut all = self.profiles.write().await;
        let mut next = all.clone();
        next.insert(id.to_string(), p);
        config::save_profiles(&self.config_dir, &next)?;
        *all = next;
        drop(all);
        self.clients_changed.notify_one();
        self.restart_idle(Some(id)).await;
        self.events.emit(Draft::new("profile_changed", format!("saved settings of {id}")).model(id));
        Ok(())
    }

    /// Draft model for a launch: an explicit value (catalog id, path or reference),
    /// "none" for no draft, or nothing / "auto" for the paired draft the engine
    /// takes by itself (splash with a local DFlash2 folder).
    pub async fn resolve_draft(&self, entry: &CatalogEntry, params: &LoadParams, eng: &engine::InstalledEngine) -> Option<String> {
        let d = params.draft_model.as_deref().map(str::trim).unwrap_or("auto");
        if d.is_empty() || d == "none" {
            return None;
        }
        if d == "auto" {
            let mut cands = Vec::new();
            for id in &entry.draft_candidates {
                if let Some(p) = self.entry(id).await.and_then(|e| e.path) {
                    cands.push((id.clone(), p));
                }
            }
            return engine::auto_draft(eng, &cands).map(|p| p.display().to_string());
        }
        if let Some(e) = self.entry(d).await {
            return e.path.map(|p| p.display().to_string()).or(e.model_ref);
        }
        Some(d.to_string())
    }

    /// The draft a load with these parameters would use.
    pub async fn draft_for(&self, id: &str, params: &LoadParams) -> Option<String> {
        let entry = self.entry(id).await?;
        let engines = self.engines.read().await;
        let eng = engine::choose_engine(&entry, params, &engines).ok()?.clone();
        drop(engines);
        self.resolve_draft(&entry, params, &eng).await
    }

    /// Recalculate the memory requirement for a given draft size and launch plan.
    pub fn estimate_memory(entry: &CatalogEntry, _params: &LoadParams, draft_size: u64, spec: &LaunchSpec) -> u64 {
        spec.memory_limit.unwrap_or_else(|| {
            let weights = entry.size_bytes.saturating_add(draft_size).saturating_add(spec.projector_bytes);
            // The plan already includes architecture defaults absent from the caller's raw parameters.
            let cache = spec.prompt_cache.as_ref().map_or(0, |c| c.bytes);
            engine::estimate_bytes(weights, spec.kv_bytes.unwrap_or(0)).saturating_add(cache)
        })
    }

    pub async fn memory_budget(&self) -> u64 {
        let frac = self.config.read().await.memory_budget_fraction.clamp(0.1, 1.0);
        (self.hardware.total_memory_bytes as f64 * frac) as u64
    }

    /// The configured ceiling stays stable for model discovery and client
    /// capabilities. Other programs' models and live VM pressure apply only when
    /// admitting a new process.
    pub async fn admission(&self) -> Admission {
        let (ceiling, others, other_bytes) = self.admission_ceiling().await;
        let budget = self.pressure_limit(ceiling).await;
        Admission { budget, pressure_limited: budget < ceiling, others, other_bytes }
    }

    /// The configured budget without what other programs' models hold, those programs, and
    /// how much that takes off.
    async fn admission_ceiling(&self) -> (u64, Vec<OtherProgram>, u64) {
        let others = self.other_programs().await;
        let counted = self.config.read().await.count_other_programs;
        let other_bytes = if counted { others.iter().map(|p| p.memory_bytes).sum() } else { 0 };
        (self.memory_budget().await.saturating_sub(other_bytes), others, other_bytes)
    }

    async fn pressure_limit(&self, ceiling: u64) -> u64 {
        use detect::hardware::Pressure;
        let pressure = detect::hardware::memory_pressure();
        if !self.hardware.unified_memory || pressure == Pressure::Normal {
            return ceiling;
        }
        // A warning while a single model is resident reflects its mapped
        // weights. A serial switch stops that engine before starting the next.
        // Critical pressure still constrains a switch, even in single mode.
        // A small embedding model that stays beside the chat model isn't such a switch.
        let serial = self.config.read().await.max_loaded_models == 1;
        let switching = serial
            && pressure == Pressure::Warning
            && self.instances.read().await.values().any(|i| i.managed && !i.side && i.held_memory() > 0);
        if switching {
            return ceiling;
        }
        self.live_limit(ceiling).await
    }

    /// Under memory pressure, what is really free for a model that starts while every loaded
    /// one stays. `ceiling` otherwise.
    async fn live_limit(&self, ceiling: u64) -> u64 {
        use detect::hardware::Pressure;
        if !self.hardware.unified_memory || detect::hardware::memory_pressure() == Pressure::Normal {
            return ceiling;
        }
        let reclaimable = self.instances.read().await.values().filter(|i| i.managed).map(|i| i.reclaimable()).sum();
        pressure_budget(ceiling, detect::hardware::available_memory(), reclaimable)
    }

    /// `freed` is memory that models stopped before this launch will give back.
    /// A load passes 0 because it measures after stopping them; a preview passes
    /// what `eviction_reclaim` expects.
    pub fn launch_warning(&self, spec: &LaunchSpec, estimated: u64, freed: u64) -> Option<Warning> {
        if !self.hardware.unified_memory || spec.memory_limit.is_some() {
            return None;
        }
        let measured = detect::hardware::available_memory();
        // 0 means unknown; don't make a number up from the freed part alone.
        let available = if measured == 0 { 0 } else { measured.saturating_add(freed) };
        if available == 0 || estimated <= available {
            return None;
        }
        Some(Warning {
            code: "memory_pressure_risk".into(),
            message: format!(
                "Estimated {:.1} GiB exceeds the {:.1} GiB currently available. Long prompts may cause paging.",
                estimated as f64 / GIB,
                available as f64 / GIB
            ),
            needed_bytes: Some(estimated),
            limit_bytes: Some(available),
            ..Default::default()
        })
    }

    /// Machine-wide warnings: memory is nearly gone while models are loaded.
    pub async fn system_warnings(&self) -> Vec<Warning> {
        let mut out = Vec::new();
        {
            let (cleaned, at) = &*self.cleaned.lock().unwrap();
            // Shown for ten minutes after startup.
            if !cleaned.is_empty() && now().saturating_sub(*at) < 600 {
                let names: Vec<String> = cleaned.iter().map(|r| format!("{} (pid {})", r.model_id, r.pid)).collect();
                out.push(Warning {
                    code: "stale_engines_stopped".into(),
                    message: format!(
                        "Stopped {} left running by an earlier run that ended without stopping it: {}",
                        if cleaned.len() == 1 { "an engine" } else { "engines" },
                        names.join(", ")
                    ),
                    detail: Some(cleaned.iter().map(|r| r.model_id.clone()).collect::<Vec<_>>().join("、")),
                    ..Default::default()
                });
            }
        }
        for st in self.strays.read().unwrap().iter() {
            out.push(Warning {
                code: "stray_engine".into(),
                message: format!(
                    "{} (pid {}) runs without a manager and holds {:.1} GiB.",
                    st.engine_name,
                    st.pid,
                    st.memory_bytes as f64 / GIB
                ),
                pid: Some(st.pid),
                model_id: Some(st.engine_name.clone()),
                bytes: Some(st.memory_bytes),
                detail: st.model_file.clone(),
                ..Default::default()
            });
        }
        let insts: Vec<Arc<Instance>> = self.instances.read().await.values().filter(|i| i.managed).cloned().collect();
        for i in &insts {
            if let Some((resident, peak)) = i.monitor.paged_out() {
                out.push(Warning {
                    code: "model_paged_out".into(),
                    message: format!(
                        "Possible paging for {} ({:.1} of {:.1} GiB resident). Generation may be very slow.",
                        i.model_id,
                        resident as f64 / GIB,
                        peak as f64 / GIB
                    ),
                    model_id: Some(i.model_id.clone()),
                    bytes: Some(resident),
                    limit_bytes: Some(peak),
                    ..Default::default()
                });
            }
            if let Some((shared, dedicated)) = i.monitor.vram_spilled() {
                out.push(Warning {
                    code: "vram_spilled".into(),
                    message: format!(
                        "{} spilled {:.1} GiB into Windows shared GPU memory (dedicated {:.1} GiB). Generation may be very slow.",
                        i.model_id,
                        shared as f64 / GIB,
                        dedicated as f64 / GIB
                    ),
                    model_id: Some(i.model_id.clone()),
                    bytes: Some(shared),
                    limit_bytes: Some(dedicated),
                    ..Default::default()
                });
            }
        }
        if insts.is_empty() {
            return out;
        }
        let total = self.hardware.total_memory_bytes;
        let avail = detect::hardware::available_memory();
        if detect::hardware::memory_low(total, avail, detect::hardware::memory_pressure(), self.hardware.unified_memory) {
            out.push(Warning {
                code: "system_memory_low".into(),
                message: format!(
                    "Only {:.1} GiB of memory is free. Models may slow down or fail; unload one or close other apps.",
                    avail as f64 / GIB
                ),
                limit_bytes: Some(avail),
                ..Default::default()
            });
        }
        out
    }

    pub async fn memory_in_use(&self) -> u64 {
        self.instances.read().await.values().filter(|i| i.managed).map(|i| i.held_memory()).sum()
    }

    /// Memory the loaded engines really hold, measured every two seconds. A model with
    /// no measurement yet (just started) counts with its estimate. Also returns how many
    /// models were measured, and how much of the total is model files mapped into memory.
    pub async fn memory_measured(&self) -> (u64, usize, u64) {
        let mut sum = 0;
        let mut n = 0;
        let mut mapped = 0;
        for i in self.instances.read().await.values().filter(|i| i.managed && !i.failed.load(Ordering::Relaxed)) {
            match i.monitor.memory_bytes() {
                Some(m) => {
                    sum += m;
                    n += 1;
                    mapped += i.monitor.mapped_bytes();
                }
                None => sum += i.est_memory_bytes,
            }
        }
        (sum, n, mapped)
    }

    /// Merges the saved profile with per-call overrides (override keys win).
    /// Parameter values in the start script this model was imported from, if one is
    /// remembered and still readable: (engine id, script path, values).
    pub async fn script_values(&self, id: &str) -> Option<(String, std::path::PathBuf, engine::ParsedArgs)> {
        let scripts = config::load_settings(&self.config_dir).ok()?.launch_scripts;
        let path = scripts.get(id).or_else(|| self.aliases_of(id).iter().find_map(|old| scripts.get(old))).cloned()?;
        let small = std::fs::metadata(&path).map(|m| m.is_file() && m.len() < 1024 * 1024).unwrap_or(false);
        if !small {
            return None;
        }
        let text = std::fs::read_to_string(&path).ok()?;
        let entry = self.entry(id).await?;
        let ctx = engine::ShellContext { script_path: Some(path.clone()), read_sourced: true };
        let engines = self.engines.read().await;
        let mut best: Option<(String, engine::ParsedArgs)> = None;
        for e in engines.iter().filter(|e| entry.engines.contains(&e.id().to_string())) {
            if let Some(p) = engine::import_command(&e.manifest, &text, &ctx) {
                if best.as_ref().is_none_or(|(_, b)| p.matched > b.matched) {
                    best = Some((e.id().to_string(), p));
                }
            }
        }
        let (eng, p) = best?;
        Some((eng, path, p))
    }

    /// Where a launch's context length came from, telling the start script apart from
    /// a saved value (both reach build_launch as a set value).
    pub async fn context_origin(&self, id: &str, spec: &LaunchSpec) -> &'static str {
        if spec.context_source != "set" {
            return spec.context_source;
        }
        let keys: Vec<String> = {
            let engines = self.engines.read().await;
            let Some(e) = engines.iter().find(|e| e.id() == spec.engine_id) else { return "set" };
            e.manifest.params.iter().filter(|p| p.tune_role.as_deref() == Some("context")).map(|p| p.key.clone()).collect()
        };
        let saved = self.profile(id).await.load;
        if keys.iter().any(|k| saved.values.contains_key(k)) {
            return "set";
        }
        match self.script_values(id).await {
            Some((_, _, p)) if keys.iter().any(|k| p.values.contains_key(k)) => "script",
            _ => "set",
        }
    }

    /// Saved parameters over the remembered start script's values, then `overrides`.
    pub async fn effective_params(&self, id: &str, overrides: Option<LoadParams>) -> LoadParams {
        let mut p = self.profile(id).await.load;
        if let Some((eng, _, script)) = self.script_values(id).await {
            if p.engine.as_deref().is_none_or(|e| e == eng) {
                for (k, v) in script.values {
                    p.values.entry(k).or_insert(v);
                }
                // Flags the form doesn't describe (e.g. --reasoning off) come along too,
                // unless the saved settings carry their own list.
                if p.extra_args.is_empty() {
                    p.extra_args = script.extra_args;
                }
                if p.draft_model.is_none() {
                    p.draft_model = script.draft;
                }
            }
        }
        if let Some(o) = overrides {
            if o.engine.is_some() {
                p.engine = o.engine;
            }
            if o.draft_model.is_some() {
                p.draft_model = o.draft_model;
            }
            if !o.extra_args.is_empty() {
                p.extra_args = o.extra_args;
            }
            p.values.extend(o.values);
        }
        p
    }

    /// Prepares a launch without starting it (also used by auto-tuning).
    pub async fn plan_launch(&self, id: &str, params: &LoadParams, port: u16) -> Result<(LaunchSpec, u64, Vec<String>)> {
        // Memory still free for this model: the budget minus the other loaded models that
        // stay loaded. Models the "how many at once" limit would unload first don't count,
        // so the plan shown beforehand matches the one used when loading.
        self.plan_for_limit(id, params, port, self.memory_budget().await).await
    }

    pub(crate) async fn plan_for_limit(
        &self,
        id: &str,
        params: &LoadParams,
        port: u16,
        budget: u64,
    ) -> Result<(LaunchSpec, u64, Vec<String>)> {
        let a = self.arrange(id, params, port, budget).await?;
        Ok((a.spec, a.est, a.api))
    }

    pub(crate) async fn plan_with_budget(
        &self,
        id: &str,
        params: &LoadParams,
        port: u16,
        free_budget_bytes: u64,
    ) -> Result<(LaunchSpec, u64, Vec<String>)> {
        self.plan_replacing(id, params, port, free_budget_bytes, &[], 0).await
    }

    /// The plan as if the whole budget were free and nothing else ran. The same parameters
    /// always give the same command, whatever the machine's memory looks like right now.
    pub(crate) async fn plan_alone(&self, id: &str, params: &LoadParams) -> Result<LaunchSpec> {
        self.plan_within(id, params, self.memory_budget().await).await
    }

    /// `plan_alone` with `budget` to use instead of the whole one.
    pub(crate) async fn plan_within(&self, id: &str, params: &LoadParams, budget: u64) -> Result<LaunchSpec> {
        Ok(self.plan_in_room(id, params, 1, budget, None).await?.0)
    }

    /// `leaving` are loaded models that stop before this launch. `aside` is memory the
    /// prompt cache leaves for an embedding model that isn't loaded yet.
    async fn plan_replacing(
        &self,
        id: &str,
        params: &LoadParams,
        port: u16,
        free_budget_bytes: u64,
        leaving: &[String],
        aside: u64,
    ) -> Result<(LaunchSpec, u64, Vec<String>)> {
        let cache_room = self.cache_room(id, leaving).await.saturating_sub(aside);
        self.plan_in_room(id, params, port, free_budget_bytes, Some(cache_room)).await
    }

    async fn plan_in_room(
        &self,
        id: &str,
        params: &LoadParams,
        port: u16,
        free_budget_bytes: u64,
        cache_room_bytes: Option<u64>,
    ) -> Result<(LaunchSpec, u64, Vec<String>)> {
        let entry = self.entry(id).await.ok_or_else(|| anyhow!("unknown model {id}"))?;
        if entry.is_draft {
            bail!("{id} is a draft model; pick it as the draft of a main model instead");
        }
        let eng = {
            let engines = self.engines.read().await;
            engine::choose_engine(&entry, params, &engines)?.clone()
        };
        let draft = self.resolve_draft(&entry, params, &eng).await;
        if let Some(path) = draft.as_deref().map(std::path::Path::new).filter(|p| p.is_absolute()) {
            anyhow::ensure!(path.exists(), "draft model is missing");
        }
        let vram_budget_bytes = (!self.hardware.unified_memory).then(|| self.hardware.gpu.as_ref().map(|g| g.budget_bytes())).flatten();
        let mem = engine::MemInfo { total_bytes: self.hardware.total_memory_bytes, free_budget_bytes, cache_room_bytes, vram_budget_bytes };
        let spec = engine::build_launch(&eng, &entry, params, draft.as_deref(), port, mem)?;
        let est = spec.memory_limit.unwrap_or(spec.uncapped_bytes);
        Ok((spec, est, eng.manifest.api.clone()))
    }

    /// Other models this app started: failed ones, then the least recently used, pinned ones last.
    async fn others_by_lru(&self, id: &str) -> Vec<(String, u64)> {
        let pinned = self.config.read().await.residency.pinned.clone();
        let mut v: Vec<(String, (bool, bool, u64), u64)> = self
            .instances
            .read()
            .await
            .values()
            .filter(|i| i.managed && i.model_id != id)
            .map(|i| {
                let running = !i.failed.load(Ordering::Relaxed);
                let order = (running, running && self.pinned_in(&pinned, &i.model_id), i.last_used.load(Ordering::Relaxed));
                (i.model_id.clone(), order, i.held_memory())
            })
            .collect();
        v.sort_by_key(|(_, order, _)| *order);
        v.into_iter().map(|(m, _, e)| (m, e)).collect()
    }

    /// What a launch of `id` may fill in all, its prompt cache included. Stricter than the
    /// admission check: loaded models count with their caches full, a forced load still
    /// leaves other programs their share, and where the GPU shares memory with everything
    /// else, what is really free right now is the limit.
    async fn cache_room(&self, id: &str, leaving: &[String]) -> u64 {
        let ceiling = self.admission_ceiling().await.0;
        let instances = self.instances.read().await;
        let (gone, staying): (Vec<_>, Vec<_>) =
            instances.values().filter(|i| i.managed).partition(|i| i.model_id == id || leaving.contains(&i.model_id));
        let held =
            staying.iter().map(|i| i.full_memory()).sum::<u64>().saturating_add(self.stray_bytes()).saturating_add(self.reserved_bytes());
        let room = ceiling.saturating_sub(held);
        match detect::hardware::available_memory() {
            free if free > 0 && self.hardware.unified_memory => room.min(free.saturating_add(gone.iter().map(|i| i.reclaimable()).sum())),
            _ => room,
        }
    }

    /// Starts a model. Returns once the process is spawned; readiness is tracked in the background.
    /// With `max_loaded_models` reached, the least recently used models are unloaded first.
    pub async fn load(self: &Arc<Self>, id: &str, overrides: Option<LoadParams>, opts: LoadOptions) -> Result<LoadOutcome> {
        let _g = self.load_lock.lock().await;
        let outcome = self.load_locked(id, overrides, opts, None).await?;
        self.loaded_by_user(&outcome.instance);
        Ok(outcome)
    }

    async fn load_locked(
        self: &Arc<Self>,
        id: &str,
        overrides: Option<LoadParams>,
        opts: LoadOptions,
        shared: Option<&SharedModel>,
    ) -> Result<LoadOutcome> {
        if self.quitting.load(Ordering::Acquire) {
            bail!("the app is quitting");
        }
        let remote = shared.is_some();
        if let Some(i) = self.instances.read().await.get(id) {
            let st = i.state.read().await.clone();
            if matches!(st, InstanceState::Loading | InstanceState::Ready) {
                if remote && shared != i.shared_model.as_ref() {
                    return Err(ModelUnavailable.into());
                }
                return Ok(LoadOutcome { instance: i.clone(), unloaded: vec![] });
            }
        }
        // A failed or stopped instance is replaced, once its engine has really ended.
        let old = self.instances.write().await.remove(id);
        if let Some(old) = old {
            if let Some(p) = &old.proc_ {
                self.stop_engine(p, Duration::from_secs(5)).await;
            }
            self.events.emit(Draft::new("model_unloaded", unload_message(id, "cleared")).model(id).reason("cleared"));
        }
        let entry = self.entry(id).await.ok_or_else(|| anyhow!("unknown model {id}"))?;
        if entry.is_draft {
            bail!("{id} is a draft model; pick it as the draft of a main model instead");
        }
        self.settle_memory().await;

        let params = self.effective_params(id, overrides).await;
        let cfg = self.config.read().await.clone();

        let taken: Vec<u16> = self.instances.read().await.values().filter_map(|i| i.port).collect();
        let port = process::free_port(cfg.backend_port_start, &taken)?;
        self.recheck_other_programs().await;
        let Admission { budget, others: other_programs, other_bytes, .. } = self.admission().await;
        // Preview already leaves out the models that go. Do not stop them until the
        // replacement and the entire eviction set have passed preflight.
        let side::Arrangement { mut spec, mut est, mut api, leaving: mut unloaded, replaced, staying, side, .. } =
            self.arrange(id, &params, port, budget).await?;
        self.check_pinned(&unloaded, opts.replace_pinned).await?;
        self.check_idle(&unloaded).await?;
        // Tuning trials and engine tests can't be unloaded to make room, so they always count.
        let mut used = staying.iter().map(|(_, m)| m).sum::<u64>().saturating_add(self.stray_bytes()).saturating_add(self.reserved_bytes());
        if opts.force && used.saturating_add(spec.required_bytes()) > budget {
            let whole = self.memory_budget().await;
            (spec, est, api) = self.plan_replacing(id, &params, port, whole.saturating_sub(used), &unloaded, 0).await?;
        }
        let mut warnings = Vec::new();
        let mut n = spec.required_bytes();
        if n > 0 && used.saturating_add(n) > budget {
            // Which loaded models would have to go for this one to fit.
            let mut would = Vec::new();
            let mut freed = 0u64;
            for (other, e) in &staying {
                if (used - freed).saturating_add(n) <= budget {
                    break;
                }
                freed += e;
                would.push(other.clone());
            }
            let fits_after = n <= budget && (used - freed).saturating_add(n) <= budget;
            if opts.make_room && fits_after {
                unloaded.extend(would);
                self.check_pinned(&unloaded, opts.replace_pinned).await?;
                self.check_idle(&unloaded).await?;
                used -= freed;
                (spec, est, api) = self.plan_replacing(id, &params, port, budget.saturating_sub(used), &unloaded, 0).await?;
                n = spec.required_bytes();
            } else if !opts.force {
                return Err(NotEnoughMemory {
                    model_id: id.to_string(),
                    needed_bytes: n,
                    in_use_bytes: used,
                    budget_bytes: budget,
                    would_unload: if fits_after { would } else { vec![] },
                    // Only when it would fit without them (and without what `make_room` can stop).
                    reserved_bytes: Some(self.reserved_bytes())
                        .filter(|r| (used - freed).saturating_sub(*r).saturating_add(n) <= budget)
                        .unwrap_or(0),
                    other_programs: if other_bytes > 0 { other_programs } else { vec![] },
                }
                .into());
            }
            if used.saturating_add(n) > budget {
                warnings.push(Warning {
                    code: "over_budget".into(),
                    message: format!(
                        "Loaded over the memory budget ({:.1} GiB needed, {:.1} GiB free). It may use swap and run slowly.",
                        n as f64 / GIB,
                        budget.saturating_sub(used) as f64 / GIB
                    ),
                    needed_bytes: Some(n),
                    limit_bytes: Some(budget.saturating_sub(used)),
                    ..Default::default()
                });
            }
        }
        // The engine was given a memory cap smaller than the model would like.
        // Only worth saying when other models took part of the budget.
        if let Some(cap) = spec.memory_limit {
            let want = spec.uncapped_bytes;
            if want > cap + cap / 10 && cap + (1 << 30) < budget {
                warnings.push(Warning {
                    code: "memory_capped".into(),
                    message: format!(
                        "{} runs with a {:.1} GiB memory cap, less than the about {:.1} GiB this model would like. It may run slower.",
                        spec.engine_id,
                        cap as f64 / GIB,
                        want as f64 / GIB
                    ),
                    needed_bytes: Some(want),
                    limit_bytes: Some(cap),
                    ..Default::default()
                });
            }
        }

        let context_source = self.context_origin(id, &spec).await;
        if remote && shared != spec.shared_model.as_ref() {
            return Err(ModelUnavailable.into());
        }
        anyhow::ensure!(spec.program.is_file(), "engine executable is missing");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            anyhow::ensure!(spec.program.metadata()?.permissions().mode() & 0o111 != 0, "engine is not executable");
        }
        if let Some(path) = &entry.path {
            anyhow::ensure!(path.exists(), "model file is missing");
        }
        for (n, other) in unloaded.iter().enumerate() {
            let reason = if n < replaced { "replaced" } else { "make_room" };
            self.unload_locked(other, !remote, reason).await?;
        }
        self.settle_memory().await;
        // Measured after the stops above, so a switch compares against the
        // memory the old model gave back, not what it held.
        if !warnings.iter().any(|w| w.code == "over_budget") {
            warnings.extend(self.launch_warning(&spec, est, 0));
        }
        let proc_ = process::spawn(&spec)?;
        let slots = slots_of(&params);
        let inst = Arc::new(Instance {
            model_id: id.to_string(),
            engine_id: spec.engine_id.clone(),
            port: Some(port),
            base_url: format!("http://127.0.0.1:{port}/v1"),
            api_key: None,
            api,
            managed: true,
            client_model: Some(ClientModel::new(&entry, spec.context, &spec.engine_id, &spec.args, &spec.efforts)),
            in_use: AtomicU64::new(0),
            shared_model: spec.shared_model.clone(),
            remote_load: remote,
            residency: Default::default(),
            state: RwLock::new(InstanceState::Loading),
            upstream_model: RwLock::new(id.to_string()),
            logs: proc_.logs.clone(),
            proc_: Some(proc_.clone()),
            command_line: spec.command_line(),
            params,
            est_memory_bytes: est,
            unasked_cache: spec.prompt_cache.as_ref().map_or(0, |c| c.unasked_bytes()),
            side,
            failed: AtomicBool::new(false),
            started_at: now(),
            last_used: AtomicU64::new(now()),
            requests: AtomicU64::new(0),
            warnings,
            context: spec.context,
            context_source,
            slots,
            mapped_files: spec.mapped_files.clone(),
            monitor: Arc::new(Monitor::recording(self.requests.clone(), id, &spec.engine_id, proc_.logs.clone())),
        });
        self.instances.write().await.insert(id.to_string(), inst.clone());
        if !remote {
            self.clients_changed.notify_one();
        }
        self.save_running().await;
        self.events.emit(
            Draft::new("model_loading", format!("{id} is loading with {}", inst.engine_id))
                .model(id)
                .reason(if remote { "remote_request" } else { "request" })
                .data(serde_json::json!({
                    "engine_id": inst.engine_id, "estimated_bytes": est, "prompt_cache": spec.prompt_cache, "unloaded": unloaded,
                })),
        );

        let me = self.clone();
        let watch = inst.clone();
        let timeout = Duration::from_secs(cfg.load_timeout_secs);
        tokio::spawn(async move {
            match process::wait_ready(&me.http, &spec, &proc_, timeout).await.and_then(|()| {
                // Some engines pass their health check and then fail warming up.
                match process::find_fatal(&proc_.logs, &spec.fatal_logs, 0) {
                    (Some(line), _) => Err(anyhow!("engine reported an error: {line}")),
                    _ => Ok(()),
                }
            }) {
                Ok(()) => {
                    if let Some(name) = process::upstream_model_name(&me.http, &watch.base_url).await {
                        *watch.upstream_model.write().await = name;
                    }
                    // The idle time starts now, not when the load began.
                    watch.residency.restart();
                    if !watch.reached(InstanceState::Ready).await {
                        return;
                    }
                    if !remote {
                        me.clients_changed.notify_one();
                    }
                    tracing::info!("{} is ready on port {}", watch.model_id, spec.port);
                    me.events.emit(Draft::new("model_ready", format!("{} is ready", watch.model_id)).model(&watch.model_id));
                }
                // Unloaded before it was ready: the engine ended because it was told to.
                Err(_) if *watch.state.read().await == InstanceState::Stopping => return,
                Err(e) => {
                    tracing::warn!("{} failed to load: {e}", watch.model_id);
                    watch.failed.store(true, Ordering::Relaxed);
                    me.stop_engine(&proc_, Duration::from_secs(5)).await;
                    if !watch.reached(InstanceState::Failed(e.to_string())).await {
                        return;
                    }
                    if !remote {
                        me.clients_changed.notify_one();
                    }
                    me.events.emit(
                        Draft::new("model_failed", format!("{} failed to load: {e}", watch.model_id)).model(&watch.model_id).reason("load"),
                    );
                    return;
                }
            }
            // Notice crashes and fatal errors after the model was ready.
            let mut seen = 0u64;
            loop {
                tokio::time::sleep(Duration::from_secs(2)).await;
                if *watch.state.read().await == InstanceState::Stopping {
                    return;
                }
                let (fatal, next) = process::find_fatal(&proc_.logs, &spec.fatal_logs, seen);
                seen = next;
                if let Some(line) = fatal {
                    tracing::warn!("{} reported a fatal error: {line}", watch.model_id);
                    if !watch.reached(InstanceState::Failed(format!("engine reported an error: {line}"))).await {
                        return;
                    }
                    watch.failed.store(true, Ordering::Relaxed);
                    if !remote {
                        me.clients_changed.notify_one();
                    }
                    me.events.emit(
                        Draft::new("model_failed", format!("{} reported an error: {line}", watch.model_id))
                            .model(&watch.model_id)
                            .reason("fatal_log"),
                    );
                    me.stop_engine(&proc_, Duration::from_secs(5)).await;
                    return;
                }
                if let Some(status) = proc_.exited().await {
                    let tail = proc_.last_lines(10).await;
                    if !watch.reached(InstanceState::Failed(format!("engine exited ({status}):\n{tail}"))).await {
                        return;
                    }
                    watch.failed.store(true, Ordering::Relaxed);
                    if !remote {
                        me.clients_changed.notify_one();
                    }
                    me.events.emit(
                        Draft::new("model_failed", format!("{}'s engine exited ({status})", watch.model_id))
                            .model(&watch.model_id)
                            .reason("exited"),
                    );
                    return;
                }
            }
        });
        Ok(LoadOutcome { instance: inst, unloaded })
    }

    /// Waits until a model is ready (used by the gateway's load-on-demand).
    pub async fn wait_ready(&self, inst: &Instance, timeout: Duration) -> Result<()> {
        let start = std::time::Instant::now();
        loop {
            match inst.state.read().await.clone() {
                InstanceState::Ready => return Ok(()),
                InstanceState::Failed(e) => bail!("{} failed to load: {e}", inst.model_id),
                InstanceState::Stopping => bail!("{} is being unloaded", inst.model_id),
                InstanceState::Loading => {}
            }
            if start.elapsed() > timeout {
                bail!("{} is still loading", inst.model_id);
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
    }

    async fn check_idle(&self, ids: &[String]) -> Result<()> {
        let instances = self.instances.read().await;
        if ids.iter().any(|id| instances.get(id).is_some_and(|i| i.in_use.load(Ordering::Acquire) != 0)) {
            return Err(ModelBusy.into());
        }
        Ok(())
    }

    pub async fn unload(self: &Arc<Self>, id: &str) -> Result<()> {
        self.unload_with_confirmation(id, false).await
    }

    pub async fn unload_with_confirmation(self: &Arc<Self>, id: &str, force: bool) -> Result<()> {
        let _g = self.load_lock.lock().await;
        if !force {
            self.check_idle(&[id.to_owned()]).await?;
        }
        self.unload_locked(id, true, "user").await
    }

    /// Unload with load_lock held and the entire victim set checked. `reason` goes
    /// into the `model_unloaded` event: user, replaced, make_room, idle, keep_alive or client_request.
    async fn unload_locked(self: &Arc<Self>, id: &str, notify: bool, reason: &'static str) -> Result<()> {
        self.unload_locked_with(id, notify, reason, None).await
    }

    async fn unload_locked_with(
        self: &Arc<Self>,
        id: &str,
        notify: bool,
        reason: &'static str,
        data: Option<serde_json::Value>,
    ) -> Result<()> {
        let inst = self.instances.read().await.get(id).cloned().ok_or_else(|| anyhow!("{id} is not loaded"))?;
        if !inst.managed {
            bail!("{id} runs in another program; stop it there");
        }
        *inst.state.write().await = InstanceState::Stopping;
        self.events
            .emit(Draft { data: data.clone(), ..Draft::new("model_unloading", format!("{id} is stopping")).model(id).reason(reason) });
        // On its own: the request that asked for this ends when its client goes away, and
        // the model would stay "stopping" for good.
        let (me, id) = (self.clone(), id.to_string());
        let stopped = tokio::spawn(async move {
            if let Some(p) = &inst.proc_ {
                me.stop_engine(p, Duration::from_secs(15)).await;
            }
            {
                let mut instances = me.instances.write().await;
                // Someone else may have finished this, and even loaded the model again.
                if !instances.get(&id).is_some_and(|now| Arc::ptr_eq(now, &inst)) {
                    return;
                }
                instances.remove(&id);
            }
            me.save_running().await;
            if notify {
                me.clients_changed.notify_one();
            }
            me.events.emit(Draft { data, ..Draft::new("model_unloaded", unload_message(&id, reason)).model(&id).reason(reason) });
        });
        stopped.await.map_err(|e| anyhow!("stopping the model failed: {e}"))
    }

    /// Stops an engine. Every stop goes through here, so the next launch can tell how
    /// recent the last one is.
    pub(crate) async fn stop_engine(&self, proc_: &process::ProcHandle, grace: Duration) {
        proc_.stop(grace).await;
        *self.last_stop.lock().unwrap() = Some(std::time::Instant::now());
    }

    /// macOS VM statistics can lag about a second behind a process exit. Waits until they
    /// include the last stop, so a launch that sizes itself by the free memory doesn't
    /// come out small because of an engine that is already gone.
    pub(crate) async fn settle_memory(&self) {
        const LAG: Duration = Duration::from_millis(1200);
        let stopped = *self.last_stop.lock().unwrap();
        if let Some(left) = stopped.filter(|_| self.hardware.unified_memory).and_then(|at| LAG.checked_sub(at.elapsed())) {
            tokio::time::sleep(left).await;
        }
    }

    /// Stops every model this app started, all at the same time (quitting shouldn't
    /// take 15 seconds per model), and whatever is being tuned.
    /// From now on no model starts; the app is about to end.
    pub fn no_more_loads(&self) {
        self.quitting.store(true, Ordering::Release);
    }

    pub async fn unload_all(&self) {
        tokio::join!(self.stop_measuring(Duration::from_secs(16)), self.unload_models());
    }

    async fn unload_models(&self) {
        let _g = self.load_lock.lock().await;
        let list: Vec<Arc<Instance>> = self.instances.read().await.values().filter(|i| i.managed).cloned().collect();
        let stops = list.iter().map(|inst| async move {
            *inst.state.write().await = InstanceState::Stopping;
            if let Some(p) = &inst.proc_ {
                self.stop_engine(p, Duration::from_secs(15)).await;
            }
        });
        futures_util::future::join_all(stops).await;
        self.instances.write().await.retain(|_, i| !i.managed);
        self.save_running().await;
        for inst in &list {
            self.events.emit(Draft::new("model_unloaded", unload_message(&inst.model_id, "quit")).model(&inst.model_id).reason("quit"));
        }
    }

    /// Writes running.json: the engines this manager runs, so a later run can stop
    /// them if this one ends without doing so.
    pub async fn save_running(&self) {
        let me = std::process::id();
        let list: Vec<(u32, String, String, Option<u16>)> = self
            .instances
            .read()
            .await
            .values()
            .filter(|i| i.managed && !i.failed.load(Ordering::Relaxed))
            .filter_map(|i| Some((i.proc_.as_ref()?.pid?, i.model_id.clone(), i.engine_id.clone(), i.port)))
            .collect();
        let programs: HashMap<String, PathBuf> =
            self.engines.read().await.iter().map(|e| (e.manifest.id.clone(), e.path.clone())).collect();
        let dir = self.config_dir.clone();
        let manager_started = self.own_start;
        let _ = tokio::task::spawn_blocking(move || {
            let records: Vec<crate::orphans::RunningRecord> = list
                .into_iter()
                .map(|(pid, model_id, engine_id, port)| crate::orphans::RunningRecord {
                    pid,
                    started: crate::orphans::process_info(pid).map(|p| p.start).unwrap_or(0),
                    program: programs.get(&engine_id).cloned().unwrap_or_default(),
                    model_id,
                    engine_id,
                    port,
                    manager_pid: me,
                    manager_started,
                })
                .collect();
            if let Err(e) = crate::orphans::save_records(&dir, &records) {
                tracing::warn!("can't write {}: {e}", crate::orphans::record_path(&dir).display());
            }
        })
        .await;
    }

    /// Memory of tuning trials and engine tests that are running.
    pub fn reserved_bytes(&self) -> u64 {
        self.reserved.load(Ordering::Acquire)
    }

    /// Budget still free for an engine started outside the model list, and the whole
    /// admission budget. Call with `load_lock` held, plan and spawn under it, and keep
    /// the `reserve` guard until the engine has stopped, so loads and other trials see it.
    pub(crate) async fn unlisted_budget(&self) -> (u64, u64) {
        self.recheck_other_programs().await;
        let budget = self.admission().await.budget;
        let used = self.memory_in_use().await.saturating_add(self.stray_bytes()).saturating_add(self.reserved_bytes());
        (budget.saturating_sub(used), budget)
    }

    /// Holds an unlisted engine's memory. Its prompt cache at the default size isn't
    /// counted: a few test prompts don't fill it, as with a loaded model's.
    pub(crate) fn reserve_for(&self, spec: &LaunchSpec) -> Reservation {
        let unasked = spec.prompt_cache.as_ref().map_or(0, |c| c.unasked_bytes());
        self.reserve(spec.memory_limit.unwrap_or(spec.uncapped_bytes.saturating_sub(unasked)))
    }

    fn reserve(&self, bytes: u64) -> Reservation {
        self.reserved.fetch_add(bytes, Ordering::AcqRel);
        Reservation(self.reserved.clone(), bytes)
    }

    /// Memory held by engines nobody manages.
    pub fn stray_bytes(&self) -> u64 {
        self.strays.read().unwrap().iter().map(|s| s.memory_bytes).sum()
    }

    pub fn strays(&self) -> Vec<crate::orphans::Stray> {
        self.strays.read().unwrap().clone()
    }

    /// Installed engines as programs, to recognise their processes.
    pub(crate) async fn engine_programs(&self) -> Vec<crate::orphans::EngineProgram> {
        self.engines
            .read()
            .await
            .iter()
            .map(|e| crate::orphans::EngineProgram {
                id: e.manifest.id.clone(),
                name: e.manifest.name.clone(),
                program: e.path.clone(),
                prefix_args: e.prefix_args.clone(),
            })
            .collect()
    }

    /// Looks for engine processes nobody manages (see `orphans::find_strays`).
    pub async fn scan_strays(&self) {
        let engines = self.engine_programs().await;
        let (ours, files): (Vec<u32>, Vec<PathBuf>) = {
            let inst = self.instances.read().await;
            (inst.values().filter_map(|i| i.proc_.as_ref()?.pid).collect(), inst.values().flat_map(|i| i.mapped_files.clone()).collect())
        };
        if engines.is_empty() {
            return;
        }
        let found = tokio::task::spawn_blocking(move || crate::orphans::find_strays(&engines, &ours, &files)).await.unwrap_or_default();
        let pids = |list: &[crate::orphans::Stray]| list.iter().map(|s| s.pid).collect::<std::collections::BTreeSet<_>>();
        let changed = pids(&self.strays.read().unwrap()) != pids(&found);
        *self.strays.write().unwrap() = found;
        if changed {
            let n = self.strays.read().unwrap().len();
            self.events.emit(
                Draft::new("strays_changed", format!("{n} engine processes run without a manager")).data(serde_json::json!({"count": n})),
            );
        }
    }

    /// Re-checks for stray engines every ten seconds.
    pub async fn stray_watch(self: Arc<Self>) {
        loop {
            tokio::time::sleep(Duration::from_secs(10)).await;
            self.scan_strays().await;
        }
    }

    /// Stops a stray engine the user picked, after checking it still is one.
    pub async fn stop_stray(&self, pid: u32) -> Result<()> {
        self.scan_strays().await;
        if !self.strays.read().unwrap().iter().any(|s| s.pid == pid) {
            bail!("process {pid} is not an engine left without a manager");
        }
        tokio::task::spawn_blocking(move || crate::orphans::stop_pid(pid, Duration::from_secs(10))).await?;
        self.scan_strays().await;
        Ok(())
    }

    pub async fn new_job(&self, kind: &str, model_id: &str) -> String {
        self.add_job(kind, model_id, None).await
    }

    /// Nothing waits after the job is in the list, so a dropped caller can't leave one
    /// there that nobody works on.
    pub(crate) async fn add_job(&self, kind: &str, model_id: &str, cancel: Option<crate::jobs::CancelFlag>) -> String {
        let id = format!("job{}", self.job_seq.fetch_add(1, Ordering::Relaxed));
        self.jobs.write().await.insert(
            id.clone(),
            Job {
                id: id.clone(),
                kind: kind.into(),
                model_id: model_id.into(),
                status: "running".into(),
                progress: vec![],
                result: None,
                error: None,
                started_at: now(),
                detail: None,
                cancel,
            },
        );
        self.events
            .emit(Draft::new("job_started", format!("{kind} started for {model_id}")).model(model_id).job(&id).reason(job_kind(kind)));
        id
    }

    pub async fn job_progress(&self, id: &str, line: impl Into<String>) {
        let line = line.into();
        let Some((kind, model)) = self.jobs.write().await.get_mut(id).map(|j| {
            j.progress.push(line.clone());
            (j.kind.clone(), j.model_id.clone())
        }) else {
            return;
        };
        self.events.emit(Draft::new("job_progress", line).model(model).job(id).reason(job_kind(&kind)));
    }

    pub async fn job_finish(&self, id: &str, result: Result<serde_json::Value>) {
        let Some((kind, model, status, message)) = self.jobs.write().await.get_mut(id).map(|j| {
            let message = match result {
                Ok(v) => {
                    j.status = "done".into();
                    j.result = Some(v);
                    format!("{} finished for {}", j.kind, j.model_id)
                }
                Err(e) => {
                    j.status = "failed".into();
                    let m = format!("{} failed for {}: {e}", j.kind, j.model_id);
                    j.error = Some(e.to_string());
                    m
                }
            };
            (j.kind.clone(), j.model_id.clone(), j.status.clone(), message)
        }) else {
            return;
        };
        self.events.emit(
            Draft::new("job_finished", message).model(model).job(id).reason(job_kind(&kind)).data(serde_json::json!({"status": status})),
        );
    }

    /// Model ids the gateway can serve: loaded ones, plus all main models when auto_load is on.
    pub async fn servable_models(&self) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = Vec::new();
        for i in self.instances.read().await.values() {
            // Loading models are listed too, so clients see them right after "load".
            if matches!(*i.state.read().await, InstanceState::Ready | InstanceState::Loading) {
                out.push((i.model_id.clone(), i.engine_id.clone()));
            }
        }
        if self.config.read().await.auto_load {
            for e in self.catalog.read().await.iter() {
                if !e.is_draft && !e.engines.is_empty() && !out.iter().any(|(id, _)| id == &e.id) {
                    out.push((e.id.clone(), e.engines[0].clone()));
                }
            }
        }
        out.sort();
        out
    }

    pub(crate) async fn reserve_loaded(&self, id: &str) -> Result<RequestLease> {
        let _guard = self.load_lock.lock().await;
        let inst = self.instances.read().await.get(id).cloned().ok_or(ModelUnavailable)?;
        self.used_by(&inst, &residency::Caller::Local);
        Ok(RequestLease::acquire(inst))
    }

    /// An explicit test uses the same admission and busy checks as the Load button.
    pub(crate) async fn test_instance(self: &Arc<Self>, id: &str) -> Result<RequestLease> {
        let lease = {
            let _guard = self.load_lock.lock().await;
            let loaded = self.load_locked(id, None, LoadOptions::default(), None).await?;
            self.used_by(&loaded.instance, &residency::Caller::Local);
            RequestLease::acquire(loaded.instance)
        };
        let timeout = Duration::from_secs(self.config.read().await.load_timeout_secs);
        self.wait_ready(&lease, timeout).await?;
        lease.touch();
        Ok(lease)
    }

    /// How long a gateway request may wait for the engine's next bytes.
    pub async fn stream_idle_timeout(&self) -> Duration {
        Duration::from_secs(self.config.read().await.stream_idle_timeout_secs.max(1))
    }

    /// Whether the engine that serves (or would serve) `model` offers `api`, without
    /// loading anything. None when the model is unknown; the request path reports that.
    pub async fn serves_api(&self, model: &str, remote: bool, api: &str) -> Option<bool> {
        let model = self.resolve_id(model).await;
        let model = model.as_str();
        if remote {
            // A shared device learns nothing about models it may not use (None leads to 404),
            // and a shared model runs on the engine that was approved for it.
            let (approved, _) = crate::sharing::approved(self, model).await?;
            if let Some(i) = self.instances.read().await.get(model).filter(|i| i.shared_model.as_ref() == Some(&approved)) {
                return Some(i.api.iter().any(|a| a == api));
            }
            let engines = self.engines.read().await;
            return engines.iter().find(|e| e.id() == approved.engine).map(|e| e.manifest.api.iter().any(|a| a == api));
        }
        let instances = self.instances.read().await;
        let mut found = instances.get(model).cloned();
        if !remote && found.is_none() {
            for i in instances.values() {
                if *i.upstream_model.read().await == model {
                    found = Some(i.clone());
                    break;
                }
            }
        }
        drop(instances);
        if let Some(i) = found.filter(|i| !i.failed.load(Ordering::Relaxed)) {
            return Some(i.api.iter().any(|a| a == api));
        }
        let entry = self.entry(model).await?;
        let params = self.effective_params(model, None).await;
        let engines = self.engines.read().await;
        let eng = engine::choose_engine(&entry, &params, &engines).ok()?;
        Some(eng.manifest.api.iter().any(|a| a == api))
    }

    pub(crate) async fn by_upstream_name(&self, name: &str) -> Option<Arc<Instance>> {
        for i in self.instances.read().await.values() {
            if *i.upstream_model.read().await == name {
                return Some(i.clone());
            }
        }
        None
    }

    /// Finds the instance for a request, loading it if auto_load allows.
    pub async fn instance_for(self: &Arc<Self>, model: &str, remote: bool) -> Result<RequestLease> {
        self.checked_instance_for(model, remote, |_| Ok(())).await
    }

    /// Check per-model LAN options against the very plan that authorized the
    /// request, before the request can start or evict an engine.
    pub(crate) async fn checked_instance_for(
        self: &Arc<Self>,
        model: &str,
        remote: bool,
        check: impl FnOnce(&ClientModel) -> Result<()>,
    ) -> Result<RequestLease> {
        let model = self.resolve_id(model).await;
        let model = model.as_str();
        let caller = if remote { residency::Caller::Remote(crate::sharing::caller()?) } else { residency::Caller::Local };
        let start = std::time::Instant::now();
        let deadline = start + self.config.read().await.residency.switch_wait();
        let mut check = Some(check);
        let mut checked = None;
        // Once, or again while the model to replace is still answering, up to `switch_wait_secs`.
        let lease = loop {
            let guard = self.load_lock.lock().await;
            let shared = if remote {
                let (approved, info) = crate::sharing::approved(self, model).await.ok_or(ModelUnavailable)?;
                if let Some(check) = check.take() {
                    check(&info)?;
                }
                let options = (info.reasoning, info.explicit_variants);
                // The request was already changed to fit other options; let the client ask again.
                if checked.as_ref().is_some_and(|before| *before != options) {
                    let e = ModelBusy.into();
                    self.report_refused_switch(model, &caller, &e, start.elapsed());
                    return Err(e);
                }
                checked = Some(options);
                Some(approved)
            } else {
                None
            };
            let mut found = self.instances.read().await.get(model).cloned();
            // Only local clients may use an upstream alias.
            if !remote && found.is_none() {
                found = self.by_upstream_name(model).await;
            }
            // Unloads hold the lock, so this one's request was given up half-way. Loading waits
            // for the old engine to end.
            let stopping = match &found {
                Some(i) => *i.state.read().await == InstanceState::Stopping,
                None => false,
            };
            let inst = match found {
                Some(i) if remote && i.shared_model != shared => return Err(ModelUnavailable.into()),
                Some(i) if !stopping && !i.failed.load(Ordering::Relaxed) => i,
                _ => {
                    if (!remote && !self.config.read().await.auto_load) || self.entry(model).await.is_none() {
                        return Err(ModelUnavailable.into());
                    }
                    match self.load_locked(model, None, LoadOptions::default(), shared.as_ref()).await {
                        Ok(loaded) => loaded.instance,
                        Err(e) if e.is::<ModelBusy>() && std::time::Instant::now() < deadline => {
                            drop(guard);
                            self.wait_for_switch(model, deadline).await;
                            continue;
                        }
                        Err(e) => {
                            self.report_refused_switch(model, &caller, &e, start.elapsed());
                            return Err(e);
                        }
                    }
                }
            };
            self.used_by(&inst, &caller);
            break RequestLease::acquire(inst);
        };
        let timeout = Duration::from_secs(self.config.read().await.load_timeout_secs);
        self.wait_ready(&lease, timeout).await?;
        lease.touch();
        Ok(lease)
    }

    pub fn format_of(entry: &CatalogEntry) -> &'static str {
        match entry.format {
            ModelFormat::Gguf => "gguf",
            ModelFormat::Mlx => "mlx",
            ModelFormat::Remote => "remote",
        }
    }
}

/// The `reason` of job events: the job's kind, as a static string.
pub(crate) fn job_kind(kind: &str) -> &'static str {
    match kind {
        "bench" => "bench",
        "autotune" => "autotune",
        "engine-test" => "engine_test",
        _ => "other",
    }
}

fn unload_message(id: &str, reason: &str) -> String {
    match reason {
        "replaced" => format!("{id} was unloaded to make way for another model (max_loaded_models)"),
        "make_room" => format!("{id} was unloaded to free memory for another model"),
        "idle" => format!("{id} was unloaded after its idle limit"),
        "keep_alive" => format!("{id} was unloaded when the time a client asked for ran out"),
        "client_request" => format!("{id} was unloaded because a client asked for it"),
        "quit" => format!("{id} was unloaded because the app is quitting"),
        "cleared" => format!("{id}'s failed instance was cleared before loading it again"),
        _ => format!("{id} was unloaded"),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    const GIB_BYTES: u64 = 1 << 30;

    #[tokio::test]
    async fn a_connected_server_cannot_redirect_requests_to_this_computer() {
        use axum::response::Redirect;
        use std::sync::atomic::{AtomicBool, Ordering};
        static REACHED: AtomicBool = AtomicBool::new(false);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let management = || async { REACHED.store(true, Ordering::Relaxed) };
        let app = axum::Router::new()
            .route("/v1/chat/completions", axum::routing::post(|| async { Redirect::temporary("/lmm/sharing/key/rotate") }))
            .route("/lmm/sharing/key/rotate", axum::routing::post(management));
        tokio::spawn(async move { axum::serve(listener, app).await });
        let reply = http_client().unwrap().post(format!("{base}/v1/chat/completions")).json(&serde_json::json!({})).send().await.unwrap();
        assert_eq!(reply.status(), 307);
        assert!(!REACHED.load(Ordering::Relaxed));
    }

    pub(crate) fn test_manager(dir: &std::path::Path, total: u64) -> Arc<Manager> {
        let llama = engine::BUILTIN.iter().find(|(n, _)| *n == "llamacpp.toml").unwrap().1;
        let eng = InstalledEngine {
            manifest: toml::from_str(llama).unwrap(),
            path: dir.join("llama-server"),
            prefix_args: vec![],
            runtime_dir: None,
            model_dirs: vec![],
            version: None,
            manifest_source: "builtin".into(),
            help_text: String::new(),
        };
        let entry = CatalogEntry {
            id: "big".into(),
            display_name: "Big".into(),
            format: ModelFormat::Gguf,
            path: Some(dir.join("big.gguf")),
            shard_count: 1,
            size_bytes: 10 * GIB_BYTES,
            source: "folder".into(),
            repo: None,
            model_ref: None,
            gguf: None,
            quant: None,
            is_draft: false,
            mmproj: None,
            draft_candidates: vec![],
            engines: vec!["llamacpp".into()],
            preferred_engine: None,
        };
        let mut hardware = detect::detect_hardware();
        hardware.total_memory_bytes = total;
        hardware.unified_memory = false;
        // This computer's own card would cap the automatic context.
        hardware.gpu = None;
        Arc::new(Manager {
            settings_lock: Mutex::new(()),
            sharing: Mutex::new(Sharing::read(dir)),
            config_dir: dir.to_path_buf(),
            config: RwLock::new(AppConfig::default()),
            hardware,
            engines: RwLock::new(vec![eng]),
            engine_status: RwLock::new(vec![]),
            discovered: RwLock::new(vec![]),
            catalog: RwLock::new(vec![entry]),
            folders: RwLock::new(vec![]),
            running_found: RwLock::new(vec![]),
            remotes: RwLock::new(HashMap::new()),
            profiles: RwLock::new(Profiles::default()),
            instances: RwLock::new(HashMap::new()),
            jobs: RwLock::new(HashMap::new()),
            load_lock: Mutex::new(()),
            client_lock: Mutex::new(()),
            clients_changed: tokio::sync::Notify::new(),
            http: http_client().unwrap(),
            events: crate::events::Events::new(),
            requests: crate::requests::RequestLog::in_memory(),
            gate: Default::default(),
            quitting: AtomicBool::new(false),
            job_seq: AtomicU64::new(1),
            own_start: 0,
            strays: Default::default(),
            cleaned: std::sync::Mutex::new((vec![], 0)),
            reserved: Arc::default(),
            last_stop: Default::default(),
            others: Default::default(),
            ids: Default::default(),
            ids_lock: Mutex::new(()),
        })
    }

    pub(crate) fn test_external_instance(model_id: &str, engine_id: &str, base_url: &str, api: Vec<String>) -> Arc<Instance> {
        Arc::new(Instance {
            model_id: model_id.into(),
            engine_id: engine_id.into(),
            port: None,
            base_url: base_url.into(),
            api_key: None,
            api,
            managed: false,
            client_model: None,
            shared_model: None,
            remote_load: false,
            residency: Default::default(),
            in_use: AtomicU64::new(0),
            state: RwLock::new(InstanceState::Ready),
            upstream_model: RwLock::new(model_id.into()),
            proc_: None,
            logs: LogBuffer::default(),
            command_line: String::new(),
            params: LoadParams::default(),
            est_memory_bytes: 0,
            unasked_cache: 0,
            side: false,
            failed: AtomicBool::new(false),
            started_at: 0,
            last_used: AtomicU64::new(0),
            requests: AtomicU64::new(0),
            warnings: vec![],
            context: Some(32768),
            context_source: "engine",
            slots: None,
            mapped_files: vec![],
            monitor: Default::default(),
        })
    }

    pub(crate) fn loaded(id: &str, est: u64, last_used: u64, resident: u64, mapped: u64) -> Arc<Instance> {
        let inst = Instance {
            model_id: id.into(),
            engine_id: "llamacpp".into(),
            port: None,
            base_url: String::new(),
            api_key: None,
            api: vec!["openai".into()],
            managed: true,
            client_model: None,
            in_use: AtomicU64::new(0),
            shared_model: None,
            remote_load: false,
            residency: Default::default(),
            state: RwLock::new(InstanceState::Ready),
            upstream_model: RwLock::new(id.into()),
            proc_: None,
            logs: LogBuffer::default(),
            command_line: String::new(),
            params: LoadParams::default(),
            est_memory_bytes: est,
            unasked_cache: 0,
            side: false,
            failed: AtomicBool::new(false),
            started_at: 0,
            last_used: AtomicU64::new(last_used),
            requests: AtomicU64::new(0),
            warnings: vec![],
            context: None,
            context_source: "engine",
            slots: None,
            mapped_files: vec![],
            monitor: Default::default(),
        };
        inst.monitor.push_sample(crate::monitor::ResourceSample {
            t: 0,
            disk_read_bytes: 0,
            memory_bytes: resident,
            vram_bytes: None,
            shared_vram_bytes: None,
            mapped_bytes: mapped,
            cpu_percent: 0.0,
        });
        Arc::new(inst)
    }

    #[tokio::test]
    async fn an_unload_is_not_overtaken_by_what_the_engine_does() {
        let inst = loaded("m", 0, 0, 0, 0);
        *inst.state.write().await = InstanceState::Loading;
        assert!(inst.reached(InstanceState::Ready).await);
        *inst.state.write().await = InstanceState::Stopping;
        for next in [InstanceState::Ready, InstanceState::Failed("exited".into())] {
            assert!(!inst.reached(next).await);
            assert_eq!(*inst.state.read().await, InstanceState::Stopping);
        }
    }

    #[tokio::test]
    async fn unloads_and_jobs_say_why_in_the_event_stream() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = test_manager(dir.path(), 24 * GIB_BYTES);
        mgr.instances.write().await.insert("a".into(), loaded("a", GIB_BYTES, 1, GIB_BYTES, 0));
        mgr.unload("a").await.unwrap();
        let job = mgr.new_job("autotune", "a").await;
        mgr.job_progress(&job, "trial 1").await;
        mgr.job_finish(&job, Err(anyhow!("no luck"))).await;
        let engine_test = mgr.new_job("engine-test", "").await;
        let got: Vec<_> = mgr.events.recent().iter().map(|e| (e.code, e.reason, e.model_id.clone(), e.job_id.clone())).collect();
        let a = Some("a".to_string());
        let j = Some(job.clone());
        assert_eq!(
            got,
            vec![
                ("model_unloading", Some("user"), a.clone(), None),
                ("model_unloaded", Some("user"), a.clone(), None),
                ("job_started", Some("autotune"), a.clone(), j.clone()),
                ("job_progress", Some("autotune"), a.clone(), j.clone()),
                ("job_finished", Some("autotune"), a, j),
                ("job_started", Some("engine_test"), None, Some(engine_test)),
            ]
        );
        let finished = &mgr.events.recent()[4];
        assert_eq!(finished.data.as_ref().unwrap()["status"], "failed");
        assert!(finished.message.contains("no luck"));
    }

    async fn mgr_reclaim(mgr: &Manager, id: &str) -> u64 {
        mgr.reclaim_of(&mgr.switch_victims(id).await).await
    }

    #[tokio::test]
    async fn a_switch_counts_memory_the_stopped_model_gives_back() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = test_manager(dir.path(), 24 * GIB_BYTES);
        let old = loaded("old", 12 * GIB_BYTES, 2, 12 * GIB_BYTES, 3 * GIB_BYTES);
        assert_eq!(old.reclaimable(), if cfg!(target_os = "macos") { 12 } else { 9 } * GIB_BYTES);
        // Mapped files count as used only on a Mac, and never more than the estimate.
        assert_eq!(reclaimable_bytes(13 * GIB_BYTES, 3 * GIB_BYTES, 12 * GIB_BYTES, false), 10 * GIB_BYTES);
        assert_eq!(reclaimable_bytes(13 * GIB_BYTES, 3 * GIB_BYTES, 12 * GIB_BYTES, true), 12 * GIB_BYTES);
        assert_eq!(reclaimable_bytes(9 * GIB_BYTES, 0, 4 * GIB_BYTES, false), 4 * GIB_BYTES);
        let old_back = old.reclaimable();
        mgr.instances.write().await.insert("old".into(), old);
        mgr.instances.write().await.insert("older".into(), loaded("older", 2 * GIB_BYTES, 1, 2 * GIB_BYTES, 0));

        mgr.config.write().await.max_loaded_models = 1;
        assert_eq!(mgr_reclaim(&mgr, "big").await, old_back + 2 * GIB_BYTES);
        // Two slots: only the least recently used one makes room.
        mgr.config.write().await.max_loaded_models = 2;
        assert_eq!(mgr_reclaim(&mgr, "big").await, 2 * GIB_BYTES);
        mgr.config.write().await.max_loaded_models = 0;
        assert_eq!(mgr_reclaim(&mgr, "big").await, 0);
        // A model that is already loaded stops nothing for itself.
        mgr.config.write().await.max_loaded_models = 2;
        assert_eq!(mgr_reclaim(&mgr, "old").await, 0);
    }

    #[tokio::test]
    async fn tuning_and_engine_tests_hold_their_memory_until_they_stop() {
        let dir = tempfile::tempdir().unwrap();
        // 32 GiB with the default 85% budget: 27.2 GiB. The model needs about 10.8 GiB.
        let mgr = test_manager(dir.path(), 32 * GIB_BYTES);
        let (free, budget) = mgr.unlisted_budget().await;
        assert_eq!(free, budget);

        let trial = mgr.reserve(20 * GIB_BYTES);
        assert_eq!(mgr.unlisted_budget().await.0, budget - 20 * GIB_BYTES);
        // A load can't take the room a trial uses; a trial isn't unloaded to make room.
        let err = mgr.load("big", None, LoadOptions { make_room: true, ..Default::default() }).await.err().unwrap();
        let short = err.downcast_ref::<NotEnoughMemory>().expect("not enough memory");
        assert_eq!(short.in_use_bytes, 20 * GIB_BYTES);
        assert!(short.would_unload.is_empty());
        // The preview leaves the same room.
        let (spec, _, _) = mgr.plan_launch("big", &LoadParams::default(), 1).await.unwrap();
        assert!(spec.required_bytes() > budget - 20 * GIB_BYTES);

        drop(trial);
        assert_eq!(mgr.reserved_bytes(), 0);
        // With the trial gone the load passes the memory check and stops at the missing program.
        let err = mgr.load("big", None, LoadOptions::default()).await.err().unwrap();
        assert!(err.to_string().contains("engine executable is missing"), "{err}");
    }

    #[tokio::test]
    async fn models_in_other_programs_come_off_the_budget() {
        let dir = tempfile::tempdir().unwrap();
        // 27.2 GiB of budget; the model needs about 10.8 GiB.
        let mgr = test_manager(dir.path(), 32 * GIB_BYTES);
        let whole = mgr.memory_budget().await;
        mgr.set_other_programs(&[("Ollama", 12 * GIB_BYTES), ("LM Studio Bionic", 6 * GIB_BYTES)]).await;
        let admission = mgr.admission().await;
        assert_eq!((admission.budget, admission.other_bytes), (whole - 18 * GIB_BYTES, 18 * GIB_BYTES));
        assert!(!admission.pressure_limited);
        // Tuning trials and engine tests go by the same budget.
        assert_eq!(mgr.unlisted_budget().await.0, whole - 18 * GIB_BYTES);

        let err = mgr.load("big", None, LoadOptions::default()).await.err().unwrap();
        let short = err.downcast_ref::<NotEnoughMemory>().expect("not enough memory");
        assert_eq!(short.budget_bytes, admission.budget);
        assert_eq!(short.other_programs, admission.others);
        assert!(short.would_unload.is_empty());
        assert!(short.to_string().contains("Ollama (about 12.0 GiB), LM Studio Bionic (about 6.0 GiB)"), "{short}");
        // Loading anyway stays the user's choice.
        let err = mgr.load("big", None, LoadOptions { force: true, ..Default::default() }).await.err().unwrap();
        assert!(err.to_string().contains("engine executable is missing"), "{err}");

        // Switched off in config.toml: still listed, no longer counted.
        mgr.config.write().await.count_other_programs = false;
        let admission = mgr.admission().await;
        assert_eq!((admission.budget, admission.other_bytes, admission.others.len()), (whole, 0, 2));
        let err = mgr.load("big", None, LoadOptions::default()).await.err().unwrap();
        assert!(err.to_string().contains("engine executable is missing"), "{err}");
    }

    #[tokio::test]
    async fn a_loaded_model_holds_its_prompt_cache_too() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = test_manager(dir.path(), 32 * GIB_BYTES);
        let budget = mgr.memory_budget().await;
        // Alone, llama.cpp's own 8 GiB default fits beside the model.
        let (spec, est, _) = mgr.plan_for_limit("big", &LoadParams::default(), 1, budget).await.unwrap();
        assert_eq!(spec.prompt_cache.as_ref().unwrap().source, "engine");
        let entry = mgr.entry("big").await.unwrap();
        assert_eq!(Manager::estimate_memory(&entry, &LoadParams::default(), 0, &spec), est);
        // Less room leaves less cache, not a refused load.
        let trial = mgr.reserve(12 * GIB_BYTES);
        let (spec, _, _) = mgr.plan_for_limit("big", &LoadParams::default(), 1, budget).await.unwrap();
        let cache = spec.prompt_cache.as_ref().unwrap();
        assert_eq!((cache.source, cache.limit_mib), ("auto", 3328));
        assert!(spec.required_bytes() <= budget - 12 * GIB_BYTES);
        // Tuning compares commands to skip values that change nothing, so its plan must not
        // follow what happens to be free, or the cache size would make every value look new.
        let alone = mgr.plan_alone("big", &LoadParams::default()).await.unwrap();
        assert_eq!(alone.prompt_cache.as_ref().unwrap().source, "engine");
        drop(trial);
        assert_eq!(mgr.plan_alone("big", &LoadParams::default()).await.unwrap().args, alone.args);
        // A trial's default cache stays nearly empty, so it doesn't keep a load out.
        let _trial = mgr.reserve_for(&alone);
        assert_eq!(mgr.reserved_bytes(), est - 8 * GIB_BYTES);

        // When that is what keeps a model out, the error says so instead of blaming the model.
        let _more = mgr.reserve(12 * GIB_BYTES);
        let err = mgr.load("big", None, LoadOptions::default()).await.err().unwrap();
        let short = err.downcast_ref::<NotEnoughMemory>().unwrap();
        assert_eq!(short.reserved_bytes, mgr.reserved_bytes());
        assert!(short.to_string().contains("A tuning run or engine test holds"), "{short}");
    }

    #[tokio::test]
    async fn a_default_cache_does_not_keep_a_second_model_out() {
        let dir = tempfile::tempdir().unwrap();
        // 27.2 GiB: two models of about 10.8 GiB fit, with 5.6 GiB to spare.
        let mgr = test_manager(dir.path(), 32 * GIB_BYTES);
        mgr.config.write().await.max_loaded_models = 0;
        let budget = mgr.memory_budget().await;
        let first = |unasked_cache| {
            let mut i = Arc::into_inner(loaded("first", 18 * GIB_BYTES, 1, 9 * GIB_BYTES, 0)).unwrap();
            i.unasked_cache = unasked_cache;
            Arc::new(i)
        };
        // The first runs with llama.cpp's 8 GiB default, still empty.
        mgr.instances.write().await.insert("first".into(), first(8 * GIB_BYTES));
        assert_eq!(mgr.memory_in_use().await, 10 * GIB_BYTES);
        let (spec, _, _) = mgr.plan_for_limit("big", &LoadParams::default(), 1, budget).await.unwrap();
        assert!(spec.required_bytes() <= budget - 10 * GIB_BYTES);
        // The first model's cache may still fill up, so the second gets none.
        assert_eq!(spec.prompt_cache.unwrap().limit_mib, 0);
        // When the first makes room, its share is free for the new model's cache.
        let (spec, _, _) = mgr.plan_replacing("big", &LoadParams::default(), 1, budget, &["first".into()], 0).await.unwrap();
        assert_eq!(spec.prompt_cache.unwrap().source, "engine");
        // A cache the user asked for counts in full.
        mgr.instances.write().await.insert("first".into(), first(0));
        assert_eq!(mgr.memory_in_use().await, 18 * GIB_BYTES);

        // A forced load is planned with the whole budget, but its cache still leaves other programs their share.
        mgr.instances.write().await.clear();
        mgr.set_other_programs(&[("Ollama", 14 * GIB_BYTES)]).await;
        let (spec, _, _) = mgr.plan_with_budget("big", &LoadParams::default(), 1, budget).await.unwrap();
        assert_eq!(spec.prompt_cache.unwrap().limit_mib, 1280);
    }

    #[tokio::test]
    async fn messages_api_is_known_before_loading() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = test_manager(dir.path(), 32 * GIB_BYTES);
        assert_eq!(mgr.serves_api("big", false, "anthropic").await, Some(true));
        assert_eq!(mgr.serves_api("missing", false, "anthropic").await, None);
        mgr.engines.write().await[0].manifest.api = vec!["openai".into()];
        assert_eq!(mgr.serves_api("big", false, "anthropic").await, Some(false));
        // A shared device learns nothing about a model that isn't shared with it.
        assert_eq!(mgr.serves_api("big", true, "openai").await, None);
        // Nothing was started to find out.
        assert!(mgr.instances.read().await.is_empty());
    }

    #[tokio::test]
    async fn usage_follows_a_renamed_model() {
        use crate::requests::{Entry, Kind};
        let dir = tempfile::tempdir().unwrap();
        let mgr = test_manager(dir.path(), 32 * GIB_BYTES);
        let gguf = Some(crate::detect::gguf::GgufInfo { name: Some("Big".into()), ..Default::default() });
        mgr.catalog.write().await[0].gguf.clone_from(&gguf);
        // A model that only ever served requests: nothing saved, shared or synced.
        mgr.requests.add(Entry::new(Kind::Request, None, "big", "llamacpp", Default::default()));
        let mut catalog = mgr.catalog.read().await.clone();
        let settled = mgr.settle_ids(&mut catalog).await;
        mgr.commit_ids(settled).await;
        let mut next = catalog.clone();
        next[0].id = "big-renamed".into();
        next[0].path = Some(dir.path().join("big-renamed.gguf"));
        let settled = mgr.settle_ids(&mut next).await;
        *mgr.catalog.write().await = next;
        mgr.commit_ids(settled).await;
        mgr.requests.add(Entry::new(Kind::Request, None, "big-renamed", "llamacpp", Default::default()));
        let rows = crate::requests::recent(&mgr, "big-renamed", 10).await;
        assert_eq!(rows.iter().map(|r| r.model_id.as_str()).collect::<Vec<_>>(), ["big-renamed", "big"]);
    }

    #[tokio::test]
    async fn every_client_sync_keeps_model_ids_stable() {
        for record in crate::clients::RECORDS {
            let dir = tempfile::tempdir().unwrap();
            let mgr = test_manager(dir.path(), 32 * GIB_BYTES);
            let gguf = Some(crate::detect::gguf::GgufInfo { name: Some("Big".into()), ..Default::default() });
            mgr.catalog.write().await[0].gguf.clone_from(&gguf);
            // The client has the id in its own config, though nothing was ever asked of the model.
            std::fs::write(dir.path().join(record), r#"{"path":"/tmp/client","url":"http://127.0.0.1:11500/v1"}"#).unwrap();
            let mut next = mgr.catalog.read().await.clone();
            next[0].id = "big-renamed".into();
            next[0].path = Some(dir.path().join("big-renamed.gguf"));
            let settled = mgr.settle_ids(&mut next).await;
            *mgr.catalog.write().await = next;
            mgr.commit_ids(settled).await;
            assert_eq!(mgr.resolve_id("big").await, "big-renamed", "{record}");
        }
    }

    #[tokio::test]
    async fn a_moved_model_answers_to_its_old_id() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = test_manager(dir.path(), 32 * GIB_BYTES);
        mgr.set_profile("big", ModelProfile { idle_unload_minutes: Some(7), ..Default::default() }).await.unwrap();
        // The scan after the profile was saved pins the id.
        let mut catalog = mgr.catalog.read().await.clone();
        let settled = mgr.settle_ids(&mut catalog).await;
        mgr.commit_ids(settled).await;
        assert!(dir.path().join("model-ids.json").exists());
        // The file moves and gets a new name; its GGUF name and size stay.
        let mut moved = catalog[0].clone();
        moved.id = "big-renamed".into();
        moved.path = Some(dir.path().join("elsewhere/big-renamed.gguf"));
        let mut next = vec![moved];
        next[0].gguf = None;
        // Without a GGUF name, a renamed file isn't recognized.
        let settled = mgr.settle_ids(&mut next.clone()).await;
        assert!(settled.1.is_empty());
        // With the GGUF name it is: the catalog the clients saw had it too.
        mgr.catalog.write().await[0].gguf = Some(crate::detect::gguf::GgufInfo { name: Some("Big".into()), ..Default::default() });
        next[0].gguf = Some(crate::detect::gguf::GgufInfo { name: Some("Big".into()), ..Default::default() });
        let settled = mgr.settle_ids(&mut next).await;
        assert_eq!(settled.1.len(), 1);
        *mgr.catalog.write().await = next;
        mgr.commit_ids(settled).await;
        assert_eq!(mgr.resolve_id("big").await, "big-renamed");
        assert_eq!(mgr.resolve_id("nothing").await, "nothing");
        assert_eq!(mgr.aliases_of("big-renamed"), ["big"]);
        // Saved settings follow; the old key stays for older versions.
        assert_eq!(mgr.profile("big-renamed").await.idle_unload_minutes, Some(7));
        assert!(mgr.events.recent().iter().any(|e| e.code == "model_id_aliased"));
        // A request with the old id finds the model under its new id.
        assert_eq!(mgr.serves_api("big", false, "anthropic").await, Some(true));
        let saved = crate::ids::ModelIds::load(dir.path());
        assert_eq!(saved.aliases.get("big").map(String::as_str), Some("big-renamed"));
    }
}
