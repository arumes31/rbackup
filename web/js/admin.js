import { render, el, icon, st, api, act, forecastText, fmtBytes, fmtTime, ago, dur, isAdmin, snapId, enc, jst, autoRefresh, field, card, lines, unlines, stopRefresh, S } from "./core.js";
import { ribbon, grid, dialog } from "./ui.js";
import { lineChart, timeFmt } from "./charts.js";

// Repository size and free disk over the daily samples, with the free-space trend continued
// until the disk is full (dashed) when it shrinks.
function growthChart(h) {
  const rows = h.stats || [];
  if (rows.length < 2) return el("p", { class: "muted" }, "The growth chart needs two daily samples (one per maintenance run).");
  const xs = rows.map((r) => r.ts);
  const series = [
    { name: "Repository", values: rows.map((r) => r.repo), color: "var(--blue)" },
    { name: "Free disk", values: rows.map((r) => r.free), color: "var(--accent)" },
  ];
  const f = h.forecast || {};
  if (f.days_until_full !== null && f.days_until_full !== undefined && f.free_change_per_day < 0) {
    const last = rows[rows.length - 1];
    const end = last.ts + Math.min(f.days_until_full, 365) * 86400;
    xs.push(end);
    series[0].values.push(null);
    series[1].values.push(null);
    series.push({ name: `Free disk trend (full in ~${f.days_until_full} days)`, values: [...rows.map(() => null), Math.max(0, last.free + f.free_change_per_day * Math.min(f.days_until_full, 365))], color: "var(--red)", dash: "5 4" });
    // the trend line starts at the last sample
    series[2].values[rows.length - 1] = last.free;
  }
  // polylines skip missing values: keep only the defined points per series
  const clean = series.map((s) => ({ ...s, xs: xs.filter((_, i) => s.values[i] !== null), values: s.values.filter((v) => v !== null) }));
  return el("div", { class: "charts" }, clean.length === 2
    ? lineChart({ title: "Repository growth and free disk", xs, series: clean, fmt: fmtBytes, xfmt: timeFmt(xs) })
    : lineChart({ title: "Repository growth, free disk and trend", xs, series: clean, fmt: fmtBytes, xfmt: timeFmt(xs) }));
}

function ackAlert(a, done) {
  const note = el("input", { placeholder: "optional note, e.g. what was done" });
  dialog("Acknowledge alert", [el("p", {}, a.subject), field("Note", note)], "Acknowledge", async () => {
    await api("POST", `/api/alerts/${a.id}/ack`, { note: note.value });
    done();
  });
}

function alertsGrid(alerts, done) {
  return grid(alerts, [
    ["Time", (x) => fmtTime(x.ts), null, (x) => -x.ts],
    ["Alert", (x) => el("a", { href: "#/alert/" + x.id }, st(x.ack_ts ? "success" : "warning", x.subject))],
    ["Mail", (x) => el("span", { class: "muted" }, x.mailed || "–")],
    ["Acknowledged", (x) => (x.ack_ts ? el("span", { class: "muted" }, `${x.ack_by} · ${ago(x.ack_ts)}${x.ack_note ? " · " + x.ack_note : ""}`) : "–")],
    ["", (x) => (!x.ack_ts && isAdmin() ? el("button", { type: "button", class: "ghost", onclick: (ev) => { ev.stopPropagation(); ackAlert(x, done); } }, "Acknowledge") : ""), null, false],
  ], { id: "alerts", key: (x) => x.id, open: (x) => (location.hash = "#/alert/" + x.id), onSelect: () => {}, empty: "No alerts." });
}

export async function pageAlerts() {
  const g = S.GEN;
  const all = await api("GET", "/api/alerts");
  if (g !== S.GEN) return;
  const showAck = el("input", { type: "checkbox", checked: localStorage.getItem("rb.showAcked") === "1",
    onchange: () => { localStorage.setItem("rb.showAcked", showAck.checked ? "1" : "0"); pageAlerts(); } });
  const list = showAck.checked ? all : all.filter((a) => !a.ack_ts);
  ribbon([]);
  render(g, el("div", { class: "page" }, el("h1", {}, icon("mail"), "Alerts"),
    el("label", { class: "row inline" }, showAck, ` Show acknowledged alerts (${all.filter((a) => a.ack_ts).length})`),
    alertsGrid(list, pageAlerts)));
  autoRefresh(pageAlerts, 30000, g);
}

