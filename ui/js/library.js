"use strict";
// The model library: every model and draft on this computer, how big it is and whether it fits.
// Part of the built-in UI: index.html loads these files in order and they share one global scope.

const LIBRARY_FILTERS = [["all", "全部"], ["fits", "装得下"], ["uncertain", "不确定"], ["draft", "草稿"]];
const LIBRARY_SORTS = {
  name: (a, b) => libraryName(a).localeCompare(libraryName(b), "zh-CN", { numeric: true }) || a.id.localeCompare(b.id),
  size: (a, b) => b.size_bytes - a.size_bytes,
  used: (a, b) => (b.last_used_ms || 0) - (a.last_used_ms || 0),
};
// data: the last answer. run counts the reads: an answer to an older one is dropped.
const libraryView = { data: null, filter: "all", sort: "name", run: 0, stale: true, failed: false };

const libraryName = (m) => m.display_name || m.id;
const libraryShown = () => !document.hidden && !$("#view-library").classList.contains("hidden");

function renderLibrary() {
  if (!$("#library-list")) {
    $("#library").innerHTML = `
      <div class="row library-bar">
        <span id="library-sum" role="status"></span><span class="spacer"></span>
        <div class="seg glass-inset" id="library-filter" role="radiogroup" aria-label="筛选模型">
          ${LIBRARY_FILTERS.map(([key, label]) => `<button type="button" role="radio" data-filter="${key}">${label}</button>`).join("")}</div>
        <label class="row small muted">排序 <select class="glass-input" id="library-sort">
          <option value="name">名称</option><option value="size">大小</option><option value="used">最近使用</option></select></label>
      </div>
      <div class="glass card hidden" id="library-list" role="list"></div>
      <div class="hidden" id="library-empty"></div>
      <p class="small muted hidden" id="library-note">是否装得下，按你保存的参数和只运行这一个模型来估算，数字偏保守。标着「不确定」的模型也有可能正常运行。</p>`;
    $("#library-filter").addEventListener("click", (e) => {
      const key = e.target.closest("[data-filter]")?.dataset.filter;
      if (!key) return;
      libraryView.filter = key;
      drawLibrary();
    });
    $("#library-sort").value = libraryView.sort;
    $("#library-sort").onchange = (e) => { libraryView.sort = e.target.value; drawLibrary(); };
    $("#library-list").addEventListener("click", libraryAction);
  }
  drawLibrary();
  loadLibrary();
}

async function loadLibrary() {
  const run = ++libraryView.run;
  libraryView.stale = false;
  try {
    const data = await api("/lmm/library");
    if (run !== libraryView.run) return;
    Object.assign(libraryView, { data, failed: false });
  } catch {
    if (run !== libraryView.run) return;
    // Tried again with the next event. What is on screen stays.
    Object.assign(libraryView, { stale: true, failed: true });
  }
  drawLibrary();
}

// Why a model fits or may not, as a sentence with the numbers behind it.
function fitText(fit) {
  const needed = gb(fit.needed_bytes), limit = gb(fit.limit_bytes);
  const length = fit.ctx_size ? `按 ${fmtNum(fit.ctx_size)} 上下文估算` : "按引擎默认的上下文估算";
  switch (fit.code) {
    case "fits": return `需要约 ${needed}，上限 ${limit}，${length}。`;
    case "tight": return `需要约 ${needed}，离上限 ${limit} 很近，${length}。`;
    case "over_budget": return `需要约 ${needed}，超过上限 ${limit}，${length}。${fit.ctx_size > 8192 ? "可以在调参页调小上下文。" : ""}`;
    case "gpu_partial": return `全部放进显存需要约 ${needed}，可用显存约 ${limit}，${length}。放不下的部分会用内存，速度较慢。`;
    case "memory_capped": return `需要约 ${needed}，引擎的内存上限是 ${limit}，可以运行，但可能较慢。`;
    case "context_unknown": return `上下文长度由引擎决定，没法准确估算，大约需要 ${needed}，上限 ${limit}。`;
    case "no_metadata": return `读不到模型的结构信息，没法准确估算，至少需要约 ${needed}，上限 ${limit}。`;
    case "no_engine": return "没有找到能运行它的引擎，请到「推理引擎」设置。";
    case "remote_reference": return "这里只记了模型名称，文件由引擎自己管理，没法估算。";
    case "file_missing": return "找不到模型文件，请检查外接磁盘，然后重新检测。";
    default: return "按现在保存的参数没法估算，请在调参页检查参数、草稿模型和视觉投影。";
  }
}

