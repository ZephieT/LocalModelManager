"use strict";
// The model list: routing, system memory, status and warnings, model cards, loading and unloading.
// Part of the built-in UI: index.html loads these files in order and they share one global scope.

const TITLES = { models: "模型", library: "模型库", folders: "模型目录", connect: "连接客户端", engines: "推理引擎", usage: "用量", system: "本机状态" };
let shownView = null;
function route() {
  const v = (location.hash || "#models").slice(1);
  const view = TITLES[v] ? v : "models";
  const moved = shownView !== null && shownView !== view;
  shownView = view;
  document.title = `${TITLES[view]} - 本地模型管理器`;
  document.querySelectorAll(".view").forEach((el) => el.classList.toggle("hidden", el.id !== "view-" + view));
  document.querySelectorAll("nav a").forEach((a) => {
    a.classList.toggle("on", a.dataset.view === view);
    if (a.dataset.view === view) a.setAttribute("aria-current", "page");
    else a.removeAttribute("aria-current");
  });
  $("#title").textContent = TITLES[view];
  $("#search").classList.toggle("hidden", view !== "models" && view !== "library");
  $("#add-engine").classList.toggle("hidden", view !== "engines");
  if (view === "connect") renderConnect();
  else $("#sharing")?.replaceChildren();
  if (view === "engines") renderEngines();
  if (view === "library") renderLibrary();
  if (view === "folders") refreshFolders();
  if (view === "usage") renderUsage();
  if (view === "system") renderSystem();
  // The heading says where one is now, and the view's controls come right after it.
  if (moved && !dialogs.length) $("#title").focus();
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
    $("#mem-meter").setAttribute("aria-valuenow", Math.round(percent));
    $("#mem-meter").setAttribute("aria-valuetext", `已用 ${usedGiB} GiB，共 ${totalGiB} GiB`);
  } catch {
    $("#mem-meter").setAttribute("aria-valuetext", "暂时无法读取");
    $("#mem-percent").textContent = "–";
    $("#mem-bar").style.width = "0%";
    $("#mem-text").textContent = "暂时无法读取";
  } finally {
    readingMemory = false;
  }
}

let lanNoticeSaved = false;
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
  if (m.other_programs?.length) lines.push(`其他程序的模型：${programsText(m.other_programs)}${m.other_programs_counted ? "，加载时会从预算里扣除" : ""}`);
  $(".mem").title = lines.join("\n");
  const available = $("#system-available");
  if (available) available.textContent = gb(m.available_bytes);
  const ws = status.warnings || [];
  if (status.config_issues?.length) ws.push({ message: "配置文件需要修复，共享和客户端同步已暂停。请到「本机状态」查看。" });
  syncUiPrefs(status.ui);
  if (status.legacy_bind && !status.ui?.lan_migrated && !lanNoticeSaved) {
    lanNoticeSaved = true;
    saveUiPrefs({ lan_migrated: true });
    // Shown once; a page from before 1.2 may already have shown it.
    const shown = cachedPref("lan-migrated");
    try { localStorage.setItem("lan-migrated", "1"); } catch {}
    if (!shown) toast("升级后仅允许本机访问。如需家庭设备连接，请在「连接客户端」开启家庭局域网共享。", 10000);
  }
  if (location.hash === "#system" && $("#recovery")?.dataset.issues !== JSON.stringify(status.config_issues)) renderSystem();
  $("#mem-bar").classList.toggle("low-memory", ws.some((w) => w.code === "system_memory_low"));
  $("#sys-warn").classList.toggle("hidden", ws.length === 0);
  sayWarnings(ws);
  setHtml($("#sys-warn"), ws.map((w) => `<div class="warn-line">${esc(warnText(w))}${w.code === "stray_engine" ? ` <button class="btn small danger" data-stray="${Number(w.pid)}" aria-label="停止进程 ${Number(w.pid)}">停止</button>` : ""}</div>`).join(""));
}

// Tells screen readers about a warning once, not each time its numbers change.
let saidWarnings = new Set();
function sayWarnings(ws) {
  const key = (w) => [w.code || w.message, w.model_id, w.pid].join(" ");
  for (const w of ws) if (!saidWarnings.has(key(w))) say(warnText(w));
  saidWarnings = new Set(ws.map(key));
}

