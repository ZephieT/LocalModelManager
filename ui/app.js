"use strict";
// Local Model Manager web UI. Plain JS, no build step; served by the daemon itself.

const $ = (s, el = document) => el.querySelector(s);
const esc = (v) => String(v ?? "").replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[c]));
// Memory in binary gigabytes, labelled GiB so the numbers match the daemon's messages.
const gb = (b) => (b ? (b / 1024 ** 3).toFixed(b >= 100 * 1024 ** 3 ? 0 : 1) + " GiB" : "–");

// A small in-page dialog (window.confirm may not show in the native window).
// buttons: [{ label, value, primary?, danger? }]; resolves to the chosen value, or null.
function ask(text, buttons) {
  return new Promise((resolve) => {
    const box = $("#ask");
    $("#ask-text").textContent = text;
    const row = $("#ask-buttons");
    row.innerHTML = "";
    const done = (v) => { box.classList.add("hidden"); document.removeEventListener("keydown", onKey); resolve(v); };
    const onKey = (e) => { if (e.key === "Escape") done(null); };
    for (const b of [...buttons, { label: "取消", value: null }]) {
      const el = document.createElement("button");
      el.className = "btn " + (b.primary ? "primary" : b.danger ? "danger" : "ghost");
      el.textContent = b.label;
      el.onclick = () => done(b.value);
      row.appendChild(el);
    }
    document.addEventListener("keydown", onKey);
    box.classList.remove("hidden");
  });
}
const STATE = { ready: "运行中", loading: "加载中", failed: "失败", stopping: "正在停止" };
// Warning codes from the daemon, in the app's language.
function warnText(w) {
  switch (w.code) {
    case "over_budget": return `预计占用 ${gb(w.needed_bytes)}，剩余预算 ${gb(w.limit_bytes)}，可能触发换页。`;
    case "memory_capped": return `多模型运行时限用 ${gb(w.limit_bytes)}，低于预计需求 ${gb(w.needed_bytes)}，可能降速。`;
    case "memory_pressure_risk": return `预计需要 ${gb(w.needed_bytes)}，系统可用 ${gb(w.limit_bytes)}。长输入可能触发换页，建议缩短上下文。`;
    case "system_memory_low": return `可用内存仅剩 ${gb(w.limit_bytes)}，请卸载模型或关闭其他程序。`;
    case "stray_engine": return `未托管的 ${w.model_id || "引擎"}（进程 ${w.pid}${w.detail ? "，" + w.detail : ""}）占用约 ${gb(w.bytes)}。`;
    case "stale_engines_stopped": return `已停止上次异常退出后残留的${w.detail || "引擎"}。`;
    case "model_paged_out": return `${w.model_id} 可能在频繁换页，模型文件驻留 ${gb(w.bytes)}，峰值 ${gb(w.limit_bytes)}。建议释放内存后重新加载，或调小上下文。`;
    default: return w.message;
  }
}

if (new URLSearchParams(location.search).get("shell") === "tauri") document.body.classList.add("native");

// The native window's Tauri API, when the page runs inside the app.
const tauriWin = () => {
  try { return window.__TAURI__?.window?.getCurrentWindow?.() || null; } catch { return null; }
};

// Window dragging: Tauri's data-tauri-drag-region handles most of it; this also covers
// clicks on text inside the top bar and the sidebar title, but never on controls.
document.addEventListener("mousedown", (e) => {
  if (e.button !== 0 || !document.body.classList.contains("native")) return;
  if (e.target.closest("input, button, select, textarea, a, label, .seg")) return;
  if (!e.target.closest(".dragstrip, .topbar, .brand")) return;
  const w = tauriWin();
  if (!w) return;
  if (e.detail === 2) { w.toggleMaximize?.().catch(() => {}); return; }
  w.startDragging?.().catch(() => {});
});

// Theme: light, dark or follow the system. Saved in this browser's storage.
function applyTheme(t) {
  if (t === "light" || t === "dark") document.documentElement.dataset.theme = t;
  else delete document.documentElement.dataset.theme;
  document.querySelectorAll("#theme button").forEach((b) => {
    b.classList.toggle("on", b.dataset.theme === t);
    b.setAttribute("aria-checked", String(b.dataset.theme === t));
  });
  // The native window's frosted background follows the window theme; null means system.
  tauriWin()?.setTheme?.(t === "light" || t === "dark" ? t : null).catch(() => {});
}
const savedTheme = (() => { try { return localStorage.getItem("theme") || "system"; } catch { return "system"; } })();
applyTheme(savedTheme);
document.querySelectorAll("#theme button").forEach((b) => b.addEventListener("click", () => {
  try { localStorage.setItem("theme", b.dataset.theme); } catch {}
  applyTheme(b.dataset.theme);
}));

async function api(path, opts = {}) {
  const init = { method: opts.method || "GET", headers: {} };
  if (opts.body !== undefined) {
    init.method = opts.method || "POST";
    init.headers["Content-Type"] = "application/json";
    init.body = JSON.stringify(opts.body);
  }
  const r = await fetch(path, init);
  const text = await r.text();
  let data;
  try { data = text ? JSON.parse(text) : {}; } catch { data = { raw: text }; }
  if (!r.ok) {
    const e = new Error(data?.error?.type === "model_busy" ? "模型正在处理请求，请等回复结束后再切换。" : data?.error?.message || text || r.statusText);
    e.type = data?.error?.type;
    e.code = data?.error?.code;
    e.details = data?.error?.details;
    throw e;
  }
  return data;
}

function toast(msg, ms = 3200) {
  const t = $("#toast");
  t.textContent = msg;
  t.classList.remove("hidden");
  clearTimeout(toast._t);
  toast._t = setTimeout(() => t.classList.add("hidden"), ms);
}

let status = null;
let models = [];
let current = null; // model id open in the drawer

// ------------------------------------------------------------------ views

const TITLES = { models: "模型", folders: "模型目录", connect: "连接客户端", engines: "推理引擎", system: "本机状态" };
function route() {
  const v = (location.hash || "#models").slice(1);
  const view = TITLES[v] ? v : "models";
  document.querySelectorAll(".view").forEach((el) => el.classList.toggle("hidden", el.id !== "view-" + view));
  document.querySelectorAll("nav a").forEach((a) => a.classList.toggle("on", a.dataset.view === view));
  $("#title").textContent = TITLES[view];
  $("#search").classList.toggle("hidden", view !== "models");
  $("#add-engine").classList.toggle("hidden", view !== "engines");
  if (view === "connect") renderConnect();
  else $("#sharing")?.replaceChildren();
  if (view === "engines") renderEngines();
  if (view === "folders") refreshFolders();
  if (view === "system") renderSystem();
}
window.addEventListener("hashchange", route);

let readingMemory = false;
async function refreshMemory() {
  if (document.hidden || readingMemory) return;
  readingMemory = true;
  try {
    const { used_bytes: used, total_bytes: total } = await api("/lmm/memory");
    if (!Number.isFinite(used) || !Number.isFinite(total) || total <= 0 || used < 0 || used > total) {
      throw new Error("无效的系统内存读数");
    }
    const percent = used / total * 100;
    $("#mem-percent").textContent = Math.round(percent) + "%";
    $("#mem-bar").style.width = percent + "%";
    const usedGiB = (used / 1024 ** 3).toFixed(1);
    const totalGiB = Number((total / 1024 ** 3).toFixed(1));
    $("#mem-text").textContent = `已用 ${usedGiB} / ${totalGiB} GiB`;
  } catch {
    $("#mem-percent").textContent = "–";
    $("#mem-bar").style.width = "0%";
    $("#mem-text").textContent = "暂时无法读取";
  } finally {
    readingMemory = false;
  }
}

async function refreshStatus() {
  status = await api("/lmm/status");
  $(".brand").title = "v" + status.version;
  $("#app-version").textContent = "v" + status.version;
  const m = status.memory;
  const modelBytes = m.measured_bytes ?? m.in_use_bytes;
  const mapped = m.measured_mapped_bytes || 0;
  const mappedLine = mapped > 256 * MiB ? `\n其中 ${gb(mapped)} 是映射进内存的模型文件（llama.cpp 默认这样读模型）。活动监视器进程的“内存”列不算这部分，所以那里看到的会少这么多。` : "";
  const lines = [`系统可用内存 ${gb(m.available_bytes)}`];
  if (modelBytes > 0) {
    lines.push(`模型占用 ${gb(modelBytes)}（采样前按估算值计）${mappedLine}`, `加载时的估算 ${gb(m.in_use_bytes)}`);
  } else {
    lines.push("模型占用 0 GiB");
  }
  lines.push(`模型内存预算 ${gb(m.budget_bytes)}`);
  $(".mem").title = lines.join("\n");
  const available = $("#system-available");
  if (available) available.textContent = gb(m.available_bytes);
  const ws = status.warnings || [];
  if (status.config_issues?.length) ws.push({ message: "配置文件需要修复，共享和客户端同步已暂停。请到「本机状态」查看。" });
  if (status.legacy_bind && !localStorage.getItem("lan-migrated")) {
    localStorage.setItem("lan-migrated", "1");
    toast("升级后仅允许本机访问。如需家庭设备连接，请在「连接客户端」开启家庭局域网共享。", 10000);
  }
  if (location.hash === "#system" && $("#recovery")?.dataset.issues !== JSON.stringify(status.config_issues)) renderSystem();
  $("#mem-bar").classList.toggle("low-memory", ws.some((w) => w.code === "system_memory_low"));
  $("#sys-warn").classList.toggle("hidden", ws.length === 0);
  $("#sys-warn").innerHTML = ws.map((w) => `<div class="warn-line">${esc(warnText(w))}${w.code === "stray_engine" ? ` <button class="btn small danger" data-stray="${Number(w.pid)}">停止</button>` : ""}</div>`).join("");
}

// Stopping a stray engine only happens on the user's press, after a second look.
document.addEventListener("click", async (e) => {
  const b = e.target.closest("[data-stray]");
  if (!b) return;
  const pid = Number(b.dataset.stray);
  const w = (status?.warnings || []).find((x) => x.code === "stray_engine" && x.pid === pid);
  const ok = await ask(`停止进程 ${pid}${w ? `（${w.model_id || "引擎"}，约 ${gb(w.bytes)}）` : ""}？\n\n它不是本程序现在管理的。如果是你自己有意开着的，请选“取消”。`, [{ label: "停止", value: true, danger: true }]);
  if (!ok) return;
  b.disabled = true;
  b.textContent = "正在停止…";
  try {
    await api(`/lmm/strays/${pid}/stop`, { body: {} });
    toast(`已停止进程 ${pid}`);
    await tick();
  } catch (err) {
    toast(err.message, 6000);
    b.disabled = false;
    b.textContent = "停止";
  }
});

async function refreshModels() {
  const r = await api("/lmm/models");
  const peerState = list => JSON.stringify(list.filter(m => m.remote_capabilities)
    .map(m => [m.id, m.display_name, m.remote_capabilities]).sort(([a], [b]) => a.localeCompare(b)));
  const changed = peerState(models) !== peerState(r.models);
  models = r.models;
  renderModels();
  if (changed && location.hash === "#connect" && $("#opencode")?.clientData) {
    renderClient($("#opencode"));
    renderClient($("#open-webui"));
  }
}

function renderModels() {
  const q = $("#search").value.trim().toLowerCase();
  const list = models
    .filter((m) => !m.is_draft)
    .filter((m) => !q || (m.id + " " + (m.display_name || "") + " " + (m.repo || "")).toLowerCase().includes(q))
    .sort((a, b) => (b.instance ? 1 : 0) - (a.instance ? 1 : 0) || a.id.localeCompare(b.id));
  const empty = $("#models-empty");
  empty.classList.toggle("hidden", list.length > 0);
  if (!list.length) renderEmpty(empty, q);
  $("#models").innerHTML = list.map(modelCard).join("");
}

function renderEmpty(panel, query) {
  if (query) {
    panel.innerHTML = '<p class="empty">没有匹配的模型</p>';
    return;
  }
  const installed = (status?.engines || []).filter(e => e.installed).map(e => e.name);
  const discovered = (status?.discovered || []).filter(e => !e.cli_only).map(e => e.name);
  const drafts = models.filter(m => m.is_draft).length;
  const header = drafts ? "还需要一个主模型" : "添加你的第一个模型";
  const message = drafts
    ? `已找到 ${drafts} 个草稿模型。添加同系列的主模型后，才能使用它们加速推理。`
    : "选择存放 GGUF 文件或 MLX 权重的文件夹。管理器会扫描子目录，保留文件的原始位置。";
  const html = `<div class="glass welcome">
    <img src="/logo.png" width="64" height="64" alt="">
    <h2>${header}</h2>
    <p>${message}</p>
    <div class="row"><a class="btn primary" href="#folders">添加模型目录</a>
      <a class="btn" href="#engines">${installed.length ? "管理引擎" : "设置推理引擎"}</a></div>
    <div class="welcome-engine">${installed.length
      ? `<i class="dot ready"></i>已检测到 ${esc(installed.join("、"))}`
      : discovered.length
        ? `发现 ${esc(discovered.join("、"))}，可在「推理引擎」中设置。`
        : "未检测到本机引擎。已有 llama-server 或 splash 时，请指定程序路径。"}
    </div>
  </div>`;
  if (panel.innerHTML !== html) panel.innerHTML = html;
}

function loadHint(message) {
  const rules = [
    [/invalid memory size|expert_memory is out of range/i, "请检查总内存和专家权重内存上限，或将两项恢复为 auto。"],
    [/out of memory|insufficient memory|failed to allocate|not enough memory/i, "引擎内存不足。请缩短上下文或关闭其他占用内存的程序。"],
    [/vision projector is missing/i, "找不到视觉投影文件，请在调参页重新选择或清空视觉投影路径。"],
    [/draft model is missing/i, "找不到草稿模型，请在调参页重新选择草稿或关闭起草。"],
    [/model file is missing|no model file found|unknown model /i, "找不到模型文件。请检查模型目录或外接磁盘，然后重新检测。"],
    [/not installed|no installed engine|engine executable is missing/i, "找不到引擎，请到「推理引擎」检查程序路径并重新检测。"],
    [/not executable|permission denied|operation not permitted/i, "没有访问权限，请检查模型的读取权限和引擎的执行权限。"],
    [/address already in use|no free port/i, "引擎端口被占用，请关闭冲突的服务后重试。"],
    [/timed out|did not become ready|still loading/i, "引擎启动超时，请在日志中检查加载进度和内存占用。"],
  ];
  const hint = rules.find(([pattern]) => pattern.test(message))?.[1];
  if (hint) return hint;
  const match = String(message).match(/(\w+) (?:is out of range|must be an integer)|invalid choice for (\w+)/);
  if (match) return `参数 ${match[1] || match[2]} 的值无效，请在调参页检查。`;
}

// ------------------------------------------------------------------ model folders

async function pickPath(directory, title) {
  const T = window.__TAURI__;
  const options = { directory, title, multiple: false };
  return T.dialog?.open ? T.dialog.open(options) : T.core.invoke("plugin:dialog|open", { options });
}

const folderErrors = {
  missing: "找不到目录，请检查路径或连接外接磁盘。",
  permission: "没有读取权限，请在系统设置中允许访问该目录。",
  not_directory: "请选择存放模型的文件夹，不能直接添加文件。",
  unreadable: "无法读取目录，请检查磁盘和目录权限。",
  partial: "部分文件无法读取，请检查权限和文件链接。",
  limited: "文件数量超过扫描上限，请改选更具体的子目录。",
  absolute_path: "请输入完整路径，或使用 ~/ 指向个人目录。",
  duplicate: "该目录已在扫描列表中，请检查现有目录和自动检测的位置。",
  repair_settings: "设置文件需要修复，请到「本机状态」恢复配置。",
  stale: "目录列表已变化，请核对后再试。",
  save_failed: "无法保存，请检查配置目录的写入权限和可用空间。",
  in_use: "变更会影响已加载的模型，请先在「模型」页卸载相关模型。",
};

