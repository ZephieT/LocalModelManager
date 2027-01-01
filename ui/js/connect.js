"use strict";
// The connect view: sharing, devices, Open WebUI, OpenCode and Cindy.
// Part of the built-in UI: index.html loads these files in order and they share one global scope.

function renderConnect() {
  if (!status) return;
  const g = status.gateway;
  $("#connect").innerHTML = `
    <div class="card setting"><label class="switch-row">
      <input type="checkbox" class="switch" id="autoload" aria-describedby="autoload-note" ${status.auto_load ? "checked" : ""}>
      列出所有模型，首次请求时自动加载</label>
      <p class="small muted" id="autoload-note">关闭后仅列出已加载的模型</p></div>
    <div class="card" id="sharing"></div>
    <div class="card client" id="open-webui"><h3>Open WebUI</h3><p class="muted">正在检查配置…</p></div>
    <div class="card client" id="opencode"><h3>OpenCode</h3><p class="muted">正在检查配置…</p></div>
    <div class="card client" id="cindy"><h3>Cindy</h3><p class="muted">正在检查配置…</p></div>
    <div class="card endpoints"><h3>本机接口地址</h3>
      <dl class="kv lines">
        <dt>OpenAI</dt><dd><code>${esc(g.openai_base_url)}</code></dd>
        <dt title="需引擎支持 /v1/messages">Anthropic<span class="sr-only">（需引擎支持 /v1/messages）</span></dt><dd><code>${esc(g.openai_base_url.replace(/\/v1$/, ""))}</code></dd>
        <dt title="/api/chat、/api/generate、/api/tags">Ollama</dt><dd><code>${esc(g.ollama_base_url)}</code></dd>
        <dt title="docs/API.md">管理接口</dt><dd><code>${esc(g.ollama_base_url)}/lmm/…</code></dd>
      </dl></div>`;
  refreshSharing();
  renderClient($("#open-webui"));
  renderClient($("#opencode"));
  renderClient($("#cindy"));
}

function accessError(status) {
  return ({
    400: "请检查请求参数和推理档位。",
    401: "请核对访问密钥。",
    404: "请核对模型 ID 和共享范围。",
    403: "模型正被别人使用、已钉住，或者在别的程序里运行，不能由这个请求卸载。",
    409: "当前模型正在回答别的请求，或者已钉住，暂时不能换模型。",
    503: "暂时不能回答：可能内存不够、引擎出错，或者正要重启安装更新。",
  })[status] || "请求失败，请查看引擎日志。";
}

async function refreshVisits() {
  const list = $("#lan-recent");
  if (!list || list.busy || document.hidden) return;
  list.busy = true;
  try {
    const rows = await api("/lmm/sharing/recent");
    if (!rows.length) {
      setHtml(list, "尚未收到请求。如果其他设备无法连接，请核对局域网地址和防火墙设置。");
      return;
    }
    setHtml(list, rows.map(r => {
      const result = { pending: "正在处理", running: "生成中", stopped: "已停止", done: r.inference ? "调用完成" : "查询成功" };
      const pairing = r.api === "Pairing" && { done: "配对成功", failed: r.status === 403 ? "配对码不对、已过期或已经用过" : "配对没有成功" }[r.result];
      const text = pairing || result[r.result] || `${r.status || ""} ${accessError(r.status)}`;
      return `<div class="row"><span>${clock(r.started_ms)}</span>
        <span>${r.device ? `${esc(r.device)} · ` : ""}${esc(r.address)} · ${r.api === "Pairing" ? "配对" : esc(r.api)}</span>
        ${r.model ? `<button class="btn small" data-model="${esc(r.model)}" data-tab="${r.result === "failed" ? "logs" : "monitor"}">${esc(r.model)} ${esc(r.effort || "")}</button>` : ""}
        <span class="${r.result === "failed" ? "warn-line" : "muted"}">${esc(text)}</span></div>`;
    }).join(""));
    list.onclick = e => {
      const b = e.target.closest("button");
      if (b) openDrawer(b.dataset.model, b.dataset.tab).catch(() => { $("#d-close").click(); toastError("模型已不可用。"); });
    };
  } catch { setHtml(list, "暂时无法读取访问记录。"); }
  finally { list.busy = false; }
}

const NETWORK_NAMES = { lan: "局域网", tailscale: "Tailscale", ipv6: "IPv6 局域网" };
// Shared addresses with the name of their network: [{ url, network }].
function sharedAddresses(state) {
  const network = url => NETWORK_NAMES[state?.listening?.find(l => l.url === url)?.network] || "";
  return (state?.addresses || []).map(url => ({ url, network: network(url) }));
}

// A <dialog> opened with showModal() keeps Tab, Escape and the page behind in order by itself.
// It needs its heading as the name, and as the place for the focus when its content is replaced.
function drawDialog(dialog, html) {
  dialog.innerHTML = html;
  const head = $("h3", dialog);
  head.id = "device-title";
  head.tabIndex = -1;
  dialog.setAttribute("aria-labelledby", head.id);
  if (dialog.open) head.focus();
}

