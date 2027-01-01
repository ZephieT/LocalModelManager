"use strict";
// The running model's live figures, and the glass bar that shows them wherever its card isn't in view:
// on the models page once the card has scrolled away, and on every other page. It opens into a live panel.
// Part of the built-in UI: index.html loads these files in order and they share one global scope.

// data: the last answer of the monitor. track: tokens per second, one value a second, up to a minute.
const live = { id: null, data: null, track: [], sampled: 0, timer: null };
const run = { open: false, cardInView: false, seen: null, eye: null, shown: false };
const MINUTE = 60;

// ---- Reading

async function pollLive() {
  clearTimeout(live.timer);
  const m = mainModel();
  if (live.id !== (m?.id || null)) Object.assign(live, { id: m?.id || null, data: null, track: [], sampled: 0 });
  let busy = false;
  if (m && !document.hidden) {
    const data = await api(`/lmm/models/${encodeURIComponent(m.id)}/monitor?recent=24`).catch(() => null);
    if (live.id === m.id && data) {
      live.data = data;
      sample(data);
      busy = data.active > 0 || data.state?.state === "loading" || live.track.some(Boolean);
      const now = models.find((x) => x.id === m.id);
      if (now?.instance && now.instance.state === "ready" && now.instance.active !== data.active) {
        now.instance.active = data.active;
        noticeRequests();
        renderModels();
      }
      paintLive();
    }
  }
  clearTimeout(live.timer);
  live.timer = setTimeout(pollLive, busy ? 1000 : 3000);
}
const underWay = (d) => { const list = d?.live || []; return list.filter((l) => l.phase === "generating").pop() || list[0] || null; };
function sample(d) {
  const cur = underWay(d), now = Date.now();
  const value = cur?.phase === "generating" ? cur.current_tps ?? cur.gen_tps ?? 0 : 0;
  const missed = live.sampled ? Math.min(MINUTE, Math.max(1, Math.round((now - live.sampled) / 1000))) : 1;
  live.sampled = now;
  if (!live.track.length && !value) return;
  for (let i = 0; i < missed; i++) live.track.push(value);
  live.track.splice(0, live.track.length - MINUTE);
  if (!live.track.some(Boolean)) live.track = [];
}

// ---- Showing

function nowHtml(d) {
  const cur = underWay(d), last = d.last;
  const say = (label, value, unit = "") => `<span class="label">${label}</span><b${/^[\d.]+$/.test(value) ? "" : ' class="word"'}>${value}</b>${unit && `<i>${unit}</i>`}`;
  if (cur?.phase === "generating") return say("正在生成", fmtTps(cur.current_tps ?? cur.gen_tps), "tok/s");
  if (cur) {
    if (!cur.stream && (!cur.prompt_total || cur.prompt_done >= cur.prompt_total)) return say("等待完整回答", fmtMs(cur.elapsed_ms));
    return cur.prompt_total ? say("正在读提示", String(Math.round((cur.prompt_done / cur.prompt_total) * 100)), "%") : say("正在读提示", fmtMs(cur.elapsed_ms));
  }
  return last?.gen_tps != null ? say("上次请求", fmtTps(last.gen_tps), "tok/s") : say("生成速度", d.totals?.requests ? "空闲" : "等待第一个请求");
}
function liveFacts(m, d) {
  const ctx = d?.context || {}, share = ctx.size && ctx.last_tokens ? ctx.last_tokens / ctx.size : 0;
  const ttft = underWay(d)?.ttft_ms ?? d?.last?.ttft_ms ?? facts.usage.get(m.id)?.ttft_ms;
  const usual = usualSpeed(m), measured = d?.process?.memory_bytes;
  const size = ctx.size || m.instance?.context;
  // Always these four in these places; what isn't known yet is a dash.
  const used = measured || memoryOf(m);
  return [
    fact("上下文", !size ? "–" : ctx.last_tokens ? `${kilo(ctx.last_tokens)} <i>/ ${kilo(size)}</i>` : kilo(size), `<div class="track ${share > 0.85 ? "hot" : ""}" aria-hidden="true"><div style="width:${(Math.min(1, share) * 100).toFixed(0)}%"></div></div>`),
    fact("首字", ttft != null ? esc(fmtMs(ttft)).replace(/ (.+)$/, " <i>$1</i>") : "–"),
    fact("平时速度", usual ? `${fmtTps(usual)} <i>tok/s</i>` : "–"),
    fact(measured ? "占用内存" : "预计占用", used ? `${gib(used)} <i>GiB</i>` : "–"),
  ].join("");
}
// What needs attention, each with the way to deal with it.
function liveNotes(m, d) {
  const tune = actButton(m, "open", "调参", "small");
  const found = (d?.diagnostics || []).filter((x) => x.severity === "warn");
  const codes = new Set(found.map((x) => x.code));
  const warnings = (m.instance?.warnings || []).filter((w) => !codes.has(w.code));
  if (d?.paged_out) warnings.push({ code: "model_paged_out", model_id: m.id, bytes: d.paged_out.in_memory_bytes, limit_bytes: d.paged_out.peak_bytes });
  return [...found.map(diagText), ...warnings.map(warnText)].map((text) => `<div class="advice"><p>${esc(text)}</p>${tune}</div>`).join("");
}

