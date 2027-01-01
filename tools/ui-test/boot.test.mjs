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
    assert.equal(page.state("tiny-test-q4_k_m"), "未加载");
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
    assert.ok(page.$("#search-box").classList.contains("hidden"), "search only on the models view");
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
    assert.ok(!page.$("#search-box").classList.contains("hidden"));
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

test("the theme is kept by the manager, not only by the page", async () => {
  const savedTheme = async () => (await (await fetch(lmm.base + "/lmm/status")).json()).ui?.theme;
  const waitTheme = async (want) => {
    for (let i = 0; i < 100 && (await savedTheme()) !== want; i++) await new Promise((r) => setTimeout(r, 50));
    assert.equal(await savedTheme(), want);
  };
  // A page from before 1.2 only had the theme in localStorage: it is saved once.
  assert.equal(await savedTheme(), undefined);
  const old = await openPage(lmm.base, { storage: { theme: "light" } });
  try {
    assert.equal(old.document.documentElement.dataset.theme, "light", "the cache paints first");
    await waitTheme("light");
  } finally {
    old.close();
  }
  const page = await openPage(lmm.base);
  try {
    const html = page.document.documentElement;
    await page.waitFor(() => html.dataset.theme === "light", { message: "saved theme applied on a fresh page" });
    page.click('#theme [data-theme="dark"]');
    assert.equal(html.dataset.theme, "dark");
    assert.equal(page.$('#theme [data-theme="dark"]').getAttribute("aria-checked"), "true");
    await waitTheme("dark");
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
  // A stale cache gives way to the saved choice.
  const stale = await openPage(lmm.base, { storage: { theme: "light" } });
  try {
    await stale.waitFor(() => stale.document.documentElement.dataset.theme === "dark", { message: "saved theme wins" });
    assert.ok(stale.$('#theme [data-theme="dark"]').classList.contains("on"));
    assert.equal(stale.window.localStorage.getItem("theme"), "dark");
    stale.click('#theme [data-theme="system"]');
    assert.equal(stale.document.documentElement.dataset.theme, undefined, "follows the system");
    await waitTheme("system");
    assertNoErrors(assert, stale);
  } finally {
    stale.close();
  }
});

test("changes missed while the window was hidden show up when it comes back", async () => {
  const page = await openPage(lmm.base);
  try {
    await page.waitFor(() => page.card("tiny-test-q4_k_m"));
    const hide = (hidden) => Object.defineProperty(page.window.document, "hidden", { configurable: true, get: () => hidden });
    const asked = () => page.window.eval("lastTick");
    // The start's own refreshes first.
    for (let last = -1; last !== asked(); await new Promise((r) => setTimeout(r, 400))) last = asked();
    hide(true);
    page.window.eval("refreshSoon()");
    const before = asked();
    await new Promise((r) => setTimeout(r, 400));
    assert.equal(asked(), before, "a hidden page rests");
    // The focus can arrive before the system says that the window can be seen.
    page.window.dispatchEvent(new page.window.Event("focus"));
    assert.ok(asked() > before, "one refresh with the focus");
    const caught = asked();
    await new Promise((r) => setTimeout(r, 20));
    hide(false);
    page.window.document.dispatchEvent(new page.window.Event("visibilitychange"));
    assert.equal(asked(), caught, "nothing missed since");
    page.window.eval("missedWhileHidden = true");
    page.window.document.dispatchEvent(new page.window.Event("visibilitychange"));
    assert.ok(asked() > caught);
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
});
