# 真机验收清单（Milestone C）

`docs/roadmap.md` 里 Milestone C 的「完成真实桌面环境验收」一项，代码与 CI 都验不了：它依赖真实的登录桌面会话（Keychain 授权、GNOME 扩展、托盘、安装包）。本文件把它拆成可逐项打勾的步骤，每项给出**命令**、**期望输出**、**失败时的回滚**。

跑完三个平台、把下面的记录表填好，再去 `docs/roadmap.md` 把那一项改成 `[x]`。

## 通用准备

- [ ] 在目标机上取到与 tag 一致的产物（Release 附带 `SHA256SUMS.txt` 可校验；`v0.1.0-preview.10` 起均按此格式发布），或本地 `cargo build --release` 后直接用 `target/release/dev-accel`。
- [ ] 记录起点，确保不是「脏」状态：

  ```bash
  dev-accel doctor          # 期望：列出 Git / Docker / 遗留接管状态，均为未接管
  dev-accel restore         # 期望：无遗留配置可还原时直接返回成功
  ```

- [ ] 记下数据目录，后面要直接读 `runtime.json` / `state.json`：

  ```bash
  echo "${DEV_ACCEL_HOME:-（未设置，用平台默认目录）}"
  # macOS:  ~/Library/Application Support/dev-accel
  # Linux:  ~/.local/share/dev-accel
  # Windows: %LOCALAPPDATA%\dev-accel
  ```

- [ ] 启动并只做「接管」相关验证时用 `--no-tray`，避免托盘干扰；要验托盘时再去掉该参数。

  ```bash
  dev-accel serve --port 18080          # 期望：1.5s 内 /health 返回 200
  curl -s -o /dev/null -w '%{http_code}\n' http://127.0.0.1:18080/health
  ```

## macOS（Apple Silicon 与 Intel 各跑一遍）

在**登录的图形会话**里跑，不要在 SSH 会话里跑——Keychain 与网络设置的授权弹窗需要窗口服务器。

- [ ] **根证书安装进 Keychain**

  面板「日志与安全」→ 安装根证书，按提示输入管理员密码。

  ```bash
  security find-certificate -c "dev-accel Local Root CA" -a /Library/Keychains/System.keychain | grep -c "BEGIN CERTIFICATE"
  ```

  期望输出 `1`。再用「钥匙串访问」确认该证书的「信任」为「始终信任」。

  回滚：面板卸载根证书，或 `sudo security delete-certificate -c "dev-accel Local Root CA" /Library/Keychains/System.keychain`。

- [ ] **PAC 授权与生效**

  面板开启系统接管后：

  ```bash
  networksetup -getautoproxyurl Wi-Fi
  scutil --proxy | grep -E "ProxyAutoConfig(Enable|URLString)"
  ```

  期望：`Enabled: Yes`，`URL: http://127.0.0.1:18080/pac`；`scutil` 里 `ProxyAutoConfigEnable : 1`，URL 同上。若用的是「以太网」或雷雳网卡，把 `Wi-Fi` 换成 `networksetup -listallnetworkservices` 里的实际服务名。

  回滚：`networksetup -setautoproxyurl Wi-Fi ""`（或直接 `dev-accel restore`）。验证 `networksetup -getautoproxyurl Wi-Fi` 变成 `Enabled: No`。

- [ ] **菜单栏图标与「安全退出」**

  点菜单栏图标：期望左键直接打开 Web 面板，右键菜单有「重新测速 / 还原配置 / 安全退出」。点「安全退出」后：

  ```bash
  pgrep -fl dev-accel        # 期望：无输出
  ```

  同时 PAC 与 Git 配置应已回滚（见下面两项）。

- [ ] **SIGTERM 恢复**

  ```bash
  PID=$(pgrep -f "dev-accel serve" | head -1); kill -TERM "$PID"; sleep 3
  pgrep -fl dev-accel
  networksetup -getautoproxyurl Wi-Fi | head -1
  git config --global --get http.https://github.com.sslCAInfo
  launchctl getenv http_proxy
  ```

  期望：进程已退出；PAC 回到 `Enabled: No`；`git config` 与 `launchctl getenv` 均无输出（即接管时写入的值已被清除）。

  回滚（若出现残留）：`dev-accel restore`，仍不行则按下面对应的单项命令手工清。

