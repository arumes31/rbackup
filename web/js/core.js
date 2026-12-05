// rbackup web UI: console layout (ribbon, navigation tree, grid + details pane).
// All text goes through textContent (el()), never innerHTML with data.

// Shared state (assigned from several modules, so it lives in one object).
// core.js imports only util.js (pure, no DOM): other modules run top-level code that needs it evaluated first.
import { fmtBytes, secs, snapId, forecastText } from "./util.js";
export { fmtBytes, secs, snapId, forecastText };
export const hooks = { unauthorized: () => {} }; // set by ui.js (shows the login form)
export const S = { ME: null, DASH: null, dashAt: 0, dashGen: 0, dashReq: null, JOBS24: [], GEN: 0, SELTOK: 0, timer: null, live: null, es: null, liveDown: false, uiVersion: null, ws: "home", hash: "#/", samples: new Map() };
// GEN: bumped on every navigation; SELTOK: bumped on every grid selection change;
// DASH: last /api/dashboard (tree, status bar, home grid); JOBS24: jobs of the last 24 h for the tree counters.
export const $ = (s) => document.querySelector(s);
export const main = $("#main");
export const SEL = { host: null, job: null }; // grid selection survives auto-refresh
// Render only if the view that started the request is still current.
export const render = (g, ...kids) => { if (g === S.GEN) show(...kids); return g === S.GEN; };
export const show = (...kids) => main.replaceChildren(...kids.flat(Infinity).filter((k) => k !== null && k !== undefined && k !== false));

export function el(tag, attrs, ...kids) {
  const e = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs || {})) {
    if (v === null || v === undefined || v === false) continue;
    if (k.startsWith("on")) e.addEventListener(k.slice(2), v);
    else if (k === "class") e.className = v;
    else e.setAttribute(k, v === true ? "" : v);
  }
  for (const k of kids.flat(Infinity)) if (k !== null && k !== undefined && k !== false) e.append(k instanceof Node ? k : String(k));
  return e;
}

