"use strict";
// The model drawer: test chat, parameters, speed test and tuning, logs.
// Part of the built-in UI: index.html loads these files in order and they share one global scope.

let detail = null;
let tab = "params";
let testController;
async function openDrawer(id, want) {
  testController?.abort();
  current = id;
  $("#drawer").classList.remove("hidden");
  $("#d-title").textContent = id;
  $("#d-body").innerHTML = "";
  const loaded = await api(`/lmm/models/${encodeURIComponent(id)}`);
  if (id !== current) return;
  detail = loaded;
  $("#d-title").textContent = detail.display_name || id;
  $("#d-title").title = detail.aliases?.length ? `以前的 ID：${detail.aliases.join("、")}。客户端里还在用旧 ID 也能找到它。` : "";
  // External models (servers this app didn't start) have nothing to tune.
  document.querySelectorAll(".tabs button").forEach((b) => b.classList.toggle("hidden", !!detail.external && !["monitor", "test"].includes(b.dataset.tab)));
  showTab(detail.external ? (want === "test" ? "test" : "monitor") : want || (detail.instance ? "monitor" : tab === "monitor" ? "params" : tab));
}
$("#d-close").addEventListener("click", () => { testController?.abort(); $("#drawer").classList.add("hidden"); current = null; });
$("#drawer").addEventListener("click", (e) => { if (e.target.id === "drawer") $("#d-close").click(); });
document.querySelectorAll(".tabs button").forEach((b) => b.addEventListener("click", () => showTab(b.dataset.tab)));

function showTab(t) {
  testController?.abort();
  tab = t;
  $("#d-body").scrollTop = 0;
  document.querySelectorAll(".tabs button").forEach((b) => b.classList.toggle("on", b.dataset.tab === t));
  $("#drawer-panel").classList.toggle("wide", t === "monitor");
  if (t === "monitor") renderMonitor();
  if (t === "test") renderTestChat();
  if (t === "params") renderParams();
  if (t === "tune") renderTune();
  if (t === "logs") renderLogs();
}

async function readTestReply(response, output) {
  function append(event) {
    if (event.error) throw new Error("引擎生成失败，请查看日志。");
    const choice = event.choices?.[0];
    const text = choice?.delta?.content ?? choice?.message?.content;
    if (typeof text === "string") output.append(text);
  }
  if (!response.headers.get("content-type")?.includes("event-stream")) {
    append(await response.json());
    return;
  }
  const reader = response.body.getReader();
  const decoder = new TextDecoder();
  let pending = "";
  let finished = false;
  while (true) {
    const { done, value } = await reader.read();
    pending += decoder.decode(value, { stream: !done });
    const lines = pending.split("\n");
    pending = done ? "" : lines.pop();
    for (const line of lines) {
      if (!line.startsWith("data:")) continue;
      const data = line.slice(5).trim();
      if (data === "[DONE]") { finished = true; continue; }
      if (!data) continue;
      const event = JSON.parse(data);
      if (event.choices?.[0]?.finish_reason) finished = true;
      append(event);
    }
    if (done) break;
  }
  if (!finished) throw new Error("回复提前中断，请检查引擎日志。");
}

