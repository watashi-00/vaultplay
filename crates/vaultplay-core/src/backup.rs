//! Portable backup/export and restore of the library plus per-game
//! saves (issue #3).
//!
//! A backup is a plain directory, no archive dependency:
//!
//! ```text
//! <dest>/
//!   manifest.json   format/version, source base, exported entry ids
//!   library.json    library snapshot (entries, profiles, settings)
//!   covers/         cached cover art for the exported entries
//!   profiles/<profile>/
//!     home/...                          native saves/config
//!     home/proton-compat/pfx/drive_c/users/...   AppData/Documents/Saved Games
//!     home/proton-compat/pfx/*.reg      Wine registry (settings/saves)
//!     work/...                          portable saves/config
//! ```
//!
//! The installed game itself (`Program Files`, the source folder) is
//! deliberately not copied: it is reinstallable from the source
//! executable, and copying it would make backups gigabytes. Symlinks
//! and special files are never followed or copied, on export or on
//! restore, so a hostile profile/backup cannot pull files from
//! outside the tree into the backup or write outside the profile.

use super::{
    ensure_dir_0700, now_secs, parse_entry, parse_profile, read_regular_capped, Entry, Error,
    HashSet, Library, OpenOptionsExt, Ordering, Path, PathBuf, PermissionsExt, Profile, Read,
    Result, Value, Write, LIBRARY_FILE_CAP, SCHEMA_VERSION, TMP_COUNTER,
};
#[cfg(test)]
use crate::{INPUT_AUTO_CONTROLLERS, INPUT_SEAT};

pub const BACKUP_FORMAT: &str = "vaultplay-backup";
pub const BACKUP_VERSION: u64 = 1;
/// Safety caps for export/import copies: a hostile or runaway tree
/// must not fill the disk or walk forever. Generous for real saves.
pub const MAX_BACKUP_FILES: u64 = 200_000;
pub const MAX_BACKUP_BYTES: u64 = 32 * 1024 * 1024 * 1024;
pub const MAX_BACKUP_FILE_BYTES: u64 = 8 * 1024 * 1024 * 1024;
pub const MAX_BACKUP_DEPTH: usize = 64;
pub const MAX_BACKUP_ENTRIES: usize = 10_000;

#[derive(Clone, Copy)]
struct CopyLimits {
    max_files: u64,
    max_bytes: u64,
    max_file_bytes: u64,
    max_depth: usize,
}

const COPY_LIMITS: CopyLimits = CopyLimits {
    max_files: MAX_BACKUP_FILES,
    max_bytes: MAX_BACKUP_BYTES,
    max_file_bytes: MAX_BACKUP_FILE_BYTES,
    max_depth: MAX_BACKUP_DEPTH,
};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct BackupReport {
    pub path: PathBuf,
    /// Entries exported (export) or newly imported (import).
    pub entries: usize,
    /// Entries skipped on import because the id/profile already
    /// exists locally; their local data is left untouched.
    pub skipped_entries: usize,
    pub files: u64,
    pub bytes: u64,
    /// Symlinks/special files not copied.
    pub skipped_files: u64,
    /// Parse/repair problems and files kept instead of overwritten,
    /// surfaced to the user instead of silently dropped.
    pub warnings: Vec<String>,
}

/// Save-bearing subtrees of an isolated profile, relative to the
/// profile dir, with the child names excluded at that level.
const SAVE_TREES: &[(&str, &[&str])] = &[
    // Native home: saves/config, minus the Proton prefix (handled
    // below, user tree + registry only) and the Steam client shim.
    ("home", &["proton-compat", "steam-client"]),
    // Windows user profile inside the prefix: AppData, Documents,
    // Saved Games, Desktop. Program Files (the installed game) and
    // windows/ (the prefix system) stay out.
    ("home/proton-compat/pfx/drive_c/users", &[]),
    // Portable saves/config written next to the game in /work,
    // minus the bind-mounted source game and redist extraction.
    ("work", &["steamapps", "directx-redist"]),
];

const REGISTRY_FILES: &[&str] = &[
    "home/proton-compat/pfx/user.reg",
    "home/proton-compat/pfx/userdef.reg",
    "home/proton-compat/pfx/system.reg",
];

/// Create `path` and missing parents, refusing any existing symlink
/// component: a planted link must never redirect a backup copy
/// outside its destination tree.
fn ensure_dir_no_symlink(path: &Path) -> Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return Err(Error::msg(format!(
                "refusing to copy through a symlink destination: {}",
                path.display()
            )));
        }
        Ok(meta) if meta.is_dir() => return Ok(()),
        Ok(_) => {
            return Err(Error::msg(format!(
                "path exists and is not a directory: {}",
                path.display()
            )));
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        ensure_dir_no_symlink(parent)?;
    }
    match std::fs::create_dir(path) {
        Ok(()) => {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
            Ok(())
        }
        // Lost a race with another creator: accept only a real dir.
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => ensure_dir_no_symlink(path),
        Err(e) => Err(e.into()),
    }
}

