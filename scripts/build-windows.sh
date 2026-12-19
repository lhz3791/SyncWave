#!/usr/bin/env bash
# 上传构建所需的原生源码，保留构建机 target 缓存；不上传 .git、个人配置或 dist。
set -euo pipefail
cd "$(dirname "$0")/.."
: "${WIN_HOST:?请设置 WIN_HOST 为已验证的 SSH 主机别名或 user@host}"
opts=(-o BatchMode=yes -o ConnectTimeout=10 -o StrictHostKeyChecking=yes)
if [[ -n ${SSH_KEY:-} ]]; then opts+=(-i "$SSH_KEY"); fi
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
version=$(awk -F'"' '/^version = / {print $2; exit}' src-tauri/Cargo.toml)
setup="SyncWave_${version}_x64-setup.exe"
tar -czf "$tmp/src.tar.gz" LICENSE src-tauri/{Cargo.toml,Cargo.lock,build.rs,windows.rc,windows.manifest,icons,src,examples} scripts/{package-windows.ps1,installer.nsi}
ssh "${opts[@]}" "$WIN_HOST" 'powershell -NoProfile -Command "New-Item -ItemType Directory -Force C:\syncwave\app | Out-Null"'
scp -q "${opts[@]}" "$tmp/src.tar.gz" "$WIN_HOST:C:/syncwave/src.tar.gz"
ssh "${opts[@]}" "$WIN_HOST" 'cmd /C "cd /d C:\syncwave\app && tar -xzf ..\src.tar.gz && powershell -NoProfile -ExecutionPolicy Bypass -File scripts\package-windows.ps1"'
mkdir -p dist
for file in "$setup" SyncWave_portable.exe; do
  scp -q "${opts[@]}" "$WIN_HOST:C:/syncwave/app/dist/$file" "$tmp/$file"
done
mv "$tmp/$setup" "$tmp/SyncWave_portable.exe" dist/
ls -lh "dist/$setup" dist/SyncWave_portable.exe
