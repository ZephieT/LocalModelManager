//! Live monitoring of loaded models: per-request speed and token counts measured
//! in the gateway (so it works for every engine), and the engine process's memory
//! and CPU sampled in the background.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde_json::Value;

use crate::process::LogBuffer;
use crate::requests::{Caller, Entry, Kind, Pending, RequestLog};

pub(crate) mod vram;

/// Two seconds apart, so five minutes of history.
const SAMPLES: usize = 150;
/// Non-streaming bodies larger than this are passed through without reading the usage.
const MAX_BODY: usize = 8 << 20;
/// Sustained shared GPU memory threshold (Windows WDDM spillover warning).
const SPILL_MIN_SHARED: u64 = 1 << 30;
const SPILL_MIN_DEDICATED: u64 = 1 << 30;
/// The warning ends below this (768 MiB).
const SPILL_END_SHARED: u64 = 3 << 28;

pub fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// Estimated token breakdown of a request's prompt, without storing any prompt text.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct PromptAnatomy {
    /// Estimated tokens from system / developer instructions.
    pub system_tokens: u64,
    /// Estimated tokens from serialized tool / function schemas.
    pub tools_tokens: u64,
    /// Number of tool definitions attached to the request.
    pub tool_count: u32,
    /// Estimated tokens from user, assistant and tool conversation turns.
    pub history_tokens: u64,
    /// Number of messages, system and developer ones included.
    pub message_count: u32,
    /// Number of images attached to the request.
    pub image_count: u32,
}

impl PromptAnatomy {
    pub fn total(&self) -> u64 {
        self.system_tokens
            .saturating_add(self.tools_tokens)
            .saturating_add(self.history_tokens)
            .saturating_add(u64::from(self.message_count) * 4)
    }

    pub fn is_empty(&self) -> bool {
        self.system_tokens == 0
            && self.tools_tokens == 0
            && self.tool_count == 0
            && self.history_tokens == 0
            && self.message_count == 0
            && self.image_count == 0
    }
}

/// Actionable evidence-based diagnostic for the monitoring view.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Diagnostic {
    pub code: &'static str,
    /// "warn" or "info".
    pub severity: &'static str,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_count: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tools_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cached_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shared_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dedicated_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_pct: Option<u64>,
}

/// One request that went through the gateway to this model.
#[derive(Debug, Clone, Serialize, Default, PartialEq)]
pub struct RequestRecord {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub test_id: Option<String>,
    /// Unix time in milliseconds.
    pub started_ms: u64,
    /// Client-side style: "openai", "anthropic" or "ollama".
    pub api: String,
    pub path: String,
    pub stream: bool,
    /// HTTP status from the engine; 0 when the engine didn't answer.
    pub status: u16,
    /// Everything the model was given, including what the engine took from its cache.
    pub prompt_tokens: Option<u64>,
    /// The part of `prompt_tokens` that came from the engine's prompt cache, where it says so.
    pub cached_tokens: Option<u64>,
    pub completion_tokens: Option<u64>,
    /// True when the completion count was estimated from streamed chunks.
    pub approx_tokens: bool,
    /// The prompt token count is an estimate from the request text: the engine never
    /// said, usually because the client stopped the request before the end.
    #[serde(default)]
    pub approx_prompt: bool,
    /// Structural breakdown of the prompt (system, tools, history). No text is kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anatomy: Option<PromptAnatomy>,
    pub ttft_ms: Option<u64>,
    pub duration_ms: u64,
    pub prompt_tps: Option<f64>,
    /// Speed of generating alone. None when it can't be told apart from reading the prompt.
    pub gen_tps: Option<f64>,
    pub error: Option<String>,
    /// The client stopped the request (for example the stop button in a chat app).
    pub aborted: bool,
}

impl RequestRecord {
    /// "stopped" by the client, "failed" or "done".
    pub fn result(&self) -> &'static str {
        if self.aborted {
            "stopped"
        } else if self.error.is_some() || self.status >= 400 {
            "failed"
        } else {
            "done"
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Default)]
pub struct Totals {
    pub requests: u64,
    pub errors: u64,
    pub aborted: u64,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct ResourceSample {
    /// Unix time in milliseconds.
    pub t: u64,
    /// Memory the engine holds (with its child processes). See `process_memory`.
    pub memory_bytes: u64,
    /// Dedicated GPU memory only. None when shared with RAM or unavailable.
    pub vram_bytes: Option<u64>,
    /// Windows WDDM shared GPU memory (system RAM mapped for GPU spillover).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shared_vram_bytes: Option<u64>,
    /// Part of `memory_bytes` that is model files mapped into memory (llama.cpp does this
    /// by default). Activity Monitor counts these pages under Cached Files, not under the
    /// process, so its Memory column shows `memory_bytes - mapped_bytes`. 0 where unknown.
    #[serde(default)]
    pub mapped_bytes: u64,
    pub cpu_percent: f32,
    /// Cumulative I/O for the engine process. Only deltas within one instance are meaningful.
    #[serde(skip)]
    pub disk_read_bytes: u64,
}

#[derive(Default)]
struct Inner {
    /// The newest finished request. All of them are in the request log.
    last: Option<RequestRecord>,
    last_gen_tps: Option<f64>,
    totals: Totals,
    samples: VecDeque<ResourceSample>,
}

#[derive(Default)]
pub struct Monitor {
    inner: Mutex<Inner>,
    active: AtomicU64,
    /// Context length the running engine reports (0 = not asked yet, u64::MAX = it didn't say).
    engine_ctx: AtomicU64,
    /// Requests under way, oldest first.
    live: Mutex<Vec<Arc<LiveState>>>,
    live_seq: AtomicU64,
    /// Bytes of the mapped model files in memory now, and the most there have been.
    files_resident: AtomicU64,
    files_peak: AtomicU64,
    /// See `set_vram_free`.
    vram_free: AtomicU64,
    /// Where finished requests are recorded, and what is known about the model.
    source: Option<Source>,
}

struct Source {
    log: RequestLog,
    model_id: String,
    engine_id: String,
    engine_output: LogBuffer,
}

/// A request under way, updated as tokens stream through.
#[derive(Default)]
pub struct LiveState {
    pub id: u64,
    pub started_ms: u64,
    pub api: String,
    pub stream: bool,
    prompt_estimate: AtomicU64,
    anatomy: Mutex<Option<PromptAnatomy>>,
    tokens: AtomicU64,
    first_token_ms: AtomicU64,
    /// Engine log lines written before the request started (see `prompt_progress`).
    log_mark: AtomicU64,
    /// When the latest chunks arrived (ms), for the current speed.
    times: Mutex<VecDeque<u64>>,
}

/// A request under way, as the monitoring page shows it.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct LiveView {
    pub started_ms: u64,
    pub elapsed_ms: u64,
    pub api: String,
    pub stream: bool,
    /// "prompt" while the engine reads the prompt, "generating" once text streams.
    pub phase: &'static str,
    /// Rough prompt size from the request text.
    pub prompt_estimate: Option<u64>,
    /// Estimated prompt breakdown (system, tools, history).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub anatomy: Option<PromptAnatomy>,
    /// Streamed chunks so far (about one token each).
    pub tokens: u64,
    pub ttft_ms: Option<u64>,
    /// Average since the first token.
    pub gen_tps: Option<f64>,
    /// Over the last few seconds.
    pub current_tps: Option<f64>,
    /// Prompt tokens read so far and the total, from the engine's log (llama.cpp).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt_done: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt_total: Option<u64>,
}

impl LiveState {
    pub fn log_mark(&self) -> u64 {
        self.log_mark.load(Ordering::Relaxed)
    }

    pub fn view(&self, now: u64) -> LiveView {
        let tokens = self.tokens.load(Ordering::Relaxed);
        let first = self.first_token_ms.load(Ordering::Relaxed);
        let est = self.prompt_estimate.load(Ordering::Relaxed);
        let gen_tps = (first > 0 && tokens > 1 && now > first + 20).then(|| (tokens - 1) as f64 * 1000.0 / (now - first) as f64);
        let current_tps = {
            let t = self.times.lock().unwrap();
            // Chunks in the last five seconds, measured up to now (so a stall shows as slow).
            let recent: Vec<u64> = t.iter().copied().filter(|x| now.saturating_sub(*x) <= 5000).collect();
            match (recent.first(), recent.len()) {
                (Some(&t0), n) if n >= 2 && now > t0 + 200 => Some((n - 1) as f64 * 1000.0 / (now - t0) as f64),
                _ if first > 0 && now.saturating_sub(*t.back().unwrap_or(&now)) > 5000 => Some(0.0),
                _ => None,
            }
        };
        LiveView {
            started_ms: self.started_ms,
            elapsed_ms: now.saturating_sub(self.started_ms),
            api: self.api.clone(),
            stream: self.stream,
            phase: if first > 0 { "generating" } else { "prompt" },
            prompt_estimate: (est > 0).then_some(est),
            anatomy: self.anatomy.lock().unwrap().clone(),
            tokens,
            ttft_ms: (first > 0).then(|| first.saturating_sub(self.started_ms)),
            gen_tps,
            current_tps,
            prompt_done: None,
            prompt_total: None,
        }
    }
}

