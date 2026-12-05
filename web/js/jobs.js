import { SEL, render, el, icon, statusIcon, kind, st, api, toast, act, fmtBytes, fmtTime, ago, now, dur, isAdmin, snapId, enc, active, jst, secs, nextRun, outdated, healthText, skewed, autoRefresh, field, card, lines, unlines, stopRefresh, dashboard, hostNames, S } from "./core.js";
import { ribbon, renderNav, dialog, grid, stopJob, hostRibbon, splitView, bulk, setPaused } from "./ui.js";
import { lineChart, timeFmt, timeline } from "./charts.js";
import { dayOf } from "./util.js";

// Hosts ticked on the home grid for bulk actions.
const bulkSel = new Set();
function bulkRibbon(hosts) {
  const names = [...bulkSel].filter((n) => hosts.some((h) => h.name === n));
  if (!names.length) return null;
  const a = isAdmin();
  return [`Selected hosts (${names.length})`, [
    { icon: "play", label: "Start all", off: !a, on: () => bulk(names, "Start", (n) => api("POST", `/api/hosts/${enc(n)}/run`, { full: false })) },
    { icon: "download", label: "Update agents", off: !a, on: () => bulk(names, "Update agent", (n) => api("POST", `/api/hosts/${enc(n)}/update-agent`)) },
    { icon: "power", label: "Disable all", off: !a, on: () => bulk(names, "Disable", (n) => setPaused(n, true)) },
    { icon: "power", label: "Enable all", off: !a, on: () => bulk(names, "Enable", (n) => setPaused(n, false)) },
    { icon: "stop", label: "Clear selection", on: () => { bulkSel.clear(); pageHome(); } },
  ]];
}
import { session } from "./session.js";

// ---------- home: backup jobs grid ----------
export async function pageHome() {
  const g = S.GEN;
  const d = await dashboard();
  if (g !== S.GEN) return;
  renderNav();
  const hosts = d.hosts;
  if (!hosts.some((h) => h.name === SEL.host)) SEL.host = hosts.length ? hosts[0].name : null;
  const bottom = el("div", { class: "bottom" });
  const fillDetails = async (h) => {
    const tok = ++S.SELTOK;
    const s = h && h.status;
    const id = s && ((s.active && s.active.id) || (s.last_job && s.last_job.id));
    if (!id) { bottom.replaceChildren(el("div", { class: "empty" }, h ? "No sessions yet for this job." : "Select a job.")); return; }
    try { const j = await api("GET", "/api/jobs/" + id); if (tok === S.SELTOK) bottom.replaceChildren(session(j)); } catch (_) { /* toast shown */ }
  };
  const rb = (h) => ribbon([...hostRibbon(h), bulkRibbon(hosts)]);
  const pick = (h) => { SEL.host = h.name; rb(h); fillDetails(h); };
  const table = grid(hosts, [
    ["", (h) => el("input", { type: "checkbox", "aria-label": "Select " + h.name, checked: bulkSel.has(h.name), onclick: (ev) => ev.stopPropagation(),
      onchange: (ev) => { if (ev.target.checked) bulkSel.add(h.name); else bulkSel.delete(h.name); rb(hosts.find((x) => x.name === SEL.host) || null); } }), null, false],
    ["Name", (h) => el("span", { class: "nm" }, icon("host"), h.name), null, (h) => h.name],
    ["Type", () => "Linux agent backup"],
    ["Status", (h) => (h.status.active ? st("running", h.status.active.progress || "Pending") : h.paused ? st("paused", "Disabled") : !h.enrolled ? st("idle", "Not enrolled") : h.status.online ? "Stopped" : st("warning", "Agent offline"))],
    ["Last result", (h) => (h.status.last_job ? st(h.status.last_job.status) : "–")],
    ["Last success", (h) => ago(h.status.last_ok), null, (h) => -(h.status.last_ok || 0)],
    ["Next run", (h) => nextRun(h)],
    ["Restore points", (h) => h.snapshots, "num", (h) => h.snapshots],
    ["Latest size", (h) => fmtBytes(h.size), "num", (h) => h.size || 0],
    ["Stored (new data)", (h) => fmtBytes(h.stored), "num", (h) => h.stored || 0],
    ["Agent", (h) => outdated(h) ? el("span", { title: `Server is ${S.ME.version}: use Update agent` }, st("warning", h.agent_version))
      : skewed(h.health) ? el("span", { title: `Agent clock is ${h.health.skew} s off` }, st("warning", h.agent_version))
      : el("span", { class: "muted" }, h.agent_version || "–")],
  ], { id: "home", key: (h) => h.name, selected: SEL.host, onSelect: pick, open: (h) => (location.hash = "#/host/" + enc(h.name)), empty: "No backup jobs yet. Press Add host." });
  const sel = hosts.find((h) => h.name === SEL.host) || null;
  rb(sel);
  const lv = d.last_verify;
  if (!render(g, splitView(
    el("div", { class: "top" },
      el("div", { class: "viewhead" }, el("h1", {}, "Backup jobs"),
        el("span", { class: "muted" }, `${hosts.filter((h) => h.status.state === "green").length} of ${hosts.length} OK · last verify ${lv ? `${lv.bad} bad / ${lv.checked} (${ago(lv.ts)})` : "never"}`)),
      table),
    bottom))) return;
  fillDetails(sel);
  autoRefresh(pageHome, 10000, g);
}

