/// 单文件内嵌 Web 管理面板（通过 `include_str!` 或常量内联，零前端构建依赖）
pub const INDEX_HTML: &str = r#"<!doctype html>
<html lang="zh-CN">
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width,initial-scale=1" />
  <title>dev-accel 控制台</title>
  <style>
    :root { --bg: #0f172a; --card: #1e293b; --text: #e2e8f0; --muted: #94a3b8; --ok: #22c55e; --bad: #ef4444; --accent: #38bdf8; }
    body { margin: 0; font-family: system-ui, -apple-system, sans-serif; background: var(--bg); color: var(--text); padding: 24px; }
    .wrap { max-width: 980px; margin: 0 auto; }
    header { display: flex; justify-content: space-between; align-items: center; margin-bottom: 20px; }
    h1 { margin: 0; font-size: 22px; }
    .sub { color: var(--muted); font-size: 13px; margin-top: 4px; }
    button { background: var(--accent); color: #0f172a; border: none; border-radius: 6px; padding: 8px 14px; font-weight: 600; cursor: pointer; }
    button:disabled { opacity: .5; cursor: not-allowed; }
    .grid { display: grid; grid-template-columns: repeat(auto-fit, minmax(220px, 1fr)); gap: 14px; margin-bottom: 20px; }
    .card { background: var(--card); border-radius: 10px; padding: 14px 16px; border: 1px solid #334155; }
    .cap { font-size: 13px; color: var(--muted); text-transform: uppercase; letter-spacing: .5px; }
    .best { font-size: 16px; font-weight: 600; margin: 8px 0 4px; color: var(--ok); word-break: break-all; }
    .meta { font-size: 12px; color: var(--muted); }
    table { width: 100%; border-collapse: collapse; background: var(--card); border-radius: 10px; overflow: hidden; }
    th, td { text-align: left; padding: 10px 12px; border-bottom: 1px solid #334155; font-size: 13px; }
    th { color: var(--muted); font-weight: 600; }
    .badge { display: inline-block; padding: 2px 8px; border-radius: 999px; font-size: 11px; font-weight: 600; }
    .badge.ok { background: rgba(34,197,94,.18); color: var(--ok); }
    .badge.bad { background: rgba(239,68,68,.18); color: var(--bad); }
  </style>
</head>
<body>
  <div class="wrap">
    <header>
      <div>
        <h1>dev-accel 本地智能加速网关</h1>
        <div class="sub">仅监听 127.0.0.1 · 聚焦 GitHub 下载 / Git Clone / Docker Registry v2</div>
      </div>
      <button id="btnProbe" onclick="triggerProbe()">重新测速</button>
    </header>

    <div class="grid" id="summary"></div>

    <table>
      <thead>
        <tr>
          <th>能力</th>
          <th>节点</th>
          <th>分组</th>
          <th>状态</th>
          <th>延迟</th>
          <th>评分</th>
          <th>备注</th>
        </tr>
      </thead>
      <tbody id="rows"></tbody>
    </table>
  </div>

  <script>
    const TOKEN = new URLSearchParams(location.search).get('token') || '';
    async function loadStatus() {
      const res = await fetch('/api/status');
      const data = await res.json();
      const summaryEl = document.getElementById('summary');
      const rowsEl = document.getElementById('rows');
      summaryEl.innerHTML = '';
      rowsEl.innerHTML = '';

      for (const cap of data.capabilities) {
        const best = cap.nodes.find(n => n.ok);
        summaryEl.innerHTML += `
          <div class="card">
            <div class="cap">${cap.capability}</div>
            <div class="best">${best ? best.id : '直连兜底'}</div>
            <div class="meta">${best ? `${best.latency_ms}ms · group=${best.group}` : '暂无可用加速节点'}</div>
          </div>`;
        for (const n of cap.nodes) {
          rowsEl.innerHTML += `
            <tr>
              <td>${cap.capability}</td>
              <td>${n.id}</td>
              <td>${n.group}</td>
              <td><span class="badge ${n.ok ? 'ok' : 'bad'}">${n.ok ? 'OK' : 'DOWN'}</span></td>
              <td>${n.ok ? n.latency_ms + ' ms' : '-'}</td>
              <td>${n.score.toFixed(1)}</td>
              <td>${n.reason || '-'}</td>
            </tr>`;
        }
      }
    }

    async function triggerProbe() {
      const btn = document.getElementById('btnProbe');
      btn.disabled = true;
      btn.textContent = '测速中...';
      try {
        await fetch('/api/probe', { method: 'POST', headers: { 'X-Dev-Accel-Token': TOKEN } });
        await loadStatus();
      } finally {
        btn.disabled = false;
        btn.textContent = '重新测速';
      }
    }

    loadStatus();
    setInterval(loadStatus, 10000);
  </script>
</body>
</html>
"#;
