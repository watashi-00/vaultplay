#!/bin/sh
# Packaging smoke tests for the Linux formats in target/dist.
# Usage: packaging/smoke-test.sh [version] [arch]
# Expects deb, rpm, Arch, tarball and AppImage artifacts for the
# version/arch to already exist in target/dist (CI builds them
# first). Every format must contain the three binaries, the
# desktop entry/icon, the polkit action (where the format can
# install one), LICENSE and THIRD-PARTY-LICENSES.txt, and declare
# the consistent runtime dependency set. The AppImage is extracted
# and its bundled libraries and AppRun are exercised. Any missing
# artifact or file is a hard failure, never a skip.
set -eu
cd "$(dirname "$0")/.."
. packaging/common.sh
VERSION="$(vp_version "${1:-}")"
ARCH="${2:-$(uname -m)}"
DIST="target/dist"
fail() { echo "FAIL: $*" >&2; exit 1; }
need() { [ -f "$1" ] || fail "missing artifact: $1"; }
contains() {
  # contains <listing> <needle> <what>
  case "$1" in
    *"$2"*) ;;
    *) fail "$3 does not contain $2" ;;
  esac
}

case "$ARCH" in
  x86_64) DEB_ARCH="amd64" ;;
  aarch64) DEB_ARCH="arm64" ;;
  *) fail "unsupported arch $ARCH" ;;
esac

DEB="$DIST/vaultplay_${VERSION}_${DEB_ARCH}.deb"
TAR="$DIST/vaultplay-${VERSION}-linux-${ARCH}.tar.gz"
APPIMAGE="$DIST/VaultPlay-${VERSION}-${ARCH}.AppImage"
ARCHPKG="$DIST/vaultplay-${VERSION}-1-${ARCH}.pkg.tar.zst"
need "$DEB"; need "$TAR"; need "$APPIMAGE"; need "$ARCHPKG"
RPM="$(ls "$DIST"/vaultplay-"$VERSION"-*.rpm 2>/dev/null | head -1 || true)"
[ -n "$RPM" ] || fail "missing artifact: $DIST/vaultplay-$VERSION-*.rpm"
need "$RPM"

# Consistent runtime deps, per-format names. Keep in sync with the
# build-*.sh dependency lists and README Requirements.
DEB_DEPS="bubblewrap gamescope xwayland systemd curl unzip tar coreutils xdg-utils libfontconfig1 libxkbcommon0 libxkbcommon-x11-0 libwayland-client0 libwayland-egl1 libgl1 libegl1 libx11-6 libx11-xcb1 libxcb1 libxcursor1 libdbus-1-3"
RPM_DEPS="bubblewrap gamescope xwayland systemd curl unzip tar coreutils xdg-utils polkit fontconfig libxkbcommon libxkbcommon-x11 libwayland-client libwayland-egl libglvnd-glx libglvnd-egl libX11 libX11-xcb libxcb libXcursor dbus-libs"
ARCH_DEPS="bubblewrap gamescope xorg-xwayland systemd curl unzip tar coreutils xdg-utils polkit fontconfig libxkbcommon libxkbcommon-x11 wayland libglvnd libx11 libxcb libxcursor dbus"

echo "== deb: $DEB"
[ "$(dpkg-deb -f "$DEB" Package)" = "vaultplay" ] || fail "deb Package field"
[ "$(dpkg-deb -f "$DEB" Version)" = "$VERSION" ] || fail "deb Version field != $VERSION"
[ "$(dpkg-deb -f "$DEB" Architecture)" = "$DEB_ARCH" ] || fail "deb Architecture field"
DEB_DEPENDS="$(dpkg-deb -f "$DEB" Depends)"
for dep in $DEB_DEPS; do contains "$DEB_DEPENDS" "$dep" "deb Depends"; done
contains "$DEB_DEPENDS" "polkitd" "deb Depends"
DEB_FILES="$(dpkg-deb -c "$DEB")"
for f in ./usr/bin/vaultplay ./usr/bin/sandbox ./usr/bin/vaultplay-room-helper \
         ./usr/share/applications/vaultplay.desktop \
         ./usr/share/polkit-1/actions/org.vaultplay.room-helper.policy \
         ./usr/share/doc/vaultplay/copyright \
         ./usr/share/doc/vaultplay/THIRD-PARTY-LICENSES.txt; do
  contains "$DEB_FILES" "$f" "deb"
done

