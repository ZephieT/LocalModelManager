// Test harness: runs modeld against the fake engine in a throw-away config directory
// and opens the built-in page in jsdom, with fetch pointed at that modeld.
//
// Build modeld first (cargo build -p modeld). MODELD overrides the binary path.

import { spawn } from "node:child_process";
import { once } from "node:events";
import { access, chmod, copyFile, mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { createServer } from "node:net";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { JSDOM, VirtualConsole } from "jsdom";

const here = path.dirname(fileURLToPath(import.meta.url));
const repo = path.resolve(here, "../..");
const smoke = path.join(repo, "tools/smoke");
const target = process.env.CARGO_TARGET_DIR || path.join(repo, "target");
const MODELD = process.env.MODELD || path.join(target, "debug", process.platform === "win32" ? "modeld.exe" : "modeld");

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

async function freePort() {
  const server = createServer();
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  const { port } = server.address();
  server.close();
  await once(server, "close");
  return port;
}

// Copies the tiny GGUF under each name, e.g. "tiny-test" becomes model id "tiny-test-q4_k_m".
export async function addModels(dir, names) {
  await mkdir(dir, { recursive: true });
  for (const name of names) await copyFile(path.join(smoke, "tiny-test-Q4_K_M.gguf"), path.join(dir, `${name}-Q4_K_M.gguf`));
}

function start(root) {
  // Keep detection inside the temp directory: no real config, model caches or client settings.
  const env = { ...process.env, HOME: root, LMM_CONFIG_DIR: root, XDG_CONFIG_HOME: root, XDG_DATA_HOME: path.join(root, ".local/share") };
  env.HF_HUB_CACHE = path.join(root, "hf-cache");
  env.LLAMA_CACHE = path.join(root, "llama-cache");
  return spawn(MODELD, [], { env, stdio: ["ignore", "pipe", "pipe"] });
}

// Lets modeld create its configuration itself, as on a fresh install, then edits what a test
// needs in the file it wrote: a free port, and nothing outside the temp directory.
async function firstRun(root, port, enginePaths) {
  const file = path.join(root, "config.toml");
  const child = start(root);
  child.stdout.resume();
  child.stderr.resume();
  const exited = once(child, "exit");
  try {
    for (let i = 0; !(await access(file).then(() => true, () => false)); i++) {
      if (i > 150) throw new Error("modeld wrote no config.toml");
      await sleep(100);
    }
  } finally {
    child.kill("SIGKILL");
    await exited;
  }
  const text = (await readFile(file, "utf8"))
    .replace(/^gateway_port = .*$/m, `gateway_port = ${port}`)
    .replace(/^probe_ports = \[[^\]]*\]$/m, "probe_ports = []")
    .replace(/^\[engine_paths\]$/m, `[engine_paths]\n${enginePaths}`);
  if (!text.includes(`gateway_port = ${port}`) || !text.includes("probe_ports = []") || !text.includes("[engine_paths]")) {
    throw new Error("unexpected generated config.toml:\n" + text);
  }
  await writeFile(file, text);
}

async function launch(root, base) {
  const child = start(root);
  child.output = "";
  child.stdout.on("data", (d) => (child.output += d));
  child.stderr.on("data", (d) => (child.output += d));
  for (let i = 0; ; i++) {
    if (child.exitCode !== null) throw new Error(`modeld stopped during startup:\n${child.output}`);
    try {
      if ((await fetch(base + "/lmm/status")).ok) return child;
    } catch {}
    if (i > 150) {
      child.kill("SIGKILL");
      throw new Error(`modeld did not start:\n${child.output}`);
    }
    await sleep(100);
  }
}

// fresh: modeld creates its own configuration, so it counts as a first install. The model
// folder and (with engine: false) the fake engine are then there, but not configured.
export async function startModeld({ models = ["tiny-test"], fresh = false, engine: withEngine = true } = {}) {
  const root = await mkdtemp(path.join(tmpdir(), "lmm-ui-"));
  const modelDir = path.join(root, "models");
  await mkdir(path.join(root, "engines"));
  if (withEngine) await copyFile(path.join(smoke, "fake.toml"), path.join(root, "engines/fake.toml"));
  const engine = path.join(root, "fake-engine");
  await copyFile(path.join(smoke, "fake-engine"), engine);
  await chmod(engine, 0o755);
  await addModels(modelDir, models);
  const port = await freePort();
  const enginePaths = withEngine ? `fake = ${JSON.stringify(engine)}\n` : "";
  if (fresh) await firstRun(root, port, enginePaths);
  else {
    await writeFile(
      path.join(root, "config.toml"),
      `gateway_port = ${port}\nmodel_dirs = [${JSON.stringify(modelDir)}]\nprobe_ports = []\n` +
        `open_webui_db = ${JSON.stringify(path.join(root, "missing.db"))}\n` +
        `cindy_db = ${JSON.stringify(path.join(root, "missing-cindy.db"))}\n[engine_paths]\n${enginePaths}`,
    );
  }
  const base = `http://127.0.0.1:${port}`;
  let child = await launch(root, base);
  return {
    base,
    root,
    modelDir,
    engine,
    log: () => child.output,
    // Stops modeld; the engine it started goes with it. Safe to call twice.
    async stop() {
      if (child.exitCode === null) {
        child.kill("SIGTERM");
        await Promise.race([once(child, "exit"), sleep(5000)]);
        if (child.exitCode === null) child.kill("SIGKILL");
      }
    },
    // Starts modeld again on the same config directory and port, as after a crash or a restart.
    async restart() {
      await this.stop();
      child = await launch(root, base);
    },
    async cleanup() {
      await this.stop();
      await rm(root, { recursive: true, force: true });
    },
  };
}

