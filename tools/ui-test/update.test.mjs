// In-app updates: what the update card shows for each step the desktop app reports.
// The app's commands are stubbed here; tools/smoke/updater.sh runs the real ones.

import assert from "node:assert/strict";
import { after, before, test } from "node:test";
import { assertNoErrors, openPage, startModeld } from "./harness.mjs";

let lmm;
before(async () => { lmm = await startModeld(); });
after(async () => { await lmm?.cleanup(); });

const URL_NEW = "https://github.com/ZephieT/LocalModelManager/releases/tag/v9.0.0-beta.2";

// A desktop app whose steps the test ends by hand.
function fakeShell(over = {}) {
  const state = { unavailable: null, phase: "idle", version: null, received: 0, total: null, active: 0, last: null, ...over.state };
  const calls = [];
  const pending = {};
  const step = (name) => () => new Promise((resolve, reject) => { calls.push(name); pending[name] = { resolve, reject }; });
  const note = (name) => () => { calls.push(name); };
  return {
    state, calls, pending,
    commands: {
      update_state: () => ({ ...state }),
      update_check: () => ({ version: "9.0.0-beta.2", url: URL_NEW, in_app: true, ...over.found }),
      update_download: step("download"),
      update_install: step("install"),
      update_cancel: note("cancel"),
      update_now: note("now"),
    },
  };
}
const open = (shell) => openPage(lmm.base, { hash: "#system", shell: shell.commands });
const said = (page, text) => page.waitFor(() => page.text("#update-result").includes(text), { message: `"${text}", got: ${page.text("#update-result")}` });
const askButton = (page, label) => page.visible("#ask") && [...page.$$("#ask-buttons button")].find((b) => b.textContent === label);

test("an update is downloaded, waits for running answers and can be cancelled", async () => {
  const shell = fakeShell();
  const page = await open(shell);
  try {
    page.click("#check-update");
    await said(page, "发现新版本 v9.0.0-beta.2。");
    assert.equal(page.$("#update-release").href, URL_NEW);
    assert.equal(page.text("#update-go"), "下载更新");

    page.click("#update-go");
    Object.assign(shell.state, { phase: "downloading", version: "9.0.0-beta.2", received: 4_200_000, total: 15_000_000 });
    await said(page, "正在下载 v9.0.0-beta.2… 4.2 MB / 15.0 MB");
    assert.ok(page.$("#check-update").disabled && page.visible("#update-cancel") && !page.visible("#update-go"));
    // Screen readers get a progress bar instead of every new number.
    assert.equal(page.$("#update-progress").getAttribute("aria-valuenow"), "28");
    assert.equal(page.$("#update-result").getAttribute("aria-live"), "off");
    shell.state.phase = "ready";
    shell.pending.download.resolve();
    await said(page, "v9.0.0-beta.2 已下载，签名校验通过。");
    assert.ok(!page.visible("#update-cancel") && !page.$("#check-update").disabled);

    // Nothing restarts before the user says so.
    page.click("#update-go");
    await page.waitFor(() => askButton(page, "重启并更新"));
    assert.match(page.text("#ask-text"), /最多等 2 分钟/);
    page.click(askButton(page, "取消"));
    assert.deepEqual(shell.calls, ["download"]);

    page.click("#update-go");
    page.click(await page.waitFor(() => askButton(page, "重启并更新")));
    Object.assign(shell.state, { phase: "waiting", active: 2 });
    await said(page, "还有 2 个回答没结束");
    page.click("#update-cancel");
    shell.state.phase = "ready";
    shell.pending.install.reject("cancelled");
    await said(page, "已取消重启");
    assert.equal(page.text("#update-go"), "重启并更新");

    page.click("#update-go");
    page.click(await page.waitFor(() => askButton(page, "重启并更新")));
    shell.state.phase = "waiting";
    await said(page, "还有 2 个回答没结束");
    page.click("#update-go"); // 不等了，现在重启
    shell.state.phase = "installing";
    await said(page, "应用马上重启");
    assert.ok(!page.visible("#update-go") && !page.visible("#update-cancel"));
    assert.deepEqual(shell.calls, ["download", "install", "cancel", "install", "now"]);
    // Let the step end, or the page keeps asking for its state.
    shell.state.phase = "ready";
    shell.pending.install.reject("install_failed");
    await said(page, "更新没有装上，当前版本不受影响");
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
});

test("a download that fails says why and can be tried again", async () => {
  const shell = fakeShell();
  const page = await open(shell);
  try {
    page.click("#check-update");
    await said(page, "发现新版本");
    page.click("#update-go");
    await page.waitFor(() => shell.pending.download);
    shell.pending.download.reject("bad_signature");
    await said(page, "没有通过签名校验，没有安装");
    assert.equal(page.text("#update-go"), "重新下载");
    assert.ok(page.visible("#update-release"), "the release page stays within reach");
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
});

test("a release without an in-app package only links to its page", async () => {
  const page = await open(fakeShell({ found: { in_app: false } }));
  try {
    page.click("#check-update");
    await said(page, "没有附带应用内更新包");
    assert.ok(!page.visible("#update-go") && page.visible("#update-release"));
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
});

test("a copy that can't update itself never offers to install", { timeout: 40000 }, async () => {
  // This one asks GitHub through modeld, so the result depends on the network.
  const page = await open(fakeShell({ state: { unavailable: "no_key" } }));
  try {
    page.click("#check-update");
    await page.waitFor(() => page.text("#update-result") !== "正在检查…" && !page.$("#check-update").disabled, { timeout: 30000 });
    assert.ok(!page.visible("#update-go"));
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
});

test("after the restart the card says how the update went, and a reload picks up a running step", async () => {
  for (const [last, text] of [
    [{ version: "9.0.0-beta.2", installed: true }, "已更新到 v9.0.0-beta.2。"],
    [{ version: "9.0.0-beta.2", installed: false }, "没有装上"],
  ]) {
    const page = await open(fakeShell({ state: { last } }));
    try {
      await said(page, text);
      assertNoErrors(assert, page);
    } finally {
      page.close();
    }
  }
  const shell = fakeShell({ state: { phase: "downloading", version: "9.0.0-beta.2", received: 1e6 } });
  const page = await open(shell);
  try {
    await said(page, "正在下载 v9.0.0-beta.2… 1.0 MB");
    shell.state.phase = "ready";
    await said(page, "已下载，签名校验通过");
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
});
