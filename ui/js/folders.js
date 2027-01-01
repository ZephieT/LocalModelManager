"use strict";
// The model folders view.
// Part of the built-in UI: index.html loads these files in order and they share one global scope.

async function pickPath(directory, title) {
  const T = window.__TAURI__;
  const options = { directory, title, multiple: false };
  return T.dialog?.open ? T.dialog.open(options) : T.core.invoke("plugin:dialog|open", { options });
}

const folderErrors = {
  missing: "找不到目录，请检查路径或连接外接磁盘。",
  permission: "没有读取权限，请在系统设置中允许访问该目录。",
  not_directory: "请选择存放模型的文件夹，不能直接添加文件。",
  unreadable: "无法读取目录，请检查磁盘和目录权限。",
  partial: "部分文件无法读取，请检查权限和文件链接。",
  limited: "文件数量超过扫描上限，请改选更具体的子目录。",
  absolute_path: "请输入完整路径，或使用 ~/ 指向个人目录。",
  duplicate: "该目录已在扫描列表中，请检查现有目录和自动检测的位置。",
  repair_settings: "设置文件需要修复，请到「本机状态」恢复配置。",
  stale: "目录列表已变化，请核对后再试。",
  save_failed: "无法保存，请检查配置目录的写入权限和可用空间。",
  in_use: "变更会影响已加载的模型，请先在「模型」页卸载相关模型。",
};

const folderForm = $("#folder-form");
const folderInput = $("#folder-path");
const folderFeedback = $("#folder-feedback");
const folderHelp = folderFeedback.textContent;
let folderBusy = false;

function folderMessage(message, warning = false) {
  setText(folderFeedback, message);
  folderFeedback.classList.toggle("fail", warning);
}

// editable = false leaves out the button (the first-run guide only shows the places).
function folderRow(folder, editable = true) {
  const { path, state, source, models: count, drafts } = folder;
  const names = { folder: "配置文件", huggingface: "Hugging Face", lmstudio: "LM Studio", engine: "引擎", "llama.cpp": "llama.cpp" };
  const title = path.split(/[\\/]/).filter(Boolean).pop() || path;
  const action = source === "app" ? "remove" : source === "folder" ? (state === "paused" ? "resume" : "pause") : null;
  const labels = { remove: "移除", pause: "暂停扫描", resume: "恢复扫描" };
  const results = [];
  if (count) results.push(`${count} 个模型`);
  if (drafts) results.push(`${drafts} 个草稿`);
  if (state === "paused") results.push("已暂停");
  if (state === "ok" && !results.length) results.push(action ? "没有发现新模型，请检查文件格式或其他目录是否已收录。" : "无新增模型");
  const absent = !action && state === "missing";
  if (absent) results.push("目录不存在");
  const warning = !absent && folderErrors[state];
  return `<div class="folder-row">
    <div class="folder-info">
      <div class="row"><strong>${esc(title)}</strong>${names[source] ? `<span class="muted small">${names[source]}</span>` : ""}</div>
      <div class="mono muted">${esc(path)}</div>
      <div class="small">${results.join("，")}${warning ? ` <span class="fail">${warning}</span>` : ""}</div>
    </div>
    ${action && editable ? `<button class="btn small ${action === "remove" ? "danger" : ""}" data-folder="${action}" data-path="${esc(path)}" aria-label="${labels[action]} ${esc(title)}">${labels[action]}</button>` : ""}
  </div>`;
}

function renderFolders({ folders }) {
  const manual = folders.filter(f => ["app", "folder"].includes(f.source));
  const automatic = folders.filter(f => !["app", "folder"].includes(f.source));
  setHtml($("#folder-list"), manual.length ? `<div class="card folder-card">
    <div class="row between"><h3>扫描目录</h3><a href="#models">查看模型</a></div>
    ${manual.map((f) => folderRow(f)).join("")}</div>` : "", () => folderInput);
  setHtml($("#folder-defaults"), automatic.map((f) => folderRow(f)).join(""));
}

async function refreshFolders() {
  if (folderBusy) return;
  try {
    const data = await api("/lmm/model-dirs");
    if (!folderBusy) {
      renderFolders(data);
      folderMessage(folderHelp);
    }
  } catch { folderMessage("无法获取模型目录，请检查后台服务后重新检测。", true); }
}

// Changes the scan list. Resolves to the new list and a message in the app's language;
// `failed` tells whether it was refused. After "stale" the list is read again.
async function changeFolders(action, path) {
  try {
    const data = await api("/lmm/model-dirs", { body: { action, path } });
    const count = data.folders.reduce((n, f) => n + f.models, 0);
    return { data, message: `扫描完成，已收录 ${count} 个本地主模型。` };
  } catch (e) {
    const data = e.code === "stale" ? await api("/lmm/model-dirs").catch(() => null) : null;
    return { data, failed: true, message: folderErrors[e.code] || "未能更新目录，请检查后台服务并重新检测。" };
  }
}

async function editFolder(action, path) {
  if (folderBusy) return;
  if (action === "remove" || action === "pause") {
    const label = action === "remove" ? "移除目录" : "暂停扫描";
    const ok = await ask(`${label}？\n${path}\n\n仅在此目录找到的模型会从列表中移除。磁盘文件和已保存的参数会保留。`,
      [{ label, value: true, danger: true }]);
    if (!ok) return;
  }
  folderBusy = true;
  folderMessage("正在扫描模型目录…");
  const controls = $("#view-folders").querySelectorAll("input, button");
  controls.forEach(el => { el.disabled = true; });
  try {
    const { data, failed, message } = await changeFolders(action, path);
    if (data) renderFolders(data);
    if (action === "add" && !failed) folderInput.value = "";
    folderMessage(message, failed);
    if (action === "add") folderInput.setAttribute("aria-invalid", String(!!failed));
    if (!failed) await tick();
  } finally {
    folderBusy = false;
    controls.forEach(el => { el.disabled = false; });
  }
}

folderForm.onsubmit = event => {
  event.preventDefault();
  if (folderInput.value.trim()) editFolder("add", folderInput.value.trim());
};
$("#folder-list").onclick = event => {
  const button = event.target.closest("[data-folder]");
  if (button) editFolder(button.dataset.folder, button.dataset.path);
};
if (window.__TAURI__?.core) {
  $("#folder-pick").classList.remove("hidden");
  $("#folder-pick").onclick = async () => {
    try {
      const path = await pickPath(true, "选择模型目录");
      if (path) folderInput.value = String(path);
    } catch { folderMessage("无法打开选择窗口，请直接填写目录路径。", true); }
  };
}