// ---------- backups (restore points per host) ----------
export async function pageBackups() {
  const g = S.GEN;
  const d = await dashboard();
  if (g !== S.GEN) return;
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
    el("div", { class: "viewhead" }, el("h1", {}, "Restore points"), el("span", { class: "muted" }, `Repository ${fmtBytes(d.disk.repo)} · ${fmtBytes(d.disk.free)} free`)),
    grid(d.hosts, [
      ["Job / host", (h) => el("span", { class: "nm" }, icon("host"), h.name), null, (h) => h.name],
      ["Restore points", (h) => h.snapshots, "num", (h) => h.snapshots],
      ["Last success", (h) => (h.status.last_ok ? fmtTime(h.status.last_ok) : "never"), null, (h) => -(h.status.last_ok || 0)],
      ["Latest size", (h) => fmtBytes(h.size), "num", (h) => h.size || 0],
      ["Stored (new data)", (h) => fmtBytes(h.stored), "num", (h) => h.stored || 0],
      ["Health", (h) => st(h.status.state, { green: "OK", yellow: "Warning", red: "Failing", paused: "Disabled" }[h.status.state])],
    ], { id: "backups", key: (h) => h.name, selected: SEL.host, onSelect: (h) => { SEL.host = h.name; rb(); }, open: (h) => (location.hash = "#/host/" + enc(h.name)), empty: "No backups yet." })));
  stopRefresh();
}

