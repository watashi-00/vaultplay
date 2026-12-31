# VaultPlay quality audit — 2026-12-31

Status: independent read-only audit. No code was changed, nothing was
committed, no game or installer was executed. Findings without an
executed reproduction are labelled **hypothesis**.

Scope: `vaultplay` (1,549 lines), `sandbox` (424), `sandbox_library.py`
(459), `tests/`, `README.md`, the working screenshots, and the
installed state on the owner's machine (clone at `c23cc19`, installed
files hash-identical to the local copies, no divergence found).

Disposition tags: **[parity]** keep the behaviour in the Rust rewrite,
**[fix-first]** fix in the Python version before the rewrite because it
loses data, breaks state, or weakens the security promise today,
**[discard]** do not port; redesign in Rust.

## Verdict

Not shippable as a modern application, and the owner is right: he has
been the code review and the tester. The isolation engine and the
library model have a real, honest core — tested, fail-closed, with
documented limits. Everything the owner actually sees and touches —
the GUI, which is 64% of the production code — shipped with zero
automated tests, no visual baseline, no spec, and screenshots of a
seeded demo library presented as proof. Every visible defect he
reported (excess glow, sidebar changing width between screens,
duplicate navigation pages, the detail screen, stale screenshots) was
found by him, in production, because no internal gate existed that
could have found it first.

The correct move is not more polish on the Python GUI. Freeze it
except for the [fix-first] data-loss and security items below, and
treat this audit as requirements input for the Rust rewrite spec.

Counts: **8 blockers, 30 majors**, plus minors grouped at the end.

## Blockers

### B1. The core flow is mouse-only [fix-first / parity of intent]
Game cards, profile cards, "New Profile" and Recent Activity are
`Gtk.Box` + `GestureClick` (`vaultplay:698,975,1013,1069,1098`) with
no focus and no button role; the `FlowBox` uses `SelectionMode.NONE`
(`vaultplay:612`). Tab navigation cannot open a game or switch a
profile. In Rust, cards are focusable buttons with Enter/Space.

### B2. Action errors are invisible [fix-first]
A failed add writes to `log_line` (`vaultplay:1354`), but the log
lives on the detail page; failing from the Library shows the user
nothing. Same for cover copy (`vaultplay:1378`) and sandbox removal
(`vaultplay:1535`). The `.error` CSS class (`vaultplay:155`) is defined
and never used. Every action error needs a visible surface on the
screen where the action happened.

### B3. Every profile's ⋮ menu manages the wrong profile [fix-first]
All ⋮ buttons call `manage_profiles()` with no argument
(`vaultplay:1005`), which operates on the *active* profile
(`vaultplay:1262`). Clicking ⋮ on "Gaming" renames "Default".
**Hypothesis:** the click also activates the profile via the card's
gesture.

### B4. No busy state, no stop [fix-first]
During install/play, detail buttons only get `set_sensitive(False)`
(`vaultplay:1161-1165`). No spinner, no "Running…" label, no Stop
button anywhere, nothing in the Library indicates a process is alive,
and closing the window with a live process has no confirmation. An
installer can sit in this limbo for minutes.

### B5. The library mounts the setup's whole parent folder [fix-first]
`install_command`/`play_command` bind `exe.parent` read-only (or
read-write with `write_game_dir`) into the sandbox
(`sandbox_library.py:269-295`). A setup in `~/Downloads` exposes every
sibling file; a setup in the home root exposes the entire home,
voiding the product's main claim. No depth/home guard exists. Refuse
parent = home/root/generic Downloads, or bind only the file and warn.

### B6. The surface that broke in front of the owner has zero tests [parity: build the gate]
No test references `Gtk` or `vaultplay`. The only visual check is an
undocumented screenshot hook inside the production binary
(`vaultplay:403-437`) with no fixture — screenshots come from
whatever library is on the machine, demo or real. No baseline, no
image diff, no click walkthrough. This is the literal mechanism
behind "I am not your code review and tester": glow, variable
sidebar, duplicate pages and the detail layout could only be caught
by the owner. The rewrite needs a deterministic fixture, screenshots
of every screen/state, and a visual diff reviewed before delivery;
the screenshot hook belongs in a test build, not the shipped binary.

