"use strict";
// rbackup web UI. All text goes through textContent (el()), never innerHTML with data.

const $ = (s) => document.querySelector(s);
const main = $("#main");
let ME = null;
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
const dur = (a, b) => {
  if (!a || !b) return "–";
  const s = Math.max(0, b - a);
  return s < 60 ? s + "s" : s < 3600 ? `${Math.floor(s / 60)}m ${s % 60}s` : `${Math.floor(s / 3600)}h ${Math.floor((s % 3600) / 60)}m`;
};
const badge = (s) => el("span", { class: "badge b-" + s }, s || "–");
const isAdmin = () => ME && ME.role === "admin";
const snapId = (id) => id.replace(/^(\d{4})(\d\d)(\d\d)T(\d\d)(\d\d)(\d\d)Z$/, "$1-$2-$3 $4:$5:$6 UTC");
const enc = encodeURIComponent;

let refreshTimer = null;
function autoRefresh(fn, ms) { clearInterval(refreshTimer); refreshTimer = setInterval(() => { if (!document.hidden && !$("#dlg").open) fn(); }, ms); }

// ---------- dialogs ----------
function dialog(title, fields, submitLabel, onSubmit, extra) {
  const d = $("#dlg"), f = $("#dlgform");
  f.replaceChildren(el("h2", {}, title), ...(extra ? [extra] : []), ...fields,
    el("div", { class: "row", style: "justify-content:flex-end;margin-top:12px" },
      el("button", { type: "button", class: "ghost", onclick: () => d.close() }, "Cancel"),
      submitLabel ? el("button", { type: "submit", value: "ok" }, submitLabel) : null));
  f.onsubmit = async (ev) => {
    ev.preventDefault();
    try { await onSubmit(f); d.close(); } catch (e) { toast(e.message, true); }
  };
  d.showModal();
}
const field = (label, input) => el("label", {}, el("span", {}, label), input);

// ---------- login ----------
function showLogin() {
  $("#top").hidden = true;
  clearInterval(refreshTimer);
  const u = el("input", { autocomplete: "username", required: true });
  const p = el("input", { type: "password", autocomplete: "current-password", required: true });
  show(el("form", { class: "panel login", onsubmit: async (e) => {
    e.preventDefault();
    try { await api("POST", "/api/login", { user: u.value, pass: p.value }); await boot(); } catch (err) { toast(err.message, true); }
  } }, el("h1", {}, "rbackup"), field("User", u), field("Password", p), el("button", { type: "submit" }, "Log in")));
  u.focus();
}

$("#logout").onclick = async () => { await api("POST", "/api/logout"); ME = null; showLogin(); };

