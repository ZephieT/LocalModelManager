// The usage view: totals, the request list, clearing and how long records are kept.
import assert from "node:assert/strict";
import { after, before, test } from "node:test";
import { assertNoErrors, openPage, startModeld } from "./harness.mjs";

const A = "tiny-test-q4_k_m";
const LOAD = { timeout: 20000 };

let lmm;
before(async () => {
  lmm = await startModeld();
});
after(() => lmm?.cleanup());

const get = async (path) => (await fetch(lmm.base + path)).json();
const post = (path, body = {}) =>
  fetch(lmm.base + path, { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(body) });
const chat = async (content, extra = {}) => {
  const r = await post("/v1/chat/completions", { model: A, messages: [{ role: "user", content }], ...extra });
  await r.text();
  return r.status;
};
const load = async () => {
  await post(`/lmm/models/${A}/load`);
  for (let i = 0; i < 200; i++) {
    if ((await get("/lmm/models")).models.find((m) => m.id === A)?.instance?.state === "ready") return;
    await new Promise((r) => setTimeout(r, 100));
  }
  throw new Error("model did not load");
};

const tiles = (page) => Object.fromEntries(page.$$("#usage-stats .stat").map((t) =>
  [t.querySelector(".stat-label").textContent, { value: t.querySelector(".stat-value").textContent.trim(), sub: t.querySelector(".stat-sub").textContent }]));
const cells = (page, selector) => page.$$(`${selector} tr`).slice(1).map((tr) => [...tr.children].map((td) => td.textContent.trim()));
const rows = (page) => cells(page, "#usage-rows");
const press = (page, label) => page.click(page.$$("#ask-buttons button").find((b) => b.textContent === label));

