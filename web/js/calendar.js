// Calendar of backup runs: past days coloured by their worst backup result, future days with
// the runs planned from the host schedules. A day opens its sessions in History.
import { render, el, icon, st, api, statusIcon, dashboard, stopRefresh, autoRefresh, S } from "./core.js";
import { ribbon, renderNav } from "./ui.js";
import { monthGrid, dayOf, worst } from "./util.js";

const MONTHS = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
const WEEKDAYS = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];

export async function pageCalendar(q) {
  const g = S.GEN;
  const today = dayOf(Date.now() / 1000);
  const [ty, tm] = today.split("-").map(Number);
  const m = /^(\d{4})-(\d{2})$/.exec(q.get("m") || "");
  const year = m ? Number(m[1]) : ty, month = m ? Number(m[2]) : tm;
  const [d, jobs] = await Promise.all([dashboard(), api("GET", "/api/jobs?limit=1000")]);
  if (g !== S.GEN) return;
  renderNav();
  const byDay = new Map();
  for (const j of jobs.filter((j) => j.kind === "backup")) {
    const k = dayOf(j.started || j.created);
    if (!byDay.has(k)) byDay.set(k, []);
    byDay.get(k).push(j.status);
  }
  const scheduled = d.hosts.filter((h) => !h.paused && h.schedule && h.enrolled).length;
  const shift = (n) => {
    const t = new Date(Date.UTC(year, month - 1 + n, 1));
    return `#/calendar?m=${t.getUTCFullYear()}-${String(t.getUTCMonth() + 1).padStart(2, "0")}`;
  };
  ribbon([["Month", [
    { icon: "back", label: "Previous", href: shift(-1) },
    { icon: "calendar", label: "This month", href: "#/calendar" },
    { icon: "forward", label: "Next", href: shift(1) },
  ]]]);
  const cells = monthGrid(year, month).map((c) => {
    const statuses = byDay.get(c.date) || [];
    const w = worst(statuses);
    const n = (s) => statuses.filter((x) => x === s).length;
    const future = c.date > today;
    const label = statuses.length
      ? `${statuses.length} backups: ${n("success")} ok${n("warning") ? `, ${n("warning")} warnings` : ""}${n("failed") + n("missed") ? `, ${n("failed") + n("missed")} failed` : ""}`
      : future && scheduled ? `${scheduled} planned` : "";
    const body = el("div", { class: "cal-body" },
      w ? el("span", { class: "st" }, statusIcon(w === "missed" ? "failed" : w)) : null,
      el("span", { class: "cal-text" }, label));
    return el(statuses.length ? "a" : "div", {
      class: `cal-day${c.inMonth ? "" : " out"}${c.date === today ? " today" : ""}${w ? " " + w : ""}${future ? " future" : ""}`,
      href: statuses.length ? `#/history?d=${c.date}` : null,
      "aria-label": `${c.date}${label ? ": " + label : ""}`,
    }, el("span", { class: "cal-num" }, String(Number(c.date.slice(8)))), body);
  });
  render(g, el("div", { class: "page" },
    el("h1", {}, icon("calendar"), `${MONTHS[month - 1]} ${year}`),
    el("p", { class: "muted" }, "Each day shows its backup sessions, coloured by the worst result. Days to come show how many hosts are scheduled. Click a day to see its sessions."),
    el("div", { class: "cal", role: "grid", "aria-label": `Backups in ${MONTHS[month - 1]} ${year}` },
      WEEKDAYS.map((w) => el("div", { class: "cal-head", role: "columnheader" }, w)),
      cells),
    el("div", { class: "row cal-legend" }, st("success", "all ok"), st("warning", "warnings"), st("failed", "failed or missed"), st("running", "running"))));
  if (year === ty && month === tm) autoRefresh(() => pageCalendar(q), 60000, g); else stopRefresh();
}
