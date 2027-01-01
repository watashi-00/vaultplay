//! EasyTier room runtime: pinned provisioning and sidecar
//! supervision for "Open to world".
//!
//! A room session owns two child processes:
//!   * `easytier-core` (official release, pinned version + SHA-256
//!     of the zip and of the extracted binaries, provisioned into
//!     `<base>/easytier/<version>/`), creating the `vaultplay0`
//!     TUN with a stable room address, and
//!   * `vaultplay-room-helper reflect`, the UDP broadcast
//!     reflector (see `reflector`).
//!
//! Privilege is one-time and minimal: file capabilities granted
//! through polkit (`CAP_NET_ADMIN` on the pinned easytier-core,
//! `CAP_NET_RAW` on the helper; see `privilege`). Everything then
//! runs as the user; stopping the room is a plain SIGTERM. TUN is
//! the only transport: without the grant the room fails naming
//! the grant instead of degrading to a no-TUN SOCKS5 listener
//! into the room network.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddrV4, TcpListener};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use vaultplay_core::{
    easytier_command, easytier_env, parse_peer_list, redact_room_secret, room_ip, EasytierOptions,
    RoomInvite, RoomPeer, RoomTransport, DEFAULT_RELAYS, REFLECTOR_PORT, ROOM_DEV_NAME,
    ROOM_GUEST_MAX, ROOM_GUEST_MIN, ROOM_HOST_IP,
};

use crate::privilege::{
    current_uid_is_authorized, easytier_pin, has_file_capability, helper_is_privileged,
    sha256_file, version_matches_pin, EASYTIER_VERSION,
};
use crate::{err, ExecError, Result};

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

fn executable(path: &Path) -> bool {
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
fn scrub_easytier_env(command: &mut Command) {
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("ET_") {
            command.env_remove(&key);
        }
    }
}

/// Accept a directory's EasyTier pair only when both binaries
/// are the pinned build: SHA-256 first (never execute an
/// unpinned binary to ask), then the reported version.
fn binaries_in(dir: &Path, source: &str) -> Option<EasytierBinaries> {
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

fn set_mode(path: &Path, mode: u32) -> Result<()> {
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RoomRole {
    Host,
    Guest,
}

impl RoomRole {
    pub fn label(self) -> &'static str {
        match self {
            RoomRole::Host => "host",
            RoomRole::Guest => "guest",
        }
    }
}

#[derive(Clone, Debug)]
pub struct RoomConfig {
    pub base: PathBuf,
    pub invite: RoomInvite,
    pub role: RoomRole,
    pub hostname: String,
    pub relays: Vec<String>,
    /// Advanced/testing overrides; empty/None keep production
    /// defaults (public relays, default listeners, reflector on
    /// the room address).
    pub listeners: Vec<String>,
    pub control_bind: Option<Ipv4Addr>,
    pub control_port: u16,
    pub capture_bind_fallback: bool,
    /// Reflector control address of the host peer, when it is not
    /// the invite host address + control port (same-machine tests).
    pub peer_control: Option<SocketAddrV4>,
    /// Cancellation for async startup: closing the room while
    /// provisioning/spawning is in flight cancels this token, and
    /// `start_room` then stops anything it already spawned instead
    /// of resurrecting sidecars after the close.
    pub cancel: RoomCancelToken,
}

/// Cloneable cancellation token for room startup (generation
/// guard lives in the caller; this is the cross-thread signal).
#[derive(Clone, Debug, Default)]
pub struct RoomCancelToken {
    cancelled: Arc<AtomicBool>,
}

impl RoomCancelToken {
    pub fn new() -> RoomCancelToken {
        RoomCancelToken::default()
    }
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }
    fn check(&self) -> Result<()> {
        if self.is_cancelled() {
            err("room startup cancelled")
        } else {
            Ok(())
        }
    }
}

impl RoomConfig {
    pub fn new(base: PathBuf, invite: RoomInvite, role: RoomRole) -> RoomConfig {
        RoomConfig {
            base,
            invite,
            role,
            hostname: default_hostname(role),
            relays: DEFAULT_RELAYS.iter().map(|s| s.to_string()).collect(),
            listeners: Vec::new(),
            control_bind: None,
            control_port: REFLECTOR_PORT,
            capture_bind_fallback: false,
            peer_control: None,
            cancel: RoomCancelToken::new(),
        }
    }
}

