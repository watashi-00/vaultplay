# VaultPlay

**Play isolated. Stay in control.**

VaultPlay is an isolated game library for Linux. Add a Windows game or
`setup.exe`, install it through Proton inside its own sandbox profile,
and launch it from the library afterwards — with the network off, your
real home folder invisible, and hard CPU/RAM caps from a dedicated
cgroup.

![VaultPlay library](docs/screenshot.png)

## Why

Running an untrusted installer or game binary on your main system gives
it your browser profile, SSH keys, documents and network. VaultPlay
gives each game the opposite: a private home, a private Wine prefix,
no network unless you turn it on, and resource limits the kernel
enforces. The game gets a display, GPU, audio and a controller — and
nothing else.

## Features

- **Game library** with profiles (Default, Gaming, Work, Research, or
  your own), categories, search, sorting and grid/list views.
- **One-click install**: pick a `setup.exe`; it runs through Proton in
  the game's isolated profile. When the installer finishes, the game
  executable is detected automatically and saved to the library.
- **Real cover art**: exact-title Steam capsule lookup first, then the
  icon embedded in the executable, then an elegant black-and-white
  gear placeholder. You can also pick a cover manually.
- **Per-game sandbox settings**: network on/off, write access to the
  game folder, CPU and RAM cgroup limits, profile and category.
- **Playtime and recent activity** tracked per game.
- **CLI included**: the same isolation engine is available as the
  `sandbox` command for arbitrary untrusted binaries.

## How isolation works

Two layers, no daemon:

1. **cgroup v2** via `systemd-run --user --scope` — every run gets its
   own scope with `CPUQuota`, `MemoryMax`, `MemorySwapMax=0` and
   `TasksMax` (pids). Inspect live runs with `systemd-cgtop`.
2. **bubblewrap** namespaces — user/mount/pid/ipc/uts, a network
   namespace with no connectivity by default, read-only system
   directories, fresh `/proc`, `/dev` and `/tmp`, all capabilities
   dropped.

The real home is never mounted. Each game keeps its own `home/` and
`work/` under `~/.local/share/sandbox-manager/profiles/<name>/`,
mounted as `/home/sandbox` and `/work`. Proton runs with its prefix
inside the profile, the game folder mounted read-only at
`/work/steamapps/common/game` (the layout Proton's game-drive
validation expects), GPU via `/dev/dri` + NVIDIA nodes, Wayland/X11
display, PipeWire/Pulse audio and joystick devices only — never raw
keyboard/mouse evdev, never the session D-Bus.

This is defense in depth, not a virtual machine: the guest shares the
host kernel, the display socket can see other X11 windows, and audio
exposes the sound server. For actively hostile code, a VM is still
stronger.

## Requirements

- Linux with systemd (user scopes + cgroup v2) and bubblewrap (`bwrap`)
- Python 3 with PyGObject / GTK 4 for the GUI
- Proton (auto-discovered from Steam's `compatibilitytools.d`, or set
  `--proton-dir` / `$SANDBOX_PROTON_DIR`)

## Install

```bash
git clone <this-repo> vaultplay
cd vaultplay
install -Dm755 sandbox    ~/.local/bin/sandbox
install -Dm755 vaultplay  ~/.local/bin/vaultplay
install -Dm644 sandbox_library.py ~/.local/bin/sandbox_library.py
install -Dm644 vaultplay.desktop ~/.local/share/applications/vaultplay.desktop
```

## Usage

GUI:

```bash
vaultplay
```

Add a game or setup with **＋**, click **Install (setup)**, and the
detected executable is saved for **▶ Play**. Network is off by default;
toggle it per game on the game's page.

CLI:

```bash
sandbox run -- ./untrusted-binary
sandbox run --name mygame --proton \
  --bind ~/Games/MyGame:/work/steamapps/common/game:ro \
  -- /work/steamapps/common/game/MyGame.exe
sandbox shell --name test
sandbox list
sandbox rm test
sandbox doctor
```

Useful flags: `--cpu 400%`, `--mem 8G`, `--pids 1024`, `--net`
(opt-in, with a warning), `--gui`, `--audio`, `--input`, `--proton`,
`--bind SRC:DST[:ro|rw]`, `--env KEY=VALUE`, `--print-cmd`. CPU/RAM
limits are validated before a profile is created. Bind destinations
cannot shadow protected system, home, runtime or Proton paths, and
`--env` cannot replace the sandbox home, PATH, loader or Proton
variables. A profile cannot be removed while its sandbox scope is
running.

The library JSON is written atomically with private permissions. If
it is damaged or malformed, VaultPlay moves it aside as
`library.json.corrupt-<timestamp>` instead of silently overwriting it
on the next save.

## Cover art lookup

When a game has no local cover, VaultPlay queries the public Steam
store search with the game's name and downloads the capsule art only on
an exact title match (a wrong edition is worse than no cover). If that
fails, the icon embedded in the executable is extracted with a pure
PE resource parser — the binary is read, never executed. Results are
cached under `~/.local/share/sandbox-manager/covers/` and retried at
most once a week.

## Tests

```bash
python3 tests/test_library.py   # library, profiles, cover lookup, icon parser
python3 tests/test_sandbox.py   # isolation: home, network, cgroup limits
```

## Layout

- `vaultplay` — GTK 4 library GUI (English, restrained black-and-white theme)
- `sandbox` — isolation CLI (cgroup + bubblewrap + Proton)
- `sandbox_library.py` — library model, install/play commands,
  post-setup executable detection, cover lookup, PE icon extraction
- `tests/` — unit and isolation tests
