//! Split from the former single-file executor; see `lib.rs`.

use super::{
    err, file_name_str, fs, io_error, list_dir_names, reject_symlink, require_absolute_base,
    Command, ExecError, Path, PathBuf, PermissionsExt, Result, Stdio, SystemTime, UNIX_EPOCH,
};

pub(crate) fn expand_tilde(path: &Path, home: &Path) -> PathBuf {
    let s = path.to_string_lossy();
    if s == "~" {
        home.to_path_buf()
    } else if let Some(rest) = s.strip_prefix("~/") {
        home.join(rest)
    } else {
        path.to_path_buf()
    }
}

pub(crate) fn proton_binary(dir: &Path) -> Option<PathBuf> {
    let bin = dir.join("proton");
    let md = fs::metadata(&bin).ok()?;
    if md.is_file() && md.permissions().mode() & 0o111 != 0 {
        Some(bin)
    } else {
        None
    }
}

/// Resolve a Proton build directory.
///
/// An explicit path (flag or `$SANDBOX_PROTON_DIR`) that is not a valid
/// Proton build is an error naming the path, never a silent fallback to
/// auto-discovery: silently running a different Proton than the user asked
/// for would corrupt prefixes in hard-to-attribute ways. Auto-discovery
/// scans the known Steam bases and picks the newest `proton` binary by
/// mtime (ties broken by path, for determinism).
pub fn find_proton(
    explicit: Option<&Path>,
    env_override: Option<&str>,
    home: &Path,
) -> Result<PathBuf> {
    find_proton_with_base(explicit, env_override, home, None)
}

pub fn find_proton_with_base(
    explicit: Option<&Path>,
    env_override: Option<&str>,
    home: &Path,
    base: Option<&Path>,
) -> Result<PathBuf> {
    if let Some(dir) = explicit {
        let dir = expand_tilde(dir, home);
        if !dir.is_absolute() {
            return err(format!(
                "--proton-dir {} must be absolute (relative paths would                  depend on the caller's working directory)",
                dir.display()
            ));
        }
        if dir == Path::new("/") || (home.is_absolute() && dir == home) {
            return err(format!(
                "--proton-dir {} is the home directory or filesystem root,                  not a Proton build folder",
                dir.display()
            ));
        }
        if proton_binary(&dir).is_some() {
            return Ok(dir);
        }
        return err(format!(
            "--proton-dir {} is not a Proton build (no executable 'proton' file inside)",
            dir.display()
        ));
    }
    if let Some(dir) = env_override.filter(|s| !s.is_empty()) {
        let dir = expand_tilde(Path::new(dir), home);
        if !dir.is_absolute() {
            return err(format!(
                "SANDBOX_PROTON_DIR={} must be absolute",
                dir.display()
            ));
        }
        if dir == Path::new("/") || (home.is_absolute() && dir == home) {
            return err(format!(
                "SANDBOX_PROTON_DIR={} is the home directory or filesystem                  root, not a Proton build folder",
                dir.display()
            ));
        }
        if proton_binary(&dir).is_some() {
            return Ok(dir);
        }
        return err(format!(
            "SANDBOX_PROTON_DIR={} is not a Proton build (no executable 'proton' file inside)",
            dir.display()
        ));
    }
    match discover_proton_builds(home, base).into_iter().next() {
        Some(dir) => Ok(dir),
        None => err(
            "no Proton build found (looked in VaultPlay's managed proton folder, \
             Steam compatibilitytools.d and steamapps/common under \
             ~/.local/share/Steam, ~/.steam and the Flatpak Steam data dir); \
             use Proton setup, install Proton in Steam or pass --proton-dir DIR",
        ),
    }
}