fn default_hostname(role: RoomRole) -> String {
    let host = std::fs::read_to_string("/etc/hostname")
        .map(|name| name.trim().to_string())
        .unwrap_or_default();
    let slug: String = host
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
        .take(24)
        .collect();
    if slug.is_empty() {
        format!("vaultplay-{}", role.label())
    } else {
        slug
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RoomState {
    Starting,
    /// Sidecar up; waiting for the first peer (host) or for the
    /// host to appear (guest).
    WaitingForPeers,
    Connected,
    Failed(String),
    Stopped,
}

impl RoomState {
    pub fn label(&self) -> String {
        match self {
            RoomState::Starting => "starting".to_string(),
            RoomState::WaitingForPeers => "waiting for peers".to_string(),
            RoomState::Connected => "connected".to_string(),
            RoomState::Failed(reason) => format!("failed: {reason}"),
            RoomState::Stopped => "stopped".to_string(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct RoomSnapshot {
    pub state: RoomState,
    pub role: RoomRole,
    pub invite_code: String,
    pub own_ipv4: Ipv4Addr,
    pub host_ipv4: Ipv4Addr,
    pub transport: RoomTransport,
    pub peers: Vec<RoomPeer>,
    pub reflector_stats: String,
    /// Last [`LOG_CAP`] log lines, each with its monotonic sequence
    /// number. Consumers track the last sequence they printed, so
    /// lines keep flowing after the tail reaches the cap instead of
    /// an index into a capped vec going stale.
    pub log_tail: Vec<(u64, String)>,
}

struct SessionInner {
    state: RoomState,
    peers: Vec<RoomPeer>,
    reflector_stats: String,
    logs: VecDeque<(u64, String)>,
    next_log_seq: u64,
}

pub struct RoomSession {
    config: RoomConfig,
    session_id: String,
    own_ipv4: Ipv4Addr,
    transport: RoomTransport,
    inner: Arc<Mutex<SessionInner>>,
    stop: Arc<AtomicBool>,
    easytier_child: Mutex<Option<Child>>,
    helper_child: Mutex<Option<Child>>,
    helper_stdin: Mutex<Option<std::process::ChildStdin>>,
    threads: Mutex<Vec<std::thread::JoinHandle<()>>>,
}

const LOG_CAP: usize = 300;

fn push_log(inner: &Arc<Mutex<SessionInner>>, secret: &str, line: String) {
    if let Ok(mut inner) = inner.lock() {
        let seq = inner.next_log_seq;
        inner.next_log_seq = inner.next_log_seq.wrapping_add(1);
        inner
            .logs
            .push_back((seq, redact_room_secret(&line, secret)));
        while inner.logs.len() > LOG_CAP {
            inner.logs.pop_front();
        }
    }
}

/// Lines in `tail` newer than `after_seq` (the last sequence a
/// consumer already showed). Works across the cap: evicted lines
/// are simply absent, new lines always carry higher sequences.
pub fn room_log_new_lines(tail: &[(u64, String)], after_seq: Option<u64>) -> Vec<String> {
    tail.iter()
        .filter(|(seq, _)| after_seq.is_none_or(|after| *seq > after))
        .map(|(_, line)| line.clone())
        .collect()
}

fn free_loopback_port() -> u16 {
    TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .and_then(|listener| listener.local_addr())
        .map(|addr| addr.port())
        .unwrap_or(15888)
}

fn random_guest_slot() -> u8 {
    let mut byte = [0u8; 1];
    if std::fs::File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(&mut byte))
        .is_err()
    {
        byte[0] = (std::process::id() % 251) as u8;
    }
    ROOM_GUEST_MIN + (byte[0] % (ROOM_GUEST_MAX - ROOM_GUEST_MIN + 1))
}

/// Environment markers identifying a managed sidecar's owner and
/// session. Preflight only ever kills a sidecar carrying these
/// markers whose owner process is provably dead; anything else
/// (another active VaultPlay, another user, a legacy sidecar with
/// no marker) is left untouched.
const SESSION_ENV: &str = "VAULTPLAY_ROOM_SESSION";
const OWNER_PID_ENV: &str = "VAULTPLAY_ROOM_OWNER_PID";
const OWNER_START_ENV: &str = "VAULTPLAY_ROOM_OWNER_START";

fn new_session_id() -> String {
    let mut bytes = [0u8; 16];
    if std::fs::File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(&mut bytes))
        .is_err()
    {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        bytes[..8].copy_from_slice(&(std::process::id() as u64).to_le_bytes());
        bytes[8..].copy_from_slice(&(nanos as u64).to_le_bytes());
    }
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Process start time from `/proc/<pid>/stat` (field 22). Together
/// with the pid it identifies one process incarnation: a reused
/// pid has a different start time.
fn proc_start_time(pid: i32) -> Option<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // comm may contain spaces/parens; fields after the last ')'
    // start at field 3 (state), so starttime (22) is index 19.
    let rest = stat.rsplit_once(')')?.1;
    rest.split_whitespace().nth(19)?.parse().ok()
}

fn owner_alive(owner_pid: i32, owner_start: Option<u64>) -> bool {
    match (proc_start_time(owner_pid), owner_start) {
        (Some(actual), Some(expected)) => actual == expected,
        // Owner identity unverifiable: treat as alive (fail safe,
        // never kill on a guess).
        _ => Path::new(&format!("/proc/{owner_pid}")).exists(),
    }
}

/// Die with the parent: a crashed/closed VaultPlay must not leave
/// easytier-core holding vaultplay0 (the next room then exits 1 on
/// the TUN/address collision) or a reflector holding sockets.
fn die_with_parent(command: &mut Command) {
    use std::os::unix::process::CommandExt;
    let parent = std::process::id() as libc::pid_t;
    unsafe {
        command.pre_exec(move || {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            // Parent already died between fork and prctl.
            if libc::getppid() != parent {
                libc::raise(libc::SIGTERM);
            }
            Ok(())
        });
    }
}

/// One process as seen in /proc, for preflight classification and
/// PID-identity revalidation before any signal.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ProcSnapshot {
    pid: i32,
    start_time: Option<u64>,
    exe: PathBuf,
    cmdline: Vec<String>,
    uid: Option<u32>,
    session: Option<String>,
    owner_pid: Option<i32>,
    owner_start: Option<u64>,
}

fn read_snapshot(pid: i32) -> Option<ProcSnapshot> {
    let proc_dir = PathBuf::from(format!("/proc/{pid}"));
    let exe = std::fs::read_link(proc_dir.join("exe")).unwrap_or_default();
    let cmdline = std::fs::read(proc_dir.join("cmdline")).unwrap_or_default();
    let cmdline: Vec<String> = cmdline
        .split(|b| *b == 0)
        .filter(|a| !a.is_empty())
        .map(|a| String::from_utf8_lossy(a).into_owned())
        .collect();
    // environ is readable only for our own processes; a foreign
    // user's sidecar yields no markers and is never touched.
    let environ = std::fs::read(proc_dir.join("environ")).unwrap_or_default();
    let env_value = |key: &str| -> Option<String> {
        environ
            .split(|b| *b == 0)
            .filter_map(|entry| {
                let entry = String::from_utf8_lossy(entry);
                entry
                    .strip_prefix(key)
                    .and_then(|rest| rest.strip_prefix('='))
                    .map(str::to_string)
            })
            .next()
    };
    let uid = std::fs::read_to_string(proc_dir.join("status"))
        .ok()
        .and_then(|status| {
            status.lines().find_map(|line| {
                line.strip_prefix("Uid:")
                    .and_then(|rest| rest.split_whitespace().next())
                    .and_then(|uid| uid.parse().ok())
            })
        });
    Some(ProcSnapshot {
        pid,
        start_time: proc_start_time(pid),
        exe,
        cmdline,
        uid,
        session: env_value(SESSION_ENV).filter(|s| !s.is_empty()),
        owner_pid: env_value(OWNER_PID_ENV).and_then(|v| v.parse().ok()),
        owner_start: env_value(OWNER_START_ENV).and_then(|v| v.parse().ok()),
    })
}

fn is_managed_sidecar(snap: &ProcSnapshot, core_canon: &Path, helper_canon: Option<&Path>) -> bool {
    let is_easytier = snap.exe == core_canon
        && snap
            .cmdline
            .windows(2)
            .any(|w| w[0] == "--dev-name" && w[1] == ROOM_DEV_NAME);
    let is_reflector = helper_canon == Some(snap.exe.as_path())
        && snap.cmdline.get(1).map(String::as_str) == Some("reflect");
    is_easytier || is_reflector
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SidecarDecision {
    /// Marked sidecar whose owner is provably dead: safe to close.
    Stale,
    /// Another active session (or another user): never touch.
    ForeignActive,
    /// No owner/session marker (legacy or unreadable): never touch.
    Unknown,
}

fn classify_sidecar(
    snap: &ProcSnapshot,
    self_pid: i32,
    self_uid: u32,
    owner_is_alive: impl Fn(i32, Option<u64>) -> bool,
) -> SidecarDecision {
    if snap.pid == self_pid {
        return SidecarDecision::ForeignActive;
    }
    if snap.uid != Some(self_uid) {
        return SidecarDecision::ForeignActive;
    }
    let (Some(_session), Some(owner_pid), Some(owner_start)) =
        (&snap.session, snap.owner_pid, snap.owner_start)
    else {
        return SidecarDecision::Unknown;
    };
    if owner_pid <= 0 || owner_start == 0 {
        // Marker present but owner identity unverifiable.
        return SidecarDecision::Unknown;
    }
    if owner_pid == self_pid || owner_is_alive(owner_pid, snap.owner_start) {
        return SidecarDecision::ForeignActive;
    }
    SidecarDecision::Stale
}

/// Same process incarnation as captured earlier? PID reuse, an
/// exec, or a different session all fail this, so a signal is
/// never delivered to whatever now holds the pid.
fn identity_matches(captured: &ProcSnapshot, current: Option<&ProcSnapshot>) -> bool {
    match current {
        Some(current) => {
            current.pid == captured.pid
                && current.start_time.is_some()
                && current.start_time == captured.start_time
                && current.exe == captured.exe
                && current.cmdline == captured.cmdline
                && current.session == captured.session
                && current.owner_pid == captured.owner_pid
        }
        None => false,
    }
}

/// Close stale managed sidecars from a previous VaultPlay
/// instance before starting a room. Only a sidecar carrying our
/// owner/session markers whose owner process is provably dead is
/// signalled, and its PID identity is revalidated immediately
/// before SIGTERM and again before SIGKILL. Another active
/// session's sidecars, another user's, and unmarked legacy
/// sidecars are reported and left alone.
fn preflight_stale_sidecars(
    core: &Path,
    helper: Option<&Path>,
    cancel: &RoomCancelToken,
    progress: &mut dyn FnMut(&str),
) {
    let core_canon = std::fs::canonicalize(core).unwrap_or_else(|_| core.to_path_buf());
    let helper_canon = helper.map(|h| std::fs::canonicalize(h).unwrap_or_else(|_| h.to_path_buf()));
    let self_pid = std::process::id() as i32;
    let self_uid = unsafe { libc::geteuid() };
    let mut stale: Vec<ProcSnapshot> = Vec::new();
    let mut skipped = 0usize;
    if let Ok(entries) = std::fs::read_dir("/proc") {
        for entry in entries.flatten() {
            let Some(pid) = entry
                .file_name()
                .to_str()
                .and_then(|name| name.parse::<i32>().ok())
            else {
                continue;
            };
            if pid == self_pid {
                continue;
            }
            let Some(snap) = read_snapshot(pid) else {
                continue;
            };
            if !is_managed_sidecar(&snap, &core_canon, helper_canon.as_deref()) {
                continue;
            }
            match classify_sidecar(&snap, self_pid, self_uid, owner_alive) {
                SidecarDecision::Stale => stale.push(snap),
                SidecarDecision::ForeignActive | SidecarDecision::Unknown => skipped += 1,
            }
        }
    }
    if skipped > 0 {
        progress(&format!(
            "Leaving {skipped} room sidecar(s) from another/unknown session untouched."
        ));
    }
    if stale.is_empty() || cancel.is_cancelled() {
        return;
    }
    let pids: Vec<i32> = stale.iter().map(|snap| snap.pid).collect();
    progress(&format!(
        "Closing stale room sidecar(s) from a previous session: {pids:?}…"
    ));
    for snap in &stale {
        if identity_matches(snap, read_snapshot(snap.pid).as_ref()) {
            unsafe { libc::kill(snap.pid, libc::SIGTERM) };
        }
    }
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline && !cancel.is_cancelled() {
        if stale
            .iter()
            .all(|snap| !identity_matches(snap, read_snapshot(snap.pid).as_ref()))
            && !tun_interface_up()
        {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    if cancel.is_cancelled() {
        return;
    }
    for snap in &stale {
        if identity_matches(snap, read_snapshot(snap.pid).as_ref()) {
            unsafe { libc::kill(snap.pid, libc::SIGKILL) };
        }
    }
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline && tun_interface_up() && !cancel.is_cancelled() {
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn tun_interface_up() -> bool {
    Path::new("/sys/class/net").join(ROOM_DEV_NAME).exists()
}

/// Start a room session: provision EasyTier if needed, spawn the
/// sidecar and reflector, and supervise them on background
/// threads. Returns once processes are spawned; readiness and
/// peer state arrive through `snapshot()`.
pub fn start_room(config: RoomConfig, progress: &mut dyn FnMut(&str)) -> Result<Arc<RoomSession>> {
    // Cancellation checkpoints across the whole async startup:
    // a close during provisioning, preflight or spawning must not
    // resurrect sidecars afterwards.
    config.cancel.check()?;
    let binaries = ensure_easytier(&config.base, progress)?;
    config.cancel.check()?;
    let helper = find_room_helper();
    preflight_stale_sidecars(&binaries.core, helper.as_deref(), &config.cancel, progress);
    config.cancel.check()?;
    let prerequisites = room_prerequisites(&config.base);
    if !prerequisites.tun_capability {
        // No degraded fallback: a room without the TUN grant
        // would need a SOCKS5/port-forward listener into the
        // room network, which is exactly the surface phase 1
        // removes. Fail before spawning anything, naming the
        // one-time grant.
        return err(
            "TUN permission not granted yet: run the one-time permission grant \
             (Grant permission button or `sandbox room grant`) before opening \
             a room; there is no no-TUN fallback",
        );
    }
    let transport = RoomTransport::Tun;
    let own_ipv4 = match config.role {
        RoomRole::Host => config.invite.host_ipv4,
        RoomRole::Guest => room_ip(random_guest_slot()),
    };
    let rpc_port = free_loopback_port();
    let rpc_portal = format!("127.0.0.1:{rpc_port}");
    let argv = easytier_command(
        &binaries.core.to_string_lossy(),
        &config.invite,
        &EasytierOptions {
            hostname: config.hostname.clone(),
            ipv4: own_ipv4,
            relays: config.relays.clone(),
            rpc_portal: rpc_portal.clone(),
            listeners: config.listeners.clone(),
        },
    );
    progress(&format!(
        "Starting EasyTier room as {} at {own_ipv4} ({})…",
        config.role.label(),
        transport.label()
    ));
    let mut command = Command::new(&argv[0]);
    command
        .args(&argv[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // Scrub every inherited ET_* (config file, proxy networks,
    // SOCKS5, port forwards, exit nodes all read from the
    // environment), then set exactly the room secret.
    scrub_easytier_env(&mut command);
    for (key, value) in easytier_env(&config.invite) {
        command.env(key, value);
    }
    // Owner/session markers for preflight (see classify_sidecar).
    let session_id = new_session_id();
    command.env(SESSION_ENV, &session_id);
    command.env(OWNER_PID_ENV, std::process::id().to_string());
    command.env(
        OWNER_START_ENV,
        proc_start_time(std::process::id() as i32)
            .unwrap_or(0)
            .to_string(),
    );
    die_with_parent(&mut command);
    config.cancel.check()?;
    let mut child = command
        .spawn()
        .map_err(|e| ExecError::Message(format!("cannot start easytier-core {}: {e}", argv[0])))?;
    if config.cancel.is_cancelled() {
        terminate(&mut child);
        return err("room startup cancelled");
    }
    let inner = Arc::new(Mutex::new(SessionInner {
        state: RoomState::Starting,
        peers: Vec::new(),
        reflector_stats: String::new(),
        logs: VecDeque::new(),
        next_log_seq: 0,
    }));
    let stop = Arc::new(AtomicBool::new(false));
    let secret = config.invite.network_secret.clone();
    let mut threads = Vec::new();
    for stream in [
        child
            .stdout
            .take()
            .map(|s| Box::new(s) as Box<dyn Read + Send>),
        child
            .stderr
            .take()
            .map(|s| Box::new(s) as Box<dyn Read + Send>),
    ]
    .into_iter()
    .flatten()
    {
        let inner = inner.clone();
        let secret = secret.clone();
        threads.push(std::thread::spawn(move || {
            for line in BufReader::new(stream).lines().map_while(|l| l.ok()) {
                push_log(&inner, &secret, format!("easytier: {line}"));
            }
        }));
    }

    let session = Arc::new(RoomSession {
        own_ipv4,
        transport,
        inner: inner.clone(),
        stop: stop.clone(),
        easytier_child: Mutex::new(Some(child)),
        helper_child: Mutex::new(None),
        helper_stdin: Mutex::new(None),
        threads: Mutex::new(Vec::new()),
        session_id,
        config,
    });
    push_log(
        &inner,
        &secret,
        format!(
            "room {} as {} at {own_ipv4} via {} (easytier {} from {})",
            session.config.invite.network_name,
            session.config.role.label(),
            transport.label(),
            binaries.version,
            binaries.source
        ),
    );
    // Reflector helper for broadcast discovery. Capture needs
    // the CAP_NET_RAW grant; without it the helper still runs
    // (and authenticates its caller when it holds the
    // capability) and direct-IP join works.
    {
        match helper {
            Some(helper_path) => {
                if let Err(e) = session.spawn_helper(&helper_path, &mut threads) {
                    push_log(
                        &inner,
                        &secret,
                        format!("reflector unavailable: {e}; direct-IP join still works"),
                    );
                }
            }
            None => push_log(
                &inner,
                &secret,
                "reflector unavailable: vaultplay-room-helper not found; \
                 direct-IP join still works"
                    .to_string(),
            ),
        }
    }

    if session.config.cancel.is_cancelled() {
        session.stop();
        return err("room startup cancelled");
    }

    // Supervisor: peer polling, TUN verification, guest slot
    // collision re-roll is handled by reporting; see snapshot.
    {
        let session = session.clone();
        let cli = binaries.cli.clone();
        threads.push(std::thread::spawn(move || {
            session.supervise(&cli, &rpc_portal)
        }));
    }
    if let Ok(mut slot) = session.threads.lock() {
        slot.extend(threads);
    }
    if session.config.cancel.is_cancelled() {
        session.stop();
        return err("room startup cancelled");
    }
    Ok(session)
}

impl RoomSession {
    fn spawn_helper(
        &self,
        helper_path: &Path,
        threads: &mut Vec<std::thread::JoinHandle<()>>,
    ) -> Result<()> {
        let control_bind = self.config.control_bind.unwrap_or(self.own_ipv4);
        let capture = if self.config.capture_bind_fallback {
            "bind"
        } else {
            "packet"
        };
        let initial_peers: Vec<serde_json::Value> =
            match (self.config.role, self.config.peer_control) {
                (_, Some(peer)) => vec![serde_json::json!({
                    "room": self.config.invite.host_ipv4.to_string(),
                    "control": peer.to_string(),
                })],
                (RoomRole::Guest, None) => vec![serde_json::json!({
                    "room": self.config.invite.host_ipv4.to_string(),
                    "control": format!(
                        "{}:{}",
                        self.config.invite.host_ipv4, self.config.control_port
                    ),
                })],
                (RoomRole::Host, None) => Vec::new(),
            };
        let config_json = serde_json::json!({
            "secret": self.config.invite.network_secret,
            "own_ipv4": self.own_ipv4.to_string(),
            "control_bind": control_bind.to_string(),
            "control_port": self.config.control_port,
            "discovery_ports": self.config.invite.discovery_ports,
            "peers": initial_peers,
            "capture": capture,
            "reinject_bind": control_bind.to_string(),
        });
        let mut command = Command::new(helper_path);
        command
            .arg("reflect")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command.env(SESSION_ENV, &self.session_id);
        command.env(OWNER_PID_ENV, std::process::id().to_string());
        command.env(
            OWNER_START_ENV,
            proc_start_time(std::process::id() as i32)
                .unwrap_or(0)
                .to_string(),
        );
        die_with_parent(&mut command);
        let mut child = command.spawn().map_err(|e| {
            ExecError::Message(format!(
                "cannot start vaultplay-room-helper {}: {e}",
                helper_path.display()
            ))
        })?;
        let mut stdin = child.stdin.take().expect("piped stdin");
        writeln!(stdin, "{config_json}")
            .map_err(|e| ExecError::Message(format!("cannot configure reflector: {e}")))?;
        let secret = self.config.invite.network_secret.clone();
        for stream in [
            child
                .stdout
                .take()
                .map(|s| Box::new(s) as Box<dyn Read + Send>),
            child
                .stderr
                .take()
                .map(|s| Box::new(s) as Box<dyn Read + Send>),
        ]
        .into_iter()
        .flatten()
        {
            let inner = self.inner.clone();
            let secret = secret.clone();
            threads.push(std::thread::spawn(move || {
                for line in BufReader::new(stream).lines().map_while(|l| l.ok()) {
                    if let Some(stats) = line.strip_prefix("STATS ") {
                        if let Ok(mut inner) = inner.lock() {
                            inner.reflector_stats = stats.to_string();
                        }
                    } else {
                        push_log(&inner, &secret, line);
                    }
                }
            }));
        }
        if let Ok(mut slot) = self.helper_stdin.lock() {
            *slot = Some(stdin);
        }
        if let Ok(mut slot) = self.helper_child.lock() {
            *slot = Some(child);
        }
        Ok(())
    }

    fn supervise(&self, cli: &Path, rpc_portal: &str) {
        let started = Instant::now();
        let mut tun_checked = false;
        while !self.stop.load(Ordering::Relaxed) {
            // Sidecar death is a session failure, not a silent hang.
            if let Ok(mut slot) = self.easytier_child.lock() {
                if let Some(child) = slot.as_mut() {
                    match child.try_wait() {
                        Ok(Some(status)) => {
                            if let Ok(mut inner) = self.inner.lock() {
                                inner.state = RoomState::Failed(format!(
                                    "easytier-core exited with {status}; see room log"
                                ));
                            }
                            return;
                        }
                        Ok(None) => {}
                        Err(_) => {}
                    }
                }
            }
            if self.transport == RoomTransport::Tun
                && !tun_checked
                && started.elapsed() > Duration::from_secs(5)
            {
                tun_checked = true;
                if !tun_interface_up() {
                    push_log(
                        &self.inner,
                        &self.config.invite.network_secret,
                        format!(
                            "warning: TUN interface {ROOM_DEV_NAME} not present \
                             after 5s; room traffic may not route"
                        ),
                    );
                }
            }
            match query_peers(cli, rpc_portal) {
                Ok(peers) => {
                    // Shared/relay nodes also appear in the peer
                    // list (no room address); only room-subnet
                    // peers count as players.
                    let remote: Vec<&RoomPeer> = peers
                        .iter()
                        .filter(|peer| {
                            !peer.is_local()
                                && peer.ipv4.map(vaultplay_core::is_room_ip).unwrap_or(false)
                        })
                        .collect();
                    // Guest slot collision: another peer already
                    // holds our address. Report it; the UI/CLI
                    // restarts the session to re-roll.
                    let collision = remote.iter().any(|peer| peer.ipv4 == Some(self.own_ipv4));
                    if let Ok(mut inner) = self.inner.lock() {
                        inner.peers = peers.clone();
                        inner.state = if collision {
                            RoomState::Failed(format!(
                                "room address {} is already used by another \
                                 peer; close and rejoin to take a new slot",
                                self.own_ipv4
                            ))
                        } else if remote.is_empty() {
                            RoomState::WaitingForPeers
                        } else {
                            RoomState::Connected
                        };
                    }
                    self.feed_reflector_peers(&peers);
                }
                Err(e) => {
                    if started.elapsed() > Duration::from_secs(10) {
                        if let Ok(mut inner) = self.inner.lock() {
                            if inner.state == RoomState::Starting {
                                inner.state = RoomState::Failed(format!(
                                    "easytier-core not answering status queries: {e}"
                                ));
                            }
                        }
                    }
                }
            }
            for _ in 0..20 {
                if self.stop.load(Ordering::Relaxed) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }

    fn feed_reflector_peers(&self, peers: &[RoomPeer]) {
        let addrs: Vec<serde_json::Value> = peers
            .iter()
            .filter(|peer| !peer.is_local())
            .filter_map(|peer| peer.ipv4)
            .filter(|ip| vaultplay_core::is_room_ip(*ip))
            .map(|ip| {
                serde_json::json!({
                    "room": ip.to_string(),
                    "control": format!("{ip}:{}", self.config.control_port),
                })
            })
            .collect();
        if addrs.is_empty() {
            return;
        }
        if let Ok(mut slot) = self.helper_stdin.lock() {
            if let Some(stdin) = slot.as_mut() {
                let update = serde_json::json!({ "peers": addrs });
                let _ = writeln!(stdin, "{update}");
                let _ = stdin.flush();
            }
        }
    }

    pub fn snapshot(&self) -> RoomSnapshot {
        let inner = self.inner.lock().expect("room inner");
        RoomSnapshot {
            state: inner.state.clone(),
            role: self.config.role,
            invite_code: self.config.invite.code(),
            own_ipv4: self.own_ipv4,
            host_ipv4: self.config.invite.host_ipv4,
            transport: self.transport,
            peers: inner.peers.clone(),
            reflector_stats: inner.reflector_stats.clone(),
            log_tail: inner.logs.iter().cloned().collect(),
        }
    }

    /// Close the room: stop the reflector and the sidecar. The
    /// invite secret dies with the session.
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Ok(mut slot) = self.helper_stdin.lock() {
            if let Some(mut stdin) = slot.take() {
                let _ = writeln!(stdin, "{{\"quit\":true}}");
                let _ = stdin.flush();
            }
        }
        for slot in [&self.helper_child, &self.easytier_child] {
            if let Ok(mut slot) = slot.lock() {
                if let Some(mut child) = slot.take() {
                    terminate(&mut child);
                }
            }
        }
        if let Ok(mut inner) = self.inner.lock() {
            inner.state = RoomState::Stopped;
        }
    }
}

impl Drop for RoomSession {
    fn drop(&mut self) {
        self.stop();
    }
}

static SIGNAL_STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn on_stop_signal(_signal: libc::c_int) {
    SIGNAL_STOP.store(true, Ordering::Relaxed);
}

/// Install SIGINT/SIGTERM handlers that flip a flag the caller
/// polls, so a foreground room (CLI) stops its sidecars instead
/// of orphaning them. Returns the flag.
pub fn install_stop_signal_handler() -> &'static AtomicBool {
    unsafe {
        let handler = on_stop_signal as extern "C" fn(libc::c_int);
        libc::signal(libc::SIGINT, handler as usize);
        libc::signal(libc::SIGTERM, handler as usize);
    }
    &SIGNAL_STOP
}

fn terminate(child: &mut Child) {
    unsafe {
        libc::kill(child.id() as libc::pid_t, libc::SIGTERM);
    }
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(100));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return;
            }
        }
    }
}

fn query_peers(cli: &Path, rpc_portal: &str) -> Result<Vec<RoomPeer>> {
    let mut command = Command::new(cli);
    command
        .args(["-p", rpc_portal, "-o", "json", "peer", "list"])
        .stdin(Stdio::null());
    scrub_easytier_env(&mut command);
    let output = command
        .output()
        .map_err(|e| ExecError::Message(format!("cannot run easytier-cli: {e}")))?;
    if !output.status.success() {
        return err(format!(
            "easytier-cli peer list failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(parse_peer_list(&String::from_utf8_lossy(&output.stdout))?)
}

/// Doctor detail for rooms, without side effects.
pub fn room_doctor_detail(base: &Path) -> (bool, String, &'static str) {
    let prerequisites = room_prerequisites(base);
    match (&prerequisites.easytier, &prerequisites.helper) {
        (Some(binaries), Some(_)) => {
            let caps = match (
                prerequisites.tun_capability,
                prerequisites.capture_capability,
            ) {
                (true, true) => "TUN + broadcast capture granted",
                (true, false) => "TUN granted, broadcast capture not granted",
                (false, true) => "broadcast capture granted, TUN not granted",
                (false, false) => "one-time permission not granted yet",
            };
            (
                true,
                format!(
                    "EasyTier {} ({}) at {}; {caps}",
                    binaries.version,
                    binaries.source,
                    binaries.core.display()
                ),
                "",
            )
        }
        (Some(binaries), None) => (
            false,
            format!(
                "EasyTier {} present but vaultplay-room-helper is missing; \
                 broadcast discovery relay unavailable",
                binaries.version
            ),
            "reinstall VaultPlay so vaultplay-room-helper sits next to the binary",
        ),
        (None, _) => (
            true,
            format!(
                "EasyTier {EASYTIER_VERSION} will be downloaded (pinned, \
                 SHA-256 verified) on first Open to world"
            ),
            "",
        ),
    }
}

pub fn room_control_addr(ip: Ipv4Addr) -> SocketAddrV4 {
    SocketAddrV4::new(ip, REFLECTOR_PORT)
}

pub const ROOM_HOST: Ipv4Addr = ROOM_HOST_IP;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unpinned_override_is_rejected_without_executing_it() {
        // A directory whose easytier-core is not the pinned build
        // must be rejected by hash, and the binary must never be
        // executed for a version probe (it would leave a marker).
        let dir = std::env::temp_dir().join(format!(
            "vaultplay-unpinned-{}-{}",
            std::process::id(),
            new_session_id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let marker = dir.join("executed");
        for name in ["easytier-core", "easytier-cli"] {
            let script = format!(
                "#!/bin/sh\ntouch {}\necho easytier-core 2.6.4\n",
                marker.display()
            );
            std::fs::write(dir.join(name), script).unwrap();
            set_mode(&dir.join(name), 0o755).unwrap();
        }
        assert!(binaries_in(&dir, "env").is_none());
        assert!(!marker.exists(), "unpinned binary was executed");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn guest_slot_in_range() {
        for _ in 0..100 {
            let slot = random_guest_slot();
            assert!((ROOM_GUEST_MIN..=ROOM_GUEST_MAX).contains(&slot));
        }
    }
    fn snap(pid: i32, uid: Option<u32>, session: Option<&str>, owner: Option<i32>) -> ProcSnapshot {
        ProcSnapshot {
            pid,
            start_time: Some(12345),
            exe: PathBuf::from("/opt/easytier-core"),
            cmdline: vec![
                "/opt/easytier-core".into(),
                "--dev-name".into(),
                ROOM_DEV_NAME.into(),
            ],
            uid,
            session: session.map(str::to_string),
            owner_pid: owner,
            owner_start: owner.map(|_| 999),
        }
    }

    #[test]
    fn preflight_classification_never_touches_foreign_or_unknown() {
        let alive = |_: i32, _: Option<u64>| true;
        let dead = |_: i32, _: Option<u64>| false;
        // Marked, owner dead: stale.
        assert_eq!(
            classify_sidecar(
                &snap(4242, Some(1000), Some("s1"), Some(111)),
                222,
                1000,
                dead
            ),
            SidecarDecision::Stale
        );
        // Marked, owner alive: another active session.
        assert_eq!(
            classify_sidecar(
                &snap(4242, Some(1000), Some("s1"), Some(111)),
                222,
                1000,
                alive
            ),
            SidecarDecision::ForeignActive
        );
        // Owner is this process: an active room here.
        assert_eq!(
            classify_sidecar(
                &snap(4242, Some(1000), Some("s1"), Some(222)),
                222,
                1000,
                dead
            ),
            SidecarDecision::ForeignActive
        );
        // Another user, even with markers and a dead owner.
        assert_eq!(
            classify_sidecar(
                &snap(4242, Some(1001), Some("s1"), Some(111)),
                222,
                1000,
                dead
            ),
            SidecarDecision::ForeignActive
        );
        // Legacy/unmarked: unknown, untouched.
        assert_eq!(
            classify_sidecar(&snap(4242, Some(1000), None, None), 222, 1000, dead),
            SidecarDecision::Unknown
        );
        assert_eq!(
            classify_sidecar(&snap(4242, None, Some("s1"), Some(111)), 222, 1000, dead),
            SidecarDecision::ForeignActive
        );
    }

    #[test]
    fn pid_identity_revalidation_catches_reuse() {
        let captured = snap(4242, Some(1000), Some("s1"), Some(111));
        assert!(identity_matches(&captured, Some(&captured.clone())));
        let mut reused = captured.clone();
        reused.start_time = Some(54321);
        assert!(!identity_matches(&captured, Some(&reused)));
        let mut execed = captured.clone();
        execed.exe = PathBuf::from("/usr/bin/sleep");
        assert!(!identity_matches(&captured, Some(&execed)));
        let mut other_session = captured.clone();
        other_session.session = Some("s2".into());
        assert!(!identity_matches(&captured, Some(&other_session)));
        assert!(!identity_matches(&captured, None));
    }

    #[test]
    fn cancelled_startup_spawns_nothing() {
        let base =
            std::env::temp_dir().join(format!("vaultplay-room-cancel-{}", std::process::id()));
        let invite = RoomInvite::mint("Game", &[3u8; 16]);
        let config = RoomConfig::new(base, invite, RoomRole::Host);
        config.cancel.cancel();
        let mut progress = |_: &str| {};
        let error = match start_room(config, &mut progress) {
            Ok(_) => panic!("cancelled startup must fail"),
            Err(e) => e.to_string(),
        };
        assert!(error.contains("cancelled"), "{error}");
    }

    #[test]
    fn preflight_leaves_foreign_session_and_closes_stale() {
        // Fake easytier-core: a python copy that sleeps, invoked
        // with the managed cmdline shape and owner markers.
        let python = std::env::var("PATH")
            .unwrap_or_default()
            .split(':')
            .map(|dir| Path::new(dir).join("python3"))
            .find(|candidate| executable(candidate));
        let Some(python) = python else {
            eprintln!("skip: python3 not found");
            return;
        };
        let dir = std::env::temp_dir().join(format!(
            "vaultplay-preflight-{}-{}",
            std::process::id(),
            new_session_id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let core = dir.join("easytier-core");
        std::fs::copy(&python, &core).unwrap();
        let spawn_fake = |owner_pid: i32, owner_start: u64| {
            Command::new(&core)
                .args([
                    "-c",
                    "import time; time.sleep(30)",
                    "--dev-name",
                    ROOM_DEV_NAME,
                ])
                .env(SESSION_ENV, new_session_id())
                .env(OWNER_PID_ENV, owner_pid.to_string())
                .env(OWNER_START_ENV, owner_start.to_string())
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap()
        };
        // Foreign active: owner is this (alive) test process.
        let self_pid = std::process::id() as i32;
        let mut foreign = spawn_fake(self_pid, proc_start_time(self_pid).unwrap_or(0));
        // Stale: owner already exited.
        let mut short = Command::new(&core)
            .args(["-c", "pass"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let dead_pid = short.id() as i32;
        let dead_start = proc_start_time(dead_pid).unwrap_or(0);
        short.wait().unwrap();
        let mut stale = spawn_fake(dead_pid, dead_start);
        // Wait until both fakes have exec'd and are visible as
        // managed sidecars; a fixed sleep flakes under load.
        let core_canon = std::fs::canonicalize(&core).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let visible = [&foreign, &stale].iter().all(|child| {
                read_snapshot(child.id() as i32)
                    .map(|snap| is_managed_sidecar(&snap, &core_canon, None))
                    .unwrap_or(false)
            });
            if visible || Instant::now() > deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let cancel = RoomCancelToken::new();
        let mut progress = |_: &str| {};
        preflight_stale_sidecars(&core, None, &cancel, &mut progress);
        assert!(
            foreign.try_wait().unwrap().is_none(),
            "foreign active sidecar must be untouched"
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        while stale.try_wait().unwrap().is_none() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(100));
        }
        assert!(
            stale.try_wait().unwrap().is_some(),
            "stale sidecar must be closed"
        );
        let _ = foreign.kill();
        let _ = foreign.wait();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod log_seq_tests {
    use super::*;

    #[test]
    fn room_log_new_lines_flow_past_cap() {
        let inner = Arc::new(Mutex::new(SessionInner {
            state: RoomState::Starting,
            peers: Vec::new(),
            reflector_stats: String::new(),
            logs: VecDeque::new(),
            next_log_seq: 0,
        }));
        for i in 0..(LOG_CAP + 50) {
            push_log(&inner, "secret", format!("line {i}"));
        }
        let tail: Vec<(u64, String)> = inner.lock().unwrap().logs.iter().cloned().collect();
        assert_eq!(tail.len(), LOG_CAP);
        // Consumer that already saw up to seq LOG_CAP+40 still gets
        // the newest lines even though the tail length never grows.
        let new = room_log_new_lines(&tail, Some((LOG_CAP + 40) as u64));
        assert_eq!(new.len(), 9);
        assert_eq!(new.last().unwrap(), &format!("line {}", LOG_CAP + 49));
        assert_eq!(room_log_new_lines(&tail, None).len(), LOG_CAP);
    }
}