// ---------- icons (own simple line drawings, 24x24) ----------
export const ICONS = {
  play: "M7 5l12 7-12 7z", full: "M4 5h16v5H4zM4 14h16v5H4z", stop: "M6 6h12v12H6z",
  retry: "M20 12a8 8 0 1 1-2.3-5.6M20 4v5h-5", edit: "M4 20h4L19 9l-4-4L4 16zM13 7l4 4",
  power: "M12 3v8M6.3 6.6a8 8 0 1 0 11.4 0", trash: "M5 7h14M9 7V4h6v3M7 7l1 13h8l1-13",
  restore: "M4 12a8 8 0 1 0 2.3-5.6M4 4v5h5M12 8v4l3 2", add: "M12 5v14M5 12h14",
  download: "M12 4v11M7 10l5 5 5-5M5 20h14", key: "M14.5 9.5a4 4 0 1 0-1.4 2.9L20 19.5M17 16.5l2-2",
  db: "M5 6c0-1.7 3.1-3 7-3s7 1.3 7 3-3.1 3-7 3-7-1.3-7-3zM5 6v12c0 1.7 3.1 3 7 3s7-1.3 7-3V6M5 12c0 1.7 3.1 3 7 3s7-1.3 7-3",
  shield: "M12 3l8 3v6c0 5-3.5 8-8 9-4.5-1-8-4-8-9V6zM8.5 12l2.5 2.5 4.5-5",
  search: "M11 4a7 7 0 1 1 0 14 7 7 0 0 1 0-14zM20 20l-4-4", compare: "M7 4v16M4 7l3-3 3 3M17 20V4M14 17l3 3 3-3",
  lock: "M6 11h12v9H6zM8 11V8a4 4 0 0 1 8 0v3", unlock: "M6 11h12v9H6zM8 11V8a4 4 0 0 1 7.5-2",
  host: "M4 4h16v6H4zM4 14h16v6H4zM8 7h.01M8 17h.01", folder: "M3 6h6l2 2h10v11H3z", file: "M6 3h8l4 4v14H6zM14 3v4h4",
  link: "M10 14a4 4 0 0 0 5.7 0l3-3a4 4 0 0 0-5.7-5.7l-1 1M14 10a4 4 0 0 0-5.7 0l-3 3a4 4 0 0 0 5.7 5.7l1-1",
  home: "M3 11l9-8 9 8M5 10v10h14V10", history: "M12 3a9 9 0 1 1 0 18 9 9 0 0 1 0-18zM12 7v5l3 2",
  health: "M3 12h4l3-7 4 14 3-7h4", job: "M4 5h16v14H4zM4 9h16M8 13h8", disk: "M4 6h16v12H4zM4 14h16M16 16h.01",
  gear: "M12 9a3 3 0 1 1 0 6 3 3 0 0 1 0-6zM12 2v3M12 19v3M2 12h3M19 12h3M4.9 4.9L7 7M17 17l2.1 2.1M4.9 19.1L7 17M17 7l2.1-2.1",
  user: "M12 4a4 4 0 1 1 0 8 4 4 0 0 1 0-8zM4 21c1-4 4-6 8-6s7 2 8 6", mail: "M3 6h18v12H3zM3 7l9 6 9-6",
  list: "M8 6h13M8 12h13M8 18h13M3 6h.01M3 12h.01M3 18h.01", up: "M12 19V5M5 12l7-7 7 7", refresh: "M20 12a8 8 0 1 1-2.3-5.6M20 4v5h-5",
  back: "M15 5l-7 7 7 7", forward: "M9 5l7 7-7 7", collapse: "M5 15l7-7 7 7", expand: "M5 9l7 7 7-7",
  theme: "M12 3a9 9 0 1 0 0 18zM12 3a9 9 0 0 1 0 18", eye: "M2 12s4-7 10-7 10 7 10 7-4 7-10 7S2 12 2 12zM12 9a3 3 0 1 1 0 6 3 3 0 0 1 0-6z",
  clock: "M12 3a9 9 0 1 1 0 18 9 9 0 0 1 0-18zM12 7v5l3 2", calendar: "M4 6h16v14H4zM4 10h16M8 3v5M16 3v5",
  check: "M5 12l5 5 9-10", basket: "M3 9h18l-2 11H5zM8 9l4-6 4 6", chart: "M4 20V4M4 20h16M8 16l4-5 3 3 5-7",
};
export const SVGNS = "http://www.w3.org/2000/svg";
export function icon(name) {
  const s = document.createElementNS(SVGNS, "svg");
  s.setAttribute("viewBox", "0 0 24 24"); s.setAttribute("aria-hidden", "true"); s.setAttribute("width", "16"); s.setAttribute("height", "16");
  s.setAttribute("fill", "none"); s.setAttribute("stroke", "currentColor"); s.setAttribute("stroke-width", "1.8");
  s.setAttribute("stroke-linecap", "round"); s.setAttribute("stroke-linejoin", "round");
  const p = document.createElementNS(SVGNS, "path"); p.setAttribute("d", ICONS[name] || ICONS.file);
  if (name === "play") p.setAttribute("fill", "currentColor");
  s.append(p);
  return s;
}
// Status glyph: filled circle/triangle with a white mark.
export const ST = {
  success: ["var(--green)", "c", "M7.5 12.5l3 3 6-6.5"], warning: ["var(--yellow)", "t", "M12 9v4.5M12 16.6v.1"],
  failed: ["var(--red)", "c", "M8.5 8.5l7 7M15.5 8.5l-7 7"], running: ["var(--blue)", "c", "M10 8l6 4-6 4z"],
  queued: ["var(--grey)", "c", "M12 7.5v5l3 2"], idle: ["var(--grey)", "c", "M8 12h8"],
};
ST.missed = ST.failed; ST.cancelled = ST.idle; ST.paused = ST.idle; ST.green = ST.success; ST.yellow = ST.warning; ST.red = ST.failed;
export function statusIcon(s) {
  const [color, shape, mark] = ST[s] || ST.idle;
  const svg = document.createElementNS(SVGNS, "svg");
  svg.setAttribute("viewBox", "0 0 24 24"); svg.setAttribute("aria-hidden", "true"); svg.setAttribute("width", "15"); svg.setAttribute("height", "15");
  const bg = document.createElementNS(SVGNS, "path");
  bg.setAttribute("d", shape === "t" ? "M12 2.5L22.5 21h-21z" : "M12 2a10 10 0 1 1 0 20 10 10 0 0 1 0-20z");
  bg.setAttribute("fill", color);
  const m = document.createElementNS(SVGNS, "path");
  m.setAttribute("d", mark); m.setAttribute("stroke", "#fff"); m.setAttribute("stroke-width", "2.2");
  m.setAttribute("fill", s === "running" ? "#fff" : "none"); m.setAttribute("stroke-linecap", "round"); m.setAttribute("stroke-linejoin", "round");
  svg.append(bg, m);
  return svg;
}
export const LABEL = { success: "Success", warning: "Warning", failed: "Failed", missed: "Missed", running: "Running", queued: "Pending", cancelled: "Stopped", paused: "Disabled" };
export const KIND = { backup: "Backup", restore: "File restore", dbrestore: "Database restore", maintenance: "Maintenance", copy: "Copy backup", export: "Export", pitr: "Log upload", pitrrestore: "Point-in-time restore", detect: "Detection", update: "Agent update" };
export const kind = (k) => KIND[k] || k;
export const st = (s, text) => el("span", { class: "st" }, statusIcon(s), text !== undefined ? text : LABEL[s] || s || "–");

