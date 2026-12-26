//! Speed tests and automatic parameter tuning.
//!
//! Tuning starts the model with one parameter changed at a time, measures it like
//! [`bench::measure`] does and keeps what is better for the chosen goal. It only
//! suggests: the caller saves the parameters when the user adopts them.

pub(crate) mod api;
mod bench;
pub(crate) mod history;

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::Mutex;

pub use bench::{bench_prompt, BenchResult, Measurement};
pub use history::{EngineInfo, Record};

use crate::config::LoadParams;
use crate::jobs::{CancelFlag, Ended};
use crate::manager::Manager;
use crate::monitor::RequestRecord;
use crate::process;
use crate::requests::{Entry, Kind};

/// What tuning looks for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Goal {
    /// Fastest generation at the current context.
    #[default]
    Speed,
    /// Shortest wait for the first token.
    Ttft,
    /// Generation speed and first token, each counting half.
    Balanced,
    /// Longest context that loads.
    Context,
}

/// `a / b`, or 1 (no difference) when either is missing.
fn ratio(a: f64, b: f64) -> f64 {
    if a > 0.0 && b > 0.0 {
        a / b
    } else {
        1.0
    }
}

impl Goal {
    /// How much better `new` is than `old`: 1.1 is 10% better. For the balanced goal
    /// this is the geometric mean, so 10% on either side weighs the same.
    pub fn gain(self, new: &BenchResult, old: &BenchResult) -> f64 {
        let speed = ratio(new.decode_tps, old.decode_tps);
        let ttft = ratio(old.ttft_ms, new.ttft_ms);
        match self {
            Goal::Speed | Goal::Context => speed,
            Goal::Ttft => ttft,
            Goal::Balanced => (speed * ttft).sqrt(),
        }
    }

    /// What counts as measuring noise for this goal.
    fn noise(self, m: &Measurement) -> f64 {
        match self {
            Goal::Speed | Goal::Context => m.decode_noise,
            Goal::Ttft => m.ttft_noise,
            Goal::Balanced => (m.decode_noise + m.ttft_noise) / 2.0,
        }
    }

    /// Whether `new` is better by more than the runs differ among themselves (at least 2%).
    pub fn better(self, new: &Measurement, old: &Measurement) -> bool {
        let margin = self.noise(new).max(self.noise(old)).max(0.02);
        self.gain(&new.median, &old.median) > 1.0 + margin
    }
}

fn default_trials() -> usize {
    10
}
fn default_repeats() -> usize {
    3
}

#[derive(Debug, Clone, Deserialize)]
pub struct BenchRequest {
    /// Most runs; two that agree are enough.
    #[serde(default = "default_repeats")]
    pub repeats: usize,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TuneRequest {
    #[serde(default)]
    pub goal: Goal,
    #[serde(default = "default_trials")]
    pub max_trials: usize,
    /// Most runs per combination; two that agree are enough.
    #[serde(default = "default_repeats")]
    pub repeats: usize,
    /// Starting parameters; defaults to the saved profile.
    #[serde(default)]
    pub base: Option<LoadParams>,
}

/// One combination of parameters.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Trial {
    pub values: BTreeMap<String, Value>,
    /// The values that differ from the starting parameters.
    pub changed: BTreeMap<String, Value>,
    pub draft_model: Option<String>,
    /// Context length the engine was started with, if known.
    pub context: Option<u64>,
    pub ok: bool,
    pub error: Option<String>,
    pub est_memory_bytes: u64,
    pub load_secs: f64,
    pub bench: Option<Measurement>,
    /// Compared with the starting parameters, by the goal (1.1 = 10% better).
    pub gain: Option<f64>,
}

/// Keeps the job's structured state, which `GET /lmm/jobs/{id}` returns as `detail`.
pub(crate) struct Reporter {
    mgr: Arc<Manager>,
    job: String,
    state: Mutex<State>,
}

#[derive(Debug, Clone, Default, Serialize)]
struct State {
    /// "loading", "warmup", "measuring" or "stopping".
    phase: &'static str,
    goal: Option<Goal>,
    engine: EngineInfo,
    /// The combination being tried, from 1. 0 for a speed test of a loaded model.
    trial: usize,
    /// How many there will be at most.
    planned: usize,
    /// The run being measured, from 1, and the most there will be.
    run: usize,
    repeats: usize,
    /// What the current combination changes.
    changed: BTreeMap<String, Value>,
    trials: Vec<Trial>,
    best_index: Option<usize>,
}

