import { SEL, render, el, icon, statusIcon, kind, st, api, toast, act, fmtBytes, fmtTime, ago, now, dur, isAdmin, snapId, enc, active, jst, nextRun, outdated, healthText, skewed, autoRefresh, field, card, lines, unlines, stopRefresh, S } from "./core.js";
import { ribbon, renderNav, dialog, grid, stopJob, hostRibbon } from "./ui.js";
import { session } from "./session.js";

// ---------- home: backup jobs grid ----------
export async function pageHome() {
  const g = S.GEN;
  const d = await api("GET", "/api/dashboard");
  if (g !== S.GEN) return;
  S.DASH = d;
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
    ["Agent", (h) => outdated(h) ? el("span", { title: `Server is ${S.ME.version}: use Update agent` }, st("warning", h.agent_version))
      : skewed(h.health) ? el("span", { title: `Agent clock is ${h.health.skew} s off` }, st("warning", h.agent_version))
      : el("span", { class: "muted" }, h.agent_version || "–")],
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
export async function pageBackups() {
  const g = S.GEN;
  const d = await api("GET", "/api/dashboard");
  if (g !== S.GEN) return;
  S.DASH = d;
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

export async function pageJob(id) {
  const g = S.GEN;
  const j = await api("GET", "/api/jobs/" + id);
  if (g !== S.GEN) return;
  ribbon([["Session", [
    { icon: "stop", label: "Stop", off: !isAdmin() || !active(j), on: () => stopJob(j.id) },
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
  const tabs = el("div", { class: "tabs" }, ...[["snapshots", "Restore points"], ["jobs", "Sessions"], ["config", "Job settings"], ["dbs", "Databases & services"]].map(([k, t]) =>
    el("a", { href: `#/host/${enc(name)}/${k}`, class: k === tab ? "on" : "" }, t)));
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
  else if (tab === "jobs") body = await hostJobs(name);
  else if (tab === "config") body = hostConfig(name, h);
  else body = hostDbs(name, h);
  if (!render(g, el("div", { class: "page" }, el("h1", {}, statusIcon(s.state), name, el("span", { class: "muted" }, "· Linux agent backup")), info, tabs, body))) return;
  // Refresh only while something runs: re-rendering swaps inputs out from under the pointer.
  if (tab !== "config" && s.active) autoRefresh(() => pageHost(name, tab), 5000, g); else stopRefresh();
}

export async function hostJobs(name) {
  const list = await api("GET", "/api/jobs?host=" + enc(name));
  return grid(list, [
    ["#", (j) => j.id, "num"], ["Session type", (j) => kind(j.kind)], ["Status", (j) => st(jst(j))],
    ["Start time", (j) => fmtTime(j.started || j.created)], ["Duration", (j) => dur(j.started, j.finished)],
    ["Transferred", (j) => (j.bytes_new ? fmtBytes(j.bytes_new) : "–"), "num"], ["Details", (j) => el("span", { class: "muted" }, (j.error || j.progress || "").slice(0, 120))],
  ], { key: (j) => j.id, open: (j) => (location.hash = "#/job/" + j.id), onSelect: () => {}, empty: "No sessions yet." });
}

export async function hostSnapshots(name) {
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
  const save = el("button", { disabled: !isAdmin(), onclick: () => act(() => api("PUT", "/api/hosts/" + enc(name), {
    schedule: sched.value, tz: tz.value, retention: Number(ret.value), full_day: Number(fd.value), paused: paused.checked,
    includes: unlines(inc.value), excludes: unlines(exc.value), stop_services: unlines(stop.value),
    bwlimit_kbit: Math.round(Number(bw.value || 0) * 1000), one_fs: onefs.checked, fs_snapshot: snap.checked, per_db_dumps: perdb.checked,
  }), "Saved") }, "Save");
  return el("div", {},
    el("div", { class: "panel" }, el("h2", { style: "margin-top:0" }, "Schedule"),
      el("div", { class: "form2" }, field("Run the job daily at (HH:MM)", sched), field("Time zone", tz), field("Active full backup day", fd), field("Restore points to keep", ret)),
      el("label", { class: "row" }, paused, " Disabled (no scheduled runs)")),
    el("div", { class: "panel" }, el("h2", { style: "margin-top:0" }, "Objects"),
      el("div", { class: "form2" }, field("Include paths (one per line)", inc), field("Extra exclude paths (one per line, *suffix allowed)", exc)),
      el("p", { class: "muted" }, "Always excluded: " + (h.default_excludes || []).join(", ") + ", plus pseudo/network filesystems, swap files and raw data directories of successfully dumped databases.")),
    el("div", { class: "panel" }, el("h2", { style: "margin-top:0" }, "Application-aware processing"),
      field("Stop during backup (fallback for data without a consistent online dump: container or systemd unit names, one per line)", stop),
      el("label", { class: "row" }, perdb, " Also dump each PostgreSQL database on its own (pg_dump custom format) so one database or one table can be restored")),
    el("div", { class: "panel" }, el("h2", { style: "margin-top:0" }, "Storage and network"),
      el("div", { class: "form2" }, field("Bandwidth limit in Mbit/s for uploads and restores (0 = unlimited)", bw)),
      el("label", { class: "row" }, onefs, " Stay on one filesystem: do not back up other filesystems mounted below the include paths"),
      el("label", { class: "row" }, snap, " Read from filesystem snapshots (btrfs, ZFS, LVM with free space in the volume group) for a consistent point in time"),
      el("p", { class: "muted" }, "Snapshots are taken just before the file walk and removed afterwards. Filesystems without snapshot support are read live. Nested btrfs subvolumes are not part of a snapshot.")),
    el("div", { class: "row" }, save));
}

export function hostDbs(name, h) {
  const d = h.detect || {};
  const dbs = d.dbs || [];
  return el("div", {},
    el("p", { class: "muted" }, "Databases are detected automatically before each backup and dumped consistently (pg_dumpall, mysqldump/mariadb-dump, mongodump, Redis BGSAVE, SQLite online backup). Use Detect DBs in the ribbon to refresh."),
    grid(dbs, [["Engine", (x) => el("span", { class: "nm" }, icon("db"), x.engine)], ["Container", (x) => x.container || "native"], ["Method", (x) => x.method],
      ["Raw data dir (excluded after dump)", (x) => el("span", { class: "mono" }, x.data_dir || "–")]], { empty: "No databases detected (yet)." }),
    d.containers ? el("div", {}, el("h2", {}, "Running containers"), el("p", { class: "mono" }, d.containers.join(", "))) : null);
}
