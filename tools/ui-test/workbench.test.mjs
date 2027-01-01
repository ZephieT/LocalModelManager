// The models page with many models (cards, the table, what can't run) and the run bar.
import assert from "node:assert/strict";
import { after, before, test } from "node:test";
import { assertNoErrors, openPage, startModeld } from "./harness.mjs";

const NAMES = ["alpha", "bravo", "charlie", "delta", "echo", "foxtrot", "golf"];
const A = "alpha-q4_k_m";
const B = "bravo-q4_k_m";
const C = "charlie-q4_k_m";
const LOAD = { timeout: 20000 };
const GiB = 1024 ** 3;

let lmm;
before(async () => {
  lmm = await startModeld({ models: NAMES });
});
after(() => lmm?.cleanup());

const post = (path, body = {}) =>
  fetch(lmm.base + path, { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(body) });
const read = async (path) => (await fetch(lmm.base + path)).json();
const order = (page) => page.$$(".list-all:not(.cant) .lines .it").map((r) => r.dataset.model);
const row = (page, id) => page.$$(".lines .it").find((r) => r.dataset.model === id);
const barShown = (page) => !page.$("#runbar").classList.contains("hidden");

async function withPage(options, run) {
  const page = await openPage(lmm.base, options);
  try {
    await page.waitFor(() => page.$(".list-all"), { message: "table of models" });
    await run(page);
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
}

async function unloadAll() {
  for (const m of (await read("/lmm/models")).models) {
    if (m.instance) await post(`/lmm/models/${m.id}/unload`, { force: true });
  }
}

// The library and the request log, with figures of the test's own.
async function figures() {
  const library = await read("/lmm/library");
  const usage = await read("/lmm/usage");
  const fit = (code, needed) => ({ code, level: code === "fits" ? "fits" : "uncertain", needed_bytes: needed * GiB, limit_bytes: 16 * GiB, ctx_size: 4096 });
  const own = { [A]: fit("fits", 9), [B]: fit("over_budget", 40), [C]: fit("file_missing", 3) };
  for (const m of library.models) m.fit = own[m.id] || fit("fits", 4);
  usage.by_model = [[A, 20], [B, 60]].map(([model_id, gen_tps]) => ({ model_id, gen_tps, requests: 20, ttft_ms: 300, last_ms: Date.now() }));
  const requests = Array.from({ length: 20 }, (_, i) => ({ id: 20 - i, model_id: A, gen_tps: i < 5 ? 10 : 24, result: "done", started_ms: Date.now() - i * 1000 }));
  return { "/lmm/library": () => library, "/lmm/usage": () => usage, "/lmm/requests": () => ({ requests, next: null }) };
}

test("many models: recent ones as cards, all of them in a table that sorts", async () => {
  await withPage({ stub: await figures() }, async (page) => {
    assert.equal(page.text(".section-title"), "最近在用");
    assert.deepEqual(page.$$(".mids .mid").map((c) => c.dataset.model).sort(), [A, B]);
    assert.match(page.text(".heads .n"), /全部 7 个/);
    assert.match(row(page, A).textContent, new RegExp(A), "all have the same name and version here, so the ID is shown");
    page.click('.heads [data-order="speed"]');
    assert.equal(order(page)[0], B, "fastest first");
    assert.equal(page.$('.heads [data-order="speed"]').parentElement.getAttribute("aria-sort"), "descending");
    page.click('.heads [data-order="memory"]');
    assert.equal(order(page).at(-1), B, "largest last");
  });
});

test("what fits, what slowed down and what can't run is said in words", async () => {
  await withPage({ stub: await figures() }, async (page) => {
    assert.match(row(page, B).textContent, /可能放不下/);
    assert.ok(row(page, B).querySelector('[data-act="load"]'), "it may still be tried");
    assert.match(row(page, A).textContent, /慢了 58%/);
    const missing = page.$$(".cant .it");
    assert.deepEqual(missing.map((r) => r.dataset.model), [C]);
    assert.match(missing[0].textContent, /找不到模型文件/);
    assert.ok(missing[0].querySelector('[data-act="rescan"]') && !missing[0].querySelector('[data-act="load"]'));
  });
});

test("a row opens in place and leads to the settings and the pin", async () => {
  await withPage({}, async (page) => {
    const name = () => page.$(`[data-unfold="${A}"]`);
    const pin = () => [...row(page, A).querySelectorAll(".row [data-pin]")].at(-1);
    name().focus();
    page.click(name());
    assert.equal(name().getAttribute("aria-expanded"), "true");
    assert.equal(page.document.activeElement, name(), "the focus stays");
    assert.ok(row(page, A).querySelector('[data-act="open"]'));
    page.click(pin());
    await page.waitFor(() => pin().textContent === "取消钉住", { message: "pinned" });
    page.click(pin());
    await page.waitFor(() => pin().textContent === "钉住", { message: "unpinned" });
    page.click(name());
    assert.ok(!page.$(".open"));
  });
});

test("the run bar stands in for the card on other pages, and opens", async () => {
  await withPage({}, async (page) => {
    assert.ok(!barShown(page), "nothing runs");
    page.click(row(page, A).querySelector('[data-act="load"]'));
    await page.waitFor(() => page.$(".hero")?.dataset.model === A && page.state(A) === "运行中", LOAD);
    assert.ok(!barShown(page), "the card is in view");
    await (await post("/v1/chat/completions", { model: A, stream: true, messages: [{ role: "user", content: "hi" }] })).text();

    await page.go("#usage");
    assert.ok(barShown(page));
    assert.match(page.text("#runbar .who"), /Tiny Test/);
    page.click("#runbar .line");
    assert.equal(page.$("#runbar .line").getAttribute("aria-expanded"), "true");
    await page.waitFor(() => page.$$("#run-panel table tr").length > 1, { message: "the last request in the panel" });
    page.key("Escape");
    assert.equal(page.$("#runbar .line").getAttribute("aria-expanded"), "false");
    assert.equal(page.document.activeElement, page.$("#runbar .line"));

    page.click("#runbar .line");
    const monitor = page.$('#runbar [data-act="monitor"]');
    monitor.focus();
    page.click(monitor);
    await page.waitFor(() => page.visible("#drawer") && page.$("#mon .mon-grid"), { message: "monitor" });
    page.key("Escape");
    assert.equal(page.$("#runbar .line").getAttribute("aria-expanded"), "true", "one Escape closes one layer");
    assert.equal(page.document.activeElement, monitor);
    const unload = page.$('#runbar [data-act="unload"]');
    unload.focus();
    page.click(unload);
    await page.waitFor(() => !barShown(page), { message: "bar gone with the model" });
    assert.equal(page.document.activeElement.id, "title", "the focus doesn't go with it");
  });
  await unloadAll();
});

test("the card shows the new state when one model follows the other at once", async () => {
  const list = await read("/lmm/models");
  const set = (id, state) => list.models.forEach((m) => {
    m.instance = m.id === id ? { model_id: id, engine: "fake", state, managed: true, active: 0, port: 9999, est_memory_bytes: GiB, warnings: [] } : null;
  });
  const idle = { active: 0, live: [], last: null, recent: [], totals: { requests: 0 }, context: {}, diagnostics: [], state: { state: "ready" } };
  set(A, "ready");
  const stub = { "/lmm/models": () => list, [`/lmm/models/${A}/monitor`]: () => idle, [`/lmm/models/${B}/monitor`]: () => idle };
  await withPage({ stub }, async (page) => {
    const now = () => page.text(".hero .now");
    await page.waitFor(() => /等待第一个请求/.test(now()));
    set(B, "loading");
    await page.window.tick();
    assert.match(now(), /正在读入内存|正在加载/);
    set(B, "ready");
    await page.window.tick();
    await page.waitFor(() => /等待第一个请求/.test(now()), { message: "no longer loading" });
  });
});

test("no answer from modeld isn't told as no models", async () => {
  const page = await openPage(lmm.base, { stub: { "/lmm/models": () => { throw new Error("down"); } } });
  try {
    await page.waitFor(() => page.visible("#toast"));
    await new Promise((r) => setTimeout(r, 900));
    assert.ok(!/添加你的第一个模型/.test(page.text("#models-empty")));
  } finally {
    page.close();
  }
});

test("a failed load stays on top with what to do about it", async () => {
  const list = await read("/lmm/models");
  list.models.find((m) => m.id === B).instance = {
    model_id: B, engine: "fake", state: "failed", managed: true, active: 0, detail: "error: failed to allocate buffer\nout of memory", warnings: [],
  };
  await withPage({ stub: { "/lmm/models": () => list } }, async (page) => {
    const card = page.$(`.also[data-model="${B}"]`);
    assert.match(card.textContent, /失败/);
    assert.match(card.textContent, /引擎内存不足/);
    assert.deepEqual([...card.querySelectorAll("button")].map((b) => b.textContent), ["调参", "清除", "重试"]);
    assert.ok(!barShown(page));
  });
});
