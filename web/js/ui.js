import { $, SEL, el, icon, api, toast, act, fmtBytes, now, isAdmin, enc, active, field, hooks, stopRefresh, outdated, S } from "./core.js";
import { route, boot } from "./main.js";

// ---------- ribbon ----------
// groups: [[label, [{icon, label, on, off (disabled), danger, href}]]]
export function ribbon(groups) {
  const r = $("#ribbon");
  const gs = groups.filter((g) => g && g[1].some(Boolean));
  if (!gs.length) { r.replaceChildren(el("span", { class: "rempty" }, "No actions for this view.")); return; }
  r.replaceChildren(...gs.map(([label, items]) => el("div", { class: "rgroup", role: "group", "aria-label": label },
    el("div", { class: "ritems" }, items.filter(Boolean).map((b) => b.href && !b.off
      ? el("a", { class: "rbtn" + (b.danger ? " rdanger" : ""), href: b.href, download: b.download ? "" : null }, icon(b.icon), b.label)
      : el("button", { type: "button", class: "rbtn" + (b.danger ? " rdanger" : ""), disabled: !!b.off, onclick: b.on }, icon(b.icon), b.label))),
    el("div", { class: "rlabel" }, label))));
}

// ---------- navigation tree & workspaces ----------
export const WS = [["home", "Home", "home", "#/"], ["history", "History", "history", "#/history"], ["health", "Health", "health", "#/health"], ["settings", "Settings", "gear", "#/settings"]];

export function node(level, ic, label, href, count) {
  const on = level > 0 && href === S.hash; // section headers only navigate
  return el("a", { class: `node l${level}${on ? " on" : ""}`, href, "aria-current": on ? "page" : null }, ic ? icon(ic) : null, el("span", {}, label), count !== undefined ? el("span", { class: "cnt" }, `(${count})`) : null);
}

export function renderNav() {
  const hosts = (S.DASH && S.DASH.hosts) || [];
  const c = { running: 0, success: 0, warning: 0, failed: 0 };
  S.JOBS24.forEach((j) => { const k = active(j) ? "running" : j.status === "missed" ? "failed" : j.status; if (k in c) c[k]++; });
  let head, kids;
  if (S.ws === "home") {
    head = "Home";
    kids = [
      node(0, "job", "Jobs", "#/"), node(1, "job", "Backup", "#/", hosts.length),
      node(0, "disk", "Backups", "#/backups"), node(1, "disk", "Disk", "#/backups", hosts.reduce((a, h) => a + h.snapshots, 0)),
      hosts.map((h) => node(2, "host", h.name, `#/host/${enc(h.name)}`)),
      node(0, "history", "Last 24 hours", "#/history?f=24h"),
      node(1, null, "Running", "#/history?f=running", c.running), node(1, null, "Success", "#/history?f=success", c.success),
      node(1, null, "Warning", "#/history?f=warning", c.warning), node(1, null, "Failed", "#/history?f=failed", c.failed),
    ];
  } else if (S.ws === "history") {
    head = "History";
    kids = [node(0, "history", "Jobs", "#/history"), node(1, "list", "All sessions", "#/history"), node(1, "job", "Backup", "#/history?k=backup"), node(1, "restore", "Restore", "#/history?k=restore"),
      node(1, "shield", "Maintenance", "#/history?k=maintenance"), node(1, "list", "Other", "#/history?k=other")];
  } else if (S.ws === "health") {
    head = "Health";
    kids = [node(0, "health", "Health", "#/health"), node(1, "shield", "Repository health", "#/health")];
  } else {
    head = "Settings";
    kids = [node(0, "gear", "Settings", "#/settings/general"), node(1, "gear", "General", "#/settings/general"), node(1, "mail", "E-mail alerts", "#/settings/mail"),
      node(1, "user", "Users", "#/settings/users"), node(1, "key", "Repository key", "#/settings/key"), node(1, "list", "Audit log", "#/settings/audit")];
  }
  $("#treehead").textContent = head;
  $("#tree").replaceChildren(...kids.flat());
  $("#ws").replaceChildren(...WS.map(([k, label, ic, href]) => el("a", { class: "wsbtn" + (k === S.ws ? " on" : ""), href, role: "tab", "aria-selected": k === S.ws ? "true" : "false" }, icon(ic), label)));
  renderStatus();
}

