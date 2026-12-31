// Example data in the shape of the management API, answered inside the page. Every number is made up.
// Loading, unloading and pinning change it, so the whole flow can be clicked through without a manager.
(() => {
const GiB = 1024 ** 3;
const now = Date.now();
const model = (id, name, format, quant, size, extra = {}) => ({
  id, display_name: name, format, quant, size_bytes: size * GiB, engines: [format === "mlx" ? "splash" : "llamacpp"], aliases: [],
  draft_candidates: [], embedding: false, gguf: null, instance: null, is_draft: false, mmproj: null, pinned: false, repo: null,
  residency: { idle_limit: null, loaded_by: null, unload_at: null }, source: "folder", ...extra,
});
const instance = (id, engine, port, mem, extra) => ({
  active: 0, base_url: `http://127.0.0.1:${port}/v1`, beside: false, context: 65536, context_source: "set", engine, est_memory_bytes: mem * GiB,
  last_gen_tps: null, managed: true, model_id: id, port, requests: 42, state: "ready", unloaded: [], warnings: [], ...extra,
});
const main = "qwen4-30b-a3b";
// est: what the model takes once loaded. avg: its average speed in the request log. The list of the real API has neither;
// see README for where each comes from.
const row = (id, name, format, quant, size, est, avg, extra = {}) => model(id, name, format, quant, size, { est: est * GiB, avg, efforts: [], ...extra });
const sees = { mmproj: "x" }, thinks = { efforts: ["off", "low", "high"] };
const ALL = {
  qwen30: () => row(main, "Qwen4 30B A3B", "mlx", "4bit", 17.3, 21.4, 86.4, { ...thinks, draft_candidates: ["d"], pinned: true, shared: true, last: 0, instance: instance(main, "splash", 18100, 21.4, { active: 1, last_gen_tps: 86.4 }), residency: { idle_limit: null, loaded_by: "user", unload_at: null } }),
  bge: () => row("bge-m3", "BGE M3", "gguf", "F16", 1.1, 1.3, null, { embedding: true, instance: instance("bge-m3", "llamacpp", 18101, 1.3, { beside: true }), residency: { idle_limit: { secs: 1800, source: "default" }, loaded_by: "client", unload_at: Math.floor(now / 1000) + 754 } }),
  gemma27: () => row("gemma-4-27b", "Gemma 4 27B", "gguf", "Q4_K_M", 16.5, 20.1, 34.2, { ...sees, ...thinks, draft_candidates: ["d"], shared: true, last: 1 }),
  glm: () => row("glm-4.5-air", "GLM 4.5 Air", "gguf", "Q3_K_M", 52.7, 60.8, null, thinks),
  gpt: () => row("gpt-oss-20b", "gpt-oss 20B", "gguf", "MXFP4", 12.8, 15.7, 71.8, { ...thinks, last: 3 }),
  gemma9: () => row("gemma-4-9b", "Gemma 4 9B", "gguf", "Q8_0", 9.8, 12.1, 58.3, { ...sees, last: 6 }),
  llama70: () => row("llama-3.3-70b", "Llama 3.3 70B", "gguf", "Q4_K_M", 39.6, 45.9, 11.6, { last: 21 }),
  small: () => row("mistral-small-24b", "Mistral Small 24B", "gguf", "Q5_K_M", 15.6, 18.9, 39.5, { ...sees, last: 5, slow: true }),
  phi: () => row("phi-4-14b", "Phi 4 14B", "gguf", "Q6_K", 11.2, 13.6, null),
  nemo: () => row("mistral-nemo-12b", "Mistral Nemo 12B", "gguf", "Q6_K", 9.4, 11.7, 47.1, { last: 30 }),
  qwen8: () => row("qwen4-8b", "Qwen4 8B", "mlx", "8bit", 8.6, 10.6, 112.5, { ...thinks, draft_candidates: ["d"], last: 2 }),
  coder: () => row("qwen4-coder-30b", "Qwen4 Coder 30B", "mlx", "6bit", 24.8, 29.7, 63.9, { last: 4, tuned: 18, ctx: 131072 }),
};
const SETS = {
  3: () => [ALL.qwen30(), ALL.gemma27(), ALL.bge()],
  12: () => Object.values(ALL).map((f) => f()),
  30: () => [...Object.values(ALL).map((f) => f()),
    row("gemma-4-27b-q3", "Gemma 4 27B", "gguf", "Q3_K_M", 13.1, 16.4, 38.8, { ...sees, ...thinks, last: 12 }),
    row("gemma-4-27b-q6", "Gemma 4 27B", "gguf", "Q6_K", 22.2, 26.3, 27.9, { ...sees, ...thinks, last: 12 }),
    row("gemma-4-27b-q8", "Gemma 4 27B", "gguf", "Q8_0", 28.7, 33.3, 22.4, { ...sees, ...thinks, last: 12 }),
    row("gemma-4-27b-bf16", "Gemma 4 27B", "gguf", "BF16", 54.0, 60.7, null, { ...sees, ...thinks }),
    row("gemma-4-9b-q4", "Gemma 4 9B", "gguf", "Q4_K_M", 5.5, 7.4, 83.6, { ...sees, last: 14 }),
    row("qwen4-30b-a3b-8bit", "Qwen4 30B A3B", "mlx", "8bit", 32.4, 37.7, 61.0, { ...thinks, last: 8 }),
    row("qwen4-30b-a3b-6bit", "Qwen4 30B A3B", "mlx", "6bit", 24.8, 29.5, 70.3, { ...thinks, last: 8 }),
    row("qwen4-8b-4bit", "Qwen4 8B", "mlx", "4bit", 4.6, 6.2, 168.2, { ...thinks, last: 5 }),
    row("qwen4-1.7b", "Qwen4 1.7B", "mlx", "8bit", 1.8, 2.7, 241.0, { ...thinks, last: 40 }),
    row("qwen4-vl-32b", "Qwen4 VL 32B", "gguf", "Q4_K_M", 19.8, 24.0, 29.3, { ...sees, last: 18 }),
    row("qwen4-abl", "Qwen4-Coder-30B-A3B-Instruct-abliterated-heretic-v2.1-i1", "gguf", "IQ4_XS", 16.4, 20.6, 74.6, { last: 16 }),
    row("deepseek-r1-14b", "DeepSeek R1 Distill Qwen 14B", "gguf", "Q4_K_M", 9.0, 11.3, 55.7, { ...thinks, last: 25 }),
    row("deepseek-r1-32b", "DeepSeek R1 Distill Qwen 32B", "gguf", "Q4_K_M", 19.9, 24.1, 26.8, { ...thinks, last: 33 }),
    row("gpt-oss-120b", "gpt-oss 120B", "gguf", "MXFP4", 63.4, 70.2, null, thinks),
    row("llama-3.2-3b", "Llama 3.2 3B", "gguf", "Q8_0", 3.4, 4.7, 139.4, { last: 50 }),
    row("mistral-small-24b-q8", "Mistral Small 24B", "gguf", "Q8_0", 25.1, 29.4, 25.2, { ...sees, last: 9 }),
    row("phi-4-mini", "Phi 4 mini 3.8B", "gguf", "Q8_0", 4.1, 5.6, 121.9, { last: 44 }),
    row("nomic", "nomic-embed-text v1.5", "gguf", "F16", 0.26, 0.4, null, { embedding: true })],
  // A new install: everything was found on disk, nothing has run yet.
  fresh: () => Object.values(ALL).map((f) => Object.assign(f(), { instance: null, avg: null, last: null, tuned: null, slow: false, pinned: false, shared: false })),
  states: () => [Object.assign(ALL.qwen30(), { diag: true }), ALL.bge(),
    row("drive", "Qwen4 VL 32B", "gguf", "Q4_K_M", 19.8, 24.0, 29.3, { ...sees, last: 18, missing: true }),
    Object.assign(ALL.coder(), { instance: instance("qwen4-coder-30b", "splash", 18102, 29.7, { state: "loading" }) }),
    Object.assign(ALL.nemo(), { ctx: 131072, instance: instance("mistral-nemo-12b", "llamacpp", 18103, 11.7, { state: "failed", detail: "error: failed to allocate buffer, out of memory" }) }),
    ALL.gemma27(), ALL.llama70(), ALL.glm(), ALL.phi(),
    row("custom", "Yi-Coder-9B-Chat-exl2-community-merge-final-v3", "gguf", "Q5_K_S", 6.1, 7.9, null, { engines: ["exllama"] }),
    row("study", "Qwen4 72B", "remote", null, 0, 0, 24.1, { external: true, repo: "书房的电脑", instance: instance("study", "remote", null, 0, { managed: false }), ...thinks, last: 1 })],
};
let models = SETS[new URLSearchParams(location.search).get("set") || "12"]();
const status = {
  api_version: 2, auto_load: true, config_dir: "~/lmm", config_issues: [], config_schema: { newer: false, version: 2 }, discovered: [],
  engines: [
    { id: "splash", name: "splash", installed: true, api: ["openai", "anthropic"], formats: ["mlx", "gguf"], path: "~/bin/splash", manifest_source: "builtin", supported_here: true, version: "1.7.7" },
    { id: "llamacpp", name: "llama.cpp", installed: true, api: ["openai", "anthropic"], formats: ["gguf"], path: "~/bin/llama-server", manifest_source: "builtin", supported_here: true, version: "b9120" },
  ],
  gateway: { auth_required: false, auto_load: true, ollama_base_url: "http://127.0.0.1:11500", openai_base_url: "http://127.0.0.1:11500/v1" },
  hardware: { arch: "aarch64", available_memory_bytes: 26 * GiB, cpu: "Apple M4 Pro", cpu_cores: 14, gpu: null, os: "macos", os_version: "macOS", total_memory_bytes: 64 * GiB, unified_memory: true },
  legacy_bind: false, max_loaded_models: 1,
  memory: { available_bytes: 26 * GiB, budget_bytes: 48 * GiB, in_use_bytes: 22.7 * GiB, measured_bytes: 22.1 * GiB, measured_mapped_bytes: 0, measured_models: 2, other_programs: [], other_programs_counted: true, total_bytes: 64 * GiB },
  residency: { embedding_slot: true, idle_unload_minutes: 0, switch_wait_secs: 10 }, running_servers: [], ui: { lan_migrated: true }, version: "1.2.0-beta.2", warnings: [],
};
const speeds = [71.2, 78.9, 83.4, 80.1, 85.6, 62.3, 81.8, 86.9, 84.2, 88.1, 79.5, 86.4];
const recent = speeds.map((tps, i) => ({
  id: i, model_id: main, engine_id: "splash", kind: "request", api: i % 3 ? "openai" : "anthropic", origin: "local", path: "/v1/chat/completions", stream: true,
  started_ms: now - (speeds.length - i) * 97000, prompt_tokens: 1800 + i * 2310, completion_tokens: 240 + ((i * 173) % 700), cached_tokens: 1500 + i * 2000,
  ttft_ms: 310 + ((i * 97) % 420), duration_ms: 4200 + ((i * 1370) % 7000), gen_tps: tps, prompt_tps: 1450 + ((i * 211) % 500), status: 200, result: i === 5 ? "stopped" : "done", aborted: i === 5, error: null, anatomy: null,
})).reverse();
const resources = Array.from({ length: 60 }, (_, i) => ({ t: now - (60 - i) * 5000, cpu_percent: 18 + 14 * Math.sin(i / 4) + (i % 7), memory_bytes: (20.2 + Math.min(1.2, i / 30) + 0.12 * Math.sin(i)) * GiB, mapped_bytes: 0, vram_bytes: null }));
const monitor = (id) => ({
  model_id: id, engine: "splash", managed: true, active: 1, queued: 0, slots: 4, uptime_s: 7980, est_memory_bytes: 21.8 * GiB, state: { state: "ready" }, diagnostics: [], paged_out: null, vram_spilled: null,
  context: { engine_reported: 65536, last_tokens: 27210, model_max: 262144, set: 65536, size: 65536, source: "set" },
  process: { pid: 4821, cpu_percent: 31, memory_bytes: 21.4 * GiB, mapped_bytes: 0, vram_bytes: null, shared_vram_bytes: null },
  live: [{ api: "openai", phase: "generating", stream: true, started_ms: now - 5200, elapsed_ms: 5200, ttft_ms: 1980, tokens: 386, gen_tps: 84.7, current_tps: 86.4, prompt_total: 3210, prompt_done: 3210, prompt_estimate: null, anatomy: null }],
  last: recent[0], recent, resources, totals: { requests: 42, prompt_tokens: 684210, completion_tokens: 31877, errors: 0, aborted: 1 }, logs: { next: 1, lines: ["ready"] },
});


const encoder = new TextEncoder();
let push = () => {};
const json = (data, code = 200) => new Response(JSON.stringify(data), { status: code, headers: { "content-type": "application/json" } });
const changed = () => push({ code: "models_changed" });
let tokens = 386;
function drift() { // a running model's numbers move a little on every read
  for (const m of models) if (m.instance?.active) m.instance.last_gen_tps = +(m.base * (m.diag ? .69 : 1) + Math.sin(Date.now() / 2300) * 3.1 + Math.random()).toFixed(1);
}
// What the request log, the saved settings and the tuning history would say about each model.
const COUNTS = { 0: 212, 1: 96, 2: 41, 3: 38, 4: 33, 5: 20, 6: 17, 8: 12, 9: 14, 12: 9, 14: 8, 16: 6, 18: 5, 21: 4, 25: 3, 30: 2 };
function enrich(m) {
  let s = 11; for (const c of m.id) s = (s * 31 + c.charCodeAt(0)) % 9973;
  const r = () => (s = (s * 137 + 71) % 9973) / 9973;
  m.ctx ??= 65536; m.ctxMax ??= /qwen|llama|gpt/.test(m.id) ? 262144 : 131072; m.ttft ??= Math.round(180 + m.est / GiB * 17 + r() * 90);
  m.count ??= m.last == null ? 0 : COUNTS[m.last] ?? 0;
  if (m.avg && !m.external && !m.hist && m.count > 7) m.hist = Array.from({ length: Math.min(24, m.count) }, (_, i) => m.avg * (1 + (r() - .5) * .16) * (m.slow && i > Math.min(24, m.count) - 6 ? .64 : 1));
}
const settle = () => models.forEach((m) => { m.base = m.avg || 42; enrich(m); });
settle();
window.mockSet = (n) => { models = SETS[n](); settle(); changed(); };

function load(id) {
  const m = models.find((x) => x.id === id);
  for (const o of models) if (o !== m && o.instance && !o.instance.beside && !m.embedding) o.instance = null;
  m.instance = instance(id, m.engines[0], 18100, m.est / GiB, { state: "loading", beside: m.embedding });
  changed();
  setTimeout(() => {
    if (m.instance?.state !== "loading") return;
    Object.assign(m.instance, { state: "ready", active: m.embedding ? 0 : 1, last_gen_tps: m.embedding ? null : m.base });
    if (!m.embedding && !m.avg) m.avg = m.base;
    changed();
  }, 2600);
  return { unloaded: [] };
}

function answer(method, path, body = {}) {
  if (path === "/lmm/models") return drift(), { models };
  if (path === "/lmm/status") return status;
  if (path === "/lmm/memory") return { total_bytes: 64 * GiB, used_bytes: Math.min(61, 15.8 + models.reduce((n, m) => n + (m.instance ? m.instance.est_memory_bytes / GiB : 0), 0)) * GiB };
  if (path === "/lmm/sharing") return { addresses: [], available: [], capabilities: {}, devices: [], enabled: false, errors: [], firewall: null, ipv6: false, key_ready: false, listening: [], models: [], tailscale: false, unavailable_count: 0 };
  if (path === "/lmm/model-dirs") return { folders: [{ path: "~/模型", source: "app", state: "ok", models: 9, drafts: 2 }, { path: "~/.cache/huggingface/hub", source: "huggingface", state: "ok", models: 1, drafts: 0 }] };
  if (path === "/lmm/engines") return { discovered: [], installed: [], status: status.engines };
  if (path === "/lmm/clients/opencode") return { auto_sync: true, config: {}, path: "~/.config/opencode/opencode.json", state: "current" };
  if (path.startsWith("/lmm/clients/")) return { auto_sync: false, database_selected: false, path: "~/webui.db", state: "not_found", url: "http://127.0.0.1:11500/v1" };
  if (path === "/lmm/jobs") return { jobs: [] };
  if (path === "/lmm/remotes") return { found: [], servers: [] };
  if (path === "/lmm/requests") return { requests: recent, next: null };
  if (path === "/lmm/usage") {
    const row = (requests, prompt_tokens, completion_tokens, extra) => ({ requests, prompt_tokens, completion_tokens, cached_tokens: Math.round(prompt_tokens * 0.6), failed: 0, stopped: 1, gen_tps: 81.3, ttft_ms: 420, last_ms: now, ...extra });
    const day = (n) => { const d = new Date(now - n * 864e5); return `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, "0")}-${String(d.getDate()).padStart(2, "0")}`; };
    return {
      totals: row(612, 4218000, 318400), retention: { days: 90, max_rows: 100000, oldest_ms: now - 6e8, rows: 612, saved: true },
      by_day: [6, 5, 4, 3, 2, 1, 0].map((n, i) => row(60 + i * 9, 320000 + ((i * 211) % 500) * 1000, 24000 + i * 5200, { day: day(n) })),
      by_model: [row(402, 2911000, 214000, { model_id: main }), row(131, 902000, 71400, { model_id: "gemma-4-27b" }), row(79, 405000, 33000, { model_id: "qwen4-8b" })],
      by_device: [row(498, 3400000, 259000, { origin: "local", device: null, device_id: null }), row(114, 818000, 59400, { origin: "lan", device: "手机", device_id: "p" })],
    };
  }
  const hit = path.match(/^\/lmm\/models\/([^/]+)(?:\/(\w+))?$/);
  if (!hit) return method === "GET" ? null : {};
  const m = models.find((x) => x.id === decodeURIComponent(hit[1]));
  if (!m) return null;
  switch (hit[2]) {
    case undefined: return { ...m, effective: { values: { ctx_size: 65536 }, sources: {}, unresolved: [] }, engine_params: {}, efforts: [] };
    case "monitor": {
      if (!m.instance) return null;
      drift();
      const d = monitor(m.id), i = m.instance;
      resources.push({ ...resources[resources.length - 1], t: Date.now(), cpu_percent: 20 + 14 * Math.sin(Date.now() / 5000) }); resources.shift();
      Object.assign(d, { engine: i.engine, active: i.active, state: { state: i.state }, est_memory_bytes: i.est_memory_bytes });
      if (i.active) Object.assign(d.live[0], { tokens: (tokens += 84), current_tps: i.last_gen_tps, elapsed_ms: tokens * 11 });
      else d.live = [];
      return d;
    }
    case "load": {
      const budget = 48 * GiB;
      if (m.est > budget && !body.force) return { refuse: { error: { message: "not enough memory", type: "not_enough_memory", details: { needed_bytes: m.est, in_use_bytes: 22.7 * GiB, budget_bytes: budget, would_unload: [], reserved_bytes: 0, other_programs: [] } } } };
      return load(m.id);
    }
    case "unload": m.instance = null; changed(); return {};
    case "pin": m.pinned = !m.pinned; changed(); return {};
    default: return {};
  }
}

window.fetch = async (input, init = {}) => {
  const url = new URL(String(input), "http://example");
  if (url.pathname === "/lmm/events") {
    return new Response(new ReadableStream({ start(c) { push = (e) => c.enqueue(encoder.encode(`data: ${JSON.stringify(e)}\n\n`)); push({ code: "connected" }); } }), { status: 200 });
  }
  await new Promise((r) => setTimeout(r, 25));
  const data = answer(init.method || "GET", url.pathname, init.body ? JSON.parse(init.body) : {});
  if (data?.refuse) return json(data.refuse, 409);
  return data ? json(data) : json({ error: { message: "示例页面里没有这项数据" } }, 404);
};
})();