export async function pageAlert(id) {
  const g = S.GEN;
  const a = await api("GET", "/api/alerts/" + enc(id));
  if (g !== S.GEN) return;
  const m = /^job:(\d+)$/.exec(a.key || "");
  const host = /^stale:(.+)$/.exec(a.key || "");
  ribbon([["Alert", [
    { icon: "check", label: "Acknowledge", off: !isAdmin() || !!a.ack_ts, on: () => ackAlert(a, () => pageAlert(id)) },
    m ? { icon: "job", label: "Open session", href: "#/job/" + m[1] } : null,
    host ? { icon: "host", label: "Open job", href: "#/host/" + enc(host[1]) } : null,
    { icon: "list", label: "All alerts", href: "#/health/alerts" },
  ]]]);
  render(g, el("div", { class: "page" },
    el("h1", {}, icon("mail"), a.subject),
    el("dl", { class: "summary" },
      el("dt", {}, "Raised"), el("dd", {}, fmtTime(a.ts)),
      el("dt", {}, "E-mail"), el("dd", {}, a.mailed || "–"),
      el("dt", {}, "Acknowledged"), el("dd", {}, a.ack_ts ? `by ${a.ack_by}, ${fmtTime(a.ack_ts)}${a.ack_note ? ": " + a.ack_note : ""}` : "not yet"),
      m ? [el("dt", {}, "Session"), el("dd", {}, el("a", { href: "#/job/" + m[1] }, "#" + m[1]))] : null),
    el("h2", {}, "Message"), el("pre", { class: "log" }, a.body || "")));
  stopRefresh();
}

// ---------- health ----------
export async function pageHealth() {
  const g = S.GEN;
  const h = await api("GET", "/api/health");
  if (g !== S.GEN) return;
  const lv = h.last_verify;
  const a = isAdmin();
  ribbon([["Verify", [
    { icon: "shield", label: "Verify now", off: !a, on: () => act(() => api("POST", "/api/health/verify", { full: false }), "Verification started (sample + test restores)") },
    { icon: "shield", label: "Full verify", off: !a, on: () => act(() => api("POST", "/api/health/verify", { full: true }), "Full verification started") },
  ]], ["Repository", [
    { icon: "key", label: "Migrate chunk IDs", off: !a || h.chunk_ids !== "plain", on: () => migrateDialog(h) },
  ]]]);
  const used = h.disk.total - h.disk.free;
  render(g, el("div", { class: "page" },
    el("h1", {}, icon("health"), "Repository health"),
    el("div", { class: "cards" },
      card("Backup disk free", fmtBytes(h.disk.free), h.disk.total ? el("div", { class: "bar" }, el("div", { style: `width:${(100 * used / h.disk.total).toFixed(1)}%` })) : null),
      card("Repository", fmtBytes(h.disk.repo)),
      card("Last chunk verify", lv ? `${lv.checked}/${lv.total}` : "never", lv ? el("div", {}, st(lv.bad ? "failed" : "success", `${lv.bad} bad · ${ago(lv.ts)}`)) : null),
      card("Disk full in", forecastText(h.forecast), el("div", { class: "muted" }, h.forecast && h.forecast.free_change_per_day !== undefined
        ? `free space ${h.forecast.free_change_per_day < 0 ? "−" : "+"}${fmtBytes(Math.abs(h.forecast.free_change_per_day))} per day (${h.forecast.samples} daily samples)` : "needs 3 daily samples")),
      card("Storage", `${h.packs.chunks} chunks in ${h.packs.packs} packs`, h.bad_chunks
        ? el("div", {}, st("warning", `${h.bad_chunks} damaged chunks removed, re-uploaded by the next backups`)) : el("div", { class: "muted" }, "no damaged chunks pending")),
      card("Deduplication", h.logical && h.disk.repo ? `${(h.logical.all / h.disk.repo).toFixed(1)} : 1` : "–",
        el("div", { class: "muted" }, h.logical ? `${fmtBytes(h.logical.all)} in all restore points, stored in ${fmtBytes(h.disk.repo)}` : "")),
      card("Latest restore points", h.logical ? fmtBytes(h.logical.latest) : "–",
        el("div", { class: "muted" }, "newest restore point of every host together (what a full recovery restores)")),
      card("Chunk IDs", { plain: "plain BLAKE3", migrating: "migrating…", keyed: "keyed BLAKE3" }[h.chunk_ids] || "–",
        h.chunk_ids === "keyed" ? el("div", { class: "muted" }, "chunk file names reveal nothing about the content")
          : el("div", {}, st("warning", h.chunk_ids === "plain" ? "file names can confirm a known file is stored: migrate" : "backups and restores wait until it is done")))),
    growthChart(h),
    el("h2", {}, "Maintenance sessions (retention, GC, chunk verification, test restores)"),
    grid(h.maintenance, [["#", (m) => m.id, "num"], ["Status", (m) => st(jst(m))], ["Start time", (m) => fmtTime(m.started || m.created)],
      ["Duration", (m) => dur(m.started, m.finished)], ["Details", (m) => el("span", { class: "muted trunc wide", title: m.error || m.progress || "" }, m.error || m.progress || "")]],
    { key: (m) => m.id, open: (m) => (location.hash = "#/job/" + m.id), onSelect: () => {}, empty: "No maintenance runs yet." }),
    el("h2", {}, "Test restores"),
    grid(h.test_restores, [["Host", (t) => el("span", { class: "nm" }, icon("host"), t.host)], ["Restore point", (t) => el("a", { href: `#/snap/${enc(t.host)}/${enc(t.id)}?/` }, snapId(t.id))],
      ["Result", (t) => st(/^ok/i.test(t.verify) ? "success" : "failed", t.verify)]], { empty: "None yet (weekly on Sundays, or press Verify now)." }),
    el("h2", {}, "Open alerts ", el("a", { href: "#/health/alerts", class: "muted" }, "(all alerts)")),
    alertsGrid(h.alerts.filter((x) => !x.ack_ts), pageHealth)));
  autoRefresh(pageHealth, 15000, g);
}