/// Every installed Proton build VaultPlay can offer for per-game
/// selection, newest `proton` binary first. The same Steam bases
/// can alias one another (`~/.steam/root` often points at
/// `~/.local/share/Steam`), so canonical paths are de-duplicated.
pub fn discover_proton_builds(home: &Path, base: Option<&Path>) -> Vec<PathBuf> {
    let bases = [
        home.join(".local/share/Steam"),
        home.join(".steam/steam"),
        home.join(".steam/root"),
        home.join(".var/app/com.valvesoftware.Steam/.local/share/Steam"),
    ];
    let mut candidates: Vec<(SystemTime, PathBuf)> = Vec::new();
    if let Some(managed) = base {
        for dir in list_dir_names(&managed.join("proton")) {
            if let Some(bin) = proton_binary(&dir) {
                let mtime = fs::metadata(&bin)
                    .and_then(|m| m.modified())
                    .unwrap_or(UNIX_EPOCH);
                candidates.push((mtime, dir));
            }
        }
    }
    for base in &bases {
        let mut dirs = list_dir_names(&base.join("compatibilitytools.d"));
        for entry in list_dir_names(&base.join("steamapps/common")) {
            if file_name_str(&entry).starts_with("Proton") {
                dirs.push(entry);
            }
        }
        for dir in dirs {
            if let Some(bin) = proton_binary(&dir) {
                let mtime = fs::metadata(&bin)
                    .and_then(|m| m.modified())
                    .unwrap_or(UNIX_EPOCH);
                candidates.push((mtime, dir));
            }
        }
    }
    candidates.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let mut seen = std::collections::HashSet::new();
    let mut builds = Vec::new();
    for (_, dir) in candidates {
        let key = dir.canonicalize().unwrap_or_else(|_| dir.clone());
        if seen.insert(key) {
            builds.push(dir);
        }
    }
    builds
}

pub const UMU_PROTON_LATEST_URL: &str =
    "https://api.github.com/repos/Open-Wine-Components/umu-proton/releases/latest";

pub(crate) fn download_https(url: &str, dest: &Path, max_bytes: u64) -> Result<()> {
    if !url.starts_with("https://") {
        return err(format!("refusing non-HTTPS download URL: {url}"));
    }
    let status = Command::new("curl")
        .args([
            "-fsSL",
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
            "--max-time",
            "900",
            "--max-filesize",
            &max_bytes.to_string(),
            "-o",
        ])
        .arg(dest)
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        // Never piped: nobody drains it while status() waits, and
        // curl's progress meter would fill the pipe and deadlock
        // the download. -sS keeps real errors on our stderr.
        .stderr(Stdio::null())
        .status()
        .map_err(|e| ExecError::Message(format!("cannot run curl for Proton download: {e}")))?;
    if !status.success() {
        return err(format!("Proton download failed: curl exited with {status}"));
    }
    let size = fs::metadata(dest).map(|m| m.len()).unwrap_or(0);
    if size == 0 || size > max_bytes {
        return err(format!(
            "Proton download has invalid size {size} (maximum {max_bytes})"
        ));
    }
    Ok(())
}

pub(crate) fn sha512_file(path: &Path) -> Result<String> {
    let output = Command::new("sha512sum")
        .arg(path)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| ExecError::Message(format!("cannot run sha512sum: {e}")))?;
    if !output.status.success() {
        return err("sha512sum failed while verifying Proton");
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase())
}

