# v0.1.0-preview.8

这一版修的还是“选路显示已生效，但 github.com 照样 502”：上一版把预热和重试补齐了，真机上却发现 `github.com` 与 `objects.githubusercontent.com` 根本没被选出来。无新增依赖、无配置项变更，覆盖升级即可。

## 主要变化

- **测量窗口不再被死候选占满**：选路把候选合并后按 IP 排序（IPv4 在前），实测却只并发 4 个、总预算 2.5 秒。真机上 `github.com` 的 6 个 IPv4 种子全被墙、各自要挂满 2 秒连接超时，等前四个让出位置时预算已经烧完；排在 IPv4 之后的可用 IPv6（系统 DNS 返回，同一网络里 `raw.githubusercontent.com` 的 IPv6 首包只要 210ms）永远轮不到。于是这两个域名从来没有可用地址，重试只能原地重打系统 DNS。现在一轮把全部候选同时发出、各自独立计时，正常十几个候选一轮出结果。
- **DoH 同时查询 A 与 AAAA 记录**：部分本地解析器会吞掉 AAAA，只靠系统 DNS 拿不到 IPv6 候选；IPv4 全被墙时 IPv6 往往是唯一通路。
- **面板不再只报喜**：已启用却没选出地址的域名会单独列在表里并标注“未选到可用 IP（回落系统 DNS）”，徽标写成“已选路 3/5 个域名”；修好之前也能一眼看出差的是哪个域名。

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
