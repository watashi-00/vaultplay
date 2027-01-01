#!/bin/sh
# Download the pinned appimagetool + type2 runtime for this arch and
# verify SHA-256 before use. Nothing tracks a moving tag: bump the
# versions and hashes together, deliberately.
# Prints the appimagetool path on stdout; the runtime lands next to
# it as target/tools/runtime-<arch> (build-appimage.sh picks it up).
set -eu
cd "$(dirname "$0")/.."

APPIMAGETOOL_VERSION="1.9.1"
RUNTIME_VERSION="20251108"
ARCH="$(uname -m)"
case "$ARCH" in
  x86_64)
    TOOL_SHA256="ed4ce84f0d9caff66f50bcca6ff6f35aae54ce8135408b3fa33abfc3cb384eb0"
    RUNTIME_SHA256="2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d"
    ;;
  aarch64)
    TOOL_SHA256="f0837e7448a0c1e4e650a93bb3e85802546e60654ef287576f46c71c126a9158"
    RUNTIME_SHA256="00cbdfcf917cc6c0ff6d3347d59e0ca1f7f45a6df1a428a0d6d8a78664d87444"
    ;;
  *)
    echo "error: no pinned appimagetool for arch $ARCH" >&2
    exit 1
    ;;
esac

mkdir -p target/tools
TOOL="target/tools/appimagetool-${ARCH}.AppImage"
RUNTIME="target/tools/runtime-${ARCH}"

fetch() {
  url="$1" dest="$2" sha="$3"
  if [ -f "$dest" ] && echo "$sha  $dest" | sha256sum -c - >/dev/null 2>&1; then
    return 0
  fi
  echo "downloading $url" >&2
  curl -L --fail -o "$dest.tmp" "$url"
  echo "$sha  $dest.tmp" | sha256sum -c - >&2
  mv "$dest.tmp" "$dest"
}

fetch "https://github.com/AppImage/appimagetool/releases/download/${APPIMAGETOOL_VERSION}/appimagetool-${ARCH}.AppImage" \
  "$TOOL" "$TOOL_SHA256"
fetch "https://github.com/AppImage/type2-runtime/releases/download/${RUNTIME_VERSION}/runtime-${ARCH}" \
  "$RUNTIME" "$RUNTIME_SHA256"
chmod +x "$TOOL" "$RUNTIME"
echo "$TOOL"
