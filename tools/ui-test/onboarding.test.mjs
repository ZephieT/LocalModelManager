// The first-run guide: when it shows, its steps, skipping, resuming and reopening.
import assert from "node:assert/strict";
import { mkdir, readFile, writeFile } from "node:fs/promises";
import path from "node:path";
import { test } from "node:test";
import { assertNoErrors, openPage, startModeld } from "./harness.mjs";

const TINY = "tiny-test-q4_k_m";
const LOAD = { timeout: 20000 };
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

const open = (page) => page.visible("#onboarding");
const step = (page) => Number(page.text("#onb-step .small")?.match(/^第 (\d) 步，共 4 步$/)?.[1]);
const act = (page, name) => page.click(`#onboarding-box [data-onb="${name}"]`);
const part = (page, name) => page.text(`#onboarding-box [data-part="${name}"]`);
const askButton = (page, label) => page.$$("#ask-buttons button").find((b) => b.textContent === label);
const savedUi = async (lmm) => (await (await fetch(lmm.base + "/lmm/status")).json()).ui;
const storage = (page) => ({ ...page.window.localStorage });

async function withModeld(options, run) {
  const lmm = await startModeld(options);
  try {
    await run(lmm);
  } finally {
    await lmm.cleanup();
  }
}

async function withPage(lmm, options, run) {
  const page = await openPage(lmm.base, options);
  try {
    await run(page);
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
}

const addFolder = (lmm, dir) =>
  fetch(lmm.base + "/lmm/model-dirs", { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ action: "add", path: dir }) });

test("a fresh install walks through every step once", async () => {
  await withModeld({ fresh: true }, async (lmm) => {
    // An OpenCode installation to find in the last step.
    const openCode = path.join(lmm.root, "opencode/opencode.json");
    await mkdir(path.dirname(openCode));
    await writeFile(openCode, "{}");
    assert.equal((await savedUi(lmm)).onboarding, "pending");
    await withPage(lmm, {}, async (page) => {
      await page.waitFor(() => open(page), { message: "guide on a fresh install" });
      const box = page.$("#onboarding-box");
      assert.equal(box.getAttribute("role"), "dialog");
      assert.equal(box.getAttribute("aria-modal"), "true");
      for (const id of box.getAttribute("aria-labelledby").split(" ")) assert.ok(page.text("#" + id), "label " + id);
      assert.ok(page.$(".app").hasAttribute("inert"), "the page behind can't be reached");

      // 1: engine.
      assert.equal(step(page), 1);
      assert.equal(page.document.activeElement.id, "onb-step", "focus moved in");
      assert.match(part(page, "engines"), /Fake engine 已安装/);
      assert.equal(page.text('[data-onb="next"]'), "下一步");
      act(page, "next");

      // 2: models. A wrong folder keeps what was typed.
      assert.equal(step(page), 2);
      assert.equal(page.document.activeElement.id, "onb-step");
      await page.waitFor(() => /还没有找到模型/.test(part(page, "places")));
      assert.equal(page.text('[data-onb="next"]'), "跳过这一步");
      const input = page.$('#onboarding-box input[name="path"]');
      input.value = path.join(lmm.root, "nowhere");
      page.$("#onboarding-box form").requestSubmit();
      await page.waitFor(() => part(page, "folder-note") === "找不到目录，请检查路径或连接外接磁盘。", { message: "folder error" });
      assert.equal(input.value, path.join(lmm.root, "nowhere"));
      input.value = lmm.modelDir;
      page.$("#onboarding-box form").requestSubmit();
      await page.waitFor(() => part(page, "folder-note") === "扫描完成，已收录 1 个本地主模型。", { message: "folder added" });
      assert.equal(input.value, "");
      await page.waitFor(() => /找到了 1 个模型/.test(part(page, "places")) && part(page, "places").includes(lmm.modelDir));
      assert.ok(!page.$("#onboarding-box [data-folder]"), "no buttons that do nothing here");
      await page.waitFor(() => page.text('[data-onb="next"]') === "下一步");
      act(page, "next");

      // 3: load and ask.
      assert.equal(step(page), 3);
      await page.waitFor(() => page.$(`[data-onb="try"][data-id="${TINY}"]`), { message: "candidate" });
      assert.ok(!page.$("#onboarding-box .tag"), "no label without a library answer");
      page.click(`[data-onb="try"][data-id="${TINY}"]`);
      assert.ok(page.$('[data-onb="try"]').disabled, "one at a time");
      const note = () => page.text(".onb-trial [role=status]");
      assert.match(note(), /^正在加载 Tiny Test/);
      await page.waitFor(() => /^Tiny Test 可以用了。首字 .+，生成速度 .*\d.* tok\/s$/.test(note()), { ...LOAD, message: "answer and speed" });
      assert.match(page.text(".onb-answer"), /tok0 tok1/);
      assert.ok(!page.$('[data-onb="cancel-try"]') && !page.$(".onb-trial .spinner"));
      assert.equal(page.text('[data-onb="next"]'), "下一步");
      act(page, "next");

      // 4: clients. Nothing is written before the confirmation.
      assert.equal(step(page), 4);
      const code = page.$('#onboarding-box [data-client="opencode"]');
      await page.waitFor(() => code.querySelector("#oc-save"), { message: "OpenCode found" });
      await page.waitFor(() => /没有检测到 Open WebUI、Cindy。/.test(part(page, "no-clients")), { message: "missing clients in one line" });
      assert.ok(!page.visible('#onboarding-box [data-client="cindy"]') && page.visible('#onboarding-box [data-client="opencode"]'));
      assert.equal(part(page, "address"), lmm.base + "/v1");
      page.click(code.querySelector("#oc-save"));
      await page.waitFor(() => askButton(page, "写入配置"));
      await page.waitFor(() => page.$("#onboarding-box").hasAttribute("inert"), { message: "guide waits behind the question" });
      page.key("Escape");
      assert.ok(open(page), "Escape only answered the question");
      await page.waitFor(() => !page.$("#onboarding-box").hasAttribute("inert"));
      assert.equal(await readFile(openCode, "utf8"), "{}");
      page.click(code.querySelector("#oc-save"));
      await page.waitFor(() => askButton(page, "写入配置"));
      page.click(askButton(page, "写入配置"));
      await page.waitFor(() => code.querySelector(".pill").textContent === "已连接", { message: "connected" });
      assert.ok(JSON.parse(await readFile(openCode, "utf8")).providers.lmm.models[TINY]);

      assert.equal(page.$("#onboarding-box .wz-foot .btn:last-child").textContent, "完成");
      act(page, "finish");
      assert.ok(!open(page));
      assert.ok(!page.$(".app").hasAttribute("inert"));
      await page.waitFor(async () => (await savedUi(lmm)).onboarding === "done");
    });
    for (const restart of [false, true]) {
      if (restart) await lmm.restart();
      await withPage(lmm, {}, async (page) => {
        await page.waitFor(() => page.card(TINY));
        await sleep(300);
        assert.ok(!open(page), "not shown again" + (restart ? " after a restart" : ""));
      });
    }
  });
});

