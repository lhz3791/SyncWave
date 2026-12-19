#!/usr/bin/env bash
# Debian / Ubuntu，使用系统 GTK、GLib 和桌面 StatusNotifierItem 服务。
set -euo pipefail
umask 022
cd "$(dirname "$0")/.."
cargo build --release --locked --manifest-path src-tauri/Cargo.toml
version=$(awk -F'"' '/^version = / {print $2; exit}' src-tauri/Cargo.toml)
arch=$(dpkg --print-architecture)
root=$(mktemp -d)
trap 'rm -rf "$root"' EXIT
mkdir -p dist "$root/DEBIAN" "$root/usr/share/applications"
install -Dm755 src-tauri/target/release/syncwave "$root/usr/bin/syncwave"
install -Dm644 LICENSE "$root/usr/share/doc/syncwave/copyright"
install -Dm644 THIRD-PARTY-NOTICES.txt "$root/usr/share/doc/syncwave/THIRD-PARTY-NOTICES.txt"
install -Dm644 scripts/logo.svg "$root/usr/share/icons/hicolor/scalable/apps/syncwave.svg"
printf '%s\n' 'Package: syncwave' "Version: $version" "Architecture: $arch" \
  'Maintainer: SyncWave <370131081+lhz3791@users.noreply.github.com>' \
  'Homepage: https://github.com/lhz3791/SyncWave' \
  'Depends: libgtk-3-0t64 | libgtk-3-0, xdg-utils, curl, ca-certificates' \
  'Recommends: pkexec | policykit-1' \
  'Description: Native clipboard and file sharing between paired computers' > "$root/DEBIAN/control"
printf '%s\n' '[Desktop Entry]' 'Type=Application' 'Name=SyncWave' 'Name[zh_CN]=SyncWave 同频' \
  'Exec=syncwave --history' 'Icon=syncwave' 'Terminal=false' 'Categories=Utility;' \
  > "$root/usr/share/applications/syncwave.desktop"
dpkg-deb --root-owner-group --build "$root" "dist/syncwave_${version}_${arch}.deb"
