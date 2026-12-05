// Unit tests of the pure UI helpers (web/js/util.js): node --test "tests/ui/unit/*.test.js"
import { test } from "node:test";
import assert from "node:assert/strict";
import {
  fmtBytes, secs, snapId, forecastText, compare, sortRows, parseLog, filterLog, warningPath, parentDir,
  maintenancePhases, rates, linePoints, niceMax, monthGrid, worst, banners,
} from "../../../web/js/util.js";

test("formatting", () => {
  assert.equal(fmtBytes(0), "0 B");
  assert.equal(fmtBytes(1536), "1.5 KiB");
  assert.equal(fmtBytes(5 * 1024 ** 3), "5.0 GiB");
  assert.equal(fmtBytes(-2048), "-2.0 KiB");
  assert.equal(fmtBytes(null), "–");
  assert.equal(secs(59), "59s");
  assert.equal(secs(3725), "1h 2m");
  assert.equal(snapId("20261127T040118Z"), "2026-11-27 04:01:18 UTC");
  assert.equal(forecastText({ samples: 2 }), "not enough data");
  assert.equal(forecastText({ samples: 5, days_until_full: null }), "not shrinking");
  assert.equal(forecastText({ samples: 5, days_until_full: 42 }), "~42 days");
});

test("sorting: numbers, text with numbers, empty values last, stable", () => {
  assert.ok(compare(2, 10) < 0);
  assert.ok(compare("host-2", "host-10") < 0);
  assert.ok(compare("", "a") > 0 && compare("a", "–") < 0);
  const rows = [{ n: "b", v: 2 }, { n: "a", v: 1 }, { n: "c", v: 2 }];
  assert.deepEqual(sortRows(rows, (r) => r.v, "asc").map((r) => r.n), ["a", "b", "c"]);
  assert.deepEqual(sortRows(rows, (r) => r.v, "desc").map((r) => r.n), ["b", "c", "a"]);
  // empty values last in both directions
  const withEmpty = [{ n: "x", v: null }, { n: "y", v: 20 }, { n: "z", v: 5 }];
  assert.deepEqual(sortRows(withEmpty, (r) => r.v, "asc").map((r) => r.n), ["z", "y", "x"]);
  assert.deepEqual(sortRows(withEmpty, (r) => r.v, "desc").map((r) => r.n), ["y", "z", "x"]);
});

test("log parsing and filtering", () => {
  const lines = parseLog("05:00:01 incremental backup of x\n05:00:02 DB dump failed pg: exit 1\n05:00:03 WARNING: agent 0.4 ignores options\nplain line");
  assert.deepEqual(lines.map((l) => l.level), ["info", "error", "warning", "info"]);
  assert.equal(lines[0].time, "05:00:01");
  assert.equal(lines[3].time, "");
  assert.equal(filterLog(lines, "error").length, 1);
  assert.equal(filterLog(lines, "warning").length, 2);
  assert.equal(filterLog(lines, "all", "BACKUP").length, 1);
});

test("paths in warnings", () => {
  assert.equal(warningPath("walk: /var/lib/x: Permission denied"), "/var/lib/x");
  assert.equal(warningPath("SQLITE COPY FAILED /srv/app.db: locked (raw copy kept)"), "/srv/app.db");
  assert.equal(warningPath("could not stop nginx: exit 1"), null);
  assert.equal(parentDir("/srv/app.db"), "/srv");
  assert.equal(parentDir("/x"), "/");
});

test("maintenance phases", () => {
  const log = [
    "04:59:00 pruned web-01: 20261101T000000Z",
    "04:59:10 gc: removed 12 unreferenced chunks (40 MiB)",
    "04:59:11 moved 300 small chunk files into packs",
    "04:59:30 verify: checked 100 of 2000 chunks (5%), 1 bad",
    "04:59:31 812 chunks stored in 3 packs",
    "04:59:32 PROBLEM: chunk abc: decrypt failed (removed; ...)",
  ].join("\n");
  const { phases, problems } = maintenancePhases(log);
  const by = Object.fromEntries(phases.map((p) => [p.name, p.status]));
  assert.equal(by["Retention"], "ok");
  assert.equal(by["Garbage collection"], "ok");
  assert.equal(by["Packing"], "ok");
  assert.equal(by["Chunk verification"], "problem");
  assert.equal(by["Test restores"], "none");
  assert.equal(problems.length, 1);
  assert.equal(maintenancePhases("04:00:00 gc skipped: a backup is running").phases[1].status, "skipped");
  // the server logs the pack count after every verification
  assert.equal(maintenancePhases("04:00:00 78 chunks stored in 1 packs").phases[2].status, "ok");
  assert.equal(maintenancePhases("04:00:00 database: analyzed (96 KiB -> 96 KiB)").phases[4].status, "ok");
});

test("rates from counter samples", () => {
  const r = rates([{ t: 0, read: 0, new: 0 }, { t: 10, read: 1000, new: 100 }, { t: 10, read: 5000, new: 0 }, { t: 20, read: 3000, new: 300 }]);
  assert.deepEqual(r, [{ t: 10, read: 100, new: 10 }, { t: 20, read: 0, new: 30 }]);
});

test("chart scaling", () => {
  assert.equal(linePoints([0, 10], [0, 5], 100, 50, { ymax: 10 }), "0.0,50.0 100.0,25.0");
  assert.equal(linePoints([5], [1], 100, 50, { ymax: 2 }), "50.0,25.0");
  assert.equal(linePoints([], [], 10, 10), "");
  assert.equal(niceMax(0), 1);
  assert.equal(niceMax(7), 10);
  assert.equal(niceMax(130), 200);
  assert.equal(niceMax(4.2e9), 5e9);
});

test("calendar grid starts on Monday and covers the month", () => {
  const g = monthGrid(2026, 11); // 1 Nov 2026 is a Sunday
  assert.equal(g[0].date, "2026-10-26");
  assert.equal(g.filter((d) => d.inMonth).length, 30);
  assert.equal(g.length % 7, 0);
  assert.ok(g.length <= 42);
  assert.equal(monthGrid(2027, 2).filter((d) => d.inMonth).length, 28);
  assert.equal(worst(["success", "warning", "success"]), "warning");
  assert.equal(worst(["success", "missed"]), "missed");
  assert.equal(worst([]), null);
});

test("banners", () => {
  const d = { server_version: "0.5.0", forecast: { days_until_full: 12 }, key_exported: false };
  const ids = banners(d, { uiVersion: "0.4.0", outdated: 2, liveDown: true }).map((b) => b.id);
  assert.deepEqual(ids, ["live", "version-0.5.0", "disk", "key", "agents"]);
  assert.deepEqual(banners({ server_version: "0.5.0", forecast: { days_until_full: 90 }, key_exported: true }, { uiVersion: "0.5.0" }), []);
  assert.deepEqual(banners(null), []);
});