// ---------- dashboard ----------
async function pageDashboard() {
  const d = await api("GET", "/api/dashboard");
  const counts = { green: 0, yellow: 0, red: 0, paused: 0 };
  d.hosts.forEach((h) => counts[h.status.state]++);
  const used = d.disk.total - d.disk.free;
  const lv = d.last_verify;
  const hostRows = d.hosts.map((h) => {
    const s = h.status;
    const act = s.active ? el("span", {}, badge(s.active.kind === "backup" ? "running" : s.active.kind), " ", el("span", { class: "muted" }, s.active.progress || "queued")) : "";
    return el("tr", { class: "click", onclick: () => (location.hash = "#/host/" + enc(h.name)) },
      el("td", {}, el("span", { class: "dot " + s.state, title: s.state }), h.name),
      el("td", {}, h.enrolled ? (s.online ? "online" : el("span", { class: "muted" }, "offline")) : el("span", { class: "muted" }, "not enrolled")),
      el("td", {}, ago(s.last_ok)),
      el("td", {}, s.last_job ? badge(s.last_job.status) : "–", " ", act),
      el("td", {}, h.paused ? "paused" : h.schedule || "manual"),
      el("td", { class: "num" }, h.snapshots),
      el("td", { class: "num" }, fmtBytes(h.size)),
      el("td", { class: "num" }, fmtBytes(h.stored)),
      el("td", { class: "muted" }, h.agent_version || ""));
  });
  show(
    el("div", { class: "row", style: "justify-content:space-between" }, el("h1", {}, "Dashboard"),
      isAdmin() ? el("button", { onclick: addHost }, "Add host") : null),
    el("div", { class: "grid" },
      stat("Hosts OK", `${counts.green} / ${d.hosts.length}`),
      stat("Warnings", counts.yellow), stat("Failing", counts.red),
      stat("Backup disk free", fmtBytes(d.disk.free), d.disk.total ? el("div", { class: "bar" }, el("div", { style: `width:${(100 * used / d.disk.total).toFixed(1)}%` })) : null),
      stat("Repository size", fmtBytes(d.disk.repo)),
      stat("Last verify", lv ? `${lv.bad} bad / ${lv.checked}` : "never", lv ? el("div", { class: "muted" }, ago(lv.ts)) : null)),
    el("table", {}, el("thead", {}, el("tr", {}, ...["Host", "Agent", "Last good backup", "Last run", "Schedule"].map((t) => el("th", {}, t)),
      el("th", { class: "num" }, "Restore points"), el("th", { class: "num" }, "Latest size"), el("th", { class: "num" }, "Stored (new data)"), el("th", {}, "Agent ver."))),
      el("tbody", {}, hostRows.length ? hostRows : el("tr", {}, el("td", { colspan: 9, class: "muted" }, "No hosts yet.")))),
    el("h2", {}, "Recent problems"),
    jobTable(d.failures, true));
  autoRefresh(pageDashboard, 10000);
}
const stat = (k, v, extra) => el("div", { class: "stat" }, el("div", { class: "k" }, k), el("div", { class: "v" }, v), extra);

function addHost() {
  const n = el("input", { required: true, pattern: "[A-Za-z0-9_.\\-]+", placeholder: "e.g. web-01" });
  dialog("Add host", [field("Name", n)], "Create", async () => {
    const r = await api("POST", "/api/hosts", { name: n.value });
    showEnroll(r.name, r.token);
    location.hash = "#/host/" + enc(r.name);
  });
}

function showEnroll(name, token) {
  const server = location.origin;
  const cmd = `curl -fsS "${server}/agent/binary?arch=$(uname -m)" -o /usr/local/bin/rbackup && chmod 755 /usr/local/bin/rbackup && rbackup enroll ${server} ${token}`;
  setTimeout(() => dialog("Enroll " + name, [
    el("p", {}, "Run as root on the host (or use scripts/deploy-agent.sh), then install the service unit from deploy/:"),
    el("textarea", { readonly: true, onclick: (e) => e.target.select() }, cmd),
    el("p", { class: "muted" }, "The token works once."),
  ], null, async () => {}), 50);
}

// ---------- jobs ----------
function jobTable(list, withHost) {
  if (!list.length) return el("p", { class: "muted" }, "Nothing here.");
  return el("table", {}, el("thead", {}, el("tr", {}, ...["#", withHost ? "Host" : null, "Kind", "Status", "Started", "Duration", "Info"].filter(Boolean).map((t) => el("th", {}, t)))),
    el("tbody", {}, list.map((j) => el("tr", { class: "click", onclick: () => (location.hash = "#/job/" + j.id) },
      el("td", {}, j.id), withHost ? el("td", {}, j.host) : null, el("td", {}, j.kind), el("td", {}, badge(j.status)),
      el("td", {}, fmtTime(j.started || j.created)), el("td", {}, dur(j.started, j.finished)),
      el("td", { class: "muted" }, j.error || j.progress || "")))));
}

async function pageJobs() {
  const list = await api("GET", "/api/jobs?limit=200");
  show(el("h1", {}, "Jobs"), jobTable(list, true));
  autoRefresh(pageJobs, 5000);
}