impl State {
    fn message(&self) -> String {
        let run = match self.phase {
            "measuring" => format!("measuring, run {} of up to {}", self.run, self.repeats),
            p => p.to_string(),
        };
        if self.trial == 0 {
            run
        } else {
            format!("trial {} of up to {}: {run}", self.trial, self.planned)
        }
    }
}

impl Reporter {
    fn new(mgr: Arc<Manager>, job: String, state: State) -> Self {
        Self { mgr, job, state: Mutex::new(state) }
    }

    async fn update(&self, f: impl FnOnce(&mut State)) {
        let mut state = self.state.lock().await;
        f(&mut state);
        let step = json!({
            "phase": state.phase, "trial": state.trial, "planned": state.planned, "run": state.run, "repeats": state.repeats,
        });
        let detail = serde_json::to_value(&*state).unwrap_or(Value::Null);
        self.mgr.job_update(&self.job, state.message(), detail, step).await;
    }

    async fn phase(&self, phase: &'static str) {
        self.update(|s| s.phase = phase).await;
    }

    /// A measuring run starts; 0 is the warm-up.
    async fn run(&self, n: usize) {
        self.update(|s| {
            s.phase = if n == 0 { "warmup" } else { "measuring" };
            s.run = n;
        })
        .await;
    }

    async fn line(&self, line: String) {
        self.mgr.job_progress(&self.job, line).await;
    }
}

/// Why tuning ended before it was through.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Stop {
    Cancelled,
    /// A client loaded the model meanwhile, so no further copy can be started.
    Loaded,
    /// Another model or program took the memory this tuning started with.
    Memory,
}

/// How often a trial that no longer fits looks again: a model that is
/// just being unloaded shouldn't end the whole tuning.
const MEMORY_RETRIES: usize = 5;
const RETRY_AFTER: Duration = if cfg!(test) { Duration::from_millis(10) } else { Duration::from_secs(2) };

struct Tuner {
    mgr: Arc<Manager>,
    id: String,
    goal: Goal,
    repeats: usize,
    max_trials: usize,
    base: LoadParams,
    cancel: CancelFlag,
    progress: Reporter,
    trials: Vec<Trial>,
    /// Command lines already tried: a value equal to the engine's default changes nothing.
    seen: HashSet<Vec<String>>,
    /// The context parameter and the length the first trial got. An automatic context
    /// depends on the other parameters and on free memory; the trials after the first
    /// use its length, or they would be compared at different ones.
    context: Option<(String, u64)>,
    /// The memory budget that was free for the first trial.
    first_free: std::sync::OnceLock<u64>,
    /// Trials leave room for a pinned embedding model that isn't loaded, as a load does.
    /// Decided for the first trial: false when the starting parameters don't fit beside it.
    spare_side: std::sync::OnceLock<bool>,
}

impl Tuner {
    /// The engine's arguments with these parameters, planned as if nothing else ran, so
    /// they only differ when the parameters make a difference.
    async fn command(&self, params: &LoadParams) -> Option<Vec<String>> {
        self.mgr.plan_alone(&self.id, params).await.ok().map(|spec| spec.args)
    }

    /// Whether this is a command that hasn't run yet. Parameters that can't be planned
    /// count as new; the trial then says what is wrong with them.
    async fn is_new(&mut self, params: &LoadParams) -> bool {
        match self.command(params).await {
            Some(args) => self.seen.insert(args),
            None => true,
        }
    }

    /// Tries `params` and adds the result to the list. Returns its position.
    async fn run(&mut self, params: &LoadParams, max_tokens: u32) -> std::result::Result<usize, Stop> {
        let changed: BTreeMap<String, Value> =
            params.values.iter().filter(|(k, v)| self.base.values.get(*k) != Some(*v)).map(|(k, v)| (k.clone(), v.clone())).collect();
        let n = self.trials.len() + 1;
        self.progress
            .update(|s| {
                s.trial = n;
                s.planned = s.planned.max(n);
                s.run = 0;
                s.phase = "loading";
                s.changed.clone_from(&changed);
            })
            .await;
        let mut trial = Trial { values: params.values.clone(), changed, draft_model: params.draft_model.clone(), ..Default::default() };
        let mut launch = params.clone();
        if let Some((key, length)) = &self.context {
            launch.values.insert(key.clone(), (*length).into());
        }
        if let Err(e) = self.start_and_measure(&launch, max_tokens, &mut trial).await? {
            trial.error = Some(e.to_string());
        }
        trial.ok = trial.bench.is_some();
        if self.goal != Goal::Context {
            let base = self.trials.first().and_then(|t| t.bench.as_ref()).or(trial.bench.as_ref());
            trial.gain = base.zip(trial.bench.as_ref()).map(|(base, new)| self.goal.gain(&new.median, &base.median));
        }
        self.progress.line(describe(&trial)).await;
        self.trials.push(trial);
        Ok(n - 1)
    }

