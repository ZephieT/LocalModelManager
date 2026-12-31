// Prototype motion, after Apple's description of Liquid Glass: it flexes and lights up when pressed, one shape
// carries the selection, panels grow out of what opened them, and nothing loops while the app is idle.
// Everything animates transform and opacity only, can be interrupted, and falls back to a short fade with reduced motion.
const LMMotion = (() => {
  const root = document.documentElement, V = root.dataset.proto;
  const calm = matchMedia("(prefers-reduced-motion: reduce)");
  const still = () => calm.matches || root.classList.contains("still") || new URLSearchParams(location.search).get("still");
  // A damped spring as a CSS easing. bounce 0 = none, .3 = lively.
  function spring(bounce) {
    const z = 1 - bounce, w = 11, pts = [];
    for (let i = 0; i <= 40; i++) {
      const t = i / 40, wd = w * Math.sqrt(Math.max(1e-6, 1 - z * z));
      pts.push((i === 40 ? 1 : 1 - Math.exp(-z * w * t) * (Math.cos(wd * t) + (z * w / wd) * Math.sin(wd * t))).toFixed(4));
    }
    return CSS.supports("transition-timing-function", "linear(0, 1)") ? `linear(${pts.join(",")})` : "cubic-bezier(.2,.9,.3,1.1)";
  }
  const SOFT = spring(.12), LIVELY = spring(.36);
  const go = (el, frames, ms, easing = SOFT, extra = {}) => el.animate(still() ? [{ opacity: frames[0].opacity ?? 1 }, { opacity: frames[frames.length - 1].opacity ?? 1 }] : frames, { duration: still() ? 120 : ms, easing: still() ? "ease-out" : easing, ...extra });

  // Press: the control swells a little toward the pointer and lights up; glass nearby catches the light.
  const local = (el, e) => { const r = el.getBoundingClientRect(); el.style.setProperty("--mx", e.clientX - r.left + "px"); el.style.setProperty("--my", e.clientY - r.top + "px"); return r; };
  let held = null;
  addEventListener("pointerdown", (e) => {
    source = e.target.closest?.(".art, .btn") || null; if (source) sourceRect = source.getBoundingClientRect();
    const b = e.target.closest?.("button, a.btn, .search"); if (!b || b.disabled || still()) return;
    const glass = b.closest(".lg:not(.drawer-panel):not(.modal-box):not(.ask-box):not(.cc):not(.card)"), el = glass && !glass.matches(".sidebar, .dock") ? glass : b;
    if (b.closest("nav, .seg, .tabs")) return;
    held = { el, glass, a: el.animate([{ scale: 1 }, { scale: glass ? "1.09 1.07" : ".95" }], { duration: 260, easing: LIVELY, fill: "forwards" }) };
    b.classList.add("pressed"); held.b = b;
    for (const g of document.querySelectorAll(".lg")) {
      const r = local(g, e), d = Math.hypot(Math.max(r.left - e.clientX, 0, e.clientX - r.right), Math.max(r.top - e.clientY, 0, e.clientY - r.bottom));
      if (d < 150) g.style.setProperty("--lit", (1 - d / 150).toFixed(2));
    }
  }, true);
  const release = () => {
    if (!held) return; const h = held; held = null; h.b.classList.remove("pressed");
    const from = getComputedStyle(h.el).scale; h.a.cancel();
    h.el.animate([{ scale: from === "none" ? 1 : from }, { scale: 1 }], { duration: 520, easing: LIVELY });
    document.querySelectorAll(".lg").forEach((g) => g.style.removeProperty("--lit"));
  };
  addEventListener("pointerup", release, true); addEventListener("pointercancel", release, true); addEventListener("blur", release);
  // With a mouse or trackpad the glow stays faint; the rims turn slightly as the light follows the pointer.
  let frame = 0;
  addEventListener("pointermove", (e) => {
    if (frame || still()) return;
    frame = requestAnimationFrame(() => {
      frame = 0;
      root.style.setProperty("--ang", (128 + (e.clientX / innerWidth - .5) * 50 + (e.clientY / innerHeight - .5) * 24).toFixed(0) + "deg");
      const g = e.target.closest?.(".lg:not(.drawer-panel):not(.modal-box):not(.sidebar)");
      if (hovered && hovered !== g && !held) hovered.style.removeProperty("--lit");
      hovered = g; if (g) { local(g, e); if (!held) g.style.setProperty("--lit", ".3"); }
    });
  }, { passive: true });
  let hovered = null;

  // Selection: one shape slides between items, stretching on the way like a drop, and is glass only while it moves.
  function gel(group, item) {
    const g = document.createElement("i"); g.className = "gel"; group.classList.add("gelled"); group.prepend(g);
    let last = null;
    const place = () => {
      const on = group.querySelector(item + ".on"); if (!on || !on.offsetWidth) { g.style.opacity = 0; last = null; return; }
      const n = { x: on.offsetLeft, y: on.offsetTop, w: on.offsetWidth, h: on.offsetHeight };
      if (last && last.x === n.x && last.y === n.y && last.w === n.w) return;
      Object.assign(g.style, { opacity: 1, width: n.w + "px", height: n.h + "px", transform: `translate(${n.x}px, ${n.y}px)`, borderRadius: getComputedStyle(on).borderRadius });
      if (last && !still()) {
        const flat = Math.abs(n.x - last.x) > Math.abs(n.y - last.y), far = Math.min(1, Math.hypot(n.x - last.x, n.y - last.y) / 220);
        const at = (p, sx, sy) => `translate(${p.x}px, ${p.y}px) scale(${sx}, ${sy})`, mid = { x: (last.x * .45 + n.x * .55), y: (last.y * .45 + n.y * .55) };
        g.style.transformOrigin = "center"; g.classList.add("lift");
        const a = g.animate([{ transform: at(last, last.w / n.w, last.h / n.h) }, { transform: flat ? at(mid, 1.08 + far * .22, .92) : at(mid, .97, 1.12 + far * .5), offset: .3 }, { transform: at(n, 1, 1) }], { duration: 460, easing: SOFT });
        a.onfinish = a.oncancel = () => g.classList.remove("lift");
      }
      last = n;
    };
    new MutationObserver(place).observe(group, { attributes: true, subtree: true, attributeFilter: ["class"] });
    new ResizeObserver(place).observe(group); place();
  }
  gel(document.querySelector("nav"), "a"); gel(document.querySelector("#theme"), "button"); gel(document.querySelector(".tabs"), "button");

  // The panel grows out of the thing that opened it, and goes back there.
  let source = null, sourceRect = null, closing = null;
  const drawer = document.querySelector("#drawer"), panel = document.querySelector("#drawer-panel");
  const fromSource = () => {
    const p = panel.getBoundingClientRect(), s = sourceRect || { left: p.right - 60, top: p.top, width: 40, height: 40 };
    return { transformOrigin: "0 0", transform: `translate(${s.left - p.left}px, ${s.top - p.top}px) scale(${Math.max(.06, s.width / p.width)}, ${Math.max(.05, s.height / p.height)})` };
  };
  const inner = () => [...panel.children];
  const open = openDrawer;
  openDrawer = (id, want) => {
    closing?.cancel(); closing = null;
    const was = !drawer.classList.contains("hidden"), done = open(id, want);
    if (!was) {
      if (still()) go(panel, [{ opacity: 0 }, { opacity: 1 }], 120);
      else {
        panel.style.transition = "none";
        panel.classList.toggle("wide", want === "monitor");
        panel.animate([{ ...fromSource(), opacity: .5 }, { opacity: 1, offset: .25 }, { transformOrigin: "0 0", transform: "none", opacity: 1 }], { duration: 560, easing: spring(.16) });
        inner().forEach((c) => c.animate([{ opacity: 0 }, { opacity: 0, offset: .35 }, { opacity: 1 }], { duration: 420, easing: "ease-out" }));
        drawer.animate([{ backgroundColor: "transparent" }, {}], { duration: 300 });
      }
    }
    return done;
  };
  const shut = document.querySelector("#d-close");
  shut.addEventListener("click", (e) => {
    if (closing === "go" || still()) { closing = null; return; }
    e.stopImmediatePropagation(); if (closing) return;
    inner().forEach((c) => c.animate([{ opacity: 1 }, { opacity: 0 }], { duration: 110, fill: "forwards" }).finished.then((a) => setTimeout(() => a.cancel(), 260)));
    drawer.animate([{}, { backgroundColor: "transparent" }], { duration: 260, fill: "forwards" }).finished.then((a) => setTimeout(() => a.cancel(), 20));
    closing = panel.animate([{ transformOrigin: "0 0", transform: "none", opacity: 1 }, { opacity: 1, offset: .7 }, { ...fromSource(), opacity: 0 }], { duration: 270, easing: "cubic-bezier(.5,0,.75,.4)" });
    closing.onfinish = () => { closing = "go"; shut.click(); };
  }, true);

  // Dialogs and the toast come forward out of the glass; they don't just switch on.
  const come = (host, box, frames) => new MutationObserver((list) => { if (!host.classList.contains("hidden") && list.some((m) => /\bhidden\b/.test(m.oldValue || ""))) go(box, frames, 480, spring(.22)); }).observe(host, { attributes: true, attributeFilter: ["class"], attributeOldValue: true });
  const ask = document.querySelector("#ask"), toast = document.querySelector("#toast"), wizard = document.querySelector("#wizard");
  come(ask, ask.firstElementChild, [{ scale: .8, opacity: 0 }, { opacity: 1, offset: .3 }, { scale: 1, opacity: 1 }]);
  come(wizard, wizard.firstElementChild, [{ scale: .9, opacity: 0 }, { opacity: 1, offset: .3 }, { scale: 1, opacity: 1 }]);
  come(toast, toast, [{ translate: "0 34px", scale: ".7 .8", opacity: 0 }, { opacity: 1, offset: .3 }, { translate: "0 0", scale: 1, opacity: 1 }]);

  // Loading: the model's picture travels from the list into the bar.
  let flight = null;
  document.addEventListener("click", (e) => {
    const b = e.target.closest?.('[data-act="load"]:not(.wont)'), pic = b?.closest(".tile, .mc, .fr, .it, .mid, .one, .pane")?.querySelector(".art, .fly"); if (!pic || still()) return;
    const r = pic.getBoundingClientRect(), copy = pic.cloneNode(true), m = document.querySelector("main").getBoundingClientRect();
    Object.assign(copy.style, { position: "fixed", left: r.left + "px", top: r.top + "px", width: r.width + "px", height: r.height + "px", margin: 0, zIndex: 40, borderRadius: "14px", pointerEvents: "none", boxShadow: "0 20px 50px -12px rgba(0,0,0,.45)" });
    document.body.append(copy);
    const slot = document.querySelector(".dock:not(.hidden) .pic")?.getBoundingClientRect() || { left: m.left + m.width / 2 - 320, top: innerHeight - 78, width: 46, height: 46 };
    const end = `translate(${slot.left + slot.width / 2 - r.left - r.width / 2}px, ${slot.top + slot.height / 2 - r.top - r.height / 2}px)`, dx = (slot.left - r.left) * .5, dy = Math.min(slot.top - r.top, 60) * .16 - 26;
    flight = copy.animate([{ transform: "none", borderRadius: "18px" }, { transform: `translate(${dx}px, ${dy}px) scale(.62)`, borderRadius: "40px", offset: .45, easing: "cubic-bezier(.5,0,.6,1)" }, { transform: `${end} scale(${slot.width / r.width}, ${slot.height / r.height})`, borderRadius: "50%", opacity: 1 }], { duration: 620, easing: "cubic-bezier(.3,.1,.4,1)" });
    flight.onfinish = () => { copy.remove(); flight = null; const d = document.querySelector(".dock"); if (d) d.animate([{ scale: 1 }, { scale: "1.035 1.09" }, { scale: 1 }], { duration: 620, easing: LIVELY }); };
  });

  // Glass recedes when the window loses focus, and its shadow deepens while content is beneath it.
  addEventListener("blur", () => root.classList.add("away")); addEventListener("focus", () => root.classList.remove("away"));
  const views = [...document.querySelectorAll(".view")], edge = () => { const v = views.find((x) => !x.classList.contains("hidden")); if (!v) return; root.classList.toggle("under", v.scrollTop > 6); root.classList.toggle("under2", v.scrollHeight - v.clientHeight - v.scrollTop > 60); };
  views.forEach((v) => v.addEventListener("scroll", edge, { passive: true })); addEventListener("resize", edge); setInterval(edge, 1500);
  addEventListener("hashchange", () => { edge(); const v = views.find((x) => !x.classList.contains("hidden")); if (v) go(v, [{ opacity: 0, translate: "0 8px" }, { opacity: 1, translate: "0 0" }], 260); });

  return {
    grow: (el) => go(el, [{ opacity: 0, scale: .3 }, { opacity: 1, offset: .25 }, { opacity: 1, scale: 1 }], 420, spring(.22)),
    settle(els, before, first) {
      els.forEach((el, i) => {
        const o = before.get(el.dataset.key), n = el.getBoundingClientRect();
        if (first) go(el, [{ opacity: 0, translate: "0 16px", scale: .97 }, { opacity: 1, translate: "0 0", scale: 1 }], 520, SOFT, { delay: still() ? 0 : Math.min(i, 9) * 28, fill: "backwards" });
        else if (o && (Math.abs(o.left - n.left) > 1 || Math.abs(o.top - n.top) > 1) && !still()) el.animate([{ translate: `${o.left - n.left}px ${o.top - n.top}px` }, { translate: "0 0" }], { duration: 560, easing: SOFT });
      });
    },
    appear: (el) => go(el, [{ opacity: 0, scale: ".72 .6", translate: "0 26px" }, { opacity: 1, offset: .3 }, { opacity: 1, scale: 1, translate: "0 0" }], 640, LIVELY),
    // From the ring outwards, like a drop spreading; the words follow the edge.
    unroll(el) {
      if (still()) return go(el, [{ opacity: 0 }, { opacity: 1 }], 120);
      const r = el.offsetHeight / 2, side = Math.max(0, el.offsetWidth - el.offsetHeight);
      el.animate([{ clipPath: `inset(0 ${side}px 0 0 round ${r}px)`, translate: "0 40px", scale: ".8", opacity: 0 }, { clipPath: `inset(0 ${side}px 0 0 round ${r}px)`, translate: "0 0", scale: "1", opacity: 1, offset: .3 }, { clipPath: `inset(0 0 0 0 round ${r}px)`, translate: "0 0", scale: "1", opacity: 1 }], { duration: 680, easing: "cubic-bezier(.3,.9,.3,1)" });
      [...el.children].filter((c) => !c.matches(".pic, .deck")).forEach((c, i) => c.animate([{ opacity: 0, translate: "-14px 0" }, { opacity: 1, translate: "0 0" }], { duration: 300, delay: 220 + i * 35, easing: "ease-out", fill: "backwards" }));
    },
    roll(el, done) {
      if (still()) { go(el, [{ opacity: 1 }, { opacity: 0 }], 120).onfinish = done; return; }
      const r = el.offsetHeight / 2, side = Math.max(0, el.offsetWidth - el.offsetHeight);
      el.animate([{ clipPath: `inset(0 0 0 0 round ${r}px)`, opacity: 1 }, { clipPath: `inset(0 ${side}px 0 0 round ${r}px)`, opacity: 1, offset: .7, translate: "0 0" }, { clipPath: `inset(0 ${side}px 0 0 round ${r}px)`, opacity: 0, translate: "0 30px" }], { duration: 300, easing: "cubic-bezier(.5,0,.7,.5)" }).onfinish = done;
    },
    leave: (el, done) => { go(el, [{ opacity: 1, scale: 1 }, { opacity: 0, scale: ".8 .7", translate: "0 20px" }], 240, "cubic-bezier(.5,0,.8,.4)").onfinish = done; },
    swap: (amb, old) => { const a = go(amb, [{ opacity: 0 }, {}], 900, "ease-in-out"); a.onfinish = () => old.forEach((o) => o.remove()); },
    pulse: (el) => { const r = el.getBoundingClientRect(); el.style.setProperty("--mx", "36px"); el.style.setProperty("--my", r.height / 2 + "px"); el.style.setProperty("--lit", "1"); setTimeout(() => el.style.removeProperty("--lit"), 420); if (!still()) el.animate([{ scale: 1 }, { scale: "1.02 1.05" }, { scale: 1 }], { duration: 560, easing: LIVELY }); },
  };
})();
window.LMMotion = LMMotion;