async function pageJob(id) {
  const j = await api("GET", "/api/jobs/" + id);
  let result = null;
  try { result = j.result ? JSON.parse(j.result) : null; } catch (_) { /* plain text */ }
  const warnings = (result && result.warnings) || [];
  const log = el("pre", { class: "log" }, j.log || "(no log yet)");
  show(
    el("div", { class: "row", style: "justify-content:space-between" },
      el("h1", {}, `Job ${j.id}: ${j.kind} on ${j.host}`),
      isAdmin() && ["queued", "running"].includes(j.status) ? el("button", { class: "danger", onclick: () => act(() => api("POST", `/api/jobs/${j.id}/cancel`), "Cancel requested") }, "Cancel") : null),
    el("div", { class: "grid" }, stat("Status", badge(j.status)), stat("Started", fmtTime(j.started)), stat("Duration", dur(j.started, j.finished || (j.status === "running" ? Math.floor(Date.now() / 1000) : 0))),
      stat("New data uploaded", fmtBytes(j.bytes_new)), stat("By", j.user || "–")),
    j.progress ? el("p", {}, el("b", {}, "Progress: "), j.progress) : null,
    j.error ? el("div", { class: "panel" }, el("b", {}, "Error: "), j.error) : null,
    result && result.snapshot ? el("p", {}, "Snapshot: ", el("a", { href: `#/snap/${enc(j.host)}/${enc(result.snapshot)}` }, snapId(result.snapshot))) : null,
    warnings.length ? el("div", { class: "panel" }, el("b", {}, `${warnings.length} warnings`), el("div", { class: "warnlist mono" }, warnings.map((w) => el("div", {}, w)))) : null,
    el("h2", {}, "Parameters"), el("pre", { class: "log" }, j.params),
    el("h2", {}, "Log"), log);
  log.scrollTop = log.scrollHeight;
  if (["queued", "running"].includes(j.status)) autoRefresh(() => pageJob(id), 3000); else clearInterval(refreshTimer);
}

// ---------- host ----------
const DAYS = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "never (always incremental)"];

async function pageHost(name, tab) {
  tab = tab || "snapshots";
  const h = await api("GET", "/api/hosts/" + enc(name));
  const s = h.status;
  const tabs = el("div", { class: "tabs" }, ...[["snapshots", "Restore points"], ["jobs", "Jobs"], ["config", "Configuration"], ["dbs", "Databases & services"]].map(([k, t]) =>
    el("a", { href: `#/host/${enc(name)}/${k}`, class: k === tab ? "on" : "" }, t)));
  const head = el("div", { class: "row", style: "justify-content:space-between" },
    el("h1", {}, el("span", { class: "dot " + s.state, title: s.state }), name),
    isAdmin() ? el("div", { class: "row" },
      el("button", { onclick: () => act(() => api("POST", `/api/hosts/${enc(name)}/run`, { full: false }), "Incremental backup queued").then(() => pageHost(name, tab)) }, "Back up now"),
      el("button", { class: "ghost", onclick: () => act(() => api("POST", `/api/hosts/${enc(name)}/run`, { full: true }), "Full backup queued").then(() => pageHost(name, tab)) }, "Full backup"),
      el("button", { class: "ghost", onclick: () => act(() => api("POST", `/api/hosts/${enc(name)}/update-agent`), "Agent update queued").then(() => pageHost(name, tab)) }, "Update agent"),
      el("button", { class: "ghost", onclick: async () => { const r = await act(() => api("POST", `/api/hosts/${enc(name)}/token`)); showEnroll(name, r.token); } }, "New enroll token"),
    ) : null);
  const info = el("div", { class: "grid" },
    stat("Agent", h.enrolled ? (s.online ? "online" : "offline") : "not enrolled", el("div", { class: "muted" }, `${h.agent_hostname || ""} ${h.agent_version || ""} · seen ${ago(h.last_seen)}`)),
    stat("Last good backup", ago(s.last_ok)),
    stat("Schedule", h.paused ? "paused" : (h.schedule ? `${h.schedule} ${h.tz || h.default_tz}` : "manual only"), el("div", { class: "muted" }, `full backup: ${DAYS[h.full_day]}`)),
    stat("Retention", `${h.retention} restore points`),
    s.active ? stat("Active job", badge(s.active.kind), el("div", { class: "muted" }, s.active.progress || "queued")) : null);
  let body;
  if (tab === "snapshots") body = await hostSnapshots(name, h);
  else if (tab === "jobs") body = jobTable(await api("GET", "/api/jobs?host=" + enc(name)), false);
  else if (tab === "config") body = hostConfig(name, h);
  else body = hostDbs(name, h);
  show(head, info, tabs, body);
  // Refresh only while something runs: re-rendering swaps buttons out from under the pointer.
  if (tab !== "config" && s.active) autoRefresh(() => pageHost(name, tab), 5000); else clearInterval(refreshTimer);
}