// ---------- settings ----------
export async function pageSettings(tab) {
  const g = S.GEN;
  tab = tab || "general";
  const titles = { general: "General", mail: "E-mail alerts", copies: "Copy backups", users: "Users", key: "Repository key", audit: "Audit log" };
  let body;
  if (tab === "users") body = await settingsUsers();
  else if (tab === "copies") body = await settingsCopies();
  else if (tab === "key") body = settingsKey();
  else if (tab === "audit") body = await settingsAudit();
  else body = await settingsForm(tab);
  if (g !== S.GEN) return;
  ribbon([]);
  render(g, el("div", { class: "page" }, el("h1", {}, icon("gear"), titles[tab] || "Settings"), body));
  stopRefresh();
}

function migrateDialog(h) {
  const old = h.agents_before_0_6 || [];
  dialog("Migrate chunk IDs", [
    el("p", {}, "Every chunk is stored again under a keyed ID and every restore point is rewritten; then the old chunks are removed. ",
      "This needs free space about the size of the repository and runs as one maintenance session; backups and restores wait in the queue until it is done. ",
      "It resumes by itself after a restart."),
    old.length ? el("p", {}, st("warning", `Agents older than 0.6.0 cannot back up or restore afterwards until they are updated: ${old.join(", ")}`)) : null,
  ], "Start migration", async () => {
    const r = await api("POST", "/api/health/migrate");
    location.hash = "#/job/" + r.job;
  });
}

export async function settingsForm(tab) {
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
  const lock = tab === "mail" ? null : el("p", { class: "muted" }, "Retention lock: restore points younger than ", el("b", {}, `${s.retention_lock_days ?? 7} days`),
    " cannot be deleted by anyone (set on the server with ", el("span", { class: "mono" }, "RBACKUP_RETENTION_LOCK_DAYS"), ").");
  return el("div", { class: "panel" }, el("div", { class: "form2" }, fields), lock, ex ? field("Default excludes for all hosts (one per line)", ex) : null,
    el("div", { class: "row" }, el("button", { disabled: !isAdmin(), onclick: save }, "Save"),
      tab === "mail" && isAdmin() ? el("button", { class: "ghost", onclick: () => save().then(() => act(() => api("POST", "/api/settings/test-mail"), "Test mail sent")) }, "Save & send test mail") : null));
}

