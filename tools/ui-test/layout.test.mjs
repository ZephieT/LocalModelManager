// Measures the page in a real browser: edges, gaps, insets and row heights, and what moves the window.
// jsdom has no layout, so the other tests can't see this. Needs Chrome or Chromium: CHROME_BIN, or one of the usual
// names. Without one the tests are skipped, except in CI.
import assert from "node:assert/strict";
import { spawn, spawnSync } from "node:child_process";
import { mkdtemp, rm } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { after, before, test } from "node:test";
import { startModeld } from "./harness.mjs";

const NAMES = [process.env.CHROME_BIN, "google-chrome", "google-chrome-stable", "chromium", "chromium-browser", "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"];
const chrome = NAMES.find((name) => name && spawnSync(name, ["--version"]).status === 0);
const skip = !chrome && !process.env.CI ? "no Chrome found; set CHROME_BIN" : false;
const SIZES = [[900, 600], [1041, 872], [1180, 780], [1370, 930]];
const GiB = 1024 ** 3;

let lmm, browser, profile, send, listeners = [];
before(async () => {
  if (skip) return;
  lmm = await startModeld();
  profile = await mkdtemp(path.join(os.tmpdir(), "lmm-layout-"));
  browser = spawn(chrome, ["--headless=new", "--no-sandbox", "--disable-gpu", "--hide-scrollbars", "--remote-debugging-port=0", `--user-data-dir=${profile}`, "about:blank"], { stdio: ["ignore", "ignore", "pipe"] });
  const address = await new Promise((resolve, reject) => {
    let text = "";
    browser.stderr.on("data", (d) => { text += d; const hit = text.match(/ws:\/\/\S+/); if (hit) resolve(hit[0]); });
    browser.on("exit", () => reject(new Error("Chrome ended: " + text.slice(-400))));
  });
  const socket = new WebSocket(address);
  await new Promise((resolve, reject) => { socket.onopen = resolve; socket.onerror = reject; });
  const open = new Map();
  let serial = 0;
  socket.onmessage = ({ data }) => {
    const m = JSON.parse(data);
    if (!m.id) return listeners.forEach((l) => l(m));
    const [resolve, reject] = open.get(m.id);
    open.delete(m.id);
    if (m.error) reject(new Error(m.error.message)); else resolve(m.result);
  };
  send = (method, params = {}, sessionId) => new Promise((resolve, reject) => { open.set(++serial, [resolve, reject]); socket.send(JSON.stringify({ id: serial, method, params, sessionId })); });
}, { timeout: 60000 });
after(async () => {
  browser?.kill();
  await lmm?.cleanup();
  if (profile) await rm(profile, { recursive: true, force: true, maxRetries: 5 }).catch(() => {});
});

