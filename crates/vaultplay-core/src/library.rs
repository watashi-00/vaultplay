//! Split from the former single-file core; see `lib.rs`.

use super::{
    default_profile, fingerprint, fold, network_fields_agree, normalize_multiplayer, now_secs,
    parse_entry, parse_profile, parse_settings, seed_profiles, slugify, valid_id,
    valid_snapshot_key, validate_limits, validate_source_path, Entry, Error, HashSet, Map, Path,
    PathBuf, Profile, Result, Settings, Value, CATEGORIES, ENTRY_RESERVED_KEYS,
    GENERIC_PARENT_CONFIRMED_KEY, LIBRARY_FILE_CAP, NETWORK_LAN, NETWORK_OFF,
    PROFILE_RESERVED_KEYS, SCHEMA_VERSION, SETTINGS_RESERVED_KEYS,
};

pub struct Library {
    pub(crate) base: PathBuf,
    pub(crate) entries: Vec<Entry>,
    pub(crate) profiles: Vec<Profile>,
    pub(crate) active_profile: String,
    pub(crate) settings: Settings,
    /// Quarantine/repair notices for the UI to surface.
    pub(crate) notices: Vec<String>,
    pub(crate) root_extra: Map<String, Value>,
    /// Fingerprint of `library.json` as loaded / last saved by us.
    pub(crate) disk_fingerprint: Option<(u64, usize)>,
    /// Set when quarantined data could not be preserved at open time:
    /// saving would silently erase it, so `save` refuses until the
    /// user resolves it (fix permissions / move the file) and reopens.
    pub(crate) save_blocked: Option<String>,
    /// IO port for `library.json` (see `ports`).
    pub(crate) io: std::sync::Arc<dyn crate::LibraryIo>,
}

impl Library {
    pub fn default_base() -> PathBuf {
        if let Ok(home) = std::env::var("SANDBOX_MANAGER_HOME") {
            if !home.trim().is_empty() {
                return PathBuf::from(home);
            }
        }
        let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
        PathBuf::from(home).join(".local/share/sandbox-manager")
    }

