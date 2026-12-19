# dev-accel 架构与方案设计（草案）

本文档用于新项目启动前的目标对齐、架构设计与调研清单整理，不绑定最终代码细节。

---

## 1. 总体架构

采用 **“统一调度内核 + 分生态接入层 + 安全接管层”** 的三层结构：

```text
+-------------------------------------------------------------------+
|                        统一调度内核 (Core)                         |
|  - 候选池管理（远程清单刷新 / 本地缓存 / 内置兜底 / 去重）            |
|  - 能力分类（GitHub 下载 / Git Clone / Docker Registry / ...）      |
|  - 本机探活、测速评分、加权优选、故障冷却与自动补位                  |
|  - 直连测速与直连优先策略                                          |
+-------------------------------------------------------------------+
         │                        │                        │
         ▼                        ▼                        ▼
+------------------+    +--------------------+    +-----------------+
| GitHub / winget  |    |   Git Clone 接入   |    |  Docker 接入    |
|  PAC + 白名单    |    |  本地代理 / 配置   |    | 本地 HTTP       |
|  TLS MITM 改写   |    |  (无 Auth 才加速)  |    | Registry 网关   |
+------------------+    +--------------------+    +-----------------+
         │                        │                        │
         └────────────────────────┴────────────────────────┘
                                  ▼
+-------------------------------------------------------------------+
|                   环境接管与恢复层 (Env & Watchdog)                |
|  - 多实例锁 + 状态快照 (state.json) + 独立看门狗进程                |
|  - 仅在配置仍等于本程序写入值时还原，避免覆盖用户手工修改            |
+-------------------------------------------------------------------+
```

---

## 2. 分生态接入方案

### 2.1 GitHub 下载与 `winget`（沿用 `winget-accel` 成熟方案）

- **接入方式**：本地 HTTPS 代理 + 动态 PAC（`http://127.0.0.1:<port>/pac`）+ `winget` 切换 `wininet`。
- **证书策略**：两级本地 CA（根证书 + 带 `Name Constraints` 的中间 CA），仅允许签发白名单域名（`github.com`、`objects.githubusercontent.com`、`codeload.github.com`、`release-assets.githubusercontent.com`）。
- **路径分流**：仅对明确的公开下载和 Git 读取协议进行分流，带签名查询参数的请求走直连，普通页面原样转发。

### 2.2 Git 公开仓库 `clone` / `fetch`（主推方案 A）

经本机实测（详见 [docs/research.md](research.md)），Git for Windows 默认启用 `http.sslbackend = schannel`（信任 Windows 系统证书存储），且用户常配置 `gh auth git-credential` 等凭证助手。因此**主推方案 A（复用本地代理）**：

- **方案 A：复用本地代理（支持流式 POST，主推）**
  - 放开 `POST /<owner>/<repo>.git/git-upload-pack` 的流式请求体转发。
  - **硬性安全规则**：检测到 `Authorization` / `Cookie` 头，或请求为 `git-receive-pack`（push）时，**强制直连**，绝不经过公共加速站。
  - 候选池单独标记支持 `git-upload-pack` 的加速站（实测存在仅支持下载、甚至能过 `GET info/refs` 但 `POST git-upload-pack` 失败的节点，需结合运行期失败降级）。
  - 客户端侧仅写入精准范围的 `http.https://github.com.proxy`，不修改用户 `credential.helper`，对私有仓库和 SSH 零干扰。

- **方案 B：动态管理 Git `url.<mirror>.insteadOf`（备选/免 MITM）**
  - 不拦截 TLS，直接将本地 HTTP 反向代理地址或优选后的加速站前缀写入 Git 配置；作为后续不愿安装本地 CA 用户的可选降级模式。

### 2.3 Docker 镜像拉取（免 MITM）