function renderTestChat() {
  const id = current;
  const path = `/lmm/models/${encodeURIComponent(id)}`;
  const efforts = detail.efforts || [];
  $("#d-body").innerHTML = `
    <p class="small muted">${esc(id)}。${detail.external ? "测试消息会发送到该外部服务。" : "使用当前实例或按已保存的设置加载，可能会切换模型。"}最多生成 128 个 token。</p>
    <textarea id="test-prompt" class="glass-input" aria-label="测试消息" rows="3" maxlength="1024">请用一句话介绍你自己。</textarea>
    <div class="row"><select id="test-effort" class="glass-input" aria-label="推理档位" ${efforts.length ? "" : "hidden"}>
      <option value="">引擎默认</option>${efforts.map(e => `<option>${esc(e)}</option>`).join("")}</select>
      <span class="spacer"></span><button class="btn primary" id="test-send">发送测试消息</button></div>
    <p id="test-status" role="status" class="small muted"></p><div id="test-output" class="glass-inset panel" hidden></div>`;
  const send = $("#test-send"), prompt = $("#test-prompt"), level = $("#test-effort");
  const status = $("#test-status"), output = $("#test-output");
  send.onclick = async () => {
    if (prompt.disabled) return testController.abort();
    if (!prompt.value.trim()) return toast("请输入测试消息。");
    const controller = testController = new AbortController();
    prompt.disabled = level.disabled = true;
    send.textContent = "停止";
    output.textContent = "";
    output.hidden = true;
    status.textContent = "正在等待模型就绪和回复…";
    try {
      const response = await fetch(path + "/test", {
        method: "POST", headers: { "Content-Type": "application/json" }, signal: controller.signal,
        body: JSON.stringify({ prompt: prompt.value.trim(), effort: level.value || null }),
      });
      if (!response.ok) throw new Error(accessError(response.status));
      const load = fmtMs(Number(response.headers.get("x-lmm-load-ms")));
      status.textContent = `等待就绪 ${load}，正在生成…`;
      output.hidden = false;
      await readTestReply(response, output);
      const testId = response.headers.get("x-lmm-test-id");
      const monitor = await api(path + "/monitor").catch(() => null);
      const record = monitor?.recent.find(r => r.test_id === testId);
      if (!output.textContent) output.textContent = "未收到正文，模型可能在输出上限内仍在思考。";
      status.textContent = `等待就绪 ${load}，首字 ${fmtMs(record?.ttft_ms)}，生成速度 ${record?.approx_tokens ? "约 " : ""}${fmtTps(record?.gen_tps)} tok/s`;
    } catch (e) {
      status.textContent = controller.signal.aborted ? "已停止测试。" : e.message;
      controller.abort();
    } finally {
      prompt.disabled = level.disabled = false;
      send.textContent = "发送测试消息";
      if (testController === controller) testController = null;
    }
  };
}

function engineFor(d) {
  return d.profile?.load?.engine || d.preferred_engine || (d.engines || [])[0];
}

function paramInput(p, value) {
  const v = value ?? "";
  const name = `p_${esc(p.key)}`;
  if (p.type === "bool") return `<input type="checkbox" id="${name}" name="${name}" ${value === true || (value === undefined && p.default === true) ? "checked" : ""}>`;
  if (p.type === "choice") {
    return `<select class="glass-input" id="${name}" name="${name}"><option value="">默认</option>${(p.choices || [])
      .map((c) => `<option ${String(c) === String(v) ? "selected" : ""}>${esc(c)}</option>`).join("")}</select>`;
  }
  const type = p.type === "int" || p.type === "float" ? "number" : "text";
  const step = p.type === "float" ? "any" : "1";
  const ph = p.default !== undefined && p.default !== null ? `默认 ${p.default}` : "默认";
  return `<input class="glass-input" type="${type}" step="${step}" id="${name}" name="${name}" value="${esc(v)}" placeholder="${esc(ph)}"
    ${p.min !== undefined && p.min !== null ? `min="${p.min}"` : ""} ${p.max !== undefined && p.max !== null ? `max="${p.max}"` : ""}>`;
}

// A failure reason can carry many lines of engine log: show the first line, the rest on request.
const openFails = new Set();
document.addEventListener("toggle", (e) => {
  const id = e.target?.dataset?.fail;
  if (id) e.target.open ? openFails.add(id) : openFails.delete(id);
}, true);
// Format engine output for display only. Keep the original log buffer intact.
function logText(value) {
  return String(value ?? "").replace(/[ \t]+\u00b7[ \t]+/g, "  ");
}

function failText(id, detail) {
  const lines = logText(detail).split("\n").filter((l) => l.trim());
  const first = loadHint(detail) || lines.shift() || "加载失败";
  if (!lines.length) return `<div class="small fail">${esc(first)}</div>`;
  return `<details class="small fail" data-fail="${esc(id)}" ${openFails.has(id) ? "open" : ""}>
    <summary>${esc(first)}</summary><pre class="fail-log">${esc(lines.slice(-20).join("\n"))}</pre></details>`;
}

