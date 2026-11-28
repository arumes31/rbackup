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
