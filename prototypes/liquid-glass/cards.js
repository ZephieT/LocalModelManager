// Three model cards for the prototype. In each one the picture is the data:
//   cells   how much of this machine the model fills, one cell per 1/48 of the memory budget
//   type    how big the model is, set in type; the stroke gets heavier with more bits per weight
//   family  every download of one family side by side, against the same memory limit
window.modelCards = ({ icon, act, mood, dot, PLAY }) => {
  const KIND = document.documentElement.dataset.card;
  if (KIND === "cover") return null;
  const GiB = 1024 ** 3, COLS = 12, ROWS = 4, N = COLS * ROWS;
  const budget = () => status?.memory.budget_bytes || 48 * GiB;

  // One hue per family, so a family can be found by colour. It never carries the state; state always has words.
  const HUE = { qwen: 285, gemma: 250, glm: 200, gpt: 165, llama: 320, mistral: 50, phi: 225, deepseek: 268, bge: 130, nomic: 130, yi: 100 };
  const hue = (m) => { const k = Object.keys(HUE).find((x) => (m.display_name || m.id).toLowerCase().startsWith(x)); if (k) return HUE[k]; let h = 0; for (const c of m.id) h = (h * 31 + c.charCodeAt(0)) % 360; return h; };
  const params = (m) => m.gguf?.size_label || (m.display_name.match(/(\d+(?:\.\d+)?)B(?![a-z])/i) || [])[0]?.toUpperCase() || "";
  const bits = (m) => { const s = m.quant || ""; return /F16|BF16/.test(s) ? 16 : +(s.match(/\d/) || [0])[0] || 0; };
  const num = (b) => (b / GiB >= 9.95 ? (b / GiB).toFixed(0) : (b / GiB).toFixed(1));
  const kind = (m) => [m.format === "remote" ? "外部服务" : m.format.toUpperCase(), m.quant].filter(Boolean).join(" ");
  let twins = {}; // names shared by several downloads: there the quantization is what tells them apart
  const spec = (m) => twins[m.display_name] > 1 ? `${esc(m.format.toUpperCase())} <b>${esc(m.quant)}</b>` : esc(kind(m));
  const can = (m) => [m.mmproj && "视觉", m.efforts?.length && "思考", m.embedding && "嵌入"].filter(Boolean);
  const tags = (m) => can(m).map((t) => `<span class="cap-tag">${t}</span>`).join("");
  const runnable = (m) => m.engines.some((id) => !status || status.engines.some((e) => e.installed && e.id === id));
  const fits = (m) => m.external ? "away" : m.est > budget() ? "no" : m.est > budget() * .9 ? "tight" : "yes";
  const marks = (m) => `${m.pinned ? `<span title="已钉住">${icon2("pin")}</span>` : ""}${m.shared ? `<span title="已共享给家里的设备">${icon2("share")}</span>` : ""}`;
  const SMALL = { pin: "M9 4h6l-1 6 3.5 3.5h-11L10 10zM12 13.5V20", share: "M5 12.5a10 10 0 0114 0M8 15.5a5.8 5.8 0 018 0M12 19h.01", more: "M6 12h.01M12 12h.01M18 12h.01" };
  const icon2 = (n) => `<svg class="ic" viewBox="0 0 24 24" aria-hidden="true"><path d="${SMALL[n]}"/></svg>`;

  // The one line under the picture: the state if there is one, otherwise what loading it would mean.
  function line(m) {
    const i = m.instance;
    if (m.external) return `<span class="st">${dot(m.instance)}在${esc(m.repo)}上，不占这里的内存</span>`;
    if (i?.state === "failed") return `<span class="st bad" title="${esc(i.detail || "")}">${dot(i)}内存不足，没加载成功</span>`;
    if (i) { const at = m.residency?.unload_at; return `<span class="st">${dot(i)}${i.state === "loading" ? "正在加载" : at ? `<span data-unload-at="${at}">${countdown(at)}</span>` : mood(i)}</span>`; }
    if (!runnable(m)) return `<span class="st warn">没有能运行它的引擎</span>`;
    if (fits(m) === "no") return `<span class="st bad">超出上限 ${num(m.est - budget())} GiB</span>`;
    if (fits(m) === "tight") return `<span class="st warn">几乎占满，长对话会变慢</span>`;
    return `<span class="st quiet">${m.last == null ? "还没用过" : m.last === 0 ? "今天用过" : m.last === 1 ? "昨天用过" : `${m.last} 天前用过`}</span>`;
  }
  const speed = (m) => m.instance?.active ? `<b data-tps="${esc(m.id)}"></b><i>tok/s</i>` : m.avg ? `<b>${fmtTps(m.avg)}</b><i>tok/s</i>` : m.embedding || m.instance?.state === "failed" ? "" : `<i class="none">没测过速度</i>`;
  const more = (m) => `<button class="btn ghost more" data-more="${esc(m.id)}" title="详情" aria-label="${esc(m.display_name)}的详情">${icon2("more")}</button>`;
  function go(m, small = "") {
    if (m.external) return "";
    if (m.instance && m.instance.state !== "failed") return act(m, "unload", m.id, "go " + small, icon("eject"), "卸载");
    if (!runnable(m)) return `<a class="btn go set ${small}" href="#engines" title="设置引擎" aria-label="设置引擎">${icon("engines")}</a>`;
    return act(m, "load", m.id, `go ${small} ${fits(m) === "no" ? "wont" : ""}`, PLAY, m.instance ? "重试" : "加载");
  }
  const cls = (m) => `${fits(m)} ${m.instance ? "in " + m.instance.state : ""} ${m.instance?.active ? "busy" : ""}`;

  // ---- cells
  const cell = (n, cols = COLS, s = 16, g = 4) => { const x = (n % cols) * (s + g), y = Math.floor(n / cols) * (s + g), r = 4.5; return `M${x + r} ${y}h${s - 2 * r}a${r} ${r} 0 01${r} ${r}v${s - 2 * r}a${r} ${r} 0 01${-r} ${r}h${2 * r - s}a${r} ${r} 0 01${-r} ${-r}v${2 * r - s}a${r} ${r} 0 01${r} ${-r}z`; };
  const run = (a, b, ...o) => { let d = ""; for (let n = a; n < b; n++) d += cell(n, ...o); return d; };
  function cells(m) {
    const over = m.est > budget(), all = over ? N : Math.max(1, Math.round(m.est / budget() * N)), own = over ? N : Math.min(all, Math.max(1, Math.round(m.size_bytes / budget() * N))), id = "g" + m.id.replace(/\W/g, "");
    return `<svg class="cells fly" viewBox="0 0 236 76" role="img" aria-label="${m.external ? "不占这台机器的内存" : `约占 ${num(m.est)} GiB，上限 ${num(budget())} GiB`}">
      <defs><linearGradient id="${id}" gradientUnits="userSpaceOnUse" x1="0" y1="0" x2="${Math.max(80, Math.min(236, all * 20))}" y2="76"><stop offset="0" class="s1"/><stop offset="1" class="s2"/></linearGradient></defs>
      <path class="c0" d="${run(m.external ? 0 : all, N)}"/>${m.external ? "" : over ? `<path class="cx" d="${run(0, N)}"/>` : `<path class="c2" fill="url(#${id})" d="${run(own, all)}"/><path class="c1" fill="url(#${id})" d="${run(0, own)}"/>`}</svg>`;
  }
  const VIEW = {
    cells: (m) => `<article class="mc cells-card ${cls(m)}" data-key="${esc(m.id)}" data-id="${esc(m.id)}" style="--h:${hue(m)}">
      <header><h3 title="${esc(m.display_name)}">${esc(m.display_name)}</h3><span class="marks">${marks(m)}</span>${more(m)}</header>
      <div class="sub"><span>${spec(m)}</span>${tags(m)}</div>
      ${cells(m)}
      <footer>${m.external ? "" : `<div class="fig"><b>${num(m.est)}</b><i>GiB</i></div>`}<div class="fig">${speed(m)}</div><span class="spacer"></span>${go(m)}</footer>
      <div class="line">${line(m)}</div></article>`,

    type: (m) => {
      const p = params(m), big = p || (m.embedding ? "嵌入" : m.quant || "–"), w = { 0: 500, 3: 300, 4: 400, 5: 500, 6: 600, 8: 800, 16: 900 }[bits(m)] || 500, share = Math.min(1, m.est / budget());
      return `<article class="mc type-card ${cls(m)}" data-key="${esc(m.id)}" data-id="${esc(m.id)}" style="--h:${hue(m)}">
        <div class="plate"><header><h3 title="${esc(m.display_name)}">${esc(m.display_name)}</h3><span class="marks">${marks(m)}</span>${more(m)}</header>
          <div class="big fly ${p ? "" : "word"}" style="font-weight:${w}">${p ? `${esc(p.slice(0, -1))}<small>B</small>` : esc(big)}</div>
          <div class="sub"><span>${spec(m)}</span>${tags(m)}</div>
          <div class="fill" style="width:${m.external ? 0 : (share * 100).toFixed(1)}%"></div></div>
        <footer>${m.external ? "" : `<div class="fig"><b>${num(m.est)}</b><i>GiB</i></div>`}<div class="fig">${speed(m)}</div><span class="spacer"></span>${go(m)}</footer>
        <div class="line">${line(m)}</div></article>`;
    },
  };
  const familyName = (m) => m.external ? m.repo : m.embedding ? "嵌入模型" : m.display_name.replace(/[-\s](\d+(?:\.\d+)?B|mini)\b.*$/i, "").replace(/-/g, " ").replace(/^(gpt) (oss)/, "$1-$2").replace(/^(GLM 4.5).*/, "$1").replace(/^(Llama|Qwen4|Mistral|DeepSeek).*/, "$1");
  function families(list) {
    const by = new Map();
    for (const m of list) { const k = familyName(m); by.has(k) ? by.get(k).push(m) : by.set(k, [m]); }
    return [...by].map(([name, ms]) => {
      ms.sort((a, b) => a.est - b.est);
      const shared = can(ms[0]).filter((t) => ms.every((m) => can(m).includes(t)));
      const label = (m) => { const rest = m.embedding ? m.display_name : m.display_name.replace(new RegExp("^" + name.replace(/ /g, "[ -]"), "i"), "").replace(/^[-\s.]+/, ""); return rest || m.display_name; };
      return `<article class="mc fam" data-key="f-${esc(name)}" style="--h:${hue(ms[0])}"><header><h3>${esc(name)}</h3>${shared.map((t) => `<span class="cap-tag">${t}</span>`).join("")}</header>
        ${ms.map((m) => `<div class="fr ${cls(m)}" data-id="${esc(m.id)}"><div class="nm"><b title="${esc(m.display_name)}">${esc(label(m))}</b><span>${esc(kind(m))}</span>${can(m).filter((t) => !shared.includes(t)).map((t) => `<span class="cap-tag">${t}</span>`).join("")}<span class="marks">${marks(m)}</span></div>
          <div class="track"><div class="use fly" style="width:${m.external ? 0 : Math.max(1.5, Math.min(100, m.est / budget() * 100)).toFixed(1)}%"></div></div>
          <div class="fig">${m.external ? "" : `<b>${num(m.est)}</b><i>GiB</i>`}</div><div class="fig">${speed(m)}</div>${more(m)}${go(m, "s") || "<span></span>"}
          ${line(m) && !/quiet/.test(line(m)) ? `<div class="line">${line(m)}</div>` : ""}</div>`).join("")}</article>`;
    }).join("");
  }

  // Pointing at a card shows, in the sidebar's memory bar, what the machine would look like with it loaded.
  const mem = $(".mem"), ghost = document.createElement("div"), say = document.createElement("div");
  ghost.className = "would"; say.className = "say"; $(".bar", mem).append(ghost); mem.append(say);
  let shown = null;
  function preview(id) {
    if (id === shown) return; shown = id;
    const m = models.find((x) => x.id === id), on = m && !m.external && !(m.instance && m.instance.state !== "failed");
    mem.classList.toggle("asking", !!on); if (!on) return;
    const total = status.memory.total_bytes, now = parseFloat($("#mem-bar").style.width) / 100 * total, swap = m.embedding ? 0 : models.reduce((n, x) => n + (x.instance?.managed && !x.instance.beside ? x.instance.est_memory_bytes : 0), 0);
    const base = Math.max(0, now - swap);
    mem.style.setProperty("--h", hue(m)); mem.style.setProperty("--base", Math.min(100, base / total * 100) + "%"); mem.style.setProperty("--add", Math.min(100 - base / total * 100, m.est / total * 100) + "%");
    say.textContent = `${m.embedding ? "加上它" : "换成它"}：${num(base + m.est)} / ${num(total)} GiB`;
  }
  const over = (e) => preview(e.target.closest?.("#models [data-id]:not(button)")?.dataset.id || null);
  document.addEventListener("pointerover", over); document.addEventListener("focusin", over);

  // Details grow out of the button: a menu is a control, so this one is glass.
  let pop = null;
  function close() { if (!pop) return; const p = pop; pop = null; const a = p.animate([{ opacity: 1, scale: 1 }, { opacity: 0, scale: .6 }], { duration: 150, easing: "ease-in" }); a.onfinish = () => p.remove(); }
  function details(id, from) {
    const m = models.find((x) => x.id === id), i = m.instance, r = from.getBoundingClientRect();
    const rows = [["占用内存", m.external ? "在那台电脑上" : `约 ${gb(m.est)}，文件 ${gb(m.size_bytes)}`], ["平均速度", m.avg ? `${fmtTps(m.avg)} tok/s` : "还没跑过"], ["上次使用", m.last == null ? "没有记录" : m.last ? `${m.last} 天前` : "今天"], i?.port && ["端口", i.port], ["引擎", m.external ? "外部服务" : (status.engines.find((e) => e.id === m.engines[0])?.name || m.engines[0])], m.draft_candidates.length && ["草稿模型", "可用"], ["共享", m.shared ? "家里的设备可以用" : "没有共享"]].filter(Boolean);
    pop = document.createElement("div"); pop.className = "pop lg"; pop.setAttribute("role", "dialog"); pop.setAttribute("aria-label", m.display_name);
    pop.innerHTML = `<b>${esc(m.display_name)}</b><dl>${rows.map(([k, v]) => `<dt>${k}</dt><dd>${esc(v)}</dd>`).join("")}</dl>${m.external ? "" : `<div class="row"><button class="btn" data-pop="pin">${m.pinned ? "取消钉住" : "钉住"}</button><button class="btn" data-pop="params">调参</button>${i && i.state !== "failed" ? '<button class="btn" data-pop="monitor">监控</button>' : ""}</div>`}`;
    document.body.append(pop);
    const w = pop.offsetWidth, h = pop.offsetHeight, x = Math.max(12, Math.min(innerWidth - w - 12, r.right - w)), below = r.bottom + 8 + h < innerHeight - 12, y = below ? r.bottom + 8 : Math.max(12, r.top - h - 8);
    Object.assign(pop.style, { left: x + "px", top: y + "px", transformOrigin: `${r.left + r.width / 2 - x}px ${below ? -8 : h + 8}px` });
    LMMotion.grow(pop); $("button", pop)?.focus({ preventScroll: true });
    pop.addEventListener("click", async (e) => {
      const b = e.target.closest("[data-pop]"); if (!b) return; close();
      if (b.dataset.pop === "pin") { await api(`/lmm/models/${encodeURIComponent(id)}/pin`, { method: "PUT", body: { pinned: !m.pinned } }); return tick(); }
      openDrawer(id, b.dataset.pop);
    });
  }
  document.addEventListener("click", (e) => { const b = e.target.closest?.("[data-more]"); if (b) { const same = pop?.of === b; close(); if (!same) { details(b.dataset.more, b); pop.of = b; } } else if (pop && !pop.contains(e.target)) close(); });
  document.addEventListener("keydown", (e) => { if (e.key === "Escape") close(); });
  $("#view-models").addEventListener("scroll", close, { passive: true });

  // Round three draws the list itself and keeps the colours, the ring and the memory preview from here.
  const board = window.modelBoards?.({ icon, act, mood, dot, PLAY }, { hue, num, kind, can, runnable, fits, budget, icon2, params, go });
  const bar = {
    hue,
    // In the bar: the share of the budget this model holds, as a ring in its own colour.
    pic: (m) => { const p = Math.min(1, m.est / budget()); return `<svg class="ring" viewBox="0 0 46 46" style="--h:${hue(m)}" role="img" aria-label="占模型内存上限的 ${Math.round(p * 100)}%"><circle cx="23" cy="23" r="18.5"/><circle class="v" cx="23" cy="23" r="18.5" pathLength="100" stroke-dasharray="${(p * 100).toFixed(1)} 100"/></svg><em>${num(m.est)}</em>`; },
    wash: (m) => `radial-gradient(closest-side, oklch(.68 .19 ${hue(m)}), oklch(.74 .15 ${hue(m) + 40}) 62%, transparent)`,
    note: (m) => { const at = m.residency?.unload_at; return m.pinned ? "已钉住" : at ? countdown(at) : `占用 ${gb(m.instance.est_memory_bytes)}`; },
  };
  if (board) return { ...bar, ...board };

  const KEY = { cells: () => `一格是 ${+(budget() / N / GiB).toFixed(1)} GiB，满格是模型内存上限 ${num(budget())} GiB。深色是模型文件，浅色是运行时另外要用的估算。`, type: () => `大字是参数量，量化位数越高笔画越粗。色条是占模型内存上限 ${num(budget())} GiB 的多少。`, family: () => `色条的满格是模型内存上限 ${num(budget())} GiB，同一系列的几份放在一起比。` };
  const key = document.createElement("p"); key.className = "key"; $("#models").before(key);
  return {
    draw(list, draw) { key.textContent = KEY[KIND]();
      const rank = (m) => !m.instance ? 9 : m.external ? 4 : m.instance.state === "failed" ? 3 : m.instance.state === "loading" ? 1 : m.instance.beside ? 2 : 0;
      list.sort((a, b) => rank(a) - rank(b) || 0);
      const names = {}; for (const m of list) names[m.display_name] = (names[m.display_name] || 0) + 1; twins = names;
      list = list.filter((m) => m.instance || fits(m) !== "no").concat(list.filter((m) => !m.instance && fits(m) === "no"));
      $("#models").className = "grid k-" + KIND + (list.length > 16 ? " many" : ""); draw(KIND === "family" ? families(list) : list.map(VIEW[KIND]).join("")); },
    ...bar,
  };
};
