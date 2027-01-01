# VaultPlay on Windows: room companion first, isolation later

Status: the room companion is implemented
(`crates/vaultplay-windows`, console program, portable zip + NSIS
installer for x86_64 and arm64) and joins the implemented Linux
room runtime (pinned EasyTier provisioning, supervision, invite,
broadcast reflector; see docs/multiplayer.md). Real Windows
isolation remains design only, below. The default relay list
matches Linux: the project relay fallback (Oracle,
sa-saopaulo-1, `tcp://147.15.1.242:11010` +
`udp://147.15.1.242:11010`, `vaultplay-*` rooms only), then
`easytier.weiai.org.cn:11010` (tcp+udp) and
`225284.xyz:11010` (tcp) / `us01.225284.xyz:11010` (udp). The
old official public.easytier.cn/top nodes stopped resolving in
late 2026 and are not used.

Goal, as shipped: a friend on Windows, with their own installed
copy of the same old game, pastes the invite, joins the EasyTier
room created on Linux, and the two play together, each running
their own instance. The game runs with the friend's normal
Windows account; there is no Windows sandbox claim.

## Decision

1. **Do not try to containerize the game on Windows for the first
   test.** There is no Windows equivalent of the Linux
   bubblewrap + cgroup setup that an arbitrary legacy game survives.
   The mechanisms that exist are either weak against a same-user
   process (restricted token, ACLs), compatibility-hostile
   (AppContainer/LPAC), edition-gated and disposable (Windows
   Sandbox), or built for headless server workloads (Windows
   containers). Details and sources below.
2. **Ship a small Windows room companion first** (done): paste
   invite, join the room through a bundled `easytier-core`
   sidecar, pick the already-installed game executable, launch
   it, see logs, stop everything cleanly. The game runs with the
   friend's normal Windows account. The companion says exactly
   that on startup; it does not use the word "sandbox" for this
   mode.
3. **Prove the network path manually** (slice 0 below, kept as a
   diagnostic recipe). If direct-IP join between the Linux host
   and a hand-started Windows EasyTier node does not work, no
   companion will fix it, and the failure will be in NAT,
   firewall, or the game, not in VaultPlay code.
4. **Isolation is a later, per-game opt-in ladder** (restricted
   token, then AppContainer, then a separate user profile, then a
   VM), each rung gated on a compatibility matrix. A rung that
   breaks the game falls back to the previous rung, never silently
   to "no isolation but the UI still says isolated".

## Can Windows containerize like Linux?

Short answer: not in one mechanism, and not for arbitrary legacy
games. The Linux design gets filesystem view, network namespace,
PID namespace, resource caps, and device selection from namespaces
+ cgroups, unprivileged. Windows splits those concerns across
unrelated features, most of which need administrator rights or a
hypervisor:

| Linux piece | Closest Windows piece | Gap |
| --- | --- | --- |
| mount namespace (home invisible) | AppContainer package SID + DACL grants; or separate user profile + NTFS ACLs | No bind-mount view of an arbitrary folder tree. Access is allowlist-by-ACL on real paths, and the game sees real paths. Same-user ACLs are not a boundary: the owner can rewrite them. |
| network namespace (off / LAN / room) | AppContainer network capabilities; Windows Firewall / WFP per-app filters | Capabilities are coarse (private vs internet, client vs server), loopback is blocked for AppContainers by default, and per-app WFP filtering needs an elevated helper. There is no per-process network namespace with its own interface except through a VM. |
| PID/IPC namespace | AppContainer object namespace; low integrity level + UIPI | Same desktop session: window messages to higher-integrity windows are blocked, but the process still shares the session, clipboard rules aside, and global named objects move to a per-AppContainer namespace, which breaks single-instance mutexes, launcher IPC, and some anti-cheat. |
| cgroup CPU/RAM/pids caps | Job Objects | This one maps well: job memory limit, CPU rate control, active-process limit, kill-on-close. It is resource control, not isolation. |
| seccomp / capability drop | Restricted token (deny-only SIDs, deleted privileges, restricting SIDs), process mitigation policies | No syscall filter. Mitigations (dynamic code, image load, child process) break JITs, overlays, injectors, and some DRM/anti-cheat by design. |
| user namespace (fake root) | Nothing equivalent | Elevation is real or absent. A game that demands administrator rights cannot be given a fake version of it. |

