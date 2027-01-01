"use strict";
// The drawer's live monitor: stat tiles and charts.
// Part of the built-in UI: index.html loads these files in order and they share one global scope.

// A smooth line through the points (Catmull-Rom drawn as cubic Béziers).
function smoothPath(pts) {
  if (!pts.length) return "";
  if (pts.length === 1) return `M${pts[0][0]},${pts[0][1]}`;
  let d = `M${pts[0][0].toFixed(1)},${pts[0][1].toFixed(1)}`;
  for (let i = 0; i < pts.length - 1; i++) {
    const p0 = pts[i - 1] || pts[i], p1 = pts[i], p2 = pts[i + 1], p3 = pts[i + 2] || p2;
    const c1 = [p1[0] + (p2[0] - p0[0]) / 6, p1[1] + (p2[1] - p0[1]) / 6];
    const c2 = [p2[0] - (p3[0] - p1[0]) / 6, p2[1] - (p3[1] - p1[1]) / 6];
    d += ` C${c1[0].toFixed(1)},${c1[1].toFixed(1)} ${c2[0].toFixed(1)},${c2[1].toFixed(1)} ${p2[0].toFixed(1)},${p2[1].toFixed(1)}`;
  }
  return d;
}

// Small trend line for a stat tile. `values` oldest first; nulls are skipped.
function sparkline(values, color = "var(--t1)") {
  const v = values.filter((x) => x != null && isFinite(x));
  if (v.length < 2) return `<svg class="spark" aria-hidden="true" viewBox="0 0 120 32" preserveAspectRatio="none"></svg>`;
  const max = Math.max(...v) || 1, min = Math.min(0, ...v);
  const pts = v.map((x, i) => [(i / (v.length - 1)) * 120, 30 - ((x - min) / (max - min || 1)) * 26]);
  const line = smoothPath(pts);
  const id = "g" + Math.random().toString(36).slice(2, 8);
  return `<svg class="spark" aria-hidden="true" viewBox="0 0 120 32" preserveAspectRatio="none">
    <defs><linearGradient id="${id}" x1="0" x2="0" y1="0" y2="1"><stop offset="0" style="stop-color:${color};stop-opacity:.26"/><stop offset="1" style="stop-color:${color};stop-opacity:0"/></linearGradient></defs>
    <path d="${line} L120,32 L0,32 Z" fill="url(#${id})"/><path d="${line}" fill="none" style="stroke:${color}" stroke-width="1.8" vector-effect="non-scaling-stroke"/></svg>`;
}

// A chart label in HTML over the stretched SVG, so the text keeps its shape.
// x is a percentage of the width, y the top in pixels.
function axLabel(text, x, y, anchor = "start") {
  return `<span class="ax ${anchor}" style="left:${x.toFixed(2)}%;top:${y.toFixed(0)}px">${esc(text)}</span>`;
}

// A request's time, with the date when it wasn't today.
function whenText(ms) {
  const d = new Date(ms), now = new Date();
  if (d.toDateString() === now.toDateString()) return clock(ms);
  const day = `${d.getMonth() + 1}/${d.getDate()}`;
  return `${d.getFullYear() === now.getFullYear() ? day : `${d.getFullYear()}/${day}`} ${clock(ms)}`;
}

// The generation speed of a finished request. A reply sent in one piece often carries no
// timing, so its "–" explains why and gives the average over the whole request.
function speedCell(r) {
  if (r.gen_tps != null || r.stream || !r.completion_tokens || !r.duration_ms) return fmtTps(r.gen_tps);
  const average = fmtTps(r.completion_tokens / (r.duration_ms / 1000));
  return `<span class="hint" title="引擎没报生成时间，无法单独算出生成速度。整个请求平均 ${average} tok/s，含读提示。">–<span class="sr-only">（整个请求平均 ${average} tok/s）</span></span>`;
}

const RUN_TAG = { test: "测试", bench: "测速", tune: "调参" };
function resultPill(r) {
  if (r.result === "failed" || r.error) {
    const http = r.status === 0 ? "引擎没有响应" : r.status ? `HTTP ${r.status}` : "";
    return `<span class="pill bad" tabindex="0" title="${esc([logText(r.error), http].filter(Boolean).join("\n"))}">出错</span>`;
  }
  return r.result === "stopped" || r.aborted ? `<span class="pill">已停止</span>` : `<span class="pill ok">完成</span>`;
}

