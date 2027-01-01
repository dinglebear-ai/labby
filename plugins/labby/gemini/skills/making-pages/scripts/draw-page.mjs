#!/usr/bin/env node
// Draws an A2UI page as a picture and says what is plainly wrong with it. No browser needed.
//   npm install && node draw-page.mjs page.a2ui.json out.png
//   node draw-page.mjs --logos [part of a name]     lists the app logos there are
// Writes out.png (1180 px) and out-phone.png (420 px), then one line for each fault. Exits with 1 when the page can't be drawn.
import fs from "node:fs";
import { createRequire } from "node:module";
import { Resvg } from "@resvg/resvg-js";
import satori from "satori";

const need = createRequire(import.meta.url);
const catalog = JSON.parse(fs.readFileSync(new URL("../references/catalog.json", import.meta.url), "utf8"));
const logos = JSON.parse(fs.readFileSync(new URL("../references/logos.json", import.meta.url), "utf8"));
const [file, out] = process.argv.slice(2);
if (file === "--logos") {
  console.log(Object.keys(logos).filter((name) => name.includes(out ?? "")).join(" "));
  process.exit(0);
}
if (!file || !out) stop("usage: node draw-page.mjs page.a2ui.json out.png");

function stop(message) {
  console.error(message);
  process.exit(1);
}

// Labby's dark colors.
const C = { page: "#07131c", card: "#102330", edge: "#1d3d4e", control: "#73a5c1b3", strong: "#e6f4fb", body: "#d5e7f2", muted: "#a9c6d8", faint: "#a9c6d8b8", grid: "#1d3d4e8c", track: "#e6f4fb14" };
const TONE = {
  neutral: { fill: "#a9c6d86e", text: C.muted, tint: "#17364b9e" },
  info: { fill: "#29b6f6", text: "#67cbfa", tint: "#29b6f621" },
  success: { fill: "#7dd3c7", text: "#7dd3c7", tint: "#7dd3c721" },
  warning: { fill: "#c6a36b", text: "#c6a36b", tint: "#c6a36b24" },
  error: { fill: "#c78490", text: "#e2a0ae", tint: "#c7849024" },
  accent: { fill: "#f9a8c4", text: "#f9a8c4", tint: "#f9a8c41f" },
};
// The app's own icon names, where Lucide's differ.
const ICONS = { computer: "monitor", "triangle-warning": "triangle-alert", sparkle: "sparkles", "circle-xmark": "circle-x", "circle-check-fill": "circle-check", "circle-xmark-fill": "circle-x", "box-archive": "archive", magnifier: "search", gear: "settings" };

const messages = [JSON.parse(fs.readFileSync(file, "utf8"))].flat();
const surface = messages.find((message) => message.createSurface)?.createSurface ?? stop("There is no createSurface in the file.");
for (const { updateComponents, updateDataModel } of messages) {
  if (updateComponents) for (const one of updateComponents.components) surface.components = [...surface.components.filter(({ id }) => id !== one.id), one];
  if (updateDataModel?.path === "/" || (updateDataModel && !updateDataModel.path)) surface.dataModel = updateDataModel.value;
}
const byId = new Map(surface.components.map((one) => [one.id, one]));
const faults = new Set();
const steps = new Map();
const bound = new Map();
const plain = new Set();

const at = (path, scope) => path.split("/").filter(Boolean).reduce((value, key) => value?.[key], path.startsWith("/") ? surface.dataModel : scope);
function value(given, scope, where) {
  if (!given || typeof given !== "object" || !("@path" in given)) return given;
  const found = at(given["@path"], scope);
  // A row may leave out what is optional, but not every row.
  const path = `${where}: the data has nothing at "${given["@path"]}".`;
  bound.set(path, bound.get(path) || found !== undefined);
  return found;
}