// A computer as they are: few models, one that is only a name, one never used, one with a long name.
const model = (id, name, size, extra = {}) => ({
  id, display_name: name, format: "gguf", quant: "Q4_K_M", size_bytes: size * GiB, engines: ["fake"], aliases: [], draft_candidates: [], embedding: false,
  gguf: null, instance: null, is_draft: false, mmproj: null, pinned: false, repo: null, residency: { idle_limit: null, loaded_by: null, unload_at: null }, source: "folder", ...extra,
});
const MODELS = () => [
  model("alpha-27b", "Alpha 27B", 32.8, { mmproj: "x", draft_candidates: ["d"] }),
  model("by-name-1.5-30b", "by-name-1.5-30b", 13.6, { format: "remote", quant: null }),
  model("only-a-name", "Only A Name", 0, { format: "remote", quant: null }),
  model("gamma-12b", "Gamma_V10_Final", 9.1, { quant: "Q6_K" }),
  model("delta-long", "Delta 4 26B A4B It Ultra Long Name With More Words", 14.4),
];
const SPEED = { "alpha-27b": 63, "by-name-1.5-30b": 16.2, "gamma-12b": 23.2 };
const FIT = (m) => (m.format !== "remote" ? { code: "fits", level: "fits", needed_bytes: m.size_bytes * 1.2, limit_bytes: 20.4 * GiB, ctx_size: 65536 } : { code: "no_metadata", level: "uncertain", needed_bytes: m.size_bytes * 1.08, limit_bytes: 20.4 * GiB, ctx_size: null });
function data({ count = 5, running = null, many = false }) {
  let models = MODELS().slice(0, count);
  if (many) models = Array.from({ length: 12 }, (_, i) => ({ ...MODELS()[i % 5], id: `m-${i}`, display_name: `${MODELS()[i % 5].display_name} ${i}` }));
  if (running) {
    const m = models.find((x) => x.id === running);
    m.instance = { active: 0, base_url: "http://127.0.0.1:9/v1", beside: false, context: 65536, context_source: "set", engine: "fake", est_memory_bytes: 12 * GiB, last_gen_tps: null, managed: true, model_id: m.id, port: 18100, requests: 0, state: "ready", unloaded: [], warnings: [] };
  }
  const row = (id) => ({ model_id: id, requests: 33, prompt_tokens: 231000, completion_tokens: 17160, cached_tokens: 0, failed: 0, stopped: 0, gen_tps: SPEED[id], ttft_ms: 900, last_ms: Date.now() - 4 * 864e5 });
  const request = (i) => ({ id: i, model_id: "alpha-27b", engine_id: "fake", kind: "request", api: "openai", origin: "local", device: null, device_id: null, path: "/v1/chat/completions", stream: true, started_ms: Date.now() - i * 864e5, prompt_tokens: 11870, completion_tokens: 910, cached_tokens: 0, ttft_ms: 4900, duration_ms: 11000, gen_tps: 15 + i, prompt_tps: 900, status: 200, result: i % 4 ? "done" : "failed", aborted: false, error: null, anatomy: null });
  const by_model = Object.keys(SPEED).map(row);
  return {
    "/lmm/models": { models },
    "/lmm/library": { total_bytes: 57 * GiB, models: models.map((m) => ({ ...m, vision: !!m.mmproj, path: "/models/" + m.id, runnable: true, last_used_ms: SPEED[m.id] ? Date.now() - 4 * 864e5 : null, fit: FIT(m) })) },
    "/lmm/requests": { requests: Array.from({ length: 9 }, (_, i) => request(i)), next: null },
    "/lmm/usage": { totals: { ...row("alpha-27b"), requests: 99 }, retention: { days: 90, max_rows: 1000, oldest_ms: 1, rows: 99, saved: true }, by_model, by_day: [], by_device: [{ ...row("alpha-27b"), origin: "local", device: null, device_id: null }] },
  };
}

async function openPage([width, height], hash, state) {
  const { targetId } = await send("Target.createTarget", { url: "about:blank" });
  const { sessionId } = await send("Target.attachToTarget", { targetId, flatten: true });
  const on = (method, params) => send(method, params, sessionId);
  await on("Page.enable");
  await on("Emulation.setEmulatedMedia", { features: [{ name: "prefers-reduced-motion", value: "reduce" }] });
  await on("Emulation.setDeviceMetricsOverride", { width, height, deviceScaleFactor: 1, mobile: false });
  await on("Page.addScriptToEvaluateOnNewDocument", { source: `(() => { const fixed = ${JSON.stringify(data(state))}, real = window.fetch;
    Object.defineProperty(navigator, "platform", { get: () => "MacIntel" });
    window.fetch = (input, init) => { const at = new URL(String(input), location.href).pathname; return fixed[at] ? Promise.resolve(new Response(JSON.stringify(fixed[at]), { headers: { "content-type": "application/json" } })) : real(input, init); }; })()` });
  const loaded = new Promise((resolve) => listeners.push((m) => m.sessionId === sessionId && m.method === "Page.loadEventFired" && resolve()));
  await on("Page.navigate", { url: `${lmm.base}/?shell=tauri${hash}` });
  await loaded;
  const run = async (what, arg) => {
    const r = await on("Runtime.evaluate", { expression: `(${what})(${JSON.stringify(arg ?? null)})`, awaitPromise: true, returnByValue: true });
    if (r.exceptionDetails) throw new Error(r.exceptionDetails.exception?.description || r.exceptionDetails.text);
    return r.result.value;
  };
  await run(async () => {
    const style = document.createElement("style");
    style.textContent = "*, ::before, ::after { animation: none !important; transition: none !important; }";
    document.head.append(style);
    for (let i = 0; i < 100 && !(board.ready && document.querySelector(".view:not(.hidden)").textContent.trim()); i++) await new Promise((r) => setTimeout(r, 50));
    await new Promise((r) => setTimeout(r, 250));
  });
  return { run, close: () => send("Target.closeTarget", { targetId }) };
}

