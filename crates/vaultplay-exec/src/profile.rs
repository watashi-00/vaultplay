//! Split from the former single-file executor; see `lib.rs`.

use super::{
    env_nonempty, err, fs, io_err, io_error, lock_profile, running_scopes, OpenOptionsExt, Path,
    PathBuf, PermissionsExt, Read, Result, Write,
};

/// Data directory: `$SANDBOX_MANAGER_HOME` or `~/.local/share/sandbox-manager`.
/// May be empty/relative when the environment is broken; every entry point
/// that touches disk rejects a non-absolute base instead of resolving it
/// against the current directory.
pub fn base_dir() -> PathBuf {
    if let Some(dir) = env_nonempty("SANDBOX_MANAGER_HOME") {
        return PathBuf::from(dir);
    }
    match env_nonempty("HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
    {
        Some(home) => home.join(".local/share/sandbox-manager"),
        None => PathBuf::new(),
    }
}

pub(crate) fn require_absolute_base(base: &Path) -> Result<()> {
    if base.is_absolute() {
        Ok(())
    } else {
        err(format!(
            "sandbox base directory must be absolute (got {:?}); set HOME or              SANDBOX_MANAGER_HOME to an absolute path",
            base.display().to_string()
        ))
    }
}

/// Profile names: `^[A-Za-z0-9][A-Za-z0-9_.-]{0,63}$`, no `..`, no trailing
/// dot. Manual check, no regex dependency.
pub fn validate_profile_name(name: &str) -> Result<()> {
    let bytes = name.as_bytes();
    let ok = !bytes.is_empty()
        && bytes.len() <= 64
        && bytes[0].is_ascii_alphanumeric()
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
        && !name.contains("..")
        && !name.ends_with('.');
    if ok {
        Ok(())
    } else {
        err(format!(
            "invalid profile name {name:?}: use 1-64 chars, start alphanumeric, \
             then [A-Za-z0-9_.-], no \"..\", no trailing dot"
        ))
    }
}

pub(crate) fn reject_symlink(path: &Path, what: &str) -> Result<()> {
    if let Ok(md) = fs::symlink_metadata(path) {
        if md.file_type().is_symlink() {
            return err(format!(
                "{what} is a symlink, refusing to follow it: {}",
                path.display()
            ));
        }
    }
    Ok(())
}

/// `<base>/profiles/<name>`, validated. Rejects a symlinked `profiles` dir
/// or profile dir so a planted link cannot redirect profile data (or a
/// recursive delete) outside the base. The base itself is operator
/// configuration (`SANDBOX_MANAGER_HOME`) and is trusted as given.
pub fn profile_dir(base: &Path, name: &str) -> Result<PathBuf> {
    validate_profile_name(name)?;
    reject_symlink(&base.join("profiles"), "profiles directory")?;
    let dir = base.join("profiles").join(name);
    reject_symlink(&dir, "profile directory")?;
    Ok(dir)
}

pub(crate) fn create_dir_0700(path: &Path) -> Result<()> {
    reject_symlink(path, "profile path")?;
    if let Err(e) = fs::create_dir_all(path) {
        return io_err("cannot create directory", path, &e);
    }
    // Tighten even pre-existing dirs: profiles created by older versions
    // followed the umask (775). Only the profile skeleton is chmodded,
    // never user content inside home/work.
    if let Err(e) = fs::set_permissions(path, fs::Permissions::from_mode(0o700)) {
        return io_err("cannot set 0700 on directory", path, &e);
    }
    Ok(())
}

/// Create the profile skeleton (home, work, the steamapps game-drive
/// layout Proton validates, proton-compat and steam-client) with 0700.
/// Idempotent; refuses symlinked components instead of following them.
pub fn ensure_profile(base: &Path, name: &str) -> Result<PathBuf> {
    require_absolute_base(base)?;
    let dir = profile_dir(base, name)?;
    create_dir_0700(&base.join("profiles"))?;
    for sub in [
        "",
        "home",
        "work",
        "work/steamapps",
        "work/steamapps/common",
        "work/steamapps/common/game",
        "home/proton-compat",
        "home/steam-client",
    ] {
        create_dir_0700(&dir.join(sub))?;
    }
    ensure_machine_id(&dir)?;
    Ok(dir)
}

/// Stable synthetic machine-id for one isolated profile. It is random,
/// profile-local and never derived from the host /etc/machine-id.
pub(crate) fn ensure_machine_id(profile: &Path) -> Result<PathBuf> {
    let path = profile.join(".machine-id");
    reject_symlink(&path, "synthetic machine-id")?;
    if path.is_file() {
        let value = fs::read_to_string(&path).unwrap_or_default();
        if valid_machine_id(value.trim()) {
            return Ok(path);
        }
    }
    let mut bytes = [0u8; 16];
    let mut random = fs::File::open("/dev/urandom").map_err(|e| {
        io_error(
            "cannot open randomness for machine-id",
            Path::new("/dev/urandom"),
            &e,
        )
    })?;
    random.read_exact(&mut bytes).map_err(|e| {
        io_error(
            "cannot read randomness for machine-id",
            Path::new("/dev/urandom"),
            &e,
        )
    })?;
    let value = bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
    let tmp = profile.join(format!(".machine-id.tmp-{}", std::process::id()));
    {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)
            .map_err(|e| io_error("cannot create synthetic machine-id", &tmp, &e))?;
        file.write_all(
            format!(
                "{value}
"
            )
            .as_bytes(),
        )
        .map_err(|e| io_error("cannot write synthetic machine-id", &tmp, &e))?;
        file.sync_all()
            .map_err(|e| io_error("cannot sync synthetic machine-id", &tmp, &e))?;
    }
    fs::rename(&tmp, &path)
        .map_err(|e| io_error("cannot install synthetic machine-id", &path, &e))?;
    Ok(path)
}

