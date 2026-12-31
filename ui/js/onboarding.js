"use strict";
// The first-run guide: engine, models, a first answer, clients. It only uses what the other
// views use. The daemon marks a fresh install as "pending" (settings.json, ui.onboarding);
// finishing or skipping makes it "done". Installs from before the guide have no mark, so
// there it only opens from its button.
// Part of the built-in UI: index.html loads these files in order and they share one global scope.

const ONB_STEPS = ["推理引擎", "模型", "试一下", "连接客户端"];
const ONB_CLIENTS = [["open-webui", "Open WebUI"], ["opencode", "OpenCode"], ["cindy", "Cindy"]];
const ONB_PROMPT = "请用一句话介绍你自己。";
const ONB_MAX_MODELS = 5;

// The open guide, or null: { step, opener, seen, folders, fits, trial }.
let onb = null;
// It opens by itself at most once per page, so "later" means later.
let onbOffered = false;

const onbBox = $("#onboarding-box");
const onbPart = (name) => $(`[data-part="${name}"]`, onbBox);

// The step reached, so a guide left half-way goes on from there. Only a hint for this page:
// without it the guide starts from the beginning.
const ONB_STEP_KEY = "onboarding-step";
function saveOnbStep(step) {
  try {
    if (step) localStorage.setItem(ONB_STEP_KEY, String(step));
    else localStorage.removeItem(ONB_STEP_KEY);
  } catch {}
}

const onbEnginesReady = () => (status?.engines || []).filter((e) => e.installed);
const onbMainModels = () => models.filter((m) => !m.is_draft && !m.external);
const onbReady = (id) => models.find((m) => m.id === id)?.instance?.state === "ready";

function onbStepDone(step) {
  if (step === 1) return onbEnginesReady().length > 0;
  if (step === 2) return onbMainModels().length > 0;
  if (step === 3) return !!onb?.trial?.answered || onbMainModels().some((m) => !m.embedding && onbReady(m.id));
  return true;
}

// Chat models an installed engine can run from a local file, the likeliest to work first.
function onbCandidates() {
  const engines = new Set(onbEnginesReady().map((e) => e.id));
  const running = (m) => ["ready", "loading"].includes(m.instance?.state);
  const rank = (m) => (running(m) ? 0 : { fits: 1, uncertain: 3 }[onb.fits[m.id]?.level] ?? 2);
  return onbMainModels()
    // "remote" without a file is a name the engine would download by itself.
    .filter((m) => !m.embedding && !(m.format === "remote" && !m.gguf) && (m.engines || []).some((id) => engines.has(id)))
    // Among those that fit the largest is the most useful; otherwise a small one is the safer try.
    .sort((a, b) => rank(a) - rank(b) || (rank(a) <= 1 ? b.size_bytes - a.size_bytes : a.size_bytes - b.size_bytes) || a.id.localeCompare(b.id));
}

function onboardingRow() {
  if (status.config_issues?.length) return "";
  return `<dt>使用引导</dt><dd><button type="button" class="btn small" data-onboarding-open="">重新打开引导</button></dd>`;
}

// Called after every refresh of the status and the model list.
function syncOnboarding() {
  const broken = status.config_issues?.length > 0;
  if (onb) return broken ? closeOnboarding() : refreshOnboarding();
  if (onbOffered || broken || status.ui?.onboarding !== "pending") return;
  if (["#wizard", "#ask", "#drawer"].some((s) => !$(s).classList.contains("hidden"))) return;
  openOnboarding();
}

function openOnboarding() {
  if (onb || !status) return;
  if (status.config_issues?.length) return toast("配置文件需要修复，请先处理「本机状态」里的提示。");
  onbOffered = true;
  let step = 1;
  const reached = status.ui?.onboarding === "pending" ? Number(cachedPref(ONB_STEP_KEY)) : 0;
  onb = { step, opener: document.activeElement, seen: "", folders: null, fits: {}, trial: null };
  if (reached >= 1 && reached <= ONB_STEPS.length) {
    step = reached;
    while (step < ONB_STEPS.length && onbStepDone(step)) step += 1;
  }
  $("#onboarding").classList.remove("hidden");
  $(".app").toggleAttribute("inert", true);
  showOnbStep(step);
}

