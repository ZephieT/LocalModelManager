//! The model library: what is on this computer, how big it is and whether it fits.
//!
//! `fit` comes from the plan a load would make with the user's saved settings, as if the
//! model were the only one: models this app has loaded don't count, because a load can
//! replace them, while other programs' models do. It only ever says "fits" or
//! "uncertain". The estimate leaves room for error on the safe side, so a model it finds
//! too large may still run, and calling it impossible would be wrong.
//!
//! Reading the library changes nothing: no engine runs, no event goes out and the load
//! lock isn't touched.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Path as UrlPath, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Serialize;
use serde_json::json;

use crate::detect::gpu::Adapter;
use crate::detect::{CatalogEntry, ModelFormat};
use crate::engine::{self, EngineManifest, LaunchSpec};
use crate::server::{coded, err, gpu_layers, live_gpu};
use crate::Manager;

/// A model within this much of the limit isn't clearly inside it. The automatic context
/// keeps the same distance, so a model that got one passes.
const RESERVE: u64 = 1 << 30;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct Fit {
    /// "fits" or "uncertain".
    level: &'static str,
    /// Why; see docs/API.md.
    code: &'static str,
    /// What the model needs and what there is for it: video memory for "gpu_partial",
    /// memory otherwise. None where nothing could be estimated.
    needed_bytes: Option<u64>,
    limit_bytes: Option<u64>,
    /// The context length the estimate is for; None when the engine picks it.
    ctx_size: Option<u64>,
}

impl Fit {
    fn unknown(code: &'static str) -> Self {
        Self { level: "uncertain", code, needed_bytes: None, limit_bytes: None, ctx_size: None }
    }
}

/// The graphics card of a computer whose GPU has memory of its own.
struct Card {
    adapter: Adapter,
    /// Video memory other programs hold, where the system says so.
    other_used: Option<u64>,
}

/// Judges a planned launch against `limit`. The first reason that applies counts, starting
/// with those that hold even when the rest of the estimate is rough.
fn judge(entry: &CatalogEntry, spec: &LaunchSpec, manifest: &EngineManifest, limit: u64, card: Option<&Card>) -> Fit {
    let required = spec.required_bytes();
    // An engine told to stay below a cap is planned with the cap itself, which says nothing
    // about the model.
    let needed = if required > limit { required.max(spec.uncapped_bytes) } else { spec.uncapped_bytes };
    let fit = |level, code, needed: u64, limit: u64| Fit {
        level,
        code,
        needed_bytes: Some(needed),
        limit_bytes: Some(limit),
        ctx_size: spec.context,
    };
    if required > limit {
        return fit("uncertain", "over_budget", needed, limit);
    }
    if entry.size_bytes == 0 || spec.kv_bytes.is_none() {
        return fit("uncertain", "no_metadata", needed, limit);
    }
    if let Some(cap) = spec.memory_limit.filter(|cap| needed > *cap) {
        return fit("uncertain", "memory_capped", needed, cap);
    }
    // The estimate assumed some length. A cap holds whatever the engine picks.
    if spec.context.is_none() && spec.memory_limit.is_none() {
        return fit("uncertain", "context_unknown", needed, limit);
    }
    if needed.saturating_add(RESERVE) > limit {
        return fit("uncertain", "tight", needed, limit);
    }
    let on_gpu = manifest.params.iter().any(|p| p.key == "gpu_layers");
    if let Some(card) = card.filter(|_| on_gpu) {
        let layers = gpu_layers(manifest, spec);
        if layers != Some(0) {
            // Cached prompts stay in system memory.
            let full = spec.uncapped_bytes.saturating_sub(spec.prompt_cache.as_ref().map_or(0, |c| c.bytes));
            let blocks = entry.gguf.as_ref().and_then(|g| g.block_count).unwrap_or(0);
            let estimate = card.adapter.clone().estimate_with_live(entry.size_bytes, full, blocks, layers, card.other_used, None, None);
            match estimate.map(|e| e.verdict()) {
                None => return fit("uncertain", "no_metadata", needed, limit),
                Some((needed, limit, true)) => return fit("uncertain", "gpu_partial", needed, limit),
                Some(_) => {}
            }
        }
    }
    fit("fits", "fits", needed, limit)
}

/// The model's file or folder on this computer. A custom model may name a local file as
/// its reference.
fn local_path(entry: &CatalogEntry) -> Option<PathBuf> {
    let path = entry.path.clone().or_else(|| entry.model_ref.as_deref().map(|r| engine::expand_home(r.trim())))?;
    (entry.path.is_some() || path.is_absolute()).then_some(path)
}

async fn fit_of(mgr: &Manager, entry: &CatalogEntry, file: Option<&Path>, limit: u64, card: Option<&Card>) -> Option<Fit> {
    if entry.is_draft {
        return None;
    }
    let params = mgr.effective_params(&entry.id, None).await;
    let chosen = {
        let engines = mgr.engines.read().await;
        engine::choose_engine(entry, &params, &engines).ok().map(|e| e.manifest.clone())
    };
    let Some(manifest) = chosen else { return Some(Fit::unknown("no_engine")) };
    match file {
        None => return Some(Fit::unknown("remote_reference")),
        Some(file) if !file.exists() => return Some(Fit::unknown("file_missing")),
        _ => {}
    }
    Some(match mgr.plan_within(&entry.id, &params, limit).await {
        Ok(spec) => judge(entry, &spec, &manifest, limit, card),
        // A setting the engine doesn't take, or a missing draft or projector. The model's
        // page says which when it is opened.
        Err(_) => Fit::unknown("estimate_failed"),
    })
}