// What the engine actually gets: the running process if there is one, otherwise what a load
// with the saved settings would pass. Each value is tagged with where it comes from.
function currentCard(d, schema) {
  const run = d.running;
  const eff = d.effective;
  const src = run || eff;
  const labels = Object.fromEntries((schema.params || []).map((p) => [p.key, p.label || p.key]));
  const ctxKeys = new Set((schema.params || []).filter((p) => p.tune_role === "context").map((p) => p.key));
  const tag = (k) => {
    if (run) return "";
    const s = eff?.sources?.[k];
    if (s === "saved") return `<span class="tag blue">已保存</span>`;
    if (s === "script") return `<span class="tag green" title="${esc(eff.script_path || "")}">启动脚本</span>`;
    if (ctxKeys.has(k) && eff?.context_source === "fit") return `<span class="tag" title="在剩余内存装得下的前提下取的最大一档，不超过模型自身的上限">按内存分配</span>`;
    return `<span class="tag">自动</span>`;
  };
  const rows = src
    ? Object.entries(src.values || {}).map(([k, v]) => `<div class="pkv"><span title="${esc(k)}">${esc(labels[k] || k)}</span><b class="mono">${esc(v === true ? "开" : v)}</b>${tag(k)}</div>`).join("")
    : "";
  const draft = src?.draft_model ? `<div class="pkv"><span>草稿模型</span><b class="mono">${esc(src.draft_model)}</b></div>` : "";
  const extra = src?.extra_args?.length ? `<div class="pkv"><span>额外参数</span><b class="mono">${esc(src.extra_args.join(" "))}</b></div>` : "";
  const unres = (d._unresolved || []).map((k) => (k === "draft_model" ? "草稿模型" : labels[k] || k));
  const shown = new Set((schema.params || []).map((p) => p.key));
  const hidden = Object.keys(d._importedValues || {}).filter((k) => !shown.has(k)).map((k) => labels[k] || k);
  const imported = d._imported
    ? `<div class="notice">已从${d._imported === "process" ? "进程" : "脚本"}导入 ${d._importedCount} 项，尚未保存。
        ${hidden.length ? `保存时包含隐藏项 ${esc(hidden.join("、"))}。` : ""}
        ${d._remembered ? "已记住脚本路径。" : ""}
        ${unres.length ? `<br>${esc(unres.join("、"))} 无法解析，保留原值。` : ""}</div>`
    : "";
  const script = eff?.script_path
    ? `<div class="notice small row between" style="gap:8px"><span>未设置的参数取自 <span class="mono">${esc(eff.script_path)}</span></span>
        <button class="btn small" id="script-forget" type="button">不再读取</button></div>`
    : "";
  return `<div class="card current">
      <details class="params-summary">
        <summary>${run ? "运行参数" : "下次加载参数"}</summary>
        <div class="mono muted">${esc(d.path || d.repo || "")}</div>
        <div id="cur-vals">${script}
          <div class="pkvs">${rows}${draft}${extra}${src ? "" : '<div class="muted">暂无参数</div>'}</div>
        </div>
      </details>
      ${imported}
      <div class="row" style="margin-top:10px;flex-wrap:wrap">
        <button class="btn small" id="imp-scan" type="button">从进程读取</button>
        <button class="btn small" id="imp-open" type="button">从启动脚本导入</button>
      </div>
      <div id="imp-box" hidden>
        <input class="glass-input mono" id="imp-path" placeholder="脚本路径，例如 ~/bin/start-model">
        <textarea class="glass-input mono" id="imp-text" rows="5" placeholder="粘贴启动命令或脚本"></textarea>
        <div class="row" style="margin-top:8px;flex-wrap:wrap">
          <label class="btn small filebtn">选择脚本文件<input type="file" id="imp-file" hidden></label>
          <button class="btn small primary" id="imp-go" type="button">读取参数</button>
        </div>
      </div>
    </div>`;
}

function applyImport(r) {
  const prev = detail.profile?.load || {};
  const load = { engine: r.engine, extra_args: r.extra_args || [], ...r.values };
  if (r.draft_model) load.draft_model = r.draft_model;
  else if (prev.draft_model) load.draft_model = prev.draft_model;
  detail.profile = { ...(detail.profile || {}), load };
  detail._imported = r.source;
  detail._remembered = !!r.remembered;
  detail._importedCount = r.read ?? Object.keys(r.values || {}).length + (r.draft_model ? 1 : 0);
  detail._unresolved = r.unresolved || [];
  detail._importedValues = r.values || {};
  // Keep what was saved for anything the script left unreadable.
  for (const k of detail._unresolved) {
    if (k === "draft_model") continue;
    if (prev[k] !== undefined) load[k] = prev[k];
  }
  renderParams();
  // A remembered script changes what the next load uses: refresh the "current" card.
  if (r.remembered) refreshCurrentCard(detail.id);
}

