#!/usr/bin/env python3
"""Library model for the sandbox manager GUI.

Pure logic, no GTK: entries persisted as JSON, install/play command
building, and post-setup detection of the installed game executable by
diffing .exe snapshots of the profile before/after the installer ran.
"""
import json
import os
import re
import time
import unicodedata
from pathlib import Path

BASE = Path(os.environ.get("SANDBOX_MANAGER_HOME",
                           Path.home() / ".local/share/sandbox-manager"))

SETUP_HINTS = ("setup", "install", "installer", "unins", "redist",
               "vcredist", "dxsetup", "directx", "crashhandler",
               "unitycrash", "helper", "updater", "patch")
GAME_BIND_DST = "/work/steamapps/common/game"

DEFAULT_PROFILES = [
    {"id": "default", "name": "Default", "description": "General purpose",
     "icon": "⬡"},
    {"id": "gaming", "name": "Gaming", "description": "Games only",
     "icon": "▣"},
    {"id": "work", "name": "Work", "description": "Development & Tools",
     "icon": "▤"},
    {"id": "research", "name": "Research", "description": "AI / Experiments",
     "icon": "⚗"},
]
CATEGORIES = ("Games", "Tools", "Apps", "Others")
CPU_RE = re.compile(r"^(?:[1-9][0-9]{0,3})%$")
MEM_RE = re.compile(r"^[1-9][0-9]*(?:\.[0-9]+)?[KMGT]$", re.IGNORECASE)


def validate_limits(cpu, mem):
    """Return normalized (cpu, mem) or raise ValueError with a UI message."""
    cpu = str(cpu or "").strip()
    mem = str(mem or "").strip().upper()
    if not CPU_RE.fullmatch(cpu) or int(cpu[:-1]) > 6400:
        raise ValueError("CPU limit must look like 400% (1% to 6400%).")
    if not MEM_RE.fullmatch(mem):
        raise ValueError("RAM limit must look like 8G, 512M or 1.5G.")
    return cpu, mem


def slugify(name):
    name = unicodedata.normalize("NFKD", name).encode("ascii", "ignore").decode()
    slug = re.sub(r"[^A-Za-z0-9]+", "-", name).strip("-").lower()
    return slug or "game"


