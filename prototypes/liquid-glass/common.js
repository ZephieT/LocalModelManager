// Prototype behaviour on top of the real page scripts: icons, model art, and the model list each direction needs.
(() => {
  const V = document.documentElement.dataset.proto;
  const q = new URLSearchParams(location.search);
  if (q.get("solid")) document.documentElement.classList.add("solid");
  if (q.get("open")) setTimeout(() => openDrawer(q.get("open"), "monitor"), 500);
  if (+q.get("scroll")) setTimeout(() => document.querySelectorAll(".view").forEach((v) => (v.scrollTop = +q.get("scroll"))), 900);
  let shownSet = q.get("set") || "12";
  addEventListener("message", (e) => { // from the comparison page around this one
    const d = e.data || {};
    if (d.theme) { document.documentElement.dataset.theme = d.theme; document.querySelectorAll("#theme button").forEach((b) => b.classList.toggle("on", b.dataset.theme === d.theme)); }
    if ("solid" in d) { document.documentElement.classList.toggle("solid", d.solid); if (d.solid) document.querySelectorAll(".lg").forEach((el) => (el.style.backdropFilter = "")); else window.refractAgain?.(); }
    if (d.set && d.set !== shownSet) { shownSet = d.set; window.mockSet(d.set); setTimeout(() => $("#view-models").scrollTo(0, 0), 60); }
    if ("still" in d) document.documentElement.classList.toggle("still", d.still);
  });
  if (q.get("theme")) document.documentElement.dataset.theme = q.get("theme");
  parent !== window && parent.postMessage("ready", "*");
  if (!V) return;

  const ICON = {
    models: "M12 3l8 4.5v9L12 21l-8-4.5v-9zM4 7.5l8 4.5 8-4.5M12 12v9", folders: "M3.5 7.5a2 2 0 012-2h3.8l2.2 2.4h7a2 2 0 012 2V17a2 2 0 01-2 2h-13a2 2 0 01-2-2z",
    connect: "M9 3v5M15 3v5M6.5 8h11v3.5a5.5 5.5 0 01-11 0zM12 17v4", engines: "M8 6.5h8A1.5 1.5 0 0117.5 8v8a1.5 1.5 0 01-1.5 1.5H8A1.5 1.5 0 016.5 16V8A1.5 1.5 0 018 6.5zM10 3v3.5M14 3v3.5M10 17.5V21M14 17.5V21M3 10h3.5M3 14h3.5M17.5 10H21M17.5 14H21",
    usage: "M5 20v-7M12 20V5M19 20v-10", system: "M5.5 4.5h13a2 2 0 012 2V14a2 2 0 01-2 2h-13a2 2 0 01-2-2V6.5a2 2 0 012-2zM9 20h6M12 16v4",
    refresh: "M20 12a8 8 0 11-2.4-5.7M20 3.5V8h-4.5", search: "M10.5 4a6.5 6.5 0 110 13 6.5 6.5 0 010-13zM15.5 15.5L20 20", tune: "M4 8h7M17 8h3M4 16h3M13 16h7M14 5.5a2.5 2.5 0 110 5 2.5 2.5 0 010-5zM10 13.5a2.5 2.5 0 110 5 2.5 2.5 0 010-5z",
    pulse: "M3 12h4l3-7 4 14 3-7h4", eject: "M12 5l7 8.5H5zM5.5 18h13",
  };
  const icon = (n) => `<svg class="ic" viewBox="0 0 24 24" aria-hidden="true"><path d="${ICON[n]}"/></svg>`;
  const PLAY = '<svg viewBox="0 0 24 24" fill="currentColor" aria-hidden="true"><path d="M8.5 5.6c0-.8.8-1.2 1.5-.8l9.3 6.3c.6.4.6 1.3 0 1.7L10 19.2c-.7.4-1.5 0-1.5-.8z"/></svg>';

  // Abstract art per model family, so the content has colour of its own. No brand marks.
  const PAL = { qwen: ["#5b5bf0", "#9a5cf5", "#f27fc4"], gemma: ["#1f6cf0", "#35b6f2", "#a8f0e4"], glm: ["#0c8f98", "#2b6fd6", "#8fd8ff"], gpt: ["#25303f", "#2f8f7a", "#b8f0cf"], llama: ["#3a55e0", "#a357e0", "#ffab6b"], mistral: ["#e8502c", "#f79a2e", "#ffe08a"], phi: ["#0f7ad6", "#4bc0c8", "#d6f5a6"], bge: ["#4a5878", "#7f93bd", "#d9e2f5"] };
  const family = (m) => Object.keys(PAL).find((k) => m.id.startsWith(k)) || "bge";
  const cover = (m) => {
    const [a, b, c] = PAL[family(m)];
    let s = 7; for (const ch of m.id) s = (s * 31 + ch.charCodeAt(0)) % 997;
    const r = (n) => ((s * (n + 3) * 37) % 100) / 100;
    const wave = (y, k) => `M-20 ${y + r(k) * 40}C${70 + r(k + 1) * 60} ${y - 70 + r(k + 2) * 40} ${190 + r(k + 3) * 60} ${y + 80 - r(k + 4) * 30} 420 ${y - 20 - r(k + 5) * 50}V280H-20Z`;
    const svg = `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 400 250" preserveAspectRatio="xMidYMid slice"><defs><linearGradient id="a" x1="0" y1="0" x2="1" y2="1"><stop stop-color="${a}"/><stop offset="1" stop-color="${b}"/></linearGradient><linearGradient id="b" x1="0" y1="0" x2="1" y2=".6"><stop stop-color="${b}"/><stop offset="1" stop-color="${c}"/></linearGradient><linearGradient id="c" x1="0" y1=".3" x2="1" y2="0"><stop stop-color="${a}"/><stop offset="1" stop-color="${c}"/></linearGradient></defs><g transform="${s % 2 ? "translate(400 0) scale(-1 1)" : ""}"><rect width="400" height="250" fill="url(#a)"/><path d="${wave(90, 1)}" fill="url(#b)" opacity=".75"/><path d="${wave(150, 4)}" fill="url(#c)" opacity=".7"/><path d="${wave(200, 7)}" fill="${a}" opacity=".45"/></g></svg>`;
    return `url("data:image/svg+xml,${encodeURIComponent(svg)}")`;
  };
  const art = (m, cls = "") => `<div class="art ${cls}" style='background:${cover(m)} center/cover;position:relative;overflow:hidden'><span class="mark" style="position:absolute;color:#fff;font-weight:750;letter-spacing:-.03em">${esc((m.display_name || m.id)[0].toUpperCase())}</span></div>`;
  const specs = (m) => [m.format.toUpperCase(), m.quant, gb(m.size_bytes), m.mmproj && "视觉", m.embedding && "嵌入"].filter(Boolean);

  // Icons and glass for the shell
  document.querySelectorAll("nav a").forEach((a) => a.insertAdjacentHTML("afterbegin", icon(a.dataset.view)));
  const search = $("#search"), wrap = document.createElement("div");
  wrap.className = "search lg"; search.before(wrap); wrap.append(search); wrap.insertAdjacentHTML("afterbegin", icon("search"));
  new MutationObserver(() => wrap.classList.toggle("hidden", search.classList.contains("hidden"))).observe(search, { attributes: true });
  wrap.classList.toggle("hidden", search.classList.contains("hidden"));
  const rescan = $("#rescan"); rescan.innerHTML = icon("refresh"); rescan.ariaLabel = rescan.title = "重新检测"; rescan.classList.add("icon", "lg");
  $("#add-engine").classList.add("lg");
  ["#drawer-panel", "#wizard-box", ".ask-box", "#toast"].forEach((s) => $(s).classList.add("lg"));
  $(".sidebar").classList.add("lg");

  const act = (m, name, id, cls, inner, label) => `<button class="btn ${cls}" data-act="${name}" data-id="${esc(id)}" title="${label}" aria-label="${label}">${inner}</button>`;
  const list = () => { const s = $("#search").value.trim().toLowerCase(); return models.filter((m) => !m.is_draft && (!s || (m.id + m.display_name).toLowerCase().includes(s))).sort((a, b) => !!b.instance - !!a.instance || (a.embedding - b.embedding) || a.id.localeCompare(b.id)); };
  const mood = (i) => i.state === "loading" ? "正在加载" : i.state === "failed" ? "加载失败" : i.active ? "正在回答" : "空闲";
  const dot = (i) => `<i class="dot ${i.state}"></i>`;
  const boxed = (m, size) => art(m).replace('class="mark" style="', `class="mark" style="inset:0;display:grid;place-items:center;font-size:${size}px;`);

  // Draws only when something changed, and slides what moved instead of letting it jump.
  let drawn = "";
  function draw(html) {
    if (html === drawn) return fill();
    const box = $("#models"), before = new Map([...box.querySelectorAll("[data-key]")].map((el) => [el.dataset.key, el.getBoundingClientRect()]));
    const first = !drawn; drawn = html; box.innerHTML = html; fill();
    window.LMMotion?.settle([...box.querySelectorAll("[data-key]")], before, first);
  }
  const fill = () => document.querySelectorAll("[data-tps]").forEach((el) => { const i = models.find((m) => m.id === el.dataset.tps)?.instance; el.textContent = i?.last_gen_tps ? fmtTps(i.last_gen_tps) : "–"; });

  let washed = null;
  const CARD = window.modelCards?.({ icon, act, mood, dot, PLAY });
  const views = {
    b() {
      if (CARD) CARD.draw(list(), draw); else draw(list().map((m) => `<div class="tile" data-key="${esc(m.id)}">${art(m).replace(/<\/div>$/, "")}${m.instance ? `<span class="chip2">${dot(m.instance)}${mood(m.instance)}</span>` : ""}
        ${m.instance ? act(m, "unload", m.id, "play", icon("eject"), "卸载") : act(m, "load", m.id, "play", PLAY, "加载")}</div>
        <div class="cap"><div class="txt"><h3>${esc(m.display_name)}</h3><div class="meta">${esc(specs(m).join("  "))}</div></div>${act(m, "open", m.id, "ghost more", icon("tune"), "调参")}</div></div>`).join(""));
      const m = models.find((x) => x.instance?.managed && !x.instance.beside && x.instance.state !== "failed");
      let dock = $(".dock");
      if (!dock) {
        dock = document.createElement("div"); dock.className = "dock lg hidden"; $("main").append(dock);
        dock.addEventListener("click", async (e) => {
          const b = e.target.closest("button[data-act]"); if (!b) return;
          if (b.dataset.act === "unload") { await unloadModel(b.dataset.id); return tick(); }
          openDrawer(b.dataset.id, b.dataset.act === "open" ? "params" : "monitor");
        });
      }
      if (m && washed !== m.id) {
        washed = m.id; const amb = document.createElement("div"); amb.className = "amb"; if (CARD) amb.style.background = CARD.wash(m); else amb.style.backgroundImage = cover(m);
        const old = [...document.querySelectorAll(".amb")]; $(".backdrop").append(amb);
        if (window.LMMotion) LMMotion.swap(amb, old); else old.forEach((o) => o.remove());
      }
      if (!m || CARD?.hides?.()) { if (!dock.classList.contains("hidden") && !dock.leaving) { dock.leaving = true; window.LMMotion ? LMMotion[document.documentElement.dataset.card === "desk" ? "roll" : "leave"](dock, () => { if (!dock.leaving) return; dock.leaving = false; dock.classList.add("hidden"); }) : dock.classList.add("hidden"); } dock.model = null; return; }
      const i = m.instance, was = dock.model;
      if (was !== m.id) {
        dock.model = m.id; if (CARD) dock.style.setProperty("--h", CARD.hue(m));
        dock.innerHTML = `<div class="pic">${CARD ? CARD.pic(m) : art(m)}</div><div class="who"><b>${esc(m.display_name)}</b><span></span></div>
          <div class="num"><b data-tps="${esc(m.id)}"></b><br>tok/s</div><i class="sep"></i>${act(m, "monitor", m.id, "", icon("pulse"), "监控")}${act(m, "open", m.id, "", icon("tune"), "调参")}${act(m, "unload", m.id, "", icon("eject"), "卸载")}`;
        const wasHidden = dock.classList.contains("hidden") || !!dock.leaving; if (dock.leaving) { dock.leaving = false; dock.getAnimations().forEach((x) => x.cancel()); } dock.classList.remove("hidden");
        if (wasHidden) { CARD?.after?.(); window.LMMotion?.[document.documentElement.dataset.card === "desk" ? "unroll" : "appear"](dock); }
      }
      $(".who span", dock).innerHTML = `${dot(i)}${mood(i)}，${CARD ? CARD.note(m) : `内存 ${gb(i.est_memory_bytes)}`}`;
      $(".num", dock).classList.toggle("none", !i.last_gen_tps);
      const ring = $(".ringing", dock);
      if (i.state === "loading" && !ring) $(".pic", dock).insertAdjacentHTML("beforeend", '<svg class="ringing" viewBox="0 0 54 54"><circle cx="27" cy="27" r="25.7" pathLength="100"/></svg>');
      if (i.state !== "loading" && ring) { ring.remove(); window.LMMotion?.pulse(dock); }
      CARD?.after?.(); fill(); refractAll();
    },
  };
  renderModels = views[V]; // the page scripts call this global after every refresh

  // Real refraction: only Chromium (WebView2, Chrome) applies an SVG displacement map to what is behind an element.
  const chromium = !!navigator.userAgentData && q.get("refract") !== "0";
  const seen = new Map();
  function refract(el) {
    const w = Math.round(el.offsetWidth), h = Math.round(el.offsetHeight); if (!w || !h) return;
    const r = Math.min(parseFloat(getComputedStyle(el).borderTopLeftRadius) || 0, h / 2, w / 2), rim = Math.min(22, h / 3), key = `${w}x${h}`;
    if (seen.get(el) === key) return; seen.set(el, key);
    const id = "rf" + Math.random().toString(36).slice(2, 8);
    const map = `<svg xmlns="http://www.w3.org/2000/svg" width="${w}" height="${h}"><defs><linearGradient id="x"><stop stop-color="#f00"/><stop offset="1" stop-color="#000"/></linearGradient><linearGradient id="y" x1="0" x2="0" y1="0" y2="1"><stop stop-color="#00f"/><stop offset="1" stop-color="#000"/></linearGradient><filter id="s"><feGaussianBlur stdDeviation="${rim / 2.6}"/></filter></defs><rect width="100%" height="100%" fill="#000"/><rect width="100%" height="100%" rx="${r}" fill="url(#x)"/><rect width="100%" height="100%" rx="${r}" fill="url(#y)" style="mix-blend-mode:screen"/><rect x="${rim / 1.6}" y="${rim / 1.6}" width="${w - rim * 1.25}" height="${h - rim * 1.25}" rx="${Math.max(2, r - rim / 1.6)}" fill="#800080" filter="url(#s)"/></svg>`;
    let defs = $("#refraction"); if (!defs) { document.body.insertAdjacentHTML("beforeend", '<svg id="refraction" width="0" height="0" style="position:absolute" color-interpolation-filters="sRGB"></svg>'); defs = $("#refraction"); }
    defs.insertAdjacentHTML("beforeend", `<filter id="${id}" x="0" y="0" width="${w}" height="${h}" filterUnits="userSpaceOnUse" primitiveUnits="userSpaceOnUse"><feImage href="data:image/svg+xml,${encodeURIComponent(map)}" x="0" y="0" width="${w}" height="${h}" result="m"/><feDisplacementMap in="SourceGraphic" in2="m" scale="46" xChannelSelector="R" yChannelSelector="B"/></filter>`);
    el.style.backdropFilter = `url(#${id}) blur(${el.matches(".dock") ? (document.querySelector(".k2") ? 9 : 3) : 5}px) saturate(200%) brightness(var(--g-lum))`;
  }
  function refractAll() { if (chromium) requestAnimationFrame(() => document.querySelectorAll(".solid .none, html:not(.solid) .lg:not(.drawer-panel):not(.modal-box):not(.ask-box):not(.toast):not(.sidebar)").forEach(refract)); }
  window.refractAgain = () => { seen.clear(); refractAll(); };
  addEventListener("resize", refractAll);
  setTimeout(refractAll, 600);
  // The page bound its own drawing function to the search box before this script replaced it.
  document.addEventListener("input", (e) => { if (e.target.id === "search") { e.stopImmediatePropagation(); renderModels(); } }, true);
  if (models.length) renderModels(); // the first answer may have arrived before this script
})();