test("later comes back at the first unfinished step, skipping ends it, the button reopens it", async () => {
  await withModeld({ fresh: true }, async (lmm) => {
    let kept;
    await withPage(lmm, {}, async (page) => {
      await page.waitFor(() => open(page));
      act(page, "next");
      assert.equal(step(page), 2);
      page.key("Escape");
      assert.ok(!open(page), "Escape closes it for now");
      assert.ok(page.$("nav a.on") === page.document.activeElement, "focus back on the page");
      await page.window.eval("tick()");
      assert.ok(!open(page), "and it stays closed on this page");
      assert.equal((await savedUi(lmm)).onboarding, "pending");
      // The welcome card on the empty model list opens it again.
      const button = await page.waitFor(() => page.$("#models-empty [data-onboarding-open]"));
      page.click(button);
      assert.equal(step(page), 2);
      act(page, "back");
      assert.equal(step(page), 1);
      act(page, "next");
      act(page, "later");
      kept = storage(page);
    });
    // Meanwhile models turned up, so step 2 is done.
    await lmm.restart();
    await addFolder(lmm, lmm.modelDir);
    await withPage(lmm, { storage: kept }, async (page) => {
      await page.waitFor(() => open(page), { message: "guide after a restart" });
      assert.equal(step(page), 3);
      act(page, "next");
      assert.equal(step(page), 4, "a step can be skipped");
      act(page, "skip-all");
      assert.ok(!open(page));
      await page.waitFor(async () => (await savedUi(lmm)).onboarding === "done");
      kept = storage(page);
    });
    await withPage(lmm, { storage: kept, hash: "#system" }, async (page) => {
      const button = await page.waitFor(() => page.$("#system [data-onboarding-open]"));
      assert.ok(!open(page));
      button.focus();
      page.click(button);
      assert.equal(step(page), 1, "from the start again");
      assert.ok(!page.$('[data-onb="skip-all"]'), "nothing left to skip");
      page.key("Escape");
      assert.ok(!open(page));
      assert.equal(page.document.activeElement, button, "focus back on the button");
      assert.equal((await savedUi(lmm)).onboarding, "done");
    });
  });
});