fn check_copy_budget(report: &BackupReport, limits: CopyLimits, add_bytes: u64) -> Result<()> {
    if report.files >= limits.max_files {
        return Err(Error::msg(format!(
            "backup exceeds the safety cap of {} files",
            limits.max_files
        )));
    }
    if add_bytes > limits.max_file_bytes {
        return Err(Error::msg(format!(
            "a backup file exceeds the safety cap of {} bytes",
            limits.max_file_bytes
        )));
    }
    if report.bytes.saturating_add(add_bytes) > limits.max_bytes {
        return Err(Error::msg(format!(
            "backup exceeds the safety cap of {} bytes",
            limits.max_bytes
        )));
    }
    Ok(())
}

fn copy_tree(
    src: &Path,
    dst: &Path,
    exclude_top: &[&str],
    report: &mut BackupReport,
) -> Result<()> {
    copy_tree_limited(src, dst, exclude_top, report, COPY_LIMITS)
}

fn copy_tree_limited(
    src: &Path,
    dst: &Path,
    exclude_top: &[&str],
    report: &mut BackupReport,
    limits: CopyLimits,
) -> Result<()> {
    let meta = match std::fs::symlink_metadata(src) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        report.skipped_files += 1;
        report.warnings.push(format!(
            "skipped non-directory backup source: {}",
            src.display()
        ));
        return Ok(());
    }
    ensure_dir_no_symlink(dst)?;
    let mut stack: Vec<(PathBuf, PathBuf, bool, usize)> =
        vec![(src.to_path_buf(), dst.to_path_buf(), true, 0)];
    while let Some((from, to, top, depth)) = stack.pop() {
        if depth > limits.max_depth {
            return Err(Error::msg(format!(
                "backup tree exceeds the safety cap of {} directory levels",
                limits.max_depth
            )));
        }
        for item in std::fs::read_dir(&from)? {
            let item = item?;
            let name = item.file_name();
            if top && exclude_top.iter().any(|excluded| name == *excluded) {
                continue;
            }
            let path = item.path();
            let target = to.join(&name);
            let meta = std::fs::symlink_metadata(&path)?;
            if meta.file_type().is_symlink() {
                report.skipped_files += 1;
            } else if meta.is_dir() {
                ensure_dir_no_symlink(&target)?;
                stack.push((path, target, false, depth + 1));
            } else if meta.is_file() {
                copy_file_limited(&path, &target, report, limits)?;
            } else {
                report.skipped_files += 1;
            }
        }
    }
    Ok(())
}

fn copy_file_counted(src: &Path, dst: &Path, report: &mut BackupReport) -> Result<bool> {
    copy_file_limited(src, dst, report, COPY_LIMITS)
}

/// Copy one regular file without ever overwriting or following the
/// destination: an existing destination (orphan cover, duplicate) is
/// kept and reported; a symlink destination is an error. Returns
/// whether bytes were copied. A failed copy removes its partial file.
fn copy_file_limited(
    src: &Path,
    dst: &Path,
    report: &mut BackupReport,
    limits: CopyLimits,
) -> Result<bool> {
    let meta = match std::fs::symlink_metadata(src) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.into()),
    };
    if meta.file_type().is_symlink() || !meta.is_file() {
        report.skipped_files += 1;
        return Ok(false);
    }
    match std::fs::symlink_metadata(dst) {
        Ok(existing) if existing.file_type().is_symlink() => {
            return Err(Error::msg(format!(
                "refusing to copy onto a symlink destination: {}",
                dst.display()
            )));
        }
        Ok(_) => {
            report.skipped_files += 1;
            report.warnings.push(format!(
                "kept existing file instead of overwriting it: {}",
                dst.display()
            ));
            return Ok(false);
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    check_copy_budget(report, limits, meta.len())?;
    if let Some(parent) = dst.parent().filter(|p| !p.as_os_str().is_empty()) {
        ensure_dir_no_symlink(parent)?;
    }
    let result = (|| -> Result<u64> {
        let mut from = std::fs::File::open(src)?;
        // Re-check after open: the source may have been swapped.
        let opened = from.metadata()?;
        if !opened.is_file() || opened.len() > limits.max_file_bytes {
            return Err(Error::msg(format!(
                "backup source is not a regular file within the size cap: {}",
                src.display()
            )));
        }
        let mut to = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(dst)?;
        let copied = std::io::copy(
            &mut std::io::Read::by_ref(&mut from).take(limits.max_file_bytes + 1),
            &mut to,
        )?;
        if copied > limits.max_file_bytes || report.bytes.saturating_add(copied) > limits.max_bytes
        {
            return Err(Error::msg(
                "backup exceeds the safety size cap while copying",
            ));
        }
        to.sync_all()?;
        Ok(copied)
    })();
    match result {
        Ok(copied) => {
            report.files += 1;
            report.bytes += copied;
            Ok(true)
        }
        Err(error) => {
            let _ = std::fs::remove_file(dst);
            Err(error)
        }
    }
}

/// Absolute path with the existing prefix canonicalized (symlinks
/// resolved) and the not-yet-existing suffix appended lexically, so
/// containment checks work for a destination that does not exist yet.
fn resolved_path(path: &Path) -> PathBuf {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    };
    let mut ancestor = absolute.as_path();
    let mut suffix: Vec<std::ffi::OsString> = Vec::new();
    loop {
        if let Ok(canonical) = ancestor.canonicalize() {
            let mut resolved = canonical;
            for part in suffix.iter().rev() {
                if part == ".." {
                    resolved.pop();
                } else if part != "." {
                    resolved.push(part);
                }
            }
            return resolved;
        }
        match ancestor.file_name() {
            Some(name) => {
                suffix.push(name.to_os_string());
                ancestor = ancestor.parent().unwrap_or_else(|| Path::new("/"));
            }
            None => return absolute,
        }
    }
}