### AppContainer and LPAC

AppContainer is the real Windows sandbox primitive. The token
carries a package SID plus capability SIDs; access needs both the
user/group side and the AppContainer side of the DACL to allow it,
so effective access is the intersection. It runs at low integrity,
isolated from other processes' windows, devices, files, registry,
network, and credentials unless granted. LPAC additionally opts out
of `ALL_APPLICATION_PACKAGES` grants, so even registry reads and
COM need explicit capabilities (`registryRead`, `lpacCom`).
Launching one from an unpackaged app is supported: create a profile
with `CreateAppContainerProfile` (which redirects `LOCALAPPDATA`,
`TEMP`, and `TMP` into the profile), build `SECURITY_CAPABILITIES`,
and pass `PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES` (plus the
all-application-packages opt-out attribute for LPAC) to
`CreateProcessW`.

Why it is not the MVP: a legacy game expects to read its install
folder, write saves to Documents or AppData, read `HKCU`/`HKLM`
keys, activate COM objects (DirectX, DirectInput, audio), create
named mutexes/pipes, and sometimes load unsigned DLLs from its own
folder. Every one of those is default-denied or redirected under
AppContainer and needs an explicit grant or capability, discovered
per game. Network needs `privateNetworkClientServer` for LAN-style
play (and that capability alone does not grant internet), loopback
is blocked by default, and there is no elevation path inside.
Regular AppContainer is a plausible phase-3 experiment per game;
LPAC is stricter still and will break more. Neither should block
the friend test.

### Restricted token, low integrity, Job Objects, mitigations

These compose into a "hardened launch" that keeps compatibility:

- `CreateRestrictedToken` can delete privileges, make group SIDs
  deny-only, and add restricting SIDs so access checks must pass
  twice. With a custom restricting SID granted only on the game
  folder and a save folder, file access outside those grants fails
  even though the process runs as the same user. It does not
  separate the registry hive, profile, desktop, or session.
- Low integrity level plus UIPI stops the game from sending window
  messages to medium-integrity windows. It does not stop it reading
  files the user can read unless the DACL/restricting-SID side also
  denies them.
