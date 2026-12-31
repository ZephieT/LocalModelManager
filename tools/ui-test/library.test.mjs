// The model library: what is on disk, whether it fits, searching, sorting and its actions.
import assert from "node:assert/strict";
import { chmod, mkdir, readFile, writeFile } from "node:fs/promises";
import path from "node:path";
import { after, before, test } from "node:test";
import { addModels, assertNoErrors, openPage, startModeld } from "./harness.mjs";

const A = "alpha-q4_k_m", B = "beta-q4_k_m", DRAFT = "tiny-draft-q4_k_m";
const LOAD = { timeout: 20000 };

let lmm, opener, opened;
before(async () => {
  lmm = await startModeld({ models: ["alpha", "beta", "tiny-draft"] });
  // Stands in for the desktop's file manager and writes down what it was asked to open.
  const bin = path.join(lmm.root, "bin");
  opener = path.join(bin, "xdg-open");
  opened = path.join(bin, "opened");
  await mkdir(bin);
  await writeFile(opener, `#!/bin/sh\nprintf '%s\\n' "$#" "$@" > '${opened}'\n`);
  await chmod(opener, 0o755);
  process.env.PATH = bin + path.delimiter + process.env.PATH;
  await lmm.restart();
});
after(() => lmm?.cleanup());

const get = async (p) => (await fetch(lmm.base + p)).json();
const send = (p, body = {}, method = "POST") =>
  fetch(lmm.base + p, { method, headers: { "Content-Type": "application/json" }, body: JSON.stringify(body) });
const saveContext = (id, ctx) => send(`/lmm/models/${id}/profile`, { load: ctx ? { ctx_size: ctx } : {} }, "PUT");
const rows = (page) => page.$$("#library-list .library-row");
const row = (page, id) => rows(page).find((r) => r.querySelector(`[data-id="${id}"]`));
const ids = (page) => rows(page).map((r) => r.querySelector("[data-id]").dataset.id);
const button = (page, id, act) => row(page, id).querySelector(`[data-act="${act}"]`);
const open = async () => {
  const page = await openPage(lmm.base, { hash: "#library" });
  await page.waitFor(() => rows(page).length === 3, { message: "three rows" });
  return page;
};

