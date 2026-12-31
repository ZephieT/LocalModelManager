// Round three: three ways to lay out the models page. Each starts from what someone comes here to do:
// start a model, see how the running one is doing, choose between similar ones, find out why one won't run.
//   desk    a live card for the running model, a few recent ones, then every model in aligned rows
//   split   a list with a detail pane that follows the selection and its state; several can be compared
//   player  the running model lives only in the glass bar, which opens up; the page is the list
window.modelBoards = ({ icon, act, dot, PLAY }, { hue, num, kind, can, runnable, fits, budget, icon2, params, go }) => {
  const KIND = document.documentElement.dataset.card;
  if (!["desk", "split", "player"].includes(KIND)) return null;
  const box = $("#models"), ui = { open: null, sort: "name", sel: null, cmp: new Set(), comparing: false, deck: false };
  const BAR = KIND === "desk" || KIND === "player"; // the glass bar opens into the live panel
  const again = () => renderModels();
  const k = (n) => Math.round(n / 1024) + "k", up = (m) => m.instance && m.instance.state !== "failed";
  const when = (m) => m.last == null ? "" : m.last === 0 ? "今天" : m.last === 1 ? "昨天" : `${m.last} 天前`;
  const version = (m) => `${esc(m.format === "remote" ? "外部服务" : m.format.toUpperCase())}${m.quant ? ` <em>${esc(m.quant)}</em>` : ""}`;
  const mean = (a) => a.reduce((n, x) => n + x, 0) / a.length;
  const slower = (m) => { const h = m.hist || []; if (h.length < 12) return 0; const r = 1 - mean(h.slice(-5)) / mean(h.slice(0, -5)); return r > .15 ? Math.round(r * 100) : 0; };
  // A long name keeps its end, where the version often is.
  const name = (m) => { const n = m.display_name; return n.length < 30 ? `<b title="${esc(n)}">${esc(n)}</b>` : `<b class="cut" title="${esc(n)}"><span>${esc(n.slice(0, -10))}</span><span>${esc(n.slice(-10))}</span></b>`; };
  const caps = (m) => can(m).length ? `<span class="caps">${can(m).join(" ")}</span>` : "";
  const marks = (m) => (m.pinned ? `<span class="mk" title="已钉住，不会自动卸载">${icon2("pin")}</span>` : "") + (m.shared ? `<span class="mk" title="已共享给家里的设备">${icon2("share")}</span>` : "");

  // Why a model can't run now, and the way out.
  function why(m) {
    const set = (label) => `<button class="btn small" data-do="params" data-id="${esc(m.id)}">${label}</button>`;
    if (m.external || up(m)) return null;
    if (m.missing) return { short: "找不到文件", text: "找不到模型文件，可能是外接磁盘没连上。", fix: `<button class="btn small" data-do="rescan">重新检测</button>` };
    if (m.instance?.state === "failed") return { short: "上次没加载成功", text: `加载到一半内存不够了，当时上下文是 ${k(m.ctx)}。`, fix: set("调小上下文") + act(m, "load", m.id, "small", "再试一次", "再试一次") };
    if (!runnable(m)) return { short: "没有引擎", text: "还没有能运行它的引擎。", fix: `<a class="btn small" href="#engines">去添加引擎</a>` };
    if (fits(m) === "no") return { short: `多出 ${num(m.est - budget())} GiB`, text: `要 ${num(m.est)} GiB，比上限多 ${num(m.est - budget())} GiB。${m.size_bytes > budget() ? "文件本身就超了，得换更小的量化。" : "调小上下文能省一些。"}`, fix: m.size_bytes > budget() ? "" : set("调小上下文") };
    return null;
  }

  // ---- small pictures. Speed starts at zero, so half the height is half the speed.
  let gid = 0;
  function curve(v, w = 240, h = 40, live = "", max = Math.max(...v, 1) * 1.12) {
    const p = v.map((y, i) => [i / Math.max(1, v.length - 1) * w, h - y / max * h]), f = (n) => n.toFixed(1);
    let d = `M${f(p[0][0])} ${f(p[0][1])}`;
    for (let i = 1; i < p.length - 1; i++) d += `Q${f(p[i][0])} ${f(p[i][1])} ${f((p[i][0] + p[i + 1][0]) / 2)} ${f((p[i][1] + p[i + 1][1]) / 2)}`;
    if (p.length > 1) d += `L${f(p[p.length - 1][0])} ${f(p[p.length - 1][1])}`;
    return `<svg class="curve" viewBox="0 0 ${w} ${h}" preserveAspectRatio="none" aria-hidden="true" ${live && `data-live="${esc(live)}"`}><defs><linearGradient id="cg${++gid}" x1="0" x2="0" y1="0" y2="1"><stop offset="0" class="g1"/><stop offset="1" class="g2"/></linearGradient></defs><path fill="url(#cg${gid})" d="${d}V${h}H0Z"/><path class="l" d="${d}" vector-effect="non-scaling-stroke"/></svg>`;
  }
  // Memory on one scale everywhere: the full track is the limit for models.
  const bullet = (m) => m.external ? "" : `<div class="bul"><div class="fly" style="width:${Math.max(2, Math.min(100, m.est / budget() * 100)).toFixed(1)}%"></div></div>`;
  const track = new Map();
  function live(m) { if (!track.has(m.id)) { const b = m.base || m.avg || 40; track.set(m.id, Array.from({ length: 60 }, (_, i) => i > 21 && i < 27 ? 0 : (m.diag ? b * (1 - Math.max(0, i - 27) * .0098) : b) * (1.05 - (i > 27 ? i - 28 : i + 12) * .0022 + Math.sin(i / 2.7) * .025 + Math.sin(i * 1.9) * .025))); } return track.get(m.id); }
  // The list is redrawn only when its text changes, so what moves every second is left empty there and filled in after.
  const moving = (m, w, h) => `<svg class="curve" viewBox="0 0 ${w} ${h}" data-live="${esc(m.id)}"></svg>`;
  const paint = (m) => document.querySelectorAll(`[data-live="${CSS.escape(m.id)}"]`).forEach((s) => { const [, , w, h] = s.getAttribute("viewBox").split(" "); s.outerHTML = curve(live(m), +w, +h, m.id); });
  const paintAll = () => models.forEach((m) => m.instance && paint(m));
  setInterval(() => {
    for (const m of models) {
      const i = m.instance; if (!i?.active || i.state !== "ready") continue;
      const v = live(m), b = (m.base || 40) * (m.diag ? .69 : 1); i.last_gen_tps = +(b * (1 + Math.sin(Date.now() / 2300) * .035 + (Math.random() - .5) * .03)).toFixed(1);
      v.push(i.last_gen_tps); v.shift();
      paint(m);
      document.querySelectorAll(`[data-tps="${CSS.escape(m.id)}"]`).forEach((e) => (e.textContent = fmtTps(i.last_gen_tps)));
    }
  }, 1000);

  const MIN = `<span class="min" title="落到底的那段是在等下一个请求">最近 1 分钟<em>，落到底是在等下一个请求</em></span>`;

  // ---- how the running model is doing: the same facts in the card, the pane and the bar
  const used = (m) => m.diag ? 58900 : m.embedding ? 0 : 27210;
  const doing = (m) => m.external ? `在${esc(m.repo)}上运行` : m.instance.state === "loading" ? "正在加载" : m.instance.active ? "正在回答" : m.residency?.unload_at ? `<span data-unload-at="${m.residency.unload_at}">${countdown(m.residency.unload_at)}</span>` : "空闲";
  const state = (m) => `<span class="st">${dot(m.instance)}${doing(m)}</span>`;
  const fact = (label, value, extra = "") => `<div><dt>${label}</dt><dd>${value}${extra}</dd></div>`;
  function facts(m) {
    const c = used(m) / m.ctx, avg = m.avg || m.base;
    return `<dl class="facts">${m.instance.state === "loading" ? fact("上下文", k(m.ctx)) : fact("上下文", `${k(used(m))} <i>/ ${k(m.ctx)}</i>`, `<div class="bul ${c > .85 ? "hot" : ""}"><div style="width:${(c * 100).toFixed(0)}%"></div></div>`)}${fact("首字", `${(m.ttft / 1000).toFixed(1)} <i>秒</i>`)}${fact("平时速度", `${fmtTps(avg)} <i>tok/s</i>`)}${fact("占用内存", `${num(m.est)} <i>GiB</i>`)}</dl>`;
  }
  const diag = (m) => m.diag ? `<div class="diag"><p><b>比平时慢三成，因为上下文快满了。</b>开个新对话就会恢复，或者把上下文调大后重新加载。</p><button class="btn small" data-do="params" data-id="${esc(m.id)}">调大上下文</button></div>` : "";
  const now = (m) => m.instance.state === "loading" ? `<div class="now"><b class="word">${num(m.size_bytes)} GiB</b><i>正在读入内存</i></div>` : `<div class="now"><b data-tps="${esc(m.id)}">–</b><i>tok/s</i></div>`;
  const buttons = (m) => `<button class="btn" data-do="monitor" data-id="${esc(m.id)}">监控</button><button class="btn" data-do="params" data-id="${esc(m.id)}">调参</button>`;
  const stop = (m) => act(m, "unload", m.id, "", "卸载", "卸载");

  // ---- aligned rows
  const RANK = { name: (a, b) => a.display_name.localeCompare(b.display_name, "zh-CN", { numeric: true }) || a.est - b.est, mem: (a, b) => a.est - b.est, speed: (a, b) => (b.avg || 0) - (a.avg || 0), last: (a, b) => (a.last ?? 999) - (b.last ?? 999) };
  const COLS = [["name", "模型"], [null, "版本"], ["mem", `内存 GiB`], ["speed", "速度 tok/s"], ["last", "上次使用"]];
  const speedCell = (m) => m.embedding ? "" : m.instance?.active ? `<b data-tps="${esc(m.id)}"></b>` : m.avg ? `<b>${fmtTps(m.avg)}</b>${slower(m) ? `<span class="slow" title="最近 5 次请求和之前比">慢了 ${slower(m)}%</span>` : ""}` : models.some((x) => x.avg) ? `<span class="none">没跑过</span>` : "";
  function detail(m) {
    return `<div class="open"><dl class="facts">${fact("上下文", `${k(m.ctx)} <i>最长 ${k(m.ctxMax)}</i>`)}${m.embedding ? "" : fact("首字", m.avg ? `${(m.ttft / 1000).toFixed(1)} <i>秒</i>` : "<i>没跑过</i>")}${fact("近 30 天", m.count ? `${m.count} <i>次</i>` : "<i>没用过</i>")}${fact("文件", `${num(m.size_bytes)} <i>GiB</i>`)}${m.draft_candidates.length ? fact("草稿", "可用") : ""}${m.tuned ? fact("调过参", `快了 ${m.tuned}%`) : ""}</dl>
      ${m.hist ? `<figure>${curve(m.hist, 240, 44)}<figcaption>最近 ${m.hist.length} 次请求的速度${slower(m) ? "，最近几次明显变慢" : ""}</figcaption></figure>` : ""}
      <div class="row">${buttons(m)}<button class="btn" data-do="pin" data-id="${esc(m.id)}">${m.pinned ? "取消钉住" : "钉住"}</button></div></div>`;
  }
  function row(m, prev) {
    const same = ui.sort === "name" && prev?.display_name === m.display_name, w = why(m), open = ui.open === m.id;
    return `<div class="it ${same ? "same" : ""} ${up(m) ? "in" : ""} ${w ? "isbad" : ""} ${open ? "opened" : ""}" data-key="r-${esc(m.id)}" data-id="${esc(m.id)}" style="--h:${hue(m)}">
      <button class="n" data-open="${esc(m.id)}" aria-expanded="${open}" aria-label="${esc(m.display_name)} ${esc(kind(m))}">${name(m)}${same ? "" : caps(m)}</button><div class="v">${version(m)}${marks(m)}</div>
      ${w ? `<div class="reason">${esc(w.text)}</div><div class="fix">${w.fix}</div>` : `<div class="m">${bullet(m)}<b>${m.external ? "" : num(m.est)}</b></div><div class="s">${speedCell(m)}</div><div class="l">${up(m) ? `<span class="st">${dot(m.instance)}${m.instance.state === "loading" ? "正在加载" : m.instance.active ? "正在回答" : "运行中"}</span>` : fits(m) === "tight" ? `<span class="tight" title="放得下，但几乎占满，长对话会变慢">几乎占满</span>` : when(m)}</div>${go(m, "s") || "<span></span>"}`}
      ${open ? detail(m) : ""}</div>`;
  }
  function table(list, title = "") {
    const ok = list.filter((m) => !why(m)).sort(RANK[ui.sort]), bad = list.filter(why).sort(RANK.name);
    return `<section class="tbl"><div class="it th">${COLS.map(([key, label], i) => `<div class="${"nvmsl"[i]}">${key ? `<button data-sort="${key}" class="${ui.sort === key ? "on" : ""}" aria-pressed="${ui.sort === key}">${i === 0 && title ? title : label}</button>` : label}</div>`).join("")}<span></span></div>
      <div class="rows">${ok.map((m, i) => row(m, ok[i - 1])).join("")}</div></section>
      ${bad.length ? `<section class="tbl cant"><h3>暂时用不了</h3><div class="rows">${bad.map((m, i) => row(m, bad[i - 1])).join("")}</div></section>` : ""}`;
  }

  // ---- desk
  function also(m) {
    return `<div class="also" data-key="a-${esc(m.id)}" data-id="${esc(m.id)}" style="--h:${hue(m)}">${dot(m.instance)}<b>${esc(m.display_name)}</b><span>${m.embedding ? `给知识库用，${doing(m)}` : m.external ? `${doing(m)}，不占这台电脑的内存` : `正在加载，读入 ${num(m.size_bytes)} GiB`}</span><i></i>${m.external ? "" : `<span>${num(m.est)} GiB</span>${go(m, "s")}`}</div>`;
  }
  function hero(m) {
    const i = m.instance;
    return `<section class="hero ${i.state} ${i.active ? "busy" : ""}" data-key="hero" data-id="${esc(m.id)}" style="--h:${hue(m)}"><div class="who2">${state(m)}<h3>${esc(m.display_name)}</h3><p>${version(m)}${can(m).length ? `，${can(m).join("、")}` : ""}${m.pinned ? "，已钉住" : ""}</p><div class="row">${buttons(m)}${stop(m)}</div></div>
      <div class="flow">${now(m)}${i.state === "loading" ? '<div class="wait"><div></div></div>' : moving(m, 480, 120) + MIN}</div>${facts(m)}${diag(m)}</section>`;
  }
  let fastest = 1; // so the speed bars of the recent cards share one scale
  function mid(m) {
    const w = why(m), s = slower(m);
    return `<article class="mid ${up(m) ? "in" : ""}" data-key="m-${esc(m.id)}" data-id="${esc(m.id)}" style="--h:${hue(m)}"><header>${name(m)}${marks(m)}</header><p>${version(m)}${caps(m)}</p>
      ${m.avg ? `<div class="mt"><span>速度</span><div class="bul"><div style="width:${(m.avg / fastest * 100).toFixed(0)}%"></div></div><b>${fmtTps(m.avg)}</b><i>tok/s</i></div>` : ""}<div class="mt"><span>内存</span>${bullet(m)}<b>${num(m.est)}</b><i>GiB</i></div>
      ${s && m.hist ? `<div class="pic2">${curve(m.hist, 240, 40)}</div>` : ""}
      <footer><small>${w ? `<span class="tight">${w.short}</span>` : s ? `<span class="tight">最近几次慢了 ${s}%</span>` : m.avg ? `${when(m)}用过` : `还剩 ${num(budget() - m.est)} GiB`}</small>${go(m)}</footer></article>`;
  }
  function desk(list) {
    const on = list.filter(up), main = on.find((m) => m.instance.managed && !m.instance.beside && m.instance.state === "ready") || on.find((m) => m.instance.managed && !m.instance.beside);
    const rest = list.filter((m) => !up(m)), fine = rest.filter((m) => !why(m)), few = list.length <= 6;
    const usedOnes = fine.filter((m) => m.last != null).sort((a, b) => b.pinned - a.pinned || a.last - b.last);
    const fresh = !usedOnes.length && !few, picks = few ? rest : fresh ? fine.filter((m) => !m.embedding && m.est < budget() * .75).sort((a, b) => b.est - a.est).slice(0, 4) : usedOnes.slice(0, 4);
    fastest = Math.max(1, ...picks.map((m) => m.avg || 0));
    return `${main ? hero(main) : `<section class="rest" data-key="hero"><h3>现在没有模型在运行</h3><p>${status?.auto_load ? "客户端一请求就会自动加载，也可以在下面点开始。" : "在下面选一个，点开始。"}</p></section>`}
      ${on.filter((m) => m !== main).map(also).join("")}
      ${picks.length ? `<h2>${few ? "其他模型" : fresh ? "可以先试这几个，放得下，也留了余量" : "最近在用"}</h2><div class="mids ${few ? "few" : ""}">${picks.map(mid).join("")}</div>` : ""}
      ${few ? "" : table(list, `全部 ${list.length} 个`)}`;
  }
  let away = false, eye = null;
  function watch() { eye?.disconnect(); const h = $(".hero", box); if (!h) { away = true; return; } eye = new IntersectionObserver(([e]) => { const a = !e.isIntersecting; if (a !== away) { away = a; if (!a && ui.deck) deck(false); again(); } }, { root: $("#view-models"), rootMargin: "-70px 0px 0px" }); eye.observe(h); }

  // ---- split
  function side(m) {
    const w = why(m), on = ui.comparing ? ui.cmp.has(m.id) : ui.sel === m.id;
    return `<button class="li ${on ? "on" : ""} ${w ? "off" : ""}" data-pick="${esc(m.id)}" data-id2="${esc(m.id)}" data-key="s-${esc(m.id)}" style="--h:${hue(m)}" aria-pressed="${on}">${ui.comparing ? `<span class="chk">${on ? "✓" : ""}</span>` : ""}<span class="tx">${name(m)}<small>${version(m)}${caps(m)}</small></span><span class="fg">${up(m) ? state(m) : w ? `<small>${w.short}</small>` : `<b>${m.avg ? fmtTps(m.avg) : "–"}</b><small>${num(m.est)} GiB</small>`}</span></button>`;
  }
  function others(m) {
    const all = models.filter((x) => x.display_name === m.display_name && !x.is_draft).sort((a, b) => a.est - b.est); if (all.length < 2) return "";
    return `<h4>同一个模型的 ${all.length} 个版本</h4><div class="vers2">${all.map((x) => { const w = why(x); return `<button data-pick="${esc(x.id)}" class="${x === m ? "on" : ""} ${w ? "off" : ""}"><span>${version(x)}</span>${bullet(x)}<span>${num(x.est)} GiB</span><span>${w ? w.short : x.avg ? `${fmtTps(x.avg)} tok/s` : "没跑过"}</span></button>`; }).join("")}</div>`;
  }
  function pane(m) {
    const w = why(m), run = models.find((x) => up(x) && x.instance.managed && !x.instance.beside && x !== m), head = `<header><div><h3>${esc(m.display_name)}</h3><p>${version(m)}${can(m).length ? `，${can(m).join("、")}` : ""}${m.pinned ? "，已钉住" : ""}${m.shared ? "，已共享" : ""}</p></div>`;
    if (up(m) && !m.external) return `${head}<div class="row">${stop(m)}</div></header><div class="flow">${state(m)}${m.embedding ? "" : now(m)}${m.embedding || m.instance.state === "loading" ? "" : moving(m, 480, 120) + MIN}</div>${m.embedding ? "" : facts(m)}${diag(m)}<div class="row">${buttons(m)}</div>${others(m)}`;
    const big = w || m.external ? "" : act(m, "load", m.id, "primary", `${PLAY}开始`, "开始");
    return `${head}<div class="row">${big}</div></header>
      ${w ? `<div class="diag"><p>${esc(w.text)}</p>${w.fix}</div>` : m.external ? `<p class="lead">${esc(m.repo)}上的模型，不占这台电脑的内存。</p>` : `<p class="lead">${m.embedding ? "会和聊天模型一起留着。" : run ? `开始后会换下 ${esc(run.display_name)}。` : "现在没有别的模型在运行。"}${fits(m) === "tight" ? "放得下，但几乎占满，长对话会变慢。" : `占 ${num(m.est)} GiB，离上限还有 ${num(budget() - m.est)} GiB。`}</p>`}
      ${m.hist ? `<figure>${curve(m.hist, 480, 90)}<figcaption><b>${fmtTps(m.avg)} tok/s</b> 最近 ${m.hist.length} 次请求的速度${slower(m) ? `，最近几次慢了 ${slower(m)}%` : ""}</figcaption></figure>` : ""}
      ${m.external ? "" : `<dl class="facts">${fact("上下文", `${k(m.ctx)} <i>最长 ${k(m.ctxMax)}</i>`)}${fact("首字", m.avg ? `${(m.ttft / 1000).toFixed(1)} <i>秒</i>` : "<i>没跑过</i>")}${fact("近 30 天", m.count ? `${m.count} <i>次</i>` : "<i>没用过</i>")}${fact("文件", `${num(m.size_bytes)} <i>GiB</i>`)}</dl>
      ${m.tuned ? `<p class="lead">调过参，比默认设置快 ${m.tuned}%。</p>` : ""}<div class="row"><button class="btn" data-do="params" data-id="${esc(m.id)}">调参</button><button class="btn" data-do="pin" data-id="${esc(m.id)}">${m.pinned ? "取消钉住" : "钉住"}</button></div>`}${others(m)}`;
  }
  function compare(list) {
    const ms = list.filter((m) => ui.cmp.has(m.id));
    if (ms.length < 2) return `<div class="blank"><h3>选两到四个来对比</h3><p>在左边点模型，再点一次取消。</p></div>`;
    const top = (f) => Math.max(...ms.map(f)), line = (label, f, show, best = "max") => { const vals = ms.map(f), b = best === "max" ? Math.max(...vals) : Math.min(...vals.filter((x) => x > 0)); return `<tr><th>${label}</th>${ms.map((m, i) => `<td class="${vals[i] === b && vals[i] && vals.some((x) => x !== b) ? "best" : ""}">${vals[i] ? show(m) : "–"}<div class="bul"><div style="--h:${hue(m)};width:${(vals[i] / top(f) * 100 || 0).toFixed(0)}%"></div></div></td>`).join("")}</tr>`; };
    return `<table class="cmp"><thead><tr><th></th>${ms.map((m) => `<td><b>${esc(m.display_name)}</b><small>${version(m)}</small></td>`).join("")}</tr></thead><tbody>
      ${line("速度", (m) => m.avg || 0, (m) => `${fmtTps(m.avg)} <i>tok/s</i>`)}${line("首字", (m) => m.avg ? m.ttft : 0, (m) => `${(m.ttft / 1000).toFixed(1)} <i>秒</i>`, "min")}${line("内存", (m) => m.est, (m) => `${num(m.est)} <i>GiB</i>`, "min")}${line("最长上下文", (m) => m.ctxMax, (m) => k(m.ctxMax))}${line("近 30 天", (m) => m.count || 0, (m) => `${m.count} <i>次</i>`)}</tbody>
      <tfoot><tr><th></th>${ms.map((m) => `<td>${why(m) ? `<small>${why(m).short}</small>` : go(m)}</td>`).join("")}</tr></tfoot></table>`;
  }
  function split(list) {
    const on = list.filter(up), ready = list.filter((m) => !up(m) && !why(m)).sort((a, b) => (a.last ?? 999) - (b.last ?? 999) || RANK.name(a, b)), bad = list.filter(why);
    if (!list.some((m) => m.id === ui.sel)) ui.sel = (on.find((m) => !m.embedding) || ready[0] || list[0])?.id;
    for (const id of ui.cmp) if (!list.some((m) => m.id === id)) ui.cmp.delete(id);
    const sec = (t, ms) => ms.length ? `<h4>${t}</h4>${ms.map(side).join("")}` : "";
    return `<aside><div class="bar2"><span>${list.length} 个模型</span><button class="btn small ${ui.comparing ? "primary" : ""}" data-do="compare">${ui.comparing ? "完成" : "对比"}</button></div><div class="scr">${sec("运行中", on)}${sec("可以开始，最近用的在前", ready)}${sec("暂时用不了", bad)}</div></aside><section class="pane" data-id="${ui.comparing ? "" : esc(ui.sel)}" style="--h:${hue(list.find((m) => m.id === ui.sel) || list[0])}">${ui.comparing ? compare(list) : pane(list.find((m) => m.id === ui.sel))}</section>`;
  }

  // ---- player: the bar opens into a panel of the same glass
  function deck(open) {
    const dock = $(".dock"); if (!dock || !BAR) return;
    ui.deck = open; dock.classList.toggle("up", open); dock.style.backdropFilter = "";
    $(".chev", dock)?.setAttribute("aria-expanded", open); fillDeck();
    setTimeout(() => window.refractAgain?.(), 560);
  }
  function fillDeck() {
    const dock = $(".dock"), m = models.find((x) => x.id === dock?.model); if (!m?.instance) return;
    let d = $(".deck", dock); if (!d) { d = document.createElement("div"); d.className = "deck"; dock.prepend(d); }
    const key = m.id + m.instance.state + m.instance.active; if (d.dataset.key === key) return; d.dataset.key = key;
    const rows = [["刚才", "本机", "27,210", "386"], ["2 分钟前", "手机", "4,110", "586"], ["6 分钟前", "本机", "25,004", "712"]];
    d.innerHTML = `<div class="flow">${now(m)}${m.instance.state === "loading" ? '<div class="wait"><div></div></div>' : moving(m, 640, 110) + MIN}</div>${facts(m)}${diag(m)}${m.avg ? `<table><tr><th>请求</th><th>来自</th><th>输入 token</th><th>输出 token</th></tr>${rows.map((r) => `<tr>${r.map((c) => `<td>${c}</td>`).join("")}</tr>`).join("")}</table>` : ""}`; paint(m);
  }

  if (new URLSearchParams(location.search).get("deck")) setTimeout(() => deck(true), 1200);
  document.addEventListener("click", async (e) => {
    const t = e.target, a = (s) => t.closest?.(s), b = a("[data-do]");
    if (b) {
      const m = models.find((x) => x.id === b.dataset.id);
      if (b.dataset.do === "compare") { ui.comparing = !ui.comparing; ui.cmp = new Set(ui.comparing && ui.sel ? models.filter((x) => x.display_name === models.find((y) => y.id === ui.sel).display_name).slice(0, 4).map((x) => x.id) : []); return again(); }
      if (b.dataset.do === "rescan") return $("#rescan").click();
      if (b.dataset.do === "pin") { await api(`/lmm/models/${encodeURIComponent(m.id)}/pin`, { method: "PUT", body: { pinned: !m.pinned } }); return tick(); }
      return openDrawer(m.id, b.dataset.do);
    }
    if (a("[data-sort]")) { ui.sort = a("[data-sort]").dataset.sort; return again(); }
    if (a("[data-pick]")) { const id = a("[data-pick]").dataset.pick; if (ui.comparing) ui.cmp.has(id) ? ui.cmp.delete(id) : ui.cmp.size < 4 && ui.cmp.add(id); else ui.sel = id; return again(); }
    if (BAR && (a(".dock .chev") || (a(".dock .who, .dock .pic, .dock .num")))) return deck(!ui.deck);
    if (ui.deck && !a(".dock") && !a(".drawer")) deck(false);
    const r = a("#models .it[data-id]"); if (r && !a("button:not(.n), a, .open")) { ui.open = ui.open === r.dataset.id ? null : r.dataset.id; again(); }
  });
  addEventListener("hashchange", () => { if (ui.deck) deck(false); setTimeout(again); });
  document.addEventListener("keydown", (e) => {
    if (e.key === "Escape" && ui.deck) deck(false);
    if (KIND === "split" && /^Arrow(Up|Down)$/.test(e.key) && e.target.closest?.(".li")) { const all = [...box.querySelectorAll(".li")], n = all[all.indexOf(e.target.closest(".li")) + (e.key === "ArrowDown" ? 1 : -1)]; if (n) { e.preventDefault(); const id = n.dataset.pick; if (!ui.comparing) { ui.sel = id; again(); } box.querySelector(`.li[data-pick="${CSS.escape(id)}"]`)?.focus(); } }
  });

  return {
    draw(list, draw) {
      const scr = $(".scr", box)?.scrollTop, focus = document.activeElement?.closest?.("#models [data-open], #models [data-sort], #models [data-pick]"), sel = focus && Object.entries(focus.dataset).filter(([n]) => /open|sort|pick/.test(n)).map(([n, v]) => `[data-${n}="${CSS.escape(v)}"]`)[0];
      box.className = `k2 k-${KIND}` + (list.length > 16 ? " many" : "");
      draw(!list.length ? `<div class="blank"><h3>没有找到模型</h3><p>换个词试试。</p></div>` : { desk, split, player: (l) => table(l, `${l.length} 个模型`) }[KIND](list));
      if (scr) $(".scr", box).scrollTop = scr; if (sel) $(sel, box)?.focus({ preventScroll: true });
      if (KIND === "desk" && $(".hero", box) !== watch.of) { watch.of = $(".hero", box); watch(); }
      paintAll();
    },
    // The bar stands in for the big card: on this page once the card has scrolled away, and on every other page.
    hides: () => $("#view-models").classList.contains("hidden") ? false : KIND === "desk" ? !away : KIND === "split" && !ui.comparing && !!models.find((m) => m.id === ui.sel && up(m) && !m.embedding && !m.external),
    after: () => { if (!BAR) return; const dock = $(".dock"); if (!$(".chev", dock)) { $(".sep", dock).insertAdjacentHTML("beforebegin", `<div class="ctx"><b></b><br>上下文</div>`); dock.insertAdjacentHTML("beforeend", `<button class="btn chev" title="展开" aria-label="展开运行情况" aria-expanded="${ui.deck}"><svg class="ic" viewBox="0 0 24 24"><path d="M6 14.5l6-6 6 6"/></svg></button>`); } const m = models.find((x) => x.id === dock.model); $(".ctx b", dock).textContent = m.instance.state === "ready" ? Math.round(used(m) / m.ctx * 100) + "%" : "–"; fillDeck(); },
  };
};
