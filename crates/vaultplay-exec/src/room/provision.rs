//! EasyTier provisioning and the one-time privilege grant,
//! split from the former single file; see the parent module.

use super::*;

const EASYTIER_ZIP_CAP: u64 = 64 * 1024 * 1024;

#[derive(Clone, Debug)]
pub struct EasytierBinaries {
    pub core: PathBuf,
    pub cli: PathBuf,
    pub version: String,
    /// "managed" (provisioned by VaultPlay), "path" or "env".
    /// Every source is accepted only when both binaries match
    /// the pinned SHA-256 and report the pinned version.
    pub source: String,
}

fn managed_dir(base: &Path) -> PathBuf {
    base.join("easytier").join(EASYTIER_VERSION)
}

pub(super) fn executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .map(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

fn easytier_version(core: &Path) -> Option<String> {
    // Only ever called after the binary matched the pinned
    // SHA-256, so an override directory cannot get arbitrary
    // code executed by a version probe. ET_* is scrubbed so a
    // stale environment cannot redirect the probe.
    let mut command = Command::new(core);
    command.arg("--version").stdin(Stdio::null());
    scrub_easytier_env(&mut command);
    let output = command.output().ok()?;
    if !output.status.success() {
        return None;
    }
    // "easytier-core 2.6.4-8428a89d"
    String::from_utf8_lossy(&output.stdout)
        .split_whitespace()
        .nth(1)
        .map(|v| v.to_string())
}

/// Remove every `ET_*` variable from a sidecar command. EasyTier
/// reads most options from the environment (config file, proxy
/// networks, SOCKS5, port forwards, exit nodes), so inheriting
/// the parent's ET_* would let a stale or hostile environment
/// reconfigure the room sidecar behind the supervisor's back.
/// The caller then sets exactly the variables it means to set.
pub(super) fn scrub_easytier_env(command: &mut Command) {
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("ET_") {
            command.env_remove(&key);
        }
    }
}

/// Accept a directory's EasyTier pair only when both binaries
/// are the pinned build: SHA-256 first (never execute an
/// unpinned binary to ask), then the reported version.
pub(super) fn binaries_in(dir: &Path, source: &str) -> Option<EasytierBinaries> {
    let pin = easytier_pin()?;
    let core = dir.join("easytier-core");
    let cli = dir.join("easytier-cli");
    if !executable(&core) || !executable(&cli) {
        return None;
    }
    if sha256_file(&core).ok()? != pin.core_sha256 {
        return None;
    }
    if sha256_file(&cli).ok()? != pin.cli_sha256 {
        return None;
    }
    let version = easytier_version(&core)?;
    if !version_matches_pin(&version) {
        return None;
    }
    Some(EasytierBinaries {
        core,
        cli,
        version,
        source: source.to_string(),
    })
}

/// Locate already-available EasyTier binaries without
/// downloading: `$VAULTPLAY_EASYTIER_DIR`, the managed
/// provision, then `PATH`. Overrides that do not match the pin
/// (hash or version) are rejected, never used and never
/// executed; provisioning then installs the pinned build.
pub fn find_easytier(base: &Path) -> Option<EasytierBinaries> {
    if let Ok(dir) = std::env::var("VAULTPLAY_EASYTIER_DIR") {
        if let Some(found) = binaries_in(Path::new(&dir), "env") {
            return Some(found);
        }
    }
    if let Some(found) = binaries_in(&managed_dir(base), "managed") {
        return Some(found);
    }
    if let Ok(path) = std::env::var("PATH") {
        for dir in path.split(':').filter(|d| !d.is_empty()) {
            if let Some(found) = binaries_in(Path::new(dir), "path") {
                return Some(found);
            }
        }
    }
    None
}

/// Locate the reflector helper: a root-owned libexec/package
/// install (the only layout the polkit grant will run as root),
/// then next to the running binary (install layout and cargo
/// target dir). No environment or PATH override: a PATH entry
/// must not be able to substitute the capability-carrying
/// helper.
pub fn find_room_helper() -> Option<PathBuf> {
    for candidate in [
        "/usr/local/libexec/vaultplay/vaultplay-room-helper",
        "/usr/libexec/vaultplay/vaultplay-room-helper",
        "/usr/bin/vaultplay-room-helper",
    ] {
        let candidate = PathBuf::from(candidate);
        if executable(&candidate) && helper_is_privileged(&candidate) {
            return Some(candidate);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let candidate = dir.join("vaultplay-room-helper");
            if executable(&candidate) {
                return Some(candidate);
            }
        }
    }
    None
}

#[derive(Clone, Debug, Default)]
pub struct RoomPrerequisites {
    pub easytier: Option<EasytierBinaries>,
    pub helper: Option<PathBuf>,
    /// easytier-core carries exactly CAP_NET_ADMIN.
    pub tun_capability: bool,
    /// Helper carries exactly CAP_NET_RAW.
    pub capture_capability: bool,
}

