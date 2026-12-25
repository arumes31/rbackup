// Browser tests of the web UI against the integration test environment (host "testhost"
// with restore points, a running agent and a Postgres container).
import { test, expect } from "@playwright/test";

const ADMIN = { user: "admin", pass: "admin-pass-123" };

async function login(page, { user, pass } = ADMIN) {
  await page.goto("/");
  await page.getByLabel("User").fill(user);
  await page.getByLabel("Password").fill(pass);
  await page.getByRole("button", { name: "Log in" }).click();
  await expect(page.locator("#who")).toContainText(user);
}

// Latest restore point of testhost, via the API with the page's session.
async function latest(page) {
  const r = await page.request.get("/api/hosts/testhost/snapshots");
  expect(r.ok()).toBeTruthy();
  return (await r.json())[0].id;
}

const wizardStep = (page) => page.locator("#dlg .wbody > h3");

test("home grid, ribbon and session details", async ({ page }) => {
  await login(page);
  const row = page.getByRole("row", { name: /testhost/ });
  await expect(row).toBeVisible();
  await row.click();
  await expect(page.getByRole("button", { name: "Start", exact: true })).toBeEnabled();
  await expect(page.locator(".bottom .sess h2")).toContainText("testhost");
  await expect(page.locator("#status")).toContainText("Connected");
  // keyboard: Enter on a focused row opens the host page
  await row.focus();
  await page.keyboard.press("Enter");
  await expect(page).toHaveURL(/#\/host\/testhost/);
  await expect(page.locator(".tabs").getByRole("tab", { name: "Restore points" })).toBeVisible();
});

test("file restore wizard validates the target and runs the restore", async ({ page }) => {
  await login(page);
  const id = await latest(page);
  await page.goto(`/#/snap/testhost/${id}?/testdata`);
  await page.getByRole("checkbox", { name: "Select /testdata/sub" }).check();
  await page.getByRole("button", { name: "Restore…" }).click();
  await expect(wizardStep(page)).toHaveText("Restore point");
  await expect(page.locator("#dlg")).toContainText("/testdata/sub");
  await page.getByRole("button", { name: "Next >" }).click();
  await expect(wizardStep(page)).toHaveText("Target");

  // A relative target is refused, also when Enter submits the form.
  const target = page.getByLabel("Target directory (restored paths are placed below it)");
  await target.fill("relative/path");
  await target.press("Enter");
  await expect(page.locator("#toast")).toContainText("absolute path");
  await expect(wizardStep(page)).toHaveText("Target");

  await target.fill("/restore-ui");
  await target.press("Enter");
  await expect(wizardStep(page)).toHaveText("Options");
  await page.getByRole("button", { name: "Next >" }).click();
  await expect(wizardStep(page)).toHaveText("Summary");
  await expect(page.locator("#dlg .summary")).toContainText("/restore-ui");
  await page.getByRole("button", { name: "Restore", exact: true }).click();

  await expect(page).toHaveURL(/#\/job\/\d+/);
  await expect(page.locator(".sess .kv").first()).toContainText("Success", { timeout: 90_000 });
});

test("database restore wizard requires the typed confirmation", async ({ page }) => {
  await login(page);
  const id = await latest(page);
  await page.goto(`/#/snap/testhost/${id}?/`);
  await page.getByRole("button", { name: "Restore to database…" }).first().click();
  await expect(wizardStep(page)).toHaveText("Database dump");
  await page.getByRole("button", { name: "Next >" }).click();
  await expect(wizardStep(page)).toHaveText("Target database");
  await page.getByRole("button", { name: "Next >" }).click();
  await expect(wizardStep(page)).toHaveText("Confirmation");
  await page.getByLabel("Confirm").fill("wrong");
  await page.getByLabel("Confirm").press("Enter");
  await expect(page.locator("#toast")).toContainText("confirmation does not match");
  await expect(wizardStep(page)).toHaveText("Confirmation");
  await page.getByRole("button", { name: "Cancel" }).click();
  await expect(page.locator("#dlg")).not.toBeVisible();
});

test("add host wizard shows the enroll command, delete removes the job", async ({ page }) => {
  const host = "ui-host-" + Date.now();
  await login(page);
  await page.getByRole("button", { name: "Add host" }).click();
  await page.getByLabel("Host name").fill(host);
  await page.getByRole("button", { name: "Next >" }).click();
  await expect(page.locator("#dlg .summary")).toContainText(host);
  await page.getByRole("button", { name: "Create" }).click();
  await expect(page.locator("#dlg textarea")).toContainText("rbackup enroll");
  await page.getByRole("button", { name: "Close" }).click();

  await page.getByRole("row", { name: new RegExp(host) }).click();
  await page.getByRole("button", { name: "Delete" }).click();
  await page.locator("#dlg").getByRole("button", { name: "Delete" }).click();
  await expect(page.getByRole("row", { name: new RegExp(host) })).toHaveCount(0);
});

test("history filters and a read-only viewer", async ({ page }) => {
  await login(page);
  await page.goto("/#/history?k=restore");
  await expect(page.getByRole("heading", { name: "Restore sessions" })).toBeVisible();
  await expect(page.getByRole("row", { name: /File restore/ }).first()).toBeVisible();

  const viewer = "viewer" + Date.now(); // unique: the test may run again against the same server
  // the session alone is not enough to change accounts
  const headers = { "x-rbackup": "1" };
  const user = { name: viewer, password: "viewer-pass-123", role: "viewer" };
  expect((await page.request.post("/api/users", { headers, data: user })).status()).toBe(403);
  const own = { password: "another-pass-123", current_password: "wrong" };
  expect((await page.request.put("/api/users/admin", { headers, data: own })).status()).toBe(403);
  expect((await page.request.delete("/api/users/nobody", { headers, data: { current_password: "wrong" } })).status()).toBe(403);
  await page.goto("/#/settings/users");
  await page.getByLabel("Your current password").fill(ADMIN.pass);
  await page.getByLabel("User name").fill(viewer);
  await page.getByLabel("Password", { exact: true }).fill(user.password);
  await page.getByRole("button", { name: "Add user" }).click();
  await expect(page.getByRole("row", { name: new RegExp(viewer) })).toBeVisible();
  await page.getByRole("button", { name: "Log out" }).click();
  await login(page, { user: viewer, pass: "viewer-pass-123" });
  await page.getByRole("row", { name: /testhost/ }).click();
  await expect(page.getByRole("button", { name: "Start", exact: true })).toBeDisabled();
  await expect(page.getByRole("button", { name: "Add host" })).toHaveCount(0);

  await page.getByRole("button", { name: "Log out" }).click();
  await login(page);
  await page.goto("/#/settings/users");
  await page.getByLabel("Your current password").fill(ADMIN.pass);
  await page.getByRole("row", { name: new RegExp(viewer) }).getByRole("button", { name: "Delete user" }).click();
  await expect(page.getByRole("row", { name: new RegExp(viewer) })).toHaveCount(0);
});