function anatomyParts(a, cached, promptTotal) {
  if (!a) return [];
  const parts = [];
  if (a.system_tokens) parts.push(`系统约 ${fmtNum(a.system_tokens)}`);
  if (a.tool_count || a.tools_tokens) {
    parts.push(`工具 ${fmtNum(a.tool_count)} 个约 ${fmtNum(a.tools_tokens)}`);
  }
  if (a.history_tokens) parts.push(`对话约 ${fmtNum(a.history_tokens)}`);
  if (a.image_count) parts.push(`图片 ${fmtNum(a.image_count)} 张`);
  if (cached > 0 && promptTotal > 0) {
    const pct = Math.min(100, Math.round((cached / promptTotal) * 100));
    parts.push(`缓存命中 ${pct}%`);
  }
  return parts;
}

function promptTooltip(r) {
  const lines = [];
  if (r.cached_tokens) lines.push(`其中缓存命中 ${fmtNum(r.cached_tokens)}`);
  const parts = anatomyParts(r.anatomy, 0, 0);
  if (parts.length) lines.push(`输入构成：${parts.join("，")}`);
  return lines.join("\n");
}

function diagText(diag) {
  switch (diag.code) {
    case "vram_spilled":
      return `有 ${gb(diag.shared_bytes)} 溢出到 Windows 共享显存（专用显存 ${gb(diag.dedicated_bytes)}），速度可能大幅下降。建议调小上下文、量化 KV 缓存（q8_0 或 q4_0）或减少 GPU 层数，然后重新加载。`;
    case "heavy_tools": {
      const pct = diag.prompt_tokens > 0 && diag.tools_tokens
        ? Math.min(100, Math.round((diag.tools_tokens / diag.prompt_tokens) * 100))
        : 0;
      return `本次请求携带 ${fmtNum(diag.tool_count)} 个工具定义（约 ${fmtNum(diag.tools_tokens)} token${pct ? `，占输入约 ${pct}%` : ""}）。工具定义会占用上下文，没命中缓存时读提示也更慢。可以在客户端里关闭不用的 MCP 或插件。`;
    }
    case "cache_miss":
      return `连续长输入（${fmtNum(diag.prompt_tokens)} token）几乎未命中提示缓存（仅命中 ${fmtNum(diag.cached_tokens)}）。可检查客户端是否每轮改动系统提示或工具顺序，并确认加载参数里没有关闭提示缓存。`;
    case "context_near_full":
      return `当前上下文已使用约 ${diag.context_pct}%（${fmtNum(diag.prompt_tokens)} token），继续对话可能触发截断或降速，建议新建会话或由客户端压缩历史。`;
    default:
      return diag.message;
  }
}

// Columns of figures are right-aligned with their heading: { n: "输入" }.
const tableHead = (...names) => names.map((name) => (name.n ? `<th scope="col" class="n">${name.n}</th>` : `<th scope="col">${name}</th>`)).join("");
// A cell's hover text again, for screen readers only.
const alsoSaid = (tip) => (tip ? `<span class="sr-only">（${esc(tip.replace(/\n/g, "，"))}）</span>` : "");

// Rows of finished requests, for the monitor and the usage page.
// `extra(r)` adds cells after the time, `live` holds rows to put first.
function requestTable(rows, { live = "", extraHead = [], extra = () => "", apiHead = "来源", label = "最近请求" } = {}) {
  return `<table aria-label="${label}"><tr>${tableHead("时间", ...extraHead, apiHead, ...["输入", "输出", "首字", "速度", "耗时"].map((n) => ({ n })), "结果")}</tr>${live}${rows.map((r) => {
        const tip = promptTooltip(r);
        const toolBadge = r.anatomy?.tools_tokens >= 8000
          ? `<span class="tag warn" title="携带 ${fmtNum(r.anatomy.tool_count)} 个工具定义，约 ${fmtNum(r.anatomy.tools_tokens)} token">${fmtNum(r.anatomy.tool_count)} 工具</span> `
          : "";
        return `<tr>
        <td>${whenText(r.started_ms)}${RUN_TAG[r.kind] ? ` <span class="tag">${RUN_TAG[r.kind]}</span>` : ""}</td>${extra(r)}<td>${esc(API_NAME[r.api] || r.api)}${r.stream ? "" : " <span class='muted'>整段</span>"}</td>
        <td class="n"${tip ? ` title="${esc(tip)}"` : ""}>${toolBadge}${fmtNum(r.prompt_tokens)}${r.approx_prompt ? "<span class='muted' title='引擎没报数（多半是请求中途停止了），按文字长度估算'>≈</span>" : ""}${alsoSaid(tip)}</td><td class="n">${fmtNum(r.completion_tokens)}${r.approx_tokens ? "<span class='muted'>≈</span>" : ""}</td>
        <td class="n">${fmtMs(r.ttft_ms)}</td><td class="n"><b>${speedCell(r)}</b></td><td class="n">${fmtMs(r.duration_ms)}</td>
        <td>${resultPill(r)}</td></tr>`;
      }).join("")}</table>`;
}

