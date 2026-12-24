// Loading, switching and unloading models from the cards, and the model drawer.
import assert from "node:assert/strict";
import { after, before, test } from "node:test";
import { assertNoErrors, openPage, startModeld } from "./harness.mjs";

const A = "tiny-test-q4_k_m";
const B = "second-test-q4_k_m";
const LOAD = { timeout: 20000 };

let lmm;
before(async () => {
  lmm = await startModeld({ models: ["tiny-test", "second-test"] });
});
after(() => lmm?.cleanup());

const state = (page, id) => page.card(id)?.querySelector(".state")?.textContent.trim();

async function unloadAll() {
  const { models } = await (await fetch(lmm.base + "/lmm/models")).json();
  for (const m of models.filter((m) => m.instance)) {
    await fetch(`${lmm.base}/lmm/models/${m.id}/unload`, { method: "POST", headers: { "Content-Type": "application/json" }, body: "{}" });
  }
}

test("load from the card, then unload", async () => {
  const page = await openPage(lmm.base);
  try {
    await page.waitFor(() => page.card(A));
    page.click(page.card(A).querySelector('[data-act="load"]'));
    await page.waitFor(() => page.text("#toast") === "正在加载…", { message: "loading toast" });
    await page.waitFor(() => state(page, A) === "运行中", { ...LOAD, message: "model ready" });
    const card = page.card(A);
    assert.ok(card.querySelector('[data-act="unload"]'), "unload button");
    assert.ok(card.querySelector('[data-act="monitor"]'), "monitor button");
    assert.match(card.querySelector(".model-activity").textContent, /端口 \d+/);
    // Loaded models sort first.
    assert.equal(page.$$("#models .model")[0], card);

    page.click(card.querySelector('[data-act="unload"]'));
    await page.waitFor(() => page.text("#toast") === "已卸载", { message: "unloaded toast" });
    await page.waitFor(() => state(page, A) === "未加载", { message: "card back to idle" });
    assertNoErrors(assert, page);
  } finally {
    page.close();
    await unloadAll();
  }
});

test("loading a second model replaces the first one", async () => {
  const page = await openPage(lmm.base);
  try {
    await page.waitFor(() => page.card(A));
    page.click(page.card(A).querySelector('[data-act="load"]'));
    await page.waitFor(() => state(page, A) === "运行中", LOAD);
    page.click(page.card(B).querySelector('[data-act="load"]'));
    await page.waitFor(() => page.text("#toast") === `已卸载 ${A}，正在加载 ${B}`, { message: "switch toast" });
    await page.waitFor(() => state(page, B) === "运行中" && state(page, A) === "未加载", { ...LOAD, message: "switched" });
    assertNoErrors(assert, page);
  } finally {
    page.close();
    await unloadAll();
  }
});