// Only closes: a pending guide comes back with the next page.
function closeOnboarding() {
  if (!onb) return;
  const { opener, trial } = onb;
  trial?.controller.abort();
  onb = null;
  $("#onboarding").classList.add("hidden");
  onbBox.removeAttribute("inert");
  onbBox.innerHTML = "";
  $(".app").removeAttribute("inert");
  const back = opener?.isConnected && opener !== document.body ? opener : $("nav a.on");
  back?.focus();
}

async function finishOnboarding(message) {
  closeOnboarding();
  saveOnbStep(null);
  if (message) toast(message, 5000);
  if (status.ui?.onboarding === "done") return;
  try {
    status = await api("/lmm/settings", { method: "PUT", body: { ui: { onboarding: "done" } } });
  } catch { toast("没能保存引导的状态，下次打开时它还会出现。请检查配置目录的写入权限。", 6000); }
}

function showOnbStep(step) {
  onb.step = step;
  onb.seen = "";
  const pending = status.ui?.onboarding === "pending";
  if (pending) saveOnbStep(step);
  const last = step === ONB_STEPS.length;
  onbBox.innerHTML = `<header class="wz-head"><h2 id="onb-title">首次使用引导</h2>
      <div class="row">${pending ? `<button type="button" class="btn ghost" data-onb="later" title="先关掉，下次打开应用时继续">稍后再说</button>
        <button type="button" class="btn ghost" data-onb="skip-all" title="以后不再自动出现">跳过引导</button>`
        : '<button type="button" class="btn ghost" data-onb="later">关闭</button>'}</div></header>
    <ol class="wz-steps" aria-hidden="true">${ONB_STEPS.map((name, i) => `<li class="${i + 1 === step ? "on" : i + 1 < step ? "done" : ""}"><span>${i + 1 < step ? "✓" : i + 1}</span>${name}</li>`).join("")}</ol>
    <h3 id="onb-step" class="onb-step" tabindex="-1">${ONB_STEPS[step - 1]} <span class="small muted">第 ${step} 步，共 ${ONB_STEPS.length} 步</span></h3>
    <div class="wz-body onb-body">${[onbEngineStep, onbModelStep, onbTryStep, onbClientStep][step - 1]()}</div>
    <footer class="wz-foot">${step > 1 ? '<button type="button" class="btn" data-onb="back">上一步</button>' : ""}<span class="spacer"></span>
      <button type="button" class="btn ${last ? "primary" : ""}" data-onb="${last ? "finish" : "next"}">${last ? "完成" : ""}</button></footer>`;
  const form = $("form", onbBox);
  if (form) form.onsubmit = (e) => { e.preventDefault(); onbAddFolder(); };
  if (step === 3 && onb.trial) onbPart("trial").append(onb.trial.panel);
  refreshOnboarding();
  $("#onb-step").focus();
}

// Redraws one part of a step only when it changed. A button that had the focus keeps it,
// or hands it to the footer when it is gone.
function onbDraw(name, html) {
  const el = onbPart(name);
  if (!el || el.snapshot === html) return;
  const active = document.activeElement;
  const held = el.contains(active) ? { ...active.dataset } : null;
  el.innerHTML = html;
  // Kept apart from innerHTML, which the browser may write differently.
  el.snapshot = html;
  if (!held) return;
  const same = [...el.querySelectorAll("button:not(:disabled)")].find((b) => b.dataset.onb === held.onb && b.dataset.id === held.id && b.dataset.engPath === held.engPath);
  (same || $(".wz-foot .btn:last-child", onbBox)).focus();
}

// Brings the open step in line with the newest status and model list. Forms are never redrawn.
function refreshOnboarding() {
  const { step } = onb;
  if (step < ONB_STEPS.length) {
    const next = $('[data-onb="next"]', onbBox);
    const done = onbStepDone(step);
    next.textContent = done ? "下一步" : "跳过这一步";
    next.classList.toggle("primary", done);
  }
  if (step === 1) drawOnbEngines();
  if (step === 2) drawOnbPlaces();
  if (step === 3) drawOnbCandidates();
  // The rest is read again only when models or engines changed.
  const seen = JSON.stringify([step, models.map((m) => [m.id, m.instance?.state]), onbEnginesReady().map((e) => e.id)]);
  if (seen === onb.seen) return;
  onb.seen = seen;
  if (step === 2) readOnbFolders();
  if (step === 3) readOnbFits();
  if (step === 4) drawOnbClients();
}