// The top of a scale: a round number whose half is round as well.
function roundTop(peak) {
  const unit = 10 ** Math.floor(Math.log10(peak));
  return [1, 1.2, 1.6, 2, 3, 4, 5, 6, 8, 10].find((n) => n * unit >= peak * 0.999) * unit;
}

// A bar chart drawn with boxes instead of a stretched SVG, so the rounded tops and the text keep
// their shape at any width. bars: { value, tip, name, kind }, a missing one keeps its place empty.
function barChart(bars, { top, tick, label }) {
  const lines = [0, 0.5, 1].map((f) => {
    const bottom = `calc(20px + (100% - 28px) * ${f})`;
    return `<span class="line-x" style="bottom:${bottom}"></span><span class="ax y" style="bottom:${bottom}">${tick(top * f)}</span>`;
  }).join("");
  const boxes = bars.map((b) => (b
    ? `<div title="${esc(b.tip)}">${b.value == null ? "" : `<i class="${b.kind || ""}" style="height:max(3px,${(b.value / top * 100).toFixed(1)}%)"></i>`}${b.name ? `<span class="ax">${b.name}</span>` : ""}</div>`
    : "<div></div>")).join("");
  return `<div class="day-chart" role="img" aria-label="${esc(label)}">${lines}<div class="day-bars">${boxes}</div></div>`;
}

// Bars for the generation speed of recent requests (oldest left).
function speedChart(recent) {
  const rs = recent.slice().reverse();
  if (!rs.length) return `<div class="chart-empty">暂无数据</div>`;
  const kind = (r) => (r.error ? "bad" : r.aborted ? "stopped" : r.gen_tps == null ? "none" : "");
  const bars = rs.map((r, i) => ({
    value: r.gen_tps || 0,
    kind: kind(r),
    name: i === rs.length - 1 ? "最新" : i ? "" : "较早",
    tip: `${whenText(r.started_ms)} ${API_NAME[r.api] || r.api}\n${r.error ? "出错：" + r.error : r.aborted ? "已停止" : "完成"}\n生成 ${fmtTps(r.gen_tps)} tok/s\n输出 ${fmtNum(r.completion_tokens)} token`,
  }));
  while (bars.length < 12) bars.push(null);
  const speeds = rs.map((r) => r.gen_tps).filter((x) => x != null);
  const failed = rs.filter((r) => r.error).length;
  const label = `最近 ${rs.length} 个请求的生成速度：${speeds.length ? `最慢 ${fmtTps(Math.min(...speeds))}，最快 ${fmtTps(Math.max(...speeds))}，最新 ${fmtTps(rs.at(-1).gen_tps)} tok/s` : "没有速度数据"}${failed ? `，${failed} 个出错` : ""}`;
  // What the colors say, only when there is more than one.
  const kinds = [["", "done", "完成"], ["stopped", "stopped", "已停止"], ["bad", "bad", "出错"]].filter(([k]) => rs.some((r) => kind(r) === k));
  const legend = kinds.length > 1 ? `<div class="legend">${kinds.map(([, c, name]) => `<span><i class="${c}"></i>${name}</span>`).join("")}</div>` : "";
  return barChart(bars, { top: roundTop(Math.max(...speeds, 1)), tick: (v) => String(+v.toFixed(2)), label }) + legend;
}

function usageSize(bytes) {
  if (bytes === 0) return "0 GiB";
  if (bytes > 0 && bytes < 0.05 * 1024 ** 3) return "<0.1 GiB";
  return gb(bytes);
}

