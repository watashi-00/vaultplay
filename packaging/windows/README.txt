VaultPlay for Windows 0.1.0 - room companion (portable, no installer)
====================================================================

Join a VaultPlay room hosted on Linux and play together, each with
your own copy of the game.

How to play
-----------
1. Extract this zip anywhere (Desktop is fine).
2. Double-click vaultplay-windows.exe.
   Windows SmartScreen may warn because the file is not signed yet:
   click "More info" then "Run anyway". Verify the SHA-256 of the
   zip against the value the host sent you if you want certainty.
3. Paste the invite code the host sent (vaultplay://room/...),
   or copy it first and just press Enter.
4. Choose your game executable (type the path, drag the .exe into
   the window, or type "browse").
5. Approve the administrator prompt. It is only to create the
   virtual network adapter (Wintun) and scoped firewall rules.
   The game itself does NOT run as administrator.
6. When it says "host visible in room", launch the game, open LAN
   multiplayer and join the server in the list. If the list is
   empty, connect directly to the host address shown: 10.144.144.1
7. When you finish, press Enter in the VaultPlay window to leave
   the room. Firewall rules and the adapter are removed.

What this is and is not
-----------------------
- Room mode only. The game runs with your normal Windows account
  and can access your files. VaultPlay isolation is Linux-only.
- Anyone with the invite is on a virtual LAN with this PC while
  the room is up. The invite dies when the host closes the room.
- The game firewall rule only accepts connections from the room
  subnet (10.144.144.0/24) on the invite discovery ports, and
  the sidecar rule only on its pinned listener port. If Windows
  still asks about the game, allow it; the scoped rule is what
  limits exposure.
- Before the administrator prompt, and again inside the elevated
  helper, the bundled EasyTier/Wintun/WinDivert files are
  verified against pinned SHA-256 hashes; a modified bundle
  refuses to run elevated.
- Antivirus may flag WinDivert64.sys (used by EasyTier for LAN
  broadcast discovery). It is the unmodified file from the
  official EasyTier 2.6.4 release; hashes are in SHA256SUMS.txt.

Contents
--------
vaultplay-windows.exe   companion (MIT, see licenses/)
easytier/               EasyTier 2.6.4 official build, unmodified
                        (LGPL-3.0, see licenses/), plus Wintun and
                        WinDivert as shipped upstream. Packet.dll
                        (Npcap) is not bundled: its license does
                        not permit redistribution. If broadcast
                        discovery needs it, install Npcap yourself
                        from https://npcap.com; direct-IP join is
                        the supported path either way.
licenses/               MIT, EasyTier LGPL-3.0 + GPL-3.0, Wintun
                        Prebuilt Binaries License, WinDivert
                        LGPL-3.0/GPL-2.0 notices
SHA256SUMS.txt          hashes of every file in this zip

Source: https://github.com/watashi-00/vaultplay
EasyTier source: https://github.com/EasyTier/EasyTier/tree/v2.6.4
