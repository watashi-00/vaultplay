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

use super::*;

pub const BACKUP_FORMAT: &str = "vaultplay-backup";
pub const BACKUP_VERSION: u64 = 1;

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

fn copy_tree(
    src: &Path,
    dst: &Path,
    exclude_top: &[&str],
    report: &mut BackupReport,
) -> Result<()> {
    let meta = match std::fs::symlink_metadata(src) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        report.skipped_files += 1;
        return Ok(());
    }
    ensure_dir_0700(dst)?;
    let mut stack: Vec<(PathBuf, PathBuf, bool)> =
        vec![(src.to_path_buf(), dst.to_path_buf(), true)];
    while let Some((from, to, top)) = stack.pop() {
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
                ensure_dir_0700(&target)?;
                stack.push((path, target, false));
            } else if meta.is_file() {
                if let Some(parent) = target.parent() {
                    ensure_dir_0700(parent)?;
                }
                let copied = std::fs::copy(&path, &target)?;
                report.files += 1;
                report.bytes += copied;
            } else {
                report.skipped_files += 1;
            }
        }
    }
    Ok(())
}

fn copy_file_counted(src: &Path, dst: &Path, report: &mut BackupReport) -> Result<()> {
    let meta = match std::fs::symlink_metadata(src) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    if meta.file_type().is_symlink() || !meta.is_file() {
        report.skipped_files += 1;
        return Ok(());
    }
    if let Some(parent) = dst.parent() {
        ensure_dir_0700(parent)?;
    }
    report.bytes += std::fs::copy(src, dst)?;
    report.files += 1;
    Ok(())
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
        if dest.exists() {
            return Err(Error::msg(format!(
                "backup destination already exists: {}",
                dest.display()
            )));
        }
        let parent = dest
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        ensure_dir_0700(parent)?;
        let staging = parent.join(format!(
            ".vaultplay-backup-{}-{}",
            std::process::id(),
            now_secs()
        ));
        if staging.exists() {
            return Err(Error::msg(format!(
                "backup staging path already exists: {}",
                staging.display()
            )));
        }
        let result = self.export_backup_into(&staging, only);
        match result {
            Ok(mut report) => {
                std::fs::rename(&staging, dest)?;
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
        ensure_dir_0700(staging)?;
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
        std::fs::write(staging.join("manifest.json"), manifest_bytes)?;
        std::fs::write(staging.join("library.json"), self.library_snapshot(only)?)?;

        // Covers belonging to exported entries only, exact names.
        let covers = self.covers_dir();
        for entry in &entries {
            for name in cover_file_names(&entry.id) {
                copy_file_counted(
                    &covers.join(&name),
                    &staging.join("covers").join(&name),
                    &mut report,
                )?;
            }
            if let Some(cover) = &entry.cover {
                let cover = PathBuf::from(cover);
                if cover.starts_with(&covers) {
                    if let Some(name) = cover.file_name() {
                        copy_file_counted(&cover, &staging.join("covers").join(name), &mut report)?;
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
        let manifest_bytes = read_regular_capped(&src.join("manifest.json"), LIBRARY_FILE_CAP)
            .map_err(|e| Error::msg(format!("not a VaultPlay backup (manifest.json): {e}")))?;
        let manifest: Value = serde_json::from_slice(&manifest_bytes)?;
        if manifest.get("format").and_then(Value::as_str) != Some(BACKUP_FORMAT) {
            return Err(Error::msg("not a VaultPlay backup (bad manifest format)"));
        }
        let version = manifest.get("version").and_then(Value::as_u64).unwrap_or(0);
        if version == 0 || version > BACKUP_VERSION {
            return Err(Error::msg(format!(
                "unsupported backup version {version} (supported: 1..={BACKUP_VERSION})"
            )));
        }
        let source_base = manifest
            .get("source_base")
            .and_then(Value::as_str)
            .map(PathBuf::from);
        let library_bytes = read_regular_capped(&src.join("library.json"), LIBRARY_FILE_CAP)?;
        let root: Value = serde_json::from_slice(&library_bytes)?;
        let backup_profiles: Vec<Profile> = root
            .get("profiles")
            .cloned()
            .map(serde_json::from_value)
            .transpose()?
            .unwrap_or_default();
        let backup_entries: Vec<Entry> = root
            .get("entries")
            .cloned()
            .map(serde_json::from_value)
            .transpose()?
            .unwrap_or_default();

        let mut report = BackupReport {
            path: src.to_path_buf(),
            ..BackupReport::default()
        };
        let mut new_profiles: Vec<Profile> = Vec::new();
        for profile in backup_profiles {
            if valid_id(&profile.id)
                && !profile.name.trim().is_empty()
                && self.profile(&profile.id).is_none()
                && !new_profiles.iter().any(|p| p.id == profile.id)
            {
                new_profiles.push(profile);
            }
        }
        let mut imported: Vec<Entry> = Vec::new();
        let mut copied_profiles: Vec<PathBuf> = Vec::new();
        let mut copied_covers: Vec<PathBuf> = Vec::new();
        let result = (|| -> Result<()> {
            for mut entry in backup_entries {
                let conflict = !valid_id(&entry.id)
                    || !valid_id(&entry.profile)
                    || self.get(&entry.id).is_some()
                    || self.entries.iter().any(|e| e.profile == entry.profile)
                    || imported
                        .iter()
                        .any(|e| e.id == entry.id || e.profile == entry.profile)
                    || self.base.join("profiles").join(&entry.profile).exists()
                    || !(self.profile(&entry.sandbox_profile).is_some()
                        || new_profiles.iter().any(|p| p.id == entry.sandbox_profile));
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
                    if from.exists() {
                        let to = self.covers_dir().join(&name);
                        copy_file_counted(&from, &to, &mut report)?;
                        copied_covers.push(to);
                    }
                }
                let from = src.join("profiles").join(&entry.profile);
                let to = self.base.join("profiles").join(&entry.profile);
                if from.exists() {
                    copy_tree(&from, &to, &[], &mut report)?;
                    copied_profiles.push(to);
                }
                imported.push(entry);
            }
            report.entries = imported.len();
            if !imported.is_empty() || !new_profiles.is_empty() {
                self.transact(|lib| {
                    lib.profiles.extend(new_profiles);
                    lib.entries.extend(imported);
                    Ok(())
                })?;
            }
            Ok(())
        })();
        if let Err(error) = result {
            // Roll back copied data so a failed restore leaves no
            // half-imported profiles/covers behind.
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
}
