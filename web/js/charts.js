// Small SVG charts (own code, no external library). Colours come from the CSS variables, so
// they follow the light and dark theme.
import { linePoints, niceMax } from "./util.js";

const NS = "http://www.w3.org/2000/svg";
function svg(tag, attrs, ...kids) {
  const e = document.createElementNS(NS, tag);
  for (const [k, v] of Object.entries(attrs || {})) if (v !== null && v !== undefined) e.setAttribute(k, v);
  for (const k of kids.flat()) if (k) e.append(k);
  return e;
}
const label = (x, y, text, anchor) => svg("text", { x, y, "text-anchor": anchor || "start", class: "chart-label" }, document.createTextNode(text));

// Line chart. series: [{name, values: [y], color, dash?, xs?}] over xs (a series may bring its
// own xs, e.g. a trend line); fmt formats y values.
// Returns a <figure> with an accessible description and a legend.
export function lineChart({ title, xs, series, fmt, xfmt, height = 140, ymax }) {
  const W = 560, H = height, L = 64, B = 18, T = 8;
  const w = W - L - 8, h = H - B - T;
  const all = series.flatMap((s) => s.values).filter((v) => Number.isFinite(v));
  const top = ymax ?? niceMax(Math.max(...all, 0));
  const xmin = Math.min(...xs), xmax = Math.max(...xs);
  const g = svg("g", { transform: `translate(${L},${T})` });
  for (const f of [0, 0.5, 1]) {
    const y = (h - f * h).toFixed(1);
    g.append(svg("line", { x1: 0, x2: w, y1: y, y2: y, class: "chart-grid" }), label(-6, Number(y) + 4, fmt(top * f), "end"));
  }
  for (const s of series) {
    const pts = linePoints(s.xs || xs, s.values, w, h, { xmin, xmax, ymin: 0, ymax: top });
    g.append(svg("polyline", { points: pts, fill: "none", stroke: s.color, "stroke-width": 2, "stroke-dasharray": s.dash || null }));
    if ((s.xs || xs).length === 1) {
      const [x, y] = pts.split(",");
      g.append(svg("circle", { cx: x, cy: y, r: 3, fill: s.color }));
    }
  }
  if (xfmt && xs.length) g.append(label(0, h + 14, xfmt(xmin)), label(w, h + 14, xfmt(xmax), "end"));
  const desc = `${title}: ` + series.map((s) => `${s.name} from ${fmt(s.values[0])} to ${fmt(s.values[s.values.length - 1])}`).join("; ");
  const fig = document.createElement("figure");
  fig.className = "chart";
  const cap = document.createElement("figcaption");
  cap.textContent = title;
  const legend = document.createElement("div");
  legend.className = "chart-legend";
  for (const s of series) {
    const item = document.createElement("span");
    const sw = document.createElement("i");
    sw.style.background = s.color;
    item.append(sw, s.name);
    legend.append(item);
  }
  fig.append(cap, svg("svg", { viewBox: `0 0 ${W} ${H}`, role: "img", "aria-label": desc, preserveAspectRatio: "none" }, g), legend);
  return fig;
}

// Tiny inline sparkline (no axes) for live rates.
export function sparkline(values, { color = "var(--accent)", width = 120, height = 24, title } = {}) {
  const xs = values.map((_, i) => i);
  const pts = values.length > 1 ? linePoints(xs, values, width, height - 2, { ymin: 0, ymax: Math.max(...values, 1) }) : "";
  return svg("svg", { viewBox: `0 0 ${width} ${height}`, width, height, class: "spark", role: "img", "aria-label": title || "trend" },
    pts ? svg("polyline", { points: pts, fill: "none", stroke: color, "stroke-width": 1.5 }) : null);
}

// Restore points on a time axis: filled dots are full backups, rings increments, a dark ring
// marks protected ones. Each dot is a link (href(snap)) with its time as tooltip.
export function timeline(snaps, href) {
  const W = 760, H = 46, L = 10, R = 10, y = 18;
  const xs = snaps.map((s) => s.finished);
  const lo = Math.min(...xs), hi = Math.max(...xs), span = Math.max(hi - lo, 1);
  const x = (t) => L + ((t - lo) / span) * (W - L - R);
  const f = timeFmt(xs), when = (t) => new Date(t * 1000).toLocaleString();
  return svg("svg", { viewBox: `0 0 ${W} ${H}`, class: "timeline", role: "group", "aria-label": `Timeline of ${snaps.length} restore points` },
    svg("line", { x1: L, x2: W - R, y1: y, y2: y, stroke: "var(--line)", "stroke-width": 2 }),
    [...snaps].sort((a, b) => a.finished - b.finished).map((s) => svg("a", { href: href(s), "aria-label": `${s.kind === "full" ? "Full" : "Increment"} ${when(s.finished)}` },
      svg("title", {}, document.createTextNode(`${s.kind === "full" ? "Full" : "Increment"} · ${when(s.finished)}${s.protected ? " · protected" : ""}`)),
      svg("circle", { cx: x(s.finished), cy: y, r: s.kind === "full" ? 6 : 4.5, fill: s.kind === "full" ? "var(--accent)" : "var(--panel)",
        stroke: s.protected ? "var(--ink)" : "var(--accent)", "stroke-width": s.protected ? 2.5 : 1.5 }))),
    label(L, H - 4, f(lo)), label(W - R, H - 4, f(hi), "end"));
}

// x axis labels for unix times: dates, or date and time when the range is under three days.
export function timeFmt(xs) {
  const span = Math.max(...xs) - Math.min(...xs);
  return span < 3 * 86400
    ? (t) => new Date(t * 1000).toLocaleString([], { day: "2-digit", month: "2-digit", hour: "2-digit", minute: "2-digit" })
    : (t) => new Date(t * 1000).toLocaleDateString();
}