- **接入方式**：在本地启动一个轻量 **HTTP Registry v2 反向代理**（例如 `http://127.0.0.1:5000`），将 `registry-mirrors` 指向该本地地址。
- **工作流与协议细节（已实测验证）**：
  1. 本地网关对本机 Docker Daemon 统一暴露免认证接口（`/v2/` 直接返回 `200 OK`），并在后台按上游节点独立维护 Bearer Token 缓存（兼容 `401` 自有 realm 与 `200` 免 Token 两类镜像源），实现上游无缝故障切换。
  2. 转发请求与后台探活必须透传/携带标准 Docker `User-Agent`（部分镜像源对非 Docker UA 直接返回 `403`）。
  3. 转发 `/blobs/` 请求遇到上游 `302`/`307` 重定向到对象存储预签名 URL 时，必须**显式剥离 `Authorization` 头**（或直接将 `302` 透传给 Docker Daemon），避免对象存储返回 `403`。
  4. 镜像层 digest 仍由 Docker 引擎自行校验。
- **优势**：
  - 完全不需要 MITM 和根证书注入；
  - 无需频繁重启 Docker Daemon 即可在后台动态切换上游加速站。
- **需注意的 Windows 特殊点**：Docker Desktop 运行在 WSL2 中，需在安装有 Docker Desktop 的环境中验证从 WSL2 访问宿主机本地端口的连通性（`host.docker.internal` vs 宿主机监听绑定策略）以及 `daemon.json` 的安全读写方式。

### 2.4 其他开发者生态（轻量扩展边界）

为了避免项目偏离为大而全的静态换源脚本合集，对本身具备稳定官方镜像协议的生态明确如下边界：

- **纯环境变量型（可作为内置轻量开关）**：如 `HF_ENDPOINT`（Hugging Face）、`RUSTUP_DIST_SERVER` / `RUSTUP_UPDATE_ROOT`、`GOPROXY`、`ELECTRON_MIRROR`、`PLAYWRIGHT_DOWNLOAD_HOST`、`UV_INDEX_URL` 等。通过 Windows `HKCU\Environment` 安全读写并支持一键还原，零解析风险。
- **重配置文件型（不做自动改写）**：如 Maven `settings.xml`、Gradle、`npmrc`、`cargo/config.toml`、`pip.ini` 等，仅可在 Web 面板提供本机测速结果与一键复制配置建议，不直接修改用户配置文件。

---

## 3. 界面与交互设计（系统托盘 + 内置 Web 面板）

为兼顾普通用户的开箱即用体验与 Rust 单文件、低依赖的工程优势，一期采用 **“Windows 系统托盘 + 内置 Web 面板”**，并与核心调度内核通过本地 HTTP API 解耦：

- **系统托盘（常驻后台）**
  - 使用 `tray-icon` 或 Win32 API 提供右下角托盘图标，不占用控制台黑框。
  - 右键菜单：显示当前状态（测速中 / 运行中）、各生态快捷开关（GitHub / Git / Docker）、打开管理面板、运行体检、安全退出并还原系统配置。
- **内置 Web 面板**
  - 复用本地已监听的 Hyper HTTP 服务（`127.0.0.1:<port>/ui`），前端静态资源直接通过 `include_str!` 编译进单个 exe，不引入 Electron 或 WebView2 依赖。
  - 面板功能：各生态运行状态卡片、候选加速站实时延迟/评分列表、直连探测结果、实时日志流与配置切换。
  - **本地接口安全**：控制类 API（如切换开关、修改配置）仅监听 `127.0.0.1`，并校验启动时生成的随机 Token 与 `Host`/`Origin` 头，防止本地 CSRF。
- **CLI 兼容与演进**
  - 保留纯命令行模式（如 `--no-ui`、`--doctor`、`--no-env`），便于自动化测试和终端用户使用。
  - 由于 UI 与内核完全通过本地 API 通信，后续如需独立桌面窗口，可直接外包一层 Tauri 壳而无需重写后端。

---

## 4. 安全边界

