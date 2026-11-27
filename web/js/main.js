import { $, main, render, show, el, st, api, stopRefresh, S } from "./core.js";
import { ribbon, renderNav, refreshNav } from "./ui.js";
import { pageHome, pageBackups, pageHistory, pageJob, pageHost } from "./jobs.js";
import { pageSnap, pageDiff } from "./restore.js";
import { pageHealth, pageSettings } from "./admin.js";

// ---------- router ----------
export async function route() {
  const g = ++S.GEN;
  const h = location.hash || "#/";
  const [p, query] = h.slice(1).split("?");
  const seg = p.split("/").filter(Boolean).map(decodeURIComponent);
  S.hash = h === "#" ? "#/" : h;
  const last24 = seg[0] === "history" && /(^|&)f=/.test(query || "");
  S.ws = last24 ? "home" : seg[0] === "history" || seg[0] === "jobs" || seg[0] === "job" ? "history" : seg[0] === "health" ? "health" : seg[0] === "settings" ? "settings" : "home";
  if (seg[0] === "settings" && !seg[1]) S.hash = "#/settings/general";
  $("#app").classList.remove("navopen");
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
    else if (seg[0] === "health") await pageHealth();
    else if (seg[0] === "settings") await pageSettings(seg[1]);
    else { ribbon([]); show(el("div", { class: "empty" }, "Not found")); }
  } catch (e) {
    if (e.message !== "login required") render(g, el("div", { class: "page" }, el("div", { class: "panel" }, st("failed", "Error:"), " ", e.message)));
  }
}

export async function boot() {
  try { S.ME = await api("GET", "/api/me"); } catch (_) { return; }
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
    clearTimeout(t);
    t = setTimeout(() => { if (!S.ME) return; if (S.live) S.live(); refreshNav(); }, 300);
  });
  // Reconnects on its own; give up only when logged out (the stream then answers 401).
  es.onerror = () => { if (!S.ME) { es.close(); if (S.es === es) S.es = null; } };
}
document.addEventListener("visibilitychange", () => { if (!document.hidden && S.ME && S.live) S.live(); });
boot();