pub(crate) fn valid_machine_id(value: &str) -> bool {
    value.len() == 32 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

pub(crate) fn synthetic_machine_id(profile: &Path) -> Option<PathBuf> {
    let path = profile.join(".machine-id");
    let meta = fs::symlink_metadata(&path).ok()?;
    if !meta.is_file() || meta.file_type().is_symlink() {
        return None;
    }
    let value = fs::read_to_string(&path).ok()?;
    valid_machine_id(value.trim()).then_some(path)
}

pub(crate) fn dir_size(path: &Path) -> u64 {
    // Walk without following symlinks: a planted link must not make the
    // size (or anything else) read outside the profile.
    let mut total: u64 = 0;
    let mut stack = vec![path.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let entries = match fs::read_dir(&dir) {
            Ok(e) => e,
            Err(_) => continue,
        };
        for entry in entries.flatten() {
            let file_type = match entry.file_type() {
                Ok(t) => t,
                Err(_) => continue,
            };
            if file_type.is_symlink() {
                continue;
            } else if file_type.is_dir() {
                stack.push(entry.path());
            } else if let Ok(md) = entry.metadata() {
                total = total.saturating_add(md.len());
            }
        }
    }
    total
}

/// Profiles under `<base>/profiles`: (name, size in bytes, path), sorted
/// by name. Symlinked or invalidly named entries are ignored. A missing
/// profiles directory is an empty list, not an error.
pub fn list_profiles(base: &Path) -> Result<Vec<(String, u64, PathBuf)>> {
    require_absolute_base(base)?;
    let profiles = base.join("profiles");
    reject_symlink(&profiles, "profiles directory")?;
    let entries = match fs::read_dir(&profiles) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return io_err("cannot list profiles in", &profiles, &e),
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
        if !is_dir || validate_profile_name(&name).is_err() {
            continue;
        }
        let path = entry.path();
        out.push((name, dir_size(&path), path));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

/// Delete a profile recursively. Fail closed: a running scope, an
/// unanswerable `systemctl`, a symlinked profile path, or a held profile
/// lock all refuse. The exclusive lock is held across the scope check
/// and the delete, closing the rm/run race for callers that hold the
/// shared lock while running (the CLI does). The canonical target must
/// sit directly under the canonical profiles directory.
pub fn remove_profile(base: &Path, name: &str) -> Result<()> {
    require_absolute_base(base)?;
    let dir = profile_dir(base, name)?;
    let _lock = lock_profile(base, name, true)?;
    match fs::symlink_metadata(&dir) {
        Ok(md) if md.is_dir() => {}
        Ok(_) => return err(format!("profile is not a directory: {name}")),
        Err(_) => return err(format!("profile does not exist: {name}")),
    }
    let running = running_scopes(name)?;
    if !running.is_empty() {
        return err(format!(
            "profile {name} is running ({}); stop it before removing",
            running.join(", ")
        ));
    }
    let canonical_profiles = match fs::canonicalize(base.join("profiles")) {
        Ok(p) => p,
        Err(e) => {
            return io_err(
                "cannot resolve profiles directory",
                &base.join("profiles"),
                &e,
            )
        }
    };
    let canonical_dir = match fs::canonicalize(&dir) {
        Ok(p) => p,
        Err(e) => return io_err("cannot resolve profile directory", &dir, &e),
    };
    if canonical_dir.parent() != Some(canonical_profiles.as_path()) {
        return err(format!(
            "profile {name} resolves outside the profiles directory ({}); refusing to delete",
            canonical_dir.display()
        ));
    }
    if let Err(e) = fs::remove_dir_all(&canonical_dir) {
        return io_err("cannot remove profile", &canonical_dir, &e);
    }
    Ok(())
}
