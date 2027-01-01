#!/bin/sh
# Build a .deb from release binaries. Usage: packaging/build-deb.sh [version]
# The version, if given, must match Cargo.toml (check-version.sh).
set -eu
cd "$(dirname "$0")/.."
. packaging/common.sh
VERSION="$(vp_version "${1:-}")"
vp_require_binaries
LICENSES="$(vp_licenses)"
ARCH="$(dpkg --print-architecture)"
ROOT="target/deb/vaultplay_${VERSION}_${ARCH}"
rm -rf "$ROOT"
mkdir -p "$ROOT/DEBIAN" "$ROOT/usr/bin" \
  "$ROOT/usr/share/applications" \
  "$ROOT/usr/share/icons/hicolor/scalable/apps" \
  "$ROOT/usr/share/doc/vaultplay"
install -Dm755 target/release/vaultplay "$ROOT/usr/bin/vaultplay"
install -Dm755 target/release/sandbox "$ROOT/usr/bin/sandbox"
install -Dm755 target/release/vaultplay-room-helper "$ROOT/usr/bin/vaultplay-room-helper"
install -Dm644 packaging/org.vaultplay.room-helper.policy \
  "$ROOT/usr/share/polkit-1/actions/org.vaultplay.room-helper.policy"
install -Dm644 packaging/vaultplay.desktop \
  "$ROOT/usr/share/applications/vaultplay.desktop"
install -Dm644 packaging/vaultplay.svg \
  "$ROOT/usr/share/icons/hicolor/scalable/apps/vaultplay.svg"
install -Dm644 LICENSE "$ROOT/usr/share/doc/vaultplay/copyright"
install -Dm644 "$LICENSES" "$ROOT/usr/share/doc/vaultplay/THIRD-PARTY-LICENSES.txt"
install -Dm644 README.md "$ROOT/usr/share/doc/vaultplay/README.md"
install -Dm644 CHANGELOG.md "$ROOT/usr/share/doc/vaultplay/CHANGELOG.md"
cat > "$ROOT/DEBIAN/control" <<EOF
Package: vaultplay
Version: $VERSION
Section: games
Priority: optional
Architecture: $ARCH
Depends: bubblewrap, gamescope, xwayland, systemd, curl, unzip, tar, coreutils, xdg-utils, polkitd | policykit-1, libfontconfig1, libxkbcommon0, libwayland-client0, libgl1, libegl1, libx11-6, libx11-xcb1, libxcb1, libxcursor1, libxkbcommon-x11-0, libwayland-egl1, libdbus-1-3
Maintainer: watashi-00 <94692745+watashi-00@users.noreply.github.com>
Description: Isolated game library and Proton sandbox manager
 Each game runs in its own bubblewrap namespace and cgroup scope,
 network off and real home invisible by default.
EOF
find "$ROOT" -type d -exec chmod g-s {} +
chmod 0755 "$ROOT/DEBIAN"
mkdir -p target/dist
dpkg-deb --build --root-owner-group "$ROOT" "target/dist/vaultplay_${VERSION}_${ARCH}.deb"
echo "target/dist/vaultplay_${VERSION}_${ARCH}.deb"
