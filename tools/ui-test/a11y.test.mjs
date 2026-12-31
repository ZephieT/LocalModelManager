// Keyboard and screen reader support: a small checker run on every view, drawer tab and dialog,
// then what the keyboard does and what is spoken. jsdom has no layout, so colors, focus rings
// and clipping are not covered here.
import assert from "node:assert/strict";
import { after, before, test } from "node:test";
import { assertNoErrors, openPage, startModeld } from "./harness.mjs";

const A = "tiny-test-q4_k_m";
const B = "second-test-q4_k_m";
const LOAD = { timeout: 20000 };
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

let lmm;
before(async () => {
  lmm = await startModeld({ models: ["tiny-test", "second-test"] });
});
after(() => lmm?.cleanup());

const post = (path, body = {}, method = "POST") =>
  fetch(lmm.base + path, { method, headers: { "Content-Type": "application/json" }, body: JSON.stringify(body) });
const state = (page, id) => page.card(id)?.querySelector(".state")?.textContent.trim();
const active = (page) => page.document.activeElement;
const act = (page, id, name) => page.card(id)?.querySelector(`[data-act="${name}"]`);
const said = (page) => page.$$("#said p, #said-now p").map((p) => p.textContent);
const askButton = (page, label) => page.$$("#ask-buttons button").find((b) => b.textContent === label);

