#!/usr/bin/env python3
"""Unit tests for sandbox_library (no GTK, no Proton, no untrusted code)."""
import sys
import tempfile
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
from sandbox_library import (Library, GAME_BIND_DST, find_steam_cover,
                             extract_exe_icon_bytes, normalize_game_name,
                             validate_limits)  # noqa: E402


def check(name, cond, detail=""):
    print(f"{'PASS' if cond else 'FAIL'}  {name}  {detail}")
    return bool(cond)


def _raises(fn):
    try:
        fn()
    except ValueError:
        return True
    return False


def main():
    results = []
    with tempfile.TemporaryDirectory() as td:
        td = Path(td)
        lib = Library(base=td / "data")
        src = td / "My Game"
        src.mkdir()
        (src / "setup.exe").write_bytes(b"MZ" + b"\0" * 100)
        (src / "MyGame.exe").write_bytes(b"MZ" + b"\0" * 5000)

        setup = lib.add(src / "setup.exe")
        results.append(check("setup detected, name from folder",
                             setup["kind"] == "setup" and setup["name"] == "My Game"))
        cmd = lib.install_command(setup, "sandbox")
        results.append(check("install binds source ro at steamapps layout, net off",
                             f"{src}:{GAME_BIND_DST}:ro" in cmd
                             and "--net" not in cmd
                             and cmd[-1] == f"{GAME_BIND_DST}/setup.exe",
                             " ".join(cmd)))

        # simulate installer output inside the profile prefix
        prof = lib.profile_dir(setup)
        drive_c = prof / "home/proton-compat/pfx/drive_c"
        game_dir = drive_c / "Program Files/My Game"
        game_dir.mkdir(parents=True)
        (game_dir / "MyGame.exe").write_bytes(b"MZ" + b"\0" * 900000)
        (game_dir / "unins000.exe").write_bytes(b"MZ" + b"\0" * 800000)
        (drive_c / "windows/system32/wineboot.exe").parent.mkdir(parents=True)
        (drive_c / "windows/system32/wineboot.exe").write_bytes(b"MZ" + b"\0" * 10)
        setup["exe_snapshot"] = {}
        candidates = lib.detect_installed(setup)
        results.append(check("detect finds game exe, skips uninstaller",
                             candidates and candidates[0]["rel"].endswith("MyGame.exe")
                             and all("unins" not in c["rel"] for c in candidates),
                             str(candidates)))

        setup["installed_exe"] = candidates[0]["host_path"]
        play = lib.play_command(setup, "sandbox")
        results.append(check("play runs installed exe from profile home",
                             play[-1].startswith("/home/sandbox/proton-compat/pfx/drive_c/")
                             and play[-1].endswith("MyGame.exe"), " ".join(play)))

        direct = lib.add(src / "MyGame.exe")
        results.append(check("direct game entry playable without install",
                             direct["kind"] == "game" and lib.playable(direct)))
        direct["net"] = True
        results.append(check("net toggle adds --net",
                             "--net" in lib.play_command(direct, "sandbox")))

        reloaded = Library(base=td / "data")
        results.append(check("library persists to disk",
                             len(reloaded.entries) == 2
                             and reloaded.get(setup["id"])["installed_exe"]))
        lib.remove(direct["id"])
        results.append(check("remove drops entry", lib.get(direct["id"]) is None))

        results.append(check("default profiles seeded",
                             [p["id"] for p in lib.profiles[:4]] ==
                             ["default", "gaming", "work", "research"]
                             and setup["sandbox_profile"] == "default"
                             and setup["category"] == "Games"))
        prof = lib.add_profile("Retro", "Old games")
        lib.set_active_profile("gaming")
        reloaded2 = Library(base=td / "data")
        results.append(check("profiles persist, active profile saved",
                             reloaded2.get_profile(prof["id"])["name"] == "Retro"
                             and reloaded2.active_profile == "gaming"))

        try:
            lib.add(src / "setup.exe")
            duplicate_rejected = False
        except ValueError:
            duplicate_rejected = True
        results.append(check("duplicate source exe rejected", duplicate_rejected))
        results.append(check("limits normalized and invalid limits rejected",
                             validate_limits("400%", "8g") == ("400%", "8G")
                             and all(_raises(lambda: validate_limits(cpu, mem))
                                     for cpu, mem in [("0%", "8G"),
                                                      ("400", "8G"),
                                                      ("400%", "8"),
                                                      ("99999%", "8G")])))
        cover = td / "data/covers" / f"{setup['id']}-steam.jpg"
        cover.parent.mkdir(parents=True, exist_ok=True)
        cover.write_bytes(b"cover")
        lib.remove(setup["id"])
        results.append(check("remove also deletes cached covers",
                             not cover.exists()))
        corrupt_dir = td / "corrupt"
        corrupt_dir.mkdir()
        (corrupt_dir / "library.json").write_text("{not json")
        corrupt = Library(base=corrupt_dir)
        corrupt.save()
        results.append(check("corrupt library backed up, not silently lost",
                             corrupt.entries == []
                             and list(corrupt_dir.glob("library.json.corrupt-*"))))
        try:
            lib.host_to_sandbox(setup, td / "outside.exe")
            escape_rejected = False
        except ValueError:
            escape_rejected = True
        results.append(check("host path outside profile rejected",
                             escape_rejected))

    class FakeResp:
        def __init__(self, blob): self.blob = blob
        def read(self): return self.blob
        def __enter__(self): return self
        def __exit__(self, *a): return False

    def fake_opener(url, timeout=8):
        if "storesearch" in url:
            return FakeResp(b'{"items":[{"id":999,"name":"Other Game"},'
                            b'{"id":123,"name":"My Game"}]}')
        assert "/123/" in url, url
        return FakeResp(b"\xff\xd8\xff" + b"x" * 9000)

    found = find_steam_cover("My Game", opener=fake_opener)
    results.append(check("steam cover picks exact title match",
                         bool(found) and "/123/" in found[1]
                         and normalize_game_name("My Game!") == "mygame"))
    results.append(check("icon extractor rejects non-PE data",
                         extract_exe_icon_bytes(b"not an exe") is None
                         and extract_exe_icon_bytes(b"") is None))

    print(f"\n{sum(results)}/{len(results)} passed")
    return 0 if all(results) else 1


if __name__ == "__main__":
    sys.exit(main())
