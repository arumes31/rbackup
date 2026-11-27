import { el, statusIcon, LABEL, kind, st, fmtBytes, fmtTime, now, dur, snapId, enc, active, jst } from "./core.js";

// ---------- session details (bottom pane / job page) ----------
export function logRows(text) {
  return (text || "").split("\n").filter(Boolean).map((l) => {
    const m = l.match(/^(\d\d:\d\d:\d\d) (.*)$/);
    const msg = m ? m[2] : l;
    const s = /\b(error|failed|fail)\b/i.test(msg) ? "failed" : /\bwarn(ing)?\b/i.test(msg) ? "warning" : "success";
    return el("tr", {}, el("td", {}, el("span", { class: "st" }, statusIcon(s))), el("td", { class: "t" }, m ? m[1] : ""), el("td", { class: "wrap" }, msg));
  });
}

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
        restoreKind
          ? [el("dt", {}, "Restored"), el("dd", {}, fmtBytes(j.bytes_read)), el("dt", {}, "Restore rate"), el("dd", {}, rate(j.bytes_read))]
          : [el("dt", {}, "Read"), el("dd", {}, fmtBytes(j.bytes_read)), el("dt", {}, "Read rate"), el("dd", {}, rate(j.bytes_read)),
            el("dt", {}, "Uploaded (new)"), el("dd", {}, fmtBytes(j.bytes_new)), el("dt", {}, "Upload rate"), el("dd", {}, rate(j.bytes_new))],
        el("dt", {}, "Restore point"), el("dd", {}, result && result.snapshot ? el("a", { href: `#/snap/${enc(j.host)}/${enc(result.snapshot)}` }, snapId(result.snapshot)) : "–"))),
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
    warnings.length ? el("details", { class: "panel" }, el("summary", {}, `${warnings.length} warnings`), el("div", { class: "warnlist mono" }, warnings.map((w) => el("div", {}, w)))) : null,
    logTable,
    full ? [el("h2", {}, "Parameters"), el("pre", { class: "log" }, j.params)] : null);
  setTimeout(() => { logTable.scrollTop = logTable.scrollHeight; });
  return out;
}