/// Prompt reading progress from llama.cpp's log, newest line first: `prompt processing,
/// n_tokens = 9216, progress = 0.89` (newer builds) or `prompt processing progress,
/// n_past = 2048, n_tokens = 2048, progress = 0.21` (older ones). Returns (done, total).
pub fn prompt_progress(lines: &[String]) -> Option<(u64, u64)> {
    fn num_after<'a>(l: &'a str, key: &str) -> Option<&'a str> {
        let i = l.find(key)? + key.len();
        let rest = l[i..].trim_start();
        let end = rest.find(|c: char| !(c.is_ascii_digit() || c == '.')).unwrap_or(rest.len());
        Some(&rest[..end])
    }
    let l = lines.iter().rev().find(|l| l.contains("prompt processing") && l.contains("progress ="))?;
    let progress: f64 = num_after(l, "progress =")?.parse().ok()?;
    let done: u64 = num_after(l, "n_past =").or_else(|| num_after(l, "n_tokens ="))?.parse().ok()?;
    if !(progress > 0.0 && progress <= 1.0) {
        return None;
    }
    let total = ((done as f64) / progress).round() as u64;
    Some((done, total.max(done)))
}

#[derive(Debug, Clone, Serialize)]
pub struct MonitorView {
    pub active: u64,
    pub totals: Totals,
    pub last: Option<RequestRecord>,
    /// Oldest first.
    pub resources: Vec<ResourceSample>,
}

impl Monitor {
    /// A monitor whose finished requests go to the request log under this model.
    pub fn recording(log: RequestLog, model_id: &str, engine_id: &str, engine_output: LogBuffer) -> Self {
        Self { source: Some(Source { log, model_id: model_id.into(), engine_id: engine_id.into(), engine_output }), ..Default::default() }
    }

    /// The context the engine reported, once it was asked: Some(None) means it didn't say.
    pub fn engine_context(&self) -> Option<Option<u64>> {
        match self.engine_ctx.load(Ordering::Relaxed) {
            0 => None,
            u64::MAX => Some(None),
            n => Some(Some(n)),
        }
    }
    pub fn set_engine_context(&self, n: Option<u64>) {
        self.engine_ctx.store(n.filter(|n| *n > 0 && *n < u64::MAX).unwrap_or(u64::MAX), Ordering::Relaxed);
    }

    pub fn begin(self: &Arc<Self>, api: &str, path: &str, stream: bool) -> Tracker {
        self.active.fetch_add(1, Ordering::Relaxed);
        let live = Arc::new(LiveState {
            id: self.live_seq.fetch_add(1, Ordering::Relaxed),
            started_ms: now_ms(),
            api: api.into(),
            stream,
            ..Default::default()
        });
        self.live.lock().unwrap().push(live.clone());
        Tracker {
            caller: crate::sharing::requester(),
            pending: self.source.as_ref().map(|s| s.log.pending()),
            visit: crate::sharing::VISIT
                .try_with(|visit| {
                    visit.lock().unwrap().result = "running";
                    visit.clone()
                })
                .ok(),
            live,
            mon: self.clone(),
            started: Instant::now(),
            first_token: None,
            rec: RequestRecord { started_ms: now_ms(), api: api.into(), path: path.into(), stream, ..Default::default() },
            chunks: 0,
            timing_prompt_tps: None,
            timing_gen_tps: None,
            prompt_estimate: 0,
            complete: false,
            done: false,
        }
    }

    pub fn active(&self) -> u64 {
        self.active.load(Ordering::Relaxed)
    }

    /// Requests under way, oldest first.
    pub fn live(&self) -> Vec<Arc<LiveState>> {
        self.live.lock().unwrap().clone()
    }

    /// How much of the mapped model files is in memory now (from the sampler).
    pub fn set_file_residency(&self, bytes: u64) {
        self.files_resident.store(bytes, Ordering::Relaxed);
        self.files_peak.fetch_max(bytes, Ordering::Relaxed);
    }

    /// Pages may have been read back already by the time mincore samples them.
    /// Also check for sustained reads by this engine during stalled generation.
    pub fn paged_out(&self) -> Option<(u64, u64)> {
        let peak = self.files_peak.load(Ordering::Relaxed);
        let now = self.files_resident.load(Ordering::Relaxed);
        if peak < 1 << 30 {
            return None;
        }
        if now < peak / 10 * 6 {
            return Some((now, peak));
        }
        let time = now_ms();
        let live = self.live();
        let inner = self.inner.lock().unwrap();
        let mut samples = inner.samples.iter().rev();
        let last = samples.next()?;
        let prev = samples.next()?;
        let before = samples.next()?;
        if time.saturating_sub(last.t) > 5000 {
            return None;
        }
        let heavy_reads = |a: &ResourceSample, b: &ResourceSample| {
            let ms = b.t.saturating_sub(a.t);
            ms > 0 && b.disk_read_bytes.saturating_sub(a.disk_read_bytes) as f64 * 1000.0 / ms as f64 >= (512u64 << 20) as f64
        };
        if !heavy_reads(before, prev) || !heavy_reads(prev, last) {
            return None;
        }
        let read_start = before.t;
        drop(inner);
        let stalled = live.iter().any(|l| {
            let first = l.first_token_ms.load(Ordering::Relaxed);
            first > 0 && first <= read_start && time.saturating_sub(first) >= 5000 && l.view(time).current_tps.unwrap_or(0.0) <= 1.0
        });
        stalled.then_some((now, peak))
    }

    pub fn last_gen_tps(&self) -> Option<f64> {
        self.inner.lock().unwrap().last_gen_tps
    }

    /// The newest memory sample, if one was taken since the model started.
    pub fn memory_bytes(&self) -> Option<u64> {
        self.inner.lock().unwrap().samples.back().map(|s| s.memory_bytes)
    }

    /// The newest dedicated VRAM sample (Windows), if available.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn vram_bytes(&self) -> Option<u64> {
        self.inner.lock().unwrap().samples.back().and_then(|s| s.vram_bytes)
    }

    /// Dedicated GPU memory nobody uses, 0 when unknown (from the sampler).
    pub fn set_vram_free(&self, bytes: u64) {
        self.vram_free.store(bytes, Ordering::Relaxed);
    }

    /// Windows WDDM shared GPU memory spillover: returns `(shared_bytes, dedicated_bytes)`
    /// once the engine holds 1 GiB in shared GPU memory in two samples in a row, until it
    /// falls clearly below that, so a value around the limit doesn't blink on and off.
    pub fn vram_spilled(&self) -> Option<(u64, u64)> {
        let time = now_ms();
        let inner = self.inner.lock().unwrap();
        let last = inner.samples.back()?;
        if time.saturating_sub(last.t) > 6000 {
            return None;
        }
        // What would still fit in dedicated memory didn't spill: it is host memory the
        // engine shares with the GPU on purpose, as with layers kept on the CPU.
        if last.shared_vram_bytes.unwrap_or(0) <= self.vram_free.load(Ordering::Relaxed) {
            return None;
        }
        let (mut spilled, mut streak) = (false, 0);
        for s in &inner.samples {
            let (shared, dedicated) = (s.shared_vram_bytes.unwrap_or(0), s.vram_bytes.unwrap_or(0));
            streak = if shared >= SPILL_MIN_SHARED && dedicated >= SPILL_MIN_DEDICATED { streak + 1 } else { 0 };
            spilled = streak >= 2 || spilled && shared >= SPILL_END_SHARED && dedicated >= SPILL_MIN_DEDICATED;
        }
        spilled.then(|| (last.shared_vram_bytes.unwrap_or(0), last.vram_bytes.unwrap_or(0)))
    }

    /// Newest sample's mapped-file part (see `ResourceSample::mapped_bytes`).
    pub fn mapped_bytes(&self) -> u64 {
        self.inner.lock().unwrap().samples.back().map(|s| s.mapped_bytes).unwrap_or(0)
    }

    pub fn push_sample(&self, s: ResourceSample) {
        let mut g = self.inner.lock().unwrap();
        if g.samples.len() >= SAMPLES {
            g.samples.pop_front();
        }
        g.samples.push_back(s);
    }

    fn record(&self, r: RequestRecord, caller: Caller) {
        let mut g = self.inner.lock().unwrap();
        g.totals.requests += 1;
        if r.error.is_some() || r.status >= 400 {
            g.totals.errors += 1;
        } else if r.aborted {
            g.totals.aborted += 1;
        }
        g.totals.prompt_tokens += r.prompt_tokens.unwrap_or(0);
        g.totals.completion_tokens += r.completion_tokens.unwrap_or(0);
        g.last_gen_tps = r.gen_tps.or(g.last_gen_tps);
        g.last = Some(r.clone());
        drop(g);
        if let Some(source) = &self.source {
            let kind = if r.test_id.is_some() { Kind::Test } else { Kind::Request };
            let mut entry = Entry::new(kind, r.test_id.clone(), &source.model_id, &source.engine_id, r);
            entry.caller = caller;
            source.log.add(entry);
        }
    }

    pub fn view(&self) -> MonitorView {
        let g = self.inner.lock().unwrap();
        MonitorView { active: self.active(), totals: g.totals, last: g.last.clone(), resources: g.samples.iter().copied().collect() }
    }
}

