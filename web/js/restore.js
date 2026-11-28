import { render, el, icon, api, act, fmtBytes, fmtTime, isAdmin, snapId, enc, field, hostNames, stopRefresh, S } from "./core.js";
import { ribbon, wizard, grid } from "./ui.js";

// ---------- restore point browser (file-level restore) ----------
export async function pageSnap(host, id, path) {
  const g = S.GEN;
  path = path || "/";
  const [info, ls] = await Promise.all([api("GET", `/api/snapshots/${enc(host)}/${enc(id)}`), api("GET", `/api/snapshots/${enc(host)}/${enc(id)}/ls?path=${enc(path)}`)]);
  if (g !== S.GEN) return;
  const selected = new Set();
  const parts = path.split("/").filter(Boolean);
  const href = (p) => `#/snap/${enc(host)}/${enc(id)}?${p.split("/").map(enc).join("/") || "/"}`;
  const crumbs = el("span", { class: "crumbs" }, el("a", { href: href("/") }, host + ":/"),
    parts.map((p, i) => [el("a", { href: href("/" + parts.slice(0, i + 1).join("/")) }, p), "/"]));
  const dl = (p, fmt) => `/api/snapshots/${enc(host)}/${enc(id)}/download?path=${enc(p)}${fmt ? "&fmt=" + fmt : ""}`;
  const a = isAdmin();
  ribbon([
    ["Restore", [
      { icon: "restore", label: "Restore…", off: !a, on: () => restoreWizard(host, id, selected.size ? [...selected] : [path]) },
    ]],
    ["Copy to", [
      { icon: "download", label: "Folder .zip", off: !a, href: a ? dl(path, "zip") : null },
      { icon: "download", label: "Folder .tar.zst", off: !a, href: a ? dl(path) : null },
    ]],
    ["Navigate", [
      { icon: "up", label: "Up", off: !parts.length, href: parts.length ? href("/" + parts.slice(0, -1).join("/")) : null },
      { icon: "host", label: "Back to job", href: `#/host/${enc(host)}` },
    ]],
  ]);
  const q = el("input", { type: "search", placeholder: "Search file names in this restore point…", "aria-label": "Search file names", style: "min-width:340px" });
  const results = el("div");
  const doSearch = async () => {
    const r = await act(() => api("GET", `/api/snapshots/${enc(host)}/${enc(id)}/search?q=${enc(q.value)}`));
    results.replaceChildren(el("div", { class: "panel" }, el("b", {}, `${r.items.length} matches${r.items.length === 500 ? " (first 500)" : ""}`),
      r.items.map((e) => el("div", { class: "mono" }, el("a", { href: href(e.kind === "d" ? e.path : e.path.replace(/\/[^/]*$/, "") || "/") }, e.path), e.kind === "f" ? " (" + fmtBytes(e.size) + ")" : ""))));
  };
  q.addEventListener("keydown", (e) => { if (e.key === "Enter") doSearch(); });
  const dbs = info.dbs || [];
  const ctrs = info.containers || [];
  const table = grid(ls.items, [
    ["", (e) => el("input", { type: "checkbox", "aria-label": "Select " + e.path, onclick: (ev) => ev.stopPropagation(), onchange: (ev) => (ev.target.checked ? selected.add(e.path) : selected.delete(e.path)) })],
    ["Name", (e) => {
      const nm = e.path.split("/").pop();
      return e.kind === "d" ? el("a", { class: "nm", href: href(e.path) }, icon("folder"), nm)
        : el("span", { class: "nm" }, icon(e.kind === "l" ? "link" : "file"), e.kind === "l" ? `${nm} → ${e.target}` : nm);
    }],
    ["Size", (e) => (e.kind === "f" ? fmtBytes(e.size) : ""), "num"],
    ["Mode", (e) => el("span", { class: "mono" }, e.mode !== undefined ? (e.mode & 0o7777).toString(8) : "")],
    ["Owner", (e) => (e.uid !== undefined ? `${e.uid}:${e.gid}` : "")],
    ["Modified", (e) => fmtTime(e.mtime)],
    ...(ctrs.length ? [["Container", (e) => (e.container ? el("span", { class: "muted mono", title: "Used by this container at backup time" }, e.container) : "")]] : []),
    ["", (e) => (e.kind !== "l" && a ? el("a", { class: "btn ghost", href: dl(e.path, e.kind === "d" ? "" : null), title: e.kind === "d" ? "Download folder as .tar.zst" : "Download file", "aria-label": "Download" }, icon("download")) : "")],
  ], { key: (e) => e.path, open: (e) => { if (e.kind === "d") location.hash = href(e.path); }, onSelect: () => {}, empty: "Empty folder" });
  render(g, el("div", { class: "page" },
    el("h1", {}, icon("restore"), `${host} · ${snapId(id)}`),
    el("p", { class: "muted" }, `${info.kind === "full" ? "Full" : "Incremental"} restore point · ${info.entries} entries · parent ${info.parent ? snapId(info.parent) : "none"}`),
    info.warnings.length ? el("details", { class: "panel" }, el("summary", {}, `${info.warnings.length} warnings during this backup`), el("div", { class: "warnlist mono" }, info.warnings.map((w) => el("div", {}, w)))) : null,
    dbs.length ? el("div", { class: "panel" }, el("h2", { style: "margin-top:0" }, "Database dumps"), grid(dbs, [
      ["Dump", (d) => el("span", { class: "nm mono" }, icon("db"), d.path)], ["Size", (d) => fmtBytes(d.size), "num"],
      ["", (d) => el("span", { class: "row", style: "flex-wrap:nowrap" },
        a ? el("a", { class: "btn ghost", href: dl(d.path) }, "Download") : null,
        a ? el("button", { class: "ghost", onclick: () => dbRestoreWizard(host, id, d.path) }, "Restore to database…") : null)],
    ], {})) : null,
    ctrs.length ? el("details", { class: "panel" }, el("summary", {}, `Docker containers at backup time (${ctrs.length})`),
      grid(ctrs, [["Container", (c) => el("span", { class: "nm" }, icon("host"), c.name)], ["Image", (c) => el("span", { class: "mono" }, c.image)],
        ["Volumes and bind mounts", (c) => el("div", {}, c.mounts.filter(([s]) => s).map(([s, d]) => el("div", { class: "mono" }, el("a", { href: href(s) }, s), ` → ${d}`)))]], {})) : null,
    el("div", { class: "row", style: "margin-bottom:8px" }, q, el("button", { class: "ghost", onclick: doSearch }, "Search")),
    results,
    el("h2", {}, crumbs),
    el("p", { class: "muted" }, "Tick entries and press Restore… to restore only those; otherwise the current folder is restored."),
    table));
  stopRefresh();
}


