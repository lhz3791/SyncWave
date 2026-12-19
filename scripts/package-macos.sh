#!/usr/bin/env bash
# 在 macOS 本机为当前架构打包。未提供开发者证书时仅做 ad-hoc 签名。
set -euo pipefail
cd "$(dirname "$0")/.."
cargo build --release --locked --manifest-path src-tauri/Cargo.toml
version=$(awk -F'"' '/^version = / {print $2; exit}' src-tauri/Cargo.toml)
root=$(mktemp -d)
trap 'rm -rf "$root"' EXIT
app="$root/SyncWave.app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources" dist
install -m755 src-tauri/target/release/syncwave "$app/Contents/MacOS/syncwave"
cp src-tauri/icons/icon.icns "$app/Contents/Resources/SyncWave.icns"
cp LICENSE "$app/Contents/Resources/LICENSE.txt"
cp THIRD-PARTY-NOTICES.txt "$app/Contents/Resources/"
plist="$app/Contents/Info.plist"
plutil -create xml1 "$plist"
plutil -insert CFBundleName -string SyncWave "$plist"
plutil -insert CFBundleExecutable -string syncwave "$plist"
plutil -insert CFBundleIconFile -string SyncWave.icns "$plist"
plutil -insert CFBundleIdentifier -string com.syncwave.desktop "$plist"
plutil -insert CFBundlePackageType -string APPL "$plist"
plutil -insert CFBundleShortVersionString -string "$version" "$plist"
plutil -insert CFBundleVersion -string "$version" "$plist"
plutil -insert LSUIElement -bool YES "$plist"
plutil -insert NSHighResolutionCapable -bool YES "$plist"
plutil -insert NSLocalNetworkUsageDescription -string '在局域网中发现配对设备并同步剪贴板。' "$plist"
plutil -insert NSBonjourServices -array "$plist"
plutil -insert NSBonjourServices.0 -string '_datashare._tcp' "$plist"
codesign --force --sign "${CODESIGN_IDENTITY:--}" "$app"
ditto "$app" dist/SyncWave.app
ln -s /Applications "$root/Applications"
hdiutil create -ov -volname SyncWave -srcfolder "$root" -format UDZO "dist/SyncWave_${version}_$(uname -m).dmg"