/// Follows one request. Recorded when finished, or when dropped (the client went away).
pub struct Tracker {
    caller: Caller,
    pending: Option<Pending>,
    visit: Option<crate::sharing::Visit>,
    live: Arc<LiveState>,
    mon: Arc<Monitor>,
    started: Instant,
    first_token: Option<Instant>,
    rec: RequestRecord,
    chunks: u64,
    timing_prompt_tps: Option<f64>,
    timing_gen_tps: Option<f64>,
    prompt_estimate: u64,
    /// The last event of a stream has come, so the answer is whole even if the client hangs up now.
    complete: bool,
    done: bool,
}

fn count_chars(s: &str, ascii: &mut u64, other: &mut u64) {
    for c in s.chars() {
        if c.is_ascii() {
            *ascii += 1;
        } else {
            *other += 1;
        }
    }
}

fn chars_to_tokens(ascii: u64, other: u64) -> u64 {
    ascii.div_ceil(4) + (other * 3).div_ceil(5)
}

fn walk_text_and_images(v: &Value, ascii: &mut u64, other: &mut u64, images: &mut u32) {
    match v {
        Value::String(s) => count_chars(s, ascii, other),
        Value::Array(a) => a.iter().for_each(|x| walk_text_and_images(x, ascii, other, images)),
        Value::Object(o) => {
            if matches!(o.get("type").and_then(Value::as_str), Some("image" | "image_url" | "input_image")) {
                *images = images.saturating_add(1);
                return;
            }
            if let Some(arr) = o.get("images").and_then(Value::as_array) {
                *images = images.saturating_add(arr.len() as u32);
            }
            let tool_use = o.get("type").and_then(Value::as_str) == Some("tool_use");
            for (k, x) in o {
                // The model reads a call's arguments as JSON, whatever their names.
                if k == "tool_calls" || (tool_use && k == "input") {
                    if let Ok(raw) = serde_json::to_string(x) {
                        count_chars(&raw, ascii, other);
                    }
                // Images and other base64 payloads aren't text.
                } else if matches!(
                    k.as_str(),
                    "text" | "content" | "prompt" | "system" | "input" | "messages" | "instructions" | "arguments" | "output"
                ) {
                    walk_text_and_images(x, ascii, other, images);
                }
            }
        }
        _ => {}
    }
}

/// Breaks down an incoming OpenAI / Responses / Anthropic / Ollama request into estimated
/// token buckets (system, tools, history) and counts, without retaining any text.
pub fn analyze_prompt(v: &Value) -> PromptAnatomy {
    let (mut sys_a, mut sys_o) = (0u64, 0u64);
    let (mut hist_a, mut hist_o) = (0u64, 0u64);
    let (mut tools_a, mut tools_o) = (0u64, 0u64);
    let mut tool_count = 0u32;
    let mut message_count = 0u32;
    let mut image_count = 0u32;

    for k in ["system", "instructions"] {
        if let Some(val) = v.get(k) {
            walk_text_and_images(val, &mut sys_a, &mut sys_o, &mut image_count);
        }
    }
    if let Some(val) = v.get("prompt") {
        walk_text_and_images(val, &mut hist_a, &mut hist_o, &mut image_count);
    }
    if let Some(arr) = v.get("images").and_then(Value::as_array) {
        image_count = image_count.saturating_add(arr.len() as u32);
    }
    for k in ["messages", "input"] {
        if let Some(val) = v.get(k) {
            match val {
                Value::Array(items) => {
                    for item in items {
                        let role = item.get("role").and_then(Value::as_str);
                        if matches!(role, Some("system" | "developer")) {
                            walk_text_and_images(item, &mut sys_a, &mut sys_o, &mut image_count);
                        } else {
                            walk_text_and_images(item, &mut hist_a, &mut hist_o, &mut image_count);
                        }
                        message_count = message_count.saturating_add(1);
                    }
                }
                _ => walk_text_and_images(val, &mut hist_a, &mut hist_o, &mut image_count),
            }
        }
    }
    for k in ["tools", "functions"] {
        if let Some(arr) = v.get(k).and_then(Value::as_array).filter(|a| !a.is_empty()) {
            tool_count = tool_count.saturating_add(arr.len() as u32);
            if let Ok(raw) = serde_json::to_string(arr) {
                count_chars(&raw, &mut tools_a, &mut tools_o);
            }
        }
    }
    PromptAnatomy {
        system_tokens: chars_to_tokens(sys_a, sys_o),
        tools_tokens: chars_to_tokens(tools_a, tools_o),
        tool_count,
        history_tokens: chars_to_tokens(hist_a, hist_o),
        message_count,
        image_count,
    }
}

/// A rough token count for a request's text (OpenAI chat or completion, the Responses
/// API, Anthropic Messages, Ollama): about four characters per token for ASCII, and
/// 0.6 per character for other scripts such as Chinese (what Qwen's and Gemma's
/// tokenizers give on ordinary Chinese text), plus a few per message. Only used when the
/// engine gives no count.
pub fn estimate_prompt_tokens(v: &Value) -> u64 {
    analyze_prompt(v).total()
}

/// Produces concise, evidence-based diagnostics for a loaded model from live VRAM spillover,
/// prompt anatomy, cache hit rates, and context utilization. `recent` may hold requests
/// from before `loaded_ms`: they ran with another context and an empty cache since, so
/// they say nothing about this load.
pub fn diagnose(
    vram_spilled: Option<(u64, u64)>,
    live: &[LiveView],
    recent: &[Entry],
    loaded_ms: u64,
    context_size: Option<u64>,
) -> Vec<Diagnostic> {
    // An embedding request holds many separate texts, not one prompt.
    let recent: Vec<&Entry> = recent.iter().filter(|e| e.record.started_ms >= loaded_ms && !e.record.path.contains("/embed")).collect();
    let mut out = Vec::new();
    const GIB: f64 = (1u64 << 30) as f64;
    if let Some((shared, dedicated)) = vram_spilled {
        out.push(Diagnostic {
            code: "vram_spilled",
            severity: "warn",
            message: format!(
                "{:.1} GiB spilled into Windows shared GPU memory (dedicated {:.1} GiB). Inference may slow sharply.",
                shared as f64 / GIB,
                dedicated as f64 / GIB
            ),
            tool_count: None,
            tools_tokens: None,
            prompt_tokens: None,
            cached_tokens: None,
            shared_bytes: Some(shared),
            dedicated_bytes: Some(dedicated),
            context_pct: None,
        });
    }

    // Prefer the active request's anatomy; otherwise inspect the most recent request.
    let active_anatomy = live.iter().rev().find_map(|l| {
        let a = l.anatomy.as_ref()?;
        Some((a, l.prompt_total.or(l.prompt_estimate).unwrap_or_else(|| a.total())))
    });
    let latest_anatomy = active_anatomy.or_else(|| {
        let r = &recent.first()?.record;
        let a = r.anatomy.as_ref()?;
        Some((a, r.prompt_tokens.unwrap_or_else(|| a.total())))
    });
    if let Some((a, total)) = latest_anatomy {
        let heavy = a.tools_tokens >= 8_000 || (a.tools_tokens >= 4_000 && total >= 8_000 && a.tools_tokens * 100 >= total * 40);
        if heavy {
            out.push(Diagnostic {
                code: "heavy_tools",
                severity: "warn",
                message: format!(
                    "Request carries {} tool definitions (~{} tokens). Large tool schemas slow prompt reading and consume KV cache.",
                    a.tool_count, a.tools_tokens
                ),
                tool_count: Some(a.tool_count),
                tools_tokens: Some(a.tools_tokens),
                prompt_tokens: Some(total),
                cached_tokens: None,
                shared_bytes: None,
                dedicated_bytes: None,
                context_pct: None,
            });
        }
    }

    // Detect repeated large prompts with near-zero prompt cache hits.
    let mut done_reqs = recent.iter().filter(|e| e.record.result() == "done" && e.record.prompt_tokens.is_some());
    let latest = done_reqs.next();
    // Another device or client has prompts of its own.
    let prev = latest.and_then(|l| done_reqs.find(|e| e.caller == l.caller && e.record.api == l.record.api && e.kind == l.kind));
    if let (Some(latest), Some(prev)) = (latest.map(|e| &e.record), prev.map(|e| &e.record)) {
        let p = latest.prompt_tokens.unwrap_or(0);
        let prev_p = prev.prompt_tokens.unwrap_or(0);
        let gap_ms = latest.started_ms.saturating_sub(prev.started_ms);
        if p >= 8_000 && prev_p >= 8_000 && gap_ms <= 30 * 60 * 1000 {
            if let Some(cached) = latest.cached_tokens {
                if cached * 10 < p {
                    out.push(Diagnostic {
                        code: "cache_miss",
                        severity: "info",
                        message: format!(
                            "Large prompt ({p} tokens) had only {cached} cached tokens. Check whether the client changes system prompts or tool order between turns."
                        ),
                        tool_count: None,
                        tools_tokens: None,
                        prompt_tokens: Some(p),
                        cached_tokens: Some(cached),
                        shared_bytes: None,
                        dedicated_bytes: None,
                        context_pct: None,
                    });
                }
            }
        }
    }

    if let Some(ctx) = context_size.filter(|&c| c > 0) {
        let used = live
            .iter()
            .rev()
            .find_map(|l| l.prompt_total.or(l.prompt_estimate).map(|p| p.saturating_add(l.tokens)))
            .or_else(|| recent.first().map(|e| e.record.prompt_tokens.unwrap_or(0).saturating_add(e.record.completion_tokens.unwrap_or(0))))
            .unwrap_or(0);
        let pct = used.saturating_mul(100) / ctx;
        if pct >= 85 {
            out.push(Diagnostic {
                code: "context_near_full",
                severity: "warn",
                message: format!(
                    "Context is {pct}% full ({used} / {ctx} tokens). Start a new chat or compact history to avoid truncation."
                ),
                tool_count: None,
                tools_tokens: None,
                prompt_tokens: Some(used),
                cached_tokens: None,
                shared_bytes: None,
                dedicated_bytes: None,
                context_pct: Some(pct.min(100)),
            });
        }
    }
    out
}

