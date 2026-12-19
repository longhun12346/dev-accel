# 审查问题回归覆盖（2026-12-05）

初始阶段只建立了断言正确行为的回归基线；后续执行已修复实现并补充端到端、故障和覆盖率检查。
原先的 15 项 Rust、2 项 DOM 失败均已修绿，没有改成 `ignore`、`should_panic` 或“漏洞存在即通过”。
测试通过仍不等于完整真机验收，也不等于所有分支都已覆盖。

## 运行

```powershell
cargo fmt --all -- --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --all-targets --locked --no-fail-fast

# Node.js 24 LTS（24.15+）或 26+，仅用于 DOM 测试
npm ci --ignore-scripts
npm audit --audit-level=high
npm test

# 真实浏览器交互；CI 使用固定版本 Chromium，本地可用独立的 Edge 通道
npx playwright install chromium
npm run test:e2e

# Rust 官方 LLVM 工具 + 成熟覆盖率工具
rustup component add llvm-tools-preview
cargo install cargo-llvm-cov --version 0.9.3 --locked
cargo llvm-cov --all-targets --locked --json --output-path dist/coverage.json --ignore-filename-regex '[/\\]tests[/\\]|_tests\.rs$'
python scripts/check-coverage.py dist/coverage.json
```

`--no-fail-fast` 让 Cargo 在库测试失败后继续运行集成测试，便于一次查看所有问题。
本地建议把 `DEV_ACCEL_HOME` 指向独立测试目录；CI 已指向 runner 的临时目录。
需要改环境变量的新增测试会自行启动隔离子进程，设置独立应用目录、npm 用户/全局
配置与缓存，并绕过 loopback fixture 的环境/系统出口代理。

## 本轮本地执行记录

已补充最初 11 类问题的回归、完整 TLS 链路和后续故障矩阵，并替换了错误的镜像 404 权威期望。
当前本地结果：

| 检查 | 本地结果 |
| --- | --- |
| Rust 格式、Clippy（`-D warnings`） | 通过 |
| Windows Rust 完整测试 | 128 项全部通过，0 ignore |
| jsdom DOM 测试 | 4 项全部通过，0 skipped |
| Playwright 浏览器 E2E | 7 项全部通过；本地 Edge 158 独立无头配置 |
| 覆盖率门槛自身的故障测试 | 4 项通过 |
| `npm ci --ignore-scripts` | 通过 |
| `npm audit --audit-level=high` | 通过，0 vulnerabilities |
| Linux PID 身份 3 项测试 | PR #13 首轮 Ubuntu CI 已通过；不在 Windows 上编译执行 |

本机没有 Go SDK，Go CLI 持久化用例使用隔离的 Node 测试替身；CI 已配置安装真实 Go 并设置
`DEV_ACCEL_REQUIRE_GO=1`，不允许偷偷退回替身。npm 和 pip 配置测试使用本地真实工具及临时文件。
未为测试安装 WSL。PR #13 首轮远程 CI 的四个平台 Rust 测试、MSRV、固定 Chromium
浏览器 E2E 与安全检查已通过；覆盖率门禁未通过，详细情况见下节。补测后的新提交仍需
重新通过 PR 检查，不能把首轮结果当作新提交的验收。

## 覆盖率和门槛

`cargo-llvm-cov 0.9.3` / Rust 1.99.1 / LLVM 23.1.1，Windows 编译目标：

| 范围 | 行覆盖率 | 区域覆盖率 |
| --- | ---: | ---: |
| 全部已编译 Rust 实现 | 73.75% | 70.80% |
| 关键转发与恢复文件集合 | 89.77% | 86.11% |

全局门槛：行 ≥70%、区域 ≥65%；关键集合：行 ≥80%、区域 ≥75%，且其中每个文件行 ≥70%。
范围在 `scripts/check-coverage.py` 显式列出；缺失关键文件也会失败。
该脚本只消费 LLVM 官方 JSON，并不重新实现覆盖率引擎。

20 个内联测试模块通过 Rust AST 提取到独立 `*_tests.rs`，保留测试内容、模块名称和原始字符串。
只排除测试文件，不隐藏 Windows 原生代码；因此 0% 的原生环境/托盘等缺口仍在完整报告里。
没有采集不稳定的分支/MCDC 指标，也没有把 Rust 指标当作内置 JavaScript 覆盖率。
此 Windows 基线不能外推为 Linux/macOS 覆盖率。

