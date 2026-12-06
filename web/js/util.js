// Pure helpers without DOM access (unit-tested with node --test in tests/ui/unit).

export const fmtBytes = (n) => {
  if (n === null || n === undefined) return "–";
  const u = ["B", "KiB", "MiB", "GiB", "TiB"];
  let i = 0; n = Number(n);
  while (Math.abs(n) >= 1024 && i < u.length - 1) { n /= 1024; i++; }
  return (i ? n.toFixed(1) : n) + " " + u[i];
};
export const secs = (s) => (s < 60 ? s + "s" : s < 3600 ? `${Math.floor(s / 60)}m ${s % 60}s` : `${Math.floor(s / 3600)}h ${Math.floor((s % 3600) / 60)}m`);
export const snapId = (id) => id.replace(/^(\d{4})(\d\d)(\d\d)T(\d\d)(\d\d)(\d\d)Z$/, "$1-$2-$3 $4:$5:$6 UTC");

// "~42 days" when free space shrinks, else a short reason.
export function forecastText(f) {
  if (!f || f.samples < 3) return "not enough data";
  if (f.days_until_full === null || f.days_until_full === undefined) return "not shrinking";
  return `~${f.days_until_full} days`;
}

// ---------- sorting ----------
// Numbers sort numerically, empty values last, text case-insensitively with numeric parts.
export function compare(a, b) {
  const empty = (v) => v === null || v === undefined || v === "" || v === "–";
  if (empty(a) || empty(b)) return empty(a) === empty(b) ? 0 : empty(a) ? 1 : -1;
  if (typeof a === "number" && typeof b === "number") return a - b;
  return String(a).localeCompare(String(b), undefined, { numeric: true, sensitivity: "base" });
}
const isEmpty = (v) => v === null || v === undefined || v === "" || v === "–";
// Empty values stay last in both directions; the direction applies to the others.
export function sortRows(rows, value, dir) {
  const k = rows.map((r, i) => [value(r), i, r]);
  k.sort((x, y) => {
    const ex = isEmpty(x[0]), ey = isEmpty(y[0]);
    if (ex || ey) return ex === ey ? x[1] - y[1] : ex ? 1 : -1;
    return compare(x[0], y[0]) * (dir === "desc" ? -1 : 1) || x[1] - y[1];
  });
  return k.map((x) => x[2]);
}

// ---------- session log ----------
// "HH:MM:SS message" lines; level from the wording the agent and server use.
export function parseLog(text) {
  return (text || "").split("\n").filter(Boolean).map((l) => {
    const m = l.match(/^(\d\d:\d\d:\d\d) (.*)$/);
    const msg = m ? m[2] : l;
    const level = /\b(error|failed|fail)\b/i.test(msg) ? "error" : /\bwarn(ing)?\b/i.test(msg) ? "warning" : "info";
    return { time: m ? m[1] : "", msg, level };
  });
}
export function filterLog(lines, level, term) {
  const t = (term || "").toLowerCase();
  return lines.filter((l) => (level === "error" ? l.level === "error" : level === "warning" ? l.level !== "info" : true) && (!t || l.msg.toLowerCase().includes(t)));
}

