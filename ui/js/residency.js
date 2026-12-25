"use strict";
// How long models stay loaded: the pin button and countdown on model cards, and the
// settings in the system view. The rules are in crates/lmm-core/src/manager/residency.rs.
// Part of the built-in UI: index.html loads these files in order and they share one global scope.

const REMINDER = { model: "这个模型的调参页", default: "「本机状态」里的全局设置", request: "客户端的请求" };

function countdown(at) {
  const left = Math.max(0, at - Math.floor(Date.now() / 1000));
  if (left < 5) return "即将自动卸载";
  if (left < 60) return `${left} 秒后自动卸载`;
  if (left < 3600) return `${Math.ceil(left / 60)} 分钟后自动卸载`;
  return `${Math.floor(left / 3600)} 小时 ${Math.floor(left % 3600 / 60)} 分后自动卸载`;
}

// The line on a card that says how long the model stays, with the pin button.
function residencyLine(m) {
  const inst = m.instance;
  const running = inst?.managed && inst.state !== "failed";
  if (m.external || inst?.state === "stopping" || (!running && !m.pinned)) return "";
  const stay = m.residency;
  const limit = stay?.idle_limit;
  let text = "";
  let title = "";
  if (m.pinned) {
    text = running ? "已钉住，不会自动卸载" : "已钉住，加载后不会自动卸载";
    title = "空闲多久都不卸载，客户端请求别的模型时也不会换掉它。你仍然可以手动卸载。";
  } else if (limit) {
    title = `时长来自${REMINDER[limit.source] || "设置"}`;
    text = stay.unload_at
      ? `<span data-unload-at="${Number(stay.unload_at)}">${countdown(stay.unload_at)}</span>`
      : limit.secs ? `空闲 ${fmtDur(limit.secs)}后自动卸载` : "回答完就自动卸载";
  } else if (stay?.loaded_by === "user" && status?.residency?.idle_unload_minutes > 0) {
    text = "手动加载，不会自动卸载";
    title = "全局的闲置时间只对客户端触发加载的模型生效。";
  }
  return `<div class="model-residency"><span title="${esc(title)}">${text}</span><span class="spacer"></span>
    <button class="btn small ghost" data-pin="${esc(m.id)}" aria-pressed="${!!m.pinned}">${m.pinned ? "取消钉住" : "钉住"}</button></div>`;
}

document.addEventListener("click", async (e) => {
  const b = e.target.closest("[data-pin]");
  if (!b) return;
  const id = b.dataset.pin;
  const pinned = b.getAttribute("aria-pressed") !== "true";
  b.disabled = true;
  try {
    await api(`/lmm/models/${encodeURIComponent(id)}/pin`, { method: "PUT", body: { pinned } });
    toast(pinned ? "已钉住，它会一直留在内存里，直到你手动卸载" : "已取消钉住");
  } catch (err) { toast(err.message, 6000); }
  await tick();
});

setInterval(() => {
  if (document.hidden) return;
  for (const el of document.querySelectorAll("[data-unload-at]")) {
    const at = Number(el.dataset.unloadAt);
    el.textContent = countdown(at);
    // Close to the end, check whether a request has moved it.
    if (at - Date.now() / 1000 < 5) refreshSoon();
  }
}, 1000);

// Asks before a load replaces pinned models. Resolves to true when the user agrees.
function confirmReplacePinned(details) {
  return ask(`${(details?.models || []).join("、")} 已钉住。要先卸载它，再加载新的模型吗？`, [{ label: "卸载后加载", value: true, primary: true }]);
}

// Rows for the system view's list. Values set elsewhere (config.toml, the API) are listed too.
function residencySettings() {
  const now = status.residency || {};
  // The value as shown last, so a change made in another window can be told from the user's own.
  const pick = (id, value, options) => `<select class="glass-input" id="${id}" data-saved="${value}">${[...new Set([...options.map(([v]) => v), value])]
    .sort((a, b) => a - b)
    .map((v) => `<option value="${v}" ${v === value ? "selected" : ""}>${esc(options.find(([x]) => x === v)?.[1] ?? (id === "idle-default" ? `${v} 分钟` : `${v} 秒`))}</option>`).join("")}</select>`;
  return `<dt>闲置自动卸载</dt><dd>${pick("idle-default", now.idle_unload_minutes ?? 0, [[0, "不自动卸载"], [5, "5 分钟"], [15, "15 分钟"], [30, "30 分钟"], [60, "1 小时"], [240, "4 小时"]])}
      <div class="small muted">只对客户端触发加载的模型生效。你手动加载的和钉住的模型不受影响。</div></dd>
    <dt>换模型时等待</dt><dd>${pick("switch-wait", now.switch_wait_secs ?? 0, [[0, "不等"], [5, "5 秒"], [10, "10 秒"], [30, "30 秒"], [60, "1 分钟"]])}
      <div class="small muted">客户端要换模型，而当前模型还在回答时，最多等这么久，超时再让客户端重试。</div></dd>`;
}

const RESIDENCY_FIELDS = { "idle-default": "idle_unload_minutes", "switch-wait": "switch_wait_secs" };

// Shows values changed in another window or through the API.
function syncResidencySettings() {
  for (const [id, key] of Object.entries(RESIDENCY_FIELDS)) {
    const box = $(`#${id}`);
    const value = String(status.residency?.[key] ?? 0);
    if (!box || box.disabled || box === document.activeElement || box.dataset.saved === value) continue;
    if (![...box.options].some((o) => o.value === value)) { renderSystem(); return; }
    box.value = box.dataset.saved = value;
  }
}

document.addEventListener("change", async (e) => {
  const key = RESIDENCY_FIELDS[e.target.id];
  if (!key) return;
  e.target.disabled = true;
  try {
    status = await api("/lmm/settings", { method: "PUT", body: { residency: { [key]: Number(e.target.value) } } });
    e.target.dataset.saved = e.target.value;
    toast("已保存，马上生效");
  } catch (err) {
    toast(err.message, 6000);
    e.target.value = String(status.residency?.[key] ?? 0);
  }
  e.target.disabled = false;
});
