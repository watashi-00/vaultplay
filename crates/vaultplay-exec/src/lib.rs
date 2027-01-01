//! vaultplay-exec: the isolation executor.
//!
//! Layers (defense in depth, not a VM):
//!   1. `systemd-run --user --scope` -> dedicated cgroup v2 with CPUQuota,
//!      MemoryMax, MemorySwapMax=0 and TasksMax (pids) limits.
//!   2. bubblewrap -> user/mount/pid/ipc/uts/cgroup namespaces, network
//!      namespace WITHOUT connectivity by default, read-only system dirs,
//!      isolated HOME and /work per profile, all capabilities dropped,
//!      no access to the real home (no SSH keys, browser profile, tokens).
//!
//! `build_command` is pure: it validates everything and returns argv, but
//! creates nothing on disk, so `--print-cmd` and failed validation have no
//! side effects. Callers run `ensure_profile` only after a successful
//! build, immediately before spawning. For a real run the caller should
//! hold `lock_profile` (shared) across ensure+spawn+wait; `remove_profile`
//! takes the same lock exclusively, so a profile cannot be deleted under
//! a starting or running sandbox. Known residual limits, by design: no
//! seccomp filter and no per-profile disk quota are applied (cgroup CPU,
//! memory, swap and pids caps are).
//!
//! No shell string is ever constructed; everything is argv arrays.

use std::collections::HashSet;
use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use vaultplay_core::{validate_limits, RunRequest, GAME_BIND_DST};

pub mod reflector;
pub mod room;

/// Errors from the executor. Messages are user-facing (the CLI prints them
/// as `sandbox: <msg>`), so each one names the offending value and, where
/// useful, the fix.
#[derive(Debug, thiserror::Error)]
pub enum ExecError {
    #[error("{0}")]
    Message(String),
    /// Validation failure reported by vaultplay-core (limits etc.).
    #[error("{0}")]
    Core(String),
}

impl From<vaultplay_core::Error> for ExecError {
    fn from(e: vaultplay_core::Error) -> Self {
        ExecError::Core(e.to_string())
    }
}

pub type Result<T> = std::result::Result<T, ExecError>;

fn err<T>(msg: impl Into<String>) -> Result<T> {
    Err(ExecError::Message(msg.into()))
}

fn io_err<T>(what: &str, path: &Path, e: &std::io::Error) -> Result<T> {
    Err(io_error(what, path, e))
}

pub(crate) fn io_error(what: &str, path: &Path, e: &std::io::Error) -> ExecError {
    ExecError::Message(format!("{what} {}: {e}", path.display()))
}

/// Graphical session kind of the host, as reported by the environment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionKind {
    Wayland,
    X11,
    Unknown,
}

/// Host session facts the executor needs. Constructed once by the caller
/// (CLI or UI) so `build_command` itself does not read the environment,
/// except for `SANDBOX_PROTON_DIR` (see `build_command`).
#[derive(Debug, Clone)]
pub struct HostEnv {
    pub home: PathBuf,
    pub runtime_dir: PathBuf,
    pub wayland_display: Option<String>,
    pub display: Option<String>,
    pub xauthority: Option<PathBuf>,
    pub session: SessionKind,
}

fn env_nonempty(key: &str) -> Option<String> {
    match std::env::var(key) {
        Ok(v) if !v.is_empty() => Some(v),
        _ => None,
    }
}

impl HostEnv {
    pub fn from_env() -> Self {
        // Absent/relative HOME stays empty: build_command rejects it
        // instead of silently treating "/" as the home directory.
        let home = env_nonempty("HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_default();
        let runtime_dir = match env_nonempty("XDG_RUNTIME_DIR") {
            Some(d) => PathBuf::from(d),
            None => {
                // No libc dependency: the uid comes from /proc/self metadata.
                let uid = fs::metadata("/proc/self").map(|m| m.uid()).unwrap_or(0);
                PathBuf::from(format!("/run/user/{uid}"))
            }
        };
        let wayland_display = env_nonempty("WAYLAND_DISPLAY");
        let display = env_nonempty("DISPLAY");
        let session = match env_nonempty("XDG_SESSION_TYPE").as_deref() {
            Some("wayland") => SessionKind::Wayland,
            Some("x11") => SessionKind::X11,
            _ if wayland_display.is_some() => SessionKind::Wayland,
            _ if display.is_some() => SessionKind::X11,
            _ => SessionKind::Unknown,
        };
        // Xauthority cookie: explicit env, else ~/.Xauthority, else the
        // newest mutter Xwayland cookie in the runtime dir (GNOME Wayland).
        let xauthority = env_nonempty("XAUTHORITY")
            .map(PathBuf::from)
            .filter(|p| p.is_file())
            .or_else(|| {
                if !home.is_absolute() {
                    return None;
                }
                let p = home.join(".Xauthority");
                if p.is_file() {
                    Some(p)
                } else {
                    None
                }
            })
            .or_else(|| newest_mutter_cookie(&runtime_dir));
        HostEnv {
            home,
            runtime_dir,
            wayland_display,
            display,
            xauthority,
            session,
        }
    }
}

fn newest_mutter_cookie(runtime_dir: &Path) -> Option<PathBuf> {
    let entries = fs::read_dir(runtime_dir).ok()?;
    let mut best: Option<(SystemTime, PathBuf)> = None;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !name.starts_with(".mutter-Xwaylandauth.") {
            continue;
        }
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let mtime = entry
            .metadata()
            .and_then(|m| m.modified())
            .unwrap_or(UNIX_EPOCH);
        if best.as_ref().map(|(t, _)| mtime >= *t).unwrap_or(true) {
            best = Some((mtime, path));
        }
    }
    best.map(|(_, p)| p)
}

/// Per-run exposure options. `RunRequest.proton` forces gui/audio/input on
/// regardless of these flags.
#[derive(Debug, Clone)]
pub struct ExecOptions {
    pub gui: bool,
    pub audio: bool,
    pub input: bool,
    /// Explicit Proton build directory (only used when `req.proton`).
    pub proton_dir: Option<PathBuf>,
    /// Extra environment, validated by `validate_env_key`.
    pub extra_env: Vec<(String, String)>,
    /// Wrap the command with `/proton/proton run`. The `shell` subcommand
    /// sets this to false so the user gets a plain shell with Proton env.
    pub wrap_proton: bool,
}

impl Default for ExecOptions {
    fn default() -> Self {
        ExecOptions {
            gui: false,
            audio: false,
            input: false,
            proton_dir: None,
            extra_env: Vec::new(),
            wrap_proton: true,
        }
    }
}

/// A fully validated command line, ready to spawn. Building it has no side
/// effects; `warnings` are for the caller to show before spawning.
#[derive(Debug, Clone)]
pub struct BuiltCommand {
    pub argv: Vec<String>,
    /// systemd scope unit name, e.g. `sandbox-game-1234-ab12cd34.scope`.
    pub unit: String,
    /// Resolved Proton directory when `req.proton` was set.
    pub proton_dir: Option<PathBuf>,
    /// Non-fatal exposure warnings (shared network, audio capture, X11).
    pub warnings: Vec<String>,
}

/// Filesystem facts `build_command` needs about the host (which device
/// nodes and sockets exist). Injected so command building is testable
/// without the real `/dev`; production callers use `FsProbe::real()`.
/// `build_command` re-filters every list (render nodes only, no
/// nvidia-modeset, js* only), so a sloppy probe cannot widen exposure.
#[derive(Debug, Clone, Default)]
pub struct FsProbe {
    /// Existing whitelisted `/etc` entries (absolute host paths) to bind
    /// read-only at the same path; `build_command` re-filters against the
    /// exact whitelist. `/etc/resolv.conf` is handled separately via
    /// `resolv_target`; `/etc/hosts` is only bound when network is on.
    pub etc_paths: Vec<PathBuf>,
    /// Canonical target of `/etc/resolv.conf` when it exists.
    pub resolv_target: Option<PathBuf>,
    /// Whether `/opt` exists (bound read-only, parity with the Python CLI).
    pub opt: bool,
    /// Existing `/dev/dri/renderD*` nodes (card* entries are dropped).
    pub dri_render_nodes: Vec<PathBuf>,
    /// Existing `/dev/nvidia*` nodes (nvidia-modeset is dropped).
    pub nvidia_nodes: Vec<PathBuf>,
    pub sys_dev: bool,
    pub sys_devices: bool,
    pub proc_driver_nvidia: bool,
    /// Existing `/tmp/.X11-unix/X<n>` sockets.
    pub x11_sockets: Vec<PathBuf>,
    /// Whether the Wayland socket named by `HostEnv` exists in the runtime
    /// dir (or `wayland-0` when the env names none).
    pub wayland_socket_exists: bool,
    /// Whether `HostEnv.xauthority` names an existing cookie file.
    pub xauthority_exists: bool,
    /// Existing audio sockets under the runtime dir, as relative names:
    /// any of `"pipewire-0"`, `"pulse/native"`.
    pub audio_sockets: Vec<String>,
    /// Existing `/dev/input/js*` joystick nodes (evdev is never exposed).
    pub joysticks: Vec<PathBuf>,
    /// Whether `<base>/host-libs/i386/libfreetype.so.6` was provisioned
    /// (without following symlinks). `real()` checks it under
    /// `base_dir()`; `build_command` cross-checks it against the base it
    /// actually uses and warns on mismatch.
    pub host_libs_i386: bool,
}

/// `/etc` entries a game actually needs. Whole-`/etc` bind leaks fstab,
/// machine-id and every service config, so it is never bound: when an
/// essential entry (ssl, passwd) is missing the selective binds still
/// happen and a strong warning names what will break. `build_command`
/// re-filters probe entries against this exact list, so a probe cannot
/// smuggle `/etc/shadow` in.
const ETC_WHITELIST: &[&str] = &[
    "/etc/fonts",
    "/etc/ssl",
    "/etc/vulkan",
    "/etc/OpenCL",
    "/etc/drirc.d",
    "/etc/ld.so.cache",
    "/etc/ld.so.conf",
    "/etc/ld.so.conf.d",
    "/etc/localtime",
    "/etc/timezone",
    "/etc/os-release",
    "/etc/passwd",
    "/etc/group",
    "/etc/nsswitch.conf",
    "/etc/host.conf",
    "/etc/gai.conf",
    "/etc/services",
    "/etc/protocols",
    "/etc/mime.types",
    "/etc/asound.conf",
    "/etc/alsa",
    "/etc/alternatives",
    "/etc/hosts",
];

fn list_dir_names(dir: &Path) -> Vec<PathBuf> {
    match fs::read_dir(dir) {
        Ok(entries) => entries.flatten().map(|e| e.path()).collect(),
        Err(_) => Vec::new(),
    }
}

fn file_name_str(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

impl FsProbe {
    /// Probe the real host filesystem and environment.
    pub fn real() -> Self {
        let host = HostEnv::from_env();
        let etc_paths = ETC_WHITELIST
            .iter()
            .map(PathBuf::from)
            .filter(|p| fs::symlink_metadata(p).is_ok())
            .collect();
        let resolv_target = fs::canonicalize("/etc/resolv.conf").ok();
        let dri_render_nodes = list_dir_names(Path::new("/dev/dri"))
            .into_iter()
            .filter(|p| file_name_str(p).starts_with("renderD"))
            .collect();
        let nvidia_nodes = list_dir_names(Path::new("/dev"))
            .into_iter()
            .filter(|p| file_name_str(p).starts_with("nvidia"))
            .collect();
        let x11_sockets = list_dir_names(Path::new("/tmp/.X11-unix"))
            .into_iter()
            .filter(|p| parse_x11_socket_name(&file_name_str(p)).is_some())
            .collect();
        let wayland_socket_exists = wayland_socket_path(&host)
            .map(|p| p.0.exists())
            .unwrap_or(false);
        let mut audio_sockets = Vec::new();
        for name in ["pipewire-0", "pulse/native"] {
            if host.runtime_dir.join(name).exists() {
                audio_sockets.push(name.to_string());
            }
        }
        let joysticks = list_dir_names(Path::new("/dev/input"))
            .into_iter()
            .filter(|p| is_joystick_name(&file_name_str(p)))
            .collect();
        FsProbe {
            etc_paths,
            resolv_target,
            opt: Path::new("/opt").is_dir(),
            dri_render_nodes,
            nvidia_nodes,
            sys_dev: Path::new("/sys/dev").is_dir(),
            sys_devices: Path::new("/sys/devices").is_dir(),
            proc_driver_nvidia: Path::new("/proc/driver/nvidia").is_dir(),
            x11_sockets,
            wayland_socket_exists,
            xauthority_exists: host
                .xauthority
                .as_ref()
                .map(|p| p.is_file())
                .unwrap_or(false),
            audio_sockets,
            joysticks,
            host_libs_i386: host_libs_state(&base_dir()) == HostLibs::Present,
        }
    }
}

/// `X<n>` socket basename -> display number.
fn parse_x11_socket_name(name: &str) -> Option<u32> {
    let digits = name.strip_prefix('X')?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

fn is_joystick_name(name: &str) -> bool {
    match name.strip_prefix("js") {
        Some(rest) => !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()),
        None => false,
    }
}

/// A socket name that is a plain basename: no traversal, no separators.
/// Host env values become bind sources, so `WAYLAND_DISPLAY=../bus` must
/// never reach a bind.
fn valid_socket_basename(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        && !name.contains("..")
}

/// Resolve the host Wayland socket path from `WAYLAND_DISPLAY`.
/// A plain basename lives in the runtime dir. An absolute path is accepted
/// only when it sits directly inside the runtime dir (some compositors
/// export the full path); anything else (relative path with separators,
/// traversal, another directory) is refused, because the value becomes a
/// bind source. Returns (host socket path, basename used inside).
fn wayland_socket_path(host: &HostEnv) -> Option<(PathBuf, String)> {
    let name = host
        .wayland_display
        .clone()
        .unwrap_or_else(|| "wayland-0".to_string());
    if name.starts_with('/') {
        let path = PathBuf::from(&name);
        let base = path.file_name()?.to_string_lossy().into_owned();
        if !valid_socket_basename(&base) {
            return None;
        }
        // Lexical parent must be the runtime dir; canonical comparison
        // when both exist (runtime dir itself is often a symlink target).
        let parent = path.parent()?;
        let same = parent == host.runtime_dir
            || match (
                fs::canonicalize(parent),
                fs::canonicalize(&host.runtime_dir),
            ) {
                (Ok(a), Ok(b)) => a == b,
                _ => false,
            };
        if same {
            Some((path, base))
        } else {
            None
        }
    } else if valid_socket_basename(&name) {
        Some((host.runtime_dir.join(&name), name))
    } else {
        None
    }
}

/// Provisioned i386 host libs under `<base>/host-libs/i386`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HostLibs {
    Present,
    Absent,
    /// A component is a symlink: never follow it into an
    /// LD_LIBRARY_PATH directory.
    Symlinked,
}

