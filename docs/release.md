# 预发布流程

1. PR 通过 Windows、Linux、macOS arm64/x86_64、DOM/浏览器 E2E、覆盖率、MSRV、RustSec 和 CodeQL 检查；解决所有 review 评论后合并 main。
2. Cargo.toml 和 Cargo.lock 中的项目版本必须与 Tag 去掉 `v` 后完全一致，例如 `0.1.0-preview.4`；同步更新 `docs/release-notes.md`，说明本次变化与已知限制。
3. 等待 main 上该提交的 CI 和 Security 全部通过，再创建 annotated Tag 并推送。Release 工作流验证 Tag 提交属于 main，使用与 CI 一致的 Node/Go/Python 环境重新测试并构建四平台产物，Go 用例必须使用真实 SDK。
4. 仓库维护者在 GitHub 的 `release` 环境审批发布。含 `-` 的版本自动标记为 prerelease，不设为 latest。
5. 发布后核对资产：应为 4 个平台包 + `SHA256SUMS.txt` 共 5 个，不应出现裸 `dev-accel.exe`（它和 Windows 包内容重复）。逐个下载并校验 sha256。不要重写已发布 Tag；有问题发布下一预览版本。

main 已启用状态检查、PR、对话解决和禁止强推门禁。Actions 权限限制为只读默认、固定 SHA 和指定维护者 Action。Dependabot 每周更新 Cargo / Actions / npm，开启漏洞告警与自动安全修复。

CodeQL 上传成功不等于没有告警。Security 工作流等待 GitHub 完成分析，并通过官方 API 检查当前 ref 的 high/critical 告警；Release 上传前再次检查 main 上发布提交的已完成分析，缺少分析或存在 high/critical 告警均阻断。启动及单实例输出不打印控制台 Token，`dev-accel open` 从当前用户 runtime.json 打开认证控制台。

`v0.1.0-preview.1` 的发布在发现 Token 日志告警后取消，该标签保留但没有对应 Release。修复版使用 `v0.1.0-preview.2`，不移动已推送标签。

真实 macOS/Linux/Windows 桌面证书、PAC、托盘、自启动与异常恢复仍见 roadmap 的真机 TODO。预览版不是已完成全部真机认证的正式版。

## 依赖审计边界（2026-12-02）

- RustSec 的已知漏洞和 `unsound` 告警阻断 CI，未设置 advisory ignore。
- 已用 Rustls 官方 `pki_types::pem::PemObject` 替换 `rustls-pemfile`。Windows/macOS 的 `tray-icon` 升级并关闭不需要的默认 GTK 后端；Linux 使用 `ksni`，依赖树不再含旧 GTK/glib。
- 当前 `ksni 0.3.8` 仍经 `zbus 5` 引入 `zbus_names`、`zvariant`、`zvariant_derive` 的“停止独立维护”告警（RUSTSEC-2026-0370/0371/0372）。告警说明这些 crate 已合并到 zbus 6，未报告已知漏洞。当前上游 ksni 尚使用 zbus 5；保持告警可见，接受为预览版已知维护风险，不通过 fork 或手写 D-Bus 实现规避。
- TODO：上游支持 zbus 6 后升级并复测 Linux 托盘；若出现漏洞或 unsound，则阻断发布，重新评估依赖方案。
