import { el, icon, statusIcon, LABEL, kind, st, fmtBytes, fmtTime, now, dur, snapId, enc, active, jst, pref, S } from "./core.js";
import { parseLog, filterLog, warningPath, parentDir, maintenancePhases, rates } from "./util.js";
import { sparkline } from "./charts.js";

const LEVEL_ICON = { error: "failed", warning: "warning", info: "success" };

// ---------- session log with filter, search and follow ----------
// Filter and search survive the periodic re-render of a running session.
const logState = new Map();
function logView(text, id) {
  const state = logState.get(id) || { level: "all", term: "" };
  logState.set(id, state);
  const lines = parseLog(text);
  const level = el("select", { "aria-label": "Show log lines" },
    el("option", { value: "all" }, `All lines (${lines.length})`),
    el("option", { value: "warning" }, `Warnings and errors (${lines.filter((l) => l.level !== "info").length})`),
    el("option", { value: "error" }, `Errors (${lines.filter((l) => l.level === "error").length})`));
  const search = el("input", { type: "search", placeholder: "Search the log…", "aria-label": "Search the log", value: state.term });
  level.value = state.level;
  const follow = el("input", { type: "checkbox", checked: pref.get("followLog", true) });
  const body = el("div", { class: "logwrap" });
  const draw = () => {
    const shown = filterLog(lines, level.value, search.value);
    body.replaceChildren(shown.length
      ? el("table", { class: "log" }, el("tbody", {}, shown.map((l) => el("tr", {},
        el("td", {}, el("span", { class: "st" }, statusIcon(LEVEL_ICON[l.level]))), el("td", { class: "t" }, l.time), el("td", { class: "wrap" }, l.msg)))))
      : el("div", { class: "empty" }, lines.length ? "No lines match." : "No log yet."));
    if (follow.checked) setTimeout(() => { body.scrollTop = body.scrollHeight; });
  };
  level.onchange = () => { state.level = level.value; draw(); };
  search.oninput = () => { state.term = search.value; draw(); };
  follow.onchange = () => { pref.set("followLog", follow.checked); draw(); };
  draw();
  return el("div", { class: "logbox" },
    el("div", { class: "logbar row" }, level, search, el("label", { class: "row inline" }, follow, " Follow log")),
    body);
}

// Rates from the counter samples taken each time a running session is shown.
function throughput(j) {
  if (!S.samples.has(j.id)) S.samples.set(j.id, []);
  const s = S.samples.get(j.id);
  const last = s[s.length - 1];
  if (active(j) && (!last || last.t !== j.last_update)) s.push({ t: j.last_update || now(), read: j.bytes_read || 0, new: j.bytes_new || 0 });
  if (s.length > 60) s.splice(0, s.length - 60);
  return rates(s);
}

// Warnings with a path link to that folder in the restore point.
function warningRow(j, snapshot, w) {
  const p = warningPath(w);
  if (!p || !snapshot) return el("div", {}, w);
  const dir = parentDir(p);
  return el("div", {}, el("a", { href: `#/snap/${enc(j.host)}/${enc(snapshot)}?${dir.split("/").map(enc).join("/") || "/"}`, title: "Open this folder in the restore point" }, w));
}

function phasesView(log) {
  const { phases, problems } = maintenancePhases(log);
  const S_ICON = { ok: "success", problem: "failed", skipped: "warning", none: "idle" };
  return el("div", { class: "panel phases" },
    el("h3", {}, "Maintenance phases"),
    el("ol", {}, phases.map((p) => el("li", {}, st(S_ICON[p.status], p.name),
      el("span", { class: "muted" }, p.lines.length ? " · " + p.lines.join(" · ") : p.status !== "none" ? "" : p.name === "Retention" ? " · nothing to prune" : " · not part of this run")))),
    problems.length ? el("details", {}, el("summary", {}, `${problems.length} problems`), el("div", { class: "warnlist mono" }, problems.map((x) => el("div", {}, x)))) : null);
}