export async function api(method, url, body) {
  const r = await fetch(url, {
    method,
    headers: Object.assign({ "x-rbackup": "1" }, body !== undefined ? { "Content-Type": "application/json" } : {}),
    body: body !== undefined ? JSON.stringify(body) : undefined,
  });
  // any change (host added, job queued, settings saved) makes the cached dashboard stale
  // (after the request: a dashboard read while it ran must not be cached either)
  if (method !== "GET") dashStale();
  if (r.status === 401) { hooks.unauthorized(); throw new Error("login required"); }
  const text = await r.text();
  if (!r.ok) throw new Error(text || r.statusText);
  return text ? JSON.parse(text) : null;
}

export function toast(msg, isErr) {
  const t = $("#toast");
  t.textContent = msg;
  t.className = isErr ? "err" : "";
  t.style.display = "block";
  clearTimeout(t._h);
  t._h = setTimeout(() => (t.style.display = "none"), isErr ? 8000 : 3500);
}

// act() already showed the error as a toast; keep the rejection out of the console.
// Errors act() already showed as a toast stay out of the console; anything else is reported.
window.addEventListener("unhandledrejection", (e) => { if (e.reason && e.reason.toasted) e.preventDefault(); });

export async function act(fn, okMsg) {
  try { const r = await fn(); if (okMsg) toast(okMsg); return r; } catch (e) { toast(e.message, true); if (e instanceof Error) e.toasted = true; throw e; }
}

export const fmtTime = (t) => (t ? new Date(t * 1000).toLocaleString() : "–");
export const ago = (t) => {
  if (!t) return "never";
  const s = Math.max(0, Math.floor(Date.now() / 1000 - t));
  if (s < 90) return s + "s ago";
  if (s < 5400) return Math.round(s / 60) + " min ago";
  if (s < 172800) return Math.round(s / 3600) + " h ago";
  return Math.round(s / 86400) + " days ago";
};
export const now = () => Math.floor(Date.now() / 1000);
export const dur = (a, b) => (!a || !b ? "–" : secs(Math.max(0, b - a)));
export const isAdmin = () => S.ME && S.ME.role === "admin";
export const enc = encodeURIComponent;
export const active = (j) => ["queued", "running"].includes(j.status);
export const jst = (j) => (j.status === "queued" ? "queued" : active(j) ? "running" : j.status); // icon key for a session

