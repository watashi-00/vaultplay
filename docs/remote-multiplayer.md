# Remote players hosted on a strong PC (future)

Status: design only. Nothing in this document is implemented yet,
and the Multiplayer page must keep the remote-invite action
disabled until the runtime slices below exist and are validated.
This is separate from LAN/EasyTier rooms: there, every player runs
the game on their own machine; here, one strong host PC runs every
instance and streams each one to a guest.

## Product shape

The host opens the Multiplayer page, chooses the instance layout,
and marks slots as local or remote. The host determines exactly
who may use each remote instance: they select a named person for
the slot and send that person an invite. There is no public lobby,
no discovery, no automatic assignment and no open join: nobody
gets a remote instance unless the host selected them for that
slot. The selected guest opens the invite in VaultPlay (or a
browser client later), the host approves the join, and the guest
sees only their own instance as a video stream while sending
keyboard, mouse and controller input back. The guest never
receives the game files, the host desktop, or access to another
player's instance.

Example: a 2 x 2 layout on the host becomes four isolated
instances. Player 1 is local with keyboard/mouse, players 2-4 are
remote, each with their own profile, Wine prefix, saves, settings,
input assignment and stream. In-game LAN discovery still works
because every instance is on the host's virtual LAN/room network.

## Architecture

```text
Guest client                         Host PC
------------                         -------
video/audio decode  <--- media ----  capture per instance
                                      (gamescope/PipeWire)
input events        ---- input --->  virtual input device
                                      bound to that instance only
invite/session      <--- control ->  session supervisor
                                      instance sandbox (unchanged)
```

- **Instance isolation stays the VaultPlay sandbox.** A remote
  player gets a normal instance: own profile/prefix/saves, cgroup
  limits, network mode and input assignment. Streaming is a
  transport around the sandbox, never a privilege inside it.
- **Capture is per instance, never the host desktop.** Each
  instance runs in its own nested compositor seat
  (gamescope/cage class) so its framebuffer, focus, keyboard and
  mouse are separate. This is also the missing piece for true
  local per-instance keyboard/mouse seats.
- **Media plane:** WebRTC-style peer connection per guest with
  hardware encode when available (NVENC/VAAPI), H.264 first for
  compatibility, AV1 when both sides support it. Resolution,
  frame rate and bitrate adapt to the guest link; the instance
  layout cell is the default stream size. Audio is captured per
  instance and streamed only to its guest.
- **Input plane:** controller, keyboard and mouse events travel on
  a low-latency data channel and are injected through a virtual
  input device created for that instance only. A guest cannot
  inject into the host session or another instance. Clipboard,
  file transfer and host shortcuts are off by default.
- **Session plane:** the host selects a person per remote slot
  (from their known contacts/people list, or by naming a guest)
  and the invite is bound to that selection. The invite carries
  the session secret, expires, is single-use, and can be revoked
  or reassigned only by the host. Joining still needs host
  approval at connect time; a forwarded invite does not silently
  become someone else's slot. The host sees each selected guest's
  name, connection quality and input type, and can pause, mute
  input, kick, or close the slot. Closing the game or the slot
  ends the stream and the instance.
- **NAT traversal:** direct peer connection first (STUN), relay
  fallback (TURN or an EasyTier-style relay) when direct fails.
  Media and input are encrypted end to end; a relay sees
  ciphertext and peer addresses, not frames or input.

## Admission control on the host

A strong PC is the point, but the host must not be oversubscribed.
Before a remote slot opens, VaultPlay estimates per-instance cost
from the game's CPU/RAM limits, the stream resolution/frame rate,
encoder availability and VRAM, and refuses or warns when the
layout would exceed the machine. Guests get a clear "host is full"
state instead of a slideshow. Per-instance cgroup limits already
exist; GPU/encoder budgeting is new work.

## Security rules

- Host-selected people only: no public listing, no automatic
  matchmaking, no anonymous or unapproved joins. The host picks
  who uses each remote instance and approves every join.
- Invite secret per selected person/slot, short expiry, single
  use, revocable; reopening or reassigning a slot mints a new
  invite and invalidates the old one.
- Guest identity is the host-selected person plus the invite;
  no account required for the first slice, no access beyond the
  one stream.
- Input injection is scoped to the guest's instance seat. The
  game still cannot see the real home, other profiles, or the
  host input devices.
- No host desktop capture, no clipboard/file transfer, no guest
  control of host volume/focus/windows.
- Rate-limit input and session messages; a misbehaving guest can
  be kicked without disturbing other instances.

## Slices and gates

1. Nested compositor seat per instance (also unlocks local
   per-instance keyboard/mouse). Gate: two local instances with
   separate focus and input, no cross-talk.
2. Capture + hardware encode + local loopback stream. Gate:
   measured encode latency and frame rate at 720p/1080p on the
   host GPU, no desktop pixels in the stream.
3. Guest client, host person selection, invite/session with
   host approval, input return channel. Gate: only the selected
   person can join their slot, an unselected or forwarded invite
   is refused, and controller/keyboard/mouse play a legitimate
   fixture game over LAN with input scoped to one instance.
4. NAT traversal and relay fallback. Gate: direct and relayed
   sessions both connect; relay cannot read media/input.
5. Admission control, quality adaptation, host controls
   (pause/kick/revoke). Gate: oversubscribed layout is refused
   with a named resource, existing players keep playing.

Until slice 3 passes, the UI shows remote players as a future
capability with the invite action disabled. It must not imply
that friends can join yet.