CI 新增独立 Windows coverage job、JSON/HTML artifact 与门槛，浏览器 job 运行 Playwright。
初始本地报告位于 `dist/coverage-windows.json`、`dist/coverage-summary.json`、
`dist/coverage-html/html/`；补测后的本地 JSON 为 `dist/coverage-pr13-fixed.json`、
`dist/coverage-pr13-fixed-summary.json`。

### 首轮 CI 暴露的覆盖缺口

2026-12-05，PR #13 的 coverage job 使用 Rust 1.100.1，而初始本地基线使用 Rust 1.99.1；
官方报告的区域计数不同，不能直接移用本地百分比。首轮 CI 全局行覆盖率 71.25%、
区域覆盖率 64.66%，关键集合行 86.24%、区域 80.35%；仅全局区域未达到 65% 门槛。

保持门槛和排除规则不变，新增 10 项针对真实未覆盖路径的测试：

- runtime 的 URL/端口/凭据约束，缺失或空 legacy token 不发送网络请求。
- 非成功状态、错误实例 JSON 结构、损坏或超限响应、不可达端点与响应体停滞。
- runtime 持久化往返、legacy 格式兼容、路径错误不覆盖文件、应用目录优先级。
- 使用 Hyper loopback fixture 实际驱动能力测速、零并发归一化、状态回显与冷却，
  候选池热更新后旧节点不再出现；直连 Raw 测速失败或失效后不展示过时延迟。

新增测试不修改系统证书/PAC/注册表，也不使用公网测速填充覆盖率。

## 问题到用例的对应关系

