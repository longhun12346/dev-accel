# v0.1.0-preview.5

本次预览版的重点是让 GitHub 直连的选择过程可见、可控，并把累积的一批依赖与 CI 基础设施升级落地。

## 主要变化

- 直连失败细分：连接错误按阶段给出稳定短码，并附脱敏后的错误链，控制台和 `/api/status` 直接可读，不再只有一句“连接失败”。
- GitHub 选路：系统 DNS、DoH 与内置种子三源候选，实测吞吐后固定到较快 IP，10 分钟 TTL；刷新按域名单飞，一个域名重测不会拖住其他域名。
- 预算与截止时间：候选采集 1.5 秒、实测 2.5 秒，合计低于 5 秒的请求连接超时；实测按绝对截止时间逐项判定，超时只放弃未完成的候选，已测好的结果不再整批作废。
- 失效下沉：白名单域名的传输层失败会真正清掉固定 IP 并退避重试，重试仍失败才切镜像；此前坏 IP 会一直留到 TTL 到期。
- `/api/status` 的 `github_ip` 从 IP 列表扩展为 `{mode, engaged, pins}`，控制台可区分“已关闭 / 未触发 / 已启用等待中”。
- 依赖升级：rand 0.10、rcgen 0.14（签发者改用 `Issuer`，中间证书的 Name Constraints 与有效期改为直接解析持久化证书来校验）、windows-sys 0.61、winreg 0.56、shlex 2.0、serde_json 1.0.157（修复 RUSTSEC-2026-0649/0650/0659）。
- CI 与发布基础设施：setup-go / setup-python、upload-artifact / download-artifact（v7 / v8）、action-gh-release v3 一并升级，四平台产物仍按原有流程打包与校验。

## 下载

- Windows x86_64：ZIP 压缩包（解压后为单个 `dev-accel.exe`，无需安装）。
- Linux x86_64：`linux-x86_64.tar.gz`，GNU/Linux 构建。
- macOS Apple Silicon：`macos-arm64.tar.gz`。
- macOS Intel：`macos-x86_64.tar.gz`。
- 下载后请使用 `SHA256SUMS.txt` 校验文件完整性；它不替代代码签名或桌面真机验收。

## 已知限制

- Windows/macOS/Linux 的证书信任、PAC、托盘、自启动及异常恢复真机验收仍为 TODO，详见 `docs/roadmap.md`。
- 当前发布工作流未配置 Windows 代码签名或 macOS Developer ID 签名/公证，系统可能显示安全提示。
- Linux 桌面集成依赖会话 D-Bus、p11-kit/systemd 等可用能力；GNOME 托盘需要相应扩展，不支持的能力不会自动启用。
- Linux 托盘的上游依赖仍存在三个已知“停止独立维护”告警（RUSTSEC-2026-0370/0371/0372）；保留告警可见，已知漏洞与 unsound 仍阻断。
- 社区镜像不等于可信原站。Git 公开仓库加速仍需显式选择，携带凭据或写操作始终直连；重要资产请继续验证上游签名和校验和。

升级前建议正常退出旧实例并确认接管配置已恢复，再替换二进制。如有遗留快照，请使用 `dev-accel restore`，不要手工覆盖恢复记录。