### B7. `test_sandbox.py` is destructive, non-hermetic and mute on failure [fix-first]
It ignores `SANDBOX_MANAGER_HOME` (supported at `sandbox:55`), runs in
the real data directory with a fixed profile name, and `rm --yes`
unconditionally — a real profile with that name would be deleted.
Without a systemd user bus it reports 9 FAILs instead of 1 named SKIP
(reproduced in the audit VM: 1/10, cause `Failed to connect to bus`),
discards stderr so failures carry no reason, and asserts host sockets
(`pipewire-0`, `/dev/dri`) that the code only includes when present
(`sandbox:240-252`) — a correct command fails the test on the wrong
host. A suite that cannot run in CI and cannot explain itself
transfers diagnosis to the owner.

### B8. Delivery proof did not match the delivered artifact [fix-first: process]
`docs/screenshot.png` (04:14) shows the old sidebar
(Home/Downloads/Sandboxes/Profiles/Quick Tools) that the shipped code
(04:25) explicitly removed (`vaultplay:302-305`). `shot-demo.png`
shows invented data ("Isolation Level: High", "Storage Quota:
Unlimited"), the removed user card and glow, and still sits in the
tree unmarked. Screenshots of a seeded demo library were presented as
validation of the owner's real library. Rule: delivery screenshots
come from the final build, from a named fixture, and the README image
is regenerated whenever the UI changes after it.

## Majors — UI/UX

- **Clipped profile strip.** `shot-library.png`: the fifth profile
  card is sliced at the right edge with no visible scrollbar; "Work"
  truncates to "Development &…" with vertical space to spare.
  Horizontal `ScrolledWindow` (`vaultplay:564-567`) + fixed 210px
  cards (`vaultplay:986`) inside a centre narrowed by the rightbar.
  Violates the owner's no-horizontal-scroll rule. [discard]
- **Rightbar is filler that repeats the screen.** Active profile
  shown three times, Recent Activity duplicates the grid, "Sandbox
  Ready" is decoration, and its 320px (`vaultplay:395`) starve the
  profile cards. It vanishes on Detail/Settings, so the centre width
  jumps between screens — the sidebar jump moved to the content.
  [discard, or make it the selected game's panel]
- **Search promises what it does not deliver, and dies off-Library.**
  Placeholder says "Search games, profiles or executables…"
  (`vaultplay:457`); filtering only covers the active profile
  (`vaultplay:933-942`), so a game in another profile is unfindable.
  On Detail/Settings the field stays visible but typing does nothing
  perceptible. [fix-first]
- **Invalid CPU/RAM limits are silently discarded.** `on_settings`
  and `on_defaults` swallow `ValueError` (`vaultplay:1330-1333`,
  `899-905`): the field shows "abc", the old value stays saved, no
  feedback. Autosave has no "saved" indicator anywhere. [fix-first]
- **Detail screen hierarchy is still inverted.** 200×280 cover
  (`vaultplay:736`) makes a tall, mostly empty hero; the empty log
  takes half the screen; the 380px Sandbox panel (`vaultplay:794`)
  squeezes labels; the action row has no wrap. This is the screen
  the owner called "tenebrosa", improved but not fixed. [discard
  layout: smaller cover, grouped actions, collapsible log]
- **No responsiveness below ~1400px.** Window opens 1600×900
  (`vaultplay:378`) with no minimum size or collapse: sidebar 240 +
  rightbar 320 + fixed 460px search + 380px detail panel. **Hypothesis**
  by fixed-width arithmetic: topbar and action row clip at 1024px.
  [parity, inverted: define minimum width and collapse rules first]
- **Profile management is a dead end.** The Manage dialog cannot
  delete a profile, renames only the active one, and mixes activation
  list with rename form (`vaultplay:1261-1318`). A profile created by
  mistake cannot be removed from the UI. [fix-first or explicit spec
  requirement]

## Majors — library logic

All reproduced with scripts against a temp library unless noted.

- **No lock, no reload: lost update.** `save()` uses a fixed tmp name
  with no lock and overwrites the whole file
  (`sandbox_library.py:102-114`). Two instances adding one game each
  leave only the second on disk, silently. [fix-first; transactional
  save with lock is a Rust requirement]
- **Unversioned schema, shallow validation.** Only presence/truthiness
  of a few fields is checked (`sandbox_library.py:63-100`). Wrong
  types (`name=123`, `play_seconds="lots"`), duplicate IDs, dangling
  `sandbox_profile`/`category`, and `profile="../../outside"` all load
  and explode later — or make an entry invisible in every profile.
  No schema version field, so migration cannot distinguish formats.
  [discard: versioned schema, strict types, per-entry quarantine]
- **One bad entry kills the whole library — and `add()` can create
  it.** Validation is all-or-nothing (`sandbox_library.py:71-81`): one
  entry with `name=""` moves the entire file to backup. Adding a
  `setup.exe` at the filesystem root produces exactly that empty name
  (`sandbox_library.py:170-171`). [fix-first]
- **`remove()` deletes other games' covers.** `covers.glob(f"{id}*")`
  with no separator (`sandbox_library.py:205`): removing `game`
  deleted `game-2`'s cover and retry marker, and `gameboy`'s cover.
  [fix-first]
- **Executable detection promotes false positives to "installed".**
  Any new `.exe` outside substring hints is a candidate
  (`sandbox_library.py:236-257`) — `wineboot.exe`,
  `crashpad_handler.exe`, `Launcher.exe` included; a single candidate
  is saved without asking (`vaultplay:1467-1469`), and detection runs
  regardless of installer exit code (`vaultplay:1441-1442`), so a
  cancelled setup can install `wineboot.exe` as the game. Substring
  hints exclude legitimate names (`Patchwork.exe` contains "patch").
  A symlinked candidate is saved, then Play fails: "Installed" but
  unplayable. [fix-first the state-safety points; discard the
  substring/size ranking heuristic]
- **Installed/playable state is inconsistent.** Status shows
  "Installed" from a truthy `installed_exe` even if the file is gone
  (`vaultplay:269-274`); `play_command` with a dead `installed_exe`
  falls back to binding the setup again (`sandbox_library.py:288-296`)
  — Play would re-run the installer. [fix-first: one source of truth]
- **Failed `save()` leaves memory ≠ disk and can wedge the GUI.**
  Mutations happen before save; most callers ignore `OSError`.
  In `_on_output` the playtime save precedes `self.proc = None`
  (`vaultplay:1413-1418`): if it raises, the app stays "busy" forever
  and post-install detection never runs. [fix-first]
- **Automatic Steam cover lookup leaks inventory, unbounded.**
  Rendering the grid fires a lookup per coverless entry
  (`vaultplay:226-229`): the game name goes to Steam with no opt-in,
  in a product that sells network-off isolation. No concurrency cap
  (N games = N threads, each may read a 256 MiB exe into RAM), no
  response size cap, unvalidated `app_id` interpolated into the URL,
  and the 7-day retry marker is written on transient failure too.
  [fix-first opt-in; discard unbounded client]
- **Broken cover blocks every fallback.** An existing but corrupt or
  zero-byte cover suppresses Steam/icon fetch and shows the gear
  forever (`vaultplay:159-179,230-266`); cover writes are not atomic;
  switching extension leaves the old file to resurrect later.
  [fix-first the fallback block; redesign cache in Rust]
- **Playtime and "played" measure attempts, not play.** `_touch`
  records `last_run` before validating the command or confirming the
  process started (`vaultplay:1428-1454`) — a failed install shows
  "◷ played" and enters Recent Activity (visible in the current
  screenshots: "Setup pending" + "played"). Playtime is only credited
  at process EOF, so a GUI crash loses the session. [fix-first]

## Majors — sandbox / security

No direct escape to the real home exists on the default path: home is
never mounted, `--clearenv`, network namespace off, capabilities
dropped (`sandbox:161-195`). The majors are exposed surface and
validation, and README claims that understate them.

- **X11 and Wayland exposed simultaneously, cookie copied**
  (`sandbox:208-231`): the whole `/tmp/.X11-unix` directory plus
  `.Xauthority`. An X11 client can keylog, screenshot and inject
  input into other X11 windows; the README's "can see other X11
  windows" understates this. [discard: one transport, bind the single
  display socket]
- **Audio is the whole sound server** (`sandbox:242-248`): PipeWire/
  Pulse sockets grant microphone capture and monitoring other sources,
  not just playback. [document as capture; evaluate restriction]
- **Whole `/sys` read-only in GUI mode** (`sandbox:235-237`).
  **Hypothesis, not reproduced:** submounts such as the scope's
  `/sys/fs/cgroup` may not inherit read-only from the recursive bind,
  letting a game loosen its own cgroup limits. Probe on the owner's
  machine before the rewrite; mount only needed GPU nodes. [discard]
- **GPU nodes beyond need** (`sandbox:233-240`): all of `/dev/dri`
  including KMS `card*` nodes, all `/dev/nvidia*`. **Hypothesis:**
  seat ACL on card nodes allows modeset/framebuffer capture. Render
  nodes only. [fix-first]
- **`rm` fails open, with TOCTOU** (`sandbox:331-347`): if `systemctl`
  fails, empty stdout means "not running" and the profile is deleted
  anyway; a run can also start between check and `rmtree`. Dotted
  profile names produce unit names systemd may mangle (**hypothesis**
  of search-pattern mismatch). [fix-first: fail closed]
- **Bind validation bypassed by `//`** (reproduced): `--bind
  src://etc:ro` and `src://home/sandbox:rw` are accepted because
  `normpath` preserves a leading `//` (`sandbox:109-126`); `/work`
  and `/sandbox-libs/i386` can also be shadowed. Operator-supplied,
  so exploitability is low, but the README claim "cannot shadow
  protected paths" is false. [discard lexical checks; validate by
  path components]
