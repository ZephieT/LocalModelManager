"use strict";
// The connect view: sharing, devices, Open WebUI, OpenCode and compaction.
// Part of the built-in UI: index.html loads these files in order and they share one global scope.

function renderConnect() {
  if (!status) return;
  const g = status.gateway;
  $("#connect").innerHTML = `
    <label class="switch-row glass" title="关闭后仅列出已加载的模型">
      <input type="checkbox" id="autoload" ${status.auto_load ? "checked" : ""}>
      列出所有模型，首次请求时自动加载
    </label>
    <div class="glass card" id="sharing"></div>
    <div class="glass card client" id="open-webui"><h3>Open WebUI</h3><p class="muted">正在检查配置…</p></div>
    <div class="glass card client" id="opencode"><h3>OpenCode</h3><p class="muted">正在检查配置…</p></div>
    <div class="glass card" id="compaction" hidden></div>
    <div class="glass card endpoints"><h3>本机接口地址</h3>
      <dl class="kv">
        <dt>OpenAI</dt><dd><code>${esc(g.openai_base_url)}</code></dd>
        <dt title="需引擎支持 /v1/messages">Anthropic</dt><dd><code>${esc(g.openai_base_url.replace(/\/v1$/, ""))}</code></dd>
        <dt title="/api/chat、/api/generate、/api/tags">Ollama</dt><dd><code>${esc(g.ollama_base_url)}</code></dd>
        <dt title="docs/API.md">管理接口</dt><dd><code>${esc(g.ollama_base_url)}/lmm/…</code></dd>
      </dl></div>`;
  refreshSharing();
  renderClient($("#open-webui"));
  renderClient($("#opencode"));
}

function accessError(status) {
  return ({
    400: "请检查请求参数和推理档位。",
    401: "请核对访问密钥。",
    404: "请核对模型 ID 和共享范围。",
    403: "模型正被别人使用、已钉住，或者在别的程序里运行，不能由这个请求卸载。",
    409: "当前模型正在回答别的请求，或者已钉住，暂时不能换模型。",
    503: "请检查内存和引擎日志。",
  })[status] || "请求失败，请查看引擎日志。";
}

async function refreshVisits() {
  const list = $("#lan-recent");
  if (!list || list.busy || document.hidden) return;
  list.busy = true;
  try {
    const rows = await api("/lmm/sharing/recent");
    if (!rows.length) {
      list.textContent = "尚未收到请求。如果其他设备无法连接，请核对局域网地址和防火墙设置。";
      return;
    }
    list.innerHTML = rows.map(r => {
      const result = { pending: "正在处理", running: "生成中", stopped: "已停止", done: r.inference ? "调用完成" : "查询成功" };
      const text = result[r.result] || `${r.status || ""} ${accessError(r.status)}`;
      return `<div class="row"><span>${clock(r.started_ms)}</span>
        <span>${r.device ? `${esc(r.device)} · ` : ""}${esc(r.address)} · ${esc(r.api)}</span>
        ${r.model ? `<button class="btn small" data-model="${esc(r.model)}" data-tab="${r.result === "failed" ? "logs" : "monitor"}">${esc(r.model)} ${esc(r.effort || "")}</button>` : ""}
        <span class="${r.result === "failed" ? "warn-line" : "muted"}">${esc(text)}</span></div>`;
    }).join("");
    list.onclick = e => {
      const b = e.target.closest("button");
      if (b) openDrawer(b.dataset.model, b.dataset.tab).catch(() => { $("#d-close").click(); toast("模型已不可用。"); });
    };
  } catch { list.textContent = "暂时无法读取访问记录。"; }
  finally { list.busy = false; }
}

