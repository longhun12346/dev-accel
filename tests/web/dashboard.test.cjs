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

async function dashboard(t, platform, extra = {}) {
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
            ...extra,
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

const ROUTED = {
  mode: 'auto',
  engaged: true,
  pins: [
    {
      host: 'github.com',
      ip: '140.82.112.3',
      source: 'seed',
      connect_ms: 12,
      first_byte_ms: 87,
      throughput_bps: 262144,
      age_secs: 5,
      stale: false,
    },
  ],
};

test('regression: ip panel lists the routed ip and latency', async t => {
  const dom = await dashboard(
    t,
    { os: 'linux', system_proxy: true, autostart: true },
    { github_ip: ROUTED },
  );
  const doc = dom.window.document;
  assert.match(doc.getElementById('ip-mode').textContent, /已选路 1 个域名/);
  const rows = doc.getElementById('ip-rows').textContent;
  assert.match(rows, /github\.com/);
  assert.match(rows, /140\.82\.112\.3/);
  assert.match(rows, /87 ms/, 'first-byte latency must be visible, not just the IP');
  assert.match(rows, /256 KB\/s/, 'measured throughput must be visible next to latency');
  assert.match(doc.getElementById('diag-ip-route').textContent, /实测吞吐 256 KB\/s/);
  const headings = [...doc.querySelectorAll('#view-overview th')].map(th => th.textContent);
  assert.ok(headings.includes('实测吞吐'), 'column must say the throughput is measured, got: ' + headings);
});

test('regression: ip panel distinguishes off, idle, preselect and pending states', async t => {
  const off = await dashboard(
    t,
    { os: 'linux', system_proxy: true, autostart: true },
    { github_ip: { mode: 'off', engaged: false, pins: [] } },
  );
  assert.match(off.window.document.getElementById('ip-mode').textContent, /已关闭/);
  assert.match(off.window.document.getElementById('ip-rows').textContent, /走系统 DNS/);

  const idle = await dashboard(
    t,
    { os: 'linux', system_proxy: true, autostart: true },
    { github_ip: { mode: 'auto', engaged: false, pins: [] } },
  );
  assert.match(idle.window.document.getElementById('ip-mode').textContent, /未触发/);

  // 预热完成但直连正常：pin 已经量好，只是没参与转发，文案不能写「未触发」。
  const preselected = await dashboard(
    t,
    { os: 'linux', system_proxy: true, autostart: true },
    { github_ip: { mode: 'auto', engaged: false, pins: ROUTED.pins } },
  );
  assert.match(
    preselected.window.document.getElementById('ip-mode').textContent,
    /已预选 1 个域名/,
  );
  assert.match(preselected.window.document.getElementById('ip-rows').textContent, /140\.82\.112\.3/);

  // 已启用但还没测出结果：必须说明「正在优选」，而不是把锅甩给「等请求触发」。
  const pending = await dashboard(
    t,
    { os: 'linux', system_proxy: true, autostart: true },
    { github_ip: { mode: 'auto', engaged: true, pins: [] } },
  );
  assert.match(pending.window.document.getElementById('ip-mode').textContent, /正在优选直连 IP/);
  assert.match(pending.window.document.getElementById('ip-rows').textContent, /正在并发优选/);
});

test('regression: unrouted whitelist hosts stay visible when only some hosts were pinned', async t => {
  // 真机 2026-12-17：只有 3 个域名选出了 IP，github.com 没进列表，徽标却写「已选路 3 个域名」，
  // 看起来像全好了。缺的域名必须单独列出来并写明回落。
  const dom = await dashboard(
    t,
    { os: 'linux', system_proxy: true, autostart: true },
    {
      github_ip: {
        ...ROUTED,
        unrouted: ['objects.githubusercontent.com'],
      },
    },
  );
  const doc = dom.window.document;
  assert.match(doc.getElementById('ip-mode').textContent, /已选路 1\/2 个域名/);
  const rows = doc.getElementById('ip-rows').textContent;
  assert.match(rows, /140\.82\.112\.3/);
  assert.match(rows, /objects\.githubusercontent\.com/);
  assert.match(rows, /未选到可用 IP（回落系统 DNS）/);
});

test('regression: direct log rows show the routed ip next to DIRECT', async t => {
  const dom = await dashboard(
    t,
    { os: 'linux', system_proxy: true, autostart: true },
    {
      github_ip: ROUTED,
      traffic: [
        {
          ts_secs: 1765000000,
          method: 'GET',
          target: 'https://github.com/o/r',
          via: 'DIRECT',
          accelerated: false,
          status: 200,
          note: 'web',
          ip: '140.82.112.3',
        },
        {
          ts_secs: 1765000001,
          method: 'GET',
          target: 'https://github.com/o/r2',
          via: 'DIRECT',
          accelerated: false,
          status: 200,
          note: 'web',
          ip: null,
        },
      ],
    },
  );
  dom.window.renderLogs();
  const rows = dom.window.document.getElementById('recent-rows').querySelectorAll('tr');
  assert.match(rows[0].textContent, /140\.82\.112\.3/);
  assert.doesNotMatch(
    rows[1].textContent,
    /140\.82\.112\.3/,
    'rows without a pin must not inherit the previous IP',
  );
});
