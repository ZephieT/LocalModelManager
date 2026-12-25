// The engines view: adding a command engine through the wizard, connecting an external
// OpenAI-compatible service, the program path form, and the drawer's speed test and tuning.
import assert from "node:assert/strict";
import { once } from "node:events";
import { chmod, copyFile, readFile, readdir } from "node:fs/promises";
import { createServer } from "node:http";
import path from "node:path";
import { after, before, test } from "node:test";
import { assertNoErrors, openPage, startModeld } from "./harness.mjs";

const MODEL = "tiny-test-q4_k_m";
const LOAD = { timeout: 20000 };

let lmm;
before(async () => {
  lmm = await startModeld();
});
after(() => lmm?.cleanup());

const json = async (p) => (await fetch(lmm.base + p)).json();
const askButton = (page, label) => page.$$("#ask-buttons button").find((b) => b.textContent === label);
const wzButton = (page, action) => page.$(`#wizard-box [data-wz="${action}"]`);
const state = (page, id) => page.card(id)?.querySelector(".state")?.textContent.trim();

async function unloadAll() {
  const { models } = await json("/lmm/models");
  for (const m of models.filter((m) => m.instance)) {
    await fetch(`${lmm.base}/lmm/models/${m.id}/unload`, { method: "POST", headers: { "Content-Type": "application/json" }, body: "{}" });
  }
}

// Fills one of the wizard's step 2 fields the way typing does (input event, then compose).
function fillField(page, field, value) {
  page.type(`#wizard-box [data-f="${field}"]`, value);
}

test("the wizard adds a local command engine after a test launch", async () => {
  // A second copy of the fake engine, so the new engine has its own program.
  const program = path.join(lmm.root, "my-engine");
  await copyFile(path.join(lmm.root, "fake-engine"), program);
  await chmod(program, 0o755);

  const page = await openPage(lmm.base, { hash: "#engines" });
  try {
    await page.waitFor(() => page.text("#engines").includes("Fake engine"));
    page.click("#add-engine");
    await page.waitFor(() => page.$('#wizard-box [data-preset="custom"]'), { message: "custom preset" });
    page.click('#wizard-box [data-preset="custom"]');
    await page.waitFor(() => page.$('#wizard-box [data-f="name"]'), { message: "step 2 form" });
    assert.ok(page.$(".wz-steps li.on").textContent.includes("填写"));

    fillField(page, "name", "Wizard Test");
    // The id follows the name until the user edits it.
    assert.equal(page.$('#wizard-box [data-f="id"]').value, "wizard-test");
    fillField(page, "program", program);
    fillField(page, "args", "{model_path} --port {port}");
    fillField(page, "health_path", "/health");
    // Compose runs after a short pause and writes the TOML preview.
    await page.waitFor(() => /id = "wizard-test"/.test(page.$("#wz-toml")?.value || "") && /"--port"/.test(page.$("#wz-toml").value), {
      message: "composed manifest",
    });
    assert.match(page.$("#wz-toml").value, /health_path = "\/health"/);
    assert.ok(!wzButton(page, "next").disabled, "next enabled after a valid compose");

    page.click(wzButton(page, "next"));
    await page.waitFor(() => page.$("#wz-model"), { message: "test launch step" });
    assert.ok(page.$(".wz-steps li.on").textContent.includes("试启动"), "on the test step: " + page.text(".wz-steps li.on"));
    const option = page.$$("#wz-model option").find((o) => o.value === MODEL);
    assert.ok(option, "the tiny model is offered for the test");
    page.$("#wz-model").value = MODEL;
    page.$("#wz-model").dispatchEvent(new page.window.Event("change", { bubbles: true }));
    assert.equal(wzButton(page, "next").textContent, "跳过测试");

    page.click(wzButton(page, "test"));
    await page.waitFor(() => page.$("#wizard-box .wz-result"), { ...LOAD, message: "test launch result" });
    const result = page.$("#wizard-box .wz-result");
    assert.ok(result.classList.contains("ok"), "test launch failed: " + result.textContent);
    assert.match(result.textContent, /试启动成功，进程已停止/);
    assert.match(result.textContent, new RegExp(program.replace(/[.]/g, "\\.")));
    assert.match(result.textContent, /启动耗时/);
    assert.equal(wzButton(page, "next").textContent, "下一步");
    assert.equal(wzButton(page, "test").textContent, "再试一次");
    // The test launch stops its process: nothing stays loaded.
    const { models } = await json("/lmm/models");
    assert.ok(!models.some((m) => m.instance), "no model left running after the test");

    page.click(wzButton(page, "next"));
    await page.waitFor(() => wzButton(page, "save"), { message: "save step" });
    const summary = page.text("#wizard-box .wz-summary");
    assert.match(summary, /Wizard Test/);
    assert.match(summary, /试启动成功/);
    assert.match(summary, /engines\/wizard-test\.toml/);

    page.click(wzButton(page, "save"));
    await page.waitFor(() => page.text("#wizard-box .wz-result.ok b") === "已保存", { message: "saved" });
    assert.equal(page.text("#toast"), "已保存");
    assert.match(page.text("#wizard-box .wz-result"), new RegExp(program.replace(/[.]/g, "\\.")), "saved engine found its program");

    page.click(wzButton(page, "close"));
    assert.ok(page.$("#wizard").classList.contains("hidden"));
    await page.waitFor(() => page.$('[data-eng-edit="wizard-test"]'), { message: "new engine row" });
    const row = page.$('[data-eng-edit="wizard-test"]').closest(".engine-row");
    assert.match(row.textContent, /Wizard Test/);
    assert.match(row.textContent, /自定义/);
    assert.ok(row.querySelector('[data-eng-del="wizard-test"]'), "delete button on the user engine");
    assert.ok(row.querySelector(".dot.ready"), "engine shows as installed");

    const files = await readdir(path.join(lmm.root, "engines"));
    assert.ok(files.includes("wizard-test.toml"), "manifest saved: " + files.join(", "));
    const toml = await readFile(path.join(lmm.root, "engines/wizard-test.toml"), "utf8");
    assert.match(toml, /name = "Wizard Test"/);
    assert.match(toml, /"\{model_path\}"/);
    const engines = await json("/lmm/engines");
    const saved = engines.status.find((e) => e.id === "wizard-test");
    assert.ok(saved?.installed, "daemon sees the new engine as installed");
    assert.equal(saved.path, program);
    assertNoErrors(assert, page);
  } finally {
    page.close();
    await unloadAll();
  }
});