const folderForm = $("#folder-form");
const folderInput = $("#folder-path");
const folderFeedback = $("#folder-feedback");
const folderHelp = folderFeedback.textContent;
let folderBusy = false;

function folderMessage(message, warning = false) {
  folderFeedback.textContent = message;
  folderFeedback.classList.toggle("fail", warning);
}

function folderRow(folder) {
  const { path, state, source, models: count, drafts } = folder;
  const names = { folder: "配置文件", huggingface: "Hugging Face", lmstudio: "LM Studio", engine: "引擎", "llama.cpp": "llama.cpp" };
  const title = path.split(/[\\/]/).filter(Boolean).pop() || path;
  const action = source === "app" ? "remove" : source === "folder" ? (state === "paused" ? "resume" : "pause") : null;
  const labels = { remove: "移除", pause: "暂停扫描", resume: "恢复扫描" };
  const results = [];
  if (count) results.push(`${count} 个模型`);
  if (drafts) results.push(`${drafts} 个草稿`);
  if (state === "paused") results.push("已暂停");
  if (state === "ok" && !results.length) results.push(action ? "没有发现新模型，请检查文件格式或其他目录是否已收录。" : "无新增模型");
  const absent = !action && state === "missing";
  if (absent) results.push("目录不存在");
  const warning = !absent && folderErrors[state];
  return `<div class="folder-row">
    <div class="folder-info">
      <div class="row"><strong>${esc(title)}</strong>${names[source] ? `<span class="muted small">${names[source]}</span>` : ""}</div>
      <div class="mono muted">${esc(path)}</div>
      <div class="small">${results.join("，")}${warning ? ` <span class="fail">${warning}</span>` : ""}</div>
    </div>
    ${action ? `<button class="btn small ${action === "remove" ? "danger" : ""}" data-folder="${action}" data-path="${esc(path)}">${labels[action]}</button>` : ""}
  </div>`;
}

function renderFolders({ folders }) {
  const manual = folders.filter(f => ["app", "folder"].includes(f.source));
  const automatic = folders.filter(f => !["app", "folder"].includes(f.source));
  $("#folder-list").innerHTML = manual.length ? `<div class="glass card folder-card">
    <div class="row between"><h3>扫描目录</h3><a href="#models">查看模型</a></div>
    ${manual.map(folderRow).join("")}</div>` : "";
  $("#folder-defaults").innerHTML = automatic.map(folderRow).join("");
}

async function refreshFolders() {
  if (folderBusy) return;
  try {
    const data = await api("/lmm/model-dirs");
    if (!folderBusy) {
      renderFolders(data);
      folderMessage(folderHelp);
    }
  } catch { folderMessage("无法获取模型目录，请检查后台服务后重新检测。", true); }
}

async function editFolder(action, path) {
  if (folderBusy) return;
  if (action === "remove" || action === "pause") {
    const label = action === "remove" ? "移除目录" : "暂停扫描";
    const ok = await ask(`${label}？\n${path}\n\n仅在此目录找到的模型会从列表中移除。磁盘文件和已保存的参数会保留。`,
      [{ label, value: true, danger: true }]);
    if (!ok) return;
  }
  folderBusy = true;
  folderMessage("正在扫描模型目录…");
  const controls = $("#view-folders").querySelectorAll("input, button");
  controls.forEach(el => { el.disabled = true; });
  try {
    const data = await api("/lmm/model-dirs", { body: { action, path } });
    renderFolders(data);
    if (action === "add") folderInput.value = "";
    const count = data.folders.reduce((n, f) => n + f.models, 0);
    folderMessage(`扫描完成，已收录 ${count} 个本地主模型。`);
    await tick();
  } catch (e) {
    if (e.code === "stale") {
      const data = await api("/lmm/model-dirs").catch(() => null);
      if (data) renderFolders(data);
    }
    folderMessage(folderErrors[e.code] || "未能更新目录，请检查后台服务并重新检测。", true);
  } finally {
    folderBusy = false;
    controls.forEach(el => { el.disabled = false; });
  }
}

folderForm.onsubmit = event => {
  event.preventDefault();
  if (folderInput.value.trim()) editFolder("add", folderInput.value.trim());
};
$("#folder-list").onclick = event => {
  const button = event.target.closest("[data-folder]");
  if (button) editFolder(button.dataset.folder, button.dataset.path);
};
if (window.__TAURI__?.core) {
  $("#folder-pick").classList.remove("hidden");
  $("#folder-pick").onclick = async () => {
    try {
      const path = await pickPath(true, "选择模型目录");
      if (path) folderInput.value = String(path);
    } catch { folderMessage("无法打开选择窗口，请直接填写目录路径。", true); }
  };
}


function modelCard(m) {
  const inst = m.instance;
  const st = inst ? inst.state : null;
  // A [[custom_models]] entry: show GGUF when it points at a local file, otherwise that it is user-defined.
  const fmt = m.format === "remote" ? (m.gguf ? "GGUF" : "自定义") : (m.format || "").toUpperCase();
  const specs = [...new Set([fmt, m.quant, m.size_bytes && gb(m.size_bytes)].filter(Boolean))];
  const source = [m.repo || m.source, m.gguf?.size_label, ...(m.engines || [])].filter(Boolean).join("\n");
  const stateHtml = inst
    ? `<span class="state"><span class="dot ${esc(st)}"></span>${esc(STATE[st] || st)}${inst.managed ? "" : "（外部）"}</span>`
    : `<span class="state"><span class="dot"></span>未加载</span>`;
  const canRun = (m.engines || []).some(id => !status || status.engines.some(e => e.installed && e.id === id));
  let btn = "";
  if (inst?.managed && st !== "failed") {
    btn = `<button class="btn danger" data-act="unload" data-id="${esc(m.id)}">卸载</button>`;
  } else if (!inst || st === "failed") {
    btn = canRun
      ? `<button class="btn primary" data-act="load" data-id="${esc(m.id)}">${inst ? "重试" : "加载"}</button>`
      : '<a class="btn primary" href="#engines">设置引擎</a>';
    if (st === "failed") btn = `<button class="btn ghost" data-act="unload" data-id="${esc(m.id)}">清除</button>` + btn;
  }
  const live = inst && (inst.port || inst.active || inst.last_gen_tps != null)
    ? `<div class="model-activity">
        ${inst.port ? `<span>端口 ${esc(inst.port)}</span>` : ""}
        ${inst.active ? `<span>${inst.active} 个请求进行中</span>` : ""}
        ${inst.last_gen_tps != null ? `<span>上次 ${fmtTps(inst.last_gen_tps)} tok/s</span>` : ""}
      </div>`
    : "";
  const err = (st === "failed" ? failText(m.id, inst.detail) : "")
    + (inst && st !== "failed" ? (inst.warnings || []).map((w) => `<div class="small warn-line">${esc(warnText(w))}</div>`).join("") : "");
  return `<div class="glass model">
    <h3 title="${esc(source)}">${esc(m.display_name || m.id)}</h3>
    <div class="model-specs">
      ${specs.map((value) => `<span>${esc(value)}</span>`).join("")}
      ${m.draft_candidates?.length ? "<span>草稿可用</span>" : ""}
      ${m.mmproj ? "<span>视觉</span>" : ""}
    </div>
    ${!inst && !canRun ? `<div class="small muted">未找到兼容引擎，请先设置程序路径。</div>` : ""}
    ${err}${live}
    <div class="row model-actions">${stateHtml}<span class="spacer"></span>
      ${inst ? `<button class="btn ghost" data-act="monitor" data-id="${esc(m.id)}">监控</button>` : ""}${m.external ? "" : `<button class="btn ghost" data-act="open" data-id="${esc(m.id)}">调参</button>`}${btn}</div>
  </div>`;
}

$("#models").addEventListener("click", async (e) => {
  const b = e.target.closest("button[data-act]");
  if (!b) return;
  const id = b.dataset.id;
  if (b.dataset.act === "open") return openDrawer(id, "params");
  if (b.dataset.act === "monitor") return openDrawer(id, "monitor");
  b.disabled = true;
  try {
    if (b.dataset.act === "load") await loadModel(id);
    else if (await unloadModel(id)) toast("已卸载");
  } catch (err) { toast(err.message, 6000); }
  await tick();
});

async function unloadModel(id) {
  const url = `/lmm/models/${encodeURIComponent(id)}/unload`;
  try {
    await api(url, { body: {} });
  } catch (err) {
    if (err.type !== "model_busy") throw err;
    if (!await ask("这个模型正在处理请求。强制卸载会中断正在生成的回复。", [
      { label: "强制卸载", value: true, danger: true },
    ])) return false;
    await api(url, { body: { force: true } });
  }
  return true;
}

function gpuHint(gpu) {
  return `按 ${gpu.adapter.name} 估算，专用显存需要约 ${gb(gpu.estimated_bytes)}，参考预算 ${gb(gpu.adapter.budget_bytes)}。建议将 GPU 层数调到 ${gpu.suggested_layers} 层或更少。`;
}

async function loadModel(id, params, opts = {}) {
  if (status?.hardware?.gpu && !opts.force && !opts.make_room) {
    const preview = await api(`/lmm/models/${encodeURIComponent(id)}/preview`, { body: { params } });
    if (preview.gpu?.over_budget && !await ask(gpuHint(preview.gpu), [{ label: "仍然加载", value: true }])) {
      throw new Error("已取消加载");
    }
  }
  try {
    const r = await api(`/lmm/models/${encodeURIComponent(id)}/load`, { body: { params, ...opts } });
    const swapped = r.unloaded || [];
    toast(swapped.length
      ? `已卸载 ${swapped.join("、")}，正在加载 ${id}`
      : "正在加载…", 4500);
  } catch (err) {
    if (err.type !== "not_enough_memory" || opts.force || opts.make_room) {
      const hint = loadHint(err.message);
      if (hint) throw new Error(hint);
      throw err;
    }
    const d = err.details;
    const head = `内存不够：${id} 需要约 ${gb(d.needed_bytes)}，现在已用 ${gb(d.in_use_bytes)}，上限 ${gb(d.budget_bytes)}。`;
    const force = { label: "仍然加载", value: "force", danger: true };
    const choice = d.would_unload.length
      ? await ask(`${head}\n\n可以先卸载 ${d.would_unload.join("、")} 再加载。仍然加载可能会用到交换空间，速度很慢。`,
          [{ label: "卸载后加载", value: "make_room", primary: true }, force])
      : await ask(`${head}\n\n即使卸载其他模型也放不下，可以在调参页调小上下文长度。仍然加载可能会用到交换空间，速度很慢。`, [force]);
    if (choice === "make_room") return loadModel(id, params, { make_room: true });
    if (choice === "force") return loadModel(id, params, { force: true });
    throw new Error("已取消加载");
  }
}

$("#search").addEventListener("input", renderModels);
$("#rescan").addEventListener("click", async () => {
  $("#rescan").disabled = true;
  try {
    await api("/lmm/rescan", { body: {} });
    await tick();
    if (location.hash === "#connect") renderConnect();
    if (location.hash === "#folders") await refreshFolders();
    if (location.hash === "#engines") await renderEngines();
    toast("检测完成");
  }
  catch (e) { toast(e.message); }
  $("#rescan").disabled = false;
});

// ------------------------------------------------------------------ drawer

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
      <label>闲置自动卸载（分钟）</label><input class="glass-input" type="number" name="idle" value="${esc(d.profile?.idle_unload_minutes ?? "")}" placeholder="不卸载">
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
      if (r.pressure_limited) parts.push("系统内存压力较高，已临时降低加载预算");
      if (r.kv_bytes) parts.push(`KV 缓存 ${gb(r.kv_bytes)}`);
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
  const loaded = detail.instance?.state === "ready";
  $("#d-body").innerHTML = `
    <div class="row">
      <button class="btn" id="bench" ${loaded ? "" : "disabled"}>开始测速</button>
      ${loaded ? "" : '<span class="muted">测速需加载模型</span>'}
    </div>
    <h4>调参目标</h4>
    <div class="row">
      <select class="glass-input" id="goal" aria-label="调参目标"><option value="speed">最快生成速度</option><option value="context">最长上下文</option></select>
      <label for="trials">最多尝试</label>
      <input class="glass-input" type="number" id="trials" value="10" min="2" max="40" style="width:80px">
      <button class="btn primary" id="tune" title="反复加载模型并测速，手动采用结果" ${detail.instance ? "disabled" : ""}>开始调参</button>
    </div>
    ${detail.instance ? '<p class="muted">调参前请卸载模型</p>' : ""}
    <div id="job" style="margin-top:14px"></div>`;
  $("#bench").addEventListener("click", () => runJob(`/lmm/models/${encodeURIComponent(current)}/bench`, {}));
  $("#tune").addEventListener("click", () =>
    runJob(`/lmm/models/${encodeURIComponent(current)}/autotune`, { goal: $("#goal").value, max_trials: parseInt($("#trials").value, 10) || 10 }));
}