async function hostSnapshots(name, h) {
  const snaps = await api("GET", `/api/hosts/${enc(name)}/snapshots`);
  if (!snaps.length) return el("p", { class: "muted" }, "No restore points yet.");
  return el("table", {}, el("thead", {}, el("tr", {}, ...["Restore point", "Type", "Duration", "Files", "Size", "New data", "DB dumps", "Warnings", "Test restore", ""].map((t) => el("th", {}, t)))),
    el("tbody", {}, snaps.map((sn, i) => el("tr", {},
      el("td", {}, el("a", { href: `#/snap/${enc(name)}/${enc(sn.id)}` }, snapId(sn.id))),
      el("td", {}, sn.kind), el("td", {}, dur(sn.started, sn.finished)),
      el("td", { class: "num" }, sn.files), el("td", { class: "num" }, fmtBytes(sn.size)), el("td", { class: "num" }, fmtBytes(sn.bytes_new)),
      el("td", { class: "num" }, sn.dbs), el("td", { class: "num" }, sn.warnings),
      el("td", { class: "muted" }, sn.verify || "–"),
      el("td", {}, el("div", { class: "row" },
        el("button", { class: "icon", title: sn.protected ? "Protected from pruning: click to unprotect" : "Protect from pruning", "aria-label": "Toggle protection", disabled: !isAdmin(),
          onclick: () => act(() => api("PUT", `/api/snapshots/${enc(name)}/${enc(sn.id)}/protect`, { protected: !sn.protected }), "Saved").then(() => pageHost(name)) }, sn.protected ? "🔒" : "🔓"),
        snaps[i + 1] ? el("button", { class: "icon", title: "Compare with the previous restore point", "aria-label": "Compare", onclick: () => (location.hash = `#/diff/${enc(name)}/${enc(snaps[i + 1].id)}/${enc(sn.id)}`) }, "⇄") : null,
        isAdmin() ? el("button", { class: "icon", title: "Delete this restore point", "aria-label": "Delete", onclick: () => confirmDelete(name, sn.id) }, "🗑") : null))))));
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
  return el("div", { class: "panel" },
    el("div", { class: "form2" },
      field("Daily start time (HH:MM)", sched), field("Time zone", tz), field("Restore points to keep", ret), field("Full backup day", fd)),
    el("label", { class: "row" }, paused, " Paused (no scheduled backups)"),
    el("div", { class: "form2" },
      field("Include paths (one per line)", inc),
      field("Extra exclude paths (one per line, *suffix allowed)", exc)),
    field("Stop during backup (fallback for data without a consistent online dump: container or systemd unit names, one per line)", stop),
    el("p", { class: "muted" }, "Always excluded: " + (h.default_excludes || []).join(", ") + ", plus pseudo/network filesystems, swap files and raw data directories of successfully dumped databases."),
    el("div", { class: "row" }, save,
      isAdmin() ? el("button", { class: "danger", onclick: () => dialog("Remove host", [el("p", {}, "Only possible when the host has no restore points left.")], "Remove", async () => { await api("DELETE", "/api/hosts/" + enc(name)); location.hash = "#/"; }) }, "Remove host") : null));
}