// Runs in the page. Returns what is out of line, in words.
function measure({ box, edge, gap, pad }) {
  const out = [], near = (a, b) => Math.abs(a - b) <= 1, root = document.querySelector(box);
  const shown = (el) => { const r = el.getBoundingClientRect(); return r.width > 1 && r.height > 1 && getComputedStyle(el).visibility !== "hidden"; };
  const CARD = ".card, .hero, .rest, .also, .mid, .list-all, .stat, .panel, .form";
  const all = [...root.querySelectorAll(CARD)].filter((el) => shown(el) && !el.parentElement.closest(CARD));
  const name = (el) => `${el.className.toString().split(" ").slice(0, 2).join(".")}#${el.id || el.dataset.model || ""}`;
  const at = new Map(all.map((el) => [el, el.getBoundingClientRect()]));
  const [from, to] = edge ?? [Math.min(...[...at.values()].map((r) => r.left)), Math.max(...[...at.values()].map((r) => r.right))];
  for (const [el, r] of at) {
    const left = [...at.values()].filter((o) => o.right <= r.left && o.top < r.bottom && o.bottom > r.top), right = [...at.values()].filter((o) => o.left >= r.right && o.top < r.bottom && o.bottom > r.top);
    if (!left.length && !near(r.left, from)) out.push(`${name(el)} starts at ${r.left}, not ${from}`);
    if (!right.length && !near(r.right, to) && !el.matches(".mid")) out.push(`${name(el)} ends at ${r.right}, not ${to}`);
    for (const o of right) if (near(o.top, r.top) && !near(o.bottom, r.bottom) && el.parentElement.children.length > 1 && !el.closest(".system-col")) out.push(`${name(el)} is ${r.height} high, its neighbor ${o.height}`);
    const below = [...at.entries()].filter(([, o]) => o.top >= r.bottom - 1 && o.left < r.right && o.right > r.left).sort((a, b) => a[1].top - b[1].top)[0];
    if (below) {
      const space = below[1].top - r.bottom;
      const between = [...root.querySelectorAll("h3, h4, p, .row, summary")].some((x) => shown(x) && !x.closest(CARD) && x.getBoundingClientRect().top >= r.bottom - 1 && x.getBoundingClientRect().bottom <= below[1].top + 1);
      if (between ? space < gap : !near(space, gap)) out.push(`${space}px between ${name(el)} and ${name(below[0])}, not ${gap}`);
    }
    // What a card holds begins on one line; text in a button has the button's own padding.
    const walk = document.createTreeWalker(el, NodeFilter.SHOW_ALL);
    let first = Infinity;
    for (let n = walk.nextNode(); n; n = walk.nextNode()) {
      if (n.nodeType === 3 && n.data.trim() && shown(n.parentElement) && !n.parentElement.closest(".sr-only, .btn")) { const range = document.createRange(); range.selectNodeContents(n); first = Math.min(first, range.getBoundingClientRect().left); }
      else if (n.nodeType === 1 && n.matches(".dot, .btn:not(.ghost), input, select, summary") && shown(n)) first = Math.min(first, n.getBoundingClientRect().left);
    }
    if (first < Infinity && !near(first - r.left, pad)) out.push(`${name(el)} starts its content ${first - r.left}px in, not ${pad}`);
  }
  // Cards side by side keep the same lines at the same height.
  for (const mid of root.querySelectorAll(".mid")) for (const other of root.querySelectorAll(".mid")) {
    if (mid === other || !near(mid.getBoundingClientRect().top, other.getBoundingClientRect().top)) continue;
    const lines = (m) => [...m.querySelectorAll(".meter")].map((x) => Math.round(x.getBoundingClientRect().top)).join();
    if (lines(mid) !== lines(other)) out.push(`lines of ${name(mid)} and ${name(other)}: ${lines(mid)} / ${lines(other)}`);
  }
  const heights = [...new Set([...root.querySelectorAll(".library-row")].map((r) => Math.round(r.getBoundingClientRect().height)))];
  if (heights.length > 2 || (heights.length === 2 && Math.abs(heights[0] - heights[1]) > 1)) out.push(`library rows are ${heights.join(", ")} high`);
  for (const el of [root, ...root.querySelectorAll("*")]) {
    if (!shown(el) || el.matches(".logs, pre, textarea, .sr-only, input, svg, svg *") || el.closest(".sr-only")) continue;
    const style = getComputedStyle(el);
    if (el.scrollWidth > el.clientWidth + 1 && el.clientWidth && style.display !== "inline" && style.textOverflow !== "ellipsis" && style.overflowX !== "visible") out.push(`${name(el)} is cut off: ${el.scrollWidth} in ${el.clientWidth}`);
  }
  return [...new Set(out)];
}
const PAGE = () => { const r = (s) => document.querySelector(s).getBoundingClientRect(); return { box: ".view:not(.hidden)", edge: [r("#title").left, r("#rescan").right], gap: 16, pad: 20 }; };