| Review | 覆盖内容 | 正式用例 |
| --- | --- | --- |
| R1 / P1 固定叶证书到期日 | Rustls 真实链验证，当前时刻与滚动未来时刻，五个白名单域名 | `regression_fresh_leaf_has_a_rolling_usable_lifetime` |
| R2 / P1 探针内网跳转 | Raw、Git、Release 三种有效载荷；302 后另一 loopback 服务不能收到请求 | `regression_raw_probe_blocks_private_redirects`、`regression_git_probe_blocks_private_redirects`、`regression_release_probe_blocks_private_redirects` |
| R3 / P1 NO_PROXY 绕过 DNS | 先确认 localhost. 真能连接测试监听器，再配置代理/NO_PROXY，禁止后续私网 TLS 连接 | `regression_no_proxy_keeps_private_dns_redirects_blocked` |
| R4 / P1 直连响应语义 | 401 challenge、多条 Set-Cookie、Vary、307/Location 由调用客户端处理 | `regression_direct_forward_preserves_authentication_challenges`、`regression_direct_forward_preserves_all_session_cookies`、`regression_direct_redirect_is_returned_to_the_calling_client` |
| R5 / P1 npm 配置层回滚 | 环境变量遮蔽有效值时，实际写入的用户文件仍应恢复 | `regression_npm_environment_override_does_not_leave_a_user_mirror` |
| R6 / P2 无效 URL 日志 | userinfo、query、fragment、非法端口导致的解析错误上下文均不得泄露占位凭据 | `regression_rejected_mirror_urls_never_log_credentials` |
| R7 / P2 镜像 404/410 | 缓存 miss 后尝试另一健康节点；全部 miss 后回源；不冷却整个节点 | `regression_mirror_cache_miss_tries_other_healthy_nodes`、`regression_all_mirror_cache_misses_fall_back_to_origin` |
| R8 / P2 无界探针响应体 | 使用逐块生成的 8 MiB 响应，检查读取及时结束而不是等请求超时 | `regression_raw_probe_has_a_response_body_budget`、`regression_git_probe_has_a_response_body_budget` |
| R9 / P2 元数据总截止时间 | manifest 持续每 2 秒到达数据仍必须遵守总体探测预算 | `regression_registry_metadata_has_an_overall_deadline` |
| R10 / P2 PID 身份 | Linux 旧快照 start time 不匹配：离线恢复、启动恢复；活着的无关 PID 不能被 runtime 当作网关 | `regression_offline_restore_uses_pid_and_start_time`、`regression_startup_recovers_a_snapshot_with_a_reused_pid`、`regression_stale_runtime_does_not_identify_an_unrelated_live_process_as_gateway` |
| R11 / P2 平台开关禁用 | 在真实 jsdom DOM 中执行内置 HTML/JS，刷新后不支持的 PAC/自启动仍禁用 | `tests/web/dashboard.test.cjs` 的两项 `regression:` 用例 |
| R12 / P2 GitHub 直连选路 | 白名单门禁（非白名单 host 与 `api.github.com` 永不 pin）、`off/auto/always` 三种模式门禁与 `status().mode` 标签、`invalidate` 清 pin 并进入选路、种子 IP 必须公网且只覆盖白名单、`is_public` 拒绝私网/回环/组播/IPv4-mapped 内网、DoH 只取 A 记录、粗筛按建连/首包加权取前 4 名（`shortlist_keeps_the_lowest_latency_candidates`）、**选优以实测吞吐为第一关键字，吞吐未知排在已知之后**、stale 标记与 `is_routing_failure` 类别识别、**截止时间保留已完成候选**、同一域名只测一次、等锁期间写入的 pin 被复用、重测失败保留旧 pin、无缓存且实测全失败时回退系统 DNS、空候选立即回退、刷新锁中毒后仍可用、`FixedDns` 端口交给 connector、不可达候选返回 `None` | `core::github_ip::tests::*`（41 项） |
| R13 / P2 直连 RST 的恢复 | 建连后才被 RST（Windows `10054`、`ECONNRESET`、broken pipe）同样归类为 `tcp-reset` 以触发换点；GET/HEAD 且请求体可重放时换 IP 重试一次，第二次成功则不给浏览器 502；POST 等非幂等请求不重试 | `failure_markers_map_to_stable_kinds`（post-connect 分支）、`direct_recovers_from_one_reset_without_surfacing_502`、`direct_never_retries_a_post` |
| R14 / P2 选路可观测 | 面板四态（已关闭 / 未触发 / 等待结果 / 已选路）文案互不混淆、pin 明细含 IP 与首包、日志 DIRECT 行显示命中 IP 且无 pin 的行不继承上一行、`refresh()` 重测不改模式且未启用时是 no-op、选路关闭时刷新接口返回 `routing-disabled` | `refresh_remeasures_an_engaged_pin`、`refresh_never_engages_an_idle_router`、`refresh_is_a_no_op_when_routing_is_off`、`records_carry_the_routed_ip_for_direct_requests`、`ip_refresh_api_reports_when_routing_is_disabled`、`tests/web/dashboard.test.cjs` 的三项 `regression:` 用例 |
| R15 / P2 直连优先收尾 | 直连优先判定为够快时日志行也带选路命中 IP（`direct-fast-enough`）；换 IP 重试成功同样带 IP（`direct-rerouted`）；重试后仍失败时报错带「（已换 IP 重试）」且流量记录落在 `direct-and-mirrors-failed` | `direct_fast_enough_record_carries_routed_ip`、`direct_retry_exhausted_failure_reports_second_attempt` |
| R16 / P2 选路预热与换点真实性 | 启动与 `engage` 后预热全部白名单域名且不改模式（`warm_all_pins_every_whitelisted_host_without_engaging`）、重复预热不重测已新鲜 pin（`warm_all_reuses_fresh_pins`）；重试前真的等选路量出新 IP，报错按「已换 IP / 未能换到其他 IP」如实措辞（`direct_retry_exhausted_failure_reports_second_attempt`、`direct_retry_without_a_new_ip_says_so`）；「重测选路」在已启用但无 pin 时按白名单全量测（`refresh_targets_cover_the_whole_whitelist_when_nothing_is_pinned`）；面板四态文案区分预选与优选（`tests/web/dashboard.test.cjs`） |
| R17 / P2 候选不饿死 | 死候选排在前面时可用候选仍能在同一轮被实测（`dead_candidates_in_front_must_not_starve_a_working_one`，旧并发 4 下失败）；面板在只选了部分域名时显示「已选路 N/M 个域名」并列出未选到的域名与回落提示（`tests/web/dashboard.test.cjs`） |
| R18 / P2 候选池与身份校验 | 实测必须校验 HTTP 状态码：`github.com`/`codeload` 回 4xx 不算可用（`status_gate_rejects_wrong_site_and_allows_static_host_root`），静态资源域名仍允许根路径 400、只挡 5xx；换点时排除刚失败的 IP（`reroute_avoids_the_ip_that_just_failed`），其余候选全不可用时仍退回该 IP 而不是交白卷（`avoid_falls_back_when_no_other_candidate_works`）；`github.com` 种子除 `140.82.x` 外内置 Azure 边缘段，DoH 扩到 4 家 × A/AAAA |
| R19 / P2 长传吞吐参与选路 | 只按首包挑 IP 会挑出「握手漂亮、长传塌陷」的地址：`faster_sustained_pipe_wins_even_with_a_slower_first_byte`（两条都通时吞吐高的胜出）、`candidate_with_no_measured_throughput_loses_to_a_measured_pipe`（吞吐未知排在已知之后）、`low_throughput_candidates_lose_to_slower_but_fatter_pipes`；吞吐实测只覆盖粗筛前几名，不许为选路吃满流量（`deep_measurement_stays_within_the_shortlist`、`shortlist_keeps_the_lowest_latency_candidates`） |
| R20 / P2 源站错误不冷却直连 | 直连优先时源站回 429/5xx 只让本次请求回退镜像，不把直连判成不可用（`origin_5xx_falls_back_to_mirror_without_cooling_direct`）；镜像也全灭时报错写明「GitHub 源站返回 HTTP 429」且不引导查代理/VPN，直连仍保持优先（`origin_5xx_error_text_names_origin_status_and_keeps_direct_preferred`）；面板选路卡片写明两段式实测与吞吐优先，表头、明细与悬浮提示都带实测吞吐（`tests/web/dashboard.test.cjs`） |

