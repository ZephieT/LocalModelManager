//! Residency: how long a loaded model stays in memory and who may change that.
//!
//! In order:
//! 1. A pinned model is never unloaded by a timer, and a client's request for
//!    another model doesn't replace it.
//! 2. A model the user loaded stays until the user's own limit for that model
//!    (`idle_unload_minutes` in its profile; 0 is never) runs out. A client on
//!    this computer can still ask to unload it (Ollama's `keep_alive: 0` without a prompt).
//! 3. A model a client's request loaded uses that limit, else the global default.
//! 4. A request's `keep_alive` or `ttl` changes the limit of a model a client
//!    loaded. A local client may go past the global default but not past the limit
//!    set for the model, and a model set to 0 stays. A shared device can only shorten, and only while it is
//!    the only one that has used a model it loaded itself.

use std::collections::BTreeSet;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{bail, Result};
use serde::Serialize;
use serde_json::{json, Value};

use super::{now, Instance, InstanceState, Manager, ModelBusy, ModelUnavailable, RequestLease};
use crate::config;
use crate::events::Draft;

/// Who sent a request: this computer, or a shared device (see `sharing::caller`).
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Caller {
    Local,
    Remote(String),
}

#[derive(Debug, Clone, Default, PartialEq)]
enum Origin {
    /// Just started; the first request to use it decides.
    #[default]
    Unclaimed,
    /// The user's Load button (or the same call to the management API).
    User,
    /// A request from this computer, or a remote load that a local client has used since.
    Client,
    /// A shared device's request. `None` once several devices have used it.
    Remote(Option<String>),
}

/// How long a request asked to keep the model: seconds, or for good.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Keep {
    Secs(u64),
    Forever,
}

impl Keep {
    /// Ollama's `keep_alive` and LM Studio's `ttl`: a number of seconds or a
    /// duration such as "5m" or "1h30m"; anything negative means for good.
    pub(crate) fn parse(v: &Value) -> Option<Self> {
        let secs = match v {
            Value::Number(n) => n.as_f64()?,
            Value::String(s) => parse_duration(s.trim())?,
            _ => return None,
        };
        Some(if secs < 0.0 { Self::Forever } else { Self::Secs(secs.ceil() as u64) })
    }
}

/// Go's duration format, as Ollama reads it, plus plain numbers of seconds.
fn parse_duration(s: &str) -> Option<f64> {
    if let Ok(n) = s.parse::<f64>() {
        return n.is_finite().then_some(n);
    }
    let (sign, mut rest) = match s.strip_prefix('-') {
        Some(r) => (-1.0, r),
        None => (1.0, s.strip_prefix('+').unwrap_or(s)),
    };
    if rest.is_empty() {
        return None;
    }
    let mut total = 0.0;
    while !rest.is_empty() {
        let digits = rest.find(|c: char| !c.is_ascii_digit() && c != '.')?;
        let n: f64 = rest[..digits].parse().ok()?;
        rest = &rest[digits..];
        let end = rest.find(|c: char| c.is_ascii_digit() || c == '.').unwrap_or(rest.len());
        total += n * match &rest[..end] {
            "ns" => 1e-9,
            "us" | "µs" | "μs" => 1e-6,
            "ms" => 1e-3,
            "s" => 1.0,
            "m" => 60.0,
            "h" => 3600.0,
            _ => return None,
        };
        rest = &rest[end..];
    }
    Some(sign * total)
}

/// The idle limit in force and where it comes from.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub(crate) struct Limit {
    pub secs: u64,
    /// "model" (its profile), "default" (the global setting) or "request" (keep_alive or ttl).
    pub source: &'static str,
}

#[derive(Debug, Default)]
struct State {
    origin: Origin,
    keep: Option<Keep>,
    /// The idle time counts from here at the earliest: when the model became ready,
    /// or when a setting that limits it changed.
    since: u64,
}

/// Part of every `Instance`.
#[derive(Debug, Default)]
pub(crate) struct Residency(Mutex<State>);

impl Residency {
    /// The user loaded this model. Client limits no longer apply.
    fn claim_by_user(&self) {
        let mut s = self.0.lock().unwrap();
        s.origin = Origin::User;
        s.keep = None;
    }

