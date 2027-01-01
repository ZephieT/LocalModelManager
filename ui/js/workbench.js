"use strict";
// What the models page shows: the running model in a large card with live figures, others that are loaded,
// a few recently used ones, and every model in a table. The run bar and the live figures are in runbar.js.
// Part of the built-in UI: index.html loads these files in order and they share one global scope.

// open: the row of the table that is unfolded. main: the model in the large card.
// started: the figures are being read for the first time, ready: the page may be drawn.
const board = { open: null, sort: "name", main: null, started: false, ready: false };
// What the list itself doesn't say. fit: the library's estimate. usage: 30 days of requests. recent: the latest speeds.
const facts = { fit: new Map(), usage: new Map(), recent: new Map(), staleFit: true, run: 0, speedRun: 0 };
const FEW = 6; // up to here every model gets a card and there is no table

const GiB = 1024 ** 3;
// A model that is only a name has no size: that is unknown, not zero.
const gib = (b) => (!b ? "–" : b / GiB >= 9.95 ? (b / GiB).toFixed(0) : (b / GiB).toFixed(1));
const kilo = (n) => (n >= 1024 ? Math.round(n / 1024) + "k" : String(n));
const isUp = (m) => !!m.instance && m.instance.state !== "failed";
const canRun = (m) => (m.engines || []).some((id) => !status || status.engines.some((e) => e.installed && e.id === id));
const boardShown = () => !document.hidden && !$("#view-models").classList.contains("hidden");

// One hue per family, so that a family can be found by color. It never carries a state; states always have words.
const FAMILY_HUE = { qwen: 285, gemma: 250, glm: 200, gpt: 165, llama: 320, mistral: 50, phi: 225, deepseek: 268, bge: 130, nomic: 130, yi: 100 };
function hue(m) {
  const name = (m.display_name || m.id).toLowerCase();
  const family = Object.keys(FAMILY_HUE).find((key) => name.startsWith(key));
  if (family) return FAMILY_HUE[family];
  let h = 0;
  for (const c of name.split(/[^a-z]/)[0] || name) h = (h * 31 + c.charCodeAt(0)) % 360;
  return h;
}

// ---- Figures

async function loadFit() {
  const run = ++facts.run;
  facts.staleFit = false;
  try {
    const { models: rows } = await api("/lmm/library");
    if (run !== facts.run) return;
    facts.fit = new Map(rows.map((r) => [r.id, r]));
  } catch { facts.staleFit = true; }
}
async function loadSpeeds() {
  const run = ++facts.speedRun;
  const [usage, log] = await Promise.all([
    api(`/lmm/usage?since_ms=${Date.now() - 30 * 864e5}`).catch(() => null),
    api("/lmm/requests?limit=300").catch(() => null),
  ]);
  if (run !== facts.speedRun) return;
  if (usage) facts.usage = new Map(usage.by_model.map((r) => [r.model_id, r]));
  if (!log) return;
  // The log keeps the ID a model had at the time.
  const present = new Map(models.flatMap((m) => (m.aliases || []).map((old) => [old, m.id])));
  facts.recent = new Map();
  for (const r of log.requests) {
    if (!(r.gen_tps > 0) || r.result === "failed") continue;
    const id = present.get(r.model_id) || r.model_id;
    if (!facts.recent.has(id)) facts.recent.set(id, []);
    facts.recent.get(id).unshift(r.gen_tps); // oldest first
  }
}
// The first drawing waits a moment for the figures, so that the page doesn't rearrange itself right away.
async function loadFacts() {
  const loading = Promise.all([loadFit(), loadSpeeds()]);
  if (!board.ready) await Promise.race([loading, new Promise((r) => setTimeout(r, 700))]);
  board.ready = true;
  renderModels();
  await loading;
  renderModels();
}
function refreshFacts(what = loadFacts, wait = 150) {
  clearTimeout(what.timer);
  what.timer = setTimeout(async () => {
    // Off screen the page only remembers that its figures are old.
    if (!board.started || (what === loadFacts && !boardShown())) return;
    await what();
    renderModels();
  }, wait);
}
onEvent((e) => {
  if (!LIBRARY_ON.has(e.code)) return;
  facts.staleFit = true;
  if (boardShown()) refreshFacts();
});
// No event tells that a request has ended, but it shows in the list: then the averages are read again.
let answered = "";
function noticeRequests() {
  const now = models.filter((m) => m.instance).map((m) => [m.id, m.instance.requests, m.instance.last_gen_tps, !m.instance.active].join()).join(";");
  if (answered && now !== answered && board.ready && !document.hidden) refreshFacts(loadSpeeds, 1200);
  answered = now;
}
const syncFacts = () => { if (board.ready && facts.staleFit && boardShown()) refreshFacts(); };
document.addEventListener("visibilitychange", syncFacts);