// ---------- history ----------
export const OTHER = ["detect", "update", "dbrestore"];
export async function pageHistory(q) {
  const g = S.GEN;
  const list = await api("GET", "/api/jobs?limit=500");
  if (g !== S.GEN) return;
  const f = q.get("f"), k = q.get("k"), since = now() - 86400;
  let rows = list;
  if (f) rows = rows.filter((j) => (active(j) || (j.finished || j.created) > since) &&
    (f === "24h" || (f === "running" ? active(j) : f === "failed" ? ["failed", "missed"].includes(j.status) : j.status === f)));
  if (k) rows = rows.filter((j) => (k === "other" ? OTHER.includes(j.kind) : j.kind === k));
  const day = q.get("d");
  if (day) rows = rows.filter((j) => dayOf(j.started || j.created) === day);
  const term = q.get("q") || "";
  if (term) rows = rows.filter((j) => `${j.host} ${j.kind} ${j.status} ${j.error || ""}`.toLowerCase().includes(term.toLowerCase()));
  if (!rows.some((j) => j.id === SEL.job)) SEL.job = rows.length ? rows[0].id : null;
  const bottom = el("div", { class: "bottom" });
  const fill = async (id) => {
    const tok = ++S.SELTOK;
    if (!id) { bottom.replaceChildren(el("div", { class: "empty" }, "Select a session.")); return; }
    try { const j = await api("GET", "/api/jobs/" + id); if (tok === S.SELTOK) bottom.replaceChildren(session(j)); } catch (_) { /* toast shown */ }
  };
  const rb = (j) => ribbon([["Session", [
    { icon: "job", label: "Open", off: !j, href: j ? "#/job/" + j.id : null },
    { icon: "stop", label: "Stop", off: !isAdmin() || !j || !active(j), on: () => stopJob(j.id) },
    { icon: "host", label: "Show job", off: !j || j.host === "-", href: j && j.host !== "-" ? "#/host/" + enc(j.host) : null },
  ]]]);
  const title = day ? `Sessions on ${day}` : f ? { "24h": "Last 24 hours", running: "Running", success: "Success", warning: "Warning", failed: "Failed" }[f] : k ? `${k[0].toUpperCase() + k.slice(1)} sessions` : "All sessions";
  const search = el("input", { type: "search", placeholder: "Filter sessions…", "aria-label": "Filter sessions", value: term,
    onchange: () => { q.set("q", search.value); location.hash = "#/history?" + q.toString(); } });
  rb(rows.find((j) => j.id === SEL.job));
  render(g, splitView(
    el("div", { class: "top" },
      el("div", { class: "viewhead" }, el("h1", {}, title), el("span", { class: "muted" }, `${rows.length} sessions`), search),
      grid(rows, [
        ["Job", (j) => el("span", { class: "nm" }, icon(j.kind === "restore" || j.kind === "dbrestore" ? "restore" : j.kind === "maintenance" ? "shield" : "job"), j.host)],
        ["Session type", (j) => kind(j.kind)],
        ["Status", (j) => st(jst(j))],
        ["Start time", (j) => fmtTime(j.started || j.created), null, (j) => -(j.started || j.created || 0)],
        ["End time", (j) => fmtTime(j.finished), null, (j) => -(j.finished || 0)],
        ["Duration", (j) => dur(j.started, j.finished || (j.status === "running" ? now() : 0)), null, (j) => (j.started ? (j.finished || now()) - j.started : null)],
        ["Transferred", (j) => (j.bytes_new ? fmtBytes(j.bytes_new) : "–"), "num", (j) => j.bytes_new || 0],
        ["Details", (j) => el("span", { class: "muted" }, (j.error || j.progress || "").slice(0, 120))],
      ], { id: "history", key: (j) => j.id, selected: SEL.job, onSelect: (j) => { SEL.job = j.id; rb(j); fill(j.id); }, open: (j) => (location.hash = "#/job/" + j.id), empty: "No sessions match." })),
    bottom));
  fill(SEL.job);
  autoRefresh(() => pageHistory(q), 8000, g);
}

export async function pageJob(id) {
  const g = S.GEN;
  const j = await api("GET", "/api/jobs/" + id);
  if (g !== S.GEN) return;
  ribbon([["Session", [
    { icon: "stop", label: "Stop", off: !isAdmin() || !active(j), on: () => stopJob(j.id) },
    { icon: "retry", label: "Resume", off: !isAdmin() || j.kind !== "restore" || !["failed", "cancelled"].includes(j.status),
      on: async () => { const r = await act(() => api("POST", `/api/jobs/${j.id}/resume`), "Restore resumed: completed files are skipped"); if (r) location.hash = "#/job/" + r.job; } },
    { icon: "host", label: "Show job", off: j.host === "-", href: j.host !== "-" ? "#/host/" + enc(j.host) : null },
    { icon: "history", label: "History", href: "#/history" },
  ]]]);
  render(g, el("div", { class: "page", style: "padding:0" }, session(j, { full: true })));
  if (active(j)) autoRefresh(() => pageJob(id), 3000, g); else if (g === S.GEN) stopRefresh();
}

// ---------- host (job properties + restore points) ----------
export const DAYS = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "never (always incremental)"];