1. **绝不做全局代理**：不修改系统全局 `ProxyServer`，不接管白名单以外的任意网站。
2. **绝不代理敏感凭证**：任何带 `Authorization`、`Cookie`、私密 Token 的请求不得发送给第三方公共加速站。
3. **严格依赖客户端校验**：只加速客户端自带强哈希校验的公开只读资产。
4. **最小监听面**：默认仅监听本机回环地址（如 `127.0.0.1`），若因 WSL2/Docker 需要扩大监听范围，必须有明确的访问控制与说明。

---

## 4.1 关键机制结论（实测确认，避免误判）

### PAC 无法按路径分流 HTTPS（已实机验证）

2026-11-29 用系统 PAC + Edge 实机验证：PAC 中针对 `url.indexOf("/archive/")` 的分支**从未命中**，所有请求均落到通用分支。

- **原因**：HTTPS 请求在 PAC 求值时只提供 `https://<host>/`，路径为空（隐私/TLS 语义限制），因此 `FindProxyForURL` 拿到的是**域名级**信息。
- **结论**：**「是否经过网关」的决策粒度只能是域名，不能是路径**。任何“只代理 `/releases/download/` 而放行网页”的方案在本机 PAC 下不可行。

### `RouteDecision::Direct` 的准确语义

- 由于白名单域名已在 `CONNECT host:443` 阶段被代理，TLS 必然在网关终止，**物理上无法退回浏览器直连**。
- 因此 `Direct` 表示「**网关自身直连上游**，不经过第三方公共加速站」，而不是「绕过网关」。
- 这是 HTTPS + PAC + CONNECT 的机制约束，非实现缺陷。

### 由此产生的两个备选演进方向（当前**未采用**）

| 方案 | 做法 | 代价 |
| :--- | :--- | :--- |
| 域名级瘦身 | 将 `github.com` 移出 PAC，仅保留 `objects.githubusercontent.com` / `codeload.github.com` / `release-assets.githubusercontent.com` / `raw.githubusercontent.com` | 网页与 API 完全直连零 MITM；但 `github.com/.../releases/download/` 首次 302 会直连，Git clone 无法走 PAC，需改用 `insteadOf` |
| Git 独立端口 | Git 加速改用 `url.<mirror>.insteadOf` + 独立本地转发端口，与 PAC 解耦 | 私有仓库彻底零接触；但需额外接管 Git 配置并处理 401/404 回退 |

**当前决策（v0.1）**：保持 `github.com` 整域走网关、由 MITM 层做「直连/加速」判断，专注把该路径下的正确性做扎实（见下条）。

### 转发必须完整保留上游响应头语义

必须透传 `Content-Encoding` 与 `Cache-Control`。否则上游返回的 gzip 字节会因缺少压缩声明而被浏览器当作明文 HTML 渲染，导致**整页乱码**（已修复并加回归测试 `e2e_forward_preserves_content_encoding`）。同理需保留 `Content-Range` / `Accept-Ranges`（断点续传）与 `Content-Disposition`（下载文件名）。

---

## 5. 建议的分阶段路线图

- **Phase 1：统一调度内核搭建**
  - 初始化 Rust 工程骨架，定义候选池数据结构（按能力标签分类：`github-release`、`github-raw`、`git-clone`、`docker-registry`）。
  - 实现防假阳性内容探活、吞吐/延迟综合评分、加权优选、故障冷却与直连优先策略。
- **Phase 2：MVP 实现（GitHub 下载 + Git Clone）**
  - 复用 `winget-accel` 的 Rust + Tokio + Hyper 技术栈与两级 `Name Constraints` 本地 CA。
  - 补齐 `git-upload-pack` 流式 POST 转发、敏感凭证强制直连保护，以及 `http.https://github.com.proxy` 安全接管与看门狗恢复。
- **Phase 3：Docker 本地 Registry 网关**
  - 实现 `/v2/` 反向代理、后台统一 Token 代持、标准 Docker UA 透传、`302` 剥离 `Authorization` 与多上游故障切换。
  - 在装有 Docker Desktop (WSL2) 的环境中完成网络连通性与 `daemon.json` 接管联调。