const mean = (list) => list.reduce((sum, x) => sum + x, 0) / list.length;
const usualSpeed = (m) => facts.usage.get(m.id)?.gen_tps || null;
// Percent the last five requests were slower than the ones before, when that is more than their usual spread.
function slowedBy(m) {
  const speeds = facts.recent.get(m.id) || [];
  if (speeds.length < 13) return 0;
  const drop = 1 - mean(speeds.slice(-5)) / mean(speeds.slice(-30, -5));
  return drop > 0.2 ? Math.round(drop * 100) : 0;
}
const fitOf = (m) => facts.fit.get(m.id)?.fit;
const budgetOf = (m) => fitOf(m)?.limit_bytes || status?.memory?.budget_bytes || 0;
// What it takes in memory: what it was loaded with, the library's estimate, or at least its files.
const memoryOf = (m) => (isUp(m) && m.instance.est_memory_bytes) || fitOf(m)?.needed_bytes || m.size_bytes || 0;
const usedAt = (m) => Math.max(facts.fit.get(m.id)?.last_used_ms || 0, facts.usage.get(m.id)?.last_ms || 0);
function lastUsed(m) {
  const at = usedAt(m);
  if (!at) return "";
  const days = Math.round((new Date().setHours(0, 0, 0, 0) - new Date(at).setHours(0, 0, 0, 0)) / 864e5);
  return days <= 0 ? "今天" : days === 1 ? "昨天" : days < 60 ? `${days} 天前` : new Date(at).toLocaleDateString("zh-CN");
}

// Why a model can't be loaded now. A tight or missing estimate is not a reason: it may still run.
function blocked(m) {
  if (m.external || m.instance) return null;
  if (fitOf(m)?.code === "file_missing") return { text: "找不到模型文件，可能是外接磁盘没连上。", fix: '<button type="button" class="btn small" data-act="rescan">重新检测</button>' };
  if (!canRun(m)) return { text: "未找到兼容引擎，请先设置程序路径。", fix: '<a class="btn small" href="#engines">设置引擎</a>' };
  return null;
}

// ---- Pieces

function versionOf(m) {
  // A [[custom_models]] entry: show GGUF when it points at a local file, otherwise that it is user-defined.
  const format = m.format === "remote" ? (m.gguf ? "GGUF" : m.external ? "外部服务" : "自定义") : (m.format || "").toUpperCase();
  return [...new Set([format, m.quant])].filter(Boolean);
}
const versionText = (m) => { const [format, quant] = versionOf(m); return `${esc(format)}${quant ? ` <em>${esc(quant)}</em>` : ""}`; };
const abilities = (m) => [(m.mmproj || m.remote_capabilities?.vision) && "视觉", m.embedding && "嵌入", m.draft_candidates?.length && "草稿可用"].filter(Boolean);
// Two downloads can carry the same name and version, say a model and somebody's variant of it. Their ID tells them apart.
const labelOf = (m) => [m.display_name || m.id, ...versionOf(m)].join(" ");
const twinId = (m) => (m.display_name && models.some((x) => x !== m && !x.is_draft && labelOf(x) === labelOf(m)) ? `<span class="caps">${esc(m.id)}</span>` : "");
const caps = (m) => { const list = abilities(m); return list.length ? `<span class="caps"${m.embedding ? ' title="把文字转成向量，给知识库检索用，不能聊天"' : ""}>${list.join(" ")}</span>` : ""; };
const sourceOf = (m) => [m.repo || m.source, m.gguf?.size_label, ...(m.engines || [])].filter(Boolean).join("\n");
const pinMark = (m) => (m.pinned ? `<span class="mark" title="已钉住，不会自动卸载">${icon("pin")}<span class="sr-only">已钉住</span></span>` : "");
// A name too long for its place ends in an ellipsis. It keeps its end where that is what tells it from another one.
function nameText(m) {
  const name = m.display_name || m.id;
  const alike = name.length >= 34 && models.some((x) => x !== m && (x.display_name || x.id).startsWith(name.slice(0, 20)) && (x.display_name || x.id) !== name);
  return !alike ? esc(name) : `<span class="cut"><span>${esc(name.slice(0, -10))}</span><span>${esc(name.slice(-10))}</span></span>`;
}
function stateText(m) {
  const { state, active, managed } = m.instance;
  const text = state === "ready" ? (active > 1 ? `正在回答 ${active} 个请求` : active ? "正在回答" : "运行中") : state === "loading" ? "正在加载" : STATE[state] || state;
  return text + (managed ? "" : "（外部）");
}
const stateOf = (m) => `<span class="state"><span class="dot ${esc(m.instance.state)}"></span>${esc(stateText(m))}</span>`;
const actButton = (m, act, label, look = "", inner = label) =>
  `<button type="button" class="btn ${look}" data-act="${act}" data-id="${esc(m.id)}" aria-label="${label} ${esc(m.display_name || m.id)}"${inner === label ? "" : ` title="${label}"`}>${inner}</button>`;
