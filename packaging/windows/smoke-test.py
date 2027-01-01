#!/usr/bin/env python3
"""Smoke-test the Windows portable zip (and optionally the NSIS
installer): exact required contents, complete licenses, no
Packet.dll/Npcap, and a static-CRT companion (no vcruntime/msvcp/
ucrtbase imports in vaultplay-windows.exe).

Usage:
  packaging/windows/smoke-test.py <VaultPlay-Windows-*.zip> [setup.exe]
"""
import pathlib
import struct
import sys
import zipfile

REQUIRED = {
    "vaultplay-windows.exe",
    "README.txt",
    "SHA256SUMS.txt",
    "easytier/easytier-core.exe",
    "easytier/easytier-cli.exe",
    "easytier/wintun.dll",
    "easytier/WinDivert64.sys",
    "licenses/VaultPlay-MIT.txt",
    "licenses/THIRD-PARTY-NOTICES.txt",
    "licenses/EasyTier-LGPL-3.0.txt",
    "licenses/GPL-3.0.txt",
    "licenses/GPL-2.0.txt",
    "licenses/Wintun-Prebuilt-Binaries-License.txt",
    "licenses/WinDivert-LICENSE.txt",
}
FORBIDDEN_BASENAMES = {"packet.dll"}
# msvcrt.dll is an always-present system DLL, not the VC++
# redistributable; vcruntime/msvcp/ucrtbase are the dynamic CRT.
CRT_DLLS = ("vcruntime", "msvcp", "ucrtbase", "api-ms-crt")


def pe_imports(data):
    """Imported DLL names from a PE32/PE32+ image."""
    if data[:2] != b"MZ":
        raise ValueError("not a PE image (no MZ header)")
    pe_off = struct.unpack_from("<I", data, 0x3C)[0]
    if data[pe_off:pe_off + 4] != b"PE\0\0":
        raise ValueError("not a PE image (no PE signature)")
    num_sections = struct.unpack_from("<H", data, pe_off + 6)[0]
    opt_size = struct.unpack_from("<H", data, pe_off + 20)[0]
    opt = pe_off + 24
    magic = struct.unpack_from("<H", data, opt)[0]
    if magic == 0x20B:  # PE32+
        dd_base = opt + 112
    elif magic == 0x10B:  # PE32
        dd_base = opt + 96
    else:
        raise ValueError(f"unknown PE optional-header magic {magic:#x}")
    import_rva = struct.unpack_from("<I", data, dd_base + 8)[0]
    if import_rva == 0:
        return []
    sections = []
    sec = opt + opt_size
    for i in range(num_sections):
        off = sec + i * 40
        vsize, vaddr, raw_size, raw_ptr = struct.unpack_from(
            "<IIII", data, off + 8)
        sections.append((vaddr, max(vsize, raw_size), raw_ptr))

    def rva_to_off(rva):
        for vaddr, span, raw_ptr in sections:
            if vaddr <= rva < vaddr + span:
                return raw_ptr + (rva - vaddr)
        raise ValueError(f"RVA {rva:#x} outside all sections")

    imports = []
    desc = rva_to_off(import_rva)
    while True:
        fields = struct.unpack_from("<IIIII", data, desc)
        if fields == (0, 0, 0, 0, 0):
            break
        name_off = rva_to_off(fields[3])
        end = data.index(b"\0", name_off)
        imports.append(data[name_off:end].decode("ascii", "replace"))
        desc += 20
    return imports


def fail(msg):
    print(f"FAIL: {msg}", file=sys.stderr)
    return 1


def main(argv):
    if len(argv) < 2:
        print(__doc__, file=sys.stderr)
        return 2
    zip_path = pathlib.Path(argv[1])
    if not zip_path.is_file():
        return fail(f"zip not found: {zip_path}")
    with zipfile.ZipFile(zip_path) as z:
        names = [n for n in z.namelist() if not n.endswith("/")]
        # Strip the single top-level folder.
        tops = {n.split("/")[0] for n in names}
        if len(tops) != 1:
            return fail(f"zip must have one top-level folder, got {tops}")
        rel = {n.split("/", 1)[1] for n in names if "/" in n}
        missing = REQUIRED - rel
        if missing:
            return fail(f"zip missing required files: {sorted(missing)}")
        for name in rel:
            if pathlib.PurePosixPath(name).name.lower() in FORBIDDEN_BASENAMES:
                return fail(f"zip must not bundle {name} "
                            "(Npcap redistribution is not licensed)")
        top = next(iter(tops))
        exe = z.read(f"{top}/vaultplay-windows.exe")
        sums = z.read(f"{top}/SHA256SUMS.txt").decode()
        for required in REQUIRED - {"SHA256SUMS.txt"}:
            if required not in sums:
                return fail(f"SHA256SUMS.txt does not cover {required}")
    try:
        imports = pe_imports(exe)
    except ValueError as e:
        return fail(f"vaultplay-windows.exe: {e}")
    crt = [d for d in imports
           if d.lower().startswith(CRT_DLLS)]
    if crt:
        return fail(f"vaultplay-windows.exe imports dynamic CRT {crt}; "
                    "static CRT (.cargo/config.toml) is not in effect")
    print(f"ok: {zip_path} contents, licenses, no Packet.dll, "
          f"static CRT (imports: {', '.join(imports) or 'none'})")
    if len(argv) > 2:
        setup = pathlib.Path(argv[2])
        if not setup.is_file() or setup.stat().st_size == 0:
            return fail(f"installer missing or empty: {setup}")
        if setup.read_bytes()[:2] != b"MZ":
            return fail(f"installer is not a PE image: {setup}")
        print(f"ok: installer {setup} ({setup.stat().st_size} bytes)")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
