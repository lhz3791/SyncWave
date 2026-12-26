#!/usr/bin/env bash
# Verify exactly the files we release without installing either package on the host.
set -euo pipefail
cd "$(dirname "$0")/.."
version=$(awk -F'"' '/^version = / {print $2; exit}' src-tauri/Cargo.toml)
arch=$(rpm --eval '%{_arch}')
rpm_file="$PWD/dist/syncwave-$version-1.$arch.rpm"
deb_file="dist/syncwave_${version}_$(dpkg --print-architecture).deb"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
mkdir "$tmp/db"
rpmkeys --dbpath "$tmp/db" --checksig "$rpm_file"
test "$(rpm --dbpath "$tmp/db" -qp --qf '%{NAME}-%{VERSION}-%{RELEASE}.%{ARCH}' "$rpm_file")" = "syncwave-$version-1.$arch"
rpm --dbpath "$tmp/db" -qpR "$rpm_file" | grep '^libgtk-3\.so\.0'
mkdir "$tmp/rpm"
(cd "$tmp/rpm" && rpm2cpio "$rpm_file" | cpio -idm --quiet --no-absolute-filenames)
dpkg-deb -x "$deb_file" "$tmp/deb"
for pkg in deb rpm; do
  test -x "$tmp/$pkg/usr/bin/syncwave"
  cmp src-tauri/target/release/syncwave "$tmp/$pkg/usr/bin/syncwave"
  cmp scripts/logo.svg "$tmp/$pkg/usr/share/icons/hicolor/scalable/apps/syncwave.svg"
done
cmp "$tmp/"{deb,rpm}/usr/share/applications/syncwave.desktop
test "$(grep -E '^Name(\[.*\])?=' "$tmp/deb/usr/share/applications/syncwave.desktop")" = 'Name=SyncWave'
cmp LICENSE "$tmp/rpm/usr/share/licenses/syncwave/LICENSE"
cmp LICENSE "$tmp/deb/usr/share/doc/syncwave/copyright"
cmp THIRD-PARTY-NOTICES.txt "$tmp/rpm/usr/share/licenses/syncwave/THIRD-PARTY-NOTICES.txt"
cmp THIRD-PARTY-NOTICES.txt "$tmp/deb/usr/share/doc/syncwave/THIRD-PARTY-NOTICES.txt"