// The round button at the end of a card or row: load, or unload.
function goButton(m, small = "") {
  if (m.external || (m.instance && !m.instance.managed)) return "";
  return isUp(m) ? actButton(m, "unload", "卸载", `go stop ${small}`, icon("eject")) : actButton(m, "load", m.instance ? "重试" : "加载", `go ${small}`, PLAY);
}
// Memory on one scale everywhere: the full track is what models may use.
function memoryTrack(m) {
  if (!memoryOf(m)) return '<div class="track" aria-hidden="true"></div>';
  const share = budgetOf(m) ? memoryOf(m) / budgetOf(m) : 0;
  return `<div class="track ${share > 1 ? "hot" : ""}" aria-hidden="true"><div style="width:${Math.max(2, Math.min(100, share * 100)).toFixed(1)}%"></div></div>`;
}
// The estimate in a few words, with the sentence behind it on hover.
function fitNote(m) {
  const fit = fitOf(m);
  const short = { over_budget: "可能放不下", tight: "几乎占满内存", gpu_partial: "显存放不下全部", memory_capped: "内存偏紧", estimate_failed: "参数需要检查" }[fit?.code];
  return short ? `<span class="tight" title="${esc(fitText(fit))}">${short}${alsoSaid(fitText(fit))}</span>` : "";
}

// A curve that starts at zero, so half the height is half the speed. `slots` leaves room on the left while a minute fills up.
// `name` goes into the gradient's ID; the page's own curves are counted from one on each drawing, so that the
// same data gives the same HTML.
let curveSerial = 0;
function curveInner(values, { w = 240, h = 40, slots = values.length, name = `curve-${++curveSerial}` } = {}) {
  if (values.length < 2) return "";
  const top = Math.max(...values, 1) * 1.12, from = slots - values.length;
  const p = values.map((v, i) => [((from + i) / Math.max(1, slots - 1)) * w, h - (v / top) * h].map((n) => n.toFixed(1)));
  const mid = (a, b) => `${((+a[0] + +b[0]) / 2).toFixed(1)} ${((+a[1] + +b[1]) / 2).toFixed(1)}`;
  let d = `M${p[0].join(" ")}`;
  for (let i = 1; i < p.length - 1; i++) d += `Q${p[i].join(" ")} ${mid(p[i], p[i + 1])}`;
  d += `L${p.at(-1).join(" ")}`;
  return `<defs><linearGradient id="${name}" x1="0" x2="0" y1="0" y2="1"><stop offset="0"/><stop offset="1"/></linearGradient></defs><path fill="url(#${name})" d="${d}V${h}H${p[0][0]}Z"/><path class="l" d="${d}" vector-effect="non-scaling-stroke"/>`;
}
const curveSvg = (values) => `<svg class="curve" viewBox="0 0 240 40" preserveAspectRatio="none" aria-hidden="true">${curveInner(values)}</svg>`;
const fact = (label, value, extra = "") => `<div><dt>${label}</dt><dd>${value}${extra}</dd></div>`;

