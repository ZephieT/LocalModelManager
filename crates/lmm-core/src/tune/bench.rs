//! One speed measurement: a fixed prompt sent a few times, and the median of the runs.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Result};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// One request.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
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

/// Several requests with the same settings. The top-level fields are the medians.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Measurement {
    #[serde(flatten)]
    pub median: BenchResult,
    #[serde(default)]
    pub runs: Vec<BenchResult>,
    /// Typical distance of a run from the median, as a share of it.
    #[serde(default)]
    pub decode_noise: f64,
    #[serde(default)]
    pub ttft_noise: f64,
    /// Most memory the engine and its child processes held while loading and answering.
    #[serde(default)]
    pub peak_memory_bytes: Option<u64>,
    /// Most dedicated GPU memory (Windows only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peak_vram_bytes: Option<u64>,
    /// Most Windows WDDM shared GPU memory (nonzero spillover when dedicated VRAM was exceeded).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peak_shared_vram_bytes: Option<u64>,
}

pub(crate) fn median(mut v: Vec<f64>) -> Option<f64> {
    v.retain(|x| x.is_finite());
    v.sort_by(f64::total_cmp);
    let n = v.len();
    match n {
        0 => None,
        _ if n % 2 == 1 => Some(v[n / 2]),
        _ => Some((v[n / 2 - 1] + v[n / 2]) / 2.0),
    }
}

/// Median distance from the median, as a share of it. One bad run out of three doesn't count.
fn noise(values: &[f64]) -> f64 {
    let Some(m) = median(values.to_vec()).filter(|m| *m > 0.0) else { return 0.0 };
    median(values.iter().map(|x| (x - m).abs()).collect()).unwrap_or(0.0) / m
}

impl Measurement {
    pub fn of(runs: Vec<BenchResult>) -> Self {
        let all = |f: fn(&BenchResult) -> Option<f64>| -> Vec<f64> { runs.iter().filter_map(f).collect() };
        let (tps, ttft) = (all(|r| Some(r.decode_tps)), all(|r| Some(r.ttft_ms)));
        Self {
            median: BenchResult {
                ttft_ms: median(ttft.clone()).unwrap_or(0.0),
                total_ms: median(all(|r| Some(r.total_ms))).unwrap_or(0.0),
                prompt_tokens: median(all(|r| r.prompt_tokens.map(|n| n as f64))).map(|n| n.round() as u64),
                completion_tokens: median(all(|r| Some(r.completion_tokens as f64))).unwrap_or(0.0).round() as u64,
                decode_tps: median(tps.clone()).unwrap_or(0.0),
                prefill_tps: median(all(|r| r.prefill_tps)),
                draft_acceptance: median(all(|r| r.draft_acceptance)),
            },
            decode_noise: noise(&tps),
            ttft_noise: noise(&ttft),
            runs,
            peak_memory_bytes: None,
            peak_vram_bytes: None,
            peak_shared_vram_bytes: None,
        }
    }
}

/// Two runs this close need no third one.
const AGREE_TPS: f64 = 0.03;
const AGREE_TTFT: f64 = 0.05;

fn agree(runs: &[BenchResult]) -> bool {
    let close = |f: fn(&BenchResult) -> f64, limit: f64| {
        let (lo, hi) = runs.iter().map(f).fold((f64::MAX, 0.0f64), |(lo, hi), x| (lo.min(x), hi.max(x)));
        hi - lo <= lo * limit
    };
    runs.len() >= 2 && close(|r| r.decode_tps, AGREE_TPS) && close(|r| r.ttft_ms, AGREE_TTFT)
}

