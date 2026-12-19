# Cargo already produced a stripped release executable. Keep ELF dependency detection.
%global debug_package %{nil}
%global _build_id_links none
# Do not strip or rewrite the already packaged executable a second time.
%global __os_install_post %{nil}
Name:           syncwave
Version:        %{app_version}
Release:        1
Summary:        Native clipboard and file sharing between paired computers
License:        MIT
URL:            https://github.com/lhz3791/SyncWave
Requires:       /usr/bin/curl
Requires:       ca-certificates
Requires:       xdg-utils
Recommends:     /usr/bin/pkexec

%description
SyncWave shares text and images automatically and transfers files on demand
between paired desktops on a local network or over Tailscale.

%install
mkdir -p "%{buildroot}%{_datadir}/licenses/%{name}"
cp -a "$SYNCWAVE_STAGE/usr" "%{buildroot}/"
install -m644 "%{_sourcedir}/LICENSE" "%{_sourcedir}/THIRD-PARTY-NOTICES.txt" \
  "%{buildroot}%{_datadir}/licenses/%{name}/"

%files
%{_bindir}/syncwave
%{_datadir}/applications/syncwave.desktop
%{_datadir}/icons/hicolor/scalable/apps/syncwave.svg
%dir %{_datadir}/licenses/%{name}
%license %{_datadir}/licenses/%{name}/LICENSE
%license %{_datadir}/licenses/%{name}/THIRD-PARTY-NOTICES.txt
