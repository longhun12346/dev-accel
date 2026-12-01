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
- Linux x86_64，使用 GTK 3、libappindicator 和 systemd 用户会话时提供完整桌面集成
- Rust 工具链（`rustc` / `cargo`）

### 构建与运行

```powershell
# 1. 运行本机防假阳性探活与测速评分（覆盖 GitHub Release/Raw、Git Clone、Docker Registry）
cargo run -- probe
cargo run -- probe --cap docker

# 2. 启动本地统一智能加速网关（默认监听 127.0.0.1:18080）
cargo run -- serve
cargo run -- serve --port 18080 --no-tray

# 3. 本机环境体检（检查 Git / Docker / 遗留接管状态）
cargo run -- doctor

# 4. 网关退出后还原遗留配置；失败项保留原值，可在排除故障后再次运行
cargo run -- restore
```

### macOS 使用说明

- 将可执行文件放在固定位置后运行 `dev-accel serve`。菜单栏提供打开控制台、测速、还原和退出。登录自启动使用用户 LaunchAgent，在下次登录时启动该路径的程序。
- 在已登录的桌面会话中，从控制台安装用户钥匙串根证书，再开启 GitHub 下载。macOS 可能要求授权修改当前网络位置中已启用服务的 PAC。授权失败时按控制台提示重试。如果异常退出后仍有快照，在登录会话执行 `dev-accel restore`。
- 开启 HF、rustup 或 uv 镜像后，新启动的 GUI 应用可读取 `launchctl` 环境。终端执行 `source "$HOME/Library/Application Support/dev-accel/env.sh"` 加载当前选项。已打开的终端保留其原有环境，关闭开关后请新开终端。自定义 `DEV_ACCEL_HOME` 时请使用该目录下的 `env.sh`。
- 使用独立 CA 包的 Git 发行版可在开启 Git 代理后按单次命令指定证书，例如 `git -c "http.https://github.com.sslCAInfo=$HOME/Library/Application Support/dev-accel/ca/root-ca.crt" ls-remote https://github.com/git/git HEAD`。保持 TLS 校验开启。
- macOS 发布包为按架构区分的命令行二进制压缩包。当前工作流未配置 Developer ID 签名或公证。

### Linux 使用说明

- Debian/Ubuntu 桌面托盘依赖可通过 `sudo apt install libgtk-3-0 libappindicator3-1` 安装。构建还需要 `libgtk-3-dev libappindicator3-dev libxdo-dev pkg-config`。
- GNOME 桌面在安装 `gsettings` 的 `org.gnome.system.proxy` schema 后支持 PAC。其他桌面环境仍可使用 `--no-tray` 和本地 `/pac` 网关，并在桌面网络设置中手动配置 PAC。
- 用户根证书通过 `p11-kit trust` 写入 `~/.local/share/pki/trust/anchors`。缺少 `trust` 命令时控制台会显示不可用，不会写入系统证书目录。
- systemd 用户会话用于环境变量和自启动。环境变量会写入应用数据目录下的 `env.sh` 和 `env.d/`，需要在新终端执行 `source`。应用不会修改 `.bashrc`、`.zshrc` 或其他 shell 配置文件。
- Linux 发布包按 `x86_64-unknown-linux-gnu` 构建。Wayland/X11 托盘由 `tray-icon` 通过 GTK 和 libappindicator 提供。

### 本地网关接口（默认 `127.0.0.1:18080`）

- `GET /ui?token=<启动随机Token>`：内置单文件 Web 管理面板（节点状态、延迟、评分、分组与手动重测）
- `GET /pac`：仅针对 5 个 GitHub 白名单域名的动态 PAC 脚本
- `GET /v2/...`：免 MITM Docker Registry v2 反向代理网关（后台统一代持 Token、302 剥离 `Authorization`）
- `GET/POST /gh/https://github.com/...`：GitHub / Git 公开资产转发入口（自动容灾 + 凭证直连保护）
- `CONNECT <host>:<port>`：白名单 GitHub 域名使用 `Name Constraints` 本地 CA 透明加速，非白名单域名直接 TCP 透传
- `GET /health`、`GET /api/status`、`POST /api/probe`（需 `X-Dev-Accel-Token`）

管理 API 的请求体上限为 64 KiB。公开 Git 请求在 16 MiB 以内可以缓冲并切换镜像，更大或长度未知的请求体会流式直连原站。带额外查询参数的 GitHub 下载也走直连，以保护签名链接。

## 文档

- 详细架构与分阶段规划见 [docs/design.md](docs/design.md)
- 产品演进与 Milestone A~C 落地规划见 [docs/roadmap.md](docs/roadmap.md)
- 公共加速源与本地接入实测调研见 [docs/research.md](docs/research.md)
- 安全边界与漏洞披露见 [SECURITY.md](SECURITY.md)
- 参与贡献指南见 [CONTRIBUTING.md](CONTRIBUTING.md)

## 致谢与声明

`dev-accel` 本身**不提供任何中转服务器**，所有加速能力均基于社区公益加速站与国内高校/云厂商公开镜像源的本机测速调度与容灾优选。

衷心感谢以下公益加速站、开源镜像站与社区维护者的无私付出：
- **GitHub 公益加速站**：`gh-proxy`、`ghfast`、`dpik`、`geekertao`、`chjina`、`nxnow` 等
- **Docker 公共镜像服务**：`DaoCloud`、`1ms`、`1Panel`、`轩辕`、`dockerproxy` 等
- **包管理器与开源镜像站**：清华大学 TUNA、中科大 USTC、阿里云、腾讯云、华为云、`npmmirror`、`hf-mirror`、`goproxy.cn`、`rsproxy` 等

请各位开发者合理使用公共公益资源，切勿用于恶意刷流或滥用。本项目采用 [MIT License](LICENSE) 开源。