class Library:
    def __init__(self, base=BASE):
        self.base = Path(base)
        self.file = self.base / "library.json"
        self.entries = []
        self.profiles = [dict(p) for p in DEFAULT_PROFILES]
        self.active_profile = "default"
        self.settings = {"net": False, "cpu": "400%", "mem": "8G"}
        if self.file.is_file():
            try:
                data = json.loads(self.file.read_text())
                if not isinstance(data, dict):
                    raise ValueError("library root is not an object")
                entries = data.get("entries", [])
                profiles = data.get("profiles") or []
                if not isinstance(entries, list) or not all(
                        isinstance(e, dict) and e.get("id") and
                        e.get("name") and e.get("source_exe") and
                        e.get("profile") and e.get("kind") in ("game", "setup")
                        for e in entries):
                    raise ValueError("library entries are malformed")
                if profiles and (not isinstance(profiles, list) or not all(
                        isinstance(pr, dict) and pr.get("id") and pr.get("name")
                        for pr in profiles)):
                    raise ValueError("library profiles are malformed")
                self.entries = entries
                if profiles:
                    self.profiles = profiles
                self.active_profile = data.get("active_profile", "default")
                if isinstance(data.get("settings"), dict):
                    self.settings.update(data["settings"])
            except (ValueError, OSError):
                # Never silently replace a damaged library on the next save.
                backup = self.file.with_name(
                    f"library.json.corrupt-{int(time.time())}")
                try:
                    self.file.replace(backup)
                except OSError:
                    pass
                self.entries = []
        if not any(p["id"] == self.active_profile for p in self.profiles):
            self.active_profile = self.profiles[0]["id"]
        for entry in self.entries:  # backfill fields added after first release
            entry.setdefault("sandbox_profile", "default")
            entry.setdefault("category", "Games")
            entry.setdefault("play_seconds", 0)

    def save(self):
        self.base.mkdir(parents=True, exist_ok=True)
        tmp = self.file.with_suffix(".json.tmp")
        payload = json.dumps(
            {"entries": self.entries, "profiles": self.profiles,
             "active_profile": self.active_profile,
             "settings": self.settings}, indent=2)
        with tmp.open("w") as fh:
            fh.write(payload)
            fh.flush()
            os.fsync(fh.fileno())
        tmp.chmod(0o600)
        tmp.replace(self.file)

    # -- sandbox profiles (library grouping, not the per-game prefix) -------
    def get_profile(self, profile_id):
        return next((p for p in self.profiles if p["id"] == profile_id), None)

    def add_profile(self, name, description="Custom profile"):
        name = (name or "").strip()
        if not name:
            raise ValueError("profile name is empty")
        base_id = slugify(name)
        profile_id, n = base_id, 2
        while self.get_profile(profile_id):
            profile_id = f"{base_id}-{n}"
            n += 1
        profile = {"id": profile_id, "name": name,
                   "description": description or "Custom profile", "icon": "⬡"}
        self.profiles.append(profile)
        self.active_profile = profile_id
        self.save()
        return profile

    def update_profile(self, profile_id, name=None, description=None):
        profile = self.get_profile(profile_id)
        if not profile:
            return None
        if name and name.strip():
            profile["name"] = name.strip()
        if description is not None:
            profile["description"] = description.strip()
        self.save()
        return profile

    def set_active_profile(self, profile_id):
        if self.get_profile(profile_id):
            self.active_profile = profile_id
            self.save()

    def get(self, entry_id):
        return next((e for e in self.entries if e["id"] == entry_id), None)

    def profile_dir(self, entry):
        return self.base / "profiles" / entry["profile"]

    def add(self, exe_path, name=None):
        exe = Path(exe_path).expanduser().resolve()
        if not exe.is_file():
            raise ValueError(f"file does not exist: {exe}")
        if exe.suffix.lower() != ".exe":
            raise ValueError(f"expected a .exe file: {exe.name}")
        duplicate = next((e for e in self.entries
                          if Path(e["source_exe"]).resolve() == exe), None)
        if duplicate:
            raise ValueError(f"already in the library: {duplicate['name']}")
        cpu, mem = validate_limits(self.settings.get("cpu", "400%"),
                                   self.settings.get("mem", "8G"))
        stem = exe.parent.name if exe.stem.lower() in ("setup", "install", "installer") else exe.stem
        name = name or stem
        base_id = slugify(name)
        entry_id, n = base_id, 2
        while self.get(entry_id):
            entry_id = f"{base_id}-{n}"
            n += 1
        is_setup = any(h in exe.stem.lower() for h in ("setup", "install"))
        entry = {
            "id": entry_id,
            "name": name,
            "profile": entry_id,
            "source_exe": str(exe),
            "kind": "setup" if is_setup else "game",
            "installed_exe": None,      # host path inside the profile
            "cpu": cpu,
            "mem": mem,
            "net": bool(self.settings.get("net", False)),
            "write_game_dir": False,
            "exe_snapshot": {},
            "created": int(time.time()),
            "last_run": None,
            "sandbox_profile": self.active_profile,
            "category": "Games",
            "play_seconds": 0,
        }
        self.entries.append(entry)
        self.save()
        return entry

    def remove(self, entry_id):
        entry = self.get(entry_id)
        self.entries = [e for e in self.entries if e["id"] != entry_id]
        if entry:
            covers = self.base / "covers"
            for path in covers.glob(f"{entry_id}*"):
                if path.is_file():
                    path.unlink(missing_ok=True)
            picked = entry.get("cover")
            if picked:
                picked_path = Path(picked)
                try:
                    if picked_path.resolve().is_relative_to(covers.resolve()):
                        picked_path.unlink(missing_ok=True)
                except (OSError, ValueError):
                    pass
        self.save()

    # -- executable detection -------------------------------------------------
    def snapshot_exes(self, entry):
        """Map of profile-relative .exe path -> [size, mtime]."""
        prof = self.profile_dir(entry)
        roots = [prof / "home" / "proton-compat" / "pfx" / "drive_c",
                 prof / "work"]
        found = {}
        for root in roots:
            if not root.is_dir():
                continue
            for exe in root.rglob("*.[eE][xX][eE]"):
                try:
                    st = exe.stat()
                except OSError:
                    continue
                found[str(exe.relative_to(prof))] = [st.st_size, int(st.st_mtime)]
        return found

    def detect_installed(self, entry):
        """Ranked candidate game executables created/changed since snapshot."""
        before = entry.get("exe_snapshot") or {}
        after = self.snapshot_exes(entry)
        tokens = [t for t in re.split(r"[^a-z0-9]+", entry["name"].lower()) if len(t) > 2]
        candidates = []
        for rel, meta in after.items():
            if before.get(rel) == meta:
                continue
            stem = Path(rel).stem.lower()
            if any(h in stem for h in SETUP_HINTS):
                continue
            score = meta[0]  # bigger binary wins ties
            if any(t in stem or t in rel.lower() for t in tokens):
                score += 10**12
            if "program files" in rel.lower():
                score += 10**11
            candidates.append((score, rel, meta[0]))
        candidates.sort(reverse=True)
        return [{"rel": rel, "size": size,
                 "host_path": str(self.profile_dir(entry) / rel)}
                for _score, rel, size in candidates]

    # -- commands -------------------------------------------------------------
    def _base_cmd(self, entry, sandbox_cmd):
        cpu, mem = validate_limits(entry.get("cpu", "400%"),
                                   entry.get("mem", "8G"))
        cmd = [str(sandbox_cmd), "run", "--name", entry["profile"],
               "--proton", "--cpu", cpu, "--mem", mem]
        if entry.get("net"):
            cmd.append("--net")
        return cmd

    def install_command(self, entry, sandbox_cmd):
        exe = Path(entry["source_exe"])
        return (self._base_cmd(entry, sandbox_cmd) +
                ["--bind", f"{exe.parent}:{GAME_BIND_DST}:ro",
                 "--", f"{GAME_BIND_DST}/{exe.name}"])

    def host_to_sandbox(self, entry, host_path):
        prof = self.profile_dir(entry).resolve()
        target = Path(host_path).resolve()
        if not target.is_relative_to(prof):
            raise ValueError(f"path outside profile: {host_path}")
        rel = target.relative_to(prof)
        parts = rel.parts
        if parts[0] == "home":
            return "/home/sandbox/" + "/".join(parts[1:])
        if parts[0] == "work":
            return "/work/" + "/".join(parts[1:])
        raise ValueError(f"path outside profile: {host_path}")

    def play_command(self, entry, sandbox_cmd):
        cmd = self._base_cmd(entry, sandbox_cmd)
        installed = entry.get("installed_exe")
        if installed and Path(installed).is_file():
            return cmd + ["--", self.host_to_sandbox(entry, installed)]
        exe = Path(entry["source_exe"])
        mode = "rw" if entry.get("write_game_dir") else "ro"
        return (cmd + ["--bind", f"{exe.parent}:{GAME_BIND_DST}:{mode}",
                       "--", f"{GAME_BIND_DST}/{exe.name}"])

    def playable(self, entry):
        installed = entry.get("installed_exe")
        return bool(installed and Path(installed).is_file()) or entry["kind"] == "game"