test("without requests the page says so", async () => {
  const page = await openPage(lmm.base, { hash: "#usage" });
  try {
    assert.equal(page.text("#title"), "用量");
    assert.ok(page.$('nav a[data-view="usage"]').classList.contains("on"));
    await page.waitFor(() => page.visible("#usage-empty"), { message: "empty state" });
    assert.match(page.text("#usage-empty"), /还没有请求记录/);
    assert.equal(tiles(page)["请求"].value, "0");
    assert.equal(tiles(page)["平均生成速度"].value, "– tok/s");
    for (const part of ["#usage-days", "#usage-tables", "#usage-list"]) assert.ok(!page.visible(part), `${part} hidden`);
    assert.equal(page.$("#usage-range .on").textContent, "7 天");
    assert.match(page.text("#usage-settings"), /不保存对话内容/);
    assert.equal(page.$("#usage-keep").value, "90");
    assert.ok(page.$("#usage-clear").disabled, "nothing to clear");
    assert.ok(!page.visible("#usage-unsaved"));
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
});

test("requests show up in the tiles, the tables and the list", async () => {
  await load();
  assert.equal(await chat("hello there", { stream: true, max_tokens: 6 }), 200);
  assert.equal(await chat("in one piece"), 200);
  assert.equal(await chat("overflow"), 400);
  const page = await openPage(lmm.base, { hash: "#usage" });
  try {
    await page.waitFor(() => rows(page).length === 3, { message: "three requests listed" });
    const [failed, whole, streamed] = rows(page);
    // 时间, 来源设备, 模型, 接口, 输入, 输出, 首字, 速度, 耗时, 结果
    assert.equal(failed.at(-1), "出错");
    assert.match(page.$("#usage-rows .pill.bad").title, /context size[\s\S]*HTTP 400/);
    assert.deepEqual(whole.slice(1, 6), ["本机", A, "OpenAI 整段", "3", "4"]);
    assert.equal(whole[7], "–");
    assert.match(page.$("#usage-rows .hint").title, /引擎没报生成时间.*整个请求平均 [\d.]+ tok\/s/);
    assert.equal(streamed[3], "OpenAI");
    assert.equal(streamed[5], "6");
    assert.match(streamed[7], /^\d/);
    assert.match(streamed[0], /^\d+:\d\d:\d\d$/, "no date on today's requests");
    assert.equal(streamed.at(-1), "完成");

    await page.waitFor(() => tiles(page)["请求"]?.value === "3", { message: "tiles" });
    const totals = (await get("/lmm/usage")).totals;
    const t = tiles(page);
    assert.equal(t["请求"].sub, "出错 1，中途停止 0");
    assert.equal(t["输出 token"].value, "10");
    assert.equal(t["输入 token"].value, String(totals.prompt_tokens));
    assert.match(t["平均生成速度"].value, /^\d.* tok\/s$/);

    assert.deepEqual(cells(page, "#usage-devices").map((r) => r.slice(0, 2)), [["本机", "3"]]);
    const [model] = cells(page, "#usage-models");
    assert.deepEqual([model[0], model[1], model[3]], [A, "3", "10"]);

    assert.equal(page.$$("#usage-chart .day-bars > div").length, 7, "days without requests are filled in");
    assert.equal(page.$$("#usage-chart .day-bars i").length, 1);
    assert.match(page.$$("#usage-chart .day-bars > div").at(-1).title, /请求 3\n输入 \d+ token\n输出 10 token/);
    page.click('#usage-range [data-range="1"]');
    await page.waitFor(() => !page.visible("#usage-days"), { message: "no daily chart for today" });
    assert.equal(rows(page).length, 3);
    page.click('#usage-range [data-range="30"]');
    await page.waitFor(() => page.visible("#usage-days") && page.$$("#usage-chart .day-bars > div").length === 30, { message: "30 days" });

    // The model's name opens its monitor.
    await page.waitFor(() => page.$("#usage-models button"), { message: "model button" });
    page.click("#usage-models button");
    await page.waitFor(() => page.$("#mon-recent table"), { message: "monitor" });
    assert.equal(page.$$("#mon-recent tr").length, 4);
    assert.match(page.$("#mon-recent .hint").title, /引擎没报生成时间/);
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
});

test("the result filter and loading more", async () => {
  const page = await openPage(lmm.base, { hash: "#usage" });
  try {
    await page.waitFor(() => rows(page).length === 3);
    page.type("#usage-result", "failed");
    await page.waitFor(() => rows(page).length === 1, { message: "only failed requests" });
    assert.equal(rows(page)[0].at(-1), "出错");
    page.type("#usage-result", "stopped");
    await page.waitFor(() => /没有符合条件的请求/.test(page.text("#usage-rows")), { message: "no stopped requests" });
    assert.ok(page.visible("#usage-list"), "the filter stays in reach");
    assert.ok(!page.visible("#usage-more"));

    for (let i = 0; i < 55; i++) assert.equal(await chat("again"), 200);
    page.type("#usage-result", "");
    await page.waitFor(() => rows(page).length === 50, { message: "first page" });
    assert.ok(page.visible("#usage-more"));
    page.click("#usage-more");
    await page.waitFor(() => rows(page).length === 58, { message: "second page added" });
    assert.ok(!page.visible("#usage-more"), "nothing left to load");
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
});

test("a model that isn't loaded still shows its last requests", async () => {
  await post(`/lmm/models/${A}/unload`);
  const page = await openPage(lmm.base, { hash: "#usage" });
  try {
    await page.waitFor(() => page.$("#usage-models button"));
    page.click("#usage-models button");
    await page.waitFor(() => page.$("#mon-past table"), { message: "past requests" });
    assert.ok(page.$("#mon-load"), "load button above them");
    assert.equal(page.$$("#mon-past tr").length, 21);
    // The poll every 2 seconds leaves the button and the table alone.
    const button = page.$("#mon-load"), table = page.$("#mon-past table");
    await new Promise((r) => setTimeout(r, 2500));
    assert.equal(page.$("#mon-load"), button);
    assert.equal(page.$("#mon-past table"), table);
    page.click(button);
    await page.waitFor(() => page.$("#mon-recent"), { ...LOAD, message: "monitor after loading" });
    await post(`/lmm/models/${A}/unload`);
    await page.waitFor(() => page.$("#mon-load") && page.$("#mon-past table"), { message: "idle again" });
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
});

test("records survive a restart", async () => {
  await lmm.restart();
  const page = await openPage(lmm.base, { hash: "#usage" });
  try {
    await page.waitFor(() => tiles(page)["请求"]?.value === "58", { message: "requests from before the restart" });
    assert.equal(rows(page).length, 50);
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
});

test("a shorter retention asks first, then is saved", async () => {
  const page = await openPage(lmm.base, { hash: "#usage" });
  const saved = async () => (await get("/lmm/usage")).retention.days;
  try {
    await page.waitFor(() => page.$("#usage-keep")?.value === "90");
    page.type("#usage-keep", "30");
    await page.waitFor(() => page.visible("#ask"), { message: "question" });
    assert.match(page.text("#ask-text"), /30 天/);
    press(page, "取消");
    await page.waitFor(() => page.$("#usage-keep").value === "90", { message: "back to 90" });
    assert.equal(await saved(), 90);

    page.type("#usage-keep", "30");
    await page.waitFor(() => page.visible("#ask"));
    press(page, "保留 30 天");
    await page.waitFor(async () => (await saved()) === 30, { message: "saved" });
    // Keeping them longer deletes nothing, so it doesn't ask.
    await page.waitFor(() => page.$("#usage-keep").dataset.days === "30");
    page.type("#usage-keep", "365");
    await page.waitFor(async () => (await saved()) === 365, { message: "longer is saved at once" });
    assert.ok(!page.visible("#ask"));
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
});

test("clearing asks, then empties the page", async () => {
  const page = await openPage(lmm.base, { hash: "#usage" });
  try {
    await page.waitFor(() => page.$("#usage-clear") && !page.$("#usage-clear").disabled);
    page.click("#usage-clear");
    await page.waitFor(() => page.visible("#ask"));
    press(page, "取消");
    assert.equal((await get("/lmm/usage")).totals.requests, 58);
    page.click("#usage-clear");
    await page.waitFor(() => page.visible("#ask"));
    press(page, "清空");
    await page.waitFor(() => page.visible("#usage-empty"), { message: "empty state" });
    assert.match(page.text("#usage-empty"), /还没有请求记录/);
    assert.equal(tiles(page)["请求"].value, "0");
    assert.equal((await get("/lmm/requests")).requests.length, 0);
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
});
