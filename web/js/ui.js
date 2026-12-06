import { $, SEL, el, icon, api, toast, act, fmtBytes, now, isAdmin, enc, active, field, hooks, stopRefresh, outdated, dashboard, pref, S } from "./core.js";
import { sortRows, banners } from "./util.js";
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

export function node(level, ic, label, href, count, page) {
  const on = (level > 0 || page) && href === S.hash; // section headers only navigate, unless they are a page of their own
  return el("a", { class: `node l${level}${on ? " on" : ""}`, href, role: "treeitem", "aria-level": level + 1, "aria-selected": on ? "true" : "false", "aria-current": on ? "page" : null },
    ic ? icon(ic) : null, el("span", {}, label), count !== undefined ? el("span", { class: "cnt" }, `(${count})`) : null);
}

// Arrow keys move between tree items (Home/End jump to the ends), Enter follows the link.
$("#tree").setAttribute("role", "tree");
$("#tree").addEventListener("keydown", (e) => {
  const items = [...$("#tree").querySelectorAll(".node")];
  const i = items.indexOf(document.activeElement);
  if (i < 0) return;
  const to = { ArrowDown: i + 1, ArrowUp: i - 1, Home: 0, End: items.length - 1 }[e.key];
  if (to === undefined || !items[to]) return;
  e.preventDefault();
  items[to].focus();
});

export function renderNav() {
  const hosts = (S.DASH && S.DASH.hosts) || [];
  const c = { running: 0, success: 0, warning: 0, failed: 0 };
  S.JOBS24.forEach((j) => { const k = active(j) ? "running" : j.status === "missed" ? "failed" : j.status; if (k in c) c[k]++; });
  let head, kids;
  if (S.ws === "home") {
    head = "Home";
    kids = [
      node(0, "job", "Backup jobs", "#/", hosts.length, true),
      node(0, "disk", "Restore points", "#/backups", hosts.reduce((a, h) => a + h.snapshots, 0), true),
      hosts.map((h) => node(1, "host", h.name, `#/host/${enc(h.name)}`)),
      node(0, "history", "Last 24 hours", "#/history?f=24h"),
      node(1, null, "Running", "#/history?f=running", c.running), node(1, null, "Success", "#/history?f=success", c.success),
      node(1, null, "Warning", "#/history?f=warning", c.warning), node(1, null, "Failed", "#/history?f=failed", c.failed),
    ];
  } else if (S.ws === "history") {
    head = "History";
    kids = [node(0, "history", "Sessions", "#/history"), node(1, "list", "All sessions", "#/history"), node(1, "job", "Backup", "#/history?k=backup"), node(1, "restore", "Restore", "#/history?k=restore"),
      node(1, "shield", "Maintenance", "#/history?k=maintenance"), node(1, "list", "Other", "#/history?k=other"),
      node(0, "calendar", "Calendar", "#/calendar"), node(1, "calendar", "Runs by day", "#/calendar")];
  } else if (S.ws === "health") {
    head = "Health";
    kids = [node(0, "health", "Health", "#/health"), node(1, "shield", "Repository health", "#/health"), node(1, "mail", "Alerts", "#/health/alerts")];
  } else {
    head = "Settings";
    kids = [node(0, "gear", "Settings", "#/settings/general"), node(1, "gear", "General", "#/settings/general"), node(1, "mail", "E-mail alerts", "#/settings/mail"),
      node(1, "download", "Copy backups", "#/settings/copies"), node(1, "user", "Users", "#/settings/users"), node(1, "key", "Repository key", "#/settings/key"), node(1, "list", "Audit log", "#/settings/audit")];
  }
  $("#treehead").textContent = head;
  const focused = document.activeElement && document.activeElement.closest && document.activeElement.closest("#tree") ? document.activeElement.getAttribute("href") : null;
  $("#tree").replaceChildren(...kids.flat());
  // keep keyboard focus on the same item across refreshes
  if (focused) { const n = $("#tree").querySelector(`.node[href="${CSS.escape(focused)}"]`); if (n) n.focus(); }
  $("#ws").replaceChildren(...WS.map(([k, label, ic, href]) => el("a", { class: "wsbtn" + (k === S.ws ? " on" : ""), href, role: "tab", "aria-selected": k === S.ws ? "true" : "false" }, icon(ic), label)));
  renderStatus();
  renderBanners();
}