// Bright blue takes the eye from the finding, so what is drawn has Labby's deep blue.
const area = (tone) => (TONE[tone] && tone !== "info" ? TONE[tone].fill : "#1c7fac");
/** AREA again for a neighbour in the same tone: the second and third are quieter. */
const shade = (tone, turn) => `${area(tone).slice(0, 7)}${["", "b8", "80", "5c"][Math.min(turn, 3)] || (tone === "neutral" ? "6e" : "")}`;
/** How wide the amounts at the right are: as the longest, from LEAST to 150. */
const amounts = (rows, least) => Math.min(150, Math.max(least, ...rows.map(({ text }) => String(text ?? "").length * 7.4 + 8)));
const box = (style, ...children) => ({ type: "div", props: { style: { display: "flex", boxSizing: "border-box", ...style }, children: children.flat(2).filter((child) => child !== null && child !== undefined && child !== false) } });
/** TEXT with room for LINES lines; more is a fault. */
const words = (text, size, color, { lines = 9, ...style } = {}) => ({ ...box({ fontSize: size, color, lineHeight: 1.45, ...style }, String(text ?? "")), key: `text|${lines}|${size * (style.lineHeight ?? 1.45)}|${text}` });
function icon(name, size, color) {
  try {
    const svg = fs.readFileSync(need.resolve(`lucide-static/icons/${ICONS[name] ?? name}.svg`), "utf8").replaceAll("currentColor", color);
    return { type: "img", props: { src: `data:image/svg+xml;base64,${Buffer.from(svg).toString("base64")}`, width: size, height: size, style: { flexShrink: 0 } } };
  } catch {
    faults.add(`There is no icon "${name}".`);
    return null;
  }
}

/** What stands before a row's name: the app's own LOGO, or an ICON. */
function mark({ icon: name, logo }, size, color = C.muted) {
  if (logo && logos[logo]) return { type: "img", props: { src: logos[logo], width: size + 2, height: size + 2, style: { flexShrink: 0, objectFit: "contain" } } };
  if (logo) plain.add(logo);
  return logo ? icon("box", size, color) : name ? icon(name, size, color) : null;
}
/** A row's name with its mark. When one of ROWS has a mark, every name starts at the same place. */
const named = (row, rows, size, text) => (rows.some(({ icon: name, logo }) => name || logo) ? box({ alignItems: "center", gap: 9 }, box({ width: size + 2, flexShrink: 0 }, mark(row, size)), text) : text);