- **No seccomp, no disk/IO limits.** Cgroup covers CPU/Mem/Swap0/
  Tasks only (`sandbox:148-154`); a game can fill the host disk from
  its profile and saturate IO/GPU. [parity the four limits; add
  seccomp + disk/IO quota]
- **`--net` is the host network namespace** (`sandbox:196-205`):
  loopback dev services, LAN and abstract sockets, not just
  internet. The warning only says "SHARED". [fix-first wording;
  evaluate NAT/slirp middle ground]

## Majors — tests / packaging / docs

- **No CI, no version, no license, no dependency manifest.** No
  `.github/`, `LICENSE`, `pyproject.toml` or `CHANGELOG`; no
  `--version` (`vaultplay --help` dies on import without PyGObject).
  Dependencies exist only as README prose without versions or distro
  package names. Nothing runs on push; nobody can say which build
  the owner tested. [parity: CI, single version, decided license]
- **Packaging is four loose files copied by hand.** The GUI imports
  `sandbox_library.py` from `~/.local/bin` via script-dir `sys.path`;
  moving or symlinking `vaultplay` breaks it. No uninstall, no PATH
  check (`.desktop` uses bare `Exec=vaultplay`), generic icon, no
  `StartupWMClass` matching app-id `dev.watashi.vaultplay`, and the
  hand-provisioned i386 host libs (`sandbox:286-295`) are an
  undocumented runtime dependency. [discard: single binary/package]