test("lists models and drafts with size, kind and fit", async () => {
  const page = await open();
  try {
    assert.equal(page.text("#title"), "模型库");
    assert.deepEqual(page.$$("nav a").slice(0, 2).map((a) => a.textContent), ["模型", "模型库"]);
    assert.ok(page.$('nav a[data-view="library"]').classList.contains("on"));
    assert.ok(page.visible("#search"));
    assert.match(page.text("#library-sum"), /^2 个模型，1 个草稿，共 /);
    // The engine's name comes with the status.
    await page.waitFor(() => /引擎 Fake engine/.test(row(page, A).textContent), { message: "engine name" });
    const text = row(page, A).textContent;
    for (const part of [/alpha-q4_k_m/, /GGUF Q4_K_M/, /llama/, /装得下/, /需要约 .* GiB，上限 .* GiB，按 4,096 上下文估算。/, /没有使用记录/]) {
      assert.match(text, part);
    }
    const draft = row(page, DRAFT);
    assert.match(draft.textContent, /草稿/);
    assert.doesNotMatch(draft.textContent, /装得下|不确定/);
    assert.deepEqual([...draft.querySelectorAll("button")].map((b) => b.textContent), ["打开所在文件夹"]);
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
});

test("saved settings change the fit, and the row keeps the focus", async () => {
  const page = await open();
  try {
    await page.waitFor(() => /引擎 Fake engine/.test(row(page, B).textContent), { message: "engine name" });
    const target = button(page, B, "tune");
    target.focus();
    await saveContext(B, 1_000_000_000);
    await page.waitFor(() => /不确定/.test(row(page, B).textContent), { message: "uncertain after saving" });
    assert.match(row(page, B).textContent, /超过上限 .*按 1,000,000,000 上下文估算。可以在调参页调小上下文。/);
    assert.notEqual(button(page, B, "tune"), target, "the list was drawn again");
    assert.equal(page.document.activeElement, button(page, B, "tune"));

    // With nothing new, a refresh leaves the list alone.
    const same = button(page, B, "tune");
    await page.window.eval("loadLibrary()");
    assert.equal(button(page, B, "tune"), same);

    page.click('#library-filter [data-filter="fits"]');
    assert.deepEqual(ids(page), [A]);
    page.click('#library-filter [data-filter="uncertain"]');
    assert.deepEqual(ids(page), [B]);
    assert.equal(page.$('#library-filter [aria-checked="true"]').textContent, "不确定");
    page.click('#library-filter [data-filter="draft"]');
    assert.deepEqual(ids(page), [DRAFT]);
    page.click('#library-filter [data-filter="all"]');
    page.type("#search", "BETA");
    assert.deepEqual(ids(page), [B]);
    page.type("#search", "nothing like it");
    assert.equal(page.text("#library-empty"), "没有匹配的模型");
    page.type("#search", "");
    assert.equal(rows(page).length, 3);
    await saveContext(B, null);
    await page.waitFor(() => /装得下/.test(row(page, B).textContent), { message: "fits again" });
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
});

test("a loaded model shows its state, and the last use sorts first", async () => {
  const page = await open();
  try {
    const r = await send("/v1/chat/completions", { model: B, messages: [{ role: "user", content: "hi" }] });
    assert.equal(r.status, 200);
    await r.text();
    await page.waitFor(() => /运行中/.test(row(page, B).textContent), { ...LOAD, message: "running" });
    assert.ok((await get("/lmm/library")).models.find((m) => m.id === B).last_used_ms > 0);
    await page.window.eval("loadLibrary()");
    assert.match(row(page, B).textContent, /上次使用 \d/);
    assert.equal(ids(page)[0], A);
    page.type("#library-sort", "used");
    assert.equal(ids(page)[0], B);
    // The loaded model takes nothing off the limit.
    assert.match(row(page, A).textContent, /装得下/);
    await send(`/lmm/models/${B}/unload`);
    await page.waitFor(() => !/运行中/.test(row(page, B).textContent), { message: "unloaded" });
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
});

test("off screen the library isn't read", async () => {
  const page = await openPage(lmm.base, { hash: "#models" });
  try {
    await page.waitFor(() => page.card(A), { message: "models page" });
    // The models page reads it too, for what fits.
    await page.go("#usage");
    const fetched = [];
    const plain = page.window.fetch;
    page.window.fetch = (input, init) => { fetched.push(String(input)); return plain(input, init); };
    await saveContext(A, 2048);
    await page.waitFor(() => fetched.includes("/lmm/models"), { message: "refresh after the event" });
    await new Promise((r) => setTimeout(r, 400));
    assert.ok(!fetched.includes("/lmm/library"));
    await page.go("#library");
    await page.waitFor(() => row(page, A) && /按 2,048 上下文/.test(row(page, A).textContent), { message: "newest settings" });
    await saveContext(A, null);
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
});

test("actions lead to the model's card and its settings", async () => {
  const page = await open();
  try {
    page.click(button(page, A, "tune"));
    await page.waitFor(() => page.visible("#drawer") && page.$("#d-body .form"), { message: "parameter form" });
    assert.ok(page.$('.tabs [data-tab="params"]').classList.contains("on"));
    page.click("#d-close");
    // The library also searches the architecture, which the models page doesn't.
    page.type("#search", "llama");
    page.click(button(page, A, "show"));
    await page.waitFor(() => page.visible("#view-models") && page.card(A), { message: "card on the models page" });
    assert.equal(page.$("#search").value, "", "a search that hides the card is cleared");
    assert.ok(page.card(A).contains(page.document.activeElement));
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
});

test("opens the folder of a known model only", { skip: process.platform !== "linux" && "would open a real window" }, async () => {
  const page = await open();
  try {
    page.click(button(page, A, "reveal"));
    await page.waitFor(async () => (await readFile(opened, "utf8").catch(() => "")) === `1\n${lmm.modelDir}\n`, { message: "folder opened" });
    assert.ok(!page.visible("#toast"));
    const r = await send("/lmm/models/..%2F..%2Fetc/reveal");
    assert.deepEqual([r.status, (await r.json()).error.code], [404, "unknown_model"]);
    await writeFile(opener, "#!/bin/sh\nexit 3\n");
    page.click(button(page, A, "reveal"));
    await page.waitFor(() => page.visible("#toast"), { message: "a failure is said" });
    assert.equal(page.text("#toast"), "没能打开文件夹。");
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
});

test("a rescan brings in new models", async () => {
  const page = await open();
  try {
    await addModels(lmm.modelDir, ["gamma"]);
    page.click("#rescan");
    await page.waitFor(() => rows(page).length === 4, { message: "new model" });
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
});

test("an empty library helps to add the first model", async () => {
  const empty = await startModeld({ models: [] });
  const page = await openPage(empty.base, { hash: "#library" });
  try {
    await page.waitFor(() => page.visible("#library-empty .welcome"), { message: "first model help" });
    assert.match(page.text("#library-empty"), /添加你的第一个模型/);
    assert.equal(page.text("#library-sum"), "");
    assert.ok(!page.visible("#library-list"));
    assertNoErrors(assert, page);
  } finally {
    page.close();
    await empty.cleanup();
  }
});
