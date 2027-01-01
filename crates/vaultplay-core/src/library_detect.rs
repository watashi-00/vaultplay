//! Split from the former single-file core; see `lib.rs`.

use super::{
    effective_network_mode, fold, graphics_compatibility_env, has_mz_magic, is_pe_file,
    is_physical_input_token, now_secs, stem_tokens, valid_id, validate_command_args,
    validate_graphics_compatibility, validate_limits, validate_source_path, BTreeMap, Bind,
    Candidate, Component, DetectionReport, Entry, Error, Library, Ordering, Path, PathBuf, Result,
    RunRequest, SnapshotReport, Value, DEFAULT_PIDS, DEFAULT_WINDOW_RESOLUTION, GAME_BIND_DST,
    INPUT_AUTO_CONTROLLERS, MAX_INSTANCES, NETWORK_OFF, SNAPSHOT_CAP, SNAPSHOT_DIR_CAP,
    TMP_COUNTER, UNIX_EPOCH, WINDOW_DEFAULT, WINDOW_VIRTUAL_DESKTOP,
};

impl Library {
    /// Map of profile-relative `.exe` path -> `[size, mtime_nanos]`
    /// under the prefix `drive_c` and the profile `work` dir.
    /// Compatibility wrapper: prefer [`Library::snapshot_exes_report`],
    /// which signals when the scan was truncated. (Snapshots written
    /// by older versions stored mtime in seconds; detection compares
    /// those leniently.)
    pub fn snapshot_exes(&self, entry: &Entry) -> BTreeMap<String, [u64; 2]> {
        self.snapshot_exes_report(entry).exes
    }

    /// Snapshot scan with truncation signalling. Symlinks are not
    /// followed, Wine's own `windows/system32` / `syswow64` / `winsxs`
    /// trees are pruned whole (their tools must never be promoted to
    /// "the game" when the snapshot predates prefix creation), and
    /// only non-empty files with a real PE signature are recorded.
    pub fn snapshot_exes_report(&self, entry: &Entry) -> SnapshotReport {
        let prof = self.profile_dir(entry);
        let roots = [
            prof.join("home/proton-compat/pfx/drive_c"),
            prof.join("work"),
        ];
        let mut report = SnapshotReport::default();
        let mut stack: Vec<PathBuf> = roots.into_iter().collect();
        let mut visited_dirs = 0usize;
        while let Some(dir) = stack.pop() {
            if report.exes.len() >= SNAPSHOT_CAP || visited_dirs > SNAPSHOT_DIR_CAP {
                report.truncated = true;
                break;
            }
            visited_dirs += 1;
            let read = match std::fs::read_dir(&dir) {
                Ok(read) => read,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(_) => {
                    report.truncated = true;
                    continue;
                }
            };
            for item in read {
                if report.exes.len() >= SNAPSHOT_CAP {
                    report.truncated = true;
                    break;
                }
                let item = match item {
                    Ok(item) => item,
                    Err(_) => {
                        report.truncated = true;
                        continue;
                    }
                };
                let file_type = match item.file_type() {
                    Ok(t) => t,
                    Err(_) => continue,
                };
                if file_type.is_symlink() {
                    continue;
                }
                let path = item.path();
                if file_type.is_dir() {
                    if is_wine_system_dir(&prof, &path) {
                        continue;
                    }
                    stack.push(path);
                } else if file_type.is_file()
                    && path
                        .extension()
                        .map(|e| e.to_string_lossy().eq_ignore_ascii_case("exe"))
                        .unwrap_or(false)
                {
                    let meta = match item.metadata() {
                        Ok(m) => m,
                        Err(_) => continue,
                    };
                    if meta.len() == 0 || !is_pe_file(&path, meta.len()) {
                        continue;
                    }
                    // Nanosecond mtime: a same-size swap within the
                    // same second must still register as changed.
                    let mtime_nanos = meta
                        .modified()
                        .ok()
                        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                        .map(|d| d.as_nanos().min(u64::MAX as u128) as u64)
                        .unwrap_or(0);
                    if let Ok(rel) = path.strip_prefix(&prof) {
                        let rel = rel
                            .components()
                            .filter_map(|c| match c {
                                Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
                                _ => None,
                            })
                            .collect::<Vec<_>>()
                            .join("/");
                        report.exes.insert(rel, [meta.len(), mtime_nanos]);
                    }
                }
            }
        }
        report
    }