// Shows a pairing code until the other computer uses it. The code appears only in this dialog,
// and closing the dialog while the code still works cancels it. Rejects if no code was made.
async function pairDevice(dialog, body) {
  const cancel = () => api("/lmm/sharing/pairing", { method: "DELETE", body: { id } }).catch(() => {});
  const { id, code, expires_in_secs: secs, tries_left: tries } = await api("/lmm/sharing/pairing", { body });
  if (!dialog.isConnected) return cancel();
  let waiting = true;
  let deadline = Date.now() + secs * 1000;
  const urls = sharedAddresses($("#sharing")?.sharing);
  drawDialog(dialog, `<h3>用配对码连接“${esc(body.name)}”</h3>
    <code class="pair-code">${esc(String(code).replace(/(\d{4})(?=\d)/g, "$1 "))}</code>
    <p class="small muted pair-left"><span data-left></span><span data-tries class="warn-line"></span></p>
    <p>在另一台电脑的「推理引擎 → 添加引擎 → 外部服务」里选「用配对码连接」，填写这台电脑的地址和上面的配对码。${urls.length > 1 ? "地址选一个对方能连上的就行。" : ""}</p>
    ${urls.map(a => `<div class="pair-address">${a.network ? `<span class="small muted">${a.network}</span>` : ""}<code>${esc(a.url)}</code></div>`).join("")
      || '<p class="warn-line">现在没有可用的网络地址，请先连接网络。</p>'}
    <p class="small muted">配对成功后这里会自动更新。关闭窗口会取消配对。</p>
    <div class="row dialog-foot"><button type="button" class="btn">取消</button></div>`);
  dialog.querySelector(".dialog-foot .btn").onclick = () => dialog.close();

  const showLeft = () => {
    const left = Math.max(0, Math.ceil((deadline - Date.now()) / 1000));
    dialog.querySelector("[data-left]").textContent = `剩余 ${Math.floor(left / 60)}:${String(left % 60).padStart(2, "0")}`;
  };
  const showTries = left => {
    dialog.querySelector("[data-tries]").textContent = left < tries ? `，配对码输错过，还能试 ${left} 次` : "";
  };
  showLeft();
  const countdown = setInterval(showLeft, 1000);
  let poll = null;
  const stop = () => {
    waiting = false;
    clearInterval(countdown);
    clearTimeout(poll);
  };
  dialog.addEventListener("close", () => { if (waiting) { stop(); cancel(); } }, { once: true });

  const finish = state => {
    stop();
    const [title, text] = {
      done: ["已配对", `“${body.name}”可以使用分配给它的模型了。`],
      expired: ["配对码已过期", "没有在有效时间内完成配对，请重新生成一个。"],
      failed: ["没能添加设备", "配对码是对的，但设备没有存下来。请检查名称是否和已有设备重复、设备是否已满 64 台，以及配置目录权限。"],
      blocked: ["配对码已作废", "输错的次数太多，这个配对码不能再用了，请重新生成一个。"],
    }[state] || ["配对已取消", "这个配对码不能再用了。可能是共享模型有变动、共享已关闭，或者在别处生成了新的配对码。"];
    drawDialog(dialog, `<h3>${title}</h3><p>${esc(text)}</p><p role="status" class="small warn-line"></p>
      <div class="row dialog-foot">
      <button type="button" class="btn ${state === "done" ? "primary" : "ghost"}">关闭</button>
      ${state === "done" ? "" : '<button type="button" class="btn primary" data-again>重新生成</button>'}</div>`);
    dialog.querySelector(".btn").onclick = () => dialog.close();
    const again = dialog.querySelector("[data-again]");
    if (again) again.onclick = async () => {
      again.disabled = true;
      try { await pairDevice(dialog, body); }
      catch {
        dialog.querySelector("[role=status]").textContent = "无法生成配对码。请关闭窗口，检查共享是否开启、设备名称和共享模型，再重新添加设备。";
        again.disabled = false;
      }
    };
  };
  const check = async () => {
    let state = "waiting";
    try {
      const { pairing } = await api("/lmm/sharing/pairing");
      if (!waiting) return;
      state = pairing?.id === id ? pairing.state : null;
      if (state === "waiting") {
        // Whole seconds: correct the countdown only when it is really off, so it never jumps back.
        const end = Date.now() + pairing.expires_in_secs * 1000;
        if (Math.abs(end - deadline) > 2000) deadline = end;
        showTries(pairing.tries_left);
      }
    } catch {
      if (!waiting) return;
      // The manager can't be reached: go by this page's own clock.
      if (Date.now() > deadline) state = "expired";
    }
    if (state !== "waiting") return finish(state);
    poll = setTimeout(check, 1500);
  };
  poll = setTimeout(check, 1500);
}

