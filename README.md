# dev-accel

[![CI](https://github.com/longhun12346/dev-accel/actions/workflows/ci.yml/badge.svg)](https://github.com/longhun12346/dev-accel/actions/workflows/ci.yml)
[![License](https://img.shields.io/badge/license-MIT-green.svg)](LICENSE)
[![Rust](https://img.shields.io/badge/built%20with-Rust-orange?logo=rust)](Cargo.toml)

面向 Windows、macOS 与 Linux 开发者的常驻型本地智能加速网关。Windows 支持无黑框托盘，macOS 和 Linux 使用系统托盘。

## 项目定位与目标

国内网络环境下，开发者在下载 GitHub 安装包、执行 `git clone`、拉取 Docker 镜像时经常面临速度慢、连接中断的问题。公共加速站和镜像源虽然很多，但普遍存在**高淘汰率、假阳性、限流、易失效**的痛点，静态换源脚本根本无法解决。

`dev-accel` 借鉴 `winget-accel` 的核心理念，**不做全局代理，也不做大而全的静态换源脚本合集**，而是构建一个：

> **统一的本地测速调度内核 + 按生态适配的轻量代理/网关层**

核心定位边界：
1. **核心聚焦（常驻网关层）**：专注解决公共源极不稳定、必须靠动态测速与实时容灾才能解决的三大高频痛点：
   - **GitHub 公开资产下载**（Release / Raw / Archive，天然覆盖 `winget` / `scoop` 等工具）
   - **Git 公开仓库 `clone` / `fetch`**（流式转发 + 敏感凭证强制直连）
   - **Docker 镜像拉取**（免 MITM 本地 HTTP Registry v2 网关，后台无缝切换上游）
2. **轻量扩展（按需附加）**：对于本身有稳定官方镜像协议的生态（如 `HF_ENDPOINT`、`RUSTUP_*`、`GOPROXY`、`ELECTRON_MIRROR` 等），仅以**无侵入的轻量环境变量开关**或**测速建议**形式按需提供，避免陷入复杂配置文件（如 `settings.xml` / `gradle`）的解析与改写泥潭。
3. **本机实测优选与防假阳性**：启动和运行期在本机对候选池进行内容级探活、吞吐测速与加权优选，单节点失效/限流自动切换；Release、Raw 和 Git 分别测速。对应采样耗时不超过 450 ms 时优先直连，Release 还需达到 512 KiB/s。公开请求直连遇到连接错误、429 或 5xx 时切换健康镜像。
4. **严格的安全与恢复边界**：最小权限、不劫持敏感凭证流量、所有系统/工具配置接管均可安全回滚。

## 核心原则

1. **能用工具原生镜像协议解决的，绝不用 MITM**
   - Docker 优先使用本地 HTTP Registry 反向代理 + `registry-mirrors`。
   - 包管理器优先使用原生镜像源配置。
2. **必须用 MITM 的场景，严格受限于“公开、只读、自带完整性校验”的资产**
   - 中间 CA 必须通过 `Name Constraints` 锁死白名单域名。
   - 携带 `Authorization` / `Cookie` 等认证信息的请求必须强制直连，绝不转发给公共加速站。
   - 下载内容的完整性仍由目标客户端自身校验（如 `winget` 的 `InstallerSha256`、Git 对象哈希、Docker 镜像 digest）。
3. **可逆的系统接管**
   - 对 PAC、Git 配置、Docker `daemon.json` 等任何外部配置的修改，都必须记录接管前状态，在正常退出或异常崩溃（看门狗兜底）时安全还原，且不覆盖用户在运行期间手动做出的新修改。

## 快速开始

### 环境要求
- Windows 10/11
- macOS（Apple Silicon 和 Intel，CI 使用 macOS 15）
- Linux x86_64，使用 StatusNotifierItem 托盘和 systemd 用户会话时提供完整桌面集成
- Rust 1.92 或更新的稳定工具链（`rustc` / `cargo`）

### 构建与运行

```powershell
# 1. 运行本机防假阳性探活与测速评分（覆盖 GitHub Release/Raw、Git Clone、Docker Registry）
cargo run -- probe
cargo run -- probe --cap docker

# 2. 启动本地统一智能加速网关（默认监听 127.0.0.1:18080）
cargo run -- serve
cargo run -- serve --port 18080 --no-tray
cargo run -- open

# 3. 本机环境体检（检查 Git / Docker / 遗留接管状态）
cargo run -- doctor

# 4. 网关退出后还原遗留配置；失败项保留原值，可在排除故障后再次运行
cargo run -- restore
```

### 安全默认与公开仓库显式选择

- Git Clone 默认直连，包括私有仓库的首次未认证请求。要允许社区镜像处理特定公开仓库，在应用数据目录的 `config.json` 中添加 `"public_git_repositories": ["owner/repo"]`，然后重启网关。启用 Git 代理开关本身不会扩大此列表；凭证、查询参数和 push 的直连规则优先。
- 社区镜像可改写 refs 和下载内容，Git 对象哈希并不证明 refs 属于 GitHub 的预期版本。只为接受此风险的公开仓库显式启用；重要发布请校验签名与上游校验和。
- Docker 的上游、鉴权及重定向 URL 要求 HTTPS 和公共网络地址，DNS 解析后再次检查连接地址。显式配置的数字 loopback Registry 只可访问自身同一 origin，不能转向其他本机端口。
- 为避免环境代理绕过上述地址检查，Registry 请求不继承 `HTTP_PROXY` / `HTTPS_PROXY` 或系统代理。仅允许通过企业代理出网的环境可能没有可用 Registry 节点，需按控制台结果判断，不会自动绕过安全限制。
- 操作日志和流量日志不记录 URL 查询参数或 userinfo；文件日志最多保留 7 份。
- 转发链路只做**停滞超时**（连续 60 秒收不到数据才中断），不设总时限，几百 MB 到 GB 级安装包可以正常下完；旧的 120 秒总超时会截断长传输，已移除。
- 社区镜像及其探针、重定向使用受限 DNS 与逐跳 URL 校验，不继承企业出口代理。GitHub 原站及直连测速可使用系统出口代理；`NO_PROXY` 或协议不匹配时始终回到受限直连客户端。原站下载选中的出口代理在跳转期间保持固定，不会悄悄切换成无地址校验的直连。
- GitHub 直连选路（`github_ip_routing`，默认 `auto`）只对 5 个白名单域名生效：候选 IP 来自系统 DNS、DoH 与编译期种子，逐个做真实 TLS 握手，两段式实测（8 KiB 粗筛 + 前 4 名 128 KiB 连续传输）后**按实测吞吐排序**，**证书仍按原域名校验**，因此被投毒的 IP 无法冒充原站；非白名单域名永远不会被指向自选 IP，选不出可用 IP 时一律回落系统 DNS。怀疑解析被污染但直连偶发可用时可设 `always`，不想用可设 `off`，无需降级版本。
- 远程候选池（`remote_mirrors_url`）按不可信输入处理：响应体上限 256 KiB、节点数与字段校验、只接受 HTTPS 公网地址并在 DNS 解析后复查；自己维护的本地 `mirrors.json` 属于显式配置，允许指向自建/内网镜像。
- 控制面只接受 loopback 的 `Host` 与 `Origin`，并校验 128-bit 随机 Token，避免公网页面经 DNS rebinding 驱动本地控制接口。
- 如果你原本配置了 PAC（公司内网分流等），开启 GitHub 加速会临时接管它：加速期间非 GitHub 域名不再走原 PAC，关闭后按快照还原。控制台会在「系统 PAC」处标注"已临时替换你原有的 PAC"。
- npm、pip、Go 与系统接管先持久化恢复记录，再写外部配置。工具快照保存实际持久化文件路径和值，不读取被环境变量或项目配置遮蔽的“有效值”作为回滚依据；关闭时仍恢复原来的文件。生态偏好在首次测速完成后恢复；pip/uv 任一步失败均返回错误并回滚本次新增接管项。
- 叶证书按签发时刻滚动生成一年有效期，并受持久中间证书期限约束。运行实例通过进程启动标识、实例摘要和系统文件锁确认身份，不仅检查 PID。
- “验证加速”读取完整、限量的测试内容并校验，而不是仅把 HTTP 200 当作验证成功；结果显示该次请求自己的路由，不被并发流量记录覆盖。

### macOS 使用说明

- 将可执行文件放在固定位置后运行 `dev-accel serve`。菜单栏提供打开控制台、测速、还原和退出。登录自启动使用用户 LaunchAgent，在下次登录时启动该路径的程序。
- 在已登录的桌面会话中，从控制台安装用户钥匙串根证书，再开启 GitHub 下载。macOS 可能要求授权修改当前网络位置中已启用服务的 PAC。授权失败时按控制台提示重试。如果异常退出后仍有快照，在登录会话执行 `dev-accel restore`。
- 开启 HF、rustup 或 uv 镜像后，新启动的 GUI 应用可读取 `launchctl` 环境。终端执行 `source "$HOME/Library/Application Support/dev-accel/env.sh"` 加载当前选项。已打开的终端保留其原有环境，关闭开关后请新开终端。自定义 `DEV_ACCEL_HOME` 时请使用该目录下的 `env.sh`。
- 在 macOS 和 Linux 上开启 Git 加速时，程序会为 `https://github.com` 同时设置代理和 `sslCAInfo`，保持 TLS 校验开启。关闭时按快照恢复这两项配置，保留使用期间手动修改的值。
- macOS 发布包为按架构区分的命令行二进制压缩包。当前工作流未配置 Developer ID 签名或公证。

### Linux 使用说明

- Linux 托盘使用 `ksni` / D-Bus StatusNotifierItem，无需 GTK、libappindicator 开发库。KDE 通常原生支持；GNOME 需启用 AppIndicator / StatusNotifierItem 扩展。无托盘服务时仍可使用 Web 控制台，或显式添加 `--no-tray`。
- GNOME 桌面在安装 `gsettings` 的 `org.gnome.system.proxy` schema 后支持 PAC。其他桌面环境仍可使用 `--no-tray` 和本地 `/pac` 网关，并在桌面网络设置中手动配置 PAC。
- 用户根证书通过 `p11-kit trust` 写入 `~/.local/share/pki/trust/anchors`。缺少 `trust` 命令时控制台会显示不可用，不会写入系统证书目录。
- systemd 用户会话用于环境变量和自启动。环境变量会写入应用数据目录下的 `env.sh` 和 `env.d/`，需要在新终端执行 `source`。应用不会修改 `.bashrc`、`.zshrc` 或其他 shell 配置文件。
- Linux 发布包按 `x86_64-unknown-linux-gnu` 构建。Wayland/X11 托盘通过会话 D-Bus 提供，不依赖特定窗口系统。

### 本地网关接口（默认 `127.0.0.1:18080`）

- `GET /ui?token=<启动随机Token>`：内置单文件 Web 管理面板（节点状态、延迟、评分、分组与手动重测）
- `GET /pac`：仅针对 5 个 GitHub 白名单域名的动态 PAC 脚本
- `GET /v2/...`：免 MITM Docker Registry v2 反向代理网关（后台统一代持 Token、302 剥离 `Authorization`）
- `GET/POST /gh/https://github.com/...`：GitHub / Git 公开资产转发入口（自动容灾 + 凭证直连保护）
- `CONNECT <host>:<port>`：白名单 GitHub 域名使用 `Name Constraints` 本地 CA 透明加速，非白名单域名直接 TCP 透传
- `GET /health`、`GET /api/status`（含 `github_ip` 选路快照）、`POST /api/probe`（需 `X-Dev-Accel-Token`）

管理 API 的请求体上限为 64 KiB。公开 Git 请求在 16 MiB 以内可以缓冲并切换镜像，更大或长度未知的请求体会流式直连原站。带额外查询参数的 GitHub 下载也走直连，以保护签名链接。

启动输出不包含控制台 Token，避免服务管理器或重定向输出将凭据写入日志。默认桌面启动会直接打开认证控制台；使用 `--no-tray` 或 `--silent` 时，可运行 `dev-accel open` 打开。认证 URL 保存在当前用户应用数据目录的 `runtime.json`，不要分享该文件或其中的 Token。

## 文档

- 详细架构与分阶段规划见 [docs/design.md](docs/design.md)
- 产品演进与 Milestone A~C 落地规划见 [docs/roadmap.md](docs/roadmap.md)
- 公共加速源与本地接入实测调研见 [docs/research.md](docs/research.md)
- 安全边界与漏洞披露见 [SECURITY.md](SECURITY.md)
- 参与贡献指南见 [CONTRIBUTING.md](CONTRIBUTING.md)
- 回归、端到端与覆盖率门槛见 [docs/regression-tests.md](docs/regression-tests.md)
- 真机验收（macOS / Linux / Windows）逐项清单见 [docs/desktop-acceptance.md](docs/desktop-acceptance.md)

## 致谢与声明

`dev-accel` 本身**不提供任何中转服务器**，所有加速能力均基于社区公益加速站与国内高校/云厂商公开镜像源的本机测速调度与容灾优选。

衷心感谢以下公益加速站、开源镜像站与社区维护者的无私付出：
- **GitHub 公益加速站**：`gh-proxy`、`ghfast`、`dpik`、`geekertao`、`chjina`、`nxnow` 等
- **Docker 公共镜像服务**：`DaoCloud`、`1ms`、`1Panel`、`轩辕`、`dockerproxy` 等
- **包管理器与开源镜像站**：清华大学 TUNA、中科大 USTC、阿里云、腾讯云、华为云、`npmmirror`、`hf-mirror`、`goproxy.cn`、`rsproxy` 等

请各位开发者合理使用公共公益资源，切勿用于恶意刷流或滥用。本项目采用 [MIT License](LICENSE) 开源。