async function refreshCurrentCard(id) {
  try {
    const fresh = await api(`/lmm/models/${encodeURIComponent(id)}`);
    if (!detail || detail.id !== id) return;
    detail.effective = fresh.effective;
    detail.running = fresh.running;
    const eng = engineFor(detail);
    const box = $("#cur-vals");
    if (!box) return;
    const tmp = document.createElement("div");
    tmp.innerHTML = currentCard(detail, detail.engine_params?.[eng] || { params: [] });
    box.innerHTML = tmp.querySelector("#cur-vals")?.innerHTML ?? box.innerHTML;
    $("#script-forget")?.addEventListener("click", forgetScript);
  } catch { /* the card keeps its old values */ }
}

async function forgetScript() {
  try {
    await api(`/lmm/models/${encodeURIComponent(detail.id)}/script`, { method: "DELETE", body: {} });
    toast("以后不再读这个启动脚本");
    await openDrawer(detail.id, "params");
  } catch (e) { toast(e.message, 5000); }
}

function wireImport() {
  const url = `/lmm/models/${encodeURIComponent(current)}/import`;
  $("#imp-scan").addEventListener("click", async () => {
    try { applyImport(await api(url, { body: { scan: true } })); }
    catch (e) { toast(e.message, 5000); }
  });
  $("#imp-open").addEventListener("click", () => { $("#imp-box").hidden = !$("#imp-box").hidden; });
  $("#imp-file").addEventListener("change", (e) => {
    const f = e.target.files?.[0];
    if (!f) return;
    const rd = new FileReader();
    rd.onload = () => { $("#imp-text").value = String(rd.result || ""); };
    rd.readAsText(f);
  });
  $("#script-forget")?.addEventListener("click", forgetScript);
  $("#imp-go").addEventListener("click", async () => {
    const path = $("#imp-path").value.trim();
    const body = path ? { path } : { command: $("#imp-text").value };
    try { applyImport(await api(url, { body })); }
    catch (e) { toast(e.message, 5000); }
  });
}

// The prompt cache as its own part of the estimate, so its share is easy to see.
function cacheText(c) {
  const size = gb(c.bytes);
  if (c.limit_mib < 0) return `提示缓存不限大小，按 ${size} 估算`;
  if (c.source === "auto") {
    const whole = gb(c.engine_default_mib * MiB);
    return c.bytes ? `提示缓存上限 ${size}（内存不够，已从引擎默认的 ${whole} 调小）` : `提示缓存已关闭（内存不够，引擎默认是 ${whole}）`;
  }
  if (!c.bytes) return c.source === "set" ? "提示缓存已关闭" : "";
  return `提示缓存上限 ${size}${c.source === "engine" ? "（引擎默认）" : ""}`;
}