test("an external OpenAI-compatible service is tested, saved, listed and deleted", async () => {
  // A tiny stand-in for another server's /v1/models.
  const server = createServer((req, res) => {
    if (req.method === "GET" && req.url === "/v1/models") {
      res.writeHead(200, { "Content-Type": "application/json" });
      res.end(JSON.stringify({ object: "list", data: [{ id: "elsewhere-model", object: "model" }] }));
      return;
    }
    res.writeHead(404, { "Content-Type": "application/json" });
    res.end("{}");
  });
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  const baseUrl = `http://127.0.0.1:${server.address().port}/v1`;

  const page = await openPage(lmm.base, { hash: "#engines" });
  try {
    await page.waitFor(() => page.text("#remotes").includes("暂无连接"), { message: "no connections yet" });
    page.click("#add-engine");
    await page.waitFor(() => page.$('#wizard-box [data-preset="remote"]'));
    page.click('#wizard-box [data-preset="remote"]');
    page.type('#wizard-box [data-r="name"]', "elsewhere");
    page.type('#wizard-box [data-r="base_url"]', baseUrl);
    assert.equal(wzButton(page, "next").textContent, "测试连接");
    page.click(wzButton(page, "next"));

    await page.waitFor(() => page.$("#wizard-box .wz-result"), { message: "connection result" });
    const result = page.$("#wizard-box .wz-result");
    assert.ok(result.classList.contains("ok"), "connection failed: " + result.textContent);
    assert.match(result.textContent, /已连接，共 1 个模型/);
    assert.match(result.textContent, /elsewhere-model/);
    assert.ok(!wzButton(page, "next").disabled);

    page.click(wzButton(page, "next"));
    await page.waitFor(() => wzButton(page, "save"), { message: "save step" });
    assert.match(page.text("#wizard-box .wz-summary"), /1 个/);
    page.click(wzButton(page, "save"));
    await page.waitFor(() => page.text("#wizard-box .wz-result.ok b") === "已接入 elsewhere", { message: "saved" });
    assert.equal(page.text("#toast"), "已接入 elsewhere");
    const remotes = await json("/lmm/remotes");
    assert.ok(remotes.servers.some((s) => s.name === "elsewhere"), "daemon lists the connection");

    page.click(wzButton(page, "close"));
    await page.waitFor(() => page.$('[data-remote-del="elsewhere"]'), { message: "connection row" });
    const row = page.$('[data-remote-del="elsewhere"]').closest(".engine-row");
    assert.match(row.textContent, /elsewhere/);
    assert.match(row.textContent, new RegExp(baseUrl.replace(/[.]/g, "\\.")));

    // The service's model shows up on the model list.
    await page.go("#models");
    const remoteCard = () => page.$$("#models .model").find((c) => /elsewhere-model/.test(c.textContent));
    await page.waitFor(remoteCard, { message: "remote model card" });

    await page.go("#engines");
    await page.waitFor(() => page.$('[data-remote-del="elsewhere"]'));
    page.click('[data-remote-del="elsewhere"]');
    await page.waitFor(() => !page.$("#ask").classList.contains("hidden"), { message: "confirm dialog" });
    assert.match(page.text("#ask-text"), /不再接入 elsewhere/);
    page.click(askButton(page, "取消"));
    assert.ok(page.$("#ask").classList.contains("hidden"));
    assert.ok((await json("/lmm/remotes")).servers.some((s) => s.name === "elsewhere"), "cancel keeps the connection");

    page.click('[data-remote-del="elsewhere"]');
    await page.waitFor(() => askButton(page, "删除"));
    page.click(askButton(page, "删除"));
    await page.waitFor(() => page.text("#toast") === "已删除", { message: "deleted toast" });
    await page.waitFor(() => !page.$('[data-remote-del="elsewhere"]') && page.text("#remotes").includes("暂无连接"), { message: "row gone" });
    assert.ok(!(await json("/lmm/remotes")).servers.some((s) => s.name === "elsewhere"), "daemon dropped the connection");
    await page.go("#models");
    await page.waitFor(() => page.card(MODEL) && !remoteCard(), { message: "remote model card gone" });
    assertNoErrors(assert, page);
  } finally {
    page.close();
    server.close();
  }
});