test("an existing configuration never shows it by itself", async () => {
  await withModeld({}, async (lmm) => {
    await withPage(lmm, { hash: "#system" }, async (page) => {
      const button = await page.waitFor(() => page.$("#system [data-onboarding-open]"));
      await sleep(300);
      assert.ok(!open(page));
      page.click(button);
      assert.equal(step(page), 1);
      act(page, "later");
      assert.equal((await savedUi(lmm)).onboarding, undefined, "looking at it saves nothing");
    });
  });
});

test("damaged settings keep it away", async () => {
  await withModeld({ fresh: true }, async (lmm) => {
    await writeFile(path.join(lmm.root, "profiles.json"), "[");
    await withPage(lmm, { hash: "#system" }, async (page) => {
      await page.waitFor(() => page.visible("#recovery"));
      await sleep(300);
      assert.ok(!open(page));
      assert.ok(!page.$("#system [data-onboarding-open]"));
    });
  });
});

test("without an engine it explains, takes a program path and opens the wizard on top", async () => {
  await withModeld({ fresh: true, engine: false }, async (lmm) => {
    await withPage(lmm, {}, async (page) => {
      await page.waitFor(() => open(page));
      assert.match(part(page, "engines"), /推理引擎是真正运行模型的程序/);
      assert.equal(page.text('[data-onb="next"]'), "跳过这一步");

      act(page, "add-engine");
      await page.waitFor(() => page.$("#onboarding-box").hasAttribute("inert"));
      assert.ok(page.visible("#wizard"));
      assert.equal(page.document.activeElement.id, "wizard-box");
      page.key("Escape");
      assert.ok(!page.visible("#wizard"));
      assert.ok(open(page), "Escape closed only the wizard");
      await page.waitFor(() => !page.$("#onboarding-box").hasAttribute("inert"));

      const program = path.join(lmm.root, "llama-server");
      await writeFile(program, (await readFile(lmm.engine, "utf8")).replace("Smoke test engine", "version: 13005 (0a06981)"), { mode: 0o755 });
      page.click('#onboarding-box [data-eng-path="llamacpp"]');
      const input = await page.waitFor(() => page.$("#onboarding-box .program-path input"));
      assert.equal(page.document.activeElement, input);
      input.value = program;
      // A refresh meanwhile takes neither the text nor the focus.
      await page.window.eval("tick()");
      assert.equal(page.$("#onboarding-box .program-path input"), input);
      assert.equal(page.document.activeElement, input);
      page.$("#onboarding-box .program-path").requestSubmit();
      await page.waitFor(() => /已经检测到可以用的推理引擎/.test(part(page, "engines")), { message: "engine found" });
      assert.ok(part(page, "engines").includes(program));
      assert.match(part(page, "engines"), /llama\.cpp 版本 13005 \(0a06981\)/, "with its version");
      assert.equal(page.text('[data-onb="next"]'), "下一步");
      assert.ok(page.$("#onboarding-box").contains(page.document.activeElement), "focus stays in the guide");
    });
  });
});

test("the desktop app's folder picker fills the field without adding it", async () => {
  await withModeld({ fresh: true }, async (lmm) => {
    const shell = { "plugin:dialog|open": () => lmm.modelDir, update_state: () => ({ phase: "idle" }) };
    await withPage(lmm, { shell }, async (page) => {
      await page.waitFor(() => open(page));
      act(page, "next");
      act(page, "pick");
      const input = page.$('#onboarding-box input[name="path"]');
      await page.waitFor(() => input.value === lmm.modelDir);
      await page.window.eval("tick()");
      assert.equal(input.value, lmm.modelDir);
      assert.match(part(page, "places"), /还没有找到模型/);
    });
  });
});