function resourceLegend(proc, unified) {
  const ram = unified ? "统一内存" : "内存";
  const vram = proc && proc.vram_bytes == null ? "暂无数据" : usageSize(proc?.vram_bytes);
  const shared = !unified && proc?.shared_vram_bytes > 0
    ? `<span><i class="shared-vram"></i>共享显存 ${esc(usageSize(proc.shared_vram_bytes))}</span>`
    : "";
  return `<span><i class="ram"></i>${ram} ${esc(usageSize(proc?.memory_bytes))}</span>
    ${unified ? "" : `<span><i class="vram"></i>专用显存 ${esc(vram)}</span>${shared}`}
    <span><i class="cpu"></i>CPU</span>`;
}

// RAM and dedicated/shared VRAM share a GiB scale. CPU uses its own percentage scale.
function resourceChart(samples, unified) {
  const W = 600, H = 150, pad = 4;
  if (samples.length < 2) return `<div class="chart-empty">采集中…</div>`;
  const t1 = samples[samples.length - 1].t, t0 = Math.min(samples[0].t, t1 - 60000);
  const x = (t) => pad + ((t - t0) / (t1 - t0 || 1)) * (W - pad * 2);
  const peakMem = Math.max(...samples.map((s) => s.memory_bytes));
  const vramValues = unified ? [] : samples.map((s) => s.vram_bytes).filter(Number.isFinite);
  const sharedValues = unified ? [] : samples.map((s) => s.shared_vram_bytes).filter((v) => Number.isFinite(v) && v > 0);
  const peakVram = vramValues.length ? Math.max(...vramValues) : null;
  const peakShared = sharedValues.length ? Math.max(...sharedValues) : null;
  const maxMem = Math.max(peakMem, peakVram ?? 0, peakShared ?? 0, 1) * 1.15;
  const maxCpu = Math.max(100, ...samples.map((s) => s.cpu_percent)) * 1.1;
  const y = (bytes) => H - 18 - (bytes / maxMem) * (H - 30);
  const mem = smoothPath(samples.map((s) => [x(s.t), y(s.memory_bytes)]));
  const seriesPath = (pick) => {
    let path = "";
    let start = true;
    for (const s of samples) {
      const val = pick(s);
      if (Number.isFinite(val)) {
        path += `${start ? "M" : "L"}${x(s.t).toFixed(1)},${y(val).toFixed(1)}`;
        start = false;
      } else {
        start = true;
      }
    }
    return path;
  };
  // Start a new segment after a missing measurement.
  const vram = vramValues.length ? seriesPath((s) => s.vram_bytes) : "";
  const sharedVram = sharedValues.length ? seriesPath((s) => s.shared_vram_bytes) : "";
  const cpu = smoothPath(samples.map((s) => [x(s.t), H - 18 - (s.cpu_percent / maxCpu) * (H - 30)]));
  const span = Math.round((t1 - t0) / 60000);
  const gpuNote = unified
    ? "CPU 和 GPU 共享内存"
    : peakVram == null
      ? ""
      : peakShared != null && peakShared >= 512 * MiB
        ? `显存最高 ${usageSize(peakVram)}，共享显存 ${usageSize(peakShared)}`
        : `显存最高 ${usageSize(peakVram)}`;
  const now = samples[samples.length - 1];
  const summary = [`最近 ${Math.max(1, span)} 分钟的资源占用：内存现在 ${usageSize(now.memory_bytes)}，最高 ${usageSize(peakMem)}`, gpuNote, `CPU 现在 ${now.cpu_percent.toFixed(0)}%`].filter(Boolean).join("，");
  return `<div class="chart-wrap" role="img" aria-label="${esc(summary)}"><svg class="chart" viewBox="0 0 ${W} ${H}" preserveAspectRatio="none">
    <defs><linearGradient id="memfill" x1="0" x2="0" y1="0" y2="1"><stop offset="0" style="stop-color:var(--t1);stop-opacity:.24"/><stop offset="1" style="stop-color:var(--t1);stop-opacity:.02"/></linearGradient></defs>
    <g class="tick"><line x1="0" x2="${W}" y1="${H - 18}" y2="${H - 18}"/></g>
    <path d="${mem} L${x(t1)},${H - 18} L${x(samples[0].t)},${H - 18} Z" fill="url(#memfill)"/>
    <path d="${mem}" class="line ram" vector-effect="non-scaling-stroke"/>
    ${vram ? `<path d="${vram}" class="line vram" vector-effect="non-scaling-stroke"/>` : ""}
    ${sharedVram ? `<path d="${sharedVram}" class="line shared-vram" vector-effect="non-scaling-stroke"/>` : ""}
    <path d="${cpu}" class="line cpu" vector-effect="non-scaling-stroke"/></svg>
    ${axLabel(`内存最高 ${usageSize(peakMem)}`, 0.5, 0)}
    ${gpuNote ? axLabel(gpuNote, 99.5, 0, "end") : ""}
    ${axLabel(span >= 1 ? span + " 分钟前" : "1 分钟前", 0.5, H - 12)}${axLabel("现在", 99.5, H - 12, "end")}</div>`;
}

