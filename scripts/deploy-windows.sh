#!/usr/bin/env bash
# 部署到指定的 Windows 主机：静默安装，配置专用网络防火墙和自启，在交互会话中启动。
#
# 用法：
#   scripts/build-windows.sh      # 先打包
#   CONFIRM_DEPLOY=yes scripts/deploy-windows.sh   # 确认当前版本安装包和目标主机后部署
#
# 环境变量：WIN_HOST、SSH_KEY（可选）
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
: "${WIN_HOST:?请设置 WIN_HOST 为已验证的 SSH 主机别名或 user@host}"
[[ ${CONFIRM_DEPLOY:-} == yes ]] || { echo '部署将停止旧进程并修改自启和防火墙，请先确认目标和传输状态。' >&2; exit 1; }
SSH_OPTS=(-o BatchMode=yes -o ConnectTimeout=10 -o StrictHostKeyChecking=yes)
if [[ -n ${SSH_KEY:-} ]]; then SSH_OPTS+=(-i "$SSH_KEY"); fi

ssh_run() { ssh "${SSH_OPTS[@]}" "$WIN_HOST" "$@"; }
scp_to() { scp -q "${SSH_OPTS[@]}" "$1" "$WIN_HOST:$2"; }

version=$(awk -F'"' '/^version = / {print $2; exit}' "$ROOT/src-tauri/Cargo.toml")
SETUP="$ROOT/dist/SyncWave_${version}_x64-setup.exe"
[ -f "$SETUP" ] || { echo "dist/ 里没有 setup exe，先跑 scripts/build-windows.sh" >&2; exit 1; }

echo "==> [1/2] 上传安装包 $(basename "$SETUP")"
ssh_run 'powershell -NoProfile -Command "New-Item -ItemType Directory -Force C:\syncwave\install | Out-Null"' >/dev/null
scp_to "$SETUP" 'C:/syncwave/install/setup.exe'

echo "==> [2/2] 静默安装并在交互会话启动"
PS="$(mktemp /tmp/syncwave-deploy-XXXXXX.ps1)"
trap 'rm -f "$PS"' EXIT
printf '\xef\xbb\xbf' > "$PS"
cat >> "$PS" <<'PS1'
$ErrorActionPreference = 'Stop'
$setup = 'C:\syncwave\install\setup.exe'
$exe = "$env:LOCALAPPDATA\SyncWave\syncwave.exe"

# 不强制终止老版本，避免两套程序争用同一个身份和端口。
if (Get-Process datashare -ErrorAction SilentlyContinue) { throw 'Quit the legacy DataShare app first' }
Get-Process syncwave -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
Start-Sleep -Seconds 1
$p = Start-Process -FilePath $setup -ArgumentList '/S' -PassThru -Wait
"INSTALL_EXIT=" + $p.ExitCode
if (-not (Test-Path $exe)) { throw 'install failed: exe not found' }

# 防火墙放行（程序级，入站）
if (-not (Get-NetFirewallRule -DisplayName 'SyncWave' -ErrorAction SilentlyContinue)) {
  New-NetFirewallRule -DisplayName 'SyncWave' -Direction Inbound -Program $exe -Action Allow -Profile Private | Out-Null
}

# settings.json：无 BOM（PS5.1 的 Set-Content -Encoding UTF8 会写 BOM，用 WriteAllText）
$dir = Join-Path $env:APPDATA 'syncwave'
$legacy = Join-Path $env:APPDATA 'datashare'
$hasLegacy = (Test-Path (Join-Path $legacy 'identity.json') -PathType Leaf) -or (Test-Path (Join-Path $legacy 'instance.lock') -PathType Leaf)
if ($hasLegacy -and !(Test-Path (Join-Path $dir 'identity.json'))) { $dir = $legacy }
New-Item -ItemType Directory -Force $dir | Out-Null
$cfgPath = Join-Path $dir 'settings.json'
$json = '{"autostart": true}'
if (Test-Path $cfgPath) {
  try {
    $cfg = ((Get-Content $cfgPath -Raw) -replace "^\uFEFF", '') | ConvertFrom-Json
    if ($cfg) { $cfg | Add-Member -NotePropertyName autostart -NotePropertyValue $true -Force; $json = $cfg | ConvertTo-Json -Depth 5 }
  } catch { throw 'Invalid settings.json; refusing to overwrite' }
}
[IO.File]::WriteAllText($cfgPath, $json, (New-Object Text.UTF8Encoding($false)))

# SSH 会话在 session 0，托盘应用必须用「交互式登录」计划任务拉起到 console 会话
$action = New-ScheduledTaskAction -Execute $exe
$principal = New-ScheduledTaskPrincipal -UserId "$env:COMPUTERNAME\$env:USERNAME" -LogonType Interactive
Register-ScheduledTask -TaskName 'SyncWaveLaunch' -Action $action -Principal $principal -Force | Out-Null
Start-ScheduledTask -TaskName 'SyncWaveLaunch'
for ($i = 0; $i -lt 20; $i++) {
  Start-Sleep -Milliseconds 300
  if (Get-Process syncwave -ErrorAction SilentlyContinue) { break }
}
Unregister-ScheduledTask -TaskName 'SyncWaveLaunch' -Confirm:$false

$proc = Get-Process syncwave -ErrorAction SilentlyContinue
if (-not $proc) { throw 'syncwave not running after launch' }
$proc | ForEach-Object { "RUNNING pid=" + $_.Id + " session=" + $_.SessionId + " mem=" + [math]::Round($_.WorkingSet64/1MB,1) + "MB" }
Get-NetTCPConnection -LocalPort 41830 -State Listen -ErrorAction SilentlyContinue |
  ForEach-Object { "LISTEN=" + $_.LocalAddress + ":" + $_.LocalPort }
"RUN_KEY=" + (Get-ItemProperty 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run' -Name SyncWave -ErrorAction SilentlyContinue).SyncWave
PS1
scp_to "$PS" 'C:/syncwave/deploy.ps1'
rm -f "$PS"
ssh_run 'powershell -NoProfile -ExecutionPolicy Bypass -File C:\syncwave\deploy.ps1' \
  | sed -u 's/\r$//' | tail -n 20