# -- cover art: real cover lookup + executable icon extraction -------------
import json as _json
import struct as _struct
import urllib.parse as _urlparse
import urllib.request as _urlrequest


def normalize_game_name(name):
    return re.sub(r"[^a-z0-9]+", "", (name or "").lower())


def find_steam_cover(name, opener=None, timeout=8):
    """Return (image_bytes, source_url) for a real Steam capsule, or None.

    Uses the public Steam store search (no key). Only the game name is
    sent. Prefers an exact normalized title match, then the first result.
    """
    opener = opener or _urlrequest.urlopen
    query = _urlparse.urlencode({"term": name, "cc": "US", "l": "english"})
    search_url = f"https://store.steampowered.com/api/storesearch/?{query}"
    try:
        with opener(search_url, timeout=timeout) as resp:
            data = _json.loads(resp.read().decode("utf-8", "replace"))
    except Exception:
        return None
    items = [i for i in data.get("items", []) if i.get("id")]
    if not items:
        return None
    wanted = normalize_game_name(name)
    items = [i for i in items
             if normalize_game_name(i.get("name")) == wanted]
    if not items:
        return None  # wrong edition is worse than the exe icon / gear
    app_id = items[0]["id"]
    for filename in ("library_600x900_2x.jpg", "library_600x900.jpg",
                     "capsule_616x353.jpg", "header.jpg"):
        url = (f"https://cdn.akamai.steamstatic.com/steam/apps/"
               f"{app_id}/{filename}")
        try:
            with opener(url, timeout=timeout) as resp:
                blob = resp.read()
        except Exception:
            continue
        if len(blob) > 8000 and blob[:3] == b"\xff\xd8\xff":
            return blob, url
    return None


