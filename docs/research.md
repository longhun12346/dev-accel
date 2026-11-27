# 公共加速源与本地接入调研记录

> 调研时间：2026-11-27  
> 调研方式：本机（Windows）真实网络并发探测 + 协议链路实测

---

## 一、GitHub 公共加速源调研

### 1.1 初筛（25 个历史常见加速源）

测试目标：
- **Release**：`https://github.com/cli/cli/releases/download/v2.40.0/gh_2.40.0_checksums.txt`（1760B）
- **Raw**：`https://raw.githubusercontent.com/octocat/Hello-World/master/README`（13B）
- **Git Refs**：`https://github.com/octocat/Hello-World.git/info/refs?service=git-upload-pack`（270630B）

实测结果分类：
- **全能力初步通过（8 个）**：
  - `https://gh-proxy.com/`
  - `https://gh.dpik.top/`
  - `https://edgeone.gh-proxy.com/`
  - `https://ghfast.top/`
  - `https://gh.chjina.com/`
  - `https://ghfile.geekertao.top/`
  - `https://gh.catmak.name/`
  - `https://cdn.gh-proxy.com/`
- **仅支持文件下载，不支持 Git（2 个）**：
  - `https://hk.gh-proxy.com/`（Git 返回 `302` 超时）
  - `https://gh.nxnow.top/`（Git 超时）
- **仅支持 Raw（1 个）**：
  - `https://ghproxy.net/`
- **典型异常 / 假阳性（需内核重点防坑）**：
  - `https://gh.con.sh/`：三个请求均返回 `HTTP 200`，但响应体均为 `48B` 静态提示页（**假阳性**）。
  - `https://gh.ddlc.top/`：返回 `HTTP 429`（限流）。
  - `https://gh.xmly.dev/`、`https://git.886.be/`：Cloudflare `530` / `522` 回源失败。
  - 其余不可达或报错的常见源（含两轮探测中的 `ghp.ci`、`gh.llkk.cc`、`ghproxy.cc`、`gh.jasonzeng.dev`、`gh.xxooo.cf`、`hub.gitmirror.com`、`github.moeyy.xyz`、`github.site`、`github.store`、`gh.b52m.cn`、`mirror.ghproxy.com`、`kkgithub.com`、`bgithub.xyz`、`gitclone.com`）均不可用。

### 1.2 深测（Range + ~1MB 吞吐 + 真实 `git clone --depth 1`）

对初筛通过的 8 个节点进行深度实测（测试文件：`jq-windows-amd64.exe` 985KB；仓库：`octocat/Hello-World.git`）：

| 镜像源 | Range (`0-1023`) | 文件吞吐 (985KB) | 真实 `git clone --depth 1` | 综合评价 |
| :--- | :--- | :--- | :--- | :--- |
| `https://gh-proxy.com/` | `206` (1024B) | **0.54 MB/s** (1.74s) | **OK (1.82s)** | 综合最优 |
| `https://edgeone.gh-proxy.com/` | `206` (1024B) | **0.41 MB/s** (2.28s) | OK (4.64s) | 下载快 |
| `https://gh.dpik.top/` | `206` (1024B) | **0.35 MB/s** (2.68s) | **OK (2.32s)** | 均衡稳定 |
| `https://ghfile.geekertao.top/` | `206` (1024B) | **0.34 MB/s** (2.79s) | **OK (2.09s)** | 均衡稳定 |
| `https://gh.chjina.com/` | `206` (1024B) | 0.19 MB/s (5.01s) | OK (2.74s) | 备选 |
| `https://ghfast.top/` | `206` (1024B) | 0.13 MB/s (7.33s) | OK (3.15s) | 备选 |
| `https://gh.catmak.name/` | `206` (1024B) | 0.12 MB/s (7.84s) | OK (5.48s) | 偏慢 |
| `https://cdn.gh-proxy.com/` | `206` (1024B) | 0.38 MB/s (2.45s) | **FAIL (6.0s)** | 仅适合下载 |

### 1.3 对架构设计的关键启示