function renderParams() {
  const d = detail;
  const eng = engineFor(d);
  const schema = d.engine_params?.[eng] || { params: [] };
  const load = d.profile?.load || {};
  const s = d.profile?.sampling || {};
  const effective = d.effective?.engine === eng ? d.effective.values : {};
  const hasProjector = d.mmproj || load.mmproj || effective?.mmproj;
  const fields = schema.params.filter((p) => hasProjector || (p.key !== "mmproj" && p.key !== "mmproj_cpu"));
  const draftVal = load.draft_model ?? "auto";
  const draftOpts = [...new Set(["auto", "none", ...(d.draft_candidates || []), draftVal])];
  const inst = d.instance;
  $("#d-body").innerHTML = `
    ${currentCard(d, schema)}
    <h4>加载参数</h4>
    <form id="pform" class="form">
      <label>推理引擎</label>
      <select class="glass-input" name="engine">${(d.engines || []).map((e) => `<option ${e === eng ? "selected" : ""}>${esc(e)}</option>`).join("")}</select>
      ${schema.has_draft ? `<label title="自动模式下，splash 使用本地 DFlash 草稿，llama.cpp 需手动选择。">草稿模型</label>
        <select class="glass-input" name="draft_model">${draftOpts.map((o) => `<option value="${esc(o)}" ${o === draftVal ? "selected" : ""}>${o === "auto" ? "自动" : o === "none" ? "不用" : esc(o)}</option>`).join("")}</select>` : ""}
      ${fields.map((p) => {
        const value = load[p.key] ?? (p.type === "bool" ? effective?.[p.key] : undefined);
        const hint = [p.key, p.help].filter(Boolean).join("\n");
        return `<label for="p_${esc(p.key)}" title="${esc(hint)}">${esc(p.label || p.key)}</label>${paramInput(p, value)}`;
      }).join("")}
      <label>额外命令行参数</label><input class="glass-input mono" name="extra_args" value="${esc((load.extra_args || []).join(" "))}" placeholder="原样追加到命令行">
    </form>
    <h4 title="客户端未指定时使用">默认采样参数</h4>
    <form id="sform" class="form">
      ${[["temperature", "温度"], ["top_p", "top_p"], ["top_k", "top_k"], ["min_p", "min_p"], ["repeat_penalty", "重复惩罚"], ["max_tokens", "最大输出 token"]]
        .map(([k, l]) => `<label>${l}</label><input class="glass-input" type="number" step="any" name="${k}" value="${esc(s[k] ?? "")}" placeholder="不设置">`).join("")}
      <label title="填 0 表示这个模型不自动卸载，全局设置也不影响它">闲置自动卸载（分钟）</label><input class="glass-input" type="number" name="idle" value="${esc(d.profile?.idle_unload_minutes ?? "")}" placeholder="${status?.residency?.idle_unload_minutes ? `客户端加载时按全局的 ${status.residency.idle_unload_minutes} 分钟` : "不卸载"}">
    </form>
    <details class="command"><summary>启动命令</summary><pre class="code" id="cmd">…</pre></details>
    <div id="est"></div>
    <div class="row" style="margin-top:14px">
      ${inst ? "" : '<button class="btn" id="load-once" title="按上面的加载参数运行，不保存设置">仅本次加载</button>'}
      <button class="btn" id="save">保存</button>
      <button class="btn primary" id="save-load">${inst ? "保存并重新加载" : "保存并加载"}</button>
    </div>`;
  const form = $("#pform");
  let previewVersion = 0;
  const preview = async () => {
    const version = ++previewVersion;
    try {
      const r = await api(`/lmm/models/${encodeURIComponent(current)}/preview`, { body: { params: collectLoad() } });
      if (!form.isConnected || version !== previewVersion) return;
      $("#cmd").textContent = r.command_line;
      const parts = [`预计占用 ${gb(r.est_memory_bytes)}`, `预算 ${gb(r.budget_bytes)}`, `已用 ${gb(r.in_use_bytes)}`];
      if (r.required_bytes > r.est_memory_bytes) parts.push(`至少需要 ${gb(r.required_bytes)} 预算`);
      if (r.other_programs_bytes) parts.push(`${programsText(r.other_programs)}，已从预算里扣除`);
      if (r.pressure_limited) parts.push("系统内存压力较高，已临时降低加载预算");
      if (r.kv_bytes) parts.push(`KV 缓存 ${gb(r.kv_bytes)}`);
      const cached = r.prompt_cache && cacheText(r.prompt_cache);
      if (cached) parts.push(cached);
      if (r.projector_bytes) parts.push(`视觉投影 ${gb(r.projector_bytes)}`);
      if (r.gpu) parts.push(`${r.gpu.adapter.name} 专用显存估算 ${gb(r.gpu.estimated_bytes)}，参考预算 ${gb(r.gpu.adapter.budget_bytes)}`);
      $("#est").innerHTML = parts.map((part) => `<span>${esc(part)}</span>`).join("");
      if (r.gpu?.over_budget) {
        const warning = document.createElement("div");
        warning.className = "warn-line";
        warning.textContent = gpuHint(r.gpu);
        $("#est").append(warning);
        const input = form.elements.p_gpu_layers;
        if (input) {
          const apply = document.createElement("button");
          apply.type = "button";
          apply.className = "btn small";
          apply.textContent = "填入建议层数";
          apply.onclick = () => { input.value = r.gpu.suggested_layers; preview(); };
          warning.append(" ", apply);
        }
      }
      if (r.memory_warning && !inst) {
        const warning = document.createElement("div");
        warning.className = "warn-line";
        warning.textContent = warnText(r.memory_warning);
        $("#est").appendChild(warning);
      }
    } catch (e) {
      if (!form.isConnected || version !== previewVersion) return;
      $("#cmd").textContent = "";
      $("#est").innerHTML = `<div class="fail">${esc(e.message)}</div>`;
    }
  };
  wireImport();
  form.addEventListener("change", (e) => {
    if (e.target.name === "engine") { detail.profile.load.engine = e.target.value; renderParams(); } else preview();
  });
  $("#save").addEventListener("click", () => saveProfile().then(refreshDetail).then(() => toast(inst ? "已保存，重新加载后生效" : "已保存")).catch((e) => toast(e.message)));
  $("#load-once")?.addEventListener("click", async (event) => {
    const button = event.currentTarget;
    const id = current;
    button.disabled = true;
    try {
      await loadModel(id, collectLoad());
      await tick();
      if (current === id && !$("#drawer").classList.contains("hidden")) await openDrawer(id, "monitor");
    } catch (e) { toast(e.message, 6000); }
    finally { button.disabled = false; }
  });
  $("#save-load").addEventListener("click", async () => {
    try {
      await saveProfile();
      if (detail.instance?.managed && !await unloadModel(current)) return;
      await loadModel(current);
      await tick();
    } catch (e) { toast(e.message, 6000); }
  });
  preview();
}

