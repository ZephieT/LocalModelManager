"use strict";
// The system view's card about the desktop app: launch at login and system notifications.
// Part of the built-in UI: index.html loads these files in order and they share one global scope.
//
// Only the desktop app has it (commands in app/src-tauri/src/desktop.rs). Launch at login is
// read from the system each time and never saved here; the notification switches are in
// settings.json.

const desktopCommand = (name, args) => window.__TAURI__?.core?.invoke?.(name, args) ?? Promise.reject("no_shell");

const NOTIFY_FIELDS = { "notify-failures": "notify_failures", "notify-tuning": "notify_tuning" };

// Why this copy can't start at login, and what went wrong while switching it.
const AUTOSTART_TEXT = {
  not_installed: "请先把应用拖到“应用程序”文件夹，再从那里打开，才能登录时自动启动。",
  failed: "没有改成功，请到系统设置里查看登录项（Windows 上是“启动”）。",
};

async function renderDesktopCard() {
  const shell = await desktopCommand("desktop_state").catch(() => null);
  const card = $("#desktop-card");
  if (!shell || !card) return;
  const blocked = shell.autostart_unavailable;
  // An entry another copy made can still be switched off.
  const locked = shell.autostart === null || (blocked && !shell.autostart);
  card.innerHTML = `<h3>桌面应用</h3>
    <div class="desktop-options">
      <div class="setting"><label class="switch-row"><input type="checkbox" class="switch" id="desktop-autostart" ${shell.autostart ? "checked" : ""} ${locked ? "disabled" : ""}> 登录时自动启动</label>
      <p class="small muted">${esc(blocked ? AUTOSTART_TEXT[blocked] || AUTOSTART_TEXT.failed
        : shell.autostart === null ? "读不到系统的登录项，暂时不能修改。"
        : "启动后不弹出窗口，也不加载模型。要用时点菜单栏或任务栏里的图标。")}</p></div>
      <div class="setting"><label class="switch-row"><input type="checkbox" class="switch" id="notify-failures" ${shell.notifications ? "" : "disabled"}> 模型加载失败或出错时通知我</label></div>
      <div class="setting"><label class="switch-row"><input type="checkbox" class="switch" id="notify-tuning" ${shell.notifications ? "" : "disabled"}> 测速和自动调参完成时通知我</label>
      <p class="small muted">${shell.notifications ? "只在你没看着这个窗口时通知。收不到的话，请到系统的通知设置里允许本应用。"
        : "这个窗口连着另外运行的后台程序，不会发通知。"}</p></div>
    </div>`;
  card.hidden = false;
  syncDesktopCard();
}

// Shows values changed in another window or through the API.
function syncDesktopCard() {
  for (const [id, key] of Object.entries(NOTIFY_FIELDS)) {
    const box = $(`#${id}`);
    if (box && !box.dataset.saving) box.checked = !!status?.desktop?.[key];
  }
}

document.addEventListener("change", async (e) => {
  const box = e.target;
  if (box.id !== "desktop-autostart") return;
  const on = box.checked;
  box.disabled = true;
  try {
    box.checked = await desktopCommand("desktop_autostart", { on });
    toast(box.checked ? "以后登录时会自动启动" : "已关闭登录时自动启动");
    box.disabled = false;
  } catch (code) {
    toastError(AUTOSTART_TEXT[code] || AUTOSTART_TEXT.failed, 6000);
    await renderDesktopCard();
  }
});

document.addEventListener("change", async (e) => {
  const box = e.target;
  const key = NOTIFY_FIELDS[box.id];
  if (!key) return;
  const on = box.checked;
  box.dataset.saving = "1";
  try {
    status = await api("/lmm/settings", { method: "PUT", body: { desktop: { [key]: on } } });
    // The first notification is also what makes macOS ask for permission, so it comes now
    // and not with the first failure.
    if (on) await desktopCommand("desktop_try_notification").catch(() => {});
    toast(on ? "已开启，刚发了一条试试。没看到的话，请到系统的通知设置里允许本应用。" : "已关闭这类通知", on ? 6000 : undefined);
  } catch (err) { toastError(err.message, 6000); }
  delete box.dataset.saving;
  syncDesktopCard();
});