    /// The memory a trial may fill: what is free, less the room of a pinned embedding model.
    async fn room(&self, free: u64) -> u64 {
        let side = self.mgr.missing_side_bytes(&self.id).await;
        if side == 0 {
            return free;
        }
        let less = free.saturating_sub(side);
        let spare = match self.spare_side.get() {
            Some(spare) => *spare,
            None => {
                let plan = self.mgr.plan_with_budget(&self.id, &self.base, 1, less).await;
                let fits = plan.is_ok_and(|(spec, _, _)| spec.required_bytes() <= less);
                *self.spare_side.get_or_init(|| fits)
            }
        };
        if spare {
            less
        } else {
            free
        }
    }

    /// Starts the model on a spare port, measures it and stops it. The inner result is
    /// this combination's own; `Stop` ends the whole tuning, with the engine stopped.
    async fn start_and_measure(&self, params: &LoadParams, max_tokens: u32, trial: &mut Trial) -> std::result::Result<Result<()>, Stop> {
        let mgr = &self.mgr;
        let cfg = mgr.config.read().await.clone();
        // Same admission as a load, under the same lock, so a load can't start beside a
        // trial that doesn't fit with it (and the other way round).
        let mut retries = 0;
        let admitted = async {
            let mut _guard = mgr.load_lock.lock().await;
            let spec = loop {
                // Checked under the lock: a client may have loaded the model since the last trial.
                if mgr.instances.read().await.contains_key(&self.id) {
                    return Ok(Err(Stop::Loaded));
                }
                mgr.settle_memory().await;
                let taken: Vec<u16> = mgr.instances.read().await.values().filter_map(|i| i.port).collect();
                let port = process::free_port(cfg.backend_port_start + 200, &taken)?;
                let free = self.room(mgr.unlisted_budget().await.0).await;
                let (spec, est, _) = mgr.plan_with_budget(&self.id, params, port, free).await?;
                trial.est_memory_bytes = est;
                trial.context = spec.context;
                let required = spec.required_bytes();
                if required <= free {
                    self.first_free.get_or_init(|| free);
                    break spec;
                }
                // It would have fitted at the start, so this says nothing about the parameters.
                if required > *self.first_free.get_or_init(|| free) {
                    bail!("skipped: {}", crate::manager::unlisted_over_budget(required));
                }
                if retries == MEMORY_RETRIES {
                    return Ok(Err(Stop::Memory));
                }
                retries += 1;
                drop(_guard);
                tokio::time::sleep(RETRY_AFTER).await;
                _guard = mgr.load_lock.lock().await;
            };
            // Nothing waits from here on, so a cancel can't drop an engine that just started.
            let proc_ = process::spawn(&spec)?;
            let reserved = mgr.reserve_for(&spec);
            Ok(Ok((spec, proc_, reserved, Instant::now())))
        };
        let admitted = tokio::select! {
            a = admitted => a,
            _ = self.cancel.cancelled() => return Err(Stop::Cancelled),
        };
        let (spec, proc_, _reserved, started) = match admitted {
            Ok(Ok(x)) => x,
            Ok(Err(stop)) => return Err(stop),
            Err(e) => return Ok(Err(e)),
        };
        let peak = proc_.pid.map(|pid| bench::PeakMemory::watch(pid, spec.mapped_files.clone()));
        let measured = async {
            process::wait_ready(&mgr.http, &spec, &proc_, Duration::from_secs(cfg.load_timeout_secs)).await?;
            trial.load_secs = started.elapsed().as_secs_f64();
            let base = format!("http://127.0.0.1:{}/v1", spec.port);
            let model = process::upstream_model_name(&mgr.http, &base).await.unwrap_or_else(|| self.id.clone());
            bench::measure(&mgr.http, &base, None, &model, max_tokens, self.repeats, &self.progress).await
        };
        let measured = tokio::select! {
            m = measured => Some(m),
            _ = self.cancel.cancelled() => None,
        };
        if measured.is_none() {
            self.progress.phase("stopping").await;
        }
        mgr.stop_engine(&proc_, Duration::from_secs(15)).await;
        Ok(measured.ok_or(Stop::Cancelled)?.map(|mut m| {
            if let Some(p) = &peak {
                p.write_to(&mut m);
            }
            trial.bench = Some(m);
        }))
    }
}

