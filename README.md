# VaultPlay

**Play isolated. Stay in control.**

VaultPlay is an isolated game library for Linux, written in Rust with a
native [Slint](https://slint.dev) interface. Add a Windows game or
`setup.exe`, install it through Proton inside its own sandbox profile,
and launch it from the library afterwards — with the network off, your
real home folder invisible, and hard CPU/RAM caps from a dedicated
cgroup.

![VaultPlay library](docs/screenshot.png)

![VaultPlay Game Servers](docs/screenshot-game-servers.png)

![VaultPlay game page](docs/screenshot-game.png)

## Features

- **Game library** with grouping profiles, categories, search across
  profiles, sorting, grid/list views and drag-and-drop add. A
  **My games** section in the sidebar lists every game with its
  cover icon, most recently played first.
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
- **Per-game compatibility**: Auto/DXVK/WineD3D renderer, Wine
  virtual-desktop window with configurable resolution,
  discrete/integrated GPU preference, and an optional DXVK
  frame-rate cap, and a per-game Proton build selector. A legacy
  Direct3D preset applies DXVK in a 1024x768 virtual desktop with
  the integrated GPU (when present) and a 30 FPS cap.
- **Limited Steam bridge** (opt-in, per game): Steam imports capture
  the app id; enabling the bridge exposes only the host
  `steamclient.so` libraries (read-only) and the Steam IPC pipe, so
  Steamworks/DRM games can talk to your running, logged-in Steam
  client without your home, Steam config or credentials entering the
  sandbox. Off by default; Steam must be running.
- **Game Servers page**: Available Games is the host selector
  (selecting a game hosts it: LAN toggle, Open to world room and
  how many instances it may open, 1-16), Join takes an invite
  code, and the Peers Connection Viewer shows who is connected.
  Instance layout and input live in each game's Multiplayer
  popup: drag real detected keyboards, mice and controllers onto
  instances; assignments are exclusive per instance and saved
  per game, and no device path is typed by hand.
- **Open to world rooms**: host an invite-only EasyTier virtual
  LAN from Game Servers (or `sandbox room host`); a friend joins
  with the invite code from their own VaultPlay and instance.
  The host keeps a stable room address (10.144.144.1), UDP
  broadcast discovery is relayed between room peers, and the
  pinned EasyTier release is downloaded and SHA-256-verified on
  first use (overrides that do not match the pin are rejected).
  A one-time polkit grant gives the sidecars exactly the
  TUN/capture capabilities they need, with the exact paths in
  the prompt; without it the room refuses to start instead of
  degrading to a no-TUN SOCKS5 listener. See
  [docs/multiplayer.md](docs/multiplayer.md).
- **Busy state with Stop**, streaming execution log, playtime credited
  while the game runs.
- **CLI included**: the same isolation engine is available as the
  `sandbox` command for arbitrary untrusted binaries.
- **Keyboard-complete UI** with visible focus and accessible labels.
- **Windows room companion**: a portable zip (and NSIS installer)
  lets a friend on Windows paste the invite, join the room through
  bundled EasyTier, and launch their own installed copy of the
  game. Room mode only; isolation is Linux-only. See
  [docs/windows.md](docs/windows.md).

## Downloads

Every release ships, for x86_64 and aarch64/arm64 where the format
supports it: Linux `.deb` (Debian/Ubuntu), `.rpm`
(Fedora/RHEL/openSUSE), `.pkg.tar.zst` (Arch), `.flatpak`,
`.AppImage`, portable `.tar.gz`, and Windows portable `.zip` plus
NSIS `setup.exe`, with `SHA256SUMS`. There is no macOS build:
isolation is bubblewrap/systemd and Windows is a room companion.
CD lives in `.github/workflows/release.yml` (tag `v*` publishes).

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
and the input devices assigned to that instance in **Multiplayer**
(by default every controller; a physical keyboard/mouse evdev node
only when explicitly dragged onto an instance), never the session
D-Bus.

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
not; neither can a folder that contains the VaultPlay profiles
(an ancestor of the sandbox base would expose every profile).
The guard is re-checked on every install/play, including for
entries added by older versions.

## Requirements

- Linux with systemd (user scopes + cgroup v2) and bubblewrap (`bwrap`)
- Proton for Windows games (auto-discovered from Steam's
  `compatibilitytools.d`, or set `--proton-dir` / `$SANDBOX_PROTON_DIR`)
- Runtime libraries: fontconfig, libxkbcommon, Wayland client, OpenGL
- `curl` only if you enable the opt-in Steam cover lookup, and
  `curl` + `unzip` + polkit for Open to world rooms

`sandbox doctor` checks each prerequisite and names the fix for
anything missing, without creating profiles or changing state.

## Install

From a release `.deb`:

```bash
sudo apt install ./vaultplay_0.3.1_amd64.deb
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

If an old game loads and then opens to a black screen, plays audio
only, or page-faults, open its **Compatibility** panel and apply the
**legacy Direct3D preset** first. If it still fails, try another
installed **Proton build** for that game, **WineD3D (OpenGL
fallback)**, a different virtual-desktop resolution, or the other
GPU preference on a hybrid laptop. **DXVK (Vulkan)** forces DXVK
(including its Direct3D 8 frontend) when Proton's default chooses a
different path. Compatibility choices are saved per game and apply
from the next run.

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

## Backup, restore and reinstall

Settings → **Backup** exports the library, covers and per-game
saves/settings (the Windows user profile inside the prefix, the
Wine registry and portable data in `/work`) to a plain backup
folder; a game's page can export just that game's saves. The
installed game itself is not copied, since it reinstalls from its
source executable. Importing a backup merges it into the current
library: games already present are left untouched, never
overwritten. The CLI mirrors this with
`sandbox backup export DEST [--game ID]` and
`sandbox backup import SRC`.

A game added from a setup executable also has **Reinstall** on its
page: the setup runs again over the existing isolated profile, so
saves and settings survive. Removing a game is still the only
action that deletes its profile.

## Native Windows DLLs

Before launch VaultPlay scans the game's PE imports, and after a
crash it scans the Wine log, for missing runtime DLLs. When an
official redistributable covers them (Visual C++ 2005-2022, DirectX
June 2010, OpenAL 1.1 and XNA Framework 3.1/4.0 Refresh), it
asks first, downloads the installer from the vendor with a pinned
SHA-256 (progress shown, cancellable; unsigned artifacts are
refused), installs it only inside that game's isolated profile with
the network off, verifies the DLLs actually landed in the prefix
(including the .NET Framework directories and the GAC), and
relaunches the game. Unknown DLLs are reported by name instead of
silently ignored, with specific guidance where one exists: Games
for Windows LIVE (`xlive.dll`) and the Visual Basic 6 runtime
(`msvbvm60.dll`) are no longer hosted by Microsoft, so VaultPlay
cannot download them and will not use mirrors; use the copy bundled
with the game, a re-release without the dependency, or your own
copy via `host-dlls` below. Native Microsoft .NET Framework is
also not automated: Proton prefixes provide .NET through Wine
Mono, and the Microsoft installer detects that registration and
exits without installing, so VaultPlay reports it instead of
pretending; use protontricks/winetricks outside VaultPlay if a
game truly needs native .NET. The CLI equivalents are
`sandbox dlls <game.exe> [--name PROFILE] [--install --yes]` and
`sandbox dlls --package ID [--name PROFILE] --install --yes` (for
example `--package xna-3.1` when a game needs XNA 3.1 rather than
the 4.0 Refresh default).

For DLLs with no official package, provision them manually: some
installers and games need native Windows runtime DLLs that Wine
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
Room mode design: `docs/multiplayer.md`,
`docs/remote-multiplayer.md`, `docs/windows.md`.

## License

MIT for VaultPlay code; see [LICENSE](LICENSE). The interface is built
with Slint under its royalty-free desktop license, with attribution in
the About dialog.