export async function settingsCopies() {
  const list = await api("GET", "/api/copies");
  const a = isAdmin();
  const where = (c) => c.config.kind === "path" ? c.config.path : `${c.config.s3.endpoint} / ${c.config.s3.bucket}${c.config.s3.prefix ? "/" + c.config.s3.prefix : ""}`;
  return el("div", {},
    el("p", { class: "muted" }, "A copy backup mirrors the encrypted repository to a second place after each daily maintenance run (or on Run now): a directory such as a USB disk or NFS mount, or an S3 bucket (AWS, MinIO, Backblaze B2, Wasabi, ...). ",
      "The copy holds only encrypted data; with the repository key it is a complete repository for rbackup dr-list / dr-restore."),
    el("div", { class: "panel", style: "padding:0" }, grid(list, [
      ["Name", (c) => el("span", { class: "nm" }, icon("download"), c.name)],
      ["Target", (c) => el("span", { class: "mono trunc wide", title: where(c) }, (c.config.kind === "s3" ? "S3: " : "") + where(c))],
      ["Enabled", (c) => (c.enabled ? "yes" : "no")],
      ["Last run", (c) => (c.last_job ? el("a", { href: "#/job/" + c.last_job }, st(c.last_status === "success" ? "success" : "failed", `${c.last_status} · ${ago(c.last_ts)}`)) : "never")],
      ["", (c) => el("span", { class: "row", style: "gap:2px;flex-wrap:nowrap" },
        el("button", { class: "icon", title: "Run now", "aria-label": "Run now", disabled: !a, onclick: async () => { const r = await act(() => api("POST", `/api/copies/${enc(c.name)}/run`)); if (r) location.hash = "#/job/" + r.job; } }, icon("play")),
        el("button", { class: "icon", title: "Edit", "aria-label": "Edit", disabled: !a, onclick: () => copyDialog(c) }, icon("edit")),
        el("button", { class: "icon", title: "Delete (the copied data stays where it is)", "aria-label": "Delete", disabled: !a, onclick: () => act(() => api("DELETE", `/api/copies/${enc(c.name)}`), "Deleted").then(() => pageSettings("copies")) }, icon("trash")))],
    ], { empty: "No copy backups configured." })),
    el("div", { class: "row" }, el("button", { disabled: !a, onclick: () => copyDialog(null) }, "Add copy backup")));
}