fn describe(t: &Trial) -> String {
    let vals: Vec<String> = t.changed.iter().map(|(k, v)| format!("{k}={v}")).collect();
    let vals = if vals.is_empty() { "starting parameters".to_string() } else { vals.join(" ") };
    match (&t.bench, &t.error) {
        (Some(m), _) => format!("{vals} → {:.1} tok/s, first token {:.0} ms", m.median.decode_tps, m.median.ttft_ms),
        (_, Some(e)) => format!("{vals} → {}", e.lines().next().unwrap_or("")),
        _ => vals,
    }
}

/// Rows for the request log: one per measured combination, grouped by the record's id.
/// They never count as usage; the parameters and the rest stay in the record itself.
fn log_rows(record: &Record) -> Vec<Entry> {
    let row = |kind, m: &Measurement| {
        let r = &m.median;
        let measured = RequestRecord {
            started_ms: record.at.saturating_mul(1000),
            duration_ms: r.total_ms.round() as u64,
            api: "openai".into(),
            path: "/v1/chat/completions".into(),
            stream: true,
            status: 200,
            prompt_tokens: r.prompt_tokens,
            completion_tokens: Some(r.completion_tokens),
            ttft_ms: Some(r.ttft_ms.round() as u64),
            prompt_tps: r.prefill_tps,
            gen_tps: Some(r.decode_tps),
            ..Default::default()
        };
        Entry::new(kind, Some(record.id.clone()), &record.model_id, &record.engine.id, measured)
    };
    let bench = record.bench.iter().map(|m| row(Kind::Bench, m));
    bench.chain(record.trials.iter().filter_map(|t| t.bench.as_ref()).map(|m| row(Kind::Tune, m))).collect()
}

async fn save(mgr: &Arc<Manager>, record: &Record) {
    for row in log_rows(record) {
        mgr.requests.add(row);
    }
    let (dir, record) = (mgr.config_dir.clone(), record.clone());
    let saved = tokio::task::spawn_blocking(move || history::append(&dir, record)).await;
    if let Ok(Err(e)) = saved {
        tracing::warn!("Cannot save the measurement: {e}");
    }
}

fn new_record(kind: &str, model_id: &str, engine: EngineInfo) -> Record {
    Record {
        id: uuid::Uuid::new_v4().to_string(),
        kind: kind.into(),
        model_id: model_id.into(),
        at: crate::manager::now(),
        status: "done".into(),
        engine,
        app_version: env!("CARGO_PKG_VERSION").into(),
        complete: true,
        ..Default::default()
    }
}

async fn engine_info(mgr: &Manager, engine_id: &str) -> EngineInfo {
    let engines = mgr.engines.read().await;
    match engines.iter().find(|e| e.id() == engine_id) {
        Some(e) => EngineInfo { id: e.manifest.id.clone(), name: e.manifest.name.clone(), version: e.version.clone() },
        None => EngineInfo { id: engine_id.into(), name: engine_id.into(), version: None },
    }
}

