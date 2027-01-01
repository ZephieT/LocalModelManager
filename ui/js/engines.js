"use strict";
// The engines view and the add-engine wizard.
// Part of the built-in UI: index.html loads these files in order and they share one global scope.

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
const PAIR_STEP_NAMES = ["选类型", "填写并配对", "完成"];
const PAIR_ERRORS = {
  own_address: "这是本机自己的地址。请填写另一台电脑的地址。",
  invalid_name: "这个名称不能用，请换一个。",
  invalid_address: "地址格式不对。可以填 192.168.1.5 这样的地址，也可以填对方配对窗口里显示的完整地址。",
  invalid_code: "配对码是 8 位数字，请核对后重新输入。",
  unreachable: "连不上对方。请确认对方已开启共享，两台电脑在同一个网络里，地址没有写错，并检查对方的防火墙。",
  no_answer: "配对到一半断开了。如果对方窗口显示已配对，请在对方电脑上撤销这台设备，再重新配对。",
  refused: "对方不接受从这个网络来的连接。请换用对方配对窗口里的另一个地址。",
  unsupported: "这个地址上没有支持配对码的 Local Model Manager。请核对地址。如果对方版本较旧，请先更新，或改用密钥连接。",
  rejected: "配对码不对、已过期或已经用过。请核对对方窗口里的配对码，需要时重新生成一个。",
  unavailable: "对方没能添加这台设备。请在对方电脑上看一下提示，再重新生成配对码。",
  not_writable: "本机现在不能保存连接。请到「本机状态」检查配置文件和目录权限，配对码还没有用掉。",
  save_failed: "本机没能保存这个连接。请检查配置目录权限，在对方电脑上撤销刚添加的设备，再重新配对。",
};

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
    [/more than the memory budget/, "已加载的模型和其他程序占用后，剩下的内存预算不够，没有试启动。可以先卸载其他模型再试。"],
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
  card.className = "engine-row";
  const port = url && new URL(url).port;
  let hint = "可添加为本机引擎";
  if (url) {
    const source = program.cli_only ? "仅发现命令行工具" : "已找到程序";
    const summary = serviceLabels[state] || "未探测";
    if (configured) hint = `${source}，默认地址已配置，${summary}`;
    else if (state === "online") hint = `${source}，默认端口 ${port} 检测到兼容服务`;
    else hint = `${source}，默认端口 ${port} ${summary}`;
  }
  card.innerHTML = `<span class="dot ${state === "online" ? "ready" : ""}"></span><div class="engine-main">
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
  action.type = "button";
  action.setAttribute("aria-label", `${action.textContent} ${program.name}`);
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
    ? `${s.lmm_catalog ? `<button class="btn small" data-remote-edit="${esc(s.name)}" data-url="${esc(s.base_url)}" aria-label="重新连接 ${esc(s.name)}">重新连接</button>` : ""}
       <button class="btn small danger" data-remote-del="${esc(s.name)}" aria-label="删除 ${esc(s.name)}">删除</button>`
    : `<span class="small muted">${s.source === "auto" ? "自动检测" : "配置文件"}</span>`;
  return `<div class="engine-row">
      <span class="dot ${online ? "ready" : "failed"}"></span>
      <div class="engine-main"><b>${esc(s.name)}</b> <span class="muted small mono">${esc(s.base_url)}</span>${s.has_key ? ' <span class="tag">有密钥</span>' : ""}
        <div class="small muted ellipsis">${esc(summary)}</div>
        ${s.lmm_catalog ? `<div class="small muted">${online ? "自动同步共享模型和推理档位" : s.service_status === "auth_required" ? "请重新连接并输入新的共享密钥" : "恢复连接后自动同步"}</div>` : ""}
        ${online && s.compatibility === "newer" ? `<div class="small warn-line" data-remote-newer>对方的管理器版本较新，部分新功能可能用不了。两边都更新到最新版效果最好。</div>` : ""}</div>
      <div class="row engine-acts">${source}</div></div>`;
}

// What the last check found: { at, rows: { engine id: row } }. Kept until the page is reloaded.
let engineUpdates = null;

// Why nothing was found out about an engine's newest version.
const ENGINE_UPDATE_ERRORS = {
  network: "连不上 GitHub，请检查网络或代理。",
  timeout: "GitHub 很久没有回应，请稍后再试。",
  rate_limited: "GitHub 限制了查询次数，请过一小时左右再试。",
  no_release: "项目没有发布过正式版本，或者仓库已经不在了。",
  http_error: "GitHub 拒绝了这次查询或暂时出错，请稍后再试。",
  bad_response: "收到的内容不对，可能被网络登录页或代理拦截了。",
  bad_repository: "描述文件里的仓库地址不对，应该写成 owner/repo。",
};

function engineUpdateHtml(row) {
  if (row.newer === false) return `<span class="muted">已是最新（${esc(row.installed)}）</span>`;
  const link = row.url ? `<a class="btn small" href="${esc(row.url)}" target="_blank" rel="noopener noreferrer">查看发布页</a>` : "";
  if (row.newer) return `<span>有新版本：已安装 ${esc(row.installed)}，最新 ${esc(row.latest)}</span>${link}`;
  if (row.code !== "not_comparable") return `<span class="muted">没查到：${esc(ENGINE_UPDATE_ERRORS[row.code] || "请稍后再试。")}</span>`;
  const mine = row.installed || row.version;
  return `<span class="muted">无法比较版本：${mine ? `已安装的是 ${esc(mine)}` : "没读到已安装的版本"}，项目最新的是 ${esc(row.latest)}</span>${link}`;
}

// Fills the line under each engine. A result is about one version: once the engine
// reports another, it is dropped.
function renderEngineUpdates() {
  document.querySelectorAll("#engines [data-eng-update]").forEach((line) => {
    const row = engineUpdates?.rows[line.dataset.engUpdate];
    const shown = !!row && (row.version || "") === line.dataset.version;
    line.classList.toggle("hidden", !shown);
    line.innerHTML = shown ? engineUpdateHtml(row) : "";
    const link = $("a", line);
    if (link) link.onclick = openReleasePage;
  });
}

$("#check-engines").onclick = async (event) => {
  const button = event.currentTarget;
  const result = $("#check-engines-result");
  button.disabled = true;
  result.textContent = "正在检查…";
  try {
    const { engines, checked_at_ms: at } = await api("/lmm/engines/check-updates", { body: {} });
    engineUpdates = { at, rows: Object.fromEntries(engines.map((e) => [e.id, e])) };
    const time = new Date(at).toLocaleTimeString("zh-CN", { hour: "2-digit", minute: "2-digit", hour12: false });
    result.textContent = `${time} 检查过。`
      + (engines.some((e) => e.newer) ? "用 Homebrew、pip 等工具安装的引擎，安装包可能比项目发布得晚，暂时升不到最新。" : "");
    renderEngineUpdates();
  } catch {
    result.textContent = "没有检查成功，请稍后再试。";
  } finally {
    button.disabled = false;
  }
};

async function renderEngines() {
  const [r, rem] = await Promise.all([api("/lmm/engines"), api("/lmm/remotes").catch(() => ({ servers: [] }))]);
  const rows = r.status.map((e) => {
    const user = e.manifest_source && e.manifest_source !== "builtin";
    const formats = (e.formats || []).map((f) => FORMAT_NAMES[f] || f);
    const apis = (e.api || []).map((a) => API_NAMES[a] || a);
    const info = [e.id, e.path, e.version, apis.join("、")].filter(Boolean).join("\n");
    const state = e.installed ? formats.join("、") : e.supported_here ? "未找到程序" : "本机不支持";
    return `<div class="engine-row">
      <span class="dot ${e.installed ? "ready" : ""}"></span>
      <div class="row engine-info" title="${esc(info)}">
        <b tabindex="0" title="${esc(info)}">${esc(e.name)}</b>
        <span class="muted">${esc(state)}</span>
        ${user ? '<span class="tag">自定义</span>' : ""}
        ${e.path ? `<span class="small muted mono ellipsis">${esc(e.path)}</span>` : ""}
      </div>
      <div class="row engine-acts">
        ${!user && e.supported_here ? `<button class="btn small" data-eng-path="${esc(e.id)}" aria-expanded="false" aria-label="设置路径 ${esc(e.name)}">设置路径</button>` : ""}
        <button class="btn small" data-eng-edit="${esc(e.id)}" aria-label="${user ? "修改" : "自定义"} ${esc(e.name)}">${user ? "修改" : "自定义"}</button>
        ${user ? `<button class="btn small danger" data-eng-del="${esc(e.id)}" aria-label="删除 ${esc(e.name)}">删除</button>` : ""}
      </div>
      <div class="row small engine-update hidden" data-eng-update="${esc(e.id)}" data-version="${esc(e.version || "")}"></div></div>`;
  }).join("");
  // "Add" is in the bar at the top, for when the engine itself is gone.
  keepFocus($("#engines"), () => { $("#engines").innerHTML = `<div class="card rows">${rows || `<p class="muted">暂无引擎</p>`}</div>`; }, () => $("#add-engine"));
  $("#engine-updates").classList.toggle("hidden", !(r.installed || []).some((e) => e.releases));
  renderEngineUpdates();
  const servers = rem.servers || [];
  const programs = r.discovered || [];
  const list = $("#discovered");
  keepFocus(list, () => {
    list.innerHTML = programs.length ? '<h3 aria-level="2">本机发现的其他程序</h3>' : "";
    const card = document.createElement("div");
    card.className = "card rows";
    card.append(...programs.map((program) => renderProgram(program, servers)));
    if (programs.length) list.append(card);
  }, () => $("#add-engine"));
  renderRemotes(rem);
}

function renderRemotes({ servers = [], found = [] }) {
  const urls = new Set(servers.map(s => s.base_url.replace(/\/$/, "")));
  const detected = found.filter(s => !urls.has(s.base_url));
  const connections = servers.concat(detected.map(s => ({ ...s, name: s.kind, source: "auto", service_status: "online" })));
  const panel = $("#remotes");
  const html = connections.length
    ? connections.map(renderConnection).join("")
    : `<p class="muted">暂无连接。想用别的电脑或程序提供的模型，点「添加引擎」，选「外部服务」。</p>`;
  setHtml(panel, `<div class="card rows">${html}</div>`, () => $("#add-engine"));
  panel.hasPeers = servers.some(s => s.lmm_catalog);
}

setInterval(async () => {
  if (document.hidden || location.hash !== "#engines" || !$("#remotes")?.hasPeers || wz) return;
  try {
    renderRemotes(await api("/lmm/remotes"));
  } catch { /* The main status poll reports gateway disconnections. */ }
}, 10000);

async function showProgramPath(button) {
  const row = button.closest(".engine-row");
  const existing = $(".program-path", row);
  if (existing) {
    existing.remove();
    button.setAttribute("aria-expanded", "false");
    return;
  }
  const id = button.dataset.engPath;
  const endpoint = "/lmm/engines/" + encodeURIComponent(id);
  const info = await api(endpoint + "/manifest");
  const program = info.manifest.executable;
  const form = document.createElement("form");
  form.className = "program-path";
  form.innerHTML = `<div class="row">
    <input class="field mono" aria-label="程序路径" aria-describedby="path-error path-note" placeholder="输入 ${esc(program)} 的完整路径" value="${esc(info.program_path || "")}">
    ${window.__TAURI__?.core ? '<button class="btn small" type="button">选择程序…</button>' : ""}
    <button class="btn small primary" type="submit">保存路径</button></div>
    <p class="small muted" id="path-note">仅选择可信的 ${esc(program)} 程序。保存时会运行程序检测版本。留空可恢复默认查找方式。</p>
    <div class="small fail" id="path-error" role="alert"></div>`;
  // One form at a time, so its ids stay unique.
  document.querySelectorAll("form.program-path").forEach((other) => {
    $("[data-eng-path]", other.closest(".engine-row"))?.setAttribute("aria-expanded", "false");
    other.remove();
  });
  row.append(form);
  button.setAttribute("aria-expanded", "true");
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
    input.removeAttribute("aria-invalid");
    try {
      await api(endpoint + "/path", { method: "PUT", body: { path: input.value.trim() } });
      await Promise.all([renderEngines(), tick()]);
      toast("路径设置已保存，已重新检测引擎和模型。");
    } catch (e) {
      warning.textContent = e.message === "unexpected engine program"
        ? `请填写 ${program} 程序的完整路径。其他程序请用「添加引擎」。`
        : loadHint(e.message) || "保存失败，请到「本机状态」检查配置和写入权限。";
      input.setAttribute("aria-invalid", "true");
      input.focus();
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
    catch { toastError("无法读取引擎设置，请重新检测。"); }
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
    catch (err) { toastError(/running a model/.test(err.message) ? "这个引擎正在运行模型，先卸载再删除。" : err.message, 5000); }
    renderEngines(); refreshModels();
  }
  if (t.dataset.remoteDel) {
    const name = t.dataset.remoteDel;
    if (!(await ask(`不再接入 ${name}？它的模型会从列表里消失，服务本身不受影响。`, [{ label: "删除", value: true, danger: true }]))) return;
    try { await api(`/lmm/remotes/${encodeURIComponent(name)}`, { method: "DELETE", body: {} }); toast("已删除"); }
    catch (err) { toastError(err.message, 5000); }
    renderEngines(); refreshModels();
  }
});

// Escape leaves a test start running, as before; its own buttons end it.
const showWizard = () => openDialog($("#wizard"), { close: () => { if (wz?.test?.status !== "running") closeWizard(); } });

async function openWizard(program = null) {
  wz = { step: 1, presets: [], preset: null, manifest: null, toml: "", tomlDirty: false, program: "", idTouched: false,
    notices: [], found: null, model: "", test: null, editId: null, remote: { name: "", base_url: "", api_key: "", result: null, mode: "key", code: "" } };
  wzRender();
  showWizard();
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
  } catch (e) { wizard.error = e.message; say(e.message, true); }
  wzRender();
}

async function editEngine(id) {
  try {
    const info = await api(`/lmm/engines/${encodeURIComponent(id)}/manifest`);
    wz = { step: 2, presets: [], preset: { id: "edit", kind: "engine", name: info.manifest.name }, manifest: info.manifest, toml: info.toml,
      tomlDirty: false, program: info.program_path || "", idTouched: true, notices: [], found: null, model: "", test: null,
      editId: info.user_file ? id : null, builtin: !info.user_file, inUse: info.in_use, remote: {} };
    wzRender();
    showWizard();
    wzCompose();
  } catch (e) { toastError(e.message, 5000); }
}

function closeWizard() {
  closeDialog($("#wizard"));
  if (wz?.poll) wz.cancelled = true;
  // The box is only hidden, so take the pairing code out of it.
  $('#wizard-box [data-r="code"]')?.remove();
  wz = null;
}

function wzSteps() {
  const names = wz.preset?.kind !== "remote" ? STEP_NAMES : wz.remote.mode === "code" ? PAIR_STEP_NAMES : REMOTE_STEP_NAMES;
  return `<ol class="wz-steps" aria-hidden="true">${names.map((n, i) => `<li class="${i + 1 === wz.step ? "on" : i + 1 < wz.step ? "done" : ""}"><span>${i + 1 < wz.step ? "✓" : i + 1}</span>${n}</li>`).join("")}</ol>
    <h3 class="sr-only" id="wz-now" tabindex="-1">第 ${wz.step} 步，共 ${names.length} 步：${names[wz.step - 1]}</h3>`;
}

function wzRender() {
  if (!wz) return;
  const place = `${wz.step} ${!!wz.saved}`;
  const moved = wz.place !== undefined && wz.place !== place;
  wz.place = place;
  const title = wz.editId || wz.builtin ? `修改引擎：${esc(wz.manifest?.name || "")}` : "添加引擎";
  let body = "";
  if (wz.step === 1) body = wzStep1();
  else if (wz.preset?.kind === "remote") body = wz.step === 2 ? wzRemoteForm() : wz.step === 3 && !wz.saved ? wzRemoteTest() : wzRemoteSave();
  else body = wz.step === 2 ? wzStep2() : wz.step === 3 ? wzStep3() : wzStep4();
  const box = $("#wizard-box");
  const html = `<header class="wz-head"><h2 id="wz-title">${title}</h2><button type="button" class="btn ghost" data-wz="close">关闭</button></header>
    ${wzSteps()}<div class="wz-body">${body}</div>`;
  // The buttons, and why they can't be used, stay in view while a long form scrolls.
  const draw = () => { box.innerHTML = html; box.append(...box.querySelectorAll(".wz-body > :is(.wz-error, .wz-foot)")); };
  if (moved) {
    draw();
    $("#wz-now").focus();
  } else {
    const top = $(".wz-body", box)?.scrollTop;
    keepFocus(box, draw, () => box);
    if (top) $(".wz-body", box).scrollTop = top;
  }
  wzBind();
}

function wzStep1() {
  if (wz.error) return `<p class="bad">${esc(wz.error)}</p>`;
  if (!wz.presets.length) return `<p class="muted">正在读取…</p>`;
  return `<div class="preset-grid">${wz.presets.map((p) => {
    return `<button class="preset inset ${p.supported_here ? "" : "dim"}" data-preset="${esc(p.id)}"${p.install_hint ? ` title="${esc(p.install_hint)}"` : ""}>
      <b>${esc(p.kind === "remote" ? "外部服务" : p.name)}${p.supported_here ? "" : ' <span class="tag">本机不支持</span>'}</b>
      ${p.description ? `<span class="small muted">${esc(p.description)}</span>` : ""}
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
      <label>名称<input class="field" data-f="name" value="${esc(m.name)}" ${dis}></label>
      <label title="仅限小写字母、数字和横线">ID<input class="field mono" data-f="id" value="${esc(m.id)}" ${dis} ${wz.builtin ? "readonly title='修改自带引擎时 ID 不变'" : "title='仅限小写字母、数字和横线'"}></label>
      <label class="wide">程序<span class="row nowrap"><input class="field mono" style="flex:1" data-f="program" aria-label="程序" value="${esc(wz.program)}" placeholder="${wz.found ? esc(wz.found) : "自动查找 " + esc(m.executable)}">
        ${window.__TAURI__?.core ? `<button class="btn small" type="button" data-wz="pick" aria-label="选择… 引擎程序">选择…</button>` : ""}</span></label>
      <label class="wide" title="未指定路径时按名称查找">程序名<input class="field mono" data-f="executable" title="未指定路径时按名称查找" value="${esc(m.executable)}" ${dis}></label>
      <div class="wide"><div class="lbl" id="wz-formats">模型格式</div><div class="row" role="group" aria-labelledby="wz-formats">${fmts.map((f) => `<label class="chk"><input type="checkbox" data-fmt="${f}" ${m.formats.includes(f) ? "checked" : ""} ${dis}>${FORMAT_NAMES[f]}</label>`).join("")}</div></div>
      <label class="wide">启动参数<input class="field mono" data-f="args" aria-label="启动参数" value="${esc(joinArgs(m.args))}" ${dis}>
        <span class="row chips">${PLACEHOLDERS.map(([p, d]) => `<button type="button" class="chip" data-ph="${esc(p)}" title="${esc(d)}" aria-label="插入 ${esc(p)}" ${dis}>${esc(p)}</button>`).join("")}</span></label>
      <label title="程序就绪时应返回 HTTP 200">健康检查路径<input class="field mono" data-f="health_path" title="程序就绪时应返回 HTTP 200" value="${esc(m.health_path)}" ${dis}></label>
      <div><div class="lbl" id="wz-apis">接口</div><div class="row" role="group" aria-labelledby="wz-apis">${apis.map((a) => `<label class="chk"><input type="checkbox" data-api="${a}" ${m.api.includes(a) ? "checked" : ""} ${dis}>${API_NAMES[a]}</label>`).join("")}</div></div>
    </div>
    ${wzNotices()}
    <details class="wz-adv" ${wz.tomlDirty ? "open" : ""}><summary title="格式见 docs/ENGINES.md">引擎描述文件（TOML）</summary>
      <textarea class="field mono" id="wz-toml" aria-label="引擎描述文件（TOML）" aria-describedby="wz-toml-msg" rows="14" spellcheck="false">${esc(wz.toml)}</textarea>
      <div class="row"><button class="btn small" data-wz="check-toml">检查</button><span id="wz-toml-msg" class="small muted" role="status"></span></div></details>
    ${wz.composeError ? `<p class="bad small wz-error">${esc(engineErrorText(wz.composeError))} <span class="muted">${esc(wz.composeError)}</span></p>` : ""}
    <footer class="wz-foot">${wz.editId || wz.builtin ? "" : `<button class="btn" data-wz="back">上一步</button>`}<span style="flex:1"></span>
      <button class="btn primary" data-wz="next" ${wz.composeError ? "disabled" : ""}>下一步</button></footer>`;
}

function wzModels() {
  const fm = wz.manifest.formats || [];
  return models.filter((m) => !m.is_draft && fm.includes(m.format));
}

function wzStep3() {
  const list = wzModels();
  const t = wz.test;
  let result = "";
  if (t?.status === "running") result = `<div class="wz-progress inset"><div class="spinner"></div><div>${(t.progress || []).slice(-6).map((l) => `<div class="small mono">${esc(logText(l))}</div>`).join("")}</div></div>`;
  else if (t?.status === "done") {
    const r = t.result || {};
    result = `<div class="wz-result ok inset"><b>${r.model_id ? "试启动成功，进程已停止" : "程序检查通过"}</b>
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
    result = `<div class="wz-result bad-box inset"><b>${esc(engineErrorText(first))}</b><div class="small muted mono">${esc(first)}</div>
      ${rest.length ? `<pre class="fail-log" tabindex="0" role="group" aria-label="引擎输出">${esc(rest.join("\n\n"))}</pre>` : ""}</div>`;
  }
  return `<div class="row"><select class="field" id="wz-model" aria-label="试启动用的模型" style="flex:1;min-width:220px">
      <option value="">只检查程序，不加载模型</option>
      ${list.map((m) => `<option value="${esc(m.id)}" ${m.id === wz.model ? "selected" : ""}>${esc(m.display_name || m.id)}（${gb(m.size_bytes)}）</option>`).join("")}
    </select><button class="btn ${t?.status === "done" ? "" : "primary"}" data-wz="test" ${t?.status === "running" ? "disabled" : ""}>${t ? "再试一次" : "开始试启动"}</button></div>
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
    return `<div class="wz-result ok inset"><b>已保存</b>
      ${e?.installed ? `<p class="mono" title="${esc(e.version)}">${esc(e.path)}</p>` : '<p class="warn-line">未找到程序，请指定路径。</p>'}</div>
      <footer class="wz-foot"><span style="flex:1"></span><button class="btn primary" data-wz="close">完成</button></footer>`;
  }
  return `<div class="inset wz-summary"><dl class="kv small">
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

// Codes are shown as "1234 5678"; people may type spaces, hyphens or full-width digits.
const pairCode = (r) => (r.code || "").normalize("NFKC").replace(/[\s-]/g, "");
const wzRemoteReady = (r) => !!r.name.trim() && !!r.base_url.trim() && (r.mode !== "code" || (/^\d{8}$/.test(pairCode(r)) && !r.pairing));

function wzRemoteModes() {
  const r = wz.remote;
  return `<div class="wide"><div class="seg inset wz-modes" role="radiogroup" aria-label="连接方式">
      ${[["key", "用密钥连接"], ["code", "用配对码连接"]].map(([mode, label]) => `<button type="button" role="radio" data-mode="${mode}"
        class="${r.mode === mode ? "on" : ""}" aria-checked="${r.mode === mode}" ${r.pairing ? "disabled" : ""}>${label}</button>`).join("")}</div></div>`;
}

function wzPairForm() {
  const r = wz.remote, off = r.pairing ? "disabled" : "";
  const wrong = (field) => (r.pairError && r.wrongField === field ? 'aria-invalid="true" aria-describedby="pair-error"' : "");
  return `<div class="wz-form">
      ${wzRemoteModes()}
      <p class="wide small muted">对方也要运行 Local Model Manager。请在那台电脑的「连接客户端」里开启家庭局域网共享，点「添加设备 → 生成配对码」，再把窗口里的地址和配对码填到这里。</p>
      <label title="模型名将附加 @名称">名称<input class="field" data-r="name" title="模型名将附加 @名称" value="${esc(r.name)}" placeholder="例如 书房电脑" ${off}></label>
      <label class="wide">对方地址<input class="field mono" data-r="base_url" value="${esc(r.base_url)}" ${wrong("base_url")} placeholder="例如 192.168.1.5 或 Tailscale 地址" autocapitalize="off" spellcheck="false" ${off}></label>
      <label class="wide">配对码<input class="field mono" data-r="code" value="${esc(r.code)}" ${wrong("code")} placeholder="8 位数字" inputmode="numeric" autocomplete="off" ${off}></label>
    </div>
    ${r.pairError ? `<p class="bad small" role="alert" id="pair-error">${esc(r.pairError)}</p>` : ""}
    <footer class="wz-foot"><button class="btn" data-wz="back" ${off}>上一步</button><span style="flex:1"></span>
      <button class="btn primary" data-wz="next" ${wzRemoteReady(r) ? "" : "disabled"}>${r.pairing ? "正在配对…" : "配对并连接"}</button></footer>`;
}

function wzRemoteForm() {
  const r = wz.remote;
  if (r.mode === "code") return wzPairForm();
  return `<div class="wz-form">
      ${wzRemoteModes()}
      <p class="wide small muted">连接另一台 Local Model Manager 时，请填写家庭局域网中的 OpenAI 地址和访问密钥，或改选「用配对码连接」。</p>
      <label title="模型名将附加 @名称">名称<input class="field" data-r="name" title="模型名将附加 @名称" value="${esc(r.name)}" placeholder="例如 Ollama"></label>
      <label class="wide">地址<input class="field mono" data-r="base_url" aria-label="地址" value="${esc(r.base_url)}" placeholder="输入服务地址，例如 http://localhost:8080/v1">
        <span class="row chips">${(wz.preset.examples || []).map((x) => `<button type="button" class="chip" data-example="${esc(x.base_url)}" data-ename="${esc(x.name)}">${esc(x.name)}</button>`).join("")}</span></label>
      <label class="wide">API 密钥<input class="field mono" type="password" data-r="api_key" value="${esc(r.api_key)}" placeholder="可选" autocomplete="off"></label>
    </div>
    <footer class="wz-foot"><button class="btn" data-wz="back">上一步</button><span style="flex:1"></span>
      <button class="btn primary" data-wz="next" ${r.name.trim() && r.base_url.trim() ? "" : "disabled"}>测试连接</button></footer>`;
}

function wzRemoteTest() {
  const r = wz.remote, res = r.result;
  let box = `<div class="wz-progress inset"><div class="spinner"></div><div class="small">正在连接 ${esc(r.base_url)}…</div></div>`;
  if (res?.ok) box = `<div class="wz-result ok inset"><b>已连接，共 ${res.models.length} 个模型</b>
      ${res.lmm_catalog ? "<p>已识别 Local Model Manager。保存后自动同步共享模型、推理档位和上下文。可在「连接客户端」开启本机客户端的自动同步。</p>" : ""}
      <div class="small mono">${res.models.slice(0, 30).map(esc).join("<br>")}${res.models.length > 30 ? "<br>…" : ""}</div>
      <p class="small muted"><span class="mono">${esc(res.base_url)}</span></p></div>`;
  else if (res?.error) box = `<div class="wz-result bad-box inset"><b>${esc(engineErrorText(res.error))}</b><div class="small muted mono">${esc(res.error)}</div></div>`;
  return `${box}<footer class="wz-foot"><button class="btn" data-wz="back">上一步</button><button class="btn" data-wz="retest">再试一次</button><span style="flex:1"></span>
    <button class="btn primary" data-wz="next" ${res?.ok ? "" : "disabled"}>下一步</button></footer>`;
}

function wzRemoteSave() {
  const r = wz.remote;
  if (wz.saved) return `<div class="wz-result ok inset"><b>已接入 ${esc(r.name)}</b>
      ${r.mode === "code" ? `<p>${r.result?.models?.length ? `对方共享了 ${r.result.models.length} 个模型。模型列表、推理档位和上下文会自动同步。` : "模型列表还没有读到，稍后会自动同步。"}</p>` : ""}</div>
    <footer class="wz-foot"><span style="flex:1"></span><button class="btn primary" data-wz="close">完成</button></footer>`;
  return `<div class="inset wz-summary"><dl class="kv small"><dt>名称</dt><dd>${esc(r.name)}</dd><dt>地址</dt><dd class="mono">${esc(r.result?.base_url || r.base_url)}</dd>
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
  const before = wz.composeError;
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
    // The form is checked while typing, so the same mistake is spoken once.
    if (before !== e.message) say(engineErrorText(e.message), true);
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
    if (next) next.disabled = !wzRemoteReady(wz.remote);
  }));
  const modes = $(".wz-modes", box);
  if (modes) markChosen(modes, (b) => b.dataset.mode === wz.remote.mode);
  box.querySelectorAll("[data-mode]").forEach((el) => el.addEventListener("click", () => {
    wz.remote.mode = el.dataset.mode;
    wz.remote.pairError = null;
    wzRender();
    box.querySelector(`[data-mode="${wz.remote.mode}"]`).focus();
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
    } catch (e) { toastError(e.message || String(e)); }
    return;
  }
  if (a === "next") {
    if (wz.preset?.kind === "remote") {
      if (wz.remote.mode === "code") return wzRemotePair();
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
      const next = nextEvent((e) => e.job_id === job, eventStream.connected ? 5000 : 700);
      const j = await api(`/lmm/jobs/${job}`);
      if (wz !== keep) return;
      wz.test = j;
      if (wz.step === 3) wzRender();
      if (j.status !== "running") {
        const text = $("#wizard-box .wz-result b")?.textContent;
        if (text) say(text, j.status === "failed");
        break;
      }
      await next;
    }
  } catch (e) {
    if (wz !== keep) return;
    wz.test = { status: "failed", error: e.message };
    wzRender();
    say(engineErrorText(e.message), true);
  }
}

