// Test-only API boundary. No native certificate, PAC, tool, or autostart changes.
const http = require('node:http');
const html = require('./embedded-html.cjs')();
const token = 'e2e-local-only';
const initial = () => ({
  capabilities: [], ecosystems: [], traffic: [],
  env: {
    ca_installed: true, github_accel_enabled: false, git_accel_enabled: false,
    autostart_enabled: false, eco_enabled: {}, takeover_keys: [],
    platform: { os: 'linux', system_proxy: true, autostart: true, ca_install: true },
  },
});
let state = initial();
const json = (res, code, value) => {
  res.writeHead(code, { 'content-type': 'application/json', 'cache-control': 'no-store' });
  res.end(JSON.stringify(value));
};
http.createServer(async (req, res) => {
  const url = new URL(req.url, 'http://127.0.0.1');
  if (url.pathname === '/health') return json(res, 200, { status: 'ok' });
  if (url.pathname === '/ui') {
    res.writeHead(200, { 'content-type': 'text/html; charset=utf-8' });
    return res.end(html);
  }
  if (req.headers['x-dev-accel-token'] !== token) return json(res, 403, { error: 'invalid token' });
  if (url.pathname === '/__test/reset') {
    state = initial();
    return json(res, 200, { ok: true });
  }
  if (url.pathname === '/api/status') return json(res, 200, state);
  if (url.pathname === '/api/verify') return json(res, 200, {
    ok: true, verification: { via: 'DIRECT', status: 200 },
  });
  let payload = '';
  for await (const chunk of req) {
    payload += chunk;
    if (payload.length > 65536) return json(res, 413, { error: 'too large' });
  }
  if (url.pathname === '/api/env/github') {
    const value = JSON.parse(payload || '{}');
    if (typeof value.enabled !== 'boolean') return json(res, 400, { error: 'enabled must be boolean' });
    state.env.github_accel_enabled = value.enabled;
    return json(res, 200, { ok: true });
  }
  return json(res, 404, { error: 'unknown fixture API' });
}).listen(19391, '127.0.0.1');