pub fn room_prerequisites(base: &Path) -> RoomPrerequisites {
    let easytier = find_easytier(base);
    let helper = find_room_helper();
    RoomPrerequisites {
        tun_capability: easytier
            .as_ref()
            .map(|b| has_file_capability(&b.core, libc::CAP_NET_ADMIN))
            .unwrap_or(false),
        capture_capability: helper
            .as_ref()
            .map(|h| has_file_capability(h, libc::CAP_NET_RAW))
            .unwrap_or(false),
        easytier,
        helper,
    }
}

/// Provision the pinned EasyTier release into the managed folder
/// if no usable binaries exist yet. The zip is verified against
/// the pinned SHA-256 before anything is extracted, and only the
/// two expected entries are extracted (streamed out with
/// `unzip -p`, so archive paths never touch the filesystem).
pub fn ensure_easytier(base: &Path, progress: &mut dyn FnMut(&str)) -> Result<EasytierBinaries> {
    if let Some(found) = find_easytier(base) {
        return Ok(found);
    }
    let arch = std::env::consts::ARCH;
    let pin = easytier_pin().ok_or_else(|| {
        ExecError::Message(format!(
            "no pinned EasyTier build for architecture {arch}; rooms are unavailable"
        ))
    })?;
    crate::require_absolute_base(base)?;
    crate::reject_symlink(&base.join("easytier"), "managed EasyTier directory")?;
    let parent = base.join("easytier");
    std::fs::create_dir_all(&parent)
        .map_err(|e| crate::io_error("cannot create EasyTier directory", &parent, &e))?;
    // Explicit modes: a group-writable umask must not make the
    // managed tree fail the grant's ancestor validation (or,
    // worse, be replaceable by the group).
    set_mode(&parent, 0o755)?;
    let staging = parent.join(format!(
        ".install-{}-{}",
        std::process::id(),
        new_session_id()
    ));
    if staging.exists() {
        std::fs::remove_dir_all(&staging)
            .map_err(|e| crate::io_error("cannot clear EasyTier staging", &staging, &e))?;
    }
    std::fs::create_dir_all(&staging)
        .map_err(|e| crate::io_error("cannot create EasyTier staging", &staging, &e))?;
    set_mode(&staging, 0o755)?;
    let result = (|| -> Result<EasytierBinaries> {
        progress(&format!(
            "Downloading EasyTier {EASYTIER_VERSION} (official release)…"
        ));
        let zip = staging.join("easytier.zip");
        crate::download_https(pin.url, &zip, EASYTIER_ZIP_CAP)?;
        progress("Verifying SHA-256…");
        let actual = sha256_file(&zip)?;
        if actual != pin.zip_sha256 {
            return err(format!(
                "EasyTier download checksum mismatch (got {actual}, \
                 pinned {}); refusing install",
                pin.zip_sha256
            ));
        }
        progress("Extracting easytier-core and easytier-cli…");
        for name in ["easytier-core", "easytier-cli"] {
            extract_zip_entry(
                &zip,
                &format!("easytier-linux-{arch}/{name}"),
                &staging.join(name),
            )?;
        }
        // The extracted binaries must match the pin too, not
        // just the zip that carried them.
        for (name, expected) in [
            ("easytier-core", pin.core_sha256),
            ("easytier-cli", pin.cli_sha256),
        ] {
            let extracted = staging.join(name);
            set_mode(&extracted, 0o755)?;
            let actual = sha256_file(&extracted)?;
            if actual != expected {
                return err(format!(
                    "extracted {name} checksum mismatch (got {actual}, \
                     pinned {expected}); refusing install"
                ));
            }
        }
        let dest = managed_dir(base);
        if dest.exists() {
            if let Some(found) = binaries_in(&dest, "managed") {
                return Ok(found);
            }
            return err(format!(
                "managed EasyTier destination {} exists but does not match \
                 the pinned {EASYTIER_VERSION} build; remove it and retry",
                dest.display()
            ));
        }
        std::fs::rename(&staging, &dest)
            .map_err(|e| crate::io_error("cannot install EasyTier", &dest, &e))?;
        // The zip itself is not kept.
        let _ = std::fs::remove_file(dest.join("easytier.zip"));
        binaries_in(&dest, "managed")
            .ok_or_else(|| ExecError::Message("installed EasyTier binaries do not run".to_string()))
    })();
    if staging.exists() {
        let _ = std::fs::remove_dir_all(&staging);
    }
    if let Ok(found) = &result {
        progress(&format!(
            "EasyTier {} ready at {}",
            found.version,
            found.core.display()
        ));
    }
    result
}

pub(super) fn set_mode(path: &Path, mode: u32) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
        .map_err(|e| crate::io_error("cannot set permissions", path, &e))
}

