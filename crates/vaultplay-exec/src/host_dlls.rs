//! Split from the former single-file executor; see `lib.rs`.

use super::{
    err, fs, io_err, profile_dir, require_absolute_base, Path, PathBuf, PermissionsExt, Result,
    Write,
};

/// Provisioned i386 host libs under `<base>/host-libs/i386`.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HostLibs {
    Present,
    Absent,
    /// A component is a symlink: never follow it into an
    /// LD_LIBRARY_PATH directory.
    Symlinked,
}

pub(crate) fn host_libs_state(base: &Path) -> HostLibs {
    let root = base.join("host-libs");
    let dir = root.join("i386");
    let lib = dir.join("libfreetype.so.6");
    // The directories must be real: a symlinked root/dir would smuggle
    // an arbitrary LD_LIBRARY_PATH directory into the sandbox. The
    // library file itself is normally a soname symlink
    // (libfreetype.so.6 -> libfreetype.so.6.20.5) inside the same
    // directory; that is fine as long as it resolves inside it.
    for path in [&root, &dir] {
        match fs::symlink_metadata(path) {
            Ok(md) if md.file_type().is_symlink() => return HostLibs::Symlinked,
            Ok(_) => {}
            Err(_) => return HostLibs::Absent,
        }
    }
    match fs::canonicalize(&lib) {
        Ok(target) => {
            let dir_canon = fs::canonicalize(&dir).unwrap_or_else(|_| dir.clone());
            if target.starts_with(&dir_canon) && target.is_file() {
                HostLibs::Present
            } else {
                HostLibs::Symlinked
            }
        }
        Err(_) => HostLibs::Absent,
    }
}

/// True when `path` equals `ancestor` or sits under it (component-wise).
pub(crate) fn path_within(path: &Path, ancestor: &Path) -> bool {
    path == ancestor || path.starts_with(ancestor)
}

/// Operator-provisioned native Windows DLLs under `<base>/host-dlls`.
/// `i386` goes to the 32-bit system directory (`syswow64`), `x86_64` to
/// the 64-bit one (`system32`). Only regular `.dll` files are copied;
/// symlinks anywhere in the source are refused.
pub(crate) const HOST_DLL_ARCHES: &[(&str, &str)] = &[
    ("i386", "home/proton-compat/pfx/drive_c/windows/syswow64"),
    ("x86_64", "home/proton-compat/pfx/drive_c/windows/system32"),
];

pub(crate) struct HostDll {
    pub(crate) src: PathBuf,
    pub(crate) name: String,
    pub(crate) target_rel: &'static str,
}

pub(crate) fn collect_host_dlls(base: &Path) -> Result<Vec<HostDll>> {
    let root = base.join("host-dlls");
    match fs::symlink_metadata(&root) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return io_err("cannot inspect host-dlls directory", &root, &e),
        Ok(md) if md.file_type().is_symlink() => {
            return err(format!(
                "host-dlls is a symlink, refusing to follow it: {}",
                root.display()
            ));
        }
        Ok(md) if !md.is_dir() => {
            return err(format!("host-dlls is not a directory: {}", root.display()));
        }
        Ok(_) => {}
    }
    let mut out = Vec::new();
    for (arch, target_rel) in HOST_DLL_ARCHES {
        let dir = root.join(arch);
        match fs::symlink_metadata(&dir) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return io_err("cannot inspect host-dlls directory", &dir, &e),
            Ok(md) if md.file_type().is_symlink() => {
                return err(format!(
                    "host-dlls/{arch} is a symlink, refusing to follow it: {}",
                    dir.display()
                ));
            }
            Ok(md) if !md.is_dir() => {
                return err(format!(
                    "host-dlls/{arch} is not a directory: {}",
                    dir.display()
                ));
            }
            Ok(_) => {}
        }
        let entries = match fs::read_dir(&dir) {
            Ok(v) => v,
            Err(e) => return io_err("cannot list host-dlls directory", &dir, &e),
        };
        let mut names = Vec::new();
        for entry in entries {
            let entry = match entry {
                Ok(v) => v,
                Err(e) => return io_err("cannot read host-dlls directory", &dir, &e),
            };
            let file_name = entry.file_name();
            let Some(name) = file_name.to_str() else {
                continue;
            };
            if !name.to_ascii_lowercase().ends_with(".dll") {
                continue;
            }
            let src = dir.join(&file_name);
            let md = match fs::symlink_metadata(&src) {
                Ok(v) => v,
                Err(e) => return io_err("cannot inspect host DLL", &src, &e),
            };
            if md.file_type().is_symlink() {
                return err(format!(
                    "host DLL is a symlink, refusing to follow it: {}",
                    src.display()
                ));
            }
            if !md.is_file() {
                continue;
            }
            names.push((name.to_string(), src));
        }
        names.sort();
        for (name, src) in names {
            out.push(HostDll {
                src,
                name,
                target_rel,
            });
        }
    }
    Ok(out)
}

