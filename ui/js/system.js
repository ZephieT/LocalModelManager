"use strict";
// The system view: version and update check, machine info, settings, config repair.
// Part of the built-in UI: index.html loads these files in order and they share one global scope.

// The native window opens no new windows, so a release page goes to the default browser.
$("#update-release").onclick = (event) => {
  const openUrl = window.__TAURI__?.opener?.openUrl;
  if (!openUrl || !event.currentTarget.href) return;
  event.preventDefault();
  openUrl(event.currentTarget.href).catch(() => toast("无法打开浏览器，请到 GitHub 的 Releases 页面查看新版本。", 6000));
};

$("#check-update").onclick = async (event) => {
  const button = event.currentTarget;
  const result = $("#update-result");
  const link = $("#update-release");
  button.disabled = true;
  link.classList.add("hidden");
  link.removeAttribute("href");
  result.textContent = "正在检查…";
  try {
    const { update } = await api("/lmm/updates/check", { body: {} });
    if (update === null) {
      result.textContent = "没有发现更新的版本。";
    } else {
      result.textContent = `发现新版本 v${update.version}。`;
      link.href = update.url;
      link.classList.remove("hidden");
    }
  } catch {
    result.textContent = "暂时无法检查更新，请检查网络后重试。";
  } finally {
    button.disabled = false;
  }
};

function renderSystem() {
  if (!status) return;
  const h = status.hardware;
  const running = status.running_servers || [];
  $("#system").innerHTML = `
    <div id="recovery" class="glass card" hidden></div>
    <div class="glass card"><h3>系统信息</h3><dl class="kv">
      <dt>系统</dt><dd>${esc(h.os)} ${esc(h.os_version || "")} ${esc(h.arch)}</dd>
      <dt>处理器</dt><dd>${esc(h.cpu)}（${h.cpu_cores} 核）</dd>
      ${h.gpu ? `<dt>专用显存</dt><dd>${esc(h.gpu.name)}，${gb(h.gpu.total_bytes)}</dd>` : ""}
      <dt>内存</dt><dd>${gb(h.total_memory_bytes)}，可用 <span id="system-available">${gb(status.memory.available_bytes)}</span>${h.unified_memory ? "（统一内存）" : ""}</dd>
      <dt>模型内存上限</dt><dd>${gb(status.memory.budget_bytes)}</dd>
      ${status.memory.other_programs?.length ? `<dt>其他程序的模型</dt><dd id="other-programs">${esc(programsText(status.memory.other_programs))}（${status.memory.other_programs_counted ? "加载时会从上限里扣除" : "只显示，不扣除"}）</dd>` : ""}
      <dt>模型加载</dt><dd><label title="关闭后，加载新模型会卸载当前模型"><input type="checkbox" id="multi" ${status.max_loaded_models === 1 ? "" : "checked"}>
        允许同时加载多个模型</label></dd>
      ${residencySettings()}
      <dt>配置目录</dt><dd><code>${esc(status.config_dir)}</code> <button class="btn small" id="open-config">打开目录</button>
        ${status.config_schema?.newer ? `<div class="small warn-line" id="config-newer">这个配置目录被更新版本的管理器用过，部分设置可能不生效。新版本的设置会保留，回到新版本后照常使用。</div>` : ""}</dd></dl></div>
    <div class="glass card"><h3>外部服务</h3>
      ${running.length ? `<table><tr><th>端口</th><th>类型</th><th>模型</th></tr>${running.map((s) => `<tr><td>${s.port}</td><td>${esc(s.kind)}</td><td>${esc((s.models || []).join(", "))}</td></tr>`).join("")}</table>` : `<p class="muted">未检测到外部服务</p>`}</div>`;
  $("#open-config").onclick = async () => {
    try { await api("/lmm/config/open", { body: {} }); }
    catch { toast("无法打开目录，请按上方路径手动打开。"); }
  };
  const recovery = $("#recovery");
  const issues = status.config_issues || [];
  recovery.dataset.issues = JSON.stringify(issues);
  recovery.hidden = !issues.length;
  recovery.innerHTML = `<h3>修复配置</h3>
    <p class="muted">共享和自动同步已暂停。恢复或重置会保留损坏的原文件。</p>
    ${issues.map(item => `<div class="row repair">
      <code>${esc(item.name)}</code><span class="warn-line">${item.reason === "invalid" ? "格式损坏" : "无法读取，请检查权限"}</span>
      <span class="spacer"></span>
      ${item.backup ? `<button class="btn small" data-file="${esc(item.name)}" data-action="restore">恢复备份</button>` : ""}
      <button class="btn small danger" data-file="${esc(item.name)}" data-action="reset">重置</button>
    </div>`).join("")}`;
  recovery.onclick = async (event) => {
    const button = event.target.closest("[data-file]");
    if (!button) return;
    const { file: name, action } = button.dataset;
    if (!await ask(`确认对 ${name} 执行「${button.textContent}」？原文件将另存到配置目录。`,
      [{ label: button.textContent, value: true, danger: action === "reset" }])) return;
    try {
      status = await api("/lmm/config/recover", { body: { name, action } });
      renderSystem();
      toast("配置已更新，请检查设置后重新开启共享。");
    } catch { toast("恢复失败，请打开配置目录核对文件和读写权限。"); }
  };
}

document.addEventListener("change", async (e) => {
  if (e.target.id !== "multi") return;
  try {
    status = await api("/lmm/settings", { method: "PUT", body: { max_loaded_models: e.target.checked ? 0 : 1 } });
    toast(e.target.checked ? "已允许同时加载多个模型" : "以后一次只加载一个模型");
  } catch (err) { toast(err.message); e.target.checked = !e.target.checked; }
});
