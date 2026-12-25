// The memory estimate: the prompt cache as its own part, and models other programs hold.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { appendFile, writeFile } from "node:fs/promises";
import path from "node:path";
import { after, before, test } from "node:test";
import { assertNoErrors, openPage, startModeld } from "./harness.mjs";

const A = "tiny-test-q4_k_m";
const CACHE = `
[[params]]
key = "cache_ram"
label = "Prompt cache"
type = "int"
args = ["--cache-ram", "{value}"]
min = -1
prompt_cache = true
engine_default = 256
`;

let lmm;
let ollama;
before(async () => {
  lmm = await startModeld();
  await appendFile(path.join(lmm.root, "engines/fake.toml"), CACHE);
  // Stands in for Ollama with a model in memory: a script of that name holding 1.1 GiB.
  const script = path.join(lmm.root, "ollama");
  await writeFile(script, 'held = b"\\x01" * (1126 << 20)\nprint("ready", flush=True)\nimport time\ntime.sleep(600)\n');
  ollama = spawn("python3", [script, "serve"], { stdio: ["ignore", "pipe", "inherit"] });
  await once(ollama.stdout, "data");
  await lmm.restart();
});
after(async () => {
  ollama?.kill("SIGKILL");
  await lmm?.cleanup();
});

const openParams = async () => {
  const page = await openPage(lmm.base);
  await page.waitFor(() => page.card(A));
  page.click(page.card(A).querySelector('[data-act="open"]'));
  await page.waitFor(() => /预计占用/.test(page.text("#est") || ""), { message: "estimate" });
  return page;
};

test("the preview lists the prompt cache by itself", async () => {
  const page = await openParams();
  try {
    assert.match(page.text("#est"), /提示缓存上限 0\.3 GiB（引擎默认）/);
    assert.doesNotMatch(page.text("#cmd"), /--cache-ram/);
    page.type("#p_cache_ram", "1024");
    await page.waitFor(() => /提示缓存上限 1\.0 GiB/.test(page.text("#est")), { message: "a set cache" });
    assert.match(page.text("#cmd"), /--cache-ram 1024/);
    page.type("#p_cache_ram", "0");
    await page.waitFor(() => /提示缓存已关闭/.test(page.text("#est")), { message: "cache off" });
    const { cacheText } = page.window;
    const auto = { source: "auto", engine_default_mib: 8192 };
    assert.equal(cacheText({ ...auto, limit_mib: 2048, bytes: 2 * 1024 ** 3 }), "提示缓存上限 2.0 GiB（内存不够，已从引擎默认的 8.0 GiB 调小）");
    assert.equal(cacheText({ ...auto, limit_mib: 0, bytes: 0 }), "提示缓存已关闭（内存不够，引擎默认是 8.0 GiB）");
    assert.equal(cacheText({ source: "set", limit_mib: -1, bytes: 1024 ** 3 }), "提示缓存不限大小，按 1.0 GiB 估算");
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
});

test("a model in another program is named and comes off the budget", async () => {
  const page = await openParams();
  try {
    assert.match(page.text("#est"), /Ollama 占用约 1\.1 GiB，已从预算里扣除/);
    const { memory } = await (await fetch(lmm.base + "/lmm/status")).json();
    const preview = await (await fetch(`${lmm.base}/lmm/models/${A}/preview`, { method: "POST", headers: { "Content-Type": "application/json" }, body: "{}" })).json();
    assert.equal(memory.other_programs[0].name, "Ollama");
    assert.ok(preview.budget_bytes <= memory.budget_bytes - 1024 ** 3);
    assert.match(page.$(".mem").title, /其他程序的模型：Ollama/);

    // Far more than any machine has: the dialog says who holds memory and changes nothing there.
    page.type("#p_cache_ram", "90000000");
    page.click("#load-once");
    await page.waitFor(() => /内存不够/.test(page.document.body.textContent), { message: "not enough memory dialog" });
    assert.match(page.document.body.textContent, /Ollama 占用约 1\.1 GiB，已从上限里扣除/);
    page.key("Escape");
    assert.equal(ollama.exitCode, null);

    await page.go("#system");
    assert.match(page.text("#other-programs"), /Ollama 占用约 1\.1 GiB/);
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
});

test("a program that ends gives its memory back to the budget", async () => {
  ollama.kill("SIGKILL");
  await once(ollama, "exit");
  const page = await openPage(lmm.base);
  try {
    await page.waitFor(async () => !(await (await fetch(lmm.base + "/lmm/status")).json()).memory.other_programs.length, { message: "Ollama gone" });
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
});