export async function pageHost(name, tab) {
  const g = S.GEN;
  tab = tab || "snapshots";
  SEL.host = name;
  const h = await api("GET", "/api/hosts/" + enc(name));
  if (g !== S.GEN) return;
  const s = h.status;
  ribbon(hostRibbon(Object.assign({ name }, h)));
  const tabs = el("div", { class: "tabs", role: "tablist" }, ...[["snapshots", "Restore points"], ["charts", "Charts"], ["jobs", "Sessions"], ["restores", "Restores"], ["config", "Job settings"], ["dbs", "Databases & services"]].map(([k, t]) =>
    el("a", { href: `#/host/${enc(name)}/${k}`, class: k === tab ? "on" : "", role: "tab", "aria-selected": k === tab ? "true" : "false" }, t)));
  const info = el("div", { class: "cards" },
    card("Agent", h.enrolled ? (s.online ? "Online" : "Offline") : "Not enrolled", el("div", { class: "muted" }, `${h.agent_hostname || ""} ${h.agent_version || ""} · seen ${ago(h.last_seen)}`),
      outdated(h) ? el("div", {}, st("warning", `outdated (server ${S.ME.version})`)) : null),
    h.health ? card("Host", h.health.os || "Linux", el("div", { class: "muted" }, `${h.health.kernel} · ${h.health.arch}`),
      el("div", { class: "muted" }, healthText(h.health)),
      skewed(h.health) ? el("div", {}, st("warning", `clock ${h.health.skew > 0 ? "ahead" : "behind"} by ${Math.abs(h.health.skew)} s`)) : null) : null,
    card("Last success", ago(s.last_ok), s.last_job ? el("div", {}, st(s.last_job.status)) : null),
    card("Schedule", h.paused ? "Disabled" : (h.schedule ? `Daily ${h.schedule}` : "Manual only"), el("div", { class: "muted" }, `${h.tz || h.default_tz} · full: ${DAYS[h.full_day]}`)),
    card("Retention", `${h.retention} restore points`),
    s.active ? card("Active session", st("running", s.active.kind), el("div", { class: "muted" }, s.active.progress || "pending")) : null);
  let body;
  if (tab === "snapshots") body = await hostSnapshots(name);
  else if (tab === "charts") body = await hostCharts(name);
  else if (tab === "jobs") body = await hostJobs(name);
  else if (tab === "restores") body = await hostRestores(name);
  else if (tab === "config") body = hostConfig(name, h);
  else body = await hostDbs(name, h);
  if (!render(g, el("div", { class: "page" }, el("h1", {}, statusIcon(s.state), name, el("span", { class: "muted" }, "· Linux agent backup")), info, tabs, body))) return;
  // Refresh only while something runs: re-rendering swaps inputs out from under the pointer.
  if (tab !== "config" && s.active) autoRefresh(() => pageHost(name, tab), 5000, g); else stopRefresh();
}

// Size, new data and duration of the host's restore points over time.
export async function hostCharts(name) {
  const snaps = (await api("GET", `/api/hosts/${enc(name)}/snapshots`)).slice().reverse(); // oldest first
  if (snaps.length < 2) return el("div", { class: "empty" }, "Charts need at least two restore points.");
  const xs = snaps.map((s) => s.finished || s.started);
  const day = timeFmt(xs);
  return el("div", { class: "charts" },
    lineChart({ title: "Restore point size and new data", xs, fmt: fmtBytes, xfmt: day, series: [
      { name: "Size", values: snaps.map((s) => s.size || 0), color: "var(--blue)" },
      { name: "New data", values: snaps.map((s) => s.bytes_new || 0), color: "var(--accent)" }] }),
    lineChart({ title: "Backup duration", xs, fmt: (v) => secs(Math.round(v)), xfmt: day, series: [
      { name: "Duration", values: snaps.map((s) => Math.max(0, (s.finished || 0) - (s.started || 0))), color: "var(--yellow)" }] }),
    lineChart({ title: "Files", xs, fmt: (v) => String(Math.round(v)), xfmt: day, series: [
      { name: "Files", values: snaps.map((s) => s.files || 0), color: "var(--grey)" }] }));
}

