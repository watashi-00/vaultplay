#!/bin/sh
# Build an Arch .pkg.tar.zst from release binaries (no makepkg/root
# needed: pacman package = .PKGINFO + .MTREE + payload, zstd tar).
# Usage: packaging/build-arch.sh [version]
set -eu
cd "$(dirname "$0")/.."
VERSION="${1:-$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)}"
ARCH="$(uname -m)"
ROOT="target/dist/arch-root"
PKG="target/dist/vaultplay-${VERSION}-1-${ARCH}.pkg.tar.zst"
rm -rf "$ROOT" "$PKG"
mkdir -p "$ROOT/usr/bin" "$ROOT/usr/share/applications" \
  "$ROOT/usr/share/icons/hicolor/scalable/apps" \
  "$ROOT/usr/share/licenses/vaultplay" target/dist
for bin in vaultplay sandbox vaultplay-room-helper; do
  install -m755 "target/release/$bin" "$ROOT/usr/bin/$bin"
done
mkdir -p "$ROOT/usr/share/polkit-1/actions"
install -m644 packaging/org.vaultplay.room-helper.policy "$ROOT/usr/share/polkit-1/actions/"
install -m644 packaging/vaultplay.desktop "$ROOT/usr/share/applications/"
install -m644 packaging/vaultplay.svg "$ROOT/usr/share/icons/hicolor/scalable/apps/"
install -m644 LICENSE "$ROOT/usr/share/licenses/vaultplay/"
SIZE="$(du -sb "$ROOT" | cut -f1)"
cat > "$ROOT/.PKGINFO" <<EOF
pkgname = vaultplay
pkgbase = vaultplay
pkgver = ${VERSION}-1
pkgdesc = Isolated game library and Proton sandbox manager
url = https://github.com/watashi-00/vaultplay
builddate = $(date +%s)
packager = watashi-00
size = $SIZE
arch = $ARCH
license = MIT
depend = bubblewrap
depend = gamescope
depend = xorg-xwayland
depend = systemd
depend = curl
depend = unzip
depend = polkit
depend = fontconfig
depend = libxkbcommon
depend = wayland
depend = libglvnd
EOF
PKG_ABS="$PWD/$PKG"
cd "$ROOT"
bsdtar --format=mtree --options='!all,use-set,type,uid,gid,mode,time,size,md5,sha256,link' \
  -cf .MTREE .PKGINFO usr
bsdtar --zstd -cf "$PKG_ABS" .PKGINFO .MTREE usr
cd ../..
echo "$PKG"