// ---- The parts of the page

// What moves every second is left empty here (data-live) and filled in by runbar.js.
const liveFlow = () => `<div class="flow"><div class="now" data-live="now"></div><span class="about" data-live="about"></span><svg class="curve" viewBox="0 0 480 120" preserveAspectRatio="none" aria-hidden="true" data-live="curve"></svg></div>`;

function hero(m) {
  const inst = m.instance;
  const engine = status?.engines.find((e) => e.id === inst.engine)?.name || inst.engine;
  const what = [versionText(m), ...abilities(m).map(esc), esc(engine), inst.port && `端口 ${esc(inst.port)}`].filter(Boolean).join("，");
  return `<section class="hero hued model" data-key="hero" data-model="${esc(m.id)}" style="--h:${hue(m)}" aria-label="${esc(m.display_name || m.id)}">
    <div class="who">${stateOf(m)}<h3 class="${(m.display_name || m.id).length > 22 ? "" : "short"}" title="${esc(sourceOf(m))}">${esc(m.display_name || m.id)}</h3><p class="what">${what}</p>${residencyLine(m)}
      <div class="row model-actions">${actButton(m, "monitor", "监控")}${actButton(m, "open", "调参")}${actButton(m, "unload", "卸载", "danger")}</div></div>
    ${inst.state === "loading" ? `<div class="flow"><div class="now"><span class="label">正在读入内存</span><b class="word">${m.size_bytes ? `${gib(m.size_bytes)} GiB` : "请稍等"}</b></div><div class="wait" role="progressbar" aria-label="正在加载"><div></div></div></div>` : liveFlow()}
    <dl class="facts four" data-live="facts"></dl><div class="notes" data-live="notes"></div></section>`;
}

function alsoRow(m) {
  const inst = m.instance, failed = inst.state === "failed";
  const about = [versionText(m), ...abilities(m).filter((a) => a !== "嵌入").map(esc), inst.port && `端口 ${esc(inst.port)}`, m.embedding && "嵌入模型，给知识库检索用", inst.beside && !failed && '<span title="需要不到 1.5 GiB 的嵌入模型单独占一个位置，内存放得下时和聊天模型一起驻留">和聊天模型同时驻留</span>',
    inst.last_gen_tps != null && `上次 ${fmtTps(inst.last_gen_tps)} tok/s`, !m.external && !failed && `预计占用 ${gb(inst.est_memory_bytes)}`].filter(Boolean).join("，");
  return `<section class="also hued model" data-key="a-${esc(m.id)}" data-model="${esc(m.id)}" style="--h:${hue(m)}" aria-label="${esc(m.display_name || m.id)}">
    ${stateOf(m)}<h3 title="${esc(sourceOf(m))}">${esc(m.display_name || m.id)}</h3><span class="about">${about}</span>${residencyLine(m)}<span class="spacer"></span>
    <div class="row">${failed ? "" : actButton(m, "monitor", "监控", "small ghost")}${m.external ? "" : actButton(m, "open", "调参", "small ghost")}
      ${failed ? actButton(m, "unload", "清除", "small ghost") + (canRun(m) ? actButton(m, "load", "重试", "small primary") : '<a class="btn small primary" href="#engines">设置引擎</a>') : inst.managed ? actButton(m, "unload", "卸载", "small danger") : ""}</div>
    ${failed ? failText(m.id, inst.detail) : (inst.warnings || []).map((w) => `<div class="small warn-line">${esc(warnText(w))}</div>`).join("")}</section>`;
}

// A figure with its bar. Without one the line stays, so that the cards keep the same lines at the same height.
const meter = (label, track, value, unit, look = "") => `<div class="meter ${look} ${value ? "" : "unknown"}"><span>${label}</span>${track || '<div class="track" aria-hidden="true"></div>'}<b>${value || "–"}</b><i>${unit}</i></div>`;