async function wzSave() {
  wz.saveError = null;
  try {
    const r = await api("/lmm/engines", { body: { toml: wz.toml, program_path: wz.program, replaces: wz.editId } });
    wz.saved = (r.status || []).find((e) => e.id === wz.manifest.id) || {};
    toast("已保存");
    refreshModels();
  } catch (e) { wz.saveError = `${engineErrorText(e.message)} ${e.message}`; say(wz.saveError, true); }
  wzRender();
}

async function wzRemoteProbe() {
  const r = wz.remote;
  r.result = null;
  wzRender();
  try { r.result = await api("/lmm/remotes/test", { body: { base_url: r.base_url.trim(), api_key: r.api_key || null } }); }
  catch (e) { r.result = { error: e.message }; }
  if (wz?.remote !== r) return;
  wzRender();
  const text = $("#wizard-box .wz-result b")?.textContent;
  if (text) say(text, !r.result.ok);
}

// The other manager answers a right code with a key of its own; the daemon keeps it and saves the connection.
async function wzRemotePair() {
  const keep = wz, r = wz.remote;
  if (!wzRemoteReady(r)) return;
  r.pairing = true;
  r.pairError = null;
  wzRender();
  try {
    r.result = await api("/lmm/remotes/pair", { body: { name: r.name.trim(), address: r.base_url.trim().normalize("NFKC"), code: pairCode(r) } });
    r.name = r.result.name || r.name.trim();
    r.code = "";
    keep.saved = true;
    keep.step = 3;
    toast(`已接入 ${r.name}`);
    refreshModels();
    if (wz !== keep) renderEngines();
  } catch (e) {
    r.pairError = PAIR_ERRORS[e.code] || "配对没成功，请稍后再试，或改用密钥连接。";
    r.wrongField = ["invalid_address", "own_address", "refused"].includes(e.code) ? "base_url" : "code";
    if (e.code === "rejected") r.code = "";
  }
  r.pairing = false;
  if (wz !== keep) {
    if (r.pairError) toastError(r.pairError, 6000);
    return;
  }
  wzRender();
  if (r.pairError) $(`#wizard-box [data-r="${r.wrongField}"]`).focus();
}

async function wzRemoteSaveNow() {
  const r = wz.remote;
  wz.saveError = null;
  try {
    await api("/lmm/remotes", { body: { name: r.name.trim(), base_url: r.result?.base_url || r.base_url.trim(), api_key: r.api_key || null } });
    wz.saved = true;
    toast(`已接入 ${r.name}`);
    refreshModels();
  } catch (e) { wz.saveError = e.message; say(engineErrorText(e.message), true); }
  wzRender();
}