// The memory tile's second line. Model files llama.cpp maps into memory are real RAM, but
// Activity Monitor files them under Cached Files, so its Memory column shows less.
function memNote(proc, d) {
  const cpu = `CPU ${proc.cpu_percent.toFixed(0)}%`;
  const mapped = proc.mapped_bytes || 0;
  if (mapped > 256 * MiB) {
    const why = `其中 ${gb(mapped)} 是映射进内存的模型文件。活动监视器进程的“内存”列不算它，所以只显示 ${gb(proc.memory_bytes - mapped)}。加载时估算 ${gb(d.est_memory_bytes)}。`;
    return `<span title="${esc(why)}">${cpu}，映射 ${gb(mapped)}</span>${alsoSaid(why)}`;
  }
  return `${cpu}，预估 ${gb(d.est_memory_bytes)}`;
}

function statTile(label, value, unit, sub, spark = "") {
  return `<div class="stat inset"><div class="stat-label">${label}</div>
    <div class="stat-value">${value}<small>${unit}</small></div><div class="stat-sub">${sub}</div>${spark}</div>`;
}

let mon = { id: null, logNext: 0, timer: null };
function renderMonitor() {
  $("#drawer-panel").classList.add("wide");
  // Opening the tab again replaces the previous poll instead of running a second one beside it,
  // which would fetch the same log lines twice.
  clearTimeout(mon.timer);
  mon = { id: current, logNext: 0, timer: null, logs: [] };
  $("#d-body").innerHTML = `<div id="mon" class="hued"><div class="mon-wait muted">正在读取…</div></div>`;
  // The charts are drawn in the model's own color, as on the models page.
  $("#mon").style.setProperty("--h", hue(models.find((m) => m.id === current) || detail || { id: current }));
  pollMonitor(mon);
}

async function pollMonitor(run) {
  const live = () => run === mon && tab === "monitor" && current === run.id && !$("#drawer").classList.contains("hidden");
  if (!live()) return;
  // A hidden window reads nothing; the charts catch up from the manager's history when it shows again.
  if (document.hidden) { run.timer = setTimeout(pollMonitor, 1000, run); return; }
  let d = null;
  try {
    d = await api(`/lmm/models/${encodeURIComponent(run.id)}/monitor?logs_since=${run.logNext}`);
  } catch (e) {
    if (!live()) return;
    monitorEmpty(e);
    run.timer = setTimeout(pollMonitor, 2000, run);
    return;
  }
  if (!live()) return;
  drawMonitor(d);
  run.timer = setTimeout(pollMonitor, 1000, run);
}

function monitorEmpty(e) {
  const box = $("#mon");
  if (!box) return;
  const notLoaded = /not loaded/.test(e.message);
  // Called every 2 seconds: the button and the table keep their elements while nothing changes.
  if (!$("#mon-idle", box)) {
    box.innerHTML = `<div id="mon-idle"></div><div class="inset panel hidden" id="mon-past"><div class="panel-title" role="heading" aria-level="3">最近请求</div><div class="mon-table" role="region" aria-label="最近请求" tabindex="0"></div></div>`;
    $("#mon-idle").addEventListener("click", async (ev) => {
      if (ev.target.id !== "mon-load") return;
      ev.target.disabled = true;
      try { await loadModel(mon.id); await tick(); } catch (err) { toastError(err.message, 6000); }
      ev.target.disabled = false;
    });
    mon.pastAt = 0;
  }
  setHtml($("#mon-idle"), `<div class="mon-empty inset">
    <b>${notLoaded ? "模型未加载" : "无法读取运行状态"}</b>
    ${notLoaded ? "" : `<p class="muted">${esc(e.message)}</p>`}
    ${notLoaded && detail && !detail.external ? `<button class="btn primary" id="mon-load">加载</button>` : ""}</div>`);
  if (notLoaded) {
    showPastRequests(mon);
  } else {
    $("#mon-past").classList.add("hidden");
    mon.pastAt = 0;
  }
  mon.logNext = 0; mon.logs = [];
}

