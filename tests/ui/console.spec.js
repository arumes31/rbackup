// Browser tests of the console features: sorting, breadcrumbs, banners, theme, compact ribbon,
// bulk selection, log filter, calendar, charts, file versions, preview, selection basket, alerts.
import { test, expect } from "@playwright/test";

async function login(page) {
  await page.goto("/");
  await page.getByLabel("User").fill("admin");
  await page.getByLabel("Password").fill("admin-pass-123");
  await page.getByRole("button", { name: "Log in" }).click();
  await expect(page.locator("#who")).toContainText("admin");
}
async function latest(page) {
  const r = await page.request.get("/api/hosts/testhost/snapshots");
  return (await r.json())[0].id;
}

test("sortable columns remember their order", async ({ page }) => {
  await login(page);
  await page.goto("/#/history");
  const th = page.getByRole("columnheader", { name: /Start time/ });
  await th.getByRole("button").click();
  await expect(th).toHaveAttribute("aria-sort", "ascending");
  await th.getByRole("button").click();
  await expect(page.getByRole("columnheader", { name: /Start time/ })).toHaveAttribute("aria-sort", "descending");
  await page.reload();
  await expect(page.getByRole("columnheader", { name: /Start time/ })).toHaveAttribute("aria-sort", "descending");
});

test("breadcrumbs, back button and keyboard tree navigation", async ({ page }) => {
  await login(page);
  await page.getByRole("row", { name: /testhost/ }).dblclick();
  await expect(page.locator("#crumbs")).toContainText("testhost");
  await page.locator("#crumbs").getByRole("link", { name: "Restore points" }).click();
  await expect(page).toHaveURL(/#\/backups/);
  await page.getByRole("button", { name: "Back", exact: true }).click();
  await expect(page).toHaveURL(/#\/host\/testhost/);
  // tree: arrow keys move between items
  await page.goto("/#/");
  await page.locator("#tree .node").first().focus();
  await page.keyboard.press("ArrowDown");
  await expect(page.locator("#tree .node").nth(1)).toBeFocused();
  await expect(page.locator("#tree")).toHaveAttribute("role", "tree");
});

test("theme toggle and compact ribbon persist", async ({ page }) => {
  await login(page);
  const html = page.locator("html");
  await page.locator("#themebtn").click(); // auto -> light
  await expect(html).toHaveAttribute("data-theme", "light");
  await page.locator("#themebtn").click(); // light -> dark
  await expect(html).toHaveAttribute("data-theme", "dark");
  await page.locator("#ribbonbtn").click();
  await expect(page.locator("#app")).toHaveClass(/ribbon-compact/);
  await page.reload();
  await expect(html).toHaveAttribute("data-theme", "dark");
  await expect(page.locator("#app")).toHaveClass(/ribbon-compact/);
  await page.locator("#ribbonbtn").click();
  await page.locator("#themebtn").click(); // back to auto
  await expect(html).not.toHaveAttribute("data-theme", /./);
});

test("banner reminds to export the key and can be dismissed", async ({ page }) => {
  await login(page);
  const b = page.locator("#banners .banner", { hasText: "repository key has never been exported" });
  await expect(b).toBeVisible();
  await b.getByRole("button", { name: "Dismiss" }).click();
  await expect(b).toHaveCount(0);
});

test("bulk selection on the job grid", async ({ page }) => {
  await login(page);
  await page.getByRole("checkbox", { name: "Select testhost" }).check();
  await expect(page.locator("#ribbon")).toContainText("Selected hosts (1)");
  await page.getByRole("button", { name: "Clear selection" }).click();
  await expect(page.locator("#ribbon")).not.toContainText("Selected hosts");
});

test("session log filter and search", async ({ page }) => {
  await login(page);
  await page.goto("/#/history?k=backup");
  const pane = page.locator(".bottom");
  await expect(pane.locator("table.log")).toBeVisible();
  const all = await pane.locator("table.log tr").count();
  await pane.getByLabel("Search the log").fill("dumped");
  await expect(pane.locator("table.log tr").first()).toContainText("dumped");
  expect(await pane.locator("table.log tr").count()).toBeLessThan(all);
  await pane.getByLabel("Show log lines").selectOption("error");
  await expect(pane.locator(".logwrap")).toContainText(/No lines match|ERROR|fail/i);
});

test("calendar shows the days with backups and links to them", async ({ page }) => {
  await login(page);
  await page.goto("/#/calendar");
  const day = page.locator("a.cal-day.today");
  await expect(day).toBeVisible();
  await day.click();
  await expect(page).toHaveURL(/#\/history\?d=\d{4}-\d{2}-\d{2}/);
  await expect(page.getByRole("heading", { name: /Sessions on/ })).toBeVisible();
});

test("host charts and repository growth", async ({ page }) => {
  await login(page);
  await page.goto("/#/host/testhost/charts");
  await expect(page.locator("figure.chart")).toHaveCount(3);
  await expect(page.locator("figure.chart svg").first()).toHaveAttribute("aria-label", /Restore point size/);
  await page.goto("/#/health");
  await expect(page.getByText("Deduplication")).toBeVisible();
});

test("file versions, preview and the selection basket", async ({ page }) => {
  await login(page);
  const id = await latest(page);
  await page.goto(`/#/snap/testhost/${id}?/testdata/sub`);
  await page.getByRole("button", { name: "Versions of /testdata/sub/hello.txt" }).click();
  await expect(page.locator("#dlg")).toContainText("different versions");
  await page.locator("#dlg").getByRole("button", { name: "Close" }).click();
  await page.getByRole("button", { name: "Preview /testdata/sub/hello.txt" }).click();
  await expect(page.locator("#dlg pre")).toContainText("hello");
  await page.locator("#dlg").getByRole("button", { name: "Close" }).click();
  // the selection survives a folder change and shows its size
  await page.getByRole("checkbox", { name: "Select /testdata/sub/hello.txt" }).check();
  await page.goto(`/#/snap/testhost/${id}?/testdata`);
  await page.getByRole("checkbox", { name: "Select /testdata/big.bin" }).check();
  await expect(page.locator(".basket")).toContainText("2 selected");
  await expect(page.locator(".basket")).toContainText(/2 files, 0 folders/);
  // HTML-looking content is never rendered: the server serves it as text with a sandbox CSP
  const r = await page.request.get(`/api/snapshots/testhost/${id}/preview?path=${encodeURIComponent("/testdata/sub/hello.txt")}`);
  expect(r.headers()["content-type"]).toContain("text/plain");
  expect(r.headers()["content-security-policy"]).toContain("sandbox");
});

test("alerts can be acknowledged and opened", async ({ page }) => {
  await login(page);
  await page.goto("/#/health/alerts");
  const row = page.getByRole("row").filter({ has: page.getByRole("button", { name: "Acknowledge", exact: true }) }).first();
  await expect(row).toBeVisible();
  await row.getByRole("button", { name: "Acknowledge", exact: true }).click();
  await page.locator("#dlg").getByLabel("Note").fill("checked by the UI test");
  await page.locator("#dlg").getByRole("button", { name: "Acknowledge", exact: true }).click();
  await page.getByLabel(/Show acknowledged alerts/).check();
  await expect(page.getByText("checked by the UI test").first()).toBeVisible();
  await page.getByRole("link").filter({ hasText: /\[rbackup\]/ }).first().click();
  await expect(page).toHaveURL(/#\/alert\/\d+/);
  await expect(page.getByRole("heading", { name: "Message" })).toBeVisible();
});