// Next scheduled start in the host's time zone. Approximate: the server adds a 0-15 min offset per host.
// Agent version differs from the server (agents update with "Update agent").
export const outdated = (h) => !!(h.agent_version && S.ME && h.agent_version !== S.ME.version);
const pct = (a, b) => (b ? Math.round((100 * a) / b) + "%" : "–");
// One-line summary of the health an agent reports with every poll.
export function healthText(x) {
  if (!x) return "–";
  const days = Math.floor(x.uptime / 86400);
  return `load ${x.load.map((v) => v.toFixed(2)).join(" ")} · memory ${pct(x.mem_total - x.mem_avail, x.mem_total)} used · disk / ${fmtBytes(x.disk_free)} free of ${fmtBytes(x.disk_total)} · up ${days ? days + " d" : secs(x.uptime)}`;
}
// Agent clock differs from the server by more than 30 s (breaks schedules and log times).
export const skewed = (x) => !!(x && Math.abs(x.skew) > 30);
export function nextRun(h) {
  if (h.paused) return "Disabled";
  if (!h.schedule) return "Not scheduled";
  const tz = h.tz || (S.DASH && S.DASH.default_tz) || undefined;
  let parts;
  try { parts = new Intl.DateTimeFormat("en-GB", { timeZone: tz, hour: "2-digit", minute: "2-digit", hourCycle: "h23" }).formatToParts(new Date()); } catch (_) { return h.schedule; }
  const get = (t) => Number(parts.find((p) => p.type === t).value);
  const [hh, mm] = h.schedule.split(":").map(Number);
  return (hh * 60 + mm > get("hour") * 60 + get("minute") ? "Today " : "Tomorrow ") + h.schedule;
}

// Keep the current view fresh. Live events (SSE, see main.js) call S.live; the interval is
// only a fallback while the event stream is not connected.
export function autoRefresh(fn, ms, g) {
  if (g !== undefined && g !== S.GEN) return; // view already left
  clearInterval(S.timer);
  const mine = S.GEN;
  // not while someone types in a field of the view: re-rendering would take the focus away
  const typing = () => { const a = document.activeElement; return !!a && main.contains(a) && /^(INPUT|TEXTAREA|SELECT)$/.test(a.tagName) && a.type !== "checkbox"; };
  S.live = () => { if (mine === S.GEN && !document.hidden && !$("#dlg").open && !typing()) fn(); };
  S.timer = setInterval(S.live, S.es && S.es.readyState === EventSource.OPEN ? Math.max(ms, 60000) : ms);
}
export function stopRefresh() { clearInterval(S.timer); S.live = null; }
export const field = (label, input) => el("label", {}, el("span", {}, label), input);
export const card = (k, v, extra) => el("div", { class: "card" }, el("div", { class: "k" }, k), el("div", { class: "v" }, v), extra);
export const lines = (v) => (v || []).join("\n");
export const unlines = (s) => s.split("\n").map((x) => x.trim()).filter(Boolean);
// Dashboard shared by tree, status bar, banners and the home/backups views: one request
// serves every caller within 2 s; live events mark it stale.
export function dashboard(maxAge = 2000) {
  if (S.DASH && Date.now() - S.dashAt < maxAge) return Promise.resolve(S.DASH);
  if (!S.dashReq) {
    const gen = S.dashGen;
    const req = api("GET", "/api/dashboard")
      // a change made while the request ran makes its answer stale: show it, but do not cache it
      .then((d) => { if (gen === S.dashGen) { S.DASH = d; S.dashAt = Date.now(); } return d; })
      .finally(() => { if (S.dashReq === req) S.dashReq = null; });
    S.dashReq = req;
  }
  return S.dashReq;
}
export const dashStale = () => { S.dashAt = 0; S.dashGen++; S.dashReq = null; };

// Small UI preferences in localStorage (sort orders, split size, theme, ribbon size).
export const pref = {
  get(k, def) { try { const v = localStorage.getItem("rb." + k); return v === null ? def : JSON.parse(v); } catch (_) { return def; } },
  set(k, v) { try { localStorage.setItem("rb." + k, JSON.stringify(v)); } catch (_) { /* private mode */ } },
};

export async function hostNames() { return (await act(() => api("GET", "/api/hosts"))).map((h) => h.name); }