function draw(id, scope, wide, inside = []) {
  const part = byId.get(id) ?? stop(`There is no component "${id}".`);
  if (inside.includes(id)) stop(`"${id}" is inside itself.`);
  const known = catalog.components[part.component] ?? stop(`"${id}": there is no component ${part.component}. Use one of: ${Object.keys(catalog.components).join(", ")}.`);
  const p = {};
  for (const [name, given] of Object.entries(part)) {
    if (name === "id" || name === "component") continue;
    if (!known.properties[name]) stop(`"${id}": ${part.component} has no "${name}". It takes: ${Object.keys(known.properties).join(", ")}.`);
    p[name] = name === "children" || name === "action" ? given : value(given, scope, `"${id}"`);
  }
  for (const name of known.required ?? []) if (p[name] === undefined) stop(`"${id}": ${part.component} needs "${name}".`);
  const kids = () => {
    if (Array.isArray(part.children)) return part.children.map((child) => draw(child, scope, wide, [...inside, id]));
    if (!part.children) return [];
    const list = at(part.children.path, scope);
    if (!Array.isArray(list)) stop(`"${id}": the data has no list at "${part.children.path}".`);
    return list.map((item) => draw(part.children.componentId, item, wide, [...inside, id]));
  };
  const tone = TONE[p.tone] ?? TONE.neutral;
  const step = (gap, other) => (gap === undefined ? other : Number(gap) * 4);
  switch (part.component) {
    case "Stack":
      return box({ flexDirection: "column", width: "100%", gap: step(p.gap, 0) }, kids());
    case "Row":
      return box({ alignItems: "center", gap: step(p.gap, 8), flexWrap: p.wrap ? "wrap" : "nowrap", justifyContent: { between: "space-between", end: "flex-end", center: "center" }[p.justify] ?? "flex-start" }, kids());
    case "Grid":
      return box({ flexDirection: wide ? "row" : "column", width: "100%", gap: wide ? step(p.gap, 8) : 0 }, kids().map((child, index) => box({ flexGrow: wide ? (p.split?.[index] ?? 1) : 0, flexShrink: wide ? 1 : 0, flexBasis: wide ? 0 : "auto", flexDirection: "column" }, child)));
    case "PageHeader":
      return box({ alignItems: "center", justifyContent: "space-between", gap: 12, padding: "4px 8px 6px", width: "100%" }, box({ flexDirection: "column", flex: 1 }, words(p.title, 22, C.strong, { fontWeight: 600, lines: 1 }), p.description && words(p.description, 14, C.muted, { lines: 2 })), box({ gap: 8 }, kids()));
    case "Finding":
      return box({ flexDirection: "column", width: "100%", gap: wide ? 22 : 16, padding: wide ? "26px 8px 24px" : "16px 4px 18px" },
        box({ flexDirection: wide ? "row" : "column", alignItems: wide ? "center" : "flex-start", gap: wide ? 24 : 4 },
          words(p.figure, wide ? 88 : 60, tone.text, { fontWeight: 700, letterSpacing: "-0.045em", lineHeight: 1, lines: 1, flexShrink: 0 }),
          box({ flexDirection: "column", flex: wide ? 1 : "none", gap: 4 }, words(p.title, wide ? 25 : 19, C.strong, { fontWeight: 600, letterSpacing: "-0.015em", lineHeight: 1.22, lines: wide ? 2 : 3 }), p.description && words(p.description, 14, C.muted, { lines: wide ? 2 : 4 }))),
        kids());
    case "Card":
      return { ...box({ flexDirection: "column", flexGrow: 1, marginTop: 8, ...(p.plain ? { padding: wide ? "18px 8px 8px" : "16px 4px 8px" } : { padding: wide ? 20 : 16, borderRadius: 12, border: `1px solid ${C.edge}`, background: C.card }) },
        { ...box({ flexDirection: "column", gap: 12, width: "100%" }, p.title && box({ flexDirection: "column" }, box({ alignItems: "center", gap: 8 }, (p.icon || p.logo) && mark(p, 16), words(p.title, 16, C.strong, { fontWeight: 600, letterSpacing: "-0.01em", lines: 2 })), p.description && words(p.description, 13, C.muted, { lines: 3 })), kids()), key: `inside|${id}` }), key: `card|${id}` };
    case "Group":
      return box({ flexDirection: "column", gap: 6, width: "100%" }, box({ alignItems: "center", gap: 8 }, p.icon && icon(p.icon, 15, tone.text), words(p.title, 13, C.strong, { fontWeight: 600, lines: 1 }), p.count !== undefined && words(p.count, 13, C.muted)), kids());
    case "Text":
      return { h1: () => words(p.text, 22, C.strong, { fontWeight: 600, lines: 2 }), h2: () => words(p.text, 16, C.strong, { fontWeight: 600, lines: 2 }), h3: () => words(p.text, 16, C.strong, { fontWeight: 600, lines: 2 }), caption: () => words(p.text, 13, C.muted, { lines: 3 }) }[p.variant]?.() ?? words(p.text, 14, C.body, { lines: 4 });
    case "Badge":
      return box({ alignItems: "center", flexShrink: 0, height: 24, padding: "0 9px", borderRadius: 12, background: tone.tint, gap: 5 }, p.icon && icon(p.icon, 13, tone.text), words(p.label, 13, tone.text, { fontWeight: 500, lines: 1 }));
    case "Button":
      return box({ alignItems: "center", flexShrink: 0, gap: 7, height: 32, padding: "0 12px", borderRadius: 8, ...(p.variant === "primary" ? { background: TONE.info.fill } : { border: `1px solid ${C.control}` }) }, p.icon && icon(p.icon, 15, p.variant === "primary" ? C.page : C.muted), words(p.label, 14, p.variant === "primary" ? C.page : C.strong, { fontWeight: 500, lines: 1 }));
    case "Separator":
      return box({ height: 1, width: "100%", margin: "8px 0", background: C.edge });
    case "Item":
      return box({ alignItems: "center", gap: 12, minHeight: 40, padding: "4px 0", width: "100%" }, (p.icon || p.logo) && mark(p, 18, tone.text), box({ flex: 1, flexDirection: "column" }, words(p.title, 14, C.strong, { fontWeight: 500, lines: 2 }), p.description && words(p.description, 13, C.muted, { lines: wide ? 2 : 5 })), p.figure && box({ flexDirection: "column", alignItems: "flex-end", flexShrink: 0 }, words(p.figure, 20, C.strong, { fontWeight: 600, letterSpacing: "-0.02em", lineHeight: 1.2, lines: 1 }), p.figureNote && words(p.figureNote, 12, C.muted, { lineHeight: 1.3, lines: 1 })), kids());
    case "SegmentStrip":
      return box({ height: 8, width: "100%", gap: 2 }, p.segments.map((one) => box({ flex: one.weight ?? 1, height: 8, borderRadius: 3, background: (TONE[one.tone] ?? TONE.neutral).fill })));
    case "NameBars": {
      const most = p.maximum ?? Math.max(...p.rows.map((row) => row.value), 0);
      if (p.rows.length > 12) faults.add(`"${id}" has ${p.rows.length} bars. Show the 6 to 10 that matter and say how many more there are.`);
      return box({ flexDirection: "column", gap: 9, width: "100%" }, p.rows.map((row) => box({ alignItems: "center", gap: 10 }, box({ width: wide ? 172 : 130, flexShrink: 0 }, named(row, p.rows, 16, words(row.label, 13, C.body, { lines: wide ? 1 : 2 }))), box({ flex: 1, height: 12, borderRadius: 3, background: C.track }, box({ width: `${most ? Math.min(100, (row.value / most) * 100) : 0}%`, height: 12, borderRadius: 3, background: area(row.tone) })), words(row.text ?? row.value, 13, C.strong, { width: amounts(p.rows, 74), flexShrink: 0, justifyContent: "flex-end", fontWeight: 500, lines: 1 }))));
    }
    case "Parts": {
      const total = (row) => row.parts.reduce((sum, one) => sum + one.value, 0);
      const most = p.maximum ?? Math.max(...p.rows.map(total));
      const alone = p.rows.length === 1;
      const high = alone ? 52 : 24;
      // One color for each kind of part, the same in every row and in the legend.
      const kinds = [...new Map(p.rows.flatMap((row) => row.parts).map((one) => [`${one.label}|${one.tone}`, one])).values()];
      const colors = new Map(kinds.map((one, index) => [`${one.label}|${one.tone}`, shade(one.tone, kinds.slice(0, index).filter((other) => other.tone === one.tone).length)]));
      const colorOf = (one) => colors.get(`${one.label}|${one.tone}`);
      const name = (one, color, style) => box({ alignItems: "center", gap: 7, ...style }, box({ width: 10, height: 10, borderRadius: 3, flexShrink: 0, background: color }), words(one.label, 13, C.body, { lines: 1 }), one.text !== undefined && words(one.text, 13, C.strong, { fontWeight: 600, lines: 1 }));
      const bar = (row) => most === 0 ? box({ width: "100%", height: high, borderRadius: alone ? 6 : 4, background: C.track }) : box({ width: `${(total(row) / most) * 100}%`, height: high, gap: 3 }, row.parts.filter((one) => one.value > 0).map((one) => box({ flexGrow: one.value, flexShrink: 1, flexBasis: 0, minWidth: 2, height: high, borderRadius: alone ? 6 : 4, background: colorOf(one) })));
      if (alone) {
        const [row] = p.rows;
        const narrow = row.parts.filter((one) => one.value / most < 0.08);
        if (narrow.length) faults.add(`"${id}": ${narrow.map((one) => `"${one.label}"`).join(", ")} is too thin a part to carry its name. Join the small ones into one part called "the rest".`);
        return box({ flexDirection: "column", gap: 10, width: "100%" }, bar(row), wide && most > 0 && !narrow.length
          ? box({ width: `${(total(row) / most) * 100}%`, gap: 3 }, row.parts.map((one) => box({ flexGrow: one.value, flexShrink: 1, flexBasis: 0, flexDirection: "column", paddingLeft: 2 }, words(one.text ?? one.value, 18, C.strong, { fontWeight: 600, letterSpacing: "-0.01em", lineHeight: 1.3, lines: 1 }), words(one.label, 13, C.muted, { lines: 2 }))))
          : box({ flexDirection: "column", gap: 6 }, row.parts.map((one) => name({ ...one, text: one.text ?? one.value }, colorOf(one)))));
      }
      if (kinds.length > 4) faults.add(`"${id}" has ${kinds.length} kinds of part. Give every row the same 2 to 4.`);
      return box({ flexDirection: "column", gap: 14, width: "100%" }, box({ gap: 18, flexWrap: "wrap" }, kinds.map((one) => name({ label: one.label }, colorOf(one)))), p.rows.map((row) => box({ flexDirection: wide ? "row" : "column", alignItems: wide ? "center" : "stretch", gap: wide ? 14 : 5 },
        box({ width: wide ? 172 : "100%", flexShrink: 0, justifyContent: "space-between" }, named(row, p.rows, 17, words(row.label, 14, C.strong, { fontWeight: 500, lines: 1 })), !wide && row.text && words(row.text, 13, C.muted, { lines: 1 })), box({ flexGrow: wide ? 1 : 0, flexShrink: 1, flexBasis: wide ? 0 : "auto" }, bar(row)), wide && row.text && words(row.text, 13, C.strong, { width: amounts(p.rows, 90), flexShrink: 0, justifyContent: "flex-end", fontWeight: 500, lines: 1 }))));
    }
    case "Dots": {
      const each = p.each ?? 1;
      const most = Math.max(...p.rows.map((row) => row.groups.reduce((sum, one) => sum + one.count, 0)));
      if (most / each > 200) faults.add(`"${id}" draws ${Math.round(most / each)} dots in a row. Set "each" so that one dot stands for ${Math.ceil(most / 150)}.`);
      const kinds = [...new Map(p.rows.flatMap((row) => row.groups.map((one) => [one.label, one]))).values()];
      const size = most / each > 60 ? 11 : 15;
      const dot = (one) => box({ width: size, height: size, borderRadius: 8, flexShrink: 0, ...(one.hollow ? { border: `2px solid ${(TONE[one.tone] ?? TONE.neutral).text}` } : { background: area(one.tone) }) });
      return box({ flexDirection: "column", gap: 16, width: "100%" }, box({ gap: 18, flexWrap: "wrap" }, kinds.map((one) => box({ alignItems: "center", gap: 7 }, dot(one), words(one.label, 13, C.body, { lines: 1 }))), each > 1 && words(`one dot is ${each}`, 13, C.muted)),
        p.rows.map((row) => box({ flexDirection: wide ? "row" : "column", gap: wide ? 14 : 8 }, box({ width: wide ? 148 : "100%", flexShrink: 0 }, named(row, p.rows, 17, box({ flexDirection: "column" }, words(row.label, 14, C.strong, { fontWeight: 600, lineHeight: 1.3, lines: 1 }), row.text && words(row.text, 13, C.muted, { lineHeight: 1.35, lines: 2 })))),
          box({ flexGrow: wide ? 1 : 0, flexShrink: 1, flexBasis: wide ? 0 : "auto", flexWrap: "wrap", gap: 5, alignContent: "flex-start", paddingTop: wide ? 4 : 0 }, row.groups.flatMap((one) => Array.from({ length: one.count ? Math.max(1, Math.round(one.count / each)) : 0 }, () => dot(one)))))));
    }
    case "Columns": {
      const most = p.maximum ?? Math.max(...p.rows.map((row) => row.value), 0);
      const high = wide ? 150 : 110;
      if (p.rows.length > 60) faults.add(`"${id}" has ${p.rows.length} columns. Add days up to weeks or months until 60 or fewer are left.`);
      const named = p.rows.map((row, index) => index === 0 || index === p.rows.length - 1);
      return box({ flexDirection: "column", gap: 6, width: "100%" },
        box({ height: high + 22, alignItems: "flex-end", gap: p.rows.length > 30 ? 2 : 4, borderBottom: `1px solid ${C.edge}` }, p.rows.map((row) => box({ flexGrow: 1, flexShrink: 1, flexBasis: 0, flexDirection: "column", justifyContent: "flex-end", alignItems: "center", height: high + 22 }, row.text && words(row.text, 12, C.strong, { fontWeight: 600, whiteSpace: "nowrap", lineHeight: 1.6, lines: 1 }), box({ width: "100%", maxWidth: 56, height: most ? Math.max(row.value ? 2 : 0, (row.value / most) * high) : 0, borderRadius: "3px 3px 0 0", background: area(row.tone) })))),
        box({ justifyContent: "space-between" }, p.rows.filter((_, index) => named[index]).map((row) => words(row.label, 12, C.muted, { lines: 1 }))));
    }
    case "Timeline": {
      const [name, amount, high, bar] = [wide ? 232 : 132, amounts(p.rows, 62), 36, 16];
      const place = (moment) => `${(moment / p.maximum) * 100}%`;
      // A second timeline with the same axis gets the same lines.
      if (p.step) steps.set(p.maximum, p.step);
      const grid = p.step ?? steps.get(p.maximum) ?? p.maximum / 5;
      const marks = Array.from({ length: Math.floor(p.maximum / grid) + 1 }, (_, index) => index * grid);
      const axis = p.step && box({ height: 20 }, box({ width: name, flexShrink: 0 }), box({ flex: 1, position: "relative" }, marks.filter((_, index) => wide || index % 2 === 0).map((mark) => words(mark ? `${mark} ${p.unit ?? ""}` : "0", 12, C.muted, { position: "absolute", left: place(mark) }))), box({ width: amount }));
      return box({ flexDirection: "column", width: "100%" }, axis || null, p.rows.map((row, index) => {
        const before = row.after && index > 0 && p.rows[index - 1].end;
        return box({ height: high }, box({ width: name, flexShrink: 0, alignItems: "center", paddingRight: 10 }, named(row, p.rows, 16, box({ flexDirection: "column" }, words(row.label, 13, C.strong, { fontWeight: 500, lineHeight: 1.25, lines: wide ? 1 : 2 }), wide && row.note && words(row.note, 11.5, C.faint, { lineHeight: 1.25, lines: 1 })))),
          box({ flex: 1, position: "relative" },
            marks.map((mark) => box({ position: "absolute", left: place(mark), top: 0, width: 1, height: high, background: C.grid })),
            before !== false && before !== undefined && box({ position: "absolute", left: place(before), marginLeft: -1, top: (bar - high) / 2, width: 1.5, height: high - bar / 2, background: C.faint }),
            before !== false && before !== undefined && row.start - before > p.maximum * 0.005 && box({ position: "absolute", left: place(before), top: high / 2 - 1, width: place(row.start - before), height: 1.5, background: C.faint }),
            box({ position: "absolute", left: place(row.start), top: (high - bar) / 2, width: place(Math.max(row.end - row.start, p.maximum * 0.004)), height: bar, borderRadius: 3, background: area(row.tone) })),
          box({ width: amount, flexShrink: 0, justifyContent: "flex-end", alignItems: "center" }, words(row.text, 13, row.tone === "warning" || row.tone === "error" ? TONE[row.tone].text : C.strong, { fontWeight: 500, lines: 1 })));
      }));
    }
    default:
      return stop(`"${id}": this script can't draw ${part.component} yet.`);
  }
}

