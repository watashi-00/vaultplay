#!/bin/sh
# Assemble the Windows portable zip from a built companion exe.
# Usage: packaging/windows/build-portable.sh <vaultplay-windows.exe> [arch]
# arch: x86_64 (default) or arm64. EasyTier is pinned and verified.
# Packet.dll (Npcap) is NOT bundled: its license does not permit
# redistribution. See licenses/THIRD-PARTY-NOTICES.txt.
set -eu
cd "$(dirname "$0")/../.."
EXE="${1:?usage: build-portable.sh <vaultplay-windows.exe> [arch]}"
ARCH="${2:-x86_64}"
if [ ! -f "$EXE" ]; then
  echo "error: companion exe not found: $EXE" >&2
  exit 1
fi
VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' crates/vaultplay-windows/Cargo.toml | head -1)"
case "$ARCH" in
  x86_64) ET_SHA256="27af91e270e554709b048bd32327fefd2dfce5062ae1e8701af7550c6f525f84" ;;
  arm64)  ET_SHA256="37023f8a3451c9234b17ee2089a03dc344ce90d803b5b359cb6c46682b0549b4" ;;
  *) echo "error: unknown arch $ARCH" >&2; exit 1 ;;
esac
ET_ZIP="easytier-windows-${ARCH}-v2.6.4.zip"
ET_URL="https://github.com/EasyTier/EasyTier/releases/download/v2.6.4/${ET_ZIP}"
OUT="target/dist/VaultPlay-Windows-${VERSION}-${ARCH}"
rm -rf "$OUT" "$OUT.zip"
mkdir -p "$OUT/easytier" "$OUT/licenses" target/dist
if [ ! -f "target/dist/$ET_ZIP" ]; then
  curl -L --fail -o "target/dist/$ET_ZIP" "$ET_URL"
fi
echo "$ET_SHA256  target/dist/$ET_ZIP" | sha256sum -c -
python3 - "$OUT" "target/dist/$ET_ZIP" <<'PY'
import sys, zipfile, pathlib
out, zpath = pathlib.Path(sys.argv[1]), sys.argv[2]
# The bundled files the companion hash-verifies at runtime
# (PINNED_EASYTIER_FILES in crates/vaultplay-windows;
# Packet.dll is in that table but optional/absent, below). No
# WinDivert32.sys: upstream does not ship one and an unverified
# driver must never ride along.
keep = {"easytier-core.exe", "easytier-cli.exe", "wintun.dll",
        "WinDivert64.sys"}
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
    sys.exit(f"error: EasyTier zip is missing required files: "
             f"{sorted(missing)}; refusing a partial bundle")
PY
install -m755 "$EXE" "$OUT/vaultplay-windows.exe"
install -m644 packaging/windows/README.txt "$OUT/README.txt"
install -m644 LICENSE "$OUT/licenses/VaultPlay-MIT.txt"
for lic in THIRD-PARTY-NOTICES.txt EasyTier-LGPL-3.0.txt GPL-3.0.txt \
           GPL-2.0.txt Wintun-Prebuilt-Binaries-License.txt \
           WinDivert-LICENSE.txt; do
  if [ ! -f "packaging/windows/licenses/$lic" ]; then
    echo "error: missing license file packaging/windows/licenses/$lic" >&2
    exit 1
  fi
  install -m644 "packaging/windows/licenses/$lic" "$OUT/licenses/"
done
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