test("a connected Manager with a newer API version gets a gentle hint", async () => {
  const peer = (version) => createServer((req, res) => {
    if (req.method === "GET" && req.url === "/v1/models") {
      res.writeHead(200, { "Content-Type": "application/json" });
      const body = { object: "list", lmm_catalog: 1, data: [{ id: "peer-model", object: "model", max_input_tokens: 4096, lmm: { name: "Peer" } }] };
      if (version) body.lmm_api = version;
      res.end(JSON.stringify(body));
      return;
    }
    res.writeHead(404, { "Content-Type": "application/json" });
    res.end("{}");
  });
  const servers = [peer(99), peer(null)];
  for (const s of servers) {
    s.listen(0, "127.0.0.1");
    await once(s, "listening");
  }
  const add = (name, s) => fetch(lmm.base + "/lmm/remotes", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ name, base_url: `http://127.0.0.1:${s.address().port}/v1` }),
  });
  assert.equal((await add("newer-peer", servers[0])).status, 200);
  assert.equal((await add("older-peer", servers[1])).status, 200);
  const page = await openPage(lmm.base, { hash: "#engines" });
  try {
    const rows = (await json("/lmm/remotes")).servers;
    assert.deepEqual(rows.find((r) => r.name === "newer-peer"), { ...rows.find((r) => r.name === "newer-peer"), api_version: 99, compatibility: "newer" });
    // A 1.1.x Manager doesn't send lmm_api.
    assert.equal(rows.find((r) => r.name === "older-peer").api_version, 1);
    assert.equal(rows.find((r) => r.name === "older-peer").compatibility, "older");
    await page.waitFor(() => page.$('[data-remote-del="newer-peer"]'), { message: "connection rows" });
    const row = (name) => page.$(`[data-remote-del="${name}"]`).closest(".engine-row");
    assert.match(row("newer-peer").textContent, /对方的管理器版本较新/);
    assert.doesNotMatch(row("older-peer").textContent, /版本较新/);
    assertNoErrors(assert, page);
  } finally {
    page.close();
    for (const name of ["newer-peer", "older-peer"]) {
      await fetch(lmm.base + `/lmm/remotes/${name}`, { method: "DELETE", headers: { "Content-Type": "application/json" }, body: "{}" });
    }
    for (const s of servers) s.close();
  }
});