    pub fn base(&self) -> &PathBuf {
        &self.base
    }
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }
    pub fn profiles(&self) -> &[Profile] {
        &self.profiles
    }
    pub fn active_profile(&self) -> &str {
        &self.active_profile
    }
    pub fn settings(&self) -> &Settings {
        &self.settings
    }
    pub fn settings_mut(&mut self) -> &mut Settings {
        &mut self.settings
    }
    pub fn notices(&self) -> &[String] {
        &self.notices
    }

    pub(crate) fn file(&self) -> PathBuf {
        self.base.join("library.json")
    }

    pub(crate) fn fresh(base: PathBuf, seed: bool) -> Library {
        let profiles = if seed {
            seed_profiles()
        } else {
            vec![default_profile()]
        };
        Library {
            active_profile: profiles[0].id.clone(),
            base,
            entries: Vec::new(),
            profiles,
            settings: Settings::default(),
            notices: Vec::new(),
            root_extra: Map::new(),
            disk_fingerprint: None,
            save_blocked: None,
            io: crate::ports::fs_io(),
        }
    }

    /// Open the library at `base`. A missing file seeds the four default
    /// groupings. Schema v1 (no `schema_version`) migrates in memory and
    /// is written as v2 on the next save. Invalid entries/profiles are
    /// quarantined (preserved in a side file, reported in `notices`)
    /// instead of taking the whole library down; a totally corrupt file
    /// is renamed aside, never overwritten.
    pub fn open(base: PathBuf) -> Result<Library> {
        Library::open_with(base, crate::ports::fs_io())
    }

    /// Open through an explicit [`crate::LibraryIo`] port (tests,
    /// embedders). `open` is this with the filesystem port.
    pub fn open_with(base: PathBuf, io: std::sync::Arc<dyn crate::LibraryIo>) -> Result<Library> {
        if io.exists(&base) && !io.is_dir(&base) {
            return Err(Error::msg(format!(
                "library base is not a directory: {}",
                base.display()
            )));
        }
        let file = base.join("library.json");
        if !io.exists(&file) {
            let mut lib = Library::fresh(base, true);
            lib.io = io;
            return Ok(lib);
        }
        // Hold the library lock across read + quarantine so another
        // process cannot save (or rename) underneath us. If the lock
        // cannot be taken (read-only directory, or a live holder past
        // the timeout) we may still read a snapshot, but anything that
        // would need to preserve data on disk then blocks saving
        // instead of silently discarding it on the next save.
        let lock = if io.is_dir(&base) {
            io.acquire_lock(&base.join(".library.lock")).ok()
        } else {
            None
        };
        let bytes = io.read_capped(&file, LIBRARY_FILE_CAP)?;
        let parsed: std::result::Result<Value, _> = serde_json::from_slice(&bytes);
        let root = match parsed {
            Ok(Value::Object(map)) => map,
            _ => return Library::quarantine_corrupt(base, &file, &bytes, lock.is_some(), &io),
        };
        let schema = match root.get("schema_version") {
            None => 1,
            Some(Value::Number(n)) => match n.as_u64() {
                Some(v) => v,
                None => {
                    return Library::quarantine_corrupt(base, &file, &bytes, lock.is_some(), &io)
                }
            },
            Some(_) => {
                return Library::quarantine_corrupt(base, &file, &bytes, lock.is_some(), &io)
            }
        };
        if schema == 0 || schema > SCHEMA_VERSION {
            return Err(Error::msg(format!(
                "library.json uses unsupported schema version {schema} (supported: 1..={SCHEMA_VERSION}); not touching it"
            )));
        }
        let is_v2 = schema >= 2;
        let mut lib = Library::fresh(base, !is_v2);
        lib.io = io.clone();
        lib.disk_fingerprint = Some(fingerprint(&bytes));
        let mut quarantined: Vec<Value> = Vec::new();

        for (key, value) in &root {
            if !matches!(
                key.as_str(),
                "schema_version" | "entries" | "profiles" | "active_profile" | "settings"
            ) {
                lib.root_extra.insert(key.clone(), value.clone());
            }
        }

        // Profiles first: entries reference them.
        match root.get("profiles") {
            None => {}
            Some(Value::Array(items)) => {
                if items.is_empty() {
                    // v2: an emptied list stays empty except Default; the
                    // four seeds are not resurrected. v1 kept the seeds.
                    if is_v2 {
                        lib.profiles = vec![default_profile()];
                    }
                } else {
                    let mut profiles: Vec<Profile> = Vec::new();
                    for item in items {
                        let notices_before = lib.notices.len();
                        match parse_profile(item, &mut lib.notices) {
                            Ok(profile) => {
                                if profiles.iter().any(|p| p.id == profile.id) {
                                    lib.notices.push(format!(
                                        "Duplicate profile id '{}' was quarantined.",
                                        profile.id
                                    ));
                                    quarantined.push(item.clone());
                                } else {
                                    // Repaired fields: preserve the original.
                                    if lib.notices.len() > notices_before {
                                        quarantined.push(item.clone());
                                    }
                                    profiles.push(profile);
                                }
                            }
                            Err(reason) => {
                                lib.notices
                                    .push(format!("A grouping profile was quarantined: {reason}"));
                                quarantined.push(item.clone());
                            }
                        }
                    }
                    if profiles.is_empty() {
                        lib.notices.push(
                            "No valid grouping profiles remained; created Default.".to_string(),
                        );
                        profiles.push(default_profile());
                    }
                    lib.profiles = profiles;
                }
            }
            Some(other) => {
                lib.notices
                    .push("The profiles list was malformed and was reset.".to_string());
                quarantined.push(other.clone());
            }
        }

        match root.get("entries") {
            None => {}
            Some(Value::Array(items)) => {
                let mut seen_ids: HashSet<String> = HashSet::new();
                let mut seen_profiles: HashSet<String> = HashSet::new();
                for item in items {
                    let notices_before = lib.notices.len();
                    match parse_entry(item, &lib.profiles, !is_v2, &mut lib.notices) {
                        Ok(entry) => {
                            if !seen_ids.insert(entry.id.clone()) {
                                lib.notices.push(format!(
                                    "Duplicate entry id '{}' was quarantined.",
                                    entry.id
                                ));
                                quarantined.push(item.clone());
                            } else if !seen_profiles.insert(entry.profile.clone()) {
                                lib.notices.push(format!(
                                    "Entry '{}' shares isolated profile '{}' with another entry and was quarantined.",
                                    entry.id, entry.profile
                                ));
                                quarantined.push(item.clone());
                            } else {
                                if lib.notices.len() > notices_before {
                                    quarantined.push(item.clone());
                                }
                                lib.entries.push(entry);
                            }
                        }
                        Err(reason) => {
                            lib.notices
                                .push(format!("A library entry was quarantined: {reason}"));
                            quarantined.push(item.clone());
                        }
                    }
                }
            }
            Some(other) => {
                lib.notices
                    .push("The entries list was malformed and was reset.".to_string());
                quarantined.push(other.clone());
            }
        }

        match root.get("settings") {
            None => {}
            Some(Value::Object(map)) => {
                let notices_before = lib.notices.len();
                lib.settings = parse_settings(map, &mut lib.notices);
                if lib.notices.len() > notices_before {
                    // Repaired/reset settings: preserve the originals.
                    quarantined.push(Value::Object(map.clone()));
                }
            }
            Some(other) => {
                lib.notices
                    .push("Settings were malformed and were reset to defaults.".to_string());
                quarantined.push(other.clone());
            }
        }

        match root.get("active_profile") {
            Some(Value::String(id)) if lib.profiles.iter().any(|p| &p.id == id) => {
                lib.active_profile = id.clone();
            }
            Some(other) => {
                quarantined.push(other.clone());
                lib.active_profile = lib.profiles[0].id.clone();
                lib.notices.push(format!(
                    "The active profile was invalid; switched to '{}'.",
                    lib.profiles[0].name
                ));
            }
            None => {
                lib.active_profile = lib.profiles[0].id.clone();
            }
        }

        lib.migrate_generic_profiles(lock.is_some());
        if !quarantined.is_empty() {
            let payload = serde_json::json!({
                "quarantined_at": now_secs(),
                "items": quarantined,
            });
            // Recheck the fingerprint under the lock before writing the
            // quarantine side file: if the file changed since we read
            // it, our quarantine set no longer describes what is on
            // disk, so saving must not proceed from this snapshot.
            let unchanged = lock.is_some()
                && io
                    .read_capped(&file, LIBRARY_FILE_CAP)
                    .map(|now| fingerprint(&now) == fingerprint(&bytes))
                    .unwrap_or(false);
            if !unchanged {
                let reason = "library data needed quarantine but the library lock                               could not be held (or the file changed while opening);                               saving is blocked so nothing is silently discarded.                               Fix permissions / close other VaultPlay processes and reopen."
                    .to_string();
                lib.notices.push(format!("WARNING: {reason}"));
                lib.save_blocked = Some(reason);
            } else {
                match io.write_quarantine(&lib.base, &payload) {
                    Ok(path) => lib.notices.push(format!(
                        "Quarantined library data was preserved in {}.",
                        path.display()
                    )),
                    Err(e) => {
                        let reason = format!(
                            "could not preserve quarantined library data ({e});                              saving is blocked so the original entries/settings                              are not silently erased. Fix the library folder                              permissions and reopen."
                        );
                        lib.notices.push(format!("WARNING: {reason}"));
                        lib.save_blocked = Some(reason);
                    }
                }
            }
        }
        // `lock` drops here, after any quarantine write.
        drop(lock);
        Ok(lib)
    }

    /// Migrate an isolated profile literally named setup/install/
    /// installer (created by older builds) to a game-specific profile.
    /// The directory is renamed in place and installed_exe rewritten;
    /// on any failure the old profile is kept and a notice is shown.
    pub(crate) fn migrate_generic_profiles(&mut self, can_rename: bool) {
        let generic = ["setup", "install", "installer"];
        for index in 0..self.entries.len() {
            if !generic.contains(&self.entries[index].profile.as_str()) {
                continue;
            }
            let old_profile = self.entries[index].profile.clone();
            let name = self.entries[index].name.clone();
            if generic.contains(&fold(&name).as_str()) {
                continue;
            }
            let base_id = slugify(&name);
            let mut target = base_id.clone();
            let mut n = 2;
            while self
                .entries
                .iter()
                .enumerate()
                .any(|(i, e)| i != index && (e.profile == target || e.id == target))
                || self.io.exists(&self.base.join("profiles").join(&target))
            {
                target = format!("{base_id}-{n}");
                n += 1;
            }
            let old_dir = self.base.join("profiles").join(&old_profile);
            let new_dir = self.base.join("profiles").join(&target);
            if self.io.exists(&old_dir) {
                if !can_rename {
                    self.notices.push(format!(
                        "Entry '{}' still uses generic profile '{old_profile}'; reopen VaultPlay to migrate it to '{target}'.",
                        self.entries[index].id
                    ));
                    continue;
                }
                if let Err(e) = self.io.rename(&old_dir, &new_dir) {
                    self.notices.push(format!(
                        "Could not migrate generic profile '{old_profile}' to '{target}': {e}"
                    ));
                    continue;
                }
            }
            if let Some(installed) = self.entries[index].installed_exe.clone() {
                if let Ok(rel) = Path::new(&installed).strip_prefix(&old_dir) {
                    self.entries[index].installed_exe =
                        Some(new_dir.join(rel).to_string_lossy().into_owned());
                }
            }
            self.entries[index].profile = target.clone();
            self.notices.push(format!(
                "Migrated '{name}' from generic profile '{old_profile}' to '{target}'."
            ));
        }
    }

    pub(crate) fn quarantine_corrupt(
        base: PathBuf,
        file: &Path,
        original_bytes: &[u8],
        have_lock: bool,
        io: &std::sync::Arc<dyn crate::LibraryIo>,
    ) -> Result<Library> {
        if !have_lock {
            // Renaming without the lock could move a file another
            // process just saved. Refuse to open rather than lose it.
            return Err(Error::msg(
                "library.json is corrupt and the library lock could not be taken                  (read-only folder or another VaultPlay process); not touching it",
            ));
        }
        // Fingerprint recheck immediately before the rename.
        let now = io.read_capped(file, LIBRARY_FILE_CAP)?;
        if fingerprint(&now) != fingerprint(original_bytes) {
            return Err(Error::msg(
                "library.json changed while opening; reopen to retry",
            ));
        }
        let mut backup: Option<PathBuf> = None;
        for n in 0..100 {
            let name = if n == 0 {
                format!("library.json.corrupt-{}-{}", now_secs(), std::process::id())
            } else {
                format!(
                    "library.json.corrupt-{}-{}-{n}",
                    now_secs(),
                    std::process::id()
                )
            };
            let candidate = base.join(name);
            if !io.exists(&candidate) {
                io.rename(file, &candidate)?;
                backup = Some(candidate);
                break;
            }
        }
        let backup = match backup {
            Some(b) => b,
            None => {
                return Err(Error::msg(
                    "library.json is corrupt and no free quarantine name was found",
                ))
            }
        };
        let mut lib = Library::fresh(base, true);
        lib.io = io.clone();
        lib.notices.push(format!(
            "library.json was corrupt; it was preserved as {} and a fresh library was started.",
            backup.display()
        ));
        Ok(lib)
    }

    pub fn reload(&mut self) -> Result<()> {
        let fresh = Library::open_with(self.base.clone(), self.io.clone())?;
        *self = fresh;
        Ok(())
    }

    pub(crate) fn validate_state(&self) -> Result<()> {
        validate_limits(&self.settings.cpu, &self.settings.mem)?;
        if !matches!(
            self.settings.network_mode.as_str(),
            NETWORK_OFF | NETWORK_LAN
        ) || !network_fields_agree(self.settings.net, &self.settings.network_mode)
            || self.settings.network_mode.is_empty()
        {
            return Err(Error::msg(format!(
                "settings have contradictory net={} and network_mode={:?}",
                self.settings.net, self.settings.network_mode
            )));
        }
        for key in self.settings.extra.keys() {
            if SETTINGS_RESERVED_KEYS.contains(&key.as_str()) {
                return Err(Error::msg(format!(
                    "settings extra key '{key}' collides with a typed field"
                )));
            }
        }
        let mut profile_ids: HashSet<&str> = HashSet::new();
        for profile in &self.profiles {
            if !valid_id(&profile.id) || profile.name.trim().is_empty() {
                return Err(Error::msg(format!(
                    "invalid grouping profile '{}'",
                    profile.id
                )));
            }
            if !profile_ids.insert(profile.id.as_str()) {
                return Err(Error::msg(format!(
                    "duplicate grouping profile id '{}'",
                    profile.id
                )));
            }
            for key in profile.extra.keys() {
                if PROFILE_RESERVED_KEYS.contains(&key.as_str()) {
                    return Err(Error::msg(format!(
                        "profile '{}' extra key '{key}' collides with a typed field",
                        profile.id
                    )));
                }
            }
        }
        if self.profiles.is_empty() || !profile_ids.contains(self.active_profile.as_str()) {
            return Err(Error::msg("active profile does not exist"));
        }
        let mut ids: HashSet<&str> = HashSet::new();
        let mut dirs: HashSet<&str> = HashSet::new();
        for entry in &self.entries {
            if !valid_id(&entry.id) || !valid_id(&entry.profile) {
                return Err(Error::msg(format!(
                    "entry '{}' has an invalid id or profile name",
                    entry.id
                )));
            }
            if entry.name.trim().is_empty() || entry.source_exe.trim().is_empty() {
                return Err(Error::msg(format!(
                    "entry '{}' has an empty name or source",
                    entry.id
                )));
            }
            if entry.kind != "game" && entry.kind != "setup" {
                return Err(Error::msg(format!(
                    "entry '{}' has invalid kind '{}'",
                    entry.id, entry.kind
                )));
            }
            if !profile_ids.contains(entry.sandbox_profile.as_str()) {
                return Err(Error::msg(format!(
                    "entry '{}' references unknown grouping profile '{}'",
                    entry.id, entry.sandbox_profile
                )));
            }
            if !CATEGORIES.contains(&entry.category.as_str()) {
                return Err(Error::msg(format!(
                    "entry '{}' has invalid category '{}'",
                    entry.id, entry.category
                )));
            }
            validate_limits(&entry.cpu, &entry.mem)?;
            if !network_fields_agree(entry.net, &entry.network_mode) {
                return Err(Error::msg(format!(
                    "entry '{}' has contradictory net={} and network_mode={:?}",
                    entry.id, entry.net, entry.network_mode
                )));
            }
            {
                let mut instances = entry.instances;
                let mut inputs = entry.instance_inputs.clone();
                let mut layout = entry.instance_layout.clone();
                let mut legacy = entry.input_device.clone();
                let clean =
                    normalize_multiplayer(&mut instances, &mut inputs, &mut layout, &mut legacy);
                if !clean
                    || instances != entry.instances
                    || inputs != entry.instance_inputs
                    || layout != entry.instance_layout
                    || legacy != entry.input_device
                {
                    return Err(Error::msg(format!(
                        "entry '{}' has invalid multiplayer input/layout settings",
                        entry.id
                    )));
                }
            }
            for key in entry.extra.keys() {
                if ENTRY_RESERVED_KEYS.contains(&key.as_str()) {
                    return Err(Error::msg(format!(
                        "entry '{}' extra key '{key}' collides with a typed field",
                        entry.id
                    )));
                }
            }
            if let Some(confirmed) = entry.extra.get(GENERIC_PARENT_CONFIRMED_KEY) {
                match confirmed.as_str() {
                    Some(path) if Path::new(path).is_absolute() => {}
                    _ => {
                        return Err(Error::msg(format!(
                            "entry '{}' has an invalid generic-parent confirmation",
                            entry.id
                        )))
                    }
                }
            }
            validate_source_path(&entry.source_exe).map_err(|reason| {
                Error::msg(format!("entry '{}' source_exe {reason}", entry.id))
            })?;
            if let Some(installed) = &entry.installed_exe {
                validate_source_path(installed).map_err(|reason| {
                    Error::msg(format!("entry '{}' installed_exe {reason}", entry.id))
                })?;
            }
            if let Some(cover) = &entry.cover {
                if cover.trim().is_empty() || !Path::new(cover).is_absolute() {
                    return Err(Error::msg(format!(
                        "entry '{}' cover must be an absolute path",
                        entry.id
                    )));
                }
            }
            for key in entry.exe_snapshot.keys() {
                if !valid_snapshot_key(key) {
                    return Err(Error::msg(format!(
                        "entry '{}' has an invalid exe_snapshot key '{key}'",
                        entry.id
                    )));
                }
            }
            if !ids.insert(entry.id.as_str()) || !dirs.insert(entry.profile.as_str()) {
                return Err(Error::msg(format!(
                    "duplicate entry id or profile '{}'",
                    entry.id
                )));
            }
        }
        Ok(())
    }

    fn serialized(&self) -> Result<Vec<u8>> {
        let mut root = self.root_extra.clone();
        root.insert(
            "schema_version".to_string(),
            Value::Number(SCHEMA_VERSION.into()),
        );
        root.insert("entries".to_string(), serde_json::to_value(&self.entries)?);
        root.insert(
            "profiles".to_string(),
            serde_json::to_value(&self.profiles)?,
        );
        root.insert(
            "active_profile".to_string(),
            Value::String(self.active_profile.clone()),
        );
        root.insert(
            "settings".to_string(),
            serde_json::to_value(&self.settings)?,
        );
        let mut bytes = serde_json::to_vec_pretty(&Value::Object(root))?;
        bytes.push(b'\n');
        Ok(bytes)
    }

    /// True when in-memory state differs from the library.json this
    /// instance loaded/last saved, so a reload would discard edits.
    pub fn has_unsaved_changes(&self) -> bool {
        match self.serialized() {
            Ok(bytes) => Some(fingerprint(&bytes)) != self.disk_fingerprint,
            Err(_) => true,
        }
    }

    /// Persist atomically under an exclusive lock. If the file changed on
    /// disk since load (another process saved), refuse to overwrite it:
    /// the caller must reload instead of silently losing the other write.
    pub fn save(&mut self) -> Result<()> {
        if let Some(reason) = &self.save_blocked {
            return Err(Error::msg(reason.clone()));
        }
        self.validate_state()?;
        self.io.ensure_dir(&self.base)?;
        let _lock = self.io.acquire_lock(&self.base.join(".library.lock"))?;
        let file = self.file();
        let on_disk = match self.io.read_capped(&file, LIBRARY_FILE_CAP) {
            Ok(bytes) => Some(fingerprint(&bytes)),
            Err(Error::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        };
        if on_disk != self.disk_fingerprint {
            return Err(Error::msg("library changed on disk; reload required"));
        }
        let bytes = self.serialized()?;
        // write_atomic treats the rename as the commit point, so an Ok
        // here means disk really holds `bytes` and the fingerprint
        // must advance with it.
        self.io.write_atomic(&file, &bytes)?;
        self.disk_fingerprint = Some(fingerprint(&bytes));
        Ok(())
    }

    /// Run a mutation and persist it; on any error the in-memory state is
    /// restored so memory and disk never diverge silently.
    pub(crate) fn transact<T>(&mut self, f: impl FnOnce(&mut Library) -> Result<T>) -> Result<T> {
        let entries = self.entries.clone();
        let profiles = self.profiles.clone();
        let active = self.active_profile.clone();
        let settings = self.settings.clone();
        match f(self).and_then(|value| self.save().map(|_| value)) {
            Ok(value) => Ok(value),
            Err(e) => {
                self.entries = entries;
                self.profiles = profiles;
                self.active_profile = active;
                self.settings = settings;
                Err(e)
            }
        }
    }

    pub fn get(&self, id: &str) -> Option<&Entry> {
        self.entries.iter().find(|e| e.id == id)
    }

    pub fn get_mut(&mut self, id: &str) -> Option<&mut Entry> {
        self.entries.iter_mut().find(|e| e.id == id)
    }

    /// Drop an entry from memory without persisting. Rollback for
    /// a just-added, not-yet-saved entry whose setup failed, so a
    /// later save cannot persist a half-added game.
    pub fn discard_entry(&mut self, id: &str) {
        self.entries.retain(|e| e.id != id);
    }

    pub fn profile(&self, id: &str) -> Option<&Profile> {
        self.profiles.iter().find(|p| p.id == id)
    }

    pub fn profile_dir(&self, entry: &Entry) -> PathBuf {
        self.base.join("profiles").join(&entry.profile)
    }

    pub fn covers_dir(&self) -> PathBuf {
        self.base.join("covers")
    }
}