let fastest = 1; // so that the speed bars of the cards share one scale
function midCard(m) {
  const stop = blocked(m), slow = slowedBy(m), speed = usualSpeed(m);
  const spare = budgetOf(m) - memoryOf(m);
  const note = isUp(m) ? stateOf(m) : stop ? `<span class="tight">${stop.text}</span>` : fitNote(m)
    || (slow ? `<span class="tight">最近几次慢了 ${slow}%</span>` : usedAt(m) ? `${lastUsed(m)}用过` : fitOf(m)?.level === "fits" && spare > 0 ? `还剩 ${gib(spare)} GiB` : "");
  return `<article class="mid hued model" role="listitem" data-key="m-${esc(m.id)}" data-model="${esc(m.id)}" style="--h:${hue(m)}">
    <header><h3 title="${esc(m.display_name || m.id)}\n${esc(sourceOf(m))}">${nameText(m)}</h3>${pinMark(m)}</header><p class="what">${versionText(m)}${twinId(m) || caps(m)}</p>
    ${m.embedding ? "" : meter("速度", speed && `<div class="track" aria-hidden="true"><div style="width:${((speed / fastest) * 100).toFixed(0)}%"></div></div>`, speed && fmtTps(speed), "tok/s")}
    ${m.external ? "" : meter("内存", memoryTrack(m), memoryOf(m) && gib(memoryOf(m)), "GiB", "mem-meter")}
    ${slow && !stop ? curveSvg(facts.recent.get(m.id).slice(-24)) : ""}${residencyLine(m)}
    <footer><span class="about">${note}</span>${m.external ? actButton(m, "monitor", "监控", "small ghost") : actButton(m, "open", "调参", "go plain", icon("tune")) + (stop ? stop.fix : goButton(m))}</footer></article>`;
}

const ORDER = {
  name: (a, b) => (a.display_name || a.id).localeCompare(b.display_name || b.id, "zh-CN", { numeric: true }) || memoryOf(a) - memoryOf(b) || a.id.localeCompare(b.id),
  memory: (a, b) => (memoryOf(a) || Infinity) - (memoryOf(b) || Infinity) || 0,
  speed: (a, b) => (usualSpeed(b) || 0) - (usualSpeed(a) || 0),
  used: (a, b) => usedAt(b) - usedAt(a),
};
const COLUMNS = [["name", "模型", "n"], [null, "版本", "v"], ["memory", "内存 GiB", "m"], ["speed", "速度 tok/s", "s"], ["used", "上次使用", "l"]];