export async function restoreWizard(host, id, paths) {
  const names = await hostNames();
  const th = el("select", {}, names.map((n) => el("option", { value: n, selected: n === host }, n)));
  const mode = el("select", {}, el("option", { value: "alt" }, "Restore to a new location"), el("option", { value: "orig" }, "Restore to the original location"));
  const tp = el("input", { placeholder: "/var/tmp/rbackup-restore", value: "/var/tmp/rbackup-restore" });
  const tpField = field("Target directory (restored paths are placed below it)", tp);
  mode.onchange = () => { tpField.hidden = mode.value === "orig"; };
  const ow = el("select", {}, el("option", { value: "skip" }, "Skip existing files"), el("option", { value: "rename" }, "Keep existing, write restored copy as *.rbackup-restored"), el("option", { value: "overwrite" }, "Overwrite existing files"));
  const target = () => (mode.value === "orig" ? "" : tp.value.trim());
  const meta = el("input", { type: "checkbox", checked: true });
  const dry = el("input", { type: "checkbox" });
  wizard("File restore", [
    { name: "Restore point", title: "Restore point", lead: "These items are restored from the selected restore point.",
      body: el("div", {}, el("dl", { class: "summary" }, el("dt", {}, "Host"), el("dd", {}, host), el("dt", {}, "Restore point"), el("dd", {}, snapId(id))),
        el("h3", { style: "margin-top:12px" }, `Items (${paths.length})`), el("div", { class: "mono warnlist" }, paths.map((p) => el("div", {}, p)))) },
    { name: "Target", title: "Target", lead: "Choose where to restore the items.", body: el("div", {}, field("Target host", th), field("Restore mode", mode), tpField),
      check: () => { if (mode.value === "alt" && !target().startsWith("/")) throw new Error("target directory must be an absolute path"); } },
    { name: "Options", title: "Options", lead: "Choose how existing files are handled.", body: el("div", {}, field("Existing files", ow),
      el("label", { class: "row" }, meta, " Restore owner, permissions and extended attributes (ACLs, capabilities)"),
      el("label", { class: "row" }, dry, " Dry run: only list what would be restored, write nothing")) },
  ], () => el("dl", { class: "summary" },
    el("dt", {}, "Source"), el("dd", {}, `${host} · ${snapId(id)}`), el("dt", {}, "Items"), el("dd", {}, paths.join(", ")),
    el("dt", {}, "Target host"), el("dd", {}, th.value), el("dt", {}, "Target"), el("dd", {}, target() || "original location"),
    el("dt", {}, "Existing files"), el("dd", {}, ow.selectedOptions[0].textContent),
    el("dt", {}, "Metadata"), el("dd", {}, meta.checked ? "owner, permissions, extended attributes" : "not restored (default owner and permissions)"),
    el("dt", {}, "Mode"), el("dd", {}, dry.checked ? "dry run (nothing is written)" : "restore")),
  "Restore", async () => {
    const r = await api("POST", "/api/restore", { host, snapshot: id, paths, target_host: th.value, target_path: target(), overwrite: ow.value, dry_run: dry.checked, no_meta: !meta.checked });
    location.hash = "#/job/" + r.job;
  });
}

