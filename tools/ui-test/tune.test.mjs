// The auto-tune tab: structured progress, cancelling, goals, the comparison table, adopting
// a result and the history. The fake engine's "--tps" flag makes some values faster.
import assert from "node:assert/strict";
import { mkdir, readFile, rename, writeFile } from "node:fs/promises";
import path from "node:path";
import { after, before, beforeEach, test } from "node:test";
import { assertNoErrors, openPage, startModeld } from "./harness.mjs";

const MODEL = "tiny-test-q4_k_m";
const OTHER = "other-q4_k_m";

let lmm;
before(async () => {
  lmm = await startModeld({ models: ["tiny-test", "other"] });
  const file = path.join(lmm.root, "engines/fake.toml");
  const toml = await readFile(file, "utf8");
  await writeFile(file, `${toml}
[[params]]
key = "tps"
label = "目标速度"
type = "int"
args = ["--tps", "{value}"]
tune = [150, 300, 600]

[[params]]
key = "color"
label = "颜色"
type = "string"
args = ["--color", "{value}"]
default = "red"
tune = ["red"]
`);
  assert.equal((await post("/lmm/rescan")).status, 200);
});
after(() => lmm?.cleanup());

const json = async (p) => (await fetch(lmm.base + p)).json();
const post = (p, body = {}, method = "POST") =>
  fetch(lmm.base + p, { method, headers: { "Content-Type": "application/json" }, body: JSON.stringify(body) });
const save = (load) => post(`/lmm/models/${MODEL}/profile`, { load }, "PUT");
const history = async (id = MODEL) => (await json(`/lmm/models/${id}/tune-history`)).records;

async function finished(job, timeout = 60000) {
  const end = Date.now() + timeout;
  for (;;) {
    const j = await json(`/lmm/jobs/${job}`);
    if (j.status !== "running") return j;
    assert.ok(Date.now() < end, "job ended in time");
    await new Promise((r) => setTimeout(r, 100));
  }
}

async function openTune(page, id = MODEL) {
  await page.waitFor(() => page.card(id));
  page.click(page.card(id).querySelector('[data-act="open"]'));
  await page.waitFor(() => page.window.eval("detail?.id") === id, { message: "drawer" });
  page.click('.tabs [data-tab="tune"]');
  await page.waitFor(() => page.$("#tune"), { message: "tune tab" });
}

beforeEach(() => save({ tps: 150 }));