// ---------- banners (disk forecast, key export, versions, live connection) ----------
// Storage may be blocked by browser policy (SecurityError): banners then just stay dismissible per page.
const dismissed = (() => { try { return new Set(JSON.parse(sessionStorage.getItem("rb.dismissed") || "[]")); } catch (_) { return new Set(); } })();
const saveDismissed = () => { try { sessionStorage.setItem("rb.dismissed", JSON.stringify([...dismissed])); } catch (_) { /* storage blocked */ } };
export function renderBanners() {
  const list = banners(S.DASH, { uiVersion: S.uiVersion, outdated: ((S.DASH && S.DASH.hosts) || []).filter(outdated).length, liveDown: S.liveDown })
    .filter((b) => !dismissed.has(b.id));
  $("#banners").replaceChildren(...list.map((b) => el("div", { class: "banner " + b.level, role: b.level === "error" ? "alert" : "status" },
    el("span", {}, b.text),
    b.action === "reload" ? el("button", { type: "button", class: "ghost", onclick: () => location.reload() }, "Reload") : null,
    b.action === "key" ? el("a", { class: "btn ghost", href: "#/settings/key" }, "Export the key") : null,
    b.id === "live" ? null : el("button", { type: "button", class: "icon", title: "Hide until the next login", "aria-label": "Dismiss",
      onclick: () => { dismissed.add(b.id); saveDismissed(); renderBanners(); } }, "×"))));
}

// ---------- breadcrumbs ----------
// items: [[label, href?]]; the last one is the current page.
export function crumbs(items) {
  const c = $("#crumbs");
  c.replaceChildren(...items.flatMap(([label, href], i) => {
    const last = i === items.length - 1;
    const node = last || !href ? el("span", { "aria-current": last ? "page" : null }, label) : el("a", { href }, label);
    return i ? [el("span", { class: "sep", "aria-hidden": "true" }, "›"), node] : [node];
  }));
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
    const [, jobs] = await Promise.all([dashboard(), api("GET", "/api/jobs?limit=300")]);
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
$("#back").append(icon("back"));
$("#fwd").append(icon("forward"));
$("#back").onclick = () => history.back();
$("#fwd").onclick = () => history.forward();

// Compact ribbon: icons only (labels as tooltips), remembered.
function applyRibbon() {
  const compact = pref.get("ribbonCompact", false);
  $("#app").classList.toggle("ribbon-compact", compact);
  const b = $("#ribbonbtn");
  b.replaceChildren(icon(compact ? "expand" : "collapse"));
  b.title = compact ? "Show ribbon labels" : "Compact ribbon (icons only)";
  b.setAttribute("aria-label", b.title);
  b.setAttribute("aria-pressed", compact ? "true" : "false");
}
$("#ribbonbtn").onclick = () => { pref.set("ribbonCompact", !pref.get("ribbonCompact", false)); applyRibbon(); };
applyRibbon();

// Theme: automatic (follows the system), light or dark.
const THEMES = ["auto", "light", "dark"];
function applyTheme() {
  const t = pref.get("theme", "auto");
  if (t === "auto") delete document.documentElement.dataset.theme; else document.documentElement.dataset.theme = t;
  const next = THEMES[(THEMES.indexOf(t) + 1) % THEMES.length];
  const b = $("#themebtn");
  b.replaceChildren(icon("theme"));
  b.title = `Theme: ${t} (click for ${next})`;
  b.setAttribute("aria-label", b.title);
}
$("#themebtn").onclick = () => { const t = pref.get("theme", "auto"); pref.set("theme", THEMES[(THEMES.indexOf(t) + 1) % THEMES.length]); applyTheme(); };
applyTheme();

// ---------- grid helper ----------
// cols: [[header, cell(row) => node, "num"?, sortValue(row)?]]; key(row) identifies the selection;
// open(row) on double click / Enter. With an id, headers sort the rows (remembered per id);
// sortValue false makes a column unsortable, otherwise the cell text is used.
const textOf = (v) => (v instanceof Node ? v.textContent : v === null || v === undefined ? "" : String(v));
export function grid(rows, cols, opts) {
  const { key, selected, onSelect, open, empty, id } = opts;
  if (!rows.length) return el("div", { class: "empty" }, empty || "Nothing here.");
  let current = selected;
  const order = id ? pref.get("sort." + id, null) : null;
  const sortable = (c) => id && c[0] && c[3] !== false;
  if (order && cols[order.col] && sortable(cols[order.col])) {
    const c = cols[order.col];
    rows = sortRows(rows, (r) => (c[3] ? c[3](r) : textOf(c[1](r))), order.dir);
  }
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
    if (key) current = key(r);
    if (onSelect) onSelect(r);
  }
  const head = cols.map((c, i) => {
    if (!sortable(c)) return el("th", { class: c[2] || null }, c[0]);
    const dir = order && order.col === i ? order.dir : null;
    return el("th", { class: c[2] || null, "aria-sort": dir === "asc" ? "ascending" : dir === "desc" ? "descending" : "none" },
      el("button", { type: "button", class: "sort", onclick: () => {
        pref.set("sort." + id, { col: i, dir: dir === "asc" ? "desc" : "asc" });
        const t = grid(rows, cols, Object.assign({}, opts, { selected: current }));
        table.replaceWith(t);
        const b = t.querySelectorAll("th")[i].querySelector("button");
        if (b) b.focus();
      } }, c[0], el("span", { class: "sortmark", "aria-hidden": "true" }, dir === "asc" ? " ▲" : dir === "desc" ? " ▼" : "")));
  });
  const table = el("table", { class: "grid" }, el("thead", {}, el("tr", {}, head)), el("tbody", {}, trs));
  return table;
}