    /// Ranked game-executable candidates created/changed since the
    /// entry's snapshot. Compatibility wrapper: prefer
    /// [`Library::detect_installed_report`], which signals truncation.
    pub fn detect_installed(&self, entry: &Entry) -> Vec<Candidate> {
        self.detect_installed_report(entry).candidates
    }

    /// Ranked candidates with scan-truncation signalling. Helpers,
    /// launchers, updaters/patchers, redistributables, crash handlers
    /// and Wine's own tools are excluded by exact stem/token (plus
    /// known prefixes), so `Patchwork.exe` survives and
    /// `UE4PrereqSetup_x64.exe` never becomes a game.
    pub fn detect_installed_report(&self, entry: &Entry) -> DetectionReport {
        const EXCLUDED_TOKENS: &[&str] = &[
            "setup",
            "install",
            "installer",
            "launcher",
            "update",
            "updater",
            "patch",
            "patcher",
            "redist",
            "redistributable",
            "prereq",
            "prerequisite",
            "prerequisites",
            "vcredist",
            "dxsetup",
            "dxwebsetup",
            "directx",
            "dotnetfx",
            "dotnet",
            "windowsdesktop",
            "aspnetcore",
            "xnafx",
            "oalinst",
            "physx",
            "crashhandler",
            "unitycrashhandler",
            "crashpad",
            "crashreportclient",
            "bugreport",
            "wineboot",
            "winecfg",
            "regedit",
            "notepad",
            "explorer",
            "iexplore",
            "helper",
            "easyanticheat",
            "battleye",
        ];
        const EXCLUDED_PREFIXES: &[&str] = &[
            "unins",
            "vcredist",
            "dotnetfx",
            "ue4prereq",
            "ue5prereq",
            "unitycrashhandler",
            "crashhandler",
            "crashpad",
        ];
        const EXCLUDED_FOLDERS: &[&str] = &[
            "redist",
            "prerequisites",
            "prereq",
            "_commonredist",
            "commonredist",
        ];
        let name_tokens: Vec<String> = stem_tokens(&entry.name)
            .into_iter()
            .filter(|t| t.len() > 2)
            .collect();
        let snapshot = self.snapshot_exes_report(entry);
        let mut scored: Vec<((u8, u8, u64), Candidate)> = Vec::new();
        for (rel, meta) in snapshot.exes {
            if snapshot_entry_unchanged(entry.exe_snapshot.get(&rel), &meta) {
                continue;
            }
            let rel_path = Path::new(&rel);
            let stem = rel_path
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            let tokens = stem_tokens(&stem);
            if tokens.iter().any(|t| {
                EXCLUDED_TOKENS.contains(&t.as_str())
                    || EXCLUDED_PREFIXES.iter().any(|p| t.starts_with(p))
            }) {
                continue;
            }
            let folder_excluded = rel_path
                .parent()
                .map(|parent| {
                    parent.components().any(|c| match c {
                        Component::Normal(s) => {
                            EXCLUDED_FOLDERS.contains(&fold(&s.to_string_lossy()).as_str())
                        }
                        _ => false,
                    })
                })
                .unwrap_or(false);
            if folder_excluded {
                continue;
            }
            // Name-token match against stem tokens or folder tokens.
            let mut path_tokens = tokens.clone();
            for component in rel_path.components() {
                if let Component::Normal(s) = component {
                    path_tokens.extend(stem_tokens(&s.to_string_lossy()));
                }
            }
            let name_match = name_tokens
                .iter()
                .any(|t| path_tokens.iter().any(|p| p == t));
            let program_files = rel_path.components().any(|c| match c {
                Component::Normal(s) => {
                    let f = fold(&s.to_string_lossy());
                    f == "program files" || f == "program files (x86)"
                }
                _ => false,
            });
            let score = (name_match as u8, program_files as u8, meta[0]);
            scored.push((
                score,
                Candidate {
                    host_path: self.profile_dir(entry).join(&rel),
                    rel,
                    size: meta[0],
                },
            ));
        }
        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.rel.cmp(&b.1.rel)));
        DetectionReport {
            candidates: scored.into_iter().map(|(_, c)| c).collect(),
            truncated: snapshot.truncated,
        }
    }

    pub fn update_snapshot(&mut self, id: &str) -> Result<()> {
        let entry = self
            .get(id)
            .cloned()
            .ok_or_else(|| Error::msg(format!("unknown entry '{id}'")))?;
        let snapshot = self.snapshot_exes(&entry);
        let id = id.to_string();
        self.transact(|lib| {
            if let Some(entry) = lib.entries.iter_mut().find(|e| e.id == id) {
                entry.exe_snapshot = snapshot;
            }
            Ok(())
        })
    }

    /// Set or clear the installed executable. A set path must be a real
    /// (non-symlink) `.exe` file inside the entry's isolated profile.
    pub fn set_installed_exe(&mut self, id: &str, path: Option<PathBuf>) -> Result<()> {
        self.set_installed_exe_with_name(id, path, None)
    }

    /// Set the installed executable and, atomically with it, a display
    /// name derived from that executable. Entry id/profile identity is
    /// unchanged, so the isolated profile directory never moves.
    pub fn set_installed_exe_with_name(
        &mut self,
        id: &str,
        path: Option<PathBuf>,
        display_name: Option<&str>,
    ) -> Result<()> {
        let display_name = match display_name {
            Some(name) => {
                let name = name.trim();
                if name.is_empty() || name.chars().any(|c| c.is_control()) {
                    return Err(Error::msg("game name is empty or invalid"));
                }
                Some(name.to_string())
            }
            None => None,
        };
        let entry = self
            .get(id)
            .cloned()
            .ok_or_else(|| Error::msg(format!("unknown entry '{id}'")))?;
        let value = match path {
            None => None,
            Some(path) => {
                let meta = std::fs::symlink_metadata(&path)
                    .map_err(|_| Error::msg(format!("file does not exist: {}", path.display())))?;
                if meta.file_type().is_symlink() || !meta.is_file() {
                    return Err(Error::msg(format!(
                        "installed executable must be a real file, not a symlink: {}",
                        path.display()
                    )));
                }
                if !path
                    .extension()
                    .map(|e| e.to_string_lossy().eq_ignore_ascii_case("exe"))
                    .unwrap_or(false)
                {
                    return Err(Error::msg(format!(
                        "expected a .exe file: {}",
                        path.display()
                    )));
                }
                if meta.len() == 0 || !has_mz_magic(&path) {
                    return Err(Error::msg(format!(
                        "not a Windows executable (empty or missing MZ header): {}",
                        path.display()
                    )));
                }
                let canonical = path.canonicalize()?;
                let prof = self
                    .profile_dir(&entry)
                    .canonicalize()
                    .map_err(|_| Error::msg("isolated profile directory does not exist yet"))?;
                let rel = canonical
                    .strip_prefix(&prof)
                    .map_err(|_| Error::msg(format!("path outside profile: {}", path.display())))?;
                // Must live under home/ or work/ so host_to_sandbox can
                // map it; a file at the profile root is not playable.
                match rel.components().next() {
                    Some(Component::Normal(first))
                        if (first.to_str() == Some("home") || first.to_str() == Some("work"))
                            && rel.components().count() > 1 => {}
                    _ => {
                        return Err(Error::msg(format!(
                        "installed executable must be inside the profile home/ or work/ folder: {}",
                        path.display()
                    )))
                    }
                }
                Some(canonical.to_string_lossy().into_owned())
            }
        };
        let id = id.to_string();
        self.transact(|lib| {
            if let Some(entry) = lib.entries.iter_mut().find(|e| e.id == id) {
                entry.installed_exe = value;
                if let Some(name) = display_name {
                    entry.name = name;
                }
            }
            Ok(())
        })
    }

    /// The single canonical installed-executable check, used by
    /// status, playable and play: a real (non-symlink), non-empty
    /// `.exe` with an MZ header, canonically contained under the
    /// entry profile's `home/` or `work/` (so it is mappable into the
    /// sandbox). Returns the canonical host path.
    pub fn valid_installed(&self, entry: &Entry) -> Option<PathBuf> {
        let installed = entry.installed_exe.as_deref()?;
        let path = Path::new(installed);
        if validate_source_path(installed).is_err() {
            return None;
        }
        let meta = std::fs::symlink_metadata(path).ok()?;
        if meta.file_type().is_symlink() || !meta.is_file() || meta.len() == 0 {
            return None;
        }
        if !has_mz_magic(path) {
            return None;
        }
        let canonical = path.canonicalize().ok()?;
        let prof = self.profile_dir(entry).canonicalize().ok()?;
        let rel = canonical.strip_prefix(&prof).ok()?;
        match rel.components().next() {
            Some(Component::Normal(first))
                if (first.to_str() == Some("home") || first.to_str() == Some("work"))
                    && rel.components().count() > 1 =>
            {
                Some(canonical)
            }
            _ => None,
        }
    }

    /// True when the direct source executable exists as a real,
    /// non-empty `.exe` file (symlink to a real exe is followed, as
    /// at add time; the canonical folder is what gets bound).
    pub(crate) fn source_alive(entry: &Entry) -> bool {
        let source = Path::new(&entry.source_exe);
        validate_source_path(&entry.source_exe).is_ok()
            && std::fs::metadata(source)
                .map(|m| m.is_file() && m.len() > 0)
                .unwrap_or(false)
    }

    pub fn status(&self, entry: &Entry) -> &'static str {
        if self.valid_installed(entry).is_some() {
            "Installed"
        } else if entry.kind == "setup" {
            "Setup pending"
        } else if Library::source_alive(entry) {
            "Ready"
        } else {
            "Missing"
        }
    }

    /// A setup without a valid installed executable is never playable;
    /// there is no fallback to running the setup as the game. A direct
    /// game whose source is gone (or whose folder may not be bound:
    /// root/$HOME, or an unconfirmed generic folder) is not playable
    /// either, matching what `play_request` would do.
    pub fn playable(&self, entry: &Entry) -> bool {
        if self.valid_installed(entry).is_some() {
            return true;
        }
        if entry.kind != "game" || !Library::source_alive(entry) {
            return false;
        }
        let parent = match Path::new(&entry.source_exe)
            .parent()
            .and_then(|p| p.canonicalize().ok())
        {
            Some(parent) => parent,
            None => return false,
        };
        Library::check_bind_parent(entry, &parent).is_ok()
    }

    /// Executor input surface for one instance. A single instance
    /// is in-game split-screen and is never limited to one input:
    /// every controller stays available, plus any assigned
    /// keyboard/mouse evdev node. With multiple instances the auto
    /// token keeps the every-controller default and any other
    /// assignment is exact, so an instance never sees another
    /// player's pad.
    pub(crate) fn assigned_input_devices(entry: &Entry, instance: u32) -> (Vec<String>, bool) {
        let assigned = entry
            .instance_inputs
            .get(instance.saturating_sub(1) as usize)
            .cloned()
            .unwrap_or_default();
        if entry.instances <= 1 {
            return (
                assigned
                    .into_iter()
                    .filter(|t| is_physical_input_token(t))
                    .collect(),
                false,
            );
        }
        if assigned.iter().any(|t| t == INPUT_AUTO_CONTROLLERS) {
            return (Vec::new(), false);
        }
        (
            assigned
                .into_iter()
                .filter(|t| is_physical_input_token(t))
                .collect(),
            true,
        )
    }

    pub(crate) fn base_request(&self, entry: &Entry) -> Result<RunRequest> {
        if !valid_id(&entry.profile) {
            return Err(Error::msg(format!(
                "entry '{}' has an invalid profile name",
                entry.id
            )));
        }
        let (cpu, mem) = validate_limits(&entry.cpu, &entry.mem)?;
        let mode = effective_network_mode(entry);
        Ok(RunRequest {
            profile: entry.profile.clone(),
            cpu,
            mem,
            pids: DEFAULT_PIDS,
            net: mode != NETWORK_OFF,
            network_mode: mode.to_string(),
            proton: true,
            binds: Vec::new(),
            command: Vec::new(),
            cwd: None,
            input_devices: Self::assigned_input_devices(entry, 1).0,
            input_devices_explicit: Self::assigned_input_devices(entry, 1).1,
            extra_env: Vec::new(),
            window_mode: WINDOW_DEFAULT.to_string(),
            window_resolution: DEFAULT_WINDOW_RESOLUTION.to_string(),
            steam_bridge_app_id: None,
        })
    }

    pub(crate) fn source_bind_request(&self, entry: &Entry, writable: bool) -> Result<RunRequest> {
        validate_source_path(&entry.source_exe)
            .map_err(|reason| Error::msg(format!("entry '{}' source_exe {reason}", entry.id)))?;
        // Hard-block root/$HOME on the lexical parent too, so the
        // refusal is clear even when the file itself is gone.
        if let Some(parent) = Path::new(&entry.source_exe).parent() {
            if Library::hard_blocked_parent(parent) {
                return Err(Error::msg(format!(
                    "refusing to expose {} to the sandbox: the filesystem root and your home folder can never be bind-mounted. Move the executable into its own folder.",
                    parent.display()
                )));
            }
        }
        // Canonicalize so a symlinked source binds (and is checked
        // against) its real folder, never the symlink's folder.
        let source = Path::new(&entry.source_exe).canonicalize().map_err(|_| {
            Error::msg(format!(
                "source executable no longer exists: {}",
                entry.source_exe
            ))
        })?;
        if !source.is_file() || !has_mz_magic(&source) {
            return Err(Error::msg(format!(
                "source is not a Windows executable (missing MZ header): {}",
                entry.source_exe
            )));
        }
        let parent = source
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .ok_or_else(|| Error::msg("source executable has no parent folder"))?;
        // Revalidate the generic-parent guard at request time: legacy
        // entries and moved/changed sources get no free pass, and
        // root/$HOME are refused even if somehow confirmed.
        Library::check_bind_parent(entry, parent)?;
        let file_name = source
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .ok_or_else(|| Error::msg("source executable has no file name"))?;
        let mut request = self.base_request(entry)?;
        request.binds.push(Bind {
            src: parent.to_path_buf(),
            dst: GAME_BIND_DST.to_string(),
            writable,
        });
        request.command = vec![format!("{GAME_BIND_DST}/{file_name}")];
        request.cwd = Some(GAME_BIND_DST.to_string());
        Ok(request)
    }

    /// Limited Steam bridge, play only. Enabling it without a known
    /// app id is an explicit error, never a silent no-op: the user
    /// asked for Steamworks and must know it cannot be provided.
    pub(crate) fn apply_steam_bridge(entry: &Entry, request: &mut RunRequest) -> Result<()> {
        if !entry.steam_bridge {
            return Ok(());
        }
        let Some(app_id) = entry.steam_app_id.filter(|id| *id > 0) else {
            return Err(Error::msg(format!(
                "'{}' has the Steam bridge on but no Steam app id; re-import it from Steam or turn the bridge off",
                entry.name
            )));
        };
        request.steam_bridge_app_id = Some(app_id);
        Ok(())
    }

    pub(crate) fn apply_play_compatibility(entry: &Entry, request: &mut RunRequest) -> Result<()> {
        request.extra_env = graphics_compatibility_env(entry, true)?;
        let (_, window_mode, resolution, _, _) = validate_graphics_compatibility(
            &entry.graphics_renderer,
            &entry.window_mode,
            &entry.window_resolution,
            &entry.gpu_preference,
            entry.frame_rate_limit,
        )?;
        request.window_mode = window_mode.clone();
        request.window_resolution = resolution.clone();
        if window_mode == WINDOW_VIRTUAL_DESKTOP {
            // Wine's virtual desktop contains old fullscreen titles
            // in a real window instead of letting them seize/change
            // the host display mode. Pass the game as a Windows path:
            // some titles spawn helpers or inspect argv[0] and fail
            // when explorer hands them a Unix /work path, even though
            // the same path works in the direct game window.
            let mut command = vec![
                "explorer".to_string(),
                format!("/desktop=VaultPlay,{resolution}"),
            ];
            let mut game_command = std::mem::take(&mut request.command);
            if let Some(program) = game_command.first_mut() {
                if let Some(rest) = program.strip_prefix('/') {
                    *program = format!("Z:\\{}", rest.replace('/', "\\"));
                }
            }
            command.append(&mut game_command);
            request.command = command;
        }
        Ok(())
    }

    /// Run the setup with its folder bind-mounted read-only.
    pub fn install_request(&self, entry: &Entry) -> Result<RunRequest> {
        let mut request = self.source_bind_request(entry, false)?;
        // Installers run isolated even when the game has LAN/room on:
        // setup does not need localhost or broadcast discovery.
        request.net = false;
        request.network_mode = NETWORK_OFF.to_string();
        // Installers get no controller/keyboard evdev surface.
        request.input_devices = Vec::new();
        request.input_devices_explicit = true;
        request.extra_env = graphics_compatibility_env(entry, false)?;
        request
            .command
            .extend(validate_command_args(&entry.install_args)?);
        Ok(request)
    }

    /// Play: installed executable from inside the profile (no bind), or a
    /// direct game with its folder bound read-only/read-write. A pending
    /// setup is an error, never a fallback.
    pub fn play_request(&self, entry: &Entry) -> Result<RunRequest> {
        if let Some(installed) = self.valid_installed(entry) {
            let mut request = self.base_request(entry)?;
            // Bind the installed game root at Proton's expected game
            // drive. The profile home is already mounted, but Proton
            // validates STEAM_COMPAT_INSTALL_PATH=/work/steamapps/
            // common/game; without this bind it points at an empty
            // directory and can refuse or misidentify the game.
            let profile = self.profile_dir(entry);
            let mut game_root = installed
                .parent()
                .map(Path::to_path_buf)
                .ok_or_else(|| Error::msg("installed executable has no parent folder"))?;
            // Prefer Program Files/<Game> over a bin/ subfolder so
            // sibling data stays visible through the bind.
            let mut cursor = game_root.as_path();
            while let Some(parent) = cursor.parent() {
                if parent
                    .file_name()
                    .map(|n| {
                        let n = n.to_string_lossy();
                        n.eq_ignore_ascii_case("Program Files")
                            || n.eq_ignore_ascii_case("Program Files (x86)")
                    })
                    .unwrap_or(false)
                {
                    game_root = cursor.to_path_buf();
                    break;
                }
                if cursor == profile {
                    break;
                }
                cursor = parent;
            }
            let rel = installed
                .strip_prefix(&game_root)
                .map_err(|_| Error::msg("installed executable is outside its game folder"))?;
            let rel = rel
                .components()
                .filter_map(|c| match c {
                    Component::Normal(part) => Some(part.to_string_lossy().into_owned()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("/");
            request.binds.push(Bind {
                src: game_root,
                dst: GAME_BIND_DST.to_string(),
                writable: true,
            });
            request.cwd = Some(match rel.rsplit_once('/') {
                Some((dir, _)) => format!("{GAME_BIND_DST}/{dir}"),
                None => GAME_BIND_DST.to_string(),
            });
            request.command = vec![format!("{GAME_BIND_DST}/{rel}")];
            request
                .command
                .extend(validate_command_args(&entry.launch_args)?);
            Self::apply_steam_bridge(entry, &mut request)?;
            Self::apply_play_compatibility(entry, &mut request)?;
            return Ok(request);
        }
        if entry.kind == "setup" {
            return Err(Error::msg(format!(
                "'{}' is a setup that has not been installed yet",
                entry.name
            )));
        }
        let mut request = self.source_bind_request(entry, entry.write_game_dir)?;
        request
            .command
            .extend(validate_command_args(&entry.launch_args)?);
        Self::apply_play_compatibility(entry, &mut request)?;
        Ok(request)
    }

    /// Isolated profile name for instance `n` (1-based) of an entry.
    /// Instance 1 keeps the entry profile; extra instances get their
    /// own profile and Wine prefix so several copies of the same game
    /// can run at once without prefix locks or save collisions.
    pub fn instance_profile(entry: &Entry, instance: u32) -> Result<String> {
        if instance == 0 || instance > 16 {
            return Err(Error::msg(format!(
                "instance must be between 1 and 16, got {instance}"
            )));
        }
        if instance == 1 {
            return Ok(entry.profile.clone());
        }
        let profile = format!("{}-{instance}", entry.profile);
        if !valid_id(&profile) {
            return Err(Error::msg(format!(
                "instance profile name '{profile}' is not valid"
            )));
        }
        Ok(profile)
    }

    /// Play request for one instance of a game. The installed game
    /// folder is shared (bind-mounted) from instance 1's profile;
    /// every instance keeps its own prefix, saves and settings.
    pub fn play_request_instance(&self, entry: &Entry, instance: u32) -> Result<RunRequest> {
        if instance == 0 || instance > MAX_INSTANCES {
            return Err(Error::msg(format!(
                "instance must be between 1 and {MAX_INSTANCES}, got {instance}"
            )));
        }
        let mut request = self.play_request(entry)?;
        request.profile = Self::instance_profile(entry, instance)?;
        let (devices, explicit) = Self::assigned_input_devices(entry, instance);
        request.input_devices = devices;
        request.input_devices_explicit = explicit;
        Ok(request)
    }

    /// Map a host path inside the isolated profile to its sandbox path.
    /// Symlink escapes and paths outside the profile are rejected.
    pub fn host_to_sandbox(&self, entry: &Entry, host_path: &Path) -> Result<String> {
        let prof = self
            .profile_dir(entry)
            .canonicalize()
            .map_err(|_| Error::msg(format!("path outside profile: {}", host_path.display())))?;
        let target = host_path
            .canonicalize()
            .map_err(|_| Error::msg(format!("path outside profile: {}", host_path.display())))?;
        let rel = target
            .strip_prefix(&prof)
            .map_err(|_| Error::msg(format!("path outside profile: {}", host_path.display())))?;
        let parts: Vec<String> = rel
            .components()
            .filter_map(|c| match c {
                Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
                _ => None,
            })
            .collect();
        match parts.first().map(|s| s.as_str()) {
            Some("home") if parts.len() > 1 => {
                Ok(format!("/home/sandbox/{}", parts[1..].join("/")))
            }
            Some("work") if parts.len() > 1 => Ok(format!("/work/{}", parts[1..].join("/"))),
            _ => Err(Error::msg(format!(
                "path outside profile: {}",
                host_path.display()
            ))),
        }
    }

    /// Record a run start. Call only after the process actually spawned.
    pub fn mark_run_started(&mut self, id: &str) -> Result<()> {
        if self.get(id).is_none() {
            return Err(Error::msg(format!("unknown entry '{id}'")));
        }
        let id = id.to_string();
        self.transact(|lib| {
            if let Some(entry) = lib.entries.iter_mut().find(|e| e.id == id) {
                entry.last_run = Some(now_secs());
            }
            Ok(())
        })
    }

    pub fn add_play_seconds(&mut self, id: &str, secs: u64) -> Result<()> {
        if self.get(id).is_none() {
            return Err(Error::msg(format!("unknown entry '{id}'")));
        }
        let id = id.to_string();
        self.transact(|lib| {
            if let Some(entry) = lib.entries.iter_mut().find(|e| e.id == id) {
                entry.play_seconds = entry.play_seconds.saturating_add(secs);
            }
            Ok(())
        })
    }

    /// Record a run start and return an opaque session token for
    /// idempotent playtime accounting (see `add_play_seconds_once`).
    pub fn mark_run_started_session(&mut self, id: &str) -> Result<String> {
        self.mark_run_started(id)?;
        let n = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        Ok(format!("{}-{}-{n}", now_secs(), std::process::id()))
    }

    /// Add playtime at most once per session token: a repeated call
    /// with the same token (retried completion handler, double
    /// signal) is a no-op instead of double-counting.
    pub fn add_play_seconds_once(
        &mut self,
        id: &str,
        session_token: &str,
        secs: u64,
    ) -> Result<()> {
        if session_token.trim().is_empty() || session_token.len() > 128 {
            return Err(Error::msg("invalid play session token"));
        }
        let entry = self
            .get(id)
            .ok_or_else(|| Error::msg(format!("unknown entry '{id}'")))?;
        if entry
            .extra
            .get("play_session_token")
            .and_then(|v| v.as_str())
            == Some(session_token)
        {
            return Ok(());
        }
        let id = id.to_string();
        let token = session_token.to_string();
        self.transact(|lib| {
            if let Some(entry) = lib.entries.iter_mut().find(|e| e.id == id) {
                entry.play_seconds = entry.play_seconds.saturating_add(secs);
                entry
                    .extra
                    .insert("play_session_token".to_string(), Value::String(token));
            }
            Ok(())
        })
    }
}

pub(crate) fn installed_exe_valid(entry: &Entry) -> bool {
    match &entry.installed_exe {
        Some(path) => {
            validate_source_path(path).is_ok()
                && std::fs::symlink_metadata(path)
                    .map(|m| m.is_file() && !m.file_type().is_symlink() && m.len() > 0)
                    .unwrap_or(false)
                && has_mz_magic(Path::new(path))
        }
        None => false,
    }
}

/// `"Installed"`, `"Setup pending"`, `"Ready"` or `"Missing"`.
/// Library-free approximation: without the library base it cannot
/// verify profile containment, so prefer `Library::status`, which is
/// the canonical check used by playable/play.
pub fn entry_status(entry: &Entry) -> &'static str {
    if installed_exe_valid(entry) {
        "Installed"
    } else if entry.kind == "setup" {
        "Setup pending"
    } else if Library::source_alive(entry) {
        "Ready"
    } else {
        "Missing"
    }
}

/// True for `drive_c/windows/{system32,syswow64,winsxs}` inside the
/// profile (case-insensitive): Wine/Windows' own trees, pruned whole.
pub(crate) fn is_wine_system_dir(profile_dir: &Path, dir: &Path) -> bool {
    let rel = match dir.strip_prefix(profile_dir) {
        Ok(rel) => rel,
        Err(_) => return false,
    };
    let parts: Vec<String> = rel
        .components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(fold(&s.to_string_lossy())),
            _ => None,
        })
        .collect();
    // .../drive_c/windows/<system tree>
    parts.windows(3).any(|w| {
        w[0] == "drive_c"
            && w[1] == "windows"
            && matches!(w[2].as_str(), "system32" | "syswow64" | "winsxs")
    })
}

/// Snapshot equality across formats: current values are
/// `[size, mtime_nanos]`; legacy values are `[size, mtime_secs]`, which
/// compare against the seconds part of the new value.
pub(crate) fn snapshot_entry_unchanged(stored: Option<&[u64; 2]>, current: &[u64; 2]) -> bool {
    match stored {
        Some(stored) => {
            stored[0] == current[0]
                && (stored[1] == current[1] || stored[1] == current[1] / 1_000_000_000)
        }
        None => false,
    }
}

// ---------------------------------------------------------------------------
// Covers
// ---------------------------------------------------------------------------