impl Tracker {
    /// Keeps a rough prompt token count and structural breakdown from the request.
    pub fn estimate_prompt(&mut self, request: &Value) {
        let anatomy = analyze_prompt(request);
        self.prompt_estimate = anatomy.total();
        self.live.prompt_estimate.store(self.prompt_estimate, Ordering::Relaxed);
        if !anatomy.is_empty() {
            *self.live.anatomy.lock().unwrap() = Some(anatomy.clone());
            self.rec.anatomy = Some(anatomy);
        }
    }

    /// Engine log lines written so far, so progress lines from before this request are skipped.
    pub fn set_log_mark(&self, n: u64) {
        self.live.log_mark.store(n, Ordering::Relaxed);
    }

    pub fn set_status(&mut self, status: u16) {
        self.rec.status = status;
    }

    pub fn status(&self) -> u16 {
        self.rec.status
    }

    /// A streamed piece of generated text (about one token).
    pub fn token_chunk(&mut self) {
        let t = now_ms();
        if self.first_token.is_none() {
            self.first_token = Some(Instant::now());
            self.live.first_token_ms.store(t, Ordering::Relaxed);
        }
        self.chunks += 1;
        self.live.tokens.store(self.chunks, Ordering::Relaxed);
        let mut q = self.live.times.lock().unwrap();
        if q.len() >= 256 {
            q.pop_front();
        }
        q.push_back(t);
    }

    /// Reads token counts and engine timings from one JSON object: an OpenAI response
    /// or stream chunk, an Anthropic response or event, or llama.cpp's `timings`.
    pub fn observe(&mut self, v: &Value) {
        if crate::server::engine_error(v) {
            self.fail("inference request failed");
            return;
        }
        if matches!(v["type"].as_str(), Some("message_stop" | "response.completed")) {
            self.complete();
        }
        // OpenAI and llama.cpp put usage at the top, Anthropic in message_start's message,
        // the Responses API (Open WebUI) in response.completed's response.
        let u = if v["usage"].is_object() {
            &v["usage"]
        } else if v["message"]["usage"].is_object() {
            &v["message"]["usage"]
        } else if v["response"]["usage"].is_object() {
            &v["response"]["usage"]
        } else {
            &Value::Null
        };
        if let Some(n) = u["prompt_tokens"].as_u64().or(u["input_tokens"].as_u64()) {
            // Anthropic's message_delta repeats input_tokens as 0 on some servers.
            // A later count without cache figures would undo one that had them.
            let known =
                self.rec.cached_tokens.is_some_and(|c| c > 0) && u["cache_read_input_tokens"].is_null() && !u["input_tokens"].is_null();
            if (n > 0 && !known) || self.rec.prompt_tokens.is_none() {
                // Anthropic counts what came from (or went into) the cache beside
                // input_tokens; OpenAI's prompt_tokens already include it.
                let read = u["cache_read_input_tokens"].as_u64();
                let created = u["cache_creation_input_tokens"].as_u64().unwrap_or(0);
                self.rec.prompt_tokens = Some(n.saturating_add(read.unwrap_or(0)).saturating_add(created));
                self.rec.cached_tokens = read
                    .or(u["prompt_tokens_details"]["cached_tokens"].as_u64())
                    .or(u["input_tokens_details"]["cached_tokens"].as_u64())
                    .or(self.rec.cached_tokens);
            }
        }
        if let Some(n) = u["completion_tokens"].as_u64().or(u["output_tokens"].as_u64()) {
            self.rec.completion_tokens = Some(n);
        }
        let t = if v["timings"].is_object() { &v["timings"] } else { &v["response"]["timings"] };
        if t.is_object() {
            if let (Some(n), None) = (t["prompt_n"].as_u64(), self.rec.prompt_tokens) {
                // prompt_n is what had to be read; the cached part is counted apart.
                self.rec.cached_tokens = t["cache_n"].as_u64();
                self.rec.prompt_tokens = Some(n.saturating_add(self.rec.cached_tokens.unwrap_or(0)));
            }
            if let Some(n) = t["predicted_n"].as_u64() {
                self.rec.completion_tokens.get_or_insert(n);
            }
            self.timing_prompt_tps = t["prompt_per_second"].as_f64().filter(|x| x.is_finite() && *x > 0.0);
            self.timing_gen_tps = t["predicted_per_second"].as_f64().filter(|x| x.is_finite() && *x > 0.0);
        }
        // Text in a stream chunk counts as a token for speed when no usage comes.
        let ch = &v["choices"][0];
        let has_text = |d: &Value| {
            ["content", "reasoning_content", "reasoning"].iter().any(|k| d[k].as_str().is_some_and(|s| !s.is_empty()))
                || d["tool_calls"].is_array()
        };
        // Responses API stream: response.output_text.delta, response.reasoning_text.delta,
        // response.reasoning_summary_text.delta, response.function_call_arguments.delta.
        let responses_delta = v["type"].as_str().is_some_and(|t| t.starts_with("response.") && t.ends_with(".delta"))
            && v["delta"].as_str().is_some_and(|d| !d.is_empty());
        if has_text(&ch["delta"]) || v["type"] == "content_block_delta" || responses_delta {
            self.token_chunk();
        }
    }

    pub(crate) fn mark_test(&mut self, id: String) {
        self.rec.test_id = Some(id);
    }

    pub fn fail(&mut self, msg: impl Into<String>) {
        self.rec.error = Some(msg.into());
    }

    /// The stream's last event went through.
    pub fn complete(&mut self) {
        self.complete = true;
    }

    pub fn finish(mut self) {
        self.close();
    }

    fn close(&mut self) {
        if self.done {
            return;
        }
        self.done = true;
        self.mon.active.fetch_sub(1, Ordering::Relaxed);
        let id = self.live.id;
        self.mon.live.lock().unwrap().retain(|l| l.id != id);
        let end = Instant::now();
        let mut r = std::mem::take(&mut self.rec);
        r.duration_ms = end.duration_since(self.started).as_millis() as u64;
        if r.completion_tokens.is_none() && self.chunks > 0 {
            r.completion_tokens = Some(self.chunks);
            r.approx_tokens = true;
        }
        if r.prompt_tokens.is_none() && self.prompt_estimate > 0 && (200..400).contains(&r.status) {
            r.prompt_tokens = Some(self.prompt_estimate);
            r.approx_prompt = true;
        }
        let ttft = self.first_token.map(|f| f.duration_since(self.started));
        r.ttft_ms = ttft.map(|d| d.as_millis() as u64);
        r.gen_tps = self.timing_gen_tps.or_else(|| {
            // An untimed JSON reply includes prefill. Only a stream gives us
            // the first token needed to isolate generation time.
            let span = end.duration_since(self.first_token?);
            let n = r.completion_tokens? as f64 - 1.0;
            (n >= 1.0 && span > Duration::from_millis(20)).then_some(n / span.as_secs_f64())
        });
        r.prompt_tps = self.timing_prompt_tps.or_else(|| {
            // Cached tokens take no time to read.
            let n = r.prompt_tokens?.saturating_sub(r.cached_tokens.unwrap_or(0)) as f64;
            let t = ttft?.as_secs_f64();
            (n > 0.0 && t > 0.01).then_some(n / t)
        });
        if r.status == 0 && r.error.is_none() && !r.aborted {
            r.error = Some("engine did not answer".into());
        }
        if let Some(visit) = &self.visit {
            visit.lock().unwrap().result = r.result();
        }
        // Counting tokens isn't inference: Claude Code asks before every message.
        if r.path.ends_with("/count_tokens") {
            return;
        }
        let caller = std::mem::take(&mut self.caller);
        let pending = self.pending.take();
        // llama.cpp leaves its timings out of whole Anthropic and Responses replies but logs them.
        let mon = self.mon.clone();
        let mark = self.live.log_mark();
        if !r.stream && r.gen_tps.is_none() && r.result() == "done" && r.completion_tokens.is_some_and(|n| n > 1) {
            if let Some(output) = mon.source.as_ref().map(|s| s.engine_output.clone()) {
                let (lines, _) = output.since(mark);
                // The line may still be on its way through the pipe.
                let late = lines.iter().any(|l| l.starts_with("slot ")) && logged_speed(&lines, r.completion_tokens).is_none();
                if let (true, Ok(runtime)) = (late, tokio::runtime::Handle::try_current()) {
                    runtime.spawn(async move {
                        for _ in 0..20 {
                            tokio::time::sleep(Duration::from_millis(25)).await;
                            if logged_speed(&output.since(mark).0, r.completion_tokens).is_some() {
                                break;
                            }
                        }
                        r.use_logged_speed(&output.since(mark).0);
                        mon.record(r, caller);
                        drop(pending);
                    });
                    return;
                }
                r.use_logged_speed(&lines);
            }
        }
        mon.record(r, caller);
        drop(pending);
    }
}

