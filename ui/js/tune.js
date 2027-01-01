"use strict";
// The drawer's auto-tune tab: speed test, tuning with live progress, results and history.
// Part of the built-in UI: index.html loads these files in order and they share one global scope.

const GOALS = { speed: "最快生成速度", ttft: "最快出首个 token", balanced: "均衡（速度和首个 token 各占一半）", context: "最长上下文" };
// The running speed test or tuning of any model, as far as this page knows: { id, model_id }.
let tuneJob = null;
// Only the newest loop that follows a job draws; an older one stops at its next turn.
let tuneRun = 0;
let tuneRecords = [];

function renderTune() {
  tuneJob = null;
  tuneRecords = [];
  if (detail.embedding) {
    $("#d-body").innerHTML = '<p class="muted">测速和自动调参量的是生成文字的速度，嵌入模型不生成文字，所以用不上。</p>';
    return;
  }
  $("#d-body").innerHTML = `
    <div class="card">
      <h4 aria-level="3">测速</h4>
      <div class="row tune-go"><span class="muted" id="bench-hint">测速需加载模型</span><button class="btn" id="bench">开始测速</button></div>
    </div>
    <div class="card">
    <h4 aria-level="3">调参目标</h4>
    <div class="row tune-form">
      <select class="field" id="goal" aria-label="调参目标">${Object.entries(GOALS).map(([k, v]) => `<option value="${k}">${v}</option>`).join("")}</select>
      <span class="tune-count"><label for="trials">最多尝试</label>
        <input class="field" type="number" id="trials" value="10" min="2" max="40"><span>组</span></span>
      <span class="tune-count"><label for="repeats" title="取中位数。前两次结果接近时不再测第三次。测速也按这个次数。">每组最多测</label>
      <input class="field" type="number" id="repeats" title="取中位数。前两次结果接近时不再测第三次。测速也按这个次数。" value="3" min="1" max="5"><span>次</span></span>
    </div>
    <div class="row tune-go"><p class="muted" id="tune-hint">调参前请卸载模型</p><button class="btn primary" id="tune" title="反复加载模型并测速，手动采用结果">开始调参</button></div>
    <p class="muted" id="tune-other" hidden></p>
    </div>
    <div id="job"></div>
    <p class="sr-only" id="tune-said" role="status"></p>
    <div id="tune-history"></div>`;
  tuneButtons();
  const url = (action) => `/lmm/models/${encodeURIComponent(current)}/${action}`;
  const count = (id, min, max, fallback) => Math.min(max, Math.max(min, parseInt($(id).value, 10) || fallback));
  const repeats = () => count("#repeats", 1, 5, 3);
  $("#bench").addEventListener("click", () => startJob(url("bench"), { repeats: repeats() }));
  $("#tune").addEventListener("click", () =>
    startJob(url("autotune"), { goal: $("#goal").value, max_trials: count("#trials", 2, 40, 10), repeats: repeats() }));
  const run = ++tuneRun;
  resumeJob(run);
  loadTuneHistory();
}

// Speed tests need a loaded model and tuning an unloaded one, and only one of either runs
// at a time. Called again when the model's state changes, so the chosen goal, trial count
// and any job output stay.
function tuneButtons() {
  const bench = $("#bench"), tune = $("#tune");
  if (!bench || !tune || !detail) return;
  const loaded = detail.instance?.state === "ready";
  bench.disabled = !loaded || !!tuneJob;
  $("#bench-hint").hidden = loaded;
  tune.disabled = !!detail.instance || !!tuneJob;
  $("#tune-hint").hidden = !detail.instance;
  const other = $("#tune-other");
  other.hidden = !tuneJob || tuneJob.model_id === current;
  if (!other.hidden) other.textContent = `${tuneJob.model_id} 正在测速或调参，结束后才能开始，不然两边的结果都不准。`;
}

const tuneShown = (run) => run === tuneRun && tab === "tune" && !!$("#job");