function editDevice(models, device) {
  const dialog = document.createElement("dialog");
  dialog.className = "device-dialog";
  drawDialog(dialog, `<form>
    <h3>${device ? "管理设备" : "添加设备"}</h3>
    <label class="device-name">设备名称 <input class="field" name="label" maxlength="48" required autofocus value="${esc(device?.name || "")}"></label>
    <h4 id="device-models">允许使用的模型</h4>
    <div class="inset device-models" role="group" aria-labelledby="device-models">${models.map(id => `<label class="switch-row"><input type="checkbox" name="model" value="${esc(id)}" ${device?.models.includes(id) ? "checked" : ""}>${esc(id)}</label>`).join("")}</div>
    ${device ? "" : '<p class="small muted">对方也运行 Local Model Manager 时用配对码，不用复制长密钥。其他客户端请用设备密钥。</p>'}
    <p role="status" class="small warn-line"></p>
    <div class="row dialog-foot"><button type="button" class="btn ghost">取消</button>
      ${device ? "" : '<button type="button" class="btn" data-key>生成设备密钥</button>'}
      <button type="submit" class="btn primary">${device ? "保存" : "生成配对码"}</button></div>
    </form>`);
  document.body.append(dialog);
  dialog.onclose = () => { dialog.remove(); refreshSharing(); };
  const form = dialog.querySelector("form");
  const submit = form.querySelector("[type=submit]");
  const cancel = form.querySelector("[type=button]");
  const byKey = form.querySelector("[data-key]");
  const notice = form.querySelector("[role=status]");
  const setBusy = busy => [submit, cancel, byKey].forEach(b => { if (b) b.disabled = busy; });
  cancel.onclick = () => dialog.close();
  dialog.oncancel = e => { if (submit.disabled && submit.isConnected) e.preventDefault(); };
  // Enter and the primary button save an edited device, or make a pairing code for a new one.
  form.onsubmit = e => {
    e.preventDefault();
    create(!device);
  };
  if (byKey) byKey.onclick = () => { if (form.reportValidity()) create(false); };
  const create = async pair => {
    const data = new FormData(form);
    const body = { name: data.get("label").trim(), models: data.getAll("model") };
    if (!body.name || !body.models.length) {
      notice.textContent = "请输入设备名称并勾选模型。";
      (body.name ? form.querySelector("[name=model]") : form.elements.label)?.focus();
      return;
    }
    setBusy(true);
    try {
      if (pair) return await pairDevice(dialog, body);
      const result = await api("/lmm/sharing/devices" + (device ? `/${encodeURIComponent(device.id)}` : ""), {
        method: device ? "PUT" : "POST", body,
      });
      if (device) return dialog.close();
      drawDialog(dialog, `<h3>设备密钥已生成</h3><p>密钥只显示这一次，请复制到设备的 API key 输入框。</p>
        <code>${esc(result.key)}</code><div class="row dialog-foot">
        <button class="btn ghost">关闭</button><button class="btn primary">复制密钥</button></div>`);
      dialog.querySelector(".ghost").onclick = () => dialog.close();
      const copy = dialog.querySelector(".primary");
      copy.onclick = async () => {
        try { await navigator.clipboard.writeText(result.key); copy.textContent = "已复制"; }
        catch { copy.textContent = "请手动复制密钥"; }
      };
    } catch {
      notice.textContent = "无法保存，请检查名称是否重复、共享范围和配置文件。";
      setBusy(false);
    }
  };
  dialog.showModal();
}

async function copyAddress(text) {
  try { await navigator.clipboard.writeText(text); toast("地址已复制"); }
  catch { toastError("无法使用剪贴板，请手动复制地址。"); }
}