export function renderStatus() {
  const d = S.DASH;
  const kids = [el("span", { class: "ok" }, "● Connected"), el("span", {}, `${S.ME.user} (${S.ME.role})`), el("span", {}, `v${S.ME.version}`)];
  if (d) {
    const bad = d.hosts.filter((h) => h.status.state === "red").length;
    kids.push(el("span", {}, `Repository: ${fmtBytes(d.disk.repo)}`), el("span", {}, `Disk free: ${fmtBytes(d.disk.free)} of ${fmtBytes(d.disk.total)}`),
      el("span", {}, `Hosts: ${d.hosts.length}${bad ? ` · ${bad} failing` : ""}`));
    const fc = d.forecast;
    if (fc && fc.days_until_full !== null && fc.days_until_full !== undefined && fc.days_until_full < 60) kids.push(el("span", { class: "warn" }, `Disk full in ~${fc.days_until_full} days`));
    const old = d.hosts.filter(outdated).length;
    if (old) kids.push(el("span", { class: "warn" }, `${old} agents outdated`));
  }
  $("#status").replaceChildren(...kids);
}

export async function refreshNav() {
  try {
    const [d, jobs] = await Promise.all([api("GET", "/api/dashboard"), api("GET", "/api/jobs?limit=300")]);
    S.DASH = d;
    const since = now() - 86400;
    S.JOBS24 = jobs.filter((j) => active(j) || (j.finished || j.created) > since);
    renderNav();
  } catch (_) { /* login prompt or toast already shown */ }
}
setInterval(() => { if (S.ME && !document.hidden && !$("#dlg").open) refreshNav(); }, 15000);

// ---------- dialogs ----------
export function dialog(title, fields, submitLabel, onSubmit) {
  const d = $("#dlg"), f = $("#dlgform");
  f.replaceChildren(el("h2", {}, title), el("div", { class: "dbody" }, ...fields),
    el("div", { class: "dfoot" },
      submitLabel ? el("button", { type: "submit", value: "ok" }, submitLabel) : null,
      el("button", { type: "button", class: "ghost", onclick: () => d.close() }, submitLabel ? "Cancel" : "Close")));
  f.onsubmit = async (ev) => {
    ev.preventDefault();
    await once(f, async () => { await onSubmit(f); d.close(); });
  };
  d.showModal();
}

// Run a dialog's submit action once at a time: a double click or a second Enter must not
// send the request twice (duplicate restore jobs). Failures stay retryable.
async function once(f, fn) {
  if (f.dataset.busy) return;
  f.dataset.busy = "1";
  const btn = f.querySelector('button[type="submit"]');
  if (btn) btn.disabled = true;
  try { await fn(); } catch (e) { toast(e.message, true); } finally {
    delete f.dataset.busy;
    if (btn) btn.disabled = false;
  }
}

// Multi-step wizard. steps: [{name, title, lead, body: Node, check?: () => void (throw to stay)}]; summary(): Node
export function wizard(title, steps, summary, finishLabel, onFinish) {
  const d = $("#dlg"), f = $("#dlgform");
  const all = [...steps, { name: "Summary", title: "Summary", lead: "Review the settings and press " + finishLabel + ".", body: null }];
  let i = 0;
  const next = () => { try { if (all[i].check) all[i].check(); i++; draw(); } catch (e) { toast(e.message, true); } };
  const draw = () => {
    const s = all[i], last = i === all.length - 1;
    f.replaceChildren(el("h2", {}, title),
      el("div", { class: "wiz" },
        el("ol", {}, all.map((x, k) => el("li", { class: k === i ? "on" : k < i ? "done" : "" }, x.name))),
        el("div", { class: "wbody" }, el("h3", {}, s.title), el("p", { class: "lead" }, s.lead), last ? summary() : s.body)),
      el("div", { class: "dfoot" },
        el("button", { type: "button", class: "ghost", disabled: i === 0, onclick: () => { i--; draw(); } }, "< Previous"),
        last ? el("button", { type: "submit" }, finishLabel) : el("button", { type: "button", onclick: next }, "Next >"),
        el("button", { type: "button", class: "ghost", onclick: () => d.close() }, "Cancel")));
    // Keep keyboard users in the dialog: focus the first field, else the primary button.
    (f.querySelector(".wbody input, .wbody select") || f.querySelector(".dfoot button:not(.ghost)")).focus();
  };
  f.onsubmit = async (ev) => {
    ev.preventDefault();
    if (i < all.length - 1) { next(); return; } // implicit submit (Enter) on a step
    await once(f, async () => { await onFinish(); d.close(); });
  };
  draw();
  d.showModal();
}