function jobError(message) {
  const text = logText(message);
  if (/^unload .* first/.test(text)) return "调参前请先卸载模型。";
  if (/^model not available/.test(text)) return "模型没有加载，加载后再测速。";
  if (/was loaded by a client while tuning/.test(text)) return "刚开始调参就有客户端加载了这个模型，没有测成。请卸载后再试。";
  if (/more than the memory budget/.test(text)) return "已加载的模型和其他程序占用后，剩下的内存预算不够，没有加载。可以先卸载其他模型再试。";
  if (/took the memory while tuning/.test(text)) return "刚开始调参，内存就被别的模型或程序占用了，没有测成。空出内存后再试。";
  const start = text.match(/^the starting parameters don't load: ([\s\S]*)/);
  if (start) return "现在的参数加载不了：" + jobError(start[1]);
  const hint = loadHint(text);
  if (hint) return hint;
  if (/^engine exited/.test(text)) return "引擎启动后退出了，可以在引擎输出里找原因。";
  if (/^benchmark request failed/.test(text)) return "测速请求出错了：" + text.replace(/^benchmark request failed /, "");
  if (/returned no text/.test(text)) return "模型没有输出任何文字，测不出速度。";
  if (/stopped unexpectedly/.test(text)) return "管理器内部出错，这次没有做完。请再试一次。";
  return text;
}

async function startJob(path, body) {
  const box = $("#job");
  const run = ++tuneRun;
  const model = current;
  $("#bench").disabled = $("#tune").disabled = true;
  try {
    const { job } = await api(path, { body });
    if (tuneShown(run)) await followJob(job, model, run);
  } catch (e) {
    if (!tuneShown(run)) return;
    const running = e.code === "tune_busy" && e.details;
    tuneJob = running ? { id: running.job, model_id: running.model_id } : null;
    box.innerHTML = running ? "" : `<p class="bad-text">${esc(jobError(e.message))}</p>`;
    tuneButtons();
    if (running) followJob(running.job, running.model_id, run);
  }
}

// A job started before the tab was opened (or in another window) shows up again here.
async function resumeJob(run) {
  try {
    const { jobs } = await api("/lmm/jobs");
    const j = jobs.find((x) => x.status === "running" && ["bench", "autotune"].includes(x.kind));
    if (j && tuneShown(run)) { await followJob(j.id, j.model_id, run); return; }
    // A failed run leaves no history, so say so when it happened while this tab was closed.
    const last = jobs.find((x) => x.model_id === current && ["bench", "autotune"].includes(x.kind));
    if (last?.status !== "failed") return;
    const failed = await api(`/lmm/jobs/${last.id}`);
    if (tuneShown(run)) showJobResult(failed);
  } catch { /* The status poll tells the user when the manager is unreachable. */ }
}

// Draws a job until it ends. For another model's job it only waits, to free the buttons.
async function followJob(id, model, run) {
  tuneJob = { id, model_id: model };
  tuneButtons();
  const mine = model === current;
  if (mine) {
    $("#job").innerHTML = `<div class="inset panel" id="tune-progress">
        <div class="row between tune-now"><span id="tune-step">开始…</span><button class="btn small" id="tune-cancel">取消</button></div>
        <div class="bar" id="tune-meter" role="progressbar" aria-label="调参进度" aria-valuemin="0" aria-valuemax="100" aria-valuenow="0"><div id="tune-bar"></div></div>
      </div><div id="tune-trials"></div>`;
    // Starting disabled the button that had the focus.
    if (adrift() && ["bench", "tune"].includes(lastFocus?.id)) $("#tune-cancel").focus();
    $("#tune-cancel").addEventListener("click", async (e) => {
      const button = e.currentTarget;
      button.disabled = true;
      button.textContent = "正在取消…";
      try { await api(`/lmm/jobs/${id}/cancel`, { body: {} }); }
      catch (err) { if (err.code !== "job_not_running") { toastError(err.message, 5000); button.disabled = false; button.textContent = "取消"; } }
    });
  }
  let failures = 0;
  while (tuneShown(run)) {
    // Listen before reading, so an event that arrives during the read isn't missed.
    // The timeout covers a closed event stream.
    const next = nextEvent((e) => e.job_id === id, eventStream.connected ? 5000 : 1000);
    let j;
    try {
      j = await api(`/lmm/jobs/${id}`);
      failures = 0;
    } catch (e) {
      // Gone after a restart of the manager; otherwise try again for a while.
      if (e.code === "unknown_job" || ++failures > 10) j = { status: "failed", error: e.code === "unknown_job" ? "管理器重启过，这次没有做完。" : e.message };
    }
    if (!tuneShown(run)) return;
    if (j && j.status !== "running") {
      tuneJob = null;
      tuneButtons();
      if (mine) showJobResult(j);
      loadTuneHistory();
      return;
    }
    if (j && mine) showJobProgress(j);
    await next;
  }
}

function paramText(engine, changed) {
  const params = detail?.engine_params?.[engine]?.params || [];
  const label = (k) => params.find((p) => p.key === k)?.label || k;
  const value = (v) => ({ true: "开", on: "开", false: "关", off: "关" })[String(v)] ?? (typeof v === "number" ? fmtNum(v) : v);
  return Object.entries(changed || {}).map(([k, v]) => `${label(k)} ${value(v)}`).join("，");
}

function showJobProgress(j) {
  const d = j.detail;
  if (!d) return;
  const run = d.repeats > 1 ? `（第 ${d.run} 次，最多 ${d.repeats} 次）` : "";
  const phase = { loading: "正在加载", warmup: "正在预热", measuring: "正在测速" + run, stopping: "正在停止引擎" }[d.phase] || "";
  const what = paramText(d.engine?.id, d.changed) || "现在的参数";
  $("#tune-step").textContent = d.trial ? `第 ${d.trial} 组，最多 ${d.planned} 组：${what}，${phase}` : phase;
  // Screen readers hear each combination, not every run.
  if (d.trial) tuneSay(`第 ${d.trial} 组，最多 ${d.planned} 组：${what}`);
  // Loading counts as one step of a combination, each run as another.
  const step = d.phase === "loading" ? 0 : d.phase === "warmup" ? 1 : d.run + 0.5;
  const part = Math.min(step / (d.repeats + 1.5), 1);
  const percent = (100 * (d.trial ? (d.trial - 1 + part) / d.planned : part)).toFixed(0);
  $("#tune-bar").style.width = percent + "%";
  $("#tune-meter").setAttribute("aria-valuenow", percent);
  if (d.trials?.length) setHtml($("#tune-trials"), trialTable(d, "现在的参数"));
}

function tuneSay(text) {
  const said = $("#tune-said");
  if (said) setText(said, text);
}

function showJobResult(j) {
  keepFocus($("#job"), () => drawJobResult(j), () => [$("#tune"), $("#bench")].find(usable));
  tuneSay($("#job .tune-headline, #job > p, #job dl")?.textContent || "");
}

function drawJobResult(j) {
  const box = $("#job");
  if (j.status === "failed") {
    const lines = logText(j.error).split("\n").filter((l) => l.trim());
    const more = lines.length > 1 ? `<details class="small fail"><summary>引擎输出</summary><pre class="fail-log" tabindex="0" role="group" aria-label="引擎输出">${esc(lines.slice(-20).join("\n"))}</pre></details>` : "";
    box.innerHTML = `<p class="bad-text">${esc(jobError(j.error).split("\n")[0])}</p>${more}`;
    return;
  }
  if (!j.result) { box.innerHTML = `<p class="muted">已取消。</p>`; return; }
  if (j.kind === "bench") { box.innerHTML = benchHtml(j.result); return; }
  box.innerHTML = recordHtml(j.result, "现在");
  bindAdopt(box, j.result);
}

const pct = (x) => `${Math.abs(x * 100).toFixed(Math.abs(x) < 0.0995 ? 1 : 0).replace(/\.0$/, "")}%`;
// 1 (no difference) when either figure is missing, as the manager counts it.
const times = (a, b) => (a > 0 && b > 0 ? a / b : 1);
// 1.12 → "快 12%". Under half a percent reads as no difference.
const faster = (ratio) => (!ratio || Math.abs(ratio - 1) < 0.005 ? "一样快" : ratio > 1 ? `快 ${pct(ratio - 1)}` : `慢 ${pct(1 - ratio)}`);
// A shorter time: 0.8 → "短 20%".
const shorter = (ratio) => (!ratio || Math.abs(ratio - 1) < 0.005 ? "一样" : ratio < 1 ? `短 ${pct(1 - ratio)}` : `长 ${pct(ratio - 1)}`);

function benchHtml(r) {
  // The newest saved test of the same engine before this one.
  const last = tuneRecords.find((x) => x.kind === "bench" && x.id !== r.record_id && x.bench && x.engine?.id === r.engine?.id);
  const compare = last ? `，比上次${faster(times(r.decode_tps, last.bench.decode_tps))}` : "";
  return `<dl class="kv"><dt>生成速度</dt><dd>${fmtTps(r.decode_tps)} token/秒${compare}</dd><dt>首个 token</dt><dd>${fmtMs(r.ttft_ms)}</dd>
    <dt>预填充速度</dt><dd>${r.prefill_tps != null ? r.prefill_tps.toFixed(0) : "–"} token/秒</dd>
    <dt>草稿接受率</dt><dd>${r.draft_acceptance != null ? (r.draft_acceptance * 100).toFixed(0) + "%" : "–"}</dd>
    <dt>峰值内存</dt><dd>${gb(r.peak_memory_bytes)}</dd><dt>测量次数</dt><dd>${r.runs?.length || 1} 次，取中位数</dd></dl>`;
}

// One row per combination; the first is what the others are compared with.
function trialTable(r, baseName) {
  const context = r.goal === "context";
  const base = context ? null : r.trials?.[0]?.bench;
  const gap = base ? ' <span class="diff"></span>' : "";
  const vram = r.trials.some((t) => t.bench?.peak_vram_bytes);
  const rows = r.trials.map((t, i) => {
    const name = esc(paramText(r.engine?.id, t.changed) || baseName) + (i === r.best_index ? ` <span class="pill ok">最好</span>` : "");
    const b = t.bench;
    if (!b) {
      const why = esc(jobError(t.error || "没有结果").split("\n")[0]);
      const more = String(t.error || "").includes("\n") ? `<details class="small"><summary>${why}</summary><pre class="fail-log" tabindex="0" role="group" aria-label="引擎输出">${esc(logText(t.error))}</pre></details>` : why;
      return `<tr><td>${name}</td><td colspan="${vram ? 4 : 3}" class="muted tune-error">${more}</td></tr>`;
    }
    // The first row keeps the same room, so the figures stay in line.
    const diff = (text) => (base ? ` <span class="muted diff">${i > 0 ? text : ""}</span>` : "");
    const runs = (b.runs || []).map((x) => fmtTps(x.decode_tps)).join("、");
    const spill = b.peak_shared_vram_bytes >= 1024 ** 3
      ? ` <span class="pill bad" title="超过专用显存，溢出到 Windows 共享显存">溢出 ${gb(b.peak_shared_vram_bytes)}<span class="sr-only">，超过专用显存，溢出到 Windows 共享显存</span></span>`
      : "";
    return `<tr${i === r.best_index ? ' class="live"' : ""}><td>${name}</td>
      <td class="n" title="各次：${runs} token/秒">${fmtTps(b.decode_tps)}${(b.runs || []).length > 1 ? `<span class="sr-only">（各次：${runs}）</span>` : ""}${diff(faster(times(b.decode_tps, base?.decode_tps)))}</td>
      <td class="n">${fmtMs(b.ttft_ms)}${diff(shorter(times(b.ttft_ms, base?.ttft_ms)))}</td>
      <td class="n">${gb(b.peak_memory_bytes)}</td>${vram ? `<td class="n">${gb(b.peak_vram_bytes)}${spill}</td>` : ""}</tr>`;
  }).join("");
  return `<div class="mon-table tune-table"><table aria-label="各组参数的测速结果"><thead><tr>${tableHead("参数", { n: `生成速度（token/秒）${gap}` }, { n: `首个 token${gap}` }, { n: "峰值内存" }, ...(vram ? [{ n: "峰值显存" }] : []))}</tr></thead><tbody>${rows}</tbody></table></div>`;
}

// The outcome in one sentence. `now` is "现在" for a fresh result, "当时" for an old one.
function tuneHeadline(r, now) {
  const best = r.trials[r.best_index];
  const only = r.trials.length === 1 && r.goal !== "context" ? `只测完了${now}的参数，还没有和别的比较。` : "只比较了测完的几组。";
  const why = r.interrupted_by === "memory" ? "内存被别的模型或程序占用了" : "有客户端加载了这个模型";
  const rest = { cancelled: "已取消，" + only, interrupted: `${why}，提前结束，${only}` }[r.status]
    || (r.complete ? "" : "到了最多尝试的组数，还有没试的值。");
  if (!best) return (r.status === "cancelled" ? "已取消，还没有测完任何一组。" : "没有一档能加载，请看下面的原因。");
  if (r.goal === "context") {
    if (best.context && best.context === r.base_context) return `${now}的上下文 ${fmtNum(best.context)} 已经是能加载的最长一档。${rest}`;
    const was = r.base_context ? `，${now}是 ${fmtNum(r.base_context)}` : "";
    return `能加载的最长上下文是 ${fmtNum(best.context ?? Object.values(best.changed)[0])}${was}。${rest}`;
  }
  if (!r.best_index && r.trials.length === 1) return r.complete ? "这个模型用的引擎没有别的值可以试。" : rest;
  if (!r.best_index) return `${now}的参数已经是${r.complete ? "" : "试过的里面"}最好的，没有更好的组合。${rest}`;
  const base = r.trials[0].bench;
  const speed = `生成速度比${now}${faster(times(best.bench.decode_tps, base.decode_tps))}`;
  const ttft = `首个 token 的等待时间比${now}${shorter(times(best.bench.ttft_ms, base.ttft_ms))}`;
  const text = { speed, ttft, balanced: `综合比${now}快 ${pct(r.gain - 1)}：${speed}，${ttft}` }[r.goal];
  return `${text}。${rest}`;
}

// The values were found on the record's engine; another one may not have these parameters.
const sameEngine = (r) => !detail || engineFor(detail) === r.engine?.id;
const canAdopt = (r) => r.trials[r.best_index] && (r.goal === "context" ? r.trials[r.best_index].context !== r.base_context : r.best_index > 0);

function recordHtml(r, now) {
  r = { ...r, trials: r.trials || [] };
  const adopt = canAdopt(r) && !sameEngine(r)
    ? `<p class="muted">这个结果是用 ${esc(r.engine?.name || r.engine?.id)} 测的，换回这个引擎后才能采用。</p>`
    : canAdopt(r)
    ? `<div class="row tune-adopt"><span>${esc(paramText(r.engine?.id, r.trials[r.best_index].changed))}</span><button class="btn primary" data-adopt>采用这组参数</button></div>`
    : "";
  return `<p class="tune-headline">${esc(tuneHeadline(r, now))}</p>${adopt}${r.trials.length ? trialTable(r, `${now}的参数`) : ""}`;
}

// Saves only what the button's row lists, on top of the settings saved now: other edits
// made since the run stay, and so does an import the user hasn't saved yet.
function bindAdopt(box, r) {
  $("[data-adopt]", box)?.addEventListener("click", async (e) => {
    const button = e.currentTarget;
    const id = detail.id;
    const url = `/lmm/models/${encodeURIComponent(id)}/profile`;
    const { changed } = r.trials[r.best_index];
    button.disabled = true;
    try {
      const now = await api(url);
      const saved = await api(url, { method: "PUT", body: { ...now, load: { ...now.load, ...changed } } });
      if (detail?.id === id) {
        detail.profile = detail._imported ? { ...detail.profile, load: { ...detail.profile.load, ...changed } } : saved;
        refreshCurrentCard(id);
      }
      toast("已采用，下次加载时生效");
    } catch (err) {
      toastError(err.message, 5000);
      button.disabled = false;
    }
  });
}

async function loadTuneHistory() {
  const id = current;
  if (!id) return;
  let records;
  try { ({ records } = await api(`/lmm/models/${encodeURIComponent(id)}/tune-history`)); } catch { return; }
  const box = $("#tune-history");
  if (!box || current !== id) return;
  tuneRecords = records;
  if (!records.length) { box.innerHTML = ""; return; }
  const row = (r, i) => {
    const best = r.kind === "bench" ? r.bench : r.trials?.[r.best_index]?.bench;
    const goal = r.kind === "bench" ? "测速" : `调参：${(GOALS[r.goal] || r.goal || "").replace(/（.*/, "")}`;
    const when = new Date(r.at * 1000).toLocaleString("zh-CN", { month: "numeric", day: "numeric", hour: "2-digit", minute: "2-digit", hour12: false });
    const engine = [r.engine?.name, r.engine?.version].filter(Boolean).join("\n");
    const gain = r.best_index > 0 && r.gain ? ` <span class="muted">${r.goal === "ttft" ? shorter(1 / r.gain) : faster(r.gain)}</span>` : "";
    return `<tr><td>${when}</td><td>${esc(goal)}${{ cancelled: "（已取消）", interrupted: "（提前结束）" }[r.status] || ""}${gain}</td><td class="n">${fmtTps(best?.decode_tps)}</td><td class="n">${fmtMs(best?.ttft_ms)}</td>
      <td class="n">${gb(best?.peak_memory_bytes)}</td><td title="${esc(engine)}" class="tune-engine">${esc(r.engine?.version || r.engine?.name || "–")}</td>
      <td><button type="button" class="btn small" data-rec="${i}" data-when="${when}" aria-label="详情：${when}" aria-expanded="false">详情</button></td></tr>`;
  };
  const head = tableHead("时间", "内容", { n: "生成速度（token/秒）" }, { n: "首个 token" }, { n: "峰值内存" }, "引擎版本");
  keepFocus(box, () => {
    box.innerHTML = `<h4 aria-level="3">历史</h4><div class="mon-table"><table aria-label="测速和调参的历史"><thead><tr>${head}<th scope="col"><span class="sr-only">操作</span></th></tr></thead>
    <tbody>${records.map(row).join("")}</tbody></table></div>`;
  });
  box.querySelectorAll("[data-rec]").forEach((b) => b.addEventListener("click", () => toggleRecord(b, tuneRecords[b.dataset.rec])));
}

// Speeds measured on another version of the engine may not hold any more.
function engineChangedHtml(r) {
  const now = status?.engines?.find((e) => e.id === r.engine?.id)?.version;
  if (!now || !r.engine.version || now === r.engine.version) return "";
  const short = (v) => v.replace(/^version:\s*/i, "");
  return `<p class="muted">这次结果是用 ${esc(short(r.engine.version))} 测的，现在是 ${esc(short(now))}，速度可能不一样了。</p>`;
}

// Opens a saved record under its row, or folds it away.
function toggleRecord(button, r) {
  const tr = button.closest("tr");
  const open = tr.nextElementSibling?.classList.contains("tune-record");
  button.setAttribute("aria-expanded", String(!open));
  button.textContent = open ? "详情" : "收起";
  button.setAttribute("aria-label", `${button.textContent}：${button.dataset.when}`);
  if (open) { tr.nextElementSibling.remove(); return; }
  const cell = document.createElement("tr");
  cell.className = "tune-record";
  const { engine, draft_model: draft, extra_args: extra, ...values } = r.params || {};
  const loaded = [paramText(r.engine?.id, values), draft && `草稿模型 ${draft}`, extra?.length && `额外参数 ${extra.join(" ")}`].filter(Boolean).join("，");
  const body = r.kind === "bench"
    ? `<p class="muted">${esc(loaded ? "当时的参数：" + loaded : "当时没有自己设的参数，都用默认值。")}</p>`
    : recordHtml(r, "当时");
  cell.innerHTML = `<td colspan="7">${engineChangedHtml(r)}${body}</td>`;
  tr.after(cell);
  bindAdopt(cell, r);
}
