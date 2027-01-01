# Changelog

## Unreleased

- Privilege-boundary hardening (review phase 1): only the pinned
  EasyTier 2.6.4 build ever receives CAP_NET_ADMIN — the extracted
  `easytier-core`/`easytier-cli` SHA-256 and reported version are
  verified, environment/PATH overrides that do not match the pin
  are rejected without being executed, and the root grant
  re-verifies the hash on the open descriptor. The polkit prompt
  shows the exact paths (`$(command_line)`), with actions for the
  `/usr/bin` and libexec helper layouts. The grant validates
  ancestors, mode, setuid/setgid, POSIX ACLs and hardlink count,
  chmods `easytier-core` owner-only, restores prior capability
  xattrs exactly on failure, and records the invoking uid on a
  root-owned list: the CAP_NET_RAW helper authenticates its
  caller against it, so other local users cannot borrow the
  capability (`contained-exec` drops all capabilities instead).
  The no-TUN SOCKS5/port-forward fallback is removed; a room
  without the grant fails naming it. On Windows the elevated
  helper verifies the bundled EasyTier/Wintun/WinDivert hashes
  at runtime, strictly validates its arguments, and creates
  only session-named firewall rules scoped by program, TCP/UDP
  and port (game rules also by room subnet), surfacing netsh
  errors instead of deleting fixed global rule names.

- Network/room hardening (review phase 2): network is **off by
  default** everywhere (code, persistence and docs agree; the
  persisted `net`/`network_mode` pair must agree or it is
  rejected, and an explicit off survives save/reload). Closing a
  room during startup cancels it instead of resurrecting
  sidecars. Room preflight only closes stale sidecars identified
  by owner/session markers with a dead owner, revalidating PID
  identity before signalling; another active session is never
  touched. The broadcast reflector validates room-subnet
  origins, expires peers, caps peers/ports/threads/state, and
  rate-limits the relay path as well as capture. Bind sources
  that are ancestors of the sandbox base (exposing every profile)
  are refused.

- Harden **backup/import, async UI state and performance** (review
  phase 3): backup parse/repair problems are surfaced as warnings,
  a failed import rolls back everything it created, orphan covers
  are never overwritten, symlink destinations and exporting inside
  the library folder are refused, and copies are bounded by
  file/byte/depth caps. Backup/import can no longer race a running
  game or edits, reloads never discard unsaved changes, async
  dialogs queue instead of replacing or closing each other,
  closing accounts for in-flight work, stopping a redistributable
  install clears its DLL state, room logs keep flowing past the
  300-line tail, and a fully skipped import does not save. The PE
  pre-scan runs off the UI thread with caching, covers/GPU/Proton/
  devices are cached, icon extraction threads are bounded, and
  full log clones are avoided. Proton downloads can no longer
  deadlock on piped curl stderr, and the tarball/checksum asset
  pair is selected by exact name.

- **Withdraw the Flatpak** from distribution: inside a Flatpak the
  engine cannot reach the host bubblewrap/systemd/gamescope/Proton
  it drives, so the bundle could not actually run games. It
  returns only if it can run the engine for real. The orphan
  visual-test screenshot baselines are removed for the same
  reason: unmaintained, they proved nothing.
- Harden the release pipeline: the tag must match the Cargo
  workspace version or the build fails before packaging, all
  builds are `--locked` on a pinned Rust toolchain, actions and
  downloads (appimagetool + runtime, NSIS) are pinned by
  version/SHA, workflow tokens are least-privilege (only the
  publish job writes), and publishing goes through a draft whose
  uploaded asset set is verified complete before it goes live, so
  a partial upload is a loud failure, never a half release.
- Add packaging smoke tests in CI for deb/rpm/Arch/tarball/
  AppImage and the Windows zip/installer (contents, dependency
  lists, licenses, static CRT). The AppImage now bundles the GUI
  libraries it links (fontconfig, xkbcommon, Wayland client) with
  their license texts; runtime dependencies are consistent
  across deb/rpm/Arch and documented for AppImage/tarball. Every
  package carries a generated `THIRD-PARTY-LICENSES.txt` for the
  exact crate closure of the shipped binaries.
- Windows companion: build with a static CRT (no VC++
  redistributable needed), ship the complete EasyTier/Wintun/
  WinDivert license texts, and stop bundling `Packet.dll`
  (Npcap), whose license does not permit redistribution; install
  Npcap yourself if broadcast discovery needs it.

