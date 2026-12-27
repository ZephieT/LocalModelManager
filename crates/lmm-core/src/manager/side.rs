//! The side slot: one small embedding model stays loaded beside the chat model.
//!
//! Searching a knowledge base asks for an embedding model and a chat model in turn. With one
//! model at a time every question would swap them twice, so an embedding model that needs
//! less than `LIMIT` doesn't count towards `max_loaded_models`. There is one such slot:
//! another small embedding model takes the place of the first.
//!
//! The chat model comes first. The embedding model stays as long as the chat model gets the
//! context (or the memory cap) it would get alone; only its prompt cache may turn out
//! smaller. Otherwise the embedding model makes way, and the preview says so. Pinning the
//! embedding model turns that around: its room is held back even while it isn't loaded, and
//! the chat model takes a shorter context if it must.
//!
//! Where both don't fit, they replace each other as any two models do.

use std::collections::BTreeSet;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use anyhow::Result;
use serde::Serialize;

use super::Manager;
use crate::config::LoadParams;
use crate::engine::{params_from_args, EngineManifest, LaunchSpec};

/// An embedding model needs less than this, all in all, to get the slot: 1.5 GiB.
pub(crate) const LIMIT: u64 = 3 << 29;

/// A launch and what happens to the loaded models because of it.
pub(crate) struct Arrangement {
    pub spec: LaunchSpec,
    pub est: u64,
    pub api: Vec<String>,
    /// Loaded models that stop first, in this order.
    pub leaving: Vec<String>,
    /// How many of them go because of `max_loaded_models`. The rest give back memory.
    pub replaced: usize,
    /// The other loaded models and the memory they hold.
    pub staying: Vec<(String, u64)>,
    /// This model may use the side slot.
    pub side: bool,
    pub note: Option<SideNote>,
}

/// What the preview says about the side slot.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct SideNote {
    /// About an embedding model being loaded: "beside" (it stays beside the chat model),
    /// "no_room" (small enough, but the loaded models leave no room, so it replaces them) or
    /// "too_large" (it counts as an ordinary model).
    /// About a chat model: "stays" (the loaded embedding model does), "leaves" (it is
    /// unloaded), "reserved" (room is held back for a pinned one that isn't loaded) or
    /// "no_room" (one on this computer won't fit beside this model).
    pub state: &'static str,
    /// The embedding model.
    pub model_id: String,
    pub bytes: u64,
    pub pinned: bool,
    /// Why there is no room for both: "memory" (they don't fit) or "performance" (this model
    /// would get a shorter context or a lower memory cap).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<&'static str>,
    /// The automatic context this model would get without the embedding model, when that is longer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_alone: Option<u64>,
}

type Plan = (LaunchSpec, u64, Vec<String>);

/// An embedding model that uses the slot or may want to.
struct Tenant {
    id: String,
    bytes: u64,
    pinned: bool,
    loaded: bool,
}

impl Tenant {
    fn note(&self, state: &'static str) -> SideNote {
        SideNote { state, model_id: self.id.clone(), bytes: self.bytes, pinned: self.pinned, reason: None, context_alone: None }
    }
}

/// Whether a launch gives the model less than the one planned without the embedding model:
/// a memory cap that bites (harder), or another automatic value that came out different, such
/// as a shorter context. The prompt cache doesn't count.
fn worse(manifest: &EngineManifest, beside: &LaunchSpec, alone: &LaunchSpec) -> bool {
    let values = |spec: &LaunchSpec| {
        let mut all = params_from_args(manifest, &spec.args).values;
        all.retain(|key, _| !manifest.param(key).is_some_and(|p| p.memory_limit || p.prompt_cache));
        all
    };
    let tighter = match (beside.memory_limit, alone.memory_limit) {
        (Some(b), Some(a)) => b < a.min(alone.uncapped_bytes),
        _ => false,
    };
    tighter || beside.context < alone.context || values(beside) != values(alone)
}

impl Manager {
    /// The memory `id` needs as a small embedding model; None for every other model.
    async fn side_bytes(&self, id: &str, params: &LoadParams) -> Option<u64> {
        let spec = self.plan_alone(id, params).await.ok().filter(|spec| spec.embedding)?;
        Some(spec.required_bytes()).filter(|n| *n < LIMIT)
    }