test("tuning compares every combination with the current parameters and saves only on request", async () => {
  const page = await openPage(lmm.base);
  try {
    await openTune(page);
    assert.equal(page.$("#goal").value, "speed", "generation speed stays the default goal");
    page.type("#repeats", "2");
    page.click("#tune");
    await page.waitFor(() => /第 \d 组，最多 3 组/.test(page.text("#tune-step") || ""), { message: "progress" });
    assert.ok(page.$("#tune").disabled && page.$("#bench").disabled, "nothing else can start meanwhile");
    await page.waitFor(() => page.$$("#tune-trials tbody tr").length >= 1, { timeout: 30000, message: "finished trials show while tuning" });
    const adopt = await page.waitFor(() => page.$("#job [data-adopt]"), { timeout: 60000, message: "result" });

    const rows = page.$$("#job .tune-table tbody tr").map((tr) => [...tr.cells].map((c) => c.textContent.trim()));
    // "red" is the default color: the command would be the same, so it isn't tried.
    assert.deepEqual(rows.map((r) => r[0]), ["现在的参数", "目标速度 300", "目标速度 600 最好"]);
    assert.match(rows[1][1], /^\d+(\.\d)?\s+快 \d+(\.\d)?%$/);
    assert.match(rows[2][3], /GiB$/);
    assert.match(page.text("#job .tune-headline"), /^生成速度比现在快 \d+%。$/);
    assert.deepEqual((await json(`/lmm/models/${MODEL}/profile`)).load.tps, 150, "tuning saves nothing by itself");

    page.click(adopt);
    await page.waitFor(() => page.text("#toast") === "已采用，下次加载时生效", { message: "adopted toast" });
    assert.equal((await json(`/lmm/models/${MODEL}/profile`)).load.tps, 600);
    assert.ok(!page.$("#tune").disabled, "can tune again");

    // The run is in the history, with its table behind a button.
    const detail = await page.waitFor(() => page.$("#tune-history [data-rec]"), { message: "history row" });
    assert.match(page.text("#tune-history tbody tr"), /调参：最快生成速度/);
    page.click(detail);
    assert.match(page.text(".tune-record .tune-headline"), /比当时快/);
    assert.equal(page.$$(".tune-record .tune-table tbody tr").length, 3);
    page.click(detail);
    assert.equal(page.$(".tune-record"), null);
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
});

test("the job and its events say where tuning stands, and the record says what ran", async () => {
  const before = (await json("/lmm/events/recent")).events.length;
  const { job } = await (await post(`/lmm/models/${MODEL}/autotune`, { goal: "balanced", max_trials: 2, repeats: 3 })).json();
  const j = await finished(job);
  assert.equal(j.status, "done", j.error);
  const r = j.result;
  assert.equal(r.trials.length, 2);
  assert.equal(r.complete, false, "a value was left out");
  assert.equal(r.trials[0].gain, 1);
  assert.deepEqual(r.trials[1].changed, { tps: 300 });
  assert.equal(r.best_index, 1);
  assert.equal(r.best.tps, 300);
  assert.ok(r.gain > 1.1 && r.trials[1].bench.runs.length >= 2, "gain and runs");
  assert.ok(r.trials[1].bench.peak_memory_bytes > 0, "peak memory");
  // The fake engine prints no version, which is recorded as unknown.
  assert.deepEqual(r.engine, { id: "fake", name: "Fake engine", version: null });

  const events = (await json("/lmm/events/recent")).events.slice(before).filter((e) => e.job_id === job);
  const steps = events.filter((e) => e.code === "job_progress" && e.data).map((e) => `${e.data.trial}/${e.data.planned} ${e.data.phase} ${e.data.run}`);
  for (const s of ["1/2 loading 0", "1/2 warmup 0", "1/2 measuring 1", "1/2 measuring 2", "2/2 loading 0"]) assert.ok(steps.includes(s), `${s} in ${steps}`);
  assert.equal(events.at(-1).code, "job_finished");

  const [saved] = await history();
  assert.equal(saved.id, r.id);
  assert.equal(saved.goal, "balanced");
});

test("adopting an old result keeps settings changed since", async () => {
  await save({ tps: 150, ctx_size: 1024 });
  const page = await openPage(lmm.base);
  try {
    await openTune(page);
    page.click(await page.waitFor(() => page.$("#tune-history [data-rec]")));
    page.click(await page.waitFor(() => page.$(".tune-record [data-adopt]")));
    await page.waitFor(() => page.text("#toast") === "已采用，下次加载时生效", { message: "adopted toast" });
    const { load } = await json(`/lmm/models/${MODEL}/profile`);
    assert.deepEqual([load.tps, load.ctx_size], [300, 1024]);
    await page.waitFor(() => page.window.eval("detail.effective.values.tps") === 300, { message: "the parameters tab shows it" });
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
});

test("cancelling before anything was measured leaves no result and no record", async () => {
  const known = (await history()).length;
  const page = await openPage(lmm.base);
  try {
    await openTune(page);
    page.click("#tune");
    page.click(await page.waitFor(() => page.$("#tune-cancel")));
    await page.waitFor(() => /已取消，还没有测完任何一组/.test(page.text("#job") || ""), { timeout: 25000, message: "cancelled" });
    assert.ok(!page.$("#tune").disabled);
    assert.equal((await history()).length, known);
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
});

test("cancelling stops the engine and keeps what was measured", async () => {
  await save({ tps: 60 });
  const page = await openPage(lmm.base);
  try {
    await openTune(page);
    page.click("#tune");
    await page.waitFor(() => /第 2 组/.test(page.text("#tune-step") || ""), { timeout: 40000, message: "second combination" });

    // Reopening the tab finds the running job again.
    page.click('.tabs [data-tab="params"]');
    page.click('.tabs [data-tab="tune"]');
    const cancel = await page.waitFor(() => page.$("#tune-cancel"), { message: "progress after reopening" });
    page.click(cancel);
    await page.waitFor(() => /已取消，只测完了现在的参数/.test(page.text("#job") || ""), { timeout: 25000, message: "cancelled result" });
    assert.equal(page.$$("#job .tune-table tbody tr").length, 1);
    assert.ok(!page.$("#tune").disabled);
    await page.waitFor(() => /已取消/.test(page.text("#tune-history tbody tr") || ""), { message: "history says cancelled" });
    // Its memory is free again: a load finds nothing in the way.
    const status = await json("/lmm/status");
    assert.ok(!status.system_warnings?.some((w) => w.code === "stray_engine"), "no engine left behind");
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
});

test("only one measurement runs at a time, whichever model it is for", async () => {
  // Slow enough to still run when the page is open; the job is cancelled below.
  await save({ tps: 20 });
  const { job } = await (await post(`/lmm/models/${MODEL}/autotune`)).json();
  const refused = await post(`/lmm/models/${OTHER}/autotune`);
  assert.equal(refused.status, 409);
  const { error } = await refused.json();
  assert.equal(error.code, "tune_busy");
  assert.deepEqual([error.details.job, error.details.model_id], [job, MODEL]);
  assert.equal((await json("/lmm/jobs")).jobs[0].id, job, "newest first");

  const page = await openPage(lmm.base);
  try {
    await openTune(page, OTHER);
    await page.waitFor(() => page.visible("#tune-other"), { message: "says what is running" });
    assert.match(page.text("#tune-other"), new RegExp(`^${MODEL} 正在测速或调参`));
    assert.ok(page.$("#tune").disabled);
    assert.equal((await post(`/lmm/jobs/${job}/cancel`)).status, 200);
    await page.waitFor(() => !page.$("#tune").disabled, { timeout: 25000, message: "free again" });
    assert.ok(!page.visible("#tune-other"));
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
  assert.equal((await post(`/lmm/jobs/${job}/cancel`)).status, 409);
  assert.equal((await post("/lmm/jobs/job999/cancel")).status, 404);
});

test("the longest context is found, and bad requests are refused", async () => {
  // The engine offers 1024, 2048 and 8192; the model itself stops at 4096.
  await save({ tps: 600, ctx_size: 2048 });
  const { job } = await (await post(`/lmm/models/${MODEL}/autotune`, { goal: "context" })).json();
  const { result, status } = await finished(job);
  assert.equal(status, "done");
  assert.deepEqual(result.trials.map((t) => t.context), [2048, 4096], "starts from the current length");
  assert.equal(result.best.ctx_size, 4096);
  assert.equal(result.base_context, 2048);
  assert.ok(result.trials.every((t) => t.bench.runs.length === 1), "one run is enough to see that it loads");
  assert.equal((await post(`/lmm/models/${MODEL}/autotune`, { goal: "cheapest" })).status, 400);

  const page = await openPage(lmm.base);
  try {
    await openTune(page);
    page.click(await page.waitFor(() => page.$("#tune-history [data-rec]")));
    assert.equal(page.text(".tune-record .tune-headline"), "能加载的最长上下文是 4,096，当时是 2,048。");
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
});

test("starting parameters that don't load end the job with the reason", async () => {
  await save({ tps: 150, extra_args: ["--version"] });
  const page = await openPage(lmm.base);
  try {
    await openTune(page);
    page.click("#tune");
    await page.waitFor(() => /现在的参数加载不了/.test(page.text("#job") || ""), { timeout: 20000, message: "failure" });
    assert.ok(!page.$("#tune").disabled);
    // Still there when the tab is opened again: a failure isn't in the history.
    page.click('.tabs [data-tab="params"]');
    page.click('.tabs [data-tab="tune"]');
    await page.waitFor(() => /现在的参数加载不了/.test(page.text("#job") || ""), { message: "failure after reopening" });
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
});

test("a client that loads the model ends tuning early", async () => {
  await save({ tps: 150 });
  const { job } = await (await post(`/lmm/models/${MODEL}/autotune`, { repeats: 2 })).json();
  const measured = async () => (await json(`/lmm/jobs/${job}`)).detail?.trial === 2;
  for (let i = 0; !(await measured()); i++) {
    assert.ok(i < 400, "second combination reached");
    await new Promise((r) => setTimeout(r, 50));
  }
  // The tiny model fits beside the running trial.
  assert.equal((await post(`/lmm/models/${MODEL}/load`)).status, 200);
  const { status, result } = await finished(job);
  await post(`/lmm/models/${MODEL}/unload`);
  assert.deepEqual([status, result.status, result.complete], ["done", "interrupted", false]);
  assert.ok(result.trials.every((t) => t.ok), "only combinations that ran");
});

test("speed tests are kept, compared with the last one, and follow a moved model", async () => {
  assert.equal((await post(`/lmm/models/${MODEL}/load`, { params: { tps: 600 } })).status, 200);
  for (let i = 0; (await json(`/lmm/models/${MODEL}`)).instance?.state !== "ready"; i++) {
    assert.ok(i < 200, "model ready");
    await new Promise((r) => setTimeout(r, 100));
  }
  const page = await openPage(lmm.base);
  try {
    await openTune(page);
    for (const n of [1, 2]) {
      const known = (await history()).length;
      await page.waitFor(() => page.$("#bench")?.disabled === false, { message: "speed test ready" });
      page.click("#bench");
      await page.waitFor(async () => (await history()).length === known + 1, { timeout: 30000, message: `speed test ${n} saved` });
      await page.waitFor(() => /生成速度/.test(page.text("#job") || ""), { message: "speed test result" });
    }
    assert.match(page.text("#job"), /比上次(一样快|快|慢)/);
    assert.match(page.text("#tune-history tbody tr"), /测速/);
    const [saved] = await history();
    assert.equal(saved.params.tps, 600);

    // A result says so when the engine has another version by now.
    const opened = (then, now) => {
      page.window.eval(`tuneRecords[0].engine.version = ${JSON.stringify(then)};
        status.engines.find((e) => e.id === "fake").version = ${JSON.stringify(now)};`);
      page.click("#tune-history [data-rec]");
      const text = page.text(".tune-record");
      page.click("#tune-history [data-rec]");
      return text;
    };
    assert.match(opened("version: 12990 (aaa)", "version: 13005 (bbb)"), /这次结果是用 12990 \(aaa\) 测的，现在是 13005 \(bbb\)/);
    assert.doesNotMatch(opened("version: 13005 (bbb)", "version: 13005 (bbb)"), /这次结果是用/);
    assert.doesNotMatch(opened(null, "version: 13005 (bbb)"), /这次结果是用/);
    assertNoErrors(assert, page);
  } finally {
    page.close();
    await post(`/lmm/models/${MODEL}/unload`);
  }

  const count = (await history()).length;
  await mkdir(path.join(lmm.modelDir, "moved"));
  await post("/lmm/rescan");
  await rename(path.join(lmm.modelDir, "tiny-test-Q4_K_M.gguf"), path.join(lmm.modelDir, "moved/tiny-test-Q4_K_M.gguf"));
  await post("/lmm/rescan");
  assert.equal((await history()).length, count);
  await lmm.restart();
  assert.equal((await history()).length, count, "history survives a restart");
});
