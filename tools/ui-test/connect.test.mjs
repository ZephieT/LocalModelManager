// The "连接客户端" and "本机状态" views, config repair, the update check and the warning banner.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { chmod, readdir, readFile, rm, stat, writeFile } from "node:fs/promises";
import path from "node:path";
import { after, before, test } from "node:test";
import { assertNoErrors, openPage, seen, startModeld } from "./harness.mjs";

let lmm;
before(async () => {
  lmm = await startModeld();
});
after(() => lmm?.cleanup());

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const askButton = (page, label) => page.$$("#ask-buttons button").find((b) => b.textContent === label);
const askOpen = (page) => !page.$("#ask").classList.contains("hidden");
const statusOf = async (base) => (await fetch(base + "/lmm/status")).json();
const exists = (p) => stat(p).then(() => true, () => false);
// Same formatting as the page: binary gigabytes, one decimal below 100 GiB.
const gib = (b) => (b / 1024 ** 3).toFixed(b >= 100 * 1024 ** 3 ? 0 : 1) + " GiB";
// Terms of a <dl class="kv">, as { dt: dd text }.
const kv = (el) => Object.fromEntries([...el.querySelectorAll("dt")].map((dt) => [seen(dt), dt.nextElementSibling.textContent.trim()]));
const checking = (page, sel) => /正在检查配置/.test(page.text(sel) || "");

// ------------------------------------------------------------------ 连接客户端