// ---------- session details (bottom pane / job page) ----------
export function session(j, { full } = {}) {
  let result = null;
  try { result = j.result ? JSON.parse(j.result) : null; } catch (_) { /* plain text */ }
  const warnings = (result && result.warnings) || [];
  const end = j.finished || (j.status === "running" ? now() : 0);
  const pm = (j.progress || "").match(/(\d+(?:\.\d+)?)\s*%/);
  const pct = !active(j) && j.status !== "cancelled" ? 100 : pm ? Number(pm[1]) : null;
  const elapsed = j.started && end ? end - j.started : 0;
  const rate = (n) => (n && elapsed ? fmtBytes(n / elapsed) + "/s" : "–");
  const restoreKind = j.kind === "restore" || j.kind === "dbrestore";
  const stats = result && result.stats;
  const plan = result && result.dry_run ? result : null;
  const snapshot = result && result.snapshot;
  const live = throughput(j);
  const spark = (k, title) => (active(j) && live.length > 1 ? sparkline(live.map((r) => r[k]), { title }) : null);
  const pcls = j.status === "failed" || j.status === "missed" ? " fail" : j.status === "warning" ? " warn" : j.status === "running" && pct === null ? " indet" : "";
  return el("div", { class: "sess" },
    el("h2", {}, statusIcon(jst(j)), j.host === "-" ? kind(j.kind) : `${kind(j.kind)}: ${j.host}`, el("span", { class: "muted" }, `· session #${j.id} · `),
      full ? null : el("a", { href: "#/job/" + j.id }, "open session")),
    el("div", { class: `prog${pcls}`, role: "progressbar", "aria-label": "Session progress", "aria-valuemin": 0, "aria-valuemax": 100, "aria-valuenow": pct === null ? null : pct },
      el("div", { style: `width:${pct === null ? 0 : pct}%` })),
    el("div", { class: "sessgrid" },
      el("section", {}, el("h3", {}, "Summary"), el("dl", { class: "kv" },
        el("dt", {}, "Status"), el("dd", {}, st(jst(j), LABEL[j.status] || j.status)),
        el("dt", {}, "Start time"), el("dd", {}, fmtTime(j.started)), el("dt", {}, "End time"), el("dd", {}, fmtTime(j.finished)),
        el("dt", {}, "Duration"), el("dd", {}, dur(j.started, end)))),
      j.kind === "maintenance" ? null : el("section", {}, el("h3", {}, "Data"), el("dl", { class: "kv" },
        restoreKind
          ? [el("dt", {}, "Restored"), el("dd", {}, fmtBytes(j.bytes_read)), el("dt", {}, "Restore rate"), el("dd", {}, rate(j.bytes_read), spark("read", "Restore rate"))]
          : [el("dt", {}, "Read"), el("dd", {}, fmtBytes(j.bytes_read)), el("dt", {}, "Read rate"), el("dd", {}, rate(j.bytes_read), spark("read", "Read rate over time")),
            el("dt", {}, "Uploaded (new)"), el("dd", {}, fmtBytes(j.bytes_new)), el("dt", {}, "Upload rate"), el("dd", {}, rate(j.bytes_new), spark("new", "Upload rate over time"))],
        el("dt", {}, "Restore point"), el("dd", {}, snapshot ? el("a", { href: `#/snap/${enc(j.host)}/${enc(snapshot)}` }, snapId(snapshot)) : "–"))),
      el("section", {}, el("h3", {}, "Status"), el("dl", { class: "kv" },
        el("dt", {}, "Progress"), el("dd", {}, active(j) ? j.progress || "pending" : "Completed"), el("dt", {}, "Warnings"), el("dd", {}, warnings.length),
        el("dt", {}, "Started by"), el("dd", {}, j.user || "scheduler"))),
      stats ? el("section", {}, el("h3", {}, "Files"), el("dl", { class: "kv" },
        el("dt", {}, "Processed"), el("dd", {}, stats.files), el("dt", {}, "Unchanged"), el("dd", {}, stats.unchanged + (stats.resumed ? ` (+${stats.resumed} resumed)` : "")),
        el("dt", {}, "New"), el("dd", {}, stats.new_files), el("dt", {}, "Changed"), el("dd", {}, stats.changed), el("dt", {}, "Deleted"), el("dd", {}, stats.deleted))) : null,
      plan ? el("section", {}, el("h3", {}, "Dry run"), el("dl", { class: "kv" },
        el("dt", {}, "New"), el("dd", {}, plan.new), el("dt", {}, "Overwritten"), el("dd", {}, plan.overwrite), el("dt", {}, "Renamed copies"), el("dd", {}, plan.rename),
        el("dt", {}, "Skipped"), el("dd", {}, plan.skip), el("dt", {}, "Would write"), el("dd", {}, fmtBytes(plan.bytes)))) : null),
    j.error ? el("div", { class: "panel" }, st("failed", "Error:"), " ", j.error) : null,
    j.kind === "maintenance" ? phasesView(j.log) : null,
    warnings.length ? el("details", { class: "panel" }, el("summary", {}, `${warnings.length} warnings`, snapshot ? el("span", { class: "muted" }, " · paths link to the restore point") : null),
      el("div", { class: "warnlist mono" }, warnings.map((w) => warningRow(j, snapshot, w)))) : null,
    logView(j.log, j.id),
    full ? [el("h2", {}, icon("list"), "Parameters"), el("pre", { class: "log" }, j.params)] : null);
}