fn read_backup_file(path: &Path) -> Result<Vec<u8>> {
    let meta = std::fs::symlink_metadata(path)
        .map_err(|e| Error::msg(format!("cannot read {}: {e}", path.display())))?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(Error::msg(format!(
            "backup file is not a regular file: {}",
            path.display()
        )));
    }
    read_regular_capped(path, LIBRARY_FILE_CAP)
}

impl Library {
    fn library_snapshot(&self, only: Option<&str>) -> Result<Vec<u8>> {
        let entries: Vec<&Entry> = self
            .entries
            .iter()
            .filter(|entry| only.is_none_or(|id| entry.id == id))
            .collect();
        let mut root = self.root_extra.clone();
        root.insert(
            "schema_version".to_string(),
            Value::Number(SCHEMA_VERSION.into()),
        );
        root.insert("entries".to_string(), serde_json::to_value(entries)?);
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

    /// Export the whole library (or one entry when `only` is set)
    /// plus saves/covers to a new backup directory at `dest`.
    /// `dest` must not exist yet; the backup is staged next to it
    /// and renamed into place, so a failed export leaves nothing
    /// that looks like a complete backup.
    pub fn export_backup(&self, dest: &Path, only: Option<&str>) -> Result<BackupReport> {
        if let Some(id) = only {
            if self.get(id).is_none() {
                return Err(Error::msg(format!("unknown entry '{id}'")));
            }
        }
        if self.entries.len() > MAX_BACKUP_ENTRIES {
            return Err(Error::msg(format!(
                "library exceeds the backup safety cap of {MAX_BACKUP_ENTRIES} entries"
            )));
        }
        // symlink_metadata, not exists(): a dangling symlink at dest
        // is still an existing destination we must not replace.
        if std::fs::symlink_metadata(dest).is_ok() {
            return Err(Error::msg(format!(
                "backup destination already exists: {}",
                dest.display()
            )));
        }
        // Refuse a destination inside the source tree (the export
        // would copy itself, recursively) and one containing it.
        // Symlinked parents are resolved before comparing.
        let resolved_dest = resolved_path(dest);
        let resolved_base = resolved_path(&self.base);
        if resolved_dest.starts_with(&resolved_base) || resolved_base.starts_with(&resolved_dest) {
            return Err(Error::msg(format!(
                "backup destination {} is inside the VaultPlay library folder {}; choose a folder outside it",
                dest.display(),
                self.base.display()
            )));
        }
        let parent = dest
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        ensure_dir_0700(parent)?;
        // Unique staging name; never reuse a pre-planted path/link.
        let mut staging = None;
        for _ in 0..100 {
            let n = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let candidate = parent.join(format!(
                ".vaultplay-backup-{}-{}-{n}",
                std::process::id(),
                now_secs()
            ));
            if std::fs::symlink_metadata(&candidate).is_err() {
                staging = Some(candidate);
                break;
            }
        }
        let staging = staging
            .ok_or_else(|| Error::msg("could not find a free backup staging path".to_string()))?;
        let result = self.export_backup_into(&staging, only);
        match result {
            Ok(mut report) => {
                // Re-check at rename time: dest may have appeared
                // (or been planted as a symlink) during the copy.
                if std::fs::symlink_metadata(dest).is_ok() {
                    let _ = std::fs::remove_dir_all(&staging);
                    return Err(Error::msg(format!(
                        "backup destination already exists: {}",
                        dest.display()
                    )));
                }
                if let Err(error) = std::fs::rename(&staging, dest) {
                    let _ = std::fs::remove_dir_all(&staging);
                    return Err(error.into());
                }
                report.path = dest.to_path_buf();
                Ok(report)
            }
            Err(error) => {
                let _ = std::fs::remove_dir_all(&staging);
                Err(error)
            }
        }
    }

    fn export_backup_into(&self, staging: &Path, only: Option<&str>) -> Result<BackupReport> {
        ensure_dir_no_symlink(staging)?;
        let entries: Vec<&Entry> = self
            .entries
            .iter()
            .filter(|entry| only.is_none_or(|id| entry.id == id))
            .collect();
        let mut report = BackupReport {
            path: staging.to_path_buf(),
            entries: entries.len(),
            ..BackupReport::default()
        };
        let manifest = serde_json::json!({
            "format": BACKUP_FORMAT,
            "version": BACKUP_VERSION,
            "created": now_secs(),
            "source_base": self.base.to_string_lossy(),
            "entries": entries.iter().map(|entry| entry.id.clone()).collect::<Vec<_>>(),
        });
        let mut manifest_bytes = serde_json::to_vec_pretty(&manifest)?;
        manifest_bytes.push(b'\n');
        for (name, bytes) in [
            ("manifest.json", manifest_bytes),
            ("library.json", self.library_snapshot(only)?),
        ] {
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(staging.join(name))?;
            file.write_all(&bytes)?;
            file.sync_all()?;
        }

        // Covers belonging to exported entries only, exact names,
        // each destination name copied at most once.
        let covers = self.covers_dir();
        let mut copied_cover_names: HashSet<std::ffi::OsString> = HashSet::new();
        for entry in &entries {
            for name in cover_file_names(&entry.id) {
                if copied_cover_names.insert(name.clone().into()) {
                    copy_file_counted(
                        &covers.join(&name),
                        &staging.join("covers").join(&name),
                        &mut report,
                    )?;
                }
            }
            if let Some(cover) = &entry.cover {
                let cover = PathBuf::from(cover);
                if cover.starts_with(&covers) {
                    if let Some(name) = cover.file_name() {
                        if copied_cover_names.insert(name.to_os_string()) {
                            copy_file_counted(
                                &cover,
                                &staging.join("covers").join(name),
                                &mut report,
                            )?;
                        }
                    }
                }
            }
        }

        for entry in &entries {
            let profile = self.profile_dir(entry);
            let target = staging.join("profiles").join(&entry.profile);
            for (tree, exclude) in SAVE_TREES {
                copy_tree(
                    &profile.join(tree),
                    &target.join(tree),
                    exclude,
                    &mut report,
                )?;
            }
            for registry in REGISTRY_FILES {
                copy_file_counted(&profile.join(registry), &target.join(registry), &mut report)?;
            }
        }
        Ok(report)
    }

    /// Restore a backup by merging it into this library: grouping
    /// profiles and entries that do not exist locally are added with
    /// their covers and saves; entries whose id or isolated profile
    /// already exists are skipped and local data is never
    /// overwritten. Settings of the current library are kept.
    pub fn import_backup(&mut self, src: &Path) -> Result<BackupReport> {
        match std::fs::symlink_metadata(src) {
            Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => {
                return Err(Error::msg(format!(
                    "backup source is not a real folder: {}",
                    src.display()
                )));
            }
            Ok(_) => {}
            Err(e) => {
                return Err(Error::msg(format!(
                    "cannot read backup folder {}: {e}",
                    src.display()
                )));
            }
        }
        // Destination containers must be real directories, never
        // symlinks redirecting the restore outside the library.
        for container in [self.base.join("profiles"), self.covers_dir()] {
            if let Ok(meta) = std::fs::symlink_metadata(&container) {
                if meta.file_type().is_symlink() || !meta.is_dir() {
                    return Err(Error::msg(format!(
                        "refusing to import through a symlink destination: {}",
                        container.display()
                    )));
                }
            }
        }
        let manifest_bytes = read_backup_file(&src.join("manifest.json"))
            .map_err(|e| Error::msg(format!("not a VaultPlay backup (manifest.json): {e}")))?;
        let manifest: Value = serde_json::from_slice(&manifest_bytes).map_err(|e| {
            Error::msg(format!(
                "not a VaultPlay backup (manifest.json is invalid JSON: {e})"
            ))
        })?;
        if manifest.get("format").and_then(Value::as_str) != Some(BACKUP_FORMAT) {
            return Err(Error::msg("not a VaultPlay backup (bad manifest format)"));
        }
        let version = manifest.get("version").and_then(Value::as_u64).unwrap_or(0);
        if version == 0 || version > BACKUP_VERSION {
            return Err(Error::msg(format!(
                "unsupported backup version {version} (supported: 1..={BACKUP_VERSION})"
            )));
        }
        if let Some(listed) = manifest.get("entries") {
            let listed = listed.as_array().ok_or_else(|| {
                Error::msg("not a VaultPlay backup (manifest entries is not a list)")
            })?;
            if listed.len() > MAX_BACKUP_ENTRIES || listed.iter().any(|id| id.as_str().is_none()) {
                return Err(Error::msg(
                    "not a VaultPlay backup (manifest entries is malformed or too large)",
                ));
            }
        }
        let source_base = manifest
            .get("source_base")
            .and_then(Value::as_str)
            .map(PathBuf::from);
        let library_bytes = read_backup_file(&src.join("library.json"))
            .map_err(|e| Error::msg(format!("not a VaultPlay backup (library.json): {e}")))?;
        let root: Value = serde_json::from_slice(&library_bytes).map_err(|e| {
            Error::msg(format!(
                "not a VaultPlay backup (library.json is invalid JSON: {e})"
            ))
        })?;
        let root = root
            .as_object()
            .ok_or_else(|| Error::msg("not a VaultPlay backup (library.json is not an object)"))?;
        let profile_items = root
            .get("profiles")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                Error::msg("not a VaultPlay backup (library.json profiles is not a list)")
            })?;
        let entry_items = root
            .get("entries")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                Error::msg("not a VaultPlay backup (library.json entries is not a list)")
            })?;
        if entry_items.len() > MAX_BACKUP_ENTRIES || profile_items.len() > MAX_BACKUP_ENTRIES {
            return Err(Error::msg(format!(
                "backup exceeds the safety cap of {MAX_BACKUP_ENTRIES} entries/profiles"
            )));
        }

        let mut report = BackupReport {
            path: src.to_path_buf(),
            ..BackupReport::default()
        };
        // Strict per-item parse, same as library.json: repairs and
        // rejections are surfaced as warnings, never silently dropped.
        let mut new_profiles: Vec<Profile> = Vec::new();
        for item in profile_items {
            let mut notices = Vec::new();
            match parse_profile(item, &mut notices) {
                Ok(profile) => {
                    report.warnings.extend(notices);
                    if self.profile(&profile.id).is_none()
                        && !new_profiles.iter().any(|p| p.id == profile.id)
                    {
                        new_profiles.push(profile);
                    }
                }
                Err(reason) => report.warnings.push(format!(
                    "skipped a grouping profile in the backup: {reason}"
                )),
            }
        }
        let known_profiles: Vec<Profile> = self
            .profiles
            .iter()
            .cloned()
            .chain(new_profiles.iter().cloned())
            .collect();
        let mut backup_entries: Vec<Entry> = Vec::new();
        for item in entry_items {
            let mut notices = Vec::new();
            match parse_entry(item, &known_profiles, false, &mut notices) {
                Ok(entry) => {
                    report.warnings.extend(notices);
                    backup_entries.push(entry);
                }
                Err(reason) => {
                    report.skipped_entries += 1;
                    report
                        .warnings
                        .push(format!("skipped an entry in the backup: {reason}"));
                }
            }
        }

        let mut imported: Vec<Entry> = Vec::new();
        let mut copied_profiles: Vec<PathBuf> = Vec::new();
        let mut copied_covers: Vec<PathBuf> = Vec::new();
        let result = (|| -> Result<()> {
            for mut entry in backup_entries {
                let profile_dest = self.base.join("profiles").join(&entry.profile);
                let conflict = self.get(&entry.id).is_some()
                    || self.entries.iter().any(|e| e.profile == entry.profile)
                    || imported
                        .iter()
                        .any(|e| e.id == entry.id || e.profile == entry.profile)
                    // symlink_metadata: a dangling symlink profile is
                    // still an existing destination, never overwritten.
                    || std::fs::symlink_metadata(&profile_dest).is_ok();
                if conflict {
                    report.skipped_entries += 1;
                    continue;
                }
                // Paths recorded against the source base move to this
                // base; the source executable path is kept as-is (it
                // may legitimately be missing on this machine).
                if let Some(source_base) = &source_base {
                    for slot in [&mut entry.installed_exe, &mut entry.cover] {
                        if let Some(value) = slot.as_deref() {
                            if let Ok(rel) = Path::new(value).strip_prefix(source_base) {
                                *slot = Some(self.base.join(rel).to_string_lossy().into_owned());
                            }
                        }
                    }
                }
                for name in cover_file_names(&entry.id) {
                    let from = src.join("covers").join(&name);
                    if std::fs::symlink_metadata(&from).is_ok() {
                        let to = self.covers_dir().join(&name);
                        // Orphan covers are kept, not overwritten, and
                        // only files we actually created join rollback.
                        if copy_file_counted(&from, &to, &mut report)? {
                            copied_covers.push(to);
                        }
                    }
                }
                let from = src.join("profiles").join(&entry.profile);
                if std::fs::symlink_metadata(&from).is_ok() {
                    // Register rollback BEFORE copying: a failure
                    // midway must not leave a half-imported profile.
                    copied_profiles.push(profile_dest.clone());
                    copy_tree(&from, &profile_dest, &[], &mut report)?;
                }
                imported.push(entry);
            }
            report.entries = imported.len();
            // A fully skipped import must not save: no library write,
            // and grouping profiles only land when an imported entry
            // actually references them.
            if !imported.is_empty() {
                let used_profiles: Vec<Profile> = new_profiles
                    .into_iter()
                    .filter(|profile| {
                        imported
                            .iter()
                            .any(|entry| entry.sandbox_profile == profile.id)
                    })
                    .collect();
                self.transact(|lib| {
                    lib.profiles.extend(used_profiles);
                    lib.entries.extend(imported);
                    Ok(())
                })?;
            }
            Ok(())
        })();
        if let Err(error) = result {
            // Full rollback of everything this import created, so a
            // failed restore leaves no half-imported profiles/covers.
            for profile in copied_profiles {
                let _ = std::fs::remove_dir_all(profile);
            }
            for cover in copied_covers {
                let _ = std::fs::remove_file(cover);
            }
            return Err(error);
        }
        Ok(report)
    }

    /// Prepare a reinstall that keeps the isolated profile (saves,
    /// settings, prefix): only the installed-executable pointer is
    /// cleared, so the primary action becomes Install again and the
    /// setup runs over the existing profile. Nothing on disk inside
    /// the profile is deleted.
    pub fn prepare_reinstall(&mut self, id: &str) -> Result<Entry> {
        let entry = self
            .get(id)
            .cloned()
            .ok_or_else(|| Error::msg(format!("unknown entry '{id}'")))?;
        if entry.kind != "setup" {
            return Err(Error::msg(format!(
                "'{}' was not added from a setup executable, so there is nothing to reinstall; its profile and saves are untouched",
                entry.name
            )));
        }
        self.set_installed_exe(id, None)?;
        Ok(self.get(id).cloned().expect("entry still exists"))
    }
}