- **Phase 4：系统托盘、内置 Web 面板与轻量扩展**
  - 暴露本地控制/状态 API，完成系统托盘菜单、Web 面板（状态/节点测速/实时日志）、体检工具（`--doctor`）。
  - 按需附加纯环境变量型轻量开关（如 `HF_ENDPOINT`、`RUSTUP_*`、`GOPROXY`、`ELECTRON_MIRROR`）及包管理器测速建议。

---

## 6. 调研结论与剩余待确认项

详细实测数据见 [docs/research.md](research.md)。

- [x] **Git 接入选型**：确认主推方案 A（`http.https://github.com.proxy` + `schannel` + 凭证直连保护）。
- [x] **Docker Registry v2 协议细节**：已实测确认统一代持上游 Bearer Token、保持标准 Docker UA、`302` 剥离 `Authorization` 头三条关键规则。
- [x] **探活防假阳性与能力细分**：已确认不能仅判 `HTTP 200`，必须校验内容特征/最小字节数，并按 `github-release` / `github-raw` / `git-clone` / `docker-registry` 分别打标与评分。
- [ ] **Docker WSL2 网络**：待在装有 Docker Desktop 的环境中实测 `127.0.0.1` vs `host.docker.internal` 及 `insecure-registries` 需求。
- [ ] **远程候选池托管与更新机制**：设计远程 JSON 清单格式与自举刷新方式（通过自身可用加速源拉取）。

### GitHub 直连选路（SNI 选路，已实现）

FastGithub 的思路值得借鉴的部分只有一个观察：**解析被污染时，问题不是「域名不可达」，而是「拿到一组连不上或连错的 IP」**。其余协议层混淆手法（域名前置、ECH、DoH 全接管系统解析）都与本项目「可回滚、不越权」的边界冲突，因此不采用。

**实现位置**：`src/core/github_ip.rs`（选路决策）、`src/core/github_ip_live.rs`（DNS/DoH 采集与 TCP+TLS 实测）、`src/core/network.rs`（`RouteDns`）、`src/gateway/server.rs`（失效重试）。

决策逻辑与 I/O 分开存放是有意的：前者是可测的（合并、打分、预算、单飞、状态），后者必须有真实网络才能跑。混在一个文件里，要么让覆盖率被 I/O 拖到 60% 以下从而不敢进门禁，要么为了数字写无意义的断言。拆开之后 `github_ip.rs` 纳入 `check-coverage.py` 的 `CRITICAL`（行覆盖 98%），`github_ip_live.rs` 登记在 `EXEMPT_IO`——豁免但继续跟踪趋势，且文件缺失会直接让门禁报错。

#### 分层与数据流

```
reqwest Client
  └─ PublicDns        ← 「任一地址非公网即拒绝」的既有校验，保持不变
       └─ RouteDns    ← 本方案新增：命中 pin 就返回固定 IP
            ├─ IpRouter::pin(host)   → 有 pin
            └─ SystemDns             → 无 pin（回落）
```

`RouteDns` 只替换 `PublicDns` 的 `inner`，**不是**另起一套客户端，所以：

- 非白名单域名在 `IpRouter::pin` 首行就被挡掉，任意域名都不会被指向自选 IP；
- 选路结果同样要过外层 `public_ip` 校验，私网/保留地址不可能被 pin 住；
- 命中可信出口代理的请求由代理自己解析，完全绕过选路（企业网语义不变）。

#### 候选与实测