impl RequestRecord {
    fn use_logged_speed(&mut self, lines: &[String]) {
        if let Some((prompt, gen)) = logged_speed(lines, self.completion_tokens) {
            self.gen_tps = Some(gen);
            self.prompt_tps = self.prompt_tps.or(prompt);
        }
    }
}

/// Reading and generating speed of a finished request from llama.cpp's log:
/// `prompt eval time = 812.10 ms / 400 tokens ( 2.03 ms per token, 492.55 tokens per second)`,
/// then `eval time = …` for the answer. With several requests at once, only the one that
/// generated `tokens` counts.
fn logged_speed(lines: &[String], tokens: Option<u64>) -> Option<(Option<f64>, f64)> {
    let parse = |l: &str| -> Option<(u64, f64)> {
        let (_, counted) = l.split_once(" ms /")?;
        let n = counted.split_whitespace().next()?.parse().ok()?;
        let speed = counted.rsplit_once("tokens per second")?.0.rsplit([',', ' ']).find(|w| !w.is_empty())?.parse().ok()?;
        Some((n, speed))
    };
    let mut found = lines.iter().enumerate().filter(|(_, l)| {
        l.contains("eval time =")
            && !l.contains("prompt eval time =")
            && parse(l).is_some_and(|(n, speed)| Some(n) == tokens && speed > 0.0)
    });
    let (i, _) = found.next()?;
    // Two requests of the same length at once: no telling which line is whose.
    if found.next().is_some() {
        return None;
    }
    let (_, gen) = parse(&lines[i])?;
    // The lines of one request come together, the prompt's first.
    let prompt = i.checked_sub(1).map(|p| &lines[p]).filter(|l| l.contains("prompt eval time =")).and_then(|l| parse(l));
    Some((prompt.map(|(_, speed)| speed).filter(|s| *s > 0.0), gen))
}

impl Drop for Tracker {
    /// Dropped without `finish`: the client went away before the answer ended.
    fn drop(&mut self) {
        if !self.done && !self.complete && self.rec.error.is_none() && self.rec.status < 400 {
            self.rec.aborted = true;
        }
        self.close();
    }
}

/// Reads a response body as it passes: server-sent events line by line, or a whole
/// JSON body at the end.
pub struct BodyTap {
    sse: bool,
    buf: Vec<u8>,
    overflow: bool,
}

impl BodyTap {
    pub fn new(content_type: &str) -> Self {
        Self { sse: content_type.contains("event-stream"), buf: Vec::new(), overflow: false }
    }

    pub fn feed(&mut self, chunk: &[u8], t: &mut Tracker) {
        if self.overflow {
            return;
        }
        self.buf.extend_from_slice(chunk);
        if self.sse {
            while let Some(pos) = self.buf.iter().position(|&b| b == b'\n') {
                let line: Vec<u8> = self.buf.drain(..=pos).collect();
                let line = String::from_utf8_lossy(&line);
                if let Some(data) = line.trim().strip_prefix("data:") {
                    if data.trim() == "[DONE]" {
                        t.complete();
                    } else if let Ok(v) = serde_json::from_str::<Value>(data.trim()) {
                        t.observe(&v);
                    }
                }
            }
        } else if self.buf.len() > MAX_BODY {
            self.overflow = true;
            self.buf = Vec::new();
        }
    }

    pub fn end(self, t: &mut Tracker) {
        if self.sse || self.overflow {
            return;
        }
        let parsed = serde_json::from_slice::<Value>(&self.buf).ok();
        if t.status() >= 400 {
            t.fail(error_text(parsed.as_ref(), &self.buf));
        } else if let Some(v) = parsed {
            t.observe(&v);
        }
    }
}

/// A short error message from an engine's error body.
pub fn error_text(v: Option<&Value>, raw: &[u8]) -> String {
    let msg = v.and_then(|v| v["error"]["message"].as_str().or(v["error"].as_str()).or(v["message"].as_str()).map(str::to_string));
    let msg = msg.unwrap_or_else(|| String::from_utf8_lossy(raw).trim().to_string());
    let msg = if msg.is_empty() { "engine returned an error".to_string() } else { msg };
    msg.chars().take(300).collect()
}

/// Memory, dedicated GPU memory and CPU of the processes the app started (with their child processes),
/// sampled every two seconds while any model is loaded.
pub async fn sampler(mgr: Arc<crate::Manager>) {
    let mut sys = sysinfo::System::new();
    let kind = sysinfo::ProcessRefreshKind::nothing().with_memory().with_cpu().with_disk_usage();
    loop {
        tokio::time::sleep(Duration::from_secs(2)).await;
        let targets: Vec<(u32, Arc<Monitor>, Vec<std::path::PathBuf>)> = mgr
            .instances
            .read()
            .await
            .values()
            .filter_map(|i| i.proc_.as_ref().and_then(|p| p.pid).map(|pid| (pid, i.monitor.clone(), i.mapped_files.clone())))
            .collect();
        if targets.is_empty() {
            continue;
        }
        sys.refresh_processes_specifics(sysinfo::ProcessesToUpdate::All, true, kind);
        let t = now_ms();
        #[cfg(windows)]
        let gpu = tokio::task::spawn_blocking(vram::by_pid).await.unwrap_or_default();
        #[cfg(not(windows))]
        let gpu = HashMap::new();
        let vram_free = mgr.hardware.gpu.as_ref().map_or(0, |g| vram::free(&gpu, g.budget_bytes()));
        for (pid, mon, files) in targets {
            mon.set_vram_free(vram_free);
            let mut usage = tree_usage(&sys, pid, t, &gpu);
            // A mapped model file's pages may be in memory without showing in the process's
            // resident size (on Apple Silicon the GPU reads them directly), so ask the
            // system which pages of the file are in memory and count those instead.
            if !files.is_empty() {
                let sample = tokio::task::spawn_blocking(move || files.iter().map(|f| file_bytes_in_memory(f)).sum::<Option<u64>>()).await;
                if let Ok(Some(in_memory)) = sample {
                    mon.set_file_residency(in_memory);
                    if in_memory > usage.mapped_bytes {
                        usage.memory_bytes += in_memory - usage.mapped_bytes;
                        usage.mapped_bytes = in_memory;
                    }
                }
            }
            mon.push_sample(usage);
        }
    }
}

/// One sample of an engine outside the model list (a tuning trial), counted the same
/// way as the monitor's. Blocks while it reads the process list.
pub(crate) fn sample_process(sys: &mut sysinfo::System, pid: u32, mapped_files: &[std::path::PathBuf]) -> ResourceSample {
    let kind = sysinfo::ProcessRefreshKind::nothing().with_memory();
    sys.refresh_processes_specifics(sysinfo::ProcessesToUpdate::All, true, kind);
    #[cfg(windows)]
    let gpu = vram::by_pid();
    #[cfg(not(windows))]
    let gpu = HashMap::new();
    let mut usage = tree_usage(sys, pid, now_ms(), &gpu);
    let in_memory = mapped_files.iter().map(|f| file_bytes_in_memory(f)).sum::<Option<u64>>().unwrap_or(0);
    if in_memory > usage.mapped_bytes {
        usage.memory_bytes += in_memory - usage.mapped_bytes;
        usage.mapped_bytes = in_memory;
    }
    usage
}

/// Use the same process tree for RAM, dedicated/shared GPU memory and CPU.
fn tree_usage(sys: &sysinfo::System, root: u32, t: u64, gpu: &HashMap<u32, vram::GpuMemory>) -> ResourceSample {
    let procs = sys.processes();
    let mut usage = ResourceSample {
        t,
        memory_bytes: 0,
        vram_bytes: None,
        shared_vram_bytes: None,
        mapped_bytes: 0,
        cpu_percent: 0.0,
        disk_read_bytes: sys.process(sysinfo::Pid::from_u32(root)).map_or(0, |p| p.disk_usage().total_read_bytes),
    };
    for p in procs.values() {
        let mut cur = Some(p.pid());
        let mut depth = 0;
        while let Some(pid) = cur {
            if pid.as_u32() == root {
                let id = p.pid().as_u32();
                let (memory, mapped) = process_memory(id, p.memory());
                usage.memory_bytes += memory;
                usage.mapped_bytes += mapped;
                usage.cpu_percent += p.cpu_usage();
                if let Some(mem) = gpu.get(&id) {
                    *usage.vram_bytes.get_or_insert(0) += mem.dedicated;
                    *usage.shared_vram_bytes.get_or_insert(0) += mem.shared;
                }
                break;
            }
            depth += 1;
            if depth > 16 {
                break;
            }
            cur = procs.get(&pid).and_then(|x| x.parent());
        }
    }
    usage
}

