//! Split from the former single-file core; see `lib.rs`.

use super::{
    default_gpu_preference, default_graphics_renderer, default_window_mode,
    default_window_resolution, expand_home_prefix, fold, has_mz_magic, is_setup_stem,
    normalize_multiplayer, now_secs, slugify, validate_graphics_compatibility, validate_limits,
    validate_proton_dir, AddOptions, BTreeMap, Component, Entry, Error, HashSet, Library, Map,
    OnceLock, Path, PathBuf, Profile, Result, Settings, Value, CATEGORIES,
    GENERIC_PARENT_CONFIRMED_KEY, INPUT_AUTO_CONTROLLERS, INPUT_SEAT, MAX_INSTANCES,
};

impl Library {
    pub(crate) fn check_profile_name(
        &self,
        name: &str,
        exclude_id: Option<&str>,
    ) -> Result<String> {
        let name = name.trim();
        if name.is_empty() {
            return Err(Error::msg("profile name is empty"));
        }
        if !name.chars().any(|c| c.is_alphanumeric()) {
            return Err(Error::msg(
                "profile name needs at least one letter or digit",
            ));
        }
        let folded = fold(name);
        if self
            .profiles
            .iter()
            .any(|p| Some(p.id.as_str()) != exclude_id && fold(&p.name) == folded)
        {
            return Err(Error::msg(format!(
                "a profile named '{name}' already exists"
            )));
        }
        Ok(name.to_string())
    }

    pub fn add_profile(&mut self, name: &str, description: &str) -> Result<Profile> {
        let name = self.check_profile_name(name, None)?;
        let description = if description.trim().is_empty() {
            "Custom profile".to_string()
        } else {
            description.trim().to_string()
        };
        let base_id = slugify(&name);
        let mut id = base_id.clone();
        let mut n = 2;
        while self.profile(&id).is_some() {
            id = format!("{base_id}-{n}");
            n += 1;
        }
        let profile = Profile {
            id,
            name,
            description,
            icon: "⬡".to_string(),
            extra: Map::new(),
        };
        let created = profile.clone();
        self.transact(|lib| {
            lib.active_profile = profile.id.clone();
            lib.profiles.push(profile);
            Ok(())
        })?;
        Ok(created)
    }

    pub fn update_profile(&mut self, id: &str, name: &str, description: &str) -> Result<()> {
        if self.profile(id).is_none() {
            return Err(Error::msg(format!("unknown profile '{id}'")));
        }
        let name = self.check_profile_name(name, Some(id))?;
        let description = description.trim().to_string();
        let id = id.to_string();
        self.transact(|lib| {
            if let Some(profile) = lib.profiles.iter_mut().find(|p| p.id == id) {
                profile.name = name;
                profile.description = description;
            }
            Ok(())
        })
    }

    /// Delete a grouping. Its entries move to another grouping (Default
    /// when present, else the first remaining); the last grouping cannot
    /// be deleted.
    pub fn delete_profile(&mut self, id: &str) -> Result<()> {
        if self.profile(id).is_none() {
            return Err(Error::msg(format!("unknown profile '{id}'")));
        }
        if self.profiles.len() <= 1 {
            return Err(Error::msg("cannot delete the last profile"));
        }
        let id = id.to_string();
        self.transact(|lib| {
            lib.profiles.retain(|p| p.id != id);
            let target = if lib.profiles.iter().any(|p| p.id == "default") {
                "default".to_string()
            } else {
                lib.profiles[0].id.clone()
            };
            for entry in &mut lib.entries {
                if entry.sandbox_profile == id {
                    entry.sandbox_profile = target.clone();
                }
            }
            if lib.active_profile == id {
                lib.active_profile = target;
            }
            Ok(())
        })
    }

    pub fn set_active_profile(&mut self, id: &str) -> Result<()> {
        if self.profile(id).is_none() {
            return Err(Error::msg(format!("unknown profile '{id}'")));
        }
        let id = id.to_string();
        self.transact(|lib| {
            lib.active_profile = id;
            Ok(())
        })
    }