// File and database restores to or from this host.
export async function hostRestores(name) {
  const list = (await api("GET", "/api/jobs?limit=1000")).filter((j) => {
    if (j.kind !== "restore" && j.kind !== "dbrestore") return false;
    let p = {};
    try { p = JSON.parse(j.params); } catch (_) { /* ignore */ }
    j.p = p;
    return j.host === name || p.src_host === name;
  });
  return grid(list, [
    ["When", (j) => fmtTime(j.started || j.created), null, (j) => -(j.started || j.created || 0)],
    ["Type", (j) => kind(j.kind)], ["Status", (j) => st(jst(j))],
    ["From", (j) => `${j.p.src_host || "?"} · ${j.p.snapshot ? snapId(j.p.snapshot) : "?"}`],
    ["To", (j) => `${j.host}:${j.kind === "dbrestore" ? (j.p.container || "native") + (j.p.database ? "/" + j.p.database : "") : j.p.target || "original location"}`],
    ["Items", (j) => el("span", { class: "trunc mono", title: (j.p.paths || [j.p.path]).join("\n") }, (j.p.paths || [j.p.path]).filter(Boolean).join(", "))],
    ["By", (j) => j.user || "–"],
  ], { id: "restores", key: (j) => j.id, open: (j) => (location.hash = "#/job/" + j.id), onSelect: () => {}, empty: "No restores yet." });
}

export async function hostJobs(name) {
  const list = await api("GET", "/api/jobs?host=" + enc(name));
  return grid(list, [
    ["#", (j) => j.id, "num", (j) => j.id], ["Session type", (j) => kind(j.kind)], ["Status", (j) => st(jst(j))],
    ["Start time", (j) => fmtTime(j.started || j.created), null, (j) => -(j.started || j.created || 0)], ["Duration", (j) => dur(j.started, j.finished), null, (j) => (j.started && j.finished ? j.finished - j.started : null)],
    ["Transferred", (j) => (j.bytes_new ? fmtBytes(j.bytes_new) : "–"), "num", (j) => j.bytes_new || 0], ["Details", (j) => el("span", { class: "muted" }, (j.error || j.progress || "").slice(0, 120))],
  ], { id: "hostjobs", key: (j) => j.id, open: (j) => (location.hash = "#/job/" + j.id), onSelect: () => {}, empty: "No sessions yet." });
}

export async function hostSnapshots(name) {
  const snaps = await api("GET", `/api/hosts/${enc(name)}/snapshots`);
  return el("div", {}, snaps.length > 1 ? timeline(snaps, (sn) => `#/snap/${enc(name)}/${enc(sn.id)}?/`) : null, grid(snaps, [
    ["Restore point", (sn) => el("a", { class: "nm", href: `#/snap/${enc(name)}/${enc(sn.id)}?/` }, icon(sn.kind === "full" ? "full" : "restore"), snapId(sn.id))],
    ["Type", (sn) => (sn.kind === "full" ? "Full" : "Increment")],
    ["Duration", (sn) => dur(sn.started, sn.finished), null, (sn) => sn.finished - sn.started],
    ["Files", (sn) => sn.files, "num", (sn) => sn.files], ["Size", (sn) => fmtBytes(sn.size), "num", (sn) => sn.size || 0], ["New data", (sn) => fmtBytes(sn.bytes_new), "num", (sn) => sn.bytes_new || 0],
    ["DB dumps", (sn) => sn.dbs, "num", (sn) => sn.dbs], ["Warnings", (sn) => sn.warnings, "num", (sn) => sn.warnings],
    ["Test restore", (sn) => (sn.verify ? st(/^ok/i.test(sn.verify) ? "success" : "failed", el("span", { class: "trunc", title: sn.verify }, sn.verify)) : "–")],
    ["", (sn) => {
      const i = snaps.indexOf(sn);
      return el("span", { class: "row", style: "gap:2px;flex-wrap:nowrap" },
        el("button", { class: "icon", title: sn.protected ? "Protected from pruning: click to unprotect" : "Protect from pruning", "aria-label": "Toggle protection", disabled: !isAdmin(),
          onclick: () => act(() => api("PUT", `/api/snapshots/${enc(name)}/${enc(sn.id)}/protect`, { protected: !sn.protected }), "Saved").then(() => pageHost(name)) }, icon(sn.protected ? "lock" : "unlock")),
        snaps[i + 1] ? el("button", { class: "icon", title: "Compare with the previous restore point", "aria-label": "Compare", onclick: () => (location.hash = `#/diff/${enc(name)}/${enc(snaps[i + 1].id)}/${enc(sn.id)}`) }, icon("compare")) : null,
        isAdmin() ? el("button", { class: "icon", title: "Delete this restore point", "aria-label": "Delete", onclick: () => confirmDelete(name, sn.id) }, icon("trash")) : null);
    }],
  ], { id: "snaps", key: (sn) => sn.id, open: (sn) => (location.hash = `#/snap/${enc(name)}/${enc(sn.id)}?/`), onSelect: () => {}, empty: "No restore points yet." }));
}

