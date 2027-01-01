# Multiplayer, instances and input

Status: Game Servers (host/join/peers) and the per-game
Multiplayer popup (network/Open to world, instance count,
screen-layout presets, real device detection and drag-and-drop
assignment) are implemented, and so is the EasyTier room
runtime: pinned provisioning, sidecar supervision with
status/logs, host/guest join by invite, close room, and the UDP
broadcast reflector. Instance 1 launches with its assigned input
surface; launching extra instances together is the next runtime
slice. Remote streaming (instance ceded by the host) remains
design-only, see docs/remote-multiplayer.md. The Windows room
companion is implemented as a console program; see
docs/windows.md.

## Network modes

Every game has a network mode. New games default to **off**.

| Mode | Meaning | Localhost | LAN broadcast | Internet |
| --- | --- | --- | --- | --- |
| `off` (default) | Own network namespace, no connectivity | sandbox only | no | no |
| `lan` | Host network namespace shared | shared, controlled by the toggle | yes | yes, as the host |
| `room` | LAN plus an EasyTier room (Open to world) | shared | yes, and relayed inside the room | through the room |

Off is the one default everywhere (code, persistence, README):
a new game gets no connectivity until the user opts in. LAN mode
is the local-multiplayer opt-in: a server started by one sandbox
is reachable from another sandbox and from the host at
`127.0.0.1`, and LAN server browsers see each other through UDP
broadcast. The trade-off is explicit in the UI: LAN mode can
reach localhost services and the home network. Settings can
switch the default for new games to `lan`, and every game can be
switched individually. Existing games keep the mode they had;
upgrading never silently shares the network. The persisted
`net` boolean and `network_mode` must agree; a contradictory
pair is rejected instead of guessed.

Controlled localhost: sharing is all-or-nothing per game today
(host namespace). A future slice can put each sandbox in its own
namespace with a veth pair and an nftables allowlist of localhost
ports; the mode field already separates that decision from the UI.

## Open to world: EasyTier rooms

The Game Servers page has an **Open to world** button (host) and a
**Join** form (guest). Each player runs their own VaultPlay and
their own game instance; the room is a virtual LAN between the
machines. The same flow exists in the CLI: `sandbox room host`,
`sandbox room join <code>`, `sandbox room status|provision|grant`.

What happens on Open to world / Join:

1. The host mints a room invite
   (`vaultplay://room/<name>/<secret>?host=10.144.144.1&ports=...`,
   generated per room, see `crates/vaultplay-room-proto`).
   The code carries the host room address and the UDP discovery
   ports to relay, so a guest needs nothing else. Legacy codes
   without the query part still parse with defaults.
2. EasyTier is provisioned if needed: the official release is
   pinned (2.6.4, x86_64/aarch64) with a SHA-256 recorded in
   `crates/vaultplay-exec/src/room/provision.rs`, downloaded from GitHub
   releases into `~/.local/share/sandbox-manager/easytier/2.6.4/`,
   checksum-verified before extraction, and only
   `easytier-core`/`easytier-cli` are extracted (their own
   SHA-256 values are pinned and verified too). An existing
   install (`$VAULTPLAY_EASYTIER_DIR`, the managed folder, or
   `PATH`) is used only when both binaries match the pinned
   hash and report the pinned version; an override that does
   not match is rejected without being executed, and the
   pinned build is provisioned instead. Inherited `ET_*`
   environment is scrubbed before spawning the sidecar, so it
   cannot reconfigure the room (config file, proxy networks,
   SOCKS5, port forwards).
3. The supervisor spawns `easytier-core` with the secret in the
   environment (never argv), a static room address (host
   `10.144.144.1`, guests a random slot in `.2-.250`, re-rolled by
   rejoining on the rare collision; DHCP is never used), shared
   nodes as bootstrap peers, foreign-network relaying disabled
   (this PC is not a public relay), and an RPC portal on loopback
   that `easytier-cli -o json peer list` polls every 2 s for
   status. Sidecar logs are captured with the secret redacted
   (EasyTier prints its config, secret included, at INFO, so the
   sidecar also runs at WARN). Closing the room (button, CLI
   Ctrl-C, or closing VaultPlay) SIGTERMs both sidecars; the
   secret dies with the session and reopening mints a new code.
   Closing during startup cancels it (generation + cancellation
   token across the async start), so sidecars never resurrect
   after a close. Before starting, preflight closes only stale
   sidecars carrying this installation's owner/session markers
   whose owner process is provably dead, revalidating PID
   identity (pid + start time + exe + cmdline + session) before
   SIGTERM and again before SIGKILL; another active session's
   sidecars, another user's, and unmarked legacy sidecars are
   left untouched.