| 来源 | 作用 | 备注 |
| :--- | :--- | :--- |
| 系统 DNS | 正常情况够用 | 被污染时由实测淘汰 |
| DoH（1.1.1.1 / AliDNS / DNSPod / Google） | 解析被污染时的旁路 | JSON 格式，1.2s 超时，**8 路并发**（4 家 × A/AAAA），任一可用即合并；A 与 AAAA 都查（部分本地解析器会吞掉 AAAA，而 IPv6 往往是唯一通路）。多家并存是必要的：不同解析商给出的边缘 IP 完全不同，实测里某一家给出的整组地址在某个时段全灭，另一家给出的还能连 |
| 编译期种子 `SEED_IPS` | DNS 全灭时兜底 | 随版本发布更新，**不从远程清单加载 IP**，避免远端篡改解析。`github.com` 除 `140.82.x` 段外还内置了 Azure 边缘段（`20.200.245.x`、`20.207.73.x`、`4.237.x` 等）：这些地址既不在系统 DNS 结果里、也不在 DoH 结果里，而真机上有整段时间只有它们连通 |

所有候选一律实测，不存在「信任某来源」的捷径：

1. `TcpStream::connect((ip, 443))` 记 `connect_ms`；
2. 用固定 DNS 的临时 client 发 `GET /` 并带 `Range`（粗筛 `bytes=0-8191`，入围的再 `bytes=0-131071`），记 `first_byte_ms`（含 TLS 握手与服务端首字节）；
3. **状态码参与判定**（`status_is_usable`）：`github.com` / `codeload.github.com` 的根路径必然给 2xx/3xx，回 4xx 说明对面不是它；静态资源域名（raw / objects / release-assets）对根路径本来就回 400，只挡 5xx。真机上曾有一个秒回 400 的地址被旧逻辑当成可用 IP 钉住，页面直接 502；
4. 两段式实测：粗筛阶段所有候选并行，只读 8 KiB 判「连得上、首包来了、对面是它」；粗筛里首包/建连最快的前 4 名（`MEASURE_SHORTLIST`）再做一轮连续传输实测（`MEASURE_DEEP_LIMIT` 128 KiB、`MIN_THROUGHPUT_SAMPLE` 64 KiB），得到可信吞吐；
5. 排序以**连续吞吐**为第一关键字（未知吞吐排在已知之后，说明它连 64 KiB 都没拉完），吞吐相同才回到 `connect*0.3 + first_byte*0.7`。真机数据说明为什么不能只看首包：同一时刻 `github.com` 首包 4.7s 的 IP 整页 157 KiB 只有 9 KiB/s，首包 0.85s 的 32 KiB/s，而 `140.82.121.3` 首包 1.2s 能跑 50 KiB/s——只按首包挑等于专挑慢的，页面要十几秒才出来；
6. 全灭返回 `None`，调用方回落系统 DNS。

**关键点：证书仍按原域名校验。** 固定 DNS 只影响连接到哪个 IP，SNI 与证书校验仍是 `github.com` 等白名单域名，因此被投毒的 IP 无法冒充原站。这条是本方案不引入新 MITM 风险的底线。

#### 缓存、失效与模式

