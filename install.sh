#!/bin/sh
# Install VaultPlay release binaries for the current user.
# Build first: cargo build --workspace --release
set -eu
cd "$(dirname "$0")"
for bin in vaultplay sandbox vaultplay-room-helper; do
  if [ ! -x "target/release/$bin" ]; then
    echo "missing target/release/$bin — run: cargo build --workspace --release" >&2
    exit 1
  fi
done
install -Dm755 target/release/vaultplay ~/.local/bin/vaultplay
install -Dm755 target/release/sandbox ~/.local/bin/sandbox
install -Dm755 target/release/vaultplay-room-helper ~/.local/bin/vaultplay-room-helper
install -Dm644 packaging/vaultplay.desktop \
  ~/.local/share/applications/vaultplay.desktop
install -Dm644 packaging/vaultplay.svg \
  ~/.local/share/icons/hicolor/scalable/apps/vaultplay.svg
echo "installed: ~/.local/bin/vaultplay ~/.local/bin/sandbox ~/.local/bin/vaultplay-room-helper"
echo "check prerequisites: sandbox doctor"