4. The broadcast reflector (`vaultplay-room-helper reflect`)
   relays LAN discovery. EasyTier's own UDP broadcast relay is
   Windows-only, so on Linux the helper captures UDP broadcast on
   the room's discovery ports (default 9999, 27015, 27016, 7777,
   28960; the invite carries the list, host-overridable, not a
   per-game hardcode) with an AF_PACKET socket, encapsulates each
   packet to every room peer's reflector port (41414, bound on the
   room address, every packet tagged with a keyed hash of the
   room secret), and the receiving helper reinjects it on
   loopback with the origin peer's room address as source, so
   server browsers show a joinable room IP and replies route back
   through the TUN (a reply catcher + encapsulated return covers
   games that reply to the reinjector). Capture deliberately does
   not bind the discovery ports: binding them breaks a game that
   plain-binds the same port, in either start order (verified
   empirically). Dedup and a shared 300 pkt/s budget across
   capture, reinjection and reply relay prevent storms. Packet
   origins must be room-subnet addresses (reinjection spoofs the
   origin as source, so a foreign origin is dropped), peers
   expire after 30 s without a hello/supervisor update, and
   peers (64), discovery ports (16), reply-catcher threads (64)
   and pending/seen state are all capped.

Privilege is one-time and minimal. Creating the TUN needs
`CAP_NET_ADMIN` and AF_PACKET capture needs `CAP_NET_RAW`; the
**Grant permission** button (or `sandbox room grant`) runs one
polkit prompt that sets exactly those file capabilities on the
pinned `easytier-core` and on `vaultplay-room-helper`. The
polkit action message expands `$(command_line)`, so the prompt
shows the exact helper and easytier-core paths, and actions
cover the `/usr/bin` package layout and both libexec layouts
(`/usr/libexec/vaultplay`, `/usr/local/libexec/vaultplay`). The
grant only runs from a root-owned helper: pkexec never executes
a user-writable binary as root. Inside the grant, both targets
and every ancestor directory are opened with
`openat`/`O_NOFOLLOW` and validated on the descriptors (owner,
mode, setuid/setgid, POSIX ACLs, single hardlink), the pinned
SHA-256 of `easytier-core` and its sibling `easytier-cli` is
verified on the open files (the target is never executed as
root), `easytier-core` is chmodded owner-only so other local
users cannot execute its capability, and capabilities are set
with `fsetxattr` on the same descriptors. A failed grant
restores the exact prior capability xattrs and mode; a
pre-existing grant is never erased by rollback. The grant also
records the invoking uid in the root-owned
`/etc/vaultplay/room-helper-authorized-uids`: when the helper
holds `CAP_NET_RAW`, `reflect` authenticates its caller
against that list, so another local user cannot borrow the
capability, and `contained-exec` drops all capabilities before
exec. Everything then runs as the user; the game and the
VaultPlay UI never get capabilities, and stopping the room
needs no privilege. Manual equivalent:

```bash
sudo chmod 700 ~/.local/share/sandbox-manager/easytier/2.6.4/easytier-core
sudo setcap cap_net_admin+ep ~/.local/share/sandbox-manager/easytier/2.6.4/easytier-core
sudo setcap cap_net_raw+ep /usr/local/libexec/vaultplay/vaultplay-room-helper
sudo install -d -m755 /etc/vaultplay
echo $(id -u) | sudo tee -a /etc/vaultplay/room-helper-authorized-uids >/dev/null
sudo chmod 644 /etc/vaultplay/room-helper-authorized-uids
```

Reinstalling VaultPlay replaces the helper binary and drops its
capability; `sandbox doctor` / `sandbox room status` report the
grant and caller-authorization state and the button re-grants
(an open room restarts itself with the same invite after a
grant so the reflector picks up `CAP_NET_RAW`).

Without the grant the room does not start: it fails naming the
one-time grant. There is no no-TUN SOCKS5/port-forward
fallback; an unauthenticated SOCKS5 listener into the room
network is exactly the surface that was removed.

Relay choice: the default relay list, in order, is the project
relay fallback (Oracle, sa-saopaulo-1, `tcp://147.15.1.242:11010`
and `udp://147.15.1.242:11010`; it relays only `vaultplay-*`
rooms, so it cannot be abused as a public relay), then the
community shared nodes `easytier.weiai.org.cn:11010` (tcp+udp)
and `225284.xyz:11010` (tcp) / `us01.225284.xyz:11010` (udp).
The old official public.easytier.cn/top nodes stopped resolving
in late 2026 and are not used. This list is `DEFAULT_RELAYS` in
`crates/vaultplay-core/src/room.rs`, mirrored in the Windows
companion; rooms still go peer-to-peer when NAT allows, and
`--relay`/`--no-relay` (CLI) replace the list, e.g. for a
self-hosted shared node or a LAN-only room. Room traffic is
encrypted by EasyTier; a relay sees ciphertext and peer
addresses, not game traffic.