function hostDbs(name, h) {
  const d = h.detect || {};
  const dbs = d.dbs || [];
  return el("div", {},
    el("div", { class: "row" }, el("p", { class: "muted" }, "Databases are detected automatically before each backup and dumped consistently (pg_dumpall, mysqldump/mariadb-dump, mongodump, Redis BGSAVE, SQLite online backup)."),
      isAdmin() ? el("button", { class: "ghost", onclick: () => act(() => api("POST", `/api/hosts/${enc(name)}/detect`), "Detection queued").then(() => pageHost(name, "dbs")) }, "Detect now") : null),
    dbs.length ? el("table", {}, el("thead", {}, el("tr", {}, ...["Engine", "Container", "Method", "Raw data dir (excluded after dump)"].map((t) => el("th", {}, t)))),
      el("tbody", {}, dbs.map((x) => el("tr", {}, el("td", {}, x.engine), el("td", {}, x.container || "native"), el("td", {}, x.method), el("td", { class: "mono" }, x.data_dir || "–")))))
      : el("p", {}, "No databases detected (yet)."),
    d.containers ? el("div", {}, el("h2", {}, "Running containers"), el("p", { class: "mono" }, d.containers.join(", "))) : null);
}

// ---------- snapshot browser ----------
async function pageSnap(host, id, path) {
  path = path || "/";
  const [info, ls] = await Promise.all([api("GET", `/api/snapshots/${enc(host)}/${enc(id)}`), api("GET", `/api/snapshots/${enc(host)}/${enc(id)}/ls?path=${enc(path)}`)]);
  const selected = new Set();
  const parts = path.split("/").filter(Boolean);
  const crumbs = el("div", { class: "crumbs" }, el("a", { href: `#/snap/${enc(host)}/${enc(id)}?/` }, host + ":/"),
    parts.map((p, i) => [el("a", { href: `#/snap/${enc(host)}/${enc(id)}?/${parts.slice(0, i + 1).map(enc).join("/")}` }, p), "/"]));
  const dl = (p, fmt) => `/api/snapshots/${enc(host)}/${enc(id)}/download?path=${enc(p)}${fmt ? "&fmt=" + fmt : ""}`;
  const q = el("input", { placeholder: "Search file names in this restore point…", style: "min-width:320px" });
  const results = el("div");
  const rows = ls.items.map((e) => {
    const cb = el("input", { type: "checkbox", "aria-label": "Select " + e.path, onchange: (ev) => (ev.target.checked ? selected.add(e.path) : selected.delete(e.path)) });
    const nm = e.path.split("/").pop();
    return el("tr", {},
      el("td", {}, cb),
      el("td", {}, e.kind === "d" ? el("a", { href: `#/snap/${enc(host)}/${enc(id)}?${e.path.split("/").map(enc).join("/")}` }, "📁 " + nm) : (e.kind === "l" ? `↪ ${nm} → ${e.target}` : nm)),
      el("td", { class: "num" }, e.kind === "f" ? fmtBytes(e.size) : ""),
      el("td", { class: "mono" }, e.mode !== undefined ? (e.mode & 0o7777).toString(8) : ""),
      el("td", {}, e.uid !== undefined ? `${e.uid}:${e.gid}` : ""),
      el("td", {}, fmtTime(e.mtime)),
      el("td", {}, e.kind !== "l" && isAdmin() ? el("a", { class: "btn ghost", href: dl(e.path, e.kind === "d" ? "" : null), title: e.kind === "d" ? "Download folder as .tar.zst" : "Download file", "aria-label": "Download" }, "⬇") : ""));
  });
  const dbs = info.dbs || [];
  show(
    el("div", { class: "row", style: "justify-content:space-between" },
      el("h1", {}, `${host} · ${snapId(id)}`),
      el("div", { class: "row" },
        isAdmin() ? el("a", { class: "btn ghost", href: dl(path, "zip") }, "Download folder (.zip)") : null,
        isAdmin() ? el("a", { class: "btn ghost", href: dl(path) }, "Download folder (.tar.zst)") : null,
        isAdmin() ? el("button", { onclick: () => restoreDialog(host, id, selected.size ? [...selected] : [path]) }, "Restore…") : null)),
    el("p", { class: "muted" }, `${info.kind} backup · ${info.entries} entries · parent ${info.parent ? snapId(info.parent) : "none"} · `, el("a", { href: `#/host/${enc(host)}` }, "back to host")),
    info.warnings.length ? el("details", { class: "panel" }, el("summary", {}, `${info.warnings.length} warnings during this backup`), el("div", { class: "warnlist mono" }, info.warnings.map((w) => el("div", {}, w)))) : null,
    dbs.length ? el("div", { class: "panel" }, el("b", {}, "Database dumps"), el("table", {}, el("tbody", {}, dbs.map((d) => el("tr", {},
      el("td", { class: "mono" }, d.path), el("td", { class: "num" }, fmtBytes(d.size)),
      el("td", {}, isAdmin() ? el("a", { class: "btn ghost", href: dl(d.path) }, "Download") : null),
      el("td", {}, isAdmin() ? el("button", { class: "ghost", onclick: () => dbRestoreDialog(host, id, d.path) }, "Load into database…") : null)))))) : null,
    el("div", { class: "row" }, q, el("button", { class: "ghost", onclick: async () => {
      const r = await act(() => api("GET", `/api/snapshots/${enc(host)}/${enc(id)}/search?q=${enc(q.value)}`));
      results.replaceChildren(el("div", { class: "panel" }, el("b", {}, `${r.items.length} matches${r.items.length === 500 ? " (first 500)" : ""}`),
        r.items.map((e) => el("div", { class: "mono" }, el("a", { href: `#/snap/${enc(host)}/${enc(id)}?${(e.kind === "d" ? e.path : e.path.replace(/\/[^/]*$/, "") || "/").split("/").map(enc).join("/")}` }, e.path), e.kind === "f" ? " (" + fmtBytes(e.size) + ")" : ""))));
    } }, "Search")),
    results,
    el("h2", {}, crumbs),
    el("p", { class: "muted" }, "Tick entries and press Restore… to restore only those; otherwise the current folder is restored."),
    el("table", {}, el("thead", {}, el("tr", {}, ...["", "Name", "Size", "Mode", "Owner", "Modified", ""].map((t) => el("th", {}, t)))),
      el("tbody", {}, rows.length ? rows : el("tr", {}, el("td", { colspan: 7, class: "muted" }, "Empty folder")))));
  clearInterval(refreshTimer);
}