test("the drawer opens on the parameters and every tab renders", async () => {
  const page = await openPage(lmm.base);
  try {
    await page.waitFor(() => page.card(A));
    page.click(page.card(A).querySelector('[data-act="open"]'));
    await page.waitFor(() => page.$("#pform"), { message: "parameter form" });
    assert.ok(!page.$("#drawer").classList.contains("hidden"));
    assert.equal(page.text("#d-title"), "Tiny Test");
    assert.ok(page.$('.tabs [data-tab="params"]').classList.contains("on"));
    assert.ok(page.$("#p_ctx_size"), "context field from the engine manifest");
    assert.equal(page.$("#pform").elements.engine.value, "fake");
    assert.ok(page.$("#load-once"), "load once while not running");
    await page.waitFor(() => /--port/.test(page.text("#cmd")), { message: "command preview" });
    assert.match(page.text("#est"), /预计占用 .+ GiB/);

    page.click('.tabs [data-tab="tune"]');
    assert.ok(page.$("#bench").disabled, "speed test needs a loaded model");
    assert.ok(!page.$("#tune").disabled, "tuning starts from an unloaded model");

    page.click('.tabs [data-tab="logs"]');
    await page.waitFor(() => ["模型未加载", "暂无输出"].includes(page.text("#logbox")), { message: "logs placeholder" });

    page.click('.tabs [data-tab="monitor"]');
    assert.ok(page.$("#drawer-panel").classList.contains("wide"));
    await page.waitFor(() => page.text("#d-body").trim().length > 0, { message: "monitor content" });

    page.click('.tabs [data-tab="test"]');
    assert.ok(page.$("#test-send"));
    assert.ok(!page.$("#drawer-panel").classList.contains("wide"));

    page.click("#d-close");
    assert.ok(page.$("#drawer").classList.contains("hidden"));
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
});

test("a changed parameter updates the command preview", async () => {
  const page = await openPage(lmm.base);
  try {
    await page.waitFor(() => page.card(A));
    page.click(page.card(A).querySelector('[data-act="open"]'));
    await page.waitFor(() => /--port/.test(page.text("#cmd")));
    page.type("#p_ctx_size", "2048");
    await page.waitFor(() => /-c 2048/.test(page.text("#cmd")), { message: "-c 2048 in the command" });
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
});

test("saved settings come back after a reload", async () => {
  const page = await openPage(lmm.base);
  try {
    await page.waitFor(() => page.card(B));
    page.click(page.card(B).querySelector('[data-act="open"]'));
    await page.waitFor(() => page.$("#sform"));
    page.type("#p_ctx_size", "1024");
    page.type('#sform [name="temperature"]', "0.3");
    page.click("#save");
    await page.waitFor(() => page.text("#toast") === "已保存", { message: "saved toast" });
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
  const again = await openPage(lmm.base);
  try {
    await again.waitFor(() => again.card(B));
    again.click(again.card(B).querySelector('[data-act="open"]'));
    await again.waitFor(() => again.$("#sform"));
    assert.equal(again.$("#p_ctx_size").value, "1024");
    assert.equal(again.$('#sform [name="temperature"]').value, "0.3");
    await again.waitFor(() => /-c 1024/.test(again.text("#cmd")));
    assertNoErrors(assert, again);
  } finally {
    again.close();
  }
});

test("the test chat loads the model and streams a reply", async () => {
  const page = await openPage(lmm.base);
  try {
    await page.waitFor(() => page.card(A));
    page.click(page.card(A).querySelector('[data-act="open"]'));
    await page.waitFor(() => page.$("#pform"));
    page.click('.tabs [data-tab="test"]');
    page.click("#test-send");
    assert.equal(page.text("#test-send"), "停止");
    await page.waitFor(() => /生成速度/.test(page.text("#test-status")), { ...LOAD, message: "test finished" });
    assert.match(page.text("#test-output"), /tok0 /);
    assert.equal(page.text("#test-send"), "发送测试消息");
    await page.waitFor(() => state(page, A) === "运行中", { message: "model left running" });
    assertNoErrors(assert, page);
  } finally {
    page.close();
    await unloadAll();
  }
});

test("the monitor shows a running model's request", async () => {
  const page = await openPage(lmm.base);
  try {
    await page.waitFor(() => page.card(A));
    page.click(page.card(A).querySelector('[data-act="load"]'));
    await page.waitFor(() => state(page, A) === "运行中", LOAD);
    const r = await fetch(lmm.base + "/v1/chat/completions", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ model: A, stream: true, messages: [{ role: "user", content: "hi" }] }),
    });
    await r.text();
    page.click(page.card(A).querySelector('[data-act="monitor"]'));
    await page.waitFor(() => page.$('.tabs [data-tab="monitor"]').classList.contains("on"));
    await page.waitFor(() => /tok\/s/.test(page.text("#d-body")), { message: "speed in the monitor" });
    page.click('.tabs [data-tab="logs"]');
    await page.waitFor(() => /fake engine args/.test(page.text("#logbox")), { message: "engine log" });
    assertNoErrors(assert, page);
  } finally {
    page.close();
    await unloadAll();
  }
});
