"use strict";
// The usage view: token totals, tokens per day, per model and per device, and the request list.
// Part of the built-in UI: index.html loads these files in order and they share one global scope.

// days: how many local days the range covers, today included. null means everything kept.
const USAGE_RANGES = [["1", "今天", 1], ["7", "7 天", 7], ["30", "30 天", 30], ["all", "全部", null]];
const KEEP_DAYS = [[0, "退出后清空"], [30, "30 天"], [90, "90 天"], [365, "1 年"]];
const USAGE_PAGE = 50;
// sumRun and listRun count the reads: an answer to an older one is dropped.
const usageView = { range: "7", result: "", rows: [], next: null, pages: 0, sumRun: 0, listRun: 0, listBusy: false, saving: false };

const midnight = (d) => new Date(d.getFullYear(), d.getMonth(), d.getDate());
const addDays = (d, n) => new Date(d.getFullYear(), d.getMonth(), d.getDate() + n);
const dayKey = (d) => `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, "0")}-${String(d.getDate()).padStart(2, "0")}`;
const usageDays = () => USAGE_RANGES.find(([key]) => key === usageView.range)[2];
function usageSince() {
  const days = usageDays();
  return days ? midnight(addDays(new Date(), 1 - days)).getTime() : null;
}

// Large counts in 万 and 亿, as [number, unit].
function shortNum(n, from = 1e5) {
  const trim = (x) => String(Number(x.toFixed(x >= 1000 ? 0 : 1)));
  if (n >= 1e8) return [trim(n / 1e8), "亿"];
  if (n >= from) return [trim(n / 1e4), "万"];
  return [fmtNum(n), ""];
}

function deviceName(r) {
  if (r.origin !== "lan") return "本机";
  return r.device || (r.device_id ? "已撤销的设备" : "通用密钥");
}

function renderUsage() {
  const box = $("#usage");
  if (!$("#usage-stats")) {
    box.innerHTML = `
      <div class="row"><div class="seg glass-inset" id="usage-range" role="radiogroup" aria-label="时间范围">
        ${USAGE_RANGES.map(([key, label]) => `<button type="button" role="radio" data-range="${key}">${label}</button>`).join("")}</div></div>
      <div class="mon-grid" id="usage-stats"></div>
      <div class="glass card hidden" id="usage-empty"></div>
      <div class="glass card hidden" id="usage-days"><h3>每天的 token</h3><div id="usage-chart"></div></div>
      <div class="usage-tables hidden" id="usage-tables">
        <div class="glass card"><h3>按模型</h3><div class="mon-table" id="usage-models" role="region" aria-label="按模型统计" tabindex="0"></div></div>
        <div class="glass card"><h3>按设备</h3><div class="mon-table" id="usage-devices" role="region" aria-label="按设备统计" tabindex="0"></div></div>
      </div>
      <div class="glass card hidden" id="usage-list">
        <div class="row"><h3>请求明细</h3><span class="spacer"></span>
          <select class="glass-input" id="usage-result" aria-label="按结果筛选">
            <option value="">全部结果</option><option value="done">完成</option><option value="failed">出错</option><option value="stopped">已停止</option></select></div>
        <div class="mon-table" id="usage-rows" role="region" aria-label="请求明细" tabindex="0"></div>
        <button type="button" class="btn small hidden" id="usage-more">更多</button>
      </div>
      <div class="glass card" id="usage-settings">
        <div class="row"><h3>请求记录</h3><span class="spacer"></span>
          <label class="row">记录保留 <select class="glass-input" id="usage-keep"></select></label>
          <button type="button" class="btn small danger" id="usage-clear">清空记录</button></div>
        <p class="small muted">只记录设备、模型、token 数、速度和状态码，不保存对话内容，记录只存在这台电脑上。<span id="usage-kept"></span></p>
        <p class="small warn-line hidden" id="usage-unsaved">记录文件打不开，这次的记录只保留到退出。</p>
      </div>`;
    $("#usage-range").addEventListener("click", (e) => {
      const key = e.target.closest("[data-range]")?.dataset.range;
      if (!key || key === usageView.range) return;
      usageView.range = key;
      markUsageRange();
      loadUsage();
    });
    $("#usage-models").addEventListener("click", (e) => {
      const b = e.target.closest("[data-model]");
      if (b) openDrawer(b.dataset.model, "monitor").catch(() => { $("#d-close").click(); toastError("模型已不可用。"); });
    });
    $("#usage-result").onchange = (e) => { usageView.result = e.target.value; loadRequests(); };
    $("#usage-more").onclick = () => loadRequests(true);
    $("#usage-keep").onchange = saveUsageDays;
    $("#usage-clear").onclick = clearUsage;
    markUsageRange();
  }
  loadUsage();
}