- **Environment errors become tracebacks or silence.** Missing
  PyGObject is a raw `ModuleNotFoundError`; `sandbox doctor` lists
  tools, shows empty cgroup controllers and `probe exit: 1` without
  naming what is missing or how to fix it — and creates a real
  `doctor` profile. [parity: doctor names the missing prerequisite
  and the fix]
- **Side effects before validation.** `build_command` creates the
  profile (`sandbox:149`) before validating bind/env/Proton and before
  `--print-cmd` (reproduced): failed commands and dry-runs create
  directories. The README's "validated before a profile is created"
  holds only for CPU/RAM. [fix-first, cheap]
- **README claims vs behaviour.** "One-click install" is add → open
  detail → Install → maybe pick an exe; "detected automatically"
  only with exactly one candidate; "playtime" counts failed installs
  (above); "black-and-white" ships a yellow ⚡. The isolation core
  claims do check out. [fix-first texts; new claims need a test or a
  final-build screenshot]

## Minors (grouped)

- Palette ignores the owner's `#121212` token (`#050505/#070707/
  #0d0d0d`, `vaultplay:38-55`); near-black flattens card/background
  separation. [parity with his token]
- New Profile dialog: ✕ becomes a giant pill from a global button
  min-width (`vaultplay:48`), blue GTK focus ring off-theme,
  placeholder-only fields, grey-on-grey disabled Create. [fix-first]
- Icon-only controls without tooltips (grid/list toggle), unicode
  glyph icons rendering from mixed fonts, ambiguous switch state,
  duplicate back buttons, brand repeated three times, static
  "Sandbox Service" dot that never re-checks (`vaultplay:521-527`),
  empty-state label glued to the footer with no action button,
  10–11px meta text (contrast itself is fine: 6.0–18.2:1 measured).
- Add flow: `*.exe` only, no drag-and-drop, no profile/category/name
  choice up front; Remove freezes the UI on a synchronous subprocess
  (`vaultplay:1528-1530`); icon covers waste the card on black;
  `refresh_all` rebuilds every card on any change, losing focus and
  scroll (**hypothesis** from total rebuild).