// Step 1: engines.

function onbEngineStep() {
  return `<div data-part="engines"></div>
    <div data-part="programs"></div>
    <div class="row onb-tools"><button type="button" class="btn small" data-onb="add-engine">添加引擎</button>
      <button type="button" class="btn small" data-onb="rescan">重新检测</button></div>`;
}

function drawOnbEngines() {
  const found = onbEnginesReady();
  const missing = (status.engines || []).filter((e) => !e.installed && e.supported_here);
  // The buttons with data-eng-* are handled in engines.js, like the ones on the engines view.
  const row = (e, action = "") => `<div class="glass-inset engine-row onb-row">
      <span class="dot ${e.installed ? "ready" : ""}"></span>
      <div class="onb-main"><b>${esc(e.name)}</b> <span class="small muted">${e.installed ? esc(e.version?.replace(/^version:?\s*/i, "版本 ") || "已安装") : "未找到程序"}</span>
        ${e.path ? `<div class="small muted mono ellipsis" title="${esc(e.path)}">${esc(e.path)}</div>` : ""}</div>${action}</div>`;
  onbDraw("engines", found.length
    ? `<p>已经检测到可以用的推理引擎，模型就由它来运行。</p>${found.map((e) => row(e)).join("")}`
    : `<p>推理引擎是真正运行模型的程序${missing.length ? `，比如 ${esc(missing.map((e) => e.name).join("、"))}` : ""}。管理器负责启动和停止它，但不自带引擎，也不会替你下载。</p>
      <p>这台电脑上还没有找到。如果已经装好，请指定程序的位置；刚装好的话，点「重新检测」。</p>
      ${missing.map((e) => row(e, e.manifest_source && e.manifest_source !== "builtin"
        ? `<button type="button" class="btn small" data-eng-edit="${esc(e.id)}">修改设置</button>`
        : `<button type="button" class="btn small" data-eng-path="${esc(e.id)}">指定程序路径</button>`)).join("")}`);
  const programs = found.length ? [] : status.discovered || [];
  const services = programs.filter((p) => p.base_url).map((p) => p.name);
  onbDraw("programs", `${programs.map((p, i) => (p.base_url ? "" : `<div class="glass-inset engine-row onb-row">
      <div class="onb-main"><b>${esc(p.name)}</b> <span class="small muted">可以添加为引擎</span>
        <div class="small muted mono ellipsis" title="${esc(p.path)}">${esc(p.path)}</div></div>
      <button type="button" class="btn small" data-onb="add-program" data-id="${i}">添加</button></div>`)).join("")}
    ${services.length ? `<p class="small muted">还发现了 ${esc(services.join("、"))}。它们自己管理模型，以后可以在「推理引擎」页接入。</p>` : ""}`);
}

// Step 2: model folders.

function onbModelStep() {
  return `<div data-part="places"><p class="muted">正在读取…</p></div>
    <form class="row onb-form">
      <input class="glass-input" name="path" placeholder="输入完整路径，例如 ~/模型" aria-label="模型目录路径" autocomplete="off" required>
      ${window.__TAURI__?.core ? '<button type="button" class="btn small" data-onb="pick">选择文件夹…</button>' : ""}
      <button type="submit" class="btn small">添加并扫描</button>
      <button type="button" class="btn small" data-onb="rescan">重新检测</button></form>
    <p class="small muted" data-part="folder-note" role="status">扫描 GGUF 文件和 MLX 模型文件夹，模型保留在原位置。</p>`;
}

function onbFolderNote(message, failed = false) {
  const note = onbPart("folder-note");
  if (!note) return;
  note.textContent = message;
  note.classList.toggle("fail", failed);
  note.classList.toggle("muted", !failed);
}

async function readOnbFolders() {
  const guide = onb;
  try {
    const { folders } = await api("/lmm/model-dirs");
    if (onb !== guide) return;
    guide.folders = folders;
    drawOnbPlaces();
  } catch { if (onb === guide) onbFolderNote("无法获取模型目录，请检查后台服务后重新检测。", true); }
}

