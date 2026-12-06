import { $, main, render, show, el, st, api, stopRefresh, dashStale, snapId, S } from "./core.js";
import { ribbon, renderNav, refreshNav, renderBanners, crumbs } from "./ui.js";
import { pageHome, pageBackups, pageHistory, pageJob, pageHost } from "./jobs.js";
import { pageSnap, pageDiff } from "./restore.js";
import { pageHealth, pageSettings, pageAlerts, pageAlert } from "./admin.js";
import { pageCalendar } from "./calendar.js";

const HOST_TABS = { snapshots: "Restore points", charts: "Charts", jobs: "Sessions", restores: "Restores", config: "Job settings", dbs: "Databases & services" };
const SETTINGS = { general: "General", mail: "E-mail alerts", copies: "Copy backups", users: "Users", key: "Repository key", audit: "Audit log" };

// Breadcrumbs for the current route.
function routeCrumbs(seg, query) {
  const home = ["Home", "#/"];
  const host = (h) => [h, `#/host/${encodeURIComponent(h)}`];
  switch (seg[0]) {
    case undefined: return [home, ["Backup jobs"]];
    case "backups": return [home, ["Restore points"]];
    case "host": return [home, ["Restore points", "#/backups"], host(seg[1]), [HOST_TABS[seg[2] || "snapshots"] || seg[2]]];
    case "snap": {
      const parts = (query ? query.split("/").map(decodeURIComponent) : []).filter(Boolean);
      const base = `#/snap/${encodeURIComponent(seg[1])}/${encodeURIComponent(seg[2])}?`;
      return [home, ["Restore points", "#/backups"], host(seg[1]), [snapId(seg[2]), base + "/"],
        ...parts.map((p, i) => [p, base + parts.slice(0, i + 1).map(encodeURIComponent).join("/")])];
    }
    case "diff": return [home, ["Restore points", "#/backups"], host(seg[1]), ["Compare"]];
    case "history": case "jobs": return [["History", "#/history"], [new URLSearchParams(query || "").get("d") || "Sessions"]];
    case "job": return [["History", "#/history"], ["Session #" + seg[1]]];
    case "calendar": return [["History", "#/history"], ["Calendar"]];
    case "health": return seg[1] === "alerts" ? [["Health", "#/health"], ["Alerts"]] : [["Health"]];
    case "alert": return [["Health", "#/health"], ["Alerts", "#/health/alerts"], ["Alert #" + seg[1]]];
    case "settings": return [["Settings", "#/settings/general"], [SETTINGS[seg[1] || "general"] || seg[1]]];
    default: return [home];
  }
}

// ---------- router ----------
export async function route() {
  const g = ++S.GEN;
  const h = location.hash || "#/";
  const [p, query] = h.slice(1).split("?");
  const seg = p.split("/").filter(Boolean).map(decodeURIComponent);
  S.hash = h === "#" ? "#/" : h;
  const last24 = seg[0] === "history" && /(^|&)f=/.test(query || "");
  S.ws = last24 ? "home" : ["history", "jobs", "job", "calendar"].includes(seg[0]) ? "history" : seg[0] === "health" || seg[0] === "alert" ? "health" : seg[0] === "settings" ? "settings" : "home";
  if (seg[0] === "settings" && !seg[1]) S.hash = "#/settings/general";
  $("#app").classList.remove("navopen");
  // a dialog belongs to the view it was opened from (e.g. left with the browser back button)
  if ($("#dlg").open) $("#dlg").close();
  crumbs(routeCrumbs(seg, query));
  renderNav();
  stopRefresh();
  if (!main.firstChild) show(el("div", { class: "empty" }, "Loading…"));
  try {
    if (!seg.length) await pageHome();
    else if (seg[0] === "backups") await pageBackups();
    else if (seg[0] === "host") await pageHost(seg[1], seg[2]);
    else if (seg[0] === "snap") await pageSnap(seg[1], seg[2], query ? query.split("/").map(decodeURIComponent).join("/") : "/");
    else if (seg[0] === "diff") await pageDiff(seg[1], seg[2], seg[3]);
    else if (seg[0] === "history" || seg[0] === "jobs") await pageHistory(new URLSearchParams(query || ""));
    else if (seg[0] === "job") await pageJob(seg[1]);
    else if (seg[0] === "health" && seg[1] === "alerts") await pageAlerts();
    else if (seg[0] === "health") await pageHealth();
    else if (seg[0] === "alert") await pageAlert(seg[1]);
    else if (seg[0] === "calendar") await pageCalendar(new URLSearchParams(query || ""));
    else if (seg[0] === "settings") await pageSettings(seg[1]);
    else { ribbon([]); show(el("div", { class: "empty" }, "Not found")); }
  } catch (e) {
    if (e.message !== "login required") render(g, el("div", { class: "page" }, el("div", { class: "panel" }, st("failed", "Error:"), " ", e.message)));
  }
}

export async function boot() {
  try { S.ME = await api("GET", "/api/me"); } catch (_) { return; }
  // The version this page was loaded with: a newer server offers a reload.
  if (!S.uiVersion) S.uiVersion = S.ME.version;
  $("#loginroot").replaceChildren();
  $("#app").hidden = false;
  $("#who").textContent = `${S.ME.user} (${S.ME.role})`;
  window.onhashchange = route;
  route();
  refreshNav();
  liveEvents();
}

// Server-sent events: the server announces job changes, the current view and the tree refresh
// at once instead of waiting for their polling interval.
function liveEvents() {
  if (S.es) return;
  const es = (S.es = new EventSource("/api/events"));
  let t = null;
  es.addEventListener("change", () => {
    dashStale();
    clearTimeout(t);
    t = setTimeout(() => { if (!S.ME) return; if (S.live) S.live(); refreshNav(); }, 300);
  });
  es.onopen = () => { if (S.liveDown) { S.liveDown = false; renderBanners(); refreshNav(); } };
  // Reconnects on its own; give up only when logged out (the stream then answers 401).
  es.onerror = () => {
    if (!S.ME) { es.close(); if (S.es === es) S.es = null; return; }
    if (!S.liveDown) { S.liveDown = true; renderBanners(); }
  };
}
document.addEventListener("visibilitychange", () => { if (!document.hidden && S.ME && S.live) S.live(); });
boot();