// The model's last requests, under the load button. Nothing new comes in while it isn't
// loaded, so reading them again every now and then is enough.
async function showPastRequests(run) {
  if (Date.now() - run.pastAt < 15000) return;
  run.pastAt = Date.now();
  let rows;
  try { rows = (await api(`/lmm/requests?model=${encodeURIComponent(run.id)}&limit=20`)).requests; } catch { return; }
  const past = $("#mon-past");
  if (run !== mon || !past) return;
  past.classList.toggle("hidden", !rows.length);
  if (rows.length) setHtml($(".mon-table", past), requestTable(rows));
}

const CTX_SOURCE = { set: "手动", script: "启动脚本", fit: "按内存分配", auto: "自动", engine: "引擎默认" };
function ctxSource(ctx) {
  return CTX_SOURCE[ctx.source] || "来源未知";
}
function ctxNote(ctx) {
  const parts = [];
  if (ctx.engine_reported) parts.push(`引擎报告 ${fmtNum(ctx.engine_reported)}`);
  if (ctx.set) parts.push(`启动时传入 ${fmtNum(ctx.set)}`);
  else parts.push("启动时没传，由引擎决定");
  if (ctx.model_max) parts.push(`模型自身上限 ${fmtNum(ctx.model_max)}`);
  return parts.join("\n");
}