function collectLoad() {
  const f = $("#pform");
  const eng = f.elements.engine.value;
  const schema = detail.engine_params?.[eng] || { params: [] };
  const out = { engine: eng, extra_args: f.elements.extra_args.value.trim() ? f.elements.extra_args.value.trim().split(/\s+/) : [] };
  if (f.elements.draft_model) out.draft_model = f.elements.draft_model.value;
  const prev = detail.profile?.load || {};
  for (const p of schema.params) {
    const el = f.elements[`p_${p.key}`];
    if (!el) {
      // Keep saved or imported values for fields hidden on this engine.
      if (prev[p.key] !== undefined && prev[p.key] !== null && prev[p.key] !== "") out[p.key] = prev[p.key];
      continue;
    }
    if (p.type === "bool") { out[p.key] = el.checked; continue; }
    if (el.value === "") continue;
    out[p.key] = p.type === "int" ? parseInt(el.value, 10) : p.type === "float" ? parseFloat(el.value) : el.value;
  }
  return out;
}

// Refresh the parameter summary after saving.
async function refreshDetail() {
  const fresh = await api(`/lmm/models/${encodeURIComponent(current)}`);
  detail = fresh;
  renderParams();
}

async function saveProfile() {
  const sf = $("#sform").elements;
  const num = (v) => (v === "" ? null : Number(v));
  const profile = {
    load: collectLoad(),
    sampling: {
      temperature: num(sf.temperature.value), top_p: num(sf.top_p.value), top_k: num(sf.top_k.value),
      min_p: num(sf.min_p.value), repeat_penalty: num(sf.repeat_penalty.value), max_tokens: num(sf.max_tokens.value),
    },
    idle_unload_minutes: num(sf.idle.value),
  };
  detail.profile = await api(`/lmm/models/${encodeURIComponent(current)}/profile`, { method: "PUT", body: profile });
}

function renderTune() {
  $("#d-body").innerHTML = `
    <div class="row">
      <button class="btn" id="bench">开始测速</button>
      <span class="muted" id="bench-hint">测速需加载模型</span>
    </div>
    <h4>调参目标</h4>
    <div class="row">
      <select class="glass-input" id="goal" aria-label="调参目标"><option value="speed">最快生成速度</option><option value="context">最长上下文</option></select>
      <label for="trials">最多尝试</label>
      <input class="glass-input" type="number" id="trials" value="10" min="2" max="40" style="width:80px">
      <button class="btn primary" id="tune" title="反复加载模型并测速，手动采用结果">开始调参</button>
    </div>
    <p class="muted" id="tune-hint">调参前请卸载模型</p>
    <div id="job" style="margin-top:14px"></div>`;
  tuneButtons();
  $("#bench").addEventListener("click", () => runJob(`/lmm/models/${encodeURIComponent(current)}/bench`, {}));
  $("#tune").addEventListener("click", () =>
    runJob(`/lmm/models/${encodeURIComponent(current)}/autotune`, { goal: $("#goal").value, max_trials: parseInt($("#trials").value, 10) || 10 }));
}