async function refreshSharing() {
  const panel = $("#sharing");
  if (!panel || panel.busy || panel.saving || document.hidden || $("#view-connect").classList.contains("hidden")) return;
  panel.busy = true;
  const before = panel.snapshot;
  try {
    const state = await api("/lmm/sharing");
    // A save finished meanwhile: this answer may be older than what is shown.
    if (panel.snapshot !== before) return;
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

// Windows drops connections from other devices until its firewall allows this program, and
// tells nobody. `firewall` is null on other systems and "allowed" once devices get through.
function firewallNote({ enabled, firewall }) {
  if (!firewall || firewall === "allowed") return "";
  if (!enabled) {
    return `<p class="small" id="firewall-note">第一次开启时，Windows 会询问是否允许本程序访问网络。请选“专用网络”并点“允许”，否则其他设备连不上。</p>`;
  }
  return `<div class="small" id="firewall-note">
    <p class="${firewall === "not_allowed" ? "warn-line" : "muted"}">${firewall === "not_allowed"
      ? "Windows 防火墙还没有允许本程序，其他设备可能连不上。" : "如果其他设备连不上，请检查 Windows 防火墙。"}</p>
    <ol>
      <li>如果 Windows 正在询问是否允许访问网络，请选“专用网络”并点“允许”。</li>
      <li>没有看到询问，或之前点了“取消”：打开「Windows 安全中心 → 防火墙和网络保护 → 允许应用通过防火墙」，勾选本程序和“专用”。</li>
      <li>在「设置 → 网络和 Internet」里打开当前网络的属性，确认网络类型是“专用网络”。</li>
    </ol></div>`;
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
    no_tailscale: "没有找到已连接的 Tailscale。连上 Tailscale 后会自动开放，其他地址不受影响。",
    no_ipv6: "没有找到 fd 开头的私有 IPv6 地址。有了地址后会自动开放，其他地址不受影响。",
  };
  const rows = [["OpenAI", "/v1"], ["按档位选模型", "/variants/v1"], ["OpenCode", "/opencode"], ["Anthropic", ""], ["Ollama", ""]];
  const showOptions = enabled || choosing;
  const networkSwitch = (name, label, note) => `<div class="setting"><label class="switch-row">
      <input type="checkbox" class="switch" data-network="${name}" aria-describedby="${name}-note" ${state[name] ? "checked" : ""}>${label}</label>
      <p class="small muted" id="${name}-note">${note}</p></div>`;
  const modelOption = id => {
    const info = state.capabilities?.[id];
    const context = info?.context ? `${fmtNum(info.context)} tokens` : "上下文待引擎确认";
    const levels = info?.efforts?.length ? `，推理档位 ${esc(info.efforts.join(" / "))}` : "";
    return `<label class="switch-row"><input type="checkbox" value="${esc(id)}" ${selected.includes(id) ? "checked" : ""}>
      <span>${esc(id)}<br><span class="small muted">${context}${info?.vision ? "，支持图片" : ""}${levels}</span></span></label>`;
  };
  const html = `
    <div class="row"><h3>家庭局域网</h3><span class="spacer"></span>
      <label class="switch-row">
        <span class="state"><i class="dot ${active ? "ready" : enabled ? "loading" : ""}"></i>
        ${active ? "已开启" : enabled ? "等待连接" : choosing ? "选择共享模型" : "已关闭"}</span>
        <input type="checkbox" class="switch" aria-label="家庭局域网共享" id="lan-toggle" ${showOptions ? "checked" : ""}>
      </label>
    </div>
    ${state.errors.map(e => `<p class="warn-line">${esc(errors[e] || "无法监听 " + e)}</p>`).join("")}
    ${!enabled && state.errors.includes("key") ? '<button class="btn small" id="rotate-key">重新生成密钥</button>' : ""}
    ${!showOptions ? "" : `
      <p class="small muted">仅在可信家庭网络使用。HTTP 不加密，请勿将端口开放到互联网。</p>
      ${firewallNote(state)}
      ${enabled ? networkSwitch("tailscale", "允许通过 Tailscale 访问",
        "出门在外也能用。只有能在 Tailscale 里连到这台电脑的设备可以用，仍然需要密钥，传输由 Tailscale 加密。请不要用 <code>tailscale serve</code> 或 Funnel 转发本机端口，那样会把管理页面也暴露出去。")
        + networkSwitch("ipv6", "允许通过 IPv6 局域网访问", "只接受同一网段的设备，只开放 fd 开头的私有 IPv6 地址，公网 IPv6 地址不会开放。这类地址可能会变，能用局域网或 Tailscale 地址时优先用它们。") : ""}
      ${addresses.length > 1 ? `<label class="lan-pick">查看地址 <select id="lan-address" class="field">${sharedAddresses(state).map(a =>
        `<option value="${esc(a.url)}" ${a.url === address ? "selected" : ""}>${a.network ? a.network + " · " : ""}${esc(a.url)}</option>`).join("")}</select></label>` : ""}
      ${enabled ? `<dl class="kv lines">
        ${active ? rows.map(([name, suffix]) => `<dt>${name}</dt><dd class="row">
          <code data-suffix="${suffix}">${esc(address + suffix)}</code>
          <button class="btn small copy-url" aria-label="复制 ${name} 地址">复制</button></dd>`).join("") : ""}
        <dt id="lan-key-name">通用密钥</dt><dd class="row"><code id="lan-key">••••••••••••</code>
          <button class="btn small" id="show-key" aria-describedby="lan-key-name">显示</button>
          <button class="btn small" id="copy-key" aria-describedby="lan-key-name">复制</button>
          <button class="btn small ghost" id="rotate-key" aria-describedby="lan-key-name">重新生成</button></dd>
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
        <p class="small muted">列表约每 10 分钟刷新。上下文显示的是共享端实际加载的容量，何时压缩由 OpenCode 自己决定。撤销共享会立即阻止新请求；重新生成密钥后请重新连接。</p>
      </details>` : ""}
      ${enabled ? `<div class="row part"><h4>设备密钥</h4><span class="spacer"></span>
        <button class="btn small" id="device-add" ${selected.length ? "" : "disabled"}>添加设备</button></div>
        <div class="small muted lan-note">设备密钥只能使用分配的模型。通用密钥可以使用全部共享模型。已分发通用密钥时，请重新生成后再按设备授权。</div>
        ${state.devices.map((device, i) => `<div class="row device-row">
          <div><b>${esc(device.name)}</b><div class="small muted">${esc(device.models.join("、") || "未分配模型")}</div></div>
          <span class="spacer"></span><button class="btn small" data-manage="${i}" aria-label="管理 ${esc(device.name)}">管理</button>
          <button class="btn small ghost" data-revoke="${i}" aria-label="撤销 ${esc(device.name)}">撤销</button></div>`).join("")}
        <h4 class="part">最近访问</h4><div id="lan-recent" class="small"></div>` : ""}
      <h4 class="part" id="lan-models-name">共享模型</h4>
      <p class="small muted">家庭设备可按需加载勾选的本地模型。取消共享会同时移除该模型的设备授权。正在生成回复时不会自动切换模型。</p>
      ${state.unavailable_count ? '<p class="warn-line">部分原有模型或引擎已变更，请重新选择。</p>' : ""}
      <div class="lan-models" role="group" aria-labelledby="lan-models-name">${available.map(modelOption).join("") ||
        '<span class="muted">未找到可共享模型。请先添加可离线运行的内置引擎和本地模型。</span>'}</div>
      <div class="row"><button class="btn primary" id="share-save">${enabled ? "保存选择" : "开启共享"}</button>
        <button class="btn ghost" id="share-cancel">取消</button></div>
    `}`;
  keepFocus(panel, () => { panel.innerHTML = html; }, () => $("#lan-toggle", panel));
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
      toastError("无法保存共享设置，请检查模型、密钥和配置目录权限。", 5000);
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
      // Switching a network redraws the card, which would drop unsaved ticks.
      panel.querySelectorAll("[data-network]").forEach(el => {
        el.disabled = panel.editing;
        el.parentElement.title = panel.editing ? "请先保存或取消共享模型的修改" : "";
      });
    };
    find(".lan-models").onchange = syncButtons;
    find("#share-save").onclick = () => save({ enabled: true, models: ids() });
    panel.querySelectorAll("[data-network]").forEach(el => {
      el.onchange = () => save({ enabled: true, [el.dataset.network]: el.checked });
    });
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
    } catch { toastError("密钥生成失败，共享已暂停。"); }
    panel.editing = false;
    panel.busy = false;
    panel.snapshot = "";
    await refreshSharing();
  };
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
        if (adrift()) find("#device-add").focus();
        toast("设备密钥已撤销");
      } catch { toastError("撤销失败，请检查共享和配置文件。"); }
    };
  });
  refreshVisits();
  if (find("#lan-address")) find("#lan-address").onchange = e => {
    panel.querySelectorAll("[data-suffix]").forEach(el => { el.textContent = e.target.value + el.dataset.suffix; });
  };
  panel.querySelectorAll(".copy-url").forEach(button => {
    button.onclick = () => copyAddress(button.previousElementSibling.textContent);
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
    } catch { toastError("无法读取密钥，请检查共享状态。"); }
  };
  find("#copy-key").onclick = async () => {
    try {
      // WebKit requires the clipboard call to start inside the user gesture.
      const text = reveal().then(key => new Blob([key], { type: "text/plain" }));
      await navigator.clipboard.write([new ClipboardItem({ "text/plain": text })]);
      toast("密钥已复制");
    } catch { toastError("请点击「显示」后手动复制密钥。"); }
  };
}

