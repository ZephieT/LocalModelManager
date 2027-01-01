// The desktop app's card: launch at login and notification switches. The app's commands are
// stubbed here; tools/smoke/desktop.py runs the real ones.

import assert from "node:assert/strict";
import { after, before, test } from "node:test";
import { assertNoErrors, openPage, startModeld } from "./harness.mjs";

let lmm;
before(async () => { lmm = await startModeld(); });
after(async () => { await lmm?.cleanup(); });

function fakeShell(over = {}) {
  const state = { autostart: false, autostart_unavailable: null, notifications: true, ...over };
  const calls = [];
  return {
    state, calls,
    commands: {
      update_state: () => { throw "no_shell"; },
      desktop_state: () => ({ ...state }),
      desktop_autostart: ({ on }) => {
        calls.push(["autostart", on]);
        if (over.fails) throw over.fails;
        return (state.autostart = on);
      },
      desktop_try_notification: () => { calls.push(["notification"]); },
    },
  };
}
const open = (shell) => openPage(lmm.base, { hash: "#system", shell: shell?.commands });
const saved = async () => (await (await fetch(lmm.base + "/lmm/status")).json()).desktop;
const put = (body) =>
  fetch(lmm.base + "/lmm/settings", { method: "PUT", headers: { "Content-Type": "application/json" }, body: JSON.stringify(body) });
function flip(page, id) {
  const box = page.$(id);
  box.checked = !box.checked;
  box.dispatchEvent(new page.window.Event("change", { bubbles: true }));
}

test("a browser has no desktop card", async () => {
  const page = await open(null);
  try {
    await page.waitFor(() => page.$("#multi"));
    await new Promise((r) => setTimeout(r, 200));
    assert.ok(!page.visible("#desktop-card"));
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
});

test("notification switches are saved and turning one on sends a sample", async () => {
  assert.deepEqual(await saved(), { notify_failures: true, notify_tuning: false });
  const shell = fakeShell();
  const page = await open(shell);
  try {
    await page.waitFor(() => page.visible("#desktop-card"));
    assert.ok(page.$("#notify-failures").checked && !page.$("#notify-tuning").checked && !page.$("#desktop-autostart").checked);

    flip(page, "#notify-tuning");
    await page.waitFor(async () => (await saved()).notify_tuning);
    await page.waitFor(() => shell.calls.length === 1);
    assert.deepEqual(shell.calls, [["notification"]]);
    await page.waitFor(() => page.text("#toast").includes("刚发了一条试试"));

    flip(page, "#notify-failures");
    await page.waitFor(async () => !(await saved()).notify_failures);
    assert.deepEqual(await saved(), { notify_failures: false, notify_tuning: true }, "one switch leaves the other alone");
    assert.equal(shell.calls.length, 1, "turning one off sends nothing");

    // Another window changes it; this one follows.
    await put({ desktop: { notify_failures: true } });
    await page.waitFor(() => page.$("#notify-failures").checked);
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
  // Survives a restart, and leaves other settings alone.
  await lmm.restart();
  assert.deepEqual(await saved(), { notify_failures: true, notify_tuning: true });
  assert.equal((await put({ desktop: { sound: true } })).status, 422, "an unknown preference is refused");
});

test("launch at login shows what the system says", async () => {
  const shell = fakeShell();
  const page = await open(shell);
  try {
    await page.waitFor(() => page.visible("#desktop-card"));
    flip(page, "#desktop-autostart");
    await page.waitFor(() => page.text("#toast").includes("以后登录时会自动启动"));
    assert.deepEqual(shell.calls, [["autostart", true]]);
    assert.ok(page.$("#desktop-autostart").checked && !page.$("#desktop-autostart").disabled);
    flip(page, "#desktop-autostart");
    await page.waitFor(() => page.text("#toast").includes("已关闭登录时自动启动"));
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
});

test("a copy that isn't installed says so, and a failed switch goes back", async () => {
  const blocked = await open(fakeShell({ autostart_unavailable: "not_installed" }));
  try {
    await blocked.waitFor(() => blocked.visible("#desktop-card"));
    assert.ok(blocked.$("#desktop-autostart").disabled);
    assert.match(blocked.text("#desktop-card"), /拖到“应用程序”文件夹/);
    assertNoErrors(assert, blocked);
  } finally {
    blocked.close();
  }
  const page = await open(fakeShell({ fails: "failed" }));
  try {
    await page.waitFor(() => page.visible("#desktop-card"));
    flip(page, "#desktop-autostart");
    await page.waitFor(() => page.text("#toast").includes("没有改成功"));
    await page.waitFor(() => !page.$("#desktop-autostart").checked && !page.$("#desktop-autostart").disabled);
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
});

test("a window on another process's gateway can't notify", async () => {
  const page = await open(fakeShell({ notifications: false }));
  try {
    await page.waitFor(() => page.visible("#desktop-card"));
    assert.ok(page.$("#notify-failures").disabled && page.$("#notify-tuning").disabled && !page.$("#desktop-autostart").disabled);
    assert.match(page.text("#desktop-card"), /不会发通知/);
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
});