export function confirmDelete(name, id) {
  const i = el("input", { required: true, placeholder: id });
  dialog("Delete restore point", [el("p", {}, `Type ${id} to delete it. Data only referenced by it is removed at the next maintenance run.`), field("Confirm", i)], "Delete", async () => {
    if (i.value !== id) throw new Error("confirmation does not match");
    await api("DELETE", `/api/snapshots/${enc(name)}/${enc(id)}`);
    toast("Deleted");
    pageHost(name);
  });
}


export function hostConfig(name, h) {
  const sched = el("input", { value: h.schedule, placeholder: "05:00 (empty = manual only)" });
  const tz = el("input", { value: h.tz, placeholder: h.default_tz });
  const ret = el("input", { type: "number", min: 1, max: 365, value: h.retention });
  const fd = el("select", {}, DAYS.map((d, i) => el("option", { value: i, selected: i === h.full_day }, d)));
  const paused = el("input", { type: "checkbox", checked: !!h.paused });
  const inc = el("textarea", {}, lines(h.includes));
  const exc = el("textarea", {}, lines(h.excludes));
  const stop = el("textarea", {}, lines(h.stop_services));
  const bw = el("input", { type: "number", min: 0, step: "0.1", value: h.bwlimit_kbit ? h.bwlimit_kbit / 1000 : 0 });
  const onefs = el("input", { type: "checkbox", checked: !!h.one_fs });
  const snap = el("input", { type: "checkbox", checked: !!h.fs_snapshot });
  const perdb = el("input", { type: "checkbox", checked: !!h.per_db_dumps });
  const g = h.gfs || {};
  const gfs = Object.fromEntries(["daily", "weekly", "monthly", "yearly"].map((k) => [k, el("input", { type: "number", min: 0, value: g[k] || 0, "aria-label": `GFS ${k}` })]));
  const bws = el("textarea", { placeholder: "mon-fri 08:00-18:00 20000 / * 22:00-06:00 0" }, lines(h.bw_schedule || []));
  const ign = el("textarea", {}, lines(h.ignore || []));
  // point-in-time recovery: detected PostgreSQL/MySQL containers, plus configured ones not running now
  const pitrOn = new Set(h.pitr || []);
  const pitrCands = [...new Set([...((h.detect || {}).dbs || []).filter((d) => d.container && ["postgres", "mysql"].includes(d.engine)).map((d) => d.container), ...pitrOn])];
  const pitrBoxes = pitrCands.map((c) => [c, el("input", { type: "checkbox", checked: pitrOn.has(c) })]);
  const pitrIv = el("input", { type: "number", min: 5, max: 1440, value: h.pitr_interval || 15 });
  const save = el("button", { disabled: !isAdmin(), onclick: () => act(() => api("PUT", "/api/hosts/" + enc(name), {
    schedule: sched.value, tz: tz.value, retention: Number(ret.value), full_day: Number(fd.value), paused: paused.checked,
    includes: unlines(inc.value), excludes: unlines(exc.value), stop_services: unlines(stop.value),
    bwlimit_kbit: Math.round(Number(bw.value || 0) * 1000), one_fs: onefs.checked, fs_snapshot: snap.checked, per_db_dumps: perdb.checked,
    gfs: Object.fromEntries(Object.entries(gfs).map(([k, i]) => [k, Number(i.value || 0)])), bw_schedule: unlines(bws.value), ignore: unlines(ign.value),
    pitr: pitrBoxes.filter(([, b]) => b.checked).map(([c]) => c), pitr_interval: Number(pitrIv.value || 15),
  }), "Saved") }, "Save");
  return el("div", {},
    el("div", { class: "panel" }, el("h2", { style: "margin-top:0" }, "Schedule"),
      el("div", { class: "form2" }, field("Run the job daily at (HH:MM)", sched), field("Time zone", tz), field("Full backup day", fd), field("Newest restore points to keep", ret)),
      el("label", { class: "row" }, paused, " Disabled (no scheduled runs)"),
      el("h3", {}, "GFS retention (optional)"),
      el("p", { class: "muted" }, "Also keep the newest restore point of each of the last N days, ISO weeks, months and years that have one (in the job's time zone). 0 = off."),
      el("div", { class: "form2" }, field("Daily", gfs.daily), field("Weekly", gfs.weekly), field("Monthly", gfs.monthly), field("Yearly", gfs.yearly))),
    el("div", { class: "panel" }, el("h2", { style: "margin-top:0" }, "Objects"),
      el("div", { class: "form2" }, field("Include paths (one per line; volume:<name> or volume:* for Docker volumes)", inc), field("Extra exclude paths (one per line, *suffix and volume:<name> allowed)", exc)),
      field("Ignored files (one pattern per line: a name such as *.tmp, or an absolute path such as /home/*/.cache; * and ? wildcards)", ign),
      el("div", { class: "row" }, el("button", { class: "ghost", disabled: !isAdmin(), onclick: () => { ign.value = lines(h.default_ignore || []); } }, "Reset to the default temp-file patterns")),
      el("p", { class: "muted" }, "Always excluded: " + (h.default_excludes || []).join(", ") + ", plus pseudo/network filesystems, swap files and raw data directories of successfully dumped databases.")),
    el("div", { class: "panel" }, el("h2", { style: "margin-top:0" }, "Application-aware processing"),
      field("Stop during backup (fallback for data without a consistent online dump: container or systemd unit names, one per line)", stop),
      el("label", { class: "row" }, perdb, " Also dump each PostgreSQL database on its own (pg_dump custom format) so one database or one table can be restored"),
      el("h3", {}, "Point-in-time recovery (optional)"),
      el("p", { class: "muted" }, "For the ticked database containers the agent streams the transaction log (PostgreSQL WAL, MySQL/MariaDB binlog) with a helper container and uploads it at the interval below; restores can then go to any second between the first restore point and the last upload. MySQL/MariaDB need binary logging (--log-bin)."),
      pitrBoxes.length ? el("div", {}, pitrBoxes.map(([c, b]) => el("label", { class: "row" }, b, " " + c))) : el("p", { class: "muted" }, "No PostgreSQL or MySQL/MariaDB containers detected (Detect DBs in the ribbon)."),
      el("div", { class: "form2" }, field("Log upload interval (minutes)", pitrIv))),
    el("div", { class: "panel" }, el("h2", { style: "margin-top:0" }, "Storage and network"),
      el("div", { class: "form2" }, field("Bandwidth limit in Mbit/s for uploads and restores (0 = unlimited)", bw),
        field(`Bandwidth windows: "<days> HH:MM-HH:MM <kbit/s>", first match wins, 0 = unlimited (now: ${h.bwlimit_now ? h.bwlimit_now + " kbit/s" : "unlimited"})`, bws)),
      el("label", { class: "row" }, onefs, " Stay on one filesystem: do not back up other filesystems mounted below the include paths"),
      el("label", { class: "row" }, snap, " Read from filesystem snapshots (btrfs, ZFS, LVM with free space in the volume group) for a consistent point in time"),
      el("p", { class: "muted" }, "Snapshots are taken just before the file walk and removed afterwards. Filesystems without snapshot support are read live. Nested btrfs subvolumes are not part of a snapshot.")),
    el("div", { class: "row" }, save));
}