fn cover_file_names(id: &str) -> Vec<String> {
    let mut names: Vec<String> = ["jpg", "jpeg", "png", "webp", "ico"]
        .iter()
        .map(|ext| format!("{id}.{ext}"))
        .collect();
    names.push(format!("{id}-steam.jpg"));
    names.push(format!("{id}-icon.ico"));
    names.push(format!("{id}-icon.png"));
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "vaultplay-backup-{tag}-{}-{}",
            std::process::id(),
            now_secs()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn library_with_game(base: &Path) -> Library {
        let mut lib = Library::open(base.to_path_buf()).unwrap();
        let mut entry = Entry {
            id: "game".to_string(),
            name: "Game".to_string(),
            profile: "game".to_string(),
            source_exe: "/games/setup.exe".to_string(),
            kind: "setup".to_string(),
            installed_exe: Some(
                base.join(
                    "profiles/game/home/proton-compat/pfx/drive_c/Program Files/Game/game.exe",
                )
                .to_string_lossy()
                .into_owned(),
            ),
            ..Entry::default()
        };
        entry.sandbox_profile = lib.profiles[0].id.clone();
        entry.instance_inputs = vec![vec![
            INPUT_AUTO_CONTROLLERS.to_string(),
            INPUT_SEAT.to_string(),
        ]];
        entry.instance_layout = "auto".to_string();
        lib.entries.push(entry);
        lib.save().unwrap();
        let profile = base.join("profiles/game");
        let save =
            profile.join("home/proton-compat/pfx/drive_c/users/sandbox/Documents/Game/save.dat");
        std::fs::create_dir_all(save.parent().unwrap()).unwrap();
        std::fs::write(&save, b"save-data").unwrap();
        let installed = profile.join("home/proton-compat/pfx/drive_c/Program Files/Game/game.exe");
        std::fs::create_dir_all(installed.parent().unwrap()).unwrap();
        std::fs::write(&installed, b"MZ-game").unwrap();
        std::fs::create_dir_all(profile.join("home/proton-compat/pfx")).unwrap();
        std::fs::write(profile.join("home/proton-compat/pfx/user.reg"), b"registry").unwrap();
        std::fs::create_dir_all(profile.join("work")).unwrap();
        std::fs::write(profile.join("work/config.ini"), b"config").unwrap();
        std::fs::create_dir_all(base.join("covers")).unwrap();
        std::fs::write(base.join("covers/game.jpg"), b"cover").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("/etc/passwd", profile.join("work/escape")).unwrap();
        lib
    }

    #[test]
    fn export_import_roundtrip_restores_saves_without_installed_game() {
        let root = temp_dir("roundtrip");
        let source = root.join("source");
        let lib = library_with_game(&source);
        let dest = root.join("backup");
        let report = lib.export_backup(&dest, None).unwrap();
        assert_eq!(report.entries, 1);
        assert!(report.skipped_files >= 1, "symlink must be skipped");
        assert!(dest
            .join("profiles/game/home/proton-compat/pfx/drive_c/users/sandbox/Documents/Game/save.dat")
            .exists());
        assert!(dest
            .join("profiles/game/home/proton-compat/pfx/user.reg")
            .exists());
        assert!(dest.join("profiles/game/work/config.ini").exists());
        assert!(dest.join("covers/game.jpg").exists());
        assert!(
            !dest
                .join("profiles/game/home/proton-compat/pfx/drive_c/Program Files")
                .exists(),
            "installed game must not be copied"
        );
        assert!(!dest.join("profiles/game/work/escape").exists());

        let target = root.join("target");
        let mut restored = Library::open(target.clone()).unwrap();
        let report = restored.import_backup(&dest).unwrap();
        assert_eq!(report.entries, 1);
        assert_eq!(report.skipped_entries, 0);
        let entry = restored.get("game").expect("entry imported");
        assert!(
            entry
                .installed_exe
                .as_deref()
                .is_some_and(|path| path.starts_with(target.to_string_lossy().as_ref())),
            "installed_exe must be rebased: {:?}",
            entry.installed_exe
        );
        assert_eq!(
            std::fs::read(
                target.join("profiles/game/home/proton-compat/pfx/drive_c/users/sandbox/Documents/Game/save.dat")
            )
            .unwrap(),
            b"save-data"
        );
        assert!(target.join("covers/game.jpg").exists());

        // Second import is a no-op merge, never an overwrite.
        let report = restored.import_backup(&dest).unwrap();
        assert_eq!(report.entries, 0);
        assert_eq!(report.skipped_entries, 1);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn export_refuses_existing_destination_and_unknown_entry() {
        let root = temp_dir("refuse");
        let lib = library_with_game(&root.join("source"));
        let dest = root.join("backup");
        std::fs::create_dir_all(&dest).unwrap();
        assert!(lib.export_backup(&dest, None).is_err());
        assert!(lib
            .export_backup(&root.join("other"), Some("nope"))
            .is_err());
        assert!(lib.export_backup(&root.join("one"), Some("game")).is_ok());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn import_refuses_non_backup() {
        let root = temp_dir("nonbackup");
        let mut lib = Library::open(root.join("base")).unwrap();
        assert!(lib.import_backup(&root).is_err());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn prepare_reinstall_keeps_profile_and_saves() {
        let root = temp_dir("reinstall");
        let base = root.join("base");
        let mut lib = library_with_game(&base);
        let entry = lib.prepare_reinstall("game").unwrap();
        assert!(entry.installed_exe.is_none());
        assert!(base
            .join("profiles/game/home/proton-compat/pfx/drive_c/users/sandbox/Documents/Game/save.dat")
            .exists());
        assert!(base
            .join("profiles/game/home/proton-compat/pfx/drive_c/Program Files/Game/game.exe")
            .exists());
        // A direct game entry has nothing to reinstall.
        lib.entries[0].kind = "game".to_string();
        assert!(lib.prepare_reinstall("game").is_err());
        let _ = std::fs::remove_dir_all(root);
    }
    #[test]
    fn export_refuses_inside_source_and_symlink_destination() {
        let root = temp_dir("inside");
        let base = root.join("source");
        let lib = library_with_game(&base);
        // Inside the library tree: would copy itself recursively.
        assert!(lib.export_backup(&base.join("backup"), None).is_err());
        assert!(lib
            .export_backup(&base.join("profiles/game/backup"), None)
            .is_err());
        // Parent symlink resolving inside the library.
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&base, root.join("link-to-base")).unwrap();
            assert!(lib
                .export_backup(&root.join("link-to-base/backup"), None)
                .is_err());
            // Dangling symlink at the destination itself.
            std::os::unix::fs::symlink(root.join("nowhere"), root.join("dangling")).unwrap();
            assert!(lib.export_backup(&root.join("dangling"), None).is_err());
            assert!(std::fs::symlink_metadata(root.join("dangling"))
                .unwrap()
                .file_type()
                .is_symlink());
        }
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn import_keeps_orphan_cover_and_skipped_import_does_not_save() {
        let root = temp_dir("orphan");
        let lib = library_with_game(&root.join("source"));
        let dest = root.join("backup");
        lib.export_backup(&dest, None).unwrap();

        let target = root.join("target");
        let mut restored = Library::open(target.clone()).unwrap();
        restored.save().unwrap();
        // Orphan cover with no entry: never overwritten by import.
        std::fs::create_dir_all(target.join("covers")).unwrap();
        std::fs::write(target.join("covers/game.jpg"), b"orphan").unwrap();
        let report = restored.import_backup(&dest).unwrap();
        assert_eq!(report.entries, 1);
        assert_eq!(
            std::fs::read(target.join("covers/game.jpg")).unwrap(),
            b"orphan"
        );
        assert!(
            report.warnings.iter().any(|w| w.contains("kept existing")),
            "orphan keep must be surfaced: {:?}",
            report.warnings
        );

        // Second import: everything skipped, library file untouched.
        let before = std::fs::read(target.join("library.json")).unwrap();
        let report = restored.import_backup(&dest).unwrap();
        assert_eq!(report.entries, 0);
        assert_eq!(report.skipped_entries, 1);
        assert_eq!(
            std::fs::read(target.join("library.json")).unwrap(),
            before,
            "skipped import must not save"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[cfg(unix)]
    #[test]
    fn import_failure_rolls_back_profiles_and_covers() {
        let root = temp_dir("rollback");
        let lib = library_with_game(&root.join("source"));
        let dest = root.join("backup");
        lib.export_backup(&dest, None).unwrap();
        // Add a second entry whose cover destination is a symlink:
        // importing it must fail and roll back the first entry too.
        let library_json = dest.join("library.json");
        let mut root_value: Value =
            serde_json::from_slice(&std::fs::read(&library_json).unwrap()).unwrap();
        let mut second = root_value["entries"][0].clone();
        second["id"] = Value::String("game2".to_string());
        second["profile"] = Value::String("game2".to_string());
        root_value["entries"].as_array_mut().unwrap().push(second);
        std::fs::write(
            &library_json,
            serde_json::to_vec_pretty(&root_value).unwrap(),
        )
        .unwrap();
        std::fs::write(dest.join("covers/game2.jpg"), b"cover2").unwrap();
        std::fs::create_dir_all(dest.join("profiles/game2/work")).unwrap();
        std::fs::write(dest.join("profiles/game2/work/config.ini"), b"config2").unwrap();

        let target = root.join("target");
        let mut restored = Library::open(target.clone()).unwrap();
        restored.save().unwrap();
        let before = std::fs::read(target.join("library.json")).unwrap();
        std::fs::create_dir_all(target.join("covers")).unwrap();
        std::os::unix::fs::symlink("/etc/passwd", target.join("covers/game2.jpg")).unwrap();
        assert!(restored.import_backup(&dest).is_err());
        assert!(
            !target.join("profiles/game").exists(),
            "profile rolled back"
        );
        assert!(!target.join("profiles/game2").exists());
        assert!(
            !target.join("covers/game.jpg").exists(),
            "cover rolled back"
        );
        assert_eq!(std::fs::read(target.join("library.json")).unwrap(), before);
        assert!(restored.get("game").is_none());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn import_surfaces_parse_and_repair_warnings() {
        let root = temp_dir("warnings");
        let lib = library_with_game(&root.join("source"));
        let dest = root.join("backup");
        lib.export_backup(&dest, None).unwrap();
        let library_json = dest.join("library.json");
        let mut root_value: Value =
            serde_json::from_slice(&std::fs::read(&library_json).unwrap()).unwrap();
        // Repairable: unknown category. Unparseable: no source_exe.
        root_value["entries"][0]["category"] = Value::String("Nope".to_string());
        root_value["entries"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!({"id": "broken", "name": "Broken", "profile": "broken"}));
        std::fs::write(
            &library_json,
            serde_json::to_vec_pretty(&root_value).unwrap(),
        )
        .unwrap();

        let mut restored = Library::open(root.join("target")).unwrap();
        let report = restored.import_backup(&dest).unwrap();
        assert_eq!(report.entries, 1);
        assert_eq!(report.skipped_entries, 1);
        assert!(
            report.warnings.iter().any(|w| w.contains("category")),
            "repair surfaced: {:?}",
            report.warnings
        );
        assert!(
            report.warnings.iter().any(|w| w.contains("broken")),
            "parse rejection surfaced: {:?}",
            report.warnings
        );

        // Malformed structure is an error, not a silent empty import.
        root_value["entries"] = Value::String("nope".to_string());
        std::fs::write(
            &library_json,
            serde_json::to_vec_pretty(&root_value).unwrap(),
        )
        .unwrap();
        let mut restored = Library::open(root.join("target2")).unwrap();
        assert!(restored.import_backup(&dest).is_err());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn copy_caps_bound_files_bytes_and_depth() {
        let root = temp_dir("caps");
        let src = root.join("src");
        std::fs::create_dir_all(src.join("a/b/c")).unwrap();
        std::fs::write(src.join("one.bin"), vec![0u8; 64]).unwrap();
        std::fs::write(src.join("two.bin"), vec![0u8; 64]).unwrap();
        std::fs::write(src.join("a/b/c/deep.bin"), b"x").unwrap();

        let mut report = BackupReport::default();
        let limits = CopyLimits {
            max_files: 1,
            max_bytes: 1024,
            max_file_bytes: 1024,
            max_depth: 64,
        };
        assert!(copy_tree_limited(&src, &root.join("out1"), &[], &mut report, limits).is_err());

        let mut report = BackupReport::default();
        let limits = CopyLimits {
            max_files: 100,
            max_bytes: 100,
            max_file_bytes: 1024,
            max_depth: 64,
        };
        assert!(copy_tree_limited(&src, &root.join("out2"), &[], &mut report, limits).is_err());

        let mut report = BackupReport::default();
        let limits = CopyLimits {
            max_files: 100,
            max_bytes: 1024,
            max_file_bytes: 1024,
            max_depth: 1,
        };
        assert!(copy_tree_limited(&src, &root.join("out3"), &[], &mut report, limits).is_err());

        // Symlink destination directory is refused outright.
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&src, root.join("link-out")).unwrap();
            let mut report = BackupReport::default();
            assert!(
                copy_tree_limited(&src, &root.join("link-out"), &[], &mut report, COPY_LIMITS)
                    .is_err()
            );
        }
        let _ = std::fs::remove_dir_all(root);
    }
}