function markUsageRange() {
  markChosen($("#usage-range"), (b) => b.dataset.range === usageView.range);
}

// refresh: the same range again, so pages opened with 更多 stay.
function loadUsage(refresh = false) {
  const list = refresh && (usageView.pages > 1 || usageView.listBusy) ? null : loadRequests();
  return Promise.all([loadUsageSummary(), list]);
}

async function loadUsageSummary() {
  const run = ++usageView.sumRun;
  const query = new URLSearchParams({ utc_offset_min: -new Date().getTimezoneOffset() });
  const since = usageSince();
  if (since != null) query.set("since_ms", since);
  let d;
  try {
    d = await api("/lmm/usage?" + query);
  } catch {
    // After a failed refresh the old figures stay, but not under a range they don't belong to.
    if (run !== usageView.sumRun || usageView.sumRange === usageView.range) return;
    setHtml($("#usage-stats"), "");
    for (const id of ["days", "tables", "list"]) $("#usage-" + id).classList.add("hidden");
    setHtml($("#usage-empty"), `<p class="empty">暂时无法读取用量。</p>`);
    $("#usage-empty").classList.remove("hidden");
    return;
  }
  if (run !== usageView.sumRun) return;
  usageView.sumRange = usageView.range;
  drawUsage(d);
}

function drawUsage(d) {
  const t = d.totals;
  const tokens = (n) => {
    const [value, unit] = shortNum(n);
    return [`<span title="${fmtNum(n)}">${value}</span>`, unit && ` ${unit}`];
  };
  setHtml($("#usage-stats"),
    statTile("请求", fmtNum(t.requests), "", `出错 ${fmtNum(t.failed)}，中途停止 ${fmtNum(t.stopped)}`)
    + statTile("输入 token", ...tokens(t.prompt_tokens), t.cached_tokens > 0 ? `其中缓存命中 ${fmtNum(t.cached_tokens)}` : "")
    + statTile("输出 token", ...tokens(t.completion_tokens), "")
    + statTile("平均生成速度", fmtTps(t.gen_tps), " tok/s", `平均首字 ${fmtMs(t.ttft_ms)}`));

  const none = !t.requests;
  const all = usageView.range === "all" || !d.retention.rows;
  setHtml($("#usage-empty"), `<p class="empty">${all
    ? "还没有请求记录。客户端发来请求后，这里会显示用量。"
    : "这段时间没有请求。"}</p>`);
  $("#usage-empty").classList.toggle("hidden", !none);
  $("#usage-days").classList.toggle("hidden", none || usageView.range === "1");
  $("#usage-tables").classList.toggle("hidden", none);
  $("#usage-list").classList.toggle("hidden", none);
  if (!none) {
    if (usageView.range !== "1") setHtml($("#usage-chart"), dayChart(d.by_day));
    const count = (n) => `<td>${tokens(n).join("")}</td>`;
    const cells = (r) => `<td>${fmtNum(r.requests)}</td>${count(r.prompt_tokens)}${count(r.completion_tokens)}<td>${fmtTps(r.gen_tps)}</td>`;
    const head = ["请求", "输入", "输出", "平均速度"];
    setHtml($("#usage-models"), `<table aria-label="按模型统计"><tr>${tableHead("模型", ...head)}</tr>${d.by_model.map((r) => {
      const title = esc(r.model_id) + (r.last_ms ? `\n最近使用 ${whenText(r.last_ms)}` : "");
      const name = models.some((m) => m.id === r.model_id)
        ? `<button type="button" class="usage-name" data-model="${esc(r.model_id)}" title="${title}">${esc(r.model_id)}</button>`
        : `<span class="usage-name" title="${title}">${esc(r.model_id || "–")}</span>`;
      return `<tr><td>${name}</td>${cells(r)}</tr>`;
    }).join("")}</table>`);
    setHtml($("#usage-devices"), `<table aria-label="按设备统计"><tr>${tableHead("设备", ...head)}</tr>${d.by_device.map((r) =>
      `<tr><td><span class="usage-name" title="${esc(deviceName(r))}">${esc(deviceName(r))}</span></td>${cells(r)}</tr>`).join("")}</table>`);
  }

  const { days, rows, max_rows: max, oldest_ms: oldest, saved } = d.retention;
  const keep = $("#usage-keep");
  if (!usageView.saving && document.activeElement !== keep) {
    const known = KEEP_DAYS.some(([n]) => n === days);
    const options = known ? KEEP_DAYS : [...KEEP_DAYS, [days, `${days} 天`]].sort((a, b) => a[0] - b[0]);
    setHtml(keep, options.map(([n, label]) => `<option value="${Number(n)}">${esc(label)}</option>`).join(""));
    keep.value = String(days);
    keep.dataset.days = days;
  }
  $("#usage-kept").textContent = rows
    ? `现在有 ${fmtNum(rows)} 条（最多 ${fmtNum(max)} 条）${oldest ? `，最早的是 ${whenText(oldest)}` : ""}。` : "";
  $("#usage-clear").disabled = !rows;
  $("#usage-unsaved").classList.toggle("hidden", saved !== false || days === 0);
}

