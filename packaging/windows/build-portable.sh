#!/bin/sh
# Assemble the Windows portable zip from a built companion exe.
# Usage: packaging/windows/build-portable.sh <vaultplay-windows.exe> [arch]
# arch: x86_64 (default) or arm64. EasyTier is pinned and verified.
set -eu
cd "$(dirname "$0")/../.."
EXE="${1:?usage: build-portable.sh <vaultplay-windows.exe> [arch]}"
ARCH="${2:-x86_64}"
VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' crates/vaultplay-windows/Cargo.toml | head -1)"
case "$ARCH" in
  x86_64) ET_SHA256="27af91e270e554709b048bd32327fefd2dfce5062ae1e8701af7550c6f525f84" ;;
  arm64)  ET_SHA256="37023f8a3451c9234b17ee2089a03dc344ce90d803b5b359cb6c46682b0549b4" ;;
  *) echo "unknown arch $ARCH" >&2; exit 1 ;;
esac
ET_ZIP="easytier-windows-${ARCH}-v2.6.4.zip"
ET_URL="https://github.com/EasyTier/EasyTier/releases/download/v2.6.4/${ET_ZIP}"
OUT="target/dist/VaultPlay-Windows-${VERSION}-${ARCH}"
rm -rf "$OUT" "$OUT.zip"
mkdir -p "$OUT/easytier" "$OUT/licenses" target/dist
if [ ! -f "target/dist/$ET_ZIP" ]; then
  curl -L --fail -o "target/dist/$ET_ZIP" "$ET_URL"
fi
if [ -n "$ET_SHA256" ]; then
  echo "$ET_SHA256  target/dist/$ET_ZIP" | sha256sum -c -
else
  echo "warning: no pinned SHA-256 for $ARCH; recording actual hash" >&2
  sha256sum "target/dist/$ET_ZIP"
fi
python3 - "$OUT" "target/dist/$ET_ZIP" <<'PY'
import sys, zipfile, pathlib
out, zpath = pathlib.Path(sys.argv[1]), sys.argv[2]
# Exactly the files the companion hash-verifies at runtime
# (PINNED_EASYTIER_FILES in crates/vaultplay-windows). No
# WinDivert32.sys: upstream does not ship one and an unverified
# driver must never ride along.
keep = {"easytier-core.exe", "easytier-cli.exe", "wintun.dll",
        "Packet.dll", "WinDivert64.sys"}
found = set()
with zipfile.ZipFile(zpath) as z:
    for name in z.namelist():
        base = name.rsplit("/", 1)[-1]
        if base in keep:
            (out / "easytier" / base).write_bytes(z.read(name))
            found.add(base)
            print("easytier/" + base)
missing = keep - found
if missing:
    raise SystemExit(f"pinned EasyTier zip is missing: {sorted(missing)}")
PY
install -m755 "$EXE" "$OUT/vaultplay-windows.exe"
install -m644 packaging/windows/README.txt "$OUT/README.txt"
install -m644 LICENSE "$OUT/licenses/VaultPlay-MIT.txt"
if [ -f packaging/windows/licenses/EasyTier-LGPL-3.0.txt ]; then
  install -m644 packaging/windows/licenses/EasyTier-LGPL-3.0.txt "$OUT/licenses/"
fi
(cd "$OUT" && find . -type f ! -name SHA256SUMS.txt -print0 | sort -z | xargs -0 sha256sum > SHA256SUMS.txt)
python3 - "$OUT" <<'PY'
import pathlib, sys, zipfile
out = pathlib.Path(sys.argv[1])
with zipfile.ZipFile(str(out) + ".zip", "w", zipfile.ZIP_DEFLATED) as z:
    for p in sorted(out.rglob("*")):
        if p.is_file():
            z.write(p, p.relative_to(out.parent))
print(str(out) + ".zip")
PY
