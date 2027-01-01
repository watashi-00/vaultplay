//! Split from the former single-file executor; see `lib.rs`.

use super::{
    base_dir, fs, host_libs_state, HostLibs, MetadataExt, Path, PathBuf, SystemTime, UNIX_EPOCH,
};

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

pub(crate) fn env_nonempty(key: &str) -> Option<String> {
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

pub(crate) fn newest_mutter_cookie(runtime_dir: &Path) -> Option<PathBuf> {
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
pub(crate) const ETC_WHITELIST: &[&str] = &[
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

pub(crate) fn list_dir_names(dir: &Path) -> Vec<PathBuf> {
    match fs::read_dir(dir) {
        Ok(entries) => entries.flatten().map(|e| e.path()).collect(),
        Err(_) => Vec::new(),
    }
}

pub(crate) fn file_name_str(path: &Path) -> String {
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
pub(crate) fn parse_x11_socket_name(name: &str) -> Option<u32> {
    let digits = name.strip_prefix('X')?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

pub(crate) fn is_joystick_name(name: &str) -> bool {
    match name.strip_prefix("js") {
        Some(rest) => !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()),
        None => false,
    }
}

/// A socket name that is a plain basename: no traversal, no separators.
/// Host env values become bind sources, so `WAYLAND_DISPLAY=../bus` must
/// never reach a bind.
pub(crate) fn valid_socket_basename(name: &str) -> bool {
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
pub(crate) fn wayland_socket_path(host: &HostEnv) -> Option<(PathBuf, String)> {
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