// Grid on top, details below, with a draggable (and keyboard-resizable) divider.
export function splitView(top, bottom) {
  let pct = pref.get("split", 55);
  const apply = () => { top.style.flex = `0 0 ${pct}%`; bar.setAttribute("aria-valuenow", Math.round(pct)); };
  const bar = el("div", { class: "splitter", role: "separator", tabindex: 0, "aria-orientation": "horizontal", "aria-valuemin": 15, "aria-valuemax": 85,
    "aria-label": "Resize the details pane", title: "Drag to resize (or use the arrow keys)" });
  const wrap = el("div", { class: "split" }, top, bar, bottom);
  bar.addEventListener("pointerdown", (e) => {
    bar.setPointerCapture(e.pointerId);
    const move = (ev) => {
      const r = wrap.getBoundingClientRect();
      pct = Math.min(85, Math.max(15, ((ev.clientY - r.top) / r.height) * 100));
      apply();
    };
    const up = () => { bar.removeEventListener("pointermove", move); pref.set("split", pct); };
    bar.addEventListener("pointermove", move);
    bar.addEventListener("pointerup", up, { once: true });
  });
  bar.addEventListener("keydown", (e) => {
    const d = { ArrowUp: -5, ArrowDown: 5 }[e.key];
    if (!d) return;
    e.preventDefault();
    pct = Math.min(85, Math.max(15, pct + d));
    apply();
    pref.set("split", pct);
  });
  apply();
  return wrap;
}

// ---------- host actions (ribbon) ----------
export async function hostRun(name, full) { await act(() => api("POST", `/api/hosts/${enc(name)}/run`, { full }), full ? "Full backup queued" : "Incremental backup queued"); route(); }
// Bulk actions on several hosts: one request per host, one summary toast.
export async function bulk(names, label, fn) {
  let ok = 0;
  const failed = [];
  for (const n of names) {
    try { await fn(n); ok++; } catch (e) { failed.push(`${n}: ${e.message}`); }
  }
  toast(`${label}: ${ok} of ${names.length} done${failed.length ? " · " + failed.join("; ") : ""}`, failed.length > 0);
  route();
}
export async function setPaused(name, paused) {
  const h = await api("GET", "/api/hosts/" + enc(name));
  await api("PUT", "/api/hosts/" + enc(name), {
    schedule: h.schedule, tz: h.tz, retention: h.retention, full_day: h.full_day, paused,
    includes: h.includes, excludes: h.excludes, stop_services: h.stop_services,
  });
}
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
      { icon: "full", label: "Full backup", off: !a || !n || run, on: () => hostRun(n, true) },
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
