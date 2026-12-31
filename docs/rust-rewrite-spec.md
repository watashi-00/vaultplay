# VaultPlay Rust Rewrite — Specification

Status: APPROVED 2026-12-31. The owner approved the rewrite with this spec's
recommendations: Slint stack (AboutSlint attribution accepted; Relm4/GTK4 only
if an M0 gate fails, §9.3), strangler executor port through M4/M5, packaging
decided at M5, keyboard-complete accessibility with screen reader verified in
the spike, external drag-and-drop as an M0 gate, Steam cover lookup opt-in and
off by default, grouping-defaults copy fixed in the MVP, Wayland+X11 with
software-rendering fallback reported. All quality-audit findings become
requirements of this rewrite; none are fixed in the Python version.
Date: 2026-12-31. Baseline: Python/GTK4 implementation at `c23cc19`
(`vaultplay` 1549 lines, `sandbox_library.py` 459, `sandbox` 424, 27 tests).

## 1. Problem

The current GUI is a single-file Python/GTK4 application. It works, but:

- Visual quality and polish are below the bar for a product the owner wants
  to publish. Screens shipped with duplicate navigation, dead/decorative
  widgets, and layout defects that the owner found by testing.
- Validation was presented with demo-library screenshots (seeded test data)
  instead of the owner's real library, so "validated" did not mean validated
  on the real thing. §10 exists so this cannot repeat.
- Logic is split across three files with duplicated validation
  (`validate_limits` exists in both the library and the executor), stale
  docstrings, and no static typing across the GUI/executor contract.
- There is no process cancellation, no visible error surface for several
  failures, and settings save silently on every keystroke.

The rewrite replaces the GUI and core logic with Rust while preserving the
isolation behavior that is the product's actual promise.

## 2. Goals

1. A modern, native-feeling Linux desktop application in Rust: fast startup,
   GPU-rendered, flat black design system, no glow, fixed 240px sidebar,
   English UI.
2. Full behavioral parity with the current feature set (§4), including
   reading the existing `library.json` and existing sandbox profiles without
   migration loss.
3. One shared core crate for model, validation, cover resolution, install
   detection, and the executor contract, used by both the GUI and the CLI.
4. Internal QA gates (§10) that catch basic defects before the owner ever
   sees a build. The owner reviews this spec, product decisions, and the
   final product — never acts as code reviewer or tester for basic defects.
5. A packaging story decided up front (§11), not bolted on at the end.

## 3. Non-goals

- No change to the isolation model: cgroup v2 scope + bubblewrap namespaces,
  network off and real home invisible by default, per-game Wine prefix.
  This is defense in depth, not a VM; the spec does not promise VM strength.
- No Windows/macOS port in the MVP. Linux only (Ubuntu first, Wayland + X11).
- No new product features in the MVP beyond the parity list and the explicit
  fixes in §4.3. Renaming games, deleting grouping profiles, multiple
  simultaneous runs, per-game args/env, Proton version picker in the GUI,
  library export/backup, i18n, update checks, and seccomp are out (§8.3).
- No compatibility work aimed at any specific third-party installer. The
  product runs legitimate user-provided executables in isolation; installer
  quirks are handled only as generic behavior proven with legitimate
  installers.

## 4. Product scope and parity

### 4.1 Screens (exactly these; no duplicate navigation)

- **Library** (nav): grouping-profile selector row (cards + New Profile),
  category chips (All/Games/Tools/Apps/Others), search, sort
  (Recently Played / Title A–Z / Status), grid/list toggle, cover grid,
  right panel with active-profile summary and Recent Activity (top 3 by
  last run). Empty states: empty library and no-search-matches are distinct.
- **Detail** (not a nav entry; opened from a game): contained cover,
  title, status chip, metadata grid (source, isolated profile, executable,
  last run), one primary action by state (Install while setup pending,
  Play when playable), Detect executable, Change cover, Remove separated
  as destructive, per-game Sandbox panel (grouping profile, category,
  network, write-to-game-folder, CPU/RAM limits), execution log.
- **Settings** (nav): defaults for newly added games only (network, CPU,
  RAM), with copy that says so.
- **Dialogs**: New Profile, Manage Profile, Add game/setup (file picker,
  `.exe` filter, drag-and-drop of files as an addition if the stack gate
  in §9 passes), Change cover, executable chooser (0/1/N detection results),
  Remove confirmation with Cancel as default.