function editDevice(models, device) {
  const dialog = document.createElement("dialog");
  dialog.className = "device-dialog";
  dialog.innerHTML = `<form>
    <h3>${device ? "管理设备" : "添加设备"}</h3>
    <label>设备名称 <input class="glass-input" name="label" maxlength="48" required value="${esc(device?.name || "")}"></label>
    <h4>允许使用的模型</h4>
    ${models.map(id => `<label class="switch-row"><input type="checkbox" name="model" value="${esc(id)}" ${device?.models.includes(id) ? "checked" : ""}>${esc(id)}</label>`).join("")}
    <p role="status" class="small warn-line"></p>
    <div class="row"><span class="spacer"></span><button type="button" class="btn ghost">取消</button>
      <button type="submit" class="btn primary">${device ? "保存" : "生成设备密钥"}</button></div>
    </form>`;
  document.body.append(dialog);
  dialog.onclose = () => { dialog.remove(); refreshSharing(); };
  const form = dialog.querySelector("form");
  const submit = form.querySelector("[type=submit]");
  const cancel = form.querySelector("[type=button]");
  const notice = form.querySelector("[role=status]");
  cancel.onclick = () => dialog.close();
  dialog.oncancel = e => { if (submit.disabled && submit.isConnected) e.preventDefault(); };
  form.onsubmit = async e => {
    e.preventDefault();
    const data = new FormData(form);
    const body = { name: data.get("label").trim(), models: data.getAll("model") };
    if (!body.name || !body.models.length) {
      notice.textContent = "请输入设备名称并勾选模型。";
      return;
    }
    submit.disabled = cancel.disabled = true;
    try {
      const result = await api("/lmm/sharing/devices" + (device ? `/${encodeURIComponent(device.id)}` : ""), {
        method: device ? "PUT" : "POST", body,
      });
      if (device) return dialog.close();
      dialog.innerHTML = `<h3>设备密钥已生成</h3><p>密钥只显示这一次，请复制到设备的 API key 输入框。</p>
        <code>${esc(result.key)}</code><div class="row"><span class="spacer"></span>
        <button class="btn ghost">关闭</button><button class="btn primary">复制密钥</button></div>`;
      dialog.querySelector(".ghost").onclick = () => dialog.close();
      const copy = dialog.querySelector(".primary");
      copy.onclick = async () => {
        try { await navigator.clipboard.writeText(result.key); copy.textContent = "已复制"; }
        catch { copy.textContent = "请手动复制密钥"; }
      };
    } catch {
      notice.textContent = "无法保存，请检查名称是否重复、共享范围和配置文件。";
      submit.disabled = cancel.disabled = false;
    }
  };
  dialog.showModal();
}