    /// The embedding model to keep room for: the loaded one, else a pinned one, else the
    /// largest one on this computer.
    async fn tenant(&self, new: &str, in_slot: &[(String, u64)]) -> Option<Tenant> {
        let pinned = self.config.read().await.residency.pinned.clone();
        // There is one at a time; two are only left over from another setting.
        let loaded = in_slot.last().map(|(id, _)| Tenant {
            id: id.clone(),
            bytes: in_slot.iter().map(|(_, m)| m).sum(),
            pinned: self.pinned_in(&pinned, id),
            loaded: true,
        });
        let known: Vec<String> = {
            let catalog = self.catalog.read().await;
            let small = catalog.iter().filter(|e| e.id != new && !e.is_draft && e.size_bytes < LIMIT && !e.engines.is_empty());
            // Beside a loaded one, only a pinned one matters.
            let wanted =
                small.filter(|e| self.pinned_in(&pinned, &e.id) || loaded.is_none() && e.gguf.as_ref().is_some_and(|g| g.is_embedding()));
            wanted.map(|e| e.id.clone()).filter(|id| !in_slot.iter().any(|(m, _)| m == id)).collect()
        };
        let mut best: Option<Tenant> = None;
        for id in known {
            let params = self.effective_params(&id, None).await;
            let Some(bytes) = self.side_bytes(&id, &params).await else { continue };
            let t = Tenant { pinned: self.pinned_in(&pinned, &id), id, bytes, loaded: false };
            if best.as_ref().is_none_or(|b| (t.pinned, t.bytes) > (b.pinned, b.bytes)) {
                best = Some(t);
            }
        }
        match loaded {
            // A pinned one that isn't loaded takes the slot over later, so its room counts too.
            Some(t) => Some(Tenant { bytes: t.bytes.max(best.map_or(0, |b| b.bytes)), ..t }),
            None => best,
        }
    }

    /// Loaded embedding models that use the slot.
    async fn loaded_side(&self) -> BTreeSet<String> {
        let instances = self.instances.read().await;
        instances.values().filter(|i| i.managed && i.side && !i.failed.load(Ordering::Relaxed)).map(|i| i.model_id.clone()).collect()
    }

