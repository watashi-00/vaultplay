#!/usr/bin/env python3
"""Deterministic visual-test fixture: a seeded VaultPlay home.

Usage: make-fixture.py <dir> [count]
Creates <dir>/library.json (schema v2) with synthetic entries and solid
color covers, plus fake .exe sources under <dir>/sources. Development
only: fixture screenshots are never delivery proof.
"""
import json
import struct
import sys
import zlib
from pathlib import Path


def png(width, height, rgb):
    def chunk(tag, data):
        raw = tag + data
        return struct.pack(">I", len(data)) + raw + struct.pack(
            ">I", zlib.crc32(raw) & 0xFFFFFFFF)
    ihdr = struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0)
    scan = b"".join(b"\x00" + bytes(rgb) * width for _ in range(height))
    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", ihdr)
            + chunk(b"IDAT", zlib.compress(scan)) + chunk(b"IEND", b""))


def main():
    base = Path(sys.argv[1])
    count = int(sys.argv[2]) if len(sys.argv) > 2 else 12
    (base / "covers").mkdir(parents=True, exist_ok=True)
    entries = []
    colors = [(58, 58, 64), (44, 62, 80), (64, 44, 44), (40, 64, 52),
              (70, 58, 36), (52, 44, 72)]
    for i in range(count):
        name = f"Fixture Game {i + 1:02d}"
        entry_id = f"fixture-game-{i + 1:02d}"
        src_dir = base / "sources" / name
        src_dir.mkdir(parents=True, exist_ok=True)
        exe = src_dir / ("setup.exe" if i % 3 == 0 else f"Game{i + 1}.exe")
        pe = bytearray(4096)
        pe[0:2] = b"MZ"
        pe[0x3c:0x40] = (0x80).to_bytes(4, "little")
        pe[0x80:0x84] = b"PE\0\0"
        exe.write_bytes(bytes(pe))
        (base / "covers" / f"{entry_id}.png").write_bytes(
            png(300, 450, colors[i % len(colors)]))
        entries.append({
            "id": entry_id, "name": name, "profile": entry_id,
            "source_exe": str(exe),
            "kind": "setup" if i % 3 == 0 else "game",
            "installed_exe": None, "cpu": "400%", "mem": "8G",
            "net": False, "write_game_dir": False, "exe_snapshot": {},
            "created": 1700000000 + i, "last_run": None,
            "sandbox_profile": ["default", "gaming", "work",
                                "research"][i % 4],
            "category": ["Games", "Tools", "Apps", "Others"][i % 4],
            "play_seconds": i * 600,
        })
    library = {
        "schema_version": 2,
        "entries": entries,
        "profiles": [
            {"id": "default", "name": "Default",
             "description": "General purpose", "icon": ""},
            {"id": "gaming", "name": "Gaming",
             "description": "Games only", "icon": ""},
            {"id": "work", "name": "Work",
             "description": "Development & Tools", "icon": ""},
            {"id": "research", "name": "Research",
             "description": "AI / Experiments", "icon": ""},
        ],
        "active_profile": "default",
        "settings": {"net": False, "cpu": "400%", "mem": "8G",
                     "steam_covers": False},
    }
    (base / "library.json").write_text(json.dumps(library, indent=2))
    print(f"fixture home: {base} ({count} entries)")


if __name__ == "__main__":
    main()
