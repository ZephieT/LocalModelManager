// The event stream (/lmm/events) and the page refreshing from it instead of polling.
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

const post = (path, body = {}) =>
  fetch(lmm.base + path, { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(body) });

async function unloadAll() {
  const { models } = await (await fetch(lmm.base + "/lmm/models")).json();
  for (const m of models.filter((m) => m.instance)) await post(`/lmm/models/${m.id}/unload`);
}

// Opens /lmm/events and collects { id, ...event } in `seen`.
function listen(headers = {}, query = "") {
  const controller = new AbortController();
  const seen = [];
  const done = (async () => {
    const r = await fetch(lmm.base + "/lmm/events" + query, { headers, signal: controller.signal });
    assert.equal(r.status, 200);
    assert.match(r.headers.get("content-type"), /text\/event-stream/);
    const decoder = new TextDecoder();
    let buf = "";
    for await (const chunk of r.body) {
      buf += decoder.decode(chunk, { stream: true });
      let end;
      while ((end = buf.indexOf("\n\n")) >= 0) {
        const block = buf.slice(0, end);
        buf = buf.slice(end + 2);
        const id = block.match(/^id: ?(.*)$/m)?.[1];
        const data = block.split("\n").filter((l) => l.startsWith("data:")).map((l) => l.slice(5).trim()).join("\n");
        if (data) seen.push({ sse_id: id, ...JSON.parse(data) });
      }
    }
  })().catch((e) => { if (e.name !== "AbortError") throw e; });
  return {
    seen,
    done,
    close: () => controller.abort(),
    async wait(fn, ms = 20000) {
      const end = Date.now() + ms;
      for (;;) {
        const hit = seen.find(fn);
        if (hit) return hit;
        if (Date.now() > end) throw new Error("no such event; got " + JSON.stringify(seen.map((e) => e.code)));
        await new Promise((r) => setTimeout(r, 50));
      }
    },
  };
}

test("the stream reports loads and unloads with stable codes and growing ids", async () => {
  const s = listen();
  try {
    const hello = await s.wait((e) => e.code === "connected");
    assert.equal(hello.sse_id, hello.id);
    assert.match(hello.id, /^[0-9a-f]+-\d+$/);
    assert.equal(hello.data.version.length > 0, true);

    assert.equal((await post(`/lmm/models/${A}/load`)).status, 200);
    const loading = await s.wait((e) => e.code === "model_loading" && e.model_id === A);
    const ready = await s.wait((e) => e.code === "model_ready" && e.model_id === A, LOAD.timeout);
    assert.equal(loading.reason, "request");
    assert.equal(loading.data.engine_id, "fake");
    const seq = (e) => Number(e.id.split("-").pop());
    assert.ok(seq(ready) > seq(loading));
    assert.match(ready.message, /is ready/);

    await post(`/lmm/models/${A}/unload`);
    const gone = await s.wait((e) => e.code === "model_unloaded" && e.model_id === A);
    assert.equal(gone.reason, "user");

    const settings = await fetch(lmm.base + "/lmm/settings", {
      method: "PUT", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ auto_load: true }),
    });
    assert.equal(settings.status, 200);
    const changed = await s.wait((e) => e.code === "settings_changed");
    assert.equal(changed.data.auto_load, true);
  } finally {
    s.close();
    await s.done;
  }
});

test("a reconnecting client gets what it missed, or one resync", async () => {
  const recent = await (await fetch(lmm.base + "/lmm/events/recent")).json();
  assert.ok(recent.events.length >= 4, "kept events");
  const loading = recent.events.find((e) => e.code === "model_loading");
  const before = String(Number(loading.id.split("-").pop()) - 1);
  const boot = loading.id.split("-")[0];

  // Last-Event-ID header, as EventSource sends it.
  let s = listen({ "Last-Event-ID": `${boot}-${before}` });
  try {
    await s.wait((e) => e.code === "settings_changed");
    const codes = s.seen.map((e) => e.code);
    assert.equal(codes[0], "connected");
    assert.deepEqual(codes.slice(1, 5), ["model_loading", "model_ready", "model_unloading", "model_unloaded"]);
    assert.ok(!codes.includes("resync"));
  } finally { s.close(); await s.done; }

  // The query parameter works the same, and an up-to-date client gets nothing extra.
  s = listen({}, `?last_id=${encodeURIComponent(recent.last_id)}`);
  try {
    await s.wait((e) => e.code === "connected");
    await new Promise((r) => setTimeout(r, 300));
    assert.deepEqual(s.seen.map((e) => e.code), ["connected"]);
  } finally { s.close(); await s.done; }

  // An id from another run (or garbage) can't be replayed.
  s = listen({ "Last-Event-ID": "ffffffff-3" });
  try {
    const resync = await s.wait((e) => e.code === "resync");
    assert.equal(resync.id, recent.last_id);
  } finally { s.close(); await s.done; }
});