async function runJob(path, body) {
  const box = $("#job") || $("#d-body");
  try {
    const { job } = await api(path, { body });
    for (;;) {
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
      await new Promise((r) => setTimeout(r, 1000));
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

// ------------------------------------------------------------------ live monitor

const fmtNum = (n) => (n == null ? "–" : Number(n).toLocaleString("zh-CN"));
const fmtTps = (x) => (x == null ? "–" : x >= 100 ? x.toFixed(0) : x.toFixed(1));
const fmtMs = (ms) => (ms == null ? "–" : ms >= 10000 ? (ms / 1000).toFixed(0) + " 秒" : ms >= 1000 ? (ms / 1000).toFixed(1) + " 秒" : Math.round(ms) + " 毫秒");
const fmtDur = (s) => (s < 60 ? `${s} 秒` : s < 3600 ? `${Math.floor(s / 60)} 分钟` : `${Math.floor(s / 3600)} 小时 ${Math.floor((s % 3600) / 60)} 分`);
const clock = (ms) => new Date(ms).toLocaleTimeString("zh-CN", { hour12: false });
const API_NAME = { openai: "OpenAI", anthropic: "Anthropic", ollama: "Ollama" };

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
function sparkline(values, color = "var(--accent)") {
  const v = values.filter((x) => x != null && isFinite(x));
  if (v.length < 2) return `<svg class="spark" viewBox="0 0 120 32" preserveAspectRatio="none"></svg>`;
  const max = Math.max(...v) || 1, min = Math.min(0, ...v);
  const pts = v.map((x, i) => [(i / (v.length - 1)) * 120, 30 - ((x - min) / (max - min || 1)) * 26]);
  const line = smoothPath(pts);
  const id = "g" + Math.random().toString(36).slice(2, 8);
  return `<svg class="spark" viewBox="0 0 120 32" preserveAspectRatio="none">
    <defs><linearGradient id="${id}" x1="0" x2="0" y1="0" y2="1"><stop offset="0" style="stop-color:${color};stop-opacity:.35"/><stop offset="1" style="stop-color:${color};stop-opacity:0"/></linearGradient></defs>
    <path d="${line} L120,32 L0,32 Z" fill="url(#${id})"/><path d="${line}" fill="none" style="stroke:${color}" stroke-width="1.8" vector-effect="non-scaling-stroke"/></svg>`;
}

// A chart label in HTML over the stretched SVG, so the text keeps its shape.
// x is a percentage of the width, y the top in pixels.
function axLabel(text, x, y, anchor = "start") {
  return `<span class="ax ${anchor}" style="left:${x.toFixed(2)}%;top:${y.toFixed(0)}px">${esc(text)}</span>`;
}

// Bars for the generation speed of recent requests (oldest left).
function speedChart(recent) {
  const rs = recent.slice().reverse();
  const W = 600, H = 150, pad = 4;
  if (!rs.length) return `<div class="chart-empty">暂无数据</div>`;
  const vals = rs.map((r) => r.gen_tps || 0);
  const max = Math.max(...vals, 1) * 1.15;
  const slot = (W - pad) / Math.max(rs.length, 12);
  const bw = Math.max(4, Math.min(26, slot * 0.62));
  const tickY = (t) => H - 16 - (t / max) * (H - 30);
  const ticks = [0, max / 2, max].map((t) => `<g class="tick"><line x1="${pad}" x2="${W}" y1="${tickY(t)}" y2="${tickY(t)}"/></g>`).join("");
  const labels = [0, max / 2, max].map((t) => `<span class="ax y" style="top:${(tickY(t) - 6).toFixed(0)}px">${fmtTps(t)}</span>`).join("");
  const bars = rs.map((r, i) => {
    const h = Math.max(2, ((r.gen_tps || 0) / max) * (H - 30));
    const x = pad + i * slot + (slot - bw) / 2;
    const cls = r.error ? "bad" : r.aborted ? "stopped" : r.gen_tps == null ? "none" : "ok";
    const tip = `${clock(r.started_ms)} ${API_NAME[r.api] || r.api}\n${r.error ? "出错：" + r.error : r.aborted ? "已停止" : "完成"}\n生成 ${fmtTps(r.gen_tps)} tok/s\n输出 ${fmtNum(r.completion_tokens)} token`;
    return `<rect class="bar ${cls}" x="${x.toFixed(1)}" y="${(H - 16 - h).toFixed(1)}" width="${bw.toFixed(1)}" height="${h.toFixed(1)}" rx="${Math.min(5, bw / 2)}"><title>${esc(tip)}</title></rect>`;
  }).join("");
  return `<div class="chart-wrap yaxis"><svg class="chart" viewBox="0 0 ${W} ${H}" preserveAspectRatio="none">${ticks}${bars}</svg>
    ${labels}<div class="xlabels">${axLabel("较早", 0.5, H - 12)}${axLabel("最新", 99.5, H - 12, "end")}</div></div>`;
}

function usageSize(bytes) {
  if (bytes === 0) return "0 GiB";
  if (bytes > 0 && bytes < 0.05 * 1024 ** 3) return "<0.1 GiB";
  return gb(bytes);
}

function resourceLegend(proc, unified) {
  const ram = unified ? "统一内存" : "内存";
  const vram = proc && proc.vram_bytes == null ? "暂无数据" : usageSize(proc?.vram_bytes);
  return `<span><i class="ram"></i>${ram} ${esc(usageSize(proc?.memory_bytes))}</span>
    ${unified ? "" : `<span><i class="vram"></i>专用显存 ${esc(vram)}</span>`}
    <span><i class="cpu"></i>CPU</span>`;
}

// RAM and dedicated VRAM share a GiB scale. CPU uses its own percentage scale.
function resourceChart(samples, unified) {
  const W = 600, H = 150, pad = 4;
  if (samples.length < 2) return `<div class="chart-empty">采集中…</div>`;
  const t1 = samples[samples.length - 1].t, t0 = Math.min(samples[0].t, t1 - 60000);
  const x = (t) => pad + ((t - t0) / (t1 - t0 || 1)) * (W - pad * 2);
  const peakMem = Math.max(...samples.map((s) => s.memory_bytes));
  const vramValues = unified ? [] : samples.map((s) => s.vram_bytes).filter(Number.isFinite);
  const peakVram = vramValues.length ? Math.max(...vramValues) : null;
  const maxMem = Math.max(peakMem, peakVram ?? 0, 1) * 1.15;
  const maxCpu = Math.max(100, ...samples.map((s) => s.cpu_percent)) * 1.1;
  const y = (bytes) => H - 18 - (bytes / maxMem) * (H - 30);
  const mem = smoothPath(samples.map((s) => [x(s.t), y(s.memory_bytes)]));
  // Start a new segment after a missing measurement.
  let vram = "";
  if (vramValues.length) {
    let start = true;
    for (const s of samples) {
      if (Number.isFinite(s.vram_bytes)) {
        vram += `${start ? "M" : "L"}${x(s.t).toFixed(1)},${y(s.vram_bytes).toFixed(1)}`;
        start = false;
      } else {
        start = true;
      }
    }
  }
  const cpu = smoothPath(samples.map((s) => [x(s.t), H - 18 - (s.cpu_percent / maxCpu) * (H - 30)]));
  const span = Math.round((t1 - t0) / 60000);
  const gpuNote = unified ? "CPU 和 GPU 共享内存" : peakVram == null ? "" : `显存最高 ${usageSize(peakVram)}`;
  return `<div class="chart-wrap"><svg class="chart" viewBox="0 0 ${W} ${H}" preserveAspectRatio="none">
    <defs><linearGradient id="memfill" x1="0" x2="0" y1="0" y2="1"><stop offset="0" style="stop-color:var(--accent);stop-opacity:.32"/><stop offset="1" style="stop-color:var(--accent);stop-opacity:0"/></linearGradient></defs>
    <g class="tick"><line x1="0" x2="${W}" y1="${H - 18}" y2="${H - 18}"/></g>
    <path d="${mem} L${x(t1)},${H - 18} L${x(samples[0].t)},${H - 18} Z" fill="url(#memfill)"/>
    <path d="${mem}" class="line ram" vector-effect="non-scaling-stroke"/>
    ${vram ? `<path d="${vram}" class="line vram" vector-effect="non-scaling-stroke"/>` : ""}
    <path d="${cpu}" class="line cpu" vector-effect="non-scaling-stroke"/></svg>
    ${axLabel(`内存最高 ${usageSize(peakMem)}`, 0.5, 0)}
    ${gpuNote ? axLabel(gpuNote, 99.5, 0, "end") : ""}
    ${axLabel(span >= 1 ? span + " 分钟前" : "1 分钟前", 0.5, H - 12)}${axLabel("现在", 99.5, H - 12, "end")}</div>`;
}

const MiB = 1024 * 1024;

// The memory tile's second line. Model files llama.cpp maps into memory are real RAM, but
// Activity Monitor files them under Cached Files, so its Memory column shows less.
function memNote(proc, d) {
  const cpu = `CPU ${proc.cpu_percent.toFixed(0)}%`;
  const mapped = proc.mapped_bytes || 0;
  if (mapped > 256 * MiB) {
    const why = `其中 ${gb(mapped)} 是映射进内存的模型文件。活动监视器进程的“内存”列不算它，所以只显示 ${gb(proc.memory_bytes - mapped)}。加载时估算 ${gb(d.est_memory_bytes)}。`;
    return `<span title="${esc(why)}">${cpu}，映射 ${gb(mapped)}</span>`;
  }
  return `${cpu}，预估 ${gb(d.est_memory_bytes)}`;
}

function statTile(label, value, unit, sub, spark = "") {
  return `<div class="stat glass-inset"><div class="stat-label">${label}</div>
    <div class="stat-value">${value}<small>${unit}</small></div><div class="stat-sub">${sub}</div>${spark}</div>`;
}

let mon = { id: null, logNext: 0, timer: null };
function renderMonitor() {
  $("#drawer-panel").classList.add("wide");
  // Opening the tab again replaces the previous poll instead of running a second one beside it,
  // which would fetch the same log lines twice.
  clearTimeout(mon.timer);
  mon = { id: current, logNext: 0, timer: null, logs: [] };
  $("#d-body").innerHTML = `<div id="mon"><div class="mon-wait muted">正在读取…</div></div>`;
  pollMonitor(mon);
}

async function pollMonitor(run) {
  const live = () => run === mon && tab === "monitor" && current === run.id && !$("#drawer").classList.contains("hidden");
  if (!live()) return;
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
  box.innerHTML = `<div class="mon-empty glass-inset">
    <b>${notLoaded ? "模型未加载" : "无法读取运行状态"}</b>
    ${notLoaded ? "" : `<p class="muted">${esc(e.message)}</p>`}
    ${notLoaded && detail && !detail.external ? `<button class="btn primary" id="mon-load">加载</button>` : ""}</div>`;
  $("#mon-load")?.addEventListener("click", async (ev) => {
    ev.target.disabled = true;
    try { await loadModel(mon.id); await tick(); } catch (err) { toast(err.message, 6000); ev.target.disabled = false; }
  });
  mon.logNext = 0; mon.logs = [];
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
      <div class="mon-grid" id="mon-stats"></div>
      <div class="mon-charts">
        <div class="glass-inset panel"><div class="panel-title">生成速度 <span class="muted small">tok/s</span></div><div id="mon-speed"></div></div>
        <div class="glass-inset panel"><div class="panel-title">资源占用 <span class="legend" id="mon-legend"></span></div><div id="mon-res"></div></div>
      </div>
      <div class="glass-inset panel" id="mon-ctx"></div>
      <div class="glass-inset panel"><div class="panel-title">最近请求</div><div id="mon-recent" class="mon-table"></div></div>
      <details class="glass-inset panel" id="mon-logwrap"><summary class="panel-title">实时日志</summary><div class="logs mon-logs" id="mon-log"></div></details>`;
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
    ${d.paged_out ? `<div class="warn-line small mon-warn">${esc(warnText({ code: "model_paged_out", model_id: d.model_id, bytes: d.paged_out.in_memory_bytes, limit_bytes: d.paged_out.peak_bytes }))}</div>` : ""}`;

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
    ? statTile("生成速度", fmtTps(cur.current_tps ?? cur.gen_tps), " tok/s", `输出 ${fmtNum(cur.tokens)}，平均 ${fmtTps(cur.gen_tps)}`, sparkline(gen, "var(--ok)"))
    : statTile("生成速度", fmtTps(last?.gen_tps), " tok/s", cur ? `${waiting(cur) ? "等待完整响应" : "读取提示"} ${fmtMs(cur.elapsed_ms)}` : last ? `上次输出 ${last.approx_tokens ? "约 " : ""}${fmtNum(last.completion_tokens)} token` : "暂无请求", sparkline(gen, "var(--ok)"));
  const promptTile = cur && cur.phase === "prompt" && !waiting(cur)
    ? statTile("读提示", cur.prompt_total ? Math.round((cur.prompt_done / cur.prompt_total) * 100) : "…", cur.prompt_total ? " %" : "", promptLine(cur), "")
    : cur?.ttft_ms
      ? statTile("读提示速度", fmtTps(cur.prompt_total ? cur.prompt_total / Math.max(0.01, cur.ttft_ms / 1000) : null), " tok/s", `首字 ${fmtMs(cur.ttft_ms)}${cur.prompt_total ? `，输入 ${fmtNum(cur.prompt_total)} token` : ""}`, sparkline(recent.map((r) => r.prompt_tps).reverse(), "var(--warn)"))
      : statTile("读提示速度", fmtTps(last?.prompt_tps), " tok/s", last?.ttft_ms != null ? `首字 ${fmtMs(last.ttft_ms)}` : "首字 –", sparkline(recent.map((r) => r.prompt_tps).reverse(), "var(--warn)"));
  const unified = status?.hardware?.unified_memory === true;
  const memTile = d.managed
    ? statTile(unified ? "统一内存" : "内存", proc ? esc(usageSize(proc.memory_bytes).replace(" GiB", "")) : "–", proc ? " GiB" : "", proc ? memNote(proc, d) : "正在测量…", sparkline(res.map((s) => s.memory_bytes), "var(--accent)"))
    : statTile("内存", "–", "", "外部服务");
  $("#mon-stats").innerHTML =
    genTile +
    promptTile +
    statTile("请求", d.active, d.active ? " 进行中" : "", `${d.slots ? `并行 ${d.slots}` : "并行 –"}${queued}，累计 ${fmtNum(d.totals.requests)} 次`) +
    memTile;

  $("#mon-speed").innerHTML = speedChart(recent);
  $("#mon-legend").innerHTML = d.managed ? resourceLegend(proc, unified) : "";
  $("#mon-res").innerHTML = d.managed ? resourceChart(res, unified) : `<div class="chart-empty">外部服务无资源数据</div>`;

  const ctx = d.context || {};
  const pct = ctx.size && ctx.last_tokens ? Math.min(100, (ctx.last_tokens / ctx.size) * 100) : 0;
  const t = d.totals;
  $("#mon-ctx").innerHTML = `<div class="ctx-row"><div style="flex:1">
      <div class="panel-title">上下文 <span class="muted small">${ctx.last_tokens ? `上次 ${d.last?.approx_prompt ? "约 " : ""}${fmtNum(ctx.last_tokens)} / ${fmtNum(ctx.size)} token` : ctx.size ? `上限 ${fmtNum(ctx.size)} token` : "上限未知"}</span>
        <span class="tag" title="${esc(ctxNote(ctx))}">${esc(ctxSource(ctx))}</span></div>
      <div class="bar ctx-bar"><div class="${pct > 90 ? "hot" : pct > 70 ? "warm" : ""}" style="width:${pct}%"></div></div></div>
      <div class="totals"><div><b>${fmtNum(t.prompt_tokens)}</b><span>输入 token</span></div><div><b>${fmtNum(t.completion_tokens)}</b><span>输出 token</span></div>
      <div><b class="${t.errors ? "bad" : ""}">${fmtNum(t.errors)}</b><span>出错</span></div><div><b>${fmtNum(t.aborted)}</b><span>中途停止</span></div></div></div>`;

  const liveLabel = (l) => {
    if (l.phase === "generating") return "生成中";
    if (waiting(l)) return "等待响应";
    return l.prompt_total ? `读提示 ${Math.round((l.prompt_done / l.prompt_total) * 100)}%` : "读提示";
  };
  const liveRows = live.slice().reverse().map((l) => `<tr class="live">
        <td>${clock(l.started_ms)}</td><td>${esc(API_NAME[l.api] || l.api)}${l.stream ? "" : " <span class='muted'>整段</span>"}</td>
        <td>${l.prompt_total ? fmtNum(l.prompt_total) : l.prompt_estimate ? fmtNum(l.prompt_estimate) + "<span class='muted'>≈</span>" : "–"}</td><td>${fmtNum(l.tokens)}</td>
        <td>${fmtMs(l.ttft_ms)}</td><td><b>${fmtTps(l.current_tps ?? l.gen_tps)}</b></td><td>${fmtMs(l.elapsed_ms)}</td>
        <td><span class="pill live">${liveLabel(l)}</span></td></tr>`).join("");
  $("#mon-recent").innerHTML = recent.length || live.length
    ? `<table><tr><th>时间</th><th>来源</th><th>输入</th><th>输出</th><th>首字</th><th>速度</th><th>耗时</th><th>结果</th></tr>${liveRows}${recent.slice(0, 20).map((r) => `<tr>
        <td>${clock(r.started_ms)}</td><td>${esc(API_NAME[r.api] || r.api)}${r.stream ? "" : " <span class='muted'>整段</span>"}</td>
        <td>${fmtNum(r.prompt_tokens)}${r.approx_prompt ? "<span class='muted' title='引擎没报数（多半是请求中途停止了），按文字长度估算'>≈</span>" : ""}</td><td>${fmtNum(r.completion_tokens)}${r.approx_tokens ? "<span class='muted'>≈</span>" : ""}</td>
        <td>${fmtMs(r.ttft_ms)}</td><td><b>${fmtTps(r.gen_tps)}</b></td><td>${fmtMs(r.duration_ms)}</td>
        <td>${r.error ? `<span class="pill bad" title="${esc(logText(r.error))}">出错</span>` : r.aborted ? `<span class="pill">已停止</span>` : `<span class="pill ok">完成</span>`}</td></tr>`).join("")}</table>`
    : `<div class="chart-empty">暂无请求</div>`;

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

// ------------------------------------------------------------------ connect / engines / system

function renderConnect() {
  if (!status) return;
  const g = status.gateway;
  $("#connect").innerHTML = `
    <label class="switch-row glass" title="关闭后仅列出已加载的模型">
      <input type="checkbox" id="autoload" ${status.auto_load ? "checked" : ""}>
      列出所有模型，首次请求时自动加载
    </label>
    <div class="glass card" id="sharing"></div>
    <div class="glass card client" id="open-webui"><h3>Open WebUI</h3><p class="muted">正在检查配置…</p></div>
    <div class="glass card client" id="opencode"><h3>OpenCode</h3><p class="muted">正在检查配置…</p></div>
    <div class="glass card" id="compaction" hidden></div>
    <div class="glass card endpoints"><h3>本机接口地址</h3>
      <dl class="kv">
        <dt>OpenAI</dt><dd><code>${esc(g.openai_base_url)}</code></dd>
        <dt title="需引擎支持 /v1/messages">Anthropic</dt><dd><code>${esc(g.openai_base_url.replace(/\/v1$/, ""))}</code></dd>
        <dt title="/api/chat、/api/generate、/api/tags">Ollama</dt><dd><code>${esc(g.ollama_base_url)}</code></dd>
        <dt title="docs/API.md">管理接口</dt><dd><code>${esc(g.ollama_base_url)}/lmm/…</code></dd>
      </dl></div>`;
  refreshSharing();
  renderClient($("#open-webui"));
  renderClient($("#opencode"));
}

function accessError(status) {
  return ({
    400: "请检查请求参数和推理档位。",
    401: "请核对访问密钥。",
    404: "请核对模型 ID 和共享范围。",
    409: "另一个请求正在使用模型，请稍后重试。",
    503: "请检查内存和引擎日志。",
  })[status] || "请求失败，请查看引擎日志。";
}

async function refreshVisits() {
  const list = $("#lan-recent");
  if (!list || list.busy || document.hidden) return;
  list.busy = true;
  try {
    const rows = await api("/lmm/sharing/recent");
    if (!rows.length) {
      list.textContent = "尚未收到请求。如果其他设备无法连接，请核对局域网地址和防火墙设置。";
      return;
    }
    list.innerHTML = rows.map(r => {
      const result = { pending: "正在处理", running: "生成中", stopped: "已停止", done: r.inference ? "调用完成" : "查询成功" };
      const text = result[r.result] || `${r.status || ""} ${accessError(r.status)}`;
      return `<div class="row"><span>${clock(r.started_ms)}</span>
        <span>${r.device ? `${esc(r.device)} · ` : ""}${esc(r.address)} · ${esc(r.api)}</span>
        ${r.model ? `<button class="btn small" data-model="${esc(r.model)}" data-tab="${r.result === "failed" ? "logs" : "monitor"}">${esc(r.model)} ${esc(r.effort || "")}</button>` : ""}
        <span class="${r.result === "failed" ? "warn-line" : "muted"}">${esc(text)}</span></div>`;
    }).join("");
    list.onclick = e => {
      const b = e.target.closest("button");
      if (b) openDrawer(b.dataset.model, b.dataset.tab).catch(() => { $("#d-close").click(); toast("模型已不可用。"); });
    };
  } catch { list.textContent = "暂时无法读取访问记录。"; }
  finally { list.busy = false; }
}

function editDevice(models, device) {
  const dialog = document.createElement("dialog");
  dialog.className = "device-dialog";
  dialog.innerHTML = `<form>
    <h3>${device ? "管理设备" : "添加设备"}</h3>
    <label>设备名称 <input class="glass-input" name="label" maxlength="48" required value="${esc(device?.name || "")}"></label>
    <h4>允许使用的模型</h4>
    ${models.map(id => `<label class="switch-row"><input type="checkbox" name="model" value="${esc(id)}" ${device?.models.includes(id) ? "checked" : ""}>${esc(id)}</label>`).join("")}
    <p role="status" class="small warn-line"></p>
    <div class="row"><span class="spacer"></span><button type="button" class="btn ghost">取消</button>
      <button type="submit" class="btn primary">${device ? "保存" : "生成设备密钥"}</button></div>
    </form>`;
  document.body.append(dialog);
  dialog.onclose = () => { dialog.remove(); refreshSharing(); };
  const form = dialog.querySelector("form");
  const submit = form.querySelector("[type=submit]");
  const cancel = form.querySelector("[type=button]");
  const notice = form.querySelector("[role=status]");
  cancel.onclick = () => dialog.close();
  dialog.oncancel = e => { if (submit.disabled && submit.isConnected) e.preventDefault(); };
  form.onsubmit = async e => {
    e.preventDefault();
    const data = new FormData(form);
    const body = { name: data.get("label").trim(), models: data.getAll("model") };
    if (!body.name || !body.models.length) {
      notice.textContent = "请输入设备名称并勾选模型。";
      return;
    }
    submit.disabled = cancel.disabled = true;
    try {
      const result = await api("/lmm/sharing/devices" + (device ? `/${encodeURIComponent(device.id)}` : ""), {
        method: device ? "PUT" : "POST", body,
      });
      if (device) return dialog.close();
      dialog.innerHTML = `<h3>设备密钥已生成</h3><p>密钥只显示这一次，请复制到设备的 API key 输入框。</p>
        <code>${esc(result.key)}</code><div class="row"><span class="spacer"></span>
        <button class="btn ghost">关闭</button><button class="btn primary">复制密钥</button></div>`;
      dialog.querySelector(".ghost").onclick = () => dialog.close();
      const copy = dialog.querySelector(".primary");
      copy.onclick = async () => {
        try { await navigator.clipboard.writeText(result.key); copy.textContent = "已复制"; }
        catch { copy.textContent = "请手动复制密钥"; }
      };
    } catch {
      notice.textContent = "无法保存，请检查名称是否重复、共享范围和配置文件。";
      submit.disabled = cancel.disabled = false;
    }
  };
  dialog.showModal();
}

async function refreshSharing() {
  const panel = $("#sharing");
  if (!panel || panel.busy || panel.saving || $("#view-connect").classList.contains("hidden")) return;
  panel.busy = true;
  try {
    const state = await api("/lmm/sharing");
    const stopped = !state.enabled && state.errors.length > 0;
    if (panel.isConnected && !panel.saving && (!panel.editing || stopped) && panel.snapshot !== JSON.stringify(state)) {
      renderSharing(panel, state);
    }
  } catch {
    if (panel.editing || panel.saving) return;
    panel.snapshot = "";
    panel.textContent = "暂时无法读取共享状态";
  } finally { panel.busy = false; }
}

function renderSharing(panel, state, choosing = false) {
  panel.snapshot = JSON.stringify(state);
  panel.editing = choosing;
  panel.sharing = state;
  const guideOpen = $("#lan-opencode", panel)?.open;
  const { enabled, addresses, models: selected, available } = state;
  const previous = $("#lan-address", panel)?.value;
  const address = addresses.includes(previous) ? previous : addresses[0];
  const active = enabled && addresses.length > 0;
  const errors = {
    key: "密钥不可用。请检查配置目录权限，或重新生成密钥后再开启共享。",
    configuration: "共享已暂停，请到「本机状态」检查配置文件。",
    no_network: "没有可用的家庭网络地址，连接后会自动重试。",
  };
  const rows = [["OpenAI", "/v1"], ["按档位选模型", "/variants/v1"], ["OpenCode", "/opencode"], ["Anthropic", ""], ["Ollama", ""]];
  const showOptions = enabled || choosing;
  const modelOption = id => {
    const info = state.capabilities?.[id];
    const context = info?.context ? `${fmtNum(info.context)} tokens` : "上下文待引擎确认";
    const levels = info?.efforts?.length ? `，推理档位 ${esc(info.efforts.join(" / "))}` : "";
    return `<label class="switch-row"><input type="checkbox" value="${esc(id)}" ${selected.includes(id) ? "checked" : ""}>
      <span>${esc(id)}<br><span class="small muted">${context}${info?.vision ? "，支持图片" : ""}${levels}</span></span></label>`;
  };
  panel.innerHTML = `
    <div class="row"><h3>家庭局域网</h3><span class="spacer"></span>
      <label class="switch-row">
        <span class="state"><i class="dot ${active ? "ready" : enabled ? "loading" : ""}"></i>
        ${active ? "已开启" : enabled ? "等待连接" : choosing ? "选择共享模型" : "已关闭"}</span>
        <input type="checkbox" aria-label="家庭局域网共享" id="lan-toggle" ${showOptions ? "checked" : ""}>
      </label>
    </div>
    ${state.errors.map(e => `<p class="warn-line">${esc(errors[e] || "无法监听 " + e)}</p>`).join("")}
    ${!enabled && state.errors.includes("key") ? '<button class="btn small" id="rotate-key">重新生成密钥</button>' : ""}
    ${!showOptions ? "" : `
      <p class="small muted">仅在可信家庭网络使用。HTTP 不加密，请勿将端口开放到互联网。</p>
      ${addresses.length > 1 ? `<label>查看地址 <select id="lan-address" class="glass-input">${addresses.map(a => `<option ${a === address ? "selected" : ""}>${esc(a)}</option>`).join("")}</select></label>` : ""}
      ${enabled ? `<dl class="kv">
        ${active ? rows.map(([name, suffix]) => `<dt>${name}</dt><dd class="row">
          <code data-suffix="${suffix}">${esc(address + suffix)}</code>
          <button class="btn small copy-url">复制</button></dd>`).join("") : ""}
        <dt>通用密钥</dt><dd class="row"><code id="lan-key">••••••••••••</code>
          <button class="btn small" id="show-key">显示</button>
          <button class="btn small" id="copy-key">复制</button>
          <button class="btn small ghost" id="rotate-key">重新生成</button></dd>
      </dl>` : ""}
      ${active ? `<p class="small muted">OpenAI 兼容客户端可以直接读取模型能力。如果客户端只能选模型，请使用「按档位选模型」地址，选择带 <code>:high</code> 等后缀的模型。原始模型 ID 沿用引擎默认设置。</p>` : ""}
      ${enabled ? `<details id="lan-opencode" ${guideOpen ? "open" : ""}>
        <summary>用 LiteLLM API key 连接 OpenCode</summary>
        <p class="small muted">用 OpenCode 内置的 LiteLLM 直连，无需安装插件或单独运行 LiteLLM。</p>
        <ol class="small">
          <li>在另一台电脑的 OpenCode 中连接服务商，选择 <strong>LiteLLM → LiteLLM API key</strong>。
            如果找不到 LiteLLM，请在全局 <code>opencode.json</code> 的 <code>experimental</code> 中加入 <code>"litellm": true</code>，保存后执行 <code>/reload</code>。</li>
          <li>把上方的 OpenCode 地址填入 <code>LiteLLM proxy URL</code>，把设备密钥或通用密钥填入 API key。如果没有地址输入框，请确认预设的 LiteLLM 地址指向同一共享端，并以 <code>/opencode</code> 或 <code>/opencode/v1</code> 结尾。</li>
          <li>在模型列表中选择 <code>litellm/模型 ID</code> 使用默认设置，或选带 <code>:off</code>、<code>:high</code> 等后缀的条目指定档位。</li>
        </ol>
        <p class="small muted">列表约每 10 分钟刷新。设置压缩阈值后，OpenCode 显示的是换算后的输入窗口。撤销共享会立即阻止新请求；重新生成密钥后请重新连接。</p>
      </details>` : ""}
      ${enabled ? `<div class="row"><h4>设备密钥</h4><span class="spacer"></span>
        <button class="btn small" id="device-add" ${selected.length ? "" : "disabled"}>添加设备</button></div>
        <div class="small muted">设备密钥只能使用分配的模型。通用密钥可以使用全部共享模型。已分发通用密钥时，请重新生成后再按设备授权。</div>
        ${state.devices.map((device, i) => `<div class="row device-row">
          <div><b>${esc(device.name)}</b><div class="small muted">${esc(device.models.join("、") || "未分配模型")}</div></div>
          <span class="spacer"></span><button class="btn small" data-manage="${i}">管理</button>
          <button class="btn small ghost" data-revoke="${i}">撤销</button></div>`).join("")}
        <h4>最近访问</h4><div id="lan-recent" class="small"></div>` : ""}
      <h4>共享模型</h4>
      <p class="small muted">家庭设备可按需加载勾选的本地模型。取消共享会同时移除该模型的设备授权。正在生成回复时不会自动切换模型。</p>
      ${state.unavailable_count ? '<p class="warn-line">部分原有模型或引擎已变更，请重新选择。</p>' : ""}
      <div class="lan-models">${available.map(modelOption).join("") ||
        '<span class="muted">未找到可共享模型。请先添加可离线运行的内置引擎和本地模型。</span>'}</div>
      <div class="row"><button class="btn primary small" id="share-save">${enabled ? "保存选择" : "开启共享"}</button>
        <button class="btn ghost small" id="share-cancel">取消</button></div>
    `}`;
  const find = selector => $(selector, panel);
  const ids = () => Array.from(panel.querySelectorAll(".lan-models input:checked"), input => input.value);
  const save = async body => {
    panel.saving = true;
    panel.editing = true;
    panel.querySelectorAll("button,input").forEach(el => { el.disabled = true; });
    try {
      const updated = await api("/lmm/sharing", { method: "PUT", body });
      panel.saving = false;
      renderSharing(panel, updated);
      toast(body.enabled ? "共享设置已保存" : "已关闭家庭局域网共享");
    } catch {
      panel.saving = false;
      panel.editing = false;
      panel.busy = false;
      panel.snapshot = "";
      await refreshSharing();
      toast("无法保存共享设置，请检查模型、密钥和配置目录权限。", 5000);
    }
  };
  find("#lan-toggle").onchange = event => {
    if (event.target.checked) renderSharing(panel, state, true);
    else if (enabled) save({ enabled: false });
    else renderSharing(panel, state);
  };
  if (showOptions) {
    const syncButtons = () => {
      const changed = ids().join("\n") !== selected.join("\n");
      panel.editing = choosing || changed;
      find("#share-save").disabled = !ids().length || !panel.editing;
      find("#share-cancel").hidden = !panel.editing;
    };
    find(".lan-models").onchange = syncButtons;
    find("#share-save").onclick = () => save({ enabled: true, models: ids() });
    find("#share-cancel").onclick = () => renderSharing(panel, state);
    syncButtons();
  }
  const hide = () => {
    if (find("#lan-key")) find("#lan-key").textContent = "••••••••••••";
    if (find("#show-key")) find("#show-key").textContent = "显示";
  };
  if (find("#rotate-key")) find("#rotate-key").onclick = async () => {
    if (!await ask("重新生成后，使用通用密钥的设备需要更新密钥。独立设备密钥仍然有效。", [{ label: "重新生成", value: true, danger: true }])) return;
    hide();
    try {
      await api("/lmm/sharing/key/rotate", { body: {} });
      toast("已生成新的通用密钥");
    } catch { toast("密钥生成失败，共享已暂停。"); }
    panel.editing = false;
    panel.busy = false;
    panel.snapshot = "";
    await refreshSharing();
  };
  renderCompaction();
  if (!enabled) return;
  find("#device-add").onclick = () => editDevice(selected);
  panel.querySelectorAll("[data-manage]").forEach(button => {
    button.onclick = () => editDevice(selected, state.devices[button.dataset.manage]);
  });
  panel.querySelectorAll("[data-revoke]").forEach(button => {
    const device = state.devices[button.dataset.revoke];
    button.onclick = async () => {
      if (!await ask(`撤销“${device.name}”的设备密钥？正在生成的回复可以继续完成。`, [{ label: "撤销", value: true, danger: true }])) return;
      try {
        await api(`/lmm/sharing/devices/${encodeURIComponent(device.id)}`, { method: "DELETE", body: {} });
        button.closest(".device-row").remove();
        toast("设备密钥已撤销");
      } catch { toast("撤销失败，请检查共享和配置文件。"); }
    };
  });
  refreshVisits();
  if (find("#lan-address")) find("#lan-address").onchange = e => {
    panel.querySelectorAll("[data-suffix]").forEach(el => { el.textContent = e.target.value + el.dataset.suffix; });
  };
  panel.querySelectorAll(".copy-url").forEach(button => {
    button.onclick = async () => {
      try { await navigator.clipboard.writeText(button.previousElementSibling.textContent); toast("地址已复制"); }
      catch { toast("无法使用剪贴板，请手动复制地址。"); }
    };
  });
  const reveal = async () => (await api("/lmm/sharing/key/reveal", { body: {} })).key;
  find("#show-key").onclick = async event => {
    const button = event.currentTarget;
    if (button.textContent === "隐藏") return hide();
    try {
      const key = await reveal();
      if (!button.isConnected) return;
      find("#lan-key").textContent = key;
      button.textContent = "隐藏";
      setTimeout(() => { if (button.isConnected) hide(); }, 15000);
    } catch { toast("无法读取密钥，请检查共享状态。"); }
  };
  find("#copy-key").onclick = async () => {
    try {
      // WebKit requires the clipboard call to start inside the user gesture.
      const text = reveal().then(key => new Blob([key], { type: "text/plain" }));
      await navigator.clipboard.write([new ClipboardItem({ "text/plain": text })]);
      toast("密钥已复制");
    } catch { toast("请点击「显示」后手动复制密钥。"); }
  };
}

setInterval(refreshSharing, 5000);
setInterval(refreshVisits, 3000);

function renderCompaction() {
  const panel = $("#compaction");
  const code = $("#opencode")?.clientData;
  const web = $("#open-webui")?.clientData;
  if (!panel || !code || !web) return;
  const local = code.config?.providers?.lmm?.models || {};
  const sharing = $("#sharing")?.sharing;
  const shared = new Set(sharing?.enabled ? sharing.models : []);
  const models = new Map(Object.entries(local));
  for (const id of shared) {
    const info = sharing.capabilities?.[id];
    if (info) models.set(id, { name: info.name, limit: { context: info.context } });
  }
  panel.hidden = !models.size;
  if (panel.hidden) return;
  const drafts = new Map(Array.from(panel.querySelectorAll("input")).filter(el => el.value !== el.defaultValue).map(el => [el.name, el.value]));
  const targets = [web.auto_sync && "Open WebUI", code.auto_sync && "OpenCode"].filter(Boolean);
  panel.innerHTML = `<h3>上下文压缩阈值</h3>
    ${Array.from(models, ([id, model]) => {
      const context = model.limit?.context;
      const remote = shared.has(id);
      const onDevice = Object.hasOwn(local, id);
      const max = Math.min(context ? context - 1 : 0,
        remote ? (sharing.capabilities?.[id]?.cap ?? 0) : Infinity,
        onDevice && code.auto_sync ? (code.caps?.[id] ?? 0) : Infinity, onDevice && web.auto_sync ? (web.cap ?? Infinity) : Infinity);
      const value = code.thresholds?.[id];
      const inherited = code.remote_thresholds?.[id];
      const existing = web.thresholds?.[id];
      const note = !context ? "未知容量" : !max ? "请检查客户端的自动压缩设置" :
        `容量 ${fmtNum(context)}，阈值上限 ${fmtNum(max)}`;
      const hint = existing && existing !== (value ?? inherited) ? `Open WebUI 当前为 ${fmtNum(existing)}` : "";
      return `<form class="threshold-row">
        <label title="${esc(id)}" for="threshold-${esc(id)}">${esc(model.name || id)}
          <span class="small muted">${note}${remote ? "，已共享" : ""}</span>
          ${inherited ? `<span class="small muted">共享端建议 ${fmtNum(inherited)}，本机填写值优先</span>` : ""}
          ${hint ? `<span class="small muted">${hint}</span>` : ""}</label>
        <input class="glass-input" id="threshold-${esc(id)}" name="${esc(id)}" type="number" min="1" max="${max}" step="1"
          placeholder="${esc(inherited || existing || "客户端默认")}" value="${esc(value ?? "")}" ${!max && !value ? "disabled" : ""}>
        <span class="small muted">tokens</span><button class="btn small" ${!max && !value ? "disabled" : ""}>保存</button>
      </form>`;
    }).join("")}
    <div class="small muted">${targets.length ? "本机同步到 " + targets.join(" 和 ") : "本机自动同步已关闭"}。${shared.size ? "远程 OpenCode 会在刷新列表时获取共享模型的压缩建议。" : ""}清空后保存可停止管理该模型的阈值。</div>`;
  for (const form of panel.querySelectorAll("form")) {
    const input = $("input", form);
    if (drafts.has(input.name)) input.value = drafts.get(input.name);
    form.onsubmit = async (event) => {
      event.preventDefault();
      const threshold = input.value === "" ? null : input.valueAsNumber;
      if (threshold === null && !input.defaultValue) return toast("请填写压缩阈值");
      const reset = code.remote_thresholds?.[input.name] ? "清除本机阈值？支持该阈值的客户端将使用共享端建议。" :
        "停止管理这个模型的压缩阈值？已开启同步的 OpenCode 将恢复默认输入窗口，Open WebUI 保留当前阈值。";
      if (threshold === null && !await ask(reset, [
        { label: "停止管理", value: true, primary: true },
      ])) return;
      const button = $("button", form);
      button.disabled = true;
      try {
        const result = await api("/lmm/clients/compaction", {
          method: "PUT", body: { thresholds: { [input.name]: threshold } },
        });
        const failed = [["open-webui", "Open WebUI"], ["opencode", "OpenCode"]]
          .filter(([key]) => !["off", "current"].includes(result[key])).map(([,name]) => name);
        if (failed.length) toast(`阈值已保存，${failed.join(" 和 ")} 未同步，请检查连接状态。`, 5500);
        else if (threshold === null) toast("已停止管理该模型的压缩阈值");
        else toast(targets.length ? "阈值已同步。请刷新 Open WebUI 或重载 OpenCode 配置。" : "阈值已保存");
        input.defaultValue = input.value;
        await Promise.all([renderClient($("#open-webui")), renderClient($("#opencode"))]);
      } catch {
        toast("无法保存，请检查模型容量、阈值上限和配置权限。", 5000);
      } finally {
        button.disabled = false;
      }
    };
  }
}

function webuiDetails(data) {
  const key = status.gateway.auth_required ? "使用管理器的 API 密钥" : "密钥可留空";
  const url = data.url || status.gateway.openai_base_url;

  return `${data.url && !data.url.endsWith(":11500/v1") ? '<p class="warn-line">若已安装会话模式过滤器，请同步修改过滤器的 MANAGER_URLS。</p>' : ""}
    <details><summary>手动连接与 Docker</summary>
      <p><code>${esc(url)}</code></p>
      <p>在管理员设置的外部连接中添加 OpenAI 兼容连接，${key}。</p>
      <p>Docker 通过家庭网络连接时，请开启家庭局域网共享，使用上方的 OpenAI 地址和共享密钥。</p>
    </details>`;
}

function databaseControls(data) {
  const path = data.path ? `<p class="mono muted small">${esc(data.path)}</p>` : "";
  if (data.auto_sync) return path;
  const native = !!window.__TAURI__;
  const candidates = data.candidates || [];
  const label = data.path && data.state !== "not_found" ? "更换数据库" : "选择数据库";
  return `${path}
    ${candidates.map((candidate, i) => `<button class="btn small db-candidate" data-index="${i}">${esc(candidate)}</button>`).join("")}
    <div class="row">
      ${native ? `<button class="btn small" id="db-browse">${label}…</button>` : ""}
      ${data.database_selected ? '<button class="btn small" id="db-reset">恢复默认位置</button>' : ""}
    </div>
    ${native ? "" : `<details><summary>${label}</summary>
      <form id="db-form" class="row">
        <input class="glass-input" required aria-label="数据库绝对路径" placeholder="请输入 webui.db 的完整路径">
        <button class="btn small">使用此路径</button>
      </form></details>`}`;
}

function bindDatabaseControls(card, data) {
  const select = async path => {
    const message = path ? `使用这个数据库？只记住路径，点击“连接”或开启自动同步后才写入。\n\n${path}`
      : "清除已选择的路径？管理器将优先使用 config.toml 指定的位置，否则自动查找。";
    if (!await ask(message, [{ label: path ? "使用此数据库" : "恢复默认位置", value: true, primary: true }])) return;
    try {
      await api("/lmm/clients/open-webui/database", { method: "PUT", body: { path } });
      await renderClient(card);
    } catch {
      toast("无法切换数据库。请关闭自动同步，选择已初始化的 Open WebUI 0.13 数据库，并检查文件权限。", 6000);
    }
  };
  for (const button of card.querySelectorAll(".db-candidate")) {
    button.onclick = () => select(data.candidates[button.dataset.index]);
  }
  const browse = $("#db-browse", card);
  if (browse) browse.onclick = async () => {
    try {
      const path = await pickPath(false, "选择 Open WebUI 的 webui.db");
      if (path) await select(path);
    } catch {
      toast("无法打开文件选择器，请重试。");
    }
  };
  const form = $("#db-form", card);
  if (form) form.onsubmit = e => {
    e.preventDefault();
    const path = $("input", form).value.trim();
    if (path) select(path);
  };
  const reset = $("#db-reset", card);
  if (reset) reset.onclick = () => select("");
}

function takeoverPreview(data) {
  const before = new Set(data.existing_models);
  const provider = data.config.providers.lmm;
  const after = new Set(Object.keys(provider.models));
  const list = (label, ids) => ids.length ? `${label}（${ids.length}）\n${ids.join("\n")}` : "";
  return [
    `接管 providers.lmm？将先在原目录备份完整配置，再用管理器的配置替换这个服务商，包括原有密钥、模型参数和条目内的注释。其他服务商和默认模型保持不变。`,
    `${data.path}\n新地址：${provider.settings.baseURL}`,
    list("移除", [...before].filter(id => !after.has(id))),
    list("重新配置", [...after].filter(id => before.has(id))),
    list("新增", [...after].filter(id => !before.has(id))),
  ].filter(Boolean).join("\n\n");
}

function openCodeDetails(provider, entries) {
  return `${entries.length ? `<details><summary>${entries.length} 个模型</summary>
    <div class="oc-models">${entries.map(([id, model]) => `<div title="${esc(id)}">
      <span>${esc(model.name || id)}${model.variants?.length ? `<br><span class="muted">推理档位 ${esc(model.variants.map(v => v.id).join(" / "))}</span>` : ""}</span>
      ${model.limit ? `<span class="small muted">${fmtNum(model.limit.context)} tokens</span>` : ""}</div>`).join("")}</div></details>` : ""}
    ${entries.some(([, m]) => m.limit?.context <= 4096) ? '<p class="warn-line">部分模型上下文不超过 4,096 tokens，首次请求可能触发压缩。</p>' : ""}
    ${provider?.env ? '<p class="warn-line">请将 <code>LMM_API_KEY</code> 设为管理器密钥。</p>' : ""}`;
}

async function renderClient(card, body = null, recheck = true) {
  const isCode = card.id === "opencode";
  const name = isCode ? "OpenCode" : "Open WebUI";
  let data;
  try {
    data = await api("/lmm/clients/" + card.id, body ? { method: "PUT", body } : {});
  } catch {
    if (body) {
      toast(body.takeover ? "未能接管，请重新核对配置和模型列表，并检查备份目录权限。" : `未能更新 ${name}，请检查配置和文件权限。`, 5500);
      return renderClient(card);
    }
    card.innerHTML = `<h3>${name}</h3><p>无法读取配置，请检查文件权限。</p>
      ${isCode ? "" : webuiDetails({})}<button class="btn small">重试</button>`;
    $("button", card).onclick = () => renderClient(card);
    return;
  }
  card.clientData = data;
  if (card.isConnected) renderCompaction();
  const { config, path, state, auto_sync: enabled } = data;
  const provider = config?.providers?.lmm;
  const entries = Object.entries(provider?.models || {});
  const labels = {
    current: "已连接", missing: "未配置", outdated: "有变更", manual: "需手动配置", empty: "暂无可用模型",
    limited: "压缩阈值受限", unavailable: "无法读取配置", modified: "同步已暂停", not_found: "未找到本机数据库", multiple: "找到多个实例", disabled: "连接已停用",
    not_detected: "未检测到本机安装",
  };
  const reasons = {
    provider_conflict: ["已有手动配置", `已有 providers.lmm，包含 ${data.existing_models?.length} 个模型。接管前可以核对变更。`],
    invalid_json: ["配置解析失败", `请检查第 ${data.line} 行、第 ${data.column} 列附近的 JSON 语法。`],
    invalid_utf8: ["无法识别文件编码", "请将配置文件保存为 UTF-8。"],
    invalid_root: ["配置格式不符", "配置文件的最外层应为 JSON 对象。"],
    invalid_providers: ["服务商格式不符", "请将 providers 改为 JSON 对象。"],
    duplicate_key: ["配置项重复", "请合并重复的 providers 或 lmm 字段。"],
    legacy_provider: ["检测到旧版配置", "请先将 provider 迁移到 OpenCode 2 的 providers 格式。"],
    multiple_configs: ["找到两份配置", "opencode.json 和 opencode.jsonc 同时存在。请先合并为一份，或手动添加服务商。"],
    symlink: ["配置是符号链接", "请在链接指向的原文件中手动合并配置。"],
  };
  const reason = reasons[data.reason];
  const hint = {
    limited: "请检查自动压缩开关、阈值上限和模型容量。",
    outdated: isCode ? "更新后请重载 OpenCode 配置。" : "更新后请刷新 Open WebUI。",
    manual: isCode ? "请手动合并配置，保留现有服务商。" : "请在 Open WebUI 中手动连接。",
    empty: "请加载模型或开启自动加载。",
    unavailable: "请检查配置文件权限。",
    modified: "配置或路径有变，请关闭自动同步，核对后再开启。",
    not_detected: isCode ? (entries.length ? "安装后可重新检测，也可以先创建全局配置。" : "安装 OpenCode 后可重新检测。")
      : "如果只用浏览器访问其他电脑上的 Open WebUI，请在那台电脑上配置连接。",
    not_found: "请先启动本机 Open WebUI，或选择已有的 webui.db。",
    multiple: "请选择要连接的 Open WebUI 数据库。",
    disabled: "请在 Open WebUI 中启用 OpenAI 连接。",
  };
  const canSave = state === "missing" || state === "outdated" || (isCode && state === "not_detected" && entries.length > 0);
  const saveId = isCode ? "oc-save" : "webui-save";
  const scope = isCode ? "网关地址、模型列表、推理档位、上下文容量和压缩阈值" : "网关地址、推理档位和压缩阈值";
  card.innerHTML = `
    <div class="row between"><h3>${name}（本机）</h3><span class="pill ${state === "current" ? "ok" : ""}" title="${state === "current" ? "本机配置一致，尚未测试推理" : ""}">${reason?.[0] || labels[state]}</span></div>
    ${reason || hint[state] ? `<p>${esc(reason?.[1] || hint[state])}</p>` : ""}
    ${data.backup ? `<p class="small">原配置已备份至 <span class="mono">${esc(data.backup)}</span></p>` : ""}
    ${!isCode ? databaseControls(data) : ""}
    ${enabled || canSave || state === "current" ? `<label class="switch-row" title="同步${scope}，关闭后保留配置">
      <input class="sync" type="checkbox" ${enabled ? "checked" : ""}>自动同步</label>` : ""}
    <div class="row client-actions">
      ${canSave ? `<button class="btn primary" id="${saveId}">${state === "not_detected" ? "创建配置" : state === "missing" ? "连接" : "更新配置"}</button>` : ""}
      ${data.takeover ? '<button class="btn primary" id="oc-takeover">预览并接管…</button>' : ""}
      ${entries.length ? '<button class="btn" id="oc-copy">复制配置</button>' : ""}
      ${isCode && (reason || state === "unavailable") ? '<button class="btn small" id="oc-open">打开配置目录</button>' : ""}
      ${(!canSave && state !== "current") || state === "not_detected" ? '<button class="btn small" id="client-retry">重新检测</button>' : ""}
    </div>
    ${isCode ? openCodeDetails(provider, entries) : webuiDetails(data)}
    ${isCode && (entries.length || path) ? `<details class="oc-config"><summary>查看配置</summary>
      ${path ? `<p class="mono muted">${esc(path)}</p>` : ""}
      ${entries.length ? `<pre class="code">${esc(JSON.stringify(config, null, 2))}</pre>` : ""}
    </details>` : ""}`;
  if (body) {
    if (body.auto_sync === false) toast(`${name} 已关闭自动同步，保留现有配置`);
    else {
      const result = body.takeover ? "已接管配置" : body.auto_sync ? "已开启自动同步" : "配置已写入";
      toast(`${name} ${result}。${isCode ? "如列表未更新，请执行 /reload。" : "请刷新 Open WebUI。"}`);
    }
  } else if (recheck && enabled && state === "outdated") {
    setTimeout(() => { if (card.isConnected && $(".sync", card)?.checked) renderClient(card, null, false); }, 950);
  }
  const write = async (payload) => {
    if (payload.takeover) {
      if (!await ask(takeoverPreview(data), [{ label: "备份并接管", value: true, primary: true }])) return;
    } else if (payload.auto_sync !== false) {
      const target = isCode ? `更新 providers.lmm，包含 ${entries.length} 个模型及可识别的推理档位。其他服务商和默认模型保持不变。`
        : `配置管理器连接 ${data.url}，为可识别的模型补充推理档位，保留手动设置。${status.gateway.auth_required ? "管理器密钥将保存在 Open WebUI 数据库中。" : ""}`;
      const message = (canSave ? target : "") + (payload.auto_sync ? `允许管理器自动同步 ${name} 的${scope}。` : "");
      const ok = await ask(`${message}\n\n${path}`, [{ label: payload.auto_sync ? "开启自动同步" : "写入配置", value: true, primary: true }]);
      if (!ok) return;
      payload.target = path;
    }
    card.querySelectorAll("input, button").forEach(el => { el.disabled = true; });
    await renderClient(card, payload);
  };
  if (!isCode) bindDatabaseControls(card, data);
  const retry = $("#client-retry", card);
  if (retry) retry.onclick = () => renderClient(card);
  const open = $("#oc-open", card);
  if (open) open.onclick = async () => {
    try { await api("/lmm/clients/opencode/open", { body: {} }); }
    catch { toast("无法打开 OpenCode 配置目录，请检查路径和权限。"); }
  };
  if (data.takeover) $("#oc-takeover", card).onclick = () => write({ takeover: data.takeover });
  const toggle = $(".sync", card);
  if (toggle) toggle.onchange = () => {
    toggle.checked = enabled;
    write({ auto_sync: !enabled });
  };
  if (canSave) $("#" + saveId, card).onclick = () => write({});
  if (entries.length) $("#oc-copy", card).onclick = async () => {
    try {
      await navigator.clipboard.writeText(JSON.stringify(config, null, 2));
      toast("已复制 OpenCode 配置");
    } catch {
      $(".oc-config", card).open = true;
      window.getSelection().selectAllChildren($("pre", card));
      toast("请复制已选中的配置");
    }
  };
}

// ------------------------------------------------------------------ engines and the add-engine wizard

const NOTICE_TEXT = {
  no_model_placeholder: "启动参数里没有 {model_path} 这类占位符，引擎不会知道要加载哪个模型。",
  no_formats: "还没选模型格式，这个引擎不会出现在任何模型的选项里。",
  no_program: "还没指定程序：填程序名或程序文件的路径。",
  program_missing: "这个路径不是一个程序文件。",
  unsupported_here: "这台电脑的系统或芯片不在它支持的范围里。",
  replaces_builtin: "ID 和自带的引擎相同，保存后会替换自带的那一份（删除后恢复）。",
};
// "remote" is a model the engine gets by name (a Hugging Face reference or a [[custom_models]] entry), not a network service.
const FORMAT_NAMES = { gguf: "GGUF", mlx: "MLX", remote: "按名称引用" };
const API_NAMES = { openai: "OpenAI 接口", anthropic: "Anthropic 接口" };
const PLACEHOLDERS = [
  ["{model_path}", "模型文件路径"], ["{model_dir_or_file}", "分片模型给文件夹"], ["{model_id}", "模型 ID"],
  ["{host}", "监听地址"], ["{port}", "端口"], ["{model_repo}", "OWNER/REPO 名称"],
];
const STEP_NAMES = ["选类型", "填写", "试启动", "保存"];
const REMOTE_STEP_NAMES = ["选类型", "填写", "测试连接", "保存"];

let wz = null;

// Splits an argument line like a shell would for quotes and spaces (no variables).
function splitArgs(line) {
  const out = [];
  let cur = "", q = null, has = false;
  for (const ch of line) {
    if (q) { if (ch === q) q = null; else cur += ch; continue; }
    if (ch === '"' || ch === "'") { q = ch; has = true; continue; }
    if (/\s/.test(ch)) { if (cur || has) out.push(cur); cur = ""; has = false; continue; }
    cur += ch;
  }
  if (cur || has) out.push(cur);
  return out;
}
const joinArgs = (a) => (a || []).map((x) => (/\s/.test(x) || x === "" ? `"${x}"` : x)).join(" ");
const slug = (s) => String(s || "").toLowerCase().normalize("NFKD").replace(/[^a-z0-9]+/g, "-").replace(/^-+|-+$/g, "").slice(0, 40);

function engineErrorText(msg) {
  const m = String(msg || "");
  const rules = [
    [/was not found in PATH/, "没找到这个程序。填程序文件的完整路径试试。"],
    [/is not a program file/, "这个路径不是程序文件。"],
    [/runs .* models, .* is/, "这个引擎不支持所选模型的格式。"],
    [/did not become ready|timed out|timeout/i, "等了很久程序还没准备好。看下面的日志找原因。"],
    [/exited|exit status|terminated/i, "程序启动后退出了。看下面的日志找原因。"],
    [/answered the test question with HTTP/, "程序起来了，但回答测试问题时出错了。"],
    [/wants an API key/, "这个服务需要 API 密钥。"],
    [/own gateway address/, "这是本程序自己的地址。这里要填另一个服务的地址。"],
    [/cannot reach/, "连不上这个地址。确认服务已经在运行，地址和端口没写错。"],
    [/must start with http/, "地址要以 http:// 或 https:// 开头。"],
    [/returned an invalid model list/, "服务没有返回有效的模型列表。请确认地址指向 OpenAI 兼容接口。"],
    [/answered HTTP/, "服务回答了，但不像 OpenAI 兼容接口（/models 出错）。"],
    [/is not valid|TOML|expected|missing field|unknown field/i, "描述文件有格式错误。"],
  ];
  const hit = rules.find(([re]) => re.test(m));
  return hit ? hit[1] : "没成功。";
}

const serviceLabels = {
  unchecked: "未探测",
  unreachable: "未响应",
  invalid_response: "未返回有效的模型列表",
  auth_required: "需要验证访问权限",
  online: "已连接",
};

function renderProgram(program, servers) {
  const url = program.base_url;
  const configured = url && servers.find(s => s.base_url.replace(/\/$/, "") === url);
  const state = configured?.service_status || program.service_status;
  const card = document.createElement("div");
  card.className = "glass card engine-row";
  const port = url && new URL(url).port;
  let hint = "可添加为本机引擎";
  if (url) {
    const source = program.cli_only ? "仅发现命令行工具" : "已找到程序";
    const summary = serviceLabels[state] || "未探测";
    if (configured) hint = `${source}，默认地址已配置，${summary}`;
    else if (state === "online") hint = `${source}，默认端口 ${port} 检测到兼容服务`;
    else hint = `${source}，默认端口 ${port} ${summary}`;
  }
  card.innerHTML = `<div style="flex:1;min-width:0">
      <b>${esc(program.name)}</b> <span class="small muted">${esc(hint)}</span>
      <div class="small muted mono ellipsis" title="${esc(program.path)}">${esc(program.path)}</div>
    </div>`;
  if (configured || state === "online") return card;

  const action = document.createElement("button");
  action.className = "btn small";
  if (!url) {
    action.textContent = "添加引擎";
    action.onclick = () => openWizard(program);
  } else {
    const name = servers.some(s => s.name === program.name) ? "" : program.name;
    if (state === "auth_required" || (state === "unchecked" && !program.cli_only)) {
      action.textContent = state === "auth_required" ? "填写密钥" : "手动连接";
      action.onclick = () => openWizard({ ...program, name });
    } else {
      action.textContent = state === "unchecked" ? "输入服务地址" : "使用其他地址";
      action.onclick = () => openWizard({ ...program, name, base_url: "" });
    }
  }
  card.append(action);
  if (url && (state === "unreachable" || (program.cli_only && state === "unchecked"))) {
    const help = document.createElement("div");
    help.className = "small muted program-path";
    if (program.cli_only) {
      help.textContent = "请先通过 LM Studio 或 llmster 开启本地服务。";
    }
    help.textContent += state === "unchecked" ? "此端口未参与自动探测，请手动输入地址。" : "服务启动后点「重新检测」。";
    card.append(help);
  }
  return card;
}

function renderConnection(s) {
  const online = s.service_status === "online";
  const summary = online && s.models.length
    ? `${s.models.length} 个模型：${s.models.join("、")}`
    : online ? "已连接，暂无模型" : serviceLabels[s.service_status] || "未探测";
  const source = s.source === "app"
    ? `${s.lmm_catalog ? `<button class="btn small" data-remote-edit="${esc(s.name)}" data-url="${esc(s.base_url)}">重新连接</button>` : ""}
       <button class="btn small danger" data-remote-del="${esc(s.name)}">删除</button>`
    : `<span class="small muted">${s.source === "auto" ? "自动检测" : "配置文件"}</span>`;
  return `<div class="glass card engine-row">
      <span class="dot ${online ? "ready" : "failed"}"></span>
      <div style="flex:1;min-width:0"><b>${esc(s.name)}</b> <span class="muted small mono">${esc(s.base_url)}</span>${s.has_key ? ' <span class="tag">有密钥</span>' : ""}
        <div class="small muted ellipsis">${esc(summary)}</div>
        ${s.lmm_catalog ? `<div class="small muted">${online ? "自动同步共享模型和推理档位" : s.service_status === "auth_required" ? "请重新连接并输入新的共享密钥" : "恢复连接后自动同步"}</div>` : ""}</div>
      ${source}</div>`;
}

async function renderEngines() {
  const [r, rem] = await Promise.all([api("/lmm/engines"), api("/lmm/remotes").catch(() => ({ servers: [] }))]);
  const rows = r.status.map((e) => {
    const user = e.manifest_source && e.manifest_source !== "builtin";
    const formats = (e.formats || []).map((f) => FORMAT_NAMES[f] || f);
    const apis = (e.api || []).map((a) => API_NAMES[a] || a);
    const info = [e.id, e.path, e.version, apis.join("、")].filter(Boolean).join("\n");
    const state = e.installed ? formats.join("、") : e.supported_here ? "未找到程序" : "本机不支持";
    return `<div class="glass card engine-row">
      <span class="dot ${e.installed ? "ready" : e.supported_here ? "" : "failed"}"></span>
      <div class="row engine-info" title="${esc(info)}">
        <b>${esc(e.name)}</b>
        <span class="muted">${esc(state)}</span>
        ${user ? '<span class="tag">自定义</span>' : ""}
      </div>
      <div class="row" style="flex:none">
        ${!user && e.supported_here ? `<button class="btn small ${e.installed ? "" : "primary"}" data-eng-path="${esc(e.id)}">设置路径</button>` : ""}
        <button class="btn small" data-eng-edit="${esc(e.id)}">${user ? "修改" : "自定义"}</button>
        ${user ? `<button class="btn small danger" data-eng-del="${esc(e.id)}">删除</button>` : ""}
      </div></div>`;
  }).join("");
  $("#engines").innerHTML = rows || `<p class="muted">暂无引擎</p>`;
  const servers = rem.servers || [];
  const programs = r.discovered || [];
  const list = $("#discovered");
  list.innerHTML = programs.length ? "<h3>本机发现的其他程序</h3>" : "";
  for (const program of programs) list.append(renderProgram(program, servers));
  renderRemotes(rem);
}

function renderRemotes({ servers = [], found = [] }) {
  const urls = new Set(servers.map(s => s.base_url.replace(/\/$/, "")));
  const detected = found.filter(s => !urls.has(s.base_url));
  const connections = servers.concat(detected.map(s => ({ ...s, name: s.kind, source: "auto", service_status: "online" })));
  const panel = $("#remotes");
  const html = connections.length
    ? connections.map(renderConnection).join("")
    : `<p class="muted">暂无连接</p>`;
  if (html !== panel.snapshot) panel.innerHTML = html;
  panel.snapshot = html;
  panel.hasPeers = servers.some(s => s.lmm_catalog);
}

setInterval(async () => {
  if (location.hash !== "#engines" || !$("#remotes")?.hasPeers || wz) return;
  try {
    renderRemotes(await api("/lmm/remotes"));
  } catch { /* The main status poll reports gateway disconnections. */ }
}, 10000);

async function showProgramPath(button) {
  const row = button.closest(".engine-row");
  const existing = $(".program-path", row);
  if (existing) { existing.remove(); return; }
  const id = button.dataset.engPath;
  const endpoint = "/lmm/engines/" + encodeURIComponent(id);
  const info = await api(endpoint + "/manifest");
  const program = info.manifest.executable;
  const form = document.createElement("form");
  form.className = "program-path";
  form.innerHTML = `<div class="row">
    <input class="glass-input mono" aria-label="程序路径" placeholder="输入 ${esc(program)} 的完整路径" value="${esc(info.program_path || "")}">
    ${window.__TAURI__?.core ? '<button class="btn small" type="button">选择程序…</button>' : ""}
    <button class="btn small primary" type="submit">保存路径</button></div>
    <p class="small muted">仅选择可信的 ${esc(program)} 程序。保存时会运行程序检测版本。留空可恢复默认查找方式。</p>
    <div class="small fail" role="alert"></div>`;
  row.append(form);
  const input = $("input", form);
  const pick = $("button[type=button]", form);
  const warning = $(".fail", form);
  if (pick) pick.onclick = async () => {
    try {
      const path = await pickPath(false, "选择 " + program);
      if (path) input.value = String(path);
    } catch { warning.textContent = "无法打开选择窗口，请直接填写程序路径。"; }
  };
  form.onsubmit = async event => {
    event.preventDefault();
    const save = $("button[type=submit]", form);
    save.disabled = true;
    save.textContent = "检测中…";
    warning.textContent = "";
    try {
      await api(endpoint + "/path", { method: "PUT", body: { path: input.value.trim() } });
      await Promise.all([renderEngines(), tick()]);
      toast("路径设置已保存，已重新检测引擎和模型。");
    } catch (e) {
      warning.textContent = e.message === "unexpected engine program"
        ? `请填写 ${program} 程序的完整路径。其他程序请用「添加引擎」。`
        : loadHint(e.message) || "保存失败，请到「本机状态」检查配置和写入权限。";
    } finally {
      save.disabled = false;
      save.textContent = "保存路径";
    }
  };
  input.focus();
}

document.addEventListener("click", async (e) => {
  const t = e.target.closest("[data-eng-path],[data-eng-edit],[data-eng-del],[data-remote-del],[data-remote-edit],#add-engine");
  if (!t) return;
  if (t.id === "add-engine") return openWizard();
  if (t.dataset.remoteEdit) return openWizard({ preset: "remote", name: t.dataset.remoteEdit, base_url: t.dataset.url });
  if (t.dataset.engPath) {
    t.disabled = true;
    try { await showProgramPath(t); }
    catch { toast("无法读取引擎设置，请重新检测。"); }
    finally { t.disabled = false; }
    return;
  }
  if (t.dataset.engEdit) return editEngine(t.dataset.engEdit);
  if (t.dataset.engDel) {
    const id = t.dataset.engDel;
    let info = null;
    try { info = await api(`/lmm/engines/${encodeURIComponent(id)}/manifest`); } catch {}
    const restore = info?.overrides_builtin;
    const ok = await ask(restore ? `删除你对 ${id} 的修改，恢复成自带的设置？` : `删除引擎 ${id}？它的描述文件会从配置目录里删掉。`,
      [{ label: restore ? "恢复自带" : "删除", value: true, danger: true }]);
    if (!ok) return;
    try { await api(`/lmm/engines/${encodeURIComponent(id)}`, { method: "DELETE", body: {} }); toast(restore ? "已恢复自带设置" : "已删除"); }
    catch (err) { toast(/running a model/.test(err.message) ? "这个引擎正在运行模型，先卸载再删除。" : err.message, 5000); }
    renderEngines(); refreshModels();
  }
  if (t.dataset.remoteDel) {
    const name = t.dataset.remoteDel;
    if (!(await ask(`不再接入 ${name}？它的模型会从列表里消失，服务本身不受影响。`, [{ label: "删除", value: true, danger: true }]))) return;
    try { await api(`/lmm/remotes/${encodeURIComponent(name)}`, { method: "DELETE", body: {} }); toast("已删除"); }
    catch (err) { toast(err.message, 5000); }
    renderEngines(); refreshModels();
  }
});

async function openWizard(program = null) {
  wz = { step: 1, presets: [], preset: null, manifest: null, toml: "", tomlDirty: false, program: "", idTouched: false,
    notices: [], found: null, model: "", test: null, editId: null, remote: { name: "", base_url: "", api_key: "", result: null } };
  $("#wizard").classList.remove("hidden");
  wzRender();
  const wizard = wz;
  try {
    wizard.presets = (await api("/lmm/engines/presets")).presets;
    if (wz !== wizard) return;
    if (program) {
      if (program.preset === "remote") {
        wizard.remote.name = program.name;
        wizard.remote.base_url = program.base_url;
      } else {
        wizard.program = program.path;
      }
      return wzPickPreset(program.preset);
    }
  } catch (e) { wizard.error = e.message; }
  wzRender();
}

async function editEngine(id) {
  try {
    const info = await api(`/lmm/engines/${encodeURIComponent(id)}/manifest`);
    wz = { step: 2, presets: [], preset: { id: "edit", kind: "engine", name: info.manifest.name }, manifest: info.manifest, toml: info.toml,
      tomlDirty: false, program: info.program_path || "", idTouched: true, notices: [], found: null, model: "", test: null,
      editId: info.user_file ? id : null, builtin: !info.user_file, inUse: info.in_use, remote: {} };
    $("#wizard").classList.remove("hidden");
    wzRender();
    wzCompose();
  } catch (e) { toast(e.message, 5000); }
}

function closeWizard() {
  $("#wizard").classList.add("hidden");
  if (wz?.poll) wz.cancelled = true;
  wz = null;
}

function wzSteps() {
  const names = wz.preset?.kind === "remote" ? REMOTE_STEP_NAMES : STEP_NAMES;
  return `<ol class="wz-steps">${names.map((n, i) => `<li class="${i + 1 === wz.step ? "on" : i + 1 < wz.step ? "done" : ""}"><span>${i + 1 < wz.step ? "✓" : i + 1}</span>${n}</li>`).join("")}</ol>`;
}

function wzRender() {
  if (!wz) return;
  const title = wz.editId || wz.builtin ? `修改引擎：${esc(wz.manifest?.name || "")}` : "添加引擎";
  let body = "";
  if (wz.step === 1) body = wzStep1();
  else if (wz.preset?.kind === "remote") body = wz.step === 2 ? wzRemoteForm() : wz.step === 3 ? wzRemoteTest() : wzRemoteSave();
  else body = wz.step === 2 ? wzStep2() : wz.step === 3 ? wzStep3() : wzStep4();
  $("#wizard-box").innerHTML = `<header class="wz-head"><h2>${title}</h2><button class="btn ghost" data-wz="close">关闭</button></header>
    ${wzSteps()}<div class="wz-body">${body}</div>`;
  wzBind();
}

function wzStep1() {
  if (wz.error) return `<p class="bad">${esc(wz.error)}</p>`;
  if (!wz.presets.length) return `<p class="muted">正在读取…</p>`;
  return `<div class="preset-grid">${wz.presets.map((p) => {
    const hint = [p.description, p.install_hint].filter(Boolean).join("\n");
    return `<button class="preset glass-inset ${p.supported_here ? "" : "dim"}" data-preset="${esc(p.id)}" title="${esc(hint)}">
      <b>${esc(p.kind === "remote" ? "外部服务" : p.name)}</b>
      ${p.supported_here ? "" : '<span class="bad">本机不支持</span>'}
    </button>`;
  }).join("")}</div>`;
}

function wzNotices() {
  return wz.notices.length
    ? `<div class="wz-notices">${wz.notices.map((n) => `<div class="notice warn small">${esc(NOTICE_TEXT[n.code] || n.message)}</div>`).join("")}</div>` : "";
}

function wzStep2() {
  const m = wz.manifest;
  const fmts = ["gguf", "mlx"];
  const apis = ["openai", "anthropic"];
  const dis = wz.tomlDirty ? "disabled" : "";
  return `${wz.tomlDirty ? `<div class="notice small row between"><span>正在编辑 TOML，表单已锁定。</span><button class="btn small" data-wz="reset-toml">放弃修改并解锁</button></div>` : ""}
    ${wz.builtin ? '<div class="notice warn small">保存为自定义引擎后，其模型将无法在家庭局域网共享。只需更换程序时，请用「设置路径」。</div>' : ""}
    ${wz.inUse ? `<div class="notice warn small">引擎运行中，改动将在下次加载时生效。</div>` : ""}
    <div class="wz-form">
      <label>名称<input class="glass-input" data-f="name" value="${esc(m.name)}" ${dis}></label>
      <label title="仅限小写字母、数字和横线">ID<input class="glass-input mono" data-f="id" value="${esc(m.id)}" ${dis} ${wz.builtin ? "readonly title='修改自带引擎时 ID 不变'" : ""}></label>
      <label class="wide">程序<span class="row nowrap"><input class="glass-input mono" style="flex:1" data-f="program" value="${esc(wz.program)}" placeholder="${wz.found ? esc(wz.found) : "自动查找 " + esc(m.executable)}">
        ${window.__TAURI__?.core ? `<button class="btn small" data-wz="pick">选择…</button>` : ""}</span></label>
      <label class="wide" title="未指定路径时按名称查找">程序名<input class="glass-input mono" data-f="executable" value="${esc(m.executable)}" ${dis}></label>
      <div class="wide"><div class="lbl">模型格式</div><div class="row">${fmts.map((f) => `<label class="chk"><input type="checkbox" data-fmt="${f}" ${m.formats.includes(f) ? "checked" : ""} ${dis}>${FORMAT_NAMES[f]}</label>`).join("")}</div></div>
      <label class="wide">启动参数<input class="glass-input mono" data-f="args" value="${esc(joinArgs(m.args))}" ${dis}>
        <span class="row chips">${PLACEHOLDERS.map(([p, d]) => `<button class="chip" data-ph="${esc(p)}" title="${esc(d)}" ${dis}>${esc(p)}</button>`).join("")}</span></label>
      <label title="程序就绪时应返回 HTTP 200">健康检查路径<input class="glass-input mono" data-f="health_path" value="${esc(m.health_path)}" ${dis}></label>
      <div><div class="lbl">接口</div><div class="row">${apis.map((a) => `<label class="chk"><input type="checkbox" data-api="${a}" ${m.api.includes(a) ? "checked" : ""} ${dis}>${API_NAMES[a]}</label>`).join("")}</div></div>
    </div>
    ${wzNotices()}
    <details class="wz-adv" ${wz.tomlDirty ? "open" : ""}><summary title="格式见 docs/ENGINES.md">引擎描述文件（TOML）</summary>
      <textarea class="glass-input mono" id="wz-toml" rows="14" spellcheck="false">${esc(wz.toml)}</textarea>
      <div class="row"><button class="btn small" data-wz="check-toml">检查</button><span id="wz-toml-msg" class="small muted"></span></div></details>
    <footer class="wz-foot">${wz.editId || wz.builtin ? "" : `<button class="btn" data-wz="back">上一步</button>`}<span style="flex:1"></span>
      <button class="btn primary" data-wz="next" ${wz.composeError ? "disabled" : ""}>下一步</button></footer>
    ${wz.composeError ? `<p class="bad small">${esc(engineErrorText(wz.composeError))} <span class="muted">${esc(wz.composeError)}</span></p>` : ""}`;
}

function wzModels() {
  const fm = wz.manifest.formats || [];
  return models.filter((m) => !m.is_draft && fm.includes(m.format));
}

function wzStep3() {
  const list = wzModels();
  const t = wz.test;
  let result = "";
  if (t?.status === "running") result = `<div class="wz-progress glass-inset"><div class="spinner"></div><div>${(t.progress || []).slice(-6).map((l) => `<div class="small mono">${esc(logText(l))}</div>`).join("")}</div></div>`;
  else if (t?.status === "done") {
    const r = t.result || {};
    result = `<div class="wz-result ok glass-inset"><b>${r.model_id ? "试启动成功，进程已停止" : "程序检查通过"}</b>
      <dl class="kv small">
        <dt>程序</dt><dd class="mono">${esc(r.program)}</dd>
        ${r.version ? `<dt>版本</dt><dd>${esc(r.version)}</dd>` : ""}
        ${r.model_id ? `<dt>启动耗时</dt><dd>${fmtMs(r.ready_secs * 1000)}</dd>` : ""}
        ${r.reply ? `<dt>回答</dt><dd>${esc(r.reply)}</dd>` : r.thinking_only ? `<dt>回答</dt><dd class="muted">仅生成了思考内容</dd>` : ""}
        ${r.gen_tps ? `<dt>速度</dt><dd>${fmtTps(r.gen_tps)} tok/s</dd>` : ""}
        ${r.command_line ? `<dt>启动命令</dt><dd class="mono small">${esc(r.command_line)}</dd>` : ""}
      </dl></div>`;
  } else if (t?.status === "failed") {
    const [first, ...rest] = logText(t.error).split("\n\n");
    result = `<div class="wz-result bad-box glass-inset"><b>${esc(engineErrorText(first))}</b><div class="small muted mono">${esc(first)}</div>
      ${rest.length ? `<pre class="fail-log">${esc(rest.join("\n\n"))}</pre>` : ""}</div>`;
  }
  return `<div class="row"><select class="glass-input" id="wz-model" style="flex:1;min-width:220px">
      <option value="">只检查程序，不加载模型</option>
      ${list.map((m) => `<option value="${esc(m.id)}" ${m.id === wz.model ? "selected" : ""}>${esc(m.display_name || m.id)}（${gb(m.size_bytes)}）</option>`).join("")}
    </select><button class="btn primary" data-wz="test" ${t?.status === "running" ? "disabled" : ""}>${t ? "再试一次" : "开始试启动"}</button></div>
    ${list.length ? "" : `<p class="small muted">暂无匹配的模型</p>`}
    <p class="muted">试启动会运行指定程序。所选模型会临时占用内存，测试后自动卸载。</p>
    ${result}
    <footer class="wz-foot"><button class="btn" data-wz="back">上一步</button><span style="flex:1"></span>
      <button class="btn ${t?.status === "done" ? "primary" : ""}" data-wz="next" ${t?.status === "running" ? "disabled" : ""}>${t?.status === "done" ? "下一步" : "跳过测试"}</button></footer>`;
}

function wzStep4() {
  const m = wz.manifest;
  if (wz.saved) {
    const e = wz.saved;
    return `<div class="wz-result ok glass-inset"><b>已保存</b>
      ${e?.installed ? `<p class="mono" title="${esc(e.version)}">${esc(e.path)}</p>` : '<p class="warn-line">未找到程序，请指定路径。</p>'}</div>
      <footer class="wz-foot"><span style="flex:1"></span><button class="btn primary" data-wz="close">完成</button></footer>`;
  }
  return `<div class="glass-inset wz-summary"><dl class="kv small">
      <dt>名称</dt><dd>${esc(m.name)} <span class="muted mono">${esc(m.id)}</span></dd>
      <dt>程序</dt><dd class="mono">${esc(wz.program || wz.found || m.executable)}</dd>
      <dt>格式</dt><dd>${esc(m.formats.map((f) => FORMAT_NAMES[f] || f).join("、") || "无")}</dd>
      <dt>试启动</dt><dd>${wz.test?.status === "done" ? "成功" : wz.test?.status === "failed" ? `<span class="bad">没成功</span>` : "没试"}</dd>
      <dt>保存到</dt><dd class="mono">${esc(status?.config_dir || "配置目录")}/engines/${esc(m.id)}.toml</dd></dl></div>
    ${wzNotices()}
    ${wz.saveError ? `<p class="bad small">${esc(wz.saveError)}</p>` : ""}
    <footer class="wz-foot"><button class="btn" data-wz="back">上一步</button><span style="flex:1"></span>
      <button class="btn primary" data-wz="save">保存</button></footer>`;
}

function wzRemoteForm() {
  const r = wz.remote;
  return `<div class="wz-form">
      <p class="wide small muted">连接另一台 Local Model Manager 时，请填写家庭局域网中的 OpenAI 地址和访问密钥。</p>
      <label title="模型名将附加 @名称">名称<input class="glass-input" data-r="name" value="${esc(r.name)}" placeholder="例如 Ollama"></label>
      <label class="wide">地址<input class="glass-input mono" data-r="base_url" value="${esc(r.base_url)}" placeholder="输入服务地址，例如 http://localhost:8080/v1">
        <span class="row chips">${(wz.preset.examples || []).map((x) => `<button class="chip" data-example="${esc(x.base_url)}" data-ename="${esc(x.name)}">${esc(x.name)}</button>`).join("")}</span></label>
      <label class="wide">API 密钥<input class="glass-input mono" type="password" data-r="api_key" value="${esc(r.api_key)}" placeholder="可选" autocomplete="off"></label>
    </div>
    <footer class="wz-foot"><button class="btn" data-wz="back">上一步</button><span style="flex:1"></span>
      <button class="btn primary" data-wz="next" ${r.name.trim() && r.base_url.trim() ? "" : "disabled"}>测试连接</button></footer>`;
}

function wzRemoteTest() {
  const r = wz.remote, res = r.result;
  let box = `<div class="wz-progress glass-inset"><div class="spinner"></div><div class="small">正在连接 ${esc(r.base_url)}…</div></div>`;
  if (res?.ok) box = `<div class="wz-result ok glass-inset"><b>已连接，共 ${res.models.length} 个模型</b>
      ${res.lmm_catalog ? "<p>已识别 Local Model Manager。保存后自动同步共享模型、推理档位和上下文。可在「连接客户端」开启本机客户端的自动同步。</p>" : ""}
      <div class="small mono">${res.models.slice(0, 30).map(esc).join("<br>")}${res.models.length > 30 ? "<br>…" : ""}</div>
      <p class="small muted"><span class="mono">${esc(res.base_url)}</span></p></div>`;
  else if (res?.error) box = `<div class="wz-result bad-box glass-inset"><b>${esc(engineErrorText(res.error))}</b><div class="small muted mono">${esc(res.error)}</div></div>`;
  return `${box}<footer class="wz-foot"><button class="btn" data-wz="back">上一步</button><button class="btn" data-wz="retest">再试一次</button><span style="flex:1"></span>
    <button class="btn primary" data-wz="next" ${res?.ok ? "" : "disabled"}>下一步</button></footer>`;
}

function wzRemoteSave() {
  const r = wz.remote;
  if (wz.saved) return `<div class="wz-result ok glass-inset"><b>已接入 ${esc(r.name)}</b></div>
    <footer class="wz-foot"><span style="flex:1"></span><button class="btn primary" data-wz="close">完成</button></footer>`;
  return `<div class="glass-inset wz-summary"><dl class="kv small"><dt>名称</dt><dd>${esc(r.name)}</dd><dt>地址</dt><dd class="mono">${esc(r.result?.base_url || r.base_url)}</dd>
      <dt>密钥</dt><dd>${r.api_key ? "保存至本机配置目录" : "无"}</dd><dt>模型</dt><dd>${r.result?.models?.length ?? 0} 个</dd></dl></div>
    ${wz.saveError ? `<p class="bad small">${esc(engineErrorText(wz.saveError))} <span class="muted">${esc(wz.saveError)}</span></p>` : ""}
    <footer class="wz-foot"><button class="btn" data-wz="back">上一步</button><span style="flex:1"></span><button class="btn primary" data-wz="save">保存</button></footer>`;
}

// Reads the form into wz.manifest (the TOML text wins once the user edited it).
function wzReadForm() {
  const box = $("#wizard-box");
  const m = wz.manifest;
  const v = (f) => box.querySelector(`[data-f="${f}"]`)?.value ?? "";
  wz.program = v("program").trim();
  if (wz.tomlDirty) return;
  m.name = v("name").trim();
  const id = v("id").trim();
  m.id = wz.idTouched ? id : slug(m.name) || id;
  m.executable = v("executable").trim();
  m.args = splitArgs(v("args"));
  m.health_path = v("health_path").trim() || "/health";
  m.formats = [...box.querySelectorAll("[data-fmt]")].filter((c) => c.checked).map((c) => c.dataset.fmt);
  m.api = [...box.querySelectorAll("[data-api]")].filter((c) => c.checked).map((c) => c.dataset.api);
}

let wzTimer = null;
function wzComposeSoon() { clearTimeout(wzTimer); wzTimer = setTimeout(wzCompose, 350); }

async function wzCompose() {
  if (!wz || !wz.manifest) return;
  const body = wz.tomlDirty ? { toml: wz.toml, program_path: wz.program } : { manifest: wz.manifest, program_path: wz.program };
  const keep = wz;
  const manifest = wz.manifest;
  try {
    const r = await api("/lmm/engines/compose", { body });
    if (wz !== keep || wz.manifest !== manifest) return;
    wz.composeError = null;
    wz.notices = r.notices || [];
    wz.found = r.program_found || null;
    if (wz.tomlDirty) wz.manifest = r.manifest;
    else if (!wz.keepToml) wz.toml = r.toml;
    wz.keepToml = false;
  } catch (e) {
    if (wz !== keep || wz.manifest !== manifest) return;
    wz.composeError = e.message;
  }
  wzRefreshStep2();
}

// Updates the parts of step 2 that compose changes, without retyping what the user is typing.
function wzRefreshStep2() {
  if (!wz || wz.step !== 2 || wz.preset?.kind === "remote") return;
  const box = $("#wizard-box");
  const focus = document.activeElement;
  const f = focus?.dataset?.f, sel = f ? [focus.selectionStart, focus.selectionEnd] : null;
  const scroll = box.querySelector(".wz-body")?.scrollTop;
  wzRender();
  if (f) { const el = box.querySelector(`[data-f="${f}"]`); if (el) { el.focus(); try { el.setSelectionRange(...sel); } catch {} } }
  if (scroll) box.querySelector(".wz-body").scrollTop = scroll;
}

function wzBind() {
  const box = $("#wizard-box");
  box.querySelectorAll("[data-f]").forEach((el) => el.addEventListener("input", () => {
    if (el.dataset.f === "id") wz.idTouched = true;
    wzReadForm();
    if (el.dataset.f === "name" && !wz.idTouched) { const idEl = box.querySelector('[data-f="id"]'); if (idEl) idEl.value = wz.manifest.id; }
    wzComposeSoon();
  }));
  box.querySelectorAll("[data-fmt],[data-api]").forEach((el) => el.addEventListener("change", () => { wzReadForm(); wzCompose(); }));
  box.querySelectorAll("[data-ph]").forEach((el) => el.addEventListener("click", (ev) => {
    ev.preventDefault();
    const a = box.querySelector('[data-f="args"]');
    a.value = (a.value.trim() + " " + el.dataset.ph).trim();
    wzReadForm(); wzCompose();
  }));
  const ta = $("#wz-toml");
  if (ta) ta.addEventListener("input", () => { wz.toml = ta.value; if (!wz.tomlDirty) { wz.tomlDirty = true; wzRender(); const t2 = $("#wz-toml"); t2.focus(); t2.setSelectionRange(t2.value.length, t2.value.length); } wzComposeSoon(); });
  box.querySelectorAll("[data-r]").forEach((el) => el.addEventListener("input", () => {
    wz.remote[el.dataset.r] = el.value;
    const next = box.querySelector('[data-wz="next"]');
    if (next) next.disabled = !(wz.remote.name.trim() && wz.remote.base_url.trim());
  }));
  box.querySelectorAll("[data-example]").forEach((el) => el.addEventListener("click", (ev) => {
    ev.preventDefault();
    wz.remote.base_url = el.dataset.example;
    if (!wz.remote.name.trim()) wz.remote.name = el.dataset.ename.split(" ")[0];
    wzRender();
  }));
  const sel = $("#wz-model");
  if (sel) sel.addEventListener("change", () => { wz.model = sel.value; });
  box.querySelectorAll("[data-preset]").forEach((el) => el.addEventListener("click", () => wzPickPreset(el.dataset.preset)));
  box.querySelectorAll("[data-wz]").forEach((el) => el.addEventListener("click", (ev) => { ev.preventDefault(); wzAction(el.dataset.wz); }));
}

function wzPickPreset(id) {
  const p = wz.presets.find((x) => x.id === id);
  if (!p) return;
  wz.preset = p;
  wz.step = 2;
  wz.test = null;
  if (p.kind === "remote") { wzRender(); return; }
  wz.manifest = JSON.parse(JSON.stringify(p.manifest));
  wz.idTouched = id !== "custom";
  wz.tomlDirty = false;
  wzRender();
  wzCompose();
}

async function wzAction(a) {
  if (a === "close") { closeWizard(); renderEngines(); return; }
  if (a === "back") {
    if (wz.step === 2 && !wz.editId && !wz.builtin) {
      wz.step = 1;
      wz.preset = null;
      wz.program = "";
      wz.found = null;
      wz.manifest = null;
      wz.toml = "";
      wz.notices = [];
      wz.composeError = null;
    } else if (wz.step > 2) { wz.step -= 1; wz.saveError = null; }
    wzRender();
    return;
  }
  if (a === "reset-toml") { wz.tomlDirty = false; wzCompose(); return; }
  if (a === "check-toml") {
    try { const r = await api("/lmm/engines/compose", { body: { toml: $("#wz-toml").value, program_path: wz.program } });
      $("#wz-toml-msg").textContent = `格式正确：${r.manifest.name}`; }
    catch (e) { $("#wz-toml-msg").textContent = `${engineErrorText(e.message)} ${e.message}`; }
    return;
  }
  if (a === "pick") {
    try {
      const p = await pickPath(false, "选择引擎程序");
      if (p) { wz.program = String(p); wzRender(); wzCompose(); }
    } catch (e) { toast(e.message || String(e)); }
    return;
  }
  if (a === "next") {
    if (wz.preset?.kind === "remote") {
      wz.step += 1;
      if (wz.step === 3) return wzRemoteProbe();
      wzRender();
      return;
    }
    if (wz.step === 2) { wzReadForm(); await wzCompose(); if (wz.composeError) return; }
    wz.step += 1;
    wzRender();
    return;
  }
  if (a === "retest") return wzRemoteProbe();
  if (a === "test") return wzTest();
  if (a === "save") return wz.preset?.kind === "remote" ? wzRemoteSaveNow() : wzSave();
}

async function wzTest() {
  const keep = wz;
  wz.test = { status: "running", progress: ["正在准备…"] };
  wzRender();
  try {
    const { job } = await api("/lmm/engines/test", { body: { toml: wz.toml, program_path: wz.program, model_id: wz.model || null } });
    for (;;) {
      const j = await api(`/lmm/jobs/${job}`);
      if (wz !== keep) return;
      wz.test = j;
      if (wz.step === 3) wzRender();
      if (j.status !== "running") break;
      await new Promise((r) => setTimeout(r, 700));
    }
  } catch (e) {
    if (wz !== keep) return;
    wz.test = { status: "failed", error: e.message };
    wzRender();
  }
}

async function wzSave() {
  wz.saveError = null;
  try {
    const r = await api("/lmm/engines", { body: { toml: wz.toml, program_path: wz.program, replaces: wz.editId } });
    wz.saved = (r.status || []).find((e) => e.id === wz.manifest.id) || {};
    toast("已保存");
    refreshModels();
  } catch (e) { wz.saveError = `${engineErrorText(e.message)} ${e.message}`; }
  wzRender();
}

async function wzRemoteProbe() {
  const r = wz.remote;
  r.result = null;
  wzRender();
  try { r.result = await api("/lmm/remotes/test", { body: { base_url: r.base_url.trim(), api_key: r.api_key || null } }); }
  catch (e) { r.result = { error: e.message }; }
  if (wz?.remote === r) wzRender();
}

async function wzRemoteSaveNow() {
  const r = wz.remote;
  wz.saveError = null;
  try {
    await api("/lmm/remotes", { body: { name: r.name.trim(), base_url: r.result?.base_url || r.base_url.trim(), api_key: r.api_key || null } });
    wz.saved = true;
    toast(`已接入 ${r.name}`);
    refreshModels();
  } catch (e) { wz.saveError = e.message; }
  wzRender();
}

document.addEventListener("keydown", (e) => { if (e.key === "Escape" && wz && $("#ask").classList.contains("hidden") && wz.test?.status !== "running") closeWizard(); });

// The native window opens no new windows, so a release page goes to the default browser.
$("#update-release").onclick = (event) => {
  const openUrl = window.__TAURI__?.opener?.openUrl;
  if (!openUrl || !event.currentTarget.href) return;
  event.preventDefault();
  openUrl(event.currentTarget.href).catch(() => toast("无法打开浏览器，请到 GitHub 的 Releases 页面查看新版本。", 6000));
};

$("#check-update").onclick = async (event) => {
  const button = event.currentTarget;
  const result = $("#update-result");
  const link = $("#update-release");
  button.disabled = true;
  link.classList.add("hidden");
  link.removeAttribute("href");
  result.textContent = "正在检查…";
  try {
    const { update } = await api("/lmm/updates/check", { body: {} });
    if (update === null) {
      result.textContent = "没有发现更新的版本。";
    } else {
      result.textContent = `发现新版本 v${update.version}。`;
      link.href = update.url;
      link.classList.remove("hidden");
    }
  } catch {
    result.textContent = "暂时无法检查更新，请检查网络后重试。";
  } finally {
    button.disabled = false;
  }
};

function renderSystem() {
  if (!status) return;
  const h = status.hardware;
  const running = status.running_servers || [];
  $("#system").innerHTML = `
    <div id="recovery" class="glass card" hidden></div>
    <div class="glass card"><h3>系统信息</h3><dl class="kv">
      <dt>系统</dt><dd>${esc(h.os)} ${esc(h.os_version || "")} ${esc(h.arch)}</dd>
      <dt>处理器</dt><dd>${esc(h.cpu)}（${h.cpu_cores} 核）</dd>
      ${h.gpu ? `<dt>专用显存</dt><dd>${esc(h.gpu.name)}，${gb(h.gpu.total_bytes)}</dd>` : ""}
      <dt>内存</dt><dd>${gb(h.total_memory_bytes)}，可用 <span id="system-available">${gb(status.memory.available_bytes)}</span>${h.unified_memory ? "（统一内存）" : ""}</dd>
      <dt>模型内存上限</dt><dd>${gb(status.memory.budget_bytes)}</dd>
      <dt>模型加载</dt><dd><label title="关闭后，加载新模型会卸载当前模型"><input type="checkbox" id="multi" ${status.max_loaded_models === 1 ? "" : "checked"}>
        允许同时加载多个模型</label></dd>
      <dt>配置目录</dt><dd><code>${esc(status.config_dir)}</code> <button class="btn small" id="open-config">打开目录</button></dd></dl></div>
    <div class="glass card"><h3>外部服务</h3>
      ${running.length ? `<table><tr><th>端口</th><th>类型</th><th>模型</th></tr>${running.map((s) => `<tr><td>${s.port}</td><td>${esc(s.kind)}</td><td>${esc((s.models || []).join(", "))}</td></tr>`).join("")}</table>` : `<p class="muted">未检测到外部服务</p>`}</div>`;
  $("#open-config").onclick = async () => {
    try { await api("/lmm/config/open", { body: {} }); }
    catch { toast("无法打开目录，请按上方路径手动打开。"); }
  };
  const recovery = $("#recovery");
  const issues = status.config_issues || [];
  recovery.dataset.issues = JSON.stringify(issues);
  recovery.hidden = !issues.length;
  recovery.innerHTML = `<h3>修复配置</h3>
    <p class="muted">共享和自动同步已暂停。恢复或重置会保留损坏的原文件。</p>
    ${issues.map(item => `<div class="row repair">
      <code>${esc(item.name)}</code><span class="warn-line">${item.reason === "invalid" ? "格式损坏" : "无法读取，请检查权限"}</span>
      <span class="spacer"></span>
      ${item.backup ? `<button class="btn small" data-file="${esc(item.name)}" data-action="restore">恢复备份</button>` : ""}
      <button class="btn small danger" data-file="${esc(item.name)}" data-action="reset">重置</button>
    </div>`).join("")}`;
  recovery.onclick = async (event) => {
    const button = event.target.closest("[data-file]");
    if (!button) return;
    const { file: name, action } = button.dataset;
    if (!await ask(`确认对 ${name} 执行「${button.textContent}」？原文件将另存到配置目录。`,
      [{ label: button.textContent, value: true, danger: action === "reset" }])) return;
    try {
      status = await api("/lmm/config/recover", { body: { name, action } });
      renderSystem();
      toast("配置已更新，请检查设置后重新开启共享。");
    } catch { toast("恢复失败，请打开配置目录核对文件和读写权限。"); }
  };
}

document.addEventListener("change", async (e) => {
  if (e.target.id !== "autoload") return;
  try {
    status = await api("/lmm/settings", { method: "PUT", body: { auto_load: e.target.checked } });
    toast(e.target.checked ? "已开启自动加载" : "仅显示已加载的模型");
    renderConnect();
  } catch (err) { toast(err.message); e.target.checked = !e.target.checked; }
});

document.addEventListener("change", async (e) => {
  if (e.target.id !== "multi") return;
  try {
    status = await api("/lmm/settings", { method: "PUT", body: { max_loaded_models: e.target.checked ? 0 : 1 } });
    toast(e.target.checked ? "已允许同时加载多个模型" : "以后一次只加载一个模型");
  } catch (err) { toast(err.message); e.target.checked = !e.target.checked; }
});

// ------------------------------------------------------------------ polling

async function tick() {
  try {
    await Promise.all([refreshStatus(), refreshModels()]);
    if (current && !$("#drawer").classList.contains("hidden")) {
      const m = models.find((x) => x.id === current);
      if (m && detail) detail.instance = m.instance;
    }
  } catch (e) { toast("连接不上后台服务：" + e.message); }
}

route();
refreshMemory();
document.addEventListener("visibilitychange", refreshMemory);
setInterval(refreshMemory, 1000);
tick().then(route);
setInterval(tick, 3000);
