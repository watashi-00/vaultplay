//! Split from the former single-file core; see `lib.rs`.

use super::{
    fold, AsRawFd, AtomicU64, Duration, Error, OpenOptionsExt, Ordering, Path, PathBuf,
    PermissionsExt, Read, Result, Seek, SeekFrom, Write,
};

/// Ids and profile directory names: a single safe path component.
pub(crate) fn valid_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s != "."
        && s != ".."
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        && !s.starts_with('.')
}

/// Split a folded file stem into alphanumeric tokens (Unicode-aware:
/// a CJK query must produce tokens, not match everything).
pub(crate) fn stem_tokens(stem: &str) -> Vec<String> {
    fold(stem)
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
        .map(|t| t.to_string())
        .collect()
}

/// Setup classification by exact stem token, so `Installment.exe` is a
/// game and `updater.exe` is not playable as one.
pub(crate) fn is_setup_stem(stem: &str) -> bool {
    stem_tokens(stem).iter().any(|t| {
        matches!(
            t.as_str(),
            "setup" | "install" | "installer" | "updater" | "update" | "patcher"
        ) || t.starts_with("unins")
    })
}

// ---------------------------------------------------------------------------
// Filesystem helpers
// ---------------------------------------------------------------------------

pub(crate) static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

pub(crate) fn fingerprint(bytes: &[u8]) -> (u64, usize) {
    // FNV-1a; only used to detect that the file changed under us.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        hash ^= *b as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    (hash, bytes.len())
}

/// Create `path` (and parents) with mode 0700 when we create it. An
/// already-existing directory is left untouched: it may be a shared
/// folder the user pointed us at, and silently chmodding it to 0700
/// would break other users/tools without any warning.
pub(crate) fn ensure_dir_0700(path: &Path) -> Result<()> {
    match std::fs::metadata(path) {
        Ok(meta) if meta.is_dir() => return Ok(()),
        Ok(_) => {
            return Err(Error::msg(format!(
                "path exists and is not a directory: {}",
                path.display()
            )))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    std::fs::create_dir_all(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
    Ok(())
}

/// Read a regular file with a size cap. Directories, FIFOs and devices
/// are rejected from metadata before opening, so a hostile/special
/// `library.json` can neither block the open nor exhaust memory.
pub(crate) fn read_regular_capped(path: &Path, cap: u64) -> Result<Vec<u8>> {
    let meta = std::fs::metadata(path)?;
    if !meta.is_file() {
        return Err(Error::msg(format!(
            "not a regular file: {}",
            path.display()
        )));
    }
    if meta.len() > cap {
        return Err(Error::msg(format!(
            "file is larger than the {} MiB safety cap: {}",
            cap / (1024 * 1024),
            path.display()
        )));
    }
    let mut file = std::fs::File::open(path)?;
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    std::io::Read::by_ref(&mut file)
        .take(cap + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > cap {
        return Err(Error::msg(format!(
            "file is larger than the {} MiB safety cap: {}",
            cap / (1024 * 1024),
            path.display()
        )));
    }
    Ok(bytes)
}

/// True when `path` is a regular file starting with the DOS/PE `MZ`
/// magic. Used for manually chosen executables.
pub(crate) fn has_mz_magic(path: &Path) -> bool {
    let mut file = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(_) => return false,
    };
    let mut head = [0u8; 2];
    file.read_exact(&mut head).is_ok() && &head == b"MZ"
}

/// True when `path` is a structurally plausible PE executable: `MZ`,
/// a bounded `e_lfanew`, and the `PE\0\0` signature. Detection
/// requires this so zero-byte / renamed-text `.exe` files and Wine
/// placeholder stubs are never promoted to "the game".
pub(crate) fn is_pe_file(path: &Path, size: u64) -> bool {
    if size < 0x40 {
        return false;
    }
    let mut file = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(_) => return false,
    };
    let mut head = [0u8; 0x40];
    if file.read_exact(&mut head).is_err() || &head[0..2] != b"MZ" {
        return false;
    }
    let pe_off = u32::from_le_bytes([head[0x3c], head[0x3d], head[0x3e], head[0x3f]]) as u64;
    if pe_off < 0x40 || pe_off + 4 > size || pe_off > 1024 * 1024 {
        return false;
    }
    let mut sig = [0u8; 4];
    file.seek(SeekFrom::Start(pe_off)).is_ok()
        && file.read_exact(&mut sig).is_ok()
        && &sig == b"PE\0\0"
}

pub(crate) fn sync_dir(path: &Path) -> Result<()> {
    std::fs::File::open(path)?.sync_all()?;
    Ok(())
}

/// Write `bytes` to `path` atomically: unique O_EXCL temp file in the same
/// directory, mode 0600, fsync, rename, directory fsync. The rename is
/// the commit point: once it succeeds the new content is on disk, so a
/// later directory-fsync failure is a durability warning, never an
/// error that would make callers believe the write did not happen
/// (and e.g. revert in-memory state that disk no longer matches).
pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    write_atomic_with_dir_sync(path, bytes, &sync_dir)
}

pub(crate) fn write_atomic_with_dir_sync(
    path: &Path,
    bytes: &[u8],
    dir_sync: &dyn Fn(&Path) -> Result<()>,
) -> Result<()> {
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".to_string());
    let mut tmp: Option<(PathBuf, std::fs::File)> = None;
    for _ in 0..100 {
        let n = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let candidate = dir.join(format!(".{name}.tmp-{}-{n}", std::process::id()));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&candidate)
        {
            Ok(file) => {
                tmp = Some((candidate, file));
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.into()),
        }
    }
    let (tmp_path, mut file) = match tmp {
        Some(t) => t,
        None => return Err(Error::msg("could not create a temporary file")),
    };
    let mut committed = false;
    let result = (|| -> Result<()> {
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&tmp_path, path)?;
        committed = true;
        if let Err(e) = dir_sync(dir) {
            eprintln!(
                "vaultplay: warning: could not fsync directory {} after writing {}: {e}",
                dir.display(),
                path.display()
            );
        }
        Ok(())
    })();
    if result.is_err() && !committed {
        let _ = std::fs::remove_file(&tmp_path);
    }
    result
}

