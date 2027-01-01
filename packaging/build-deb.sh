#!/bin/sh
# Build a .deb from release binaries. Usage: packaging/build-deb.sh [version]
set -eu
cd "$(dirname "$0")/.."
VERSION="${1:-$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)}"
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
install -Dm644 README.md "$ROOT/usr/share/doc/vaultplay/README.md"
cat > "$ROOT/DEBIAN/control" <<EOF
Package: vaultplay
Version: $VERSION
Section: games
Priority: optional
Architecture: $ARCH
Depends: bubblewrap, gamescope, xwayland, systemd, curl, unzip, polkitd | policykit-1, libfontconfig1, libxkbcommon0, libwayland-client0, libgl1
Maintainer: watashi-00 <94692745+watashi-00@users.noreply.github.com>
Description: Isolated game library and Proton sandbox manager
 Each game runs in its own bubblewrap namespace and cgroup scope,
 network off and real home invisible by default.
EOF
find "$ROOT" -type d -exec chmod g-s {} +
chmod 0755 "$ROOT/DEBIAN"
dpkg-deb --build --root-owner-group "$ROOT" "target/vaultplay_${VERSION}_${ARCH}.deb"
echo "target/vaultplay_${VERSION}_${ARCH}.deb"