/** What reading the page shows, before it is drawn. */
function lookOver() {
  const parts = surface.components;
  const of = (...names) => parts.filter(({ component }) => names.includes(component));
  if (!of("PageHeader").length) faults.add("The page has no PageHeader.");
  const rowsOf = (part) => value(part.rows, surface.dataModel, `"${part.id}"`) ?? [];
  const bare = of("NameBars", "Parts", "Dots", "Timeline").filter((part) => !rowsOf(part).some((row) => row.icon || row.logo) && rowsOf(part).length > 1);
  if (bare.length && bare.length === of("NameBars", "Parts", "Dots", "Timeline").filter((part) => rowsOf(part).length > 1).length) faults.add("No row has an icon or a logo. Give devices, disks and apps theirs, so that a row is found without reading.");
  const [finding, ...others] = of("Finding");
  if (!finding) faults.add("The page has no Finding, so nothing leads. Put the one thing to say in it, above the cards.");
  if (others.length) faults.add("The page has more than one Finding. Only one thing can lead.");
  if (finding && !finding.children) faults.add("The Finding has nothing under it. Put the drawing that proves the figure in its children.");
  if (finding && !/\d/u.test(String(value(finding.figure, surface.dataModel, "")))) faults.add("The Finding's figure has no number in it.");
  const kinds = new Set(of("Parts", "Dots", "Columns", "Timeline", "NameBars").map(({ component }) => component));
  if (kinds.size === 1 && of("Parts", "Dots", "Columns", "Timeline", "NameBars").length > 2) faults.add(`Every drawing is a ${[...kinds][0]}, so the cards look the same. Ask of each card what its data is: a whole with parts, a count of things, amounts, or time.`);
  const used = new Set();
  const see = (id) => { if (!used.has(id)) { used.add(id); const { children } = byId.get(id) ?? {}; (Array.isArray(children) ? children : children ? [children.componentId] : []).forEach(see); } };
  see("root");
  const unused = parts.filter(({ id }) => !used.has(id));
  if (unused.length) faults.add(`Nothing shows ${unused.map(({ id }) => `"${id}"`).join(", ")}.`);
  const tones = JSON.stringify(surface).match(/"tone":\s*"(warning|error)"/gu) ?? [];
  const rows = JSON.stringify(surface).match(/"tone":\s*"/gu) ?? [];
  if (rows.length >= 6 && tones.length > rows.length * 0.7) faults.add(`${tones.length} of ${rows.length} tones are "warning" or "error", so none stands out. Keep "info" or "neutral" for what is normal.`);
}

const font = (weight) => ({ name: "Inter", weight, style: "normal", data: fs.readFileSync(need.resolve(`@fontsource/inter/files/inter-latin-${weight}-normal.woff`)) });
const fonts = [400, 500, 600, 700].map(font);
async function picture(width, target) {
  const wide = width > 700;
  let high = 0;
  const cards = new Map();
  const svg = await satori(box({ flexDirection: "column", width, padding: wide ? 20 : 12, background: C.page, fontFamily: "Inter" }, draw("root", surface.dataModel, wide)), {
    width,
    fonts,
    onNodeDetected: ({ key, left, top, width: across, height }) => {
      high = Math.max(high, top + height);
      const [kind, lines, line, ...text] = String(key ?? "").split("|");
      if (kind === "card") cards.set(lines, height);
      if (kind === "inside" && cards.get(lines) - height > 110) faults.add(`${wide ? "Wide" : "Phone"}: "${lines}" is ${Math.round(cards.get(lines) - height - 42)} px emptier than the card beside it. Move something into it, or put another card there.`);
      if (kind !== "text") return;
      const said = `"${text.join("|").slice(0, 50)}"`;
      if (height > line * (Number(lines) + 0.5)) faults.add(`${wide ? "Wide" : "Phone"}: ${said} takes ${Math.round(height / line)} lines where ${lines} fit. Shorten it.`);
      if (left + across > width + 1) faults.add(`${wide ? "Wide" : "Phone"}: ${said} runs off the page.`);
    },
  });
  if (wide && high > 1700) faults.add(`The page is ${Math.round(high)} px tall. Keep what changes a decision and drop the rest.`);
  fs.writeFileSync(target, new Resvg(svg, { fitTo: { mode: "zoom", value: 2 } }).render().asPng());
}

lookOver();
await picture(1180, out);
await picture(420, out.replace(/(\.png)?$/u, "-phone.png"));
for (const [fault, found] of bound) if (!found) faults.add(fault);
if (plain.size) console.log(`There is no logo for ${[...plain].join(", ")}, so a plain box stands there. Look for another name with --logos and a part of it, or leave the box.`);
console.log(faults.size ? [...faults].map((fault) => `- ${fault}`).join("\n") : "No fault found by measuring. Now look at both pictures.");
