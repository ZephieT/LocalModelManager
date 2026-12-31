"use strict";
// The system view's first card: check for a new version and, in the desktop app, install it.
// Part of the built-in UI: index.html loads these files in order and they share one global scope.
//
// Only the desktop app can install (commands in app/src-tauri/src/update.rs). In a browser,
// and in a copy that can't update itself, the card links to the release page.

const updateCommand = (name) => window.__TAURI__?.core?.invoke?.(name) ?? Promise.reject("no_shell");

// Why this copy can't install a release itself, and what went wrong while it tried.
const UPDATE_TEXT = {
  no_key: "这个版本没有开启应用内更新，请到发布页下载。",
  standalone: "这样运行的程序不能自己更新，请到发布页下载。",
  external_gateway: "这个窗口连着另外运行的后台程序，不能自己更新。请先退出它，或到发布页下载。",
  read_only: "请先把应用拖到“应用程序”文件夹，再从那里打开，才能在应用里更新。",
  no_manifest: "这个版本没有附带应用内更新包，请到发布页下载。",
  bad_manifest: "这个版本的更新信息有误，请到发布页下载。",
  no_package: "这个版本没有适合这台电脑的更新包。",
  bad_signature: "更新包没有通过签名校验，没有安装。请到发布页核对。",
  no_update: "没有发现更新的版本。",
  network: "下载更新时网络出错，请检查网络后重试。",
  install_failed: "更新没有装上，当前版本不受影响。可以重试，或到发布页下载。",
  cancelled: "已取消。",
};
const updateText = (code) => UPDATE_TEXT[code] || "更新没有完成，请重试，或到发布页下载。";
const megabytes = (b) => (b / 1e6).toFixed(1) + " MB";

const updateLink = $("#update-release");
const updateGo = $("#update-go");
const updateCancel = $("#update-cancel");
const updateSay = (text) => setText($("#update-result"), text);
const updateShow = (el, on) => el.classList.toggle("hidden", !on);

// The native window opens no new windows, so a release page goes to the default browser.
function openReleasePage(event) {
  const openUrl = window.__TAURI__?.opener?.openUrl;
  if (!openUrl || !event.currentTarget.href) return;
  event.preventDefault();
  openUrl(event.currentTarget.href).catch(() => toastError("无法打开浏览器，请到 GitHub 的 Releases 页面查看新版本。", 6000));
}
updateLink.onclick = openReleasePage;

// Offers one step; null hides the button.
function offerUpdateStep(label, run) {
  updateShow(updateGo, !!label);
  updateGo.textContent = label || "";
  updateGo.onclick = run || null;
}

// The text counts megabytes several times a second. Screen readers hear once that the download
// started and find the rest in a progress bar.
function sayDownload(s) {
  const on = s.phase === "downloading";
  const bar = $("#update-progress");
  if (on && bar.hidden) say(`正在下载更新${s.version ? " v" + s.version : ""}`);
  bar.hidden = !on;
  $("#update-result").setAttribute("aria-live", on ? "off" : "polite");
  if (!on) return;
  if (s.total) bar.setAttribute("aria-valuenow", Math.round(((s.received || 0) / s.total) * 100));
  else bar.removeAttribute("aria-valuenow");
}

// Shows a step under way. Only the desktop app knows it, so it survives a page reload.
function renderUpdate(s) {
  const under = ["downloading", "waiting", "installing"].includes(s.phase);
  $("#check-update").disabled = under;
  updateShow(updateCancel, s.phase === "downloading" || s.phase === "waiting");
  sayDownload(s);
  if (s.phase === "downloading") {
    offerUpdateStep(null);
    updateSay(`正在下载${s.version ? " v" + s.version : ""}…${s.received ? ` ${megabytes(s.received)}${s.total ? " / " + megabytes(s.total) : ""}` : ""}`);
  } else if (s.phase === "ready") {
    updateSay(`v${s.version} 已下载，签名校验通过。`);
    offerUpdateStep("重启并更新", installUpdate);
  } else if (s.phase === "waiting") {
    updateSay(s.active ? `还有 ${s.active} 个回答没结束，答完就重启。这期间不接新请求。` : "正在准备重启…");
    offerUpdateStep(s.active ? "不等了，现在重启" : null, () => updateCommand("update_now"));
  } else if (s.phase === "installing") {
    offerUpdateStep(null);
    updateSay(`正在卸载模型并安装 v${s.version}，应用马上重启…`);
  }
  return under;
}