/// Digits for the start of a prompt. Engines keep the last prompts in a cache, so a
/// repeated prompt would skip the prompt processing and show a first token time that
/// a new conversation never gets.
fn fresh() -> String {
    let mut b = [0u8; 4];
    let _ = getrandom::fill(&mut b);
    format!("{:010}", u32::from_le_bytes(b))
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

/// Measures up to `repeats` times, fewer when the first two runs agree. Starts with
/// a short warm-up (run 0) that isn't counted, because the first request after a load
/// also sets up the GPU.
pub async fn measure(
    http: &reqwest::Client,
    base_url: &str,
    api_key: Option<&str>,
    model: &str,
    max_tokens: u32,
    repeats: usize,
    progress: &super::Reporter,
) -> Result<Measurement> {
    progress.run(0).await;
    let _ = request(http, base_url, api_key, model, format!("{} Say hello.", fresh()), 8).await;
    let mut runs = Vec::new();
    for n in 1..=repeats.max(1) {
        progress.run(n).await;
        runs.push(request(http, base_url, api_key, model, format!("Session {}.\n{}", fresh(), bench_prompt()), max_tokens).await?);
        if agree(&runs) {
            break;
        }
    }
    Ok(Measurement::of(runs))
}

async fn request(
    http: &reqwest::Client,
    base_url: &str,
    api_key: Option<&str>,
    model: &str,
    prompt: String,
    max_tokens: u32,
) -> Result<BenchResult> {
    let body = json!({
        "model": model,
        "messages": [{"role": "user", "content": prompt}],
        "max_tokens": max_tokens,
        "temperature": 0,
        "stream": true,
        "stream_options": {"include_usage": true}
    });
    let mut req = http.post(format!("{base_url}/chat/completions")).json(&body).timeout(Duration::from_secs(600));
    if let Some(key) = api_key {
        req = req.bearer_auth(key);
    }
    let start = Instant::now();
    let resp = req.send().await?;
    if !resp.status().is_success() {
        let st = resp.status();
        let text = resp.text().await.unwrap_or_default();
        bail!("benchmark request failed ({st}): {}", text.chars().take(300).collect::<String>());
    }
    let mut first: Option<Instant> = None;
    let mut chunks = 0u64;
    let mut usage: Option<Value> = None;
    let mut timings: Option<Value> = None;
    let mut buf = Vec::new();
    let mut stream = resp.bytes_stream();
    while let Some(part) = stream.next().await {
        buf.extend_from_slice(&part?);
        while let Some(pos) = buf.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = buf.drain(..=pos).collect();
            let line = String::from_utf8_lossy(&line);
            let Some(data) = line.trim().strip_prefix("data:") else { continue };
            let Ok(v) = serde_json::from_str::<Value>(data.trim()) else { continue };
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

/// Samples an engine's memory once a second, in its own task so the sampling never
/// delays reading the answer. Stops when dropped.
pub(crate) struct PeakMemory {
    memory: Arc<AtomicU64>,
    vram: Arc<AtomicU64>,
    shared_vram: Arc<AtomicU64>,
    task: tokio::task::JoinHandle<()>,
}

impl PeakMemory {
    pub fn watch(pid: u32, mapped_files: Vec<std::path::PathBuf>) -> Self {
        let (memory, vram, shared_vram) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0)));
        let task = tokio::spawn({
            let (memory, vram, shared_vram) = (memory.clone(), vram.clone(), shared_vram.clone());
            async move {
                let mut sys = sysinfo::System::new();
                loop {
                    let files = mapped_files.clone();
                    let sampled = tokio::task::spawn_blocking(move || {
                        let s = crate::monitor::sample_process(&mut sys, pid, &files);
                        (sys, s)
                    });
                    let Ok((back, s)) = sampled.await else { return };
                    sys = back;
                    memory.fetch_max(s.memory_bytes, Ordering::Relaxed);
                    vram.fetch_max(s.vram_bytes.unwrap_or(0), Ordering::Relaxed);
                    shared_vram.fetch_max(s.shared_vram_bytes.unwrap_or(0), Ordering::Relaxed);
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            }
        });
        Self { memory, vram, shared_vram, task }
    }

    pub fn write_to(&self, m: &mut Measurement) {
        let some = |v: &AtomicU64| Some(v.load(Ordering::Relaxed)).filter(|n| *n > 0);
        m.peak_memory_bytes = some(&self.memory);
        m.peak_vram_bytes = some(&self.vram);
        m.peak_shared_vram_bytes = some(&self.shared_vram);
    }
}

impl Drop for PeakMemory {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(tps: f64, ttft: f64) -> BenchResult {
        BenchResult { decode_tps: tps, ttft_ms: ttft, completion_tokens: 256, ..Default::default() }
    }

    #[test]
    fn the_median_ignores_one_bad_run() {
        let m = Measurement::of(vec![run(50.0, 400.0), run(20.0, 2000.0), run(52.0, 410.0)]);
        assert_eq!((m.median.decode_tps, m.median.ttft_ms), (50.0, 410.0));
        assert_eq!(m.runs.len(), 3);
        assert!((m.decode_noise - 0.04).abs() < 1e-9, "{}", m.decode_noise);
        // Two runs: the middle between them.
        let m = Measurement::of(vec![run(50.0, 400.0), run(40.0, 500.0)]);
        assert_eq!((m.median.decode_tps, m.median.ttft_ms), (45.0, 450.0));
        assert_eq!(m.median.prefill_tps, None);
    }

    #[test]
    fn a_third_run_only_when_two_disagree() {
        assert!(!agree(&[run(50.0, 400.0)]));
        assert!(agree(&[run(50.0, 400.0), run(51.0, 410.0)]));
        assert!(!agree(&[run(50.0, 400.0), run(55.0, 400.0)]));
        assert!(!agree(&[run(50.0, 400.0), run(50.0, 500.0)]));
    }

    #[test]
    fn the_json_keeps_the_medians_at_the_top_level() {
        let v = serde_json::to_value(Measurement::of(vec![run(50.0, 400.0)])).unwrap();
        assert_eq!(v["decode_tps"], 50.0);
        assert_eq!(v["runs"][0]["ttft_ms"], 400.0);
        let back: Measurement = serde_json::from_value(v).unwrap();
        assert_eq!(back.median.decode_tps, 50.0);
    }

    #[test]
    fn every_prompt_starts_differently_with_the_same_length() {
        let (a, b) = (fresh(), fresh());
        assert_ne!(a, b);
        assert_eq!((a.len(), b.len()), (10, 10));
    }
}