pub async fn autotune(mgr: Arc<Manager>, job: String, id: String, req: TuneRequest, cancel: CancelFlag) -> Result<Ended> {
    let id = mgr.resolve_id(&id).await;
    if mgr.instances.read().await.contains_key(&id) {
        bail!("unload {id} first; tuning starts its own copies of the model");
    }
    let entry = mgr.entry(&id).await.ok_or_else(|| anyhow!("unknown model {id}"))?;
    let base = match req.base {
        Some(b) => b,
        None => mgr.effective_params(&id, None).await,
    };
    let manifest = {
        let engines = mgr.engines.read().await;
        crate::engine::choose_engine(&entry, &base, &engines)?.manifest.clone()
    };
    let has_draft = mgr.draft_for(&id, &base).await.is_some();
    let engine = engine_info(&mgr, &manifest.id).await;
    // Whether a context length loads needs one short run.
    let repeats = if req.goal == Goal::Context { 1 } else { req.repeats.clamp(1, 5) };
    let max_trials = req.max_trials.clamp(1, 40);
    let state = State { phase: "loading", goal: Some(req.goal), engine: engine.clone(), repeats, ..Default::default() };
    let mut t = Tuner {
        progress: Reporter::new(mgr.clone(), job, state),
        mgr: mgr.clone(),
        id: id.clone(),
        goal: req.goal,
        repeats,
        max_trials,
        base: base.clone(),
        cancel,
        trials: vec![],
        seen: HashSet::new(),
        context: None,
        first_free: Default::default(),
        spare_side: Default::default(),
    };
    let mut record = new_record("autotune", &id, engine);
    record.goal = Some(req.goal);
    record.base = Some(base.clone());

    mgr.make_way_for_tuning(&id, &base, req.goal == Goal::Context).await?;
    let found = if req.goal == Goal::Context {
        record.base_context = mgr.plan_launch(&id, &base, 1).await.ok().and_then(|(spec, _, _)| spec.context);
        longest_context(&mut t, &manifest, entry.gguf.as_ref().and_then(|g| g.context_length), record.base_context).await?
    } else {
        fastest(&mut t, &manifest, has_draft).await?
    };
    record.at = crate::manager::now();
    record.complete = found.complete;
    record.best = Some(found.best);
    record.best_index = found.best_index;
    record.gain = found.best_index.and_then(|i| t.trials[i].gain);
    record.trials = t.trials;
    match found.stopped {
        Some(Stop::Cancelled) => record.status = "cancelled".into(),
        Some(Stop::Loaded) if found.best_index.is_none() => bail!("{id} was loaded by a client while tuning"),
        Some(Stop::Memory) if found.best_index.is_none() => bail!("another model or program took the memory while tuning"),
        Some(stop) => {
            record.status = "interrupted".into();
            record.interrupted_by = Some(if stop == Stop::Memory { "memory" } else { "loaded" }.into());
        }
        None => {}
    }
    if !record.trials.is_empty() {
        save(&mgr, &record).await;
    }
    let mut result = serde_json::to_value(&record)?;
    result["best_trial"] = found.best_index.and_then(|i| result["trials"].get(i).cloned()).unwrap_or(Value::Null);
    Ok(if found.stopped == Some(Stop::Cancelled) { Ended::Cancelled(result) } else { Ended::Done(result) })
}

struct Found {
    best: LoadParams,
    best_index: Option<usize>,
    /// Every value was tried.
    complete: bool,
    stopped: Option<Stop>,
}

/// Context lengths to try, shortest first: the engine's steps up to the model's own
/// maximum, that maximum, and the length in use now.
fn context_steps(steps: &[Value], model_max: Option<u64>, now: Option<u64>) -> Vec<u64> {
    let max = model_max.unwrap_or(u64::MAX);
    let mut values: Vec<u64> = steps.iter().filter_map(Value::as_u64).collect();
    let capped = model_max.filter(|m| values.iter().any(|v| v > m));
    values.retain(|v| *v <= max);
    values.extend(capped);
    values.extend(now);
    values.sort_unstable();
    values.dedup();
    values
}

/// Starts from the current context and raises it step by step until it no longer loads.
/// Only when the current one doesn't load are shorter ones tried, so a run that ends
/// early never suggests less than what works now.
async fn longest_context(
    t: &mut Tuner,
    manifest: &crate::engine::EngineManifest,
    model_max: Option<u64>,
    now: Option<u64>,
) -> Result<Found> {
    let p = manifest
        .params
        .iter()
        .find(|p| p.tune_role.as_deref() == Some("context"))
        .ok_or_else(|| anyhow!("{} has no context-length parameter to tune", manifest.name))?;
    let values = context_steps(&p.tune, model_max, now);
    let (shorter, up): (Vec<u64>, Vec<u64>) = values.into_iter().partition(|v| now.is_some_and(|n| *v < n));
    let planned = up.len().min(t.max_trials);
    t.progress.update(|s| s.planned = planned).await;
    let mut found = Found { best: t.base.clone(), best_index: None, complete: true, stopped: None };
    for (values, rising) in [(up, true), (shorter.into_iter().rev().collect(), false)] {
        for v in values {
            if t.trials.len() >= t.max_trials {
                found.complete = false;
                return Ok(found);
            }
            let mut cand = t.base.clone();
            cand.values.insert(p.key.clone(), v.into());
            let i = match t.run(&cand, 32).await {
                Ok(i) => i,
                Err(stop) => return Ok(Found { complete: false, stopped: Some(stop), ..found }),
            };
            let loads = t.trials[i].ok;
            if loads {
                found.best = cand;
                found.best_index = Some(i);
            }
            publish_trials(t, found.best_index).await;
            // Going up, longer ones need even more memory; going down, the first that loads wins.
            if loads != rising {
                break;
            }
        }
        if found.best_index.is_some() {
            break;
        }
    }
    Ok(found)
}

