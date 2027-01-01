"use strict";
// Helpers, the in-page dialog, the API client, the theme and the state the views share.
// Part of the built-in UI: index.html loads these files in order and they share one global scope.

const $ = (s, el = document) => el.querySelector(s);
const esc = (v) => String(v ?? "").replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[c]));
// Memory in binary gigabytes, labelled GiB so the numbers match the daemon's messages.
const gb = (b) => (b ? (b / 1024 ** 3).toFixed(b >= 100 * 1024 ** 3 ? 0 : 1) + " GiB" : "–");

// Replaces the content only when it changed, so a repeated refresh doesn't flicker, drop a text
// selection or make a screen reader start over.
function setHtml(el, html, fallback) {
  if (el.lastHtml === html) return;
  el.lastHtml = html;
  keepFocus(el, () => { el.innerHTML = html; }, fallback);
}
// The same for text. Writing the same text again makes a live region speak again.
function setText(el, text) {
  if (el.textContent !== text) el.textContent = text;
}

// Line icons for the shell and for buttons whose label is their title. A button with one needs an aria-label.
const ICONS = {
  models: "M12 3l8 4.5v9L12 21l-8-4.5v-9zM4 7.5l8 4.5 8-4.5M12 12v9",
  library: "M5 4.5h2.5v15H5zM10 4.5h2.5v15H10zM15.2 5.4l2.4-.7 3.6 14.1-2.4.7z",
  folders: "M3.5 7.5a2 2 0 012-2h3.8l2.2 2.4h7a2 2 0 012 2V17a2 2 0 01-2 2h-13a2 2 0 01-2-2z",
  connect: "M9 3v5M15 3v5M6.5 8h11v3.5a5.5 5.5 0 01-11 0zM12 17v4",
  engines: "M8 6.5h8A1.5 1.5 0 0117.5 8v8a1.5 1.5 0 01-1.5 1.5H8A1.5 1.5 0 016.5 16V8A1.5 1.5 0 018 6.5zM10 3v3.5M14 3v3.5M10 17.5V21M14 17.5V21M3 10h3.5M3 14h3.5M17.5 10H21M17.5 14H21",
  usage: "M5 20v-7M12 20V5M19 20v-10",
  system: "M5.5 4.5h13a2 2 0 012 2V14a2 2 0 01-2 2h-13a2 2 0 01-2-2V6.5a2 2 0 012-2zM9 20h6M12 16v4",
  refresh: "M20 12a8 8 0 11-2.4-5.7M20 3.5V8h-4.5",
  search: "M10.5 4a6.5 6.5 0 110 13 6.5 6.5 0 010-13zM15.5 15.5L20 20",
  tune: "M4 8h7M17 8h3M4 16h3M13 16h7M14 5.5a2.5 2.5 0 110 5 2.5 2.5 0 010-5zM10 13.5a2.5 2.5 0 110 5 2.5 2.5 0 010-5z",
  pulse: "M3 12h4l3-7 4 14 3-7h4",
  eject: "M12 5l7 8.5H5zM5.5 18h13",
  pin: "M9 3.5h6l-.8 6 3.3 3.5v1.5h-11V13l3.3-3.5zM12 14.5V21",
  up: "M6 14.5l6-6 6 6",
};
const icon = (name) => `<svg class="ic" viewBox="0 0 24 24" aria-hidden="true"><path d="${ICONS[name]}"/></svg>`;
const PLAY = '<svg viewBox="0 0 24 24" fill="currentColor" aria-hidden="true"><path d="M8.5 5.6c0-.8.8-1.2 1.5-.8l9.3 6.3c.6.4.6 1.3 0 1.7L10 19.2c-.7.4-1.5 0-1.5-.8z"/></svg>';

// ---- Keyboard and screen readers. The rules for new views are in docs/ARCHITECTURE.md. ----

// While an input method is composing, Escape and the arrow keys belong to it.
const composing = (e) => e.isComposing || e.keyCode === 229;