- Search/sort: no accent/case folding, no tokenisation, substring
  over full paths ("exe" matches everything), status sort is
  alphabetical, no natural sort. Setup/game classification by
  substring mislabels `Installment.exe` as setup and `updater.exe` as
  a playable game (reproduced).
- Limits accept `999999999G`, reject `0.5G`; `net` by truthiness
  makes the string `"false"` mean on. Save fsyncs the file but not
  the directory; tmp is predictable without `O_EXCL`; corrupt-backup
  names collide within the same second (reproduced).
- Profiles: duplicates allowed, empty rename silently ignored,
  `profiles: []` resurrects the four defaults (reproduced), re-adding
  after remove can inherit a stale prefix.
- Env denylist is incomplete and applied last (reproduced:
  `DISPLAY`, `STEAM_COMPAT_INSTALL_PATH`, `LD_AUDIT`,
  `DBUS_SESSION_BUS_ADDRESS` all pass); host env values become binds
  without basename validation (`WAYLAND_DISPLAY=../bus` reproduced).
  [discard denylist for allowlist]
- Whole `/etc` and `/opt` read-only leak passwd/fstab/machine-id;
  `/proc/self/mountinfo` leaks real profile/Proton paths.
  `ensure_profile` follows symlinks without the check `list`/`rm`
  have. Profile directories are 775 on the owner's machine (umask),
  mitigated by home 700; create 700 explicitly.
- Bind spec by colon-joined string breaks on paths containing `:`
  (reproduced). Proton is auto-discovered by newest mtime with no
  pin or checksum; i386 host libs have no provenance and are injected
  via `LD_LIBRARY_PATH` into every process.
- Joystick limited to `js*` (safe, never evdev) means modern
  evdev-only controllers do not work — conscious decision, document
  it. CLI defaults (200%/4G/512) diverge from GUI/Proton defaults
  (400%/8G/1024) without explanation. Generic `sandbox` name in
  `~/.local/bin` collides easily.

## What the existing tests actually prove

`test_library.py` — 17/17 PASS in this audit, hermetic, fast. Proves:
setup classification and naming, read-only bind + net off in the
install command, detection excluding the uninstaller, play from
prefix, direct game playable, `--net` toggle, basic persistence,
remove dropping entry and cached cover, default profiles seeded and
persisted, duplicate exe rejected, limit validation, corrupt library
backed up, outside-profile path rejected, Steam exact-match choice
(fake opener), icon parser rejecting non-PE.

It does not prove: concurrency/lost update, schema types/duplicates/
dangling references, remove deleting other covers, search/sort/
category (GUI code, untested), playtime/`last_run`, cover fetch/
marker/broken cache, valid PE icon extraction, detection ranking
beyond the happy path (the test itself tolerates `wineboot.exe` as a
candidate), save failure, permissions, dead/symlinked
`installed_exe`, Steam no-match/network error/oversized response,
profile rename.

`test_sandbox.py` — 10 integration checks; 1/10 in the audit VM
(environmental, see B7), previously 10/10 on the owner's machine.
When it runs on the target host it proves real isolation: isolated
HOME/profile/work, real home and `~/.ssh` invisible, system dirs
read-only, network off, work persistence, exact cgroup properties,
list/rm, fake-Proton wrapping with prefix in profile. It does not
prove: bind/env/name/limit validation, `rm` while running or with
systemctl failing, real GUI/audio/input sockets, D-Bus absence,
`/sys`/`/proc`/capabilities, WOW64/steamapps argv, host-libs,
permissions, profile symlinks, colon paths, doctor/shell, Proton
discovery. Network and home checks are weak (they also pass on a
host with no route).

Zero coverage, by construction: the entire GUI (64% of production
code), end-to-end add→install→detect→play, packaging/install,
`.desktop` launch, visual regression, GUI error paths (missing
Proton/sandbox, already running), window sizes, keyboard/accessibility.

## Delivery process audit

The defects were not bad luck; the process guaranteed the owner would
find them:

1. **No spec before code.** Screens were invented during
   implementation, so duplicate navigation pages and a filler
   rightbar shipped as if they were product decisions.
2. **No visual gate.** Screenshots were taken to show progress, not
   compared against a baseline or a checklist; demo data stood in
   for the real library; the README image was never regenerated
   after the UI changed.
3. **No walkthrough.** Nobody clicked every nav item, every ⋮, every
   error path before delivery — B2, B3 and the duplicate pages are
   one click deep.
4. **Tests guarded the engine, not the product.** The tested 36%
   (model + isolation) is the part that works; the untested 64%
   (GUI) is the part that kept breaking in front of the owner.