    /// A request is about to use the model.
    fn used_by(&self, caller: &Caller) {
        let mut s = self.0.lock().unwrap();
        let next = match (&s.origin, caller) {
            (Origin::Unclaimed | Origin::Remote(_), Caller::Local) => Origin::Client,
            (Origin::Unclaimed, Caller::Remote(id)) => Origin::Remote(Some(id.clone())),
            (Origin::Remote(Some(owner)), Caller::Remote(id)) if owner != id => Origin::Remote(None),
            _ => return,
        };
        // What the first device asked for doesn't bind the others.
        s.keep = None;
        s.origin = next;
    }

    /// Whether this shared device loaded the model and nobody else has used it.
    fn owned_by(&self, device: &str) -> bool {
        matches!(&self.0.lock().unwrap().origin, Origin::Remote(Some(owner)) if owner == device)
    }

    /// Returns whether that changed anything.
    fn set_keep(&self, caller: &Caller, keep: Keep) -> bool {
        let mut s = self.0.lock().unwrap();
        let allowed = match (&s.origin, caller) {
            (Origin::Client, Caller::Local) => true,
            (Origin::Remote(Some(owner)), Caller::Remote(id)) => owner == id,
            _ => false,
        };
        allowed && s.keep.replace(keep) != Some(keep)
    }

    /// Starts the idle time again.
    pub(crate) fn restart(&self) {
        self.0.lock().unwrap().since = now();
    }

    fn limit(&self, model_minutes: Option<u64>, default_minutes: u64) -> Option<Limit> {
        let s = self.0.lock().unwrap();
        // 0 keeps this model whatever the global default or a request says.
        let of_model = model_minutes.filter(|m| *m > 0).map(|m| Limit { secs: m.saturating_mul(60), source: "model" });
        if s.origin == Origin::User {
            return of_model;
        }
        if model_minutes == Some(0) {
            return None;
        }
        let of_default =
            (default_minutes > 0 && model_minutes.is_none()).then(|| Limit { secs: default_minutes.saturating_mul(60), source: "default" });
        let base = of_model.or(of_default);
        // Only a local client may go past the global default, and nobody past the model's own limit.
        let only_shorter = of_model.is_some() || matches!(s.origin, Origin::Remote(_));
        match (s.keep, base) {
            (None, base) => base,
            (Some(Keep::Forever), base) => base.filter(|_| only_shorter),
            (Some(Keep::Secs(secs)), Some(base)) if only_shorter && base.secs <= secs => Some(base),
            (Some(Keep::Secs(secs)), _) => Some(Limit { secs, source: "request" }),
        }
    }

    fn origin(&self) -> &'static str {
        match self.0.lock().unwrap().origin {
            Origin::User => "user",
            Origin::Remote(_) => "remote",
            Origin::Client | Origin::Unclaimed => "client",
        }
    }

    fn since(&self) -> u64 {
        self.0.lock().unwrap().since
    }
}

/// What the model list shows about a loaded model's stay.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct ResidencyView {
    /// Who loaded it: "user", "client" or "remote".
    pub loaded_by: &'static str,
    /// Idle time after which it is unloaded; null when no timer applies.
    pub idle_limit: Option<Limit>,
    /// Unix time of the unload if nothing uses the model until then. Null while it
    /// loads or answers a request, and without a limit.
    pub unload_at: Option<u64>,
}

/// A load would replace pinned models.
#[derive(Debug, Clone, Serialize)]
pub struct ModelPinned {
    pub models: Vec<String>,
}

impl std::fmt::Display for ModelPinned {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} is pinned and stays loaded; unpin or unload it first", self.models.join(", "))
    }
}

impl std::error::Error for ModelPinned {}

