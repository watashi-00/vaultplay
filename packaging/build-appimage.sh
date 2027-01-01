#!/bin/sh
# Build an AppImage from release binaries.
# Usage: packaging/build-appimage.sh [version]
# Requires the pinned appimagetool + runtime: run
# packaging/fetch-appimagetool.sh first (or set APPIMAGETOOL and
# APPIMAGE_RUNTIME to pinned copies). Refuses to let appimagetool
# fetch a moving runtime on its own.
#
# Bundled: the GUI libraries VaultPlay links or dlopens that a
# minimal host may not have (fontconfig, xkbcommon, Wayland
# client, D-Bus and their non-driver transitive deps), with
# their distro license texts. Most of the GUI stack is dlopen'd
# by winit/femtovg, so ldd alone would miss it; the dlopen'd
# sonames are bundled explicitly below.
# NOT bundled: libc, the GL/EGL/Vulkan driver stack and X11 client
# libraries (host driver/session territory), and the host tools
# the engine spawns (bubblewrap, systemd, gamescope, Xwayland,
# curl, unzip, tar, polkit) -- see README Requirements. The polkit
# action cannot be installed by an AppImage; the room grant falls
# back to the manual setcap command it prints.
set -eu
cd "$(dirname "$0")/.."
. packaging/common.sh
VERSION="$(vp_version "${1:-}")"
vp_require_binaries
LICENSES="$(vp_licenses)"
ARCH="$(uname -m)"
TOOL="${APPIMAGETOOL:-target/tools/appimagetool-${ARCH}.AppImage}"
RUNTIME="${APPIMAGE_RUNTIME:-target/tools/runtime-${ARCH}}"
if [ ! -x "$TOOL" ] || [ ! -f "$RUNTIME" ]; then
  echo "error: pinned appimagetool/runtime not found (looked for $TOOL and $RUNTIME); run packaging/fetch-appimagetool.sh" >&2
  exit 1
fi
APPDIR="target/dist/VaultPlay.AppDir"
rm -rf "$APPDIR"
mkdir -p "$APPDIR/usr/bin" "$APPDIR/usr/lib" \
  "$APPDIR/usr/share/doc/vaultplay" \
  "$APPDIR/usr/share/licenses/system" target/dist
for bin in vaultplay sandbox vaultplay-room-helper; do
  install -m755 "target/release/$bin" "$APPDIR/usr/bin/$bin"
done
install -m644 packaging/vaultplay.desktop "$APPDIR/"
install -m644 packaging/vaultplay.svg "$APPDIR/vaultplay.svg"
install -m644 LICENSE "$APPDIR/usr/share/doc/vaultplay/"
install -m644 "$LICENSES" "$APPDIR/usr/share/doc/vaultplay/THIRD-PARTY-LICENSES.txt"
ln -sf vaultplay.svg "$APPDIR/.DirIcon"

# Bundle one library (by path) plus its distro license text.
bundle_lib() {
  lib="$1"
  base="$(basename "$lib")"
  [ -e "$APPDIR/usr/lib/$base" ] && return 0
  cp -L "$lib" "$APPDIR/usr/lib/$base"
  echo "bundled $base"
  if command -v dpkg >/dev/null 2>&1; then
    pkg="$(dpkg -S "$(readlink -f "$lib")" 2>/dev/null | head -1 | cut -d: -f1 || true)"
    if [ -n "$pkg" ] && [ -f "/usr/share/doc/$pkg/copyright" ]; then
      cp "/usr/share/doc/$pkg/copyright" \
        "$APPDIR/usr/share/licenses/system/$pkg.copyright"
    else
      echo "error: no distro copyright file for bundled $base (package: ${pkg:-unknown})" >&2
      exit 1
    fi
  else
    echo "warning: dpkg not available; no license text collected for $base" >&2
  fi
}

# Bundle linked libraries except the host/driver excludelist.
ldd target/release/vaultplay | awk '/=> \// {print $3}' | sort -u |
while read -r lib; do
  base="$(basename "$lib")"
  case "$base" in
    libc.so*|libm.so*|libdl.so*|libpthread.so*|librt.so*|ld-linux*|\
    libGL.so*|libGLX.so*|libGLdispatch.so*|libEGL.so*|libGLESv*.so*|\
    libvulkan.so*|libdrm.so*|libgbm.so*|libnvidia*|libcuda.so*|\
    libX11.so*|libX11-xcb.so*|libxcb.so*|libXau.so*|libXdmcp.so*|\
    libXext.so*|libXi.so*|libXcursor.so*|libXrandr.so*|libXrender.so*|\
    libXfixes.so*|libxshmfence.so*|libwayland-egl.so*)
      continue ;;
  esac
  bundle_lib "$lib"
done

# Bundle dlopen'd GUI libraries (winit/femtovg/accesskit load
# these by soname at runtime; they never appear in ldd). The
# GL/EGL and X11 stacks stay on the host (driver/session).
# libxkbcommon-x11 stays with the host X11 stack it bridges to.
for soname in libxkbcommon.so.0 libwayland-client.so.0 \
              libdbus-1.so.3; do
  lib=""
  for dir in "/usr/lib/$(uname -m)-linux-gnu" /usr/lib64 /usr/lib \
             "/lib/$(uname -m)-linux-gnu" /lib64 /lib; do
    if [ -e "$dir/$soname" ]; then lib="$dir/$soname"; break; fi
  done
  if [ -z "$lib" ]; then
    echo "error: dlopen'd library $soname not found on build host; install its -dev package" >&2
    exit 1
  fi
  bundle_lib "$lib"
  # Transitive deps of the bundled dlopen'd libraries, same
  # excludelist (libsystemd stays host: systemd is required).
  ldd "$lib" | awk '/=> \// {print $3}' | sort -u |
  while read -r dep; do
    case "$(basename "$dep")" in
      libc.so*|libm.so*|libdl.so*|libpthread.so*|librt.so*|\
      libsystemd.so*|libGL.so*|libEGL.so*|libX11.so*|libxcb.so*|\
      libXau.so*|libXdmcp.so*)
        continue ;;
    esac
    bundle_lib "$dep"
  done
done
for lib in libfontconfig libxkbcommon libwayland-client libdbus-1; do
  ls "$APPDIR"/usr/lib/${lib}.so* >/dev/null 2>&1 || {
    echo "error: required library $lib was not bundled" >&2
    exit 1
  }
done

cat > "$APPDIR/AppRun" <<'EOF'
#!/bin/sh
HERE="$(dirname "$(readlink -f "$0")")"
export PATH="$HERE/usr/bin:$PATH"
export LD_LIBRARY_PATH="$HERE/usr/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
exec "$HERE/usr/bin/vaultplay" "$@"
EOF
chmod +x "$APPDIR/AppRun"
ARCH="$ARCH" "$TOOL" --appimage-extract-and-run --no-appstream \
  --runtime-file "$RUNTIME" "$APPDIR" \
  "target/dist/VaultPlay-${VERSION}-${ARCH}.AppImage"
echo "target/dist/VaultPlay-${VERSION}-${ARCH}.AppImage"