function rowDetail(m) {
  const row = facts.usage.get(m.id), speeds = facts.recent.get(m.id) || [], slow = slowedBy(m), fit = fitOf(m);
  const list = [
    m.size_bytes && fact("文件", `${gib(m.size_bytes)} <i>GiB</i>`),
    fit?.ctx_size && fact("上下文", kilo(fit.ctx_size), m.gguf?.context_length ? ` <i>最长 ${kilo(m.gguf.context_length)}</i>` : ""),
    row?.ttft_ms != null && fact("首字", esc(fmtMs(row.ttft_ms))),
    row?.requests && fact("近 30 天", `${fmtNum(row.requests)} <i>次请求</i>`),
    isUp(m) && m.instance.port && fact("端口", esc(m.instance.port)),
  ].filter(Boolean).join("");
  return `<div class="open" role="cell" aria-colspan="6"><dl class="facts">${m.external ? "" : list}</dl>
    ${speeds.length > 2 ? `<figure>${curveSvg(speeds.slice(-24))}<figcaption>最近 ${Math.min(24, speeds.length)} 次请求的速度${slow ? `，最近几次慢了 ${slow}%` : ""}</figcaption></figure>` : ""}
    ${fit && !isUp(m) ? `<p class="small muted">${esc(fitText(fit))}</p>` : ""}${residencyLine(m)}
    <div class="row">${isUp(m) || row ? actButton(m, "monitor", "监控") : ""}${m.external ? "" : actButton(m, "open", "调参") + `<button type="button" class="btn" data-pin="${esc(m.id)}">${m.pinned ? "取消钉住" : "钉住"}</button>`}
      <span class="small muted">${esc([m.repo, (m.engines || []).map((id) => status?.engines.find((e) => e.id === id)?.name || id).join("、")].filter(Boolean).join("，"))}</span></div></div>`;
}
function tableRow(m, above) {
  const stop = blocked(m), open = board.open === m.id, name = m.display_name || m.id;
  const same = board.sort === "name" && above && (above.display_name || above.id) === name && !isUp(m) && board.open !== above.id && !twinId(m);
  const speed = usualSpeed(m), slow = slowedBy(m);
  const head = `<div class="n" role="rowheader"><button type="button" data-unfold="${esc(m.id)}" aria-expanded="${open}" title="${esc(name)}\n${esc(sourceOf(m))}"><b>${nameText(m)}</b>${same ? "" : twinId(m) || caps(m)}<span class="sr-only">${esc(versionOf(m).join(" "))}</span></button></div>
    <div class="v" role="cell"><span>${versionText(m)}</span>${pinMark(m)}</div>`;
  const cells = stop ? `<div class="why" role="cell">${stop.text}</div><div class="fix" role="cell">${stop.fix}</div>`
    : `<div class="m" role="cell">${m.external ? "" : `${memoryTrack(m)}<b>${gib(memoryOf(m))}</b>`}</div>
      <div class="s" role="cell">${speed ? `<b>${fmtTps(speed)}</b>${slow ? `<span class="tight">慢了 ${slow}%</span>` : ""}` : ""}</div>
      <div class="l" role="cell">${isUp(m) ? stateOf(m) : m.instance ? '<span class="bad">加载失败</span>' : fitNote(m) || lastUsed(m)}</div><div role="cell">${goButton(m, "mini")}</div>`;
  return `<div class="it hued model ${same ? "same" : ""} ${isUp(m) ? "in" : ""} ${open ? "opened" : ""}" role="row" data-key="r-${esc(m.id)}" data-model="${esc(m.id)}" style="--h:${hue(m)}">${head}${cells}${open ? rowDetail(m) : ""}</div>`;
}
function table(list, title) {
  const fine = list.filter((m) => !blocked(m)).sort((a, b) => ORDER[board.sort](a, b) || ORDER.name(a, b));
  const rest = list.filter(blocked).sort(ORDER.name);
  const heads = COLUMNS.map(([key, label, cls]) => `<div class="${cls}" role="columnheader"${key ? ` aria-sort="${board.sort !== key ? "none" : key === "name" || key === "memory" ? "ascending" : "descending"}"` : ""}>${key ? `<button type="button" data-order="${key}" class="${board.sort === key ? "on" : ""}">${key === "name" ? title : label}</button>` : label}</div>`).join("");
  return (fine.length ? `<div class="list-all" role="table" aria-label="${title}" data-key="all"><div class="it heads" role="row">${heads}<div role="columnheader"><span class="sr-only">操作</span></div></div>
      <div class="lines" role="rowgroup">${fine.map((m, i) => tableRow(m, fine[i - 1])).join("")}</div></div>` : "")
    + (rest.length ? `<div class="list-all cant" data-key="rest"><h3 id="cant-title">暂时用不了</h3><div role="table" aria-labelledby="cant-title"><div class="lines" role="rowgroup">${rest.map((m, i) => tableRow(m, rest[i - 1])).join("")}</div></div></div>` : "");
}
const cardList = (title, list, look = "") => (list.length ? `<h3 class="section-title">${title}</h3><div class="mids ${look} n${list.length}" role="list" aria-label="${title}" data-key="cards">${list.map(midCard).join("")}</div>` : "");

// The model that gets the large card and the run bar: the one that stays as long as it is loaded, so that
// they don't jump between two that answer in turns.
function mainModel() {
  const able = models.filter((m) => isUp(m) && m.instance.managed && !m.instance.beside && !m.embedding);
  const main = able.find((m) => m.id === board.main) || able.find((m) => m.instance.active) || able[0] || null;
  board.main = main?.id || null;
  return main;
}

