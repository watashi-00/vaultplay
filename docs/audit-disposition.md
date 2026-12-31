# Quality audit disposition — Rust rewrite

Every confirmed finding in `quality-audit-2026-12-31.md` is a requirement
of the Rust rewrite. Nothing was fixed in the Python version (owner
decision, 2026-12-31). This file records where each finding closes.

## Blockers

| ID | Finding | Closed by |
|---|---|---|
| B1 | Mouse-only core flow | Focusable cards/profile chips, grid arrow-key navigation with Enter/Space, accessible roles/labels (`vaultplay-ui`) |
| B2 | Invisible action errors | Error banner on the screen where the action happened; library notices surfaced at startup |
| B3 | Profile ⋮ manages wrong profile | Menu bound to the clicked profile id; rename/delete act on that profile |
| B4 | No busy state / Stop | Running state with elapsed time, Stop button (scope stop + kill fallback), close-while-running confirmation, running badge in Library |
| B5 | Whole parent folder mounted | Generic-parent guard (home/Downloads/Desktop/root): explicit confirmation naming the exposed folder, never silent |
| B6 | Zero UI tests | Deterministic fixture home, visual screenshot script with baseline, UI logic unit tests, fake-executor flow tests in core |
| B7 | Destructive test suite | Hermetic isolation tests: unique temp home/profile, named SKIP without user bus, stderr preserved, guaranteed cleanup |
| B8 | Demo screenshot as proof | Delivery screenshots from the owner's real library; README image regenerated from the final build; fixture shots labelled |

## Majors — UI/UX

- Clipped profile strip / horizontal scroll: profile chips wrap; no
  lateral scroll anywhere; sidebar fixed 240px on every screen.
- Filler rightbar: removed. Library is profiles + filters + grid;
  Recent Activity duplication and decorative "Sandbox Ready" are gone.
  (Deliberate deviation from spec §4.1 right panel, per audit.)
- Search: tokenized, accent-folded, searches all grouping profiles,
  placeholder says so; search field exists only on Library.
- Invalid limits: inline validation, invalid values never saved,
  visible Saved indicator.
- Detail hierarchy: smaller contained cover, grouped actions,
  collapsible log, destructive action separated.
- Responsiveness: minimum window 1024×640, grid columns adapt to width.
- Profile management: rename/delete the clicked profile; deleting a
  grouping profile moves its games to another profile.

## Majors — library logic

- Lost update: lock file + fingerprint check; a library changed on disk
  is reported, never silently overwritten.
- Schema: `schema_version: 2`, strict typed validation, per-entry
  quarantine with notice, unknown keys preserved at every level.
- One bad entry: quarantined individually; the rest of the library
  loads. Adding at filesystem root produces a clear error, not an
  empty name.
- `remove()` cover deletion: exact filenames only (`<id>.<ext>`,
  `<id>-steam.jpg`, `<id>.retry`), never prefix glob.
- Detection: exact/token exclusion list (wineboot, crashpad_handler,
  unins*, …), `Patchwork.exe` passes, symlinks rejected, no promotion
  after a failed/cancelled installer, snapshot refreshed after
  detection, manual browse/clear for `installed_exe`.
- Installed state: single source of truth — status/playable check the
  file exists; Play never falls back to re-running a setup.
- Save failure: mutations are transactional; memory is reverted or
  reloaded on error, UI never wedges busy.
- Steam lookup: opt-in, off by default; concurrency capped; response
  size capped; numeric app-id validated; retry marker only on
  confirmed no-match, not transient network failure.
- Broken cover: magic/size validated; corrupt cache falls through to
  the next source; cover writes atomic; stale extensions removed.
- Playtime: `last_run` recorded only after successful spawn; playtime
  credited periodically during the run and at exit.

## Majors — sandbox / security

- One display transport: single X11 socket + cookie, or the Wayland
  socket — never both, never the whole `/tmp/.X11-unix` directory.
- Audio: PipeWire/Pulse exposure documented as capture-capable in
  README and doctor output.
- `/sys`: only `/sys/dev` and `/sys/devices` read-only; `/sys/fs/cgroup`
  is never mounted, so a game cannot reach its own cgroup files.