def extract_exe_icon_bytes(data):
    """Extract the largest icon from a PE executable as .ico bytes.

    Pure parser (no execution): walks the .rsrc directory for
    RT_GROUP_ICON / RT_ICON entries and rebuilds an ICO container.
    Returns None when the file has no usable icon.
    """
    try:
        if len(data) < 0x40 or data[:2] != b"MZ":
            return None
        pe_off = _struct.unpack_from("<I", data, 0x3C)[0]
        if data[pe_off:pe_off + 4] != b"PE\0\0":
            return None
        coff = pe_off + 4
        n_sections = _struct.unpack_from("<H", data, coff + 2)[0]
        opt_size = _struct.unpack_from("<H", data, coff + 16)[0]
        opt = coff + 20
        magic = _struct.unpack_from("<H", data, opt)[0]
        dir_base = opt + (112 if magic == 0x20B else 96)
        rsrc_rva, _rsrc_size = _struct.unpack_from("<II", data, dir_base + 16)
        if not rsrc_rva:
            return None
        sections = []
        sec_off = opt + opt_size
        for i in range(n_sections):
            off = sec_off + i * 40
            vsize, vaddr, raw_size, raw_ptr = _struct.unpack_from(
                "<IIII", data, off + 8)
            sections.append((vaddr, max(vsize, raw_size), raw_ptr))

        def rva_to_off(rva):
            for vaddr, vsize, raw_ptr in sections:
                if vaddr <= rva < vaddr + vsize:
                    return raw_ptr + (rva - vaddr)
            return None

        rsrc_off = rva_to_off(rsrc_rva)
        if rsrc_off is None:
            return None

        def dir_entries(off):
            _c, _t, _maj, _min, named, ids = _struct.unpack_from("<IIHHHH", data, off)
            entries = []
            for i in range(named + ids):
                name, target = _struct.unpack_from(
                    "<II", data, off + 16 + i * 8)
                entries.append((name & 0x7FFFFFFF, bool(name & 0x80000000),
                                target))
            return entries

        def data_entry(target):
            off = rsrc_off + (target & 0x7FFFFFFF)
            rva, size = _struct.unpack_from("<II", data, off)
            start = rva_to_off(rva)
            return data[start:start + size] if start is not None else b""

        icons, groups = {}, []
        for type_id, _named, target in dir_entries(rsrc_off):
            if type_id not in (3, 14) or not (target & 0x80000000):
                continue
            for _name_id, _n, sub in dir_entries(
                    rsrc_off + (target & 0x7FFFFFFF)):
                if not (sub & 0x80000000):
                    continue
                for _lang, _n2, leaf in dir_entries(
                        rsrc_off + (sub & 0x7FFFFFFF)):
                    if leaf & 0x80000000:
                        continue
                    blob = data_entry(leaf)
                    if type_id == 14:
                        groups.append(blob)
                    else:
                        icons[_name_id] = blob
        best = None
        for group in groups:
            if len(group) < 6:
                continue
            count = _struct.unpack_from("<H", group, 4)[0]
            entries = []
            for i in range(count):
                off = 6 + i * 14
                if off + 14 > len(group):
                    break
                (width, height, colors, _res, planes, bitcount,
                 size, icon_id) = _struct.unpack_from(
                     "<BBBBHHIH", group, off)
                image = icons.get(icon_id)
                if image:
                    entries.append((width or 256, height or 256, colors,
                                    planes, bitcount, image))
            if entries and (best is None or
                            max(e[0] * e[1] for e in entries) >
                            max(e[0] * e[1] for e in best)):
                best = entries
        if not best:
            return None
        best.sort(key=lambda e: e[0] * e[1], reverse=True)
        header = _struct.pack("<HHH", 0, 1, len(best))
        offset = 6 + 16 * len(best)
        directory, images = b"", b""
        for width, height, colors, planes, bitcount, image in best:
            directory += _struct.pack(
                "<BBBBHHII", width % 256, height % 256, colors, 0,
                planes, bitcount, len(image), offset)
            images += image
            offset += len(image)
        return header + directory + images
    except Exception:
        return None