1. **探活防假阳性**：绝不能只判断 `HTTP 200`，必须校验响应体长度/特征（如 Release 校验内容特征或 SHA256，Git 校验 `Content-Type: application/x-git-upload-pack-advertisement` 与首行 `# service=git-upload-pack`）。
2. **能力标签细分**：存在“能下文件不能 `git clone`”甚至“能过 `GET info/refs` 但 `POST git-upload-pack` 失败”的节点（如 `cdn.gh-proxy.com`），候选池必须按能力细分并支持运行期失败降级。
3. **吞吐评分**：各节点吞吐差距达 4.5 倍，下载类能力需结合吞吐速率评分，而非仅看 TTFB。
4. **Windows Git 接入确认**：本机 Git for Windows 默认 `http.sslbackend=schannel`，且用户可能配置了 `gh auth git-credential`。采用 **方案 A（`http.https://github.com.proxy` + 本地代理）** 可直接复用系统证书信任链，且代理层识别 `Authorization` 头后强制直连，对私有仓库与现有凭证工具干扰最小。

---

## 二、Docker 公共镜像源调研

### 2.1 25 个历史常见 Docker 镜像源全链路实测

测试条件：使用标准 Docker Client `User-Agent`（`docker/27.3.1 ...`），完整走通 `/v2/` → `Token 获取` → `Manifest (library/hello-world)` → `Blob 下载`（并在跟随 `302` 重定向时**显式剥离 `Authorization` 头**）。

#### 可用节点（6 个，全部完整走通 Blob 下载）

| Docker 镜像源 | `/v2/` 认证模式 | Blob 传输方式 | 总耗时 | 备注 |
| :--- | :--- | :--- | :--- | :--- |
| `https://docker.1ms.run` | `401` (自有 Token 服务) | `302 -> cloudfront-docker-cf.m...` | **2.9s** | 响应最快 |
| `https://docker.1panel.live` | `200` (后端代持 Token) | `direct` 直出 | **5.5s** | 需标准 Docker UA |
| `https://docker.m.daocloud.io` | `401` (自有 Token 服务) | `302 -> image-mirror.r2.daocloud...` | 6.8s | 存在部分镜像白名单机制 |
| `https://hub.1panel.dev` | `200` (后端代持 Token) | `direct` 直出 | 7.8s | 1Panel 系节点 |
| `https://docker.xuanyuan.me` | `401` (反代官方 Token) | `302 -> docker.1panel.live` | 9.3s | 需标准 Docker UA |
| `https://dockerproxy.net` | `200` (后端代持 Token) | `direct` 直出 | 9.7s | 稳定 |

#### 异常与失效节点
- **触发限流 (`429`)**：`docker.1panel.top`、`docker.amingg.com`、`docker.shootchat.top`（3 个）。
- **假阳性 (`200` 但非合法 JSON Manifest)**：`docker.imgdb.de`（1 个）。
- **完全不可达/超时**：其余 15 个历史常见公共源均已失效。

### 2.2 实测验证的 3 个关键协议细节（决定本地 Docker 网关实现）

1. **必须显式处理 `302` 重定向并剥离 `Authorization` 头**
   - 未剥离 `Authorization` 时，`daocloud` 和 `1ms.run` 在拉 Blob 时全部返回 `403`（对象存储预签名 URL 拒绝额外 Auth 头）；剥离后两者全部 `200 OK`。
   - **网关实现策略**：本地 HTTP Registry 网关在转发 Blob 请求时，若上游返回 `302`/`307`，可以直接把 `Location` 透传给 Docker Daemon（由 Daemon 自行无 Auth 下载），或者由本地网关剥离 `Authorization` 后代理流式回传。
2. **必须透传/保持标准 Docker `User-Agent`**
   - `docker.xuanyuan.me` 和 `docker.1panel.live` 对非 Docker UA（如 `Python-urllib`）直接返回 `MANIFEST_403`；换用标准 `docker/27.3.1` UA 后全部正常返回 `200 OK`。
   - 调度内核在做 Docker 节点探活时，也必须携带标准 Docker UA。
3. **统一 Token 代持实现无缝容灾**
   - 可用节点同时存在“401 自有 realm”和“200 免 Token”两类。本地网关对本机 Docker Daemon 统一暴露免认证（`/v2/` 直接返回 `200 OK`），由本地网关在后台按上游节点独立维护 Bearer Token 缓存，这样单节点失败时可在后台透明切换其他上游，无需客户端重新认证。


---

## 三、语言包管理器生态调研（PyPI / npm / Cargo / Go）

### 3.1 四大生态国内镜像源本机实测