async function withPage(options, run) {
  const page = await openPage(lmm.base, options);
  try {
    await page.waitFor(() => page.card(A), { message: "model list" });
    await run(page);
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
}

async function unloadAll() {
  for (const id of [A, B]) await post(`/lmm/models/${id}/unload`, { force: true });
}

// ---------------------------------------------------------------- the checker

const CONTROLS = 'a[href], button, input:not([type="hidden"]), select, textarea, summary, [tabindex]';
const clean = (text) => (text || "").replace(/\s+/g, " ").trim();

function shown(el) {
  if (el.closest("[hidden], .hidden")) return false;
  const from = el.localName === "summary" ? el.parentElement.parentElement : el;
  return !from.closest("details:not([open])");
}

function nameOf(el) {
  const doc = el.ownerDocument;
  const by = el.getAttribute("aria-labelledby");
  if (by) return clean(by.split(/\s+/).map((id) => doc.getElementById(id)?.textContent).join(" "));
  if (el.getAttribute("aria-label")) return clean(el.getAttribute("aria-label"));
  if (el.labels?.length) {
    return clean([...el.labels].map((label) => {
      const copy = label.cloneNode(true);
      copy.querySelectorAll("input, select, textarea").forEach((c) => c.remove());
      return copy.textContent;
    }).join(" "));
  }
  // A placeholder is no label: it goes away while typing.
  return ["input", "select", "textarea"].includes(el.localName) ? "" : clean(el.textContent);
}

// Everything wrong with what is on screen now, as a list of sentences.
function problems(page) {
  const { document: doc } = page;
  const out = [];
  const tell = (el, what) => out.push(`${what}: ${el.outerHTML.slice(0, 160)}`);
  const all = (selector) => page.$$(selector).filter(shown);

  const ids = page.$$("[id]").map((el) => el.id);
  for (const id of new Set(ids.filter((id, i) => ids.indexOf(id) !== i))) out.push(`id used twice: ${id}`);
  for (const attr of ["aria-labelledby", "aria-describedby", "aria-controls", "for"]) {
    for (const el of all(`[${attr}]`)) {
      for (const id of el.getAttribute(attr).split(/\s+/)) if (!doc.getElementById(id)) tell(el, `${attr} points nowhere`);
    }
  }

  for (const el of all(CONTROLS)) {
    if (Number(el.getAttribute("tabindex")) > 0) tell(el, "tabindex above 0");
    const name = nameOf(el);
    if (!name || /undefined|null|\$\{/.test(name)) tell(el, "control without a proper name");
    const text = clean(el.textContent);
    if (el.matches("a, button") && el.hasAttribute("aria-label") && !name.includes(text)) tell(el, `the name lacks the visible text "${text}"`);
  }
  for (const el of all("label")) if (!el.control) tell(el, "label without a control");
  for (const el of all('[role="dialog"], [role="alertdialog"], dialog, [role="region"], [role="group"], [role="radiogroup"], [role="tablist"], [role="img"], [role="meter"], [role="progressbar"], nav, table')) {
    if (el.localName !== "summary" && !(el.getAttribute("aria-label") || el.getAttribute("aria-labelledby")) || !nameOf(el)) tell(el, "no label");
  }
  for (const el of all('[role="meter"], [role="progressbar"]')) if (!el.hasAttribute("aria-valuenow")) tell(el, "no value");
  for (const el of all("th")) if (!el.scope || !clean(el.textContent)) tell(el, "th without scope or text");
  for (const el of all("img")) if (!el.hasAttribute("alt")) tell(el, "img without alt");
  for (const group of all('[role="radiogroup"], [role="tablist"]')) {
    const tabs = group.getAttribute("role") === "tablist";
    const items = [...group.querySelectorAll(tabs ? '[role="tab"]' : '[role="radio"]')];
    if (items.length !== group.querySelectorAll("button").length) tell(group, "a button without a role in the group");
    const chosen = items.filter((el) => el.getAttribute(tabs ? "aria-selected" : "aria-checked") === "true");
    const stops = items.filter((el) => el.tabIndex === 0);
    if (chosen.length !== 1 || stops.length !== 1 || chosen[0] !== stops[0]) tell(group, "not exactly one chosen item and Tab stop");
  }

  // Levels go up by one at a time, within the dialog on top or the page.
  const top = all('[aria-modal="true"]').find((el) => !el.hasAttribute("inert"));
  const heads = all("h1, h2, h3, h4, h5, h6, [role=heading]").filter((el) => (top ? top.contains(el) : !el.closest("[aria-modal]")));
  let level = top ? 1 : 0;
  for (const el of heads) {
    const own = Number(el.getAttribute("aria-level") || el.localName.slice(1));
    if (own > level + 1) tell(el, `heading level ${own} after ${level}`);
    if (!clean(el.textContent)) tell(el, "empty heading");
    level = own;
  }
  if (page.$$("h1").length !== 1) out.push("not exactly one h1");
  return out;
}

const check = (page, where) => assert.deepEqual(problems(page), [], where);

// ---------------------------------------------------------------- every view

test("every view passes the checker, with models, requests and shared settings", async () => {
  await withPage({}, async (page) => {
    check(page, "models, nothing loaded");
    page.click(act(page, A, "load"));
    await page.waitFor(() => state(page, A) === "运行中", LOAD);
    await post("/v1/chat/completions", { model: A, messages: [{ role: "user", content: "hi" }], max_tokens: 4 });
    await post("/v1/chat/completions", { model: A, messages: [{ role: "user", content: "overflow" }] });
    check(page, "models, one loaded");
    page.type("#search", "nothing like this");
    check(page, "models, no match");
    page.type("#search", "");

    await page.go("#library");
    await page.waitFor(() => page.$$(".library-row").length === 2);
    check(page, "library");
    await page.go("#folders");
    await page.waitFor(() => page.$("#folder-list"));
    page.$("#auto-folders").open = true;
    check(page, "folders");
    await page.go("#connect");
    await page.waitFor(() => page.$("#lan-toggle") && !/正在检查配置/.test(page.text("#connect")));
    page.$$("#connect details").forEach((d) => { d.open = true; });
    check(page, "connect");
    page.$("#lan-toggle").checked = true;
    page.$("#lan-toggle").dispatchEvent(new page.window.Event("change", { bubbles: true }));
    await page.waitFor(() => page.$("#share-save"));
    check(page, "connect, choosing what to share");
    await page.go("#engines");
    await page.waitFor(() => page.$("#engines [data-eng-path], #engines [data-eng-edit]"));
    check(page, "engines");
    await page.go("#usage");
    await page.waitFor(() => page.$$("#usage-rows tr").length > 1);
    check(page, "usage");
    await page.go("#system");
    await page.waitFor(() => page.$("#multi"));
    check(page, "system");
  });
  await unloadAll();
});

test("sharing that is on, and the dialog for a device, pass the checker", async () => {
  const state = {
    enabled: true, addresses: ["http://192.168.1.5:11500", "http://192.168.1.6:11500"], listening: [], errors: [], models: [A], available: [A, B],
    capabilities: {}, devices: [{ id: "d1", name: "书房电脑", models: [A] }], tailscale: false, ipv6: false, firewall: null, unavailable_count: 0,
  };
  await withPage({ hash: "#connect", stub: { "/lmm/sharing": () => state, "/lmm/sharing/recent": () => [] } }, async (page) => {
    // jsdom has no modal dialogs.
    page.window.HTMLDialogElement.prototype.showModal = function () { this.setAttribute("open", ""); };
    page.window.HTMLDialogElement.prototype.close = function () { this.removeAttribute("open"); this.onclose?.(); };
    await page.waitFor(() => page.$("#device-add") && !/正在检查配置/.test(page.text("#connect")));
    page.$("#lan-opencode").open = true;
    check(page, "sharing is on");
    page.click("#device-add");
    await page.waitFor(() => page.$("dialog[open]"));
    check(page, "device dialog");
    assert.equal(nameOf(page.$("dialog")), "添加设备");
  });
});

test("an engine's path form ties its explanation and its error to the field", async () => {
  await withPage({ hash: "#engines", stub: { "/lmm/engines/llamacpp/manifest": () => ({ manifest: { executable: "llama-server" }, program_path: "" }) } }, async (page) => {
    const button = await page.waitFor(() => page.$('#engines [data-eng-path="llamacpp"]'));
    button.focus();
    page.click(button);
    const input = await page.waitFor(() => page.$(".program-path input"));
    check(page, "path form");
    assert.equal(button.getAttribute("aria-expanded"), "true");
    page.type(input, "/no/such/program");
    page.$(".program-path").dispatchEvent(new page.window.Event("submit", { bubbles: true, cancelable: true }));
    await page.waitFor(() => page.text("#path-error"));
    assert.equal(input.getAttribute("aria-invalid"), "true");
    assert.ok(input.getAttribute("aria-describedby").includes("path-error"));
    assert.equal(active(page), input);
  });
});

// ---------------------------------------------------------------- moving between views

test("a new view gets the title, the current mark and the focus, once", async () => {
  await withPage({}, async (page) => {
    assert.equal(page.document.title, "模型 - 本地模型管理器");
    assert.equal(active(page), page.document.body, "the first view takes no focus");
    page.$('nav a[data-view="system"]').focus();
    await page.go("#system");
    assert.equal(page.document.title, "本机状态 - 本地模型管理器");
    assert.deepEqual(page.$$('nav [aria-current="page"]').map((a) => a.dataset.view), ["system"]);
    assert.equal(active(page).id, "title");
    // What refreshes later leaves it alone, also the same view asked for again.
    page.$("#multi").focus();
    page.window.route();
    await page.window.tick();
    assert.equal(active(page).id, "multi");

    page.$("#skip").focus();
    page.click("#skip");
    assert.equal(active(page).id, "title");
    assert.equal(page.window.location.hash, "#system", "the skip link changes no view");
  });
});

// ---------------------------------------------------------------- dialogs

test("a question starts at Cancel, keeps Tab inside and gives the focus back", async () => {
  await withPage({ hash: "#usage" }, async (page) => {
    const opener = await page.waitFor(() => page.$("#usage-clear"));
    opener.disabled = false;
    opener.focus();
    const answer = page.window.ask("清空吗？", [{ label: "清空", value: true, danger: true }]);
    check(page, "question");
    assert.equal(page.$(".ask-box").getAttribute("role"), "alertdialog");
    assert.equal(nameOf(page.$(".ask-box")), "清空吗？");
    assert.ok(page.$(".app").hasAttribute("inert"));
    const cancel = askButton(page, "取消"), clear = askButton(page, "清空");
    assert.equal(active(page), cancel);
    assert.equal(page.key("Tab", { on: cancel }), false, "the page moves the focus itself at the end");
    assert.equal(active(page), clear);
    assert.equal(page.key("Tab", { on: clear }), true, "in between the browser does");
    page.key("Tab", { on: clear, shiftKey: true });
    assert.equal(active(page), cancel);
    // Escape that only ends composing does nothing.
    page.key("Escape", { on: cancel, isComposing: true });
    page.key("Escape", { on: cancel, keyCode: 229 });
    assert.ok(page.visible("#ask"));
    page.key("Escape", { on: cancel });
    assert.equal(await answer, null);
    assert.equal(active(page), opener);
    assert.ok(!page.$(".app").hasAttribute("inert"));

    // A second question replaces the first, which counts as cancelled.
    const first = page.window.ask("一？", []);
    const second = page.window.ask("二？", [{ label: "好", value: 1 }]);
    assert.equal(await first, null);
    page.click(askButton(page, "好"));
    assert.equal(await second, 1);
    assert.equal(active(page), opener);
  });
});

test("Escape closes one layer at a time: question, drawer", async () => {
  await withPage({}, async (page) => {
    const opener = act(page, A, "open");
    opener.focus();
    page.click(opener);
    await page.waitFor(() => page.$("#pform"));
    const panel = page.$("#drawer-panel");
    assert.equal(nameOf(panel), page.text("#d-title"));
    assert.ok(panel.contains(active(page)));
    page.$("#save").focus();
    page.window.ask("问题", []);
    assert.ok(panel.hasAttribute("inert"));
    page.key("Escape");
    assert.ok(!page.visible("#ask") && page.visible("#drawer"), "only the question closed");
    assert.ok(!panel.hasAttribute("inert"));
    assert.equal(active(page).id, "save");
    // The list behind was drawn anew meanwhile: the same button of the same model gets the focus.
    page.$("#models").lastHtml = "";
    page.window.renderModels();
    assert.ok(!opener.isConnected);
    page.key("Escape");
    assert.ok(!page.visible("#drawer"));
    assert.equal(active(page), act(page, A, "open"));
  });
});

test("the wizard: checker on each step, focus on each new step, Escape under a question", async () => {
  await withPage({ hash: "#engines" }, async (page) => {
    page.$("#add-engine").focus();
    page.click("#add-engine");
    await page.waitFor(() => page.$('#wizard-box [data-preset="custom"]'));
    check(page, "wizard 1");
    assert.equal(active(page).id, "wizard-box");
    page.click('#wizard-box [data-preset="remote"]');
    check(page, "wizard, service");
    page.click('#wizard-box [data-mode="code"]');
    check(page, "wizard, pairing");
    page.click('#wizard-box [data-wz="back"]');
    page.click('#wizard-box [data-preset="custom"]');
    assert.equal(active(page).id, "wz-now");
    assert.equal(page.text("#wz-now"), "第 2 步，共 4 步：填写");
    page.$(".wz-adv").open = true;
    check(page, "wizard 2");
    page.type('#wizard-box [data-f="name"]', "A11y");
    page.type('#wizard-box [data-f="program"]', lmm.engine);
    page.type('#wizard-box [data-f="args"]', "{model_path} --port {port}");
    await page.waitFor(() => /id = "a11y"/.test(page.$("#wz-toml")?.value || ""));
    page.click('#wizard-box [data-wz="next"]');
    await page.waitFor(() => page.$("#wz-model"));
    assert.equal(page.text("#wz-now"), "第 3 步，共 4 步：试启动");
    check(page, "wizard 3");
    page.click('#wizard-box [data-wz="next"]');
    check(page, "wizard 4");
    page.window.ask("问题", []);
    page.key("Escape");
    assert.ok(page.visible("#wizard"), "only the question closed");
    page.key("Escape", { isComposing: true });
    assert.ok(page.visible("#wizard"));
    page.key("Escape");
    assert.ok(!page.visible("#wizard"));
    assert.equal(active(page).id, "add-engine");
  });
});

test("every step of the first-run guide passes the checker", async () => {
  await withPage({ hash: "#system" }, async (page) => {
    const opener = await page.waitFor(() => page.$("[data-onboarding-open]"));
    opener.focus();
    page.click(opener);
    for (let step = 1; step <= 4; step++) {
      await page.waitFor(() => page.text("#onb-step").includes(`第 ${step} 步`) && !/正在读取|正在检查/.test(page.text("#onboarding-box")));
      check(page, "guide " + step);
      assert.equal(active(page).id, "onb-step");
      if (step < 4) page.click('#onboarding-box [data-onb="next"]');
    }
    // From the heading, back goes to the button before it; from the last button to the first.
    const last = page.$('#onboarding-box [data-onb="finish"]');
    last.focus();
    page.key("Tab", { on: last });
    assert.equal(active(page).dataset.onb, "later");
    page.key("Escape", { keyCode: 229 });
    assert.ok(page.visible("#onboarding"));
    page.key("Escape");
    assert.ok(!page.visible("#onboarding"));
    assert.equal(active(page), opener);
  });
});

// ---------------------------------------------------------------- tabs and radio buttons

test("drawer tabs pass the checker and follow the arrow keys", async () => {
  await withPage({}, async (page) => {
    page.click(act(page, A, "load"));
    await page.waitFor(() => state(page, A) === "运行中", LOAD);
    page.click(act(page, A, "monitor"));
    const tab = (name) => page.$("#tab-" + name);
    await page.waitFor(() => page.$("#mon-stats .stat"));
    check(page, "monitor");
    const order = ["test", "params", "tune", "logs", "monitor"];
    tab("monitor").focus();
    for (const name of order) {
      page.key("ArrowRight", { on: active(page) });
      assert.equal(active(page), tab(name));
      assert.equal(tab(name).getAttribute("aria-selected"), "true");
      assert.equal(page.$("#d-body").getAttribute("aria-labelledby"), "tab-" + name);
      await sleep(150);
      page.$$("#d-body details").forEach((d) => { d.open = true; });
      if (name === "params") page.click("#imp-open");
      check(page, "tab " + name);
    }
    page.key("End", { on: active(page) });
    assert.equal(active(page), tab("logs"));
    page.key("Home", { on: active(page) });
    page.key("ArrowLeft", { on: active(page) });
    assert.equal(active(page), tab("logs"), "round the corner");
    assert.equal(page.key("ArrowDown", { on: active(page) }), true, "up and down still scroll");
    page.key("Escape");
  });
  await unloadAll();
});

test("arrow keys choose within the theme, range and filter groups", async () => {
  await withPage({}, async (page) => {
    const theme = page.$('#theme [data-theme="system"]');
    theme.focus();
    page.key("ArrowRight", { on: theme });
    assert.equal(active(page).dataset.theme, "light");
    assert.equal(page.document.documentElement.dataset.theme, "light");
    page.key("ArrowUp", { on: active(page) });
    assert.equal(active(page), theme);

    await page.go("#usage");
    const week = page.$('#usage-range [data-range="7"]');
    week.focus();
    page.key("End", { on: week });
    assert.equal(page.$('#usage-range [aria-checked="true"]').dataset.range, "all");
    assert.equal(active(page).dataset.range, "all");

    await page.go("#library");
    await page.waitFor(() => page.$$(".library-row").length === 2);
    const all = page.$('#library-filter [data-filter="all"]');
    all.focus();
    page.key("ArrowLeft", { on: all });
    assert.equal(active(page).dataset.filter, "draft");
    await page.waitFor(() => said(page).includes("没有匹配的模型"), { message: "how many are left" });
  });
});

// ---------------------------------------------------------------- what is spoken, and refreshes

test("a load is spoken once and the focus stays on the model's card", async () => {
  await withPage({}, async (page) => {
    const load = act(page, A, "load");
    load.focus();
    page.click(load);
    await page.waitFor(() => state(page, A) === "运行中", LOAD);
    assert.ok(page.card(A).contains(active(page)), "focus in the same card");
    assert.ok(!active(page).classList.contains("danger"), "not on the button that unloads it again");
    await page.window.tick();
    await page.window.tick();
    assert.equal(said(page).filter((t) => t === "正在加载…").length, 1);
    const name = page.card(A).querySelector("h3").textContent;
    assert.equal(act(page, A, "unload").getAttribute("aria-label"), `卸载 ${name}`);
    assert.equal(said(page).filter((t) => t === `${name} 加载完成`).length, 1);
    assert.equal(page.$("#toast").getAttribute("aria-hidden"), "true", "the toast isn't read a second time");

    // A refresh that changes nothing leaves the cards alone; one that does keeps the focus.
    const card = page.card(A);
    await page.window.tick();
    assert.equal(page.card(A), card);
    act(page, A, "monitor").focus();
    await (await post("/v1/chat/completions", { model: A, stream: true, messages: [{ role: "user", content: "hi" }], max_tokens: 4 })).text();
    await page.window.tick();
    assert.notEqual(page.card(A), card);
    assert.equal(active(page), act(page, A, "monitor"));
  });
  await unloadAll();
});

test("errors interrupt, repeated ones don't", async () => {
  await withPage({}, async (page) => {
    page.window.toastError("没成功");
    assert.deepEqual(page.$$("#said-now p").map((p) => p.textContent), ["没成功"]);
    page.window.fetch = () => Promise.reject(new Error("down"));
    await page.window.tick();
    await page.window.tick();
    assert.ok(page.visible("#toast"));
    assert.equal(page.$$("#said-now p").filter((p) => p.textContent.startsWith("连接不上后台服务")).length, 1);
  });
});

test("a warning is spoken when it appears, not when its numbers change", async () => {
  const real = await (await fetch(lmm.base + "/lmm/status")).json();
  let available = 2;
  const stub = { "/lmm/status": () => ({ ...real, warnings: [{ code: "system_memory_low", limit_bytes: available * 1024 ** 3 }] }) };
  await withPage({ stub }, async (page) => {
    available = 1;
    await page.window.tick();
    assert.match(page.text("#sys-warn"), /1\.0 GiB/);
    assert.equal(said(page).filter((t) => t.startsWith("可用内存仅剩")).length, 1);
  });
});

test("a button that was busy gets the focus back, unless the user went on", async () => {
  await withPage({}, async (page) => {
    const button = page.$("#rescan");
    button.focus();
    button.disabled = true;
    // A browser drops the focus of a disabled button; jsdom doesn't.
    button.blur();
    button.disabled = false;
    await sleep(20);
    assert.equal(active(page), button);

    button.disabled = true;
    button.blur();
    page.click("#view-models");
    button.disabled = false;
    await sleep(20);
    assert.equal(active(page), page.document.body);
  });
});

test("the keyboard shows a control's hover text, and Escape hides it first", async () => {
  await withPage({}, async (page) => {
    page.click(act(page, A, "open"));
    await page.waitFor(() => page.$("#pform"));
    const field = page.$("#s-idle");
    field.focus();
    assert.ok(!page.visible("#tip"), "not when the focus comes from the page or the mouse");
    field.blur();
    page.key("Tab");
    field.focus();
    assert.ok(page.visible("#tip"));
    assert.equal(page.text("#tip"), field.title);
    page.key("Escape", { on: field });
    assert.ok(!page.visible("#tip") && page.visible("#drawer"));
    page.key("Escape", { on: field });
    assert.ok(!page.visible("#drawer"));
  });
});