function drawOnbPlaces() {
  if (!onb.folders) return;
  const count = onbMainModels().length;
  const drafts = models.filter((m) => m.is_draft).length;
  const places = onb.folders.filter((f) => f.state !== "missing" || ["app", "folder"].includes(f.source));
  const text = count
    ? `找到了 ${count} 个模型。模型放在别的地方也没关系，可以把那个文件夹加进来。`
    : drafts ? `只找到了 ${drafts} 个草稿模型，它们用来给主模型加速，不能单独使用。请再添加一个主模型所在的文件夹。`
    : "还没有找到模型。如果已经下载过，请添加存放它的文件夹。管理器不会替你下载模型。";
  onbDraw("places", `<p>${text}</p>${places.length
    ? `<div class="glass-inset onb-places">${places.map((f) => folderRow(f, false)).join("")}</div>` : ""}`);
}

async function onbAddFolder() {
  const guide = onb;
  const form = $("form", onbBox);
  const input = form.elements.path;
  const path = input.value.trim();
  if (!path || guide.adding) return;
  guide.adding = true;
  const buttons = form.querySelectorAll("button");
  buttons.forEach((b) => { b.disabled = true; });
  // Read-only instead of disabled keeps the focus in the field.
  input.readOnly = true;
  onbFolderNote("正在扫描模型目录…");
  const { data, failed, message } = await changeFolders("add", path);
  guide.adding = false;
  if (data) guide.folders = data.folders;
  if (onb === guide && form.isConnected) {
    buttons.forEach((b) => { b.disabled = false; });
    input.readOnly = false;
    if (!failed) input.value = "";
    onbFolderNote(message, failed);
    if (failed) input.focus();
  }
  if (location.hash === "#folders") refreshFolders();
  await tick();
}

// Step 3: load a model and ask it something.

function onbTryStep() {
  return `<div data-part="candidates"></div><div data-part="trial"></div>`;
}

// Whether each model is expected to fit in memory. Without an answer there are no labels.
async function readOnbFits() {
  const guide = onb;
  const library = await api("/lmm/library").catch(() => null);
  if (onb !== guide || !library) return;
  guide.fits = Object.fromEntries((library.models || []).filter((m) => m.fit).map((m) => [m.id, m.fit]));
  if (guide.step === 3) drawOnbCandidates();
}

function drawOnbCandidates() {
  const all = onbCandidates();
  const list = all.slice(0, ONB_MAX_MODELS);
  const running = !!onb.trial?.running;
  if (!list.length) {
    const chat = onbMainModels().some((m) => !m.embedding);
    onbDraw("candidates", `<p>${chat ? "模型有了，但还没有能运行它们的推理引擎。请回到第 1 步设置引擎。" : "还没有可以对话的模型。请回到第 2 步添加模型所在的文件夹。"}</p>
      <button type="button" class="btn small" data-onb="go" data-id="${chat ? 1 : 2}">${chat ? "设置推理引擎" : "添加模型"}</button>`);
    return;
  }
  const labelled = list.some((m) => onb.fits[m.id]);
  const label = (fit) => (fit?.level === "fits" ? '<span class="tag green" title="按现在的内存估算，可以加载">装得下</span>'
    : fit?.level === "uncertain" ? '<span class="tag" title="估算比较保守。可以试，加载前会再核对内存">不确定</span>' : "");
  onbDraw("candidates", `<p>选一个模型，管理器会加载它，再问它一句话。${labelled ? "装得下的排在前面。" : "第一次可以先选小一点的。"}</p>
    ${list.map((m) => {
      const fit = onb.fits[m.id];
      const specs = [m.quant, m.size_bytes && gb(m.size_bytes), fit?.needed_bytes && `大约需要 ${gb(fit.needed_bytes)} 内存`, STATE[m.instance?.state]].filter(Boolean);
      return `<div class="glass-inset onb-row" data-model="${esc(m.id)}">
        <div class="onb-main"><b>${esc(m.display_name || m.id)}</b> ${label(fit)}<div class="small muted">${esc(specs.join("，"))}</div></div>
        <button type="button" class="btn small" data-onb="try" data-id="${esc(m.id)}" aria-label="试一下 ${esc(m.display_name || m.id)}" ${running ? "disabled" : ""}>试一下</button></div>`;
    }).join("")}
    ${all.length > list.length ? `<p class="small muted">还有 ${all.length - list.length} 个模型，可以在「模型」页加载。</p>` : ""}`);
}