// ---------- login ----------
export function showLogin() {
  if (!S.ME && $("#loginroot").firstChild) return; // already showing: keep typed credentials
  S.ME = null; // stops the authenticated polling
  if (S.es) { S.es.close(); S.es = null; }
  S.GEN++; // late page responses must not render
  $("#app").hidden = true;
  stopRefresh();
  const u = el("input", { autocomplete: "username", required: true });
  const p = el("input", { type: "password", autocomplete: "current-password", required: true });
  $("#loginroot").replaceChildren(el("form", { class: "login", onsubmit: async (e) => {
    e.preventDefault();
    try { await api("POST", "/api/login", { user: u.value, pass: p.value }); await boot(); } catch (err) { toast(err.message, true); }
  } }, el("h1", {}, "rbackup"), el("p", {}, "Backup console"), field("User", u), field("Password", p), el("button", { type: "submit" }, "Log in")));
  u.focus();
}

hooks.unauthorized = showLogin;
$("#logout").onclick = async () => { await act(() => api("POST", "/api/logout")); S.ME = null; showLogin(); };
$("#navtoggle").onclick = () => $("#app").classList.toggle("navopen");

// ---------- grid helper ----------
// cols: [[header, cell(row) => node, "num"?]]; key(row) identifies the selection; open(row) on double click / Enter.
export function grid(rows, cols, { key, selected, onSelect, open, empty }) {
  if (!rows.length) return el("div", { class: "empty" }, empty || "Nothing here.");
  const trs = rows.map((r) => {
    const tr = el("tr", { tabindex: 0, class: key && key(r) === selected ? "sel" : "", "aria-selected": key && key(r) === selected ? "true" : "false",
      onclick: () => select(tr, r), ondblclick: () => open && open(r),
      onkeydown: (e) => {
        if (e.target !== tr) return; // keys on nested buttons/checkboxes are theirs
        if (e.key === "Enter" && open) open(r);
        else if (e.key === "ArrowDown" && tr.nextElementSibling) { e.preventDefault(); tr.nextElementSibling.focus(); tr.nextElementSibling.click(); }
        else if (e.key === "ArrowUp" && tr.previousElementSibling) { e.preventDefault(); tr.previousElementSibling.focus(); tr.previousElementSibling.click(); }
      } },
    cols.map(([, cell, cls]) => el("td", { class: cls || null }, cell(r))));
    return tr;
  });
  function select(tr, r) {
    trs.forEach((t) => { t.classList.remove("sel"); t.setAttribute("aria-selected", "false"); });
    tr.classList.add("sel"); tr.setAttribute("aria-selected", "true");
    if (onSelect) onSelect(r);
  }
  return el("table", { class: "grid" }, el("thead", {}, el("tr", {}, cols.map(([h, , cls]) => el("th", { class: cls || null }, h)))), el("tbody", {}, trs));
}

// ---------- host actions (ribbon) ----------
export async function hostRun(name, full) { await act(() => api("POST", `/api/hosts/${enc(name)}/run`, { full }), full ? "Active full backup queued" : "Incremental backup queued"); route(); }
export async function hostToggle(name) {
  const h = await api("GET", "/api/hosts/" + enc(name));
  await act(() => api("PUT", "/api/hosts/" + enc(name), {
    schedule: h.schedule, tz: h.tz, retention: h.retention, full_day: h.full_day, paused: !h.paused,
    includes: h.includes, excludes: h.excludes, stop_services: h.stop_services,
  }), h.paused ? "Job enabled" : "Job disabled");
  route();
}
export function hostRemove(name) {
  dialog("Delete job", [el("p", {}, `Remove host ${name}? This is only possible when it has no restore points left.`)], "Delete", async () => {
    await api("DELETE", "/api/hosts/" + enc(name)); SEL.host = null; location.hash = "#/";
  });
}
export async function stopJob(id) { await act(() => api("POST", `/api/jobs/${id}/cancel`), "Stop requested"); route(); }

