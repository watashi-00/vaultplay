#!/bin/sh
# Build an AppImage from release binaries. Requires appimagetool
# on PATH or APPIMAGETOOL=/path. Usage: packaging/build-appimage.sh [version]
set -eu
cd "$(dirname "$0")/.."
VERSION="${1:-$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)}"
ARCH="$(uname -m)"
APPDIR="target/dist/VaultPlay.AppDir"
rm -rf "$APPDIR"
mkdir -p "$APPDIR/usr/bin" target/dist
for bin in vaultplay sandbox vaultplay-room-helper; do
  install -m755 "target/release/$bin" "$APPDIR/usr/bin/$bin"
done
install -m644 packaging/vaultplay.desktop "$APPDIR/"
install -m644 packaging/vaultplay.svg "$APPDIR/vaultplay.svg"
ln -sf vaultplay.svg "$APPDIR/.DirIcon"
cat > "$APPDIR/AppRun" <<'EOF'
#!/bin/sh
HERE="$(dirname "$(readlink -f "$0")")"
export PATH="$HERE/usr/bin:$PATH"
exec "$HERE/usr/bin/vaultplay" "$@"
EOF
chmod +x "$APPDIR/AppRun"
ARCH="$ARCH" "${APPIMAGETOOL:-appimagetool}" "$APPDIR" \
  "target/dist/VaultPlay-${VERSION}-${ARCH}.AppImage"
echo "target/dist/VaultPlay-${VERSION}-${ARCH}.AppImage"
