import { defineConfig } from "@playwright/test";

// Screenshots of every view for the README (scripts/screenshots.sh); not part of the test run.
export default defineConfig({
  testDir: ".",
  testMatch: "screenshots.shot.js",
  timeout: 300_000,
  workers: 1,
  reporter: [["line"]],
  use: {
    baseURL: process.env.BASE_URL || "http://127.0.0.1:8470",
    viewport: { width: 1440, height: 900 },
    colorScheme: "light",
  },
  outputDir: "/tmp/pw-shots",
});