// Fills the live parts of the card and of the bar.
function paintLive() {
  const m = models.find((x) => x.id === live.id), d = live.data;
  if (!m?.instance) return;
  const recent = (d?.recent || []).map((r) => r.gen_tps).filter((x) => x > 0).reverse();
  // Right after opening the page there is no minute to show yet; the last requests say more then.
  const minute = live.track.length > 1 && (live.track.length > 15 || recent.length < 6);
  // Two or three points are no curve. Before the first request since loading, the ones shown are from earlier.
  const few = !minute && recent.length < 4;
  const about = minute ? "最近 1 分钟" : few ? "" : `${d?.last ? "最近" : "之前"} ${recent.length} 次请求`;
  const parts = {
    now: d ? nowHtml(d) : "", about, facts: liveFacts(m, d), notes: liveNotes(m, d),
    tps: esc(fmtTps(underWay(d)?.current_tps ?? d?.last?.gen_tps ?? m.instance.last_gen_tps)),
    ctx: d?.context?.size && d.context.last_tokens ? Math.min(100, Math.round((d.context.last_tokens / d.context.size) * 100)) + "%" : "–",
    recent: recentTable(d),
  };
  for (const el of document.querySelectorAll("#models [data-live], #runbar [data-live]")) {
    // In the bar a figure that isn't there yet takes no room.
    if (el.parentElement.matches(".num")) el.parentElement.classList.toggle("hidden", parts[el.dataset.live] === "–");
    if (el.dataset.live !== "curve") { setHtml(el, parts[el.dataset.live] ?? ""); continue; }
    const key = minute ? live.track.join() : few ? "" : recent.join();
    if (el.curveOf === key) continue;
    el.curveOf = key;
    el.innerHTML = few ? "" : curveInner(minute ? live.track : recent, { w: 480, h: 120, slots: minute ? MINUTE : recent.length, name: el.closest("#runbar") ? "bar-curve" : "card-curve" });
  }
  if (run.open) sizePanel();
}
function recentTable(d) {
  const rows = (d?.recent || []).slice(0, 3);
  return rows.length ? `<table aria-label="最近请求"><tr>${tableHead("最近请求", "来源", "输入", "输出", "速度")}</tr>${rows.map((r) => `<tr><td>${esc(whenText(r.started_ms))}</td><td>${esc(API_NAME[r.api] || r.api)}</td><td>${fmtNum(r.prompt_tokens)}</td><td>${fmtNum(r.completion_tokens)}</td><td>${fmtTps(r.gen_tps)}</td></tr>`).join("")}</table>` : "";
}

// ---- The bar

