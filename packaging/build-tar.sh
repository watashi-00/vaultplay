#!/bin/sh
# Portable Linux tarball (any distro): binaries + desktop + install.sh.
# Usage: packaging/build-tar.sh [version] [arch]
set -eu
cd "$(dirname "$0")/.."
VERSION="${1:-$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)}"
ARCH="${2:-$(uname -m)}"
ROOT="target/dist/vaultplay-${VERSION}-linux-${ARCH}"
rm -rf "$ROOT" "$ROOT.tar.gz"
mkdir -p "$ROOT/bin" target/dist
for bin in vaultplay sandbox vaultplay-room-helper; do
  install -m755 "target/release/$bin" "$ROOT/bin/$bin"
done
install -m644 packaging/vaultplay.desktop "$ROOT/"
install -m644 packaging/vaultplay.svg "$ROOT/"
install -m644 LICENSE README.md CHANGELOG.md "$ROOT/"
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
EOF
chmod +x "$ROOT/install.sh"
tar -czf "$ROOT.tar.gz" -C target/dist "$(basename "$ROOT")"
echo "$ROOT.tar.gz"