/// When each model last had a request, by its present id.
async fn last_used(mgr: &Manager) -> HashMap<String, u64> {
    let mut found = HashMap::new();
    for (id, ms) in mgr.requests.last_used().await.unwrap_or_default() {
        let newest = found.entry(mgr.resolve_id(&id).await).or_insert(ms);
        *newest = ms.max(*newest);
    }
    found
}

async fn read(mgr: &Arc<Manager>) -> serde_json::Value {
    let catalog = mgr.catalog.read().await.clone();
    let installed: HashSet<String> = mgr.engines.read().await.iter().map(|e| e.id().to_owned()).collect();
    let others = mgr.admission().await.other_bytes;
    // Engines left without a manager hold their memory until the user stops them.
    let limit = mgr.memory_budget().await.saturating_sub(others).saturating_sub(mgr.stray_bytes());
    let card = live_gpu(mgr, |_| true).await.map(|(adapter, other_used)| Card { adapter, other_used });
    let used = last_used(mgr).await;
    let mut total_bytes = 0u64;
    let mut counted = HashSet::new();
    let mut models = Vec::with_capacity(catalog.len());
    for e in &catalog {
        let file = local_path(e);
        // A custom model often names a file that was also found by the scan.
        if file.as_ref().is_some_and(|f| counted.insert(f.canonicalize().unwrap_or_else(|_| f.clone()))) {
            total_bytes = total_bytes.saturating_add(e.size_bytes);
        }
        models.push(json!({
            "id": e.id,
            "display_name": e.display_name,
            "format": e.format,
            "quant": e.quant,
            "size_bytes": e.size_bytes,
            "source": e.source,
            "repo": e.repo.clone().or_else(|| e.model_ref.clone().filter(|_| e.format == ModelFormat::Remote && file.is_none())),
            "path": file,
            "is_draft": e.is_draft,
            "embedding": e.gguf.as_ref().is_some_and(|g| g.is_embedding()),
            "vision": e.mmproj.is_some(),
            "arch": e.gguf.as_ref().and_then(|g| g.architecture.clone()),
            "engines": e.engines,
            "runnable": !e.is_draft && e.engines.iter().any(|id| installed.contains(id)),
            "fit": fit_of(mgr, e, file.as_deref(), limit, card.as_ref()).await,
            "last_used_ms": used.get(&e.id),
        }));
    }
    json!({ "models": models, "total_bytes": total_bytes })
}

pub(crate) fn routes() -> Router<Arc<Manager>> {
    Router::new().route("/lmm/library", get(library)).route("/lmm/models/{id}/reveal", post(reveal))
}

async fn library(State(mgr): State<Arc<Manager>>) -> Response {
    // Planning looks at every model's file. A folder on a slow or sleeping disk must not
    // hold up a worker that is passing on an answer.
    let runtime = tokio::runtime::Handle::current();
    match tokio::task::spawn_blocking(move || runtime.block_on(read(&mgr))).await {
        Ok(found) => Json(found).into_response(),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, format!("cannot read the library: {e}")),
    }
}

/// The system's file manager with `file` selected, or its folder where that isn't
/// possible. The path is one argument, never part of a shell command.
fn reveal_command(file: &Path) -> tokio::process::Command {
    #[cfg(target_os = "macos")]
    {
        let mut c = tokio::process::Command::new("/usr/bin/open");
        c.arg("-R").arg(file);
        c
    }
    #[cfg(windows)]
    {
        // Explorer reads its command line itself: the quotes go around the path only, and
        // it doesn't know forward slashes. A Windows path can't contain a quote.
        let path = file.to_string_lossy().replace('/', "\\");
        let mut c = tokio::process::Command::new("explorer.exe");
        c.raw_arg(format!("/select,\"{}\"", path.trim_start_matches(r"\\?\")));
        c
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let folder = if file.is_dir() { file } else { file.parent().unwrap_or(file) };
        let mut c = tokio::process::Command::new("xdg-open");
        c.arg(folder);
        c
    }
}

// Only the path the scan found, never one supplied by the request.
async fn reveal(State(mgr): State<Arc<Manager>>, UrlPath(id): UrlPath<String>) -> Response {
    let Some(entry) = mgr.entry(&id).await else {
        return coded(StatusCode::NOT_FOUND, "unknown_model", &format!("unknown model {id}"));
    };
    let Some(file) = local_path(&entry).filter(|p| p.is_absolute()) else {
        return coded(StatusCode::CONFLICT, "no_local_file", "this model has no file on this computer");
    };
    if !file.exists() {
        return coded(StatusCode::NOT_FOUND, "file_missing", "the model's file is gone; its disk may be disconnected");
    }
    let mut command = reveal_command(&file);
    command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    let opened = match command.spawn() {
        // Some openers stay until the window closes.
        Ok(mut child) => match tokio::time::timeout(Duration::from_secs(5), child.wait()).await {
            // Explorer answers 1 even when the window opened.
            Ok(Ok(status)) => status.success() || cfg!(windows),
            Ok(Err(_)) => false,
            Err(_) => true,
        },
        Err(_) => false,
    };
    if opened {
        Json(json!({"ok": true})).into_response()
    } else {
        coded(StatusCode::INTERNAL_SERVER_ERROR, "cannot_open", "cannot open the file manager")
    }
}

#[cfg(test)]
mod tests;
