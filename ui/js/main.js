"use strict";
// Start-up and polling. Loaded last.
// Part of the built-in UI: index.html loads these files in order and they share one global scope.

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