export async function dbRestoreWizard(host, id, path) {
  const names = await hostNames();
  const th = el("select", {}, names.map((n) => el("option", { value: n, selected: n === host }, n)));
  const guess = path.split("/")[2];
  const ct = el("input", { value: guess === "host" ? "" : guess, placeholder: "container name (empty = native service)" });
  const conf = el("input", { required: true, "aria-label": "Confirmation" });
  // Per-database dump (pg_dump -Fc): one database, or one table of it, instead of the whole server.
  const single = /\/postgres\/[^/]+\.dump$/.test(path);
  const dbn = el("input", { value: single ? path.split("/").pop().replace(/\.dump$/, "") : "" });
  const tbl = el("input", { placeholder: "empty = the whole database, or schema.table" });
  const expect = () => `${th.value}/${ct.value.trim() || "native"}${single ? "/" + dbn.value.trim() : ""}`;
  const hint = el("p", {});
  wizard("Database restore", [
    { name: "Dump", title: "Database dump", lead: "This dump is loaded into the target database.",
      body: el("dl", { class: "summary" }, el("dt", {}, "Host"), el("dd", {}, host), el("dt", {}, "Restore point"), el("dd", {}, snapId(id)), el("dt", {}, "Dump"), el("dd", { class: "mono" }, path)) },
    { name: "Target", title: "Target database", lead: single ? "Choose where the database runs. The target database must exist; restored objects replace their current versions." : "Choose the host and container that run the database.",
      body: el("div", {}, field("Target host", th), field("Target container", ct), single ? [field("Target database", dbn), field("Only this table (optional)", tbl)] : null),
      check: () => { hint.textContent = `Type ${expect()} to confirm. The current contents of that database are OVERWRITTEN.`; } },
    { name: "Confirm", title: "Confirmation", lead: "Loading a dump replaces the data in the target database.", body: el("div", {}, hint, field("Confirm", conf)),
      check: () => { if (conf.value.trim() !== expect()) throw new Error("confirmation does not match " + expect()); } },
  ], () => el("dl", { class: "summary" }, el("dt", {}, "Dump"), el("dd", {}, path), el("dt", {}, "Target"), el("dd", {}, expect()),
    single && tbl.value.trim() ? [el("dt", {}, "Table"), el("dd", {}, tbl.value.trim())] : null,
    el("dt", {}, "Effect"), el("dd", {}, single && tbl.value.trim() ? "replaces that table" : "overwrites the current contents")),
  "Restore", async () => {
    const r = await api("POST", "/api/dbrestore", { host, snapshot: id, path, target_host: th.value, container: ct.value.trim(), confirm: conf.value.trim(),
      database: single ? dbn.value.trim() : "", table: single ? tbl.value.trim() : "" });
    location.hash = "#/job/" + r.job;
  });
}

export async function pageDiff(host, a, b) {
  const g = S.GEN;
  const d = await api("GET", `/api/snapshots/${enc(host)}/${enc(b)}/diff?other=${enc(a)}`);
  if (g !== S.GEN) return;
  ribbon([["Navigate", [{ icon: "host", label: "Back to job", href: `#/host/${enc(host)}` }]]]);
  const list = (title, items, n) => el("div", { class: "panel" }, el("b", {}, `${title}: ${n}${n > items.length ? ` (first ${items.length})` : ""}`),
    el("div", { class: "warnlist mono" }, items.map((e) => el("div", {}, e.path, e.kind === "f" ? ` (${fmtBytes(e.size)})` : ""))));
  render(g, el("div", { class: "page" }, el("h1", {}, icon("compare"), `${host}: ${snapId(a)} → ${snapId(b)}`),
    list("Added", d.added, d.counts.added), list("Changed", d.changed, d.counts.changed), list("Removed", d.removed, d.counts.removed)));
  stopRefresh();
}
