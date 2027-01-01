// Advice for a model that doesn't fit in dedicated VRAM. Only Windows reports a graphics
// card, so the test adds the card's part to the real preview.
import assert from "node:assert/strict";
import { readFile, writeFile } from "node:fs/promises";
import path from "node:path";
import { after, before, test } from "node:test";
import { assertNoErrors, openPage, startModeld } from "./harness.mjs";

const MODEL = "tiny-test-q4_k_m";
const GIB = 1024 ** 3;

let lmm;
before(async () => {
  lmm = await startModeld();
  const file = path.join(lmm.root, "engines/fake.toml");
  const toml = await readFile(file, "utf8");
  await writeFile(file, `${toml}
[[params]]
key = "cache_type"
label = "KV 缓存类型"
type = "choice"
choices = ["f16", "q8_0"]
args = ["--cache", "{value}"]

[[params]]
key = "gpu_layers"
label = "GPU 层数"
type = "string"
args = ["-ngl", "{value}"]
`);
  const r = await fetch(lmm.base + "/lmm/rescan", { method: "POST", headers: { "Content-Type": "application/json" }, body: "{}" });
  assert.equal(r.status, 200);
});
after(() => lmm?.cleanup());

const advice = {
  adapter: { name: "Test GPU", budget_bytes: 22 * GIB },
  estimated_bytes: 23 * GIB,
  over_budget: true,
  available_bytes: 20 * GIB,
  other_used_bytes: 2 * GIB,
  layers: 32,
  suggested_layers: 24,
  suggested_ctx: 2048,
  suggested_cache_type: "q8_0",
};

// Opens the parameters of the model; `asked` collects what each preview was asked for.
async function openParams(asked) {
  const page = await openPage(lmm.base);
  const real = page.window.fetch;
  page.window.fetch = async (input, init) => {
    const reply = await real(input, init);
    if (!String(input).endsWith("/preview")) return reply;
    asked.push(JSON.parse(init.body).params);
    const body = { ...(await reply.json()), gpu: advice };
    return new Response(JSON.stringify(body), { headers: { "Content-Type": "application/json" } });
  };
  await page.waitFor(() => page.card(MODEL));
  page.click(page.card(MODEL).querySelector('[data-act="open"]'));
  await page.waitFor(() => page.$("#est .warn-line .btn"), { message: "advice" });
  return page;
}

const button = (page, text) => page.$$("#est .warn-line .btn").find((b) => b.textContent.includes(text));

test("advice for a full card keeps the context it was worked out for", async () => {
  const cases = [
    ["Q8 KV", "cache_type", "q8_0"],
    ["建议层数", "gpu_layers", "24"],
  ];
  for (const [name, key, value] of cases) {
    const asked = [];
    const page = await openParams(asked);
    try {
      assert.equal(page.$("#p_ctx_size").value, "", "the context is automatic");
      const count = asked.length;
      page.click(button(page, name));
      await page.waitFor(() => asked.length > count, { message: "a new preview" });
      // 4096 is what the fake engine uses by itself.
      assert.equal(asked.at(-1).ctx_size, 4096, name);
      assert.equal(String(asked.at(-1)[key]), value);
      assertNoErrors(assert, page);
    } finally {
      page.close();
    }
  }
});

test("a context the user typed stays until its own button replaces it", async () => {
  const asked = [];
  const page = await openParams(asked);
  try {
    page.type("#p_ctx_size", "8192");
    await page.waitFor(() => asked.at(-1).ctx_size === 8192 && button(page, "Q8 KV"));
    page.click(button(page, "Q8 KV"));
    await page.waitFor(() => asked.at(-1).cache_type === "q8_0");
    assert.equal(asked.at(-1).ctx_size, 8192);
    page.click(button(page, "上下文设为"));
    await page.waitFor(() => asked.at(-1).ctx_size === 2048);
    // Nothing fits on the card: "0 layers or fewer" would make no sense.
    const none = page.window.gpuHint({ ...advice, suggested_cache_type: undefined, suggested_ctx: undefined, suggested_layers: 0 });
    assert.match(none, /全部用 CPU 运行/);
    assert.doesNotMatch(none, /0 层或更少/);
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
});
