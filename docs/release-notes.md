# v0.1.0-preview.4

本次是预览版，重点修复网关安全边界、配置恢复和控制台状态反馈，并补充端到端回归与覆盖率门禁。

## 主要变化

- GitHub 原站可使用受信任的系统出口代理；社区镜像及其跳转不借用该代理，NO_PROXY 和协议不匹配仍走受限 DNS。
- Raw/Git 探针和元数据读取加入响应体预算及总体截止时间；大文件转发仍只限制停滞时间，不限制总下载时长。
- 直连保留认证 challenge、全部 Cookie 和重定向语义；镜像 404/410 作为缓存 miss 继续切换或回源，不冷却整个节点。
- npm/pip/Go 恢复记录保存真实持久化路径，改用工具原生配置能力和成熟解析库，写入失败可补偿并保留重试记录。
- 单实例与看门狗结合 PID 启动标识、实例摘要和系统文件锁确认身份，避免 PID 复用造成误恢复。
- 控制台修复旧轮询覆盖操作结果、开关失败回滚、平台禁用状态与剪贴板反馈；验证加速检查完整内容并显示本次请求的实际路由。
- 补充真实 CONNECT → TLS → HTTPS 转发、代理/DNS/鉴权故障、恢复失败和浏览器交互测试。
- CI 新增 DOM/Playwright、Windows LLVM 覆盖率门禁及门禁自身测试；Release 四平台测试与 CI 对齐 Node、真实 Go SDK 和固定 Python/pip 环境。

## 下载

- Windows x86_64：ZIP 压缩包或独立 `dev-accel.exe`。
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
