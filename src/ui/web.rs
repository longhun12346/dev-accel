/// 单文件内嵌 Web 控制台（3 个聚焦视图：概览 / 节点测速 / 日志与安全 + Toast 即时反馈）
pub const INDEX_HTML: &str = r#"<!doctype html>
<html lang="zh-CN">
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width,initial-scale=1" />
  <title>dev-accel 控制台</title>
  <link rel="icon" type="image/svg+xml" href="data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 32 32'%3E%3Crect x='1.5' y='1.5' width='29' height='29' rx='7' fill='%230f172a' stroke='%2314b8a6' stroke-width='1.5'/%3E%3Cpolygon points='7.4,8 11.8,8 17.6,16 11.8,24 7.4,24 13.1,16' fill='%2310b981'/%3E%3Cpolygon points='15.7,8 20.2,8 25.9,16 20.2,24 15.7,24 21.4,16' fill='%2338bdf8'/%3E%3C/svg%3E" />
  <style>
    :root {
      --bg: #0b1120; --panel: #111827; --card: #1e293b; --border: #334155;
      --text: #f1f5f9; --muted: #94a3b8; --ok: #22c55e; --warn: #f59e0b;
      --bad: #ef4444; --accent: #38bdf8;
    }
    * { box-sizing: border-box; }
    body { margin: 0; font-family: system-ui, -apple-system, "Segoe UI", sans-serif; background: var(--bg); color: var(--text); }
    .topbar { background: var(--panel); border-bottom: 1px solid var(--border); padding: 14px 24px; display: flex; justify-content: space-between; align-items: center; }
    .brand { display: flex; align-items: center; gap: 10px; }
    .dot { width: 10px; height: 10px; border-radius: 50%; background: var(--ok); box-shadow: 0 0 8px var(--ok); }
    .brand h1 { margin: 0; font-size: 18px; }
    .nav { display: flex; gap: 8px; }
    .nav button { background: transparent; color: var(--muted); border: 1px solid transparent; padding: 7px 14px; border-radius: 8px; cursor: pointer; font-weight: 600; font-size: 13px; }
    .nav button.active { background: var(--card); color: var(--text); border-color: var(--border); }
    .wrap { max-width: 1020px; margin: 22px auto; padding: 0 20px 40px; }
    .banner { border-radius: 10px; padding: 14px 16px; margin-bottom: 16px; display: flex; justify-content: space-between; align-items: center; gap: 12px; font-size: 13px; }
    .banner.guide { background: rgba(56,189,248,.12); border: 1px solid rgba(56,189,248,.4); }
    .banner.warn { background: rgba(245,158,11,.12); border: 1px solid rgba(245,158,11,.4); color: #fde68a; }
    .grid3 { display: grid; grid-template-columns: repeat(auto-fit, minmax(280px, 1fr)); gap: 16px; margin-bottom: 20px; }
    .card { background: var(--card); border: 1px solid var(--border); border-radius: 12px; padding: 16px 18px; }
    .card-head { display: flex; justify-content: space-between; align-items: center; margin-bottom: 10px; }
    .card-title { font-size: 15px; font-weight: 700; }
    .card-desc { font-size: 12px; color: var(--muted); line-height: 1.5; margin-bottom: 12px; }
    .card-meta { font-size: 12px; color: var(--accent); }
    .btn { background: var(--accent); color: #0b1120; border: none; border-radius: 8px; padding: 8px 14px; font-weight: 700; font-size: 13px; cursor: pointer; }
    .btn.secondary { background: #334155; color: var(--text); }
    .btn.danger { background: rgba(239,68,68,.2); color: #fca5a5; border: 1px solid rgba(239,68,68,.4); }
    .btn:disabled { opacity: .5; cursor: not-allowed; }
    .switch { position: relative; display: inline-block; width: 44px; height: 24px; }
    .switch input { opacity: 0; width: 0; height: 0; }
    .slider { position: absolute; cursor: pointer; inset: 0; background: #475569; transition: .2s; border-radius: 24px; }
    .slider:before { position: absolute; content: ""; height: 18px; width: 18px; left: 3px; bottom: 3px; background: white; transition: .2s; border-radius: 50%; }
    input:checked + .slider { background: var(--ok); }
    input:checked + .slider:before { transform: translateX(20px); }
    .section-title { font-size: 14px; font-weight: 700; margin: 18px 0 10px; display: flex; justify-content: space-between; align-items: center; }
    table { width: 100%; border-collapse: collapse; background: var(--card); border-radius: 10px; overflow: hidden; border: 1px solid var(--border); }
    th, td { text-align: left; padding: 10px 12px; border-bottom: 1px solid var(--border); font-size: 13px; }
    th { color: var(--muted); font-weight: 600; background: rgba(15,23,42,.5); }
    .badge { display: inline-block; padding: 2px 8px; border-radius: 999px; font-size: 11px; font-weight: 700; }
    .badge.ok { background: rgba(34,197,94,.18); color: var(--ok); }
    .badge.direct { background: rgba(148,163,184,.18); color: #cbd5e1; }
    .badge.bad { background: rgba(239,68,68,.18); color: var(--bad); }
    .subtabs { display: flex; gap: 8px; margin-bottom: 12px; flex-wrap: wrap; }
    .subtabs button { background: var(--card); color: var(--muted); border: 1px solid var(--border); padding: 6px 12px; border-radius: 8px; cursor: pointer; font-size: 12px; font-weight: 600; }
    .subtabs button.active { border-color: var(--accent); color: var(--accent); }
    .hidden { display: none !important; }
    .toast { position: fixed; right: 20px; bottom: 20px; background: #0f172a; border: 1px solid var(--accent); color: var(--text); padding: 10px 16px; border-radius: 10px; font-size: 13px; box-shadow: 0 10px 25px rgba(0,0,0,.4); opacity: 0; transition: opacity .2s; pointer-events: none; }
    .toast.show { opacity: 1; }
    code { background: #0f172a; padding: 2px 6px; border-radius: 4px; font-size: 12px; }
    .footer-ack { margin-top: 28px; padding: 14px 18px; border-radius: 10px; background: rgba(30,41,59,.55); border: 1px solid var(--border); font-size: 12px; color: var(--muted); line-height: 1.7; }
    .footer-ack strong { color: var(--text); }
    .mirror-row { display:flex; justify-content:space-between; font-size:12px; margin:4px 0; }
    .empty-log { color:var(--muted); text-align:center; }
    .log-target { max-width:320px; overflow:hidden; text-overflow:ellipsis; white-space:nowrap; }
    .activity-log { display:grid; gap:6px; max-height:180px; overflow:auto; }
    .activity-item { display:flex; gap:8px; align-items:baseline; font-size:12px; color:var(--muted); }
    .activity-item .time { color:#64748b; min-width:58px; }
    .activity-item.ok { color:#bbf7d0; }
    .activity-item.bad { color:#fecaca; }
    .status-line { font-size:12px; color:var(--muted); margin-top:6px; }
  </style>
</head>
<body>
  <div class="topbar">
    <div class="brand">
      <span class="dot"></span>
      <h1>dev-accel 控制台</h1>
      <span id="direct-badge" class="badge direct">直连检测中...</span>
    </div>
    <div class="nav">
      <button id="nav-overview" class="active" onclick="switchView('overview')">概览</button>
      <button id="nav-nodes" onclick="switchView('nodes')">节点测速</button>
      <button id="nav-ecos" onclick="switchView('ecos')">包管理器镜像</button>
      <button id="nav-logs" onclick="switchView('logs')">日志与安全</button>
    </div>
  </div>

  <div class="wrap">
    <!-- 视图 1：概览 -->
    <div id="view-overview">
      <div id="banner-guide" class="banner guide hidden">
        <div>
          <strong>按需开启：</strong>只选择你当前需要的能力。GitHub 下载和 Git Clone 可分别开启，根证书只用于白名单内 GitHub 域名。
        </div>
        <button class="btn" onclick="enableRecommended(this)">一键开启常用能力</button>
      </div>

      <div id="banner-proxy" class="banner warn hidden">
        <div>检测到系统已开启全局代理（如 Clash/v2ray）。dev-accel 不会强行关闭你的全局代理，如遇冲突可随时在下方关闭对应开关。</div>
      </div>

      <div class="grid3">
        <div class="card">
          <div class="card-head">
            <span id="github-title" class="card-title">GitHub 下载</span>
            <label class="switch">
              <input id="sw-github" type="checkbox" onchange="toggleGithub(this.checked)" />
              <span class="slider"></span>
            </label>
          </div>
          <div id="github-description" class="card-desc">联动 WinINET 白名单 PAC 与 winget <code>wininet</code> 下载器，支持大文件流式下载与断点续传。</div>
          <div id="status-github" class="status-line">状态：检测中...</div>
          <div class="card-meta" id="meta-github">最优节点: 加载中...</div>
        </div>

        <div class="card">
          <div class="card-head">
            <span class="card-title">Git 公开仓库 Clone</span>
            <label class="switch">
              <input id="sw-git" type="checkbox" onchange="toggleGit(this.checked)" />
              <span class="slider"></span>
            </label>
          </div>
          <div class="card-desc">Git 默认直连；只有 config.json 中显式指定的公开仓库才使用社区镜像。镜像可改写 refs，请仅为接受该风险的仓库开启；凭证与 push 始终直连。</div>
          <div id="status-git" class="status-line">状态：检测中...</div>
          <div class="card-meta" id="meta-git">最优节点: 加载中...</div>
        </div>

        <div class="card">
          <div class="card-head">
            <span class="card-title">Docker 镜像网关</span>
            <span class="badge ok">免 MITM</span>
          </div>
          <div class="card-desc">本地 <code>/v2/</code> 网关已静默就绪，后台自动代持 Token 与故障切换，不擅自重启 Docker Desktop。</div>
          <div style="display:flex;justify-content:space-between;align-items:center;gap:8px;">
            <span class="card-meta" id="meta-docker">最优节点: 加载中...</span>
            <button class="btn secondary" onclick="copyDockerConfig()">复制配置</button>
          </div>
        </div>
      </div>
      <div class="card" style="margin:10px 0 16px;">
        <div class="card-head">
          <span class="card-title">GitHub 直连选路</span>
          <span id="ip-mode" class="badge direct">未启用</span>
          <button id="btn-ip-refresh" class="btn secondary" onclick="refreshIpRoute(this)">重测选路</button>
        </div>
        <div class="card-desc">直连 GitHub 时在本机候选 IP 里两段式实测（8 KiB 粗筛 + 前 4 名 128 KiB 连续传输），挑实测吞吐最快的一个并短期固定；关闭或直连正常时不参与。日志里 DIRECT 行的后缀就是这个 IP。</div>
        <table>
          <thead>
            <tr><th>域名</th><th>选路 IP</th><th>来源</th><th>建连</th><th>首包</th><th>实测吞吐</th><th>测量于</th></tr>
          </thead>
          <tbody id="ip-rows">
            <tr><td colspan="7" style="color:var(--muted);text-align:center;">选路未触发（当前走系统 DNS）</td></tr>
          </tbody>
        </table>
      </div>
      <div id="verification-result" class="status-line" style="margin:10px 0 16px;">最近验证：尚未执行</div>

      <div class="section-title">
        <span>最近请求动态（实时反馈）</span>
        <div style="display:flex;gap:8px;">
          <button class="btn" onclick="verifyAccel(this)">验证加速</button>
          <button class="btn secondary" onclick="switchView('logs')">查看全部日志</button>
        </div>
      </div>
      <table>
        <thead>
          <tr><th>时间</th><th>方法</th><th>目标路径</th><th>路由去向</th><th>状态</th></tr>
        </thead>
        <tbody id="recent-rows">
          <tr><td colspan="5" style="color:var(--muted);text-align:center;">暂无请求记录，执行 winget / git clone / docker pull 后将实时显示</td></tr>
        </tbody>
      </table>
    </div>

    <!-- 视图 2：节点测速 -->
    <div id="view-nodes" class="hidden">
      <div class="section-title">
        <div class="subtabs" id="node-subtabs">
          <button class="active" onclick="selectCap('github-release', this)">GitHub 下载</button>
          <button onclick="selectCap('github-raw', this)">GitHub Raw</button>
          <button onclick="selectCap('git-clone', this)">Git Clone</button>
          <button onclick="selectCap('docker-registry', this)">Docker Registry</button>
        </div>
        <button id="btnProbe" class="btn" onclick="triggerProbe()">立即重测</button>
      </div>
      <table>
        <thead>
          <tr><th>节点</th><th>分组</th><th>状态</th><th>延迟</th><th>下载速度</th><th>评分</th><th>备注</th></tr>
        </thead>
        <tbody id="node-rows"></tbody>
      </table>
    </div>

    <!-- 视图 3：包管理器镜像加速（支持一键开关 + 安全回滚） -->
    <div id="view-ecos" class="hidden">
      <div class="section-title">
        <span>包管理器与工具生态加速（一键开关 · 退出自动还原）</span>
        <button class="btn" onclick="triggerProbe()">重新测速</button>
      </div>
      <div class="grid3" id="eco-cards"></div>
    </div>

    <!-- 视图 4：日志与安全 -->
    <div id="view-logs" class="hidden">
      <div class="card" style="margin-bottom:16px;">
        <div class="card-head">
          <span class="card-title">安全与证书管理</span>
          <span id="ca-badge" class="badge direct">检测中...</span>
        </div>
        <div class="card-desc">本地 Root CA 仅用于签发白名单内 5 个 GitHub 域名（通过 X.509 Name Constraints 密码学锁死），且 Root 私钥不落盘。</div>
        <div style="display:flex;gap:10px;flex-wrap:wrap;">
          <button class="btn" onclick="apiAction('/api/ca/install', '已安装受限根证书')">安装受限根证书</button>
          <button class="btn secondary" onclick="apiAction('/api/env/restore', '已安全还原所有系统接管配置')">还原所有系统配置</button>
          <button class="btn danger" onclick="apiAction('/api/ca/uninstall', '已卸载根证书并还原配置')">卸载根证书并清理</button>
        </div>
      </div>

      <div class="card" style="margin-bottom:16px;">
        <div class="card-head">
          <span class="card-title">开机静默自启 & 自定义节点</span>
          <label class="switch">
            <input id="sw-autostart" type="checkbox" onchange="toggleAutostart(this.checked)" />
            <span class="slider"></span>
          </label>
        </div>
        <div class="card-desc">开启后随用户登录静默常驻菜单栏/托盘（不弹浏览器），并自动恢复上次勾选的加速项。如需追加自建或新发现的加速源，可编辑下方自定义节点文件。</div>
        <div style="font-size:12px;color:var(--muted);">自定义节点文件：<code id="diag-mirrors">-</code></div>
        <div id="platform-hint" class="status-line"></div>
      </div>

      <div class="card" style="margin-bottom:16px;">
        <div class="card-head">
          <span class="card-title">系统接管体检状态（实时读取本机真实配置）</span>
        </div>
        <div style="display:grid;grid-template-columns:repeat(auto-fit,minmax(260px,1fr));gap:8px;font-size:12px;color:var(--muted);">
          <div>winget 下载器：<code id="diag-winget">-</code></div>
          <div>系统 PAC：<code id="diag-pac">-</code></div>
          <div>Git 代理：<code id="diag-git">-</code></div>
          <div>运行日志：<code id="diag-log">-</code></div>
          <div>GitHub 选路：<code id="diag-ip-route">未启用</code></div>
        </div>
      </div>

      <div class="card" style="margin-bottom:16px;">
        <div class="card-head">
          <span class="card-title">配置恢复中心</span>
          <span id="recovery-badge" class="badge direct">无接管项</span>
        </div>
        <div id="recovery-detail" class="card-desc">当前没有待恢复的系统或工具配置。</div>
      </div>

      <div class="card" style="margin-bottom:16px;">
        <div class="card-head"><span class="card-title">运行日志</span><span class="badge direct">本次运行</span></div>
        <div id="activity-log" class="activity-log"><div class="empty-log">暂无操作记录</div></div>
      </div>

      <div class="section-title">
        <span>完整转发日志（最近 60 条）</span>
        <div class="subtabs" id="log-filters" style="margin-bottom:0;">
          <button class="active" onclick="setLogFilter('all', this)">全部</button>
          <button onclick="setLogFilter('accel', this)">已加速</button>
          <button onclick="setLogFilter('direct', this)">强制直连</button>
          <button onclick="setLogFilter('err', this)">失败</button>
        </div>
      </div>
      <table>
        <thead>
          <tr><th>时间</th><th>方法</th><th>目标路径</th><th>路由去向</th><th>状态</th><th>说明</th></tr>
        </thead>
        <tbody id="all-log-rows"></tbody>
      </table>
    </div>

    <footer class="footer-ack">
      <div><strong>致谢与说明：</strong><code>dev-accel</code> 本身不提供中转服务器，所有加速能力均基于社区公益加速站与国内高校/云厂商公开镜像源的本机测速调度与容灾优选。</div>
      <div>衷心感谢 <strong>gh-proxy / ghfast / dpik / geekertao / chjina</strong> 等 GitHub 公益加速站，<strong>DaoCloud / 1ms / 1Panel / 轩辕 / dockerproxy</strong> 等 Docker 公共镜像服务，以及 <strong>清华 TUNA / 中科大 USTC / 阿里云 / 腾讯云 / 华为云 / npmmirror / hf-mirror / goproxy.cn / rsproxy</strong> 等开源镜像站维护者的无私付出。请合理使用公共资源，切勿用于恶意刷流。</div>
    </footer>
  </div>

  <div id="toast" class="toast"></div>

  <template id="eco-card">
    <div class="card">
      <div class="card-head"><div>
        <span class="card-title"></span> <span class="best badge" style="margin-left:6px;"></span>
      </div><label class="switch"><input type="checkbox"><span class="slider"></span></label></div>
      <div class="card-desc"></div><div class="mirrors" style="margin-bottom:12px;"></div>
      <button class="btn secondary" style="width:100%;"></button>
    </div>
  </template>
  <script>
    const TOKEN = new URLSearchParams(location.search).get('token') || '';
    let stateData = null;
    let activeCap = 'github-release';
    let logFilter = 'all';
    let statusLoading = false;
    let statusGeneration = 0;
    let lastStatusError = '';
    const pendingActions = new Set();
    const pendingDesired = new Map();
    const activityLog = [];

    function setLogFilter(f, btn) {
      logFilter = f;
      document.querySelectorAll('#log-filters button').forEach(b => b.classList.remove('active'));
      if (btn) btn.classList.add('active');
      renderLogs();
    }

    async function verifyAccel(btn) {
      btn.disabled = true;
      btn.textContent = '验证中...';
      try {
        const result = await runAction('verify', () => apiPost('/api/verify'));
        const latest = stateData?.traffic?.[0];
        toast('验证成功！已在下方实时动态中记录本次转发');
        if (result.verification) {
          document.getElementById('verification-result').textContent =
            `最近验证：${result.verification.via} · HTTP ${result.verification.status} · 内容校验通过`;
        } else if (latest) {
          document.getElementById('verification-result').textContent =
            `最近验证：${latest.via} · HTTP ${latest.status} · ${latest.note}`;
        }
      } catch (e) {
        toast('验证失败: ' + e.message);
      } finally {
        btn.disabled = false;
        btn.textContent = '验证加速';
      }
    }

    function toast(msg) {
      const el = document.getElementById('toast');
      el.textContent = msg;
      el.classList.add('show');
      setTimeout(() => el.classList.remove('show'), 2600);
    }

    function fmtActivityTime(ts) {
      return new Date(ts).toTimeString().slice(0, 8);
    }

    function logActivity(message, kind = '') {
      activityLog.unshift({ ts: Date.now(), message, kind });
      activityLog.splice(12);
      const el = document.getElementById('activity-log');
      el.replaceChildren(...activityLog.map(item => {
        const row = document.createElement('div');
        row.className = 'activity-item ' + item.kind;
        const time = document.createElement('span');
        time.className = 'time';
        time.textContent = fmtActivityTime(item.ts);
        const text = document.createElement('span');
        text.textContent = item.message;
        row.append(time, text);
        return row;
      }));
    }

    function syncPendingControls() {
      const controls = {
        github: document.getElementById('sw-github'),
        git: document.getElementById('sw-git'),
        autostart: document.getElementById('sw-autostart'),
        probe: document.getElementById('btnProbe'),
      };
      for (const [key, control] of Object.entries(controls)) {
        const platform = stateData?.env?.platform || {};
        const unsupported = key === 'github' ? platform.system_proxy === false
          : key === 'autostart' ? platform.autostart === false : false;
        if (control) {
          control.disabled = unsupported || pendingActions.has(key) || !!lastStatusError;
          if (!pendingActions.has(key) && stateData && control.type === 'checkbox') {
            const env = stateData.env || {};
            control.checked = key === 'github' ? !!env.github_accel_enabled
              : key === 'git' ? !!env.git_accel_enabled : !!env.autostart_enabled;
          }
        }
      }
    }

    async function runAction(key, action) {
      // Invalidate any polling snapshot started before this mutation.
      statusGeneration++;
      statusLoading = false;
      pendingActions.add(key);
      syncPendingControls();
      logActivity(`${key} 操作进行中`);
      try {
        const result = await action();
        logActivity(`${key} 操作完成`, 'ok');
        return result;
      } catch (error) {
        logActivity(`${key} 操作失败：${error.message}`, 'bad');
        throw error;
      } finally {
        await loadStatus(true);
        pendingActions.delete(key);
        pendingDesired.delete(key);
        syncPendingControls();
        renderEcos();
      }
    }

    function switchView(name) {
      ['overview', 'nodes', 'ecos', 'logs'].forEach(v => {
        document.getElementById('view-' + v).classList.toggle('hidden', v !== name);
        document.getElementById('nav-' + v).classList.toggle('active', v === name);
      });
    }

    async function copyText(txt, label) {
      try {
        if (!navigator.clipboard) throw new Error('浏览器未提供剪贴板权限');
        await navigator.clipboard.writeText(txt);
        toast('已复制: ' + label);
      } catch (error) {
        toast('复制失败：' + error.message);
      }
    }

    async function toggleEco(id, title, enabled) {
      pendingDesired.set('eco:' + id, enabled);
      try {
        await runAction('eco:' + id, () => apiPost('/api/env/eco', { id, enabled }));
        const needNewTerm = ['hf', 'rustup', 'pypi', 'cargo'].includes(id);
        const suffix = (enabled && needNewTerm) ? '（' + (stateData?.env?.platform?.env_hint || '需新开终端生效') + '）' : '';
        toast((enabled ? '已开启 ' : '已还原 ') + title + ' 镜像加速' + suffix);
      } catch (e) {
        toast('切换失败: ' + e.message);
      }
    }

    function renderEcos() {
      const el = document.getElementById('eco-cards');
      const list = stateData?.ecosystems || [];
      const enabledMap = stateData?.env?.eco_enabled || {};
      el.replaceChildren(...list.map(eco => {
        const card = document.getElementById('eco-card').content.cloneNode(true);
        const best = eco.best;
        card.querySelector('.card-title').textContent = eco.title;
        const badge = card.querySelector('.best');
        badge.classList.add(best ? 'ok' : 'direct');
        badge.textContent = best ? `${best.name} ${best.latency_ms}ms` : '测速中';
        card.querySelector('.card-desc').textContent = eco.note;
        const toggle = card.querySelector('input');
        if (eco.supports_toggle) {
          toggle.checked = pendingDesired.has('eco:' + eco.id)
            ? pendingDesired.get('eco:' + eco.id)
            : !!enabledMap[eco.id];
          toggle.disabled = pendingActions.has('eco:' + eco.id) || (!best && !toggle.checked);
          toggle.addEventListener('change', () => toggleEco(eco.id, eco.title, toggle.checked));
        } else {
          toggle.closest('label').replaceWith(makeBadge('手动粘贴', 'direct'));
        }
        const mirrors = card.querySelector('.mirrors');
        for (const mirror of eco.mirrors) {
          const row = document.createElement('div');
          row.className = 'mirror-row';
          row.style.color = mirror.ok ? '#cbd5e1' : '#64748b';
          const latency = document.createElement('span');
          latency.textContent = mirror.ok ? `${mirror.latency_ms} ms` : (mirror.latency_ms ? '不可用' : '测速中...');
          row.append(mirror.name, latency);
          mirrors.append(row);
        }
        const button = card.querySelector('button');
        button.disabled = !best;
        button.textContent = best ? `${eco.apply_label || '复制命令'}（${best.name}）` : '等待测速完成';
        if (best) button.addEventListener('click', () => copyText(best.apply_cmd, `${eco.title} (${best.name})`));
        return card;
      }));
    }

    function selectCap(cap, btn) {
      activeCap = cap;
      document.querySelectorAll('#node-subtabs button').forEach(b => b.classList.remove('active'));
      if (btn) btn.classList.add('active');
      renderNodes();
      renderEcos();
    }

    function fmtTime(ts) {
      if (!ts) return '-';
      const d = new Date(ts * 1000);
      return d.toTimeString().slice(0, 8);
    }

    async function apiPost(path, body) {
      const res = await fetch(path, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json', 'X-Dev-Accel-Token': TOKEN },
        body: body ? JSON.stringify(body) : '{}'
      });
      const data = await res.json().catch(() => ({}));
      if (!res.ok) throw new Error(data.error || ('HTTP ' + res.status));
      return data;
    }

    async function apiAction(path, okMsg, key = path) {
      try {
        await runAction(key, () => apiPost(path));
        toast(okMsg);
      } catch (e) {
        toast('操作失败: ' + e.message);
      }
    }

    async function enableRecommended(btn) {
      btn.disabled = true;
      try {
        await runAction('recommended', () => apiPost('/api/env/recommended'));
        toast('已开启常用能力（GitHub 下载 + Git Clone）');
      } catch (e) {
        toast('开启失败: ' + e.message);
      } finally {
        btn.disabled = false;
      }
    }

    async function toggleGithub(enabled) {
      pendingDesired.set('github', enabled);
      try {
        await runAction('github', () => apiPost('/api/env/github', { enabled }));
        toast(enabled ? '已开启 GitHub 下载加速' : '已关闭 GitHub 下载加速');
      } catch (e) {
        toast('切换失败: ' + e.message);
      }
    }

    async function toggleAutostart(enabled) {
      pendingDesired.set('autostart', enabled);
      try {
        await runAction('autostart', () => apiPost('/api/env/autostart', { enabled }));
        toast(enabled ? '已开启登录静默自启' : '已取消登录自启');
      } catch (e) {
        toast('设置失败: ' + e.message);
      }
    }

    async function toggleGit(enabled) {
      pendingDesired.set('git', enabled);
      try {
        await runAction('git', () => apiPost('/api/env/git', { enabled }));
        toast(enabled ? '已开启 Git Clone 加速' : '已关闭 Git Clone 加速');
      } catch (e) {
        toast('切换失败: ' + e.message);
      }
    }

    function copyDockerConfig() {
      const mirror = stateData?.env?.docker_mirror_url || 'http://127.0.0.1:18080';
      const txt = JSON.stringify({ "registry-mirrors": [mirror] }, null, 2);
      navigator.clipboard?.writeText(txt);
      toast('已复制 daemon.json registry-mirrors 配置');
    }

    async function triggerProbe() {
      const btn = document.getElementById('btnProbe');
      btn.disabled = true;
      btn.textContent = '测速中...';
      try {
        await runAction('probe', () => apiPost('/api/probe'));
        toast('本机全生态重测完成');
      } catch (e) {
        toast('重测失败: ' + e.message);
      } finally {
        btn.disabled = false;
        btn.textContent = '立即重测';
      }
    }

    function fmtSpeed(bps) {
      if (!bps) return '-';
      if (bps >= 1024 * 1024) return (bps / (1024 * 1024)).toFixed(2) + ' MB/s';
      return (bps / 1024).toFixed(0) + ' KB/s';
    }

    function bestText(capName) {
      const cap = stateData?.capabilities?.find(c => c.capability === capName);
      const best = cap?.nodes?.find(n => n.ok);
      if (best) {
        const spd = best.throughput_bps ? ` · ${fmtSpeed(best.throughput_bps)}` : '';
        return `最优: ${best.id} (${best.latency_ms}ms${spd})`;
      }
      const allUnprobed = cap?.nodes?.length > 0 && cap.nodes.every(n => n.reason === 'unprobed');
      return allUnprobed ? '正在测速中...' : '暂无可用镜像（直连兜底）';
    }

    function makeBadge(text, kind) {
      const badge = document.createElement('span');
      badge.className = 'badge ' + kind;
      badge.textContent = text;
      return badge;
    }

    // 把失败短码翻译成可读原因，未知码原样展示。
    const REASON_LABELS = {
      'dns-fail': '域名解析失败',
      'tcp-timeout': '连接超时',
      'tcp-reset': '连接被重置',
      'tls-fail': 'TLS 握手失败',
      'first-byte-timeout': '首包超时',
      'connect-err': '连接失败',
      'request-err': '请求失败',
      'body-err': '响应读取失败',
      'rate-limited-429': '限流 429',
      unprobed: '待测速',
    };

    // 选路状态：mode/engaged 决定"现在用不用选路"，pins 决定"选到了哪个 IP"。
    // 只有 pins 时无法区分 off、auto 未启用、已启用但 pin 过期三种情况。
    const IP_MODE_LABELS = { auto: '自动', off: '已关闭', always: '始终' };

    function describeIpRoute(status) {
      const pins = status && Array.isArray(status.pins) ? status.pins : [];
      const mode = IP_MODE_LABELS[status?.mode] || status?.mode || '';
      if (!status) return '未启用（走系统 DNS）';
      if (status.mode === 'off') return '已关闭（走系统 DNS）';
      if (!status.engaged && !pins.length) return `${mode}：未触发（走系统 DNS）`;
      if (!status.engaged) {
        // 已预热但直连正常：这些 IP 只是备用，不参与实际请求
        return `${mode}：已预选 ${pins.length} 个域名（直连正常，暂不使用）`;
      }
      if (!pins.length) return `${mode}：已启用，正在优选直连 IP`;
      const detail = pins
        .map(pin => `${pin.host} → ${pin.ip}（${pin.source}，首包 ${pin.first_byte_ms} ms${pin.throughput_bps ? `，实测吞吐 ${fmtSpeed(pin.throughput_bps)}` : ''}${pin.stale ? '，已过期' : ''}）`)
        .join('；');
      const unrouted = Array.isArray(status.unrouted) ? status.unrouted : [];
      const gap = unrouted.length ? `；未选到：${unrouted.join('、')}` : '';
      return `${mode}：${detail}${gap}`;
    }

    function renderIpRoute(status) {
      const el = document.getElementById('diag-ip-route');
      if (!el) return;
      el.textContent = describeIpRoute(status);
      const pins = status && Array.isArray(status.pins) ? status.pins : [];
      el.title = pins.length
        ? pins.map(pin => `${pin.host}: 建连 ${pin.connect_ms} ms，首包 ${pin.first_byte_ms} ms，实测吞吐 ${fmtSpeed(pin.throughput_bps)}，${pin.age_secs}s 前测量`).join('\n')
        : '';
    }

    // 选路面板：mode 决定"用不用"，pins 决定"用哪个 IP"。
    // 三种空态必须能区分开，否则用户无法判断是关闭、未触发还是等待结果。
    function renderIpPanel(status) {
      const modeEl = document.getElementById('ip-mode');
      const tbody = document.getElementById('ip-rows');
      if (!modeEl || !tbody) return;
      const pins = status && Array.isArray(status.pins) ? status.pins : [];
      const unrouted = status && Array.isArray(status.unrouted) ? status.unrouted : [];
      let modeText = '未启用';
      let modeKind = 'direct';
      if (status) {
        const label = IP_MODE_LABELS[status.mode] || status.mode || '';
        if (status.mode === 'off') {
          modeText = '已关闭（走系统 DNS）';
        } else if (!status.engaged && !pins.length) {
          modeText = `${label}：未触发（走系统 DNS）`;
        } else if (!status.engaged) {
          const total = pins.length + unrouted.length;
          modeText = unrouted.length
            ? `${label}：已预选 ${pins.length}/${total} 个域名（未使用）`
            : `${label}：已预选 ${pins.length} 个域名（未使用）`;
          modeKind = 'ok';
        } else if (!pins.length) {
          modeText = `${label}：正在优选直连 IP`;
          modeKind = 'ok';
        } else {
          const total = pins.length + unrouted.length;
          modeText = unrouted.length
            ? `${label}：已选路 ${pins.length}/${total} 个域名`
            : `${label}：已选路 ${pins.length} 个域名`;
          modeKind = unrouted.length ? 'direct' : 'ok';
        }
      }
      modeEl.textContent = modeText;
      modeEl.className = 'badge ' + modeKind;

      tbody.replaceChildren();
      if (!pins.length) {
        const cell = tbody.insertRow().insertCell();
        cell.colSpan = 7;
        cell.style.color = 'var(--muted)';
        cell.style.textAlign = 'center';
        cell.textContent = status && status.engaged
          ? '已启用，正在并发优选直连 IP…（全部不可用时回落系统 DNS）'
          : '选路未触发（当前走系统 DNS，后台会预热备用 IP）';
        return;
      }
      for (const pin of pins) {
        const row = tbody.insertRow();
        row.insertCell().textContent = pin.host;
        const ipCell = row.insertCell();
        ipCell.textContent = pin.ip;
        if (pin.stale) ipCell.append(makeBadge('已过期', 'direct'));
        row.insertCell().textContent = pin.source;
        row.insertCell().textContent = pin.connect_ms + ' ms';
        row.insertCell().textContent = pin.first_byte_ms + ' ms';
        row.insertCell().textContent = pin.throughput_bps ? fmtSpeed(pin.throughput_bps) : '-';
        row.insertCell().textContent = pin.age_secs + 's 前';
      }
      // 没选出地址的域名也要占一行：否则表格只列出成功的三个，
      // 用户看不出 github.com 根本没进来。
      for (const host of unrouted) {
        const row = tbody.insertRow();
        const hostCell = row.insertCell();
        hostCell.textContent = host;
        const stateCell = row.insertCell();
        stateCell.colSpan = 6;
        stateCell.style.color = 'var(--muted)';
        stateCell.textContent = status && status.engaged
          ? '未选到可用 IP（回落系统 DNS）'
          : '尚未测出可用 IP';
      }
    }

    async function refreshIpRoute(btn) {
      if (btn) { btn.disabled = true; btn.textContent = '重测中...'; }
      try {
        const payload = await apiPost('/api/github-ip/refresh', {});
        const count = (payload.refreshed || []).length;
        if (payload.reason === 'routing-idle') {
          toast('直连正常，选路未触发；如需强制选路，切到「始终」或等一次直连失败');
        } else if (payload.reason === 'routing-disabled') {
          toast('选路已在配置中关闭，先在 config.json 打开 github_ip_routing');
        } else if (!count) {
          toast('重测未选出可用直连 IP，已回落系统 DNS');
        } else {
          toast(`已重测 ${count} 个域名`);
        }
      } catch (err) {
        toast('重测失败：' + err.message);
      } finally {
        if (btn) { btn.disabled = false; btn.textContent = '重测选路'; }
        await loadStatus(true);
      }
    }

    function describeReason(reason) {
      return reason ? (REASON_LABELS[reason] || reason) : '';
    }

    function describeDirectFailure(direct) {
      const text = direct?.reason ? describeReason(direct.reason) : '不可用';
      return direct?.status_code ? `${text} · HTTP ${direct.status_code}` : text;
    }

    function renderNodes() {
      const cap = stateData?.capabilities.find(c => c.capability === activeCap);
      const tbody = document.getElementById('node-rows');
      tbody.replaceChildren();
      if (activeCap !== 'docker-registry') {
        const direct = cap?.direct;
        const row = tbody.insertRow();
        row.insertCell().textContent = '直连';
        row.insertCell().textContent = '本机网络';
        let state;
        let stateKind;
        if (!direct) {
          state = '待测速';
          stateKind = 'direct';
        } else if (direct.ok) {
          state = direct.preferred ? '优先' : '可用';
          stateKind = direct.preferred ? 'ok' : 'direct';
        } else {
          state = '不可用';
          stateKind = 'bad';
        }
        row.insertCell().append(makeBadge(state, stateKind));
        row.insertCell().textContent = direct?.ok ? direct.latency_ms + ' ms' : '-';
        row.insertCell().textContent = direct?.ok ? fmtSpeed(direct.throughput_bps) : '-';
        row.insertCell().textContent = '-';
        const directNote = !direct
          ? '等待直连探测'
          : direct.ok
            ? (direct.preferred ? '直连优先' : '直连可用') + (direct.latency_ms ? ` · ${direct.latency_ms} ms` : '')
            : describeDirectFailure(direct);
        row.insertCell().textContent = directNote;
        if (direct && !direct.ok && direct.detail) {
          row.cells[5].title = direct.detail;
        }
      }
      for (const node of cap?.nodes || []) {
        const row = tbody.insertRow();
        row.insertCell().textContent = node.id;
        row.insertCell().textContent = node.group;
        const state = node.in_cooldown ? '冷却中' : node.ok ? '可用' : node.reason === 'unprobed' ? '待测速' : '不可用';
        row.insertCell().append(makeBadge(state, node.ok ? 'ok' : node.in_cooldown ? 'direct' : 'bad'));
        row.insertCell().textContent = node.ok ? node.latency_ms + ' ms' : '-';
        row.insertCell().textContent = node.ok ? fmtSpeed(node.throughput_bps) : '-';
        row.insertCell().textContent = node.score.toFixed(1);
        row.insertCell().textContent = node.reason ? describeReason(node.reason) : (node.ok ? '最近探测成功' : '-');
      }
    }

    function renderLogRows(tbody, records, detailed) {
      tbody.replaceChildren();
      if (!records.length) {
        const cell = tbody.insertRow().insertCell();
        cell.colSpan = detailed ? 6 : 5;
        cell.className = 'empty-log';
        cell.textContent = detailed ? '当前筛选条件下暂无日志' : '暂无请求记录，可点击「验证加速」生成记录';
      }
      for (const record of records) {
        const row = tbody.insertRow();
        row.insertCell().textContent = fmtTime(record.ts_secs);
        row.insertCell().textContent = record.method;
        const target = row.insertCell();
        target.className = 'log-target';
        target.textContent = record.target;
        const viaCell = row.insertCell();
        viaCell.append(makeBadge(record.via, record.accelerated ? 'ok' : 'direct'));
        if (record.ip) {
          // 直连命中选路 IP 时把地址贴在 badge 后面：
          // 只有「DIRECT」看不出实际连的是哪个地址，也无法判断选路是否真的生效。
          const ipSpan = document.createElement('code');
          ipSpan.style.marginLeft = '6px';
          ipSpan.style.fontSize = '11px';
          ipSpan.textContent = record.ip;
          viaCell.append(ipSpan);
        }
        row.insertCell().textContent = record.status;
        if (detailed) row.insertCell().textContent = record.note;
      }
    }

    function renderLogs() {
      const logs = stateData?.traffic || [];
      renderLogRows(document.getElementById('recent-rows'), logs.slice(0, 6), false);
      const filtered = logs.filter(r => {
        if (logFilter === 'accel') return r.accelerated;
        if (logFilter === 'direct') return !r.accelerated;
        if (logFilter === 'err') return r.status >= 400;
        return true;
      });
      renderLogRows(document.getElementById('all-log-rows'), filtered, true);
    }

    async function loadStatus(force = false) {
      if (statusLoading && !force) return;
      statusLoading = true;
      const generation = ++statusGeneration;
      try {
      const res = await fetch('/api/status', { headers: { 'X-Dev-Accel-Token': TOKEN } });
      if (!res.ok) throw new Error(res.status === 403
        ? '控制台认证已失效，请运行 dev-accel open 重新打开'
        : `状态请求返回 HTTP ${res.status}`);
      const snapshot = await res.json();
      if (generation !== statusGeneration) return;
      stateData = snapshot;
      lastStatusError = '';
      const env = stateData.env || {};
      const platform = env.platform || {};
      document.getElementById('github-title').textContent = platform.winget ? 'GitHub 下载 & winget' : 'GitHub 下载';
      document.getElementById('github-description').textContent = platform.os === 'macos'
        ? '使用系统 PAC 和用户 Keychain。更改网络设置可能出现 macOS 授权提示；私密请求仍由网关直连。'
        : '使用白名单 PAC 加速公开下载；Windows 同时配置 winget 下载器。';
      document.getElementById('sw-github').disabled = platform.system_proxy === false || pendingActions.has('github');
      document.getElementById('sw-autostart').disabled = platform.autostart === false || pendingActions.has('autostart');
      document.getElementById('diag-winget').parentElement.hidden = platform.winget === false;


      renderIpRoute(stateData.github_ip);
      renderIpPanel(stateData.github_ip);
      const directBadge = document.getElementById('direct-badge');
      const direct = (stateData.direct_capabilities || []).join('、');
      directBadge.textContent = direct ? `直连优先 · ${direct}` : '镜像优先';
      directBadge.className = 'badge ' + (direct ? 'ok' : 'direct');

      document.getElementById('banner-guide').classList.toggle('hidden', !!env.ca_installed && (env.github_accel_enabled || env.git_accel_enabled));
      document.getElementById('banner-proxy').classList.toggle('hidden', !env.global_proxy_enabled);
      if (!pendingActions.has('github')) document.getElementById('sw-github').checked =
        pendingDesired.has('github') ? pendingDesired.get('github') : !!env.github_accel_enabled;
      if (!pendingActions.has('git')) document.getElementById('sw-git').checked =
        pendingDesired.has('git') ? pendingDesired.get('git') : !!env.git_accel_enabled;
      if (!pendingActions.has('autostart')) document.getElementById('sw-autostart').checked =
        pendingDesired.has('autostart') ? pendingDesired.get('autostart') : !!env.autostart_enabled;

      const caBadge = document.getElementById('ca-badge');
      caBadge.textContent = env.ca_installed ? '根证书已信任' : '未安装根证书';
      caBadge.className = 'badge ' + (env.ca_installed ? 'ok' : 'bad');

      document.getElementById('diag-winget').textContent = env.winget_downloader || '-';
      document.getElementById('diag-pac').textContent = env.pac_url
        ? env.pac_url + (env.pac_replaced ? '（已临时替换你原有的 PAC）' : '')
        : '-';
      document.getElementById('diag-git').textContent = env.git_proxy || '-';
      document.getElementById('diag-log').textContent = env.log_path || '-';
      document.getElementById('diag-mirrors').textContent = env.mirrors_path || '-';
      document.getElementById('status-github').textContent = `状态：${
        !env.github_accel_enabled ? '未开启' :
        !env.ca_installed ? '已配置，等待根证书信任' :
        platform.system_proxy === false ? '当前平台不支持系统 PAC' : '已配置，可执行验证'
      }`;
      document.getElementById('status-git').textContent = `状态：${
        !env.git_accel_enabled ? '未开启' :
        !env.ca_installed ? '已配置，等待根证书信任' :
        env.git_proxy && env.git_proxy !== '未设置' ? '已配置，可执行公开仓库验证' : '已开启，等待配置读取'
      }`;
      const hint = [];
      if (platform.os === 'linux' && !platform.ca_install) hint.push('未检测到 p11-kit trust');
      if (platform.os === 'linux' && !platform.system_proxy) hint.push('当前桌面没有 GNOME PAC 接口，可手动使用 /pac');
      if (platform.os === 'macos' && !platform.ca_install) hint.push('请在已登录桌面会话中授权证书安装');
      if (platform.env_hint) hint.push(platform.env_hint);
      document.getElementById('platform-hint').textContent = hint.join('；');
      const takeoverKeys = env.takeover_keys || [];
      document.getElementById('recovery-badge').textContent = takeoverKeys.length ? `${takeoverKeys.length} 项接管` : '无接管项';
      document.getElementById('recovery-badge').className = 'badge ' + (takeoverKeys.length ? 'ok' : 'direct');
      document.getElementById('recovery-detail').textContent = takeoverKeys.length
        ? `退出或异常恢复时将处理：${takeoverKeys.join('、')}`
        : '当前没有待恢复的系统或工具配置。';

      document.getElementById('meta-github').textContent = bestText('github-release');
      document.getElementById('meta-git').textContent = bestText('git-clone');
      document.getElementById('meta-docker').textContent = bestText('docker-registry');

      renderNodes();
      renderEcos();
      renderLogs();
      syncPendingControls();
      } catch (error) {
        if (generation === statusGeneration && lastStatusError !== error.message) {
          lastStatusError = error.message;
          logActivity('状态刷新失败：' + error.message, 'bad');
          syncPendingControls();
        }
      } finally {
        if (generation === statusGeneration) statusLoading = false;
      }
    }

    loadStatus();
    setInterval(loadStatus, 2000);
  </script>
</body>
</html>
"#;

#[cfg(test)]
#[path = "web_tests.rs"]
mod tests;