- TTL 10 分钟，**按域名单飞**（同一 host 同时只有一轮测量；早期版本用一把全局锁，会让 5 个白名单域名互相排队，第一个域名解析慢就把其余四个一起拖过连接超时）；
- 预算是硬约束：候选采集 `CANDIDATE_BUDGET` 1.5s、粗筛 `MEASURE_BUDGET` 4s、吞吐实测 `MEASURE_DEEP_BUDGET` 6s（只作用于入围的 4 个候选）。粗筛段与候选采集之和必须明显小于 reqwest 的 `connect_timeout`（5s，含 DNS）；换点重测的外层预算是 `REMEASURE_BUDGET` 12s，需要覆盖「粗筛 + 吞吐实测」两段。实测用绝对截止时间**逐项**判定，到点只放弃未完成的候选，已完成的结果照常参与排序；**全部候选同一时刻发出**（`MEASURE_CONCURRENCY = 24`，正常情况一轮全发）：此前只并发 4 个，且候选按 IP 排序、IPv4 在前，真机上 `github.com` 的 6 个 IPv4 种子全被墙、各挂满 2s，等它们让出槽位时 2.5s 预算已经烧完，排在后面的可用 IPv6 永远轮不到——面板因此一直没有 `github.com` 的 pin（2026-12-17 真机，已记为 `dead_candidates_in_front_must_not_starve_a_working_one`）；
- 重测失败**保留旧 pin 并标 stale**，避免抖动期直接从「固定 IP」掉到「可能被污染的解析」；
- 请求层遇 `tcp-*` / `tls-*` 失败 → `invalidate(host)` + 退避 120 ms（`DIRECT_RETRY_BACKOFF`）重试一次，仍失败才进镜像池；这类失败不计入镜像节点账（那是加速站的账）。
- **换点必须真的换 IP**：重测时把刚失败的那个 IP 排除在优选之外（`ensure_fresh_avoiding`）。旧逻辑重测很可能又挑回同一个地址（它只是那一瞬超时，其余候选更慢），于是「换 IP 重试」退化成原地重打，用户看到「已重试，未能换到其他 IP」后继续 502（2026-12-18 真机）。排除后若其余候选全都不通，仍退回包含它的结果，不为了让路而手上没有 IP。

`config.json` 的 `github_ip_routing`：

| 值 | 行为 |
| :--- | :--- |
| `auto`（默认） | 仅当直连探活出现 `dns-fail` / `tcp-timeout` / `tcp-reset` / `tls-fail` 时介入；直连本就通时完全不参与 |
| `off` | 完全关闭，回到系统 DNS |
| `always` | 始终选路（怀疑解析被污染但直连偶发可用时用） |

`/api/status` 的 `github_ip` 是 `{mode, engaged, pins, unrouted}`：`unrouted` 是已启用却没选出地址的白名单域名（面板据此把「没测」和「测了没成」分开，表格里逐行显示「未选到可用 IP（回落系统 DNS）」，徽标写成「已选路 3/5 个域名」）；`mode` 为 `auto/off/always`，`engaged` 表示当前是否真的在选路，`pins` 里每项包含 `host / ip / source / connect_ms / first_byte_ms / throughput_bps / age_secs / stale`。只有 pin 列表时无法区分「`off`」「`auto` 未触发」「已启用但 pin 过期」三种状态，所以三者一起返回；控制台相应显示为「自动：github.com → 140.82.x.x（seed，首包 87 ms，实测吞吐 256 KB/s）」或「自动：未触发（走系统 DNS）」。配置只在启动时读取，改动需重启网关。

失效路径只有一条：`send_forward` 的错误出口按「白名单 + 443」判定 `dns-fail / tcp-timeout / tcp-reset / tls-fail`，命中就 `invalidate` 并让下一次连接重测。因此网页、API、下载、镜像所有转发路径都被覆盖，而不是只有加速分支；镜像域名不命中白名单，天然不受影响。

`tcp-reset` 的判定不看阶段：`reqwest` 只在建连阶段置 `is_connect()`，建连之后被 RST 会落到 `request-err`，而这类「pin 上的 IP 已经死了」的情况必须照样换点，否则同一域名会连续 502 直到 `PIN_TTL` 到期。在此基础上 `forward_raw` 还会对幂等（GET/HEAD）且请求体可重放的直连请求重试一次：`attempt_reroute` 先 `invalidate`，再**等 `ensure_fresh` 真的量出下一个 IP**（预算 `REMEASURE_BUDGET` = 12s）才重连——只丢 pin 不重测的话，重试会立刻发出，要么又落在同一个坏地址上，要么让 `RouteDns` 在 5s 连接超时里现场采集候选。`DirectBody::Stream` 与非幂等方法不重试；换点不可用（无选路器 / `off` / 非白名单 / 非 443）时仍会重连一次，只是文案会写「未能换到其他 IP」而不是「已换 IP」。

#### 预热（避免「已启用却还在等选路」）