    pub fn set_settings(&mut self, settings: Settings) -> Result<()> {
        let (cpu, mem) = validate_limits(&settings.cpu, &settings.mem)?;
        self.transact(|lib| {
            lib.settings = settings;
            lib.settings.cpu = cpu;
            lib.settings.mem = mem;
            Ok(())
        })
    }

    /// Mutate one entry transactionally. `id` and `profile` are identity
    /// and must not change; invalid results are rejected and reverted.
    pub fn update_entry(&mut self, id: &str, f: impl FnOnce(&mut Entry)) -> Result<()> {
        let entry = self
            .get(id)
            .ok_or_else(|| Error::msg(format!("unknown entry '{id}'")))?;
        let (orig_id, orig_profile, orig_source) = (
            entry.id.clone(),
            entry.profile.clone(),
            entry.source_exe.clone(),
        );
        let id = id.to_string();
        self.transact(|lib| {
            let entry = lib
                .entries
                .iter_mut()
                .find(|e| e.id == id)
                .ok_or_else(|| Error::msg(format!("unknown entry '{id}'")))?;
            f(entry);
            if entry.id != orig_id || entry.profile != orig_profile {
                return Err(Error::msg("entry id and profile cannot be changed"));
            }
            if entry.source_exe != orig_source {
                // A confirmation was for the old folder only; the new
                // source folder must be re-confirmed at request time.
                entry.extra.remove(GENERIC_PARENT_CONFIRMED_KEY);
            }
            let (cpu, mem) = validate_limits(&entry.cpu, &entry.mem)?;
            entry.cpu = cpu;
            entry.mem = mem;
            let (renderer, window_mode, resolution, gpu, frame_rate) =
                validate_graphics_compatibility(
                    &entry.graphics_renderer,
                    &entry.window_mode,
                    &entry.window_resolution,
                    &entry.gpu_preference,
                    entry.frame_rate_limit,
                )?;
            entry.graphics_renderer = renderer;
            entry.window_mode = window_mode;
            entry.window_resolution = resolution;
            entry.gpu_preference = gpu;
            entry.frame_rate_limit = frame_rate;
            entry.proton_dir = validate_proton_dir(entry.proton_dir.as_deref())?;
            if entry.instances == 0 || entry.instances > MAX_INSTANCES {
                return Err(Error::msg(format!(
                    "instances must be between 1 and {MAX_INSTANCES}"
                )));
            }
            normalize_multiplayer(
                &mut entry.instances,
                &mut entry.instance_inputs,
                &mut entry.instance_layout,
                &mut entry.input_device,
            );
            Ok(())
        })
    }

    /// Canonical generic folders that must never be bind-mounted,
    /// even with user confirmation: the filesystem root and `$HOME`
    /// itself (resolved through symlinks on both sides).
    pub(crate) fn hard_blocked_parent(parent: &Path) -> bool {
        if parent == Path::new("/") {
            return true;
        }
        if let Ok(home) = std::env::var("HOME") {
            if !home.trim().is_empty() {
                let home = PathBuf::from(home);
                if parent == home {
                    return true;
                }
                if let Ok(home_real) = home.canonicalize() {
                    if parent == home_real {
                        return true;
                    }
                }
            }
        }
        false
    }