function stayNote(m) {
  const at = m.residency?.unload_at, more = models.filter((x) => x !== m && isUp(x) && x.instance.managed).length;
  return [m.pinned ? "已钉住" : at ? `<span data-unload-at="${Number(at)}">${countdown(at)}</span>` : "", more ? `另有 ${more} 个已加载` : ""].filter(Boolean).join("，");
}
function drawRun() {
  const m = mainModel(), bar = $("#runbar"), card = $("#models .hero");
  document.body.classList.toggle("barred", !!m);
  const wash = $(".wash");
  wash.classList.toggle("on", !!m);
  if (m) wash.style.setProperty("--h", hue(m));
  watchCard(card);
  const inView = !$("#view-models").classList.contains("hidden") && !!card && run.cardInView;
  const show = !!m && !inView;
  if (show) {
    const same = bar.dataset.model === m.id, loading = m.instance.state === "loading";
    if (!same) buildBar(bar, m);
    setHtml($(".who > span", bar), `<span class="dot ${esc(m.instance.state)}"></span><em>${[esc(stateText(m)), stayNote(m)].filter(Boolean).join("，")}</em>`);
    const pic = $(".pic", bar), took = (live.id === m.id && live.data?.process?.memory_bytes) || memoryOf(m), share = budgetOf(m) ? Math.min(1, took / budgetOf(m)) : 0;
    setText($("em", pic), gib(took));
    $(".v", pic).style.strokeDasharray = `${(share * 100).toFixed(1)} 100`;
    if (pic.classList.contains("ringing") && !loading) Motion.pulse(bar);
    pic.classList.toggle("ringing", loading);
    if (!run.shown) Motion.unroll(bar);
  } else if (run.shown) {
    openRun(false);
    // The focus doesn't go away with the bar: the same button of the card gets it, or the page's title.
    const at = inUse();
    if (at && bar.contains(at)) ((inView && card.querySelector(`[data-act="${at.dataset.act}"]`)) || $("#title")).focus({ preventScroll: true });
    Motion.roll(bar);
  }
  run.shown = show;
  if (m && live.id !== m.id) pollLive();
  else paintLive();
}
function buildBar(bar, m) {
  const name = m.display_name || m.id;
  bar.dataset.model = m.id;
  bar.style.setProperty("--h", hue(m));
  keepFocus(bar, () => {
    bar.innerHTML = `<button type="button" class="line" aria-expanded="${run.open}" aria-controls="run-panel" title="展开实时情况">
        <span class="pic" title="占用的内存，整圈是可用上限"><svg class="ring" viewBox="0 0 48 48" aria-hidden="true"><circle cx="24" cy="24" r="20.5"/><circle class="v" cx="24" cy="24" r="20.5" pathLength="100"/></svg><em></em></span>
        <span class="who"><b>${esc(name)}</b><span></span></span>
        <span class="num"><b data-live="tps">–</b> tok/s</span><span class="num ctx"><b data-live="ctx">–</b> 上下文</span><span class="chev">${icon("up")}</span><span class="sr-only">，实时情况</span></button>
      <div class="acts">${actButton(m, "monitor", "监控", "", icon("pulse"))}${actButton(m, "open", "调参", "", icon("tune"))}${actButton(m, "unload", "卸载", "", icon("eject"))}</div>
      <div class="run-panel" id="run-panel" role="region" aria-label="${esc(name)}的实时情况">${liveFlow()}<dl class="facts four" data-live="facts"></dl><div class="notes" data-live="notes"></div><div data-live="recent"></div></div>`;
  });
}
function sizePanel() {
  const bar = $("#runbar");
  bar.style.setProperty("--tall", $(".run-panel", bar).scrollHeight + 82 + 24 + "px");
}
function openRun(on) {
  if (run.open === on) return;
  run.open = on;
  const bar = $("#runbar");
  if (on) sizePanel();
  bar.classList.toggle("up", on);
  $(".line", bar)?.setAttribute("aria-expanded", String(on));
}
// The card counts as seen while a part of it is below the title.
function watchCard(card) {
  // Off screen nothing can be seen, so the card is looked at afresh when the page comes back.
  if ($("#view-models").classList.contains("hidden")) card = null;
  if (run.seen === card) return;
  run.eye?.disconnect();
  run.seen = card;
  run.cardInView = !!card;
  if (!card || !window.IntersectionObserver) return;
  const { top, bottom } = card.getBoundingClientRect();
  run.cardInView = bottom > 70 && top < innerHeight;
  run.eye = new IntersectionObserver(([e]) => {
    if (run.cardInView === e.isIntersecting || $("#view-models").classList.contains("hidden")) return;
    run.cardInView = e.isIntersecting;
    drawRun();
  }, { rootMargin: "-70px 0px 0px" });
  run.eye.observe(card);
}

document.addEventListener("click", (e) => {
  if (e.target.closest("#runbar .line")) return openRun(!run.open);
  if (run.open && !e.target.closest("#runbar, .drawer, .ask")) openRun(false);
});
document.addEventListener("keydown", (e) => {
  if (e.key !== "Escape" || e.defaultPrevented || !run.open || dialogs.length || composing(e)) return;
  openRun(false);
  $("#runbar .line").focus();
});
document.addEventListener("visibilitychange", () => { if (!document.hidden) pollLive(); });
