"use strict";
// rbackup web UI: console layout (ribbon, navigation tree, grid + details pane).
// All text goes through textContent (el()), never innerHTML with data.

const $ = (s) => document.querySelector(s);
const main = $("#main");
let ME = null;
let DASH = null; // last /api/dashboard, shared by tree, status bar and home grid
let JOBS24 = []; // jobs of the last 24 h for the tree counters
const SEL = { host: null, job: null }; // grid selection survives auto-refresh
let GEN = 0; // bumped on every navigation
let SELTOK = 0; // bumped on every grid selection change
// Render only if the view that started the request is still current.
const render = (g, ...kids) => { if (g === GEN) show(...kids); return g === GEN; };
const show = (...kids) => main.replaceChildren(...kids.flat(Infinity).filter((k) => k !== null && k !== undefined && k !== false));

function el(tag, attrs, ...kids) {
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
const ICONS = {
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
};
const SVGNS = "http://www.w3.org/2000/svg";
function icon(name) {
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
const ST = {
  success: ["var(--green)", "c", "M7.5 12.5l3 3 6-6.5"], warning: ["var(--yellow)", "t", "M12 9v4.5M12 16.6v.1"],
  failed: ["var(--red)", "c", "M8.5 8.5l7 7M15.5 8.5l-7 7"], running: ["var(--blue)", "c", "M10 8l6 4-6 4z"],
  queued: ["var(--grey)", "c", "M12 7.5v5l3 2"], idle: ["var(--grey)", "c", "M8 12h8"],
};
ST.missed = ST.failed; ST.cancelled = ST.idle; ST.paused = ST.idle; ST.green = ST.success; ST.yellow = ST.warning; ST.red = ST.failed;
function statusIcon(s) {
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
const LABEL = { success: "Success", warning: "Warning", failed: "Failed", missed: "Missed", running: "Running", queued: "Pending", cancelled: "Stopped", paused: "Disabled" };
const KIND = { backup: "Backup", restore: "File restore", dbrestore: "Database restore", maintenance: "Maintenance", detect: "Detection", update: "Agent update" };
const kind = (k) => KIND[k] || k;
const st = (s, text) => el("span", { class: "st" }, statusIcon(s), text !== undefined ? text : LABEL[s] || s || "–");

async function api(method, url, body) {
  const r = await fetch(url, {
    method,
    headers: Object.assign({ "x-rbackup": "1" }, body !== undefined ? { "Content-Type": "application/json" } : {}),
    body: body !== undefined ? JSON.stringify(body) : undefined,
  });
  if (r.status === 401) { showLogin(); throw new Error("login required"); }
  const text = await r.text();
  if (!r.ok) throw new Error(text || r.statusText);
  return text ? JSON.parse(text) : null;
}

function toast(msg, isErr) {
  const t = $("#toast");
  t.textContent = msg;
  t.className = isErr ? "err" : "";
  t.style.display = "block";
  clearTimeout(t._h);
  t._h = setTimeout(() => (t.style.display = "none"), isErr ? 8000 : 3500);
}

// act() already showed the error as a toast; keep the rejection out of the console.
window.addEventListener("unhandledrejection", (e) => e.preventDefault());

async function act(fn, okMsg) {
  try { const r = await fn(); if (okMsg) toast(okMsg); return r; } catch (e) { toast(e.message, true); throw e; }
}

const fmtBytes = (n) => {
  if (n === null || n === undefined) return "–";
  const u = ["B", "KiB", "MiB", "GiB", "TiB"];
  let i = 0; n = Number(n);
  while (n >= 1024 && i < u.length - 1) { n /= 1024; i++; }
  return (i ? n.toFixed(1) : n) + " " + u[i];
};
const fmtTime = (t) => (t ? new Date(t * 1000).toLocaleString() : "–");
const ago = (t) => {
  if (!t) return "never";
  const s = Math.max(0, Math.floor(Date.now() / 1000 - t));
  if (s < 90) return s + "s ago";
  if (s < 5400) return Math.round(s / 60) + " min ago";
  if (s < 172800) return Math.round(s / 3600) + " h ago";
  return Math.round(s / 86400) + " days ago";
};
const secs = (s) => (s < 60 ? s + "s" : s < 3600 ? `${Math.floor(s / 60)}m ${s % 60}s` : `${Math.floor(s / 3600)}h ${Math.floor((s % 3600) / 60)}m`);
const now = () => Math.floor(Date.now() / 1000);
const dur = (a, b) => (!a || !b ? "–" : secs(Math.max(0, b - a)));
const isAdmin = () => ME && ME.role === "admin";
const snapId = (id) => id.replace(/^(\d{4})(\d\d)(\d\d)T(\d\d)(\d\d)(\d\d)Z$/, "$1-$2-$3 $4:$5:$6 UTC");
const enc = encodeURIComponent;
const active = (j) => ["queued", "running"].includes(j.status);
const jst = (j) => (j.status === "queued" ? "queued" : active(j) ? "running" : j.status); // icon key for a session

// Next scheduled start in the host's time zone. Approximate: the server adds a 0-15 min offset per host.
function nextRun(h) {
  if (h.paused) return "Disabled";
  if (!h.schedule) return "Not scheduled";
  const tz = h.tz || (DASH && DASH.default_tz) || undefined;
  let parts;
  try { parts = new Intl.DateTimeFormat("en-GB", { timeZone: tz, hour: "2-digit", minute: "2-digit", hourCycle: "h23" }).formatToParts(new Date()); } catch (_) { return h.schedule; }
  const get = (t) => Number(parts.find((p) => p.type === t).value);
  const [hh, mm] = h.schedule.split(":").map(Number);
  return (hh * 60 + mm > get("hour") * 60 + get("minute") ? "Today " : "Tomorrow ") + h.schedule;
}

let refreshTimer = null;
function autoRefresh(fn, ms, g) {
  if (g !== undefined && g !== GEN) return; // view already left
  clearInterval(refreshTimer);
  const mine = GEN;
  refreshTimer = setInterval(() => { if (mine === GEN && !document.hidden && !$("#dlg").open) fn(); }, ms);
}

// ---------- ribbon ----------
// groups: [[label, [{icon, label, on, off (disabled), danger, href}]]]
function ribbon(groups) {
  const r = $("#ribbon");
  const gs = groups.filter((g) => g && g[1].some(Boolean));
  if (!gs.length) { r.replaceChildren(el("span", { class: "rempty" }, "No actions for this view.")); return; }
  r.replaceChildren(...gs.map(([label, items]) => el("div", { class: "rgroup", role: "group", "aria-label": label },
    el("div", { class: "ritems" }, items.filter(Boolean).map((b) => b.href && !b.off
      ? el("a", { class: "rbtn" + (b.danger ? " rdanger" : ""), href: b.href, download: b.download ? "" : null }, icon(b.icon), b.label)
      : el("button", { type: "button", class: "rbtn" + (b.danger ? " rdanger" : ""), disabled: !!b.off, onclick: b.on }, icon(b.icon), b.label))),
    el("div", { class: "rlabel" }, label))));
}

// ---------- navigation tree & workspaces ----------
const WS = [["home", "Home", "home", "#/"], ["history", "History", "history", "#/history"], ["health", "Health", "health", "#/health"], ["settings", "Settings", "gear", "#/settings"]];
let curWs = "home", curHash = "#/";

function node(level, ic, label, href, count) {
  const on = level > 0 && href === curHash; // section headers only navigate
  return el("a", { class: `node l${level}${on ? " on" : ""}`, href, "aria-current": on ? "page" : null }, ic ? icon(ic) : null, el("span", {}, label), count !== undefined ? el("span", { class: "cnt" }, `(${count})`) : null);
}

function renderNav() {
  const hosts = (DASH && DASH.hosts) || [];
  const c = { running: 0, success: 0, warning: 0, failed: 0 };
  JOBS24.forEach((j) => { const k = active(j) ? "running" : j.status === "missed" ? "failed" : j.status; if (k in c) c[k]++; });
  let head, kids;
  if (curWs === "home") {
    head = "Home";
    kids = [
      node(0, "job", "Jobs", "#/"), node(1, "job", "Backup", "#/", hosts.length),
      node(0, "disk", "Backups", "#/backups"), node(1, "disk", "Disk", "#/backups", hosts.reduce((a, h) => a + h.snapshots, 0)),
      hosts.map((h) => node(2, "host", h.name, `#/host/${enc(h.name)}`)),
      node(0, "history", "Last 24 hours", "#/history?f=24h"),
      node(1, null, "Running", "#/history?f=running", c.running), node(1, null, "Success", "#/history?f=success", c.success),
      node(1, null, "Warning", "#/history?f=warning", c.warning), node(1, null, "Failed", "#/history?f=failed", c.failed),
    ];
  } else if (curWs === "history") {
    head = "History";
    kids = [node(0, "history", "Jobs", "#/history"), node(1, "list", "All sessions", "#/history"), node(1, "job", "Backup", "#/history?k=backup"), node(1, "restore", "Restore", "#/history?k=restore"),
      node(1, "shield", "Maintenance", "#/history?k=maintenance"), node(1, "list", "Other", "#/history?k=other")];
  } else if (curWs === "health") {
    head = "Health";
    kids = [node(0, "health", "Health", "#/health"), node(1, "shield", "Repository health", "#/health")];
  } else {
    head = "Settings";
    kids = [node(0, "gear", "Settings", "#/settings/general"), node(1, "gear", "General", "#/settings/general"), node(1, "mail", "E-mail alerts", "#/settings/mail"),
      node(1, "user", "Users", "#/settings/users"), node(1, "key", "Repository key", "#/settings/key"), node(1, "list", "Audit log", "#/settings/audit")];
  }
  $("#treehead").textContent = head;
  $("#tree").replaceChildren(...kids.flat());
  $("#ws").replaceChildren(...WS.map(([k, label, ic, href]) => el("a", { class: "wsbtn" + (k === curWs ? " on" : ""), href, role: "tab", "aria-selected": k === curWs ? "true" : "false" }, icon(ic), label)));
  renderStatus();
}

function renderStatus() {
  const d = DASH;
  const kids = [el("span", { class: "ok" }, "● Connected"), el("span", {}, `${ME.user} (${ME.role})`), el("span", {}, `v${ME.version}`)];
  if (d) {
    const bad = d.hosts.filter((h) => h.status.state === "red").length;
    kids.push(el("span", {}, `Repository: ${fmtBytes(d.disk.repo)}`), el("span", {}, `Disk free: ${fmtBytes(d.disk.free)} of ${fmtBytes(d.disk.total)}`),
      el("span", {}, `Hosts: ${d.hosts.length}${bad ? ` · ${bad} failing` : ""}`));
  }
  $("#status").replaceChildren(...kids);
}

async function refreshNav() {
  try {
    const [d, jobs] = await Promise.all([api("GET", "/api/dashboard"), api("GET", "/api/jobs?limit=300")]);
    DASH = d;
    const since = now() - 86400;
    JOBS24 = jobs.filter((j) => active(j) || (j.finished || j.created) > since);
    renderNav();
  } catch (_) { /* login prompt or toast already shown */ }
}
setInterval(() => { if (ME && !document.hidden && !$("#dlg").open) refreshNav(); }, 15000);

// ---------- dialogs ----------
function dialog(title, fields, submitLabel, onSubmit) {
  const d = $("#dlg"), f = $("#dlgform");
  f.replaceChildren(el("h2", {}, title), el("div", { class: "dbody" }, ...fields),
    el("div", { class: "dfoot" },
      submitLabel ? el("button", { type: "submit", value: "ok" }, submitLabel) : null,
      el("button", { type: "button", class: "ghost", onclick: () => d.close() }, submitLabel ? "Cancel" : "Close")));
  f.onsubmit = async (ev) => {
    ev.preventDefault();
    try { await onSubmit(f); d.close(); } catch (e) { toast(e.message, true); }
  };
  d.showModal();
}
const field = (label, input) => el("label", {}, el("span", {}, label), input);

// Multi-step wizard. steps: [{name, title, lead, body: Node, check?: () => void (throw to stay)}]; summary(): Node
function wizard(title, steps, summary, finishLabel, onFinish) {
  const d = $("#dlg"), f = $("#dlgform");
  const all = [...steps, { name: "Summary", title: "Summary", lead: "Review the settings and press " + finishLabel + ".", body: null }];
  let i = 0;
  const next = () => { try { if (all[i].check) all[i].check(); i++; draw(); } catch (e) { toast(e.message, true); } };
  const draw = () => {
    const s = all[i], last = i === all.length - 1;
    f.replaceChildren(el("h2", {}, title),
      el("div", { class: "wiz" },
        el("ol", {}, all.map((x, k) => el("li", { class: k === i ? "on" : k < i ? "done" : "" }, x.name))),
        el("div", { class: "wbody" }, el("h3", {}, s.title), el("p", { class: "lead" }, s.lead), last ? summary() : s.body)),
      el("div", { class: "dfoot" },
        el("button", { type: "button", class: "ghost", disabled: i === 0, onclick: () => { i--; draw(); } }, "< Previous"),
        last ? el("button", { type: "submit" }, finishLabel) : el("button", { type: "button", onclick: next }, "Next >"),
        el("button", { type: "button", class: "ghost", onclick: () => d.close() }, "Cancel")));
    // Keep keyboard users in the dialog: focus the first field, else the primary button.
    (f.querySelector(".wbody input, .wbody select") || f.querySelector(".dfoot button:not(.ghost)")).focus();
  };
  f.onsubmit = async (ev) => {
    ev.preventDefault();
    if (i < all.length - 1) { next(); return; } // implicit submit (Enter) on a step
    try { await onFinish(); d.close(); } catch (e) { toast(e.message, true); }
  };
  draw();
  d.showModal();
}

// ---------- login ----------
function showLogin() {
  if (!ME && $("#loginroot").firstChild) return; // already showing: keep typed credentials
  ME = null; // stops the authenticated polling
  GEN++; // late page responses must not render
  $("#app").hidden = true;
  clearInterval(refreshTimer);
  const u = el("input", { autocomplete: "username", required: true });
  const p = el("input", { type: "password", autocomplete: "current-password", required: true });
  $("#loginroot").replaceChildren(el("form", { class: "login", onsubmit: async (e) => {
    e.preventDefault();
    try { await api("POST", "/api/login", { user: u.value, pass: p.value }); await boot(); } catch (err) { toast(err.message, true); }
  } }, el("h1", {}, "rbackup"), el("p", {}, "Backup console"), field("User", u), field("Password", p), el("button", { type: "submit" }, "Log in")));
  u.focus();
}

$("#logout").onclick = async () => { await api("POST", "/api/logout"); ME = null; showLogin(); };
$("#navtoggle").onclick = () => $("#app").classList.toggle("navopen");

// ---------- grid helper ----------
// cols: [[header, cell(row) => node, "num"?]]; key(row) identifies the selection; open(row) on double click / Enter.
function grid(rows, cols, { key, selected, onSelect, open, empty }) {
  if (!rows.length) return el("div", { class: "empty" }, empty || "Nothing here.");
  const trs = rows.map((r) => {
    const tr = el("tr", { tabindex: 0, class: key && key(r) === selected ? "sel" : "", "aria-selected": key && key(r) === selected ? "true" : "false",
      onclick: () => select(tr, r), ondblclick: () => open && open(r),
      onkeydown: (e) => {
        if (e.target !== tr) return; // keys on nested buttons/checkboxes are theirs
        if (e.key === "Enter" && open) open(r);
        else if (e.key === "ArrowDown" && tr.nextElementSibling) { e.preventDefault(); tr.nextElementSibling.focus(); tr.nextElementSibling.click(); }
        else if (e.key === "ArrowUp" && tr.previousElementSibling) { e.preventDefault(); tr.previousElementSibling.focus(); tr.previousElementSibling.click(); }
      } },
    cols.map(([, cell, cls]) => el("td", { class: cls || null }, cell(r))));
    return tr;
  });
  function select(tr, r) {
    trs.forEach((t) => { t.classList.remove("sel"); t.setAttribute("aria-selected", "false"); });
    tr.classList.add("sel"); tr.setAttribute("aria-selected", "true");
    if (onSelect) onSelect(r);
  }
  return el("table", { class: "grid" }, el("thead", {}, el("tr", {}, cols.map(([h, , cls]) => el("th", { class: cls || null }, h)))), el("tbody", {}, trs));
}

// ---------- host actions (ribbon) ----------
async function hostRun(name, full) { await act(() => api("POST", `/api/hosts/${enc(name)}/run`, { full }), full ? "Active full backup queued" : "Incremental backup queued"); route(); }
async function hostToggle(name) {
  const h = await api("GET", "/api/hosts/" + enc(name));
  await act(() => api("PUT", "/api/hosts/" + enc(name), {
    schedule: h.schedule, tz: h.tz, retention: h.retention, full_day: h.full_day, paused: !h.paused,
    includes: h.includes, excludes: h.excludes, stop_services: h.stop_services,
  }), h.paused ? "Job enabled" : "Job disabled");
  route();
}
function hostRemove(name) {
  dialog("Delete job", [el("p", {}, `Remove host ${name}? This is only possible when it has no restore points left.`)], "Delete", async () => {
    await api("DELETE", "/api/hosts/" + enc(name)); SEL.host = null; location.hash = "#/";
  });
}
async function stopJob(id) { await act(() => api("POST", `/api/jobs/${id}/cancel`), "Stop requested"); route(); }

function hostRibbon(h) {
  const a = isAdmin(), n = h && h.name, s = h && h.status;
  const run = s && s.active, failed = s && s.last_job && ["failed", "missed", "warning"].includes(s.last_job.status);
  return [
    ["Job control", [
      { icon: "play", label: "Start", off: !a || !n || run, on: () => hostRun(n, false) },
      { icon: "full", label: "Active Full", off: !a || !n || run, on: () => hostRun(n, true) },
      { icon: "stop", label: "Stop", off: !a || !run, on: () => stopJob(s.active.id) },
      { icon: "retry", label: "Retry", off: !a || !n || run || !failed, on: () => hostRun(n, false) },
    ]],
    ["Manage job", [
      { icon: "edit", label: "Edit", off: !n, href: n ? `#/host/${enc(n)}/config` : null },
      { icon: "power", label: h && h.paused ? "Enable" : "Disable", off: !a || !n, on: () => hostToggle(n) },
      { icon: "trash", label: "Delete", danger: true, off: !a || !n, on: () => hostRemove(n) },
    ]],
    ["Restore", [{ icon: "restore", label: "Restore points", off: !n, href: n ? `#/host/${enc(n)}` : null }]],
    ["Agent", [
      { icon: "download", label: "Update agent", off: !a || !n, on: () => act(() => api("POST", `/api/hosts/${enc(n)}/update-agent`), "Agent update queued").then(route) },
      { icon: "db", label: "Detect DBs", off: !a || !n, on: () => act(() => api("POST", `/api/hosts/${enc(n)}/detect`), "Detection queued").then(route) },
      { icon: "key", label: "Enroll token", off: !a || !n, on: async () => { const r = await act(() => api("POST", `/api/hosts/${enc(n)}/token`)); showEnroll(n, r.token); } },
    ]],
    a ? ["New", [{ icon: "add", label: "Add host", on: addHost }]] : null,
  ];
}

function addHost() {
  const n = el("input", { required: true, pattern: "[A-Za-z0-9_.\\-]+", placeholder: "e.g. web-01" });
  wizard("New backup job", [
    { name: "Name", title: "Name", lead: "Type a name for the host. One backup job is created per host.", body: field("Host name", n),
      check: () => { if (!n.reportValidity()) throw new Error("enter a valid host name"); } },
  ], () => el("dl", { class: "summary" }, el("dt", {}, "Host"), el("dd", {}, n.value), el("dt", {}, "Next step"), el("dd", {}, "run the enroll command on the host")),
  "Create", async () => {
    const r = await api("POST", "/api/hosts", { name: n.value });
    SEL.host = r.name;
    showEnroll(r.name, r.token);
    route();
  });
}

function showEnroll(name, token) {
  // Agents must reach the server directly, not through a reverse proxy with SSO in front.
  const server = (ME && ME.agent_url) || location.origin;
  const cmd = `curl -fsS "${server}/agent/binary?arch=$(uname -m)" -o /usr/local/bin/rbackup && chmod 755 /usr/local/bin/rbackup && rbackup enroll ${server} ${token}`;
  setTimeout(() => dialog("Enroll " + name, [
    el("p", {}, "Run as root on the host (or use scripts/deploy-agent.sh), then install the service unit from deploy/:"),
    el("textarea", { readonly: true, onclick: (e) => e.target.select() }, cmd),
    el("p", { class: "muted" }, "The token works once."),
  ], null, async () => {}), 50);
}

// ---------- session details (bottom pane / job page) ----------
function logRows(text) {
  return (text || "").split("\n").filter(Boolean).map((l) => {
    const m = l.match(/^(\d\d:\d\d:\d\d) (.*)$/);
    const msg = m ? m[2] : l;
    const s = /\b(error|failed|fail)\b/i.test(msg) ? "failed" : /\bwarn(ing)?\b/i.test(msg) ? "warning" : "success";
    return el("tr", {}, el("td", {}, el("span", { class: "st" }, statusIcon(s))), el("td", { class: "t" }, m ? m[1] : ""), el("td", { class: "wrap" }, msg));
  });
}

function session(j, { full } = {}) {
  let result = null;
  try { result = j.result ? JSON.parse(j.result) : null; } catch (_) { /* plain text */ }
  const warnings = (result && result.warnings) || [];
  const end = j.finished || (j.status === "running" ? now() : 0);
  const pm = (j.progress || "").match(/(\d+(?:\.\d+)?)\s*%/);
  const pct = !active(j) && j.status !== "cancelled" ? 100 : pm ? Number(pm[1]) : null;
  const elapsed = j.started && end ? end - j.started : 0;
  const rate = j.bytes_new && elapsed ? fmtBytes(j.bytes_new / elapsed) + "/s" : "–";
  const pcls = j.status === "failed" || j.status === "missed" ? " fail" : j.status === "warning" ? " warn" : j.status === "running" && pct === null ? " indet" : "";
  const rows = logRows(j.log);
  const logTable = el("div", { class: "logwrap" }, rows.length ? el("table", { class: "log" }, el("tbody", {}, rows)) : el("div", { class: "empty" }, "No log yet."));
  const out = el("div", { class: "sess" },
    el("h2", {}, statusIcon(jst(j)), `${kind(j.kind)}: ${j.host}`, el("span", { class: "muted" }, `· session #${j.id} · `),
      full ? null : el("a", { href: "#/job/" + j.id }, "open session")),
    el("div", { class: `prog${pcls}`, role: "progressbar", "aria-valuemin": 0, "aria-valuemax": 100, "aria-valuenow": pct === null ? null : pct },
      el("div", { style: `width:${pct === null ? 0 : pct}%` })),
    el("div", { class: "sessgrid" },
      el("section", {}, el("h3", {}, "Summary"), el("dl", { class: "kv" },
        el("dt", {}, "Status"), el("dd", {}, st(jst(j), LABEL[j.status] || j.status)),
        el("dt", {}, "Start time"), el("dd", {}, fmtTime(j.started)), el("dt", {}, "End time"), el("dd", {}, fmtTime(j.finished)),
        el("dt", {}, "Duration"), el("dd", {}, dur(j.started, end)))),
      el("section", {}, el("h3", {}, "Data"), el("dl", { class: "kv" },
        el("dt", {}, "Transferred"), el("dd", {}, fmtBytes(j.bytes_new)), el("dt", {}, "Processing rate"), el("dd", {}, rate),
        el("dt", {}, "Restore point"), el("dd", {}, result && result.snapshot ? el("a", { href: `#/snap/${enc(j.host)}/${enc(result.snapshot)}` }, snapId(result.snapshot)) : "–"))),
      el("section", {}, el("h3", {}, "Status"), el("dl", { class: "kv" },
        el("dt", {}, "Progress"), el("dd", {}, active(j) ? j.progress || "pending" : "Completed"), el("dt", {}, "Warnings"), el("dd", {}, warnings.length),
        el("dt", {}, "Started by"), el("dd", {}, j.user || "scheduler")))),
    j.error ? el("div", { class: "panel" }, st("failed", "Error:"), " ", j.error) : null,
    warnings.length ? el("details", { class: "panel" }, el("summary", {}, `${warnings.length} warnings`), el("div", { class: "warnlist mono" }, warnings.map((w) => el("div", {}, w)))) : null,
    logTable,
    full ? [el("h2", {}, "Parameters"), el("pre", { class: "log" }, j.params)] : null);
  setTimeout(() => { logTable.scrollTop = logTable.scrollHeight; });
  return out;
}

// ---------- home: backup jobs grid ----------
async function pageHome() {
  const g = GEN;
  const d = await api("GET", "/api/dashboard");
  if (g !== GEN) return;
  DASH = d;
  renderNav();
  const hosts = d.hosts;
  if (!hosts.some((h) => h.name === SEL.host)) SEL.host = hosts.length ? hosts[0].name : null;
  const bottom = el("div", { class: "bottom" });
  const fillDetails = async (h) => {
    const tok = ++SELTOK;
    const s = h && h.status;
    const id = s && ((s.active && s.active.id) || (s.last_job && s.last_job.id));
    if (!id) { bottom.replaceChildren(el("div", { class: "empty" }, h ? "No sessions yet for this job." : "Select a job.")); return; }
    try { const j = await api("GET", "/api/jobs/" + id); if (tok === SELTOK) bottom.replaceChildren(session(j)); } catch (_) { /* toast shown */ }
  };
  const pick = (h) => { SEL.host = h.name; ribbon(hostRibbon(h)); fillDetails(h); };
  const table = grid(hosts, [
    ["Name", (h) => el("span", { class: "nm" }, icon("host"), h.name)],
    ["Type", () => "Linux agent backup"],
    ["Status", (h) => (h.status.active ? st("running", h.status.active.progress || "Pending") : h.paused ? st("paused", "Disabled") : !h.enrolled ? st("idle", "Not enrolled") : h.status.online ? "Stopped" : st("warning", "Agent offline"))],
    ["Last result", (h) => (h.status.last_job ? st(h.status.last_job.status) : "–")],
    ["Last success", (h) => ago(h.status.last_ok)],
    ["Next run", (h) => nextRun(h)],
    ["Restore points", (h) => h.snapshots, "num"],
    ["Latest size", (h) => fmtBytes(h.size), "num"],
    ["Stored (new data)", (h) => fmtBytes(h.stored), "num"],
    ["Agent", (h) => el("span", { class: "muted" }, h.agent_version || "–")],
  ], { key: (h) => h.name, selected: SEL.host, onSelect: pick, open: (h) => (location.hash = "#/host/" + enc(h.name)), empty: "No backup jobs yet. Press Add host." });
  const sel = hosts.find((h) => h.name === SEL.host) || null;
  ribbon(hostRibbon(sel));
  const lv = d.last_verify;
  if (!render(g, el("div", { class: "split" },
    el("div", { class: "top" },
      el("div", { class: "viewhead" }, el("h1", {}, "Jobs · Backup"),
        el("span", { class: "muted" }, `${hosts.filter((h) => h.status.state === "green").length} of ${hosts.length} OK · last verify ${lv ? `${lv.bad} bad / ${lv.checked} (${ago(lv.ts)})` : "never"}`)),
      table),
    bottom))) return;
  fillDetails(sel);
  autoRefresh(pageHome, 10000, g);
}

// ---------- backups (restore points per host) ----------
async function pageBackups() {
  const g = GEN;
  const d = await api("GET", "/api/dashboard");
  if (g !== GEN) return;
  DASH = d;
  renderNav();
  if (!d.hosts.some((h) => h.name === SEL.host)) SEL.host = d.hosts.length ? d.hosts[0].name : null;
  const sel = () => d.hosts.find((h) => h.name === SEL.host);
  const rb = () => ribbon([["Restore", [
    { icon: "restore", label: "Restore points", off: !SEL.host, href: SEL.host ? `#/host/${enc(SEL.host)}` : null },
    { icon: "folder", label: "Browse latest", off: !sel() || !sel().snapshots, on: async () => {
      const host = SEL.host; // selection may change while the request runs
      const snaps = await act(() => api("GET", `/api/hosts/${enc(host)}/snapshots`));
      if (snaps.length) location.hash = `#/snap/${enc(host)}/${enc(snaps[0].id)}?/`;
    } },
  ]]]);
  rb();
  render(g, el("div", { class: "page", style: "padding:0" },
    el("div", { class: "viewhead" }, el("h1", {}, "Backups · Disk"), el("span", { class: "muted" }, `Repository ${fmtBytes(d.disk.repo)} · ${fmtBytes(d.disk.free)} free`)),
    grid(d.hosts, [
      ["Job / host", (h) => el("span", { class: "nm" }, icon("host"), h.name)],
      ["Restore points", (h) => h.snapshots, "num"],
      ["Last success", (h) => (h.status.last_ok ? fmtTime(h.status.last_ok) : "never")],
      ["Latest size", (h) => fmtBytes(h.size), "num"],
      ["Stored (new data)", (h) => fmtBytes(h.stored), "num"],
      ["Health", (h) => st(h.status.state, { green: "OK", yellow: "Warning", red: "Failing", paused: "Disabled" }[h.status.state])],
    ], { key: (h) => h.name, selected: SEL.host, onSelect: (h) => { SEL.host = h.name; rb(); }, open: (h) => (location.hash = "#/host/" + enc(h.name)), empty: "No backups yet." })));
  clearInterval(refreshTimer);
}

// ---------- history ----------
const OTHER = ["detect", "update", "dbrestore"];
async function pageHistory(q) {
  const g = GEN;
  const list = await api("GET", "/api/jobs?limit=500");
  if (g !== GEN) return;
  const f = q.get("f"), k = q.get("k"), since = now() - 86400;
  let rows = list;
  if (f) rows = rows.filter((j) => (active(j) || (j.finished || j.created) > since) &&
    (f === "24h" || (f === "running" ? active(j) : f === "failed" ? ["failed", "missed"].includes(j.status) : j.status === f)));
  if (k) rows = rows.filter((j) => (k === "other" ? OTHER.includes(j.kind) : j.kind === k));
  const term = q.get("q") || "";
  if (term) rows = rows.filter((j) => `${j.host} ${j.kind} ${j.status} ${j.error || ""}`.toLowerCase().includes(term.toLowerCase()));
  if (!rows.some((j) => j.id === SEL.job)) SEL.job = rows.length ? rows[0].id : null;
  const bottom = el("div", { class: "bottom" });
  const fill = async (id) => {
    const tok = ++SELTOK;
    if (!id) { bottom.replaceChildren(el("div", { class: "empty" }, "Select a session.")); return; }
    try { const j = await api("GET", "/api/jobs/" + id); if (tok === SELTOK) bottom.replaceChildren(session(j)); } catch (_) { /* toast shown */ }
  };
  const rb = (j) => ribbon([["Session", [
    { icon: "job", label: "Open", off: !j, href: j ? "#/job/" + j.id : null },
    { icon: "stop", label: "Stop", off: !isAdmin() || !j || !active(j), on: () => stopJob(j.id) },
    { icon: "host", label: "Show job", off: !j || j.host === "-", href: j && j.host !== "-" ? "#/host/" + enc(j.host) : null },
  ]]]);
  const title = f ? { "24h": "Last 24 hours", running: "Running", success: "Success", warning: "Warning", failed: "Failed" }[f] : k ? `Jobs · ${k[0].toUpperCase() + k.slice(1)}` : "All sessions";
  const search = el("input", { type: "search", placeholder: "Filter sessions…", "aria-label": "Filter sessions", value: term,
    onchange: () => { q.set("q", search.value); location.hash = "#/history?" + q.toString(); } });
  rb(rows.find((j) => j.id === SEL.job));
  render(g, el("div", { class: "split" },
    el("div", { class: "top" },
      el("div", { class: "viewhead" }, el("h1", {}, title), el("span", { class: "muted" }, `${rows.length} sessions`), search),
      grid(rows, [
        ["Job", (j) => el("span", { class: "nm" }, icon(j.kind === "restore" || j.kind === "dbrestore" ? "restore" : j.kind === "maintenance" ? "shield" : "job"), j.host)],
        ["Session type", (j) => kind(j.kind)],
        ["Status", (j) => st(jst(j))],
        ["Start time", (j) => fmtTime(j.started || j.created)],
        ["End time", (j) => fmtTime(j.finished)],
        ["Duration", (j) => dur(j.started, j.finished || (j.status === "running" ? now() : 0))],
        ["Transferred", (j) => (j.bytes_new ? fmtBytes(j.bytes_new) : "–"), "num"],
        ["Details", (j) => el("span", { class: "muted" }, (j.error || j.progress || "").slice(0, 120))],
      ], { key: (j) => j.id, selected: SEL.job, onSelect: (j) => { SEL.job = j.id; rb(j); fill(j.id); }, open: (j) => (location.hash = "#/job/" + j.id), empty: "No sessions match." })),
    bottom));
  fill(SEL.job);
  autoRefresh(() => pageHistory(q), 8000, g);
}

async function pageJob(id) {
  const g = GEN;
  const j = await api("GET", "/api/jobs/" + id);
  if (g !== GEN) return;
  ribbon([["Session", [
    { icon: "stop", label: "Stop", off: !isAdmin() || !active(j), on: () => stopJob(j.id) },
    { icon: "host", label: "Show job", off: j.host === "-", href: j.host !== "-" ? "#/host/" + enc(j.host) : null },
    { icon: "history", label: "History", href: "#/history" },
  ]]]);
  render(g, el("div", { class: "page", style: "padding:0" }, session(j, { full: true })));
  if (active(j)) autoRefresh(() => pageJob(id), 3000, g); else if (g === GEN) clearInterval(refreshTimer);
}

// ---------- host (job properties + restore points) ----------
const DAYS = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "never (always incremental)"];

async function pageHost(name, tab) {
  const g = GEN;
  tab = tab || "snapshots";
  SEL.host = name;
  const h = await api("GET", "/api/hosts/" + enc(name));
  if (g !== GEN) return;
  const s = h.status;
  ribbon(hostRibbon(Object.assign({ name }, h)));
  const tabs = el("div", { class: "tabs" }, ...[["snapshots", "Restore points"], ["jobs", "Sessions"], ["config", "Job settings"], ["dbs", "Databases & services"]].map(([k, t]) =>
    el("a", { href: `#/host/${enc(name)}/${k}`, class: k === tab ? "on" : "" }, t)));
  const info = el("div", { class: "cards" },
    card("Agent", h.enrolled ? (s.online ? "Online" : "Offline") : "Not enrolled", el("div", { class: "muted" }, `${h.agent_hostname || ""} ${h.agent_version || ""} · seen ${ago(h.last_seen)}`)),
    card("Last success", ago(s.last_ok), s.last_job ? el("div", {}, st(s.last_job.status)) : null),
    card("Schedule", h.paused ? "Disabled" : (h.schedule ? `Daily ${h.schedule}` : "Manual only"), el("div", { class: "muted" }, `${h.tz || h.default_tz} · full: ${DAYS[h.full_day]}`)),
    card("Retention", `${h.retention} restore points`),
    s.active ? card("Active session", st("running", s.active.kind), el("div", { class: "muted" }, s.active.progress || "pending")) : null);
  let body;
  if (tab === "snapshots") body = await hostSnapshots(name);
  else if (tab === "jobs") body = await hostJobs(name);
  else if (tab === "config") body = hostConfig(name, h);
  else body = hostDbs(name, h);
  if (!render(g, el("div", { class: "page" }, el("h1", {}, statusIcon(s.state), name, el("span", { class: "muted" }, "· Linux agent backup")), info, tabs, body))) return;
  // Refresh only while something runs: re-rendering swaps inputs out from under the pointer.
  if (tab !== "config" && s.active) autoRefresh(() => pageHost(name, tab), 5000, g); else clearInterval(refreshTimer);
}
const card = (k, v, extra) => el("div", { class: "card" }, el("div", { class: "k" }, k), el("div", { class: "v" }, v), extra);

async function hostJobs(name) {
  const list = await api("GET", "/api/jobs?host=" + enc(name));
  return grid(list, [
    ["#", (j) => j.id, "num"], ["Session type", (j) => kind(j.kind)], ["Status", (j) => st(jst(j))],
    ["Start time", (j) => fmtTime(j.started || j.created)], ["Duration", (j) => dur(j.started, j.finished)],
    ["Transferred", (j) => (j.bytes_new ? fmtBytes(j.bytes_new) : "–"), "num"], ["Details", (j) => el("span", { class: "muted" }, (j.error || j.progress || "").slice(0, 120))],
  ], { key: (j) => j.id, open: (j) => (location.hash = "#/job/" + j.id), onSelect: () => {}, empty: "No sessions yet." });
}

async function hostSnapshots(name) {
  const snaps = await api("GET", `/api/hosts/${enc(name)}/snapshots`);
  return grid(snaps, [
    ["Restore point", (sn) => el("a", { class: "nm", href: `#/snap/${enc(name)}/${enc(sn.id)}?/` }, icon(sn.kind === "full" ? "full" : "restore"), snapId(sn.id))],
    ["Type", (sn) => (sn.kind === "full" ? "Full" : "Increment")],
    ["Duration", (sn) => dur(sn.started, sn.finished)],
    ["Files", (sn) => sn.files, "num"], ["Size", (sn) => fmtBytes(sn.size), "num"], ["New data", (sn) => fmtBytes(sn.bytes_new), "num"],
    ["DB dumps", (sn) => sn.dbs, "num"], ["Warnings", (sn) => sn.warnings, "num"],
    ["Test restore", (sn) => (sn.verify ? st(/^ok/i.test(sn.verify) ? "success" : "failed", el("span", { class: "trunc", title: sn.verify }, sn.verify)) : "–")],
    ["", (sn) => {
      const i = snaps.indexOf(sn);
      return el("span", { class: "row", style: "gap:2px;flex-wrap:nowrap" },
        el("button", { class: "icon", title: sn.protected ? "Protected from pruning: click to unprotect" : "Protect from pruning", "aria-label": "Toggle protection", disabled: !isAdmin(),
          onclick: () => act(() => api("PUT", `/api/snapshots/${enc(name)}/${enc(sn.id)}/protect`, { protected: !sn.protected }), "Saved").then(() => pageHost(name)) }, icon(sn.protected ? "lock" : "unlock")),
        snaps[i + 1] ? el("button", { class: "icon", title: "Compare with the previous restore point", "aria-label": "Compare", onclick: () => (location.hash = `#/diff/${enc(name)}/${enc(snaps[i + 1].id)}/${enc(sn.id)}`) }, icon("compare")) : null,
        isAdmin() ? el("button", { class: "icon", title: "Delete this restore point", "aria-label": "Delete", onclick: () => confirmDelete(name, sn.id) }, icon("trash")) : null);
    }],
  ], { key: (sn) => sn.id, open: (sn) => (location.hash = `#/snap/${enc(name)}/${enc(sn.id)}?/`), onSelect: () => {}, empty: "No restore points yet." });
}

function confirmDelete(name, id) {
  const i = el("input", { required: true, placeholder: id });
  dialog("Delete restore point", [el("p", {}, `Type ${id} to delete it. Data only referenced by it is removed at the next maintenance run.`), field("Confirm", i)], "Delete", async () => {
    if (i.value !== id) throw new Error("confirmation does not match");
    await api("DELETE", `/api/snapshots/${enc(name)}/${enc(id)}`);
    toast("Deleted");
    pageHost(name);
  });
}

const lines = (v) => (v || []).join("\n");
const unlines = (s) => s.split("\n").map((x) => x.trim()).filter(Boolean);

function hostConfig(name, h) {
  const sched = el("input", { value: h.schedule, placeholder: "05:00 (empty = manual only)" });
  const tz = el("input", { value: h.tz, placeholder: h.default_tz });
  const ret = el("input", { type: "number", min: 1, max: 365, value: h.retention });
  const fd = el("select", {}, DAYS.map((d, i) => el("option", { value: i, selected: i === h.full_day }, d)));
  const paused = el("input", { type: "checkbox", checked: !!h.paused });
  const inc = el("textarea", {}, lines(h.includes));
  const exc = el("textarea", {}, lines(h.excludes));
  const stop = el("textarea", {}, lines(h.stop_services));
  const save = el("button", { disabled: !isAdmin(), onclick: () => act(() => api("PUT", "/api/hosts/" + enc(name), {
    schedule: sched.value, tz: tz.value, retention: Number(ret.value), full_day: Number(fd.value), paused: paused.checked,
    includes: unlines(inc.value), excludes: unlines(exc.value), stop_services: unlines(stop.value),
  }), "Saved") }, "Save");
  return el("div", {},
    el("div", { class: "panel" }, el("h2", { style: "margin-top:0" }, "Schedule"),
      el("div", { class: "form2" }, field("Run the job daily at (HH:MM)", sched), field("Time zone", tz), field("Active full backup day", fd), field("Restore points to keep", ret)),
      el("label", { class: "row" }, paused, " Disabled (no scheduled runs)")),
    el("div", { class: "panel" }, el("h2", { style: "margin-top:0" }, "Objects"),
      el("div", { class: "form2" }, field("Include paths (one per line)", inc), field("Extra exclude paths (one per line, *suffix allowed)", exc)),
      el("p", { class: "muted" }, "Always excluded: " + (h.default_excludes || []).join(", ") + ", plus pseudo/network filesystems, swap files and raw data directories of successfully dumped databases.")),
    el("div", { class: "panel" }, el("h2", { style: "margin-top:0" }, "Application-aware processing"),
      field("Stop during backup (fallback for data without a consistent online dump: container or systemd unit names, one per line)", stop)),
    el("div", { class: "row" }, save));
}

function hostDbs(name, h) {
  const d = h.detect || {};
  const dbs = d.dbs || [];
  return el("div", {},
    el("p", { class: "muted" }, "Databases are detected automatically before each backup and dumped consistently (pg_dumpall, mysqldump/mariadb-dump, mongodump, Redis BGSAVE, SQLite online backup). Use Detect DBs in the ribbon to refresh."),
    grid(dbs, [["Engine", (x) => el("span", { class: "nm" }, icon("db"), x.engine)], ["Container", (x) => x.container || "native"], ["Method", (x) => x.method],
      ["Raw data dir (excluded after dump)", (x) => el("span", { class: "mono" }, x.data_dir || "–")]], { empty: "No databases detected (yet)." }),
    d.containers ? el("div", {}, el("h2", {}, "Running containers"), el("p", { class: "mono" }, d.containers.join(", "))) : null);
}

// ---------- restore point browser (file-level restore) ----------
async function pageSnap(host, id, path) {
  const g = GEN;
  path = path || "/";
  const [info, ls] = await Promise.all([api("GET", `/api/snapshots/${enc(host)}/${enc(id)}`), api("GET", `/api/snapshots/${enc(host)}/${enc(id)}/ls?path=${enc(path)}`)]);
  if (g !== GEN) return;
  const selected = new Set();
  const parts = path.split("/").filter(Boolean);
  const href = (p) => `#/snap/${enc(host)}/${enc(id)}?${p.split("/").map(enc).join("/") || "/"}`;
  const crumbs = el("span", { class: "crumbs" }, el("a", { href: href("/") }, host + ":/"),
    parts.map((p, i) => [el("a", { href: href("/" + parts.slice(0, i + 1).join("/")) }, p), "/"]));
  const dl = (p, fmt) => `/api/snapshots/${enc(host)}/${enc(id)}/download?path=${enc(p)}${fmt ? "&fmt=" + fmt : ""}`;
  const a = isAdmin();
  ribbon([
    ["Restore", [
      { icon: "restore", label: "Restore…", off: !a, on: () => restoreWizard(host, id, selected.size ? [...selected] : [path]) },
    ]],
    ["Copy to", [
      { icon: "download", label: "Folder .zip", off: !a, href: a ? dl(path, "zip") : null },
      { icon: "download", label: "Folder .tar.zst", off: !a, href: a ? dl(path) : null },
    ]],
    ["Navigate", [
      { icon: "up", label: "Up", off: !parts.length, href: parts.length ? href("/" + parts.slice(0, -1).join("/")) : null },
      { icon: "host", label: "Back to job", href: `#/host/${enc(host)}` },
    ]],
  ]);
  const q = el("input", { type: "search", placeholder: "Search file names in this restore point…", "aria-label": "Search file names", style: "min-width:340px" });
  const results = el("div");
  const doSearch = async () => {
    const r = await act(() => api("GET", `/api/snapshots/${enc(host)}/${enc(id)}/search?q=${enc(q.value)}`));
    results.replaceChildren(el("div", { class: "panel" }, el("b", {}, `${r.items.length} matches${r.items.length === 500 ? " (first 500)" : ""}`),
      r.items.map((e) => el("div", { class: "mono" }, el("a", { href: href(e.kind === "d" ? e.path : e.path.replace(/\/[^/]*$/, "") || "/") }, e.path), e.kind === "f" ? " (" + fmtBytes(e.size) + ")" : ""))));
  };
  q.addEventListener("keydown", (e) => { if (e.key === "Enter") doSearch(); });
  const dbs = info.dbs || [];
  const table = grid(ls.items, [
    ["", (e) => el("input", { type: "checkbox", "aria-label": "Select " + e.path, onclick: (ev) => ev.stopPropagation(), onchange: (ev) => (ev.target.checked ? selected.add(e.path) : selected.delete(e.path)) })],
    ["Name", (e) => {
      const nm = e.path.split("/").pop();
      return e.kind === "d" ? el("a", { class: "nm", href: href(e.path) }, icon("folder"), nm)
        : el("span", { class: "nm" }, icon(e.kind === "l" ? "link" : "file"), e.kind === "l" ? `${nm} → ${e.target}` : nm);
    }],
    ["Size", (e) => (e.kind === "f" ? fmtBytes(e.size) : ""), "num"],
    ["Mode", (e) => el("span", { class: "mono" }, e.mode !== undefined ? (e.mode & 0o7777).toString(8) : "")],
    ["Owner", (e) => (e.uid !== undefined ? `${e.uid}:${e.gid}` : "")],
    ["Modified", (e) => fmtTime(e.mtime)],
    ["", (e) => (e.kind !== "l" && a ? el("a", { class: "btn ghost", href: dl(e.path, e.kind === "d" ? "" : null), title: e.kind === "d" ? "Download folder as .tar.zst" : "Download file", "aria-label": "Download" }, icon("download")) : "")],
  ], { key: (e) => e.path, open: (e) => { if (e.kind === "d") location.hash = href(e.path); }, onSelect: () => {}, empty: "Empty folder" });
  render(g, el("div", { class: "page" },
    el("h1", {}, icon("restore"), `${host} · ${snapId(id)}`),
    el("p", { class: "muted" }, `${info.kind === "full" ? "Full" : "Incremental"} restore point · ${info.entries} entries · parent ${info.parent ? snapId(info.parent) : "none"}`),
    info.warnings.length ? el("details", { class: "panel" }, el("summary", {}, `${info.warnings.length} warnings during this backup`), el("div", { class: "warnlist mono" }, info.warnings.map((w) => el("div", {}, w)))) : null,
    dbs.length ? el("div", { class: "panel" }, el("h2", { style: "margin-top:0" }, "Database dumps"), grid(dbs, [
      ["Dump", (d) => el("span", { class: "nm mono" }, icon("db"), d.path)], ["Size", (d) => fmtBytes(d.size), "num"],
      ["", (d) => el("span", { class: "row", style: "flex-wrap:nowrap" },
        a ? el("a", { class: "btn ghost", href: dl(d.path) }, "Download") : null,
        a ? el("button", { class: "ghost", onclick: () => dbRestoreWizard(host, id, d.path) }, "Restore to database…") : null)],
    ], {})) : null,
    el("div", { class: "row", style: "margin-bottom:8px" }, q, el("button", { class: "ghost", onclick: doSearch }, "Search")),
    results,
    el("h2", {}, crumbs),
    el("p", { class: "muted" }, "Tick entries and press Restore… to restore only those; otherwise the current folder is restored."),
    table));
  clearInterval(refreshTimer);
}

async function hostNames() { return (await api("GET", "/api/hosts")).map((h) => h.name); }

async function restoreWizard(host, id, paths) {
  const names = await hostNames();
  const th = el("select", {}, names.map((n) => el("option", { value: n, selected: n === host }, n)));
  const mode = el("select", {}, el("option", { value: "alt" }, "Restore to a new location"), el("option", { value: "orig" }, "Restore to the original location"));
  const tp = el("input", { placeholder: "/var/tmp/rbackup-restore", value: "/var/tmp/rbackup-restore" });
  const tpField = field("Target directory (restored paths are placed below it)", tp);
  mode.onchange = () => { tpField.hidden = mode.value === "orig"; };
  const ow = el("select", {}, el("option", { value: "skip" }, "Skip existing files"), el("option", { value: "rename" }, "Keep existing, write restored copy as *.rbackup-restored"), el("option", { value: "overwrite" }, "Overwrite existing files"));
  const target = () => (mode.value === "orig" ? "" : tp.value.trim());
  wizard("File restore", [
    { name: "Restore point", title: "Restore point", lead: "These items are restored from the selected restore point.",
      body: el("div", {}, el("dl", { class: "summary" }, el("dt", {}, "Host"), el("dd", {}, host), el("dt", {}, "Restore point"), el("dd", {}, snapId(id))),
        el("h3", { style: "margin-top:12px" }, `Items (${paths.length})`), el("div", { class: "mono warnlist" }, paths.map((p) => el("div", {}, p)))) },
    { name: "Target", title: "Target", lead: "Choose where to restore the items.", body: el("div", {}, field("Target host", th), field("Restore mode", mode), tpField),
      check: () => { if (mode.value === "alt" && !target().startsWith("/")) throw new Error("target directory must be an absolute path"); } },
    { name: "Options", title: "Options", lead: "Choose how existing files are handled.", body: field("Existing files", ow) },
  ], () => el("dl", { class: "summary" },
    el("dt", {}, "Source"), el("dd", {}, `${host} · ${snapId(id)}`), el("dt", {}, "Items"), el("dd", {}, paths.join(", ")),
    el("dt", {}, "Target host"), el("dd", {}, th.value), el("dt", {}, "Target"), el("dd", {}, target() || "original location"),
    el("dt", {}, "Existing files"), el("dd", {}, ow.selectedOptions[0].textContent)),
  "Restore", async () => {
    const r = await api("POST", "/api/restore", { host, snapshot: id, paths, target_host: th.value, target_path: target(), overwrite: ow.value });
    location.hash = "#/job/" + r.job;
  });
}

async function dbRestoreWizard(host, id, path) {
  const names = await hostNames();
  const th = el("select", {}, names.map((n) => el("option", { value: n, selected: n === host }, n)));
  const guess = path.split("/")[2];
  const ct = el("input", { value: guess === "host" ? "" : guess, placeholder: "container name (empty = native service)" });
  const conf = el("input", { required: true, "aria-label": "Confirmation" });
  const expect = () => `${th.value}/${ct.value.trim() || "native"}`;
  const hint = el("p", {});
  wizard("Database restore", [
    { name: "Dump", title: "Database dump", lead: "This dump is loaded into the target database.",
      body: el("dl", { class: "summary" }, el("dt", {}, "Host"), el("dd", {}, host), el("dt", {}, "Restore point"), el("dd", {}, snapId(id)), el("dt", {}, "Dump"), el("dd", { class: "mono" }, path)) },
    { name: "Target", title: "Target database", lead: "Choose the host and container that run the database.", body: el("div", {}, field("Target host", th), field("Target container", ct)),
      check: () => { hint.textContent = `Type ${expect()} to confirm. The current contents of that database are OVERWRITTEN.`; } },
    { name: "Confirm", title: "Confirmation", lead: "Loading a dump replaces the data in the target database.", body: el("div", {}, hint, field("Confirm", conf)),
      check: () => { if (conf.value.trim() !== expect()) throw new Error("confirmation does not match " + expect()); } },
  ], () => el("dl", { class: "summary" }, el("dt", {}, "Dump"), el("dd", {}, path), el("dt", {}, "Target"), el("dd", {}, expect()), el("dt", {}, "Effect"), el("dd", {}, "overwrites the current contents")),
  "Restore", async () => {
    const r = await api("POST", "/api/dbrestore", { host, snapshot: id, path, target_host: th.value, container: ct.value.trim(), confirm: conf.value.trim() });
    location.hash = "#/job/" + r.job;
  });
}

async function pageDiff(host, a, b) {
  const g = GEN;
  const d = await api("GET", `/api/snapshots/${enc(host)}/${enc(b)}/diff?other=${enc(a)}`);
  if (g !== GEN) return;
  ribbon([["Navigate", [{ icon: "host", label: "Back to job", href: `#/host/${enc(host)}` }]]]);
  const list = (title, items, n) => el("div", { class: "panel" }, el("b", {}, `${title}: ${n}${n > items.length ? ` (first ${items.length})` : ""}`),
    el("div", { class: "warnlist mono" }, items.map((e) => el("div", {}, e.path, e.kind === "f" ? ` (${fmtBytes(e.size)})` : ""))));
  render(g, el("div", { class: "page" }, el("h1", {}, icon("compare"), `${host}: ${snapId(a)} → ${snapId(b)}`),
    list("Added", d.added, d.counts.added), list("Changed", d.changed, d.counts.changed), list("Removed", d.removed, d.counts.removed)));
  clearInterval(refreshTimer);
}

// ---------- health ----------
async function pageHealth() {
  const g = GEN;
  const h = await api("GET", "/api/health");
  if (g !== GEN) return;
  const lv = h.last_verify;
  const a = isAdmin();
  ribbon([["Verify", [
    { icon: "shield", label: "Verify now", off: !a, on: () => act(() => api("POST", "/api/health/verify", { full: false }), "Verification started (sample + test restores)") },
    { icon: "shield", label: "Full verify", off: !a, on: () => act(() => api("POST", "/api/health/verify", { full: true }), "Full verification started") },
  ]]]);
  const used = h.disk.total - h.disk.free;
  render(g, el("div", { class: "page" },
    el("h1", {}, icon("health"), "Repository health"),
    el("div", { class: "cards" },
      card("Backup disk free", fmtBytes(h.disk.free), h.disk.total ? el("div", { class: "bar" }, el("div", { style: `width:${(100 * used / h.disk.total).toFixed(1)}%` })) : null),
      card("Repository", fmtBytes(h.disk.repo)),
      card("Last chunk verify", lv ? `${lv.checked}/${lv.total}` : "never", lv ? el("div", {}, st(lv.bad ? "failed" : "success", `${lv.bad} bad · ${ago(lv.ts)}`)) : null)),
    el("h2", {}, "Maintenance sessions (retention, GC, chunk verification, test restores)"),
    grid(h.maintenance, [["#", (m) => m.id, "num"], ["Status", (m) => st(jst(m))], ["Start time", (m) => fmtTime(m.started || m.created)],
      ["Duration", (m) => dur(m.started, m.finished)], ["Details", (m) => el("span", { class: "muted" }, m.error || m.progress || "")]],
    { key: (m) => m.id, open: (m) => (location.hash = "#/job/" + m.id), onSelect: () => {}, empty: "No maintenance runs yet." }),
    el("h2", {}, "Test restores"),
    grid(h.test_restores, [["Host", (t) => el("span", { class: "nm" }, icon("host"), t.host)], ["Restore point", (t) => el("a", { href: `#/snap/${enc(t.host)}/${enc(t.id)}?/` }, snapId(t.id))],
      ["Result", (t) => st(/ok/i.test(t.verify) ? "success" : "failed", t.verify)]], { empty: "None yet (weekly on Sundays, or press Verify now)." }),
    el("h2", {}, "Alerts"),
    grid(h.alerts, [["Time", (x) => fmtTime(x.ts)], ["Alert", (x) => st("warning", x.subject)], ["Mail", (x) => el("span", { class: "muted" }, x.mailed || "–")]], { empty: "No alerts." })));
  autoRefresh(pageHealth, 15000, g);
}

// ---------- settings ----------
async function pageSettings(tab) {
  const g = GEN;
  tab = tab || "general";
  const titles = { general: "General", mail: "E-mail alerts", users: "Users", key: "Repository key", audit: "Audit log" };
  let body;
  if (tab === "users") body = await settingsUsers();
  else if (tab === "key") body = settingsKey();
  else if (tab === "audit") body = await settingsAudit();
  else body = await settingsForm(tab);
  if (g !== GEN) return;
  ribbon([]);
  render(g, el("div", { class: "page" }, el("h1", {}, icon("gear"), titles[tab] || "Settings"), body));
  clearInterval(refreshTimer);
}

async function settingsForm(tab) {
  const s = await api("GET", "/api/settings");
  const keys = tab === "mail"
    ? [["smtp_host", "SMTP server"], ["smtp_port", "Port"], ["smtp_tls", "TLS: starttls | tls | none"], ["smtp_user", "User"], ["smtp_pass", "Password"], ["smtp_from", "From address"], ["smtp_to", "Alert recipients (comma separated)"]]
    : [["tz", "Default time zone"], ["max_parallel", "Hosts backed up in parallel"], ["retry_until", "Retry offline agents until (HH:MM)"], ["verify_percent", "Daily chunk verification sample (%)"], ["min_free_gb", "Refuse uploads below free GB"], ["warn_free_gb", "Alert below free GB"]];
  const inputs = {};
  const fields = keys.map(([k, label]) => field(label, (inputs[k] = el("input", { value: s[k] || "", type: k === "smtp_pass" ? "password" : "text" }))));
  let ex = null;
  if (tab !== "mail") ex = el("textarea", { style: "min-height:200px" }, lines(JSON.parse(s.default_excludes || "[]")));
  const save = () => {
    const v = {};
    for (const k in inputs) v[k] = inputs[k].value;
    if (ex) v.default_excludes = JSON.stringify(unlines(ex.value));
    return act(() => api("PUT", "/api/settings", v), "Saved");
  };
  return el("div", { class: "panel" }, el("div", { class: "form2" }, fields), ex ? field("Default excludes for all hosts (one per line)", ex) : null,
    el("div", { class: "row" }, el("button", { disabled: !isAdmin(), onclick: save }, "Save"),
      tab === "mail" && isAdmin() ? el("button", { class: "ghost", onclick: () => save().then(() => act(() => api("POST", "/api/settings/test-mail"), "Test mail sent")) }, "Save & send test mail") : null));
}

async function settingsUsers() {
  const pw = el("input", { type: "password", autocomplete: "new-password", minlength: 10, "aria-label": "New password" });
  const own = el("div", { class: "panel" }, el("b", {}, `Change my password (${ME.user})`), el("div", { class: "row", style: "margin-top:8px" }, pw,
    el("button", { onclick: () => act(() => api("PUT", "/api/users/" + enc(ME.user), { password: pw.value }), "Password changed") }, "Change")));
  if (!isAdmin()) return own;
  const users = await api("GET", "/api/users");
  const n = el("input", { placeholder: "name", "aria-label": "User name" }), p = el("input", { type: "password", placeholder: "password (min 10)", autocomplete: "new-password", "aria-label": "Password" });
  const r = el("select", { "aria-label": "Role" }, el("option", { value: "viewer" }, "viewer (read-only)"), el("option", { value: "admin" }, "admin"));
  return el("div", {}, own,
    el("div", { class: "panel", style: "padding:0" }, grid(users, [["User", (u) => el("span", { class: "nm" }, icon("user"), u.name)], ["Role", (u) => u.role],
      ["", (u) => (u.name !== ME.user ? el("button", { class: "icon", title: "Delete user", "aria-label": "Delete user", onclick: () => act(() => api("DELETE", "/api/users/" + enc(u.name)), "Deleted").then(() => pageSettings("users")) }, icon("trash")) : null)]], {})),
    el("div", { class: "panel row" }, n, p, r, el("button", { onclick: () => act(() => api("POST", "/api/users", { name: n.value, password: p.value, role: r.value }), "User added").then(() => pageSettings("users")) }, "Add user")));
}

function settingsKey() {
  const p = el("input", { type: "password", autocomplete: "current-password", "aria-label": "Your password", placeholder: "your password" });
  const out = el("div");
  return el("div", { class: "panel" },
    el("p", {}, el("b", {}, "Losing this key means losing every backup. "), "Store it offline (password manager, paper). With the key and a copy of the repository directory, ",
      el("span", { class: "mono" }, "rbackup dr-list / dr-restore"), " can restore without this server or its database."),
    el("div", { class: "row" }, p, el("button", { disabled: !isAdmin(), onclick: async () => {
      const r = await act(() => api("POST", "/api/key", { password: p.value }));
      out.replaceChildren(el("textarea", { readonly: true, onclick: (e) => e.target.select() }, r.key));
    } }, "Show key (re-enter password)")), out);
}

async function settingsAudit() {
  if (!isAdmin()) return el("p", { class: "muted" }, "Admins only.");
  const a = await api("GET", "/api/audit");
  return grid(a, [["Time", (x) => fmtTime(x.ts)], ["User", (x) => x.user], ["Action", (x) => x.action], ["Details", (x) => el("span", { class: "mono" }, x.detail)]], { empty: "No entries." });
}

// ---------- router ----------
async function route() {
  const g = ++GEN;
  const h = location.hash || "#/";
  const [p, query] = h.slice(1).split("?");
  const seg = p.split("/").filter(Boolean).map(decodeURIComponent);
  curHash = h === "#" ? "#/" : h;
  const last24 = seg[0] === "history" && /(^|&)f=/.test(query || "");
  curWs = last24 ? "home" : seg[0] === "history" || seg[0] === "jobs" || seg[0] === "job" ? "history" : seg[0] === "health" ? "health" : seg[0] === "settings" ? "settings" : "home";
  if (seg[0] === "settings" && !seg[1]) curHash = "#/settings/general";
  $("#app").classList.remove("navopen");
  renderNav();
  clearInterval(refreshTimer);
  if (!main.firstChild) show(el("div", { class: "empty" }, "Loading…"));
  try {
    if (!seg.length) await pageHome();
    else if (seg[0] === "backups") await pageBackups();
    else if (seg[0] === "host") await pageHost(seg[1], seg[2]);
    else if (seg[0] === "snap") await pageSnap(seg[1], seg[2], query ? query.split("/").map(decodeURIComponent).join("/") : "/");
    else if (seg[0] === "diff") await pageDiff(seg[1], seg[2], seg[3]);
    else if (seg[0] === "history" || seg[0] === "jobs") await pageHistory(new URLSearchParams(query || ""));
    else if (seg[0] === "job") await pageJob(seg[1]);
    else if (seg[0] === "health") await pageHealth();
    else if (seg[0] === "settings") await pageSettings(seg[1]);
    else { ribbon([]); show(el("div", { class: "empty" }, "Not found")); }
  } catch (e) {
    if (e.message !== "login required") render(g, el("div", { class: "page" }, el("div", { class: "panel" }, st("failed", "Error:"), " ", e.message)));
  }
}

async function boot() {
  try { ME = await api("GET", "/api/me"); } catch (_) { return; }
  $("#loginroot").replaceChildren();
  $("#app").hidden = false;
  $("#who").textContent = `${ME.user} (${ME.role})`;
  window.onhashchange = route;
  route();
  refreshNav();
}
boot();