/// Exclusive advisory lock held as an `flock(2)` on an open file
/// descriptor. The kernel releases it when the holder dies, however it
/// dies, so there is no stale-lock breaking (which could break a live
/// but slow holder) and `Drop` never unlinks a file another holder may
/// have since acquired: the lock file is simply left in place.
pub(crate) struct FileLock {
    file: std::fs::File,
}

impl Drop for FileLock {
    fn drop(&mut self) {
        // Closing the fd would release the lock on its own; unlock
        // explicitly first for clarity. Never remove the file.
        unsafe {
            libc::flock(self.file.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

pub(crate) fn acquire_lock(path: &Path) -> Result<FileLock> {
    acquire_lock_timeout(path, Duration::from_secs(2))
}

pub(crate) fn acquire_lock_timeout(path: &Path, timeout: Duration) -> Result<FileLock> {
    // O_NOFOLLOW: a planted symlink must not redirect the lock (and the
    // pid write below) onto an unrelated file.
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    let deadline = std::time::Instant::now() + timeout;
    loop {
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc == 0 {
            let _ = file.set_len(0);
            let _ = writeln!(file, "{}", std::process::id());
            return Ok(FileLock { file });
        }
        let err = std::io::Error::last_os_error();
        match err.raw_os_error() {
            Some(code) if code == libc::EINTR => continue,
            Some(code) if code == libc::EWOULDBLOCK || code == libc::EAGAIN => {
                if std::time::Instant::now() >= deadline {
                    return Err(Error::msg("library is locked by another VaultPlay process"));
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            _ => return Err(err.into()),
        }
    }
}

// ---------------------------------------------------------------------------
// Library
// ---------------------------------------------------------------------------
