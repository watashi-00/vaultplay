# VaultPlay

**Play isolated. Stay in control.**

VaultPlay is an isolated game library for Linux, written in Rust with a
native [Slint](https://slint.dev) interface. Add a Windows game or
`setup.exe`, install it through Proton inside its own sandbox profile,
and launch it from the library afterwards — with the network off, your
real home folder invisible, and hard CPU/RAM caps from a dedicated
cgroup.

![VaultPlay library](docs/screenshot.png)

## Features

- **Game library** with grouping profiles, categories, search across
  profiles, sorting, grid/list views and drag-and-drop add.
- **Install flow**: pick a `setup.exe`; it runs through Proton in the
  game's isolated profile. When the installer finishes successfully,
  the game executable is detected and saved to the library (you choose
  when several candidates are found).
- **Cover art**: your own image first, then art next to the executable,
  then the icon embedded in the executable, then a placeholder. Steam
  capsule lookup is available as an opt-in setting, off by default —
  while it is off, nothing is sent anywhere.
- **Per-game sandbox settings**: network on/off, write access to the
  game folder, CPU and RAM cgroup limits, grouping profile and
  category, with visible validation. A **Use max** button fills each
  limit with what the computer can offer (all logical CPUs / total
  physical RAM), in both the game panel and the defaults in Settings.
- **Busy state with Stop**, streaming execution log, playtime credited
  while the game runs.
- **CLI included**: the same isolation engine is available as the
  `sandbox` command for arbitrary untrusted binaries.
- **Keyboard-complete UI** with visible focus and accessible labels.

## How isolation works

Two layers, no daemon:

1. **cgroup v2** via `systemd-run --user --scope` — every run gets its
   own scope with `CPUQuota`, `MemoryMax`, `MemorySwapMax=0` and
   `TasksMax` (pids). Inspect live runs with `systemd-cgtop`.
2. **bubblewrap** namespaces — user/mount/pid/ipc/uts/cgroup, a network
   namespace with no connectivity by default, read-only system
   directories, fresh `/proc`, `/dev` and `/tmp`, all capabilities
   dropped.

The real home is never mounted. Each game keeps its own `home/` and
`work/` under `~/.local/share/sandbox-manager/profiles/<name>/`,
mounted as `/home/sandbox` and `/work`. Proton runs with its prefix
inside the profile, the game folder mounted read-only at
`/work/steamapps/common/game` (the layout Proton's game-drive
validation expects), GPU render nodes only, one display transport
(the single X11 socket with its cookie, or the Wayland socket — never
both), one audio socket (Pulse preferred, else PipeWire)
and joystick devices only — never raw
keyboard/mouse evdev, never the session D-Bus.

Honest limits: this is defense in depth, not a virtual machine. The
guest shares the host kernel. An X11 client can observe and inject
input into other X11 windows. The audio sockets can capture the
microphone and monitor other sources, not just play sound. Turning
the network on shares the host network namespace, including localhost
services and your LAN. For actively hostile code, a VM is still
stronger.

Adding a game whose folder is a generic location (`~/Downloads`,
`~/Desktop`, Documents, Pictures, …) asks for explicit confirmation
naming the folder that will be exposed to the sandbox, because the
whole folder is mounted, not just the `.exe`. The filesystem root
and your home folder itself can never be exposed, confirmation or
not; the guard is re-checked on every install/play, including for
entries added by older versions.

## Requirements

- Linux with systemd (user scopes + cgroup v2) and bubblewrap (`bwrap`)
- Proton for Windows games (auto-discovered from Steam's
  `compatibilitytools.d`, or set `--proton-dir` / `$SANDBOX_PROTON_DIR`)
- Runtime libraries: fontconfig, libxkbcommon, Wayland client, OpenGL
- `curl` only if you enable the opt-in Steam cover lookup

`sandbox doctor` checks each prerequisite and names the fix for
anything missing, without creating profiles or changing state.

## Install

From a release `.deb`:

```bash
sudo apt install ./vaultplay_0.2.0_amd64.deb
```

From source (Rust stable; build dependencies on Debian/Ubuntu:
`libfontconfig1-dev libxkbcommon-dev libwayland-dev libx11-dev
libgl1-mesa-dev`):

```bash
cargo build --workspace --release
./install.sh
sandbox doctor
```

Build the `.deb` with `packaging/build-deb.sh` after the release build.

## Usage

GUI:

```bash
vaultplay
```

Add a game or setup with **+ Add** (or drop `.exe` files on the
library), open it, click **Install**, and the detected executable is
saved for **Play**. Network is off by default; toggle it per game on
the game's page.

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
(host network namespace, with a warning), `--gui`, `--audio`,
`--input`, `--proton`, `--bind SRC:DST[:ro|rw]`,
`--mount SRC DST ro|rw` (for paths containing `:`),
`--env KEY=VALUE` (allowlisted keys only), `--print-cmd` (pure, creates
nothing), `--version`. Defaults are 200%/4G/512 without Proton and
400%/8G/1024 with it. Bind destinations cannot shadow protected
system, home, runtime or Proton paths, validated by path components.
A profile cannot be removed while its sandbox scope is running, and
removal fails closed if that cannot be verified.

## Native Windows DLLs

Some installers and games need native Windows runtime DLLs that Wine
does not ship (for example `mfc42.dll` for Inno Setup skins). Put 32-bit
DLLs in `~/.local/share/sandbox-manager/host-dlls/i386/` and 64-bit DLLs
in `~/.local/share/sandbox-manager/host-dlls/x86_64/`. Before every
Proton run they are copied into that profile's prefix —
`drive_c/windows/syswow64` and `drive_c/windows/system32` respectively.
Only regular `.dll` files are copied; symlinks in `host-dlls` or in the
destination profile are refused, and destination names that already
exist as Wine builtin links are replaced by the native copy. Changed
sources overwrite the prefix copy; removing a file from `host-dlls` does
not delete copies already inside a prefix. `sandbox doctor` reports how
many DLLs are provisioned.

## Data

The library lives in `~/.local/share/sandbox-manager/library.json`
(schema v2; v1 libraries migrate in place). Writes are atomic with
private permissions and protected by a lock; a library changed on disk
by another instance is reported instead of silently overwritten.
Damaged entries are quarantined individually with a visible notice;
a fully corrupt file is moved aside as
`library.json.corrupt-<timestamp>` instead of being overwritten.

## Development

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

The isolation integration tests use a throwaway home/profile and skip
with a named reason when the host has no systemd user bus or bubblewrap.
Visual fixture: `tests/visual/make-fixture.py <dir> [count]` seeds a
deterministic library; baselines live in `tests/visual/baseline/`.
Design and audit history: `docs/rust-rewrite-spec.md`,
`docs/quality-audit-2026-12-31.md`, `docs/audit-disposition.md`.

## License

MIT for VaultPlay code; see [LICENSE](LICENSE). The interface is built
with Slint under its royalty-free desktop license, with attribution in
the About dialog.
