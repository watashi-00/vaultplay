#!/bin/sh
# Portable Linux tarball (any distro): binaries + desktop + install.sh.
# Host requirements (bubblewrap, systemd, gamescope/Xwayland, curl,
# unzip, tar, polkit, fontconfig/xkbcommon/Wayland/GL/X11 libraries)
# are NOT bundled; see README Requirements. Usage:
# packaging/build-tar.sh [version] [arch]
set -eu
cd "$(dirname "$0")/.."
. packaging/common.sh
VERSION="$(vp_version "${1:-}")"
vp_require_binaries
LICENSES="$(vp_licenses)"
ARCH="${2:-$(uname -m)}"
if [ "$ARCH" != "$(uname -m)" ]; then
  echo "error: tarball arch $ARCH does not match build arch $(uname -m); binaries would be mislabeled" >&2
  exit 1
fi
ROOT="target/dist/vaultplay-${VERSION}-linux-${ARCH}"
rm -rf "$ROOT" "$ROOT.tar.gz"
mkdir -p "$ROOT/bin" target/dist
for bin in vaultplay sandbox vaultplay-room-helper; do
  install -m755 "target/release/$bin" "$ROOT/bin/$bin"
done
install -m644 packaging/vaultplay.desktop "$ROOT/"
install -m644 packaging/vaultplay.svg "$ROOT/"
install -m644 packaging/org.vaultplay.room-helper.policy "$ROOT/"
install -m644 LICENSE README.md CHANGELOG.md "$ROOT/"
install -m644 "$LICENSES" "$ROOT/THIRD-PARTY-LICENSES.txt"
cat > "$ROOT/install.sh" <<'EOF'
#!/bin/sh
set -eu
cd "$(dirname "$0")"
mkdir -p ~/.local/bin ~/.local/share/applications \
  ~/.local/share/icons/hicolor/scalable/apps
install -m755 bin/vaultplay bin/sandbox bin/vaultplay-room-helper ~/.local/bin/
install -m644 vaultplay.desktop ~/.local/share/applications/
install -m644 vaultplay.svg ~/.local/share/icons/hicolor/scalable/apps/
echo "installed to ~/.local/bin - check prerequisites: sandbox doctor"
echo "note: the polkit room grant needs a root-owned helper; see README"
EOF
chmod +x "$ROOT/install.sh"
tar -czf "$ROOT.tar.gz" -C target/dist "$(basename "$ROOT")"
echo "$ROOT.tar.gz"
