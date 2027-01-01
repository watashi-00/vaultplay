# VaultPlay on Windows: room companion first, isolation later

Status: design only for Windows. The Linux room runtime it joins
(pinned EasyTier provisioning, supervision, invite, broadcast
reflector) is implemented; see docs/multiplayer.md. The old
official public.easytier.cn/top shared nodes stopped resolving in
late 2026, so the commands below use a community shared node,
matching the Linux defaults.

Immediate goal: a friend on Windows, with their own installed copy of
the same old game, joins the EasyTier room created on Linux and the
two play together, each running their own instance. Releases and
real isolation come after that test works.

## Decision

1. **Do not try to containerize the game on Windows for the first
   test.** There is no Windows equivalent of the Linux
   bubblewrap + cgroup setup that an arbitrary legacy game survives.
   The mechanisms that exist are either weak against a same-user
   process (restricted token, ACLs), compatibility-hostile
   (AppContainer/LPAC), edition-gated and disposable (Windows
   Sandbox), or built for headless server workloads (Windows
   containers). Details and sources below.
2. **Ship a small Windows room companion first**: paste invite, join
   the room through a bundled `easytier-core` sidecar, pick the
   already-installed game executable, launch it, see logs, stop
   everything cleanly. The game runs with the friend's normal
   Windows account. The UI must say exactly that; it must not use
   the word "sandbox" for this mode.
3. **Prove the network path manually before building the companion**
   (slice 0 below). If direct-IP join between the Linux host and a
   hand-started Windows EasyTier node does not work, no companion
   UI will fix it, and the failure will be in NAT, firewall, or the
   game, not in VaultPlay code.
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
  `easytier-core.exe`; they must ship together, unrenamed.
- UDP broadcast relay is Windows-only in current EasyTier
  releases (since 2.6.4), off by default, enabled with
  `--enable-udp-broadcast-relay`, and requires administrator
  privileges. It forwards broadcast packets from the Windows
  machine into the virtual network. Where WinDivert is unavailable
  or blocked by antivirus, newer builds fall back to a raw socket
  for the relay. WinDivert's driver is also a known antivirus
  false-positive trigger in installers.
- Linux now has VaultPlay's own UDP broadcast reflector (see
  `docs/multiplayer.md`), and Windows EasyTier can relay broadcasts
  into the room with `--enable-udp-broadcast-relay`. That makes
  discovery plausible in both directions, but the exact interaction
  still has to be proven with the real game and firewall prompts.
  **Direct-IP join to the host's room address remains the supported
  path; broadcast discovery is a bonus to test, never a promise.**
- The secret already has a clean channel: EasyTier reads
  `ET_NETWORK_SECRET` from the environment, matching
  `easytier_env()` in `room.rs`. Keep it out of argv (visible in
  process listings) and out of files and logs.