// Speed tests need a loaded model and tuning an unloaded one. Called again when the
// model's state changes, so the chosen goal, trial count and any job output stay.
function tuneButtons() {
  const bench = $("#bench"), tune = $("#tune");
  if (!bench || !tune || !detail) return;
  const loaded = detail.instance?.state === "ready";
  bench.disabled = !loaded;
  $("#bench-hint").hidden = loaded;
  tune.disabled = !!detail.instance;
  $("#tune-hint").hidden = !detail.instance;
}

async function runJob(path, body) {
  const box = $("#job") || $("#d-body");
  try {
    const { job } = await api(path, { body });
    for (;;) {
      // Listen before reading, so an event that arrives during the read isn't missed.
      // The timeout covers a closed event stream.
      const next = nextEvent((e) => e.job_id === job, eventStream.connected ? 5000 : 1000);
      const j = await api(`/lmm/jobs/${job}`);
      box.innerHTML = jobHtml(j);
      if (j.status !== "running") {
        const apply = $("#apply");
        if (apply) apply.addEventListener("click", async () => {
          apply.disabled = true;
          try {
            const profile = { ...detail.profile, load: { ...detail.profile.load, ...j.result.best } };
            detail.profile = await api(`/lmm/models/${encodeURIComponent(current)}/profile`, { method: "PUT", body: profile });
            toast("已采用，下次加载时生效");
          } catch (e) {
            toast(e.message, 5000);
            apply.disabled = false;
          }
        });
        break;
      }
      await next;
    }
  } catch (e) { box.innerHTML = `<p style="color:var(--bad)">${esc(e.message)}</p>`; }
}

function jobHtml(j) {
  const lines = (j.progress || []).map((l) => `<div>${esc(logText(l))}</div>`).join("");
  let res = "";
  if (j.status === "failed") res = `<p style="color:var(--bad)">${esc(logText(j.error))}</p>`;
  if (j.status === "done" && j.result) {
    const r = j.result;
    if (r.decode_tps !== undefined) {
      res = `<dl class="kv"><dt>生成速度</dt><dd>${r.decode_tps?.toFixed?.(1) ?? "–"} token/秒</dd><dt>首个 token</dt><dd>${r.ttft_ms?.toFixed?.(0) ?? "–"} 毫秒</dd>
        <dt>预填充速度</dt><dd>${r.prefill_tps?.toFixed?.(0) ?? "–"} token/秒</dd><dt>草稿接受率</dt><dd>${r.draft_acceptance != null ? (r.draft_acceptance * 100).toFixed(0) + "%" : "–"}</dd></dl>`;
    } else if (r.best) {
      res = `<p>最佳参数：<code>${esc(JSON.stringify(r.best))}</code></p><button class="btn primary" id="apply">采用这组参数</button>`;
    }
  }
  return `<div class="glass-inset logs" style="min-height:120px">${lines || "开始…"}</div>${res}`;
}

let logsRun = 0;
async function renderLogs() {
  $("#d-body").innerHTML = `<div class="glass-inset logs" id="logbox">…</div>`;
  // Only the newest logs tab polls; an older loop stops at its next turn.
  const run = ++logsRun;
  const id = current;
  const pull = async () => {
    if (run !== logsRun || tab !== "logs" || current !== id) return;
    if (document.hidden) { setTimeout(pull, 1500); return; }
    try {
      const r = await api(`/lmm/models/${encodeURIComponent(id)}/logs`);
      const box = $("#logbox");
      if (!box || run !== logsRun) return;
      const stick = box.scrollTop + box.clientHeight >= box.scrollHeight - 20;
      box.textContent = logText(r.lines.join("\n")) || "暂无输出";
      if (stick) box.scrollTop = box.scrollHeight;
    } catch { const box = $("#logbox"); if (box && run === logsRun) box.textContent = "模型未加载"; return; }
    setTimeout(pull, 1500);
  };
  pull();
}
