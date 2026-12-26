// The slot for a small embedding model beside the chat model.
import assert from "node:assert/strict";
import { appendFile, readFile, writeFile } from "node:fs/promises";
import path from "node:path";
import { after, before, test } from "node:test";
import { assertNoErrors, openPage, startModeld } from "./harness.mjs";

const CHAT = "tiny-test-q4_k_m";
const CHAT2 = "second-test-q4_k_m";
const EMBED = "embed-q4_k_m";
const EMBED2 = "other-embed-q4_k_m";
const LOAD = { timeout: 20000 };

let lmm;
before(async () => {
  lmm = await startModeld({ models: ["tiny-test", "second-test", "embed", "other-embed"] });
  for (const name of ["embed", "other-embed"]) await makeEmbedding(path.join(lmm.modelDir, `${name}-Q4_K_M.gguf`));
  await appendFile(path.join(lmm.root, "engines/fake.toml"), '\n[embedding]\nargs = ["--embeddings"]\nflags = ["--embeddings"]\n[embedding.values]\nctx_size = 2048\n');
  await lmm.restart();
});
after(() => lmm?.cleanup());

// Adds the metadata that marks an embedding model to a GGUF header.
async function makeEmbedding(file) {
  const data = await readFile(file);
  const key = Buffer.from("llama.pooling_type");
  const kv = Buffer.alloc(8 + key.length + 8);
  kv.writeBigUInt64LE(BigInt(key.length), 0);
  key.copy(kv, 8);
  kv.writeUInt32LE(4, 8 + key.length);
  kv.writeUInt32LE(1, 12 + key.length);
  data.writeBigUInt64LE(data.readBigUInt64LE(16) + 1n, 16);
  await writeFile(file, Buffer.concat([data.subarray(0, 24), kv, data.subarray(24)]));
}

const send = async (path, body, method = "POST") => {
  const r = await fetch(lmm.base + path, { method, headers: { "Content-Type": "application/json" }, body: JSON.stringify(body) });
  return { status: r.status, body: await r.json() };
};
const running = async () => {
  const { models } = await (await fetch(lmm.base + "/lmm/models")).json();
  return models.filter((m) => m.instance).map((m) => m.id).sort();
};
const chat = (model) => send("/v1/chat/completions", { model, messages: [{ role: "user", content: "hi" }] });
const embed = (model) => send("/v1/embeddings", { model, input: ["你好", "hello"] });

test("questions and searches in turn swap nothing", async () => {
  assert.equal((await chat(CHAT)).status, 200);
  assert.equal((await embed(EMBED)).body.data.length, 2);
  assert.deepEqual(await running(), [EMBED, CHAT].sort());
  const { models } = await (await fetch(lmm.base + "/lmm/models")).json();
  const started = Object.fromEntries(models.filter((m) => m.instance).map((m) => [m.id, m.instance.started_at + ":" + m.instance.port]));
  for (let i = 0; i < 3; i++) {
    assert.equal((await chat(CHAT)).status, 200);
    assert.equal((await send("/api/embed", { model: EMBED, input: "hi" })).body.embeddings.length, 1);
  }
  const again = (await (await fetch(lmm.base + "/lmm/models")).json()).models.filter((m) => m.instance);
  assert.deepEqual(Object.fromEntries(again.map((m) => [m.id, m.instance.started_at + ":" + m.instance.port])), started);
  assert.ok(again.find((m) => m.id === EMBED).instance.command_line.endsWith("-c 2048 --embeddings"));

  // Another chat model takes the chat model's place, another embedding model the slot.
  assert.equal((await chat(CHAT2)).status, 200);
  assert.deepEqual(await running(), [EMBED, CHAT2].sort());
  assert.equal((await embed(EMBED2)).status, 200);
  assert.deepEqual(await running(), [EMBED2, CHAT2].sort());
  const { body: ps } = await fetch(lmm.base + "/api/ps").then(async (r) => ({ body: await r.json() }));
  assert.equal(ps.models.length, 2);

  // keep_alive 0 ends only the embedding model it was sent for.
  await send("/api/embed", { model: EMBED2, input: "hi", keep_alive: 0 });
  for (let i = 0; i < 60 && (await running()).length > 1; i++) await new Promise((r) => setTimeout(r, 100));
  assert.deepEqual(await running(), [CHAT2]);
});