setInterval(refreshSharing, 5000);
setInterval(refreshVisits, 3000);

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

// "12-31 14:05"
function shortTime(ms) {
  const d = new Date(ms);
  const pad = n => String(n).padStart(2, "0");
  return `${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}`;
}

function cindyCandidateLabel(path, info) {
  const file = String(path).split(/[\\/]/).pop() || "";
  const kind = info?.kind || (file.startsWith("cindy-local-") ? "local" : "account");
  const base = kind === "local" ? "离线访客库" : "登录账号库";
  if (!info?.modified_ms) return base;
  return `${base}（最近使用 ${shortTime(info.modified_ms)}）`;
}

const databaseLabel = data => (data.path && data.state !== "not_found" ? "更换数据库" : "选择数据库");

function databaseControls(data, isCindy = false) {
  const path = data.path ? `<p class="mono muted small">${esc(data.path)}</p>` : "";
  if (data.auto_sync) return path;
  const native = !!window.__TAURI__;
  const candidates = data.candidates || [];
  const label = databaseLabel(data);
  return `${path}
    ${candidates.map((candidate, i) => `<button class="btn small db-candidate" data-index="${i}">${isCindy
      ? `<strong>${esc(cindyCandidateLabel(candidate, data.candidate_info?.[i]))}</strong><br><span class="mono small muted">${esc(candidate)}</span>`
      : esc(candidate)}</button>`).join("")}
    ${native || data.database_selected ? `<div class="row">
      ${native ? `<button class="btn small db-browse">${label}…</button>` : ""}
      ${data.database_selected ? '<button class="btn small db-reset">恢复默认位置</button>' : ""}
    </div>` : ""}`;
}

// Typing the path, where there is no file picker. It sits with the other things that open.
function databaseForm(data, isCindy) {
  if (data.auto_sync || window.__TAURI__) return "";
  return `<details><summary>${databaseLabel(data)}</summary>
    <form class="row db-form">
      <input class="field" required aria-label="数据库绝对路径" placeholder="${isCindy ? "请输入 cindy-*.db 的完整路径" : "请输入 webui.db 的完整路径"}">
      <button class="btn small">使用此路径</button>
    </form></details>`;
}

function bindDatabaseControls(card, data, isCindy = false) {
  const endpoint = isCindy ? "/lmm/clients/cindy/database" : "/lmm/clients/open-webui/database";
  const pickTitle = isCindy ? "选择 Cindy 的本地数据库（cindy-*.db）" : "选择 Open WebUI 的 webui.db";
  const failText = isCindy
    ? "无法切换数据库。请关闭自动同步，选择已初始化的 Cindy 数据库，并检查文件权限。"
    : "无法切换数据库。请关闭自动同步，选择已初始化的 Open WebUI 0.13 数据库，并检查文件权限。";
  const select = async path => {
    const message = path ? `使用这个数据库？只记住路径，点击“连接”或开启自动同步后才写入。\n\n${path}`
      : "清除已选择的路径？管理器将优先使用 config.toml 指定的位置，否则自动查找。";
    if (!await ask(message, [{ label: path ? "使用此数据库" : "恢复默认位置", value: true, primary: true }])) return;
    try {
      await api(endpoint, { method: "PUT", body: { path } });
      await renderClient(card);
    } catch {
      toastError(failText, 6000);
    }
  };
  for (const button of card.querySelectorAll(".db-candidate")) {
    button.onclick = () => select(data.candidates[button.dataset.index]);
  }
  const browse = $(".db-browse", card);
  if (browse) browse.onclick = async () => {
    try {
      const path = await pickPath(false, pickTitle);
      if (path) await select(path);
    } catch {
      toastError("无法打开文件选择器，请重试。");
    }
  };
  const form = $(".db-form", card);
  if (form) form.onsubmit = e => {
    e.preventDefault();
    const path = $("input", form).value.trim();
    if (path) select(path);
  };
  const reset = $(".db-reset", card);
  if (reset) reset.onclick = () => select("");
}