- EasyTier is LGPL-3.0. Bundling the unmodified sidecar as a
  separate, replaceable process is the clean redistribution shape:
  ship the license texts, name the exact upstream version, link
  the corresponding source, and let the user swap the binary.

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
- MVP channel: a portable zip from GitHub Releases, extracted to a
  user-writable folder, with a published SHA-256 and honest
  instructions for the SmartScreen prompt ("More info" then "Run
  anyway") plus the exact file hash to verify. Portable also
  avoids an installer needing admin rights before the user has
  decided to trust the thing. A per-user installer (and later
  winget) comes with signed releases.

## MVP: Windows room companion

One Rust/Slint executable, `x86_64-pc-windows-msvc`, reusing the
existing UI stack (Slint supports Windows 10/11 x86-64). It is a
companion, not the full library: no install flow, no covers, no
profiles, no instance grid. The friend already has the game
installed; the companion only joins the room and launches it.

### Layout of the portable zip

```text
VaultPlay-Windows/
  vaultplay-windows.exe      companion UI (unelevated)
  easytier/
    easytier-core.exe        pinned upstream build, unmodified
    easytier-cli.exe         for status/diagnostics
    wintun.dll               from the same upstream zip
    Packet.dll               as shipped upstream
    WinDivert64.sys          as shipped upstream (see AV note)
  licenses/                  EasyTier LGPL-3.0 + GPL-3.0, Wintun,
                             WinDivert notices, Slint attribution
  README.txt                 hash, SmartScreen note, what admin is for
```

State and logs go to `%LOCALAPPDATA%\VaultPlay\` (never beside the
exe, which may be extracted somewhere read-only): last game path,
last invite's network name only (never the secret), session logs.

### Process and privilege split

```text
vaultplay-windows.exe (medium integrity, the friend's account)
  |  named pipe, random name, ACL: current user + Administrators
  v
vaultplay-windows.exe --helper (elevated, one UAC prompt per join)
  |- easytier-core.exe (elevated; creates Wintun adapter)
  |- firewall rules (created on join, removed on stop)
  `- status/log stream back to the UI
vaultplay-windows.exe -- launches the game itself, unelevated,
                          inside a Job Object
```

Rules that do not bend:

- The UI never runs elevated. The game never runs elevated and
  never inherits the helper's token. If a game demands admin
  rights, the companion says so and stops; it does not relaunch
  the game elevated "to make it work".
- The helper does exactly three things: supervise the sidecar,
  manage the named firewall rules, report status. It receives the
  room config (including the secret) over the pipe, never via
  argv or a file. It exits when the UI disconnects or says stop,
  and it kills the sidecar on the way out.
- One UAC prompt per join, with UI text before the prompt saying
  why: "Windows needs administrator permission to create the
  virtual network adapter for the room. The game itself will not
  run as administrator."
- If the friend declines UAC, the companion explains that room
  mode cannot work without the adapter and offers the diagnostics
  export. No `--no-tun` fallback in the MVP: SOCKS5/port-forward
  mode cannot do broadcast and complicates direct-IP; revisit
  only if a real user cannot elevate.

### Join flow

1. Friend pastes the invite (`vaultplay://room/<name>/<secret>`,
   same format as `room.rs`) or the UI receives it via a
   `vaultplay://` protocol handler registered per-user later.
   Paste is the MVP; protocol registration is a release nicety.
2. UI parses and validates with the same rules as
   `RoomInvite::parse`. Invalid code: inline error, nothing
   starts.
3. Friend picks the game executable (file dialog filtered to
   `.exe`, remembered afterwards) and optionally extra arguments.
   The companion shows the folder that will be the working
   directory. It refuses nothing here except a missing file; this
   is the friend's own installed game, not an untrusted setup.
4. **Join room and play** button. Before anything starts, a plain
   banner is visible: "Room mode only. The game runs with your
   normal Windows account and can access your files. VaultPlay
   isolation is Linux-only for now."
5. UAC prompt, helper starts the sidecar:

   ```text
   easytier-core.exe
     --network-name <from invite>     (secret via ET_NETWORK_SECRET)
     --hostname <friend-chosen name, default: Windows user name>
     --ipv4 10.144.144.2/24
     --dev-name vaultplay0
     --enable-udp-broadcast-relay
     --latency-first
     --rpc-portal 127.0.0.1:15888
     --rpc-portal-whitelist 127.0.0.1/32
     --peers tcp://easytier.weiai.org.cn:11010
     --peers udp://easytier.weiai.org.cn:11010
   ```

   Static addressing matches the Linux side's plan (host
   `10.144.144.1`, first guest `.2`) and avoids DHCP renumbering
   mid-session. MVP limitation, stated in the UI: one guest per
   room. A second guest needs slot assignment in the invite
   (invite v2: slot, relays, optional game ports), which is a
   shared-format change and therefore a separate, coordinated
   slice, not a Windows-only hack.
6. Helper creates scoped firewall rules (below), UI polls status
   through the helper (`easytier-cli` peer list): adapter up, own
   room IP, host peer visible, path direct or relayed, latency.
   The UI shows the host address to type in-game
   (`10.144.144.1`) with a copy button, because direct-IP is the
   supported join path.
7. **Launch game** (enabled once the room is up; also allowed
   before, with a warning, since some games host from the menu):
   start the exe with cwd = its folder (the Linux side already
   learned that games loading data relative to cwd die otherwise),
   inside a Job Object with kill-on-close and no breakaway. No
   CPU/RAM caps by default on Windows; the friend's machine, the
   friend's call. Optional caps can reuse the Linux defaults
   later.
8. **Stop** ends the game tree via the job, then the sidecar,
   then removes the firewall rules, in that order, and shows a
   one-line summary. Closing the UI does the same. A crash of the
   UI must not orphan the sidecar: the helper watches the pipe
   and tears down on disconnect; a crash of the helper must not
   orphan the game silently: the job's kill-on-close covers the
   game if the UI dies, and the UI reports helper death as an
   error state with the log tail.

### Firewall rules the helper manages

Session-named (`VaultPlayRoom-<parent pid>-<helper pid>-...`)
and removed on stop by their exact unique names; fixed global
rule names are never deleted, so one session cannot remove
another session's or user's rules. The elevated helper
re-validates every argument (`--ip` in the guest range,
`--game` an absolute `.exe` or empty, `--status`/`--stop` the
exact session files, `--parent` the companion executable),
verifies the bundled `easytier-core.exe`, `easytier-cli.exe`,
`wintun.dll`, `Packet.dll` and `WinDivert64.sys` against pinned
SHA-256 hashes before spawning anything, scrubs inherited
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
not from the friend's whole LAN or the internet. If Windows still
shows its own firewall prompt for the game (rule creation raced
the first listen, or policy blocks local rules), the UI tells the
friend to allow it on Private and Public, and explains the room
adapter counts as Public; the scoped rule above is what actually
limits exposure. Group Policy environments that ignore local
rules are out of scope for the MVP and get a named error, not a
silent failure.

Room exposure, honestly: anyone with the invite is on a virtual
LAN with both machines and can probe services listening on the
room addresses. The invite secret is per-room and dies with the
room; neither side enables subnet proxying (`--proxy-networks`
stays off), so the friend's home LAN and the Linux LAN are not
exported into the room. Services bound to all interfaces on
either machine are reachable at their room IP while the room is
up; the UI says this in one sentence, and closing the room ends
it.

### Logs and diagnostics

- Live log pane: helper events, sidecar stdout/stderr, firewall
  rule results, game start/exit code. The secret is redacted
  everywhere, including error paths.
- **Copy diagnostics** button: Windows version/edition, companion
  and EasyTier versions, adapter state, peer list with
  direct/relayed and latency, firewall rule presence, last 200
  log lines, secret redacted. This is what the friend pastes back
  when something fails; design the test around it.
- Game stdout is usually empty for GUI games; the exit code and
  runtime are the signal. A game that exits in under a few seconds
  gets a named hint list (missing DLL, needs admin, already
  running single-instance, wrong exe) instead of a bare code.

### Build and release shape

- Build on a Windows runner (GitHub Actions `windows-latest`) with
  the MSVC toolchain; cross-compiling from Linux with `cargo-xwin`
  is possible but the first build should be native to keep
  Slint/winit/femtovg surprises attributable. Static CRT so there
  is no VC++ redistributable dependency; verify on a clean VM or
  Windows Sandbox before sending to the friend.
- The companion is a new crate (working name
  `crates/vaultplay-windows`) depending on `vaultplay-core` for
  the invite parser only. It must not depend on `vaultplay-exec`
  (Linux sandbox engine) or force cfg churn into shared crates
  beyond `#[cfg(windows)]` gates that the Linux front approves.
  If `vaultplay-core` does not compile on Windows today (it links
  `libc`), the MVP copies the 40-line invite parser into the
  Windows crate with a comment pointing at `room.rs`, and the
  de-duplication becomes its own coordinated slice. Duplication
  with a pointer beats blocking the friend test on a refactor.
- Pin the EasyTier version (>= 2.6.4 for broadcast relay; take
  the current stable at build time), record its SHA-256 in the
  release notes, and verify the bundled files against the
  upstream zip at packaging time.
- Version the companion independently (`0.1.0` for the friend
  test) until it merges into the main release train.

## Slices and gates

### Slice 0: manual proof, no new code

Before writing the companion, prove the path with stock tools.
Friend (elevated PowerShell, in a folder with the official
EasyTier Windows zip extracted):

```powershell
$env:ET_NETWORK_SECRET = "<secret from invite>"
.\easytier-core.exe --network-name <name from invite> `
  --hostname friend --ipv4 10.144.144.2/24 --dev-name vaultplay0 `
  --enable-udp-broadcast-relay --latency-first `
  --peers tcp://easytier.weiai.org.cn:11010 `
  --peers udp://easytier.weiai.org.cn:11010
```

Linux host opens the room from Game Servers as designed in
`docs/multiplayer.md`; the implemented sidecar supervision assigns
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

### Slice 1: companion MVP

Everything in the MVP section above. Gate: the friend, alone,
from the zip and the invite, reaches in-game direct-IP play with
no PowerShell, one UAC prompt, and no unexplained dialogs; stop
leaves no sidecar, no adapter, no firewall rules, and no game
process; diagnostics paste contains no secret. Test on Windows 10
and 11 if available, Home edition included (nothing in the MVP
needs Pro).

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