// Resolves once the model runs. Rejects with the engine's reason when it fails, or when `signal` aborts.
async function onbWaitReady(id, signal) {
  for (;;) {
    const next = nextEvent((e) => e.model_id === id || e.code === "resync", eventStream.connected ? 3000 : 700);
    await refreshModels();
    if (signal.aborted) throw new Error("aborted");
    const inst = models.find((m) => m.id === id)?.instance;
    if (inst?.state === "ready") return;
    if (!inst || inst.state === "failed") throw Object.assign(new Error("load failed"), { detail: inst?.detail || "" });
    await next;
  }
}

async function onbTry(id) {
  const guide = onb;
  if (guide.trial?.running) return;
  const name = models.find((m) => m.id === id)?.display_name || id;
  const panel = document.createElement("div");
  panel.className = "glass-inset panel onb-trial";
  panel.innerHTML = `<div class="row nowrap"><div class="spinner"></div><div class="onb-main" role="status"></div>
      <button type="button" class="btn small" data-onb="cancel-try">取消</button></div>
    <div data-try="failure"></div>
    <div data-try="chat" hidden><p class="small muted">${esc(ONB_PROMPT)}</p><div class="onb-answer"></div></div>`;
  const note = $("[role=status]", panel);
  const chat = $('[data-try="chat"]', panel);
  // The answer grows below the list of models, often out of sight.
  const show = () => panel.scrollIntoView?.({ block: "nearest" });
  const controller = new AbortController();
  const trial = (guide.trial = { id, panel, controller, running: true, loading: true, answered: false });
  onbPart("trial").replaceChildren(panel);
  $("button", panel).focus();
  drawOnbCandidates();
  note.textContent = `正在加载 ${name}。模型大的话要等一两分钟。`;
  try {
    const state = models.find((m) => m.id === id)?.instance?.state;
    if (state !== "ready" && state !== "loading") await loadModel(id);
    await onbWaitReady(id, controller.signal);
    trial.loading = false;
    note.textContent = "模型已经就绪，正在等它回答…";
    // Without this a thinking model can use up the short test answer before it says anything.
    const efforts = (await api(`/lmm/models/${encodeURIComponent(id)}`).catch(() => null))?.efforts || [];
    const { speed } = await runTestChat(id, {
      prompt: ONB_PROMPT, effort: efforts.includes("off") ? "off" : null, signal: controller.signal, output: $(".onb-answer", panel),
      onAnswer: () => { note.textContent = "正在回答…"; chat.hidden = false; show(); },
    });
    trial.answered = true;
    note.textContent = `${name} 可以用了。${speed}`;
    show();
  } catch (e) {
    if (controller.signal.aborted || e.message === "已取消加载") note.textContent = "已取消。可以换一个模型再试。";
    else {
      note.textContent = `${name} 没能${trial.loading ? "加载" : "回答"}，可以换一个模型再试。`;
      $('[data-try="failure"]', panel).innerHTML = e.detail === undefined
        ? `<div class="small fail">${esc(loadHint(e.message) || e.message)}</div>` : failText(id, e.detail);
    }
  } finally {
    trial.running = false;
    const cancel = $("button", panel);
    const focused = cancel === document.activeElement;
    $(".spinner", panel).remove();
    cancel.remove();
    if (onb === guide) {
      if (guide.step === 3) refreshOnboarding();
      if (focused) $('[data-onb="next"]', onbBox)?.focus();
    }
  }
}

// Stops the question, and the load if the model isn't running yet.
async function onbCancelTry() {
  const trial = onb.trial;
  if (!trial?.running) return;
  trial.controller.abort();
  if (!trial.loading) return;
  try { await unloadModel(trial.id); } catch { /* Not started yet, or already gone. */ }
  await tick();
}

// Step 4: clients.

function onbClientStep() {
  const { gateway } = status;
  return `<p>最后，让常用的软件用上这些模型。写入任何软件的配置之前都会先问你。</p>
    <div class="cards onb-clients">${ONB_CLIENTS.map(([id, name]) => `<div class="glass card client" data-client="${id}"><h3>${name}</h3><p class="muted">正在检查配置…</p></div>`).join("")}</div>
    <p class="small muted" data-part="no-clients" role="status"></p>
    <div class="glass-inset panel"><p>其他支持 OpenAI 接口的软件，填这个地址就能连接：</p>
      <div class="row"><code data-part="address">${esc(gateway.openai_base_url)}</code>
        <button type="button" class="btn small" data-onb="copy">复制</button></div>
      <p class="small muted">${gateway.auth_required ? "API 密钥填 config.toml 里设置的 api_key。" : "API 密钥可以留空。软件要求必填时，随便填几个字就行。"}</p></div>
    <p>到这里就可以用了。以后想再看一遍，到「本机状态」点「重新打开引导」。</p>`;
}

