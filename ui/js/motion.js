"use strict";
// How things move, after Apple's description of Liquid Glass: a pressed control swells and lights up, one shape
// carries the selection, panels grow out of what opened them, and nothing moves while the app is idle.
// Part of the built-in UI: index.html loads these files in order and they share one global scope.
//
// Only transform, opacity and clip-path are animated, everything can be interrupted, and nothing waits for an
// animation: the page works the same without them (reduced motion, an old WebView, the tests).

const Motion = (() => {
  const root = document.documentElement;
  const calm = window.matchMedia?.("(prefers-reduced-motion: reduce)");
  const able = typeof Element.prototype.animate === "function" && !!calm;
  const still = () => !able || calm.matches;

  // A damped spring as a CSS easing. bounce 0 doesn't overshoot, .3 is lively.
  function spring(bounce) {
    if (!able || !CSS.supports("transition-timing-function", "linear(0, 1)")) return "cubic-bezier(.2,.9,.3,1.1)";
    const damp = 1 - bounce, speed = 11, wave = speed * Math.sqrt(Math.max(1e-6, 1 - damp * damp));
    const at = (t) => 1 - Math.exp(-damp * speed * t) * (Math.cos(wave * t) + (damp * speed / wave) * Math.sin(wave * t));
    return `linear(${Array.from({ length: 41 }, (_, i) => (i === 40 ? 1 : at(i / 40)).toFixed(4)).join(",")})`;
  }
  const SOFT = spring(0.12), LIVELY = spring(0.36);

  // ---- Press and light

  // What was pressed last, for panels to grow from. A key press counts with the focused control.
  let source = null;
  let held = null;
  const LARGE = ".sidebar, .sheet, .runbar";
  function point(glass, e) {
    const r = glass.getBoundingClientRect();
    glass.style.setProperty("--mx", e.clientX - r.left + "px");
    glass.style.setProperty("--my", e.clientY - r.top + "px");
    return r;
  }
  function press(e) {
    const b = e.target.closest?.("button, a.btn, .search");
    source = b?.getBoundingClientRect() || null;
    if (!b || b.disabled || still() || b.closest("nav, .seg, .tabs")) return;
    const glass = b.closest(".glass");
    const el = glass && !glass.matches(LARGE) ? glass : b;
    // The bar's own row is too wide to swell.
    if (!b.matches(".line")) held = { el, move: el.animate([{ scale: 1 }, { scale: el === glass ? "1.09 1.07" : ".95" }], { duration: 260, easing: LIVELY, fill: "forwards" }) };
    for (const g of document.querySelectorAll(".glass")) {
      const r = point(g, e);
      const far = Math.hypot(Math.max(r.left - e.clientX, 0, e.clientX - r.right), Math.max(r.top - e.clientY, 0, e.clientY - r.bottom));
      if (far < 150 && !g.matches(".sheet")) g.style.setProperty("--lit", (1 - far / 150).toFixed(2));
    }
  }
  function release() {
    document.querySelectorAll(".glass").forEach((g) => g.style.removeProperty("--lit"));
    if (!held) return;
    const { el, move } = held;
    held = null;
    const from = getComputedStyle(el).scale;
    move.cancel();
    el.animate([{ scale: from === "none" ? 1 : from }, { scale: 1 }], { duration: 520, easing: LIVELY });
  }

  // With a mouse the glow stays faint, and the rims turn a little as the light follows the pointer.
  let frame = 0;
  let lit = null;
  function follow(e) {
    if (frame || still()) return;
    frame = requestAnimationFrame(() => {
      frame = 0;
      root.style.setProperty("--ang", (128 + (e.clientX / innerWidth - 0.5) * 50 + (e.clientY / innerHeight - 0.5) * 24).toFixed(0) + "deg");
      const glass = e.target.closest?.(".glass:not(.sheet):not(.sidebar)") || null;
      if (held) return;
      if (lit && lit !== glass) lit.style.removeProperty("--lit");
      lit = glass;
      if (glass) { point(glass, e); glass.style.setProperty("--lit", ".3"); }
    });
  }

  // ---- The selection

  // One shape slides between the items of a group, stretching on the way like a drop. It is glass only while it moves.
  function gel(group, item) {
    const drop = document.createElement("i");
    drop.className = "gel";
    drop.setAttribute("aria-hidden", "true");
    group.classList.add("gelled");
    group.prepend(drop);
    let last = null;
    const place = () => {
      if (drop.parentElement !== group) group.prepend(drop);
      const on = group.querySelector(item + ".on");
      if (!on?.offsetWidth) { drop.style.opacity = 0; last = null; return; }
      const to = { x: on.offsetLeft, y: on.offsetTop, w: on.offsetWidth, h: on.offsetHeight };
      if (last && ["x", "y", "w", "h"].every((k) => last[k] === to[k])) return;
      Object.assign(drop.style, { opacity: 1, width: to.w + "px", height: to.h + "px", transform: `translate(${to.x}px, ${to.y}px)`, borderRadius: getComputedStyle(on).borderRadius });
      if (last && !still()) {
        const flat = Math.abs(to.x - last.x) > Math.abs(to.y - last.y);
        const far = Math.min(1, Math.hypot(to.x - last.x, to.y - last.y) / 220);
        const at = (p, sx, sy) => `translate(${p.x}px, ${p.y}px) scale(${sx}, ${sy})`;
        const between = { x: last.x * 0.45 + to.x * 0.55, y: last.y * 0.45 + to.y * 0.55 };
        drop.classList.add("lift");
        const move = drop.animate([
          { transform: at(last, last.w / to.w, last.h / to.h) },
          { transform: flat ? at(between, 1.08 + far * 0.22, 0.92) : at(between, 0.97, 1.12 + far * 0.5), offset: 0.3 },
          { transform: at(to, 1, 1) },
        ], { duration: 460, easing: SOFT });
        move.onfinish = move.oncancel = () => drop.classList.remove("lift");
      }
      last = to;
    };
    new MutationObserver(place).observe(group, { attributes: true, subtree: true, childList: true, attributeFilter: ["class"] });
    new ResizeObserver(place).observe(group);
    place();
  }

  // ---- Layers

  const leaving = new Map();
  const box = (layer) => layer.firstElementChild;
  // The shape of the panel when it still is the control that opened it.
  function atSource(panel, from) {
    const p = panel.getBoundingClientRect();
    const s = from || { left: p.right - 60, top: p.top, width: 40, height: 40 };
    return { transformOrigin: "0 0", transform: `translate(${s.left - p.left}px, ${s.top - p.top}px) scale(${Math.max(0.06, s.width / p.width)}, ${Math.max(0.05, s.height / p.height)})` };
  }

  // Called when a dialog was shown.
  function enter(layer) {
    stay(layer);
    if (still()) return;
    const panel = box(layer);
    if (!layer.matches(".drawer")) {
      panel.animate([{ scale: 0.88, opacity: 0 }, { opacity: 1, offset: 0.3 }, { scale: 1, opacity: 1 }], { duration: 460, easing: spring(0.2) });
      return;
    }
    layer.source = source;
    panel.animate([{ ...atSource(panel, source), opacity: 0.5 }, { opacity: 1, offset: 0.25 }, { transformOrigin: "0 0", transform: "none", opacity: 1 }], { duration: 560, easing: spring(0.16) });
    for (const part of panel.children) part.animate([{ opacity: 0 }, { opacity: 0, offset: 0.35 }, { opacity: 1 }], { duration: 420, easing: "ease-out" });
    layer.animate([{ backgroundColor: "transparent" }, {}], { duration: 300 });
  }
  function stay(layer) {
    const moves = leaving.get(layer);
    if (!moves) return;
    leaving.delete(layer);
    moves.forEach((m) => m.cancel());
    layer.removeAttribute("inert");
  }
  // Hides a dialog. It is out of use at once and only fades where it can.
  function leave(layer) {
    if (still() || layer.classList.contains("hidden") || leaving.has(layer)) { layer.classList.add("hidden"); return; }
    layer.setAttribute("inert", "");
    const panel = box(layer), moves = [];
    const go = (el, frames, duration) => { const m = el.animate(frames, { duration, easing: "cubic-bezier(.5,0,.75,.4)", fill: "forwards" }); moves.push(m); return m; };
    go(layer, [{}, { backgroundColor: "transparent" }], 220);
    let last;
    if (layer.matches(".drawer")) {
      for (const part of panel.children) go(part, [{ opacity: 1 }, { opacity: 0 }], 110);
      last = go(panel, [{ transformOrigin: "0 0", transform: "none", opacity: 1 }, { opacity: 1, offset: 0.7 }, { ...atSource(panel, layer.source), opacity: 0 }], 250);
    } else last = go(panel, [{ scale: 1, opacity: 1 }, { scale: 0.94, opacity: 0 }], 170);
    leaving.set(layer, moves);
    // The timer covers a busy or hidden window, where the end of an animation may come late.
    const gone = () => { if (leaving.get(layer) !== moves) return; layer.classList.add("hidden"); stay(layer); };
    last.onfinish = gone;
    setTimeout(gone, 400);
  }

  // ---- The models page and the run bar

  // Slides what moved after a redraw. A card that became the big one grows into it.
  function settle(host, before) {
    if (still() || !before) return;
    for (const el of host.querySelectorAll("[data-key]")) {
      const old = before.get(el.dataset.key) || before.get("model " + el.dataset.model);
      if (!old) continue;
      const now = el.getBoundingClientRect();
      if (!old.width || Math.abs(old.left - now.left) + Math.abs(old.top - now.top) + Math.abs(old.width - now.width) < 2) continue;
      if (Math.max(now.top, old.top) > innerHeight + 200 || Math.min(now.bottom, old.bottom) < -200) continue;
      const grown = Math.abs(old.width - now.width) > 40;
      el.animate(grown
        ? [{ transformOrigin: "0 0", transform: `translate(${old.left - now.left}px, ${old.top - now.top}px) scale(${old.width / now.width}, ${old.height / now.height})`, opacity: 0.4 }, { opacity: 1, offset: 0.3 }, { transformOrigin: "0 0", transform: "none", opacity: 1 }]
        : [{ translate: `${old.left - now.left}px ${old.top - now.top}px` }, { translate: "0 0" }], { duration: 560, easing: SOFT });
    }
  }
  function measure(host) {
    if (still()) return null;
    const spots = new Map();
    for (const el of host.querySelectorAll("[data-key]")) {
      const r = el.getBoundingClientRect();
      spots.set(el.dataset.key, r);
      if (!spots.has("model " + el.dataset.model)) spots.set("model " + el.dataset.model, r);
    }
    return spots;
  }

  // The bar spreads out from its ring like a drop, and gathers into it again.
  const ringOnly = (el) => `inset(0 ${Math.max(0, el.offsetWidth - el.offsetHeight)}px 0 0 round ${el.offsetHeight / 2}px)`;
  function unroll(el) {
    el.classList.remove("hidden");
    el.rolling?.cancel();
    el.rolling = null;
    if (still()) return;
    const whole = `inset(0 0 0 0 round ${el.offsetHeight / 2}px)`;
    el.animate([
      { clipPath: ringOnly(el), translate: "0 40px", scale: "0.8", opacity: 0 },
      { clipPath: ringOnly(el), translate: "0 0", scale: "1", opacity: 1, offset: 0.3 },
      { clipPath: whole, translate: "0 0", scale: "1", opacity: 1 },
    ], { duration: 680, easing: "cubic-bezier(.3,.9,.3,1)" });
  }
  function roll(el) {
    if (el.classList.contains("hidden") || el.rolling) return;
    if (still()) { el.classList.add("hidden"); return; }
    const whole = `inset(0 0 0 0 round ${el.offsetHeight / 2}px)`;
    el.rolling = el.animate([
      { clipPath: whole, opacity: 1 },
      { clipPath: ringOnly(el), opacity: 1, translate: "0 0", offset: 0.7 },
      { clipPath: ringOnly(el), opacity: 0, translate: "0 30px" },
    ], { duration: 300, easing: "cubic-bezier(.5,0,.7,.5)" });
    const move = el.rolling;
    const gone = () => { if (el.rolling !== move) return; el.rolling = null; el.classList.add("hidden"); };
    move.onfinish = gone;
    setTimeout(gone, 450);
  }
  function pulse(el) {
    if (!still()) el.animate([{ scale: 1 }, { scale: "1.02 1.05" }, { scale: 1 }], { duration: 560, easing: LIVELY });
  }
  const show = (el) => { if (!still()) el.animate([{ opacity: 0, translate: "0 8px" }, { opacity: 1, translate: "0 0" }], { duration: 260, easing: "ease-out" }); };
  const pop = (el) => { if (!still()) el.animate([{ translate: "0 30px", scale: ".8", opacity: 0 }, { opacity: 1, offset: 0.3 }, { translate: "0 0", scale: 1, opacity: 1 }], { duration: 480, easing: spring(0.22) }); };

  // ---- Bending what is behind the edge

  // Only Chromium (Chrome, and WebView2 on Windows) applies an SVG displacement map to what is behind an
  // element. WebKit draws the same glass without the bend. The bend is part of .glass through --refract.
  const bends = !!navigator.userAgentData && able;
  const shapes = new WeakMap();
  let serial = 0;
  function refract(el) {
    const w = Math.round(el.offsetWidth), h = Math.round(el.offsetHeight);
    if (!bends || !w || !h || shapes.get(el)?.size === `${w}x${h}`) return;
    const r = Math.min(parseFloat(getComputedStyle(el).borderTopLeftRadius) || 0, h / 2, w / 2), rim = Math.min(22, h / 3), inner = rim / 1.6;
    // Red shifts sideways, blue up and down; the middle is neutral, so only the rim bends.
    const map = `<svg xmlns="http://www.w3.org/2000/svg" width="${w}" height="${h}"><defs><linearGradient id="x"><stop stop-color="#f00"/><stop offset="1" stop-color="#000"/></linearGradient><linearGradient id="y" x1="0" x2="0" y1="0" y2="1"><stop stop-color="#00f"/><stop offset="1" stop-color="#000"/></linearGradient><filter id="s"><feGaussianBlur stdDeviation="${rim / 2.6}"/></filter></defs><rect width="100%" height="100%" fill="#000"/><rect width="100%" height="100%" rx="${r}" fill="url(#x)"/><rect width="100%" height="100%" rx="${r}" fill="url(#y)" style="mix-blend-mode:screen"/><rect x="${inner}" y="${inner}" width="${w - inner * 2}" height="${h - inner * 2}" rx="${Math.max(2, r - inner)}" fill="#800080" filter="url(#s)"/></svg>`;
    if (!$("#refraction")) document.body.insertAdjacentHTML("beforeend", '<svg id="refraction" width="0" height="0" style="position:absolute" color-interpolation-filters="sRGB" aria-hidden="true"></svg>');
    const id = `bend-${++serial}`;
    $("#refraction").insertAdjacentHTML("beforeend", `<filter id="${id}" x="0" y="0" width="${w}" height="${h}" filterUnits="userSpaceOnUse" primitiveUnits="userSpaceOnUse"><feImage href="data:image/svg+xml,${encodeURIComponent(map)}" x="0" y="0" width="${w}" height="${h}" result="m"/><feDisplacementMap in="SourceGraphic" in2="m" scale="46" xChannelSelector="R" yChannelSelector="B"/></filter>`);
    el.style.setProperty("--refract", `url(#${id})`);
    const old = shapes.get(el)?.id;
    if (old) document.getElementById(old)?.remove();
    shapes.set(el, { id, size: `${w}x${h}` });
  }

  function start() {
    readDisplay();
    if (!able) return;
    addEventListener("pointerdown", press, true);
    for (const e of ["pointerup", "pointercancel", "blur"]) addEventListener(e, release, true);
    addEventListener("pointermove", follow, { passive: true });
    addEventListener("keydown", (e) => { if (e.key === "Enter" || e.key === " ") source = document.activeElement?.getBoundingClientRect() || null; }, true);
    gel($("nav"), "a");
    gel($("#theme"), "button");
    gel($(".tabs"), "button");
    if (bends) {
      const watch = new ResizeObserver((list) => list.forEach((x) => { if (!x.target.matches(".up")) refract(x.target); }));
      document.querySelectorAll(".topbar .glass, .runbar").forEach((el) => watch.observe(el));
    }
    // Glass steps back when the window isn't in front, and its shadow deepens over content.
    addEventListener("blur", () => root.classList.add("away"));
    addEventListener("focus", () => { root.classList.remove("away"); readDisplay(); });
    document.querySelectorAll(".view").forEach((v) => v.addEventListener("scroll", edges, { passive: true }));
    addEventListener("resize", edges);
  }
  function edges() {
    const v = $(".view:not(.hidden)");
    if (!v) return;
    root.classList.toggle("under", v.scrollTop > 6);
    root.classList.toggle("under-bar", v.scrollHeight - v.clientHeight - v.scrollTop > 60);
  }
  // The macOS setting "reduce transparency", which WebKit doesn't tell the page. Asked again whenever the
  // window comes to the front, because that is when it can have changed.
  async function readDisplay() {
    const reduce = await window.__TAURI__?.core?.invoke?.("desktop_reduce_transparency")?.catch?.(() => null);
    if (typeof reduce === "boolean") root.classList.toggle("solid", reduce);
  }

  return { start, enter, leave, stay, settle, measure, unroll, roll, pulse, show, pop, edges };
})();
