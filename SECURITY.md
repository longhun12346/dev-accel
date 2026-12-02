# 安全政策 (Security Policy)

`dev-accel` 涉及本地受限 CA 证书与代理转发，因此我们将**安全边界与透明度**视为最高优先级。

## 核心安全设计

1. **不做全局 MITM 代理**
   - 动态 PAC 仅匹配 5 个公开 GitHub 资产域名（`github.com`、`raw.githubusercontent.com`、`objects.githubusercontent.com`、`codeload.github.com`、`release-assets.githubusercontent.com`），其他域名全部 `DIRECT`。
   - 对非白名单域名的 HTTPS `CONNECT` 请求严格执行纯 TCP 透传，绝不解密流量。
2. **密码学级别的白名单锁定（X.509 Name Constraints）**
   - 本地两级 CA 的中间证书通过 `Name Constraints` 锁死在上述 5 个白名单域名，且 Root CA 私钥**不落盘**，从密码学层面杜绝越权签发其他网站证书。
   - Windows 使用 `CurrentUser\Root`。macOS 使用当前用户的默认钥匙串与用户信任域，在登录会话中授权。Linux 使用用户级 `p11-kit trust` 锚点目录。控制台按本机根证书的指纹卸载。macOS 和 Linux 的中间私钥、运行状态文件以仅当前用户可读写的权限创建。
3. **敏感凭证与写操作强制直连**
   - 任何携带 `Authorization`、`Proxy-Authorization`、`Cookie`、`X-GitHub-Token` 的请求，以及 `git-receive-pack`（`git push`）写操作，均**强制直连**，绝不经过第三方公共加速站。逐跳认证头及 `Connection` 指定的头不会发给上游。
   - Git 默认直连；社区 Git 镜像仅适用于 config.json 显式选中的公开仓库。私有仓库不要加入该列表。镜像可修改 refs，重要仓库请验证签名或保持直连。
4. **本地控制 API 防 CSRF**
   - 网关默认仅监听 `127.0.0.1`，所有状态变更类 `POST /api/*` 接口均强制校验启动时生成的 128-bit 随机 `X-Dev-Accel-Token`。
5. **三层可逆回滚**
   - 仅当系统当前配置值仍等于本程序写入值时才执行还原，绝不覆盖用户在运行期手工修改的代理配置。
6. **不信任上游鉴权与跳转目标**
   - Registry Token、Blob 跳转及 DNS 解析后的连接地址均校验公共网络边界，拒绝私有、loopback、link-local 等地址及 HTTPS 降级；受信配置的本机 Registry 限同一 origin。
7. **日志与发布供应链**
   - URL query 和 userinfo 不进入日志；日志最多保留 7 份。第三方 Actions 固定 commit SHA，CI 检查 RustSec 与 CodeQL，发布只接受 main 中与 Cargo 版本匹配的 Tag，上传由 release 环境审批。

## 报告安全漏洞

如果你发现了任何安全隐患（例如凭证泄露路径、白名单绕过、本地提权或 CSRF 绕过），请**不要**直接在公开 Issue 中披露利用细节，请通过 GitHub Security Advisory（Private Vulnerability Reporting）联系维护者。我们将在 48 小时内响应并尽快发布修复版本。
