# dev-accel 产品演进与落地规划

> 更新时间：2026-12-19  
> 目标：在已完成 Phase 1~4 核心骨架的基础上，面向 Windows 开发者真实使用场景，完整取代 `winget-accel`，打通“双击即用、流式加速、安全可逆”的完整产品闭环。

---

## 一、真实使用场景与核心痛点

### 1. 首次下载与双击运行（开箱即用 vs 安全弹窗恐慌）
- 普通用户习惯直接双击单个 `dev-accel.exe`，而非记忆复杂命令行参数。
- **单实例锁**：重复双击时直接唤起已运行实例的 Web 面板，避免端口冲突或看门狗互抢。
- **禁止静默弹系统根证书警告**：首次启动应打开 Web 面板，清晰说明受限白名单 CA 原理，由用户一键点击安装/启用。

### 2. `winget` 与浏览器下载 GitHub 大文件（取代 `winget-accel`）
- `winget` 默认使用 `deliveryOptimization`（实测为 `"do"`，不走系统 PAC），必须自动切换为 `wininet` 才能走 PAC 加速。
- 几百 MB ~ 数 GB 的安装包必须**真正流式转发**（`StreamBody` 边下边传）并透传 `Range` / `206 Partial Content` 断点续传，避免整包读入内存导致 OOM 和进度条卡死。

### 3. Git 混合开发场景（公开仓库 + 私有仓库 + Submodule + Push）
- 开发者日常同时拉取 GitHub 公开仓库（含 `git submodule`）和个人/公司私有仓库，并频繁执行 `git push`。
- 私有仓库（携带 `Authorization` / `Cookie`）与写操作（`git-receive-pack`）必须**100% 强制直连**，绝不经过第三方公共加速站，且不破坏用户现有的 `gh auth` / Git Credential Manager 配置。

### 4. 与已有代理工具共存（Clash / v2ray / 公司代理 / VPN）
- 很多开发者会临时开关系统全局代理或公司内网代理。
- `dev-accel` 绝不强行关闭用户的全局代理（`ProxyEnable == 1`），检测到冲突时在面板与体检中明确提示；同时通过**直连测速与直连优先**，在用户已开梯子且直连达标时自动放行直连。

### 5. 命令行工具与安装脚本场景（`scoop` / PowerShell `irm` / `curl`）
- `winget`、浏览器、PowerShell（WinINET）均自动受益于系统 PAC；
- 对于不读取 Windows PAC 的终端工具（如 `curl.exe`、部分 CLI 脚本），可通过显式使用本地网关 `/gh/https://github.com/...` 或临时指定 `HTTPS_PROXY=http://127.0.0.1:18080` 获得加速。

### 6. Docker Desktop 拉镜像
- 修改 `daemon.json` 需重启 Docker Desktop（会中断运行中的容器），绝不自动替用户重启。
- 本地 `/v2/` 网关默认静默监听（零副作用），面板提供一键复制 `registry-mirrors` 配置与状态监控。

### 7. 笔记本常驻与网络切换（开机自启 / 休眠唤醒 / 切换 Wi-Fi）
- 开发者希望开机无黑框静默常驻托盘（可选开机自启开关）。
- 笔记本合盖休眠或在家/公司/热点间切换网络后，原有最优节点可能失效，需要后台低频定时探活与面板一键重测。

### 8. 可观测性（消除“黑盒感”）
- 用户最怕“不知道到底走没走加速、为什么慢”。
- Web 面板应展示**最近请求实时日志**（时间、路径、命中节点/直连原因、状态码），让用户一眼确认加速生效且私有流量确实直连。

### 9. 异常崩溃、强杀进程与彻底卸载
- 最致命的差评来源是残留代理导致用户断网。
- 必须建立**三层兜底**：正常退出主进程主动还原 → 异常强杀由独立看门狗自动还原 → 极端断电重启后通过 `dev-accel restore` 或下次启动自动清理。
- 仅在配置仍等于本程序写入值时还原，绝不覆盖用户运行期手工修改；面板提供一键卸载根证书并还原所有配置。

---

## 二、分阶段落地规划（Milestone A ~ C）

### Milestone A：核心闭环与取代 `winget-accel` 基础（最高优先级）

- [x] **无参数双击默认启动 + 单实例锁 + `runtime.json`**
  - 双击 `dev-accel.exe` 默认启动本地网关与系统托盘；保留 `probe`、`doctor`、`restore`、`serve --no-tray`、`--no-env` 等 CLI 能力。
  - 启动时写入 `%LOCALAPPDATA%\dev-accel\runtime.json`（含 `pid`、`port`、带随机 Token 的 `ui_url`）；重复启动检测到存活实例时直接打开其 `ui_url` 后退出。