// Loading takes a while and may end out of sight, so its end is spoken. The first-run guide
// tells about its own model.
onEvent((e) => {
  if (e.code !== "model_ready" && e.code !== "model_failed") return;
  const m = models.find((x) => x.id === e.model_id);
  if (onb?.trial?.running && onb.trial.id === e.model_id) return;
  const name = m?.display_name || e.model_id;
  if (e.code === "model_ready") say(`${name} 加载完成`);
  // One failure can come as two events: an error in the log, then the engine's exit.
  else if (m?.instance?.state !== "failed") say(`${name} ${e.reason === "load" ? "加载失败" : "运行中出错"}`, true);
});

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
    toastError(err.message, 6000);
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
  // "Load" becomes "Unload" and so on: then another button of the same card gets the focus, never one that stops the model.
  const owner = (b) => b.dataset.id || b.dataset.pin;
  setHtml($("#models"), list.map(modelCard).join(""), (old) => [...document.querySelectorAll("#models button:not(.danger)")].find((b) => owner(b) === owner(old)));
}

// Tells how many models a search or filter left, once the typing stops.
function sayMatches() {
  clearTimeout(sayMatches.timer);
  sayMatches.timer = setTimeout(() => {
    const n = [...document.querySelectorAll("#models > *, #library-list > *")].filter((el) => !el.closest(".hidden")).length;
    say(n ? `找到 ${n} 个模型` : "没有匹配的模型");
  }, 700);
}

function renderEmpty(panel, query) {
  if (query) {
    setHtml(panel, '<p class="empty">没有匹配的模型</p>');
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
      <a class="btn" href="#engines">${installed.length ? "管理引擎" : "设置推理引擎"}</a>
      <button type="button" class="btn" data-onboarding-open="">打开引导</button></div>
    <div class="welcome-engine">${installed.length
      ? `<i class="dot ready"></i>已检测到 ${esc(installed.join("、"))}`
      : discovered.length
        ? `发现 ${esc(discovered.join("、"))}，可在「推理引擎」中设置。`
        : "未检测到本机引擎。已有 llama-server 或 splash 时，请指定程序路径。"}
    </div>
  </div>`;
  setHtml(panel, html);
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

function modelCard(m) {
  const name = esc(m.display_name || m.id);
  const button = (act, label, look) => `<button type="button" class="btn ${look}" data-act="${act}" data-id="${esc(m.id)}" aria-label="${label} ${name}">${label}</button>`;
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
    btn = button("unload", "卸载", "danger");
  } else if (!inst || st === "failed") {
    btn = canRun
      ? button("load", inst ? "重试" : "加载", "primary")
      : '<a class="btn primary" href="#engines">设置引擎</a>';
    if (st === "failed") btn = button("unload", "清除", "ghost") + btn;
  }
  const live = inst && (inst.port || inst.beside || inst.active || inst.last_gen_tps != null)
    ? `<div class="model-activity">
        ${inst.beside && st !== "failed" ? '<span title="需要不到 1.5 GiB 的嵌入模型单独占一个位置，内存放得下时和聊天模型一起驻留">和聊天模型同时驻留</span>' : ""}
        ${inst.port ? `<span>端口 ${esc(inst.port)}</span>` : ""}
        ${inst.active ? `<span>${inst.active} 个请求进行中</span>` : ""}
        ${inst.last_gen_tps != null ? `<span>上次 ${fmtTps(inst.last_gen_tps)} tok/s</span>` : ""}
      </div>`
    : "";
  const err = (st === "failed" ? failText(m.id, inst.detail) : "")
    + (inst && st !== "failed" ? (inst.warnings || []).map((w) => `<div class="small warn-line">${esc(warnText(w))}</div>`).join("") : "");
  return `<div class="glass model" role="listitem">
    <h3 title="${esc(source)}">${name}</h3>
    <div class="model-specs">
      ${specs.map((value) => `<span>${esc(value)}</span>`).join("")}
      ${m.draft_candidates?.length ? "<span>草稿可用</span>" : ""}
      ${m.mmproj ? "<span>视觉</span>" : ""}
      ${m.embedding ? '<span title="把文字转成向量，给知识库检索用，不能聊天">嵌入</span>' : ""}
    </div>
    ${!inst && !canRun ? `<div class="small muted">未找到兼容引擎，请先设置程序路径。</div>` : ""}
    ${err}${live}${residencyLine(m)}
    <div class="row model-actions">${stateHtml}<span class="spacer"></span>
      ${inst ? button("monitor", "监控", "ghost") : ""}${m.external ? "" : button("open", "调参", "ghost")}${btn}</div>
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
  } catch (err) { toastError(err.message, 6000); }
  await tick();
  // The card is only drawn anew when it changed.
  b.disabled = false;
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
  const avail = gpu.available_bytes != null
    ? `当前可用约 ${gb(gpu.available_bytes)}${gpu.other_used_bytes ? `（其他程序已用 ${gb(gpu.other_used_bytes)}，参考预算 ${gb(gpu.adapter.budget_bytes)}）` : `（参考预算 ${gb(gpu.adapter.budget_bytes)}）`}`
    : `参考预算 ${gb(gpu.adapter.budget_bytes)}`;
  const layers = gpu.suggested_layers > 0 ? `将 GPU 层数调到 ${gpu.suggested_layers} 层或更少` : "将 GPU 层数设为 0，全部用 CPU 运行";
  const advice = gpu.suggested_cache_type === "q8_0"
    ? `建议先将 KV 缓存改为 q8_0 并开启 Flash Attention（可保留当前上下文且全部留在显存里）${gpu.suggested_ctx ? `，或将上下文调小到 ${fmtNum(gpu.suggested_ctx)}` : ""}。`
    : gpu.suggested_ctx
      ? `建议先将上下文调小到 ${fmtNum(gpu.suggested_ctx)}（可全部留在显存里，速度更快），或${layers}。`
      : `建议${layers}${gpu.suggested_layers > 0 ? "" : "，或者调小上下文、换用更小的量化版本"}。`;
  return `按 ${gpu.adapter.name} 估算，专用显存需要约 ${gb(gpu.estimated_bytes)}，${avail}。${advice}`;
}