/// A client asked to unload a model that isn't its to unload.
#[derive(Debug)]
pub(crate) struct NotYours(&'static str);

impl std::fmt::Display for NotYours {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for NotYours {}

impl Manager {
    /// Whether `id`, or an id it had before, is pinned.
    pub(crate) async fn is_pinned(&self, id: &str) -> bool {
        let pinned = self.config.read().await.residency.pinned.clone();
        self.pinned_in(&pinned, id)
    }

    pub(crate) fn pinned_in(&self, pinned: &BTreeSet<String>, id: &str) -> bool {
        !pinned.is_empty() && (pinned.contains(id) || self.aliases_of(id).iter().any(|old| pinned.contains(old)))
    }

    /// Pins or unpins a model of this computer and saves that.
    pub(crate) async fn set_pinned(&self, id: &str, on: bool) -> Result<()> {
        let id = &self.resolve_id(id).await;
        if on && !self.entry(id).await.is_some_and(|e| !e.is_draft) {
            bail!("{id} is not a model this app loads");
        }
        {
            let _settings = self.settings_lock.lock().await;
            let mut s = config::load_settings(&self.config_dir)?;
            s.residency.pinned.remove(id);
            for old in self.aliases_of(id) {
                s.residency.pinned.remove(&old);
            }
            if on {
                s.residency.pinned.insert(id.clone());
            }
            config::save_settings(&self.config_dir, &s)?;
            s.apply(&mut *self.config.write().await);
        }
        // An unpinned model gets its whole idle time, however long it was idle while pinned.
        self.restart_idle(Some(id)).await;
        let (code, message) =
            if on { ("model_pinned", format!("{id} is pinned")) } else { ("model_unpinned", format!("{id} is no longer pinned")) };
        self.events.emit(Draft::new(code, message).model(id));
        Ok(())
    }

    /// Starts the idle time of one or every loaded model again, after a limit changed.
    pub(crate) async fn restart_idle(&self, id: Option<&str>) {
        for i in self.instances.read().await.values().filter(|i| id.is_none_or(|id| i.model_id == id)) {
            i.residency.restart();
        }
    }

    pub(crate) async fn check_pinned(&self, victims: &[String], allowed: bool) -> Result<()> {
        if allowed {
            return Ok(());
        }
        let pinned = self.config.read().await.residency.pinned.clone();
        let instances = self.instances.read().await;
        // A pin keeps a running model, not what is left of a crashed one.
        let failed = |id: &String| instances.get(id).is_some_and(|i| i.failed.load(Ordering::Relaxed));
        let models: Vec<String> = victims.iter().filter(|v| self.pinned_in(&pinned, v) && !failed(v)).cloned().collect();
        if models.is_empty() {
            return Ok(());
        }
        Err(ModelPinned { models }.into())
    }

    /// The user loaded this model with the Load button.
    pub(super) fn loaded_by_user(&self, inst: &Instance) {
        inst.residency.claim_by_user();
    }

    async fn idle_limit(&self, inst: &Instance) -> Option<Limit> {
        if !inst.managed {
            return None;
        }
        let residency = self.config.read().await.residency.clone();
        if self.pinned_in(&residency.pinned, &inst.model_id) {
            return None;
        }
        let of_model = self.profile(&inst.model_id).await.idle_unload_minutes;
        inst.residency.limit(of_model, residency.idle_unload_minutes)
    }

    /// The limit and the time it runs out. No time while the model loads or is in use.
    async fn idle_deadline(&self, inst: &Instance) -> (Option<Limit>, Option<u64>) {
        let limit = self.idle_limit(inst).await;
        let waiting = inst.in_use.load(Ordering::Acquire) == 0 && *inst.state.read().await == InstanceState::Ready;
        let at =
            limit.filter(|_| waiting).map(|l| inst.last_used.load(Ordering::Relaxed).max(inst.residency.since()).saturating_add(l.secs));
        (limit, at)
    }

    pub(crate) async fn residency_view(&self, inst: &Instance) -> Option<ResidencyView> {
        if !inst.managed || inst.failed.load(Ordering::Relaxed) {
            return None;
        }
        let (idle_limit, unload_at) = self.idle_deadline(inst).await;
        Some(ResidencyView { loaded_by: inst.residency.origin(), idle_limit, unload_at })
    }

    /// Records who uses a model. Call it with the load lock held, before the lease is returned.
    pub(super) fn used_by(&self, inst: &Instance, caller: &Caller) {
        inst.residency.used_by(caller);
    }

    /// Applies a request's `keep_alive` or `ttl` as far as its sender may set one.
    pub(crate) fn keep_for(&self, lease: &RequestLease, caller: &Caller, keep: Option<Keep>) {
        if let Some(keep) = keep.filter(|_| lease.managed) {
            if lease.residency.set_keep(caller, keep) {
                let id = &lease.model_id;
                self.events.emit(Draft::new("residency_changed", format!("a client changed how long {id} stays loaded")).model(id));
            }
        }
    }

    /// An Ollama client asked to unload a model (`keep_alive: 0` without a prompt).
    /// A model that isn't loaded is left alone and counts as done.
    pub(crate) async fn release(self: &Arc<Self>, id: &str, caller: &Caller) -> Result<()> {
        let id = &self.resolve_id(id).await;
        let _guard = self.load_lock.lock().await;
        if matches!(caller, Caller::Remote(_)) && crate::sharing::approved(self, id).await.is_none() {
            return Err(ModelUnavailable.into());
        }
        let mut found = self.instances.read().await.get(id).cloned();
        if found.is_none() && *caller == Caller::Local {
            found = self.by_upstream_name(id).await;
        }
        let Some(inst) = found else {
            return if self.entry(id).await.is_some() { Ok(()) } else { Err(ModelUnavailable.into()) };
        };
        if let Caller::Remote(device) = caller {
            if !inst.residency.owned_by(device) {
                return Err(NotYours("only the device that loaded this model can unload it, while nobody else uses it").into());
            }
        }
        if !inst.managed {
            return Err(NotYours("this model runs in another program; unload it there").into());
        }
        let id = &inst.model_id;
        if self.check_pinned(std::slice::from_ref(id), false).await.is_err() {
            return Err(NotYours("this model is pinned on this computer and stays loaded").into());
        }
        self.check_idle(std::slice::from_ref(id)).await?;
        self.unload_locked(id, !inst.remote_load, "client_request").await
    }

    /// Waits until the models that loading `id` would replace are idle, or the deadline.
    /// Loads and requests go on meanwhile, so the caller checks again afterwards.
    pub(super) async fn wait_for_switch(&self, id: &str, deadline: Instant) {
        const STEP: Duration = Duration::from_millis(200);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            tokio::time::sleep(left.min(STEP)).await;
            if left <= STEP || self.check_idle(&self.switch_victims(id).await).await.is_ok() {
                return;
            }
        }
    }

    /// Tells the event stream that a client's request couldn't switch models.
    pub(super) fn report_refused_switch(&self, id: &str, caller: &Caller, e: &anyhow::Error, waited: Duration) {
        let (reason, message) = if e.is::<ModelBusy>() {
            ("busy", format!("a request for {id} was refused: the loaded model is still answering"))
        } else if e.is::<ModelPinned>() {
            ("pinned", format!("a request for {id} was refused: the loaded model is pinned"))
        } else {
            return;
        };
        let remote = matches!(caller, Caller::Remote(_));
        self.events.emit(
            Draft::new("switch_refused", message)
                .model(id)
                .reason(reason)
                .data(json!({"remote": remote, "waited_ms": waited.as_millis() as u64})),
        );
    }

    /// Unloads models whose idle time ran out. Looks every second, and takes the
    /// load lock only when one is due.
    pub async fn idle_sweeper(self: Arc<Self>) {
        loop {
            tokio::time::sleep(Duration::from_secs(1)).await;
            self.sweep_idle().await;
        }
    }

    async fn sweep_idle(self: &Arc<Self>) {
        let list: Vec<Arc<Instance>> = self.instances.read().await.values().filter(|i| i.managed).cloned().collect();
        for i in list {
            if !self.idle_deadline(&i).await.1.is_some_and(|at| at <= now()) {
                continue;
            }
            let _guard = self.load_lock.lock().await;
            // A request may have come in, or another load replaced it, while waiting for the lock.
            if !self.instances.read().await.get(&i.model_id).is_some_and(|now| Arc::ptr_eq(now, &i)) {
                continue;
            }
            let (Some(limit), Some(at)) = self.idle_deadline(&i).await else { continue };
            if at > now() {
                continue;
            }
            // "idle" for the user's settings, as before; "keep_alive" when the client chose the time.
            let reason = if limit.source == "request" { "keep_alive" } else { "idle" };
            tracing::info!("unloading {} after {} idle seconds ({})", i.model_id, limit.secs, limit.source);
            let data = json!({"idle_limit": limit, "loaded_by": i.residency.origin()});
            if let Err(e) = self.unload_locked_with(&i.model_id, !i.remote_load, reason, Some(data)).await {
                tracing::warn!("cannot unload idle {}: {e}", i.model_id);
            }
        }
    }
}

#[cfg(test)]
#[path = "residency_tests.rs"]
mod tests;