async function hostNames() { return (await api("GET", "/api/hosts")).map((h) => h.name); }

async function restoreDialog(host, id, paths) {
  const names = await hostNames();
  const th = el("select", {}, names.map((n) => el("option", { value: n, selected: n === host }, n)));
  const tp = el("input", { placeholder: "/root/restore (empty = original location)", value: "/var/tmp/rbackup-restore" });
  const ow = el("select", {}, el("option", { value: "skip" }, "skip existing files"), el("option", { value: "rename" }, "keep existing, write restored copy as *.rbackup-restored"), el("option", { value: "overwrite" }, "overwrite existing files"));
  dialog("Restore", [
    el("p", {}, "Restoring:"), el("div", { class: "mono warnlist" }, paths.map((p) => el("div", {}, p))),
    field("Target host", th), field("Target directory (restored paths are placed below it)", tp), field("Existing files", ow),
  ], "Start restore", async () => {
    const r = await api("POST", "/api/restore", { host, snapshot: id, paths, target_host: th.value, target_path: tp.value.trim(), overwrite: ow.value });
    location.hash = "#/job/" + r.job;
  });
}

async function dbRestoreDialog(host, id, path) {
  const names = await hostNames();
  const th = el("select", {}, names.map((n) => el("option", { value: n, selected: n === host }, n)));
  const guess = path.split("/")[2];
  const ct = el("input", { value: guess === "host" ? "" : guess, placeholder: "container name (empty = native service)" });
  const conf = el("input", { required: true });
  dialog("Load database dump", [
    el("p", {}, `This loads ${path} into the target database and OVERWRITES its current contents.`),
    field("Target host", th), field("Target container", ct),
    field("Type <host>/<container> (or <host>/native) to confirm", conf),
  ], "Load dump", async () => {
    const r = await api("POST", "/api/dbrestore", { host, snapshot: id, path, target_host: th.value, container: ct.value.trim(), confirm: conf.value.trim() });
    location.hash = "#/job/" + r.job;
  });
}

