# v0.1.0-preview.6

这一版修掉了“打开 GitHub 页面直接 502”的问题，并让直连选路的结果第一次在界面上可见。无新增依赖、无配置项变更，覆盖升级即可。

## 主要变化

- **直连被 RST 不再直接 502**：此前只有建连阶段的失败才会触发换 IP，连接建好后被重置（Windows `10054`、`ECONNRESET`、broken pipe）会被归成普通请求错误，于是固定 IP 一直指向坏点，同一域名连续 502 直到 10 分钟 TTL 到期。现在重置标记不看阶段，一律归 `tcp-reset` 并立即换点；同时对幂等的 GET/HEAD 且请求体可重放的直连请求换 IP 重试一次。正文页不再因为一次抖动打不开。
- **概览新增「GitHub 直连选路」面板**：模式徽标区分“已关闭 / 未触发 / 等待结果 / 已选路 N 个域名”，表格给出域名、选路 IP、来源、建连、首包、吞吐与测量时间，过期的固定 IP 会标出。
- **请求日志显示命中的 IP**：`DIRECT` 行后面直接跟地址，能看出这一条到底走了哪个 IP；没有选路时不显示，不猜。
- **「重测选路」按钮**（`POST /api/github-ip/refresh`）：只重测当前已固定的域名，不会因为点一下按钮就打开原本关闭的选路。
- **发布产物收敛**：Windows 只提供 ZIP，不再额外挂一个未压缩的 `dev-accel.exe`（同一份二进制曾因此重复上传、体积翻倍）；构建流程对上传清单改为显式白名单，散落文件不会再漏进 release。
- **依赖与 CI**：tray-icon 0.28、libproc 0.15、rustls 0.23.49 等一批升级；rustls 新的 provider 弃用告警收敛到单点处理，避免 `-D warnings` 下逐处 allow。

## 下载

- Windows x86_64：ZIP 压缩包（解压后为单个 `dev-accel.exe`，无需安装）。
- Linux x86_64：`linux-x86_64.tar.gz`，GNU/Linux 构建。
- macOS Apple Silicon：`macos-arm64.tar.gz`。
- macOS Intel：`macos-x86_64.tar.gz`。
- 资产共 5 个（4 个平台包 + `SHA256SUMS.txt`）。下载后请用校验和核对完整性；它不替代代码签名或桌面真机验收。

## 已知限制

- Windows/macOS/Linux 的证书信任、PAC、托盘、自启动及异常恢复真机验收仍为 TODO，逐项清单见 `docs/desktop-acceptance.md`。
- 当前发布工作流未配置 Windows 代码签名或 macOS Developer ID 签名/公证，系统可能显示安全提示。
- Linux 桌面集成依赖会话 D-Bus、p11-kit/systemd 等可用能力；GNOME 托盘需要相应扩展，不支持的能力不会自动启用。
- Linux 托盘的上游依赖仍存在三个已知“停止独立维护”告警（RUSTSEC-2026-0370/0371/0372）；保留告警可见，已知漏洞与 unsound 仍阻断。
- 日志里的选路 IP 取自路由表快照（即当时 DNS 解析结果），不是 socket 对端地址；测量后切换网络会触发重测，日志保留当时的值。
- 浏览器打开 `github.com` 网页本身仍走直连（普通网页不经过公益镜像），链路对 TLS 干扰严重时仍可能失败，但会重试一次并在页面上给出明确原因码。

升级前建议正常退出旧实例并确认接管配置已恢复，再替换二进制。如有遗留快照，请使用 `dev-accel restore`，不要手工覆盖恢复记录。