/// Physical memory one process holds, and how much of it is mapped files.
///
/// macOS: the memory footprint is what Activity Monitor shows as Memory (it includes GPU
/// buffers). Model files that llama.cpp maps into memory are resident but not in the
/// footprint, so the total is the larger of the two and the difference is the mapped part.
#[cfg(target_os = "macos")]
pub(crate) fn process_memory(pid: u32, resident: u64) -> (u64, u64) {
    let mut info: libc::rusage_info_v2 = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::proc_pid_rusage(pid as libc::c_int, libc::RUSAGE_INFO_V2, &mut info as *mut _ as *mut libc::rusage_info_t) };
    if rc == 0 {
        let fp = info.ri_phys_footprint;
        let rs = info.ri_resident_size;
        (fp.max(rs), rs.saturating_sub(fp))
    } else {
        (resident, 0)
    }
}

/// Linux: the resident size, with the file-backed part from /proc/<pid>/status.
#[cfg(target_os = "linux")]
pub(crate) fn process_memory(pid: u32, resident: u64) -> (u64, u64) {
    let file = std::fs::read_to_string(format!("/proc/{pid}/status")).ok().and_then(|s| rss_file_kib(&s)).unwrap_or(0) * 1024;
    (resident, file.min(resident))
}

#[cfg(any(target_os = "linux", test))]
fn rss_file_kib(status: &str) -> Option<u64> {
    status.lines().find_map(|l| l.strip_prefix("RssFile:")).and_then(|v| v.split_whitespace().next()?.parse().ok())
}

/// How much of a file is in memory (the system's file cache), from mincore(2) on a
/// read-only mapping. Nothing is read from the file.
#[cfg(unix)]
pub fn file_bytes_in_memory(path: &std::path::Path) -> Option<u64> {
    use std::os::unix::io::AsRawFd;
    let f = std::fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    if len == 0 {
        return Some(0);
    }
    let page = match unsafe { libc::sysconf(libc::_SC_PAGESIZE) } {
        n if n > 0 => n as u64,
        _ => 4096,
    };
    let size = usize::try_from(len).ok()?;
    let ptr = unsafe { libc::mmap(std::ptr::null_mut(), size, libc::PROT_READ, libc::MAP_SHARED, f.as_raw_fd(), 0) };
    if ptr == libc::MAP_FAILED {
        return None;
    }
    let mut vec = vec![0u8; len.div_ceil(page) as usize];
    let rc = unsafe { libc::mincore(ptr, size, vec.as_mut_ptr() as *mut _) };
    unsafe { libc::munmap(ptr, size) };
    if rc != 0 {
        return None;
    }
    let pages = vec.iter().filter(|b| **b & 1 != 0).count() as u64;
    Some((pages * page).min(len))
}

#[cfg(not(unix))]
pub fn file_bytes_in_memory(_path: &std::path::Path) -> Option<u64> {
    None
}