- [x] **本地两级 CA 持久化**
  - 将 `LocalCaBundle`（Root 公钥 + 带 `Name Constraints` 的中间 CA）持久化至 `%LOCALAPPDATA%\dev-accel\ca\`，重启复用同一套证书。
- [x] **网关升级为真正流式转发（首包前容灾、首包后流式）**
  - 将 GitHub 文件下载（含 `Range` 断点续传）与 Docker Blob 转发改造为 `StreamBody` 边下边传，恒定低内存占用。
  - 明确边界：拿到上游响应头之前遇到超时/`429`/`5xx` 立即切换下一个节点重试；收到 `200`/`206` 后立刻流式透传，大文件断点续传交由客户端 `Range` 配合。
- [x] **`winget` `wininet` 安全接管与还原（兼容 JSONC）**
  - 读写 `%LOCALAPPDATA%\Packages\Microsoft.DesktopAppInstaller_8wekyb3d8bbwe\LocalState\settings.json` 中的 `network.downloader = "wininet"`（实测本机默认值为 `"do"`），使用保留注释、空白和 BOM 的 JSONC CST 只修改 `network.downloader`，并保留 `state.json` 防覆盖回滚。
- [x] **WinINET PAC 立即刷新通知与代理冲突保护**
  - 接管或还原注册表 `AutoConfigURL` 后，调用 Win32 `InternetSetOptionW`（`INTERNET_OPTION_SETTINGS_CHANGED` + `INTERNET_OPTION_REFRESH`）通知系统与浏览器/`winget` 立刻生效。
  - **空字符串边界处理**：实测 Windows 注册表中 `AutoConfigURL` 可能存在但值为空字符串 `""`，读取时需将空字符串视为 `None`，避免误判为“已有自定义 PAC”。
  - **全局代理冲突提醒**：若检测到用户已开启全局代理（`ProxyEnable == 1` 且 `ProxyServer` 非空，如 Clash/v2ray），在体检和 Web 面板明确提示冲突风险，且不强行关闭用户的全局代理。
- [x] **本地根证书信任状态检测与一键卸载**
  - 读取本地 Root CA 的 SHA-1 指纹，以证书指纹调用 `certutil -user -verifystore Root <thumbprint>` 检测当前实例是否已信任；卸载时只删除该指纹对应的证书，避免同名证书误删。
- [x] **看门狗 + 优雅退出完整闭环**
  - 接管任何外部配置（PAC / `winget` / Git）前先持久化 `state.json` 并拉起 `dev-accel watchdog` 子进程。
  - 统一处理 `Ctrl+C` 与系统托盘“安全退出”信号，主动还原所有接管项并清理 `state.json` 与 `runtime.json`。

### Milestone B：控制中心与透明可观测体验

交互设计原则：**平时藏在托盘零打扰，左键开面板、右键秒开关；首次一键引导不吓人，日常动态看得见，退出强杀全还原。**

- [x] **系统托盘增强**
  - 左键单击直接打开 Web 控制台；右键菜单支持重新测速、还原配置与安全退出，重绘圆角闪电图标。
  - 秒开本地网关并后台并发测速，完全不阻塞启动。
- [x] **Web 面板重设计（4 个聚焦视图 + 即时 Toast 反馈）**
  - **概览（默认首屏）**：顶部直连状态/代理冲突条 + 首次「一键开启推荐加速」引导 + 3 张场景卡片（GitHub & `winget` 开关、Git Clone 开关、Docker 一键复制 `daemon.json`）+ 一键「验证加速」与最近请求动态。
  - **节点测速**：按生态子 Tab（GitHub 下载 / GitHub Raw / Git Clone / Docker）分组展示延迟/评分与「立即重测」按钮。
  - **包管理器镜像**：覆盖 npm / PyPI / Cargo / Go / Hugging Face / Rustup 6 大生态本机实测与一键复制换源命令/配置片段。
  - **日志与安全**：系统接管实时体检卡片 + 完整最近 60 条转发日志（按加速/直连/失败筛选）+ 一键安装/卸载根证书与还原全部配置。
- [x] **直连测速与直连优先策略**
  - 调度内核同步探测直连 GitHub 延迟，达标时自动放行直连。
- [x] **常驻期低频后台探活**（远程候选池动态拉取留作 v0.2 演进）
  - 后台定时每 20 分钟重测一次全生态节点与直连基准，防止常驻一整天后节点失效。

### Milestone C：真机验收与发版打磨

- [x] **双层 E2E 测试体系**
  - 离线确定性 Mock E2E（`tests/e2e_mock.rs`）：覆盖容灾切换、冷却、Range 206 流式转发、Docker 401→Token→302 剥离 Auth、凭证防泄露。
- [ ] **TODO：完成真实桌面环境验收**（逐项清单见 [`docs/desktop-acceptance.md`](desktop-acceptance.md)；Windows 11 已于 2026-12-19 通过，macOS / Linux 仍待验）
  - macOS 登录桌面会话：验证 Keychain 根证书安装/卸载、网络 PAC 授权、菜单栏退出、SIGTERM 恢复和 Git `sslCAInfo` 回滚。（TODO）
  - Linux GNOME 桌面会话：验证 `gsettings` PAC、p11-kit 用户信任锚点、StatusNotifierItem 托盘（GNOME 扩展）、systemd 用户自启动、SIGTERM 恢复和环境变量回滚。（TODO）
  - [x] Windows（2026-12-19 通过，preview.11）：运行 `scripts/e2e-live.ps1` 6/6，验证便携包启动、状态接口 Token（无 token 403）、Git `http.https://github.com.proxy` 接管与回滚、强杀主进程后看门狗还原 PAC/Git、`/v2/` manifest 拉取（200）；Docker Desktop 守护进程未运行，`docker pull` 本身未执行。记录见 `docs/desktop-acceptance.md`。
  - 记录每个平台的操作系统版本、桌面环境、测试日期和结果，三个平台都通过后再将此项改为 `[x]`。
- [x] **Release 单文件发版优化**
  - 启用 `windows_subsystem = "windows"` 隐藏黑框（CLI 子命令自动 `AttachConsole`），LTO + `strip` + `opt-level = "z"` 精简为 ~4.1 MB 单文件。