原先断言“镜像 404 是权威结果”的单元测试已替换为正确的容灾契约，而非同时保留互相冲突的
两个测试。

R13 的背景是一次真机实测：浏览器打开 `github.com/<user>` 时连续两次 `DIRECT 502`，页面显示
`connection error: 远程主机强迫关闭了一个现有的连接。(os error 10054)`。两个问题叠在一起——
`reqwest` 只在建连阶段置 `is_connect()`，建连之后被 RST 会落成 `request-err`，而 `request-err`
不在换点集合里，于是 pin 一直指向坏 IP，直到 `PIN_TTL` 到期才自愈；同时单次 RST 也没有任何重试，
直接把 502 甩给了浏览器。现在分类器先看重置标记（不看阶段），并由 `forward_raw` 对幂等且体可重放的
请求换点重试一次；`DirectBody::Stream`（大请求体）与非 GET/HEAD 仍然不重试，避免重放副作用。

R12 的覆盖边界需要说明：`RouteProbe` 把候选采集与单点实测抽成了可注入的依赖，单测用固定
fixture 覆盖**门禁、去重、排序、吞吐过滤、截止时间、单飞与失效保留**。

真实 I/O 已被拆到 `core/github_ip_live.rs`（系统 DNS / DoH 采集、TCP+TLS 实测、`FixedDns`），
这部分单测无法覆盖，也不允许在单测里打外网，因此在 `scripts/check-coverage.py` 里登记在
`EXEMPT_IO`：**豁免但仍跟踪**（数值照样进 summary，缺文件会直接报错，防止豁免变成幽灵条目）。

拆分之后 `core/github_ip.rs` 只剩决策逻辑，已纳入 `CRITICAL`（实测行覆盖 98%）——门禁是完整的，
而不是靠把整个模块排除在外留窟窿。若以后有纯逻辑（合并、打分、解析）误放进 live 层，
应把它挪回被测文件。
`tokio` 的 `test-util` 仅在 dev-dependencies 里启用，用于让截止时间用例跑在虚拟时钟上。

## 正向对照

为防止粗糙修复通过回归测试，同时加入：

- `leaf_validity_is_bounded_by_its_persisted_issuer`：叶证书有效期仍受真实持久 issuer 限制。
- `configured_loopback_raw_origin_remains_probeable`：本地显式 Raw 镜像仍能正常探测。
- `configured_loopback_registry_origin_remains_probeable`：本地显式 Registry 正常 JSON 仍能探测。
- `progressing_download_outlives_its_stall_timeout`：有持续进展的大文件转发不能重新引入总时限。
- `direct_forward_still_removes_response_hop_by_hop_headers`：保留直连会话头不能泄漏逐跳头。
- `npm_user_registry_without_an_environment_override_round_trips`：正常用户配置及无关 npm 项仍恢复。
- DOM 的 supported idle / pending 两项用例：支持的平台可操作，进行中的操作仍禁用。