/// Shows the finished trials while the next one runs.
async fn publish_trials(t: &Tuner, best: Option<usize>) {
    let trials = t.trials.clone();
    t.progress
        .update(|s| {
            s.trials = trials;
            s.best_index = best;
        })
        .await;
}

/// Changes one parameter at a time and keeps whatever is better for the goal.
async fn fastest(t: &mut Tuner, manifest: &crate::engine::EngineManifest, has_draft: bool) -> Result<Found> {
    let dims: Vec<_> =
        manifest.params.iter().filter(|p| !p.tune.is_empty() && p.tune_role.is_none() && (has_draft || !p.needs_draft)).collect();
    // Values that make no difference don't count towards the total.
    let mut commands: HashSet<_> = t.command(&t.base).await.into_iter().collect();
    let mut planned = 1;
    for p in &dims {
        for v in &p.tune {
            let mut cand = t.base.clone();
            cand.values.insert(p.key.clone(), v.clone());
            if t.command(&cand).await.is_none_or(|c| commands.insert(c)) {
                planned += 1;
            }
        }
    }
    let planned = planned.min(t.max_trials);
    t.progress.update(|s| s.planned = planned).await;

    let mut found = Found { best: t.base.clone(), best_index: None, complete: true, stopped: None };
    let base = t.base.clone();
    t.is_new(&base).await;
    if let Err(stop) = t.run(&base, 256).await {
        return Ok(Found { complete: false, stopped: Some(stop), ..found });
    }
    if !t.trials[0].ok {
        bail!("the starting parameters don't load: {}", t.trials[0].error.clone().unwrap_or_default());
    }
    let context_key = manifest.params.iter().find(|p| p.tune_role.as_deref() == Some("context")).map(|p| p.key.clone());
    t.context = context_key.zip(t.trials[0].context);
    let mut best = 0;
    publish_trials(t, Some(best)).await;
    'dims: for p in dims {
        for v in &p.tune {
            let mut cand = found.best.clone();
            cand.values.insert(p.key.clone(), v.clone());
            if !t.is_new(&cand).await {
                continue;
            }
            if t.trials.len() >= t.max_trials {
                found.complete = false;
                break 'dims;
            }
            let i = match t.run(&cand, 256).await {
                Ok(i) => i,
                Err(stop) => {
                    found.complete = false;
                    found.stopped = Some(stop);
                    break 'dims;
                }
            };
            if let (Some(new), Some(old)) = (&t.trials[i].bench, &t.trials[best].bench) {
                if t.goal.better(new, old) {
                    best = i;
                    found.best = cand;
                }
            }
            publish_trials(t, Some(best)).await;
        }
    }
    found.best_index = Some(best);
    Ok(found)
}