// Opens the page served by modeld. Every uncaught error, rejected promise and
// console.error from the page is collected in `errors`.
// `shell` stands in for the desktop app's commands: { command: (args) => result }.
// `stub` answers a path instead of modeld: { "/lmm/path": () => value }.
export async function openPage(base, { hash = "", storage = {}, shell = null, stub = {} } = {}) {
  const errors = [];
  const virtualConsole = new VirtualConsole();
  virtualConsole.on("jsdomError", (e) => errors.push(e.stack || String(e)));
  virtualConsole.on("error", (...args) => errors.push(args.map(String).join(" ")));
  const onRejection = (reason) => errors.push("unhandled rejection: " + (reason?.stack || reason));
  process.on("unhandledRejection", onRejection);

  const dom = await JSDOM.fromURL(base + "/" + hash, {
    runScripts: "dangerously",
    resources: "usable",
    pretendToBeVisual: true,
    virtualConsole,
    beforeParse(window) {
      for (const [k, v] of Object.entries(storage)) window.localStorage.setItem(k, v);
      if (shell) window.__TAURI__ = { core: { invoke: async (name, args) => shell[name](args) } };
      // jsdom has no fetch. Node's fetch takes no jsdom AbortSignal, so forward aborts.
      window.fetch = (input, init = {}) => {
        const opts = { ...init };
        if (init.signal) {
          const controller = new AbortController();
          if (init.signal.aborted) controller.abort();
          init.signal.addEventListener("abort", () => controller.abort());
          opts.signal = controller.signal;
        }
        const url = new URL(String(input), base);
        if (stub[url.pathname]) return Promise.resolve(Response.json(stub[url.pathname]()));
        return fetch(url, opts);
      };
      window.navigator.clipboard = { writeText: async () => {} };
    },
  });
  const { window } = dom;
  if (window.document.readyState !== "complete") await once(window, "load");

  const page = {
    window,
    document: window.document,
    errors,
    $: (s) => window.document.querySelector(s),
    $$: (s) => [...window.document.querySelectorAll(s)],
    text: (s) => window.document.querySelector(s)?.textContent ?? null,
    visible: (s) => {
      const el = window.document.querySelector(s);
      return !!el && !el.closest(".hidden") && !el.closest("[hidden]");
    },
    click(target) {
      const el = typeof target === "string" ? window.document.querySelector(target) : target;
      if (!el) throw new Error(`nothing to click: ${target}`);
      el.dispatchEvent(new window.MouseEvent("click", { bubbles: true, cancelable: true }));
    },
    type(target, value) {
      const el = typeof target === "string" ? window.document.querySelector(target) : target;
      el.value = value;
      el.dispatchEvent(new window.Event("input", { bubbles: true }));
      el.dispatchEvent(new window.Event("change", { bubbles: true }));
    },
    // `on` is the element the key goes to. Returns false when the page handled the key itself.
    key(key, { on = window.document, ...init } = {}) {
      return on.dispatchEvent(new window.KeyboardEvent("keydown", { key, bubbles: true, cancelable: true, ...init }));
    },
    async go(hash) {
      window.location.hash = hash;
      await page.waitFor(() => window.document.querySelector("#view-" + hash.slice(1))?.classList.contains("hidden") === false);
    },
    // Polls until fn returns something truthy; returns that value.
    async waitFor(fn, { timeout = 10000, message } = {}) {
      const end = Date.now() + timeout;
      let last;
      for (;;) {
        try {
          last = await fn();
          if (last) return last;
        } catch (e) {
          last = e;
        }
        if (Date.now() > end) {
          throw new Error(`timed out waiting for ${message || fn.toString()}` + (last instanceof Error ? `: ${last.message}` : ""));
        }
        await sleep(50);
      }
    },
    // Where the models page shows a model first, by id: the large card, a card or a row.
    card(id) {
      return page.$$("#models .model").find((c) => c.querySelector(`[data-id="${id}"]`)) || null;
    },
    // What a model is doing, in the page's words.
    state(id) {
      const card = page.card(id);
      if (!card) return null;
      const said = card.querySelector(".state");
      if (said) return said.textContent.trim();
      return card.querySelector('[data-act="load"]') && !/加载失败/.test(card.textContent) ? "未加载" : null;
    },
    close() {
      process.off("unhandledRejection", onRejection);
      window.close();
    },
  };
  return page;
}

// The text of an element as it is seen, without what only screen readers get.
export function seen(el) {
  const copy = el.cloneNode(true);
  copy.querySelectorAll(".sr-only").forEach((extra) => extra.remove());
  return copy.textContent.trim();
}

// Fails with the page's errors, if any.
export function assertNoErrors(assert, page) {
  assert.deepEqual(page.errors, [], "page errors");
}
