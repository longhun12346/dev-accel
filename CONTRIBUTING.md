# 参与贡献 (Contributing)

欢迎任何形式的贡献，包括但不限于：反馈新可用加速源、修复 Bug、完善文档或优化性能！

## 本地开发与测试

```powershell
# 1. 格式与静态检查（CI 强制门禁）
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings

# 2. 运行全部单元测试、网关集成测试与离线确定性 E2E 测试
cargo test

# 运行全部回归并继续收集其他目标的失败（审查问题未修复时会返回非零）
cargo test --all-targets --locked --no-fail-fast

# 内置控制台 DOM 回归（Node.js 24.15+；仅测试依赖，无前端生产构建）
npm ci --ignore-scripts
npm test
npm run test:e2e

# 3. 构建精简 Release 单文件
cargo build --release

# 4. 运行实网真机 E2E 验收脚本
powershell -ExecutionPolicy Bypass -File scripts\e2e-live.ps1
```

真实桌面验收仍是发布前 TODO。请在 macOS 登录桌面会话、Linux GNOME 桌面会话和 Windows 安装环境分别验证证书信任、PAC、托盘或菜单栏、自启动、SIGTERM 恢复、Git 配置回滚和 Docker manifest 拉取，并在 `docs/roadmap.md` 记录系统版本、桌面环境、测试日期与结果。

2026-12-05 审查问题的正式回归、完整 TLS/浏览器链路、故障矩阵和覆盖率门槛见
[docs/regression-tests.md](docs/regression-tests.md)。原有失败已修复，没有用 `ignore`、
`should_panic` 或“bug 必须存在”的断言掩盖失败。新改动需同时通过回归与覆盖率门槛；
本地通过不能替代新增远程平台 CI 或真机验收。

## 提交加速源变更

如果你希望新增或移除 `mirrors.json` 中的公共加速源，请确保：
1. 节点支持公开只读访问，且无恶意篡改或强制广告页；
2. 明确标注其支持的能力标签（`github-release` / `github-raw` / `git-clone` / `docker-registry`）；
3. 提交前通过 `cargo run -- probe` 在本机验证通过。

## 提交规范

建议使用 Conventional Commits 风格（如 `feat:`、`fix:`、`perf:`、`test:`、`docs:`、`chore:`），并在 PR 中简要说明改动背景与验证方式。