    /// Well-known generic user folders (XDG user dirs): env overrides,
    /// `~/.config/user-dirs.dirs`, and the conventional names under
    /// `$HOME`. Returned canonicalized where they exist.
    pub(crate) fn generic_user_dirs() -> &'static [PathBuf] {
        // Cached: the guard runs on every playable()/request check and
        // must not re-read user-dirs.dirs each time.
        static CACHE: OnceLock<Vec<PathBuf>> = OnceLock::new();
        CACHE.get_or_init(Library::load_generic_user_dirs)
    }

    pub(crate) fn load_generic_user_dirs() -> Vec<PathBuf> {
        let mut dirs: Vec<PathBuf> = Vec::new();
        let home = std::env::var("HOME").ok().filter(|h| !h.trim().is_empty());
        for var in [
            "XDG_DOWNLOAD_DIR",
            "XDG_DESKTOP_DIR",
            "XDG_DOCUMENTS_DIR",
            "XDG_PICTURES_DIR",
            "XDG_MUSIC_DIR",
            "XDG_VIDEOS_DIR",
            "XDG_PUBLICSHARE_DIR",
            "XDG_TEMPLATES_DIR",
        ] {
            if let Ok(value) = std::env::var(var) {
                if let Some(path) = expand_home_prefix(&value, home.as_deref()) {
                    dirs.push(path);
                }
            }
        }
        if let Some(home) = &home {
            let config_home = std::env::var("XDG_CONFIG_HOME")
                .ok()
                .filter(|v| !v.trim().is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(home).join(".config"));
            if let Ok(text) = std::fs::read_to_string(config_home.join("user-dirs.dirs")) {
                for line in text.lines() {
                    let line = line.trim();
                    if line.starts_with('#') {
                        continue;
                    }
                    if let Some((key, value)) = line.split_once('=') {
                        if key.trim().starts_with("XDG_") && key.trim().ends_with("_DIR") {
                            let value = value.trim().trim_matches('"');
                            if let Some(path) = expand_home_prefix(value, Some(home)) {
                                dirs.push(path);
                            }
                        }
                    }
                }
            }
            for name in [
                "Downloads",
                "Desktop",
                "Documents",
                "Pictures",
                "Music",
                "Videos",
                "Public",
                "Templates",
            ] {
                dirs.push(PathBuf::from(home).join(name));
            }
        }
        dirs.iter()
            .map(|d| d.canonicalize().unwrap_or_else(|_| d.clone()))
            .collect()
    }

    /// Classify a canonical parent folder: `Some(true)` = hard-blocked
    /// (root / `$HOME`, confirmation cannot override), `Some(false)` =
    /// generic but confirmable, `None` = a folder of its own.
    pub(crate) fn generic_parent_kind(parent: &Path) -> Option<bool> {
        if Library::hard_blocked_parent(parent) {
            return Some(true);
        }
        let depth = parent
            .components()
            .filter(|c| matches!(c, Component::Normal(_)))
            .count();
        if depth <= 2 || Library::generic_user_dirs().iter().any(|d| d == parent) {
            return Some(false);
        }
        // A folder literally named like an XDG user dir is generic
        // wherever it sits (legacy entries may point at a Downloads
        // folder on another mount, outside $HOME).
        if let Some(base) = parent.file_name() {
            let base = fold(&base.to_string_lossy());
            if matches!(
                base.as_str(),
                "downloads"
                    | "desktop"
                    | "documents"
                    | "pictures"
                    | "music"
                    | "videos"
                    | "public"
                    | "templates"
            ) {
                return Some(false);
            }
        }
        None
    }

    /// Warning when adding/running `exe` would bind-mount a generic
    /// folder (home, Downloads, Desktop, Documents, Pictures, ...,
    /// filesystem root, or a shallow path), exposing every sibling
    /// file to the sandbox. Root and `$HOME` are hard-blocked: the
    /// warning says so and `add`/run requests refuse them even when
    /// the user confirmed.
    pub fn generic_parent_warning(exe: &Path) -> Option<String> {
        let parent = exe.parent()?;
        let parent = parent
            .canonicalize()
            .unwrap_or_else(|_| parent.to_path_buf());
        match Library::generic_parent_kind(&parent) {
            Some(true) => Some(format!(
                "The folder {} can never be exposed to the sandbox: it is the filesystem root or your home folder itself. Put the executable in its own folder first.",
                parent.display()
            )),
            Some(false) => Some(format!(
                "The folder {} will be exposed to the sandbox. It looks like a generic folder, so every file in it becomes visible to the game. Put the executable in its own folder, or confirm to continue.",
                parent.display()
            )),
            None => None,
        }
    }

    /// Enforce the generic-parent guard for a bind of `parent`
    /// (canonical). `entry` carries the persisted per-folder
    /// confirmation from add time; a legacy entry without one, or a
    /// source that moved to a different generic folder, is refused
    /// with the warning text so the UI can ask and re-add/confirm.
    pub(crate) fn check_bind_parent(entry: &Entry, parent: &Path) -> Result<()> {
        match Library::generic_parent_kind(parent) {
            Some(true) => Err(Error::msg(format!(
                "refusing to expose {} to the sandbox: the filesystem root and your home folder can never be bind-mounted. Move the executable into its own folder.",
                parent.display()
            ))),
            Some(false) => {
                let confirmed = entry
                    .extra
                    .get(GENERIC_PARENT_CONFIRMED_KEY)
                    .and_then(|v| v.as_str())
                    .map(Path::new)
                    .map(|p| p.canonicalize().unwrap_or_else(|_| p.to_path_buf()));
                if confirmed.as_deref() == Some(parent) {
                    Ok(())
                } else {
                    Err(Error::msg(
                        Library::generic_parent_warning(&parent.join("game.exe"))
                            .unwrap_or_else(|| {
                                format!(
                                    "The folder {} will be exposed to the sandbox; confirmation required.",
                                    parent.display()
                                )
                            }),
                    ))
                }
            }
            None => Ok(()),
        }
    }

    /// Record the user's generic-parent confirmation for an existing
    /// entry (e.g. a legacy entry whose source sits in Downloads),
    /// after the UI showed `generic_parent_warning`. Root/`$HOME`
    /// still cannot be confirmed.
    pub fn confirm_generic_parent(&mut self, id: &str) -> Result<()> {
        let entry = self
            .get(id)
            .cloned()
            .ok_or_else(|| Error::msg(format!("unknown entry '{id}'")))?;
        let parent = Path::new(&entry.source_exe)
            .parent()
            .ok_or_else(|| Error::msg("source executable has no parent folder"))?
            .canonicalize()
            .map_err(|_| Error::msg("source folder no longer exists"))?;
        if Library::hard_blocked_parent(&parent) {
            return Err(Error::msg(format!(
                "refusing to expose {} to the sandbox: the filesystem root and your home folder can never be bind-mounted.",
                parent.display()
            )));
        }
        let parent = parent.to_string_lossy().into_owned();
        let id = id.to_string();
        self.transact(|lib| {
            if let Some(entry) = lib.entries.iter_mut().find(|e| e.id == id) {
                entry.extra.insert(
                    GENERIC_PARENT_CONFIRMED_KEY.to_string(),
                    Value::String(parent),
                );
            }
            Ok(())
        })
    }

    pub fn add(&mut self, exe: &Path, opts: AddOptions) -> Result<Entry> {
        let canonical = exe
            .canonicalize()
            .map_err(|_| Error::msg(format!("file does not exist: {}", exe.display())))?;
        if !canonical.is_file() {
            return Err(Error::msg(format!("not a file: {}", canonical.display())));
        }
        let has_exe_ext = |p: &Path| {
            p.extension()
                .map(|e| e.to_string_lossy().eq_ignore_ascii_case("exe"))
                .unwrap_or(false)
        };
        if !has_exe_ext(exe) && !has_exe_ext(&canonical) {
            return Err(Error::msg(format!(
                "expected a .exe file: {}",
                canonical.display()
            )));
        }
        if !has_mz_magic(&canonical) {
            return Err(Error::msg(format!(
                "not a Windows executable (missing MZ header): {}",
                canonical.display()
            )));
        }
        for entry in &self.entries {
            let existing = Path::new(&entry.source_exe)
                .canonicalize()
                .unwrap_or_else(|_| PathBuf::from(&entry.source_exe));
            if existing == canonical {
                return Err(Error::msg(format!(
                    "already in the library: {}",
                    entry.name
                )));
            }
        }
        let canonical_parent = canonical
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| PathBuf::from("/"));
        // Root / $HOME are hard-blocked: confirmation cannot override.
        if Library::hard_blocked_parent(&canonical_parent) {
            return Err(Error::msg(
                Library::generic_parent_warning(&canonical).unwrap_or_else(|| {
                    "refusing to expose the filesystem root or your home folder".to_string()
                }),
            ));
        }
        let generic_parent = Library::generic_parent_kind(&canonical_parent).is_some();
        if generic_parent && !opts.confirmed_generic_parent {
            if let Some(warning) = Library::generic_parent_warning(&canonical) {
                return Err(Error::msg(warning));
            }
        }
        let stem = canonical
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let generic_stem = matches!(fold(&stem).as_str(), "setup" | "install" | "installer");
        let name = match opts.name.as_deref().map(str::trim) {
            Some(name) if !name.is_empty() => name.to_string(),
            _ if generic_stem || stem.trim().is_empty() => {
                let folder = canonical
                    .parent()
                    .and_then(|p| p.file_name())
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                if folder.trim().is_empty() {
                    return Err(Error::msg(
                        "cannot derive a game name: the setup is at the filesystem root; give it an explicit name",
                    ));
                }
                folder
            }
            _ => stem.clone(),
        };
        if name.trim().is_empty() {
            return Err(Error::msg("game name is empty"));
        }
        let sandbox_profile = match &opts.sandbox_profile {
            Some(id) => {
                if self.profile(id).is_none() {
                    return Err(Error::msg(format!("unknown profile '{id}'")));
                }
                id.clone()
            }
            None => self.active_profile.clone(),
        };
        let category = match &opts.category {
            Some(cat) => {
                if !CATEGORIES.contains(&cat.as_str()) {
                    return Err(Error::msg(format!("unknown category '{cat}'")));
                }
                cat.clone()
            }
            None => "Games".to_string(),
        };
        let (cpu, mem) = validate_limits(&self.settings.cpu, &self.settings.mem)?;
        // The id doubles as the isolated profile directory name: never
        // reuse one that already exists on disk, or the new entry would
        // inherit a stale prefix.
        let mut taken: HashSet<String> = self
            .entries
            .iter()
            .flat_map(|e| [e.id.clone(), e.profile.clone()])
            .collect();
        if let Ok(dirs) = std::fs::read_dir(self.base.join("profiles")) {
            for dir in dirs.flatten() {
                taken.insert(dir.file_name().to_string_lossy().into_owned());
            }
        }
        // Orphaned cover/retry files from a removed entry must not be
        // inherited by a re-added game that lands on the same id.
        if let Ok(files) = std::fs::read_dir(self.covers_dir()) {
            for file in files.flatten() {
                let name = file.file_name().to_string_lossy().into_owned();
                for suffix in [
                    ".jpg",
                    ".jpeg",
                    ".png",
                    ".webp",
                    ".ico",
                    "-steam.jpg",
                    "-icon.png",
                    "-icon.ico",
                    ".retry",
                ] {
                    if let Some(owner) = name.strip_suffix(suffix) {
                        taken.insert(owner.to_string());
                    }
                }
            }
        }
        let base_id = slugify(&name);
        let mut id = base_id.clone();
        let mut n = 2;
        while taken.contains(&id) {
            id = format!("{base_id}-{n}");
            n += 1;
        }
        let entry = Entry {
            id: id.clone(),
            name,
            profile: id,
            source_exe: canonical.to_string_lossy().into_owned(),
            kind: if is_setup_stem(&stem) {
                "setup".to_string()
            } else {
                "game".to_string()
            },
            installed_exe: None,
            cpu,
            mem,
            net: self.settings.net,
            write_game_dir: false,
            exe_snapshot: BTreeMap::new(),
            created: now_secs(),
            last_run: None,
            sandbox_profile,
            category,
            play_seconds: 0,
            cover: None,
            launch_args: Vec::new(),
            install_args: Vec::new(),
            network_mode: self.settings.network_mode.clone(),
            instances: 1,
            input_device: None,
            instance_inputs: vec![vec![
                INPUT_AUTO_CONTROLLERS.to_string(),
                INPUT_SEAT.to_string(),
            ]],
            instance_layout: "auto".to_string(),
            instance_remote: Vec::new(),
            graphics_renderer: default_graphics_renderer(),
            window_mode: default_window_mode(),
            window_resolution: default_window_resolution(),
            gpu_preference: default_gpu_preference(),
            frame_rate_limit: 0,
            proton_dir: None,
            dll_packages_installed: Vec::new(),
            dll_packages_attempted: Vec::new(),
            steam_app_id: opts.steam_app_id.filter(|id| *id > 0),
            steam_bridge: false,
            extra: {
                let mut extra = Map::new();
                if generic_parent && opts.confirmed_generic_parent {
                    // Persist the confirmation for exactly this folder;
                    // run requests revalidate against it.
                    extra.insert(
                        GENERIC_PARENT_CONFIRMED_KEY.to_string(),
                        Value::String(canonical_parent.to_string_lossy().into_owned()),
                    );
                }
                extra
            },
        };
        let created = entry.clone();
        self.transact(|lib| {
            lib.entries.push(entry);
            Ok(())
        })?;
        Ok(created)
    }

    /// Remove an entry and exactly its own cached covers
    /// (`covers/<id>.<ext>`, `<id>-steam.jpg`, `<id>.retry`, plus a manual
    /// cover inside `covers/`). Never a prefix glob: removing `game`
    /// must not touch `game-2` or `gameboy`. Deleting the isolated
    /// profile directory is the executor's job and happens before this.
    pub fn remove(&mut self, id: &str) -> Result<Entry> {
        let entry = self
            .get(id)
            .cloned()
            .ok_or_else(|| Error::msg(format!("unknown entry '{id}'")))?;
        let id_owned = id.to_string();
        self.transact(|lib| {
            lib.entries.retain(|e| e.id != id_owned);
            Ok(())
        })?;
        let covers = self.covers_dir();
        let mut victims: Vec<PathBuf> = ["jpg", "jpeg", "png", "webp", "ico"]
            .iter()
            .map(|ext| covers.join(format!("{id}.{ext}")))
            .collect();
        victims.push(covers.join(format!("{id}-steam.jpg")));
        victims.push(covers.join(format!("{id}-icon.ico")));
        victims.push(covers.join(format!("{id}-icon.png")));
        victims.push(covers.join(format!("{id}.retry")));
        if let Some(picked) = &entry.cover {
            let picked = PathBuf::from(picked);
            if let (Ok(picked_real), Ok(covers_real)) =
                (picked.canonicalize(), covers.canonicalize())
            {
                // A manual cover shared with another entry must survive
                // removing this one.
                let shared = self.entries.iter().any(|other| {
                    other
                        .cover
                        .as_deref()
                        .map(Path::new)
                        .and_then(|p| p.canonicalize().ok())
                        .map(|p| p == picked_real)
                        .unwrap_or(false)
                });
                if picked_real.starts_with(&covers_real) && !shared {
                    victims.push(picked_real);
                }
            }
        }
        for victim in victims {
            match std::fs::remove_file(&victim) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                // The entry is already removed and saved; surface the
                // cleanup failure instead of swallowing it silently.
                Err(e) => self.notices.push(format!(
                    "Could not delete cached cover {}: {e}",
                    victim.display()
                )),
            }
        }
        Ok(entry)
    }
}

// ---------------------------------------------------------------------------
// Detection, status, run requests
// ---------------------------------------------------------------------------