- GPU: render nodes only (`/dev/dri/renderD*`), no KMS `card*` nodes.
- `rm` fail-closed: systemctl failure is an error, not "not running";
  running check and removal under the same decision path.
- Bind validation by path components: `//etc`, `/work/../etc` and
  trailing-slash bypasses rejected; `/work` root and `/sandbox-libs`
  cannot be shadowed.
- Seccomp / disk-IO quota: not in the MVP (spec §8.3). CPU/memory/pids
  cgroup limits remain; profile disk usage is reported by `list`.
  Recorded here as an explicit non-goal, not silence.
- `--net` wording: help, warning and UI confirmation state it is the
  host network namespace (loopback and LAN included).

## Majors — tests / packaging / docs

- CI on push (fmt, clippy, unit tests), single workspace version,
  `--version` on both binaries, MIT license for VaultPlay code plus
  Slint attribution notice.
- Packaging: `.deb` build script + install script, proper `.desktop`
  with `StartupWMClass`, real icon, declared dependencies
  (bubblewrap, systemd). No loose Python files.
- Doctor names each missing prerequisite and its fix, with zero side
  effects (no profile creation).
- Validation before side effects: command building is pure;
  `--print-cmd` creates nothing.
- README claims checked against the build; screenshot from the final
  build on the real library.

## Minors

Addressed in the rewrite unless noted: `#121212` palette token, labelled
dialog fields with visible focus, tooltips on icon controls, real SVG
icons instead of unicode glyphs, no duplicate back buttons, live doctor
status instead of a static dot, empty states with actions, drag-and-drop
add, add dialog with name/profile/category, async remove, focus/scroll
preserved across refreshes, accent-folded tokenized search, meaningful
status sort, natural title sort, token-based setup classification,
bounded limits, strict boolean settings, directory fsync, unique
O_EXCL temp files, collision-proof quarantine names, duplicate profile
names rejected, empty rename is a visible error, stale prefix not
inherited on re-add, env allowlist instead of denylist, host-env bind
basename validation, minimal `/etc` exposure, profile dirs created
0700, `--mount SRC DST MODE` for colon paths, explicit invalid Proton
path is an error, joystick `js*`-only documented, GUI/CLI default
limits documented in help.

## Internal audit of the Rust result (2026-12-31, second round)

Three independent read-only flows (core/library, UI/UX/accessibility,
executor/security/CLI) audited the first Rust build. Findings were
fixed before delivery, not listed as caveats. Highlights:

- Core: `flock` library lock (no stale-break), quarantine preservation
  that blocks saving instead of losing entries, rename-as-commit
  saves, root/`$HOME` hard-block with request-time generic-parent
  revalidation, detection pruning `windows/system32`/`syswow64` with
  PE validation and truncation signalling, one `valid_installed`
  source of truth, Steam opt-in/retry enforced in core with a
  streaming size cap and HTTPS-only redirects, structural cover
  validation, retry-marker path-traversal fix.
- UI: modal focus trap with initial focus and restore, dialogs that
  never erase typed input on async refresh, synchronous
  stop-and-close, removal lock, 1024×640 layout, scrollable dialogs,
  grid scroll-to-selection, add-queue draining, network-default and
  write-folder confirmations naming the exposure, banner queue that
  never overwrites errors, global busy indicator, accessible labels,
  honest doctor state.
- Executor/CLI: boolean flags reject/parse `=false` instead of
  enabling the feature, bind-source guards (home/runtime/other
  profiles/devices), planted-symlink destination checks, exact
  scope-name parsing, per-profile `flock` shared by runs and
  exclusive for removal, session-aware display transport, fail-closed
  selective `/etc` with working DNS bind order, exact GPU/input/audio
  allowlists, environment knob allowlist with PRIME offload,
  doctor required/optional severity with delegated-controller checks.

Explicit non-goals remain: seccomp and disk/IO quota (spec §8.3);
`/opt` and `/sys/devices` stay exposed read-only with warnings
because narrowing them without vendor/GPU validation would break
real installs. Screen-reader verification with Orca and real
drag-and-drop were not machine-verified in this environment;
keyboard-complete operation and accessible roles/labels are
implemented and unit-tested at the logic level.