// The cards are the ones of the connect view, with the same confirmations. One that is in use
// (focus inside, details open, being saved) is left alone.
async function drawOnbClients() {
  const cards = [...onbBox.querySelectorAll("[data-client]")];
  const busy = (card) => card.contains(document.activeElement) || card.querySelector("details[open], button:disabled");
  await Promise.all(cards.filter((card) => !busy(card)).map((card) => renderClient(card)));
  const note = onbPart("no-clients");
  if (!note || !cards[0].isConnected) return;
  const absent = cards.filter((card) => card.clientData?.state === "not_detected");
  cards.forEach((card) => card.classList.toggle("hidden", absent.includes(card)));
  const names = absent.map((card) => ONB_CLIENTS.find(([id]) => id === card.dataset.client)[1]).join("、");
  note.textContent = names && `这台电脑上没有检测到 ${names}。以后装好了，可以在「连接客户端」页连接。`;
}

const ONB_ACTIONS = {
  later: closeOnboarding,
  "skip-all": () => finishOnboarding("已跳过引导。想看的时候，到「本机状态」点「重新打开引导」。"),
  finish: () => finishOnboarding(),
  back: () => showOnbStep(onb.step - 1),
  next: () => showOnbStep(onb.step + 1),
  go: (b) => showOnbStep(Number(b.dataset.id)),
  try: (b) => onbTry(b.dataset.id),
  "cancel-try": onbCancelTry,
  copy: () => copyAddress(onbPart("address").textContent),
  "add-engine": () => openWizard(),
  "add-program": (b) => openWizard(status.discovered[Number(b.dataset.id)]),
  rescan: async (b) => {
    b.disabled = true;
    onb.seen = "";
    await rescanAll();
    b.disabled = false;
    // Disabling took the focus from the button; it may be somewhere else by now.
    if (b.isConnected && document.activeElement === document.body) b.focus();
  },
  pick: async () => {
    try {
      const path = await pickPath(true, "选择模型目录");
      const input = $("form", onbBox)?.elements.path;
      if (path && input) { input.value = String(path); input.focus(); }
    } catch { onbFolderNote("无法打开选择窗口，请直接填写目录路径。", true); }
  },
};
onbBox.addEventListener("click", (e) => {
  const button = e.target.closest("[data-onb]");
  if (button && onb) ONB_ACTIONS[button.dataset.onb](button);
});
document.addEventListener("click", (e) => { if (e.target.closest("[data-onboarding-open]")) openOnboarding(); });

// The add-engine wizard and the confirmations open on top of the guide. Meanwhile the guide
// can't be reached with the keyboard, and the focus comes back to it afterwards.
const onbLayers = [$("#wizard"), $("#ask")];
const onbCovered = () => onbLayers.some((el) => !el.classList.contains("hidden"));
let onbFocus = null;
const onbLayerWatch = new MutationObserver(() => {
  if (!onb || onbCovered() === onbBox.hasAttribute("inert")) return;
  if (onbCovered()) {
    onbFocus = document.activeElement;
    onbBox.toggleAttribute("inert", true);
    const wizard = $("#wizard-box");
    wizard.tabIndex = -1;
    // Cancel is the last button of a confirmation: a stray Enter changes nothing.
    ($("#ask").classList.contains("hidden") ? wizard : $("#ask-buttons").lastElementChild)?.focus();
  } else {
    onbBox.removeAttribute("inert");
    (onbBox.contains(onbFocus) && !onbFocus.disabled ? onbFocus : $("#onb-step")).focus();
  }
});
onbLayers.forEach((el) => onbLayerWatch.observe(el, { attributes: true, attributeFilter: ["class"] }));

// In the capture phase, so it sees whether something was open on top before that closes on the
// same key. Escape while an input method is composing only cancels the composition.
document.addEventListener("keydown", (e) => {
  if (e.key === "Escape" && onb && !onbCovered() && !e.isComposing && e.keyCode !== 229) closeOnboarding();
}, true);