    /// Plans a launch within `budget` and settles which loaded models stop for it. Nothing
    /// is stopped or started. When it doesn't fit even so, the plan comes back anyway and
    /// the caller compares.
    pub(crate) async fn arrange(&self, id: &str, params: &LoadParams, port: u16, budget: u64) -> Result<Arrangement> {
        let (max, slot) = {
            let cfg = self.config.read().await;
            (cfg.max_loaded_models, cfg.residency.embedding_slot && cfg.max_loaded_models > 0)
        };
        let others = self.others_by_lru(id).await;
        let unlisted = self.stray_bytes().saturating_add(self.reserved_bytes());
        let held = |list: &[(String, u64)]| list.iter().map(|(_, m)| m).sum::<u64>().saturating_add(unlisted);
        let ids = |list: &[(String, u64)]| list.iter().map(|(m, _)| m.clone()).collect::<Vec<_>>();
        let over = |n: usize| if max == 0 { 0 } else { (n + 1).saturating_sub(max) };
        let as_usual = |plan: Plan, leaving: Vec<String>, staying: Vec<(String, u64)>, side, note| Arrangement {
            spec: plan.0,
            est: plan.1,
            api: plan.2,
            replaced: leaving.len(),
            leaving,
            staying,
            side,
            note,
        };

        let side_loaded = if slot { self.loaded_side().await } else { BTreeSet::new() };
        let (in_slot, ordinary): (Vec<_>, Vec<_>) = others.iter().cloned().partition(|(m, _)| side_loaded.contains(m));
        let own = if slot { self.side_bytes(id, params).await } else { None };
        if let Some(bytes) = own {
            // Another small embedding model gives up the slot; the chat model stays.
            let leaving = ids(&in_slot);
            let used = held(&ordinary);
            let plan = self.plan_replacing(id, params, port, budget.saturating_sub(used), &leaving, 0).await?;
            let room = budget.min(self.live_limit(budget).await);
            let me = Tenant { id: id.into(), bytes, pinned: self.is_pinned(id).await, loaded: false };
            if used.saturating_add(plan.0.required_bytes()) <= room {
                return Ok(as_usual(plan, leaving, ordinary, true, Some(me.note("beside"))));
            }
            let note = (!ordinary.is_empty()).then(|| SideNote { reason: Some("memory"), ..me.note("no_room") });
            // The slot is this model's either way, so the one that has it goes first.
            let (victims, staying) = ordinary.split_at(over(others.len()).min(ordinary.len()));
            let leaving = [leaving, ids(victims)].concat();
            let plan = self.plan_replacing(id, params, port, budget.saturating_sub(held(staying)), &leaving, 0).await?;
            return Ok(as_usual(plan, leaving, staying.to_vec(), true, note));
        }

        // An ordinary model: the count applies to the others like it. An embedding model over
        // the limit is one too, and its preview says that before anything else.
        let too_large = |plan: &Plan| {
            let spec = Some(&plan.0).filter(|spec| slot && spec.embedding)?;
            let me = Tenant { id: id.into(), bytes: spec.required_bytes(), pinned: false, loaded: false };
            Some(me.note("too_large"))
        };
        let fewest = over(ordinary.len());
        let tenant = if slot { self.tenant(id, &in_slot).await } else { None };
        let Some(tenant) = tenant else {
            let (victims, chat) = ordinary.split_at(fewest);
            let leaving = ids(victims);
            let plan = self.plan_replacing(id, params, port, budget.saturating_sub(held(chat)), &leaving, 0).await?;
            let note = too_large(&plan);
            return Ok(as_usual(plan, leaving, chat.to_vec(), false, note));
        };

        // With more than one chat model allowed, the embedding model has used up one of their
        // places when memory is short: then as many go as if it counted like the others.
        let most = over(others.len()).min(ordinary.len());
        let mut ways = vec![(fewest, true), (fewest, false), (most, true), (most, false)];
        if tenant.pinned {
            // Only the user sends it away, so another chat model goes first.
            ways.swap(1, 2);
        }
        ways.dedup();
        let mut reason = "memory";
        let mut last = None;
        for (count, keep) in ways {
            let (victims, chat) = ordinary.split_at(count);
            let leaving = ids(victims);
            if keep {
                let (plan, why) = self.beside(id, params, port, budget, held(chat), &leaving, &tenant).await?;
                let Some((plan, context_alone)) = plan else {
                    reason = why;
                    continue;
                };
                let state = if tenant.loaded { "stays" } else { "reserved" };
                let kept = tenant.loaded || tenant.pinned;
                let note = too_large(&plan).or_else(|| kept.then(|| SideNote { context_alone, ..tenant.note(state) }));
                let staying = chat.iter().chain(&in_slot).cloned().collect();
                return Ok(as_usual(plan, leaving, staying, false, note));
            }
            // The chat model comes first. Without the embedding model it gets all of the room.
            let leaving = [leaving, ids(&in_slot)].concat();
            let used = held(chat);
            let plan = self.plan_replacing(id, params, port, budget.saturating_sub(used), &leaving, 0).await?;
            let state = if tenant.loaded { "leaves" } else { "no_room" };
            let note = too_large(&plan).unwrap_or_else(|| SideNote { reason: Some(reason), ..tenant.note(state) });
            let fits = used.saturating_add(plan.0.required_bytes()) <= budget;
            let way = Arrangement { replaced: count, ..as_usual(plan, leaving, chat.to_vec(), false, Some(note)) };
            if fits {
                return Ok(way);
            }
            last = Some(way);
        }
        // Too much even so: the caller compares and says it.
        last.ok_or_else(|| anyhow::anyhow!("no way to load {id}"))
    }

