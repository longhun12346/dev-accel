const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { test } = require('node:test');
const { JSDOM } = require('jsdom');

const rustSource = fs.readFileSync(path.join(__dirname, '../../src/ui/web.rs'), 'utf8');
const start = rustSource.indexOf('r#"');
const end = rustSource.lastIndexOf('"#;');
assert.ok(start >= 0 && end > start, 'embedded HTML raw string must exist');
const html = rustSource.slice(start + 3, end);

async function dashboard(t, platform) {
  const dom = new JSDOM(html, {
    url: 'http://127.0.0.1:18080/ui?token=review-dummy',
    // Only execute the trusted HTML embedded in this repository, never remote pages.
    runScripts: 'dangerously',
    beforeParse(window) {
      window.fetch = async (url, options) => {
        assert.equal(url, '/api/status', 'DOM tests must not access external services');
        assert.equal(options.headers['X-Dev-Accel-Token'], 'review-dummy');
        return {
          ok: true,
          status: 200,
          json: async () => ({
            capabilities: [],
            ecosystems: [],
            traffic: [],
            env: { platform, takeover_keys: [] },
          }),
        };
      };
    },
  });
  t.after(() => dom.window.close());
  await dom.window.loadStatus(true);
  return dom;
}

test('regression: status refresh keeps an unsupported PAC switch disabled', async t => {
  const dom = await dashboard(t, { os: 'linux', system_proxy: false, autostart: true });
  assert.equal(dom.window.document.getElementById('sw-github').disabled, true);
});

test('regression: status refresh keeps unsupported autostart disabled', async t => {
  const dom = await dashboard(t, { os: 'linux', system_proxy: true, autostart: false });
  assert.equal(dom.window.document.getElementById('sw-autostart').disabled, true);
});

test('supported idle platform controls remain enabled', async t => {
  const dom = await dashboard(t, { os: 'linux', system_proxy: true, autostart: true });
  assert.equal(dom.window.document.getElementById('sw-github').disabled, false);
  assert.equal(dom.window.document.getElementById('sw-autostart').disabled, false);
});

test('pending operations keep supported controls disabled across refresh', async t => {
  const dom = await dashboard(t, { os: 'linux', system_proxy: true, autostart: true });
  dom.window.eval("pendingActions.add('github'); pendingActions.add('autostart');");
  await dom.window.loadStatus(true);
  assert.equal(dom.window.document.getElementById('sw-github').disabled, true);
  assert.equal(dom.window.document.getElementById('sw-autostart').disabled, true);
});