### 4.2 Parity requirements (changing these is a regression)

- Isolation contract: `systemd-run --user --scope` with `CPUQuota`,
  `MemoryMax`, `MemorySwapMax=0`, `TasksMax`; bubblewrap with user/pid/
  ipc/uts/cgroup namespaces, `--cap-drop ALL`, read-only system dirs,
  real home never mounted, `--unshare-net` unless network is explicitly on,
  cleared environment with a fixed allowlist.
- GUI exposure surface, no more and no less: Wayland socket, X11 socket +
  the single Xauthority cookie file, `/dev/dri` + NVIDIA nodes + read-only
  `/sys`, PipeWire/Pulse sockets, joystick devices only (never keyboard/
  mouse evdev), no session D-Bus.
- Proton layout: game folder bind-mounted read-only at
  `/work/steamapps/common/game`; `STEAM_COMPAT_DATA_PATH`,
  `STEAM_COMPAT_CLIENT_INSTALL_PATH`, `STEAM_COMPAT_INSTALL_PATH`,
  `STEAM_COMPAT_LIBRARY_PATHS`, `STEAM_COMPAT_APP_ID=0`, `WINEPREFIX`
  inside the per-game profile; `PROTON_USE_WOW64=1`; Proton mounted
  read-only at `/proton`; discovery from Steam `compatibilitytools.d`
  plus explicit `--proton-dir` / `$SANDBOX_PROTON_DIR` (invalid explicit
  value is an error, never a silent fallback).
- Optional `host-libs/i386` support with `LD_LIBRARY_PATH` for 32-bit
  installers on hosts without i386 libraries.
- Data compatibility: existing `library.json` schema (root `entries`,
  `profiles`, `active_profile`, `settings`; 16 entry fields + optional
  `cover`), atomic write with `0600`, corrupt file quarantined as
  `library.json.corrupt-<timestamp>` instead of overwritten, backfill of
  fields added after first release.
- Two profile concepts kept distinct and named clearly in UI copy:
  grouping profile (organization/filter) vs isolated per-game profile
  (directory + Wine prefix). Seeded groupings Default/Gaming/Work/Research,
  categories, defaults network off / CPU 400% / RAM 8G.
- Add flow: `.exe` only, duplicate source rejected, name/kind derived from
  the file (setup vs game), defaults copied into the entry.
- Install flow: read-only bind of the source folder, pre-install executable
  snapshot, post-install diff detection with the existing filter list
  (setup/install/uninstaller/redist/crash-handler/updater/…) and scoring
  (name-token match, Program Files path, size), 0 = message, 1 = auto-save,
  N = chooser dialog.
- Play semantics: installed executable runs from inside the profile with no
  extra bind; direct game binds its folder read-only or read-write per the
  per-game toggle; setup-pending is not playable.
- Per-game controls with the same accepted values: network, CPU
  (`^[1-9][0-9]{0,3}%$`, ≤6400), RAM (`^[1-9][0-9]*(\.[0-9]+)?[KMGT]$`),
  grouping, category, write toggle.
- Covers, in order: manually chosen, `covers/<id>.*`, art next to the
  executable (`cover/poster/boxart/folder/artwork/banner`), cached Steam
  capsule (exact normalized-title match only — a wrong edition is worse
  than no cover), embedded PE icon extracted by parsing, never executing,
  gear placeholder. Weekly retry marker for automatic lookup.
- Playtime, last run, status (Installed / Setup pending / Ready), search,
  filter, sort, grid/list, Recent Activity.
- Remove deletes the isolated profile through the executor first and only
  then the library entry and cached covers; removal is blocked while the
  profile's scope is running; confirmation defaults to Cancel.
- CLI surface: `run`, `shell`, `list`, `rm`, `doctor`, all current flags,
  defaults with/without Proton, bind/env denylists, profile-name regex,
  exit codes, `--print-cmd`, network-on warning.
- Streaming execution log showing the command and the exit code; one
  sandbox process at a time in the MVP.
- The 27 existing test cases (17 library + 10 sandbox) re-expressed as the
  regression suite; cases are the contract, the harness is not.

### 4.3 Deliberate fixes (not parity; conscious changes)

- **Stop button**: cancel a running install/play by stopping its scope.
  Absence of cancellation today is a gap, not a feature.
- **Visible errors**: invalid CPU/RAM shows inline validation instead of
  silent ignore; add/duplicate errors appear where the user is, not only
  in a hidden log; corrupt-library quarantine is announced in the UI.