fn host_libs_state(base: &Path) -> HostLibs {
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
fn path_within(path: &Path, ancestor: &Path) -> bool {
    path == ancestor || path.starts_with(ancestor)
}

/// Operator-provisioned native Windows DLLs under `<base>/host-dlls`.
/// `i386` goes to the 32-bit system directory (`syswow64`), `x86_64` to
/// the 64-bit one (`system32`). Only regular `.dll` files are copied;
/// symlinks anywhere in the source are refused.
const HOST_DLL_ARCHES: &[(&str, &str)] = &[
    ("i386", "home/proton-compat/pfx/drive_c/windows/syswow64"),
    ("x86_64", "home/proton-compat/pfx/drive_c/windows/system32"),
];

struct HostDll {
    src: PathBuf,
    name: String,
    target_rel: &'static str,
}

fn collect_host_dlls(base: &Path) -> Result<Vec<HostDll>> {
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
fn ensure_real_profile_dir(prof: &Path, rel: &str) -> Result<PathBuf> {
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

/// Home subdirectories that are credential/config stores. Binding any of
/// these (or anything under them) hands the game the very data the
/// sandbox exists to withhold. Steam library paths under dot-dirs are the
/// one legitimate exception, handled separately.
const SENSITIVE_HOME_DIRS: &[&str] = &[
    ".ssh",
    ".gnupg",
    ".aws",
    ".azure",
    ".kube",
    ".docker",
    ".config",
    ".mozilla",
    ".thunderbird",
    ".password-store",
    ".local/share/keyrings",
    ".var/app/com.valvesoftware.Steam/.local/share/Steam/config",
];

/// Whole-collection home directories: binding `~/Downloads` itself is a
/// generic exposure; binding `~/Downloads/<game>` is the normal case.
const GENERIC_HOME_DIRS: &[&str] = &[
    "Documents",
    "Downloads",
    "Desktop",
    "Pictures",
    "Videos",
    "Music",
    "Games",
    "snap",
];

fn is_steam_library_game(home: &Path, src: &Path) -> bool {
    // <steam base>/steamapps/common/<game>[/...] under the known bases.
    let bases = [
        home.join(".local/share/Steam"),
        home.join(".steam/steam"),
        home.join(".steam/root"),
        home.join(".var/app/com.valvesoftware.Steam/.local/share/Steam"),
    ];
    bases.iter().any(|base| {
        let common = base.join("steamapps/common");
        src.starts_with(&common) && src != common
    })
}

/// Guard a canonicalized user bind source. The destination denylist alone
/// is not enough: `--bind ~:/work/x` or `--bind ~/.ssh:/work/x` would
/// mount the real home into the sandbox. Specific game folders inside the
/// home (`~/Games/<game>`, `~/Downloads/<game>`, Steam library games)
/// stay allowed and earn a warning; generic or sensitive sources are
/// refused. Returns warnings for allowed-but-notable sources.
fn validate_bind_src(
    src: &Path,
    writable: bool,
    base: &Path,
    profile: &str,
    host: &HostEnv,
) -> Result<Vec<String>> {
    use std::os::unix::fs::FileTypeExt;
    let mut warnings = Vec::new();
    let shown = src.display();
    if src == Path::new("/") {
        return err("bind source must not be the filesystem root");
    }
    if let Ok(md) = fs::symlink_metadata(src) {
        let ft = md.file_type();
        if ft.is_socket() || ft.is_fifo() || ft.is_char_device() || ft.is_block_device() {
            return err(format!(
                "bind source {shown} is a device/socket/fifo; devices enter                  only through the executor's own GPU/joystick surface"
            ));
        }
    }
    for root in ["/sys", "/proc", "/dev", "/etc", "/root", "/boot"] {
        if path_within(src, Path::new(root)) {
            return err(format!(
                "bind source {shown} is inside {root}: system trees are                  exposed only through the executor's selective binds"
            ));
        }
    }
    // Runtime dir (session bus, audio/display sockets, keyring) and the
    // wider /run, except removable media mounts.
    if path_within(src, &host.runtime_dir) || host.runtime_dir.starts_with(src) {
        return err(format!(
            "bind source {shown} covers the session runtime directory {}",
            host.runtime_dir.display()
        ));
    }
    if path_within(src, Path::new("/run")) && !src.starts_with("/run/media") {
        return err(format!(
            "bind source {shown} is inside /run: session sockets and              service state are not bindable (removable media under              /run/media/<user>/<label> is allowed)"
        ));
    }
    if src == Path::new("/run/media") || src.parent() == Some(Path::new("/run/media")) {
        return err(format!(
            "bind source {shown} is a generic removable-media directory;              bind the specific folder on the device instead"
        ));
    }
    // An installed game lives inside its own profile and is bound at
    // Proton's game-drive path. Allow exactly that profile's home/work
    // trees (already the sandbox's own mounts), compared canonically so
    // a symlink into another profile still resolves outside and is
    // refused below. The profile root itself stays unbindable.
    let canonical_base = fs::canonicalize(base).unwrap_or_else(|_| base.to_path_buf());
    let own_profile = canonical_base.join("profiles").join(profile);
    if let Ok(own_profile) = fs::canonicalize(&own_profile) {
        if path_within(src, &own_profile.join("home"))
            || path_within(src, &own_profile.join("work"))
        {
            return Ok(warnings);
        }
    }
    // Other profiles (and the base itself) are never bindable: that would
    // cross the per-profile isolation boundary.
    let profiles = canonical_base.join("profiles");
    if src == canonical_base || path_within(src, &profiles) {
        return err(format!(
            "bind source {shown} is inside the sandbox base {}; profiles              are isolated from each other",
            base.display()
        ));
    }
    // Another user's home: the whole directory or its hidden stores are
    // never a legitimate game bind.
    if let Ok(rel) = src.strip_prefix("/home") {
        let comps: Vec<String> = rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect();
        let own = host.home.is_absolute() && path_within(src, &host.home);
        if !own
            && !comps.is_empty()
            && (comps.len() == 1 || comps.get(1).map(|c| c.starts_with('.')).unwrap_or(false))
        {
            return err(format!(
                "bind source {shown} is another user's home directory or a                  hidden store inside it; refusing"
            ));
        }
    }
    let home = &host.home;
    if home.is_absolute() {
        if src == home || home.starts_with(src) {
            return err(format!(
                "bind source {shown} is the real home directory (or a                  parent of it); bind the specific game folder instead"
            ));
        }
        if let Ok(rel) = src.strip_prefix(home) {
            let first = rel
                .components()
                .next()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .unwrap_or_default();
            let depth = rel.components().count();
            let sensitive = SENSITIVE_HOME_DIRS
                .iter()
                .any(|d| path_within(src, &home.join(d)));
            if sensitive {
                return err(format!(
                    "bind source {shown} is inside a credential/config                      store under the real home; refusing"
                ));
            }
            if first.starts_with('.') && !is_steam_library_game(home, src) {
                return err(format!(
                    "bind source {shown} is inside a hidden directory of                      the real home ({first}); only Steam library games                      under the known Steam bases may be bound from there"
                ));
            }
            if depth == 1 && GENERIC_HOME_DIRS.contains(&first.as_str()) {
                return err(format!(
                    "bind source {shown} is the whole ~/{first} collection;                      bind the specific game folder inside it instead"
                ));
            }
            warnings.push(format!(
                "bind source {shown} is inside the real home directory{};                  the program can {} everything under it",
                if writable { " and writable" } else { "" },
                if writable { "read and modify" } else { "read" }
            ));
        }
    }
    if writable && warnings.is_empty() {
        warnings.push(format!(
            "writable bind {shown}: the program can modify everything under it"
        ));
    }
    Ok(warnings)
}

/// Guard a resolved Proton directory: it is bound read-only at /proton,
/// so `--proton-dir ~` must not mount the whole home. A Proton build
/// inside a profile or the runtime dir is likewise refused; builds under
/// Steam bases or a plain folder are the normal case.
fn validate_proton_dir(dir: &Path, base: &Path, host: &HostEnv) -> Result<PathBuf> {
    let canonical = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let shown = canonical.display();
    if canonical == Path::new("/") {
        return err("proton directory must not be the filesystem root");
    }
    if host.home.is_absolute() && (canonical == host.home || host.home.starts_with(&canonical)) {
        return err(format!(
            "proton directory {shown} is the real home directory (or a              parent of it); point --proton-dir at the Proton build folder"
        ));
    }
    if path_within(&canonical, &base.join("profiles")) {
        return err(format!(
            "proton directory {shown} is inside a sandbox profile;              Proton must live outside the profiles it serves"
        ));
    }
    if path_within(&canonical, &host.runtime_dir) {
        return err(format!(
            "proton directory {shown} is inside the session runtime directory"
        ));
    }
    Ok(canonical)
}

/// Refuse when any existing host component equivalent to a bind
/// destination is a symlink. Destinations under /work map to
/// `<profile>/work/...`; a link planted there (`work/x -> /etc`) would
/// otherwise redirect bwrap's mount-point creation outside the profile.
/// The cookie destination `<profile>/home/.Xauthority` is checked the
/// same way. Call after `ensure_profile`, immediately before spawning;
/// `build_command` also runs it for profiles that already exist.
pub fn validate_spawn_paths(base: &Path, req: &RunRequest) -> Result<()> {
    let prof = profile_dir(base, &req.profile)?;
    for sub in ["home", "work"] {
        reject_symlink(&prof.join(sub), "profile directory")?;
    }
    reject_symlink(
        &prof.join("home/.Xauthority"),
        "Xauthority cookie destination",
    )?;
    for bind in &req.binds {
        let dst = validate_bind_dst(&bind.dst)?;
        if let Some(rel) = dst.strip_prefix("/work/") {
            let mut current = prof.join("work");
            for comp in rel.split('/') {
                current.push(comp);
                reject_symlink(&current, "bind destination inside profile")?;
            }
        }
    }
    Ok(())
}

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

fn create_dir_0700(path: &Path) -> Result<()> {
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
fn ensure_machine_id(profile: &Path) -> Result<PathBuf> {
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

fn valid_machine_id(value: &str) -> bool {
    value.len() == 32 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

fn synthetic_machine_id(profile: &Path) -> Option<PathBuf> {
    let path = profile.join(".machine-id");
    let meta = fs::symlink_metadata(&path).ok()?;
    if !meta.is_file() || meta.file_type().is_symlink() {
        return None;
    }
    let value = fs::read_to_string(&path).ok()?;
    valid_machine_id(value.trim()).then_some(path)
}

fn expand_tilde(path: &Path, home: &Path) -> PathBuf {
    let s = path.to_string_lossy();
    if s == "~" {
        home.to_path_buf()
    } else if let Some(rest) = s.strip_prefix("~/") {
        home.join(rest)
    } else {
        path.to_path_buf()
    }
}

fn proton_binary(dir: &Path) -> Option<PathBuf> {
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
            "-fL",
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
        .stderr(Stdio::piped())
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

fn sha512_file(path: &Path) -> Result<String> {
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
        let asset = |suffix: &str| {
            assets.iter().find_map(|a| {
                let name = a.get("name")?.as_str()?;
                let url = a.get("browser_download_url")?.as_str()?;
                (name.starts_with("UMU-Proton-") && name.ends_with(suffix))
                    .then(|| (name.to_string(), url.to_string()))
            })
        };
        let (tar_name, tar_url) = asset(".tar.gz").ok_or_else(|| {
            ExecError::Message("Proton release has no UMU-Proton tarball".to_string())
        })?;
        let (_, sum_url) = asset(".sha512sum").ok_or_else(|| {
            ExecError::Message(
                "Proton release has no SHA-512 checksum; refusing unverified download".to_string(),
            )
        })?;
        progress(&format!("Downloading {tar_name}…"));
        let tar_path = work.join(&tar_name);
        download_https(&tar_url, &tar_path, 2 * 1024 * 1024 * 1024)?;
        let sum_path = work.join("checksum.sha512sum");
        download_https(&sum_url, &sum_path, 64 * 1024)?;
        let expected = fs::read_to_string(&sum_path)
            .unwrap_or_default()
            .split_whitespace()
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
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

/// Top-level directories a user bind may never shadow, nor anything under
/// them. `/work` itself is denied but `/work/<anything>` is the normal
/// game bind; `/home/sandbox` is denied with the rest of `/home`.
const DENIED_BIND_ROOTS: &[&str] = &[
    "bin",
    "dev",
    "etc",
    "home",
    "lib",
    "lib64",
    "opt",
    "proc",
    "proton",
    "run",
    "sbin",
    "sys",
    "tmp",
    "usr",
    "sandbox-libs",
];

/// Normalize a bind destination by path components and check it against
/// the denylist. Component-wise normalization is the point: `//etc`,
/// `/./etc`, `/work/../etc` and `/etc/` all resolve to `/etc` before the
/// check, so lexical tricks cannot bypass it (the Python version's
/// `normpath` preserved a leading `//` and let `//etc` through).
/// Returns the normalized destination.
pub fn validate_bind_dst(dst: &str) -> Result<String> {
    if !dst.starts_with('/') {
        return err(format!(
            "bind destination must be absolute inside the sandbox: {dst:?}"
        ));
    }
    if dst.contains('\0') {
        return err(format!("bind destination contains a NUL byte: {dst:?}"));
    }
    let mut parts: Vec<&str> = Vec::new();
    for comp in dst.split('/') {
        match comp {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    if parts.is_empty() {
        return err("bind destination would shadow a protected path: \"/\"");
    }
    let normalized = format!("/{}", parts.join("/"));
    let root = parts[0];
    if DENIED_BIND_ROOTS.contains(&root) {
        return err(format!(
            "bind destination would shadow a protected path: {normalized:?}"
        ));
    }
    if root == "work" && parts.len() == 1 {
        return err("bind destination would shadow a protected path: \"/work\" (bind under /work/<name> instead)");
    }
    Ok(normalized)
}

/// Environment keys the executor owns; `--env` may never set them.
const DENIED_ENV_EXACT: &[&str] = &[
    "HOME",
    "PATH",
    "XAUTHORITY",
    "DISPLAY",
    "WAYLAND_DISPLAY",
    "SSLKEYLOGFILE",
    "WINEPREFIX",
    "PROTON_USE_WOW64",
    "SANDBOX_PROFILE",
    // Loader/driver selection by path or name: these turn a tuning knob
    // into code loading from a bind-mounted folder.
    "VK_ICD_FILENAMES",
    "VK_DRIVER_FILES",
    "VK_LAYER_PATH",
    "VK_INSTANCE_LAYERS",
    "VK_DEVICE_LAYERS",
    "VK_LOADER_DRIVERS_SELECT",
    "VK_LOADER_DRIVERS_DISABLE",
    "MESA_LOADER_DRIVER_OVERRIDE",
    "LIBVA_DRIVERS_PATH",
    "WINEDLLPATH",
    "WINELOADER",
    "PROTON_REMOTE_DEBUG_CMD",
    "PROTON_NVIDIA_LIBS",
    "MANGOHUD_DLSYM",
];
const DENIED_ENV_PREFIXES: &[&str] = &["LD_", "XDG_", "STEAM_COMPAT_", "DBUS_"];

/// Exact allowlist for `--env`: locale/terminal plus named graphics,
/// Wine and Proton tuning knobs. Prefixes (WINE*, PROTON*, VK_*, MESA*,
/// DXVK*) are deliberately NOT allowed: they also match loader and
/// command-execution variables (WINEDLLPATH, PROTON_REMOTE_DEBUG_CMD,
/// VK_ICD_FILENAMES, ...). PRIME render-offload knobs are included so
/// hybrid-GPU laptops can select the discrete GPU.
const ALLOWED_ENV_EXACT: &[&str] = &[
    // locale / terminal
    "LANG",
    "TZ",
    "TERM",
    "COLORTERM",
    "NO_COLOR",
    // PRIME / hybrid GPU offload
    "__NV_PRIME_RENDER_OFFLOAD",
    "__NV_PRIME_RENDER_OFFLOAD_PROVIDER",
    "__VK_LAYER_NV_optimus",
    "DRI_PRIME",
    "__GLX_VENDOR_LIBRARY_NAME",
    // MangoHud
    "MANGOHUD",
    "MANGOHUD_CONFIG",
    "MANGOHUD_CONFIGFILE",
    // DXVK / VKD3D
    "DXVK_HUD",
    "DXVK_CONFIG",
    "DXVK_CONFIG_FILE",
    "DXVK_LOG_LEVEL",
    "DXVK_LOG_PATH",
    "DXVK_STATE_CACHE",
    "DXVK_STATE_CACHE_PATH",
    "DXVK_FRAME_RATE",
    "DXVK_FILTER_DEVICE_NAME",
    "DXVK_ASYNC",
    "VKD3D_CONFIG",
    "VKD3D_DEBUG",
    "VKD3D_FEATURE_LEVEL",
    "VKD3D_VULKAN_DEVICE",
    "VKD3D_SHADER_DEBUG",
    // Wine tuning (no loader paths)
    "WINEDEBUG",
    "WINEDLLOVERRIDES",
    "WINEESYNC",
    "WINEFSYNC",
    "WINENTSYNC",
    "WINEARCH",
    "WINE_LARGE_ADDRESS_AWARE",
    "WINE_CPU_TOPOLOGY",
    "WINE_HEAP_DELAY_FREE",
    "WINE_HIDE_EXPORTS",
    "WINE_MONO_OVERRIDES",
    "WINE_GECKO_OVERRIDES",
    // Proton tuning (executor-owned PROTON_USE_WOW64 stays denied)
    "PROTON_LOG",
    "PROTON_LOG_DIR",
    "PROTON_ENABLE_NVAPI",
    "PROTON_ENABLE_NGX_UPDATER",
    "PROTON_HIDE_NVIDIA_GPU",
    "PROTON_FORCE_LARGE_ADDRESS_AWARE",
    "PROTON_NO_ESYNC",
    "PROTON_NO_FSYNC",
    "PROTON_USE_WINED3D",
    "PROTON_DXVK_D3D8",
    "PROTON_OLD_GL_STRING",
    "PROTON_NO_D3D11",
    "PROTON_NO_D3D10",
    "PROTON_NO_D3D9",
    "PROTON_SET_GAME_DRIVE",
    "PROTON_VKD3D_HEAP",
    "PROTON_HEAP_DELAY_FREE",
    "PROTON_MEDIA_USE_GST",
    "PROTON_DUMP_DEBUG_COMMANDS",
    "PROTON_WINE_DEBUG",
    // SDL
    "SDL_VIDEODRIVER",
    "SDL_AUDIODRIVER",
    "SDL_RENDER_DRIVER",
    "SDL_GAMECONTROLLERCONFIG",
    "SDL_JOYSTICK_HIDAPI",
    "SDL_VIDEO_MINIMIZE_ON_FOCUS_LOSS",
    "SDL_MOUSE_RELATIVE_MODE_CENTER",
    // Mesa / RADV / ANV / VA-API tuning
    "MESA_GL_VERSION_OVERRIDE",
    "MESA_GLSL_VERSION_OVERRIDE",
    "MESA_EXTENSION_OVERRIDE",
    "MESA_NO_ERROR",
    "MESA_DEBUG",
    "MESA_VK_WSI_PRESENT_MODE",
    "MESA_SHADER_CACHE_DISABLE",
    "MESA_SHADER_CACHE_MAX_SIZE",
    "RADV_PERFTEST",
    "RADV_DEBUG",
    "ANV_QUEUE_THREAD",
    "ANV_DEBUG",
    "LIBVA_DRIVER_NAME",
    "VK_LOADER_DEBUG",
    // NVIDIA GL tuning
    "__GL_SYNC_TO_VBLANK",
    "__GL_THREADED_OPTIMIZATIONS",
    "__GL_SHADER_DISK_CACHE",
    "__GL_MaxFramesAllowed",
    "__GL_YIELD",
    "__GL_GSYNC_ALLOWED",
    "__GL_VRR_ALLOWED",
    "__GL_ALLOW_UNOFFICIAL_PROTOCOL",
];
/// The only allowed prefixes: locale categories and SDL hints carry no
/// loader semantics.
const ALLOWED_ENV_PREFIXES: &[&str] = &["LC_", "SDL_HINT_"];

pub fn validate_env_key(key: &str) -> Result<()> {
    let valid_name = !key.is_empty()
        && key
            .bytes()
            .next()
            .map(|b| b.is_ascii_alphabetic() || b == b'_')
            .unwrap_or(false)
        && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    if !valid_name {
        return err(format!("invalid environment variable name: {key:?}"));
    }
    if DENIED_ENV_EXACT.contains(&key) || DENIED_ENV_PREFIXES.iter().any(|p| key.starts_with(p)) {
        return err(format!(
            "--env may not override protected variable {key} (the sandbox sets it itself,              or it selects loaders/drivers by path)"
        ));
    }
    if ALLOWED_ENV_EXACT.contains(&key) || ALLOWED_ENV_PREFIXES.iter().any(|p| key.starts_with(p)) {
        return Ok(());
    }
    err(format!(
        "--env {key} is not in the exact allowlist (locale/terminal, PRIME offload:          __NV_PRIME_RENDER_OFFLOAD, DRI_PRIME, __VK_LAYER_NV_optimus; named MangoHud,          DXVK/VKD3D, Wine, Proton, SDL, Mesa/RADV/ANV and __GL tuning knobs).          Prefixes like WINE*/VK_* are not accepted because they also match loader variables"
    ))
}

/// Parse a validated memory size (`512M`, `4G`, `1.5G`) to bytes, for the
/// sanity ceiling. `validate_limits` in core owns the format check.
fn mem_to_bytes(mem: &str) -> Option<u64> {
    let (num, mult) = match mem.chars().last()? {
        'K' | 'k' => (&mem[..mem.len() - 1], 1024u64),
        'M' | 'm' => (&mem[..mem.len() - 1], 1024 * 1024),
        'G' | 'g' => (&mem[..mem.len() - 1], 1024 * 1024 * 1024),
        'T' | 't' => (&mem[..mem.len() - 1], 1024 * 1024 * 1024 * 1024),
        _ => return None,
    };
    let value: f64 = num.parse().ok()?;
    if !value.is_finite() || value <= 0.0 {
        return None;
    }
    Some((value * mult as f64) as u64)
}

/// Memory ceiling: format-valid but absurd sizes (999999G) are rejected
/// instead of handed to systemd. 1 TiB is far above any gaming host.
const MAX_MEM_BYTES: u64 = 1024 * 1024 * 1024 * 1024;

/// Memory floor: below 16 MiB nothing useful starts, and a typo like
/// `0.1K` must not become a MemoryMax that kills the loader.
const MIN_MEM_BYTES: u64 = 16 * 1024 * 1024;

fn random_suffix() -> String {
    let mut buf = [0u8; 4];
    use std::io::Read;
    if let Ok(mut f) = fs::File::open("/dev/urandom") {
        if f.read_exact(&mut buf).is_ok() {
            return buf.iter().map(|b| format!("{b:02x}")).collect();
        }
    }
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    format!("{:08x}", nanos ^ std::process::id())
}

/// Parse a local X11 DISPLAY (`:0`, `:0.0`, `unix/:0`) to its display
/// number. Remote displays (`host:10`) are rejected: they would need the
/// host network, which is exactly what the sandbox withholds.
fn parse_display(display: &str) -> Option<u32> {
    let rest = display.strip_prefix("unix/").unwrap_or(display);
    let rest = rest.strip_prefix(':')?;
    let number = rest.split('.').next()?;
    if number.is_empty() || !number.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    number.parse().ok()
}

fn push_env(argv: &mut Vec<String>, key: &str, value: &str) {
    argv.push("--setenv".to_string());
    argv.push(key.to_string());
    argv.push(value.to_string());
}

fn push_bind(argv: &mut Vec<String>, kind: &str, src: &Path, dst: &str) {
    argv.push(kind.to_string());
    argv.push(src.to_string_lossy().into_owned());
    argv.push(dst.to_string());
}

/// Expand a grouped assignment token (`/dev/input/event7+event5`,
/// one physical device with several interfaces) into its nodes.
/// Anything malformed expands to itself and fails validation below.
fn expand_input_token(token: &str) -> Vec<String> {
    let mut parts = token.split('+');
    let Some(first) = parts.next() else {
        return Vec::new();
    };
    let mut nodes = vec![first.to_string()];
    for part in parts {
        nodes.push(format!("/dev/input/{part}"));
    }
    nodes
}

/// Exact `/dev/dri/renderD<n>` shape; a probe entry like
/// `/dev/dri/renderD128/../../etc/shadow` or `card0` never passes.
fn is_render_node(path: &Path) -> bool {
    if path.parent() != Some(Path::new("/dev/dri")) {
        return false;
    }
    match file_name_str(path).strip_prefix("renderD") {
        Some(rest) => !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()),
        None => false,
    }
}

/// Enumerated NVIDIA nodes: `nvidia<n>`, `nvidiactl`, `nvidia-uvm`.
/// Prefix matching also admitted `nvidia-uvm-tools` (profiling),
/// `nvidia-modeset` (display control) and `nvidia-caps*` (capability
/// ioctls); none of those enter.
fn is_nvidia_node(path: &Path) -> bool {
    if path.parent() != Some(Path::new("/dev")) {
        return false;
    }
    let name = file_name_str(path);
    if name == "nvidiactl" || name == "nvidia-uvm" || name == "nvidia-modeset" {
        return true;
    }
    match name.strip_prefix("nvidia") {
        Some(rest) => !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()),
        None => false,
    }
}

fn is_joystick_node(path: &Path) -> bool {
    path.parent() == Some(Path::new("/dev/input")) && is_joystick_name(&file_name_str(path))
}

/// A gamescope binary run OUTSIDE the sandbox. Gamescope needs the
/// host DRM primary node for Vulkan compositing; exposing a KMS card
/// node to the game would break the sandbox, so gamescope owns the
/// outer window and only its nested Xwayland socket enters bwrap.
/// A provisioned copy under `<base>/gamescope/root` (extracted distro
/// packages, no sudo) carries its private libs via LD_LIBRARY_PATH
/// scoped to the gamescope process.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Gamescope {
    library_path: Option<String>,
    /// Provisioned tree bin dirs for gamescopereaper/gamescopectl.
    path_prefix: Option<String>,
    host_path: PathBuf,
}

/// Placeholder substituted by `vaultplay-room-helper contained-exec`
/// once gamescope has chosen its nested Xwayland display number.
const CONTAINED_DISPLAY_TOKEN: &str = "__VAULTPLAY_CONTAINED_DISPLAY__";
const CONTAINED_SOCKET_TOKEN: &str = "__VAULTPLAY_CONTAINED_SOCKET__";

fn find_contained_helper(base: &Path, home: &Path) -> Option<PathBuf> {
    let mut candidates = vec![base.join("bin/vaultplay-room-helper")];
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("vaultplay-room-helper"));
        }
    }
    candidates.push(home.join(".local/bin/vaultplay-room-helper"));
    candidates.push(PathBuf::from("/usr/bin/vaultplay-room-helper"));
    candidates.push(PathBuf::from("/app/bin/vaultplay-room-helper"));
    if let Some(path) = which("vaultplay-room-helper") {
        candidates.push(path);
    }
    candidates.into_iter().find(|c| executable_file(c))
}

fn executable_file(path: &Path) -> bool {
    fs::metadata(path)
        .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

fn find_gamescope(base: &Path) -> Option<Gamescope> {
    for root in [base.join("gamescope/root"), base.join("gamescope")] {
        for rel in ["usr/games/gamescope", "usr/bin/gamescope", "gamescope"] {
            let candidate = root.join(rel);
            if executable_file(&candidate) {
                let library_path = [
                    "usr/lib/x86_64-linux-gnu",
                    "usr/lib/aarch64-linux-gnu",
                    "usr/lib64",
                    "usr/lib",
                ]
                .into_iter()
                .map(|dir| root.join(dir))
                .find(|dir| dir.is_dir())
                .map(|dir| dir.to_string_lossy().into_owned());
                return Some(Gamescope {
                    library_path,
                    path_prefix: Some(format!(
                        "{}:{}",
                        root.join("usr/games").display(),
                        root.join("usr/bin").display()
                    )),
                    host_path: candidate,
                });
            }
        }
    }
    for candidate in [
        PathBuf::from("/usr/games/gamescope"),
        PathBuf::from("/usr/bin/gamescope"),
        PathBuf::from("/opt/gamescope/bin/gamescope"),
    ] {
        if executable_file(&candidate) {
            return Some(Gamescope {
                library_path: None,
                path_prefix: None,
                host_path: candidate,
            });
        }
    }
    which("gamescope")
        .filter(|path| path.starts_with("/usr") || path.starts_with("/opt"))
        .map(|path| Gamescope {
            library_path: None,
            path_prefix: None,
            host_path: path,
        })
}

fn parse_window_resolution(value: &str) -> Result<(u32, u32)> {
    let normalized = vaultplay_core::validate_window_resolution(value)
        .map_err(|e| ExecError::Message(e.to_string()))?;
    let (width, height) = normalized.split_once('x').unwrap();
    Ok((width.parse().unwrap(), height.parse().unwrap()))
}

/// Build the full `systemd-run` + `bwrap` argv for a run request.
///
/// Pure: validates everything up front (profile name, limits, bind
/// sources and destinations, env, Proton, command) and creates nothing
/// on disk, so `--print-cmd` and validation failures have no side
/// effects. It reads the filesystem only through `probe`, bind-source
/// canonicalization, existing-profile symlink checks and Proton
/// discovery, plus `$SANDBOX_PROTON_DIR` when Proton is requested
/// without an explicit directory. The printed command presupposes the
/// profile skeleton exists (`ensure_profile`); it does not create it.
///
/// Exposure summary: network off unless `req.net`; exactly one display
/// transport, chosen by session for native programs (Wayland session ->
/// Wayland socket, X11 session -> X11 socket, unknown -> Wayland first)
/// and X11-first for Proton, because Wine runs on XWayland (validated
/// with real Proton titles); GPU render nodes only, never KMS card
/// nodes; `/sys/dev` and `/sys/devices` read-only with a warning, never
/// all of `/sys` (its cgroup submount must not become reachable);
/// joystick nodes only, never evdev; no session D-Bus; `/etc` is always
/// the selective whitelist, never the whole directory.
///
/// IO bandwidth cgroup properties (IOReadBandwidthMax/IOWriteBandwidthMax)
/// are deliberately not set: unmeasured caps break Proton prefix creation
/// and shader-cache writes, and disk-fill protection needs a quota design,
/// not a guessed number. No seccomp filter is applied either.
pub fn build_command(
    base: &Path,
    req: &RunRequest,
    opts: &ExecOptions,
    host: &HostEnv,
    probe: &FsProbe,
) -> Result<BuiltCommand> {
    // ---- validate everything before assembling anything ----
    require_absolute_base(base)?;
    if !host.home.is_absolute() {
        return err(
            "HOME is not set to an absolute path; refusing to guess the \
             real home directory",
        );
    }
    if !host.runtime_dir.is_absolute() {
        return err(format!(
            "XDG_RUNTIME_DIR must be absolute, got {:?}",
            host.runtime_dir.display().to_string()
        ));
    }
    validate_profile_name(&req.profile)?;
    if req.command.is_empty() || req.command[0].is_empty() {
        return err("no command given");
    }
    if req.command.iter().any(|a| a.contains('\0')) {
        return err("command contains a NUL byte");
    }
    let (cpu, mem) = validate_limits(&req.cpu, &req.mem)?;
    match mem_to_bytes(&mem) {
        Some(bytes) if bytes > MAX_MEM_BYTES => {
            return err(format!("--mem {mem} exceeds the 1T ceiling"))
        }
        Some(bytes) if bytes < MIN_MEM_BYTES => {
            return err(format!(
                "--mem {mem} is below the 16M floor; a sandbox that small \
                 only dies in the loader"
            ))
        }
        Some(_) => {}
        None => return err(format!("--mem expects a size like 4G, got {mem:?}")),
    }
    if !(8..=65536).contains(&req.pids) {
        return err(format!(
            "--pids must be between 8 and 65536, got {}",
            req.pids
        ));
    }

    let contained = match req.window_mode.as_str() {
        "default" | "virtual-desktop" => None,
        "contained" => {
            let resolution = parse_window_resolution(&req.window_resolution)?;
            let gamescope = find_gamescope(base).ok_or_else(|| {
                ExecError::Message(
                    "contained window mode needs gamescope: install it (sudo apt install gamescope xwayland) or choose Game default / Virtual desktop for this game"
                        .to_string(),
                )
            })?;
            let helper = find_contained_helper(base, &host.home).ok_or_else(|| {
                ExecError::Message(
                    "contained window mode needs vaultplay-room-helper next to the VaultPlay binary; reinstall VaultPlay".to_string(),
                )
            })?;
            Some((gamescope, resolution, helper))
        }
        other => {
            return err(format!(
                "invalid window mode {other:?}: expected default, virtual-desktop or contained"
            ))
        }
    };

    let mut warnings: Vec<String> = Vec::new();
    let mut binds: Vec<(PathBuf, String, bool)> = Vec::new();
    let mut seen_dst: HashSet<String> = HashSet::new();
    for bind in &req.binds {
        let dst = validate_bind_dst(&bind.dst)?;
        if !seen_dst.insert(dst.clone()) {
            return err(format!("duplicate bind destination: {dst:?}"));
        }
        if !bind.src.is_absolute() {
            return err(format!(
                "bind source must be absolute (relative paths would depend \
                 on the caller's working directory): {}",
                bind.src.display()
            ));
        }
        let src = match fs::canonicalize(&bind.src) {
            Ok(p) => p,
            Err(e) => {
                return err(format!(
                    "bind source does not exist: {} ({e})",
                    bind.src.display()
                ))
            }
        };
        warnings.extend(validate_bind_src(
            &src,
            bind.writable,
            base,
            &req.profile,
            host,
        )?);
        binds.push((src, dst, bind.writable));
    }
    // A symlink planted at a destination inside an existing profile must
    // refuse the build, not just the spawn (the UI builds after ensure).
    validate_spawn_paths(base, req)?;

    // Per-game compatibility env (from the library entry) and
    // executor-option env share one exact allowlist. Request values
    // win on duplicate keys so a saved per-game renderer/GPU choice
    // cannot be silently overridden by a generic caller default.
    let mut extra_env: Vec<(String, String)> = Vec::new();
    for (key, value) in opts.extra_env.iter().chain(req.extra_env.iter()) {
        validate_env_key(key)?;
        // GLX vendor is a name glvnd turns into libGLX_<name>.so;
        // only the two system vendors may ever be selected.
        if key == "__GLX_VENDOR_LIBRARY_NAME" && !["nvidia", "mesa"].contains(&value.as_str()) {
            return err(format!(
                "__GLX_VENDOR_LIBRARY_NAME must be nvidia or mesa, not {value:?}"
            ));
        }
        if value.contains('\0') {
            return err(format!("--env {key} value contains a NUL byte"));
        }
        if let Some(existing) = extra_env.iter_mut().find(|(k, _)| k == key) {
            existing.1 = value.clone();
        } else {
            extra_env.push((key.clone(), value.clone()));
        }
    }

    let proton_dir = if req.proton {
        let env_override = std::env::var("SANDBOX_PROTON_DIR").ok();
        let dir = find_proton_with_base(
            opts.proton_dir.as_deref(),
            env_override.as_deref(),
            &host.home,
            Some(base),
        )?;
        Some(validate_proton_dir(&dir, base, host)?)
    } else {
        None
    };

    // Proton implies the full game surface.
    let gui = opts.gui || req.proton || contained.is_some();
    let audio = opts.audio || req.proton;
    let input = opts.input || req.proton;

    let unit = format!(
        "sandbox-{}-{}-{}.scope",
        req.profile,
        std::process::id(),
        random_suffix()
    );
    let prof = profile_dir(base, &req.profile)?;

    // ---- systemd scope: cgroup v2 limits ----
    let mut argv: Vec<String> = vec![
        "systemd-run".into(),
        "--user".into(),
        "--scope".into(),
        "--quiet".into(),
        format!("--unit={unit}"),
        format!("--description=Sandbox profile {}", req.profile),
        "-p".into(),
        format!("CPUQuota={cpu}"),
        "-p".into(),
        format!("MemoryMax={mem}"),
        "-p".into(),
        "MemorySwapMax=0".into(),
        "-p".into(),
        format!("TasksMax={}", req.pids),
        "--".into(),
    ];

    // ---- bubblewrap: namespaces and mounts ----
    let mut bw: Vec<String> = vec![
        "bwrap".into(),
        "--die-with-parent".into(),
        "--new-session".into(),
        "--unshare-user".into(),
        "--unshare-pid".into(),
        "--unshare-ipc".into(),
        "--unshare-uts".into(),
        "--unshare-cgroup".into(),
    ];
    if !req.net {
        bw.push("--unshare-net".into());
    } else {
        warnings.push(
            "network is SHARED with the host namespace (--net): loopback services \
             and the LAN are reachable, not just the internet"
                .to_string(),
        );
    }
    bw.extend([
        "--cap-drop".into(),
        "ALL".into(),
        "--hostname".into(),
        "sandbox".into(),
        "--ro-bind".into(),
        "/usr".into(),
        "/usr".into(),
        "--symlink".into(),
        "usr/lib".into(),
        "/lib".into(),
        "--symlink".into(),
        "usr/lib64".into(),
        "/lib64".into(),
        "--symlink".into(),
        "usr/bin".into(),
        "/bin".into(),
        "--symlink".into(),
        "usr/sbin".into(),
        "/sbin".into(),
    ]);

    // /etc: whitelisted entries only, re-filtered against the exact list
    // so a probe cannot inject /etc/shadow. Never the whole directory:
    // when an essential entry is missing the selective binds still happen
    // (fail-closed) and a strong warning names the breakage.
    let etc_paths: Vec<PathBuf> = {
        let mut v: Vec<PathBuf> = probe
            .etc_paths
            .iter()
            .filter(|p| ETC_WHITELIST.iter().any(|w| p.as_path() == Path::new(w)))
            .cloned()
            .collect();
        v.sort();
        v.dedup();
        v
    };
    let etc_has = |p: &str| etc_paths.iter().any(|e| e == Path::new(p));
    if !etc_has("/etc/ssl") || !etc_has("/etc/passwd") {
        warnings.push(
            "essential /etc entries (ssl and/or passwd) not found on this host; \
             binding only the selective /etc whitelist anyway (never all of \
             /etc): TLS and user lookups inside may fail"
                .to_string(),
        );
    }
    // tmpfs mount point so the final --remount-ro has a mount to act on.
    bw.push("--tmpfs".into());
    bw.push("/etc".into());
    for path in &etc_paths {
        let dst = path.to_string_lossy().into_owned();
        // Hosts data only enters when the network does.
        if !req.net && dst == "/etc/hosts" {
            continue;
        }
        push_bind(&mut bw, "--ro-bind", path, &dst);
    }
    if let Some(machine_id) = synthetic_machine_id(&prof) {
        push_bind(&mut bw, "--ro-bind", &machine_id, "/etc/machine-id");
    }
    if probe.opt {
        push_bind(&mut bw, "--ro-bind", Path::new("/opt"), "/opt");
        warnings.push(
            "/opt is exposed read-only as a whole tree (vendor installs live \
             there); anything installed under /opt is readable by the program"
                .to_string(),
        );
    }

    bw.extend([
        "--proc".into(),
        "/proc".into(),
        "--dev".into(),
        "/dev".into(),
        "--tmpfs".into(),
        "/tmp".into(),
        "--tmpfs".into(),
        "/run".into(),
        "--tmpfs".into(),
        "/dev/shm".into(),
        "--dir".into(),
        "/run/sandbox-runtime".into(),
    ]);

    // DNS, after the /run tmpfs: resolv.conf usually symlinks into /run,
    // and a bind placed before the tmpfs would be covered by it. Only the
    // resolved file enters, and only when the network does.
    if req.net {
        match &probe.resolv_target {
            Some(target)
                if target.is_absolute()
                    && (target.starts_with("/run") || target.starts_with("/etc")) =>
            {
                push_bind(&mut bw, "--ro-bind", target, "/etc/resolv.conf");
            }
            Some(target) => warnings.push(format!(
                "resolv.conf resolves to {}, outside /run and /etc; not \
                 binding it, DNS inside may fail",
                target.display()
            )),
            None => warnings.push(
                "network is on but no /etc/resolv.conf target was found; \
                 DNS inside may fail"
                    .to_string(),
            ),
        }
    }
    // The /etc directory bwrap creates for these binds is writable by
    // default; remount it read-only (after the resolv.conf bind) so
    // nothing can be added to /etc.
    bw.push("--remount-ro".into());
    bw.push("/etc".into());

    // Isolated, persistent per profile. The real home is never mounted.
    push_bind(&mut bw, "--bind", &prof.join("home"), "/home/sandbox");
    push_bind(&mut bw, "--bind", &prof.join("work"), "/work");
    // Working directory: the game folder for Proton titles (Steam
    // launches from the install dir; titles that load data relative
    // to cwd exit immediately from /work), /work otherwise. Only
    // sandbox-internal paths under /work or /home/sandbox are valid.
    let cwd = match &req.cwd {
        Some(cwd) => {
            let ok = (cwd == "/work"
                || cwd.starts_with("/work/")
                || cwd == "/home/sandbox"
                || cwd.starts_with("/home/sandbox/"))
                && !cwd.contains('\0')
                && !cwd.split('/').any(|part| part == "..");
            if !ok {
                return err(format!("invalid working directory: {cwd:?}"));
            }
            cwd.clone()
        }
        None => "/work".to_string(),
    };
    bw.push("--chdir".into());
    bw.push(cwd);

    // Cleared environment with a fixed allowlist. TERM/LANG are fixed
    // defaults (not inherited) so building stays deterministic; --env can
    // override both through the allowlist.
    bw.push("--clearenv".into());
    for (key, value) in [
        ("HOME", "/home/sandbox"),
        ("USER", "sandbox"),
        ("LOGNAME", "sandbox"),
        ("PATH", "/usr/local/bin:/usr/bin:/bin"),
        ("TERM", "xterm-256color"),
        ("LANG", "C.UTF-8"),
        ("XDG_CACHE_HOME", "/home/sandbox/.cache"),
        ("XDG_CONFIG_HOME", "/home/sandbox/.config"),
        ("XDG_DATA_HOME", "/home/sandbox/.local/share"),
        ("XDG_RUNTIME_DIR", "/run/sandbox-runtime"),
        ("SANDBOX_PROFILE", req.profile.as_str()),
    ] {
        push_env(&mut bw, key, value);
    }

    // ---- GUI: exactly one display transport ----
    if gui {
        let x11 = host
            .display
            .as_deref()
            .and_then(parse_display)
            .and_then(|n| {
                let socket = PathBuf::from(format!("/tmp/.X11-unix/X{n}"));
                if probe.x11_sockets.contains(&socket) {
                    Some((n, socket))
                } else {
                    None
                }
            });
        let wayland = if probe.wayland_socket_exists {
            wayland_socket_path(host)
        } else {
            None
        };
        if contained.is_some() {
            // Only gamescope's nested Xwayland socket enters; the host
            // display socket does not. The display number is chosen by
            // gamescope at runtime, hence the placeholders the helper
            // substitutes before exec'ing systemd-run/bwrap.
            push_bind(
                &mut bw,
                "--bind",
                Path::new(CONTAINED_SOCKET_TOKEN),
                CONTAINED_SOCKET_TOKEN,
            );
            push_env(&mut bw, "DISPLAY", CONTAINED_DISPLAY_TOKEN);
            if let (Some(cookie), true) = (&host.xauthority, probe.xauthority_exists) {
                let canonical = fs::canonicalize(cookie).unwrap_or_else(|_| cookie.clone());
                if path_within(&canonical, &host.home) || path_within(&canonical, &host.runtime_dir)
                {
                    push_bind(&mut bw, "--ro-bind", cookie, "/home/sandbox/.Xauthority");
                    push_env(&mut bw, "XAUTHORITY", "/home/sandbox/.Xauthority");
                }
            }
        } else {
            // Proton/Wine runs on XWayland, so Proton keeps X11 first (an
            // explicit, documented choice). Native programs follow the
            // session; unknown sessions prefer the safer Wayland socket.
            let prefer_x11 = req.proton || host.session == SessionKind::X11;
            let use_x11 = match (&x11, &wayland) {
                (Some(_), Some(_)) => prefer_x11,
                (Some(_), None) => true,
                _ => false,
            };
            if use_x11 {
                let (n, socket) = x11.expect("use_x11 implies x11 present");
                // Single socket only, never the whole /tmp/.X11-unix directory,
                // and no Wayland socket alongside it.
                push_bind(&mut bw, "--bind", &socket, &format!("/tmp/.X11-unix/X{n}"));
                push_env(&mut bw, "DISPLAY", &format!(":{n}"));
                warnings.push(
                    "X11 transport exposed: X11 clients can observe and inject input \
                 into other X11 windows"
                        .to_string(),
                );
                let cookie = match (&host.xauthority, probe.xauthority_exists) {
                    (Some(cookie), true) => {
                        // The cookie must be a plain file under the real home
                        // or the runtime dir; anything else (e.g. an
                        // XAUTHORITY pointing at a system file) is refused.
                        let canonical = fs::canonicalize(cookie).unwrap_or_else(|_| cookie.clone());
                        if path_within(&canonical, &host.home)
                            || path_within(&canonical, &host.runtime_dir)
                        {
                            Some(cookie.clone())
                        } else {
                            warnings.push(format!(
                                "Xauthority cookie {} is outside the home and \
                             runtime directories; not binding it",
                                cookie.display()
                            ));
                            None
                        }
                    }
                    _ => None,
                };
                match cookie {
                    Some(cookie) => {
                        // Only this cookie file, read-only; nothing else from
                        // the real home. A symlinked destination was already
                        // refused by validate_spawn_paths.
                        push_bind(&mut bw, "--ro-bind", &cookie, "/home/sandbox/.Xauthority");
                        push_env(&mut bw, "XAUTHORITY", "/home/sandbox/.Xauthority");
                    }
                    None => warnings.push(
                        "X11 transport without an Xauthority cookie: the X server \
                     may reject the connection"
                            .to_string(),
                    ),
                }
            } else if let Some((socket, name)) = wayland {
                let dst = format!("/run/sandbox-runtime/{name}");
                push_bind(&mut bw, "--bind", &socket, &dst);
                push_env(&mut bw, "WAYLAND_DISPLAY", &name);
            } else {
                warnings.push(
                    "GUI requested but no display transport found (no local X11 socket, \
                 no Wayland socket); the program will run without a display"
                        .to_string(),
                );
            }
        }

        // GPU: render nodes only. KMS card* nodes can modeset and capture
        // the framebuffer under seat ACLs, so they never enter.
        let mut render_nodes: Vec<&PathBuf> = probe
            .dri_render_nodes
            .iter()
            .filter(|p| is_render_node(p))
            .collect();
        render_nodes.sort();
        render_nodes.dedup();
        if !render_nodes.is_empty() {
            bw.push("--dir".into());
            bw.push("/dev/dri".into());
            for node in &render_nodes {
                let dst = node.to_string_lossy().into_owned();
                push_bind(&mut bw, "--dev-bind", node, &dst);
            }
        }
        // Enumerated NVIDIA nodes only (see is_nvidia_node).
        let mut nvidia_nodes: Vec<&PathBuf> = probe
            .nvidia_nodes
            .iter()
            .filter(|p| is_nvidia_node(p))
            .collect();
        nvidia_nodes.sort();
        nvidia_nodes.dedup();
        for node in &nvidia_nodes {
            let dst = node.to_string_lossy().into_owned();
            push_bind(&mut bw, "--dev-bind", node, &dst);
        }
        if render_nodes.is_empty() && nvidia_nodes.is_empty() {
            warnings.push(
                "GUI requested but no GPU render node found (/dev/dri/renderD* \
                 or NVIDIA); rendering will fall back to software"
                    .to_string(),
            );
        }
        // Mesa/NVIDIA/Vulkan enumerate devices via sysfs. Only the device
        // trees, read-only: all of /sys would also expose /sys/fs/cgroup,
        // whose submounts may not inherit read-only and could let a game
        // loosen its own limits. /sys/devices still leaks hardware
        // serials/identifiers; that is warned, not hidden.
        if probe.sys_dev {
            push_bind(&mut bw, "--ro-bind", Path::new("/sys/dev"), "/sys/dev");
        }
        if probe.sys_devices {
            push_bind(
                &mut bw,
                "--ro-bind",
                Path::new("/sys/devices"),
                "/sys/devices",
            );
            warnings.push(
                "/sys/devices is exposed read-only for GPU enumeration; it \
                 leaks hardware identifiers (serials, topology)"
                    .to_string(),
            );
        }
        if probe.proc_driver_nvidia && !nvidia_nodes.is_empty() {
            push_bind(
                &mut bw,
                "--ro-bind",
                Path::new("/proc/driver/nvidia"),
                "/proc/driver/nvidia",
            );
        }
    }

    // ---- audio: one sound-server socket, capture included ----
    // Prefer the Pulse socket (Wine and most games speak Pulse; on
    // PipeWire systems pulse/native is pipewire-pulse). Binding both
    // PipeWire and Pulse doubles the capture surface for no gain.
    if audio {
        let chosen = ["pulse/native", "pipewire-0"]
            .into_iter()
            .find(|name| probe.audio_sockets.iter().any(|s| s == name));
        match chosen {
            Some(name) => {
                let socket = host.runtime_dir.join(name);
                let dst = format!("/run/sandbox-runtime/{name}");
                if let Some(parent) = Path::new(&dst).parent() {
                    bw.push("--dir".into());
                    bw.push(parent.to_string_lossy().into_owned());
                }
                push_bind(&mut bw, "--bind", &socket, &dst);
                warnings.push(format!(
                    "audio socket exposed ({name}): the program can capture \
                     the microphone and monitor other audio sources, not \
                     just play sound"
                ));
            }
            None => warnings.push("audio requested but no PipeWire/Pulse socket found".to_string()),
        }
    }

    // ---- input devices ----
    // Default (non-explicit): every joystick node, plus any evdev
    // node explicitly assigned to this instance (single-instance
    // split-screen keeps every controller and adds its assigned
    // keyboard/mouse). Explicit per-instance assignment binds
    // exactly the detected nodes the user dragged onto that instance
    // in Multiplayer, including evdev-only Bluetooth pads and, only
    // by that explicit choice, a keyboard/mouse node.
    if input {
        if req.input_devices.is_empty() && req.input_devices_explicit {
            warnings.push(
                "no input device assigned to this instance in the Multiplayer popup; \
                 keyboard and mouse still follow window focus if that seat is assigned"
                    .to_string(),
            );
        } else if !req.input_devices_explicit {
            let mut joysticks: Vec<PathBuf> = probe
                .joysticks
                .iter()
                .filter(|p| is_joystick_node(p))
                .cloned()
                .collect();
            for device in &req
                .input_devices
                .iter()
                .flat_map(|token| expand_input_token(token))
                .collect::<Vec<_>>()
            {
                let name = device.strip_prefix("/dev/input/").unwrap_or("");
                let valid = (is_joystick_name(name)
                    || (name.starts_with("event")
                        && name[5..].bytes().all(|b| b.is_ascii_digit())
                        && name.len() > 5))
                    && !name.contains('/');
                if !valid {
                    return err(format!(
                        "invalid input device {device:?}: expected /dev/input/js<N> or /dev/input/event<N>"
                    ));
                }
                if name.starts_with("event") {
                    warnings.push(format!(
                        "evdev node {device} exposed by explicit assignment; \
                         if it is a keyboard, the game can read keys typed outside its window"
                    ));
                }
                joysticks.push(PathBuf::from(device));
            }
            joysticks.sort();
            joysticks.dedup();
            if joysticks.is_empty() {
                warnings.push(
                    "input requested but no joystick node (/dev/input/js*) found; \
                     controllers will not work (assign one per instance in the \
                     game's Multiplayer popup, including Bluetooth gamepads)"
                        .to_string(),
                );
            } else {
                bw.push("--dir".into());
                bw.push("/dev/input".into());
                for dev in &joysticks {
                    let dst = dev.to_string_lossy().into_owned();
                    push_bind(&mut bw, "--dev-bind", dev, &dst);
                }
            }
        } else {
            // Per-instance assignment: exactly the nodes the user
            // picked for this instance enter the sandbox, so two
            // instances never fight over the same controller. An
            // evdev node is allowed only by this explicit choice.
            bw.push("--dir".into());
            bw.push("/dev/input".into());
            for device in &req
                .input_devices
                .iter()
                .flat_map(|token| expand_input_token(token))
                .collect::<Vec<_>>()
            {
                let name = device.strip_prefix("/dev/input/").unwrap_or("");
                let valid = (is_joystick_name(name)
                    || (name.starts_with("event")
                        && name[5..].bytes().all(|b| b.is_ascii_digit())
                        && name.len() > 5))
                    && !name.contains('/');
                if !valid {
                    return err(format!(
                        "invalid input device {device:?}: expected /dev/input/js<N> or /dev/input/event<N>"
                    ));
                }
                if name.starts_with("event") {
                    warnings.push(format!(
                        "evdev node {device} exposed by explicit per-instance assignment; \
                         if it is a keyboard, the game can read keys typed outside its window"
                    ));
                }
                push_bind(&mut bw, "--dev-bind", Path::new(device), device);
            }
        }
    }

    // ---- user binds, after the internal ones ----
    for (src, dst, writable) in &binds {
        push_bind(
            &mut bw,
            if *writable { "--bind" } else { "--ro-bind" },
            src,
            dst,
        );
    }

    if contained.is_some() {
        warnings.push(
            "contained window: gamescope owns the game's display, so host focus loss/minimize does not deactivate the game device"
                .to_string(),
        );
    }

    // ---- extra env first; protected Proton env overwrites after ----
    // validate_env_key already rejects protected keys; applying extra env
    // before the executor's own values is defense in depth.
    for (key, value) in &extra_env {
        push_env(&mut bw, key, value);
    }

    // ---- Proton ----
    if let Some(dir) = &proton_dir {
        push_bind(&mut bw, "--ro-bind", dir, "/proton");
        // Proton validates the game-drive library: the install path must
        // end in "steamapps", its parent must be writable and on the same
        // device. /work is the profile bind, so this layout passes; bind
        // the game at GAME_BIND_DST (or anywhere under /work).
        let game_bound = binds.iter().any(|(_, dst, _)| {
            dst == GAME_BIND_DST
                || GAME_BIND_DST.starts_with(&format!("{dst}/"))
                || dst.starts_with(&format!("{GAME_BIND_DST}/"))
        });
        if !game_bound {
            warnings.push(format!(
                "no bind at {GAME_BIND_DST}: STEAM_COMPAT_INSTALL_PATH \
                 points at the empty profile game directory; bind the game \
                 there (or install it inside the profile) or Proton may \
                 refuse to launch"
            ));
        }
        if req.network_mode == "room" {
            warnings.push(
                "network mode is room: the EasyTier room sidecar must be \
                 running (Open to world) or only LAN/localhost peers are reachable"
                    .to_string(),
            );
        }
        // Loader errors must reach the game log: Proton silences Wine
        // by default, which also blinds missing-DLL detection. Default
        // to err level unless the user set WINEDEBUG explicitly.
        if !extra_env.iter().any(|(k, _)| k == "WINEDEBUG") {
            push_env(&mut bw, "WINEDEBUG", "+err");
        }
        for (key, value) in [
            ("STEAM_COMPAT_DATA_PATH", "/home/sandbox/proton-compat"),
            (
                "STEAM_COMPAT_CLIENT_INSTALL_PATH",
                "/home/sandbox/steam-client",
            ),
            ("STEAM_COMPAT_INSTALL_PATH", GAME_BIND_DST),
            ("STEAM_COMPAT_LIBRARY_PATHS", "/work/steamapps"),
            ("STEAM_COMPAT_APP_ID", "0"),
            ("WINEPREFIX", "/home/sandbox/proton-compat/pfx"),
            // WoW64: 32-bit .exe runs on 64-bit Wine unix libs, so amd64
            // libfreetype loads; without it Wine wants i386 FreeType,
            // absent on hosts without the i386 architecture enabled.
            ("PROTON_USE_WOW64", "1"),
        ] {
            push_env(&mut bw, key, value);
        }
        // 32-bit Wine (old setup.exe) dlopens libfreetype.so.6; Ubuntu
        // without the i386 arch only ships amd64. Provisioned i386 libs
        // live in <base>/host-libs/i386 (extracted .debs, nothing installed
        // system-wide) and are mounted read-only. LD_LIBRARY_PATH is set
        // only inside this sandbox, never inherited from the host. The
        // probe cross-checks the default base; the bind itself always
        // comes from the base this command actually uses, and a symlinked
        // component is refused rather than followed.
        match host_libs_state(base) {
            HostLibs::Present => {
                if !probe.host_libs_i386 {
                    warnings.push(
                        "i386 host libs present under this base but not under \
                         the probe's default base; binding this base's copy"
                            .to_string(),
                    );
                }
                push_bind(
                    &mut bw,
                    "--ro-bind",
                    &base.join("host-libs/i386"),
                    "/sandbox-libs/i386",
                );
                push_env(&mut bw, "LD_LIBRARY_PATH", "/sandbox-libs/i386");
                warnings.push(
                    "LD_LIBRARY_PATH set inside the sandbox to the provisioned \
                     i386 host libs (/sandbox-libs/i386)"
                        .to_string(),
                );
            }
            HostLibs::Symlinked => {
                return err(format!(
                    "i386 host libs under {} contain a symlink; refusing to \
                     put a followed link on LD_LIBRARY_PATH",
                    base.join("host-libs").display()
                ));
            }
            HostLibs::Absent => {
                if probe.host_libs_i386 {
                    warnings.push(
                        "probe reported i386 host libs under the default base, \
                         but none exist under this base; 32-bit installers \
                         rely on Proton WoW64"
                            .to_string(),
                    );
                }
            }
        }
    }

    argv.extend(bw);
    argv.push("--".into());
    if proton_dir.is_some() && opts.wrap_proton {
        argv.push("/proton/proton".into());
        argv.push("run".into());
    }
    argv.extend(req.command.iter().cloned());

    if let Some((gamescope, (width, height), helper)) = &contained {
        // Gamescope runs outside the sandbox (it needs the host DRM
        // primary node; the game must never see a KMS card node). Its
        // outer SDL window can lose focus or minimize without the game
        // seeing WM_ACTIVATEAPP(FALSE)/device-lost, because the game
        // stays fullscreen on gamescope's nested Xwayland display.
        // The helper substitutes the nested DISPLAY/socket into the
        // bwrap argv, then execs it inside the systemd scope.
        let mut outer: Vec<String> = vec!["/usr/bin/env".into(), "SDL_VIDEODRIVER=x11".into()];
        if let Some(lib) = &gamescope.library_path {
            outer.push(format!("LD_LIBRARY_PATH={lib}"));
        }
        if let Some(prefix) = &gamescope.path_prefix {
            let inherited = std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".to_string());
            outer.push(format!("PATH={prefix}:{inherited}"));
        }
        outer.extend([
            gamescope.host_path.to_string_lossy().into_owned(),
            "-W".into(),
            width.to_string(),
            "-H".into(),
            height.to_string(),
            "-w".into(),
            width.to_string(),
            "-h".into(),
            height.to_string(),
            "--backend".into(),
            "sdl".into(),
            "--force-windows-fullscreen".into(),
            "--nested-unfocused-refresh".into(),
            "30".into(),
            "--scaler".into(),
            "fit".into(),
            "--".into(),
            "/usr/bin/env".into(),
            "-u".into(),
            "SDL_VIDEODRIVER".into(),
            "-u".into(),
            "LD_LIBRARY_PATH".into(),
            helper.to_string_lossy().into_owned(),
            "contained-exec".into(),
            "--".into(),
        ]);
        outer.extend(argv);
        argv = outer;
    }

    Ok(BuiltCommand {
        argv,
        unit,
        proton_dir,
        warnings,
    })
}

fn run_capture(program: &str, args: &[&str]) -> Result<std::process::Output> {
    Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| ExecError::Message(format!("cannot run {program}: {e}")))
}

fn stderr_of(output: &std::process::Output) -> String {
    String::from_utf8_lossy(&output.stderr).trim().to_string()
}

/// Exact scope-unit shape `build_command` generates for a profile:
/// `sandbox-<profile>-<pid digits>-<8 lowercase hex>.scope`. Prefix
/// matching alone also claimed a neighbour profile (`game` matching
/// `game-2`'s units), which made `rm game` refuse -- or worse, report
/// the wrong profile as running.
fn scope_unit_profile(unit: &str) -> Option<&str> {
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

fn is_scope_unit_for(unit: &str, profile: &str) -> bool {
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

fn flock(file: &fs::File, operation: i32) -> std::io::Result<()> {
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

fn dir_size(path: &Path) -> u64 {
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

/// One doctor finding. `fix` names the package or action that resolves a
/// failure; it is empty when `ok`. `required` separates prerequisites for
/// any run (bwrap, systemd, cgroup delegation, user namespaces) from
/// optional surfaces (Proton, display, audio): a headless host without a
/// display is not a broken sandbox, so only required failures fail the
/// doctor exit code.
#[derive(Debug, Clone)]
pub struct DoctorCheck {
    pub name: String,
    pub ok: bool,
    pub detail: String,
    pub fix: String,
    pub required: bool,
}

fn check(name: &str, ok: bool, detail: String, fix: &str) -> DoctorCheck {
    check_req(name, ok, detail, fix, true)
}

fn check_opt(name: &str, ok: bool, detail: String, fix: &str) -> DoctorCheck {
    check_req(name, ok, detail, fix, false)
}

fn check_req(name: &str, ok: bool, detail: String, fix: &str, required: bool) -> DoctorCheck {
    DoctorCheck {
        name: name.to_string(),
        ok,
        detail,
        fix: if ok { String::new() } else { fix.to_string() },
        required,
    }
}

/// Doctor exit code: 1 only when a required check failed. Optional
/// failures (no display/audio/Proton on a headless host) are warnings.
pub fn doctor_exit_code(checks: &[DoctorCheck]) -> i32 {
    if checks.iter().any(|c| c.required && !c.ok) {
        1
    } else {
        0
    }
}

fn which(program: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(program);
        if let Ok(md) = fs::metadata(&candidate) {
            if md.is_file() && md.permissions().mode() & 0o111 != 0 {
                return Some(candidate);
            }
        }
    }
    None
}

/// Judge cgroup delegation from the root controller list and the user
/// slice's `cgroup.subtree_control`. Root availability alone is a false
/// positive: limits only apply when cpu/memory/pids are delegated into
/// the user manager's subtree. Pure, so it is unit-testable without the
/// host. `user_subtree` is None when the user slice could not be read
/// (no session): that is "unverified", reported as not ok.
fn evaluate_controllers(root: &str, user_subtree: Option<&str>) -> (bool, String) {
    let root_have: HashSet<&str> = root.split_whitespace().collect();
    let missing_root: Vec<&str> = ["cpu", "memory", "pids"]
        .into_iter()
        .filter(|c| !root_have.contains(c))
        .collect();
    if !missing_root.is_empty() {
        return (
            false,
            format!(
                "controllers missing at cgroup root: {}",
                missing_root.join(", ")
            ),
        );
    }
    match user_subtree {
        None => (
            false,
            "cpu, memory, pids exist at the cgroup root, but the user \
             slice subtree_control could not be read; delegation to the \
             user session is unverified"
                .to_string(),
        ),
        Some(subtree) => {
            let have: HashSet<&str> = subtree.split_whitespace().collect();
            let missing: Vec<&str> = ["cpu", "memory", "pids"]
                .into_iter()
                .filter(|c| !have.contains(c))
                .collect();
            if missing.is_empty() {
                (
                    true,
                    "cpu, memory, pids delegated to the user session".to_string(),
                )
            } else {
                (
                    false,
                    format!(
                        "controllers not delegated to the user session: {} \
                         (subtree_control: {})",
                        missing.join(", "),
                        subtree.trim()
                    ),
                )
            }
        }
    }
}

fn user_subtree_control() -> Option<String> {
    let uid = fs::metadata("/proc/self").map(|m| m.uid()).ok()?;
    // systemd layout: user.slice/user-<uid>.slice/user@<uid>.service is
    // where scopes live; its parent slice is the fallback.
    let candidates = [
        format!(
            "/sys/fs/cgroup/user.slice/user-{uid}.slice/user@{uid}.service/cgroup.subtree_control"
        ),
        format!("/sys/fs/cgroup/user.slice/user-{uid}.slice/cgroup.subtree_control"),
    ];
    candidates.iter().find_map(|p| fs::read_to_string(p).ok())
}

/// Check every prerequisite and name the fix for each failure. Creates
/// nothing: in particular no `doctor` profile (the Python doctor ran a
/// real sandbox run and left a profile behind). The user-namespace probe
/// runs `/bin/true` in a bwrap with the same namespace/capability flags
/// as a real run, without any profile bind.
pub fn doctor(base: &Path, host: &HostEnv) -> Vec<DoctorCheck> {
    let mut checks = Vec::new();

    for (tool, fix) in [
        ("bwrap", "install bubblewrap (sudo apt install bubblewrap)"),
        (
            "systemd-run",
            "install systemd (sudo apt install systemd) and log into a systemd user session",
        ),
        (
            "systemctl",
            "install systemd (sudo apt install systemd) and log into a systemd user session",
        ),
    ] {
        match which(tool) {
            Some(path) => checks.push(check(tool, true, path.display().to_string(), "")),
            None => checks.push(check(tool, false, "not found in PATH".to_string(), fix)),
        }
    }

    // cgroup v2 controllers delegated to the user session (not just
    // present at the root).
    let root_controllers =
        fs::read_to_string("/sys/fs/cgroup/cgroup.controllers").unwrap_or_default();
    let (ok, detail) = evaluate_controllers(&root_controllers, user_subtree_control().as_deref());
    checks.push(check(
        "cgroup v2 controllers",
        ok,
        detail,
        "boot with the unified cgroup v2 hierarchy and Delegate=yes for the user session (systemd default on Ubuntu 22.04+)",
    ));

    // User bus reachable (scopes live there). show-environment is read-only.
    match run_capture("systemctl", &["--user", "show-environment"]) {
        Ok(output) if output.status.success() => {
            checks.push(check("systemd user bus", true, "reachable".to_string(), ""))
        }
        Ok(output) => checks.push(check(
            "systemd user bus",
            false,
            format!("systemctl --user failed: {}", stderr_of(&output)),
            "log into a graphical session, or run: loginctl enable-linger $USER (SSH sessions often have no user bus)",
        )),
        Err(e) => checks.push(check(
            "systemd user bus",
            false,
            e.to_string(),
            "install systemd and log into a systemd user session",
        )),
    }

    // Unprivileged user namespaces actually usable, probed with the same
    // flags a real run uses (some kernels/AppArmor profiles disable them
    // even when bwrap is installed; a weaker probe would false-positive).
    let probe = Command::new("bwrap")
        .args([
            "--die-with-parent",
            "--new-session",
            "--unshare-user",
            "--unshare-pid",
            "--unshare-ipc",
            "--unshare-uts",
            "--unshare-cgroup",
            "--unshare-net",
            "--cap-drop",
            "ALL",
            "--hostname",
            "sandbox",
            "--ro-bind",
            "/usr",
            "/usr",
            "--symlink",
            "usr/lib",
            "/lib",
            "--symlink",
            "usr/lib64",
            "/lib64",
            "--symlink",
            "usr/bin",
            "/bin",
            "--symlink",
            "usr/sbin",
            "/sbin",
            "--proc",
            "/proc",
            "--dev",
            "/dev",
            "--tmpfs",
            "/tmp",
            "--tmpfs",
            "/run",
            "--clearenv",
            "/bin/true",
        ])
        .stdin(Stdio::null())
        .output();
    match probe {
        Ok(output) if output.status.success() => {
            checks.push(check("unprivileged user namespaces", true, "bwrap probe succeeded".to_string(), ""))
        }
        Ok(output) => checks.push(check(
            "unprivileged user namespaces",
            false,
            format!("bwrap probe failed: {}", stderr_of(&output)),
            "enable unprivileged user namespaces (sudo sysctl kernel.unprivileged_userns_clone=1; on Ubuntu 24.04+ check kernel.apparmor_restrict_unprivileged_userns)",
        )),
        Err(e) => checks.push(check(
            "unprivileged user namespaces",
            false,
            format!("cannot run bwrap: {e}"),
            "install bubblewrap (sudo apt install bubblewrap)",
        )),
    }

    // Proton discovery (explicit env override honored, invalid = failure).
    // Optional: native runs do not need it.
    let env_override = std::env::var("SANDBOX_PROTON_DIR").ok();
    match find_proton_with_base(None, env_override.as_deref(), &host.home, Some(base)) {
        Ok(dir) => checks.push(check_opt("Proton", true, dir.display().to_string(), "")),
        Err(e) => checks.push(check_opt(
            "Proton",
            false,
            e.to_string(),
            "use Proton setup in VaultPlay, install a Proton build in Steam (Settings > Compatibility), or set SANDBOX_PROTON_DIR to a Proton directory",
        )),
    }

    // Display transport. Optional (headless runs are legitimate). An X11
    // socket without a cookie is not "ok": the server may reject us.
    let x11_socket = host
        .display
        .as_deref()
        .and_then(parse_display)
        .map(|n| PathBuf::from(format!("/tmp/.X11-unix/X{n}")))
        .filter(|p| p.exists());
    let wayland_socket = wayland_socket_path(host)
        .map(|(p, _)| p)
        .filter(|p| p.exists());
    let cookie_ok = host
        .xauthority
        .as_ref()
        .map(|p| p.is_file())
        .unwrap_or(false);
    if let Some(socket) = &wayland_socket {
        if host.session == SessionKind::Wayland || x11_socket.is_none() {
            checks.push(check_opt(
                "display",
                true,
                format!("Wayland socket {}", socket.display()),
                "",
            ));
        } else if cookie_ok {
            checks.push(check_opt(
                "display",
                true,
                format!(
                    "X11 socket {} with cookie (Proton uses X11; native \
                     follows the session)",
                    x11_socket.as_deref().unwrap_or(Path::new("")).display()
                ),
                "",
            ));
        } else {
            checks.push(check_opt(
                "display",
                false,
                format!(
                    "X11 socket {} without an Xauthority cookie; Wayland \
                     socket {} also present",
                    x11_socket.as_deref().unwrap_or(Path::new("")).display(),
                    socket.display()
                ),
                "check XAUTHORITY / ~/.Xauthority, or run native programs on the Wayland socket",
            ));
        }
    } else if let Some(socket) = &x11_socket {
        if cookie_ok {
            checks.push(check_opt(
                "display",
                true,
                format!("X11 socket {} with cookie", socket.display()),
                "",
            ));
        } else {
            checks.push(check_opt(
                "display",
                false,
                format!(
                    "X11 socket {} found but no Xauthority cookie; the X \
                     server may reject the connection",
                    socket.display()
                ),
                "check XAUTHORITY / ~/.Xauthority in the graphical session",
            ));
        }
    } else {
        checks.push(check_opt(
            "display",
            false,
            "no X11 or Wayland socket found".to_string(),
            "run from a graphical session (DISPLAY or WAYLAND_DISPLAY must point at a live socket); headless runs do not need this",
        ));
    }

    // Audio sockets. Optional.
    let audio: Vec<&str> = ["pipewire-0", "pulse/native"]
        .into_iter()
        .filter(|name| host.runtime_dir.join(name).exists())
        .collect();
    if audio.is_empty() {
        checks.push(check_opt(
            "audio",
            false,
            "no PipeWire/Pulse socket in the runtime dir".to_string(),
            "start PipeWire/PulseAudio in the user session (systemctl --user start pipewire pipewire-pulse); runs without --audio do not need this",
        ));
    } else {
        checks.push(check_opt("audio", true, audio.join(", "), ""));
    }

    // Optional i386 host libs: informational, never a failure. A symlinked
    // component is reported, since runs refuse it.
    checks.push(check_opt(
        "i386 host libs",
        host_libs_state(base) != HostLibs::Symlinked,
        match host_libs_state(base) {
            HostLibs::Present => format!(
                "present at {}",
                base.join("host-libs/i386/libfreetype.so.6").display()
            ),
            HostLibs::Absent => "absent; 32-bit installers rely on Proton WoW64".to_string(),
            HostLibs::Symlinked => format!(
                "symlinked component under {}; Proton runs refuse it",
                base.join("host-libs").display()
            ),
        },
        "replace the symlink with the real provisioned directory",
    ));

    // Optional native Windows DLLs: copied into every Proton prefix
    // before launch. Informational; a symlinked component is an error
    // for actual runs, so doctor reports it with the fix.
    match collect_host_dlls(base) {
        Ok(dlls) => {
            let i386 = dlls.iter().filter(|d| d.target_rel.ends_with("syswow64")).count();
            let x86_64 = dlls.len() - i386;
            let detail = if dlls.is_empty() {
                format!(
                    "none under {} (optional: 32-bit DLLs in host-dlls/i386, 64-bit in host-dlls/x86_64)",
                    base.join("host-dlls").display()
                )
            } else {
                format!(
                    "{i386} i386, {x86_64} x86_64 under {}",
                    base.join("host-dlls").display()
                )
            };
            checks.push(check_opt("native host DLLs", true, detail, ""));
        }
        Err(e) => checks.push(check_opt(
            "native host DLLs",
            false,
            e.to_string(),
            "replace symlinks or non-directory entries under host-dlls with real directories and regular .dll files",
        )),
    }

    // Contained window mode (gamescope). Optional: only games set to
    // Contained need it, but it is the fix for focus-loss crashes.
    match find_gamescope(base) {
        Some(gamescope) => checks.push(check_opt(
            "contained window (gamescope)",
            true,
            gamescope.host_path.display().to_string(),
            "",
        )),
        None => checks.push(check_opt(
            "contained window (gamescope)",
            false,
            "gamescope not found; contained window mode is unavailable".to_string(),
            "install gamescope and Xwayland (sudo apt install gamescope xwayland)",
        )),
    }

    // EasyTier rooms (Open to world). Informational: provisioning
    // happens on first use, the permission grant is one-time.
    let (ok, detail, fix) = room::room_doctor_detail(base);
    checks.push(check_opt("multiplayer room", ok, detail, fix));

    checks
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    use vaultplay_core::Bind;

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_base(tag: &str) -> PathBuf {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(0);
        std::env::temp_dir().join(format!(
            "vaultplay-exec-test-{tag}-{}-{nanos}-{n}",
            std::process::id()
        ))
    }

    fn host() -> HostEnv {
        HostEnv {
            home: PathBuf::from("/home/tester"),
            runtime_dir: PathBuf::from("/run/user/1000"),
            wayland_display: None,
            display: None,
            xauthority: None,
            session: SessionKind::Unknown,
        }
    }

    fn req() -> RunRequest {
        RunRequest {
            profile: "game".to_string(),
            cpu: "200%".to_string(),
            mem: "4G".to_string(),
            pids: 512,
            net: false,
            network_mode: "off".to_string(),
            proton: false,
            binds: Vec::new(),
            command: vec!["/bin/true".to_string()],
            cwd: None,
            input_devices: Vec::new(),
            input_devices_explicit: false,
            extra_env: Vec::new(),
            window_mode: "default".to_string(),
            window_resolution: "1280x720".to_string(),
        }
    }

    fn probe_with_etc() -> FsProbe {
        FsProbe {
            etc_paths: vec![PathBuf::from("/etc/ssl"), PathBuf::from("/etc/passwd")],
            ..FsProbe::default()
        }
    }

    fn argv_contains(argv: &[String], needle: &str) -> bool {
        argv.iter().any(|a| a == needle)
    }

    fn argv_has_pair(argv: &[String], first: &str, second: &str) -> bool {
        argv.windows(2).any(|w| w[0] == first && w[1] == second)
    }

    #[test]
    fn bind_dst_bypasses_are_denied() {
        for dst in [
            "//etc",
            "/./etc",
            "/work/../etc",
            "/etc/",
            "/etc/ssl",
            "/",
            "/home/sandbox",
            "//home/sandbox",
            "/work",
            "/work/",
            "/sandbox-libs",
            "/sandbox-libs/i386",
            "/usr/local",
            "/dev/dri",
            "/proton",
            "/tmp/x",
            "/run/user/1000",
            "relative/path",
            "",
        ] {
            assert!(
                validate_bind_dst(dst).is_err(),
                "expected denial for {dst:?}"
            );
        }
    }

    #[test]
    fn bind_dst_allowed_paths_normalize() {
        assert_eq!(
            validate_bind_dst("/work/game").expect("work game"),
            "/work/game"
        );
        assert_eq!(
            validate_bind_dst("/work//game/").expect("normalize"),
            "/work/game"
        );
        assert_eq!(
            validate_bind_dst("/work/steamapps/common/game").expect("game dst"),
            "/work/steamapps/common/game"
        );
        assert_eq!(
            validate_bind_dst("/data/./mods/../mods").expect("dotdot inside"),
            "/data/mods"
        );
        assert_eq!(validate_bind_dst("/games").expect("top level"), "/games");
    }

    #[test]
    fn env_allowlist_and_denylist() {
        for key in [
            "LANG",
            "LC_ALL",
            "TZ",
            "TERM",
            "COLORTERM",
            "NO_COLOR",
            "MANGOHUD",
            "MANGOHUD_CONFIG",
            "DXVK_HUD",
            "VKD3D_CONFIG",
            "WINEDEBUG",
            "WINEDLLOVERRIDES",
            "SDL_VIDEODRIVER",
            "__GL_SYNC_TO_VBLANK",
            "VK_LOADER_DEBUG",
            "MESA_GL_VERSION_OVERRIDE",
            "RADV_PERFTEST",
            "ANV_QUEUE_THREAD",
            "LIBVA_DRIVER_NAME",
            "PROTON_LOG",
            "PROTON_ENABLE_NVAPI",
        ] {
            assert!(validate_env_key(key).is_ok(), "expected allow for {key}");
        }
        for key in [
            "HOME",
            "PATH",
            "LD_PRELOAD",
            "LD_AUDIT",
            "LD_LIBRARY_PATH",
            "XAUTHORITY",
            "XDG_RUNTIME_DIR",
            "STEAM_COMPAT_DATA_PATH",
            "STEAM_COMPAT_INSTALL_PATH",
            "WINEPREFIX",
            "DBUS_SESSION_BUS_ADDRESS",
            "DISPLAY",
            "WAYLAND_DISPLAY",
            "SSLKEYLOGFILE",
            "PROTON_USE_WOW64",
            "SANDBOX_PROFILE",
            "FOO",
            "AWS_SECRET_ACCESS_KEY",
            "1BAD",
            "",
        ] {
            assert!(validate_env_key(key).is_err(), "expected denial for {key}");
        }
    }

    #[test]
    fn profile_name_validation() {
        for name in ["a", "game", "my-game_1.2", "A9"] {
            assert!(
                validate_profile_name(name).is_ok(),
                "expected ok for {name}"
            );
        }
        for name in [
            "", "-game", ".game", "ga..me", "game.", "ga me", "ga/me", "../etc",
        ] {
            assert!(
                validate_profile_name(name).is_err(),
                "expected denial for {name:?}"
            );
        }
        assert!(validate_profile_name(&"a".repeat(64)).is_ok());
        assert!(validate_profile_name(&"a".repeat(65)).is_err());
    }

    #[test]
    fn build_command_is_pure_and_isolated_by_default() {
        let base = temp_base("pure");
        let built = build_command(
            &base,
            &req(),
            &ExecOptions::default(),
            &host(),
            &probe_with_etc(),
        )
        .expect("build");
        assert!(!base.exists(), "build_command must not create the base dir");
        assert!(argv_contains(&built.argv, "--unshare-net"));
        assert!(argv_contains(&built.argv, "CPUQuota=200%"));
        assert!(argv_contains(&built.argv, "MemoryMax=4G"));
        assert!(argv_contains(&built.argv, "MemorySwapMax=0"));
        assert!(argv_contains(&built.argv, "TasksMax=512"));
        assert!(argv_has_pair(&built.argv, "--cap-drop", "ALL"));
        assert!(argv_has_pair(&built.argv, "--ro-bind", "/etc/ssl"));
        assert!(
            !argv_has_pair(&built.argv, "--ro-bind", "/etc"),
            "selective /etc expected"
        );
        assert!(built.unit.starts_with("sandbox-game-") && built.unit.ends_with(".scope"));
        assert!(built.proton_dir.is_none());
    }

    #[test]
    fn build_command_etc_missing_essential_is_selective_and_warns() {
        let base = temp_base("etc-fallback");
        let built = build_command(
            &base,
            &req(),
            &ExecOptions::default(),
            &host(),
            &FsProbe::default(),
        )
        .expect("build");
        // Fail-closed: never the whole /etc, even with an empty probe.
        assert!(
            !argv_has_pair(&built.argv, "--ro-bind", "/etc"),
            "whole /etc must never be bound: {:?}",
            built.argv
        );
        assert!(built.warnings.iter().any(|w| w.contains("/etc")));
    }

    #[test]
    fn build_command_validates_limits_and_binds() {
        let base = temp_base("validate");
        let mut bad_pids = req();
        bad_pids.pids = 4;
        assert!(build_command(
            &base,
            &bad_pids,
            &ExecOptions::default(),
            &host(),
            &probe_with_etc()
        )
        .is_err());
        let mut huge_mem = req();
        huge_mem.mem = "999999G".to_string();
        assert!(build_command(
            &base,
            &huge_mem,
            &ExecOptions::default(),
            &host(),
            &probe_with_etc()
        )
        .is_err());
        let mut bad_bind = req();
        bad_bind.binds = vec![Bind {
            src: PathBuf::from("/usr"),
            dst: "//etc".to_string(),
            writable: false,
        }];
        assert!(build_command(
            &base,
            &bad_bind,
            &ExecOptions::default(),
            &host(),
            &probe_with_etc()
        )
        .is_err());
        let mut missing_src = req();
        missing_src.binds = vec![Bind {
            src: base.join("nope"),
            dst: "/work/game".to_string(),
            writable: false,
        }];
        assert!(build_command(
            &base,
            &missing_src,
            &ExecOptions::default(),
            &host(),
            &probe_with_etc()
        )
        .is_err());
        let mut empty_cmd = req();
        empty_cmd.command = Vec::new();
        assert!(build_command(
            &base,
            &empty_cmd,
            &ExecOptions::default(),
            &host(),
            &probe_with_etc()
        )
        .is_err());
        let bad_env = ExecOptions {
            extra_env: vec![("LD_PRELOAD".to_string(), "/tmp/x.so".to_string())],
            ..ExecOptions::default()
        };
        assert!(build_command(&base, &req(), &bad_env, &host(), &probe_with_etc()).is_err());
    }

    #[test]
    fn gui_exposes_exactly_one_transport() {
        let base = temp_base("transport");
        // X11 session with both available: X11 wins, Wayland stays out.
        let mut h = host();
        h.session = SessionKind::X11;
        h.display = Some(":0".to_string());
        h.wayland_display = Some("wayland-0".to_string());
        let mut probe = probe_with_etc();
        probe.x11_sockets = vec![PathBuf::from("/tmp/.X11-unix/X0")];
        probe.wayland_socket_exists = true;
        let opts = ExecOptions {
            gui: true,
            ..ExecOptions::default()
        };
        let built = build_command(&base, &req(), &opts, &h, &probe).expect("build x11");
        assert!(argv_contains(&built.argv, "/tmp/.X11-unix/X0"));
        assert!(!argv_contains(&built.argv, "WAYLAND_DISPLAY"));
        assert!(!built.argv.iter().any(|a| a.contains("wayland-0")));

        // No X11 socket: Wayland only, no DISPLAY.
        probe.x11_sockets = Vec::new();
        let built = build_command(&base, &req(), &opts, &h, &probe).expect("build wayland");
        assert!(argv_contains(&built.argv, "WAYLAND_DISPLAY"));
        assert!(!argv_contains(&built.argv, "DISPLAY"));
        assert!(!built.argv.iter().any(|a| a.contains(".X11-unix")));
    }

    #[test]
    fn gpu_render_nodes_only() {
        let base = temp_base("gpu");
        let mut probe = probe_with_etc();
        probe.dri_render_nodes = vec![
            PathBuf::from("/dev/dri/card0"),
            PathBuf::from("/dev/dri/renderD128"),
        ];
        probe.nvidia_nodes = vec![
            PathBuf::from("/dev/nvidia0"),
            PathBuf::from("/dev/nvidiactl"),
            PathBuf::from("/dev/nvidia-uvm"),
            PathBuf::from("/dev/nvidia-modeset"),
        ];
        probe.sys_dev = true;
        probe.sys_devices = true;
        let opts = ExecOptions {
            gui: true,
            ..ExecOptions::default()
        };
        let built = build_command(&base, &req(), &opts, &host(), &probe).expect("build");
        assert!(argv_contains(&built.argv, "/dev/dri/renderD128"));
        assert!(!argv_contains(&built.argv, "/dev/dri/card0"));
        assert!(argv_contains(&built.argv, "/dev/nvidia0"));
        // Modeset is required for NVIDIA Vulkan enumeration in-sandbox.
        assert!(argv_contains(&built.argv, "/dev/nvidia-modeset"));
        assert!(argv_contains(&built.argv, "/dev/nvidia-uvm"));
        assert!(argv_contains(&built.argv, "/dev/nvidia-modeset"));
        assert!(argv_has_pair(&built.argv, "--ro-bind", "/sys/dev"));
        assert!(argv_has_pair(&built.argv, "--ro-bind", "/sys/devices"));
        assert!(!argv_has_pair(&built.argv, "--ro-bind", "/sys"));
        assert!(!built.argv.iter().any(|a| a.contains("/sys/fs/cgroup")));
    }

    #[test]
    fn proton_explicit_invalid_is_an_error() {
        let base = temp_base("proton-invalid");
        let missing = base.join("NotProton");
        let err = find_proton(Some(&missing), None, Path::new("/home/tester"))
            .expect_err("explicit invalid proton must error");
        assert!(
            err.to_string().contains("NotProton"),
            "error names the path: {err}"
        );
        // Even when a valid build could be auto-discovered, no fallback.
        let err = find_proton(None, Some("/nonexistent/Proton"), Path::new("/home/tester"))
            .expect_err("env invalid proton must error");
        assert!(err.to_string().contains("SANDBOX_PROTON_DIR"), "{err}");
    }

    #[test]
    fn proton_auto_discovery_picks_newest() {
        let home = temp_base("proton-home");
        let older = home.join(".local/share/Steam/compatibilitytools.d/Older");
        let newer = home.join(".local/share/Steam/steamapps/common/Proton - Experimental");
        for dir in [&older, &newer] {
            fs::create_dir_all(dir).expect("mkdir proton");
            let bin = dir.join("proton");
            fs::write(&bin, "#!/bin/sh\n").expect("write proton");
            fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).expect("chmod proton");
        }
        // Make the second build strictly newer.
        std::thread::sleep(std::time::Duration::from_millis(20));
        let bin = newer.join("proton");
        fs::write(&bin, "#!/bin/sh\n# newer\n").expect("rewrite proton");
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).expect("chmod proton");
        let found = find_proton(None, None, &home).expect("discover");
        assert_eq!(found, newer);
        // Per-game selection lists every build newest-first, and an
        // aliased Steam base does not duplicate the same build.
        let alias = home.join(".steam/root");
        fs::create_dir_all(alias.parent().unwrap()).expect("mkdir alias parent");
        std::os::unix::fs::symlink(home.join(".local/share/Steam"), &alias)
            .expect("alias steam base");
        assert_eq!(discover_proton_builds(&home, None), vec![newer, older]);
        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn proton_build_wraps_and_sets_protected_env() {
        let base = temp_base("proton-build");
        let proton = base.join("FakeProton");
        fs::create_dir_all(&proton).expect("mkdir fake proton");
        let bin = proton.join("proton");
        fs::write(&bin, "#!/bin/sh\n").expect("write fake proton");
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).expect("chmod fake proton");

        let mut r = req();
        r.proton = true;
        r.cpu = "400%".to_string();
        r.mem = "8G".to_string();
        r.pids = 1024;
        r.command = vec!["/work/game/Game.exe".to_string()];
        let opts = ExecOptions {
            proton_dir: Some(proton.clone()),
            ..ExecOptions::default()
        };
        let built =
            build_command(&base, &r, &opts, &host(), &probe_with_etc()).expect("build proton");
        assert_eq!(built.proton_dir.as_deref(), Some(proton.as_path()));
        assert!(argv_has_pair(
            &built.argv,
            "--ro-bind",
            &proton.to_string_lossy()
        ));
        assert!(argv_contains(&built.argv, "STEAM_COMPAT_DATA_PATH"));
        assert!(argv_contains(&built.argv, "/home/sandbox/proton-compat"));
        assert!(argv_contains(&built.argv, "WINEPREFIX"));
        assert!(argv_contains(
            &built.argv,
            "/home/sandbox/proton-compat/pfx"
        ));
        assert!(argv_contains(&built.argv, "PROTON_USE_WOW64"));
        assert!(argv_contains(&built.argv, "--unshare-net"));
        let tail = &built.argv[built.argv.len() - 3..];
        assert_eq!(tail, ["/proton/proton", "run", "/work/game/Game.exe"]);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn ensure_profile_creates_skeleton_0700_and_rejects_symlink() {
        let base = temp_base("ensure");
        let dir = ensure_profile(&base, "game").expect("ensure");
        for sub in [
            "home",
            "work",
            "work/steamapps/common/game",
            "home/proton-compat",
            "home/steam-client",
        ] {
            let path = dir.join(sub);
            assert!(path.is_dir(), "missing {sub}");
            let mode = fs::metadata(&path).expect("metadata").permissions().mode() & 0o777;
            assert_eq!(mode, 0o700, "{sub} must be 0700");
        }
        // Symlinked profile dir is refused.
        let outside = temp_base("ensure-outside");
        fs::create_dir_all(&outside).expect("mkdir outside");
        std::os::unix::fs::symlink(&outside, base.join("profiles/linked")).expect("symlink");
        assert!(ensure_profile(&base, "linked").is_err());
        assert!(profile_dir(&base, "linked").is_err());
        let _ = fs::remove_dir_all(&base);
        let _ = fs::remove_dir_all(&outside);
    }

    #[test]
    fn provision_host_dlls_copies_regular_dlls_by_arch() {
        let base = temp_base("hostdlls");
        let prof = ensure_profile(&base, "game").expect("ensure");
        // No host-dlls directory: no-op, prefix untouched.
        assert!(provision_host_dlls(&base, "game")
            .expect("missing dir is no-op")
            .is_empty());
        assert!(!prof.join("home/proton-compat/pfx").exists());

        fs::create_dir_all(base.join("host-dlls/i386")).expect("mkdir i386");
        fs::create_dir_all(base.join("host-dlls/x86_64")).expect("mkdir x86_64");
        fs::write(base.join("host-dlls/i386/mfc42.dll"), b"mfc32").expect("write mfc");
        fs::write(base.join("host-dlls/i386/notes.txt"), b"ignore").expect("write note");
        fs::write(base.join("host-dlls/x86_64/runtime.DLL"), b"rt64").expect("write rt");
        let changed = provision_host_dlls(&base, "game").expect("provision");
        assert_eq!(changed, vec!["mfc42.dll", "runtime.DLL"]);
        let syswow64 = prof.join("home/proton-compat/pfx/drive_c/windows/syswow64");
        let system32 = prof.join("home/proton-compat/pfx/drive_c/windows/system32");
        assert_eq!(
            fs::read(syswow64.join("mfc42.dll")).expect("read"),
            b"mfc32"
        );
        assert_eq!(
            fs::read(system32.join("runtime.DLL")).expect("read"),
            b"rt64"
        );
        assert!(!syswow64.join("notes.txt").exists());
        assert!(!system32.join("mfc42.dll").exists());

        // Identical sources are left alone (nothing reported as changed).
        assert!(provision_host_dlls(&base, "game")
            .expect("second run")
            .is_empty());
        // Changed source is replaced.
        fs::write(base.join("host-dlls/i386/mfc42.dll"), b"mfc32-v2").expect("update src");
        assert_eq!(
            provision_host_dlls(&base, "game").expect("third run"),
            vec!["mfc42.dll"]
        );
        assert_eq!(
            fs::read(syswow64.join("mfc42.dll")).expect("read"),
            b"mfc32-v2"
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn provision_host_dlls_replaces_destination_symlink_without_following() {
        let base = temp_base("hostdlls-dstlink");
        let prof = ensure_profile(&base, "game").expect("ensure");
        fs::create_dir_all(base.join("host-dlls/i386")).expect("mkdir host dlls");
        fs::write(base.join("host-dlls/i386/mfc42.dll"), b"real-dll").expect("write dll");
        let outside = temp_base("hostdlls-outside");
        fs::create_dir_all(&outside).expect("mkdir outside");
        fs::write(outside.join("victim.dll"), b"untouched").expect("write victim");
        let syswow64 = prof.join("home/proton-compat/pfx/drive_c/windows/syswow64");
        fs::create_dir_all(&syswow64).expect("mkdir syswow64");
        std::os::unix::fs::symlink(outside.join("victim.dll"), syswow64.join("mfc42.dll"))
            .expect("plant link");
        assert_eq!(
            provision_host_dlls(&base, "game").expect("provision"),
            vec!["mfc42.dll"]
        );
        assert_eq!(
            fs::read(outside.join("victim.dll")).expect("victim"),
            b"untouched"
        );
        let md = fs::symlink_metadata(syswow64.join("mfc42.dll")).expect("meta");
        assert!(md.is_file() && !md.file_type().is_symlink());
        assert_eq!(
            fs::read(syswow64.join("mfc42.dll")).expect("read"),
            b"real-dll"
        );
        let _ = fs::remove_dir_all(&base);
        let _ = fs::remove_dir_all(&outside);
    }

    #[test]
    fn provision_host_dlls_refuses_symlinked_components() {
        let base = temp_base("hostdlls-symlink");
        let prof = ensure_profile(&base, "game").expect("ensure");
        // Symlinked host-dlls root.
        let outside = temp_base("hostdlls-symsrc");
        fs::create_dir_all(outside.join("i386")).expect("mkdir outside");
        fs::write(outside.join("i386/mfc42.dll"), b"x").expect("write");
        std::os::unix::fs::symlink(&outside, base.join("host-dlls")).expect("link root");
        assert!(provision_host_dlls(&base, "game").is_err());
        fs::remove_file(base.join("host-dlls")).expect("unlink root");
        fs::remove_dir_all(&outside).expect("rm outside");

        // Symlinked DLL file inside host-dlls/i386.
        fs::create_dir_all(base.join("host-dlls/i386")).expect("mkdir i386");
        let target = temp_base("hostdlls-filetarget");
        fs::write(&target, b"x").expect("write target");
        std::os::unix::fs::symlink(&target, base.join("host-dlls/i386/mfc42.dll")).expect("link");
        assert!(provision_host_dlls(&base, "game").is_err());
        fs::remove_file(base.join("host-dlls/i386/mfc42.dll")).expect("unlink dll");
        fs::write(base.join("host-dlls/i386/mfc42.dll"), b"x").expect("write real");

        // Symlinked destination component inside the profile.
        let outside_dir = temp_base("hostdlls-dstdir");
        fs::create_dir_all(&outside_dir).expect("mkdir outside dir");
        let windows = prof.join("home/proton-compat/pfx/drive_c/windows");
        fs::create_dir_all(&windows).expect("mkdir windows");
        std::os::unix::fs::symlink(&outside_dir, windows.join("syswow64")).expect("link dir");
        assert!(provision_host_dlls(&base, "game").is_err());
        assert!(!outside_dir.join("mfc42.dll").exists());
        let _ = fs::remove_dir_all(&base);
        let _ = fs::remove_dir_all(&outside_dir);
        let _ = fs::remove_file(&target);
    }

    #[test]
    fn list_profiles_ignores_symlinks() {
        let base = temp_base("list");
        ensure_profile(&base, "alpha").expect("ensure alpha");
        fs::write(base.join("profiles/alpha/work/marker.txt"), "hello").expect("write marker");
        let outside = temp_base("list-outside");
        fs::create_dir_all(&outside).expect("mkdir outside");
        std::os::unix::fs::symlink(&outside, base.join("profiles/linked")).expect("symlink");
        let listed = list_profiles(&base).expect("list");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].0, "alpha");
        assert!(listed[0].1 >= 5);
        let _ = fs::remove_dir_all(&base);
        let _ = fs::remove_dir_all(&outside);
    }

    #[test]
    fn stop_scope_validates_unit() {
        assert!(stop_scope("sshd.service").is_err());
        assert!(stop_scope("sandbox-game-1-ab.scope; rm -rf /").is_err());
        assert!(stop_scope("../sandbox-game.scope").is_err());
    }

    #[test]
    fn doctor_has_no_side_effects() {
        let base = temp_base("doctor");
        let checks = doctor(&base, &host());
        assert!(!checks.is_empty());
        assert!(checks.iter().any(|c| c.name == "bwrap"));
        assert!(checks.iter().any(|c| c.name == "native host DLLs"));
        assert!(
            checks.iter().all(|c| c.ok || !c.fix.is_empty()),
            "every failure names a fix"
        );
        assert!(
            !base.exists(),
            "doctor must not create the base dir or a profile"
        );
    }
    fn fake_proton(dir: &Path) {
        fs::create_dir_all(dir).expect("mkdir fake proton");
        let bin = dir.join("proton");
        fs::write(&bin, "#!/bin/sh\n").expect("write fake proton");
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).expect("chmod fake proton");
    }

    #[test]
    fn scope_unit_parse_is_exact() {
        assert!(is_scope_unit_for(
            "sandbox-game-1234-ab12cd34.scope",
            "game"
        ));
        // Neighbour profile must not match by prefix.
        assert!(!is_scope_unit_for(
            "sandbox-game-2-1234-ab12cd34.scope",
            "game"
        ));
        assert!(is_scope_unit_for(
            "sandbox-game-2-1234-ab12cd34.scope",
            "game-2"
        ));
        for bad in [
            "sandbox-game.scope",
            "sandbox-game-1234.scope",
            "sandbox-game-1234-ab12cd3.scope",
            "sandbox-game-1234-ab12cd345.scope",
            "sandbox-game-12a4-ab12cd34.scope",
            "sandbox-game-1234-ab12cd3g.scope",
            "sandbox--1234-ab12cd34.scope",
            "other-game-1234-ab12cd34.scope",
            "sandbox-game-1234-ab12cd34.service",
        ] {
            assert!(!is_scope_unit_for(bad, "game"), "expected no match: {bad}");
            assert!(scope_unit_profile(bad).is_none(), "expected invalid: {bad}");
        }
        assert!(stop_scope("sandbox-game-1234-ab12cd3.scope").is_err());
    }

    #[test]
    fn bind_src_guards_home_runtime_profiles_and_system() {
        let home_dir = temp_base("bindhome");
        let base = temp_base("bindbase");
        for sub in [
            "Games/Game1",
            ".ssh",
            "Downloads",
            "Downloads/Game2",
            ".local/share/Steam/steamapps/common/SteamGame",
            ".config/app",
        ] {
            fs::create_dir_all(home_dir.join(sub)).expect("mkdir home sub");
        }
        fs::create_dir_all(base.join("profiles/other/work")).expect("mkdir other profile");
        for sub in [
            "profiles/game/home/proton-compat/pfx/drive_c/Program Files/Installed Game",
            "profiles/game/work/Installed Game",
            "profiles/other/home/proton-compat/pfx/drive_c/Program Files/Installed Game",
        ] {
            fs::create_dir_all(base.join(sub)).expect("mkdir installed game");
        }
        std::os::unix::fs::symlink(
            base.join("profiles/other/home"),
            base.join("profiles/game/home/escape"),
        )
        .expect("plant cross-profile symlink");
        let home_canon = fs::canonicalize(&home_dir).expect("canon home");
        let mut h = host();
        h.home = home_canon.clone();
        h.runtime_dir = home_canon.join("runtime");
        fs::create_dir_all(&h.runtime_dir).expect("mkdir runtime");

        let build_with = |src: PathBuf, writable: bool| {
            let mut r = req();
            r.binds = vec![Bind {
                src,
                dst: "/work/game".to_string(),
                writable,
            }];
            build_command(&base, &r, &ExecOptions::default(), &h, &probe_with_etc())
        };

        // Specific game folders inside the home stay allowed, with warning.
        for ok_src in [
            home_canon.join("Games/Game1"),
            home_canon.join("Downloads/Game2"),
            home_canon.join(".local/share/Steam/steamapps/common/SteamGame"),
        ] {
            let built = build_with(ok_src.clone(), false)
                .unwrap_or_else(|e| panic!("expected allow for {}: {e}", ok_src.display()));
            assert!(
                built.warnings.iter().any(|w| w.contains("real home")),
                "home bind must warn: {:?}",
                built.warnings
            );
        }
        // The installed game inside this request's own profile is the
        // one profile bind allowed (Proton game drive), in home or work.
        for ok_src in [
            base.join("profiles/game/home/proton-compat/pfx/drive_c/Program Files/Installed Game"),
            base.join("profiles/game/work/Installed Game"),
        ] {
            build_with(ok_src.clone(), true).unwrap_or_else(|e| {
                panic!("expected own-profile allow for {}: {e}", ok_src.display())
            });
        }
        // Generic/sensitive sources are refused.
        for bad_src in [
            home_canon.clone(),
            home_canon.join(".ssh"),
            home_canon.join(".config/app"),
            home_canon.join("Downloads"),
            home_canon.join("Games"),
            h.runtime_dir.clone(),
            base.clone(),
            base.join("profiles"),
            base.join("profiles/game"),
            base.join("profiles/other"),
            base.join("profiles/other/work"),
            base.join("profiles/other/home/proton-compat/pfx/drive_c/Program Files/Installed Game"),
            base.join("profiles/game/home/escape"),
            PathBuf::from("/etc"),
            PathBuf::from("/sys"),
            PathBuf::from("/proc"),
            PathBuf::from("/dev/null"),
        ] {
            assert!(
                build_with(bad_src.clone(), false).is_err(),
                "expected refusal for {}",
                bad_src.display()
            );
        }
        // Relative source refused (cwd-dependent).
        assert!(build_with(PathBuf::from("relative/game"), false).is_err());
        // Writable bind outside home warns.
        let outside = temp_base("bindoutside");
        fs::create_dir_all(&outside).expect("mkdir outside");
        let built = build_with(outside.clone(), true).expect("rw outside");
        assert!(built.warnings.iter().any(|w| w.contains("writable bind")));
        let _ = fs::remove_dir_all(&home_dir);
        let _ = fs::remove_dir_all(&base);
        let _ = fs::remove_dir_all(&outside);
    }

    #[test]
    fn proton_dir_home_root_and_profile_refused() {
        let home_dir = temp_base("protonhome");
        fake_proton(&home_dir);
        let home_canon = fs::canonicalize(&home_dir).expect("canon home");
        let mut h = host();
        h.home = home_canon.clone();
        assert!(find_proton(Some(&home_canon), None, &home_canon).is_err());
        assert!(find_proton(Some(Path::new("/")), None, &home_canon).is_err());

        let base = temp_base("protonbase");
        let in_profile = base.join("profiles/game/FakeProton");
        fake_proton(&in_profile);
        let mut r = req();
        r.proton = true;
        let opts = ExecOptions {
            proton_dir: Some(in_profile),
            ..ExecOptions::default()
        };
        assert!(
            build_command(&base, &r, &opts, &h, &probe_with_etc()).is_err(),
            "proton inside a profile must be refused"
        );
        let _ = fs::remove_dir_all(&home_dir);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn planted_symlink_dst_and_cookie_refused() {
        let base = temp_base("symlinkdst");
        let prof = ensure_profile(&base, "game").expect("ensure");
        std::os::unix::fs::symlink("/etc", prof.join("work/x")).expect("plant link");
        let game = temp_base("symlinkgame");
        fs::create_dir_all(&game).expect("mkdir game");
        let mut r = req();
        r.binds = vec![Bind {
            src: game.clone(),
            dst: "/work/x/game".to_string(),
            writable: false,
        }];
        assert!(validate_spawn_paths(&base, &r).is_err());
        assert!(
            build_command(
                &base,
                &r,
                &ExecOptions::default(),
                &host(),
                &probe_with_etc()
            )
            .is_err(),
            "build must refuse planted symlink destination"
        );
        // Cookie destination symlink.
        std::os::unix::fs::symlink("/etc/passwd", prof.join("home/.Xauthority"))
            .expect("plant cookie link");
        assert!(validate_spawn_paths(&base, &req()).is_err());
        let _ = fs::remove_dir_all(&base);
        let _ = fs::remove_dir_all(&game);
    }

    #[test]
    fn profile_lock_shared_vs_exclusive() {
        let base = temp_base("lock");
        ensure_profile(&base, "game").expect("ensure");
        let run_lock = lock_profile(&base, "game", false).expect("shared lock");
        // Second shared (another run) is fine; exclusive (rm) is not.
        let run_lock2 = lock_profile(&base, "game", false).expect("second shared");
        assert!(lock_profile(&base, "game", true).is_err());
        assert!(
            remove_profile(&base, "game").is_err(),
            "rm under a held run lock must refuse before deleting"
        );
        assert!(base.join("profiles/game").is_dir());
        drop(run_lock);
        drop(run_lock2);
        let _rm_lock = lock_profile(&base, "game", true).expect("exclusive after release");
        assert!(lock_profile(&base, "game", false).is_err());
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn display_transport_follows_session_and_proton() {
        let base = temp_base("session");
        let mut probe = probe_with_etc();
        probe.x11_sockets = vec![PathBuf::from("/tmp/.X11-unix/X0")];
        probe.wayland_socket_exists = true;
        let opts = ExecOptions {
            gui: true,
            ..ExecOptions::default()
        };
        let mut h = host();
        h.display = Some(":0".to_string());
        h.wayland_display = Some("wayland-0".to_string());

        // Wayland session, native: Wayland wins.
        h.session = SessionKind::Wayland;
        let built = build_command(&base, &req(), &opts, &h, &probe).expect("wayland native");
        assert!(argv_contains(&built.argv, "WAYLAND_DISPLAY"));
        assert!(!argv_contains(&built.argv, "DISPLAY"));

        // Unknown session, native: Wayland first (safer).
        h.session = SessionKind::Unknown;
        let built = build_command(&base, &req(), &opts, &h, &probe).expect("unknown native");
        assert!(argv_contains(&built.argv, "WAYLAND_DISPLAY"));

        // Proton on a Wayland session: X11 first (Wine/XWayland), and the
        // missing cookie is warned, not silent.
        let proton = temp_base("session-proton");
        fake_proton(&proton);
        let mut r = req();
        r.proton = true;
        let popts = ExecOptions {
            proton_dir: Some(proton.clone()),
            ..ExecOptions::default()
        };
        h.session = SessionKind::Wayland;
        let built = build_command(&base, &r, &popts, &h, &probe).expect("proton x11");
        assert!(argv_contains(&built.argv, "DISPLAY"));
        assert!(!argv_contains(&built.argv, "WAYLAND_DISPLAY"));
        assert!(
            built
                .warnings
                .iter()
                .any(|w| w.contains("Xauthority cookie")),
            "cookie absence must warn: {:?}",
            built.warnings
        );
        let _ = fs::remove_dir_all(&proton);
    }

    #[test]
    fn wayland_absolute_path_validated_in_runtime() {
        let base = temp_base("wayland-abs");
        let mut probe = probe_with_etc();
        probe.wayland_socket_exists = true;
        let opts = ExecOptions {
            gui: true,
            ..ExecOptions::default()
        };
        let mut h = host();
        h.session = SessionKind::Wayland;
        h.wayland_display = Some("/run/user/1000/wayland-1".to_string());
        let built = build_command(&base, &req(), &opts, &h, &probe).expect("abs wayland");
        assert!(argv_contains(&built.argv, "/run/user/1000/wayland-1"));
        assert!(argv_contains(&built.argv, "/run/sandbox-runtime/wayland-1"));
        assert!(
            argv_has_pair(&built.argv, "WAYLAND_DISPLAY", "wayland-1")
                || built.argv.windows(3).any(|w| w[0] == "--setenv"
                    && w[1] == "WAYLAND_DISPLAY"
                    && w[2] == "wayland-1")
        );

        // Absolute path outside the runtime dir is refused.
        h.wayland_display = Some("/tmp/wayland-1".to_string());
        let built = build_command(&base, &req(), &opts, &h, &probe).expect("outside wayland");
        assert!(!argv_contains(&built.argv, "WAYLAND_DISPLAY"));
        assert!(built.warnings.iter().any(|w| w.contains("no display")));
    }

    #[test]
    fn etc_selective_refilter_and_resolv_order() {
        let base = temp_base("etc-order");
        let mut probe = probe_with_etc();
        probe.etc_paths.push(PathBuf::from("/etc/shadow"));
        probe.etc_paths.push(PathBuf::from("/etc/services"));
        probe.etc_paths.push(PathBuf::from("/etc/hosts"));
        probe.resolv_target = Some(PathBuf::from("/run/systemd/resolve/stub-resolv.conf"));
        let mut r = req();
        r.net = true;
        let built =
            build_command(&base, &r, &ExecOptions::default(), &host(), &probe).expect("build");
        assert!(
            !argv_contains(&built.argv, "/etc/shadow"),
            "probe must be re-filtered"
        );
        assert!(argv_has_pair(&built.argv, "--ro-bind", "/etc/services"));
        let idx = |needle: &str| {
            built
                .argv
                .iter()
                .position(|a| a == needle)
                .unwrap_or_else(|| panic!("missing {needle} in {:?}", built.argv))
        };
        // resolv.conf bind comes after the /run tmpfs (not covered by it)
        // and before the /etc remount-ro.
        let run_tmpfs = built
            .argv
            .windows(2)
            .position(|w| w[0] == "--tmpfs" && w[1] == "/run")
            .expect("run tmpfs");
        assert!(idx("/etc/resolv.conf") > run_tmpfs);
        assert!(idx("--remount-ro") > idx("/etc/resolv.conf"));
    }

    #[test]
    fn gpu_input_audio_refilter_and_warnings() {
        let base = temp_base("refilter");
        let mut probe = probe_with_etc();
        probe.dri_render_nodes = vec![
            PathBuf::from("/dev/dri/renderD128"),
            PathBuf::from("/dev/dri/card0"),
            PathBuf::from("/tmp/renderD129"),
        ];
        probe.nvidia_nodes = vec![
            PathBuf::from("/dev/nvidia0"),
            PathBuf::from("/dev/nvidia-uvm-tools"),
            PathBuf::from("/dev/nvidia-caps-imex-channels"),
            PathBuf::from("/dev/nvidia-modeset"),
            PathBuf::from("/tmp/nvidia1"),
        ];
        probe.joysticks = vec![
            PathBuf::from("/dev/input/event0"),
            PathBuf::from("/tmp/js0"),
        ];
        probe.audio_sockets = vec!["pipewire-0".to_string(), "pulse/native".to_string()];
        probe.opt = true;
        probe.sys_devices = true;
        let opts = ExecOptions {
            gui: true,
            audio: true,
            input: true,
            ..ExecOptions::default()
        };
        let built = build_command(&base, &req(), &opts, &host(), &probe).expect("build");
        assert!(argv_contains(&built.argv, "/dev/dri/renderD128"));
        assert!(!argv_contains(&built.argv, "/tmp/renderD129"));
        assert!(argv_contains(&built.argv, "/dev/nvidia0"));
        for denied in [
            "/dev/nvidia-uvm-tools",
            "/dev/nvidia-caps-imex-channels",
            "/tmp/nvidia1",
            "/dev/input/event0",
            "/tmp/js0",
        ] {
            assert!(!argv_contains(&built.argv, denied), "{denied} leaked");
        }
        // Exactly one audio socket: pulse/native preferred.
        assert!(argv_contains(
            &built.argv,
            "/run/sandbox-runtime/pulse/native"
        ));
        assert!(!argv_contains(
            &built.argv,
            "/run/sandbox-runtime/pipewire-0"
        ));
        for needle in ["no joystick", "/opt is exposed", "/sys/devices is exposed"] {
            assert!(
                built.warnings.iter().any(|w| w.contains(needle)),
                "missing warning {needle}: {:?}",
                built.warnings
            );
        }
    }

    #[test]
    fn env_prime_allowed_loaders_denied() {
        for key in [
            "__NV_PRIME_RENDER_OFFLOAD",
            "__NV_PRIME_RENDER_OFFLOAD_PROVIDER",
            "__VK_LAYER_NV_optimus",
            "DRI_PRIME",
            "__GLX_VENDOR_LIBRARY_NAME",
            "SDL_HINT_VIDEO_WAYLAND_ALLOW_LIBDECOR",
        ] {
            assert!(validate_env_key(key).is_ok(), "expected allow {key}");
        }
        for key in [
            "VK_ICD_FILENAMES",
            "VK_LAYER_PATH",
            "VK_INSTANCE_LAYERS",
            "MESA_LOADER_DRIVER_OVERRIDE",
            "WINEDLLPATH",
            "WINELOADER",
            "PROTON_REMOTE_DEBUG_CMD",
            "WINEPREFIX",
            "DXVK_SOMETHING_NEW",
            "PROTON_SOMETHING_NEW",
            "MESA_SOMETHING_NEW",
        ] {
            assert!(validate_env_key(key).is_err(), "expected denial {key}");
        }
    }

    #[test]
    fn limits_floor_and_absolute_bases() {
        let base = temp_base("floor");
        let mut tiny = req();
        tiny.mem = "0.1K".to_string();
        assert!(build_command(
            &base,
            &tiny,
            &ExecOptions::default(),
            &host(),
            &probe_with_etc()
        )
        .is_err());
        tiny.mem = "15M".to_string();
        assert!(build_command(
            &base,
            &tiny,
            &ExecOptions::default(),
            &host(),
            &probe_with_etc()
        )
        .is_err());
        tiny.mem = "16M".to_string();
        assert!(build_command(
            &base,
            &tiny,
            &ExecOptions::default(),
            &host(),
            &probe_with_etc()
        )
        .is_ok());
        // Relative base / missing HOME are refused, not cwd-resolved.
        assert!(build_command(
            Path::new("relative/base"),
            &req(),
            &ExecOptions::default(),
            &host(),
            &probe_with_etc()
        )
        .is_err());
        let mut h = host();
        h.home = PathBuf::new();
        assert!(build_command(
            &base,
            &req(),
            &ExecOptions::default(),
            &h,
            &probe_with_etc()
        )
        .is_err());
    }

    #[test]
    fn proton_game_bind_and_host_libs() {
        let base = temp_base("proton-game");
        let proton = temp_base("proton-game-build");
        fake_proton(&proton);
        let mut r = req();
        r.proton = true;
        let opts = ExecOptions {
            proton_dir: Some(proton.clone()),
            ..ExecOptions::default()
        };
        // No game bind: warning names the empty install path.
        let built =
            build_command(&base, &r, &opts, &host(), &probe_with_etc()).expect("proton no bind");
        assert!(
            built
                .warnings
                .iter()
                .any(|w| w.contains("STEAM_COMPAT_INSTALL_PATH")),
            "{:?}",
            built.warnings
        );
        // With the game bound at GAME_BIND_DST: no such warning.
        let game = temp_base("proton-game-src");
        fs::create_dir_all(&game).expect("mkdir game");
        r.binds = vec![Bind {
            src: game.clone(),
            dst: GAME_BIND_DST.to_string(),
            writable: false,
        }];
        let built =
            build_command(&base, &r, &opts, &host(), &probe_with_etc()).expect("proton bind");
        assert!(
            !built
                .warnings
                .iter()
                .any(|w| w.contains("STEAM_COMPAT_INSTALL_PATH")),
            "{:?}",
            built.warnings
        );
        // Symlinked host-libs: refused.
        let outside = temp_base("hostlibs-outside");
        fs::create_dir_all(outside.join("i386")).expect("mkdir outside libs");
        fs::write(outside.join("i386/libfreetype.so.6"), "x").expect("write lib");
        fs::create_dir_all(&base).expect("mkdir base");
        std::os::unix::fs::symlink(&outside, base.join("host-libs")).expect("link host-libs");
        assert!(
            build_command(&base, &r, &opts, &host(), &probe_with_etc()).is_err(),
            "symlinked host-libs must be refused"
        );
        // Real host-libs: bound, LD_LIBRARY_PATH warned. The library
        // is a normal soname symlink to a sibling file.
        fs::remove_file(base.join("host-libs")).expect("unlink");
        fs::create_dir_all(base.join("host-libs/i386")).expect("mkdir libs");
        fs::write(base.join("host-libs/i386/libfreetype.so.6.20.5"), "x").expect("write lib");
        std::os::unix::fs::symlink(
            "libfreetype.so.6.20.5",
            base.join("host-libs/i386/libfreetype.so.6"),
        )
        .expect("soname link");
        let mut probe = probe_with_etc();
        probe.host_libs_i386 = true;
        let built = build_command(&base, &r, &opts, &host(), &probe).expect("proton libs");
        assert!(argv_contains(&built.argv, "LD_LIBRARY_PATH"));
        assert!(built.warnings.iter().any(|w| w.contains("LD_LIBRARY_PATH")));
        let _ = fs::remove_dir_all(&base);
        let _ = fs::remove_dir_all(&proton);
        let _ = fs::remove_dir_all(&game);
        let _ = fs::remove_dir_all(&outside);
    }

    #[test]
    fn doctor_severity_and_controllers_are_pure() {
        // Root-only controllers: false positive before, not ok now.
        let (ok, _) = evaluate_controllers("cpu memory pids io", None);
        assert!(!ok);
        let (ok, _) = evaluate_controllers("cpu memory pids", Some("cpu memory"));
        assert!(!ok);
        let (ok, _) = evaluate_controllers("cpu memory pids", Some("cpu memory pids"));
        assert!(ok);
        let (ok, _) = evaluate_controllers("cpu pids", Some("cpu memory pids"));
        assert!(!ok);
        // Optional failures do not fail the exit code; required do.
        let optional_fail = vec![check_opt("display", false, "none".into(), "fix")];
        assert_eq!(doctor_exit_code(&optional_fail), 0);
        let required_fail = vec![check("bwrap", false, "none".into(), "fix")];
        assert_eq!(doctor_exit_code(&required_fail), 1);
    }
    #[test]
    fn synthetic_machine_id_is_stable_and_bound() {
        let base = temp_base("machine-id");
        let profile = ensure_profile(&base, "game").expect("ensure profile");
        let path = profile.join(".machine-id");
        let first = fs::read_to_string(&path).expect("read machine-id");
        assert_eq!(first.trim().len(), 32);
        assert!(first.trim().bytes().all(|b| b.is_ascii_hexdigit()));
        ensure_profile(&base, "game").expect("ensure again");
        assert_eq!(fs::read_to_string(&path).unwrap(), first);
        let built = build_command(
            &base,
            &req(),
            &ExecOptions::default(),
            &host(),
            &probe_with_etc(),
        )
        .expect("build command");
        assert!(argv_has_pair(
            &built.argv,
            &path.to_string_lossy(),
            "/etc/machine-id"
        ));
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn contained_window_wraps_command_in_gamescope() {
        let base = temp_base("contained");
        let root = base.join("gamescope/root");
        let bin = root.join("usr/games/gamescope");
        fs::create_dir_all(bin.parent().unwrap()).unwrap();
        fs::create_dir_all(root.join("usr/lib/x86_64-linux-gnu")).unwrap();
        fs::write(&bin, b"#!/bin/sh\n").unwrap();
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
        let helper = base.join("bin/vaultplay-room-helper");
        fs::create_dir_all(helper.parent().unwrap()).unwrap();
        fs::write(&helper, b"#!/bin/sh\n").unwrap();
        fs::set_permissions(&helper, fs::Permissions::from_mode(0o755)).unwrap();
        let mut r = req();
        r.window_mode = "contained".to_string();
        r.window_resolution = "1024x768".to_string();
        let built = build_command(
            &base,
            &r,
            &ExecOptions::default(),
            &host(),
            &probe_with_etc(),
        )
        .expect("build contained");
        // Gamescope outside, game inside: outer argv starts with env +
        // gamescope, bwrap only sees the nested socket placeholder.
        assert_eq!(built.argv[0], "/usr/bin/env");
        assert!(built
            .argv
            .iter()
            .any(|a| a.ends_with("/gamescope/root/usr/games/gamescope")));
        assert!(argv_has_pair(
            &built.argv,
            "--nested-unfocused-refresh",
            "30"
        ));
        assert!(built.argv.contains(&"contained-exec".to_string()));
        assert!(built
            .argv
            .contains(&"__VAULTPLAY_CONTAINED_SOCKET__".to_string()));
        assert!(built.argv.windows(3).any(|w| {
            w[0] == "--setenv" && w[1] == "DISPLAY" && w[2] == "__VAULTPLAY_CONTAINED_DISPLAY__"
        }));
        assert_eq!(built.argv.last().map(String::as_str), Some("/bin/true"));
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn request_compatibility_env_wins_and_is_allowlisted() {
        let base = temp_base("compat-env");
        let mut r = req();
        r.extra_env = vec![
            ("PROTON_USE_WINED3D".into(), "1".into()),
            ("DRI_PRIME".into(), "1".into()),
        ];
        let opts = ExecOptions {
            extra_env: vec![
                ("PROTON_USE_WINED3D".into(), "0".into()),
                ("DXVK_HUD".into(), "1".into()),
            ],
            ..ExecOptions::default()
        };
        let built = build_command(&base, &r, &opts, &host(), &probe_with_etc())
            .expect("build compatibility env");
        assert!(built
            .argv
            .windows(3)
            .any(|w| { w[0] == "--setenv" && w[1] == "PROTON_USE_WINED3D" && w[2] == "1" }));
        assert!(!built
            .argv
            .windows(3)
            .any(|w| { w[0] == "--setenv" && w[1] == "PROTON_USE_WINED3D" && w[2] == "0" }));
        assert!(built
            .argv
            .windows(3)
            .any(|w| w[0] == "--setenv" && w[1] == "DXVK_HUD" && w[2] == "1"));

        r.extra_env = vec![("VK_ICD_FILENAMES".into(), "/tmp/evil.json".into())];
        assert!(build_command(
            &base,
            &r,
            &ExecOptions::default(),
            &host(),
            &probe_with_etc()
        )
        .is_err());
        let _ = fs::remove_dir_all(&base);
    }
}
