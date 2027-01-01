// Model folders, engines, client settings and what the page does when modeld goes away.
import assert from "node:assert/strict";
import path from "node:path";
import { after, before, test } from "node:test";
import { addModels, assertNoErrors, openPage, startModeld } from "./harness.mjs";

let lmm;
before(async () => {
  lmm = await startModeld();
});
after(() => lmm?.cleanup());

const askButton = (page, label) => page.$$("#ask-buttons button").find((b) => b.textContent === label);

test("a folder that does not exist is refused with a reason", async () => {
  const page = await openPage(lmm.base, { hash: "#folders" });
  try {
    await page.waitFor(() => page.text("#folder-list").includes(lmm.modelDir));
    page.$("#folder-path").value = path.join(lmm.root, "no-such-folder");
    page.$("#folder-form").requestSubmit();
    await page.waitFor(() => page.$("#folder-feedback").classList.contains("fail"), { message: "error message" });
    assert.equal(page.text("#folder-feedback"), "找不到目录，请检查路径或连接外接磁盘。");
    assert.ok(!page.$("#folder-path").disabled, "form usable again");
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
});

test("adding and removing a folder updates the model list", async () => {
  const extra = path.join(lmm.root, "more-models");
  await addModels(extra, ["extra-test"]);
  const page = await openPage(lmm.base, { hash: "#folders" });
  try {
    await page.waitFor(() => page.text("#folder-list").includes(lmm.modelDir));
    assert.ok(page.$(`[data-folder="pause"][data-path="${lmm.modelDir}"]`), "the first folder has its button too");
    page.$("#folder-path").value = extra;
    page.$("#folder-form").requestSubmit();
    await page.waitFor(() => page.text("#folder-feedback").startsWith("扫描完成"), { message: "scan finished" });
    assert.equal(page.text("#folder-feedback"), "扫描完成，已收录 2 个本地主模型。");
    assert.equal(page.$("#folder-path").value, "", "input cleared");
    const remove = page.$(`[data-folder="remove"][data-path="${extra}"]`);
    assert.ok(remove, "remove button for the added folder");
    await page.go("#models");
    await page.waitFor(() => page.card("extra-test-q4_k_m"), { message: "new model card" });

    await page.go("#folders");
    await page.waitFor(() => page.$(`[data-folder="remove"][data-path="${extra}"]`));
    page.click(`[data-folder="remove"][data-path="${extra}"]`);
    await page.waitFor(() => !page.$("#ask").classList.contains("hidden"), { message: "confirm dialog" });
    assert.match(page.text("#ask-text"), /移除目录/);
    page.click(askButton(page, "取消"));
    assert.ok(page.$("#ask").classList.contains("hidden"));
    assert.ok(page.$(`[data-folder="remove"][data-path="${extra}"]`), "cancel keeps the folder");

    page.click(`[data-folder="remove"][data-path="${extra}"]`);
    await page.waitFor(() => askButton(page, "移除目录"));
    page.click(askButton(page, "移除目录"));
    await page.waitFor(() => page.text("#folder-feedback") === "扫描完成，已收录 1 个本地主模型。", { message: "removed" });
    await page.go("#models");
    await page.waitFor(() => !page.card("extra-test-q4_k_m") && page.card("tiny-test-q4_k_m"), { message: "card gone" });
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
});

test("the add-engine wizard opens, picks a preset and closes with Escape", async () => {
  const page = await openPage(lmm.base, { hash: "#engines" });
  try {
    await page.waitFor(() => page.text("#engines").includes("Fake engine"));
    page.click("#add-engine");
    assert.ok(!page.$("#wizard").classList.contains("hidden"));
    assert.match(page.text("#wizard-box h2"), /添加引擎/);
    await page.waitFor(() => page.$$("#wizard-box [data-preset]").length > 0, { message: "presets" });
    assert.ok(page.$('#wizard-box [data-preset="remote"]'), "external service preset");
    assert.ok(page.$(".wz-steps li.on").textContent.includes("选类型"));

    page.click('#wizard-box [data-preset="remote"]');
    assert.ok(page.$(".wz-steps li.on").textContent.includes("填写"));
    assert.ok(page.$('#wizard-box [data-wz="next"]').disabled, "next needs a name and an address");
    page.type('#wizard-box [data-r="name"]', "elsewhere");
    page.type('#wizard-box [data-r="base_url"]', "http://192.168.1.10:8080/v1");
    assert.ok(!page.$('#wizard-box [data-wz="next"]').disabled);

    page.key("Escape");
    assert.ok(page.$("#wizard").classList.contains("hidden"), "Escape closes the wizard");
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
});

test("editing an engine shows its description file", async () => {
  const page = await openPage(lmm.base, { hash: "#engines" });
  try {
    await page.waitFor(() => page.$('[data-eng-edit="fake"]'));
    page.click('[data-eng-edit="fake"]');
    await page.waitFor(() => /修改引擎：Fake engine/.test(page.text("#wizard-box h2") || ""), { message: "edit title" });
    await page.waitFor(() => /id = "fake"/.test(page.$("#wz-toml")?.value || ""), { message: "manifest text" });
    page.click('#wizard-box [data-wz="close"]');
    assert.ok(page.$("#wizard").classList.contains("hidden"));
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
});

test("the auto-load and multi-model switches save their setting", async () => {
  const page = await openPage(lmm.base, { hash: "#connect" });
  try {
    const before = await (await fetch(lmm.base + "/lmm/status")).json();
    const box = await page.waitFor(() => page.$("#autoload"));
    assert.equal(box.checked, before.auto_load);
    box.click();
    await page.waitFor(() => /自动加载|仅显示已加载/.test(page.text("#toast")), { message: "auto-load toast" });
    let now = await (await fetch(lmm.base + "/lmm/status")).json();
    assert.equal(now.auto_load, !before.auto_load);
    await page.waitFor(() => page.$("#autoload")?.checked === !before.auto_load, { message: "redrawn switch" });

    await page.go("#system");
    const multi = await page.waitFor(() => page.$("#multi"));
    multi.click();
    await page.waitFor(() => page.text("#toast") === "已允许同时加载多个模型");
    now = await (await fetch(lmm.base + "/lmm/status")).json();
    assert.equal(now.max_loaded_models, 0);
    page.$("#multi").click();
    await page.waitFor(() => page.text("#toast") === "以后一次只加载一个模型");
    now = await (await fetch(lmm.base + "/lmm/status")).json();
    assert.equal(now.max_loaded_models, 1);
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
});

// Runs last: it stops modeld.
test("losing modeld shows a notice instead of failing silently", async () => {
  const page = await openPage(lmm.base);
  try {
    await page.waitFor(() => page.card("tiny-test-q4_k_m"));
    await lmm.stop();
    await page.waitFor(() => page.text("#toast").startsWith("连接不上后台服务"), { timeout: 8000, message: "disconnect toast" });
    await page.waitFor(() => page.text("#mem-text") === "暂时无法读取", { message: "memory placeholder" });
    assertNoErrors(assert, page);
  } finally {
    page.close();
  }
});