test("the sharing card starts off and choosing models opens nothing on the network", async () => {
  const page = await openPage(lmm.base, { hash: "#connect" });
  try {
    const toggle = await page.waitFor(() => page.$("#sharing #lan-toggle"), { message: "sharing switch" });
    assert.match(page.text("#sharing h3"), /家庭局域网/);
    assert.equal(toggle.checked, false);
    assert.equal(page.text("#sharing .state").trim(), "已关闭");
    assert.ok(!page.$("#sharing #share-save"), "no options while off");
    assert.ok(!page.$("#sharing .warn-line"), "no errors: " + page.text("#sharing"));

    // Ticking the switch only shows the model choice; sharing starts on 开启共享.
    toggle.checked = true;
    toggle.dispatchEvent(new page.window.Event("change", { bubbles: true }));
    await page.waitFor(() => page.$("#sharing #share-save"), { message: "model choice" });
    assert.equal(page.text("#sharing .state").trim(), "选择共享模型");
    assert.equal(page.text("#sharing #share-save"), "开启共享");
    assert.ok(page.$("#sharing #share-save").disabled, "nothing to share without a model");
    assert.match(page.text("#sharing .lan-models"), /未找到可共享模型/);
    assert.match(page.text("#sharing"), /仅在可信家庭网络使用/);
    let sharing = await (await fetch(lmm.base + "/lmm/sharing")).json();
    assert.equal(sharing.enabled, false, "still off on the server");

    // Cancel goes back to the off state, still without a request that turns sharing on.
    page.click("#sharing #share-cancel");
    await page.waitFor(() => page.text("#sharing .state")?.trim() === "已关闭", { message: "off again" });
    assert.equal(page.$("#sharing #lan-toggle").checked, false);
    sharing = await (await fetch(lmm.base + "/lmm/sharing")).json();
    assert.equal(sharing.enabled, false);
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
});

test("on Windows the sharing card says what the firewall needs, until other devices get through", async () => {
  const page = await openPage(lmm.base, { hash: "#connect" });
  try {
    await page.waitFor(() => page.$("#sharing #lan-toggle"), { message: "sharing card" });
    // This test runs on any system, so the page gets a Windows manager's answers.
    let answer = { ...(await (await fetch(lmm.base + "/lmm/sharing")).json()), firewall: "not_allowed" };
    const real = page.window.fetch;
    page.window.fetch = (url, init) => (String(url) === "/lmm/sharing" ? Promise.resolve(Response.json(answer)) : real(url, init));
    const shows = async (change) => {
      answer = { ...answer, ...change };
      await page.window.eval("refreshSharing()");
      return page.$("#firewall-note");
    };

    // Off: nothing. Turning it on: what Windows is about to ask.
    assert.equal(await shows({}), null);
    const toggle = page.$("#lan-toggle");
    toggle.checked = true;
    toggle.dispatchEvent(new page.window.Event("change", { bubbles: true }));
    assert.match(page.text("#firewall-note"), /第一次开启时.*专用网络.*允许/);
    page.click("#share-cancel");

    // On, but not allowed yet: how to fix it.
    const note = await shows({ enabled: true, key_ready: true, addresses: ["http://192.168.1.2:11500"] });
    assert.match(note.textContent, /防火墙还没有允许本程序/);
    assert.ok(note.querySelector(".warn-line"));
    assert.equal(note.querySelectorAll("li").length, 3);
    // Windows didn't say: the same steps, without claiming there is a problem.
    assert.ok(!(await shows({ firewall: "unknown" })).querySelector(".warn-line"));
    assert.equal(await shows({ firewall: "allowed" }), null);
    // Other systems have no such firewall.
    assert.equal(await shows({ firewall: null }), null);
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
});

// The page gets made-up answers for /lmm/sharing*, so nothing here opens a port on the network.
// `replies` maps "METHOD /path" to a function of the request body; `calls` lists every such request.
const SHARED = {
  enabled: true, key_ready: true, tailscale: false, ipv6: false, errors: [], devices: [], unavailable_count: 0, firewall: null,
  addresses: ["http://192.168.1.2:11500"], listening: [{ url: "http://192.168.1.2:11500", network: "lan" }],
  models: ["model-a"], available: ["model-a", "model-b"], capabilities: {},
};
async function openSharing(answer, replies = {}) {
  const page = await openPage(lmm.base, { hash: "#connect" });
  // jsdom may not have modal dialogs; the page needs only these two methods.
  const dialog = page.window.HTMLDialogElement.prototype;
  if (!dialog.showModal) {
    dialog.showModal = function () { this.setAttribute("open", ""); };
    dialog.close = function () {
      if (!this.hasAttribute("open")) return;
      this.removeAttribute("open");
      setTimeout(() => this.dispatchEvent(new page.window.Event("close")), 0);
    };
  }
  await page.waitFor(() => page.$("#sharing #lan-toggle"), { message: "sharing card" });
  const calls = [];
  const all = {
    "GET /lmm/sharing": () => answer,
    "GET /lmm/sharing/recent": () => [],
    "PUT /lmm/sharing": (body) => Object.assign(answer, body),
    "DELETE /lmm/sharing/pairing": () => ({ ok: true }),
    ...replies,
  };
  const real = page.window.fetch;
  page.window.fetch = async (url, init = {}) => {
    const path = String(url);
    if (!path.startsWith("/lmm/sharing")) return real(url, init);
    const method = init.method || "GET";
    const body = init.body ? JSON.parse(init.body) : undefined;
    calls.push({ method, path, body });
    const reply = all[`${method} ${path}`];
    if (!reply) return Response.json({ error: { message: "unexpected request" } }, { status: 404 });
    const value = await reply(body);
    return value instanceof Response ? value : Response.json(value);
  };
  await page.waitFor(async () => {
    await page.window.eval("refreshSharing()");
    return page.$("#sharing #device-add");
  }, { message: "sharing shown as on" });
  const sent = (method, path) => calls.filter((c) => c.method === method && c.path === path).map((c) => c.body);
  return { page, calls, sent };
}
const flip = (page, sel, checked) => {
  const box = page.$(sel);
  box.checked = checked;
  box.dispatchEvent(new page.window.Event("change", { bubbles: true }));
};
const conflict = () => Response.json({ error: { message: "conflict", code: "conflict" } }, { status: 409 });

test("the Tailscale and IPv6 switches show the saved state and apply at once", async () => {
  const answer = structuredClone(SHARED);
  answer.ipv6 = true;
  let refuse = false;
  const { page, sent } = await openSharing(answer, {
    "PUT /lmm/sharing": (body) => {
      if (refuse) return conflict();
      Object.assign(answer, body);
      if (answer.tailscale) {
        answer.addresses = ["http://192.168.1.2:11500", "http://100.64.0.5:11500"];
        answer.listening = [{ url: "http://192.168.1.2:11500", network: "lan" }, { url: "http://100.64.0.5:11500", network: "tailscale" }];
      }
      return answer;
    },
  });
  const box = (name) => page.$(`#sharing [data-network="${name}"]`);
  try {
    assert.equal(box("tailscale").checked, false);
    assert.equal(box("ipv6").checked, true);
    assert.match(box("tailscale").parentElement.textContent, /允许通过 Tailscale 访问/);
    assert.match(box("ipv6").parentElement.textContent, /允许通过 IPv6 局域网访问/);
    assert.match(page.text("#sharing"), /tailscale serve/);
    assert.match(page.text("#sharing"), /公网 IPv6 地址不会开放/);
    assert.match(page.text("#sharing"), /仅在可信家庭网络使用/);

    // Unsaved model ticks hold the switches back, because switching redraws the card.
    const second = () => page.$('#sharing .lan-models input[value="model-b"]');
    second().checked = true;
    second().dispatchEvent(new page.window.Event("change", { bubbles: true }));
    assert.ok(box("tailscale").disabled && box("ipv6").disabled, "switches wait for the model choice");
    page.click("#share-cancel");
    assert.equal(second().checked, false);
    assert.ok(!box("tailscale").disabled && !box("ipv6").disabled);

    flip(page, '#sharing [data-network="tailscale"]', true);
    await page.waitFor(() => page.$("#lan-address"), { message: "address list with the new address" });
    assert.deepEqual(sent("PUT", "/lmm/sharing"), [{ enabled: true, tailscale: true }], "only the changed switch is sent");
    assert.equal(box("tailscale").checked, true);
    assert.equal(box("ipv6").checked, true);

    flip(page, '#sharing [data-network="ipv6"]', false);
    await page.waitFor(() => sent("PUT", "/lmm/sharing").length === 2 && box("ipv6") && !box("ipv6").disabled, { message: "second change saved" });
    assert.deepEqual(sent("PUT", "/lmm/sharing")[1], { enabled: true, ipv6: false });
    assert.equal(box("ipv6").checked, false);

    // A refused change puts the switch back.
    refuse = true;
    flip(page, '#sharing [data-network="tailscale"]', false);
    await page.waitFor(() => /无法保存共享设置/.test(page.text("#toast")), { message: "failure toast" });
    assert.equal(box("tailscale").checked, true, "still on, as on the server");
    assert.ok(!box("tailscale").disabled);

    // Sharing off: no switches.
    answer.enabled = false;
    await page.waitFor(async () => {
      await page.window.eval("refreshSharing()");
      return !box("tailscale") && !box("ipv6");
    }, { message: "switches hidden while off" });
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
});

test("the address list names each network and missing networks don't look like sharing is off", async () => {
  const answer = {
    ...structuredClone(SHARED), tailscale: true, ipv6: true,
    addresses: ["http://192.168.1.2:11500", "http://100.64.0.5:11500", "http://[fd00::2]:11500"],
    listening: [
      { url: "http://192.168.1.2:11500", network: "lan" },
      { url: "http://100.64.0.5:11500", network: "tailscale" },
      { url: "http://[fd00::2]:11500", network: "ipv6" },
    ],
  };
  const { page } = await openSharing(answer);
  try {
    const options = page.$$("#lan-address option");
    assert.deepEqual(options.map((o) => o.textContent), [
      "局域网 · http://192.168.1.2:11500", "Tailscale · http://100.64.0.5:11500", "IPv6 局域网 · http://[fd00::2]:11500",
    ]);
    assert.deepEqual(options.map((o) => o.value), answer.addresses);
    const select = page.$("#lan-address");
    select.value = "http://100.64.0.5:11500";
    select.dispatchEvent(new page.window.Event("change", { bubbles: true }));
    assert.equal(page.text('#sharing [data-suffix="/v1"]'), "http://100.64.0.5:11500/v1");

    // Both networks go away: a note for each, and the home network stays on.
    answer.addresses = answer.addresses.slice(0, 1);
    answer.listening = answer.listening.slice(0, 1);
    answer.errors = ["no_tailscale", "no_ipv6"];
    await page.waitFor(async () => {
      await page.window.eval("refreshSharing()");
      return page.$$("#sharing > .warn-line").length === 2;
    }, { message: "two notes" });
    const notes = page.$$("#sharing > .warn-line").map((p) => p.textContent);
    assert.match(notes[0], /没有找到已连接的 Tailscale.*其他地址不受影响/);
    assert.match(notes[1], /没有找到 fd 开头的私有 IPv6 地址.*其他地址不受影响/);
    assert.equal(page.text("#sharing .state").trim(), "已开启");
    assert.equal(page.$('#sharing [data-network="tailscale"]').checked, true);
    assert.equal(page.text('#sharing [data-suffix="/v1"]'), "http://192.168.1.2:11500/v1");
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
});

// Opens 添加设备, fills it in and returns the dialog.
function addDevice(page, name) {
  page.click("#sharing #device-add");
  const dialog = page.$("dialog.device-dialog");
  page.type(dialog.querySelector('[name="label"]'), name);
  dialog.querySelector('[name="model"]').checked = true;
  return dialog;
}
const dialogButton = (dialog, label) => [...dialog.querySelectorAll("button")].find((b) => b.textContent === label);

test("a pairing code shows until the other computer uses it", async () => {
  let pairing = null;
  const { page, sent } = await openSharing(structuredClone(SHARED), {
    "POST /lmm/sharing/pairing": (body) => {
      pairing = { id: "p1", name: body.name, state: "waiting", expires_in_secs: 299, tries_left: 5 };
      return { id: "p1", code: "12345678", expires_in_secs: 300, tries_left: 5 };
    },
    "GET /lmm/sharing/pairing": () => ({ pairing }),
  });
  try {
    const dialog = addDevice(page, "<书房>");
    assert.ok(dialogButton(dialog, "生成设备密钥"), "the key stays available for other clients");
    assert.ok(dialogButton(dialog, "生成配对码").classList.contains("primary"));
    page.click(dialogButton(dialog, "生成配对码"));
    await page.waitFor(() => dialog.querySelector(".pair-code"), { message: "pairing code" });
    assert.deepEqual(sent("POST", "/lmm/sharing/pairing"), [{ name: "<书房>", models: ["model-a"] }]);
    assert.equal(dialog.querySelector(".pair-code").textContent, "1234 5678");
    assert.match(dialog.textContent, /剩余 (5:00|4:5\d)/);
    assert.match(dialog.textContent, /推理引擎 → 添加引擎 → 外部服务.*用配对码连接/);
    assert.match(dialog.textContent, /<书房>/, "the name is shown as text");
    assert.equal(dialog.querySelector(".pair-address code").textContent, "http://192.168.1.2:11500");
    const first = dialog.querySelector("[data-left]").textContent;
    await page.waitFor(() => dialog.querySelector("[data-left]").textContent !== first, { message: "countdown" });

    // A wrong try on the other computer.
    pairing.tries_left = 4;
    await page.waitFor(() => /还能试 4 次/.test(dialog.textContent), { message: "tries left" });

    pairing.state = "done";
    await page.waitFor(() => dialog.querySelector("h3").textContent === "已配对", { message: "paired" });
    assert.doesNotMatch(dialog.textContent, /1234/, "the code is gone");
    page.click(dialogButton(dialog, "关闭"));
    await page.waitFor(() => !page.$("dialog.device-dialog"), { message: "dialog closed" });
    assert.deepEqual(sent("DELETE", "/lmm/sharing/pairing"), [], "nothing to cancel after pairing");
    const polls = sent("GET", "/lmm/sharing/pairing").length;
    await sleep(1800);
    assert.equal(sent("GET", "/lmm/sharing/pairing").length, polls, "no polling after the dialog is gone");
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
});

test("an expired, blocked or cancelled pairing code can be made again, and closing cancels it", async () => {
  let made = 0;
  let pairing = null;
  const { page, sent } = await openSharing(structuredClone(SHARED), {
    "POST /lmm/sharing/pairing": (body) => {
      made += 1;
      pairing = { id: `p${made}`, name: body.name, state: "waiting", expires_in_secs: 299, tries_left: 5 };
      return { id: pairing.id, code: `0000000${made}`, expires_in_secs: 300, tries_left: 5 };
    },
    "GET /lmm/sharing/pairing": () => ({ pairing }),
  });
  try {
    const dialog = addDevice(page, "书房");
    page.click(dialogButton(dialog, "生成配对码"));
    const ends = [
      [() => { pairing.state = "expired"; }, "配对码已过期"],
      [() => { pairing.state = "blocked"; }, "配对码已作废"],
      [() => { pairing.state = "failed"; }, "没能添加设备"],
      [() => { pairing = null; }, "配对已取消"],
      // Another window made a newer code.
      [() => { pairing = { ...pairing, id: "other" }; }, "配对已取消"],
    ];
    for (const [i, [end, title]] of ends.entries()) {
      await page.waitFor(() => dialog.querySelector(".pair-code")?.textContent === `0000 000${i + 1}`, { message: `code ${i + 1}` });
      end();
      await page.waitFor(() => dialog.querySelector("h3").textContent === title, { message: title });
      assert.ok(!dialog.querySelector(".pair-code"));
      page.click(dialogButton(dialog, "重新生成"));
    }
    await page.waitFor(() => dialog.querySelector(".pair-code")?.textContent === "0000 0006", { message: "last code" });
    assert.deepEqual(sent("DELETE", "/lmm/sharing/pairing"), [], "ended codes need no cancelling");

    // Escape closes a modal dialog the same way: close() and a close event.
    dialog.close();
    await page.waitFor(() => sent("DELETE", "/lmm/sharing/pairing").length === 1, { message: "pairing cancelled" });
    assert.deepEqual(sent("DELETE", "/lmm/sharing/pairing"), [{ id: "p6" }]);
    assert.ok(!page.$("dialog.device-dialog"));
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
});

test("a refused pairing code keeps the form, and a device key works as before", async () => {
  const { page, sent } = await openSharing(structuredClone(SHARED), {
    "POST /lmm/sharing/pairing": conflict,
    "POST /lmm/sharing/devices": () => ({ id: "d1", key: "test-device-key" }),
  });
  try {
    const dialog = addDevice(page, "书房");
    page.click(dialogButton(dialog, "生成配对码"));
    await page.waitFor(() => /检查名称是否重复/.test(dialog.textContent), { message: "error in the form" });
    assert.equal(dialog.querySelector('[name="label"]').value, "书房");
    assert.ok([...dialog.querySelectorAll("button")].every((b) => !b.disabled), "buttons work again");

    page.click(dialogButton(dialog, "生成设备密钥"));
    await page.waitFor(() => /设备密钥已生成/.test(dialog.textContent), { message: "device key" });
    assert.deepEqual(sent("POST", "/lmm/sharing/devices"), [{ name: "书房", models: ["model-a"] }]);
    assert.equal(dialog.querySelector("code").textContent, "test-device-key");
    page.click(dialogButton(dialog, "关闭"));
    await page.waitFor(() => !page.$("dialog.device-dialog"), { message: "dialog closed" });
    assert.deepEqual(sent("DELETE", "/lmm/sharing/pairing"), []);
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
});

test("client cards finish checking and show the state of a machine without the clients", async () => {
  const page = await openPage(lmm.base, { hash: "#connect" });
  try {
    await page.waitFor(() => page.$("#open-webui .pill") && page.$("#opencode .pill") && page.$("#cindy .pill"), { message: "all client cards checked" });
    assert.ok(!checking(page, "#open-webui") && !checking(page, "#opencode") && !checking(page, "#cindy"), "no card still checking");

    // Open WebUI: the configured database does not exist.
    const web = page.$("#open-webui");
    assert.equal(web.querySelector("h3").textContent, "Open WebUI（本机）");
    assert.equal(web.querySelector(".pill").textContent, "未找到本机数据库");
    assert.ok(!web.querySelector(".pill").classList.contains("ok"));
    assert.match(web.textContent, /请先启动本机 Open WebUI，或选择已有的 webui\.db。/);
    assert.match(web.textContent, /missing\.db/, "configured database path");
    assert.ok(web.querySelector(".db-form input"), "path form outside the native window");
    assert.ok(web.querySelector(".client-retry"), "recheck button");
    assert.ok(!web.querySelector(".sync"), "no auto-sync switch without a database");
    assert.ok(web.textContent.includes(lmm.base + "/v1"), "manual connection address");

    // OpenCode: not installed, but a global config can be created with the local model.
    const code = page.$("#opencode");
    assert.equal(code.querySelector("h3").textContent, "OpenCode（本机）");
    assert.equal(code.querySelector(".pill").textContent, "未检测到本机安装");
    assert.match(code.textContent, /安装后可重新检测，也可以先创建全局配置。/);
    assert.equal(code.querySelector(".oc-save")?.textContent, "创建配置");
    assert.ok(code.querySelector(".oc-copy"), "copy config button");
    assert.ok(code.querySelector(".client-retry"), "recheck button");
    assert.match(code.querySelector("details summary").textContent, /^1 个模型$/);
    assert.match(code.querySelector(".oc-models").textContent, /Tiny Test/);
    assert.match(code.querySelector(".oc-models").textContent, /4,096 tokens/);
    assert.match(code.querySelector(".oc-config pre").textContent, /"baseURL": "http:\/\/127\.0\.0\.1:\d+\/v1"/);

    // Cindy: the configured database does not exist, and the card previews models and manual URLs.
    const cindy = page.$("#cindy");
    assert.equal(cindy.querySelector("h3").textContent, "Cindy（本机）");
    assert.equal(cindy.querySelector(".pill").textContent, "未找到本机数据库");
    assert.match(cindy.textContent, /missing-cindy\.db/);
    assert.ok(cindy.querySelector(".db-form input"), "Cindy database path form");
    assert.match(cindy.textContent, /1 个模型（Pi \/ Codex \/ Claude Code）/);
    assert.ok(cindy.textContent.includes(lmm.base + "/v1"), "Cindy manual OpenAI URL");

    // Recheck draws the same state again.
    page.click(code.querySelector(".client-retry"));
    await page.waitFor(() => page.$("#opencode .pill")?.textContent === "未检测到本机安装", { message: "rechecked" });
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
});

test("the connect view leaves compaction to the clients", async () => {
  const page = await openPage(lmm.base, { hash: "#connect" });
  try {
    await page.waitFor(() => page.$("#opencode .pill") && page.$("#open-webui .pill"), { message: "both clients checked" });
    assert.equal(page.$("#compaction"), null);
    assert.doesNotMatch(page.text("#connect"), /压缩阈值/);
    assert.equal((await fetch(lmm.base + "/lmm/clients/compaction")).status, 400);
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
});

test("the endpoints card lists the OpenAI, Anthropic and Ollama base URLs", async () => {
  const page = await openPage(lmm.base, { hash: "#connect" });
  try {
    const card = await page.waitFor(() => page.$("#connect .endpoints"), { message: "endpoints card" });
    assert.equal(card.querySelector("h3").textContent, "本机接口地址");
    const { gateway } = await statusOf(lmm.base);
    assert.deepEqual(kv(card), {
      OpenAI: gateway.openai_base_url,
      Anthropic: gateway.openai_base_url.replace(/\/v1$/, ""),
      Ollama: gateway.ollama_base_url,
      管理接口: gateway.ollama_base_url + "/lmm/…",
    });
    assert.equal(gateway.openai_base_url, lmm.base + "/v1");
    assert.equal(gateway.ollama_base_url, lmm.base);
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
});

// Writes only inside the temp config dir (XDG_CONFIG_HOME points there).
test("creating the OpenCode config asks first, then writes it and shows it connected", async () => {
  const page = await openPage(lmm.base, { hash: "#connect" });
  try {
    await page.waitFor(() => page.$("#opencode .oc-save"), { message: "create button" });
    const file = (await (await fetch(lmm.base + "/lmm/clients/opencode")).json()).path;
    assert.ok(file.startsWith(lmm.root), "config inside the temp dir: " + file);
    assert.equal(await exists(file), false);

    page.click("#opencode .oc-save");
    await page.waitFor(() => askOpen(page), { message: "confirm dialog" });
    assert.match(page.text("#ask-text"), /更新 providers\.lmm，包含 1 个模型/);
    assert.ok(page.text("#ask-text").includes(file), "dialog names the file");
    page.click(askButton(page, "取消"));
    assert.ok(!askOpen(page));
    await sleep(300);
    assert.equal(await exists(file), false, "cancel writes nothing");

    page.click("#opencode .oc-save");
    await page.waitFor(() => askButton(page, "写入配置"), { message: "write button" });
    page.click(askButton(page, "写入配置"));
    await page.waitFor(() => page.$("#opencode .pill")?.textContent === "已连接", { message: "connected state" });
    assert.ok(page.$("#opencode .pill").classList.contains("ok"));
    assert.equal(page.text("#toast"), "OpenCode 配置已写入。如列表未更新，请执行 /reload。");
    assert.ok(page.$("#opencode .sync"), "auto-sync switch once connected");
    assert.ok(!page.$("#opencode .oc-save"), "nothing left to create");
    const written = JSON.parse(await readFile(file, "utf8"));
    assert.equal(written.providers.lmm.settings.baseURL, lmm.base + "/v1");
    assert.ok(written.providers.lmm.models["tiny-test-q4_k_m"]);
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
});

test("Cindy card selects a database, connects, toggles auto-sync and shows model details", async () => {
  const page = await openPage(lmm.base, { hash: "#connect" });
  try {
    await page.waitFor(() => page.$("#cindy .pill"), { message: "cindy card checked" });
    const dbA = path.join(lmm.root, "cindy-local-v1.db");
    const dbB = path.join(lmm.root, "cindy-user.db");
    const spec = {
      id: "lmm",
      name: "Local Model Manager",
      auth: { method: "none" },
      runtimes: {
        pi: {
          baseUrl: lmm.base + "/v1",
          wireProtocol: "openai-chat",
          models: [
            { id: "qwen4", name: "Qwen4", contextWindow: 51200, reasoningEfforts: ["low", "high"], supportsImageInput: true },
            { id: "bge-m3", name: "BGE M3", mode: "embedding", contextWindow: 2048 },
          ],
        },
      },
    };
    let state = {
      state: "multiple",
      url: lmm.base + "/v1",
      auth_required: false,
      auto_sync: false,
      database_selected: false,
      candidates: [dbB, dbA],
      candidate_info: [
        { path: dbB, kind: "account", modified_ms: Date.UTC(2026, 11, 28, 10, 30) },
        { path: dbA, kind: "local", modified_ms: Date.UTC(2026, 11, 25, 8, 0) },
      ],
      config: { providers: { lmm: spec } },
    };
    const calls = [];
    const real = page.window.fetch;
    page.window.fetch = async (url, init = {}) => {
      const u = String(url);
      if (u === "/lmm/clients/cindy") {
        const method = init.method || "GET";
        const body = init.body ? JSON.parse(init.body) : null;
        calls.push({ method, u, body });
        if (method === "PUT") {
          state = {
            ...state,
            state: "current",
            auto_sync: body.auto_sync === undefined ? state.auto_sync : body.auto_sync,
          };
        }
        return Response.json(state);
      }
      if (u === "/lmm/clients/cindy/database") {
        const body = JSON.parse(init.body);
        calls.push({ method: init.method, u, body });
        state = { ...state, state: "missing", path: body.path, candidates: [], database_selected: !!body.path };
        return Response.json({ ok: true });
      }
      return real(url, init);
    };

    await page.window.eval('renderClient($("#cindy"))');
    await page.waitFor(() => page.$("#cindy .pill")?.textContent === "找到多个实例", { message: "multiple Cindy DBs" });
    const buttons = page.$$("#cindy .db-candidate");
    assert.equal(buttons.length, 2);
    assert.match(buttons[0].textContent, /登录账号库（最近使用 /);
    assert.match(buttons[1].textContent, /离线访客库（最近使用 /);
    assert.match(page.text("#cindy"), /2 个模型（Pi \/ Codex \/ Claude Code）/);
    assert.match(page.text("#cindy"), /推理档位 low \/ high，图片/);
    assert.match(page.text("#cindy"), /嵌入模型/);

    page.click("#cindy .db-candidate");
    await page.waitFor(() => askButton(page, "使用此数据库"), { message: "select Cindy DB confirm" });
    page.click(askButton(page, "使用此数据库"));
    await page.waitFor(() => page.$("#cindy .cindy-save"), { message: "connect button after DB pick" });
    assert.equal(calls.at(-2).u, "/lmm/clients/cindy/database");
    assert.equal(calls.at(-2).body.path, dbB);

    page.click("#cindy .cindy-save");
    await page.waitFor(() => askButton(page, "写入配置"), { message: "write Cindy config confirm" });
    assert.match(page.text("#ask-text"), /Pi、Codex、Claude Code.*2 个模型/);
    page.click(askButton(page, "写入配置"));
    await page.waitFor(() => page.$("#cindy .pill")?.textContent === "已连接", { message: "Cindy connected" });
    assert.equal(page.text("#toast"), "Cindy 配置已写入。如列表未更新，请重启 Cindy。");
    assert.ok(page.$("#cindy .sync"), "auto-sync toggle present");
    assert.equal(page.$("#cindy .cindy-remove"), null, "nothing to remove unless the manager says so");
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
});

test("the Cindy card says how to go on after a second account, a conflict or changes made in Cindy", async () => {
  const page = await openPage(lmm.base, { hash: "#connect" });
  try {
    await page.waitFor(() => page.$("#cindy .pill"), { message: "cindy card checked" });
    const db = path.join(lmm.root, "cindy-user.db");
    const spec = { id: "lmm", name: "Local Model Manager", runtimes: { pi: { models: [{ id: "a", name: "<b>A</b>", contextWindow: 4096 }] } } };
    let state = null;
    const real = page.window.fetch;
    page.window.fetch = async (url, init) =>
      String(url) === "/lmm/clients/cindy" ? Response.json({ url: lmm.base + "/v1", config: { providers: { lmm: spec } }, ...state }) : real(url, init);
    const show = async next => {
      state = next;
      await page.window.eval('renderClient($("#cindy"))');
    };

    // Signing in to another account adds a database. The choices are hidden while auto-sync is on.
    await show({ state: "multiple", auto_sync: true, candidates: [db, db + "2"] });
    assert.equal(page.$$("#cindy .db-candidate").length, 0);
    assert.match(page.text("#cindy"), /自动同步已暂停。请先关闭自动同步，再选择/);
    assert.ok(page.$("#cindy .sync").checked);
    await show({ state: "multiple", auto_sync: false, candidates: [db, db + "2"] });
    assert.equal(page.$$("#cindy .db-candidate").length, 2);
    assert.doesNotMatch(page.text("#cindy"), /先关闭自动同步/);

    // Cindy keeps the ID when a provider is renamed, so only removing it helps.
    await show({ state: "manual", reason: "provider_conflict", existing_models: ["x"], auto_sync: false, path: db });
    assert.match(page.text("#cindy"), /在 Cindy 中移除它.*只改名称没有用/);
    assert.equal(page.$("#cindy .cindy-save"), null);

    await show({ state: "outdated", auto_sync: false, path: db, edited: true });
    assert.equal(page.$("#cindy .oc-models b"), null, "model names are escaped");
    page.click("#cindy .cindy-save");
    await page.waitFor(() => askButton(page, "写入配置"), { message: "confirm" });
    assert.match(page.text("#ask-text"), /改过的那份会先备份/);
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
});

test("removing the manager's entry from Cindy and putting back an edited one", async () => {
  const page = await openPage(lmm.base, { hash: "#connect" });
  try {
    await page.waitFor(() => page.$("#cindy .pill"), { message: "cindy card checked" });
    const db = path.join(lmm.root, "cindy-user.db");
    let state = { state: "modified", path: db, url: lmm.base + "/v1", auto_sync: true, removable: true, edited: true, kept: null, config: { providers: {} } };
    const calls = [];
    let refuse = "client_busy";
    const real = page.window.fetch;
    page.window.fetch = async (url, init = {}) => {
      const u = String(url);
      if (u === "/lmm/clients/cindy") return Response.json(state);
      if (!/^\/lmm\/clients\/cindy\/(remove|restore)$/.test(u)) return real(url, init);
      calls.push([u.split("/").pop(), JSON.parse(init.body)]);
      if (refuse) return Response.json({ error: { code: refuse, message: "x" } }, { status: 409 });
      state = calls.at(-1)[0] === "remove"
        ? { ...state, state: "missing", auto_sync: false, removable: false, edited: undefined, kept: { kept_ms: Date.UTC(2026, 11, 28, 10, 30), models: 2 } }
        : { ...state, state: "outdated", removable: true, edited: true, kept: null };
      return Response.json(state);
    };
    await page.window.eval('renderClient($("#cindy"))');
    await page.waitFor(() => page.$("#cindy .cindy-remove"), { message: "remove button" });

    page.click("#cindy .cindy-remove");
    await page.waitFor(() => askButton(page, "取消"));
    assert.match(page.text("#ask-text"), /关闭自动同步.*其他服务商和对话记录保持不变.*先备份/);
    page.click(askButton(page, "取消"));
    assert.equal(calls.length, 0, "cancel changes nothing");

    page.click("#cindy .cindy-remove");
    await page.waitFor(() => askButton(page, "移除"));
    page.click(askButton(page, "移除"));
    await page.waitFor(() => /正在写入数据库/.test(page.text("#toast")), { message: "busy is explained" });
    await page.waitFor(() => page.$("#cindy .cindy-remove:not([disabled])"), { message: "can try again" });

    refuse = null;
    page.click("#cindy .cindy-remove");
    await page.waitFor(() => askButton(page, "移除"));
    page.click(askButton(page, "移除"));
    await page.waitFor(() => page.$("#cindy .cindy-restore"), { message: "restore offered" });
    assert.deepEqual(calls.at(-1), ["remove", { target: db }]);
    assert.equal(page.$("#cindy .cindy-remove"), null);
    assert.match(page.text("#cindy .cindy-kept"), /备份（12-2[89] \d\d:30，2 个模型）/);

    page.click("#cindy .cindy-restore");
    await page.waitFor(() => askButton(page, "恢复"));
    page.click(askButton(page, "恢复"));
    await page.waitFor(() => page.$("#cindy .pill").textContent === "有变更", { message: "restored" });
    assert.deepEqual(calls.at(-1), ["restore", { target: db }]);
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
});

// ------------------------------------------------------------------ 本机状态

test("the system view shows the machine, memory and config folder", async () => {
  const page = await openPage(lmm.base, { hash: "#system" });
  try {
    const info = await page.waitFor(() => page.$$("#system .card").find((c) => c.querySelector("h3")?.textContent === "系统信息"), { message: "system info" });
    const s = await statusOf(lmm.base);
    const h = s.hardware;
    const rows = kv(info.querySelector("dl"));
    assert.equal(rows["系统"].replace(/\s+/g, " "), `${h.os_version || h.os} ${h.arch}`);
    assert.equal(page.window.eval('osText({ os: "macos", os_version: "macOS 27.3" })'), "macOS 27.3", "the system's name once");
    assert.equal(page.window.eval('osText({ os: "windows", os_version: "11 (26100)" })'), "windows 11 (26100)");
    assert.equal(rows["处理器"], `${h.cpu}（${h.cpu_cores} 核）`);
    assert.match(rows["内存"], new RegExp(`^${gib(h.total_memory_bytes).replace(".", "\\.")}，可用 [\\d.]+ GiB`));
    assert.equal(rows["模型内存上限"], gib(s.memory.budget_bytes));
    assert.equal(info.querySelector("dd code").textContent, lmm.root);
    assert.ok(page.$("#open-config"), "open folder button");
    assert.equal(!!rows["专用显存"], !!h.gpu);
    const services = page.$$("#system .card").find((c) => c.querySelector("h3")?.textContent === "外部服务");
    assert.match(services.textContent, /未检测到外部服务/);
    assert.ok(page.$("#recovery").hidden, "no repair card with healthy config");
    assert.equal(page.$("#recovery").dataset.issues, "[]");
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
});

test("a config folder a newer version used gets a note in the system view", async () => {
  const file = path.join(lmm.root, "settings.json");
  const before = await readFile(file, "utf8").catch(() => null);
  await writeFile(file, JSON.stringify({ ...JSON.parse(before || "{}"), schema_version: 99, from_a_newer_version: true }));
  const page = await openPage(lmm.base, { hash: "#system" });
  try {
    await page.waitFor(() => page.$("#config-newer"), { message: "newer config note" });
    assert.match(page.text("#config-newer"), /更新版本的管理器用过/);
    assert.equal((await statusOf(lmm.base)).config_schema.newer, true);
    assertNoErrors(assert, page);
  } finally {
    page.close();
    if (before === null) await rm(file, { force: true });
    else await writeFile(file, before);
  }
});

test("a corrupt config file shows the repair card; reset and restore clear it", async () => {
  const profiles = path.join(lmm.root, "profiles.json");
  const sharing = path.join(lmm.root, "sharing.json");
  const page = await openPage(lmm.base, { hash: "#system" });
  try {
    await page.waitFor(() => page.$("#recovery"), { message: "system view" });
    assert.ok(page.$("#recovery").hidden);
    // profiles.json has no backup; sharing.json has a valid one.
    await writeFile(profiles, "{ not json");
    await writeFile(sharing, "[1, 2");
    await writeFile(sharing + ".bak", '{"enabled": false, "models": {}}');

    // The page polls /lmm/status and redraws the card when the issues change.
    await page.waitFor(() => page.$("#recovery").hidden === false && page.$$("#recovery .repair").length === 2, { message: "repair card", timeout: 15000 });
    assert.equal(page.text("#recovery h3"), "修复配置");
    assert.match(page.text("#recovery"), /共享和自动同步已暂停/);
    const row = (name) => page.$$("#recovery .repair").find((r) => r.querySelector("code").textContent === name);
    assert.match(row("profiles.json").textContent, /格式损坏/);
    assert.ok(row("profiles.json").querySelector('[data-action="reset"]'), "reset button");
    assert.ok(!row("profiles.json").querySelector('[data-action="restore"]'), "no restore without a backup");
    assert.equal(row("sharing.json").querySelector('[data-action="restore"]').textContent, "恢复备份");
    assert.equal(row("sharing.json").querySelector('[data-action="reset"]').textContent, "重置");

    // Reset: the dialog names the file; cancelling changes nothing.
    page.click(row("profiles.json").querySelector('[data-action="reset"]'));
    await page.waitFor(() => askOpen(page), { message: "confirm dialog" });
    assert.equal(page.text("#ask-text"), "确认对 profiles.json 执行「重置」？原文件将另存到配置目录。");
    page.click(askButton(page, "取消"));
    await sleep(200);
    assert.equal(await readFile(profiles, "utf8"), "{ not json", "cancel keeps the file");

    page.click(row("profiles.json").querySelector('[data-action="reset"]'));
    await page.waitFor(() => askButton(page, "重置"), { message: "reset button in dialog" });
    page.click(askButton(page, "重置"));
    await page.waitFor(() => page.$$("#recovery .repair").length === 1, { message: "profiles row gone" });
    assert.equal(page.text("#toast"), "配置已更新，请检查设置后重新开启共享。");
    assert.ok(row("sharing.json"), "the other file still needs repair");
    assert.equal(await exists(profiles), false, "reset removes the damaged file");
    const files = await readdir(lmm.root);
    assert.ok(files.some((f) => f.startsWith("profiles.json.damaged-")), "damaged copy kept: " + files.join(", "));

    // Restore puts the backup back and hides the card.
    page.click(row("sharing.json").querySelector('[data-action="restore"]'));
    await page.waitFor(() => askButton(page, "恢复备份"), { message: "restore button in dialog" });
    page.click(askButton(page, "恢复备份"));
    await page.waitFor(() => page.$("#recovery").hidden, { message: "repair card hidden" });
    assert.equal(JSON.parse(await readFile(sharing, "utf8")).enabled, false, "the backup is back");
    assert.deepEqual((await statusOf(lmm.base)).config_issues, []);
    assertNoErrors(assert, page);
  } finally {
    page.close();
    for (const f of await readdir(lmm.root)) if (/^(profiles|sharing)\.json/.test(f)) await rm(path.join(lmm.root, f), { force: true });
  }
});

// modeld asks GitHub's releases API with a 15 s limit, so this ends without network too.
test("check for updates ends in a result and enables the button again", { timeout: 40000 }, async () => {
  const page = await openPage(lmm.base, { hash: "#system" });
  try {
    const button = page.$("#check-update");
    assert.equal(button.textContent, "检查更新");
    page.click(button);
    assert.ok(button.disabled, "disabled while checking");
    assert.equal(page.text("#update-result"), "正在检查…");
    await page.waitFor(() => !button.disabled, { timeout: 30000, message: "check finished" });
    const result = page.text("#update-result");
    const found = /^发现新版本 v\d+\.\d+\.\d+.*。$/.test(result);
    assert.ok(found || result === "没有发现更新的版本。" || result === "暂时无法检查更新，请检查网络后重试。", "result: " + result);
    const link = page.$("#update-release");
    assert.equal(link.classList.contains("hidden"), !found, "release link only with a new version");
    if (found) assert.match(link.href, /^https:\/\/github\.com\//);
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
});

// ------------------------------------------------------------------ warning banner

test("the models view warns about config files that need repair", async () => {
  const sync = path.join(lmm.root, "opencode-sync.json");
  const page = await openPage(lmm.base);
  try {
    await page.waitFor(() => page.card("tiny-test-q4_k_m"));
    assert.ok(page.$("#sys-warn").classList.contains("hidden"), "no banner at first: " + page.text("#sys-warn"));
    await writeFile(sync, "not json");
    await page.waitFor(() => !page.$("#sys-warn").classList.contains("hidden"), { message: "banner", timeout: 15000 });
    assert.equal(page.text("#sys-warn"), "配置文件需要修复，共享和客户端同步已暂停。请到「本机状态」查看。");
    await rm(sync);
    await page.waitFor(() => page.$("#sys-warn").classList.contains("hidden"), { message: "banner gone", timeout: 15000 });
    assertNoErrors(assert, page);
  } finally {
    page.close();
    await rm(sync, { force: true });
  }
});

// Its own modeld: the stale-engine check runs only when modeld starts. The "engine" is a
// shell script this test starts; running.json says a manager that has exited started it.
test("engines left by a crashed manager are stopped and reported in the banner", { timeout: 60000, skip: process.platform === "win32" && "uses a POSIX shell and process groups" }, async () => {
  const other = await startModeld();
  let stale = null;
  try {
    await other.stop();
    const script = path.join(other.root, "stale-engine");
    await writeFile(script, "#!/bin/sh\nsleep 300\n");
    await chmod(script, 0o755);
    // Its own process group, so stopping the group reaches only this script and its sleep.
    stale = spawn("/bin/sh", [script], { detached: true, stdio: "ignore" });
    const gone = once(stale, "exit");
    const dead = spawn(process.execPath, ["-e", ""], { stdio: "ignore" });
    await once(dead, "exit");
    const record = { pid: stale.pid, model_id: "tiny-test-q4_k_m", engine_id: "fake", port: null, program: script, started: 0, manager_pid: dead.pid, manager_started: 0 };
    await writeFile(path.join(other.root, "running.json"), JSON.stringify({ engines: [record] }));

    await other.restart();
    await Promise.race([gone, sleep(5000).then(() => assert.fail("the stale engine is still running"))]);
    assert.equal(await exists(path.join(other.root, "running.json")), false, "record removed");

    const page = await openPage(other.base);
    try {
      await page.waitFor(() => !page.$("#sys-warn").classList.contains("hidden"), { message: "banner" });
      assert.equal(page.text("#sys-warn"), "已停止上次异常退出后残留的tiny-test-q4_k_m。");
      assert.ok(!page.$("#sys-warn [data-stray]"), "no stop button for an engine already stopped");
      assertNoErrors(assert, page);
    } finally {
      page.close();
    }
  } finally {
    if (stale && stale.exitCode === null && stale.signalCode === null) process.kill(-stale.pid, "SIGKILL");
    await other.cleanup();
  }
});
