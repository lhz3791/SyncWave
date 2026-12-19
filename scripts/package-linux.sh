#!/usr/bin/env bash
# Build the native binary once. The default still only needs Debian tools.
set -euo pipefail
umask 022
cd "$(dirname "$0")/.."
format=${1:-deb}
case "$format" in
  deb|rpm|all) ;;
  *) echo "Usage: $0 [deb|rpm|all]" >&2; exit 2 ;;
esac
cargo build --release --locked --manifest-path src-tauri/Cargo.toml
version=$(awk -F'"' '/^version = / {print $2; exit}' src-tauri/Cargo.toml)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
root=$work/stage
mkdir -p dist "$root/usr/share/applications"
install -Dm755 src-tauri/target/release/syncwave "$root/usr/bin/syncwave"
install -Dm644 scripts/logo.svg "$root/usr/share/icons/hicolor/scalable/apps/syncwave.svg"
printf '%s\n' '[Desktop Entry]' 'Type=Application' 'Name=SyncWave' 'Name[zh_CN]=SyncWave 同频' \
  'Exec=syncwave --history' 'Icon=syncwave' 'Terminal=false' 'Categories=Utility;' \
  > "$root/usr/share/applications/syncwave.desktop"

if [[ $format != deb ]]; then
  arch=$(rpm --eval '%{_arch}')
  mkdir -p "$work/rpm"/{BUILD,BUILDROOT,RPMS,SOURCES,SPECS,SRPMS}
  cp LICENSE THIRD-PARTY-NOTICES.txt "$work/rpm/SOURCES/"
  SYNCWAVE_STAGE="$root" rpmbuild -bb --define "_topdir $work/rpm" \
    --define "app_version $version" --define '_buildhost localhost' scripts/syncwave.spec
  name="syncwave-$version-1.$arch.rpm"
  install -m644 "$work/rpm/RPMS/$arch/$name" "dist/$name"
fi

if [[ $format != rpm ]]; then
  arch=$(dpkg --print-architecture)
  mkdir -p "$root/DEBIAN"
  install -Dm644 LICENSE "$root/usr/share/doc/syncwave/copyright"
  install -Dm644 THIRD-PARTY-NOTICES.txt "$root/usr/share/doc/syncwave/THIRD-PARTY-NOTICES.txt"
  printf '%s\n' 'Package: syncwave' "Version: $version" "Architecture: $arch" \
    'Maintainer: SyncWave <370131081+lhz3791@users.noreply.github.com>' \
    'Homepage: https://github.com/lhz3791/SyncWave' \
    'Depends: libgtk-3-0t64 | libgtk-3-0, xdg-utils, curl, ca-certificates' \
    'Recommends: pkexec | policykit-1' \
    'Description: Native clipboard and file sharing between paired computers' > "$root/DEBIAN/control"
  dpkg-deb --root-owner-group --build "$root" "dist/syncwave_${version}_${arch}.deb"
fi