// The label on its own; hovering it gives the sentence.
const fitTag = (fit) => (fit
  ? `<span class="tag ${fit.level === "fits" ? "green" : ""}" title="${esc(fitText(fit))}">${fit.level === "fits" ? "装得下" : "不确定"}</span>` : "");

function libraryRow(m) {
  const live = models.find((x) => x.id === m.id);
  const fmt = m.format === "remote" ? "自定义" : (m.format || "").toUpperCase();
  const names = (ids) => ids.map((id) => libraryName(libraryView.data.models.find((x) => x.id === id) || { id })).join("、");
  const engines = (m.engines || []).map((id) => status?.engines?.find((e) => e.id === id)).filter((e) => e?.installed).map((e) => e.name);
  const scale = [live?.gguf?.size_label, m.arch].filter(Boolean).join(" ");
  // What it is paired with: the drafts of a model, the models of a draft.
  const pairs = m.is_draft
    ? models.filter((x) => (x.draft_candidates || []).includes(m.id)).map((x) => x.id)
    : live?.draft_candidates || [];
  const specs = [
    m.id !== libraryName(m) && esc(m.id), esc(m.repo), [...new Set([fmt, m.quant])].filter(Boolean).map(esc).join(" "), esc(scale),
    m.runnable && engines.length && `引擎 ${esc(engines.join("、"))}`,
    pairs.length && `<span title="${esc(names(pairs))}">${m.is_draft ? `可以给 ${pairs.length} 个模型起草` : `有 ${pairs.length} 个可用草稿`}</span>`,
  ].filter(Boolean);
  const tags = [
    m.vision && '<span class="tag">视觉</span>',
    m.embedding && '<span class="tag" title="把文字转成向量，给知识库检索用，不能聊天">嵌入</span>',
    m.is_draft && '<span class="tag" title="配合主模型使用，用来加快生成，不能单独运行">草稿</span>',
  ].filter(Boolean).join("");
  const inst = live?.instance;
  const state = inst ? `<span class="state"><span class="dot ${esc(inst.state)}"></span>${esc(STATE[inst.state] || inst.state)}</span>` : "";
  const fit = m.fit ? `${fitTag(m.fit)}<span class="small">${esc(fitText(m.fit))}</span>` : "";
  const button = (act, label) => `<button type="button" class="btn small ghost" data-act="${act}" data-id="${esc(m.id)}" aria-label="${label}：${esc(libraryName(m))}">${label}</button>`;
  return `<div class="library-row" role="listitem">
    <div class="row library-name"><strong title="${esc(m.path || m.id)}">${esc(libraryName(m))}</strong>${tags}${state}</div>
    <div class="library-size">${gb(m.size_bytes)}</div>
    <div class="model-specs library-specs">${specs.map((s) => `<span>${s}</span>`).join("")}</div>
    <div class="small muted library-used">${m.is_draft ? "" : m.last_used_ms ? `上次使用 ${esc(whenText(m.last_used_ms))}` : "没有使用记录"}</div>
    <div class="library-fit">${fit}</div>
    <div class="row library-actions">${m.is_draft ? "" : button("show", "在模型页打开") + button("tune", "调参")}${m.path ? button("reveal", "打开所在文件夹") : ""}</div>
  </div>`;
}