function cindyDetails(data, provider) {
  const url = data.url || status.gateway.openai_base_url;
  const anthropic = url.replace(/\/v1$/, "");
  const list = provider?.runtimes?.pi?.models || [];
  const meta = m => {
    if (m.mode === "embedding") return "嵌入模型";
    const parts = [];
    if (m.reasoningEfforts?.length) parts.push(`推理档位 ${m.reasoningEfforts.join(" / ")}`);
    else if (m.thinkingToggle) parts.push("支持思考开关");
    if (m.supportsImageInput) parts.push("图片");
    return parts.join("，");
  };
  return `${list.length ? `<details><summary>${list.length} 个模型（Pi / Codex / Claude Code）</summary>
    <div class="oc-models">${list.map(m => {
      const note = meta(m);
      return `<div title="${esc(m.id)}">
        <span>${esc(m.name || m.id)}${note ? `<br><span class="muted">${esc(note)}</span>` : ""}</span>
        ${m.contextWindow ? `<span class="small muted">${fmtNum(m.contextWindow)} tokens</span>` : ""}</div>`;
    }).join("")}</div></details>` : ""}
    ${data.auth_required ? '<p class="warn-line">管理器启用了 API 密钥，同步后请在 Cindy 的「设置 → 模型服务商 → Local Model Manager」中填入密钥。</p>' : ""}
    <details><summary>手动连接与跨设备使用</summary>
      <p class="small">OpenAI（Pi / Codex）：<code>${esc(url)}</code></p>
      <p class="small">Anthropic（Claude Code）：<code>${esc(anthropic)}</code></p>
      <p class="small muted">在另一台电脑使用 Cindy 时，可开启上方家庭共享或 Tailscale，在 Cindy 中添加自定义服务商，填写共享地址和设备密钥。Cindy 会自动从 <code>/v1/models</code> 读取上下文、视觉、工具、嵌入类型和推理档位。</p>
    </details>`;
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

const CINDY_REFUSED = {
  client_busy: "Cindy 正在写入数据库，请过一会儿再试。",
  client_changed: "要改的数据库和刚才显示的不一样了，请核对后再试。",
  not_ours: "这个服务商不是管理器写的，请在 Cindy 里处理。",
  no_entry: "Cindy 里已经没有管理器写的服务商了。",
  nothing_kept: "没有可以恢复的配置。",
};

// Removing our entry from Cindy, and putting back one the user had changed there.
function bindCindyEntry(card, data) {
  const syncNote = data.auto_sync ? "，并关闭自动同步" : "";
  const editedNote = data.edited ? "你在 Cindy 里改过它，改过的那份会先备份，之后可以恢复。" : "";
  const change = async (action, text, label, done) => {
    if (!await ask(`${text}\n\n${data.path}`, [label])) return;
    card.querySelectorAll("input, button").forEach(el => { el.disabled = true; });
    try {
      await api("/lmm/clients/cindy/" + action, { body: { target: data.path } });
      toast(done);
    } catch (err) {
      toastError(CINDY_REFUSED[err.code] || "没有改成，请检查数据库文件的权限。", 5500);
    }
    await renderClient(card);
  };
  const remove = $(".cindy-remove", card);
  if (remove) remove.onclick = () => change("remove",
    `从 Cindy 里删除「Local Model Manager」这个服务商${syncNote}。其他服务商和对话记录保持不变。${editedNote}`,
    { label: "移除", value: true, danger: true }, "已从 Cindy 移除。请重启 Cindy，让模型列表更新。");
  const restore = $(".cindy-restore", card);
  if (restore) restore.onclick = () => change("restore",
    `把 Cindy 里的「Local Model Manager」换回 ${shortTime(data.kept.kept_ms)} 备份的那份${syncNote}。${editedNote}其他服务商和对话记录保持不变。`,
    { label: "恢复", value: true, primary: true }, "已恢复。请重启 Cindy，让改动生效。");
}

// Draws one client's card with its actions. Which client is the card's id, or data-client
// where another view shows the same card (the first-run guide).
async function renderClient(card, body = null, recheck = true) {
  const client = card.dataset.client || card.id;
  const isCode = client === "opencode";
  const isCindy = client === "cindy";
  const isDb = !isCode;
  const name = isCode ? "OpenCode" : isCindy ? "Cindy" : "Open WebUI";
  card.setAttribute("role", "group");
  card.setAttribute("aria-label", name);
  let data;
  try {
    data = await api("/lmm/clients/" + client, body ? { method: "PUT", body } : {});
  } catch {
    if (body) {
      toastError(body.takeover ? "未能接管，请重新核对配置和模型列表，并检查备份目录权限。" : `未能更新 ${name}，请检查配置和文件权限。`, 5500);
      return renderClient(card);
    }
    card.innerHTML = `<h3>${name}</h3><p>无法读取配置，请检查文件权限。</p>
      <button class="btn small" aria-label="重试 ${name}">重试</button>
      ${isCode ? "" : `<div class="more">${isCindy ? cindyDetails({}, null) : webuiDetails({})}</div>`}`;
    $("button", card).onclick = () => renderClient(card);
    return;
  }
  card.clientData = data;
  const { config, path, state, auto_sync: enabled } = data;
  const provider = config?.providers?.lmm;
  const entries = isCode ? Object.entries(provider?.models || {}) : [];
  const cindyModels = isCindy ? (provider?.runtimes?.pi?.models || []) : [];
  const labels = {
    current: "已连接", missing: "未配置", outdated: "有变更", manual: "需手动配置", empty: "暂无可用模型",
    unavailable: "无法读取配置", modified: "同步已暂停", not_found: "未找到本机数据库", multiple: "找到多个实例", disabled: "连接已停用",
    not_detected: "未检测到本机安装",
  };
  const reasons = {
    provider_conflict: isCindy
      ? ["已有手动配置", `Cindy 中已有 ID 为 lmm 的自定义服务商，包含 ${data.existing_models?.length || 0} 个模型。请在 Cindy 中移除它，再回来连接。只改名称没有用，ID 不会变。`]
      : ["已有手动配置", `已有 providers.lmm，包含 ${data.existing_models?.length} 个模型。接管前可以核对变更。`],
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
    outdated: isCode ? "更新后请重载 OpenCode 配置。" : isCindy ? "更新后请重启 Cindy 使模型列表生效。" : "更新后请刷新 Open WebUI。",
    manual: isCode ? "请手动合并配置，保留现有服务商。" : isCindy ? "请在 Cindy 的模型服务商设置中手动连接。" : "请在 Open WebUI 中手动连接。",
    empty: "请加载模型或开启自动加载。",
    unavailable: "请检查配置文件权限。",
    modified: "配置或路径有变，请关闭自动同步，核对后再开启。",
    not_detected: isCode ? (entries.length ? "安装后可重新检测，也可以先创建全局配置。" : "安装 OpenCode 后可重新检测。")
      : isCindy ? "安装并打开过一次本机 Cindy 后可重新检测，或手动选择 cindy-*.db。"
      : "如果只用浏览器访问其他电脑上的 Open WebUI，请在那台电脑上配置连接。",
    not_found: isCindy ? "请先启动一次本机 Cindy，或选择已有的 cindy-*.db。" : "请先启动本机 Open WebUI，或选择已有的 webui.db。",
    // While auto-sync is on the choices below are hidden, so say how to get to them.
    multiple: enabled ? "现在找到了多个数据库，自动同步已暂停。请先关闭自动同步，再选择要连接的一个。"
      : isCindy ? "检测到多个 Cindy 账号或本地数据库，请选择要连接的一个。" : "请选择要连接的 Open WebUI 数据库。",
    disabled: "请在 Open WebUI 中启用 OpenAI 连接。",
  };
  const canSave = state === "missing" || state === "outdated" || (isCode && state === "not_detected" && entries.length > 0);
  const saveLabel = state === "not_detected" ? "创建配置" : state === "missing" ? "连接" : "更新配置";
  const saveClass = isCode ? "oc-save" : isCindy ? "cindy-save" : "webui-save";
  const scope = isCode ? "网关地址、模型列表、推理档位和上下文容量"
    : isCindy ? "网关地址、模型列表、推理档位、多模态和上下文容量"
    : "网关地址和推理档位";
  // Waiting for the user, unlike a client that just isn't set up.
  const attention = !!reason || ["outdated", "modified", "unavailable", "multiple", "disabled"].includes(state);
  const actions = `
      ${canSave ? `<button class="btn primary ${saveClass}" aria-label="${saveLabel} ${name}">${saveLabel}</button>` : ""}
      ${data.takeover ? '<button class="btn primary oc-takeover">预览并接管…</button>' : ""}
      ${entries.length ? '<button class="btn oc-copy">复制配置</button>' : ""}
      ${isCode && (reason || state === "unavailable") ? '<button class="btn oc-open">打开配置目录</button>' : ""}
      ${(!canSave && state !== "current") || state === "not_detected" ? `<button class="btn client-retry" aria-label="重新检测 ${name}">重新检测</button>` : ""}
      ${isCindy && data.kept ? '<button class="btn cindy-restore">恢复改过的配置</button>' : ""}
      ${isCindy && data.removable ? '<button class="btn danger cindy-remove">从 Cindy 移除</button>' : ""}`.trim();
  const html = `
    <div class="row between"><h3>${name}（本机）</h3><span class="pill ${state === "current" ? "ok" : attention ? "warn" : ""}" title="${state === "current" ? "本机配置一致，尚未测试推理" : ""}">${reason?.[0] || labels[state]}</span></div>
    ${reason || hint[state] ? `<p>${esc(reason?.[1] || hint[state])}</p>` : ""}
    ${data.backup ? `<p class="small">原配置已备份至 <span class="mono">${esc(data.backup)}</span></p>` : ""}
    ${isCindy && data.kept ? `<p class="small muted cindy-kept">你在 Cindy 里改过的配置有一份备份（${esc(shortTime(data.kept.kept_ms))}，${data.kept.models} 个模型），可以恢复。</p>` : ""}
    ${isDb ? databaseControls(data, isCindy) : ""}
    ${enabled || canSave || state === "current" ? `<label class="switch-row" title="同步${scope}，关闭后保留配置">
      <input class="sync switch" type="checkbox" aria-label="自动同步 ${name}" title="同步${scope}，关闭后保留配置" ${enabled ? "checked" : ""}>自动同步</label>` : ""}
    ${actions ? `<div class="row client-actions">${actions}</div>` : ""}
    <div class="more">${isDb ? databaseForm(data, isCindy) : ""}
    ${isCode ? openCodeDetails(provider, entries) : isCindy ? cindyDetails(data, provider) : webuiDetails(data)}
    ${isCode && (entries.length || path) ? `<details class="oc-config"><summary>查看配置</summary>
      ${path ? `<p class="mono muted">${esc(path)}</p>` : ""}
      ${entries.length ? `<pre class="code" tabindex="0" role="group" aria-label="OpenCode 配置">${esc(JSON.stringify(config, null, 2))}</pre>` : ""}
    </details>` : ""}</div>`;
  // Saving disabled the controls, and the one used may be gone now.
  keepFocus(card, () => { card.innerHTML = html; }, () => [...card.querySelectorAll(CONTROLS)].find(usable));
  if (body) {
    if (body.auto_sync === false) toast(`${name} 已关闭自动同步，保留现有配置`);
    else {
      const result = body.takeover ? "已接管配置" : body.auto_sync ? "已开启自动同步" : "配置已写入";
      const followUp = isCode ? "如列表未更新，请执行 /reload。" : isCindy ? "如列表未更新，请重启 Cindy。" : "请刷新 Open WebUI。";
      toast(`${name} ${result}。${followUp}`);
    }
  } else if (recheck && enabled && state === "outdated") {
    setTimeout(() => { if (card.isConnected && $(".sync", card)?.checked) renderClient(card, null, false); }, 950);
  }
  const write = async (payload) => {
    if (payload.takeover) {
      if (!await ask(takeoverPreview(data), [{ label: "备份并接管", value: true, primary: true }])) return;
    } else if (payload.auto_sync !== false) {
      const target = isCode ? `更新 providers.lmm，包含 ${entries.length} 个模型及可识别的推理档位。其他服务商和默认模型保持不变。`
        : isCindy ? `写入 Cindy 的自定义服务商「Local Model Manager」（Pi、Codex、Claude Code），包含 ${cindyModels.length} 个模型。${data.edited ? "你在 Cindy 里改过这个服务商，改过的那份会先备份，之后可以恢复。" : ""}其他服务商和对话记录保持不变。`
        : `配置管理器连接 ${data.url}，为可识别的模型补充推理档位，保留手动设置。${status.gateway.auth_required ? "管理器密钥将保存在 Open WebUI 数据库中。" : ""}`;
      const message = (canSave ? target : "") + (payload.auto_sync ? `允许管理器自动同步 ${name} 的${scope}。` : "");
      const ok = await ask(`${message}\n\n${path}`, [{ label: payload.auto_sync ? "开启自动同步" : "写入配置", value: true, primary: true }]);
      if (!ok) return;
      payload.target = path;
    }
    card.querySelectorAll("input, button").forEach(el => { el.disabled = true; });
    await renderClient(card, payload);
  };
  if (isDb) bindDatabaseControls(card, data, isCindy);
  if (isCindy) bindCindyEntry(card, data);
  const retry = $(".client-retry", card);
  if (retry) retry.onclick = () => renderClient(card);
  const open = $(".oc-open", card);
  if (open) open.onclick = async () => {
    try { await api("/lmm/clients/opencode/open", { body: {} }); }
    catch { toastError("无法打开 OpenCode 配置目录，请检查路径和权限。"); }
  };
  if (data.takeover) $(".oc-takeover", card).onclick = () => write({ takeover: data.takeover });
  const toggle = $(".sync", card);
  if (toggle) toggle.onchange = () => {
    toggle.checked = enabled;
    write({ auto_sync: !enabled });
  };
  if (canSave) $("." + saveClass, card).onclick = () => write({});
  if (entries.length) $(".oc-copy", card).onclick = async () => {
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

// Only the client cards depend on auto_load (which models they list), so the rest of
// the view, with any sharing edits in progress, stays as it is.
document.addEventListener("change", async (e) => {
  if (e.target.id !== "autoload") return;
  const box = e.target;
  box.disabled = true;
  try {
    status = await api("/lmm/settings", { method: "PUT", body: { auto_load: box.checked } });
    toast(box.checked ? "已开启自动加载" : "仅显示已加载的模型");
    for (const card of [$("#open-webui"), $("#opencode"), $("#cindy")]) if (card) renderClient(card);
  } catch (err) { toastError(err.message); box.checked = !box.checked; }
  finally { box.disabled = false; }
});