/// Download and install the latest UMU-Proton into VaultPlay's managed
/// `<base>/proton/` folder. The release tarball must have a matching
/// `.sha512sum` asset; extraction rejects absolute/traversing entries
/// and links escaping the extraction root. Nothing is installed into
/// Steam or system folders.
pub fn install_managed_proton(base: &Path, progress: &mut dyn FnMut(&str)) -> Result<PathBuf> {
    require_absolute_base(base)?;
    reject_symlink(&base.join("proton"), "managed Proton directory")?;
    let managed = base.join("proton");
    fs::create_dir_all(&managed)
        .map_err(|e| io_error("cannot create managed Proton directory", &managed, &e))?;
    let work = managed.join(format!(".install-{}", std::process::id()));
    if work.exists() {
        fs::remove_dir_all(&work)
            .map_err(|e| io_error("cannot clear Proton install staging", &work, &e))?;
    }
    fs::create_dir_all(&work)
        .map_err(|e| io_error("cannot create Proton install staging", &work, &e))?;
    let result = (|| -> Result<PathBuf> {
        progress("Checking the latest UMU-Proton release…");
        let release_path = work.join("release.json");
        download_https(UMU_PROTON_LATEST_URL, &release_path, 2 * 1024 * 1024)?;
        let release: serde_json::Value = serde_json::from_slice(
            &fs::read(&release_path)
                .map_err(|e| io_error("cannot read Proton release metadata", &release_path, &e))?,
        )
        .map_err(|e| ExecError::Message(format!("invalid Proton release metadata: {e}")))?;
        let assets = release
            .get("assets")
            .and_then(|v| v.as_array())
            .ok_or_else(|| ExecError::Message("Proton release has no assets".to_string()))?;
        let (tar_name, tar_url, sum_url) = select_proton_assets(assets)?;
        progress(&format!("Downloading {tar_name}…"));
        let tar_path = work.join(&tar_name);
        download_https(&tar_url, &tar_path, 2 * 1024 * 1024 * 1024)?;
        let sum_path = work.join("checksum.sha512sum");
        download_https(&sum_url, &sum_path, 64 * 1024)?;
        let sum_text = fs::read_to_string(&sum_path).unwrap_or_default();
        let mut sum_fields = sum_text.split_whitespace();
        let expected = sum_fields.next().unwrap_or_default().to_ascii_lowercase();
        // sha512sum format: "<hash>  <filename>". When a filename is
        // present it must name the tarball we downloaded, so a
        // checksum for a different build can never verify this one.
        if let Some(named) = sum_fields.next() {
            let named = named.trim_start_matches('*');
            let named_base = Path::new(named)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            if named_base != tar_name {
                return err(format!(
                    "Proton checksum names {named_base}, not {tar_name}; refusing install"
                ));
            }
        }
        if expected.len() != 128 || !expected.bytes().all(|b| b.is_ascii_hexdigit()) {
            return err("Proton release checksum is malformed; refusing install");
        }
        progress("Verifying SHA-512…");
        if sha512_file(&tar_path)? != expected {
            return err("Proton download checksum mismatch; refusing install");
        }
        progress("Extracting Proton…");
        let listing = Command::new("tar")
            .args(["-tzf"])
            .arg(&tar_path)
            .stdin(Stdio::null())
            .output()
            .map_err(|e| ExecError::Message(format!("cannot run tar: {e}")))?;
        if !listing.status.success() {
            return err("could not list Proton tarball");
        }
        for entry in String::from_utf8_lossy(&listing.stdout).lines() {
            let path = Path::new(entry);
            if path.is_absolute()
                || path
                    .components()
                    .any(|c| matches!(c, std::path::Component::ParentDir))
            {
                return err(format!("Proton tarball contains unsafe path {entry:?}"));
            }
        }
        let extract = work.join("extract");
        fs::create_dir_all(&extract)
            .map_err(|e| io_error("cannot create Proton extraction directory", &extract, &e))?;
        let status = Command::new("tar")
            .args(["-xzf"])
            .arg(&tar_path)
            .arg("-C")
            .arg(&extract)
            .args(["--no-same-owner", "--no-same-permissions"])
            .stdin(Stdio::null())
            .status()
            .map_err(|e| ExecError::Message(format!("cannot run tar: {e}")))?;
        if !status.success() {
            return err("Proton extraction failed");
        }
        // Reject links escaping the extraction root before moving it.
        let mut stack = vec![extract.clone()];
        while let Some(dir) = stack.pop() {
            for entry in fs::read_dir(&dir).into_iter().flatten().flatten() {
                let path = entry.path();
                let meta = fs::symlink_metadata(&path)
                    .map_err(|e| io_error("cannot inspect extracted Proton", &path, &e))?;
                if meta.file_type().is_symlink() {
                    let target = fs::read_link(&path)
                        .map_err(|e| io_error("cannot read extracted Proton link", &path, &e))?;
                    let joined = path.parent().unwrap_or(&extract).join(&target);
                    let mut normalized = PathBuf::new();
                    for component in joined.components() {
                        match component {
                            std::path::Component::ParentDir => {
                                normalized.pop();
                            }
                            std::path::Component::CurDir => {}
                            other => normalized.push(other.as_os_str()),
                        }
                    }
                    if target.is_absolute() || !normalized.starts_with(&extract) {
                        return err(format!(
                            "Proton tarball contains escaping link {} -> {}",
                            path.display(),
                            target.display()
                        ));
                    }
                } else if meta.is_dir() {
                    stack.push(path);
                }
            }
        }
        let mut roots: Vec<PathBuf> = fs::read_dir(&extract)
            .map_err(|e| io_error("cannot read extracted Proton", &extract, &e))?
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir() && proton_binary(p).is_some())
            .collect();
        roots.sort();
        let root = roots.into_iter().next().ok_or_else(|| {
            ExecError::Message("extracted Proton has no executable proton file".to_string())
        })?;
        let name = root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .ok_or_else(|| ExecError::Message("extracted Proton has no folder name".to_string()))?;
        let dest = managed.join(&name);
        if dest.exists() {
            if proton_binary(&dest).is_some() {
                progress(&format!("{name} is already installed."));
                return Ok(dest);
            }
            return err(format!(
                "managed Proton destination {} already exists but is incomplete; remove it and retry",
                dest.display()
            ));
        }
        fs::rename(&root, &dest)
            .map_err(|e| io_error("cannot install managed Proton", &dest, &e))?;
        progress(&format!("Installed {name}."));
        Ok(dest)
    })();
    let _ = fs::remove_dir_all(&work);
    result
}