- [ ] **Git `sslCAInfo` 与代理键的写入与回滚**

  接管期间：

  ```bash
  git config --global --get http.https://github.com.sslCAInfo   # 期望：指向 <数据目录>/ca/root-ca.crt
  git config --global --get http.https://github.com.proxy       # 期望：http://127.0.0.1:18080
  git ls-remote https://github.com/git/git HEAD | head -1       # 期望：能拿到 HEAD 哈希（走本地 MITM）
  ```

  还原后：

  ```bash
  git config --global --get http.https://github.com.sslCAInfo   # 期望：无输出
  ```

  回滚：`git config --global --unset-all http.https://github.com.sslCAInfo`、`--unset-all http.https://github.com.proxy`。

- [ ] **开机自启**

  ```bash
  launchctl print "gui/$(id -u)/io.github.longhun12346.dev-accel" | head -5
  ```

  期望：能打印出该 LaunchAgent 的状态（`state = running` 或 `not running`），说明 plist 已注册。若手工装过同名 plist 但不是本程序写的，程序会拒绝覆盖——这是预期行为，记一笔即可。

## Linux（GNOME 桌面会话）

需要 `gsettings`（GNOME）与 `p11-kit` 的 `trust` 命令；托盘还需要 AppIndicator 扩展。纯 X11/Wayland 都适用，但必须在桌面会话里跑。

- [ ] **`gsettings` PAC 接管与还原**

  ```bash
  gsettings get org.gnome.system.proxy mode
  gsettings get org.gnome.system.proxy autoconfig-url
  ```

  接管时期望：`'auto'` 与 `'http://127.0.0.1:18080/pac'`；还原后期望：`'none'` 与 `''`。

  回滚：`gsettings set org.gnome.system.proxy mode 'none'`、`gsettings set org.gnome.system.proxy autoconfig-url ''`。

- [ ] **p11-kit 用户信任锚点**

  ```bash
  trust list --filter=ca-anchors | grep -A2 "dev-accel"
  ls ~/.local/share/pki/trust/anchors/io.github.longhun12346.dev-accel.pem
  ```

  期望：`trust list` 能看到 `dev-accel Local Root CA`，且锚点文件存在（程序固定写这一个文件名，`XDG_DATA_HOME` 被改过时换个根目录找）。

  回滚：`trust anchor --remove ~/.local/share/pki/trust/anchors/io.github.longhun12346.dev-accel.pem`，或面板卸载根证书。

- [ ] **StatusNotifierItem 托盘**

  先确认扩展在位：`gnome-extensions list | grep -i appindicator`。没有就先装 `gnome-shell-extension-appindicator` 并重启会话。

  ```bash
  dbus-send --session --print-reply --dest=org.freedesktop.DBus /org/freedesktop/DBus \
    org.freedesktop.DBus.ListNames | grep -o "org.kde.StatusNotifierItem-[0-9]*" | head -3
  ```

  期望：至少出现一个 `org.kde.StatusNotifierItem-*`，且顶栏能看到图标、左键能弹出菜单。

  回滚：无需回滚；扩展缺失时托盘不显示属于环境问题，不是程序缺陷，记录到验收表备注即可。

- [ ] **systemd 用户自启动**

  ```bash
  systemctl --user is-enabled dev-accel.service    # 期望：enabled
  systemctl --user status dev-accel.service | head -4
  ```

  回滚：`systemctl --user disable --now dev-accel.service`。

- [ ] **SIGTERM 恢复与环境变量回滚**

  ```bash
  systemctl --user show-environment | grep -iE "^(http|https|all)_proxy"   # 记录接管时的值
  systemctl --user stop dev-accel.service; sleep 2
  gsettings get org.gnome.system.proxy mode
  systemctl --user show-environment | grep -iE "^(http|https|all)_proxy"   # 期望：接管时写入的项已消失
  ```

  期望：`mode` 回到 `'none'`，环境变量回到接管前的样子（原本就有的代理不要被动过）。

  回滚：`dev-accel restore`。

## Windows

> 2026-12-19 在 Windows 11 企业版 LTSC 24H2（10.0.26100）上按本清单验收通过（preview.11，记录见下表）。

- [x] **安装包（zip 便携包）启动**

  解压 `dev-accel-<tag>-windows-x86_64.zip`，双击 `dev-accel.exe`：期望无控制台黑框、托盘出现、浏览器自动打开带 token 的面板。

  ```powershell
  Get-Process dev-accel | Select-Object Id, StartTime
  ```

  回滚：托盘菜单「安全退出」。