export async function hostDbs(name, h) {
  const d = h.detect || {};
  const dbs = d.dbs || [];
  const ranges = (h.pitr || []).length ? await api("GET", `/api/hosts/${enc(name)}/pitr`) : [];
  const a = isAdmin();
  const pitr = (h.pitr || []).length ? el("div", {}, el("h2", {}, icon("clock"), "Point-in-time recovery"),
    el("div", { class: "row" }, el("button", { class: "ghost", disabled: !a, onclick: async () => { const r = await act(() => api("POST", `/api/hosts/${enc(name)}/pitr/upload`)); if (r) location.hash = "#/job/" + r.job; } }, "Upload logs now")),
    grid(h.pitr.map((c) => ({ c, r: ranges.find((x) => x.container === c), engine: (dbs.find((x) => x.container === c) || {}).engine })), [
      ["Container", (x) => el("span", { class: "nm" }, icon("db"), x.c)],
      ["Restorable from", (x) => (x.r ? fmtTime(x.r.from) : "–")], ["until (last log upload)", (x) => (x.r ? fmtTime(x.r.until) : "no logs yet")],
      ["Logs stored", (x) => (x.r ? fmtBytes(x.r.bytes) : "–"), "num"],
      ["", (x) => el("button", { class: "ghost", disabled: !a || !x.r, onclick: () => act(() => pitrDialog(name, x)) }, "Restore to a point in time…")],
    ])) : null;
  return el("div", {}, pitr,
    el("p", { class: "muted" }, "Databases are detected automatically before each backup and dumped consistently (pg_dumpall, mysqldump/mariadb-dump, mongodump, Redis BGSAVE, SQLite online backup). Use Detect DBs in the ribbon to refresh."),
    grid(dbs, [["Engine", (x) => el("span", { class: "nm" }, icon("db"), x.engine)], ["Container", (x) => x.container || "native"], ["Method", (x) => x.method],
      ["Raw data dir (excluded after dump)", (x) => el("span", { class: "mono" }, x.data_dir || "–")]], { empty: "No databases detected (yet)." }),
    d.containers ? el("div", {}, el("h2", {}, "Running containers"), el("p", { class: "mono" }, d.containers.join(", "))) : null);
}

