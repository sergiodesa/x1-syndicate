// Renders the controller diagram from docs/layout.html into static SVGs for the
// README (one per layer). Run: node docs/render-diagram.mjs
import { readFileSync, writeFileSync } from "node:fs";

const html = readFileSync(new URL("./layout.html", import.meta.url), "utf8");
const script = html.slice(html.indexOf("<script>") + 8, html.lastIndexOf("</script>"));

// light-theme values for the page's CSS variables
const vars = {
  "--key": "#2a2c31", "--key-edge": "#474a52", "--device": "#1a1b1f", "--device-edge": "#34363d",
  "--oled": "#0b0e1c", "--oled-ink": "#c9d4ff", "--print": "#9a9fae",
};
const layerColor = { normal: "#3d55c4", shift: "#b86e0a", filter: "#0f8173" };

class Node {
  constructor(name) { this.name = name; this.attrs = {}; this.children = []; this.textContent = ""; this.dataset = {}; }
  setAttribute(k, v) { this.attrs[k] = String(v); }
  append(...c) { this.children.push(...c); }
  remove() { this.parent && (this.parent.children = this.parent.children.filter(x => x !== this)); }
  querySelector(sel) {
    const id = sel.replace("#", "");
    const find = n => { for (const c of n.children) { if (c.attrs?.id === id) { c.parent = n; return c; } const f = find(c); if (f) return f; } return null; };
    return find(this);
  }
  set innerHTML(_) {}
  addEventListener() {}
}
const svg = new Node("svg");
const stub = new Node("div");
globalThis.document = {
  body: new Node("body"),
  getElementById: id => (id === "x1" ? svg : stub),
  createElementNS: (_, name) => new Node(name),
  createElement: name => new Node(name),
  querySelectorAll: () => [],
};
new Function(script + "\nglobalThis.drawLabels = drawLabels;")();

const esc = s => String(s).replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;");
function serialize(n, layer) {
  const attrs = Object.entries(n.attrs).map(([k, v]) => {
    v = v.replace(/var\((--[\w-]+)\)/g, (_, name) => vars[name] ?? "#888");
    return ` ${k}="${esc(v)}"`;
  }).join("");
  const inner = n.children.map(c => serialize(c, layer)).join("") + esc(n.textContent);
  return `<${n.name}${attrs}>${inner}</${n.name}>`;
}

for (const layer of ["normal", "shift", "filter"]) {
  globalThis.drawLabels(svg, layer);
  const accent = layerColor[layer];
  const style = `
    text { font-family: "Barlow Condensed", "Arial Narrow", "Roboto Condensed", "Helvetica Neue", Arial, sans-serif; }
    .lbl { font-size: 14px; font-weight: 600; fill: #17181c; }
    .lbl.changed { fill: ${accent}; }
    .lead-line { stroke: #b9bec9; stroke-width: 1; fill: none; }
    .dot { fill: ${accent}; }
    .knoblbl { font-size: 10px; font-weight: 700; fill: ${accent}; letter-spacing: .04em; }
    .print { font-weight: 600; fill: #9a9fae; letter-spacing: .05em; }
    .oled { font-weight: 600; fill: #c9d4ff; }`;
  const body = svg.children.map(c => serialize(c, layer)).join("");
  const out = `<svg xmlns="http://www.w3.org/2000/svg" viewBox="-100 -40 960 850" width="960" height="850">` +
    `<style>${style}</style><rect x="-100" y="-40" width="960" height="850" rx="16" fill="#f8f9fb"/>${body}</svg>\n`;
  writeFileSync(new URL(`./x1-layout-${layer}.svg`, import.meta.url), out);
  console.log(`wrote docs/x1-layout-${layer}.svg`);
}