const STATES = { "nothing runs": {}, "one runs": { running: "gamma-12b" }, "one known only by name runs": { running: "only-a-name" }, "three models": { count: 3 }, "four models": { count: 4 }, "one model": { count: 1 }, "many models": { many: true } };
test("the models page keeps its lines in every state and size", { skip, timeout: 120000 }, async () => {
  const found = [];
  for (const [label, state] of Object.entries(STATES)) for (const size of SIZES) {
    const page = await openPage(size, "#models", state);
    found.push(...(await page.run(measure, await page.run(PAGE))).map((x) => `${label}, ${size[0]}: ${x}`));
    await page.close();
  }
  assert.deepEqual(found, []);
});

test("every other page keeps them too", { skip, timeout: 120000 }, async () => {
  const found = [];
  for (const view of ["library", "folders", "connect", "engines", "usage", "system"]) for (const size of SIZES) {
    const page = await openPage(size, "#" + view, { running: "gamma-12b" });
    found.push(...(await page.run(measure, await page.run(PAGE))).map((x) => `${view}, ${size[0]}: ${x}`));
    await page.close();
  }
  assert.deepEqual(found, []);
});

test("the drawer keeps one width and leaves the side bar free", { skip, timeout: 120000 }, async () => {
  const found = [];
  for (const size of SIZES) {
    const page = await openPage(size, "#models", { running: "gamma-12b" });
    const places = new Set();
    for (const tab of ["monitor", "test", "params", "tune", "logs"]) {
      const at = await page.run(async (tab) => {
        detail ??= null;
        window.fakeDetail ??= { ...models.find((m) => m.id === "gamma-12b"), effective: { values: {}, sources: {}, unresolved: [] }, engine_params: {}, efforts: [] };
        const real = window.api;
        window.api = (url, o) => (/^\/lmm\/models\/[^/]+$/.test(url) ? Promise.resolve(window.fakeDetail) : real(url, o));
        await openDrawer("gamma-12b", tab).catch(() => {});
        await new Promise((r) => setTimeout(r, 200));
        const panel = document.querySelector("#drawer-panel").getBoundingClientRect();
        return [panel.left, panel.width, document.querySelector(".sidebar").getBoundingClientRect().right];
      }, tab);
      places.add(`${at[0]} ${at[1]}`);
      if (at[0] < at[2]) found.push(`${size[0]} ${tab}: covers the side bar`);
      found.push(...(await page.run(measure, { box: "#d-body", gap: 12, pad: 16 })).map((x) => `${tab}, ${size[0]}: ${x}`));
    }
    if (places.size > 1) found.push(`${size[0]}: the drawer jumps: ${[...places].join(" / ")}`);
    await page.close();
  }
  assert.deepEqual(found, []);
});

test("the empty part along the top and of the side bar moves the window, controls don't", { skip, timeout: 60000 }, async () => {
  for (const size of SIZES) {
    const page = await openPage(size, "#models", {});
    const wrong = await page.run(() => {
      const out = [], search = document.querySelector("#search-box").getBoundingClientRect(), moves = (x, y) => movesWindow(document.elementFromPoint(x, y), y);
      for (let x = 2; x < innerWidth; x += 9) for (const y of [2, 12, 30, 46]) {
        const control = document.elementFromPoint(x, y).closest("input, button, a");
        if (!control && !moves(x, y)) out.push(`${x},${y} doesn't move the window`);
        if (control && moves(x, y)) out.push(`${x},${y} is a control and moves it`);
      }
      if (moves(search.left + 40, 30)) out.push("the search field moves it");
      const nav = document.querySelector("nav").getBoundingClientRect();
      if (!moves(60, nav.bottom + 40)) out.push("the side bar below the pages doesn't");
      const card = document.querySelector("#models .mid").getBoundingClientRect();
      if (moves(card.left + 20, card.top + 20)) out.push("a card does");
      return out;
    });
    await page.close();
    assert.deepEqual(wrong, [], String(size));
  }
});
