"use strict";
// Helpers, the in-page dialog, the API client, the theme and the state the views share.
// Part of the built-in UI: index.html loads these files in order and they share one global scope.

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
// Other programs holding models, as "Ollama 占用约 5.2 GiB、LM Studio 占用约 2 GiB".
const programsText = (list) => (list || []).map((p) => `${p.name} 占用约 ${gb(p.memory_bytes)}`).join("、");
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
    case "vram_spilled": return `${w.model_id} 有 ${gb(w.bytes)} 溢出到共享显存（专用显存 ${gb(w.limit_bytes)}），可能大幅降速。建议调小上下文、量化 KV 缓存或减少 GPU 层数，然后重新加载。`;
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
// The theme is kept in settings.json; localStorage is only a cache so the first paint
// doesn't flash the wrong colors before the status arrives.
const cachedPref = (key) => { try { return localStorage.getItem(key); } catch { return null; } };
const cacheTheme = (t) => { try { localStorage.setItem("theme", t); } catch {} };
let shownTheme = cachedPref("theme") || "system";
applyTheme(shownTheme);
function saveUiPrefs(ui) {
  return api("/lmm/settings", { method: "PUT", body: { ui } }).catch(() => {});
}
// Called with each status. A saved theme wins; one only this page knew is saved once.
// While a click is being saved, a status read before it doesn't switch the theme back.
let uiPrefsSynced = false;
let themeSaving = null;
function syncUiPrefs(ui) {
  const saved = ui?.theme;
  if (themeSaving) return;
  if (saved && saved !== shownTheme) {
    shownTheme = saved;
    cacheTheme(saved);
    applyTheme(saved);
  } else if (!saved && !uiPrefsSynced && cachedPref("theme")) {
    saveUiPrefs({ theme: shownTheme });
  }
  uiPrefsSynced = true;
}
document.querySelectorAll("#theme button").forEach((b) => b.addEventListener("click", () => {
  shownTheme = b.dataset.theme;
  cacheTheme(shownTheme);
  applyTheme(shownTheme);
  const saving = (themeSaving = saveUiPrefs({ theme: shownTheme }));
  saving.finally(() => { if (themeSaving === saving) themeSaving = null; });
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
    const e = new Error(data?.error?.type === "model_busy" ? "模型正在处理请求，请等回复结束后再切换。"
      : data?.error?.code === "updating" ? "应用正要重启安装更新，请稍后再试。"
      : data?.error?.message || text || r.statusText);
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

// Number, size and time formats shared by the views.
const fmtNum = (n) => (n == null ? "–" : Number(n).toLocaleString("zh-CN"));
const fmtTps = (x) => (x == null ? "–" : x >= 100 ? x.toFixed(0) : x.toFixed(1));
const fmtMs = (ms) => (ms == null ? "–" : ms >= 10000 ? (ms / 1000).toFixed(0) + " 秒" : ms >= 1000 ? (ms / 1000).toFixed(1) + " 秒" : Math.round(ms) + " 毫秒");
const fmtDur = (s) => (s < 60 ? `${s} 秒` : s < 3600 ? `${Math.floor(s / 60)} 分钟` : `${Math.floor(s / 3600)} 小时 ${Math.floor((s % 3600) / 60)} 分`);
const clock = (ms) => new Date(ms).toLocaleTimeString("zh-CN", { hour12: false });
const API_NAME = { openai: "OpenAI", anthropic: "Anthropic", ollama: "Ollama" };
const MiB = 1024 * 1024;

let status = null;
let models = [];
let current = null; // model id open in the drawer