## 后续补充的关键路径

- **真正的网关 TLS**：实际 CONNECT、受限 CA 握手、HTTP 路由、HTTPS 原站和 HTTP 镜像，
  验证敏感头不经过镜像、Range 流式返回、错误证书名称被拒绝、响应体中断不会假装正常 EOF。
  原站通过 reqwest 官方 DNS override 和测试 CA 指向本地，不修改系统信任存储。
- **代理/DNS**：NO_PROXY 域名/子域/通配、HTTP 与 HTTPS 代理协议不匹配、空/混合/重绑定 DNS
  答案、逐跳 URL 约束，以及受信任企业代理认证和社区节点不能借用企业代理路由。
- **配置故障**：journal 持久化失败前不得修改工具；部分写入失败的补偿；补偿失败保留 journal
  并可重试；环境配置切换后恢复原始文件；损坏偏好不会被默认配置覆盖。
  关闭偏好先持久化，用户本次会话的手动选择不会被启动测速恢复覆盖。
- **完整内容验证**：`/api/verify` 校验完整限量内容，不只检查 200；路由由本次响应携带，
  不会误读并发请求的最新流量记录。
- **诊断隐私**：doctor 与控制台诊断字段也脱敏已有代理/PAC URL，避免把原有配置中的
  userinfo 或查询凭据打印出来。
- **真实浏览器**：点击→API→状态回显、失败撤销乐观开关、延迟轮询响应、认证失效、
  状态服务故障、剪贴板拒绝及直连验证结果。API 变更边界用专用 fixture，不做真实系统接管。

## 测试约束与隔离

- HTTP mock 使用现有 Hyper/Tokio，连接由 JoinSet 管理，fixture 丢弃时取消，不手写 HTTP 协议。
- TLS/证书测试使用 Rustls 官方 verifier 和既有 rcgen 签发路径，不手写 X.509 验证器。
- DOM 测试使用 jsdom + Node 内置 test runner，不手写 DOM 模拟器，不新增生产前端构建。
- Node 依赖精确固定在 package-lock，安装禁用 lifecycle scripts；CI 使用固定 SHA 的
  actions/setup-node，npm audit 阻断 high/critical，并纳入 Dependabot。
- npm 与应用状态只写隔离目录；不会安装真实根证书、接管真实 PAC、修改真实 Git 配置或自启动。
- npm/Go 用实际持久化文件快照及原生 CLI；pip 复用原生文件选择与 Python configparser，
  内容经 Rust 的同一 durable atomic-write 持久化。Windows npm 不再经过 cmd.exe 解释 URL。
- Linux runtime 误识别测试给子进程清空 PATH，防止错误分支打开真实浏览器（含 WSL opener）。
- HTTP 回归不依赖公网响应。Linux 启动用例与原有 CLI 启动测试一样，后台测速可能启动，
  但测试只等待 loopback health，不依赖其结果；退出由 RAII 子进程 guard 管理。
- 所有网络测试都有请求/测试截止时间，不使用固定大文件实网下载。
- R1 本轮维护契约为“新签发证书至少还有 60 天可用期”；这是显式的测试策略，不是声称 TLS
  标准要求 60 天。将来调整签发/自动轮换策略时需一起评估该契约。
- R8 fixture 每次只分配/复用 16 KiB，通过流生成 8 MiB；512 KiB 的输出预算含连接器预取余量。
  同时要求及时结束，避免未做大小限制却仅靠总超时“通过”。
- R9 8 秒预算允许 1 秒调度余量，13 秒为测试防挂死兜底；大文件转发有独立正向对照。

## 平台和验收边界

Linux PID 用例仅在 Linux 编译执行，进入已有 Ubuntu CI 矩阵。
当前 Windows 本地不能替代 Linux 的执行结果；没有为测试安装 WSL/虚拟机。

这些是代码/协议/DOM 回归，不替代真实桌面的证书信任、PAC、托盘、自启动、签名和异常恢复
验收。上述真机项目继续保留 TODO。