async function refreshSharing() {
  const panel = $("#sharing");
  if (!panel || panel.busy || panel.saving || document.hidden || $("#view-connect").classList.contains("hidden")) return;
  panel.busy = true;
  try {
    const state = await api("/lmm/sharing");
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
  };
  const rows = [["OpenAI", "/v1"], ["按档位选模型", "/variants/v1"], ["OpenCode", "/opencode"], ["Anthropic", ""], ["Ollama", ""]];
  const showOptions = enabled || choosing;
  const modelOption = id => {
    const info = state.capabilities?.[id];
    const context = info?.context ? `${fmtNum(info.context)} tokens` : "上下文待引擎确认";
    const levels = info?.efforts?.length ? `，推理档位 ${esc(info.efforts.join(" / "))}` : "";
    return `<label class="switch-row"><input type="checkbox" value="${esc(id)}" ${selected.includes(id) ? "checked" : ""}>
      <span>${esc(id)}<br><span class="small muted">${context}${info?.vision ? "，支持图片" : ""}${levels}</span></span></label>`;
  };
  panel.innerHTML = `
    <div class="row"><h3>家庭局域网</h3><span class="spacer"></span>
      <label class="switch-row">
        <span class="state"><i class="dot ${active ? "ready" : enabled ? "loading" : ""}"></i>
        ${active ? "已开启" : enabled ? "等待连接" : choosing ? "选择共享模型" : "已关闭"}</span>
        <input type="checkbox" aria-label="家庭局域网共享" id="lan-toggle" ${showOptions ? "checked" : ""}>
      </label>
    </div>
    ${state.errors.map(e => `<p class="warn-line">${esc(errors[e] || "无法监听 " + e)}</p>`).join("")}
    ${!enabled && state.errors.includes("key") ? '<button class="btn small" id="rotate-key">重新生成密钥</button>' : ""}
    ${!showOptions ? "" : `
      <p class="small muted">仅在可信家庭网络使用。HTTP 不加密，请勿将端口开放到互联网。</p>
      ${firewallNote(state)}
      ${addresses.length > 1 ? `<label>查看地址 <select id="lan-address" class="glass-input">${addresses.map(a => `<option ${a === address ? "selected" : ""}>${esc(a)}</option>`).join("")}</select></label>` : ""}
      ${enabled ? `<dl class="kv">
        ${active ? rows.map(([name, suffix]) => `<dt>${name}</dt><dd class="row">
          <code data-suffix="${suffix}">${esc(address + suffix)}</code>
          <button class="btn small copy-url">复制</button></dd>`).join("") : ""}
        <dt>通用密钥</dt><dd class="row"><code id="lan-key">••••••••••••</code>
          <button class="btn small" id="show-key">显示</button>
          <button class="btn small" id="copy-key">复制</button>
          <button class="btn small ghost" id="rotate-key">重新生成</button></dd>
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
        <p class="small muted">列表约每 10 分钟刷新。设置压缩阈值后，OpenCode 显示的是换算后的输入窗口。撤销共享会立即阻止新请求；重新生成密钥后请重新连接。</p>
      </details>` : ""}
      ${enabled ? `<div class="row"><h4>设备密钥</h4><span class="spacer"></span>
        <button class="btn small" id="device-add" ${selected.length ? "" : "disabled"}>添加设备</button></div>
        <div class="small muted">设备密钥只能使用分配的模型。通用密钥可以使用全部共享模型。已分发通用密钥时，请重新生成后再按设备授权。</div>
        ${state.devices.map((device, i) => `<div class="row device-row">
          <div><b>${esc(device.name)}</b><div class="small muted">${esc(device.models.join("、") || "未分配模型")}</div></div>
          <span class="spacer"></span><button class="btn small" data-manage="${i}">管理</button>
          <button class="btn small ghost" data-revoke="${i}">撤销</button></div>`).join("")}
        <h4>最近访问</h4><div id="lan-recent" class="small"></div>` : ""}
      <h4>共享模型</h4>
      <p class="small muted">家庭设备可按需加载勾选的本地模型。取消共享会同时移除该模型的设备授权。正在生成回复时不会自动切换模型。</p>
      ${state.unavailable_count ? '<p class="warn-line">部分原有模型或引擎已变更，请重新选择。</p>' : ""}
      <div class="lan-models">${available.map(modelOption).join("") ||
        '<span class="muted">未找到可共享模型。请先添加可离线运行的内置引擎和本地模型。</span>'}</div>
      <div class="row"><button class="btn primary small" id="share-save">${enabled ? "保存选择" : "开启共享"}</button>
        <button class="btn ghost small" id="share-cancel">取消</button></div>
    `}`;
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
      toast("无法保存共享设置，请检查模型、密钥和配置目录权限。", 5000);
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
    };
    find(".lan-models").onchange = syncButtons;
    find("#share-save").onclick = () => save({ enabled: true, models: ids() });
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
    } catch { toast("密钥生成失败，共享已暂停。"); }
    panel.editing = false;
    panel.busy = false;
    panel.snapshot = "";
    await refreshSharing();
  };
  renderCompaction();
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
        toast("设备密钥已撤销");
      } catch { toast("撤销失败，请检查共享和配置文件。"); }
    };
  });
  refreshVisits();
  if (find("#lan-address")) find("#lan-address").onchange = e => {
    panel.querySelectorAll("[data-suffix]").forEach(el => { el.textContent = e.target.value + el.dataset.suffix; });
  };
  panel.querySelectorAll(".copy-url").forEach(button => {
    button.onclick = async () => {
      try { await navigator.clipboard.writeText(button.previousElementSibling.textContent); toast("地址已复制"); }
      catch { toast("无法使用剪贴板，请手动复制地址。"); }
    };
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
    } catch { toast("无法读取密钥，请检查共享状态。"); }
  };
  find("#copy-key").onclick = async () => {
    try {
      // WebKit requires the clipboard call to start inside the user gesture.
      const text = reveal().then(key => new Blob([key], { type: "text/plain" }));
      await navigator.clipboard.write([new ClipboardItem({ "text/plain": text })]);
      toast("密钥已复制");
    } catch { toast("请点击「显示」后手动复制密钥。"); }
  };
}