async function pageDiff(host, a, b) {
  const d = await api("GET", `/api/snapshots/${enc(host)}/${enc(b)}/diff?other=${enc(a)}`);
  const list = (title, items, n) => el("div", { class: "panel" }, el("b", {}, `${title}: ${n}${n > items.length ? ` (first ${items.length})` : ""}`),
    el("div", { class: "warnlist mono" }, items.map((e) => el("div", {}, e.path, e.kind === "f" ? ` (${fmtBytes(e.size)})` : ""))));
  show(el("h1", {}, `${host}: ${snapId(a)} → ${snapId(b)}`),
    el("p", {}, el("a", { href: `#/host/${enc(host)}` }, "back to host")),
    list("Added", d.added, d.counts.added), list("Changed", d.changed, d.counts.changed), list("Removed", d.removed, d.counts.removed));
  clearInterval(refreshTimer);
}

// ---------- health ----------
async function pageHealth() {
  const h = await api("GET", "/api/health");
  const lv = h.last_verify;
  show(
    el("div", { class: "row", style: "justify-content:space-between" }, el("h1", {}, "Health"),
      isAdmin() ? el("div", { class: "row" },
        el("button", { onclick: () => act(() => api("POST", "/api/health/verify", { full: false }), "Verification started (sample + test restores)") }, "Verify now"),
        el("button", { class: "ghost", onclick: () => act(() => api("POST", "/api/health/verify", { full: true }), "Full verification started") }, "Full verify")) : null),
    el("div", { class: "grid" },
      stat("Backup disk free", fmtBytes(h.disk.free), el("div", { class: "muted" }, "of " + fmtBytes(h.disk.total))),
      stat("Repository", fmtBytes(h.disk.repo)),
      stat("Last chunk verify", lv ? `${lv.checked}/${lv.total} checked` : "never", lv ? el("div", { class: lv.bad ? "" : "muted" }, `${lv.bad} bad · ${ago(lv.ts)}`) : null)),
    el("h2", {}, "Maintenance runs (retention, GC, chunk verification, test restores)"),
    jobTable(h.maintenance.map((m) => Object.assign({ kind: "maintenance", host: "-" }, m)), false),
    el("h2", {}, "Test restores"),
    h.test_restores.length ? el("table", {}, el("tbody", {}, h.test_restores.map((t) => el("tr", {}, el("td", {}, t.host), el("td", {}, el("a", { href: `#/snap/${enc(t.host)}/${enc(t.id)}` }, snapId(t.id))), el("td", {}, t.verify))))) : el("p", { class: "muted" }, "None yet (weekly on Sundays, or press Verify now)."),
    el("h2", {}, "Alerts"),
    h.alerts.length ? el("table", {}, el("tbody", {}, h.alerts.map((a) => el("tr", {}, el("td", {}, fmtTime(a.ts)), el("td", {}, a.subject), el("td", { class: "muted" }, "mail: " + (a.mailed || "–")))))) : el("p", { class: "muted" }, "No alerts."));
  autoRefresh(pageHealth, 15000);
}

