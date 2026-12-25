// The "连接客户端" and "本机状态" views, config repair, the update check and the warning banner.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { chmod, readdir, readFile, rm, stat, writeFile } from "node:fs/promises";
import path from "node:path";
import { after, before, test } from "node:test";
import { assertNoErrors, openPage, startModeld } from "./harness.mjs";

let lmm;
before(async () => {
  lmm = await startModeld();
});
after(() => lmm?.cleanup());

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const askButton = (page, label) => page.$$("#ask-buttons button").find((b) => b.textContent === label);
const askOpen = (page) => !page.$("#ask").classList.contains("hidden");
const statusOf = async (base) => (await fetch(base + "/lmm/status")).json();
const exists = (p) => stat(p).then(() => true, () => false);
// Same formatting as the page: binary gigabytes, one decimal below 100 GiB.
const gib = (b) => (b / 1024 ** 3).toFixed(b >= 100 * 1024 ** 3 ? 0 : 1) + " GiB";
// Terms of a <dl class="kv">, as { dt: dd text }.
const kv = (el) => Object.fromEntries([...el.querySelectorAll("dt")].map((dt) => [dt.textContent.trim(), dt.nextElementSibling.textContent.trim()]));
const checking = (page, sel) => /正在检查配置/.test(page.text(sel) || "");

// ------------------------------------------------------------------ 连接客户端