// Input and output tokens of each day, days without requests included. Drawn with boxes
// instead of a stretched SVG, so the rounded tops keep their shape at any width.
function dayChart(byDay) {
  const today = midnight(new Date());
  const found = new Map(byDay.map((r) => [r.day, r]));
  let count = usageDays();
  if (!count) {
    const [y, m, d] = (byDay[0]?.day || dayKey(today)).split("-").map(Number);
    const span = Math.round((today - new Date(y, m - 1, d)) / 86400000) + 1;
    count = Math.min(90, Math.max(7, span));
  }
  const days = Array.from({ length: count }, (_, i) => {
    const date = addDays(today, i + 1 - count);
    const r = found.get(dayKey(date));
    return { label: `${date.getMonth() + 1}/${date.getDate()}`, requests: r?.requests || 0, input: r?.prompt_tokens || 0, output: r?.completion_tokens || 0 };
  });
  // The top of the scale is a round number whose half is round as well.
  const peak = Math.max(10, ...days.map((d) => d.input + d.output));
  const unit = 10 ** Math.floor(Math.log10(peak));
  const top = [1, 2, 4, 6, 8, 10].find((n) => n * unit >= peak) * unit;
  const lines = [0, 0.5, 1].map((f) => {
    const bottom = `calc(18px + (100% - 24px) * ${f})`;
    return `<span class="line-x" style="bottom:${bottom}"></span><span class="ax y" style="bottom:${bottom}">${shortNum(top * f, 1e4).join("")}</span>`;
  }).join("");
  // At most seven dates, counted back from today, so they never run into each other.
  const step = Math.ceil(count / 7);
  const bars = days.map((d, i) => {
    const total = d.input + d.output;
    const tip = `${d.label}\n请求 ${fmtNum(d.requests)}\n输入 ${fmtNum(d.input)} token\n输出 ${fmtNum(d.output)} token`;
    return `<div title="${tip}">${total ? `<i style="height:max(2px,${(total / top * 100).toFixed(1)}%)"></i>` : ""}${(count - 1 - i) % step ? "" : `<span class="ax">${d.label}</span>`}</div>`;
  }).join("");
  const sums = days.map((d) => d.input + d.output);
  const most = sums.indexOf(Math.max(...sums));
  const summary = `最近 ${count} 天每天的输入和输出 token：合计 ${fmtNum(sums.reduce((a, b) => a + b, 0))}，最多的一天是 ${days[most].label}，有 ${fmtNum(sums[most])}，今天 ${fmtNum(sums.at(-1))}`;
  return `<div class="day-chart" role="img" aria-label="${summary}">${lines}<div class="day-bars">${bars}</div></div>`;
}

