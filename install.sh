#!/bin/sh
# Install VaultPlay release binaries for the current user.
# Build first: cargo build --workspace --release --locked
set -eu
cd "$(dirname "$0")"
for bin in vaultplay sandbox vaultplay-room-helper; do
  if [ ! -x "target/release/$bin" ]; then
    echo "missing target/release/$bin - run: cargo build --workspace --release --locked" >&2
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

# The room privilege grant runs vaultplay-room-helper as root
# through pkexec, which must never execute a user-writable binary.
# Offer a root-owned libexec copy for that one step; everything
# else stays in ~/.local/bin. Skip with VAULTPLAY_NO_SUDO_HELPER=1.
HELPER_DEST=/usr/local/libexec/vaultplay/vaultplay-room-helper
if [ "${VAULTPLAY_NO_SUDO_HELPER:-}" = "1" ]; then
  echo "skipping root-owned helper install (VAULTPLAY_NO_SUDO_HELPER=1);"
  echo "the room grant will print a manual setcap command instead"
elif [ -t 0 ] && command -v sudo >/dev/null 2>&1; then
  printf 'Install the room helper root-owned at %s for the polkit grant? [Y/n] ' "$HELPER_DEST"
  read -r answer
  case "$answer" in
    n|N|no|No|NO)
      echo "skipped; the room grant will print a manual setcap command instead"
      if [ -e "$HELPER_DEST" ]; then
        echo "warning: an older root-owned helper remains at $HELPER_DEST and"
        echo "will be preferred over ~/.local/bin; remove it if it is stale"
      fi
      ;;
    *)
      sudo install -Dm755 -o root -g root \
        target/release/vaultplay-room-helper "$HELPER_DEST"
      # The polkit action for the libexec layout: its prompt
      # shows the exact paths being granted.
      sudo install -Dm644 -o root -g root \
        packaging/org.vaultplay.room-helper.policy \
        /usr/share/polkit-1/actions/org.vaultplay.room-helper.policy
      echo "installed root-owned helper: $HELPER_DEST"
      ;;
  esac
else
  echo "non-interactive install: skipping root-owned helper at $HELPER_DEST;"
  echo "run: sudo install -Dm755 target/release/vaultplay-room-helper $HELPER_DEST"
  echo "and: sudo install -Dm644 packaging/org.vaultplay.room-helper.policy /usr/share/polkit-1/actions/"
  echo "or the room grant will print a manual setcap command instead"
fi
echo "check prerequisites: sandbox doctor"