| 生态 | 镜像源 | 实测结果（状态码 / 耗时 / 大小） | 接入方式（均免 MITM） |
| :--- | :--- | :--- | :--- |
| **PyPI (`pip`/`uv`)** | Official (`pypi.org`) | `200` / 2.45s / 82KB | `pip.ini` (`%APPDATA%\pip\pip.ini`) 或 `UV_INDEX_URL` |
| | **Aliyun** (`mirrors.aliyun.com/pypi/simple/`) | `200` / **0.98s** / 60KB | 最快 |
| | Tencent (`mirrors.cloud.tencent.com/pypi/simple/`) | `200` / 1.12s / 60KB | 备选 |
| | Tsinghua (`pypi.tuna.tsinghua.edu.cn/simple/`) | `200` / 1.60s / 60KB | 备选 |
| | USTC (`pypi.mirrors.ustc.edu.cn/simple/`) | `200` / 1.77s / 60KB | 备选 |
| | Huawei (`repo.huaweicloud.com/...`) | `200` / 2.67s / 63KB | 偏慢 |
| **npm / pnpm** | Official (`registry.npmjs.org`) | `200` / 1.73s / 1.6KB | `~/.npmrc` (`registry=...`) |
| | **Tencent** (`mirrors.cloud.tencent.com/npm/`) | `200` / **1.09s** / 2.0KB | 最快 |
| | Huawei (`repo.huaweicloud.com/repository/npm/`) | `200` / 1.88s / 1.6KB | 备选 |
| | npmmirror (`registry.npmmirror.com`) | `TIMEOUT` | 偶发波动，需测速容灾 |
| **Cargo (`crates.io`)** | Official (`index.crates.io`) | `200` / 8.01s / 130KB | `~/.cargo/config.toml` (`source.crates-io.replace-with`) |
| | **Aliyun** (`mirrors.aliyun.com/crates.io-index/`) | `200` / **0.17s** / 164KB | 极快（提速 ~47x） |
| | USTC (`mirrors.ustc.edu.cn/crates.io-index/`) | `200` / 0.57s / 164KB | 备选 |
| | Tsinghua (`mirrors.tuna.tsinghua.edu.cn/crates.io-index/`) | `200` / 0.78s / 164KB | 备选 |
| | rsproxy (`rsproxy.cn/index/`) | `200` / 4.02s / 164KB | 偏慢 |
| **Go Proxy** | Official (`proxy.golang.org`) | `200` / 1.36s / 191B | `go env -w GOPROXY=...` |
| | **Aliyun** (`mirrors.aliyun.com/goproxy`) | `200` / **0.13s** / 52B | 极快（提速 ~10x） |
| | goproxy.cn (`goproxy.cn`) | `200` / 2.05s / 51B | 备选 |
| | goproxy.io (`goproxy.io`) | `403` / 1.16s | 不可用 |

### 3.2 关键结论

1. **同样存在节点波动**：即便是传统认为“绝对稳定”的 `registry.npmmirror.com` 和 `goproxy.io`，本次实测也出现了超时和 `403`，说明 `dev-accel` 的**本机实测优选**对语言包管理器同样有实际价值。
2. **加速收益巨大**：以 Cargo 为例，官方源耗时 8.01s，阿里云 sparse index 仅 0.17s（提速近 50 倍）；Go Proxy 官方 1.36s，阿里云 0.13s（提速 10 倍）。
3. **收敛后的落地边界**：纯环境变量型（如 `GOPROXY`、`UV_INDEX_URL`）可作为内置轻量开关安全接管；重配置文件型（如 `pip.ini`、`.npmrc`、`.cargo/config.toml`）不做自动改写，仅在 Web 面板提供本机测速结果与一键复制配置建议。

---

## 四、其他高频开发者生态摸底（HF / Rustup / 二进制镜像 / Flutter / Maven）

| 生态 | 官方直连 | 国内镜像实测 | 接入方式（全免 MITM） |
| :--- | :--- | :--- | :--- |
| **Hugging Face** | `000` (完全不可达) | `hf-mirror.com` (`200`, 1.88s) | `HF_ENDPOINT` 环境变量 |
| **Rustup** | `000` (4s 超时) | 清华 **`0.21s`** (797KB)、中科大 `0.75s` | `RUSTUP_DIST_SERVER` / `RUSTUP_UPDATE_ROOT` |
| **Electron 等独立二进制** | `000` (8s 超时) | `cdn.npmmirror.com/binaries/...` (**`0.58s`**) | `ELECTRON_MIRROR`、`PLAYWRIGHT_DOWNLOAD_HOST` 等 |
| **Flutter / Dart Pub** | `200` (4.51s) | 清华 **`0.15s`**、CFUG `0.49s` | `PUB_HOSTED_URL`、`FLUTTER_STORAGE_BASE_URL` |
| **Maven Central** | `200` (1.57s) | 阿里云 **`0.71s`**、腾讯云 `1.23s` | `~/.m2/settings.xml` |