function drawMonitor(d) {
  let box = $("#mon");
  if (!box) return;
  if (!box.querySelector(".mon-grid")) {
    box.innerHTML = `
      <div class="mon-head" id="mon-head"></div>
      <div class="inset panel diag-panel hidden" id="mon-diag"></div>
      <div class="mon-grid" id="mon-stats"></div>
      <div class="mon-charts">
        <div class="inset panel"><div class="panel-title" role="heading" aria-level="3">生成速度 <span class="muted small">tok/s</span></div><div id="mon-speed"></div></div>
        <div class="inset panel"><div class="panel-title" role="heading" aria-level="3">资源占用</div><div id="mon-res"></div><div class="legend" id="mon-legend"></div></div>
      </div>
      <div class="inset panel" id="mon-ctx"></div>
      <div class="inset panel"><div class="panel-title" role="heading" aria-level="3">最近请求</div><div id="mon-recent" class="mon-table" role="region" aria-label="最近请求" tabindex="0"></div></div>
      <details class="inset panel" id="mon-logwrap"><summary class="panel-title">实时日志</summary><div class="logs mon-logs" id="mon-log" role="region" aria-label="实时日志" tabindex="0"></div></details>`;
    $("#mon-logwrap").addEventListener("toggle", (event) => {
      const log = $("#mon-log", event.currentTarget);
      if (event.currentTarget.open) log.scrollTop = log.scrollHeight;
    });
  }
  const st = d.state?.state || "ready";
  const last = d.last;
  const res = d.resources || [];
  const recent = d.recent || [];
  const proc = d.process;
  const stateText = st === "failed" ? "加载失败" : st === "loading" ? "正在加载" : d.active ? "正在生成" : "空闲";
  $("#mon-head").innerHTML = `<span class="state"><span class="dot ${st === "ready" && d.active ? "ready busy" : esc(st)}"></span>${stateText}</span>
    <span>${esc(d.engine)}</span>
    <span>${d.managed ? `已运行 ${fmtDur(d.uptime_s)}` : "外部服务"}</span>
    ${proc?.pid ? `<span>PID ${proc.pid}</span>` : ""}
    ${d.paged_out ? `<div class="warn-line mon-warn">${esc(warnText({ code: "model_paged_out", model_id: d.model_id, bytes: d.paged_out.in_memory_bytes, limit_bytes: d.paged_out.peak_bytes }))}</div>` : ""}`;

  const diags = d.diagnostics || [];
  const diagBox = $("#mon-diag");
  diagBox.classList.toggle("hidden", !diags.length);
  diagBox.classList.toggle("warnbox", diags.some((diag) => diag.severity === "warn"));
  if (diags.length) {
    setHtml(diagBox, `<div class="panel-title" role="heading" aria-level="3">运行诊断</div><div class="diag-list">${diags.map((diag) =>
      `<div class="diag-item ${diag.severity === "warn" ? "warn-line" : "muted"}" data-diag="${esc(diag.code)}">${esc(diagText(diag))}</div>`
    ).join("")}</div>`);
  }

  const gen = recent.map((r) => r.gen_tps).reverse();
  const queued = d.queued ? `，排队 ${d.queued}` : "";
  // The request under way (the newest one generating, or the oldest still reading its prompt).
  const live = d.live || [];
  const cur = live.filter((l) => l.phase === "generating").pop() || live[0];
  const promptLine = (l) => l.prompt_total
    ? `${fmtNum(l.prompt_done)} / ${fmtNum(l.prompt_total)} token`
    : l.prompt_estimate ? `约 ${fmtNum(l.prompt_estimate)} token` : "";
  const waiting = (l) => !l.stream && (!l.prompt_total || l.prompt_done >= l.prompt_total);
  const genTile = cur && cur.phase === "generating"
    ? statTile("生成速度", fmtTps(cur.current_tps ?? cur.gen_tps), " tok/s", `输出 ${fmtNum(cur.tokens)}，平均 ${fmtTps(cur.gen_tps)}`, sparkline(gen))
    : statTile("生成速度", last ? speedCell(last) : "–", " tok/s", cur ? `${waiting(cur) ? "等待完整响应" : "读取提示"} ${fmtMs(cur.elapsed_ms)}` : last ? `上次输出 ${last.approx_tokens ? "约 " : ""}${fmtNum(last.completion_tokens)} token` : "暂无请求", sparkline(gen));
  const promptTile = cur && cur.phase === "prompt" && !waiting(cur)
    ? statTile("读提示", cur.prompt_total ? Math.round((cur.prompt_done / cur.prompt_total) * 100) : "…", cur.prompt_total ? " %" : "", promptLine(cur), "")
    : cur?.ttft_ms
      ? statTile("读提示速度", fmtTps(cur.prompt_total ? cur.prompt_total / Math.max(0.01, cur.ttft_ms / 1000) : null), " tok/s", `首字 ${fmtMs(cur.ttft_ms)}${cur.prompt_total ? `，输入 ${fmtNum(cur.prompt_total)} token` : ""}`, sparkline(recent.map((r) => r.prompt_tps).reverse()))
      : statTile("读提示速度", fmtTps(last?.prompt_tps), " tok/s", last?.ttft_ms != null ? `首字 ${fmtMs(last.ttft_ms)}` : "首字 –", sparkline(recent.map((r) => r.prompt_tps).reverse()));
  const unified = status?.hardware?.unified_memory === true;
  const memTile = d.managed
    ? statTile(unified ? "统一内存" : "内存", proc ? esc(usageSize(proc.memory_bytes).replace(" GiB", "")) : "–", proc ? " GiB" : "", proc ? memNote(proc, d) : "正在测量…", sparkline(res.map((s) => s.memory_bytes)))
    : statTile("内存", "–", "", "外部服务");
  $("#mon-stats").innerHTML =
    genTile +
    promptTile +
    statTile("请求", d.active, d.active ? " 进行中" : "", `${d.slots ? `并行 ${d.slots}` : "并行 –"}${queued}，累计 ${fmtNum(d.totals.requests)} 次`) +
    memTile;

  setHtml($("#mon-speed"), speedChart(recent));
  $("#mon-legend").innerHTML = d.managed ? resourceLegend(proc, unified) : "";
  $("#mon-res").innerHTML = d.managed ? resourceChart(res, unified) : `<div class="chart-empty">外部服务无资源数据</div>`;

  const ctx = d.context || {};
  const pct = ctx.size && ctx.last_tokens ? Math.min(100, (ctx.last_tokens / ctx.size) * 100) : 0;
  const t = d.totals;
  const refReq = cur?.anatomy ? cur : (last?.anatomy ? last : recent.find((r) => r.anatomy));
  const refParts = refReq
    ? anatomyParts(refReq.anatomy, refReq === cur ? 0 : (refReq.cached_tokens || 0), refReq === cur ? (cur.prompt_total || cur.prompt_estimate || 0) : (refReq.prompt_tokens || 0))
    : [];
  const anatomyHtml = refParts.length
    ? `<div class="anatomy-line small muted">${refReq === cur ? "当前输入构成：" : "最近输入构成："}${esc(refParts.join("，"))}</div>`
    : "";
  setHtml($("#mon-ctx"), `<div class="ctx-row"><div class="ctx-now">
      <div class="panel-title"><span role="heading" aria-level="3">上下文</span> <span class="muted small">${ctx.last_tokens ? `上次 ${d.last?.approx_prompt ? "约 " : ""}${fmtNum(ctx.last_tokens)} / ${fmtNum(ctx.size)} token` : ctx.size ? `上限 ${fmtNum(ctx.size)} token` : "上限未知"}</span>
        <span class="tag" tabindex="0" title="${esc(ctxNote(ctx))}">${esc(ctxSource(ctx))}</span></div>
      <div class="bar ctx-bar" role="meter" aria-label="上下文已用" aria-valuemin="0" aria-valuemax="100" aria-valuenow="${Math.round(pct)}"><div class="${pct > 90 ? "hot" : pct > 70 ? "warm" : ""}" style="width:${pct}%"></div></div>
      ${anatomyHtml}</div>
      <div class="totals"><div><b>${fmtNum(t.prompt_tokens)}</b><span>输入 token</span></div><div><b>${fmtNum(t.completion_tokens)}</b><span>输出 token</span></div>
      <div><b class="${t.errors ? "bad" : ""}">${fmtNum(t.errors)}</b><span>出错</span></div><div><b>${fmtNum(t.aborted)}</b><span>中途停止</span></div></div></div>`);

  const liveLabel = (l) => {
    if (l.phase === "generating") return "生成中";
    if (waiting(l)) return "等待响应";
    return l.prompt_total ? `读提示 ${Math.round((l.prompt_done / l.prompt_total) * 100)}%` : "读提示";
  };
  const liveRows = live.slice().reverse().map((l) => {
    const tip = promptTooltip(l);
    const toolBadge = l.anatomy?.tools_tokens >= 8000
      ? `<span class="tag warn" title="携带 ${fmtNum(l.anatomy.tool_count)} 个工具定义，约 ${fmtNum(l.anatomy.tools_tokens)} token">${fmtNum(l.anatomy.tool_count)} 工具</span> `
      : "";
    return `<tr class="live">
        <td>${clock(l.started_ms)}</td><td>${esc(API_NAME[l.api] || l.api)}${l.stream ? "" : " <span class='muted'>整段</span>"}</td>
        <td class="n"${tip ? ` title="${esc(tip)}"` : ""}>${toolBadge}${l.prompt_total ? fmtNum(l.prompt_total) : l.prompt_estimate ? fmtNum(l.prompt_estimate) + "<span class='muted'>≈</span>" : "–"}${alsoSaid(tip)}</td><td class="n">${fmtNum(l.tokens)}</td>
        <td class="n">${fmtMs(l.ttft_ms)}</td><td class="n"><b>${fmtTps(l.current_tps ?? l.gen_tps)}</b></td><td class="n">${fmtMs(l.elapsed_ms)}</td>
        <td><span class="pill live">${liveLabel(l)}</span></td></tr>`;
  }).join("");
  setHtml($("#mon-recent"), recent.length || live.length
    ? requestTable(recent.slice(0, 20), { live: liveRows })
    : `<div class="chart-empty">暂无请求</div>`);

  if (d.logs) {
    if (d.logs.next < mon.logNext) mon.logs = [];
    mon.logs.push(...d.logs.lines);
    if (mon.logs.length > 400) mon.logs.splice(0, mon.logs.length - 400);
    mon.logNext = d.logs.next;
    const lb = $("#mon-log");
    if (lb && (d.logs.lines.length || !lb.textContent)) {
      const stick = lb.scrollTop + lb.clientHeight >= lb.scrollHeight - 20;
      lb.textContent = logText(mon.logs.join("\n")) || (d.managed ? "暂无输出" : "外部服务没有日志。");
      if (stick) lb.scrollTop = lb.scrollHeight;
    }
  }
}