export function hostRibbon(h) {
  const a = isAdmin(), n = h && h.name, s = h && h.status;
  const run = s && s.active, failed = s && s.last_job && ["failed", "missed", "warning"].includes(s.last_job.status);
  return [
    ["Job control", [
      { icon: "play", label: "Start", off: !a || !n || run, on: () => hostRun(n, false) },
      { icon: "full", label: "Active Full", off: !a || !n || run, on: () => hostRun(n, true) },
      { icon: "stop", label: "Stop", off: !a || !run, on: () => stopJob(s.active.id) },
      { icon: "retry", label: "Retry", off: !a || !n || run || !failed, on: () => hostRun(n, false) },
    ]],
    ["Manage job", [
      { icon: "edit", label: "Edit", off: !n, href: n ? `#/host/${enc(n)}/config` : null },
      { icon: "power", label: h && h.paused ? "Enable" : "Disable", off: !a || !n, on: () => hostToggle(n) },
      { icon: "trash", label: "Delete", danger: true, off: !a || !n, on: () => hostRemove(n) },
    ]],
    ["Restore", [{ icon: "restore", label: "Restore points", off: !n, href: n ? `#/host/${enc(n)}` : null }]],
    ["Agent", [
      { icon: "download", label: "Update agent", off: !a || !n, on: () => act(() => api("POST", `/api/hosts/${enc(n)}/update-agent`), "Agent update queued").then(route) },
      { icon: "db", label: "Detect DBs", off: !a || !n, on: () => act(() => api("POST", `/api/hosts/${enc(n)}/detect`), "Detection queued").then(route) },
      { icon: "key", label: "Enroll token", off: !a || !n, on: async () => { const r = await act(() => api("POST", `/api/hosts/${enc(n)}/token`)); showEnroll(n, r.token); } },
      { icon: "lock", label: "Rotate key", off: !a || !n || !(h && h.enrolled), on: () => rotateKey(n) },
    ]],
    a ? ["New", [{ icon: "add", label: "Add host", on: addHost }]] : null,
  ];
}

function rotateKey(name) {
  dialog("Rotate agent key", [el("p", {}, `The agent on ${name} receives a new key with its next poll. The old key stops working as soon as the agent uses the new one.`)],
    "Rotate", async () => {
      const r = await api("POST", `/api/hosts/${enc(name)}/rotate-key`);
      location.hash = "#/job/" + r.job;
    });
}

export function addHost() {
  const n = el("input", { required: true, pattern: "[A-Za-z0-9_.\\-]+", placeholder: "e.g. web-01" });
  wizard("New backup job", [
    { name: "Name", title: "Name", lead: "Type a name for the host. One backup job is created per host.", body: field("Host name", n),
      check: () => { if (!n.reportValidity()) throw new Error("enter a valid host name"); } },
  ], () => el("dl", { class: "summary" }, el("dt", {}, "Host"), el("dd", {}, n.value), el("dt", {}, "Next step"), el("dd", {}, "run the enroll command on the host")),
  "Create", async () => {
    const r = await api("POST", "/api/hosts", { name: n.value });
    SEL.host = r.name;
    showEnroll(r.name, r.token);
    route();
  });
}

export function showEnroll(name, token) {
  // Agents must reach the server directly, not through a reverse proxy with SSO in front.
  const server = (S.ME && S.ME.agent_url) || location.origin;
  const cmd = `curl -fsS "${server}/agent/binary?arch=$(uname -m)" -o /usr/local/bin/rbackup && chmod 755 /usr/local/bin/rbackup && rbackup enroll ${server} ${token}`;
  setTimeout(() => dialog("Enroll " + name, [
    el("p", {}, "Run as root on the host (or use scripts/deploy-agent.sh), then install the service unit from deploy/:"),
    el("textarea", { readonly: true, onclick: (e) => e.target.select() }, cmd),
    el("p", { class: "muted" }, "The token works once."),
  ], null, async () => {}), 50);
}
