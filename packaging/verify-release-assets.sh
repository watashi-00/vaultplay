#!/bin/sh
# Verify a directory holds exactly the expected release asset set
# (no missing, no extra, none empty) before anything is published.
# Usage: packaging/verify-release-assets.sh <dir> <version> <windows-version>
# SHA256SUMS is not expected here; the publish job generates it
# after this check and uploads it with the assets.
set -eu
DIR="${1:?usage: verify-release-assets.sh <dir> <version> <windows-version>}"
VERSION="${2:?usage: verify-release-assets.sh <dir> <version> <windows-version>}"
WIN_VERSION="${3:?usage: verify-release-assets.sh <dir> <version> <windows-version>}"

expected() {
  for arch in x86_64 aarch64; do
    case "$arch" in
      x86_64) deb_arch="amd64" ;;
      aarch64) deb_arch="arm64" ;;
    esac
    echo "vaultplay_${VERSION}_${deb_arch}.deb"
    echo "vaultplay-${VERSION}-1-${arch}.pkg.tar.zst"
    echo "vaultplay-${VERSION}-linux-${arch}.tar.gz"
    echo "VaultPlay-${VERSION}-${arch}.AppImage"
  done
  for arch in x86_64 arm64; do
    echo "VaultPlay-Windows-${WIN_VERSION}-${arch}.zip"
    echo "VaultPlay-Windows-${WIN_VERSION}-${arch}-setup.exe"
  done
}

fail=0
# RPM filenames carry a distro tag that varies by build host, so
# they are matched by pattern: exactly one per Linux arch.
for arch in x86_64 aarch64; do
  count="$(ls "$DIR"/vaultplay-"$VERSION"-*."$arch".rpm 2>/dev/null | wc -l)"
  if [ "$count" -ne 1 ]; then
    echo "error: expected exactly 1 rpm for $arch in $DIR, found $count" >&2
    fail=1
  fi
done

expected_sorted="$(expected | sort)"
actual_sorted="$(cd "$DIR" && ls -1 | grep -v '\.rpm$' | grep -v '^SHA256SUMS$' | sort || true)"
if [ "$expected_sorted" != "$actual_sorted" ]; then
  echo "error: release asset set mismatch in $DIR" >&2
  echo "--- expected" >&2; echo "$expected_sorted" >&2
  echo "--- actual" >&2; echo "$actual_sorted" >&2
  fail=1
fi

for f in "$DIR"/*; do
  [ -f "$f" ] || continue
  if [ ! -s "$f" ]; then
    echo "error: empty release asset: $f" >&2
    fail=1
  fi
done

if [ "$fail" -ne 0 ]; then
  echo "error: refusing to publish a partial or unexpected asset set" >&2
  exit 1
fi
echo "release assets ok: $(ls -1 "$DIR" | wc -l) files for $VERSION (windows $WIN_VERSION)"