- [x] **状态接口 Token**

  ```powershell
  $rt = Get-Content "$env:LOCALAPPDATA\dev-accel\runtime.json" -Raw | ConvertFrom-Json
  $token = ($rt.ui_url -split "token=")[1]
  Invoke-RestMethod -Headers @{ "X-Dev-Accel-Token" = $token } "http://127.0.0.1:18080/api/status" | ConvertTo-Json -Depth 3 | Select-Object -First 20
  ```

  期望：返回各生态节点 JSON；去掉 `X-Dev-Accel-Token` 头再请求应得 **403**（控制面守卫统一用 403 拒绝，不区分缺 token 与 token 不对）。

- [x] **Git 配置回滚**

  Windows 上 Git 接管写的是 `http.https://github.com.proxy`（指向本地网关），`sslCAInfo` 只在 macOS / Linux 的选路链路里使用：

  ```powershell
  git config --global --get http.https://github.com.proxy   # 接管期：http://127.0.0.1:18080
  # 退出程序后：
  git config --global --get http.https://github.com.proxy   # 期望：无输出
  ```

- [x] **异常退出恢复（看门狗）**

  ```powershell
  $rt = Get-Content "$env:LOCALAPPDATA\dev-accel\runtime.json" -Raw | ConvertFrom-Json
  Stop-Process -Id $rt.pid -Force; Start-Sleep -Seconds 8   # 只杀主进程，别按名字连看门狗一起杀
  git config --global --get http.https://github.com.proxy
  (Get-ItemProperty 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Internet Settings').AutoConfigURL
  ```

  期望：强杀主进程后，看门狗子进程在若干秒内把 Git 配置与系统代理还原；两条命令应均无输出，且 `Get-Process dev-accel` 为空。

  回滚：`dev-accel restore`。

- [x] **`scripts/e2e-live.ps1` 全量跑通**

  ```powershell
  cargo build --release
  pwsh -File scripts\e2e-live.ps1 -ExePath target\release\dev-accel.exe -Port 18098
  ```

  期望：逐项打印 `[PASS]`（秒开启动、后台探活产出可用节点、`/api/verify` 通过、状态接口二次读取一致），脚本正常退出且不留 `dev-accel` 进程。任何一项 `[FAIL]` 都贴完整输出到验收记录里。
  若本机已有常驻实例（占用同一个 `%LOCALAPPDATA%\dev-accel`），先设 `$env:DEV_ACCEL_HOME="$env:TEMP\da-live"` 用隔离数据目录跑，避免单实例锁冲突。

- [ ] **Docker manifest 拉取**

  在交付了 `daemon.json` 的机器上：

  ```powershell
  docker pull ghcr.io/homebrew/core/hello:latest
  ```

  期望：镜像层经本地网关转发成功，面板日志里能看到对应的 registry 转发记录。

  回滚：把 `daemon.json` 里由本程序写入的 `registry-mirrors` 删掉并重启 Docker Desktop。

  > 本机验收时 Docker Desktop 守护进程未运行，`docker pull` 未执行；网关侧 `/v2/library/hello-world/manifests/latest` 已由 `e2e-live.ps1` 第 6 项验证（200，11062 B）。

## 验收记录

| 平台 | 系统版本 | 桌面环境 | 日期 | 结果 | 备注 |
| --- | --- | --- | --- | --- | --- |
| macOS（arm64） | | | | | |
| macOS（x86_64） | | | | | |
| Linux（GNOME，Wayland） | | | | | |
| Linux（GNOME，X11） | | | | | |
| Windows 11 | 企业版 LTSC 24H2（10.0.26100） | 资源管理器桌面会话 + 托盘 | 2026-12-19 | 通过（Docker pull 未跑） | preview.11 zip（3497855 字节，sha256 `144409c8…`）；`e2e-live.ps1` 6/6（启动 159 ms，直连探活 229 ms，`/api/verify` 200，Range 206，`/v2/` manifest 200 / 11062 B）；强杀主进程 10 s 内看门狗还原 Git proxy 与 PAC 并清掉 `runtime.json`；面板文案为「两段式实测 / 实测吞吐」；选路 5/5，页面经网关 200（1.5 s），`git ls-remote` 10.6 s。13:12–13:13 遇整段封锁窗口页面 502（已知限制），恢复后正常。Docker Desktop 守护进程未运行，故 `docker pull` 未执行 |

三项全过后：

- [ ] 把上面的记录表填完，截图/日志放在 `docs/acceptance/`（可选）。
- [ ] 修改 `docs/roadmap.md` 中「完成真实桌面环境验收」为 `[x]`，并在该条下补一行「验收记录见 `docs/desktop-acceptance.md`」。
- [ ] 若验收中发现缺陷，先在 `docs/regression-tests.md` 补一条回归项（能自动化的一律补到 `tests/`），再修。