setInterval(refreshSharing, 5000);
setInterval(refreshVisits, 3000);

function renderCompaction() {
  const panel = $("#compaction");
  const code = $("#opencode")?.clientData;
  const web = $("#open-webui")?.clientData;
  if (!panel || !code || !web) return;
  const local = code.config?.providers?.lmm?.models || {};
  const sharing = $("#sharing")?.sharing;
  const shared = new Set(sharing?.enabled ? sharing.models : []);
  const models = new Map(Object.entries(local));
  for (const id of shared) {
    const info = sharing.capabilities?.[id];
    if (info) models.set(id, { name: info.name, limit: { context: info.context } });
  }
  panel.hidden = !models.size;
  if (panel.hidden) return;
  const drafts = new Map(Array.from(panel.querySelectorAll("input")).filter(el => el.value !== el.defaultValue).map(el => [el.name, el.value]));
  const targets = [web.auto_sync && "Open WebUI", code.auto_sync && "OpenCode"].filter(Boolean);
  panel.innerHTML = `<h3>上下文压缩阈值</h3>
    ${Array.from(models, ([id, model]) => {
      const context = model.limit?.context;
      const remote = shared.has(id);
      const onDevice = Object.hasOwn(local, id);
      const max = Math.min(context ? context - 1 : 0,
        remote ? (sharing.capabilities?.[id]?.cap ?? 0) : Infinity,
        onDevice && code.auto_sync ? (code.caps?.[id] ?? 0) : Infinity, onDevice && web.auto_sync ? (web.cap ?? Infinity) : Infinity);
      const value = code.thresholds?.[id];
      const inherited = code.remote_thresholds?.[id];
      const existing = web.thresholds?.[id];
      const note = !context ? "未知容量" : !max ? "请检查客户端的自动压缩设置" :
        `容量 ${fmtNum(context)}，阈值上限 ${fmtNum(max)}`;
      const hint = existing && existing !== (value ?? inherited) ? `Open WebUI 当前为 ${fmtNum(existing)}` : "";
      return `<form class="threshold-row">
        <label title="${esc(id)}" for="threshold-${esc(id)}">${esc(model.name || id)}
          <span class="small muted">${note}${remote ? "，已共享" : ""}</span>
          ${inherited ? `<span class="small muted">共享端建议 ${fmtNum(inherited)}，本机填写值优先</span>` : ""}
          ${hint ? `<span class="small muted">${hint}</span>` : ""}</label>
        <input class="glass-input" id="threshold-${esc(id)}" name="${esc(id)}" type="number" min="1" max="${max}" step="1"
          placeholder="${esc(inherited || existing || "客户端默认")}" value="${esc(value ?? "")}" ${!max && !value ? "disabled" : ""}>
        <span class="small muted">tokens</span><button class="btn small" ${!max && !value ? "disabled" : ""}>保存</button>
      </form>`;
    }).join("")}
    <div class="small muted">${targets.length ? "本机同步到 " + targets.join(" 和 ") : "本机自动同步已关闭"}。${shared.size ? "远程 OpenCode 会在刷新列表时获取共享模型的压缩建议。" : ""}清空后保存可停止管理该模型的阈值。</div>`;
  for (const form of panel.querySelectorAll("form")) {
    const input = $("input", form);
    if (drafts.has(input.name)) input.value = drafts.get(input.name);
    form.onsubmit = async (event) => {
      event.preventDefault();
      const threshold = input.value === "" ? null : input.valueAsNumber;
      if (threshold === null && !input.defaultValue) return toast("请填写压缩阈值");
      const reset = code.remote_thresholds?.[input.name] ? "清除本机阈值？支持该阈值的客户端将使用共享端建议。" :
        "停止管理这个模型的压缩阈值？已开启同步的 OpenCode 将恢复默认输入窗口，Open WebUI 保留当前阈值。";
      if (threshold === null && !await ask(reset, [
        { label: "停止管理", value: true, primary: true },
      ])) return;
      const button = $("button", form);
      button.disabled = true;
      try {
        const result = await api("/lmm/clients/compaction", {
          method: "PUT", body: { thresholds: { [input.name]: threshold } },
        });
        const failed = [["open-webui", "Open WebUI"], ["opencode", "OpenCode"]]
          .filter(([key]) => !["off", "current"].includes(result[key])).map(([,name]) => name);
        if (failed.length) toast(`阈值已保存，${failed.join(" 和 ")} 未同步，请检查连接状态。`, 5500);
        else if (threshold === null) toast("已停止管理该模型的压缩阈值");
        else toast(targets.length ? "阈值已同步。请刷新 Open WebUI 或重载 OpenCode 配置。" : "阈值已保存");
        input.defaultValue = input.value;
        await Promise.all([renderClient($("#open-webui")), renderClient($("#opencode"))]);
      } catch {
        toast("无法保存，请检查模型容量、阈值上限和配置权限。", 5000);
      } finally {
        button.disabled = false;
      }
    };
  }
}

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

