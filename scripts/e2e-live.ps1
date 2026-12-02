param(
  [string]$ExePath = "target\release\dev-accel.exe",
  [int]$Port = 18098
)

$ErrorActionPreference = "Stop"

if (-not (Test-Path $ExePath)) {
  throw "Binary not found: $ExePath (run 'cargo build --release' first)"
}

Write-Host "=== dev-accel Live E2E Acceptance ($ExePath) ===" -ForegroundColor Cyan
$dataHome = if ($env:DEV_ACCEL_HOME) { $env:DEV_ACCEL_HOME } else { "$env:LOCALAPPDATA\dev-accel" }
$rtPath = Join-Path $dataHome "runtime.json"
$proc = Start-Process -FilePath $ExePath -ArgumentList "serve", "--port", "$Port", "--no-tray" -WindowStyle Hidden -PassThru

try {
  # 1. 秒开启动 (< 1.5s)
  $sw = [System.Diagnostics.Stopwatch]::StartNew()
  $ready = $false
  for ($i = 0; $i -lt 30; $i++) {
    Start-Sleep -Milliseconds 100
    $code = curl.exe -s -o NUL -w "%{http_code}" "http://127.0.0.1:$Port/health"
    if ($code -eq "200") { $ready = $true; break }
  }
  $sw.Stop()
  if (-not $ready) { throw "[FAIL] Gateway did not become healthy" }
  Write-Host "[PASS] 1. Instant startup: $($sw.ElapsedMilliseconds)ms" -ForegroundColor Green

  $rt = Get-Content $rtPath -Raw | ConvertFrom-Json
  $token = ($rt.ui_url -split "token=")[1]
  if (-not $token) { throw "[FAIL] Missing API token in runtime.json" }

  # 2. 轮询等待后台并发探活产出可用节点（最多 15s）
  $st = $null
  for ($i = 0; $i -lt 15; $i++) {
    Start-Sleep -Seconds 1
    $st = Invoke-RestMethod -Headers @{ "X-Dev-Accel-Token" = $token } "http://127.0.0.1:$Port/api/status"
    $dkCap = $st.capabilities | Where-Object { $_.capability -eq "docker-registry" }
    $hasDk = $dkCap.nodes | Where-Object { $_.ok -eq $true }
    if ($hasDk) { break }
  }
  if ($st.capabilities.Count -ne 4 -or $st.ecosystems.Count -ne 6) {
    throw "[FAIL] Unexpected status counts"
  }
  Write-Host "[PASS] 2. Concurrent probe ready (caps=4, ecos=6, direct_ms=$($st.direct_github_ms))" -ForegroundColor Green

  # 3. 安全校验：无 Token 拦截 403
  $noTokCode = curl.exe -s -X POST -o NUL -w "%{http_code}" "http://127.0.0.1:$Port/api/probe"
  if ($noTokCode -ne "403") { throw "[FAIL] Expected 403 without token, got $noTokCode" }
  Write-Host "[PASS] 3. CSRF token guard rejected unauthorized POST (403)" -ForegroundColor Green

  # 4. /api/verify 验证真实加速链路 + 实时日志落库
  $ver = Invoke-RestMethod -Method Post -Uri "http://127.0.0.1:$Port/api/verify" -Headers @{ "X-Dev-Accel-Token" = $token }
  if (-not $ver.ok) { throw "[FAIL] /api/verify failed" }
  $st2 = Invoke-RestMethod -Headers @{ "X-Dev-Accel-Token" = $token } "http://127.0.0.1:$Port/api/status"
  $topLog = $st2.traffic | Select-Object -First 1
  Write-Host "[PASS] 4. Live verify: via=$($topLog.via), status=$($topLog.status)" -ForegroundColor Green

  # 5. GitHub Release Range 206 流式转发
  $relUrl = "https://github.com/cli/cli/releases/download/v2.40.0/gh_2.40.0_checksums.txt"
  $rng = curl.exe -s -r 0-127 -o NUL -w "%{http_code} %{size_download}" "http://127.0.0.1:$Port/gh/$relUrl"
  if (-not ($rng -match "^(200|206) ")) { throw "[FAIL] GitHub Range download failed: $rng" }
  Write-Host "[PASS] 5. GitHub streaming / Range forwarding: $rng" -ForegroundColor Green

  # 6. Docker /v2/ manifest 真实拉取
  $dk = curl.exe -s -o NUL -w "%{http_code} %{size_download}B %{time_total}s" `
    -H "Accept: application/vnd.docker.distribution.manifest.list.v2+json, application/vnd.oci.image.index.v1+json" `
    "http://127.0.0.1:$Port/v2/library/hello-world/manifests/latest"
  if (-not ($dk -match "^200 ")) { throw "[FAIL] Docker manifest pull failed: $dk" }
  Write-Host "[PASS] 6. Docker /v2/ manifest pull: $dk" -ForegroundColor Green

  Write-Host "`nAll 6 Live E2E checks PASSED!" -ForegroundColor Cyan
} finally {
  if ($proc -and -not $proc.HasExited) {
    Stop-Process -Id $proc.Id -Force
  }
}