5. **"Installed and reopened" was asserted, not verified** against
   the owner's actual window and library.

## Mandatory internal QA checklist

Nothing is shown to the owner until every item passes. A demo
screenshot or "it ran here" substitutes for none of them.

**Before coding**
- [ ] Short spec approved: screens, states, flows, explicit
      non-goals. A screen not in the spec does not get built.
- [ ] Every nav entry has a distinct screen and purpose, listed in
      the spec. Duplicates are removed on paper, not after delivery.

**Before delivery**
- [ ] Full diff reviewed by the deliverer, including untracked and
      generated files; every hunk serves the requested change.
- [ ] Test suite green on the target environment, output pasted in
      the delivery report. Skips are named with reasons; stderr is
      never discarded; no FAIL is explained away as "environment"
      without proof.
- [ ] Deterministic fixture (seeded library, fake covers) exists;
      screenshots of **every screen and state** — empty, one item,
      many items, error, detail, settings, every dialog — at two
      window sizes, from the final build, diffed against the
      approved baseline and eyeballed by the deliverer.
- [ ] Screenshot of the owner's **real library** in the installed
      app, after confirming the running process is the new build
      (version/hash), not a stale window. Demo data is never
      presented as proof; if a fixture is shown, it is labelled.
- [ ] End-to-end walkthrough executed by the deliverer: add →
      install → detect → play → remove, plus error paths (missing
      Proton, missing sandbox, no exe detected, multiple candidates,
      already running, invalid limits, corrupt library). Every
      button clicked; every error visibly surfaced on its screen.
- [ ] Keyboard-only pass: every primary action reachable and
      operable without a mouse; focus visible.
- [ ] Clean install simulated from the README alone in a temp HOME,
      launched via the `.desktop` entry; uninstall leaves nothing
      outside declared data paths.
- [ ] README claims checked against the build; screenshot
      regenerated if the UI changed after it (image mtime ≥ binary
      mtime); version identifiable in the artifact (`--version` /
      About) and cited in the report.
- [ ] Installed state on the owner's machine verified at the
      destination: clone HEAD, installed file hashes, repo
      visibility, running process version.
- [ ] Delivery report states what changed, the evidence (test
      output + screenshots), and what was **not** tested and why.
      Known problems are fixed before delivery, not reported as
      caveats; only a physical limit or an owner decision stops a
      fix, and it is named.

**Objective "ready to show" criterion:** a stranger following only
the README installs it, and the deliverer has personally completed
the full walkthrough above on the final build with zero defects
found in the last pass. If the owner finds a basic defect by
clicking around, the checklist failed, not the owner.

## What is good and must be preserved

- **Fail-closed isolation core:** no user bus or no user namespaces,
  nothing runs; `--die-with-parent --new-session --cap-drop ALL`,
  full unshare set, network off by default (`sandbox:158-195`).
- **Session D-Bus genuinely absent:** fresh `XDG_RUNTIME_DIR` tmpfs
  with only display/audio sockets (`sandbox:207-248`); evdev never
  exposed. README claims here are true.
- **Proton layout done right:** prefix inside the profile, Proton
  read-only, `PROTON_USE_WOW64=1`, `steamapps` game-drive layout
  (`sandbox:259-291`); argv always lists, never shell — no command
  injection found in CLI or library.
- **Model separated from GUI:** `sandbox_library.py` has no GTK,
  which is why its 17 tests are hermetic and cover the dangerous
  points (corrupt JSON backup, path escape, duplicates, limits).
  Keep this boundary in Rust.
- **Data-safety instincts:** corrupt library backed up instead of
  overwritten, atomic save with fsync and final 0600, duplicate exe
  rejected through symlinks, `host_to_sandbox` resolves and rejects
  outside-profile paths, Steam cover only on exact title match with
  no first-result fallback, PE icon parser reads without executing
  and fails closed, secure defaults (net off, read-only bind).
- **Honest README core:** not-a-VM limits, shared kernel, X11/audio
  exposure and data layout are declared; the gaps are of degree,
  not denial. `.gitignore` correctly keeps work screenshots out of
  the repo.
- **Recent UI corrections that held:** navigation reduced to
  Library/Settings, sidebar fixed at 240px in all current
  screenshots, glow/gradients at zero in CSS, contextual Play vs
  Install primary action, destructive confirmation with safe default,
  automatic post-install detection with a chooser for multiple
  candidates, consistent English UI.
