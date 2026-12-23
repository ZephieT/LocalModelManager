//! Benchmarking and automatic parameter tuning.

use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Result};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::config::LoadParams;
use crate::manager::Manager;
use crate::process;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BenchResult {
    pub ttft_ms: f64,
    pub total_ms: f64,
    pub prompt_tokens: Option<u64>,
    pub completion_tokens: u64,
    /// Generation speed after the first token.
    pub decode_tps: f64,
    /// Prompt processing speed, when the engine reports it.
    pub prefill_tps: Option<f64>,
    /// Share of drafted tokens the main model accepted, when reported.
    pub draft_acceptance: Option<f64>,
}

/// A fixed prompt mixing code and prose, roughly 1,500 tokens.
pub fn bench_prompt() -> String {
    let code = r#"fn route(req: &Request, table: &HashMap<String, Backend>) -> Result<Response> {
    let model = req.body.get("model").and_then(|m| m.as_str()).ok_or(Error::NoModel)?;
    let backend = table.get(model).ok_or_else(|| Error::Unknown(model.to_string()))?;
    let started = Instant::now();
    let resp = backend.forward(req)?;
    metrics::histogram!("latency", started.elapsed());
    Ok(resp)
}
"#;
    let prose = "A local model manager keeps several inference engines running side by side, \
starts and stops them on request, and forwards every client call to the right process. \
It measures memory before loading, so two large models never fight over the same pool. ";
    let mut s =
        String::from("Read the code and notes below, then explain step by step how the router works and suggest three improvements.\n\n");
    for i in 0..8 {
        s.push_str(&format!("// part {i}\n{code}\n{prose}\n"));
    }
    s
}