async function loadModel(id, params, opts = {}) {
  if (status?.hardware?.gpu && !opts.force && !opts.make_room && !opts.replace_pinned) {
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
    if (err.type === "model_pinned" && !opts.replace_pinned) {
      if (await confirmReplacePinned(err.details)) return loadModel(id, params, { ...opts, replace_pinned: true });
      throw new Error("已取消加载");
    }
    if (err.type !== "not_enough_memory" || opts.force || opts.make_room) {
      const hint = loadHint(err.message);
      if (hint) throw new Error(hint);
      throw err;
    }
    const d = err.details;
    const head = `内存不够：${id} 需要约 ${gb(d.needed_bytes)}，现在已用 ${gb(d.in_use_bytes)}，上限 ${gb(d.budget_bytes)}。${d.other_programs?.length ? `\n\n${programsText(d.other_programs)}，已从上限里扣除。在那边卸载模型后再加载，就能用上这部分内存。` : ""}`;
    const force = { label: "仍然加载", value: "force", danger: true };
    const choice = d.would_unload.length
      ? await ask(`${head}\n\n可以先卸载 ${d.would_unload.join("、")} 再加载。仍然加载可能会用到交换空间，速度很慢。`,
          [{ label: "卸载后加载", value: "make_room", primary: true }, force])
      : d.reserved_bytes
      ? await ask(`${head}\n\n正在进行的调参或引擎测试占了 ${gb(d.reserved_bytes)}，等它结束或先取消它就能加载。仍然加载可能会用到交换空间，速度很慢。`, [force])
      : await ask(`${head}\n\n即使卸载其他模型也放不下，可以在调参页调小上下文长度。仍然加载可能会用到交换空间，速度很慢。`, [force]);
    if (choice === "make_room") return loadModel(id, params, { ...opts, make_room: true });
    if (choice === "force") return loadModel(id, params, { ...opts, force: true });
    throw new Error("已取消加载");
  }
}

$("#search").addEventListener("input", () => { renderModels(); sayMatches(); });
async function rescanAll() {
  try {
    await api("/lmm/rescan", { body: {} });
    await tick();
    if (location.hash === "#connect") renderConnect();
    if (location.hash === "#library") await loadLibrary();
    if (location.hash === "#folders") await refreshFolders();
    if (location.hash === "#engines") await renderEngines();
    toast("检测完成");
  }
  catch (e) { toastError(e.message); }
}
$("#rescan").addEventListener("click", async () => {
  $("#rescan").disabled = true;
  await rescanAll();
  $("#rescan").disabled = false;
});