/// Measures a model that is already loaded.
pub async fn bench_loaded(mgr: Arc<Manager>, job: String, id: String, req: BenchRequest, cancel: CancelFlag) -> Result<Ended> {
    let id = mgr.resolve_id(&id).await;
    let inst = mgr.reserve_loaded(&id).await?;
    mgr.wait_ready(&inst, Duration::from_secs(5)).await?;
    let model = inst.upstream_model.read().await.clone();
    let engine = engine_info(&mgr, &inst.engine_id).await;
    let repeats = req.repeats.clamp(1, 5);
    let state = State { phase: "warmup", engine: engine.clone(), repeats, ..Default::default() };
    let progress = Reporter::new(mgr.clone(), job, state);
    let peak = inst.proc_.as_ref().and_then(|p| p.pid).map(|pid| bench::PeakMemory::watch(pid, inst.mapped_files.clone()));
    // Dropping the request makes the engine stop answering.
    let mut m = tokio::select! {
        m = bench::measure(&mgr.http, &inst.base_url, inst.api_key.as_deref(), &model, 256, repeats, &progress) => m?,
        _ = cancel.cancelled() => return Ok(Ended::Cancelled(Value::Null)),
    };
    if let Some(p) = &peak {
        p.write_to(&mut m);
    }
    let mut record = new_record("bench", &id, engine);
    record.params = Some(inst.params.clone());
    record.bench = Some(m.clone());
    save(&mgr, &record).await;
    let mut result = serde_json::to_value(&m)?;
    result["record_id"] = record.id.into();
    result["engine"] = serde_json::to_value(&record.engine)?;
    Ok(Ended::Done(result))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn measured(runs: &[(f64, f64)]) -> Measurement {
        Measurement::of(runs.iter().map(|(tps, ttft)| BenchResult { decode_tps: *tps, ttft_ms: *ttft, ..Default::default() }).collect())
    }

    #[test]
    fn each_goal_ranks_by_its_own_figure() {
        // Twice the generation speed, but the first token takes twice as long.
        let (new, old) = (measured(&[(100.0, 2000.0)]), measured(&[(50.0, 1000.0)]));
        assert_eq!(Goal::Speed.gain(&new.median, &old.median), 2.0);
        assert_eq!(Goal::Ttft.gain(&new.median, &old.median), 0.5);
        assert_eq!(Goal::Balanced.gain(&new.median, &old.median), 1.0);
        assert!(Goal::Speed.better(&new, &old) && !Goal::Ttft.better(&new, &old) && !Goal::Balanced.better(&new, &old));
        // A missing figure neither wins nor loses.
        assert_eq!(Goal::Speed.gain(&BenchResult::default(), &old.median), 1.0);
    }

    #[test]
    fn a_difference_within_the_noise_is_not_better() {
        let steady = measured(&[(50.0, 500.0), (50.5, 500.0)]);
        assert!(!Goal::Speed.better(&measured(&[(51.0, 500.0), (51.0, 500.0)]), &steady));
        assert!(Goal::Speed.better(&measured(&[(53.0, 500.0), (53.0, 500.0)]), &steady));
        // The same 5% means nothing when the runs are 10% apart from their median.
        assert!(!Goal::Speed.better(&measured(&[(47.7, 500.0), (58.3, 500.0)]), &steady));
    }

    #[test]
    fn context_steps_include_the_model_maximum_and_the_current_length() {
        let steps = [json!(8192), json!(32768), json!(65536)];
        assert_eq!(context_steps(&steps, None, None), [8192, 32768, 65536]);
        assert_eq!(context_steps(&steps, Some(40960), Some(20000)), [8192, 20000, 32768, 40960]);
        assert_eq!(context_steps(&steps, Some(131072), Some(32768)), [8192, 32768, 65536]);
    }

    #[test]
    fn requests_fall_back_to_the_defaults() {
        let r: TuneRequest = serde_json::from_str("{}").unwrap();
        assert_eq!((r.goal, r.max_trials, r.repeats), (Goal::Speed, 10, 3));
        let r: TuneRequest = serde_json::from_str(r#"{"goal":"balanced","max_trials":4}"#).unwrap();
        assert_eq!((r.goal, r.max_trials), (Goal::Balanced, 4));
        assert!(serde_json::from_str::<TuneRequest>(r#"{"goal":"cheapest"}"#).is_err());
    }

    #[test]
    fn an_old_trial_record_still_reads() {
        let t: Trial = serde_json::from_str(r#"{"values":{"batch":512},"ok":true}"#).unwrap();
        assert!(t.ok && t.bench.is_none() && t.changed.is_empty());
    }

    #[tokio::test]
    async fn memory_taken_meanwhile_ends_the_tuning_instead_of_failing_a_value() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = crate::manager::tests::test_manager(dir.path(), 32 << 30);
        let tuner = Tuner {
            progress: Reporter::new(mgr.clone(), "job".into(), State::default()),
            mgr: mgr.clone(),
            id: "big".into(),
            goal: Goal::Speed,
            repeats: 1,
            max_trials: 5,
            base: LoadParams::default(),
            cancel: CancelFlag::default(),
            trials: vec![],
            seen: HashSet::new(),
            context: None,
            first_free: Default::default(),
            spare_side: Default::default(),
        };
        let params = LoadParams::default();
        // It fits; only the engine is missing.
        let e = tuner.start_and_measure(&params, 1, &mut Trial::default()).await.unwrap().unwrap_err();
        assert!(!e.to_string().contains("budget"), "{e}");
        mgr.set_other_programs(&[("Ollama", 24 << 30)]).await;
        let stop = tuner.start_and_measure(&params, 1, &mut Trial::default()).await.unwrap_err();
        assert_eq!(stop, Stop::Memory);
        // Tuning that starts in this state says what is wrong with these parameters.
        let tuner = Tuner { first_free: Default::default(), ..tuner };
        let e = tuner.start_and_measure(&params, 1, &mut Trial::default()).await.unwrap().unwrap_err();
        assert!(e.to_string().contains("more than the memory budget"), "{e}");
        assert_eq!(mgr.reserved_bytes(), 0);
    }

    #[tokio::test]
    async fn trials_leave_room_for_a_pinned_embedding_model() {
        const GIB: u64 = 1 << 30;
        let dir = tempfile::tempdir().unwrap();
        let mgr = crate::manager::side::tests::manager(dir.path(), 24 * GIB).await;
        let tuner = |base: LoadParams| Tuner {
            progress: Reporter::new(mgr.clone(), "job".into(), State::default()),
            mgr: mgr.clone(),
            id: "chat".into(),
            goal: Goal::Context,
            repeats: 1,
            max_trials: 5,
            base,
            cancel: CancelFlag::default(),
            trials: vec![],
            seen: HashSet::new(),
            context: None,
            first_free: Default::default(),
            spare_side: Default::default(),
        };
        let free = mgr.unlisted_budget().await.0;
        // One that isn't pinned makes way for a chat model, so nothing is held back.
        assert_eq!(tuner(LoadParams::default()).room(free).await, free);
        mgr.set_pinned("embed", true).await.unwrap();
        let side = mgr.missing_side_bytes("chat").await;
        assert!(side > GIB / 2 && side < 3 * GIB / 2, "{side}");
        let t = tuner(LoadParams::default());
        assert_eq!(t.room(free).await, free - side);
        // The trial gets the context that loading the model would give it.
        let mut trial = Trial::default();
        let _ = t.start_and_measure(&LoadParams::default(), 1, &mut trial).await.unwrap();
        let loads_with = mgr.plan_launch("chat", &LoadParams::default(), 1).await.unwrap().0.context;
        assert!(trial.context.is_some() && trial.context == loads_with, "{:?} {loads_with:?}", trial.context);
        // The model itself needs no room beside it.
        assert_eq!(mgr.missing_side_bytes("embed").await, 0);
        // Starting parameters that only fit without it can still be tuned.
        let mut long = None;
        for n in (1..256).map(|k| k * 1024u64) {
            let params = LoadParams { values: BTreeMap::from([("ctx_size".into(), n.into())]), ..Default::default() };
            let needs = mgr.plan_alone("chat", &params).await.unwrap().required_bytes();
            if needs > free - side && needs <= free {
                long = Some(params);
            }
        }
        let long = long.expect("a context that only fits without the embedding model");
        assert_eq!(tuner(long).room(free).await, free);
        // Switched off, it takes the chat model's place like any other.
        mgr.config.write().await.residency.embedding_slot = false;
        assert_eq!(mgr.missing_side_bytes("chat").await, 0);
    }

    #[test]
    fn every_measured_combination_gets_a_row_in_the_request_log() {
        let mut record = new_record("autotune", "big", EngineInfo { id: "llamacpp".into(), ..Default::default() });
        let tried = |bench| Trial { bench, ..Default::default() };
        record.trials = vec![tried(Some(measured(&[(50.0, 400.0)]))), tried(None), tried(Some(measured(&[(60.0, 300.0)])))];
        let rows = log_rows(&record);
        assert_eq!(rows.iter().map(|r| r.record.gen_tps).collect::<Vec<_>>(), [Some(50.0), Some(60.0)]);
        assert!(rows.iter().all(|r| r.kind == Kind::Tune && r.run_id.as_ref() == Some(&record.id) && r.result == "done"));
        assert_eq!(rows[0].caller, crate::requests::Caller::local());
    }
}