- **Honest status widgets**: no decorative "Sandbox Ready" card and no
  "Sandbox Service: Ready" based on a file existing. Either real doctor
  state or nothing.
- **Copy that matches behavior**: grouping profiles do not have their own
  sandbox defaults today; either implement per-grouping defaults or fix
  the dialog text. Decision in §11.
- **Hardening without breaking valid data**: validate `entry.id` and
  `entry.profile` on load; close the secondary Proton env vars that
  `--env` can currently override; cap cover downloads; bound PE icon
  parsing memory; `--print-cmd`/`doctor` must not create profile dirs.
- **Cover lookup privacy**: automatic Steam lookup sends the game name
  from the host even for network-isolated games, currently without opt-in.
  Keep, gate behind a setting, or make manual — decision in §11.
- **Detection bookkeeping**: update the snapshot after detection, allow
  manual executable browse and clearing `installed_exe`, do not mark
  last-run before a command that fails validation.

### 4.4 Design system

- Background `#121212`/near-black flat surfaces, gray hierarchy, one accent
  (white primary button, black text), destructive red reserved for Remove.
  No gradients, no glow, no drop-shadow decoration.
- Sidebar fixed at 240px on every screen; it never resizes between pages.
- Cover cards with fixed aspect ratio; icons contained, never stretched;
  no lateral scroll anywhere; log wraps.
- English UI strings throughout. Real icon set (no unicode-glyph icons).
- Keyboard: full navigation of grid, dialogs, and primary actions;
  visible focus. Screen-reader behavior is a stack gate (§9), not a hope.

## 5. Architecture

### 5.1 Workspace layout (proposed)

```
vaultplay/
  Cargo.toml            # workspace
  crates/
    vaultplay-core/     # model, library.json, validation, covers, PE icon,
                        # detection, executor command building (no UI)
    vaultplay-exec/     # executor: systemd scope + bubblewrap + Proton
                        # (port target, see §5.2)
    vaultplay-cli/      # `sandbox` CLI on top of core + exec
    vaultplay-ui/       # desktop app (stack per §9)
  tests/                # integration + isolation suites
  docs/
```

Rules: `vaultplay-core` has no UI and no process-spawning policy; the UI
never builds shell strings; the executor contract is typed values in,
typed result out.

### 5.2 Executor boundary: strangler, in this order

1. **UI + core in Rust first**, calling the existing Python `sandbox`
   executor through its current CLI contract (argv, exit codes, streamed
   stdout/stderr). The contract is frozen and covered by integration tests
   with a fake executor.
2. **Port the executor to Rust second** (`vaultplay-exec` + `vaultplay-cli`),
   only behind isolation parity tests: every current `test_sandbox.py`
   case plus denylist/limit/rm-while-running cases must pass against the
   Rust executor on a real machine before it replaces the Python one.
3. The Python implementation is deleted only after the Rust build passes
   §10 gates on the owner's machine with the owner's real library.

Rationale: the executor is the security-critical part and currently works;
rewriting UI and isolation in one step makes regressions unattributable.

### 5.3 Data model and migration

