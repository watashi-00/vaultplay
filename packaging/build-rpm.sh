#!/bin/sh
# Build an .rpm (Fedora/RHEL/openSUSE) from release binaries.
# Requires rpmbuild. Usage: packaging/build-rpm.sh [version]
set -eu
cd "$(dirname "$0")/.."
VERSION="${1:-$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)}"
TOP="$PWD/target/rpm"
rm -rf "$TOP"
mkdir -p "$TOP/BUILD" "$TOP/RPMS" "$TOP/SOURCES" "$TOP/SPECS" "$TOP/SRPMS" target/dist
cat > "$TOP/SPECS/vaultplay.spec" <<EOF
Name: vaultplay
Version: $VERSION
Release: 1%{?dist}
Summary: Isolated game library and Proton sandbox manager
License: MIT
URL: https://github.com/watashi-00/vaultplay
Requires: bubblewrap, gamescope, xwayland, systemd, curl, unzip, polkit, fontconfig, libxkbcommon, libwayland-client, libglvnd-glx
%description
Each game runs in its own bubblewrap namespace and cgroup scope,
network off and real home invisible by default.
%install
mkdir -p %{buildroot}%{_bindir} %{buildroot}%{_datadir}/applications \\
  %{buildroot}%{_datadir}/polkit-1/actions \\
  %{buildroot}%{_datadir}/icons/hicolor/scalable/apps \\
  %{buildroot}%{_docdir}/vaultplay
install -m755 $PWD/target/release/vaultplay %{buildroot}%{_bindir}/
install -m755 $PWD/target/release/sandbox %{buildroot}%{_bindir}/
install -m755 $PWD/target/release/vaultplay-room-helper %{buildroot}%{_bindir}/
install -m644 $PWD/packaging/org.vaultplay.room-helper.policy %{buildroot}%{_datadir}/polkit-1/actions/
install -m644 $PWD/packaging/vaultplay.desktop %{buildroot}%{_datadir}/applications/
install -m644 $PWD/packaging/vaultplay.svg %{buildroot}%{_datadir}/icons/hicolor/scalable/apps/
install -m644 $PWD/LICENSE $PWD/README.md %{buildroot}%{_docdir}/vaultplay/
%files
%{_bindir}/vaultplay
%{_bindir}/sandbox
%{_bindir}/vaultplay-room-helper
%{_datadir}/polkit-1/actions/org.vaultplay.room-helper.policy
%{_datadir}/applications/vaultplay.desktop
%{_datadir}/icons/hicolor/scalable/apps/vaultplay.svg
%{_docdir}/vaultplay/
EOF
rpmbuild --define "_topdir $TOP" -bb "$TOP/SPECS/vaultplay.spec"
find "$TOP/RPMS" -name '*.rpm' -exec cp {} target/dist/ \;
ls target/dist/*.rpm