function drawLibrary() {
  const list = $("#library-list");
  if (!list) return;
  document.querySelectorAll("#library-filter button").forEach((b) => {
    b.classList.toggle("on", b.dataset.filter === libraryView.filter);
    b.setAttribute("aria-checked", String(b.dataset.filter === libraryView.filter));
  });
  const { data, filter, sort } = libraryView;
  const empty = $("#library-empty");
  const show = (rows, message) => {
    list.classList.toggle("hidden", !rows);
    $("#library-note").classList.toggle("hidden", !rows);
    empty.classList.toggle("hidden", !!rows);
    if (message) setHtml(empty, `<p class="empty">${message}</p>`);
  };
  if (!data) return show(false, libraryView.failed ? "暂时无法读取模型库。" : "正在读取…");
  const drafts = data.models.filter((m) => m.is_draft).length;
  $("#library-sum").textContent = data.models.length
    ? `${data.models.length - drafts} 个模型${drafts ? `，${drafts} 个草稿` : ""}，共 ${gb(data.total_bytes)}` : "";
  if (!data.models.length) {
    show(false);
    empty.lastHtml = null;
    return renderEmpty(empty, "");
  }
  const q = $("#search").value.trim().toLowerCase();
  const rows = data.models
    .filter((m) => filter === "all" || (filter === "draft" ? m.is_draft : m.fit?.level === filter))
    .filter((m) => !q || [m.id, m.display_name, m.repo, m.quant, m.arch].join(" ").toLowerCase().includes(q))
    .sort((a, b) => LIBRARY_SORTS[sort](a, b) || LIBRARY_SORTS.name(a, b));
  if (!rows.length) return show(false, "没有匹配的模型");
  show(true);
  // Redrawing replaces the buttons, so the one that had the focus gets it back.
  const { act, id } = list.contains(document.activeElement) ? document.activeElement.dataset : {};
  setHtml(list, rows.map(libraryRow).join(""));
  if (act && !list.contains(document.activeElement)) {
    [...list.querySelectorAll(`[data-act="${act}"]`)].find((b) => b.dataset.id === id)?.focus({ preventScroll: true });
  }
}

async function libraryAction(event) {
  const b = event.target.closest("button[data-act]");
  if (!b) return;
  const { act, id } = b.dataset;
  if (act === "show") return showInModels(id);
  if (act === "tune") return openDrawer(id, "params").catch(() => { $("#d-close").click(); toast("模型已不可用，请重新检测。"); });
  try {
    await api(`/lmm/models/${encodeURIComponent(id)}/reveal`, { body: {} });
  } catch (e) {
    toast(e.code === "file_missing" ? "找不到模型文件，请检查外接磁盘，然后重新检测。" : "没能打开文件夹。", 5000);
  }
}

// Opens the models page at one card. A search that would hide the card is cleared.
function showInModels(id) {
  const card = () => [...document.querySelectorAll("#models [data-id]")].find((el) => el.dataset.id === id)?.closest(".model");
  location.hash = "#models";
  route();
  renderModels();
  if (!card()) {
    $("#search").value = "";
    renderModels();
  }
  card()?.scrollIntoView?.({ block: "center" });
  card()?.querySelector("button, a")?.focus({ preventScroll: true });
}

// Called after each refresh of the status and the model list: states and engine names come from there.
function syncLibrary() {
  if (libraryView.data && libraryShown()) drawLibrary();
}

// Events that change what the library says. Off screen they only mark it as old.
const LIBRARY_ON = new Set([
  "models_changed", "settings_changed", "profile_changed", "strays_changed", "resync", "stream_open",
  "model_loading", "model_ready", "model_failed", "model_unloaded",
]);
function refreshLibrary() {
  libraryView.stale = true;
  clearTimeout(refreshLibrary.timer);
  refreshLibrary.timer = setTimeout(() => { if (libraryView.stale && libraryShown()) loadLibrary(); }, 150);
}
onEvent((e) => { if (LIBRARY_ON.has(e.code)) refreshLibrary(); });
document.addEventListener("visibilitychange", () => { if (libraryView.stale && libraryShown()) loadLibrary(); });
$("#search").addEventListener("input", syncLibrary);
