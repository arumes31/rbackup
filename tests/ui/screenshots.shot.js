// Captures every web UI view of the demo environment (scripts/screenshots.sh) as PNGs in $OUT.
import { test, expect } from "@playwright/test";

const OUT = process.env.OUT || "/tmp/shots";
const settle = (page) => page.waitForLoadState("networkidle").then(() => page.waitForTimeout(800));

test("screenshots", async ({ page }) => {
  const shot = async (name, url) => {
    if (url) await page.goto(url);
    await settle(page);
    await page.screenshot({ path: `${OUT}/${name}.png` });
  };

  await page.goto("/");
  await shot("login");
  await page.getByLabel("User").fill("admin");
  await page.getByLabel("Password").fill("admin-pass-123");
  await page.getByRole("button", { name: "Log in" }).click();
  await expect(page.locator("#who")).toContainText("admin");

  await page.getByRole("row", { name: /files-01/ }).click();
  await shot("home-backup-jobs");
  await shot("home-last-24-hours", "/#/history?f=24h");
  await shot("restore-points", "/#/backups");

  const snaps = await (await page.request.get("/api/hosts/files-01/snapshots")).json();
  const [last, prev] = [snaps[0].id, snaps[snaps.length - 1].id];
  for (const tab of ["snapshots", "charts", "jobs", "restores", "config"]) await shot(`host-${tab}`, `/#/host/files-01/${tab}`);
  await shot("host-databases", "/#/host/db-01/dbs");

  await shot("browser-folder", `/#/snap/files-01/${last}?/srv/share/projects`);
  await page.getByRole("checkbox", { name: "Select /srv/share/projects/notes.md" }).check();
  await page.getByRole("button", { name: "Restore…" }).click();
  await expect(page.locator("#dlg .wbody > h3")).toHaveText("Restore point");
  await shot("restore-wizard");
  await page.keyboard.press("Escape");
  await shot("compare", `/#/diff/files-01/${prev}/${last}`);

  const dbsnap = (await (await page.request.get("/api/hosts/db-01/snapshots")).json())[0].id;
  await shot("browser-database-dumps", `/#/snap/db-01/${dbsnap}?/_db`);

  await shot("history", "/#/history");
  const jobs = await (await page.request.get("/api/jobs?limit=50")).json().catch(() => []);
  const list = Array.isArray(jobs) ? jobs : jobs.items || [];
  const backup = list.find((j) => j.kind === "backup" && j.status === "success");
  if (backup) await shot("session-details", `/#/job/${backup.id}`);
  await shot("calendar", "/#/calendar");
  await shot("health", "/#/health");
  await shot("alerts", "/#/health/alerts");
  for (const s of ["general", "mail", "users", "key", "audit"]) await shot(`settings-${s}`, `/#/settings/${s}`);

  await page.goto("/#/");
  await page.locator("#themebtn").click(); // auto -> light
  await page.locator("#themebtn").click(); // light -> dark
  await page.getByRole("row", { name: /files-01/ }).click();
  await shot("home-dark");
});