// Speaks through a screen reader without showing anything. Every call adds a line, so the same
// words are spoken again when they happen again.
function say(text, urgent = false) {
  const line = document.createElement("p");
  line.textContent = text;
  $(urgent ? "#said-now" : "#said").append(line);
  setTimeout(() => line.remove(), 10000);
}

const CONTROLS = 'a[href], button, input:not([type="hidden"]), select, textarea, summary, [tabindex]';
// Whether a control can take the focus now, going by how this page hides and disables things.
function usable(el) {
  if (!el.isConnected || el.disabled || el.closest("[hidden], .hidden, [inert]")) return false;
  const from = el.localName === "summary" ? el.parentElement.parentElement : el;
  return !from.closest("details:not([open])");
}

// The control used last. Disabling or replacing a control drops its focus, so this is how it is
// known where the user was. A click elsewhere clears it.
let lastFocus = null;
document.addEventListener("focusin", (e) => { lastFocus = e.target; });
document.addEventListener("click", (e) => { lastFocus = e.target.closest?.(CONTROLS) || null; }, true);
const adrift = () => !document.activeElement || document.activeElement === document.body || !usable(document.activeElement);
const inUse = () => (adrift() ? lastFocus && !usable(lastFocus) ? lastFocus : null : document.activeElement);

// What a control is, to find it again after its list was drawn anew.
function controlKey(el) {
  if (el.id) return "#" + el.id;
  const own = el.getAttributeNames().filter((n) => n.startsWith("data-")).map((n) => `${n}=${el.getAttribute(n)}`);
  if (el.name) own.push(el.name);
  if (["checkbox", "radio"].includes(el.type)) own.push(el.value);
  return [el.localName, ...(own.length ? own : [el.textContent])].join("\n");
}
const sameControls = (root, key) => [...root.querySelectorAll(CONTROLS)].filter((el) => controlKey(el) === key);

// Runs `draw`, which replaces the content of `box`. When the user was on a control in there, the
// focus goes to the same control again, or to what `fallback(old)` returns when it is gone.
function keepFocus(box, draw, fallback) {
  const old = inUse();
  if (!old || !box.contains(old)) return draw();
  const key = controlKey(old);
  const nth = sameControls(box, key).indexOf(old);
  draw();
  if (!adrift()) return;
  const same = sameControls(box, key);
  const next = same[nth] && usable(same[nth]) ? same[nth] : same.find(usable) || fallback?.(old);
  next?.focus({ preventScroll: true });
}

// A button is disabled while its work runs. It gets the focus back when it is enabled again,
// unless the user went elsewhere meanwhile.
new MutationObserver((changes) => {
  if (changes.some((c) => c.target === lastFocus) && adrift() && usable(lastFocus)) lastFocus.focus({ preventScroll: true });
}).observe(document.body, { subtree: true, attributes: true, attributeFilter: ["disabled"] });

// Open dialogs, the topmost last. A layer covers the window and its first child is the dialog.
const dialogs = [];
const dialogBox = (layer) => layer.firstElementChild;
function syncDialogs() {
  $(".app").toggleAttribute("inert", dialogs.length > 0);
  dialogs.forEach((d, i) => dialogBox(d.layer).toggleAttribute("inert", i < dialogs.length - 1));
}

// Shows a layer as a modal dialog. `close` is what Escape does. `home()` is where the focus goes at
// first, and later when its last place is gone; without it that is the dialog itself.
function openDialog(layer, { close, home = () => dialogBox(layer) }) {
  if (dialogs.some((d) => d.layer === layer)) return;
  const opener = inUse() || lastFocus;
  dialogs.push({ layer, close, home, opener, key: opener && controlKey(opener) });
  layer.classList.remove("hidden");
  Motion.enter(layer);
  syncDialogs();
  home()?.focus();
}