test("cards and the preview say that both stay", async () => {
  await embed(EMBED);
  const page = await openPage(lmm.base);
  try {
    await page.waitFor(() => page.card(EMBED)?.querySelector(".dot.ready"), { ...LOAD, message: "embedding card" });
    assert.match(page.card(EMBED).querySelector(".model-specs").textContent, /嵌入/);
    assert.match(page.card(EMBED).textContent, /和聊天模型同时驻留/);
    assert.doesNotMatch(page.card(CHAT).textContent, /同时驻留|嵌入/);
    page.click(page.card(CHAT).querySelector('[data-act="open"]'));
    await page.waitFor(() => new RegExp(`嵌入模型 ${EMBED}（约 .*）会一起留在内存里`).test(page.text("#est") || ""), { message: "preview of a chat model" });
    page.click("#d-close");

    // An embedding model has nothing to chat with or to tune.
    page.click(page.card(EMBED).querySelector('[data-act="open"]'));
    await page.waitFor(() => /可以和聊天模型同时驻留/.test(page.text("#est") || ""), { message: "preview of an embedding model" });
    page.click('[data-tab="tune"]');
    await page.waitFor(() => /嵌入模型不生成文字/.test(page.text("#d-body")), { message: "tuning tab" });
    page.click('[data-tab="test"]');
    await page.waitFor(() => /不能聊天/.test(page.text("#d-body")), { message: "test tab" });
    const refused = await send(`/lmm/models/${EMBED}/bench`, {});
    assert.deepEqual([refused.status, refused.body.error.code], [409, "embedding_model"]);
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
});

test("a pinned embedding model keeps its room while it is unloaded", async () => {
  await send(`/lmm/models/${EMBED}/pin`, { pinned: true }, "PUT");
  await send(`/lmm/models/${EMBED}/unload`, {});
  const page = await openPage(lmm.base);
  try {
    await page.waitFor(() => page.card(CHAT));
    page.click(page.card(CHAT).querySelector('[data-act="open"]'));
    await page.waitFor(() => /已给钉住的嵌入模型/.test(page.text("#est") || ""), { message: "reserved room" });
    const slot = (embedding_slot, more) => page.window.embeddingSlotText({ embedding_slot: { model_id: "e", bytes: 1024 ** 3, ...embedding_slot }, ...more });
    assert.match(slot({ state: "leaves", reason: "memory" }).text, /内存放不下嵌入模型 e（约 1\.0 GiB），加载时会先卸载它/);
    assert.match(slot({ state: "leaves", reason: "performance" }).text, /可以钉住它/);
    assert.match(slot({ state: "stays", pinned: true, context_alone: 65536 }).text, /单独加载时是 65,536 个 token/);
    assert.match(slot({ state: "no_room" }, { embedding: true, unloads: ["big"] }).text, /加载时会先卸载 big/);
    assert.match(slot({ state: "no_room", reason: "performance" }).text, /互相替换，钉住嵌入模型/);
    assertNoErrors(assert, page);
  } finally {
    page.close();
    await send(`/lmm/models/${EMBED}/pin`, { pinned: false }, "PUT");
  }
});

test("config.toml can turn the slot off", async () => {
  await appendFile(path.join(lmm.root, "config.toml"), "\n[residency]\nembedding_slot = false\n");
  await lmm.restart();
  assert.equal((await chat(CHAT)).status, 200);
  assert.equal((await embed(EMBED)).status, 200);
  assert.deepEqual(await running(), [EMBED]);
});