Known limits: discovery reinjection targets loopback, so the
game must listen on 0.0.0.0 (the normal case); multicast
discovery (mDNS/SSDP-style) is captured when it arrives as
broadcast/multicast frames on a discovery port but groups are not
joined; fragmented discovery packets are not reassembled; one
room at a time per VaultPlay instance.

## Multiple instances of the same game

A game has an instance count (1-16). Instance 1 uses the entry
profile; instance N uses `<profile>-N` with its own Wine prefix,
saves and settings, while the installed game folder is shared
read/write through the same bind. Each instance is a separate
sandbox scope with its own CPU/RAM limits, so split-screen and
local server + client setups work: instance 1 hosts, instance 2
joins at `127.0.0.1` in LAN mode.

## Input mapping per instance

The Multiplayer popup on each game's page is a Nucleus-Coop-style
configuration screen:
instance slots are arranged in the chosen screen layout (auto,
side-by-side, stacked or grid presets), and the input pool lists
devices detected from the kernel input table
(`/proc/bus/input/devices`) with their real names and connection
type. Drag a device onto an instance, drag an instance header onto
another slot to swap assignments, or select a device and click an
instance. There is no free-text device field.

- **Controller (USB/Bluetooth)**: detected pads use their
  `/dev/input/js*` node when present, otherwise their evdev node.
  Exactly the assigned node is bound into that instance; other
  instances do not see it, so two players never fight over one pad.
  **All controllers** keeps the single-instance default of exposing
  every pad.
- **Keyboard and mouse**: the **Keyboard + mouse** seat follows
  window focus. A detected physical keyboard/mouse can also be
  dragged onto an instance; that exposes its exact evdev node and
  carries the warning that a keyboard can then read keys typed
  outside the game window. True per-instance focus seats need a
  nested compositor per instance (gamescope/cage); that remains a
  separate slice.
- Input mapping is exclusive only with multiple instances: a
  device belongs to at most one instance and assigning it elsewhere
  moves it. A single instance is in-game split-screen and accepts
  multiple inputs: player 1 is never limited to one device, every
  controller stays available, and assigned keyboard/mouse nodes are
  added on top. Collapsing back to one instance merges assignments
  instead of dropping them. Assignments to disconnected devices
  stay visible in the pool so they can be removed or reconnected.

## Remote players hosted on a strong PC (future)

Design only: the host runs every instance, streams each remote
slot as video/audio, and receives that guest's input back into
their isolated instance. See `docs/remote-multiplayer.md` for the
architecture, security rules and implementation gates. Ceding an
instance to a remote player can be configured in the Multiplayer
popup (it clears and refuses local input for that slot), but
joining as that remote player is refused with a named
not-implemented message until the streaming runtime exists.

## Exit-code-5 class of launch failures

Diagnosed with a legitimate 32-bit GUI fixture in the exact
installed layout (bind at `/work/steamapps/common/game`, synthetic
machine-id, shared network, 1600% CPU / 30.2G): the layout itself
launches and stays up. The generic defects found and fixed:

- Games were launched with cwd `/work`; Steam launches from the
  install folder, and titles that load data relative to cwd exit
  immediately. Play/install now run from the game folder.
- Proton silences Wine (`WINEDEBUG=-all`), so loader failures
  produced an empty log and missing-DLL detection never fired.
  Proton runs now default to `WINEDEBUG=+err` unless the user set
  it, so the game log names the failing DLL/module.

## Game Servers tab and Multiplayer popup

Game Servers is for sessions: paste an invite, choose entering with
your own local instance or an instance ceded by the host, or host
(network off by default, LAN toggle, Open to world for an invite-only room). Instance
count, screen layout and input assignment live in the Multiplayer
popup on each game's page. Detected devices are grouped by physical
hardware (a gaming mouse and its keyboard interface are one set;
touchpad interfaces are one touchpad); the focused keyboard/mouse
seat is a default, not a selectable card. Ceding an instance to a
remote player clears and refuses local input assignment for that
slot: input comes from the guest's session only.

## GPU selection and NVIDIA

The GPU dropdown shows real detected GPU names (sysfs + pci.ids).
Discrete NVIDIA uses PRIME offload and the NVIDIA GLX vendor and
never `DRI_PRIME=1` (Mesa device selection pointing at the NVIDIA
render node dies with `failed to load driver: nvidia-drm` / zink
swapchain errors). The sandbox exposes `/dev/nvidia-modeset`:
without it the NVIDIA Vulkan ICD cannot enumerate the GPU
(`vkGetPhysicalDeviceDisplayPlanePropertiesKHR` ERROR_UNKNOWN),
which presented as DXVK black screen with audio.
