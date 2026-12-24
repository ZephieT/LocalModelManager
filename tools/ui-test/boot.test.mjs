// The page starts, every view opens, and the shared controls work.
import assert from "node:assert/strict";
import { after, before, test } from "node:test";
import { assertNoErrors, openPage, startModeld } from "./harness.mjs";

let lmm;
before(async () => {
  lmm = await startModeld();
});
after(() => lmm?.cleanup());

test("the model list, memory bar and version load without errors", async () => {
  const page = await openPage(lmm.base);
  try {
    assert.equal(page.text("#title"), "模型");
    const card = await page.waitFor(() => page.card("tiny-test-q4_k_m"));
    assert.match(card.textContent, /未加载/);
    assert.ok(card.querySelector('[data-act="load"]'), "load button");
    assert.ok(card.querySelector('[data-act="open"]'), "tune button");
    await page.waitFor(() => /^已用 [\d.]+ \/ [\d.]+ GiB$/.test(page.text("#mem-text")), { message: "memory reading" });
    assert.match(page.text("#mem-percent"), /^\d+%$/);
    await page.waitFor(() => /^v\d+\.\d+\.\d+/.test(page.text("#app-version")), { message: "version" });
    assert.ok(page.$("#toast").classList.contains("hidden"), "no toast: " + page.text("#toast"));
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
});

test("each view opens with its title and controls", async () => {
  const page = await openPage(lmm.base);
  try {
    await page.waitFor(() => page.card("tiny-test-q4_k_m"));

    await page.go("#folders");
    assert.equal(page.text("#title"), "模型目录");
    assert.ok(page.$("#search").classList.contains("hidden"), "search only on the models view");
    await page.waitFor(() => page.text("#folder-list").includes(lmm.modelDir), { message: "configured folder" });
    assert.match(page.text("#folder-list"), /1 个模型/);

    await page.go("#connect");
    assert.equal(page.text("#title"), "连接客户端");
    await page.waitFor(() => page.$("#connect .endpoints"), { message: "endpoints card" });
    assert.match(page.text("#connect .endpoints"), new RegExp(lmm.base.replace(/[.]/g, "\\.")));
    assert.ok(page.$("#open-webui") && page.$("#opencode"), "client cards");

    await page.go("#engines");
    assert.equal(page.text("#title"), "推理引擎");
    assert.ok(!page.$("#add-engine").classList.contains("hidden"), "add engine button");
    await page.waitFor(() => page.text("#engines").includes("Fake engine"), { message: "fake engine row" });
    assert.ok(page.$('[data-eng-edit="fake"]'), "edit button for the user engine");

    await page.go("#system");
    assert.equal(page.text("#title"), "本机状态");
    await page.waitFor(() => page.text("#system").includes("系统信息"));
    assert.ok(page.$("#multi"), "multi-model switch");
    assert.equal(page.$("#multi").checked, false, "one model at a time by default");

    await page.go("#models");
    assert.equal(page.text("#title"), "模型");
    assert.ok(!page.$("#search").classList.contains("hidden"));
    assert.ok(page.$('nav a[data-view="models"]').classList.contains("on"));
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
});

test("an unknown hash falls back to the model list", async () => {
  const page = await openPage(lmm.base, { hash: "#nowhere" });
  try {
    assert.equal(page.text("#title"), "模型");
    assert.ok(page.visible("#view-models"));
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
});

test("search filters the model list", async () => {
  const page = await openPage(lmm.base);
  try {
    await page.waitFor(() => page.card("tiny-test-q4_k_m"));
    page.type("#search", "no-such-model");
    assert.equal(page.$$("#models .model").length, 0);
    assert.match(page.text("#models-empty"), /没有匹配的模型/);
    page.type("#search", "TINY");
    assert.ok(page.card("tiny-test-q4_k_m"), "search ignores case");
    assert.ok(page.$("#models-empty").classList.contains("hidden"));
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
});

test("the theme switch applies and remembers the choice", async () => {
  const page = await openPage(lmm.base);
  try {
    const html = page.document.documentElement;
    assert.equal(html.dataset.theme, undefined, "follows the system by default");
    assert.equal(page.$('#theme [data-theme="system"]').getAttribute("aria-checked"), "true");
    page.click('#theme [data-theme="dark"]');
    assert.equal(html.dataset.theme, "dark");
    assert.equal(page.window.localStorage.getItem("theme"), "dark");
    assert.equal(page.$('#theme [data-theme="dark"]').getAttribute("aria-checked"), "true");
    page.click('#theme [data-theme="system"]');
    assert.equal(html.dataset.theme, undefined);
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
  const again = await openPage(lmm.base, { storage: { theme: "light" } });
  try {
    assert.equal(again.document.documentElement.dataset.theme, "light");
    assert.ok(again.$('#theme [data-theme="light"]').classList.contains("on"));
  } finally {
    again.close();
  }
});