/// Walk/create `rel` under the profile, refusing symlinked components so
/// a planted link cannot redirect a host-side DLL write outside the
/// profile. Call after `ensure_profile`.
pub(crate) fn ensure_real_profile_dir(prof: &Path, rel: &str) -> Result<PathBuf> {
    let mut current = prof.to_path_buf();
    for comp in rel.split('/') {
        current.push(comp);
        match fs::symlink_metadata(&current) {
            Ok(md) if md.file_type().is_symlink() => {
                return err(format!(
                    "profile directory is a symlink, refusing to follow it: {}",
                    current.display()
                ));
            }
            Ok(md) if !md.is_dir() => {
                return err(format!(
                    "profile path is not a directory: {}",
                    current.display()
                ));
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if let Err(e) = fs::create_dir(&current) {
                    return io_err("cannot create profile directory", &current, &e);
                }
            }
            Err(e) => return io_err("cannot inspect profile directory", &current, &e),
        }
    }
    Ok(current)
}

/// Copy operator-provisioned native Windows DLLs from
/// `<base>/host-dlls/{i386,x86_64}` into the profile's Proton prefix
/// (`drive_c/windows/syswow64` and `system32`). Runs on the host before
/// spawning Proton, after `ensure_profile`; creates the two system
/// directories if the prefix does not exist yet (Proton's own default
/// prefix copy fills in the rest on first run). Files already identical
/// are left alone; changed sources are replaced atomically via rename, so
/// a planted symlink at the destination is replaced, never written
/// through. Returns the names copied or updated.
pub fn provision_host_dlls(base: &Path, profile: &str) -> Result<Vec<String>> {
    require_absolute_base(base)?;
    let dlls = collect_host_dlls(base)?;
    if dlls.is_empty() {
        return Ok(Vec::new());
    }
    let prof = profile_dir(base, profile)?;
    let mut changed = Vec::new();
    for dll in dlls {
        let target_dir = ensure_real_profile_dir(&prof, dll.target_rel)?;
        let dst = target_dir.join(&dll.name);
        match fs::symlink_metadata(&dst) {
            Ok(md) if md.is_dir() => {
                return err(format!(
                    "host DLL destination is a directory: {}",
                    dst.display()
                ));
            }
            Ok(md) if md.is_file() => match (fs::read(&dll.src), fs::read(&dst)) {
                (Ok(src_bytes), Ok(dst_bytes)) if src_bytes == dst_bytes => continue,
                _ => {}
            },
            _ => {}
        }
        let src_bytes = match fs::read(&dll.src) {
            Ok(v) => v,
            Err(e) => return io_err("cannot read host DLL", &dll.src, &e),
        };
        let mut tmp = None;
        for attempt in 0..100u32 {
            let candidate = target_dir.join(format!(
                ".{}.host-dll-{}-{attempt}.tmp",
                dll.name,
                std::process::id()
            ));
            match fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&candidate)
            {
                Ok(mut f) => {
                    if let Err(e) = f.write_all(&src_bytes).and_then(|_| f.sync_all()) {
                        let _ = fs::remove_file(&candidate);
                        return io_err("cannot write host DLL", &candidate, &e);
                    }
                    tmp = Some(candidate);
                    break;
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return io_err("cannot create temporary host DLL", &candidate, &e),
            }
        }
        let Some(tmp) = tmp else {
            return err(format!(
                "could not create a temporary file for host DLL {}",
                dll.name
            ));
        };
        if let Err(e) = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o644)) {
            let _ = fs::remove_file(&tmp);
            return io_err("cannot set permissions on host DLL", &tmp, &e);
        }
        if let Err(e) = fs::rename(&tmp, &dst) {
            let _ = fs::remove_file(&tmp);
            return io_err("cannot install host DLL", &dst, &e);
        }
        changed.push(dll.name);
    }
    Ok(changed)
}