// The first page, or with `more` the page after the last one shown.
async function loadRequests(more = false) {
  const run = ++usageView.listRun;
  const button = $("#usage-more");
  const wanted = `${usageView.range} ${usageView.result}`;
  const query = new URLSearchParams({ limit: USAGE_PAGE });
  const since = usageSince();
  if (since != null) query.set("since_ms", since);
  if (usageView.result) query.set("result", usageView.result);
  if (more) query.set("before", usageView.next);
  usageView.listBusy = true;
  button.disabled = true;
  let page;
  try {
    page = await api("/lmm/requests?" + query);
  } catch {
    if (run !== usageView.listRun) return;
    usageView.listBusy = button.disabled = false;
    if (more) toastError("暂时无法读取请求记录。");
    else if (usageView.shown !== wanted) {
      Object.assign(usageView, { rows: [], next: null, pages: 0, shown: null });
      button.classList.add("hidden");
      setHtml($("#usage-rows"), `<div class="chart-empty">暂时无法读取请求记录。</div>`);
    }
    return;
  }
  if (run !== usageView.listRun) return;
  usageView.listBusy = button.disabled = false;
  usageView.rows = more ? usageView.rows.concat(page.requests) : page.requests;
  usageView.pages = more ? usageView.pages + 1 : 1;
  usageView.next = page.next ?? null;
  usageView.shown = wanted;
  button.classList.toggle("hidden", usageView.next == null);
  drawRequests();
}

function drawRequests() {
  setHtml($("#usage-rows"), usageView.rows.length
    ? requestTable(usageView.rows, {
      apiHead: "接口",
      label: "请求明细",
      extraHead: ["来源设备", "模型"],
      extra: (r) => [deviceName(r), r.model_id || "–"].map((v) => `<td><span class="usage-name" title="${esc(v)}">${esc(v)}</span></td>`).join(""),
    })
    : `<div class="chart-empty">没有符合条件的请求。</div>`);
}

async function saveUsageDays(event) {
  const keep = event.target;
  const days = Number(keep.value);
  const before = Number(keep.dataset.days);
  const back = () => { keep.value = String(before); };
  if (days === before) return;
  usageView.saving = true;
  try {
    if (days < before && !await ask(days
      ? `只保留最近 ${days} 天的记录？更早的记录会被删除，无法恢复。`
      : "退出管理器时清空记录？已有的记录现在就会删除，无法恢复。",
      [{ label: days ? `保留 ${days} 天` : "退出后清空", value: true, danger: true }])) return back();
    await api("/lmm/requests", { method: "PUT", body: { days } });
    keep.dataset.days = days;
    toast("记录保留时间已保存");
  } catch {
    back();
    toastError("无法保存记录保留时间，请检查配置目录权限。", 5000);
    return loadUsage();
  } finally {
    usageView.saving = false;
  }
  await loadUsage();
}

async function clearUsage() {
  if (!await ask("清空所有请求记录？用量统计会从零开始，自动调参的历史不受影响。", [{ label: "清空", value: true, danger: true }])) return;
  try {
    await api("/lmm/requests", { method: "DELETE", body: {} });
    toast("请求记录已清空");
  } catch { toastError("无法清空记录，请稍后重试。", 5000); }
  await loadUsage();
}

// Keeps the page current while someone can see it.
function refreshUsage() {
  if (document.hidden || $("#view-usage").classList.contains("hidden") || !$("#usage-stats")) return;
  loadUsage(true);
}
setInterval(refreshUsage, 10000);
document.addEventListener("visibilitychange", refreshUsage);
