const { defineConfig } = require('@playwright/test');
module.exports = defineConfig({
  testDir: './tests/web',
  testMatch: '**/*.spec.cjs',
  timeout: 15000,
  workers: 1,
  use: {
    baseURL: 'http://127.0.0.1:19391', browserName: 'chromium', headless: true,
    // Local machines may use an installed Chromium channel in an isolated
    // Playwright profile; CI leaves this unset and installs the pinned browser.
    channel: process.env.PLAYWRIGHT_CHANNEL || undefined,
  },
  reporter: 'list',
  webServer: {
    command: 'node tests/web/browser-fixture.cjs',
    url: 'http://127.0.0.1:19391/health',
    reuseExistingServer: false,
    timeout: 10000,
  },
  outputDir: 'dist/browser-test-results',
});
