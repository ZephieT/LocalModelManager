"use strict";
// Start-up, the event-driven refresh and the fallback poll. Loaded last.
// Part of the built-in UI: index.html loads these files in order and they share one global scope.

let lastTick = 0;
let offline = false;
async function tick() {
  lastTick = Date.now();
  try {
    await Promise.all([refreshStatus(), refreshModels()]);
    // Only with an answer: no answer isn't the same as no models.
    if (!board.started) { board.started = true; loadFacts(); }
    syncOpenViews();
    syncOnboarding();
    offline = false;
  } catch (e) {
    // Shown for as long as it lasts, but spoken once.
    (offline ? showToast : toastError)("连接不上后台服务：" + e.message);
    offline = true;
  }
}

// Brings what is on screen in line with the newest status and model list
// without redrawing forms the user may be filling in.
function syncOpenViews() {
  const box = $("#autoload");
  if (box && !box.disabled) box.checked = !!status.auto_load;
  syncResidencySettings();
  syncLibrary();
  syncDesktopCard();
  if (!current || $("#drawer").classList.contains("hidden") || !detail || detail.id !== current) return;
  const m = models.find((x) => x.id === current);
  if (!m) return;
  const before = detail.instance?.state ?? null;
  detail.instance = m.instance;
  // The tune tab's buttons depend on whether the model is loaded.
  if (tab === "tune" && (m.instance?.state ?? null) !== before) tuneButtons();
}

// Events that change the status or the model list. Several in a row cause one refresh.
const REFRESH_ON = new Set([
  "model_loading", "model_ready", "model_failed", "model_unloading", "model_unloaded", "models_changed",
  "settings_changed", "profile_changed", "strays_changed", "model_pinned", "model_unpinned", "residency_changed", "resync", "stream_open",
]);
let refreshTimer = null;
let missedWhileHidden = false;
function refreshSoon() {
  if (document.hidden) { missedWhileHidden = true; return; }
  clearTimeout(refreshTimer);
  refreshTimer = setTimeout(tick, 150);
}
onEvent((e) => { if (REFRESH_ON.has(e.code)) refreshSoon(); });

function catchUp() {
  if (!missedWhileHidden) return;
  missedWhileHidden = false;
  tick();
}
document.addEventListener("visibilitychange", () => {
  refreshMemory();
  if (!document.hidden) catchUp();
});
// Someone is looking at it, even if the system is late to say that it can be seen.
window.addEventListener("focus", catchUp);

document.querySelectorAll("nav a").forEach((a) => a.insertAdjacentHTML("afterbegin", icon(a.dataset.view)));
$("#search-box").insertAdjacentHTML("afterbegin", icon("search"));
$("#rescan").innerHTML = icon("refresh");
Motion.start();
route();
refreshMemory();
setInterval(refreshMemory, 1000);
tick().then(route);
pollLive();
connectEvents();
// With the event stream open, a slow poll only picks up what no event announces
// (memory figures, system warnings, request counts and speeds). While a model is
// loading or answering requests, and without the stream, poll every 3 seconds as before.
const busy = () => models.some((m) => m.instance && (m.instance.active > 0 || m.instance.state === "loading"));
setInterval(() => {
  if (document.hidden) { missedWhileHidden = true; return; }
  if (eventStream.connected && !busy() && Date.now() - lastTick < 10000) return;
  tick();
}, 3000);