test("the sharing card starts off and choosing models opens nothing on the network", async () => {
  const page = await openPage(lmm.base, { hash: "#connect" });
  try {
    const toggle = await page.waitFor(() => page.$("#sharing #lan-toggle"), { message: "sharing switch" });
    assert.match(page.text("#sharing h3"), /家庭局域网/);
    assert.equal(toggle.checked, false);
    assert.equal(page.text("#sharing .state").trim(), "已关闭");
    assert.ok(!page.$("#sharing #share-save"), "no options while off");
    assert.ok(!page.$("#sharing .warn-line"), "no errors: " + page.text("#sharing"));

    // Ticking the switch only shows the model choice; sharing starts on 开启共享.
    toggle.checked = true;
    toggle.dispatchEvent(new page.window.Event("change", { bubbles: true }));
    await page.waitFor(() => page.$("#sharing #share-save"), { message: "model choice" });
    assert.equal(page.text("#sharing .state").trim(), "选择共享模型");
    assert.equal(page.text("#sharing #share-save"), "开启共享");
    assert.ok(page.$("#sharing #share-save").disabled, "nothing to share without a model");
    assert.match(page.text("#sharing .lan-models"), /未找到可共享模型/);
    assert.match(page.text("#sharing"), /仅在可信家庭网络使用/);
    let sharing = await (await fetch(lmm.base + "/lmm/sharing")).json();
    assert.equal(sharing.enabled, false, "still off on the server");

    // Cancel goes back to the off state, still without a request that turns sharing on.
    page.click("#sharing #share-cancel");
    await page.waitFor(() => page.text("#sharing .state")?.trim() === "已关闭", { message: "off again" });
    assert.equal(page.$("#sharing #lan-toggle").checked, false);
    sharing = await (await fetch(lmm.base + "/lmm/sharing")).json();
    assert.equal(sharing.enabled, false);
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
});

test("on Windows the sharing card says what the firewall needs, until other devices get through", async () => {
  const page = await openPage(lmm.base, { hash: "#connect" });
  try {
    await page.waitFor(() => page.$("#sharing #lan-toggle"), { message: "sharing card" });
    // This test runs on any system, so the page gets a Windows manager's answers.
    let answer = { ...(await (await fetch(lmm.base + "/lmm/sharing")).json()), firewall: "not_allowed" };
    const real = page.window.fetch;
    page.window.fetch = (url, init) => (String(url) === "/lmm/sharing" ? Promise.resolve(Response.json(answer)) : real(url, init));
    const shows = async (change) => {
      answer = { ...answer, ...change };
      await page.window.eval("refreshSharing()");
      return page.$("#firewall-note");
    };

    // Off: nothing. Turning it on: what Windows is about to ask.
    assert.equal(await shows({}), null);
    const toggle = page.$("#lan-toggle");
    toggle.checked = true;
    toggle.dispatchEvent(new page.window.Event("change", { bubbles: true }));
    assert.match(page.text("#firewall-note"), /第一次开启时.*专用网络.*允许/);
    page.click("#share-cancel");

    // On, but not allowed yet: how to fix it.
    const note = await shows({ enabled: true, key_ready: true, addresses: ["http://192.168.1.2:11500"] });
    assert.match(note.textContent, /防火墙还没有允许本程序/);
    assert.ok(note.querySelector(".warn-line"));
    assert.equal(note.querySelectorAll("li").length, 3);
    // Windows didn't say: the same steps, without claiming there is a problem.
    assert.ok(!(await shows({ firewall: "unknown" })).querySelector(".warn-line"));
    assert.equal(await shows({ firewall: "allowed" }), null);
    // Other systems have no such firewall.
    assert.equal(await shows({ firewall: null }), null);
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
});

test("client cards finish checking and show the state of a machine without the clients", async () => {
  const page = await openPage(lmm.base, { hash: "#connect" });
  try {
    await page.waitFor(() => page.$("#open-webui .pill") && page.$("#opencode .pill"), { message: "both client cards checked" });
    assert.ok(!checking(page, "#open-webui") && !checking(page, "#opencode"), "no card still checking");

    // Open WebUI: the configured database does not exist.
    const web = page.$("#open-webui");
    assert.equal(web.querySelector("h3").textContent, "Open WebUI（本机）");
    assert.equal(web.querySelector(".pill").textContent, "未找到本机数据库");
    assert.ok(!web.querySelector(".pill").classList.contains("ok"));
    assert.match(web.textContent, /请先启动本机 Open WebUI，或选择已有的 webui\.db。/);
    assert.match(web.textContent, /missing\.db/, "configured database path");
    assert.ok(web.querySelector("#db-form input"), "path form outside the native window");
    assert.ok(web.querySelector("#client-retry"), "recheck button");
    assert.ok(!web.querySelector(".sync"), "no auto-sync switch without a database");
    assert.ok(web.textContent.includes(lmm.base + "/v1"), "manual connection address");

    // OpenCode: not installed, but a global config can be created with the local model.
    const code = page.$("#opencode");
    assert.equal(code.querySelector("h3").textContent, "OpenCode（本机）");
    assert.equal(code.querySelector(".pill").textContent, "未检测到本机安装");
    assert.match(code.textContent, /安装后可重新检测，也可以先创建全局配置。/);
    assert.equal(code.querySelector("#oc-save")?.textContent, "创建配置");
    assert.ok(code.querySelector("#oc-copy"), "copy config button");
    assert.ok(code.querySelector("#client-retry"), "recheck button");
    assert.match(code.querySelector("details summary").textContent, /^1 个模型$/);
    assert.match(code.querySelector(".oc-models").textContent, /Tiny Test/);
    assert.match(code.querySelector(".oc-models").textContent, /4,096 tokens/);
    assert.match(code.querySelector(".oc-config pre").textContent, /"baseURL": "http:\/\/127\.0\.0\.1:\d+\/v1"/);

    // Recheck draws the same state again.
    page.click(code.querySelector("#client-retry"));
    await page.waitFor(() => page.$("#opencode .pill")?.textContent === "未检测到本机安装", { message: "rechecked" });
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
});

test("the compaction card lists the local model once both clients are checked", async () => {
  const page = await openPage(lmm.base, { hash: "#connect" });
  try {
    const panel = await page.waitFor(() => (page.$("#compaction")?.hidden === false ? page.$("#compaction") : null), { message: "compaction card" });
    assert.equal(panel.querySelector("h3").textContent, "上下文压缩阈值");
    const rows = panel.querySelectorAll(".threshold-row");
    assert.equal(rows.length, 1);
    assert.match(rows[0].textContent, /Tiny Test/);
    assert.match(rows[0].textContent, /容量 4,096，阈值上限 4,095/);
    const input = rows[0].querySelector("input");
    assert.equal(input.name, "tiny-test-q4_k_m");
    assert.equal(input.max, "4095");
    assert.equal(input.placeholder, "客户端默认");
    assert.ok(!input.disabled);
    assert.match(panel.textContent, /本机自动同步已关闭。/);

    // Saving an empty value is refused in the page, before any request.
    rows[0].requestSubmit();
    await page.waitFor(() => page.text("#toast") === "请填写压缩阈值", { message: "empty threshold toast" });
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
});

test("the endpoints card lists the OpenAI, Anthropic and Ollama base URLs", async () => {
  const page = await openPage(lmm.base, { hash: "#connect" });
  try {
    const card = await page.waitFor(() => page.$("#connect .endpoints"), { message: "endpoints card" });
    assert.equal(card.querySelector("h3").textContent, "本机接口地址");
    const { gateway } = await statusOf(lmm.base);
    assert.deepEqual(kv(card), {
      OpenAI: gateway.openai_base_url,
      Anthropic: gateway.openai_base_url.replace(/\/v1$/, ""),
      Ollama: gateway.ollama_base_url,
      管理接口: gateway.ollama_base_url + "/lmm/…",
    });
    assert.equal(gateway.openai_base_url, lmm.base + "/v1");
    assert.equal(gateway.ollama_base_url, lmm.base);
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
});

// Writes only inside the temp config dir (XDG_CONFIG_HOME points there).
test("creating the OpenCode config asks first, then writes it and shows it connected", async () => {
  const page = await openPage(lmm.base, { hash: "#connect" });
  try {
    await page.waitFor(() => page.$("#opencode #oc-save"), { message: "create button" });
    const file = (await (await fetch(lmm.base + "/lmm/clients/opencode")).json()).path;
    assert.ok(file.startsWith(lmm.root), "config inside the temp dir: " + file);
    assert.equal(await exists(file), false);

    page.click("#opencode #oc-save");
    await page.waitFor(() => askOpen(page), { message: "confirm dialog" });
    assert.match(page.text("#ask-text"), /更新 providers\.lmm，包含 1 个模型/);
    assert.ok(page.text("#ask-text").includes(file), "dialog names the file");
    page.click(askButton(page, "取消"));
    assert.ok(!askOpen(page));
    await sleep(300);
    assert.equal(await exists(file), false, "cancel writes nothing");

    page.click("#opencode #oc-save");
    await page.waitFor(() => askButton(page, "写入配置"), { message: "write button" });
    page.click(askButton(page, "写入配置"));
    await page.waitFor(() => page.$("#opencode .pill")?.textContent === "已连接", { message: "connected state" });
    assert.ok(page.$("#opencode .pill").classList.contains("ok"));
    assert.equal(page.text("#toast"), "OpenCode 配置已写入。如列表未更新，请执行 /reload。");
    assert.ok(page.$("#opencode .sync"), "auto-sync switch once connected");
    assert.ok(!page.$("#opencode #oc-save"), "nothing left to create");
    const written = JSON.parse(await readFile(file, "utf8"));
    assert.equal(written.providers.lmm.settings.baseURL, lmm.base + "/v1");
    assert.ok(written.providers.lmm.models["tiny-test-q4_k_m"]);
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
});

// ------------------------------------------------------------------ 本机状态

test("the system view shows the machine, memory and config folder", async () => {
  const page = await openPage(lmm.base, { hash: "#system" });
  try {
    const info = await page.waitFor(() => page.$$("#system .card").find((c) => c.querySelector("h3")?.textContent === "系统信息"), { message: "system info" });
    const s = await statusOf(lmm.base);
    const h = s.hardware;
    const rows = kv(info.querySelector("dl"));
    assert.equal(rows["系统"].replace(/\s+/g, " "), `${h.os} ${h.os_version || ""} ${h.arch}`.replace(/\s+/g, " "));
    assert.equal(rows["处理器"], `${h.cpu}（${h.cpu_cores} 核）`);
    assert.match(rows["内存"], new RegExp(`^${gib(h.total_memory_bytes).replace(".", "\\.")}，可用 [\\d.]+ GiB`));
    assert.equal(rows["模型内存上限"], gib(s.memory.budget_bytes));
    assert.equal(info.querySelector("dd code").textContent, lmm.root);
    assert.ok(page.$("#open-config"), "open folder button");
    assert.equal(!!rows["专用显存"], !!h.gpu);
    const services = page.$$("#system .card").find((c) => c.querySelector("h3")?.textContent === "外部服务");
    assert.match(services.textContent, /未检测到外部服务/);
    assert.ok(page.$("#recovery").hidden, "no repair card with healthy config");
    assert.equal(page.$("#recovery").dataset.issues, "[]");
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
});

test("a config folder a newer version used gets a note in the system view", async () => {
  const file = path.join(lmm.root, "settings.json");
  const before = await readFile(file, "utf8").catch(() => null);
  await writeFile(file, JSON.stringify({ ...JSON.parse(before || "{}"), schema_version: 99, from_a_newer_version: true }));
  const page = await openPage(lmm.base, { hash: "#system" });
  try {
    await page.waitFor(() => page.$("#config-newer"), { message: "newer config note" });
    assert.match(page.text("#config-newer"), /更新版本的管理器用过/);
    assert.equal((await statusOf(lmm.base)).config_schema.newer, true);
    assertNoErrors(assert, page);
  } finally {
    page.close();
    if (before === null) await rm(file, { force: true });
    else await writeFile(file, before);
  }
});

test("a corrupt config file shows the repair card; reset and restore clear it", async () => {
  const profiles = path.join(lmm.root, "profiles.json");
  const compaction = path.join(lmm.root, "compaction.json");
  const page = await openPage(lmm.base, { hash: "#system" });
  try {
    await page.waitFor(() => page.$("#recovery"), { message: "system view" });
    assert.ok(page.$("#recovery").hidden);
    // profiles.json has no backup; compaction.json has a valid one.
    await writeFile(profiles, "{ not json");
    await writeFile(compaction, "[1, 2");
    await writeFile(compaction + ".bak", '{"tiny-test-q4_k_m": 2048}');

    // The page polls /lmm/status and redraws the card when the issues change.
    await page.waitFor(() => page.$("#recovery").hidden === false && page.$$("#recovery .repair").length === 2, { message: "repair card", timeout: 15000 });
    assert.equal(page.text("#recovery h3"), "修复配置");
    assert.match(page.text("#recovery"), /共享和自动同步已暂停/);
    const row = (name) => page.$$("#recovery .repair").find((r) => r.querySelector("code").textContent === name);
    assert.match(row("profiles.json").textContent, /格式损坏/);
    assert.ok(row("profiles.json").querySelector('[data-action="reset"]'), "reset button");
    assert.ok(!row("profiles.json").querySelector('[data-action="restore"]'), "no restore without a backup");
    assert.equal(row("compaction.json").querySelector('[data-action="restore"]').textContent, "恢复备份");
    assert.equal(row("compaction.json").querySelector('[data-action="reset"]').textContent, "重置");

    // Reset: the dialog names the file; cancelling changes nothing.
    page.click(row("profiles.json").querySelector('[data-action="reset"]'));
    await page.waitFor(() => askOpen(page), { message: "confirm dialog" });
    assert.equal(page.text("#ask-text"), "确认对 profiles.json 执行「重置」？原文件将另存到配置目录。");
    page.click(askButton(page, "取消"));
    await sleep(200);
    assert.equal(await readFile(profiles, "utf8"), "{ not json", "cancel keeps the file");

    page.click(row("profiles.json").querySelector('[data-action="reset"]'));
    await page.waitFor(() => askButton(page, "重置"), { message: "reset button in dialog" });
    page.click(askButton(page, "重置"));
    await page.waitFor(() => page.$$("#recovery .repair").length === 1, { message: "profiles row gone" });
    assert.equal(page.text("#toast"), "配置已更新，请检查设置后重新开启共享。");
    assert.ok(row("compaction.json"), "the other file still needs repair");
    assert.equal(await exists(profiles), false, "reset removes the damaged file");
    const files = await readdir(lmm.root);
    assert.ok(files.some((f) => f.startsWith("profiles.json.damaged-")), "damaged copy kept: " + files.join(", "));

    // Restore puts the backup back and hides the card.
    page.click(row("compaction.json").querySelector('[data-action="restore"]'));
    await page.waitFor(() => askButton(page, "恢复备份"), { message: "restore button in dialog" });
    page.click(askButton(page, "恢复备份"));
    await page.waitFor(() => page.$("#recovery").hidden, { message: "repair card hidden" });
    assert.equal(await readFile(compaction, "utf8"), '{"tiny-test-q4_k_m": 2048}');
    assert.deepEqual((await statusOf(lmm.base)).config_issues, []);
    assertNoErrors(assert, page);
  } finally {
    page.close();
    for (const f of await readdir(lmm.root)) if (/^(profiles|compaction)\.json/.test(f)) await rm(path.join(lmm.root, f), { force: true });
  }
});

// modeld asks GitHub's releases API with a 15 s limit, so this ends without network too.
test("check for updates ends in a result and enables the button again", { timeout: 40000 }, async () => {
  const page = await openPage(lmm.base, { hash: "#system" });
  try {
    const button = page.$("#check-update");
    assert.equal(button.textContent, "检查更新");
    page.click(button);
    assert.ok(button.disabled, "disabled while checking");
    assert.equal(page.text("#update-result"), "正在检查…");
    await page.waitFor(() => !button.disabled, { timeout: 30000, message: "check finished" });
    const result = page.text("#update-result");
    const found = /^发现新版本 v\d+\.\d+\.\d+.*。$/.test(result);
    assert.ok(found || result === "没有发现更新的版本。" || result === "暂时无法检查更新，请检查网络后重试。", "result: " + result);
    const link = page.$("#update-release");
    assert.equal(link.classList.contains("hidden"), !found, "release link only with a new version");
    if (found) assert.match(link.href, /^https:\/\/github\.com\//);
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
});

// ------------------------------------------------------------------ warning banner

test("the models view warns about config files that need repair", async () => {
  const sync = path.join(lmm.root, "opencode-sync.json");
  const page = await openPage(lmm.base);
  try {
    await page.waitFor(() => page.card("tiny-test-q4_k_m"));
    assert.ok(page.$("#sys-warn").classList.contains("hidden"), "no banner at first: " + page.text("#sys-warn"));
    await writeFile(sync, "not json");
    await page.waitFor(() => !page.$("#sys-warn").classList.contains("hidden"), { message: "banner", timeout: 15000 });
    assert.equal(page.text("#sys-warn"), "配置文件需要修复，共享和客户端同步已暂停。请到「本机状态」查看。");
    await rm(sync);
    await page.waitFor(() => page.$("#sys-warn").classList.contains("hidden"), { message: "banner gone", timeout: 15000 });
    assertNoErrors(assert, page);
  } finally {
    page.close();
    await rm(sync, { force: true });
  }
});

// Its own modeld: the stale-engine check runs only when modeld starts. The "engine" is a
// shell script this test starts; running.json says a manager that has exited started it.
test("engines left by a crashed manager are stopped and reported in the banner", { timeout: 60000, skip: process.platform === "win32" && "uses a POSIX shell and process groups" }, async () => {
  const other = await startModeld();
  let stale = null;
  try {
    await other.stop();
    const script = path.join(other.root, "stale-engine");
    await writeFile(script, "#!/bin/sh\nsleep 300\n");
    await chmod(script, 0o755);
    // Its own process group, so stopping the group reaches only this script and its sleep.
    stale = spawn("/bin/sh", [script], { detached: true, stdio: "ignore" });
    const gone = once(stale, "exit");
    const dead = spawn(process.execPath, ["-e", ""], { stdio: "ignore" });
    await once(dead, "exit");
    const record = { pid: stale.pid, model_id: "tiny-test-q4_k_m", engine_id: "fake", port: null, program: script, started: 0, manager_pid: dead.pid, manager_started: 0 };
    await writeFile(path.join(other.root, "running.json"), JSON.stringify({ engines: [record] }));

    await other.restart();
    await Promise.race([gone, sleep(5000).then(() => assert.fail("the stale engine is still running"))]);
    assert.equal(await exists(path.join(other.root, "running.json")), false, "record removed");

    const page = await openPage(other.base);
    try {
      await page.waitFor(() => !page.$("#sys-warn").classList.contains("hidden"), { message: "banner" });
      assert.equal(page.text("#sys-warn"), "已停止上次异常退出后残留的tiny-test-q4_k_m。");
      assert.ok(!page.$("#sys-warn [data-stray]"), "no stop button for an engine already stopped");
      assertNoErrors(assert, page);
    } finally {
      page.close();
    }
  } finally {
    if (stale && stale.exitCode === null && stale.signalCode === null) process.kill(-stale.pid, "SIGKILL");
    await other.cleanup();
  }
});