test("setting a built-in engine's program to a missing path shows an error and changes nothing", async () => {
  const configBefore = await readFile(path.join(lmm.root, "config.toml"), "utf8");
  const page = await openPage(lmm.base, { hash: "#engines" });
  try {
    const button = await page.waitFor(() => page.$('[data-eng-path="llamacpp"]'), { message: "llama.cpp path button" });
    assert.equal(button.textContent, "设置路径");
    const row = button.closest(".engine-row");
    assert.match(row.textContent, /未找到程序/);
    page.click(button);
    const form = await page.waitFor(() => row.querySelector("form.program-path"), { message: "path form" });
    const input = form.querySelector("input");
    assert.match(input.placeholder, /llama-server/);
    assert.equal(input.value, "");

    input.value = path.join(lmm.root, "no-such-dir", "llama-server");
    form.requestSubmit();
    await page.waitFor(() => form.querySelector(".fail").textContent, { message: "error message" });
    assert.equal(form.querySelector(".fail").textContent, "找不到引擎，请到「推理引擎」检查程序路径并重新检测。");
    const save = form.querySelector("button[type=submit]");
    assert.equal(save.textContent, "保存路径");
    assert.ok(!save.disabled, "form usable again");
    assert.ok(form.isConnected, "form stays open with the error");

    assert.equal(await readFile(path.join(lmm.root, "config.toml"), "utf8"), configBefore, "config.toml unchanged");
    const info = await json("/lmm/engines/llamacpp/manifest");
    assert.equal(info.program_path, null);
    const engines = await json("/lmm/engines");
    assert.equal(engines.status.find((e) => e.id === "llamacpp").installed, false);

    // A second click on the button folds the form away.
    page.click(page.$('[data-eng-path="llamacpp"]'));
    await page.waitFor(() => !row.querySelector("form.program-path"), { message: "form closed" });
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
});

test("the speed test on a loaded model shows the generation speed", async () => {
  const page = await openPage(lmm.base);
  try {
    await page.waitFor(() => page.card(MODEL));
    page.click(page.card(MODEL).querySelector('[data-act="load"]'));
    await page.waitFor(() => state(page, MODEL) === "运行中", { ...LOAD, message: "model ready" });
    page.click(page.card(MODEL).querySelector('[data-act="open"]'));
    await page.waitFor(() => page.$("#pform"));
    page.click('.tabs [data-tab="tune"]');
    const bench = await page.waitFor(() => page.$("#bench"));
    assert.ok(!bench.disabled, "speed test enabled on a loaded model");
    assert.ok(page.$("#tune").disabled, "tuning needs an unloaded model");
    assert.match(page.text("#d-body"), /调参前请卸载模型/);

    page.click(bench);
    await page.waitFor(() => /生成速度/.test(page.text("#job")), { timeout: 30000, message: "bench result" });
    const dl = page.$("#job dl.kv");
    const values = Object.fromEntries([...dl.querySelectorAll("dt")].map((dt) => [dt.textContent, dt.nextElementSibling.textContent]));
    const speed = values["生成速度"].match(/^([\d.]+) token\/秒$/);
    assert.ok(speed, "a number for the speed: " + values["生成速度"]);
    assert.ok(Number(speed[1]) > 0, "speed above zero");
    assert.match(values["首个 token"], /^\d+ 毫秒$/);
    assert.doesNotMatch(page.text("#job"), /失败|error/i);
    assertNoErrors(assert, page);
  } finally {
    page.close();
    await unloadAll();
  }
});

test("tuning with two trials offers parameters that can be adopted", { timeout: 90000 }, async () => {
  await unloadAll();
  const page = await openPage(lmm.base);
  try {
    await page.waitFor(() => page.card(MODEL) && state(page, MODEL) === "未加载");
    page.click(page.card(MODEL).querySelector('[data-act="open"]'));
    await page.waitFor(() => page.$("#pform"));
    page.click('.tabs [data-tab="tune"]');
    const tune = await page.waitFor(() => page.$("#tune"));
    assert.ok(!tune.disabled, "tuning allowed on an unloaded model");
    assert.ok(page.$("#bench").disabled);
    page.type("#trials", "2");
    page.click(tune);
    const apply = await page.waitFor(() => page.$("#apply"), { timeout: 75000, message: "tuning result: " + page.text("#job") });
    assert.equal(apply.textContent, "采用这组参数");
    const best = JSON.parse(page.text("#job code"));
    assert.ok(Object.keys(best).length > 0, "best parameters listed");

    page.click(apply);
    await page.waitFor(() => page.text("#toast") === "已采用，下次加载时生效", { message: "adopted toast" });
    const profile = await json(`/lmm/models/${MODEL}/profile`);
    for (const [k, v] of Object.entries(best)) assert.deepEqual(profile.load?.[k], v, `saved ${k}`);
    assertNoErrors(assert, page);
  } finally {
    page.close();
    await unloadAll();
  }
});