// datetime-local value in local time for unix seconds
const localInput = (t) => { const d = new Date(t * 1000); d.setMinutes(d.getMinutes() - d.getTimezoneOffset()); return d.toISOString().slice(0, 19); };

async function pitrDialog(name, x) {
  const names = await hostNames();
  const when = el("input", { type: "datetime-local", step: 1, value: localInput(x.r.until), min: localInput(x.r.from), max: localInput(x.r.until) });
  const th = el("select", {}, names.map((n) => el("option", { value: n, selected: n === name }, n)));
  const pg = x.engine === "postgres";
  const target = el("input", { value: pg ? `/var/lib/rbackup-restore/${x.c}` : x.c, placeholder: pg ? "/var/lib/rbackup-restore/db" : "container name" });
  const confirm = el("input", { placeholder: `${name}/${x.c}` });
  dialog(`Point-in-time restore of ${x.c}`, [
    el("p", { class: "muted" }, pg
      ? "PostgreSQL: the newest base backup before the chosen time and the logs after it are written to a new directory on the target host, set up to recover until that time. Start PostgreSQL (same major version) with it as data directory; the running database is not touched."
      : "MySQL/MariaDB: the newest dump before the chosen time is loaded into the target container and the binlogs are replayed until that time. This overwrites the databases in the dump."),
    field("Restore to (your local time)", when), field("Target host", th), field(pg ? "Target directory (new or empty)" : "Target container", target),
    pg ? null : field("Type <target host>/<target container> to confirm", confirm)], "Restore", async () => {
    const r = await api("POST", "/api/pitr-restore", { host: name, container: x.c, time: Math.floor(new Date(when.value).getTime() / 1000), target_host: th.value, target: target.value.trim(), confirm: confirm.value.trim() });
    location.hash = "#/job/" + r.job;
  });
}