- Read the existing `library.json` as-is; unknown root keys are preserved
  on save (today they are dropped — fix), unknown entry/profile keys are
  preserved (today's behavior, keep).
- Writes stay atomic: temp file in the same directory, fsync, `0600`,
  rename, plus directory fsync (missing today).
- Corrupt or schema-invalid file: quarantine copy, start from defaults,
  surface a visible notice with the quarantine path.
- Profiles on disk (`~/.local/share/sandbox-manager/profiles/<name>/`,
  covers, host-libs) are reused in place. No data moves in the MVP.
- `SANDBOX_MANAGER_HOME` override keeps working for tests.

### 5.4 Processes and logs

- Async process management (tokio or stack-native equivalent): spawn,
  stream merged stdout/stderr line batches to the log view, report exit
  code, support Stop (scope stop, then kill fallback with timeout).
- Log view: capped ring buffer (proposed 20k lines), batch UI updates
  (no per-line relayout), autoscroll with pause-on-scroll-up, selection
  and copy, search. ANSI color handling decided in the §9 spike.
- Cover fetching and thumbnail decoding off the UI thread; decode cache
  keyed by path+mtime; grid renders only visible rows.

### 5.5 Security requirements

- No shell anywhere in command construction: argv arrays only, no string
  interpolation of user paths.
- Bind destinations cannot shadow protected paths (current denylist is
  the floor); bind sources resolved through symlinks; read-write only
  when explicit.
- `--env` denylist covers home, PATH, loader vars, Xauthority, runtime
  dir, and all Proton/Steam compat vars the executor sets.
- Profile names validated on every path construction, including values
  loaded from `library.json`.
- Network off and real home invisible remain defaults that require an
  explicit per-game opt-in; turning network on asks for confirmation.
- Cover/PE parsing treats files as hostile: size caps before allocation,
  no execution, decode failures degrade to placeholder.

## 6. Non-functional requirements (measurable)

Measured on the owner's machine, release build, recorded per milestone:

| Metric | Target |
|---|---|
| Cold startup to interactive Library | ≤ 1.0 s |
| Idle memory (Library open, 100 entries) | ≤ 150 MiB RSS |
| Idle CPU | ~0% (no repaint loop; event-driven) |
| Grid scroll, 500 entries with covers | 60 fps, only visible rows built |
| Log streaming | 5k lines/s sustained without UI jank; cap enforced |
| Search/filter keystroke | results within one frame at 500 entries |
| Sessions | Wayland and X11 both verified per milestone |
| Binary | single-digit-to-low-tens MiB before packaging; exact budget set after stack spike |

These are targets to verify, not claims. Any miss is reported with the
measurement, not rounded away.

## 7. Testing strategy

- **Unit** (`vaultplay-core`): model, validation, detection scoring, cover
  order, PE parser on fixture files, command building. The 17 library
  cases port first.
- **Integration with fake executor**: install/play/remove flows, 0/1/N
  detection, exit-code handling, Stop, log streaming and cap.
- **Isolation integration** (real machine, throwaway profile, temp
  `SANDBOX_MANAGER_HOME`): the 10 sandbox cases plus denylists, invalid
  limits, rm-while-running, network off/on, cgroup values read back from
  systemd. Never against the owner's real profiles.
- **Visual validation**: §10. Screenshots of the owner's real library at
  every milestone; demo/seeded data may be used for development but is
  never presented as proof.
- **Diff discipline**: full diff reviewed before any push; test
  expectations traced to the code path they exercise.

## 8. Milestones

Each milestone ends at an owner review gate. Work does not proceed past a
gate on assumption; the owner approves, redirects, or stops.

1. **M0 — Stack spike.** Throwaway prototype in the recommended stack
   proving the three gates in §9.2 (external file drop, log streaming,
   cover grid + keyboard). Acceptance: recorded pass/fail per gate on
   Wayland and X11; if a gate fails, fall back per §9.3 without
   redesigning this spec.
2. **M1 — Core crate.** Model, `library.json` compatibility, validation,
   covers, detection, command building; 17 library cases green.
   Acceptance: reads the owner's real `library.json` read-only and
   round-trips it byte-stable in meaning.
3. **M2 — UI shell + Library.** Design system, sidebar, Library screen,
   search/filter/sort/grid-list, right panel, empty states.
   Acceptance: §10 visual gates with the real library.
4. **M3 — Detail + Settings + dialogs.** Install/play/detect/remove via
   the existing Python executor, log streaming, Stop, per-game settings
   with visible validation. Acceptance: full flow walkthrough (§10) with
   a legitimate test installer and a direct game.
5. **M4 — Executor port.** Rust executor + CLI behind isolation parity
   tests. Acceptance: §7 isolation suite green on the owner's machine;
   Python executor still present until this gate passes.
6. **M5 — Packaging + cutover.** Decided package format (§11), README
   with real-library screenshot, Python implementation removed, release
   notes. Acceptance: clean install on the owner's machine, real library
   intact, HEAD and repo visibility verified at the destination.

### 8.3 Not in the MVP

Rename game; delete grouping profile; simultaneous runs or queue;
per-game args/env; Proton version picker; library export/backup; i18n;
update checks; controller configuration; seccomp; non-Linux platforms;
per-grouping sandbox defaults unless §11 decides otherwise.

## 9. UI stack decision

Researched 2026-12-31 against official sources. Versions below are the
latest stable releases confirmed that day; no third-party benchmarks are
used, and no performance number is claimed without a source.

### 9.1 Candidates

| Stack | Version (2026-12-31) | Fit for VaultPlay | Main risk |
|---|---|---|---|
| **Slint** | 1.19.1, 2026-11-24 ([changelog](https://github.com/slint-ui/slint/blob/master/CHANGELOG.md)) | Declarative UI, total theme control, winit Wayland+X11, FemtoVG/OpenGL or wgpu renderers, virtualized `ListView` rows for the cover grid, AccessKit properties ([docs](https://docs.slint.dev/latest/docs/slint/guide/backends-and-renderers/backend_winit/)) | License attribution (below); file picker via external crate; external file drop must be proven |
| **Relm4 / GTK4** | Relm4 0.11.0, 2026-04-08 ([book](https://relm4.org/book/stable/print.html)) | Native GTK: `GtkGridView` virtualization, `GtkFileDialog`, cross-app drag-and-drop, AT-SPI/Orca accessibility ([GTK docs](https://docs.gtk.org/gtk4/class.GridView.html)) | Custom theme fights libadwaita (use GTK4 + own CSS); AppImage must bundle the GTK stack; distro GTK version becomes the floor |
| Iced | 0.14.0, 2025-12-07 ([release](https://github.com/iced-rs/iced/releases/tag/0.14.0)) | Elm architecture, wgpu renderer | Self-described experimental, no screen-reader integration upstream, no first-class virtualized grid; grid and log become custom widgets we maintain |
| egui/eframe | 0.38.1, 2026-12-14 ([changelog](https://github.com/emilk/egui/blob/main/CHANGELOG.md)) | Fastest to build, immediate mode suits log streaming | Visual ceiling is devtool-like; product polish, keyboard focus, and Linux accessibility are manual work; breaking changes between releases |
| GPUI | 0.3.0, 2026-12-09 ([repo](https://github.com/zed-industries/gpui)) | GPU rendering, virtualized lists, proven by Zed | Standalone repo is weeks old, pre-1.0 with breaking changes and no MSRV guarantee; components are third-party. Revisit in a few release cycles |
| Tauri (webview) | 2.13.1, 2026-12-12 ([changelog](https://tauri.app/release/tauri/all-versions/)) | Mature, official `.deb`/AppImage bundling, web grid/log | Not native UI; WebKitGTK system dependency; IPC boundary |
| Dioxus (webview) | 0.7 line ([release](https://dioxuslabs.com/blog/release-070/)) | UI in Rust, no IPC, `dx bundle` packaging | Younger than Tauri, own CLI in the critical path, still a webview |

### 9.2 Recommendation

**Slint 1.19.x, FemtoVG renderer, winit backend (Wayland + X11)**,
conditional on the M0 spike passing three gates:

1. Dropping executable/folder files from the system file manager onto the
   library works on Wayland and X11 without unstable features.
2. Streaming log with line cap, batched updates, selection/copy, and
   autoscroll does not stall the UI at §6 rates.
3. Cover grid at 500 entries with off-thread thumbnail decode and full
   keyboard navigation.

**License, stated plainly** ([pricing](https://www.slint.dev/pricing),
[royalty-free terms](https://www.slint.dev/legal/royalty-free/)): Slint is
tri-licensed. The free royalty-free tier allows proprietary and commercial
desktop apps with no royalties, in exchange for mandatory attribution (an
`AboutSlint` widget on an About screen, or a badge on a public download
page); it does not cover embedded use. GPLv3 is free if the app is open
source. A paid commercial license removes attribution and covers
embedded. For VaultPlay as a desktop app, royalty-free suffices **if the
owner accepts the attribution**. That acceptance is a §11 decision, made
before M1, and rechecked against the live pricing page at decision time.

### 9.3 Alternative

**Relm4 on GTK4 (libadwaita minimal or absent, own CSS)** if the owner
prefers true native GTK, if Slint attribution is unacceptable, or if an
M0 gate fails. It is the lowest functional risk on Linux — virtualized
grid, native dialogs, external drag-and-drop, and Orca support come from
the platform — at the cost of visual freedom and harder AppImage
packaging. Requirements in this spec do not change with the stack.

Tauri is the fallback only if webview becomes acceptable; it is not
recommended while native UI is the requirement.

## 10. Internal QA — mandatory before anything reaches the owner

The owner is not the code reviewer or tester. Basic defects are found
internally, before delivery, by these objective gates. A delivery that
skips a gate is not a delivery; it is reported as not run, with the reason.

1. **Spec and decision review is the owner's only review burden**, plus
   the final product. Everything below is internal.
2. **Full diff review** before any push: every hunk serves the stated
   change; generated files, deletions, and unrelated work are called out;
   test expectations are traced to the real code path.
3. **Automated tests green**: unit, fake-executor integration, and — for
   executor changes — the isolation suite on a real machine with a
   throwaway profile. Results reported as counts, not adjectives.
4. **Walkthrough of every screen and flow** in the real runtime: Library
   (search, filter, sort, grid/list, profile switching), Detail (install,
   play, detect 0/1/N, change cover, remove, Stop, invalid limits),
   Settings, every dialog, empty states, error states (duplicate add,
   corrupt library, missing executor, failed install).
5. **Screenshots from the owner's real library** on the owner's machine
   for every visual delivery. Demo or seeded data is development-only
   and is never presented as proof; if a screenshot is not the real
   library, it is labeled demo in the same message.
6. **Installed state verified at the destination**: the build running on
   the owner's machine is the build being reported (hash/version), the
   running process was started after installation (no stale process
   presenting old UI as new), repo HEAD and visibility confirmed on
   GitHub, README screenshot matches the shipped UI.
7. **Layout invariants checked, not eyeballed once**: sidebar 240px on
   every screen, no lateral scroll, no stretched covers, no dead buttons,
   no duplicate navigation, no decorative status.
8. **Report format**: what ran, what did not run, and caveats, every
   time. A known fixable problem is fixed before delivery, not listed
   as an acceptable caveat.

### 10.1 Quality audit incorporation

An independent read-only audit of the current implementation
(`docs/quality-audit-2026-12-31.md`) was commissioned alongside this spec.
Its findings become requirements here: each confirmed finding is either
fixed in the milestone that touches that surface or explicitly listed as
a non-goal with owner approval at the M0 gate. If the audit file is not
present when this spec is reviewed, this section is the incorporation
point and the audit is merged before M1 starts.

## 11. Decisions for the owner

Each decision needs an explicit answer at spec review; recommendations
are marked.

1. **Stack**: Slint (recommended, §9.2, attribution required) vs
   Relm4/GTK4 (§9.3) vs Tauri webview. Includes: is `AboutSlint`
   attribution acceptable, and will VaultPlay be open source (which
   changes the Slint license path)?
2. **Executor port scope**: strangler order in §5.2 (recommended) vs
   porting everything at once vs keeping the Python executor permanently.
3. **Packaging**: `.deb` with system dependencies, AppImage, Flatpak, or
   source/install-script only for now (recommended: decide at M5, but
   the stack choice in decision 1 constrains it — GTK makes AppImage
   harder, Slint's official Linux packaging guide is Flatpak).
4. **Accessibility bar**: is Orca/screen-reader support a testable
   requirement (favors GTK) or best-effort (Slint AccessKit, verified in
   M0)? (Recommended: keyboard-complete as requirement, screen reader
   verified in spike and reported honestly.)
5. **Drag-and-drop scope**: external file drop into the library
   (recommended, and an M0 gate) vs picker-only.
6. **Cover lookup privacy**: keep automatic Steam lookup, opt-in setting
   (recommended), or manual only.
7. **Grouping-profile defaults**: implement real per-grouping defaults or
   fix the copy to match global defaults (recommended: fix copy in MVP,
   feature later if wanted).
8. **System floor**: minimum Ubuntu version, Wayland+X11 both required
   (recommended), GPU fallback to software rendering acceptable?

## 12. Risks and rejected alternatives

- **Slint external drag-and-drop** may fail the M0 gate on Wayland; the
  fallback is Relm4/GTK4, decided at M0, not after M2.
- **License drift**: Slint terms are a vendor's, not a foundation's;
  recheck at decision time and record the accepted tier in the repo.
- **Executor port regression** is the highest-severity risk; it is
  contained by the strangler order and isolation parity tests, and the
  Python executor stays until M4 passes.
- **Scope creep into features** (§8.3) is how the current UI accumulated
  duplicate screens; milestone gates exist to refuse it.
- Rejected: Iced (accessibility + virtualization gaps, slow cadence),
  egui as final UI (polish ceiling; fine for prototypes), GPUI today
  (pre-1.0, weeks-old standalone repo), Dioxus over Tauri if webview
  (younger, CLI coupling), big-bang rewrite of UI+executor together
  (unattributable regressions), keeping Python and only restyling
  (does not address the owner's direction or the typing/contract debt).