/// Windows: the working set; the mapped part isn't split out.
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub(crate) fn process_memory(_pid: u32, resident: u64) -> (u64, u64) {
    (resident, 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reads_prompt_progress_from_llamacpp_logs() {
        let new = vec![
            "slot print_timing: id  0 | task 0 | prompt processing, n_tokens =   9216, progress = 0.89, t = 7.50 s".to_string(),
            "slot print_timing: id  0 | task 0 | prompt processing, n_tokens =  10188, progress = 0.98, t = 10.16 s".to_string(),
        ];
        assert_eq!(prompt_progress(&new), Some((10188, 10396)));
        let old =
            vec!["slot update_slots: id  0 | task 0 | prompt processing progress, n_past = 2048, n_tokens = 2048, progress = 0.25"
                .to_string()];
        assert_eq!(prompt_progress(&old), Some((2048, 8192)));
        assert_eq!(prompt_progress(&["srv  log_server_r: request: POST".to_string()]), None);
    }

    #[test]
    fn live_requests_show_while_running_and_leave_when_done() {
        let mon = Arc::new(Monitor::default());
        let mut t = mon.begin("openai", "/v1/chat/completions", true);
        t.estimate_prompt(&json!({"messages": [{"role": "user", "content": "hello there"}]}));
        let l = mon.live();
        assert_eq!(l.len(), 1);
        let v = l[0].view(now_ms());
        assert_eq!(v.phase, "prompt");
        assert!(v.prompt_estimate.unwrap() > 0);
        for _ in 0..5 {
            t.token_chunk();
            std::thread::sleep(Duration::from_millis(10));
        }
        let v = mon.live()[0].view(now_ms() + 300);
        assert_eq!(v.phase, "generating");
        assert_eq!(v.tokens, 5);
        assert!(v.gen_tps.unwrap() > 0.0 && v.current_tps.unwrap() > 0.0);
        // No token for over five seconds: the current speed reads 0.
        assert_eq!(mon.live()[0].view(now_ms() + 6000).current_tps, Some(0.0));
        t.set_status(200);
        t.finish();
        assert!(mon.live().is_empty());
    }

    #[test]
    fn slow_generation_with_sustained_reads_warns_even_when_most_pages_are_resident() {
        let mon = Arc::new(Monitor::default());
        mon.set_file_residency(15 << 30);
        mon.set_file_residency(13 << 30);
        let mut t = mon.begin("openai", "/v1/responses", true);
        let now = now_ms();
        for i in 0..3 {
            mon.push_sample(ResourceSample {
                t: now - 4000 + i * 2000,
                disk_read_bytes: i * (6 << 30),
                memory_bytes: 15 << 30,
                vram_bytes: None,
                shared_vram_bytes: None,
                mapped_bytes: 13 << 30,
                cpu_percent: 0.0,
            });
        }
        // Prompt prefill and the first token are not a stall.
        assert_eq!(mon.paged_out(), None);
        t.token_chunk();
        assert_eq!(mon.paged_out(), None);
        t.live.first_token_ms.store(now - 6000, Ordering::Relaxed);
        assert_eq!(mon.paged_out(), Some((13 << 30, 15 << 30)));
        t.finish();
        assert_eq!(mon.paged_out(), None);
    }

    #[test]
    fn paged_out_after_most_of_the_file_left_memory() {
        let mon = Monitor::default();
        mon.set_file_residency(15 << 30);
        assert_eq!(mon.paged_out(), None);
        mon.set_file_residency(12 << 30);
        assert_eq!(mon.paged_out(), None);
        mon.set_file_residency(2 << 30);
        assert_eq!(mon.paged_out(), Some((2 << 30, 15 << 30)));
    }

    #[cfg(unix)]
    #[test]
    fn counts_file_pages_in_memory() {
        let dir = std::env::temp_dir().join(format!("lmm-mincore-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("m.gguf");
        std::fs::write(&p, vec![7u8; 256 * 1024]).unwrap();
        // Just written, so in the file cache.
        let n = file_bytes_in_memory(&p).unwrap();
        assert!(n > 0 && n <= 256 * 1024, "{n}");
        assert_eq!(file_bytes_in_memory(&dir.join("missing.gguf")), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn reads_file_backed_rss() {
        let st = "Name:\tllama-server\nVmRSS:\t 15000000 kB\nRssAnon:\t  1100000 kB\nRssFile:\t 13900000 kB\n";
        assert_eq!(rss_file_kib(st), Some(13_900_000));
        assert_eq!(rss_file_kib("Name: x"), None);
    }

    #[test]
    fn openai_stream_counts_chunks_and_reads_usage() {
        let mon = Arc::new(Monitor::default());
        let mut t = mon.begin("openai", "/v1/chat/completions", true);
        assert_eq!(mon.active(), 1);
        t.set_status(200);
        let mut tap = BodyTap::new("text/event-stream");
        let body = "data: {\"choices\":[{\"delta\":{\"role\":\"assistant\"}}]}\n\n\
                    data: {\"choices\":[{\"delta\":{\"content\":\"Hi\"}}]}\n\n\
                    data: {\"choices\":[{\"delta\":{\"content\":\" there\"}}]}\n\n\
                    data: {\"choices\":[],\"usage\":{\"prompt_tokens\":12,\"completion_tokens\":2}}\n\ndata: [DONE]\n\n";
        // Split mid-line to check the line buffer.
        let (a, b) = body.split_at(40);
        tap.feed(a.as_bytes(), &mut t);
        tap.feed(b.as_bytes(), &mut t);
        tap.end(&mut t);
        t.finish();
        let v = mon.view();
        assert_eq!(v.active, 0);
        let r = v.last.unwrap();
        assert_eq!((r.prompt_tokens, r.completion_tokens, r.approx_tokens), (Some(12), Some(2), false));
        assert!(r.ttft_ms.is_some());
        assert_eq!(v.totals.prompt_tokens, 12);
        assert_eq!(v.totals.errors, 0);
    }

    #[test]
    fn llama_timings_win_and_chunks_estimate_when_no_usage() {
        let mon = Arc::new(Monitor::default());
        let mut t = mon.begin("ollama", "/api/chat", true);
        t.set_status(200);
        for _ in 0..5 {
            t.observe(&json!({"choices":[{"delta":{"content":"x"}}]}));
        }
        t.finish();
        let r = mon.view().last.unwrap();
        assert_eq!((r.completion_tokens, r.approx_tokens), (Some(5), true));

        let mut t = mon.begin("openai", "/v1/chat/completions", false);
        t.set_status(200);
        let mut tap = BodyTap::new("application/json");
        let body = json!({"usage":{"prompt_tokens":100,"completion_tokens":50},
            "timings":{"prompt_n":100,"prompt_per_second":812.5,"predicted_n":50,"predicted_per_second":44.2}});
        tap.feed(body.to_string().as_bytes(), &mut t);
        tap.end(&mut t);
        t.finish();
        let r = mon.view().last.unwrap();
        assert_eq!(r.gen_tps, Some(44.2));
        assert_eq!(r.prompt_tps, Some(812.5));
        assert_eq!(mon.view().totals.requests, 2);

        // A stream without usage: llama.cpp counts the cached part of the prompt apart.
        let mut t = mon.begin("openai", "/v1/chat/completions", true);
        t.set_status(200);
        t.observe(&json!({"choices":[],"timings":{"cache_n":10000,"prompt_n":50,"predicted_n":5}}));
        t.finish();
        let r = mon.view().last.unwrap();
        assert_eq!((r.prompt_tokens, r.cached_tokens), (Some(10050), Some(10000)));

        let mut t = mon.begin("openai", "/v1/responses", false);
        t.started -= Duration::from_secs(2);
        t.set_status(200);
        t.observe(&json!({"usage":{"input_tokens":1000,"output_tokens":8}}));
        t.finish();
        assert_eq!(mon.view().last.unwrap().gen_tps, None);
    }

    #[test]
    fn responses_api_stream_is_counted() {
        let mon = Arc::new(Monitor::default());
        let mut t = mon.begin("openai", "/v1/responses", true);
        t.estimate_prompt(
            &json!({"instructions": "Be brief.", "input": [{"role": "user", "content": [{"type": "input_text", "text": "你好"}]}]}),
        );
        t.set_status(200);
        let mut tap = BodyTap::new("text/event-stream");
        let body = "event: response.created\ndata: {\"type\":\"response.created\",\"response\":{\"status\":\"in_progress\"}}\n\n\
                    data: {\"type\":\"response.reasoning_text.delta\",\"delta\":\"hm\"}\n\n\
                    data: {\"type\":\"response.output_text.delta\",\"delta\":\"Hi\"}\n\n\
                    data: {\"type\":\"response.output_text.delta\",\"delta\":\"!\"}\n\n\
                    data: {\"type\":\"response.output_text.done\",\"text\":\"Hi!\"}\n\n\
                    data: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":90,\"output_tokens\":3,\"input_tokens_details\":{\"cached_tokens\":13}},\"timings\":{\"prompt_n\":77,\"predicted_n\":3,\"predicted_per_second\":70.5}}}\n\n";
        tap.feed(body.as_bytes(), &mut t);
        tap.end(&mut t);
        t.finish();
        let r = mon.view().last.unwrap();
        // The engine's usage wins over timings (prompt_n leaves out cached tokens) and the estimate.
        assert_eq!((r.prompt_tokens, r.completion_tokens, r.approx_prompt, r.approx_tokens), (Some(90), Some(3), false, false));
        assert_eq!(r.gen_tps, Some(70.5));
        assert!(r.ttft_ms.is_some());
    }

    #[test]
    fn anthropic_events_and_dropped_requests() {
        let mon = Arc::new(Monitor::default());
        let mut t = mon.begin("anthropic", "/v1/messages", true);
        t.set_status(200);
        t.observe(&json!({"type":"message_start","message":{"usage":{"input_tokens":30,"output_tokens":1}}}));
        t.observe(&json!({"type":"content_block_delta","delta":{"type":"text_delta","text":"a"}}));
        t.observe(&json!({"type":"message_delta","usage":{"output_tokens":7}}));
        t.finish();
        let r = mon.view().last.unwrap();
        assert_eq!((r.prompt_tokens, r.completion_tokens), (Some(30), Some(7)));

        // Dropped before the end: the client stopped it, not an error.
        let mut t = mon.begin("openai", "/v1/chat/completions", true);
        t.estimate_prompt(&json!({"messages": [{"role": "user", "content": "abcdefgh"}, {"role": "user", "content": [{"type": "text", "text": "你好"}]}]}));
        t.set_status(200);
        t.observe(&json!({"choices":[{"delta":{"content":"x"}}]}));
        drop(t);
        let v = mon.view();
        assert_eq!(v.active, 0);
        let last = v.last.clone().unwrap();
        assert!(last.aborted);
        // 8 ASCII chars = 2, two CJK chars = 2 (1.2 rounded up), two messages = 8.
        assert_eq!((last.prompt_tokens, last.approx_prompt), (Some(12), true));
        assert_eq!((v.totals.errors, v.totals.aborted), (0, 1));

        // Many clients hang up as soon as they read the last event. That answer is whole, not stopped.
        for last in ["[DONE]", r#"{"type":"message_stop"}"#, r#"{"type":"response.completed","response":{}}"#] {
            let mut t = mon.begin("openai", "/v1/chat/completions", true);
            t.set_status(200);
            BodyTap::new("text/event-stream").feed(format!("data: {last}\n\n").as_bytes(), &mut t);
            drop(t);
            assert_eq!(mon.view().last.unwrap().result(), "done", "{last}");
        }

        // The HTTP client can disconnect before the engine sends any headers.
        drop(mon.begin("openai", "/v1/responses", false));
        let totals = mon.view().totals;
        assert_eq!((totals.aborted, totals.errors), (2, 0));

        // Engine never answered.
        let t = mon.begin("openai", "/v1/chat/completions", false);
        t.finish();
        assert_eq!(mon.view().totals.errors, 1);

        // Engine error body.
        let mut t = mon.begin("openai", "/v1/chat/completions", false);
        t.set_status(400);
        let mut tap = BodyTap::new("application/json");
        tap.feed(br#"{"error":{"message":"context too long"}}"#, &mut t);
        tap.end(&mut t);
        t.finish();
        assert_eq!(mon.view().last.unwrap().error.as_deref(), Some("context too long"));
    }

    #[test]
    fn a_whole_reply_gets_its_speed_from_the_engine_log() {
        let lines: Vec<String> = [
            "slot print_timing: id  0 | task 0 | prompt processing, n_tokens =    400, progress = 1.00, t = 0.81 s",
            "slot print_timing: id  0 | task 0 | prompt eval time =     812.10 ms /   400 tokens (    2.03 ms per token,   492.55 tokens per second)",
            "slot print_timing: id  0 | task 0 |        eval time =     134.23 ms /     8 tokens (   16.78 ms per token,    59.60 tokens per second)",
            "slot print_timing: id  1 | task 9 |        eval time =    1000.00 ms /    30 tokens (   33.33 ms per token,    30.00 tokens per second)",
            "slot print_timing: id  1 | task 9 |       total time =    1946.33 ms /   408 tokens",
        ]
        .map(String::from)
        .to_vec();
        assert_eq!(logged_speed(&lines, Some(8)), Some((Some(492.55), 59.6)));
        // Another request's line right before isn't this one's prompt.
        assert_eq!(logged_speed(&lines, Some(30)), Some((None, 30.0)));
        assert_eq!(logged_speed(&lines, Some(9)), None);
        assert_eq!(logged_speed(&[lines.clone(), lines].concat(), Some(8)), None);
    }

    #[tokio::test]
    async fn finished_requests_go_to_the_log_even_when_the_speed_line_is_late() {
        let log = RequestLog::in_memory();
        let output = LogBuffer::default();
        let mon = Arc::new(Monitor::recording(log.clone(), "m", "llamacpp", output.clone()));
        let mut t = mon.begin("anthropic", "/v1/messages", false);
        t.set_status(200);
        output.push("slot launch_slot_: id  0 | task 3 | processing task".into());
        t.observe(&json!({"type":"message","usage":{"input_tokens":10,"cache_read_input_tokens":90,"output_tokens":8}}));
        t.finish();
        assert_eq!(mon.active(), 0);
        for line in [
            "slot print_timing: id  0 | task 3 | prompt eval time = 50.00 ms / 10 tokens ( 5.00 ms per token, 200.00 tokens per second)",
            "slot print_timing: id  0 | task 3 | eval time = 134.23 ms / 8 tokens ( 16.78 ms per token, 59.60 tokens per second)",
        ] {
            output.push(line.into());
        }
        let row = loop {
            if let Some(row) = log.list(Default::default(), 5).await.unwrap().pop() {
                break row;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        };
        assert_eq!((row.model_id.as_str(), row.engine_id.as_str(), row.caller.origin), ("m", "llamacpp", "local"));
        assert_eq!((row.record.gen_tps, row.record.prompt_tps), (Some(59.6), Some(200.0)));
        // Tokens from the cache are part of the prompt.
        assert_eq!((row.record.prompt_tokens, row.record.cached_tokens), (Some(100), Some(90)));
        assert_eq!(mon.last_gen_tps(), Some(59.6));

        // Counting tokens isn't a use of the model.
        let mut t = mon.begin("anthropic", "/v1/messages/count_tokens", false);
        t.estimate_prompt(&json!({"messages":[{"role":"user","content":"a long question"}]}));
        t.set_status(200);
        t.finish();

        // Tool schemas count toward the prompt estimate when a request stops before usage arrives.
        let plain = estimate_prompt_tokens(&json!({"messages": [{"role": "user", "content": "hi"}]}));
        let with_tools = estimate_prompt_tokens(&json!({
            "messages": [{"role": "user", "content": "hi"}],
            "tools": [{"name": "read_file", "description": "Read a file from disk", "input_schema": {"type": "object", "properties": {"path": {"type": "string"}}}}]
        }));
        assert!(with_tools > plain + 20, "expected tool schema tokens: {with_tools} vs {plain}");
        // An engine that logs no speed: unknown, and recorded at once.
        let mut t = mon.begin("openai", "/v1/responses", false);
        t.set_log_mark(output.total());
        t.set_status(200);
        t.observe(&json!({"usage":{"input_tokens":20,"output_tokens":8}}));
        t.finish();
        let rows = log.list(Default::default(), 5).await.unwrap();
        assert_eq!((rows.len(), rows[0].record.gen_tps), (2, None));
        assert_eq!(mon.view().totals.requests, 2);
    }

    #[test]
    fn analyzes_prompt_anatomy_across_protocols() {
        let openai = analyze_prompt(&json!({
            "messages": [
                {"role": "system", "content": "You are a concise assistant."},
                {"role": "user", "content": [{"type": "text", "text": "describe"}, {"type": "image_url", "image_url": {"url": "data:image/png;base64,AAA"}}]}
            ],
            "tools": [
                {"type": "function", "function": {"name": "read", "parameters": {"type": "object"}}},
                {"type": "function", "function": {"name": "write", "parameters": {"type": "object"}}}
            ]
        }));
        assert!(openai.system_tokens > 0);
        assert_eq!(openai.tool_count, 2);
        assert!(openai.tools_tokens > 20);
        assert!(openai.history_tokens > 0);
        assert_eq!(openai.image_count, 1);

        // The Responses API keeps a tool's result in `output`.
        let call = json!({"type": "function_call", "call_id": "1", "name": "read", "arguments": "{}"});
        let result = json!({"type": "function_call_output", "call_id": "1", "output": "line of a long file ".repeat(100)});
        assert!(analyze_prompt(&json!({"input": [call, result]})).history_tokens > 400);

        let anthropic = analyze_prompt(&json!({
            "system": [{"type": "text", "text": "System prompt here"}],
            "messages": [{"role": "user", "content": [{"type": "image", "source": {"type": "base64"}}, {"type": "text", "text": "你好"}]}],
            "tools": [{"name": "bash", "description": "Run shell commands", "input_schema": {"type": "object"}}]
        }));
        assert!(anthropic.system_tokens > 0);
        assert_eq!(anthropic.tool_count, 1);
        assert_eq!(anthropic.image_count, 1);
        assert!(anthropic.history_tokens > 0);
    }

    /// In an agent's conversation nearly everything is tool calls and their results.
    #[test]
    fn tool_calls_and_results_count_toward_the_history() {
        let long = "x".repeat(4000);
        let bodies = [
            json!({"input": [{"type": "function_call_output", "call_id": "c", "output": long}]}),
            json!({"input": [{"type": "function_call_output", "call_id": "c", "output": [{"type": "input_text", "text": long}]}]}),
            json!({"input": [{"type": "function_call", "name": "write", "arguments": long}]}),
            json!({"messages": [{"role": "assistant", "content": [{"type": "tool_use", "id": "t", "name": "bash", "input": {"command": long}}]}]}),
            json!({"messages": [{"role": "user", "content": [{"type": "tool_result", "tool_use_id": "t", "content": long}]}]}),
            json!({"messages": [{"role": "assistant", "tool_calls": [{"id": "c", "function": {"name": "bash", "arguments": long}}]}]}),
        ];
        for body in bodies {
            let tokens = analyze_prompt(&body).history_tokens;
            assert!((1000..1100).contains(&tokens), "{tokens} for {}", body.to_string().replace(&long, "…"));
        }
    }

    #[test]
    fn detects_sustained_vram_spill_and_produces_diagnostics() {
        let mon = Monitor::default();
        let now = now_ms();
        // A single sample or small staging buffer (< 1 GiB) does not trigger spillover.
        mon.push_sample(ResourceSample {
            t: now - 4000,
            memory_bytes: 4 << 30,
            vram_bytes: Some(20 << 30),
            shared_vram_bytes: Some(300 << 20),
            mapped_bytes: 0,
            cpu_percent: 0.0,
            disk_read_bytes: 0,
        });
        mon.push_sample(ResourceSample {
            t: now - 2000,
            memory_bytes: 6 << 30,
            vram_bytes: Some(21 << 30),
            shared_vram_bytes: Some(2 << 30),
            mapped_bytes: 0,
            cpu_percent: 0.0,
            disk_read_bytes: 0,
        });
        assert_eq!(mon.vram_spilled(), None);
        mon.push_sample(ResourceSample {
            t: now,
            memory_bytes: 8 << 30,
            vram_bytes: Some(22 << 30),
            shared_vram_bytes: Some(3 << 30),
            mapped_bytes: 0,
            cpu_percent: 0.0,
            disk_read_bytes: 0,
        });
        let spilled = mon.vram_spilled();
        assert_eq!(spilled, Some((3 << 30, 22 << 30)));
        // Host memory shared with the GPU isn't a spill while the card has room for it.
        mon.set_vram_free(3 << 30);
        assert_eq!(mon.vram_spilled(), None);
        mon.set_vram_free(500 << 20);
        // It stays while the amount hovers around the limit, and ends well below it.
        let mut later = *mon.inner.lock().unwrap().samples.back().unwrap();
        later.shared_vram_bytes = Some(900 << 20);
        mon.push_sample(later);
        assert_eq!(mon.vram_spilled(), Some((900 << 20, 22 << 30)));
        later.shared_vram_bytes = Some(700 << 20);
        mon.push_sample(later);
        assert_eq!(mon.vram_spilled(), None);
        later.shared_vram_bytes = Some(900 << 20);
        mon.push_sample(later);
        mon.push_sample(later);
        assert_eq!(mon.vram_spilled(), None);

        let heavy = RequestRecord {
            started_ms: now,
            status: 200,
            prompt_tokens: Some(90_000),
            cached_tokens: Some(0),
            completion_tokens: Some(200),
            anatomy: Some(PromptAnatomy {
                system_tokens: 4_000,
                tools_tokens: 62_000,
                tool_count: 48,
                history_tokens: 24_000,
                message_count: 8,
                image_count: 0,
            }),
            ..Default::default()
        };
        let prev = RequestRecord {
            started_ms: now - 60_000,
            status: 200,
            prompt_tokens: Some(85_000),
            cached_tokens: Some(0),
            completion_tokens: Some(100),
            ..Default::default()
        };
        let row = |r: &RequestRecord| Entry::new(Kind::Request, None, "m", "llamacpp", r.clone());
        let codes = |rows: &[Entry], loaded| diagnose(None, &[], rows, loaded, Some(100_000)).iter().map(|d| d.code).collect::<Vec<_>>();
        let diags = diagnose(spilled, &[], &[row(&heavy), row(&prev)], 0, Some(100_000));
        assert_eq!(diags.iter().map(|d| d.code).collect::<Vec<_>>(), ["vram_spilled", "heavy_tools", "cache_miss", "context_near_full"]);
        // The first request after a load can't hit the cache, and older ones had another context.
        assert_eq!(codes(&[row(&heavy), row(&prev)], now - 1000), ["heavy_tools", "context_near_full"]);
        assert!(codes(&[row(&heavy), row(&prev)], now + 1000).is_empty());
        // Neither can the first long prompt of another device.
        let mut other = row(&prev);
        other.caller = Caller { origin: "lan", device_id: Some("tablet".into()), ..Caller::local() };
        assert_eq!(codes(&[row(&heavy), other.clone()], 0), ["heavy_tools", "context_near_full"]);
        assert!(codes(&[row(&heavy), other, row(&prev)], 0).contains(&"cache_miss"));
        // A batch of texts to embed doesn't fill the context.
        let embed = RequestRecord { path: "/v1/embeddings".into(), anatomy: None, ..heavy.clone() };
        assert!(codes(&[row(&embed)], 0).is_empty());

        // Healthy request with high cache hit and small tools produces no diagnostics.
        let healthy = RequestRecord {
            started_ms: now,
            status: 200,
            prompt_tokens: Some(14_000),
            cached_tokens: Some(13_500),
            completion_tokens: Some(200),
            anatomy: Some(PromptAnatomy {
                system_tokens: 2_000,
                tools_tokens: 1_500,
                tool_count: 6,
                history_tokens: 10_500,
                message_count: 4,
                image_count: 0,
            }),
            ..Default::default()
        };
        assert!(diagnose(None, &[], &[row(&healthy)], 0, Some(327_680)).is_empty());
    }
}
