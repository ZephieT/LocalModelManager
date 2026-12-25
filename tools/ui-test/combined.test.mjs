// Features that meet: measuring a model while its idle time runs out, loading beside a
// tuning run, and quitting in the middle of one.
import assert from "node:assert/strict";
import { appendFile, readFile } from "node:fs/promises";
import path from "node:path";
import { after, before, test } from "node:test";
import { assertNoErrors, openPage, startModeld } from "./harness.mjs";

const A = "tiny-test-q4_k_m";
let lmm;
before(async () => {
  lmm = await startModeld();
  // Something to tune, and faster answers than the engine's default.
  await appendFile(path.join(lmm.root, "engines/fake.toml"), `
[[params]]
key = "tps"
label = "Speed"
type = "int"
args = ["--tps", "{value}"]
default = 150
tune = [100, 120, 140]
`);
  await lmm.restart();
});
after(async () => { await lmm?.cleanup(); });

const get = async (url) => (await fetch(lmm.base + url)).json();
const send = async (url, body) => {
  const r = await fetch(lmm.base + url, { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(body) });
  return { status: r.status, body: await r.json() };
};
const instance = async () => (await get("/lmm/models")).models.find((m) => m.id === A).instance;
async function until(check, what, ms = 15000) {
  for (const end = Date.now() + ms; Date.now() < end; await new Promise((r) => setTimeout(r, 100))) {
    const v = await check();
    if (v) return v;
  }
  throw new Error(`timed out: ${what}`);
}

test("a speed test keeps a model whose idle time is over, and it goes afterwards", async () => {
  // Loaded by a client that wants it gone one second after the answer.
  const r = await send("/api/generate", { model: A, prompt: "hi", stream: false, keep_alive: 1 });
  assert.equal(r.status, 200);
  const { body } = await send(`/lmm/models/${A}/bench`, { repeats: 1 });
  const job = await until(async () => {
    const j = await get(`/lmm/jobs/${body.job}`);
    if (j.status === "running") {
      const now = await instance();
      assert.equal(now?.state, "ready", "stays loaded while it is measured");
    }
    return j.status !== "running" && j;
  }, "speed test");
  assert.equal(job.status, "done", JSON.stringify(job.error));
  // The speed test has its row in the request log, apart from what clients used.
  const { requests } = await get("/lmm/requests?kind=bench");
  assert.deepEqual(requests.map((x) => [x.model_id, x.run_id]), [[A, job.result.record_id]]);
  assert.equal((await get("/lmm/usage")).totals.requests, 1);
  await until(async () => !(await instance()), "idle unload after the speed test");
  const { events } = await get("/lmm/events/recent");
  assert.equal(events.findLast((e) => e.code === "model_unloaded").reason, "keep_alive");
});

test("a load that only tuning keeps out says so", async () => {
  const page = await openPage(lmm.base);
  try {
    await page.waitFor(() => page.card(A));
    const real = page.window.fetch;
    page.window.fetch = (url, opts) => String(url).endsWith("/load")
      ? Promise.resolve(new Response(JSON.stringify({ error: { type: "not_enough_memory", message: "x", details: {
          model_id: A, needed_bytes: 2 ** 34, in_use_bytes: 2 ** 34, budget_bytes: 2 ** 34, would_unload: [], reserved_bytes: 2 ** 33, other_programs: [] } } }), { status: 409 }))
      : real(url, opts);
    page.click(page.card(A).querySelector('[data-act="load"]'));
    await page.waitFor(() => /正在进行的调参或引擎测试占了 8\.0 GiB/.test(page.window.document.body.textContent), { message: "the reason" });
    assert.doesNotMatch(page.window.document.body.textContent, /即使卸载其他模型也放不下/);
    const { tuneHeadline, jobError } = page.window;
    const early = { status: "interrupted", interrupted_by: "memory", goal: "speed", best_index: 0, trials: [{ bench: {} }, {}] };
    assert.match(tuneHeadline(early, "现在"), /内存被别的模型或程序占用了，提前结束/);
    assert.match(jobError("skipped: the model needs more than the memory budget that is left"), /可以先卸载其他模型再试/);
    assertNoErrors(assert, page);
  } finally { page.close(); }
});

test("quitting while tuning stops the engine and keeps what was measured", async () => {
  const { body } = await send(`/lmm/models/${A}/autotune`, { max_trials: 40, repeats: 1 });
  await until(async () => (await get(`/lmm/jobs/${body.job}`)).detail?.trials?.length >= 1, "a finished trial");
  await lmm.stop();
  const history = JSON.parse(await readFile(path.join(lmm.root, "tune-history.json"), "utf8"));
  const last = history.models[A].at(-1);
  assert.equal(last.status, "cancelled");
  assert.ok(last.trials.length >= 1);
});