- A Job Object gives the cgroup-like parts: kill the whole tree on
  stop or companion crash (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`,
  no breakaway), cap committed memory and active processes, and
  optionally cap CPU rate. Create the game suspended, assign it to
  the job, then resume, so no child escapes the accounting.
- Process mitigation policies are opt-in per game only. Blocking
  dynamic code or non-Microsoft-signed images will break overlays,
  mods, some DRM, and anti-cheat. Default: none beyond what Windows
  already applies.

This rung is honest as "reduced access", not as a sandbox. It is
phase 2, after the companion works.

### Separate user profile + ACLs

Running the game as a dedicated standard local user (secondary
logon) gives a real profile boundary: separate `HKCU`, AppData,
Documents, and NTFS ACLs that deny the main profile. Costs: an
administrator must create the account, its credential must be
stored somewhere (LSA secret or DPAPI, both need care), the game
folder needs explicit grants, and the process still runs on the
same desktop session, so window/input exposure remains. Saves land
in the other profile, which surprises users. This is the strongest
same-session option and a phase-4 candidate, not an MVP feature to
spring on a friend.

### Windows Sandbox and Hyper-V

Windows Sandbox is a disposable hypervisor-isolated desktop with
kernel isolation and virtual GPU, but: Pro/Enterprise/Education
only (not Home), one instance at a time, everything is discarded
on close, host software is not present inside, and networking is
on by default through a Hyper-V switch. A game would need
installing inside every launch (or a mapped folder, which exposes
host files to the guest), EasyTier would need installing and
elevating inside the guest each time, and saves would need a
mapped folder to survive. That is a possible later "hostile game"
mode, not a multiplayer companion.

A persistent Hyper-V VM fixes persistence but adds a Windows guest
license, image management, and GPU problems: GPU partitioning
(GPU-P) and discrete device assignment are not supported on
Windows 10/11 Pro client hosts or desktop-class hardware, so a
client VM gets basic virtual display or unsupported workarounds.
Anti-cheat frequently refuses VMs outright. VM mode is the honest
answer for actively hostile code, and it is out of scope until
someone asks for it by name.

### Windows containers

Windows containers are for server workloads. On Windows 10/11 Pro
or Enterprise they run with Hyper-V isolation; process isolation
shares the host kernel and Microsoft states containers do not
provide a hostile security boundary for untrusted code. Base
images are Server Core/Nano class: no interactive desktop session,
no Desktop Window Manager, no normal DirectX/audio/input path for
a game. Rejected for games, full stop.

### Firewall and WFP

Two different tools:

- **Windows Defender Firewall rules** (via `INetFwPolicy2` COM or
  `New-NetFirewallRule`) are per-program, per-profile
  (Domain/Private/Public), with remote-address scoping. Adding
  rules requires elevation; Microsoft's guidance is to add them at
  install time, but a rule can be created by an elevated helper at
  join time and removed at stop. This is the MVP tool.
- **Windows Filtering Platform (WFP)** ALE layers can filter by
  application identity and user, which is how AppContainer network
  isolation is enforced. A dynamic WFP session could restrict the
  game executable to the room subnet only, which firewall allow
  rules cannot express (they add allows; they do not remove the
  default outbound allow). WFP needs an elevated helper, filters
  are path-based so child processes need their own filters, and
  DNS/system traffic needs care. Phase 2/3 hardening, not MVP.

One MVP trap: a new Wintun adapter usually lands in the Public
profile (unidentified network), so a Private-only allow rule
silently does nothing. Scope rules by remote address (the room
subnet) across profiles instead of reclassifying the adapter or
opening the game to every network.

### EasyTier on Windows: admin, Wintun, broadcast

- Creating the TUN adapter needs administrator rights: on Windows
  EasyTier uses `wintun.dll` (the WireGuard project's driver),
  which installs/loads a kernel driver and creates the adapter.
  The official Windows release zip also carries packet-capture
  files (`Packet.dll`, `WinDivert64.sys` class components) beside
  `easytier-core.exe`; `WinDivert64.sys` ships with it, unrenamed,
  while `Packet.dll` is not redistributed (below).
- UDP broadcast relay is Windows-only in current EasyTier
  releases (since 2.6.4), off by default, and requires
  administrator privileges. The companion enables it through the
  `ET_ENABLE_UDP_BROADCAST_RELAY=true` environment variable on
  the sidecar. It forwards broadcast packets from the Windows
  machine into the virtual network. WinDivert's driver is a
  known antivirus false-positive trigger in installers.
- `Packet.dll` in the upstream zip is Npcap: not open source,
  and its license does not permit redistribution without special
  permission from the Nmap Project. VaultPlay therefore does
  **not** bundle it (see
  `packaging/windows/licenses/THIRD-PARTY-NOTICES.txt`). If
  broadcast discovery needs Npcap on a machine, the user
  installs it themselves from npcap.com; direct-IP join is the
  supported path either way.
- Linux now has VaultPlay's own UDP broadcast reflector (see
  `docs/multiplayer.md`), and Windows EasyTier can relay broadcasts
  into the room with `--enable-udp-broadcast-relay`. That makes
  discovery plausible in both directions, but the exact interaction
  still has to be proven with the real game and firewall prompts.
  **Direct-IP join to the host's room address remains the supported
  path; broadcast discovery is a bonus to test, never a promise.**
- The secret already has a clean channel: EasyTier reads
  `ET_NETWORK_SECRET` from the environment, matching
  `easytier_env()` in `vaultplay-room-proto`. Keep it out of argv (visible in
  process listings) and out of files and logs.
- EasyTier is LGPL-3.0. Bundling the unmodified sidecar as a
  separate, replaceable process is the clean redistribution
  shape, and that is what ships: the zip carries the LGPL-3.0
  and GPL-3.0 texts, the Wintun Prebuilt Binaries License, the
  WinDivert LGPL-3.0/GPL-2.0 notice with both texts, and a
  third-party notices file naming the exact upstream version
  (2.6.4) and source. The user can swap the sidecar binary.

### Signing, SmartScreen, installer vs portable

- An unsigned downloaded executable gets a strong SmartScreen
  warning; every new unsigned version starts reputation from zero.
  A valid OV certificate (roughly $150-300/year, hardware token or
  cloud HSM since June 2023) shows a verified publisher and lets
  reputation accumulate across releases, but early downloads still
  warn. EV no longer bypasses SmartScreen (removed in 2024), so
  paying the EV premium for that reason is wasted money.
- Azure Artifact Signing (formerly Trusted Signing) is cheaper
  (~$9.99/month) but individual developers are limited to the USA
  and Canada, which excludes a Brazilian individual publisher; OV
  from a CA is the available route, or SignPath Foundation if the
  project qualifies as open source.
- Microsoft Store MSIX removes SmartScreen warnings but does not
  support drivers, and elevation/service capabilities are
  restricted and approval-gated. A companion whose core job is
  elevating a helper to create a Wintun adapter does not fit MSIX
  without a fight. Store distribution is a later decision, not
  the MVP channel.
- Shipped channel: a portable zip from GitHub Releases,
  extracted to a user-writable folder, with `SHA256SUMS` in the
  release and inside the zip, plus honest instructions for the
  SmartScreen prompt ("More info" then "Run anyway") in
  `README.txt`. A per-user NSIS installer (no admin to install;
  admin is asked only to join a room) ships alongside it.
  Signing remains future work, so SmartScreen reputation still
  starts from zero each release.

## Implemented: Windows room companion

One Rust console executable (`crates/vaultplay-windows`, no
third-party crate dependencies, no Slint), built for
`x86_64-pc-windows-msvc` and `aarch64-pc-windows-msvc` with a
static CRT (`.cargo/config.toml`), so there is no VC++
redistributable dependency; the packaging smoke test verifies no
`vcruntime`/`msvcp`/`ucrtbase` import sneaks back in. It is a
companion, not the full library: no install flow, no covers, no
profiles, no instance grid. The friend already has the game
installed; the companion only joins the room and launches it.
`vaultplay-windows --version` and `--check <invite>` exist for
diagnostics.

### Layout of the portable zip

```text
VaultPlay-Windows-<version>-<arch>/
  vaultplay-windows.exe      companion (unelevated console)
  easytier/
    easytier-core.exe        pinned upstream build, unmodified
    easytier-cli.exe         for status/diagnostics
    wintun.dll               from the same upstream zip
    WinDivert64.sys          as shipped upstream (see AV note)
  licenses/                  MIT, THIRD-PARTY-NOTICES, EasyTier
                             LGPL-3.0 + GPL-3.0, Wintun Prebuilt
                             Binaries License, WinDivert
                             LGPL-3.0/GPL-2.0 notice + texts
  README.txt                 SmartScreen note, what admin is for
  SHA256SUMS.txt             hashes of every file in the zip
```

`Packet.dll` (Npcap) is deliberately absent; see the EasyTier
section above. The NSIS installer installs the same tree per-user
(`%LOCALAPPDATA%\Programs\VaultPlay`, no admin to install).
State is one file, `%LOCALAPPDATA%\VaultPlay\last-game.txt`
(never beside the exe, which may be extracted somewhere
read-only); the invite secret is never stored. Session
status/stop files live in a per-process temp directory and are
removed on exit.

### Process and privilege split

```text
vaultplay-windows.exe (friend's account, unelevated)
  |  PowerShell Start-Process -Verb RunAs; secret on stdin into
  |  the helper's ET_NETWORK_SECRET environment, never argv/file
  v
vaultplay-windows.exe --helper (elevated, one UAC prompt per join)
  |- easytier-core.exe (elevated; creates Wintun adapter)
  |- firewall rules via netsh (created on join, removed on stop)
  `- status file (last 200 log lines, secret redacted) polled
     by the companion; stop file + parent-PID watch for teardown
vaultplay-windows.exe -- launches the game itself, unelevated
```

Rules that do not bend:

- The companion never runs elevated. The game never runs
  elevated and never inherits the helper's token; the companion
  does not relaunch a game elevated "to make it work".
- The helper does exactly three things: supervise the sidecar,
  manage the named firewall rules, report status. It exits on
  the stop file, on parent exit, or on sidecar exit, and kills
  the sidecar and removes the firewall rules on the way out.
- One UAC prompt per join, with text before the prompt saying
  why: Windows needs administrator permission to create the
  virtual network adapter; the game itself will not run as
  administrator.
- If the friend declines UAC, the companion says the elevated
  helper could not start and exits. There is no `--no-tun`
  fallback: SOCKS5/port-forward mode cannot do broadcast and
  complicates direct-IP.
- Leaving the room does not kill a still-running game; the
  companion says so and closes only the room. (No Job Object
  yet; that belongs to the hardened-launch slice below.)

### Join flow

1. Friend pastes the invite (`vaultplay://room/<name>/<secret>`
   with optional `?host=...&ports=...`, same format as
   `vaultplay-room-proto`), passes it as an argument, or presses
   Enter to read it from the clipboard. There is no
   `vaultplay://` protocol handler.
2. The companion parses and validates with `RoomInvite::parse`
   from `vaultplay-room-proto`, shared with the Linux build.
   Invalid code: named error, nothing starts.
3. Friend picks the game executable: typed path, `browse` for a
   file dialog, Enter for the remembered game, or Enter with
   none remembered to join without launching. Extra game
   arguments are split on whitespace. A missing file is refused;
   nothing else is, since this is the friend's own installed
   game, not an untrusted setup.
4. Before joining, the companion prints the plain banner:
   room mode only, the game runs with the normal Windows
   account and can access files, isolation is Linux-only, and
   anyone with the invite is on a virtual LAN with this PC.
5. UAC prompt, helper starts the sidecar:

   ```text
   easytier-core.exe
     --network-name <from invite>     (secret via ET_NETWORK_SECRET)
     --hostname <Windows user name>
     --ipv4 10.144.144.<random .2-.250>/24
     --dev-name vaultplay0
     --rpc-portal 127.0.0.1:15888
     --rpc-portal-whitelist 127.0.0.1/32
     --relay-network-whitelist ""
     --latency-first true
     --console-log-level warn
     --peers <default relay list, see status header>
   ET_ENABLE_UDP_BROADCAST_RELAY=true (environment)
   ```

   The host is `10.144.144.1` (from the invite); guests take a
   random slot in `.2-.250`, re-rolled by rejoining on the rare
   collision, matching Linux. DHCP is never used.
6. Helper creates the scoped firewall rules (below) and polls
   `easytier-cli -o json peer list` every 2 s; the companion
   shows the status log until the host is visible or 90 s pass,
   then prints the host address for direct-IP join, because
   direct-IP is the supported path and broadcast discovery is a
   bonus.
7. On Enter the game starts unelevated with cwd = its folder
   (games loading data relative to cwd die otherwise). No
   CPU/RAM caps on Windows; the friend's machine, the friend's
   call.
8. Enter again leaves the room: stop file, helper kills the
   sidecar and removes the firewall rules. A helper/sidecar
   error surfaces in the status log with the secret redacted.

### Firewall rules the helper manages

Session-named (`VaultPlayRoom-<parent pid>-<helper pid>-...`)
and removed on stop by their exact unique names; fixed global
rule names are never deleted, so one session cannot remove
another session's or user's rules. The elevated helper
re-validates every argument (`--ip` in the guest range,
`--game` an absolute `.exe` or empty, `--status`/`--stop` the
exact session files, `--parent` the companion executable),
verifies the bundled `easytier-core.exe`, `easytier-cli.exe`,
`wintun.dll` and `WinDivert64.sys` against pinned
SHA-256 hashes (`Packet.dll` is not bundled; if a copy is
present beside the sidecar it must match its pin too) before spawning anything, scrubs inherited
`ET_*` environment, resolves netsh/tasklist/PowerShell by
absolute System32 path, and surfaces netsh errors in the status
log instead of claiming success.

| Rule | Program | Direction | Local ports | Remote addresses | Profiles |
| --- | --- | --- | --- | --- | --- |
| VaultPlay room sidecar TCP/UDP | `easytier-core.exe` (full path) | Inbound, one rule per protocol | 11010 (the pinned listener) | Any (peer/relay endpoints are not known ahead) | Any |
| VaultPlay room game TCP/UDP | chosen game exe (full path) | Inbound, one rule per protocol | invite discovery ports | `10.144.144.0/24` only | Any (adapter is usually Public) |

No `protocol=any` and no any/any inbound rule exists.

Outbound is left at the Windows default. The game rule is the
important scoping: the game accepts connections from the room,
not from the friend's whole LAN or the internet. If Windows
still shows its own firewall prompt for the game, allow it; the
scoped rule above is what actually limits exposure.

Room exposure, honestly: anyone with the invite is on a virtual
LAN with both machines and can probe services listening on the
room addresses. The invite secret is per-room and dies with the
room; neither side enables subnet proxying, so neither home LAN
is exported into the room. Services bound to all interfaces are
reachable at their room IP while the room is up; the companion
says this on startup, and closing the room ends it.

### Logs and diagnostics

- The helper status file carries the last 200 lines: helper
  events, sidecar stdout/stderr, peer visibility. The secret is
  redacted everywhere, including error paths. The companion
  prints new lines as they arrive.
- There is no diagnostics-export button; the status log plus
  `vaultplay-windows --check <invite>` is what the friend pastes
  back when something fails.
- Game exit status is reported when the room is left; game
  stdout is usually empty for GUI games.

### Build and release shape

- Built on Windows runners (`windows-latest`, `windows-11-arm`)
  with the pinned Rust toolchain, `--locked`, static CRT (no
  VC++ redistributable needed).
- The companion is `crates/vaultplay-windows`, depending only on
  `vaultplay-room-proto` (invite parser, relay list, EasyTier
  argv and SHA-256; platform-independent, no `libc`) shared with
  the Linux build. It must not depend on `vaultplay-exec`
  (Linux sandbox engine) or `vaultplay-core`. The earlier
  copied invite parser/relay list were de-duplicated into the
  proto crate (issue #15).
- EasyTier 2.6.4 is pinned with per-arch SHA-256 in
  `packaging/windows/build-portable.sh` and verified at
  packaging time; a zip missing any required sidecar file fails
  the build instead of shipping partial. The elevated helper
  re-verifies the bundled files against pinned hashes at
  runtime. NSIS is pinned in CI.
- The companion versions independently (`0.1.0`) from the Linux
  workspace version; the release tag governs the Linux version
  only.

## Slices and gates

### Slice 0: manual proof, no new code

Diagnostic recipe with stock tools, no companion involved.
Friend (elevated PowerShell, in a folder with the official
EasyTier Windows zip extracted):

```powershell
$env:ET_NETWORK_SECRET = '<secret from invite>'
$env:ET_ENABLE_UDP_BROADCAST_RELAY = 'true'
.\easytier-core.exe --network-name <name from invite> `
  --hostname friend --ipv4 10.144.144.2/24 --dev-name vaultplay0 `
  --latency-first true `
  --peers tcp://147.15.1.242:11010 udp://147.15.1.242:11010 `
          tcp://easytier.weiai.org.cn:11010 udp://easytier.weiai.org.cn:11010 `
          tcp://225284.xyz:11010 udp://us01.225284.xyz:11010
```

Linux host opens the room from Game Servers (see
`docs/multiplayer.md`); the implemented sidecar supervision assigns
the host `10.144.144.1/24` and starts the broadcast reflector.

Gate, all four, in order:

1. `ping 10.144.144.1` from Windows and `ping 10.144.144.2` from
   Linux both answer; `easytier-cli peer` shows the path (direct
   or relayed) and latency.
2. Host creates the game session on Linux; friend joins by direct
   IP `10.144.144.1` in-game and plays. Then swap who hosts.
3. Friend opens the game's server browser without direct IP:
   record whether the Linux-hosted session appears (broadcast
   path). Repeat with the friend hosting and Linux browsing.
   Whatever the result, it becomes the documented behavior, not
   a surprise.
4. Note every prompt the friend saw (SmartScreen, UAC, firewall,
   antivirus) and every manual step. That list is the companion's
   requirements, verbatim.

If gate 2 fails, stop and diagnose NAT/relay, firewall, game
version mismatch, or the game binding to the wrong adapter
(some old games bind the first interface or the LAN address and
need the room adapter's metric lowered, or a bind-address option)
before writing UI code.

### Slice 1: companion (implemented)

Everything in the implemented section above. Remaining gate is
real-machine validation: the friend, alone, from the zip and the
invite, reaches in-game direct-IP play with no PowerShell, one
UAC prompt, and no unexplained dialogs; leaving the room leaves
no sidecar, no adapter and no firewall rules; no log contains
the secret. Test on Windows 10 and 11 if available, Home
edition included (nothing in the companion needs Pro).

### Slice 2: hardened launch (opt-in per game)

Restricted token with a custom restricting SID granted on the game
folder and a chosen save folder, low integrity, Job Object caps,
WFP dynamic filters restricting the game exe to the room subnet
(plus DNS if the game needs it). Gate: the reference old game and
one modern game still launch, save, and play in the room; a test
binary in the same configuration cannot read a canary file in the
user profile or connect to a canary LAN address. UI label:
"Reduced access", with the limits listed. Failure for a game
falls back to normal launch with the reason shown.

### Slice 3: AppContainer experiment (opt-in per game)

Regular AppContainer first, LPAC only if a game survives regular.
Profile per game, DACL grants for install folder (read/execute)
and save folder (modify), capabilities
`privateNetworkClientServer` plus whatever the game demonstrably
needs, each capability justified in the per-game record. Gate:
compatibility matrix below filled for the reference game; canary
tests for profile, registry, loopback, and LAN; a written list of
what had to be granted, so the isolation claim matches reality.
Expect launcher/anti-cheat/overlay breakage; that is data, not a
bug to hack around.

### Slice 4: separate user profile; VM mode

Only if someone wants stronger isolation on Windows by name.
Separate-user launch with managed credential and ACL grants, or a
documented Windows Sandbox / Hyper-V recipe for hostile binaries.
Gate: threat model written first, edition and licensing limits in
the UI, anti-cheat refusal treated as a supported outcome.

### Compatibility matrix (fill per game, per rung)

| Axis | What to record |
| --- | --- |
| DirectX / graphics | D3D version (legacy D3D8/9, DirectDraw), fullscreen vs windowed, GPU selection, overlay (Steam/Discord) behavior |
| Input | DirectInput/XInput/raw input, controller visibility, focus loss behavior |
| Audio | Device selection, voice chat, exclusive mode |
| Saves/config | Install folder vs Documents vs AppData vs registry; what breaks when each is redirected or denied |
| Network | Direct IP support, broadcast discovery ports/direction, bind-address behavior, IPv6, UPnP attempts |
| Privilege | Demands admin, installs a service/driver, writes to `HKLM` or Program Files at runtime |
| Anti-cheat / DRM | Kernel driver, VM/AppContainer refusal, single-instance mutex, launcher IPC, unsigned DLL loading |
| Versioning | Exact build both sides run; old games often refuse mismatched versions silently |

Anti-cheat rule: VaultPlay never bypasses, spoofs, or hides from
anti-cheat. If a rung (AppContainer, VM, restricted token) makes
anti-cheat refuse, the answer is a lower rung or normal launch,
stated plainly. Kernel anti-cheat drivers also interact with
HVCI/memory integrity and the Microsoft vulnerable driver
blocklist (on by default since Windows 11 22H2): an old game's
driver may simply not load on a current Windows, in or out of
VaultPlay, and the diagnostics should name that instead of
blaming the room.

## Open questions for the friend test

- Windows version and edition, administrator rights on the
  machine, antivirus beyond Defender.
- The game: exact version/build both sides, direct-IP join
  support, who hosts, any mods that must match.
- NAT situation on both ends (CGNAT, symmetric NAT): determines
  direct vs relayed path and latency expectations.
- Whether broadcast discovery matters for this game or direct IP
  is enough; slice 0 gate 3 answers it empirically.

## Sources

Microsoft (primary):

- Launch an AppContainer (package/capability SIDs, LPAC,
  profile creation, `LOCALAPPDATA`/`TEMP` redirection):
  https://learn.microsoft.com/en-us/windows/win32/secauthz/implementing-an-appcontainer
- CreateRestrictedToken (deny-only SIDs, deleted privileges,
  restricting SIDs):
  https://learn.microsoft.com/en-us/windows/win32/api/securitybaseapi/nf-securitybaseapi-createrestrictedtoken
- JOBOBJECT_BASIC_LIMIT_INFORMATION (kill-on-close, job memory,
  active process limits):
  https://learn.microsoft.com/en-us/windows/win32/api/winnt/ns-winnt-jobobject_basic_limit_information
- SetProcessMitigationPolicy:
  https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-setprocessmitigationpolicy
- Windows Sandbox (disposable, kernel isolation, vGPU, edition
  limits, networking on by default):
  https://learn.microsoft.com/en-us/windows/security/application-security/application-isolation/windows-sandbox/
- Windows container requirements (Pro/Enterprise, Hyper-V
  isolation on client):
  https://learn.microsoft.com/en-us/virtualization/windowscontainers/deploy-containers/system-requirements
- Support policy for Windows containers (isolation modes):
  https://learn.microsoft.com/en-us/troubleshoot/windows-server/containers/support-for-windows-containers-docker-on-premises-scenarios
- MSIX know your installer (no drivers in MSIX):
  https://learn.microsoft.com/he-il/windows/msix/packaging-tool/know-your-installer
- Code signing options (SmartScreen behavior, OV/EV, Azure
  Artifact Signing geography, SignPath):
  https://learn.microsoft.com/en-us/windows/apps/package-and-deploy/code-signing-options
- SmartScreen reputation:
  https://learn.microsoft.com/en-us/windows/apps/package-and-deploy/smartscreen-reputation
- Firewall rules via INetFwPolicy2, elevation at install time:
  https://learn.microsoft.com/en-us/previous-versions/windows/desktop/ics/set-up-processes
- Vulnerable driver blocklist / HVCI defaults:
  https://learn.microsoft.com/en-us/defender-endpoint/tamper-resiliency

EasyTier and Slint (primary):

- EasyTier configuration options (`ET_NETWORK_SECRET`,
  `--rpc-portal`, `--relay-all-peer-rpc` semantics):
  https://easytier.cn/en/guide/network/configurations.html
- EasyTier releases (Windows UDP broadcast relay since 2.6.4,
  `--enable-udp-broadcast-relay`, admin required):
  https://github.com/EasyTier/EasyTier/releases
- EasyTier repository (LGPL-3.0, Windows zip carries DLL/driver
  files beside the binaries):
  https://github.com/EasyTier/EasyTier
- Slint supported platforms (Windows 10/11 x86-64):
  https://releases.slint.dev/1.7.1/docs/slint/src/introduction/supported_platforms.html