/// Pick the UMU-Proton tarball and *its* checksum asset as a pair:
/// the checksum asset must be named `<tarball>.sha512sum`, never an
/// independently chosen first `.sha512sum` (a release carrying
/// several builds would otherwise verify one build against
/// another's hash, or fail spuriously). The tarball name must be a
/// single safe path component, since it becomes a local filename.
pub(crate) fn select_proton_assets(
    assets: &[serde_json::Value],
) -> Result<(String, String, String)> {
    let named = |asset: &serde_json::Value| -> Option<(String, String)> {
        Some((
            asset.get("name")?.as_str()?.to_string(),
            asset.get("browser_download_url")?.as_str()?.to_string(),
        ))
    };
    let (tar_name, tar_url) = assets
        .iter()
        .filter_map(named)
        .find(|(name, _)| {
            name.starts_with("UMU-Proton-")
                && name.ends_with(".tar.gz")
                && Path::new(name)
                    .file_name()
                    .is_some_and(|f| f == name.as_str())
                && !name.contains(['/', '\\'])
        })
        .ok_or_else(|| {
            ExecError::Message("Proton release has no UMU-Proton tarball".to_string())
        })?;
    let sum_name = format!("{tar_name}.sha512sum");
    let (_, sum_url) = assets
        .iter()
        .filter_map(named)
        .find(|(name, _)| name == &sum_name)
        .ok_or_else(|| {
            ExecError::Message(format!(
                "Proton release has no SHA-512 checksum for {tar_name}; refusing unverified download"
            ))
        })?;
    Ok((tar_name, tar_url, sum_url))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asset(name: &str) -> serde_json::Value {
        serde_json::json!({
            "name": name,
            "browser_download_url": format!("https://example.invalid/{name}"),
        })
    }

    #[test]
    fn proton_asset_and_checksum_stay_paired() {
        // Checksum of another build listed first must not be picked.
        let assets = vec![
            asset("UMU-Proton-9.0-arm64.tar.gz.sha512sum"),
            asset("UMU-Proton-9.0-x86_64.tar.gz"),
            asset("UMU-Proton-9.0-x86_64.tar.gz.sha512sum"),
            asset("UMU-Proton-9.0-arm64.tar.gz"),
        ];
        let (tar, _tar_url, sum_url) = select_proton_assets(&assets).unwrap();
        assert_eq!(tar, "UMU-Proton-9.0-x86_64.tar.gz");
        assert!(sum_url.ends_with("UMU-Proton-9.0-x86_64.tar.gz.sha512sum"));

        // Tarball without its own checksum: refuse, even though a
        // different build's checksum exists.
        let assets = vec![
            asset("UMU-Proton-9.0-x86_64.tar.gz"),
            asset("UMU-Proton-9.0-arm64.tar.gz.sha512sum"),
        ];
        assert!(select_proton_assets(&assets).is_err());

        // Traversal in the asset name is never a local filename.
        let assets = vec![
            asset("UMU-Proton-../../evil.tar.gz"),
            asset("UMU-Proton-../../evil.tar.gz.sha512sum"),
        ];
        assert!(select_proton_assets(&assets).is_err());
    }
}