// Follows a running step until it ends; `done` is what the command returned or threw.
async function followUpdate(step) {
  let ended = false;
  const done = step.then(() => null, (code) => code).finally(() => { ended = true; });
  while (!ended) {
    const s = await updateCommand("update_state").catch(() => null);
    if (s && !ended) renderUpdate(s);
    await Promise.race([done, new Promise((r) => setTimeout(r, 400))]);
  }
  return done;
}

async function downloadUpdate() {
  updateShow(updateLink, !!updateLink.getAttribute("href"));
  const failed = await followUpdate(updateCommand("update_download"));
  const s = await updateCommand("update_state");
  renderUpdate(s);
  if (!failed) return;
  updateSay(updateText(failed));
  offerUpdateStep("重新下载", downloadUpdate);
}

async function installUpdate() {
  const loaded = models.filter((m) => m.instance && ["ready", "loading"].includes(m.instance.state) && m.instance.managed !== false);
  const { jobs } = await api("/lmm/jobs").catch(() => ({ jobs: [] }));
  const job = jobs.some((j) => j.status === "running");
  const text = "更新会重启应用。"
    + (loaded.length ? "已加载的模型会先卸载，重启后要重新加载。" : "")
    + (job ? "正在进行的自动调参会取消，已测完的组合保留；测速和引擎测试会中断，要重新做。" : "")
    + "正在进行的回答会先等它结束，最多等 2 分钟，这期间不接新请求。";
  if (!await ask(text, [{ label: "重启并更新", value: true, primary: true }])) return;
  const failed = await followUpdate(updateCommand("update_install"));
  const s = await updateCommand("update_state");
  renderUpdate(s);
  if (failed === "still_answering") updateSay(`等了 2 分钟，还有 ${s.active} 个回答没结束，已恢复接收请求。可以稍后再更新。`);
  else if (failed === "cancelled") updateSay(`已取消重启，v${s.version} 的安装包留着，随时可以更新。`);
  else if (failed) updateSay(updateText(failed));
}

updateCancel.onclick = () => updateCommand("update_cancel");

$("#check-update").onclick = async (event) => {
  const button = event.currentTarget;
  button.disabled = true;
  updateShow(updateLink, false);
  updateLink.removeAttribute("href");
  offerUpdateStep(null);
  updateSay("正在检查…");
  // Null in a browser: no desktop app to install anything.
  const shell = await updateCommand("update_state").catch(() => null);
  try {
    const update = shell && !shell.unavailable ? await updateCommand("update_check") : (await api("/lmm/updates/check", { body: {} })).update;
    if (!update) {
      updateSay("没有发现更新的版本。");
      return;
    }
    if (update.url) updateLink.href = update.url;
    updateShow(updateLink, !!update.url);
    const why = shell && (shell.unavailable || (!update.in_app && "no_manifest"));
    if (shell?.phase === "ready" && shell.version === update.version) renderUpdate(shell);
    else {
      updateSay(`发现新版本 v${update.version}。${why ? UPDATE_TEXT[why] : ""}`);
      if (shell && !why) offerUpdateStep("下载更新", downloadUpdate);
    }
  } catch (e) {
    updateSay(typeof e === "string" && e !== "network" ? updateText(e) : "暂时无法检查更新，请检查网络后重试。");
  } finally {
    button.disabled = false;
  }
};

// After a restart, say how the update went; after a reload, pick up the step under way.
updateCommand("update_state").then(async (s) => {
  if (s.last?.installed) updateSay(`已更新到 v${s.last.version}。`);
  else if (s.last) updateSay(`上次更新到 v${s.last.version} 没有装上。可以重新检查更新，或到发布页下载。`);
  // The same as the line above, so it isn't spoken twice.
  if (s.last) showToast(s.last.installed ? `已更新到 v${s.last.version}` : `v${s.last.version} 没有装上，仍在使用原来的版本`, 6000);
  while (renderUpdate(s)) {
    await new Promise((r) => setTimeout(r, 500));
    s = await updateCommand("update_state");
  }
}).catch(() => {});