test("candidates are ordered by fit, and a failed load lets the user pick another", async () => {
  const names = ["aa", "bb", "cc", "dd", "ee", "ff"];
  await withModeld({ fresh: true, models: names }, async (lmm) => {
    await addFolder(lmm, lmm.modelDir);
    const id = (name) => `${name}-q4_k_m`;
    const row = (name, level) => ({ id: id(name), fit: level && { level, code: "x", needed_bytes: 2 * 1024 ** 3 } });
    const stub = { "/lmm/library": () => ({ models: [row("aa", "uncertain"), row("bb", null), { id: id("cc") }, row("dd", "fits"), row("ff", "fits")] }) };
    await withPage(lmm, { stub, storage: { "onboarding-step": "3" } }, async (page) => {
      await page.waitFor(() => page.$$("#onboarding-box .tag").length, { message: "labels" });
      const rows = page.$$("#onboarding-box [data-model]");
      assert.deepEqual(rows.map((r) => r.dataset.model), ["dd", "ff", "bb", "cc", "ee"].map(id));
      assert.equal(rows[0].querySelector(".tag").textContent, "装得下");
      assert.match(rows[0].textContent, /大约需要 2\.0 GiB 内存/);
      assert.ok(!rows[2].querySelector(".tag"));
      assert.match(part(page, "candidates"), /还有 1 个模型/);

      // The engine goes missing: its reason is shown, and the others can still be tried.
      const text = await readFile(lmm.engine, "utf8");
      await writeFile(lmm.engine, "#!/bin/sh\necho 'failed to allocate buffer'\nexit 1\n");
      page.click(rows[0].querySelector("button"));
      await page.waitFor(() => page.text(".onb-trial .fail"), { ...LOAD, message: "failure" });
      assert.match(page.text(".onb-trial [role=status]"), /没能加载，可以换一个模型再试/);
      assert.match(page.text(".onb-trial .fail"), /^\s*引擎内存不足。/);
      await writeFile(lmm.engine, text);
      const other = await page.waitFor(() => page.$(`[data-onb="try"][data-id="${id("ff")}"]:not(:disabled)`));
      page.click(other);
      await page.waitFor(() => /可以用了/.test(page.text(".onb-trial [role=status]")), { ...LOAD, message: "second try" });
      assert.ok(!page.text(".onb-trial .fail"));
    });
  });
});

test("a model that only fits partly on the graphics card says it needs video memory", async () => {
  await withModeld({ fresh: true }, async (lmm) => {
    await addFolder(lmm, lmm.modelDir);
    const fit = { level: "uncertain", code: "gpu_partial", needed_bytes: 20 * 1024 ** 3, limit_bytes: 14 * 1024 ** 3, ctx_size: 32768 };
    const [{ id }] = (await (await fetch(lmm.base + "/lmm/models")).json()).models;
    await withPage(lmm, { stub: { "/lmm/library": () => ({ models: [{ id, fit }] }) }, storage: { "onboarding-step": "3" } }, async (page) => {
      const tag = await page.waitFor(() => page.$("#onboarding-box [data-model] .tag"), { message: "label" });
      assert.match(page.text("#onboarding-box [data-model]"), /大约需要 20\.0 GiB 显存/);
      assert.match(tag.title, /可用显存约 14\.0 GiB/, "the same explanation as in the library");
    });
  });
});

test("cancelling a load stops the model", async () => {
  await withModeld({ fresh: true }, async (lmm) => {
    await addFolder(lmm, lmm.modelDir);
    // An engine that starts but never gets ready.
    await writeFile(lmm.engine, '#!/bin/sh\ncase "$*" in *--version*|*--help*) echo slow; exit 0;; esac\nexec sleep 600\n');
    await withPage(lmm, { storage: { "onboarding-step": "3" } }, async (page) => {
      const button = await page.waitFor(() => page.$('[data-onb="try"]'));
      page.click(button);
      const state = async () => (await (await fetch(lmm.base + "/lmm/models")).json()).models[0].instance?.state;
      await page.waitFor(async () => (await state()) === "loading", LOAD);
      act(page, "cancel-try");
      await page.waitFor(async () => (await state()) === undefined, { ...LOAD, message: "unloaded" });
      await page.waitFor(() => /^已取消/.test(page.text(".onb-trial [role=status]")));
      await page.waitFor(() => page.$('[data-onb="try"]:not(:disabled)'));
    });
  });
});