// Hides it and gives the focus back to what opened it, even when that was drawn anew meanwhile.
function closeDialog(layer) {
  const at = dialogs.findIndex((d) => d.layer === layer);
  if (at < 0) return;
  const [{ opener, key }] = dialogs.splice(at, 1);
  dialogBox(layer).removeAttribute("inert");
  Motion.leave(layer);
  syncDialogs();
  if (at < dialogs.length) return;
  // Still busy with what the dialog was about: it gets the focus once it is enabled again.
  if (opener?.isConnected && opener.disabled) {
    document.activeElement?.blur?.();
    lastFocus = opener;
    return;
  }
  const below = dialogs.at(-1);
  const back = opener && (usable(opener) ? opener : sameControls(below?.layer || document, key).find(usable));
  (back || (below ? below.home() : $("nav a.on")))?.focus({ preventScroll: true });
}

// Escape closes the topmost dialog only, and Tab stays inside it.
document.addEventListener("keydown", (e) => {
  if (composing(e)) return;
  // Handled here: preventDefault tells everything else that this Escape is used up.
  if (e.key === "Escape" && hideTip()) return e.preventDefault();
  const top = dialogs.at(-1);
  if (!top) return;
  if (e.key === "Escape") { e.preventDefault(); return top.close(); }
  // WebKitGTK gives Shift+Tab another key name.
  if (e.key !== "Tab" && e.code !== "Tab") return;
  const box = dialogBox(top.layer);
  const stops = [...box.querySelectorAll(CONTROLS)].filter((el) => el.getAttribute("tabindex") !== "-1" && usable(el));
  const at = document.activeElement;
  const edge = !box.contains(at) || at === (e.shiftKey ? stops[0] : stops.at(-1)) || (e.shiftKey && at === box);
  if (!edge && stops.length) return;
  e.preventDefault();
  ((e.shiftKey ? stops.at(-1) : stops[0]) || box).focus();
}, true);

// Marks the chosen one of a group of radio buttons or tabs. Only that one is a Tab stop; the
// arrow keys move within the group.
function markChosen(group, isOn) {
  for (const el of group.querySelectorAll('[role="radio"], [role="tab"]')) {
    const on = isOn(el);
    el.classList.toggle("on", on);
    el.setAttribute(el.getAttribute("role") === "tab" ? "aria-selected" : "aria-checked", String(on));
    el.tabIndex = on ? 0 : -1;
  }
}
document.addEventListener("keydown", (e) => {
  const at = e.target.closest?.('[role="radio"], [role="tab"]');
  if (!at || composing(e) || e.altKey || e.ctrlKey || e.metaKey) return;
  const tabs = at.getAttribute("role") === "tab";
  const items = [...at.closest('[role="radiogroup"], [role="tablist"]').querySelectorAll('[role="radio"], [role="tab"]')].filter(usable);
  const i = items.indexOf(at), n = items.length;
  const to = { ArrowRight: (i + 1) % n, ArrowLeft: (i + n - 1) % n, Home: 0, End: n - 1, ...(!tabs && { ArrowDown: (i + 1) % n, ArrowUp: (i + n - 1) % n }) }[e.key];
  if (to === undefined) return;
  e.preventDefault();
  const key = controlKey(items[to]);
  items[to].click();
  // The click may have drawn the group anew.
  (usable(items[to]) ? items[to] : sameControls(document, key).find(usable))?.focus();
});

// Not a real link target: the address says which view is open.
$("#skip").addEventListener("click", (e) => { e.preventDefault(); $("#title").focus(); });

// Hover text for people who don't hover: a control reached with the keyboard shows its title.
// Screen readers read the title by themselves.
let keyMove = false;
document.addEventListener("keydown", (e) => {
  if (!/^(Tab|Arrow|Home|End)/.test(e.code || e.key)) return;
  keyMove = true;
  setTimeout(() => { keyMove = false; });
}, true);
function hideTip() {
  const tip = $("#tip");
  if (tip.classList.contains("hidden")) return false;
  tip.classList.add("hidden");
  return true;
}
document.addEventListener("focusin", (e) => {
  hideTip();
  if (!keyMove || !e.target.title) return;
  $("#tip").textContent = e.target.title;
  $("#tip").classList.remove("hidden");
  placeTip();
});
// Moves along when the focus scrolls its control into view.
function placeTip() {
  const tip = $("#tip");
  if (tip.classList.contains("hidden")) return;
  const at = document.activeElement.getBoundingClientRect(), size = tip.getBoundingClientRect();
  tip.style.left = Math.max(8, Math.min(at.left, innerWidth - size.width - 8)) + "px";
  tip.style.top = (at.bottom + 8 + size.height < innerHeight ? at.bottom + 8 : Math.max(8, at.top - size.height - 8)) + "px";
}
document.addEventListener("focusout", hideTip);
document.addEventListener("scroll", placeTip, true);