function copyDialog(c) {
  const cfg = c ? c.config : { kind: "path", path: "", s3: { endpoint: "", region: "", bucket: "", prefix: "", access_key: "", secret_key: "", path_style: false } };
  const name = el("input", { value: c ? c.name : "", disabled: !!c, placeholder: "offsite", "aria-label": "Name" });
  const kind = el("select", { "aria-label": "Type" }, el("option", { value: "path", selected: cfg.kind === "path" }, "Directory (USB disk, NFS, ...)"), el("option", { value: "s3", selected: cfg.kind === "s3" }, "S3 bucket"));
  const path = el("input", { value: cfg.path, placeholder: "/mnt/usb-backup/rbackup" });
  const s = cfg.s3, inp = (k, ph, type = "text") => el("input", { value: s[k] || "", placeholder: ph, type, "aria-label": k });
  const s3 = { endpoint: inp("endpoint", "https://s3.eu-central-1.amazonaws.com"), region: inp("region", "eu-central-1"), bucket: inp("bucket", "my-backups"),
    prefix: inp("prefix", "rbackup/"), access_key: inp("access_key", "access key"), secret_key: inp("secret_key", "secret key", "password") };
  const pathStyle = el("input", { type: "checkbox", checked: !!s.path_style });
  const enabled = el("input", { type: "checkbox", checked: c ? c.enabled : true });
  const pathBox = el("div", {}, field("Directory (absolute, outside the repository; it must exist)", path));
  const s3Box = el("div", {}, el("div", { class: "form2" }, field("Endpoint", s3.endpoint), field("Region", s3.region), field("Bucket", s3.bucket), field("Key prefix (optional)", s3.prefix),
    field("Access key", s3.access_key), field("Secret key", s3.secret_key)), el("label", { class: "row" }, pathStyle, " Path-style requests (MinIO and most self-hosted stores)"));
  const show = () => { pathBox.hidden = kind.value !== "path"; s3Box.hidden = kind.value !== "s3"; };
  kind.onchange = show;
  show();
  const body = () => ({ name: name.value.trim(), enabled: enabled.checked, config: { kind: kind.value, path: path.value.trim(),
    s3: { ...Object.fromEntries(Object.entries(s3).map(([k, i]) => [k, i.value.trim()])), path_style: pathStyle.checked } } });
  const test = el("button", { type: "button", class: "ghost", onclick: () => act(() => api("POST", "/api/copy-test", body()), "Connection works: a test file was written, read back and removed") }, "Test");
  dialog(c ? "Edit copy backup " + c.name : "Add copy backup", [field("Name", name), field("Type", kind), pathBox, s3Box,
    el("label", { class: "row" }, enabled, " Run after each daily maintenance"), el("div", { class: "row" }, test)], "Save", async () => {
    const b = body();
    await api(c ? "PUT" : "POST", c ? `/api/copies/${enc(c.name)}` : "/api/copies", b);
    pageSettings("copies");
  });
}

export async function settingsUsers() {
  const cur = el("input", { type: "password", autocomplete: "current-password", placeholder: "your current password", "aria-label": "Your current password" });
  const pw = el("input", { type: "password", autocomplete: "new-password", minlength: 10, placeholder: "new password (min 10)", "aria-label": "New password" });
  const own = el("div", {},
    el("div", { class: "panel" }, el("b", {}, "Confirm with your current password"), el("div", { class: "row", style: "margin-top:8px" }, cur, el("span", { class: "muted" }, "Every change on this page needs it."))),
    el("div", { class: "panel" }, el("b", {}, `Change my password (${S.ME.user})`), el("div", { class: "row", style: "margin-top:8px" }, pw,
      el("button", { onclick: () => act(() => api("PUT", "/api/users/" + enc(S.ME.user), { password: pw.value, current_password: cur.value }), "Password changed").then(() => { cur.value = pw.value = ""; }) }, "Change"))));
  if (!isAdmin()) return own;
  const users = await api("GET", "/api/users");
  const n = el("input", { placeholder: "name", "aria-label": "User name" }), p = el("input", { type: "password", placeholder: "password (min 10)", autocomplete: "new-password", "aria-label": "Password" });
  const r = el("select", { "aria-label": "Role" }, el("option", { value: "viewer" }, "viewer (read-only)"), el("option", { value: "admin" }, "admin"));
  return el("div", {}, own,
    el("div", { class: "panel", style: "padding:0" }, grid(users, [["User", (u) => el("span", { class: "nm" }, icon("user"), u.name)], ["Role", (u) => u.role],
      ["", (u) => (u.name !== S.ME.user ? el("button", { class: "icon", title: "Delete user", "aria-label": "Delete user", onclick: () => act(() => api("DELETE", "/api/users/" + enc(u.name), { current_password: cur.value }), "Deleted").then(() => pageSettings("users")) }, icon("trash")) : null)]], {})),
    el("div", { class: "panel row" }, n, p, r, el("button", { onclick: () => act(() => api("POST", "/api/users", { name: n.value, password: p.value, role: r.value, current_password: cur.value }), "User added").then(() => pageSettings("users")) }, "Add user")));
}

export function settingsKey() {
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

export async function settingsAudit() {
  if (!isAdmin()) return el("p", { class: "muted" }, "Admins only.");
  const a = await api("GET", "/api/audit");
  return grid(a, [["Time", (x) => fmtTime(x.ts)], ["User", (x) => x.user], ["Action", (x) => x.action], ["Details", (x) => el("span", { class: "mono" }, x.detail)]], { empty: "No entries." });
}