function boardHtml(list, query) {
  curveSerial = 0;
  const main = mainModel(), known = new Set(list);
  // Other servers list all they have; only those at work belong up here.
  const loaded = list.filter((m) => m !== main && m.instance && (m.instance.managed || m.instance.active));
  const top = main && known.has(main) ? hero(main) : "";
  const others = loaded.sort((a, b) => (b.instance.state === "failed") - (a.instance.state === "failed")).map(alsoRow).join("");
  const free = list.filter((m) => m !== main && !loaded.includes(m));
  fastest = Math.max(1, ...list.map((m) => usualSpeed(m) || 0));
  if (query) return top + others + (free.length > FEW ? table(free, `找到 ${free.length} 个`) : cardList(others || top ? "其他匹配的模型" : `找到 ${free.length} 个`, free.sort(ORDER.name)));
  const rest = main ? "" : `<section class="rest" data-key="hero"><h3>${loaded.some((m) => isUp(m)) ? "现在没有聊天模型在运行" : "现在没有模型在运行"}</h3><p>${status?.auto_load ? "客户端请求时会自动加载，也可以在下面选一个加载。" : "在下面选一个，点加载。"}</p></section>`;
  if (list.length <= FEW) return top + rest + others + cardList(top || others ? "其他模型" : "全部模型", free.sort((a, b) => !!blocked(a) - !!blocked(b) || usedAt(b) - usedAt(a) || ORDER.name(a, b)));
  const fine = free.filter((m) => !blocked(m) && !m.external);
  const used = fine.filter(usedAt).sort((a, b) => !!b.pinned - !!a.pinned || usedAt(b) - usedAt(a)).slice(0, 4);
  const first = used.length ? [] : fine.filter((m) => !m.embedding && fitOf(m)?.level === "fits" && memoryOf(m) < budgetOf(m) * 0.75).sort((a, b) => memoryOf(b) - memoryOf(a)).slice(0, 4);
  return top + rest + others + cardList(used.length ? "最近在用" : "可以先试这几个，放得下，也留了余量", used.length ? used : first, "top") + table(list, `全部 ${list.length} 个`);
}

// ---- Drawing

// Changes only what differs, so that a refresh leaves the focus, a text selection and running animations alone.
// Elements are matched by key; what [data-live] holds is filled in elsewhere and stays.
function morph(host, html) {
  const next = document.createElement("template");
  next.innerHTML = html;
  matchChildren(host, next.content);
}
const partKey = (n) => (n.nodeType !== 1 ? `#${n.nodeType}` : [n.localName, n.dataset.key, n.dataset.live, n.dataset.act, n.dataset.id, n.dataset.pin, n.dataset.unfold, n.dataset.order].join("|"));
function matchChildren(at, to) {
  const old = [...at.childNodes];
  let next = at.firstChild;
  for (const node of [...to.childNodes]) {
    const i = old.findIndex((o) => partKey(o) === partKey(node));
    if (i < 0) { at.insertBefore(node, next); continue; }
    const [same] = old.splice(i, 1);
    if (same === next) next = next.nextSibling;
    else at.insertBefore(same, next);
    if (same.nodeType !== 1) { if (same.data !== node.data) same.data = node.data; continue; }
    for (const { name } of [...same.attributes]) if (!node.hasAttribute(name) && name !== "disabled") same.removeAttribute(name);
    for (const { name, value } of node.attributes) if (same.getAttribute(name) !== value) same.setAttribute(name, value);
    if (!("live" in same.dataset)) matchChildren(same, node);
  }
  old.forEach((o) => o.remove());
}

function drawBoard(list, query) {
  const host = $("#models"), html = boardHtml(list, query);
  if (host.lastHtml !== html) {
    const before = boardShown() ? Motion.measure(host) : null;
    host.lastHtml = html;
    // "Load" becomes "Unload" and so on: then another button of the same model gets the focus, never one that stops it.
    keepFocus(host, () => morph(host, html), (old) => [...host.querySelectorAll(".model")].filter((el) => el.dataset.model === (old.dataset.id || old.dataset.pin))
      .flatMap((el) => [...el.querySelectorAll('button:not([data-act="unload"])')]).find(usable));
    Motion.settle(host, before);
  }
  drawRun();
}

$("#models").addEventListener("click", (e) => {
  const order = e.target.closest("[data-order]");
  if (order) { board.sort = order.dataset.order; return renderModels(); }
  const row = e.target.closest(".lines .it");
  if (!row || e.target.closest("button:not([data-unfold]), a, .open")) return;
  board.open = board.open === row.dataset.model ? null : row.dataset.model;
  renderModels();
});