// A small in-page dialog (window.confirm may not show in the native window).
// buttons: [{ label, value, primary?, danger? }]; resolves to the chosen value, or null.
let answerAsk = null;
function ask(text, buttons) {
  // A newer question replaces one that is still open.
  answerAsk?.(null);
  return new Promise((resolve) => {
    const box = $("#ask"), words = $("#ask-text"), row = $("#ask-buttons");
    words.textContent = text;
    row.innerHTML = "";
    const done = answerAsk = (v) => { answerAsk = null; closeDialog(box); resolve(v); };
    for (const b of [...buttons, { label: "取消", value: null }]) {
      const el = document.createElement("button");
      el.type = "button";
      el.className = "btn " + (b.primary ? "primary" : b.danger ? "danger" : "ghost");
      el.textContent = b.label;
      el.onclick = () => done(b.value);
      row.appendChild(el);
    }
    // Cancel comes first for the keyboard: a stray Enter changes nothing.
    openDialog(box, { close: () => done(null), home: () => row.lastElementChild });
    // A long text scrolls, which needs a Tab stop.
    words.tabIndex = words.scrollHeight > words.clientHeight ? 0 : -1;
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

if (new URLSearchParams(location.search).get("shell") === "tauri") {
  document.body.classList.add("native");
  // Only macOS puts the window's buttons over the page.
  if (/Mac/.test(navigator.platform)) document.body.classList.add("mac");
}

// The native window's Tauri API, when the page runs inside the app.
const tauriWin = () => {
  try { return window.__TAURI__?.window?.getCurrentWindow?.() || null; } catch { return null; }
};

// What moves the window: the bar along the top with the title, every empty part of the side bar, the heading of a
// drawer or dialog, and behind one the window's upper edge. Never a control. Nothing else listens for it: with Tauri's
// own data-tauri-drag-region on top, a double click would maximize and restore in one go.
const MOVES = ".topbar, .sidebar, .drawer-panel > header, .wz-head";
function movesWindow(target, y) {
  if (target.closest("input, button, select, textarea, a, label, summary, .seg, .tabs")) return false;
  return !!target.closest(MOVES) || (y < 48 && target.matches(".drawer, .modal, .ask"));
}
document.addEventListener("mousedown", (e) => {
  if (e.button !== 0 || !document.body.classList.contains("native") || !movesWindow(e.target, e.clientY)) return;
  const w = tauriWin();
  if (!w) return;
  if (e.detail === 2) { w.toggleMaximize?.().catch(() => {}); return; }
  w.startDragging?.().catch(() => {});
});

// Theme: light, dark or follow the system. Saved in this browser's storage.
function applyTheme(t) {
  if (t === "light" || t === "dark") document.documentElement.dataset.theme = t;
  else delete document.documentElement.dataset.theme;
  markChosen($("#theme"), (b) => b.dataset.theme === t);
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

function showToast(msg, ms = 3200) {
  const t = $("#toast");
  t.textContent = msg;
  if (t.classList.contains("hidden")) Motion.pop(t);
  t.classList.remove("hidden");
  clearTimeout(showToast._t);
  showToast._t = setTimeout(() => t.classList.add("hidden"), ms);
}
// The toast itself is hidden from screen readers. They hear the same words through say(), which
// uses a region that is always on the page.
function toast(msg, ms) { showToast(msg, ms); say(msg); }
// For what went wrong: interrupts what is being read.
function toastError(msg, ms) { showToast(msg, ms); say(msg, true); }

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
