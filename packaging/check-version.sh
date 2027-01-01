#!/bin/sh
# Validate a release tag (or explicit version) against the Cargo
# workspace version. Usage:
#   packaging/check-version.sh v0.3.1   # tag form
#   packaging/check-version.sh 0.3.1    # bare form
#   packaging/check-version.sh --print  # print Cargo version
# Exits non-zero, loudly, on any mismatch or malformed input. The
# Windows companion versions independently (crates/vaultplay-windows)
# and is not governed by the release tag.
set -eu
cd "$(dirname "$0")/.."

cargo_version() {
  # First version in the root manifest is [workspace.package].
  sed -n 's/^version = "\([^"]*\)"/\1/p' Cargo.toml | head -1
}

VERSION="$(cargo_version)"
if [ -z "$VERSION" ]; then
  echo "error: cannot read workspace version from Cargo.toml" >&2
  exit 1
fi

case "${1:-}" in
  --print)
    echo "$VERSION"
    exit 0
    ;;
  "")
    echo "usage: packaging/check-version.sh <vX.Y.Z|X.Y.Z|--print>" >&2
    exit 2
    ;;
esac

TAG="$1"
case "$TAG" in
  v*) WANT="${TAG#v}" ;;
  *) WANT="$TAG" ;;
esac

# Reject anything that is not a plain X.Y.Z (no prerelease/build
# suffixes: release artifacts are named from the bare version).
case "$WANT" in
  *[!0-9.]* | .* | *. | *..*)
    echo "error: malformed version/tag: $TAG" >&2
    exit 1
    ;;
esac
case "$WANT" in
  *.*.*) ;;
  *)
    echo "error: malformed version/tag: $TAG (want vX.Y.Z)" >&2
    exit 1
    ;;
esac

if [ "$WANT" != "$VERSION" ]; then
  echo "error: tag/version mismatch: tag $TAG implies $WANT but Cargo.toml workspace version is $VERSION" >&2
  echo "error: bump Cargo.toml (and Cargo.lock) or retag; refusing to build a mislabeled release" >&2
  exit 1
fi
echo "version ok: $TAG matches Cargo.toml workspace version $VERSION"