function databaseControls(data) {
  const path = data.path ? `<p class="mono muted small">${esc(data.path)}</p>` : "";
  if (data.auto_sync) return path;
  const native = !!window.__TAURI__;
  const candidates = data.candidates || [];
  const label = data.path && data.state !== "not_found" ? "更换数据库" : "选择数据库";
  return `${path}
    ${candidates.map((candidate, i) => `<button class="btn small db-candidate" data-index="${i}">${esc(candidate)}</button>`).join("")}
    <div class="row">
      ${native ? `<button class="btn small" id="db-browse">${label}…</button>` : ""}
      ${data.database_selected ? '<button class="btn small" id="db-reset">恢复默认位置</button>' : ""}
    </div>
    ${native ? "" : `<details><summary>${label}</summary>
      <form id="db-form" class="row">
        <input class="glass-input" required aria-label="数据库绝对路径" placeholder="请输入 webui.db 的完整路径">
        <button class="btn small">使用此路径</button>
      </form></details>`}`;
}

function bindDatabaseControls(card, data) {
  const select = async path => {
    const message = path ? `使用这个数据库？只记住路径，点击“连接”或开启自动同步后才写入。\n\n${path}`
      : "清除已选择的路径？管理器将优先使用 config.toml 指定的位置，否则自动查找。";
    if (!await ask(message, [{ label: path ? "使用此数据库" : "恢复默认位置", value: true, primary: true }])) return;
    try {
      await api("/lmm/clients/open-webui/database", { method: "PUT", body: { path } });
      await renderClient(card);
    } catch {
      toast("无法切换数据库。请关闭自动同步，选择已初始化的 Open WebUI 0.13 数据库，并检查文件权限。", 6000);
    }
  };
  for (const button of card.querySelectorAll(".db-candidate")) {
    button.onclick = () => select(data.candidates[button.dataset.index]);
  }
  const browse = $("#db-browse", card);
  if (browse) browse.onclick = async () => {
    try {
      const path = await pickPath(false, "选择 Open WebUI 的 webui.db");
      if (path) await select(path);
    } catch {
      toast("无法打开文件选择器，请重试。");
    }
  };
  const form = $("#db-form", card);
  if (form) form.onsubmit = e => {
    e.preventDefault();
    const path = $("input", form).value.trim();
    if (path) select(path);
  };
  const reset = $("#db-reset", card);
  if (reset) reset.onclick = () => select("");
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

async function renderClient(card, body = null, recheck = true) {
  const isCode = card.id === "opencode";
  const name = isCode ? "OpenCode" : "Open WebUI";
  let data;
  try {
    data = await api("/lmm/clients/" + card.id, body ? { method: "PUT", body } : {});
  } catch {
    if (body) {
      toast(body.takeover ? "未能接管，请重新核对配置和模型列表，并检查备份目录权限。" : `未能更新 ${name}，请检查配置和文件权限。`, 5500);
      return renderClient(card);
    }
    card.innerHTML = `<h3>${name}</h3><p>无法读取配置，请检查文件权限。</p>
      ${isCode ? "" : webuiDetails({})}<button class="btn small">重试</button>`;
    $("button", card).onclick = () => renderClient(card);
    return;
  }
  card.clientData = data;
  if (card.isConnected) renderCompaction();
  const { config, path, state, auto_sync: enabled } = data;
  const provider = config?.providers?.lmm;
  const entries = Object.entries(provider?.models || {});
  const labels = {
    current: "已连接", missing: "未配置", outdated: "有变更", manual: "需手动配置", empty: "暂无可用模型",
    limited: "压缩阈值受限", unavailable: "无法读取配置", modified: "同步已暂停", not_found: "未找到本机数据库", multiple: "找到多个实例", disabled: "连接已停用",
    not_detected: "未检测到本机安装",
  };
  const reasons = {
    provider_conflict: ["已有手动配置", `已有 providers.lmm，包含 ${data.existing_models?.length} 个模型。接管前可以核对变更。`],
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
    limited: "请检查自动压缩开关、阈值上限和模型容量。",
    outdated: isCode ? "更新后请重载 OpenCode 配置。" : "更新后请刷新 Open WebUI。",
    manual: isCode ? "请手动合并配置，保留现有服务商。" : "请在 Open WebUI 中手动连接。",
    empty: "请加载模型或开启自动加载。",
    unavailable: "请检查配置文件权限。",
    modified: "配置或路径有变，请关闭自动同步，核对后再开启。",
    not_detected: isCode ? (entries.length ? "安装后可重新检测，也可以先创建全局配置。" : "安装 OpenCode 后可重新检测。")
      : "如果只用浏览器访问其他电脑上的 Open WebUI，请在那台电脑上配置连接。",
    not_found: "请先启动本机 Open WebUI，或选择已有的 webui.db。",
    multiple: "请选择要连接的 Open WebUI 数据库。",
    disabled: "请在 Open WebUI 中启用 OpenAI 连接。",
  };
  const canSave = state === "missing" || state === "outdated" || (isCode && state === "not_detected" && entries.length > 0);
  const saveId = isCode ? "oc-save" : "webui-save";
  const scope = isCode ? "网关地址、模型列表、推理档位、上下文容量和压缩阈值" : "网关地址、推理档位和压缩阈值";
  card.innerHTML = `
    <div class="row between"><h3>${name}（本机）</h3><span class="pill ${state === "current" ? "ok" : ""}" title="${state === "current" ? "本机配置一致，尚未测试推理" : ""}">${reason?.[0] || labels[state]}</span></div>
    ${reason || hint[state] ? `<p>${esc(reason?.[1] || hint[state])}</p>` : ""}
    ${data.backup ? `<p class="small">原配置已备份至 <span class="mono">${esc(data.backup)}</span></p>` : ""}
    ${!isCode ? databaseControls(data) : ""}
    ${enabled || canSave || state === "current" ? `<label class="switch-row" title="同步${scope}，关闭后保留配置">
      <input class="sync" type="checkbox" ${enabled ? "checked" : ""}>自动同步</label>` : ""}
    <div class="row client-actions">
      ${canSave ? `<button class="btn primary" id="${saveId}">${state === "not_detected" ? "创建配置" : state === "missing" ? "连接" : "更新配置"}</button>` : ""}
      ${data.takeover ? '<button class="btn primary" id="oc-takeover">预览并接管…</button>' : ""}
      ${entries.length ? '<button class="btn" id="oc-copy">复制配置</button>' : ""}
      ${isCode && (reason || state === "unavailable") ? '<button class="btn small" id="oc-open">打开配置目录</button>' : ""}
      ${(!canSave && state !== "current") || state === "not_detected" ? '<button class="btn small" id="client-retry">重新检测</button>' : ""}
    </div>
    ${isCode ? openCodeDetails(provider, entries) : webuiDetails(data)}
    ${isCode && (entries.length || path) ? `<details class="oc-config"><summary>查看配置</summary>
      ${path ? `<p class="mono muted">${esc(path)}</p>` : ""}
      ${entries.length ? `<pre class="code">${esc(JSON.stringify(config, null, 2))}</pre>` : ""}
    </details>` : ""}`;
  if (body) {
    if (body.auto_sync === false) toast(`${name} 已关闭自动同步，保留现有配置`);
    else {
      const result = body.takeover ? "已接管配置" : body.auto_sync ? "已开启自动同步" : "配置已写入";
      toast(`${name} ${result}。${isCode ? "如列表未更新，请执行 /reload。" : "请刷新 Open WebUI。"}`);
    }
  } else if (recheck && enabled && state === "outdated") {
    setTimeout(() => { if (card.isConnected && $(".sync", card)?.checked) renderClient(card, null, false); }, 950);
  }
  const write = async (payload) => {
    if (payload.takeover) {
      if (!await ask(takeoverPreview(data), [{ label: "备份并接管", value: true, primary: true }])) return;
    } else if (payload.auto_sync !== false) {
      const target = isCode ? `更新 providers.lmm，包含 ${entries.length} 个模型及可识别的推理档位。其他服务商和默认模型保持不变。`
        : `配置管理器连接 ${data.url}，为可识别的模型补充推理档位，保留手动设置。${status.gateway.auth_required ? "管理器密钥将保存在 Open WebUI 数据库中。" : ""}`;
      const message = (canSave ? target : "") + (payload.auto_sync ? `允许管理器自动同步 ${name} 的${scope}。` : "");
      const ok = await ask(`${message}\n\n${path}`, [{ label: payload.auto_sync ? "开启自动同步" : "写入配置", value: true, primary: true }]);
      if (!ok) return;
      payload.target = path;
    }
    card.querySelectorAll("input, button").forEach(el => { el.disabled = true; });
    await renderClient(card, payload);
  };
  if (!isCode) bindDatabaseControls(card, data);
  const retry = $("#client-retry", card);
  if (retry) retry.onclick = () => renderClient(card);
  const open = $("#oc-open", card);
  if (open) open.onclick = async () => {
    try { await api("/lmm/clients/opencode/open", { body: {} }); }
    catch { toast("无法打开 OpenCode 配置目录，请检查路径和权限。"); }
  };
  if (data.takeover) $("#oc-takeover", card).onclick = () => write({ takeover: data.takeover });
  const toggle = $(".sync", card);
  if (toggle) toggle.onchange = () => {
    toggle.checked = enabled;
    write({ auto_sync: !enabled });
  };
  if (canSave) $("#" + saveId, card).onclick = () => write({});
  if (entries.length) $("#oc-copy", card).onclick = async () => {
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
// the view, with any sharing or compaction edits in progress, stays as it is.
document.addEventListener("change", async (e) => {
  if (e.target.id !== "autoload") return;
  const box = e.target;
  box.disabled = true;
  try {
    status = await api("/lmm/settings", { method: "PUT", body: { auto_load: box.checked } });
    toast(box.checked ? "已开启自动加载" : "仅显示已加载的模型");
    for (const card of [$("#open-webui"), $("#opencode")]) if (card) renderClient(card);
  } catch (err) { toast(err.message); box.checked = !box.checked; }
  finally { box.disabled = false; }
});