test("the page follows loads made elsewhere at once, without waiting for a poll", async () => {
  await unloadAll();
  const page = await openPage(lmm.base);
  try {
    await page.waitFor(() => page.window.eval("eventStream.connected"), { message: "stream connected" });
    await page.waitFor(() => page.card(A));
    // Let the start-up refresh pass so only an event can update the card now.
    await new Promise((r) => setTimeout(r, 500));
    const started = Date.now();
    assert.equal((await post(`/lmm/models/${A}/load`)).status, 200);
    await page.waitFor(() => page.card(A)?.querySelector(".state")?.textContent.trim() === "运行中", { ...LOAD, message: "card shows ready" });
    // The fallback poll runs every 10 s while the stream is open.
    assert.ok(Date.now() - started < 8000, "updated by the event, not the poll");
    await post(`/lmm/models/${A}/unload`);
    await page.waitFor(() => !page.card(A)?.querySelector('[data-act="unload"]'), { message: "card shows unloaded" });
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
});

test("the tune tab redraws its buttons when the model loads or unloads", async () => {
  await unloadAll();
  const page = await openPage(lmm.base);
  try {
    await page.waitFor(() => page.window.eval("eventStream.connected"), { message: "stream connected" });
    await page.waitFor(() => page.card(A));
    page.click(page.card(A).querySelector('[data-act="open"]'));
    await page.waitFor(() => page.window.eval("detail?.id") === A, { message: "drawer" });
    page.click('.tabs button[data-tab="tune"]');
    await page.waitFor(() => page.$("#tune") && page.$("#bench"), { message: "tune tab" });
    assert.equal(page.$("#bench").disabled, true);
    assert.equal(page.$("#tune").disabled, false);
    page.$("#goal").value = "context";
    page.$("#trials").value = "7";

    assert.equal((await post(`/lmm/models/${A}/load`)).status, 200);
    await page.waitFor(() => page.$("#bench")?.disabled === false, { ...LOAD, message: "bench enabled once ready" });
    assert.equal(page.$("#tune").disabled, true);
    assert.equal(page.$("#goal").value, "context", "goal kept");
    assert.equal(page.$("#trials").value, "7", "trials kept");

    await post(`/lmm/models/${A}/unload`);
    await page.waitFor(() => page.$("#tune")?.disabled === false, { message: "tune enabled after unload" });
    assert.equal(page.$("#bench").disabled, true);
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
});

test("switching auto-load keeps sharing edits in progress", async () => {
  const page = await openPage(lmm.base, { hash: "#connect" });
  try {
    const toggle = await page.waitFor(() => page.$("#sharing #lan-toggle"), { message: "sharing switch" });
    const panel = page.$("#sharing");
    toggle.click();
    await page.waitFor(() => /选择共享模型/.test(page.text("#sharing .state")), { message: "choosing models" });
    const box = page.$("#autoload");
    const was = box.checked;
    box.click();
    await page.waitFor(() => /自动加载|仅显示已加载/.test(page.text("#toast")), { message: "auto-load saved" });
    const now = await (await fetch(lmm.base + "/lmm/status")).json();
    assert.equal(now.auto_load, !was);
    // Give a redraw time to happen, if anything still redraws the view.
    await new Promise((r) => setTimeout(r, 500));
    assert.equal(page.$("#sharing"), panel, "sharing panel not rebuilt");
    assert.match(page.text("#sharing .state"), /选择共享模型/);
    assert.equal(page.$("#autoload").checked, !was);
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
});

// Runs last: it stops modeld.
test("unloading a model that is still loading isn't reported as a failure", async () => {
  const s = listen();
  try {
    await s.wait((e) => e.code === "connected");
    assert.equal((await post(`/lmm/models/${A}/load`)).status, 200);
    assert.equal((await post(`/lmm/models/${A}/unload`)).status, 200);
    await s.wait((e) => e.code === "model_unloaded" && e.reason === "user");
    // The load notices the stopped engine within half a second.
    await new Promise((r) => setTimeout(r, 1200));
    assert.deepEqual(s.seen.filter((e) => e.code === "model_failed"), []);
  } finally {
    s.close();
    await s.done;
  }
});

test("quitting isn't held up by an open event stream", async () => {
  const s = listen();
  try {
    await s.wait((e) => e.code === "connected");
    const started = Date.now();
    await lmm.stop();
    // stop() waits up to 5 s before it kills; a stream that blocks shutdown hits that.
    assert.ok(Date.now() - started < 4000, `modeld took ${Date.now() - started} ms to exit`);
    await s.done;
  } finally {
    s.close();
  }
});
