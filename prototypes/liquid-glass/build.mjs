// Builds the prototypes into prototypes/liquid-glass/dist: the real ui/ with one style on top and example data in the page.
//   node prototypes/liquid-glass/build.mjs && python3 -m http.server -d prototypes/liquid-glass/dist 4300
import { cp, mkdir, readFile, readdir, rm, writeFile } from "node:fs/promises";
import path from "node:path";
import { fileURLToPath } from "node:url";

const here = path.dirname(fileURLToPath(import.meta.url)), ui = path.resolve(here, "../../ui"), out = path.join(here, "dist");
await rm(out, { recursive: true, force: true });
await mkdir(path.join(out, "js"), { recursive: true });
await cp(path.join(ui, "logo.png"), path.join(out, "logo.png"));
const css = await readFile(path.join(ui, "style.css"), "utf8");
await writeFile(path.join(out, "style.css"), css);
// The app's .bar rule also hits the SVG bars of the speed chart and squashes them to 8px; the prototypes show them right.
await writeFile(path.join(out, "style-fixed.css"), css.replace("\n.bar {", "\n:where(div).bar {"));
for (const f of await readdir(path.join(ui, "js"))) await writeFile(path.join(out, "js", f), (await readFile(path.join(ui, "js", f), "utf8")).replaceAll('"/logo.png"', '"logo.png"'));
for (const f of ["index.html", "common.css", "b.css", "cards.css", "boards.css", "mock.js", "common.js", "cards.js", "boards.js", "motion.js"]) await cp(path.join(here, f), path.join(out, f));

const page = (await readFile(path.join(ui, "index.html"), "utf8")).replaceAll(/(href|src)="\/(?!\/)/g, '$1="').replace("<head>", '<head><script src="mock.js"></script>');
for (const v of ["desk", "split", "player", "cells", "type", "family", "now"]) {
  let html = page;
  if (v !== "now") html = html.replace("<html ", `<html data-proto="b" data-card="${v}"${v === "desk" || v === "player" ? ' class="barred"' : ""} `).replace("style.css", "style-fixed.css").replace("</head>", `<link rel="stylesheet" href="common.css"><link rel="stylesheet" href="b.css"><link rel="stylesheet" href="cards.css"><link rel="stylesheet" href="boards.css"></head>`);
  html = html.replace("</body>", `${v === "now" ? "" : '<script src="boards.js"></script><script src="cards.js"></script>'}<script src="common.js"></script>${v === "now" ? "" : '<script src="motion.js"></script>'}</body>`);
  await writeFile(path.join(out, v + ".html"), html);
}