fn extract_zip_entry(zip: &Path, entry: &str, dest: &Path) -> Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut child = Command::new("unzip")
        .arg("-p")
        .arg(zip)
        .arg(entry)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        // Not piped: stdout is drained here, stderr is not, and a
        // chatty unzip would deadlock on a full stderr pipe.
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| ExecError::Message(format!("cannot run unzip: {e} (install unzip)")))?;
    let mut stdout = child.stdout.take().expect("piped stdout");
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o755)
        .open(dest)
        .map_err(|e| crate::io_error("cannot create extracted binary", dest, &e))?;
    let copied = std::io::copy(&mut stdout, &mut file)
        .map_err(|e| crate::io_error("cannot extract binary", dest, &e))?;
    let status = child
        .wait()
        .map_err(|e| ExecError::Message(format!("unzip failed: {e}")))?;
    if !status.success() || copied == 0 {
        return err(format!(
            "could not extract {entry} from the EasyTier release zip"
        ));
    }
    Ok(())
}

/// One-time privilege grant through polkit: runs the helper's
/// `grant` mode via pkexec, which sets CAP_NET_ADMIN on the
/// pinned easytier-core and CAP_NET_RAW on the helper after
/// validating both (see `privilege::grant_capabilities`), and
/// authorizes this uid for the helper. The polkit action's
/// message expands `$(command_line)`, so the prompt shows the
/// exact helper and easytier-core paths being granted. Blocks
/// until the user answers the prompt; callers run it on a
/// worker thread.
pub fn grant_room_capabilities(base: &Path) -> Result<()> {
    let prerequisites = room_prerequisites(base);
    let easytier = prerequisites.easytier.ok_or_else(|| {
        ExecError::Message(
            "pinned EasyTier is not provisioned yet (an override that does not              match the pinned build is rejected)"
                .to_string(),
        )
    })?;
    let helper = prerequisites.helper.ok_or_else(|| {
        ExecError::Message(
            "vaultplay-room-helper not found next to the VaultPlay binary".to_string(),
        )
    })?;
    if prerequisites.tun_capability
        && prerequisites.capture_capability
        && current_uid_is_authorized()
    {
        return Ok(());
    }
    // Canonical absolute paths: the polkit prompt shows them
    // verbatim and the root grant walks them without symlinks.
    let core = std::fs::canonicalize(&easytier.core).unwrap_or_else(|_| easytier.core.clone());
    let helper = std::fs::canonicalize(&helper).unwrap_or(helper);
    let manual = format!(
        "sudo chmod 700 {core} && sudo setcap cap_net_admin+ep {core} && \
         sudo setcap cap_net_raw+ep {helper} && \
         sudo install -d -m755 /etc/vaultplay && echo $(id -u) | \
         sudo tee -a /etc/vaultplay/room-helper-authorized-uids >/dev/null && \
         sudo chmod 644 /etc/vaultplay/room-helper-authorized-uids",
        core = core.display(),
        helper = helper.display()
    );
    // A shared/root-owned easytier-core must not receive
    // CAP_NET_ADMIN (every local user could execute it); the
    // root grant enforces this too, but failing here names the
    // fix instead of a declined-looking prompt.
    {
        use std::os::unix::fs::MetadataExt;
        let uid = unsafe { libc::getuid() };
        if let Ok(meta) = std::fs::metadata(&core) {
            if meta.uid() != uid {
                return err(format!(
                    "easytier-core at {} is owned by uid {}, not you; the grant                      only applies to your own pinned provision under {}",
                    core.display(),
                    meta.uid(),
                    managed_dir(base).display()
                ));
            }
        }
    }
    if !helper_is_privileged(&helper) {
        // pkexec must never execute a user-writable binary as root:
        // any process of this user could replace it behind a
        // plausible-looking polkit prompt. Package installs put the
        // helper in /usr/bin (root-owned) and install.sh offers a
        // root-owned libexec copy; anything else grants manually.
        return err(format!(
            "the room helper at {} is not root-owned, so it cannot be run \
             through pkexec safely; reinstall from a package or install the \
             helper root-owned (sudo install -Dm755 {} \
             /usr/local/libexec/vaultplay/vaultplay-room-helper), or grant \
             manually: {manual}",
            helper.display(),
            helper.display()
        ));
    }
    let status = Command::new("pkexec")
        .arg(&helper)
        .arg("grant")
        .arg(&core)
        .arg(&helper)
        .stdin(Stdio::null())
        .status()
        .map_err(|e| {
            ExecError::Message(format!("cannot run pkexec ({e}); grant manually: {manual}"))
        })?;
    if !status.success() {
        return err(format!(
            "permission grant was declined or failed (pkexec {status}); \
             grant manually: {manual}"
        ));
    }
    let after = room_prerequisites(base);
    if after.tun_capability && after.capture_capability && current_uid_is_authorized() {
        Ok(())
    } else {
        err(format!(
            "capabilities still missing after grant (filesystem may not \
             support file capabilities); grant manually: {manual}"
        ))
    }
}