    /// The launch of an ordinary model that leaves the embedding model its room, and the
    /// context it would get alone when that is longer. Without one, why not.
    #[allow(clippy::too_many_arguments)]
    async fn beside(
        &self,
        id: &str,
        params: &LoadParams,
        port: u16,
        budget: u64,
        used: u64,
        leaving: &[String],
        tenant: &Tenant,
    ) -> Result<(Option<(Plan, Option<u64>)>, &'static str)> {
        let free = budget.saturating_sub(used);
        // What is loaded is already left out of the room for prompt caches.
        let aside = if tenant.loaded { 0 } else { tenant.bytes };
        let fits = |plan: &Plan| used.saturating_add(plan.0.required_bytes()).saturating_add(tenant.bytes) <= budget;
        let alone = self.plan_replacing(id, params, port, free, leaving, aside).await?;
        if fits(&alone) {
            return Ok((Some((alone, None)), ""));
        }
        // An engine may refuse to run in the smaller room at all.
        let Ok(beside) = self.plan_replacing(id, params, port, free.saturating_sub(tenant.bytes), leaving, aside).await else {
            return Ok((None, "memory"));
        };
        if !fits(&beside) {
            return Ok((None, "memory"));
        }
        let costs = {
            let engines = self.engines.read().await;
            engines.iter().find(|e| e.id() == alone.0.engine_id).is_none_or(|e| worse(&e.manifest, &beside.0, &alone.0))
        };
        if costs && !tenant.pinned {
            return Ok((None, "performance"));
        }
        let longer = alone.0.context.filter(|n| beside.0.context.is_some_and(|b| b < *n));
        Ok((Some((beside, longer)), ""))
    }

    /// Unloads an idle embedding model that a chat model would push out anyway, before
    /// `id` is tuned. Trials start beside what is loaded, so they would otherwise get
    /// less room than loading the model does. `always` is for finding the longest context.
    pub(crate) async fn make_way_for_tuning(self: &Arc<Self>, id: &str, params: &LoadParams, always: bool) -> Result<()> {
        let _guard = self.load_lock.lock().await;
        let budget = self.admission().await.budget;
        let leaving = match self.arrange(id, params, 1, budget).await {
            Ok(a) if always || a.note.as_ref().is_some_and(|n| n.state == "leaves") => self.loaded_side().await,
            _ => return Ok(()),
        };
        for other in leaving {
            if other != id && !self.is_pinned(&other).await && self.check_idle(std::slice::from_ref(&other)).await.is_ok() {
                self.unload_locked(&other, true, "make_room").await?;
            }
        }
        Ok(())
    }

    /// Memory to leave free for a pinned small embedding model that isn't loaded, when an
    /// engine for `id` starts outside the model list. What is loaded counts already.
    pub(crate) async fn missing_side_bytes(&self, id: &str) -> u64 {
        let slot = {
            let cfg = self.config.read().await;
            cfg.residency.embedding_slot && cfg.max_loaded_models > 0
        };
        if !slot {
            return 0;
        }
        let side = self.loaded_side().await;
        let in_slot: Vec<_> = self.others_by_lru(id).await.into_iter().filter(|(m, _)| side.contains(m)).collect();
        let held: u64 = in_slot.iter().map(|(_, m)| m).sum();
        self.tenant(id, &in_slot).await.filter(|t| t.pinned).map_or(0, |t| t.bytes.saturating_sub(held))
    }

    /// Models that loading `id` would unload before it starts.
    pub(crate) async fn switch_victims(&self, id: &str) -> Vec<String> {
        let params = self.effective_params(id, None).await;
        let budget = self.admission().await.budget;
        match self.arrange(id, &params, 0, budget).await {
            Ok(a) => a.leaving,
            // It can't be planned (an unknown model): go by the count alone.
            Err(_) => {
                let max = self.config.read().await.max_loaded_models;
                let others = self.others_by_lru(id).await;
                let excess = if max == 0 { 0 } else { (others.len() + 1).saturating_sub(max) };
                others.into_iter().take(excess).map(|(m, _)| m).collect()
            }
        }
    }

    /// Memory the OS gets back when these loaded models stop.
    pub(crate) async fn reclaim_of(&self, ids: &[String]) -> u64 {
        let instances = self.instances.read().await;
        ids.iter().filter_map(|m| instances.get(m)).map(|i| i.reclaimable()).sum()
    }
}

#[cfg(test)]
#[path = "side_tests.rs"]
pub(crate) mod tests;