pin 是懒测量的：只有 `RouteDns` 处理白名单域名的解析时才会 `ensure_fresh`。这意味着一次「直连失败 → 启用选路 → 用户刷新页面」的过程中，面板会停在「已启用，等待选路结果」，而失败重试正好落在这个空窗里，表现为「已换 IP 重试」却根本没换到地址。

因此 `IpRouter::prewarm()` 在两个时机把测量甩到后台：**进程启动**（`main.rs`，`off` 模式内部直接跳过）与 **`engage()` 之后**（`observe_direct` 判定直连异常时）。`warm_all()` 并发（上限 `PREWARM_CONCURRENCY = 3`）给全部白名单域名测一轮，已新鲜的 pin 直接复用，不重复消耗流量。预热**只准备地址、不改模式**：`auto` 未触发时 pin 会出现在面板的「已预选」态，但 `pin()` 仍返回 `None`，请求照样走系统 DNS。

#### 面板与日志

选路结果必须能看见，否则「有没有生效」只能靠猜。因此有三处出口：

- **概览面板「GitHub 直连选路」**：模式徽标区分「已关闭 / 未触发 / 已预选 N 个（未使用）/ 正在优选直连 IP / 已选路 N 个域名」五种状态，表格逐行给出域名、选路 IP、来源（seed/dns/doh）、建连、首包、实测吞吐与「多久前测量」（卡片刻意写明「两段式实测、吞吐优先」，避免被读成「挑延迟最低」）；`stale` 的 pin 会额外标「已过期」。
- **`POST /api/github-ip/refresh`**：面板「重测选路」按钮，并发重测（5 个域名串行会顶到 20 秒）。有 pin 就重测这些域名；已启用却一个 pin 都没有时按白名单全量测一轮——这正是最需要它的场景（`refresh_targets`）。未启用返回 `reason: routing-idle`（不因为点一下按钮就打开一个本来没启用的开关），配置关闭返回 `routing-disabled`。
- **请求日志**：`TrafficRecord.ip` 记录该请求命中的 pin，DIRECT 行在徽标后显示地址（`DIRECT 140.82.112.3`）。只对直连路径填，镜像行不填；没有 pin（未启用/未触发/非白名单）时为 `null`，前端据此不加后缀而不是猜一个地址。

日志里的 IP 来自路由表快照而非 socket 真实对端：min 程度上二者一致（pin 就是 DNS 解析结果），但若用户在测量后切换网络导致选路重测，日志显示的是当时 pin 的值。

#### 已知边界

- `measure()` 依赖真实 TLS 握手，暂无本地 fixture 覆盖，因此单测覆盖的是门禁、去重、排序与失效逻辑，不覆盖实测本身；
- 种子 IP 会随 GitHub 基础设施漂移而失效，失效只影响「首启兜底」这一条路径，系统 DNS 与 DoH 正常时无关；
- 吞吐实测要求根路径能连续读到 64 KiB：`github.com` / `codeload.github.com` 能拿到吞吐值，`raw` / `objects` / `release-assets` 的根路径回 400 且响应体很小，量不出吞吐（`throughput_bps = null`），这些域名在所有候选都未知时仍回到 `connect*0.3 + first_byte*0.7` 排序；
- 选路不改变 `RouteDecision` 的判定顺序，只影响「直连这一步走哪个 IP」；
- **源站 429 / 5xx 只回退、不冷却直连**：直连优先路径里 `try_forward` 把 429 / 5xx 记为 `http-<状态码>`，它说明直连链路本身是通的、只是源站这一次不肯给，所以只让本次请求回退镜像，不调用 `mark_direct_unavailable`（只有传输类失败才冷却直连，直到下一次 20 分钟周期的直连探活；否则源站偶发一次 502 会让之后二十分钟的请求都白绕镜像）。镜像也全灭时的报错按原因分支：`http-*` 显示「GitHub 源站返回 HTTP 5xx」并说明稍后重试，不再引导用户去查系统代理或 VPN。