// ---------- settings ----------
async function pageSettings(tab) {
  tab = tab || "general";
  const tabs = el("div", { class: "tabs" }, ...[["general", "General"], ["mail", "E-mail alerts"], ["users", "Users"], ["key", "Repository key"], ["audit", "Audit log"]].map(([k, t]) =>
    el("a", { href: "#/settings/" + k, class: k === tab ? "on" : "" }, t)));
  let body;
  if (tab === "users") body = await settingsUsers();
  else if (tab === "key") body = settingsKey();
  else if (tab === "audit") body = await settingsAudit();
  else body = await settingsForm(tab);
  show(el("h1", {}, "Settings"), tabs, body);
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
  if (tab !== "mail") {
    ex = el("textarea", { style: "min-height:200px" }, lines(JSON.parse(s.default_excludes || "[]")));
    fields.push(field("Default excludes for all hosts (one per line)", ex));
  }
  const save = () => {
    const v = {};
    for (const k in inputs) v[k] = inputs[k].value;
    if (ex) v.default_excludes = JSON.stringify(unlines(ex.value));
    return act(() => api("PUT", "/api/settings", v), "Saved");
  };
  return el("div", { class: "panel" }, el("div", { class: "form2" }, fields.slice(0, ex ? -1 : undefined)), ex ? fields[fields.length - 1] : null,
    el("div", { class: "row" }, el("button", { disabled: !isAdmin(), onclick: save }, "Save"),
      tab === "mail" && isAdmin() ? el("button", { class: "ghost", onclick: () => save().then(() => act(() => api("POST", "/api/settings/test-mail"), "Test mail sent")) }, "Save & send test mail") : null));
}

async function settingsUsers() {
  const pw = el("input", { type: "password", autocomplete: "new-password", minlength: 10 });
  const own = el("div", { class: "panel" }, el("b", {}, `Change my password (${ME.user})`), el("div", { class: "row" }, pw,
    el("button", { onclick: () => act(() => api("PUT", "/api/users/" + enc(ME.user), { password: pw.value }), "Password changed") }, "Change")));
  if (!isAdmin()) return own;
  const users = await api("GET", "/api/users");
  const n = el("input", { placeholder: "name" }), p = el("input", { type: "password", placeholder: "password (min 10)", autocomplete: "new-password" });
  const r = el("select", {}, el("option", { value: "viewer" }, "viewer (read-only)"), el("option", { value: "admin" }, "admin"));
  return el("div", {}, own,
    el("table", {}, el("tbody", {}, users.map((u) => el("tr", {}, el("td", {}, u.name), el("td", {}, u.role),
      el("td", {}, u.name !== ME.user ? el("button", { class: "icon", title: "Delete user", "aria-label": "Delete user", onclick: () => act(() => api("DELETE", "/api/users/" + enc(u.name)), "Deleted").then(() => pageSettings("users")) }, "🗑") : null))))),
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
  return el("table", {}, el("tbody", {}, a.map((x) => el("tr", {}, el("td", {}, fmtTime(x.ts)), el("td", {}, x.user), el("td", {}, x.action), el("td", { class: "mono" }, x.detail)))));
}

// ---------- router ----------
async function route() {
  const h = location.hash || "#/";
  const [p, query] = h.slice(1).split("?");
  const seg = p.split("/").filter(Boolean).map(decodeURIComponent);
  document.querySelectorAll("nav a").forEach((a) => a.classList.toggle("on", a.getAttribute("href") === "#/" + (seg[0] || "")));
  clearInterval(refreshTimer);
  show(el("p", { class: "muted" }, "Loading…"));
  try {
    if (!seg.length) await pageDashboard();
    else if (seg[0] === "host") await pageHost(seg[1], seg[2]);
    else if (seg[0] === "snap") await pageSnap(seg[1], seg[2], query ? query.split("/").map(decodeURIComponent).join("/") : "/");
    else if (seg[0] === "diff") await pageDiff(seg[1], seg[2], seg[3]);
    else if (seg[0] === "jobs") await pageJobs();
    else if (seg[0] === "job") await pageJob(seg[1]);
    else if (seg[0] === "health") await pageHealth();
    else if (seg[0] === "settings") await pageSettings(seg[1]);
    else show(el("p", {}, "Not found"));
  } catch (e) {
    if (e.message !== "login required") show(el("div", { class: "panel" }, "Error: " + e.message));
  }
}

async function boot() {
  try { ME = await api("GET", "/api/me"); } catch (_) { return; }
  $("#top").hidden = false;
  $("#who").textContent = `${ME.user} (${ME.role}) · v${ME.version}`;
  window.onhashchange = route;
  route();
}
boot();