echo "== rpm: $RPM"
[ "$(rpm -qp --queryformat '%{NAME}' "$RPM")" = "vaultplay" ] || fail "rpm Name"
[ "$(rpm -qp --queryformat '%{VERSION}' "$RPM")" = "$VERSION" ] || fail "rpm Version != $VERSION"
RPM_REQUIRES="$(rpm -qp --requires "$RPM")"
for dep in $RPM_DEPS; do contains "$RPM_REQUIRES" "$dep" "rpm Requires"; done
RPM_FILES="$(rpm -qpl "$RPM")"
for f in /usr/bin/vaultplay /usr/bin/sandbox /usr/bin/vaultplay-room-helper \
         /usr/share/applications/vaultplay.desktop \
         /usr/share/polkit-1/actions/org.vaultplay.room-helper.policy \
         THIRD-PARTY-LICENSES.txt; do
  contains "$RPM_FILES" "$f" "rpm"
done

echo "== arch: $ARCHPKG"
ARCH_FILES="$(bsdtar -tf "$ARCHPKG")"
for f in usr/bin/vaultplay usr/bin/sandbox usr/bin/vaultplay-room-helper \
         usr/share/applications/vaultplay.desktop \
         usr/share/polkit-1/actions/org.vaultplay.room-helper.policy \
         usr/share/licenses/vaultplay/LICENSE \
         usr/share/licenses/vaultplay/THIRD-PARTY-LICENSES.txt \
         .PKGINFO .MTREE; do
  contains "$ARCH_FILES" "$f" "arch package"
done
PKGINFO="$(bsdtar -xOf "$ARCHPKG" .PKGINFO)"
contains "$PKGINFO" "pkgver = ${VERSION}-1" "arch .PKGINFO"
for dep in $ARCH_DEPS; do
  contains "$PKGINFO" "depend = $dep" "arch .PKGINFO"
done

echo "== tarball: $TAR"
TAR_FILES="$(tar -tzf "$TAR")"
for f in bin/vaultplay bin/sandbox bin/vaultplay-room-helper \
         vaultplay.desktop vaultplay.svg install.sh LICENSE \
         THIRD-PARTY-LICENSES.txt \
         org.vaultplay.room-helper.policy; do
  contains "$TAR_FILES" "$f" "tarball"
done

echo "== AppImage: $APPIMAGE"
[ -x "$APPIMAGE" ] || chmod +x "$APPIMAGE"
EXTRACT="$(mktemp -d)"
trap 'rm -rf "$EXTRACT"' EXIT
(cd "$EXTRACT" && "$OLDPWD/$APPIMAGE" --appimage-extract >/dev/null)
APPDIR="$EXTRACT/squashfs-root"
for f in AppRun vaultplay.desktop vaultplay.svg \
         usr/bin/vaultplay usr/bin/sandbox usr/bin/vaultplay-room-helper \
         usr/share/doc/vaultplay/LICENSE \
         usr/share/doc/vaultplay/THIRD-PARTY-LICENSES.txt; do
  [ -e "$APPDIR/$f" ] || fail "AppImage does not contain $f"
done
[ -x "$APPDIR/AppRun" ] || fail "AppImage AppRun is not executable"
contains "$(cat "$APPDIR/AppRun")" "LD_LIBRARY_PATH" "AppImage AppRun"
# Bundled GUI libraries: the AppImage must not depend on the host
# having fontconfig/xkbcommon/Wayland client/D-Bus installed.
# Most are dlopen'd, so they are bundled explicitly, not via ldd.
for lib in libfontconfig libxkbcommon libwayland-client libdbus-1; do
  ls "$APPDIR"/usr/lib/${lib}.so* >/dev/null 2>&1 \
    || fail "AppImage does not bundle $lib"
done
ls "$APPDIR"/usr/share/licenses/system/*.copyright >/dev/null 2>&1 \
  || fail "AppImage bundles libraries without their license texts"
# The bundled CLI runs from the extracted tree.
"$APPDIR/usr/bin/sandbox" --version >/dev/null \
  || fail "extracted sandbox --version failed"
LD_LIBRARY_PATH="$APPDIR/usr/lib" ldd "$APPDIR/usr/bin/vaultplay" > "$EXTRACT/ldd.txt"
if grep -q "not found" "$EXTRACT/ldd.txt"; then
  cat "$EXTRACT/ldd.txt" >&2
  fail "AppImage vaultplay has unresolved libraries"
fi
contains "$(cat "$EXTRACT/ldd.txt")" "$APPDIR/usr/lib/libfontconfig" \
  "AppImage ldd (bundled fontconfig must win)"

# No Flatpak artifact may reappear while it is withdrawn.
if ls "$DIST"/*.flatpak >/dev/null 2>&1; then
  fail "Flatpak artifact present in $DIST but Flatpak is withdrawn"
fi

echo "packaging smoke ok: deb rpm arch tarball AppImage ($VERSION $ARCH)"