pub async fn bench(http: &reqwest::Client, base_url: &str, model: &str, max_tokens: u32) -> Result<BenchResult> {
    let body = json!({
        "model": model,
        "messages": [{"role": "user", "content": bench_prompt()}],
        "max_tokens": max_tokens,
        "temperature": 0,
        "stream": true,
        "stream_options": {"include_usage": true}
    });
    let start = Instant::now();
    let resp = http.post(format!("{base_url}/chat/completions")).json(&body).timeout(Duration::from_secs(600)).send().await?;
    if !resp.status().is_success() {
        let st = resp.status();
        let text = resp.text().await.unwrap_or_default();
        bail!("benchmark request failed ({st}): {}", text.chars().take(300).collect::<String>());
    }
    let mut first: Option<Instant> = None;
    let mut chunks = 0u64;
    let mut usage: Option<Value> = None;
    let mut timings: Option<Value> = None;
    let mut buf = String::new();
    let mut stream = resp.bytes_stream();
    while let Some(part) = stream.next().await {
        buf.push_str(&String::from_utf8_lossy(&part?));
        while let Some(pos) = buf.find('\n') {
            let line: String = buf.drain(..=pos).collect();
            let line = line.trim();
            let Some(data) = line.strip_prefix("data:") else { continue };
            let data = data.trim();
            if data == "[DONE]" {
                continue;
            }
            let Ok(v) = serde_json::from_str::<Value>(data) else { continue };
            let delta = &v["choices"][0]["delta"];
            let has_text = ["content", "reasoning_content", "reasoning"].iter().any(|k| delta[*k].as_str().is_some_and(|s| !s.is_empty()));
            if has_text {
                chunks += 1;
                first.get_or_insert_with(Instant::now);
            }
            if v["usage"].is_object() {
                usage = Some(v["usage"].clone());
            }
            if v["timings"].is_object() {
                timings = Some(v["timings"].clone());
            }
        }
    }
    let end = Instant::now();
    let first = first.ok_or_else(|| anyhow!("the model returned no text"))?;
    let completion = usage.as_ref().and_then(|u| u["completion_tokens"].as_u64()).unwrap_or(chunks);
    let decode_secs = (end - first).as_secs_f64().max(1e-3);
    let mut r = BenchResult {
        ttft_ms: (first - start).as_secs_f64() * 1000.0,
        total_ms: (end - start).as_secs_f64() * 1000.0,
        prompt_tokens: usage.as_ref().and_then(|u| u["prompt_tokens"].as_u64()),
        completion_tokens: completion,
        decode_tps: completion.saturating_sub(1) as f64 / decode_secs,
        prefill_tps: None,
        draft_acceptance: None,
    };
    if let Some(t) = timings {
        if let Some(v) = t["predicted_per_second"].as_f64() {
            r.decode_tps = v;
        }
        r.prefill_tps = t["prompt_per_second"].as_f64();
        if let (Some(n), Some(acc)) = (t["draft_n"].as_f64(), t["draft_n_accepted"].as_f64()) {
            if n > 0.0 {
                r.draft_acceptance = Some(acc / n);
            }
        }
    }
    if r.prefill_tps.is_none() {
        if let Some(pt) = r.prompt_tokens {
            r.prefill_tps = Some(pt as f64 / ((first - start).as_secs_f64().max(1e-3)));
        }
    }
    Ok(r)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TuneRequest {
    /// "speed" (fastest generation at the current context) or "context" (longest context that loads).
    #[serde(default = "default_goal")]
    pub goal: String,
    #[serde(default = "default_trials")]
    pub max_trials: usize,
    /// Starting parameters; defaults to the saved profile.
    #[serde(default)]
    pub base: Option<LoadParams>,
}

fn default_goal() -> String {
    "speed".into()
}
fn default_trials() -> usize {
    10
}

#[derive(Debug, Clone, Serialize)]
pub struct Trial {
    pub values: serde_json::Map<String, Value>,
    pub draft_model: Option<String>,
    pub ok: bool,
    pub error: Option<String>,
    pub est_memory_bytes: u64,
    pub load_secs: f64,
    pub bench: Option<BenchResult>,
}

/// Starts the model with `params` on a spare port, benchmarks it and stops it.
async fn run_trial(mgr: &Arc<Manager>, id: &str, params: &LoadParams, max_tokens: u32) -> Trial {
    let mut trial = Trial {
        values: params.values.clone().into_iter().collect(),
        draft_model: params.draft_model.clone(),
        ok: false,
        error: None,
        est_memory_bytes: 0,
        load_secs: 0.0,
        bench: None,
    };
    let cfg = mgr.config.read().await.clone();
    // Same admission as a load, under the same lock, so a load can't start beside a
    // trial that doesn't fit with it (and the other way round).
    let admitted = async {
        let _guard = mgr.load_lock.lock().await;
        let taken: Vec<u16> = mgr.instances.read().await.values().filter_map(|i| i.port).collect();
        let port = process::free_port(cfg.backend_port_start + 200, &taken).map_err(|e| (0, e))?;
        let (free, _) = mgr.unlisted_budget().await;
        let (spec, est, _) = mgr.plan_with_budget(id, params, port, free).await.map_err(|e| (0, e))?;
        let required = spec.required_bytes();
        if required > free {
            return Err((est, anyhow!("skipped: {}", crate::manager::unlisted_over_budget(required))));
        }
        let proc_ = process::spawn(&spec).map_err(|e| (est, e))?;
        Ok((spec, est, proc_, mgr.reserve(est), Instant::now()))
    }
    .await;
    let (spec, est, proc_, _reserved, started) = match admitted {
        Ok(x) => x,
        Err((est, e)) => {
            trial.est_memory_bytes = est;
            trial.error = Some(e.to_string());
            return trial;
        }
    };
    trial.est_memory_bytes = est;
    let port = spec.port;
    let ready = process::wait_ready(&mgr.http, &spec, &proc_, Duration::from_secs(cfg.load_timeout_secs)).await;
    trial.load_secs = started.elapsed().as_secs_f64();
    match ready {
        Err(e) => trial.error = Some(e.to_string()),
        Ok(()) => {
            let base = format!("http://127.0.0.1:{port}/v1");
            let model = process::upstream_model_name(&mgr.http, &base).await.unwrap_or_else(|| id.to_string());
            match bench(&mgr.http, &base, &model, max_tokens).await {
                Ok(b) => {
                    trial.ok = true;
                    trial.bench = Some(b);
                }
                Err(e) => trial.error = Some(e.to_string()),
            }
        }
    }
    proc_.stop(Duration::from_secs(15)).await;
    trial
}

fn score(t: &Trial) -> f64 {
    t.bench.as_ref().map(|b| b.decode_tps).unwrap_or(0.0)
}

fn describe(t: &Trial) -> String {
    let vals: Vec<String> = t.values.iter().map(|(k, v)| format!("{k}={v}")).collect();
    match (&t.bench, &t.error) {
        (Some(b), _) => format!("{} → {:.1} tok/s, first token {:.0} ms", vals.join(" "), b.decode_tps, b.ttft_ms),
        (_, Some(e)) => format!("{} → {}", vals.join(" "), e.lines().next().unwrap_or("")),
        _ => vals.join(" "),
    }
}

pub async fn autotune(mgr: Arc<Manager>, job: String, id: String, req: TuneRequest) -> Result<Value> {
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
    let mut trials: Vec<Trial> = Vec::new();

    let mut best = base.clone();
    mgr.job_progress(&job, format!("engine {}, goal {}", manifest.name, req.goal)).await;

    if req.goal == "context" {
        let p = manifest
            .params
            .iter()
            .find(|p| p.tune_role.as_deref() == Some("context"))
            .ok_or_else(|| anyhow!("{} has no context-length parameter to tune", manifest.name))?;
        let max_ctx = entry.gguf.as_ref().and_then(|g| g.context_length).unwrap_or(u64::MAX);
        let mut values: Vec<u64> = p.tune.iter().filter_map(Value::as_u64).filter(|v| *v <= max_ctx).collect();
        values.sort();
        let mut best_ok: Option<Trial> = None;
        for v in values.into_iter().take(req.max_trials) {
            let mut cand = base.clone();
            cand.values.insert(p.key.clone(), v.into());
            let t = run_trial(&mgr, &id, &cand, 32).await;
            mgr.job_progress(&job, describe(&t)).await;
            let ok = t.ok;
            if ok {
                best = cand;
                best_ok = Some(t.clone());
            }
            trials.push(t);
            if !ok {
                break;
            }
        }
        return Ok(json!({ "goal": "context", "best": best, "best_trial": best_ok, "trials": trials }));
    }

    // Speed: change one parameter at a time and keep whatever is faster.
    let base_trial = run_trial(&mgr, &id, &base, 256).await;
    mgr.job_progress(&job, format!("baseline: {}", describe(&base_trial))).await;
    if !base_trial.ok {
        let err = base_trial.error.clone().unwrap_or_default();
        trials.push(base_trial);
        bail!("the starting parameters don't load: {err}");
    }
    let mut best_score = score(&base_trial);
    let mut best_trial = base_trial.clone();
    trials.push(base_trial);

    'dims: for p in manifest.params.iter().filter(|p| !p.tune.is_empty() && p.tune_role.is_none()) {
        if p.needs_draft && !has_draft {
            continue;
        }
        for v in &p.tune {
            if trials.len() >= req.max_trials {
                break 'dims;
            }
            if best.values.get(&p.key) == Some(v) {
                continue;
            }
            let mut cand = best.clone();
            cand.values.insert(p.key.clone(), v.clone());
            let t = run_trial(&mgr, &id, &cand, 256).await;
            mgr.job_progress(&job, describe(&t)).await;
            let s = score(&t);
            if t.ok && s > best_score * 1.02 {
                best_score = s;
                best = cand;
                best_trial = t.clone();
            }
            trials.push(t);
        }
    }
    Ok(json!({ "goal": "speed", "best": best, "best_trial": best_trial, "trials": trials }))
}

/// Benchmarks a model that is already loaded.
pub async fn bench_loaded(mgr: &Arc<Manager>, id: &str) -> Result<BenchResult> {
    let inst = mgr.reserve_loaded(id).await?;
    mgr.wait_ready(&inst, Duration::from_secs(5)).await?;
    let model = inst.upstream_model.read().await.clone();
    bench(&mgr.http, &inst.base_url, &model, 256).await
}
