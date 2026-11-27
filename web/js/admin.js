import { render, el, icon, st, api, act, forecastText, fmtBytes, fmtTime, ago, dur, isAdmin, snapId, enc, jst, autoRefresh, field, card, lines, unlines, stopRefresh, S } from "./core.js";
import { ribbon, grid } from "./ui.js";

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
        ? el("div", {}, st("warning", `${h.bad_chunks} damaged chunks removed, re-uploaded by the next backups`)) : el("div", { class: "muted" }, "no damaged chunks pending"))),
    el("h2", {}, "Maintenance sessions (retention, GC, chunk verification, test restores)"),
    grid(h.maintenance, [["#", (m) => m.id, "num"], ["Status", (m) => st(jst(m))], ["Start time", (m) => fmtTime(m.started || m.created)],
      ["Duration", (m) => dur(m.started, m.finished)], ["Details", (m) => el("span", { class: "muted" }, m.error || m.progress || "")]],
    { key: (m) => m.id, open: (m) => (location.hash = "#/job/" + m.id), onSelect: () => {}, empty: "No maintenance runs yet." }),
    el("h2", {}, "Test restores"),
    grid(h.test_restores, [["Host", (t) => el("span", { class: "nm" }, icon("host"), t.host)], ["Restore point", (t) => el("a", { href: `#/snap/${enc(t.host)}/${enc(t.id)}?/` }, snapId(t.id))],
      ["Result", (t) => st(/^ok/i.test(t.verify) ? "success" : "failed", t.verify)]], { empty: "None yet (weekly on Sundays, or press Verify now)." }),
    el("h2", {}, "Alerts"),
    grid(h.alerts, [["Time", (x) => fmtTime(x.ts)], ["Alert", (x) => st("warning", x.subject)], ["Mail", (x) => el("span", { class: "muted" }, x.mailed || "–")]], { empty: "No alerts." })));
  autoRefresh(pageHealth, 15000, g);
}

// ---------- settings ----------
export async function pageSettings(tab) {
  const g = S.GEN;
  tab = tab || "general";
  const titles = { general: "General", mail: "E-mail alerts", users: "Users", key: "Repository key", audit: "Audit log" };
  let body;
  if (tab === "users") body = await settingsUsers();
  else if (tab === "key") body = settingsKey();
  else if (tab === "audit") body = await settingsAudit();
  else body = await settingsForm(tab);
  if (g !== S.GEN) return;
  ribbon([]);
  render(g, el("div", { class: "page" }, el("h1", {}, icon("gear"), titles[tab] || "Settings"), body));
  stopRefresh();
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
  return el("div", { class: "panel" }, el("div", { class: "form2" }, fields), ex ? field("Default excludes for all hosts (one per line)", ex) : null,
    el("div", { class: "row" }, el("button", { disabled: !isAdmin(), onclick: save }, "Save"),
      tab === "mail" && isAdmin() ? el("button", { class: "ghost", onclick: () => save().then(() => act(() => api("POST", "/api/settings/test-mail"), "Test mail sent")) }, "Save & send test mail") : null));
}

export async function settingsUsers() {
  const pw = el("input", { type: "password", autocomplete: "new-password", minlength: 10, "aria-label": "New password" });
  const own = el("div", { class: "panel" }, el("b", {}, `Change my password (${S.ME.user})`), el("div", { class: "row", style: "margin-top:8px" }, pw,
    el("button", { onclick: () => act(() => api("PUT", "/api/users/" + enc(S.ME.user), { password: pw.value }), "Password changed") }, "Change")));
  if (!isAdmin()) return own;
  const users = await api("GET", "/api/users");
  const n = el("input", { placeholder: "name", "aria-label": "User name" }), p = el("input", { type: "password", placeholder: "password (min 10)", autocomplete: "new-password", "aria-label": "Password" });
  const r = el("select", { "aria-label": "Role" }, el("option", { value: "viewer" }, "viewer (read-only)"), el("option", { value: "admin" }, "admin"));
  return el("div", {}, own,
    el("div", { class: "panel", style: "padding:0" }, grid(users, [["User", (u) => el("span", { class: "nm" }, icon("user"), u.name)], ["Role", (u) => u.role],
      ["", (u) => (u.name !== S.ME.user ? el("button", { class: "icon", title: "Delete user", "aria-label": "Delete user", onclick: () => act(() => api("DELETE", "/api/users/" + enc(u.name)), "Deleted").then(() => pageSettings("users")) }, icon("trash")) : null)]], {})),
    el("div", { class: "panel row" }, n, p, r, el("button", { onclick: () => act(() => api("POST", "/api/users", { name: n.value, password: p.value, role: r.value }), "User added").then(() => pageSettings("users")) }, "Add user")));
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