// First absolute path in a warning ("walk: /var/x: Permission denied" -> "/var/x").
export function warningPath(w) {
  const m = String(w).match(/(?:^|[\s(])(\/[^\s:,()]+)/);
  return m ? m[1] : null;
}
export const parentDir = (p) => p.replace(/\/[^/]*$/, "") || "/";

// Maintenance log -> phases with a status ("ok" | "problem" | "skipped") and the detail lines.
export function maintenancePhases(text) {
  const lines = parseLog(text).map((l) => l.msg);
  const problems = lines.filter((m) => m.startsWith("PROBLEM: ")).map((m) => m.slice(9));
  const phases = [
    ["Retention", /^pruned /, /^prune /], ["Garbage collection", /^gc[: ]/, /^gc: /], ["Packing", /chunks stored in \d+ packs|small chunk files/, /^repack: /],
    ["Chunk verification", /^verify:/, /^(chunk |removing damaged)/], ["Database", /^database: /, /^database upkeep: /], ["Test restores", /^test restore /, /^test restore /],
  ];
  const out = phases.map(([name, re, bad]) => {
    const own = lines.filter((m) => re.test(m));
    const status = problems.some((p) => bad.test(p)) ? "problem" : own.some((m) => /skipped/.test(m)) ? "skipped" : own.length ? "ok" : "none";
    return { name, lines: own, status };
  });
  return { phases: out, problems };
}

// ---------- throughput samples ----------
// Samples [{t, read, new}] -> rates per interval [{t, read, new}] in bytes/s.
export function rates(samples) {
  const out = [];
  for (let i = 1; i < samples.length; i++) {
    const a = samples[i - 1], b = samples[i], dt = b.t - a.t;
    if (dt > 0) out.push({ t: b.t, read: Math.max(0, (b.read - a.read) / dt), new: Math.max(0, (b.new - a.new) / dt) });
  }
  return out;
}

// ---------- charts ----------
// Map values to an SVG polyline in a w x h box (y grows downwards); returns "x,y x,y ...".
export function linePoints(xs, ys, w, h, { xmin, xmax, ymin = 0, ymax } = {}) {
  if (!xs.length) return "";
  const x0 = xmin ?? Math.min(...xs), x1 = xmax ?? Math.max(...xs);
  const y1 = ymax ?? Math.max(...ys, ymin + 1);
  const sx = (x) => (x1 === x0 ? w / 2 : ((x - x0) / (x1 - x0)) * w);
  const sy = (y) => h - ((y - ymin) / (y1 - ymin || 1)) * h;
  return xs.map((x, i) => `${sx(x).toFixed(1)},${sy(ys[i]).toFixed(1)}`).join(" ");
}
// Upper end of a chart axis: 1, 2 or 5 times a power of ten above max.
export function niceMax(max) {
  if (!(max > 0)) return 1;
  const p = 10 ** Math.floor(Math.log10(max));
  return [1, 2, 5, 10].map((m) => m * p).find((v) => v >= max);
}

// ---------- calendar ----------
// Days of the month grid (Monday first) for year/month (1-12): [{date: "YYYY-MM-DD", inMonth}].
export function monthGrid(year, month) {
  const first = new Date(Date.UTC(year, month - 1, 1));
  const lead = (first.getUTCDay() + 6) % 7; // days before the 1st (Monday = 0)
  const days = [];
  for (let i = -lead; days.length < 42; i++) {
    const d = new Date(Date.UTC(year, month - 1, 1 + i));
    days.push({ date: d.toISOString().slice(0, 10), inMonth: d.getUTCMonth() === month - 1 });
  }
  while (days.length > 35 && days.slice(-7).every((d) => !d.inMonth)) days.splice(-7);
  return days;
}
// Local calendar day of a unix time.
export const dayOf = (t) => { const d = new Date(t * 1000); return `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, "0")}-${String(d.getDate()).padStart(2, "0")}`; };
// Worst status of a day's backup sessions.
export function worst(statuses) {
  const order = ["failed", "missed", "warning", "running", "queued", "success", "cancelled"];
  return statuses.slice().sort((a, b) => order.indexOf(a) - order.indexOf(b))[0] || null;
}

// ---------- banners ----------
// Messages for the banner area from the dashboard: [{id, level, text, action?}].
export function banners(d, { uiVersion, outdated = 0, liveDown = false } = {}) {
  const out = [];
  if (!d) return out;
  if (liveDown) out.push({ id: "live", level: "warning", text: "Live updates are disconnected; reconnecting… (views still refresh periodically)" });
  if (uiVersion && d.server_version && d.server_version !== uiVersion) out.push({ id: "version-" + d.server_version, level: "info", text: `rbackup was updated to ${d.server_version}. Reload to use the new version.`, action: "reload" });
  const days = d.forecast && d.forecast.days_until_full;
  if (days !== null && days !== undefined && days < 30) out.push({ id: "disk", level: "error", text: `The backup disk will be full in about ${days} days at the current rate.` });
  if (d.key_exported === false) out.push({ id: "key", level: "warning", text: "The repository key has never been exported. Without it the backups cannot be read after a server loss.", action: "key" });
  if (outdated > 0) out.push({ id: "agents", level: "info", text: `${outdated} agents run an older version than the server: use Update agent.` });
  return out;
}