- Internal refactor (issue #15), no behavior change intended:
  oversized files split into focused modules (Slint pages/overlays,
  UI util/runner, CLI commands, DLL catalog, room/reflector, command
  builder), `AppState` fields
  grouped, glob imports replaced with explicit lists, per-entry UI
  refresh for cover/run completion, `Library` fields encapsulated
  behind accessors with an IO port for `library.json`, and the room
  protocol (invite, relays, EasyTier argv, reflector wire format)
  extracted to `vaultplay-room-proto` so the Windows companion no
  longer mirrors the parser/relay list.

- Add **backup/export and restore** (Settings → Backup, per-game
  Export saves, `sandbox backup export|import`): a backup folder
  holds the library snapshot, covers and per-game saves/settings
  (Windows user profile, Wine registry, portable /work data), but
  not the installed game itself, which reinstalls from its source.
  Import merges into the current library and never overwrites a
  game already present. Games added from a setup executable gain a
  **Reinstall** action that re-runs the setup over the existing
  isolated profile, keeping saves and settings.

- Add an opt-in, per-game **limited Steam bridge**: importing from
  Steam captures the app id, and enabling the bridge bind-mounts only
  the host `steamclient.so` libraries (read-only) plus the Steam IPC
  pipe and sets `SteamAppId`, so Steamworks games can talk to the
  running, logged-in Steam client. No home, Steam config or
  credential files enter the sandbox. CLI: `--steam-bridge APPID`.

- Complete the **DLL automation**: PE import pre-scan with
  architecture selection before launch (log scan kept as fallback,
  including exit-0 dialogs), catalog extended to Visual C++
  2005/2008/2012, the full DirectX June 2010 DLL family, MFC/ATL
  variants and OpenAL 1.1, unknown DLLs reported by name with the
  host-dlls route, every download SHA-256 pinned with redirect-host
  validation and cache revalidation, redistributable exit codes
  3010/1638 treated as success, post-install verification in the
  prefix (including WinSxS), automatic relaunch, persisted
  installed/attempted packages per game, installer timeout,
  DirectX extraction cleanup, and `sandbox dlls` in the CLI.
  Follow-up: XNA 3.1/4.0 Refresh packages (official, SHA-256
  pinned, MSI via the prefix's msiexec, verification in the GAC;
  native .NET Framework is reported with guidance instead, since
  its installer detects Wine Mono's registration and installs
  nothing), DirectX
  DXSETUP run from its extraction folder (it aborted with -9
  otherwise), download progress with cancel in the UI, structural
  Authenticode presence required on top of the pinned hash, and
  specific guidance for Games for Windows LIVE / VB6, which
  Microsoft no longer hosts.

- Reorganize **Game Servers**: Available Games (cover, status,
  Open) on the left is the host selector, with the LAN toggle,
  Open to world room and an **Instances allowed** stepper;
  Join a game server sits on the right and the Peers Connection
  Viewer below lists connected peers (name, room address,
  latency) from the live room snapshot. The separate Host card
  is gone. README screenshots now show a filled library with
  My games, Game Servers and a game page.
- Add a **My games** section to the sidebar below Settings: every
  library game with its cover icon and name, most recently played
  first, running indicator included; clicking a game opens it.

- Harden the room capability grant: it only runs from a
  root-owned helper (package /usr/bin or the root-owned libexec
  copy install.sh offers), so pkexec never executes a
  user-writable binary as root and package installs no longer
  fail the ownership check. Targets are opened O_NOFOLLOW,
  validated with fstat and granted with fsetxattr on the same fd,
  all validation before any grant, with rollback on failure.
  Packages ship a polkit action for the grant.
- Split the executor, core and UI god files into modules;
  build_command is now validate plus assembly stages (scope,
  mounts, display, audio, input, binds, env, Proton, finish).
- Remove internal audit/spec notes from the public repo.

## 0.3.1 — 2027-01-01

- Add **Contained window (gamescope)** mode in Compatibility:
  gamescope runs outside the sandbox and only its nested Xwayland
  socket enters, so the game stays fullscreen in the nested
  display and losing focus to another app (or minimizing to the
  taskbar) no longer triggers the device-lost crash on restore.
  The Legacy Direct3D preset now selects it. CLI:
  `--window contained[:RES]`; `sandbox doctor` checks for
  gamescope; deb/rpm/Arch packages depend on `gamescope` and
  `xwayland`.
- Fix virtual desktop launches passing a Unix path to the Wine
  explorer; the game now receives a Windows `Z:\work\...` path,
  which titles that inspect `argv[0]` or spawn helpers require.
- Fix stale room sidecars: opening a room now cleans up managed
  EasyTier/reflector processes left behind by a closed or crashed
  UI before starting, and sidecars die with their parent
  (`PR_SET_PDEATHSIG`), so a leftover `vaultplay0` TUN no longer
  makes the next room fail with `easytier-core exited with exit
  status: 1`.
- Add the project EasyTier relay fallback (Oracle, sa-saopaulo-1,
  relays only `vaultplay-*` rooms) ahead of the community shared
  nodes in the default relay list, on Linux and Windows.

## 0.3.0 — 2027-01-01

- Add the **Windows room companion** (`crates/vaultplay-windows`,
  portable zip + NSIS installer): paste an invite (or read it from
  the clipboard), pick an already-installed game, one UAC prompt
  for the elevated EasyTier sidecar (Wintun adapter, UDP broadcast
  relay, scoped firewall rules), launch the game unelevated, leave
  cleanly. The secret travels via environment, never argv/files.
  Room mode only; no Windows sandbox claim.
- Add **CD for all Linux distributions and Windows** (no macOS):
  CI on Linux x86_64/aarch64 and Windows x86_64/arm64; release
  workflow on tag `v*` builds `.deb`, `.rpm`, Arch
  `.pkg.tar.zst`, Flatpak, AppImage, portable tarball, Windows
  portable zip and NSIS installer, with `SHA256SUMS`.

- Implement the **Open to world** room runtime: pinned EasyTier
  2.6.4 provisioning (official release, SHA-256 verified),
  sidecar supervision with status/peer list/logs, host and guest
  join by invite code with stable room addresses, close room,
  and a UDP broadcast reflector so LAN server-browser discovery
  works between room peers on Linux. One-time polkit grant sets
  CAP_NET_ADMIN/CAP_NET_RAW file capabilities on the sidecars;
  without it the room degrades to no-TUN SOCKS5/port-forward and
  says so. Also in the CLI: `sandbox room
  status|provision|grant|host|join`, and `sandbox doctor` reports
  room prerequisites. `vaultplay-room-helper` is installed next
  to the other binaries. While a room is online, Game Servers
  shows **Copy invite** (with copied feedback) and **Close room**
  instead of Open to world / Grant permission.

- Add a dedicated **Multiplayer** page: per-game network/Open to
  world, 1-16 instances, screen-layout presets (auto, side-by-side,
  stacked and grids), and real detected keyboard/mouse/controller
  devices that can be dragged onto an instance (or selected, then
  assigned by click). A device belongs to one instance only;
  disconnected assignments stay visible. The old free-text
  controller field is gone.
- Add per-game **Compatibility** settings for black-screen titles:
  Auto/DXVK/WineD3D renderer, Wine virtual-desktop window with a
  configurable resolution, discrete/integrated GPU preference for
  Vulkan/OpenGL, and an optional DXVK frame-rate cap. Settings are
  saved per game and apply from the next run.
- Add a per-game **Proton build** selector (Auto inherits the global
  choice; a missing saved build stays visible and fails explicitly)
  and a **legacy Direct3D preset**: DXVK in a 1024x768 virtual
  desktop, integrated GPU when one exists, and a 30 FPS cap, for
  old titles that load and then black-screen or page-fault.

- Render this changelog as formatted Markdown in **What's new**:
  headings, lists, inline code, fenced code and paragraph breaks.
- Allow an installed game to bind from its own profile's `home/` or
  `work/` tree; other profiles remain isolated and unbindable.
- **Browse executable** opens in the installed game's folder (or the
  profile's `Program Files` tree), and a setup entry still named after
  its source setup takes the installed game's name.
- Execution and preparation errors are written to the game's execution
  log as well as shown in the banner. The log captures the complete
  stdout and stderr streams, including a final line without a newline.
- Provision native Windows DLLs from
  `~/.local/share/sandbox-manager/host-dlls/{i386,x86_64}` into each
  Proton prefix before runs; `sandbox doctor` reports the provisioned
  count.
- Add **Use max** buttons to CPU and RAM limits in the game Sandbox
  panel and Settings defaults, filling all logical CPUs or total
  physical RAM.

## 0.2.0 — Rust rewrite

- Rewritten in Rust: `vaultplay-core`, `vaultplay-exec`, `vaultplay-cli`
  (`sandbox`) and a native Slint UI. The Python implementation is removed.
- Library schema v2 with per-entry quarantine, lock-protected atomic
  saves and unknown-key preservation; existing libraries migrate in place.
- Keyboard-complete UI, visible action errors, busy state with Stop,
  generic-parent mount guard, opt-in Steam cover lookup (off by default).
- Executor hardening: single display transport, GPU render nodes only,
  minimal `/sys` and `/etc` exposure, fail-closed profile removal,
  component-wise bind validation, environment allowlist, side-effect-free
  `doctor` and `--print-cmd`.
- CI, `.deb` packaging, MIT license with Slint attribution.

## 0.1.0 — Python/GTK4

- Initial isolated game library: bubblewrap + systemd cgroup scopes,
  Proton installs with automatic executable detection, cover art,
  per-game network/CPU/RAM controls, `sandbox` CLI.
