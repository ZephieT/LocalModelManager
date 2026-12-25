// How long models stay loaded: countdown and pin on the cards, and the settings.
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

const send = async (path, body, method = "POST") => {
  const r = await fetch(lmm.base + path, { method, headers: { "Content-Type": "application/json" }, body: JSON.stringify(body) });
  return r.json();
};
const models = async () => (await (await fetch(lmm.base + "/lmm/models")).json()).models;
const state = (page, id) => page.card(id)?.querySelector(".state")?.textContent.trim();
const line = (page, id) => page.card(id)?.querySelector(".model-residency > span")?.textContent.trim() ?? null;
const pin = (page, id) => page.card(id).querySelector("[data-pin]");

async function reset() {
  for (const m of await models()) {
    if (m.pinned) await send(`/lmm/models/${m.id}/pin`, { pinned: false }, "PUT");
    if (m.instance) await send(`/lmm/models/${m.id}/unload`, {});
  }
  await send("/lmm/settings", { residency: { idle_unload_minutes: 0, switch_wait_secs: 10 } }, "PUT");
}

test("the global idle time shows as a countdown on models a client loaded", async () => {
  const page = await openPage(lmm.base, { hash: "#system" });
  try {
    await page.waitFor(() => page.$("#idle-default"), { message: "idle setting" });
    assert.equal(page.$("#idle-default").value, "0", "never by default");
    assert.equal(page.$("#switch-wait").value, "10");
    page.type("#idle-default", "15");
    await page.waitFor(() => page.text("#toast") === "已保存，马上生效");
    page.type("#switch-wait", "30");
    await page.waitFor(async () => (await (await fetch(lmm.base + "/lmm/status")).json()).residency.switch_wait_secs === 30);

    await page.go("#models");
    await send("/api/generate", { model: A });
    await page.waitFor(() => line(page, A) === "15 分钟后自动卸载", { ...LOAD, message: "countdown" });
    assert.match(page.card(A).querySelector(".model-residency > span").title, /全局设置/);

    // The user's Load button takes the timer away.
    await send(`/lmm/models/${A}/load`, {});
    await page.go("#system");
    await page.go("#models");
    page.click("#rescan");
    await page.waitFor(() => line(page, A) === "手动加载，不会自动卸载", { message: "loaded by hand" });
    // The drawer says what an empty per-model limit means now.
    page.click(page.card(A).querySelector('[data-act="open"]'));
    await page.waitFor(() => page.$('#sform [name="idle"]'));
    assert.equal(page.$('#sform [name="idle"]').placeholder, "客户端加载时按全局的 15 分钟");
    assertNoErrors(assert, page);
  } finally {
    page.close();
    await reset();
  }
});

test("a client's keep_alive unloads the model and the card follows", async () => {
  const page = await openPage(lmm.base);
  try {
    await send("/api/generate", { model: A, keep_alive: "4s" });
    await page.waitFor(() => /秒后自动卸载|即将自动卸载/.test(line(page, A) || ""), { ...LOAD, message: "countdown in seconds" });
    await page.waitFor(() => state(page, A) === "未加载", { ...LOAD, message: "unloaded" });
    assert.equal(line(page, A), null);
    assertNoErrors(assert, page);
  } finally {
    page.close();
    await reset();
  }
});

test("a pinned model is replaced only after a second look", async () => {
  const page = await openPage(lmm.base);
  try {
    await page.waitFor(() => page.card(A));
    assert.equal(pin(page, A), null, "no pin button before it is loaded");
    page.click(page.card(A).querySelector('[data-act="load"]'));
    await page.waitFor(() => state(page, A) === "运行中", LOAD);
    assert.equal(line(page, A), "", "nothing to say by default");
    page.click(pin(page, A));
    await page.waitFor(() => line(page, A) === "已钉住，不会自动卸载", { message: "pinned" });
    assert.equal(pin(page, A).textContent, "取消钉住");

    const load = () => page.click(page.card(B).querySelector('[data-act="load"]'));
    load();
    await page.waitFor(() => page.visible("#ask") && page.text("#ask-text").includes(`${A} 已钉住`), { message: "question" });
    page.click(page.$$("#ask-buttons .btn").find((b) => b.textContent === "取消"));
    await page.waitFor(() => page.text("#toast") === "已取消加载");
    assert.equal(state(page, A), "运行中");

    await page.waitFor(() => !page.card(B).querySelector('[data-act="load"]').disabled);
    load();
    await page.waitFor(() => page.visible("#ask"));
    page.click(page.$$("#ask-buttons .btn").find((b) => b.textContent === "卸载后加载"));
    await page.waitFor(() => state(page, B) === "运行中" && state(page, A) === "未加载", { ...LOAD, message: "replaced" });
    // The pin stays for the next load, and can be taken off meanwhile.
    assert.equal(line(page, A), "已钉住，加载后不会自动卸载");
    page.click(pin(page, A));
    await page.waitFor(() => line(page, A) === null, { message: "unpinned" });
    assertNoErrors(assert, page);
  } finally {
    page.close();
    await reset();
  }
});
