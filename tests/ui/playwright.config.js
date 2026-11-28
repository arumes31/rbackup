import { defineConfig } from "@playwright/test";

// BASE_URL points at the server of the integration test environment.
export default defineConfig({
  testDir: ".",
  testMatch: "*.spec.js", // unit/*.test.js run with node --test
  timeout: 120_000,
  workers: 1, // tests share one server and change its state
  reporter: [["line"]],
  use: {
    baseURL: process.env.BASE_URL || "http://127.0.0.1:8470",
    screenshot: "only-on-failure",
    trace: "retain-on-failure",
  },
  outputDir: "/tmp/pw-results",
});
