//! Split from the former single-file executor; see `lib.rs`.

use super::{
    create_dir_0700, err, fs, reject_symlink, require_absolute_base, validate_profile_name,
    Command, ExecError, Path, Result, Stdio,
};

pub(crate) fn run_capture(program: &str, args: &[&str]) -> Result<std::process::Output> {
    Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| ExecError::Message(format!("cannot run {program}: {e}")))
}

pub(crate) fn stderr_of(output: &std::process::Output) -> String {
    String::from_utf8_lossy(&output.stderr).trim().to_string()
}

/// Exact scope-unit shape `build_command` generates for a profile:
/// `sandbox-<profile>-<pid digits>-<8 lowercase hex>.scope`. Prefix
/// matching alone also claimed a neighbour profile (`game` matching
/// `game-2`'s units), which made `rm game` refuse -- or worse, report
/// the wrong profile as running.
pub(crate) fn scope_unit_profile(unit: &str) -> Option<&str> {
    let rest = unit.strip_prefix("sandbox-")?.strip_suffix(".scope")?;
    let (rest, suffix) = rest.rsplit_once('-')?;
    if suffix.len() != 8 || !suffix.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let (profile, pid) = rest.rsplit_once('-')?;
    if pid.is_empty() || !pid.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if validate_profile_name(profile).is_err() {
        return None;
    }
    Some(profile)
}

pub(crate) fn is_scope_unit_for(unit: &str, profile: &str) -> bool {
    scope_unit_profile(unit) == Some(profile)
}

/// RAII per-profile lock (flock on `<base>/profiles/.<name>.lock`).
/// A run holds it shared for its whole lifetime (concurrent runs of the
/// same profile stay allowed); `remove_profile` takes it exclusively and
/// non-blocking, so deletion can never race a starting/running sandbox
/// between the running-scope check and the recursive delete. The kernel
/// releases the lock if a holder dies. New API: callers that spawn
/// (CLI does; UI should) hold the shared lock across
/// ensure_profile + spawn + wait.
pub struct ProfileLock {
    _file: fs::File,
}

pub(crate) fn flock(file: &fs::File, operation: i32) -> std::io::Result<()> {
    use std::os::unix::io::AsRawFd;
    // No libc dependency in this crate; flock is a stable libc symbol.
    extern "C" {
        fn flock(fd: i32, operation: i32) -> i32;
    }
    const LOCK_NB: i32 = 4;
    let rc = unsafe { flock(file.as_raw_fd(), operation | LOCK_NB) };
    if rc == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

/// Acquire the per-profile lock. `exclusive=false` is the shared run
/// lock; `true` is the removal lock. Non-blocking: contention is an
/// error naming the conflict, never a silent wait. Creates the profiles
/// directory (0700) and the lock file if needed.
pub fn lock_profile(base: &Path, name: &str, exclusive: bool) -> Result<ProfileLock> {
    require_absolute_base(base)?;
    validate_profile_name(name)?;
    create_dir_0700(&base.join("profiles"))?;
    let path = base.join("profiles").join(format!(".{name}.lock"));
    reject_symlink(&path, "profile lock file")?;
    let file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .map_err(|e| ExecError::Message(format!("cannot open lock {}: {e}", path.display())))?;
    const LOCK_SH: i32 = 1;
    const LOCK_EX: i32 = 2;
    flock(&file, if exclusive { LOCK_EX } else { LOCK_SH }).map_err(|e| {
        ExecError::Message(format!(
            "profile {name} is {} (lock {}: {e}); {}",
            if exclusive {
                "in use by a running or starting sandbox"
            } else {
                "being removed"
            },
            path.display(),
            if exclusive {
                "stop it before removing"
            } else {
                "retry in a moment"
            }
        ))
    })?;
    Ok(ProfileLock { _file: file })
}

/// Running scope units for a profile. Fail closed: if `systemctl` cannot
/// answer, this is an error, never an empty list — treating "unknown" as
/// "not running" is how `rm` deleted live profiles in the Python version.
pub fn running_scopes(name: &str) -> Result<Vec<String>> {
    validate_profile_name(name)?;
    let pattern = format!("sandbox-{name}-*.scope");
    let output = run_capture(
        "systemctl",
        &[
            "--user",
            "list-units",
            "--no-legend",
            "--no-pager",
            &pattern,
        ],
    )?;
    if !output.status.success() {
        return err(format!(
            "cannot list sandbox scopes (systemctl --user failed: {}); refusing to assume none are running",
            stderr_of(&output)
        ));
    }
    let units = String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| line.split_whitespace().next())
        .filter(|unit| is_scope_unit_for(unit, name))
        .map(|unit| unit.to_string())
        .collect();
    Ok(units)
}

/// Stop one scope unit. The unit name is validated against the exact shape
/// `build_command` generates, so this can never stop arbitrary units.
pub fn stop_scope(unit: &str) -> Result<()> {
    let valid = unit.len() <= 128 && scope_unit_profile(unit).is_some();
    if !valid {
        return err(format!("invalid sandbox scope unit: {unit:?}"));
    }
    let output = run_capture("systemctl", &["--user", "stop", unit])?;
    if !output.status.success() {
        return err(format!("cannot stop {unit}: {}", stderr_of(&output)));
    }
    Ok(())
}
