const { test, expect } = require('@playwright/test');
const auth = { 'X-Dev-Accel-Token': 'e2e-local-only' };
test.beforeEach(async ({ request }) => {
  await request.post('/__test/reset', { headers: auth });
});
async function open(page) {
  await page.goto('/ui?token=e2e-local-only');
  await expect(page.locator('#ca-badge')).toHaveText('根证书已信任');
}
const toggle = page => page.locator('label:has(#sw-github)').click();

test('click -> authenticated API -> refreshed state -> toggle off', async ({ page }) => {
  await open(page);
  const checkbox = page.locator('#sw-github');
  await toggle(page);
  await expect(page.locator('#status-github')).toContainText('已配置');
  await expect(checkbox).toBeEnabled();
  await toggle(page);
  await expect(page.locator('#status-github')).toContainText('未开启');
  await expect(checkbox).toBeEnabled();
});

test('failed mutation rolls back the optimistic checkbox immediately', async ({ page }) => {
  await open(page);
  await page.route('**/api/env/github', route => route.fulfill({
    status: 500, contentType: 'application/json', json: { error: 'fixture mutation failed' },
  }));
  await toggle(page);
  await expect(page.locator('#activity-log')).toContainText('fixture mutation failed');
  await expect(page.locator('#sw-github')).not.toBeChecked();
  await expect(page.locator('#sw-github')).toBeEnabled();
});

test('a stale polling response cannot undo a completed mutation', async ({ page }) => {
  await open(page);
  let release, observed;
  const held = new Promise(resolve => { release = resolve; });
  const started = new Promise(resolve => { observed = resolve; });
  let intercepted = false;
  await page.route('**/api/status', async route => {
    if (!intercepted) {
      intercepted = true;
      const response = await route.fetch();
      const old = await response.json();
      observed();
      await held;
      await route.fulfill({ status: 200, json: old });
    } else {
      await route.continue();
    }
  });
  await page.evaluate(() => { void loadStatus(true); });
  await started;
  await toggle(page);
  await expect(page.locator('#status-github')).toContainText('已配置');
  release();
  await page.evaluate(() => new Promise(resolve => setTimeout(resolve, 100)));
  await expect(page.locator('#sw-github')).toBeChecked();
  expect(await page.evaluate(() => stateData.env.github_accel_enabled)).toBe(true);
});

test('expired token is actionable and does not produce a fake healthy snapshot', async ({ page }) => {
  await page.goto('/ui?token=wrong-dummy');
  await expect(page.locator('#activity-log')).toContainText('dev-accel open');
  await expect(page.locator('#sw-github')).toBeDisabled();
  expect(await page.evaluate(() => stateData)).toBeNull();
});

test('status outage preserves the last snapshot and disables uncertain mutations', async ({ page }) => {
  await open(page);
  await toggle(page);
  await expect(page.locator('#status-github')).toContainText('已配置');
  await page.route('**/api/status', route => route.fulfill({ status: 503, json: { error: 'offline' } }));
  await page.evaluate(() => loadStatus(true));
  await expect(page.locator('#activity-log')).toContainText('HTTP 503');
  expect(await page.evaluate(() => stateData.env.github_accel_enabled)).toBe(true);
  await expect(page.locator('#sw-github')).toBeDisabled();
});

test('clipboard rejection reports failure rather than claiming success', async ({ page }) => {
  await page.addInitScript(() => {
    Object.defineProperty(navigator, 'clipboard', {
      value: { writeText: async () => { throw new DOMException('permission denied', 'NotAllowedError'); } },
    });
  });
  await open(page);
  await page.evaluate(() => copyText('fixture', 'fixture command'));
  await expect(page.locator('#toast')).toContainText('复制失败');
});

test('verification shows the route in the API result, including direct', async ({ page }) => {
  await open(page);
  await page.getByRole('button', { name: '验证加速', exact: true }).click();
  await expect(page.locator('#verification-result')).toContainText('DIRECT');
  await expect(page.locator('#verification-result')).toContainText('内容校验通过');
});
