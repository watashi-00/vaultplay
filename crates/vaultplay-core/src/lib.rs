//! VaultPlay core library model: `library.json` persistence with strict
//! per-entry validation and quarantine, grouping profiles, install/play
//! request building, installed-executable detection, cover resolution and
//! search/sort. No UI and no process spawning: the executor contract is
//! the typed [`RunRequest`].

mod covers;
mod dll_catalog;
mod features;
mod gpu;
mod input;
mod pe;
mod room;
pub mod sha256;

pub use covers::{fetch_url_capped, find_steam_cover, COVER_CAP, STEAM_RESPONSE_CAP};
pub use dll_catalog::*;
pub use features::*;
pub use gpu::*;
pub use input::*;
pub use pe::extract_exe_icon;
pub use room::*;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashSet};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::io::AsRawFd;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Msg(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    /// An HTTP error status from a cover fetch, kept distinct so a
    /// definitive 404 is not mistaken for a transient transport error.
    #[error("HTTP {0}")]
    HttpStatus(u16),
}

impl Error {
    pub fn msg(message: impl Into<String>) -> Error {
        Error::Msg(message.into())
    }
}

impl From<&str> for Error {
    fn from(message: &str) -> Error {
        Error::Msg(message.to_string())
    }
}

impl From<String> for Error {
    fn from(message: String) -> Error {
        Error::Msg(message)
    }
}

/// Where the source game folder is bind-mounted inside the sandbox, using
/// the Steam library layout Proton expects.
pub const GAME_BIND_DST: &str = "/work/steamapps/common/game";
pub const CATEGORIES: [&str; 4] = ["Games", "Tools", "Apps", "Others"];
/// Default `TasksMax` for a run, matching the Python executor.
pub const DEFAULT_PIDS: u32 = 1024;
const SCHEMA_VERSION: u64 = 2;
const SNAPSHOT_CAP: usize = 20_000;
const SNAPSHOT_DIR_CAP: usize = 100_000;
const STEAM_RETRY_SECS: u64 = 7 * 24 * 3600;
/// Refuse to read a `library.json` larger than this into memory.
const LIBRARY_FILE_CAP: u64 = 64 * 1024 * 1024;
/// `Entry::extra` key holding the canonical generic parent folder the
/// user confirmed exposing for this entry (see generic-parent guard).
const GENERIC_PARENT_CONFIRMED_KEY: &str = "generic_parent_confirmed";
/// Keys owned by typed fields; they must never appear in a flattened
/// `extra` map, where they would collide with / shadow the real field
/// on serialization.
const ENTRY_RESERVED_KEYS: &[&str] = &[
    "id",
    "name",
    "profile",
    "source_exe",
    "kind",
    "installed_exe",
    "cpu",
    "mem",
    "net",
    "write_game_dir",
    "exe_snapshot",
    "created",
    "last_run",
    "sandbox_profile",
    "category",
    "play_seconds",
    "cover",
    "launch_args",
    "install_args",
    "network_mode",
    "instances",
    "input_device",
    "instance_inputs",
    "instance_layout",
    "instance_remote",
    "graphics_renderer",
    "window_mode",
    "window_resolution",
    "gpu_preference",
    "frame_rate_limit",
    "proton_dir",
];
const PROFILE_RESERVED_KEYS: &[&str] = &["id", "name", "description", "icon"];
const SETTINGS_RESERVED_KEYS: &[&str] = &[
    "net",
    "cpu",
    "mem",
    "steam_covers",
    "update_checks",
    "proton_dir",
    "last_seen_version",
    "proton_onboarding_dismissed",
];

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

// ---------------------------------------------------------------------------
// Text folding, slugs, limits
// ---------------------------------------------------------------------------

/// Map a Latin letter with diacritics to its ASCII base. Returns `None`
/// for characters that are kept as-is.
fn latin_base(c: char) -> Option<&'static str> {
    Some(match c {
        'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ă' | 'ą' | 'ǎ' | 'ȁ' | 'ȃ' | 'ạ' | 'ả' | 'ấ'
        | 'ầ' | 'ẩ' | 'ẫ' | 'ậ' | 'ắ' | 'ằ' | 'ẳ' | 'ẵ' | 'ặ' => "a",
        'æ' | 'ǽ' => "ae",
        'ç' | 'ć' | 'ĉ' | 'ċ' | 'č' => "c",
        'ď' | 'đ' | 'ð' => "d",
        'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' | 'ȅ' | 'ȇ' | 'ẹ' | 'ẻ' | 'ẽ' | 'ế'
        | 'ề' | 'ể' | 'ễ' | 'ệ' => "e",
        'ĝ' | 'ğ' | 'ġ' | 'ģ' => "g",
        'ĥ' | 'ħ' | 'ḥ' => "h",
        'ì' | 'í' | 'î' | 'ï' | 'ĩ' | 'ī' | 'ĭ' | 'į' | 'ı' | 'ǐ' | 'ȉ' | 'ȋ' | 'ị' | 'ỉ' => {
            "i"
        }
        'ĵ' => "j",
        'ķ' => "k",
        'ĺ' | 'ļ' | 'ľ' | 'ŀ' | 'ł' => "l",
        'ñ' | 'ń' | 'ņ' | 'ň' | 'ŋ' => "n",
        'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' | 'ŏ' | 'ő' | 'ǒ' | 'ȍ' | 'ȏ' | 'ọ' | 'ỏ' | 'ố'
        | 'ồ' | 'ổ' | 'ỗ' | 'ộ' | 'ớ' | 'ờ' | 'ở' | 'ỡ' | 'ợ' => "o",
        'œ' => "oe",
        'ŕ' | 'ŗ' | 'ř' | 'ȑ' | 'ȓ' => "r",
        'ś' | 'ŝ' | 'ş' | 'š' | 'ș' | 'ṣ' => "s",
        'ß' => "ss",
        'ţ' | 'ť' | 'ŧ' | 'ț' | 'ṭ' => "t",
        'þ' => "th",
        'ù' | 'ú' | 'û' | 'ü' | 'ũ' | 'ū' | 'ŭ' | 'ů' | 'ű' | 'ų' | 'ǔ' | 'ȕ' | 'ȗ' | 'ụ' | 'ủ'
        | 'ứ' | 'ừ' | 'ử' | 'ữ' | 'ự' => "u",
        'ý' | 'ÿ' | 'ŷ' | 'ỳ' | 'ỵ' | 'ỷ' | 'ỹ' => "y",
        'ź' | 'ż' | 'ž' => "z",
        _ => return None,
    })
}

/// Lowercase and strip Latin accents, for search and comparison.
/// Combining diacritical marks are dropped.
pub fn fold(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if ('\u{300}'..='\u{36f}').contains(&c) {
            continue;
        }
        for lower in c.to_lowercase() {
            match latin_base(lower) {
                Some(base) => out.push_str(base),
                None => out.push(lower),
            }
        }
    }
    out
}

/// URL/dir-safe slug: folded, non-alphanumerics collapsed to `-`.
/// Non-ASCII alphanumerics (e.g. CJK titles) become `u<hex>` codepoint
/// tokens so distinct titles keep distinct, ASCII-only ids. The result
/// is truncated to 100 chars (ids may gain a `-N` suffix and must stay
/// within the 128-char id limit). Falls back to `"game"`.
pub fn slugify(name: &str) -> String {
    let folded = fold(name);
    let mut slug = String::with_capacity(folded.len());
    let mut last_dash = true; // also trims leading dashes
    for c in folded.chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c);
            last_dash = false;
        } else if c.is_alphanumeric() {
            if !last_dash {
                slug.push('-');
            }
            slug.push_str(&format!("u{:x}", c as u32));
            last_dash = false;
        } else if !last_dash {
            slug.push('-');
            last_dash = true;
        }
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    if slug.len() > 100 {
        slug.truncate(100);
        while slug.ends_with('-') {
            slug.pop();
        }
        // Do not leave a partial codepoint token at the cut when a
        // dash boundary is nearby.
        if let Some(cut) = slug.rfind('-') {
            if slug.len() - cut <= 8 {
                slug.truncate(cut);
            }
        }
    }
    if slug.is_empty() {
        "game".to_string()
    } else {
        slug
    }
}

/// Normalized title for exact-match comparisons: folded, alphanumerics
/// only (Unicode-aware, so CJK titles normalize to themselves instead
/// of the empty string).
pub fn normalize_game_name(name: &str) -> String {
    fold(name).chars().filter(|c| c.is_alphanumeric()).collect()
}

/// Validate and normalize CPU/RAM limits. CPU is `1%`..=`6400%`. RAM is a
/// number (decimals allowed, minimum 0.1 of the unit, so `0.5G` works)
/// plus a `K`/`M`/`G`/`T` suffix, capped at 1T total.
pub fn validate_limits(cpu: &str, mem: &str) -> Result<(String, String)> {
    let cpu = cpu.trim();
    let cpu_digits = cpu.strip_suffix('%').unwrap_or("");
    let cpu_val: u32 = if !cpu_digits.is_empty() && cpu_digits.bytes().all(|b| b.is_ascii_digit()) {
        cpu_digits.parse().unwrap_or(u32::MAX)
    } else {
        0
    };
    if cpu_val == 0 || cpu_val > 6400 {
        return Err(Error::msg("CPU limit must look like 400% (1% to 6400%)."));
    }

    let mem = mem.trim().to_ascii_uppercase();
    let (number, unit) = match mem.chars().last() {
        Some(u @ ('K' | 'M' | 'G' | 'T')) => (&mem[..mem.len() - 1], u),
        _ => return Err(Error::msg("RAM limit must look like 8G, 512M or 1.5G.")),
    };
    let (int_part, frac_part) = match number.split_once('.') {
        Some((i, f)) => (i, Some(f)),
        None => (number, None),
    };
    let digits_ok = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if !digits_ok(int_part)
        || frac_part
            .map(|f| !digits_ok(f) || f.len() > 6)
            .unwrap_or(false)
        || int_part.len() > 12
    {
        return Err(Error::msg("RAM limit must look like 8G, 512M or 1.5G."));
    }
    let value: f64 = number
        .parse()
        .map_err(|_| Error::msg("RAM limit must look like 8G, 512M or 1.5G."))?;
    let unit_bytes: f64 = match unit {
        'K' => 1024.0,
        'M' => 1024.0_f64.powi(2),
        'G' => 1024.0_f64.powi(3),
        _ => 1024.0_f64.powi(4),
    };
    if value < 0.1 || value * unit_bytes > 1024.0_f64.powi(4) {
        return Err(Error::msg(
            "RAM limit must be at least 0.1 of its unit and at most 1T.",
        ));
    }
    // Normalize: strip leading zeros and trailing fractional zeros.
    let int_norm = int_part.trim_start_matches('0');
    let int_norm = if int_norm.is_empty() { "0" } else { int_norm };
    let mem_norm = match frac_part {
        Some(frac) => {
            let frac = frac.trim_end_matches('0');
            if frac.is_empty() {
                format!("{int_norm}{unit}")
            } else {
                format!("{int_norm}.{frac}{unit}")
            }
        }
        None => format!("{int_norm}{unit}"),
    };
    Ok((format!("{cpu_val}%"), mem_norm))
}

/// Maximum the host can offer: every logical CPU, capped at the 6400%
/// validation ceiling. Respects CPU affinity/cgroup quotas where the
/// platform reports them.
pub fn host_max_cpu_limit() -> String {
    let cpus = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);
    format_cpu_limit(cpus)
}

fn format_cpu_limit(logical_cpus: usize) -> String {
    let percent = logical_cpus.saturating_mul(100).clamp(100, 6400);
    format!("{percent}%")
}

/// Maximum the host can offer: total usable physical RAM, floored to
/// 0.1 GiB and capped at the 1T validation ceiling.
pub fn host_max_mem_limit() -> String {
    match total_physical_memory() {
        Some(bytes) => format_ram_limit(bytes),
        None => "1T".to_string(),
    }
}

fn total_physical_memory() -> Option<u64> {
    #[cfg(unix)]
    unsafe {
        let pages = libc::sysconf(libc::_SC_PHYS_PAGES);
        let page_size = libc::sysconf(libc::_SC_PAGE_SIZE);
        if pages > 0 && page_size > 0 {
            return Some((pages as u64).saturating_mul(page_size as u64));
        }
    }
    None
}

fn format_ram_limit(bytes: u64) -> String {
    const MIB: u64 = 1024 * 1024;
    const GIB: u64 = 1024 * MIB;
    const MAX_GIB: u64 = 1024; // validation ceiling: 1T
    if bytes >= MAX_GIB * GIB {
        return "1T".to_string();
    }
    if bytes >= GIB {
        // Floor to 0.1 GiB so the limit never exceeds physical RAM.
        let tenths = bytes / (GIB / 10);
        let whole = tenths / 10;
        let frac = tenths % 10;
        if frac == 0 {
            return format!("{whole}G");
        }
        return format!("{whole}.{frac}G");
    }
    let mib = (bytes / MIB).max(1);
    format!("{mib}M")
}

// ---------------------------------------------------------------------------
// Model types
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bind {
    pub src: PathBuf,
    pub dst: String,
    pub writable: bool,
}

/// Typed executor contract for one install/play run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunRequest {
    pub profile: String,
    pub cpu: String,
    pub mem: String,
    pub pids: u32,
    pub net: bool,
    /// "off" | "lan" | "room". LAN is the default for new entries:
    /// the host network namespace is shared, so localhost and LAN
    /// broadcast game discovery work. "room" additionally requires
    /// the EasyTier room sidecar (see docs/multiplayer.md).
    pub network_mode: String,
    pub proton: bool,
    pub binds: Vec<Bind>,
    pub command: Vec<String>,
    /// Working directory inside the sandbox. Games are launched from
    /// their own folder, like Steam does; launching from /work breaks
    /// titles that load data relative to the current directory.
    pub cwd: Option<String>,
    /// Input devices assigned to this instance (e.g. /dev/input/js0
    /// or /dev/input/event12). Empty means the executor default
    /// (every joystick node). Non-empty binds exactly these nodes.
    pub input_devices: Vec<String>,
    /// True when `input_devices` is the exact assignment for this
    /// instance (possibly empty). False keeps the legacy executor
    /// default of exposing every joystick node.
    pub input_devices_explicit: bool,
    /// Per-game compatibility environment (renderer, GPU preference,
    /// frame-rate cap). The executor validates every key against the
    /// same exact allowlist as `--env`; request values win over
    /// executor-option values for the same key.
    pub extra_env: Vec<(String, String)>,
    /// Play-only window containment: "default", "virtual-desktop" or
    /// "contained" (gamescope). Installers always use "default".
    pub window_mode: String,
    pub window_resolution: String,
}

pub const NETWORK_OFF: &str = "off";
pub const NETWORK_LAN: &str = "lan";
pub const NETWORK_ROOM: &str = "room";

pub fn default_network_mode() -> String {
    NETWORK_LAN.to_string()
}

pub const GRAPHICS_AUTO: &str = "auto";
pub const GRAPHICS_DXVK: &str = "dxvk";
pub const GRAPHICS_WINED3D: &str = "wined3d";
pub const WINDOW_DEFAULT: &str = "default";
pub const WINDOW_VIRTUAL_DESKTOP: &str = "virtual-desktop";
pub const WINDOW_CONTAINED: &str = "contained";
pub const GPU_AUTO: &str = "auto";
pub const GPU_DISCRETE: &str = "discrete";
pub const GPU_INTEGRATED: &str = "integrated";
pub const DEFAULT_WINDOW_RESOLUTION: &str = "1280x720";

fn default_graphics_renderer() -> String {
    GRAPHICS_AUTO.to_string()
}
fn default_window_mode() -> String {
    WINDOW_DEFAULT.to_string()
}
fn default_window_resolution() -> String {
    DEFAULT_WINDOW_RESOLUTION.to_string()
}
fn default_gpu_preference() -> String {
    GPU_AUTO.to_string()
}
fn is_default_graphics_renderer(value: &str) -> bool {
    value == GRAPHICS_AUTO
}
fn is_default_window_mode(value: &str) -> bool {
    value == WINDOW_DEFAULT
}
fn is_default_window_resolution(value: &str) -> bool {
    value == DEFAULT_WINDOW_RESOLUTION
}
fn is_default_gpu_preference(value: &str) -> bool {
    value == GPU_AUTO
}
fn is_zero(value: &u32) -> bool {
    *value == 0
}

/// Validate and normalize a Wine virtual-desktop resolution. The
/// bounds keep a typo from creating an unusable desktop while still
/// covering old 640x480 titles and large modern displays.
pub fn validate_window_resolution(value: &str) -> Result<String> {
    let value = value.trim().to_ascii_lowercase();
    let Some((width, height)) = value.split_once('x') else {
        return Err(Error::msg("Window resolution must look like 1280x720."));
    };
    let parse = |part: &str| -> Option<u32> {
        if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
            None
        } else {
            part.parse().ok()
        }
    };
    let (Some(width), Some(height)) = (parse(width), parse(height)) else {
        return Err(Error::msg("Window resolution must look like 1280x720."));
    };
    if !(320..=7680).contains(&width) || !(200..=4320).contains(&height) {
        return Err(Error::msg(
            "Window resolution must be between 320x200 and 7680x4320.",
        ));
    }
    Ok(format!("{width}x{height}"))
}

/// Validate all per-game graphics compatibility fields and return
/// their normalized values. Unknown enum values are rejected here
/// rather than silently becoming a different renderer at launch.
pub fn validate_graphics_compatibility(
    renderer: &str,
    window_mode: &str,
    window_resolution: &str,
    gpu_preference: &str,
    frame_rate_limit: u32,
) -> Result<(String, String, String, String, u32)> {
    let renderer = renderer.trim().to_ascii_lowercase();
    if ![GRAPHICS_AUTO, GRAPHICS_DXVK, GRAPHICS_WINED3D].contains(&renderer.as_str()) {
        return Err(Error::msg(
            "Graphics renderer must be Auto, DXVK or WineD3D.",
        ));
    }
    let window_mode = window_mode.trim().to_ascii_lowercase();
    if ![WINDOW_DEFAULT, WINDOW_VIRTUAL_DESKTOP, WINDOW_CONTAINED].contains(&window_mode.as_str()) {
        return Err(Error::msg(
            "Window mode must be Default, Virtual desktop or Contained.",
        ));
    }
    let gpu_preference = gpu_preference.trim().to_ascii_lowercase();
    if ![GPU_AUTO, GPU_DISCRETE, GPU_INTEGRATED].contains(&gpu_preference.as_str()) {
        return Err(Error::msg(
            "GPU preference must be Auto, Discrete or Integrated.",
        ));
    }
    if frame_rate_limit > 1000 {
        return Err(Error::msg(
            "Frame-rate limit must be 0 (unlimited) or between 1 and 1000 FPS.",
        ));
    }
    Ok((
        renderer,
        window_mode,
        validate_window_resolution(window_resolution)?,
        gpu_preference,
        frame_rate_limit,
    ))
}

/// Environment for an entry's graphics compatibility choices.
/// `play=false` is used for installers/redistributables: renderer
/// and GPU choices still apply, but the DXVK frame cap is a game
/// presentation setting and stays out of setup runs.
pub fn graphics_compatibility_env(entry: &Entry, play: bool) -> Result<Vec<(String, String)>> {
    let (renderer, _, _, gpu, frame_rate_limit) = validate_graphics_compatibility(
        &entry.graphics_renderer,
        &entry.window_mode,
        &entry.window_resolution,
        &entry.gpu_preference,
        entry.frame_rate_limit,
    )?;
    let mut env = Vec::new();
    match renderer.as_str() {
        GRAPHICS_DXVK => {
            env.push(("PROTON_USE_WINED3D".into(), "0".into()));
            // Old Direct3D 8 titles are a common black-screen case;
            // DXVK's D3D8 frontend is opt-in in Proton.
            env.push(("PROTON_DXVK_D3D8".into(), "1".into()));
        }
        GRAPHICS_WINED3D => {
            // WineD3D/OpenGL bypasses DXVK/Vulkan entirely. This is
            // slower, but it is the standard fallback when a title
            // plays audio over a black DXVK surface.
            env.push(("PROTON_USE_WINED3D".into(), "1".into()));
        }
        _ => {}
    }
    let gpus = detect_gpus();
    env.extend(gpu_preference_env(&gpu, &gpus));
    if play && frame_rate_limit > 0 && renderer != GRAPHICS_WINED3D {
        env.push(("DXVK_FRAME_RATE".into(), frame_rate_limit.to_string()));
    }
    Ok(env)
}

/// Apply the conservative preset for old Direct3D titles that load
/// and then page-fault under a modern fullscreen DXVK surface:
/// DXVK in a 1024x768 contained gamescope window, capped at 30 FPS.
/// The game still sees a fullscreen display, but host focus loss or
/// minimizing the outer window does not deactivate its device. The
/// integrated GPU is selected only when one was actually detected;
/// forcing `non_NVIDIA_only` on a discrete-only desktop would make
/// Vulkan enumeration fail instead of helping.
pub fn apply_legacy_compatibility(entry: &mut Entry, has_integrated_gpu: bool) {
    entry.graphics_renderer = GRAPHICS_DXVK.to_string();
    entry.window_mode = WINDOW_CONTAINED.to_string();
    entry.window_resolution = "1024x768".to_string();
    entry.gpu_preference = if has_integrated_gpu {
        GPU_INTEGRATED.to_string()
    } else {
        GPU_AUTO.to_string()
    };
    entry.frame_rate_limit = 30;
}

/// Normalize a per-game Proton override. Empty means inherit the
/// global Settings choice / auto-discovery. A stored override must
/// be absolute so it never depends on the caller's working directory;
/// existence and Proton-build shape are validated by the executor at
/// launch, where a missing build is an explicit error.
pub fn validate_proton_dir(value: Option<&str>) -> Result<Option<String>> {
    let Some(value) = value.map(str::trim).filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    if !Path::new(value).is_absolute() {
        return Err(Error::msg("Proton build path must be absolute."));
    }
    Ok(Some(value.to_string()))
}

/// GPU-selection environment. `DRI_PRIME=1` is Mesa device
/// selection: on a proprietary-NVIDIA hybrid it points Mesa at the
/// NVIDIA render node, Mesa has no nvidia-drm driver, and GLX dies
/// with `failed to load driver: nvidia-drm` / zink swapchain
/// errors. NVIDIA discrete therefore uses PRIME offload + the
/// NVIDIA GLX vendor only; Mesa discrete (AMD) uses DRI_PRIME.
pub fn gpu_preference_env(gpu: &str, gpus: &[GpuInfo]) -> Vec<(String, String)> {
    let mut env = Vec::new();
    match gpu {
        GPU_DISCRETE => {
            let discrete_nvidia = gpus.iter().any(|g| g.discrete && g.is_nvidia());
            env.push(("__NV_PRIME_RENDER_OFFLOAD".into(), "1".into()));
            env.push(("__VK_LAYER_NV_optimus".into(), "NVIDIA_only".into()));
            if discrete_nvidia {
                env.push(("__GLX_VENDOR_LIBRARY_NAME".into(), "nvidia".into()));
            } else {
                env.push(("DRI_PRIME".into(), "1".into()));
            }
        }
        GPU_INTEGRATED => {
            env.push(("__NV_PRIME_RENDER_OFFLOAD".into(), "0".into()));
            env.push(("__VK_LAYER_NV_optimus".into(), "non_NVIDIA_only".into()));
            env.push(("DRI_PRIME".into(), "0".into()));
            env.push(("__GLX_VENDOR_LIBRARY_NAME".into(), "mesa".into()));
        }
        _ => {}
    }
    env
}

/// Resolve an entry's effective network mode. Legacy entries carry an
/// empty mode and fall back to the old `net` boolean, so upgrading
/// never silently shares the network for a game that was isolated.
pub fn effective_network_mode(entry: &Entry) -> &'static str {
    match entry.network_mode.as_str() {
        NETWORK_OFF => NETWORK_OFF,
        NETWORK_ROOM => NETWORK_ROOM,
        NETWORK_LAN => NETWORK_LAN,
        _ if entry.net => NETWORK_LAN,
        _ => NETWORK_OFF,
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Profile {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub icon: String,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

fn default_cpu() -> String {
    "400%".to_string()
}
fn default_mem() -> String {
    "8G".to_string()
}
fn default_instances() -> u32 {
    1
}

fn default_sandbox_profile() -> String {
    "default".to_string()
}
fn default_category() -> String {
    "Games".to_string()
}
fn default_kind() -> String {
    "game".to_string()
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub id: String,
    pub name: String,
    /// Isolated per-game profile directory name (not the grouping).
    pub profile: String,
    pub source_exe: String,
    /// `"game"` or `"setup"`.
    #[serde(default = "default_kind")]
    pub kind: String,
    #[serde(default)]
    pub installed_exe: Option<String>,
    #[serde(default = "default_cpu")]
    pub cpu: String,
    #[serde(default = "default_mem")]
    pub mem: String,
    #[serde(default)]
    pub net: bool,
    #[serde(default)]
    pub write_game_dir: bool,
    #[serde(default)]
    pub exe_snapshot: BTreeMap<String, [u64; 2]>,
    #[serde(default)]
    pub created: i64,
    #[serde(default)]
    pub last_run: Option<i64>,
    /// Grouping profile id this entry belongs to.
    #[serde(default = "default_sandbox_profile")]
    pub sandbox_profile: String,
    #[serde(default = "default_category")]
    pub category: String,
    #[serde(default)]
    pub play_seconds: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cover: Option<String>,
    /// Arguments appended to the game executable on Play.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub launch_args: Vec<String>,
    /// Arguments appended to the setup executable on Install.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub install_args: Vec<String>,
    /// "off" | "lan" | "room"; empty = legacy, derive from `net`.
    /// New entries default to LAN (see Settings).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub network_mode: String,
    /// How many instances of this game may run at once. Instance 1
    /// uses the entry profile; instance N uses `<profile>-N` with
    /// its own Wine prefix, sharing the installed game folder.
    #[serde(default = "default_instances")]
    pub instances: u32,
    /// Controller assigned to this game/instance, e.g.
    /// "/dev/input/js0" (Bluetooth/USB gamepad) or an evdev node.
    /// Keyboard and mouse follow window focus; see
    /// docs/multiplayer.md for the seat model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_device: Option<String>,
    /// Input assignment per instance, index 0 = instance 1. Tokens
    /// are detected `/dev/input/js<N>` / `event<N>` nodes plus the
    /// virtual seat/auto tokens from `input.rs`. A device belongs to
    /// at most one instance; see `normalize_multiplayer`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub instance_inputs: Vec<Vec<String>>,
    /// Screen layout preset "COLSxROWS" for the instances, or
    /// "auto" for the default grid for the instance count.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub instance_layout: String,
    /// Person each instance is ceded to remotely (empty = local).
    /// A remote slot takes input from that guest, never from a
    /// local device on the host.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub instance_remote: Vec<String>,
    /// Per-game Direct3D renderer: "auto" (Proton default, normally
    /// DXVK), "dxvk" (force DXVK incl. D3D8) or "wined3d" (OpenGL
    /// fallback for black-screen/audio-only DXVK failures).
    #[serde(
        default = "default_graphics_renderer",
        skip_serializing_if = "is_default_graphics_renderer"
    )]
    pub graphics_renderer: String,
    /// "default" lets the game choose fullscreen/windowed;
    /// "virtual-desktop" runs it inside a Wine desktop window.
    #[serde(
        default = "default_window_mode",
        skip_serializing_if = "is_default_window_mode"
    )]
    pub window_mode: String,
    #[serde(
        default = "default_window_resolution",
        skip_serializing_if = "is_default_window_resolution"
    )]
    pub window_resolution: String,
    /// Vulkan/OpenGL GPU selection on hybrid systems:
    /// "auto", "discrete" or "integrated".
    #[serde(
        default = "default_gpu_preference",
        skip_serializing_if = "is_default_gpu_preference"
    )]
    pub gpu_preference: String,
    /// DXVK frame-rate cap in FPS; 0 means unlimited.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub frame_rate_limit: u32,
    /// Per-game Proton build override (absolute path). `None`
    /// inherits the global Settings choice, then auto-discovery.
    /// Old titles often need an older/newer Proton than the rest of
    /// the library, so this is deliberately per game.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proton_dir: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Default for Entry {
    fn default() -> Entry {
        Entry {
            id: String::new(),
            name: String::new(),
            profile: String::new(),
            source_exe: String::new(),
            kind: default_kind(),
            installed_exe: None,
            cpu: default_cpu(),
            mem: default_mem(),
            net: false,
            write_game_dir: false,
            exe_snapshot: BTreeMap::new(),
            created: 0,
            last_run: None,
            sandbox_profile: default_sandbox_profile(),
            category: default_category(),
            play_seconds: 0,
            cover: None,
            launch_args: Vec::new(),
            install_args: Vec::new(),
            network_mode: String::new(),
            instances: 1,
            input_device: None,
            instance_inputs: Vec::new(),
            instance_layout: String::new(),
            instance_remote: Vec::new(),
            graphics_renderer: default_graphics_renderer(),
            window_mode: default_window_mode(),
            window_resolution: default_window_resolution(),
            gpu_preference: default_gpu_preference(),
            frame_rate_limit: 0,
            proton_dir: None,
            extra: Map::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Settings {
    #[serde(default)]
    pub net: bool,
    #[serde(default = "default_cpu")]
    pub cpu: String,
    #[serde(default = "default_mem")]
    pub mem: String,
    /// Opt-in for automatic Steam cover lookup (sends the game name out).
    #[serde(default)]
    pub steam_covers: bool,
    /// Opt-in automatic VaultPlay update check at startup.
    #[serde(default)]
    pub update_checks: bool,
    /// Explicit Proton build chosen in onboarding/Settings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proton_dir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen_version: Option<String>,
    #[serde(default)]
    pub proton_onboarding_dismissed: bool,
    /// Network mode for newly added games. LAN by default so local
    /// multiplayer and localhost servers work out of the box; the
    /// add flow shows it and Settings can switch it to "off".
    #[serde(default = "default_network_mode")]
    pub network_mode: String,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Default for Settings {
    fn default() -> Settings {
        Settings {
            net: false,
            cpu: default_cpu(),
            mem: default_mem(),
            steam_covers: false,
            update_checks: false,
            proton_dir: None,
            last_seen_version: None,
            proton_onboarding_dismissed: false,
            network_mode: default_network_mode(),
            extra: Map::new(),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct AddOptions {
    pub name: Option<String>,
    pub sandbox_profile: Option<String>,
    pub category: Option<String>,
    /// Set after the user confirmed a generic-parent exposure warning.
    pub confirmed_generic_parent: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    /// Path relative to the isolated profile directory.
    pub rel: String,
    pub size: u64,
    pub host_path: PathBuf,
}

/// Result of an executable snapshot scan. `truncated` is set when a
/// scan cap (file count / directory count) or an unreadable directory
/// made the scan incomplete, so callers never mistake a partial scan
/// for "nothing was installed".
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SnapshotReport {
    pub exes: BTreeMap<String, [u64; 2]>,
    pub truncated: bool,
}

/// Ranked detection candidates plus whether the underlying scan was
/// truncated/incomplete.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DetectionReport {
    pub candidates: Vec<Candidate>,
    pub truncated: bool,
}

/// Outcome of a Steam cover lookup through `Library`, distinguishing
/// "not allowed / not due yet" from a definitive no-match (which is
/// the only outcome that may start the retry cooldown).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SteamCoverOutcome {
    Found(Vec<u8>, String),
    NoMatch,
    /// Opt-in is off or the retry cooldown has not elapsed; no network
    /// request was made and no cooldown should be recorded.
    Skipped,
}

fn seed_profiles() -> Vec<Profile> {
    [
        ("default", "Default", "General purpose", "⬡"),
        ("gaming", "Gaming", "Games only", "▣"),
        ("work", "Work", "Development & Tools", "▤"),
        ("research", "Research", "AI / Experiments", "⚗"),
    ]
    .iter()
    .map(|(id, name, description, icon)| Profile {
        id: id.to_string(),
        name: name.to_string(),
        description: description.to_string(),
        icon: icon.to_string(),
        extra: Map::new(),
    })
    .collect()
}

fn default_profile() -> Profile {
    seed_profiles().into_iter().next().unwrap_or(Profile {
        id: "default".to_string(),
        name: "Default".to_string(),
        description: "General purpose".to_string(),
        icon: "⬡".to_string(),
        extra: Map::new(),
    })
}

/// Ids and profile directory names: a single safe path component.
fn valid_id(s: &str) -> bool {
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
fn stem_tokens(stem: &str) -> Vec<String> {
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

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

fn fingerprint(bytes: &[u8]) -> (u64, usize) {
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
fn ensure_dir_0700(path: &Path) -> Result<()> {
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
fn read_regular_capped(path: &Path, cap: u64) -> Result<Vec<u8>> {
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
fn is_pe_file(path: &Path, size: u64) -> bool {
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

fn sync_dir(path: &Path) -> Result<()> {
    std::fs::File::open(path)?.sync_all()?;
    Ok(())
}

/// Write `bytes` to `path` atomically: unique O_EXCL temp file in the same
/// directory, mode 0600, fsync, rename, directory fsync. The rename is
/// the commit point: once it succeeds the new content is on disk, so a
/// later directory-fsync failure is a durability warning, never an
/// error that would make callers believe the write did not happen
/// (and e.g. revert in-memory state that disk no longer matches).
fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    write_atomic_with_dir_sync(path, bytes, &sync_dir)
}

fn write_atomic_with_dir_sync(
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
struct FileLock {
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

fn acquire_lock(path: &Path) -> Result<FileLock> {
    acquire_lock_timeout(path, Duration::from_secs(2))
}

fn acquire_lock_timeout(path: &Path, timeout: Duration) -> Result<FileLock> {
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

pub struct Library {
    pub base: PathBuf,
    pub entries: Vec<Entry>,
    pub profiles: Vec<Profile>,
    pub active_profile: String,
    pub settings: Settings,
    /// Quarantine/repair notices for the UI to surface.
    pub notices: Vec<String>,
    root_extra: Map<String, Value>,
    /// Fingerprint of `library.json` as loaded / last saved by us.
    disk_fingerprint: Option<(u64, usize)>,
    /// Set when quarantined data could not be preserved at open time:
    /// saving would silently erase it, so `save` refuses until the
    /// user resolves it (fix permissions / move the file) and reopens.
    save_blocked: Option<String>,
}

impl Library {
    pub fn default_base() -> PathBuf {
        if let Ok(home) = std::env::var("SANDBOX_MANAGER_HOME") {
            if !home.trim().is_empty() {
                return PathBuf::from(home);
            }
        }
        let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
        PathBuf::from(home).join(".local/share/sandbox-manager")
    }

    fn file(&self) -> PathBuf {
        self.base.join("library.json")
    }

    fn fresh(base: PathBuf, seed: bool) -> Library {
        let profiles = if seed {
            seed_profiles()
        } else {
            vec![default_profile()]
        };
        Library {
            active_profile: profiles[0].id.clone(),
            base,
            entries: Vec::new(),
            profiles,
            settings: Settings::default(),
            notices: Vec::new(),
            root_extra: Map::new(),
            disk_fingerprint: None,
            save_blocked: None,
        }
    }

    /// Open the library at `base`. A missing file seeds the four default
    /// groupings. Schema v1 (no `schema_version`) migrates in memory and
    /// is written as v2 on the next save. Invalid entries/profiles are
    /// quarantined (preserved in a side file, reported in `notices`)
    /// instead of taking the whole library down; a totally corrupt file
    /// is renamed aside, never overwritten.
    pub fn open(base: PathBuf) -> Result<Library> {
        if base.exists() && !base.is_dir() {
            return Err(Error::msg(format!(
                "library base is not a directory: {}",
                base.display()
            )));
        }
        let file = base.join("library.json");
        if !file.exists() {
            return Ok(Library::fresh(base, true));
        }
        // Hold the library lock across read + quarantine so another
        // process cannot save (or rename) underneath us. If the lock
        // cannot be taken (read-only directory, or a live holder past
        // the timeout) we may still read a snapshot, but anything that
        // would need to preserve data on disk then blocks saving
        // instead of silently discarding it on the next save.
        let lock = if base.is_dir() {
            acquire_lock(&base.join(".library.lock")).ok()
        } else {
            None
        };
        let bytes = read_regular_capped(&file, LIBRARY_FILE_CAP)?;
        let parsed: std::result::Result<Value, _> = serde_json::from_slice(&bytes);
        let root = match parsed {
            Ok(Value::Object(map)) => map,
            _ => return Library::quarantine_corrupt(base, &file, &bytes, lock.is_some()),
        };
        let schema = match root.get("schema_version") {
            None => 1,
            Some(Value::Number(n)) => match n.as_u64() {
                Some(v) => v,
                None => return Library::quarantine_corrupt(base, &file, &bytes, lock.is_some()),
            },
            Some(_) => return Library::quarantine_corrupt(base, &file, &bytes, lock.is_some()),
        };
        if schema == 0 || schema > SCHEMA_VERSION {
            return Err(Error::msg(format!(
                "library.json uses unsupported schema version {schema} (supported: 1..={SCHEMA_VERSION}); not touching it"
            )));
        }
        let is_v2 = schema >= 2;
        let mut lib = Library::fresh(base, !is_v2);
        lib.disk_fingerprint = Some(fingerprint(&bytes));
        let mut quarantined: Vec<Value> = Vec::new();

        for (key, value) in &root {
            if !matches!(
                key.as_str(),
                "schema_version" | "entries" | "profiles" | "active_profile" | "settings"
            ) {
                lib.root_extra.insert(key.clone(), value.clone());
            }
        }

        // Profiles first: entries reference them.
        match root.get("profiles") {
            None => {}
            Some(Value::Array(items)) => {
                if items.is_empty() {
                    // v2: an emptied list stays empty except Default; the
                    // four seeds are not resurrected. v1 kept the seeds.
                    if is_v2 {
                        lib.profiles = vec![default_profile()];
                    }
                } else {
                    let mut profiles: Vec<Profile> = Vec::new();
                    for item in items {
                        let notices_before = lib.notices.len();
                        match parse_profile(item, &mut lib.notices) {
                            Ok(profile) => {
                                if profiles.iter().any(|p| p.id == profile.id) {
                                    lib.notices.push(format!(
                                        "Duplicate profile id '{}' was quarantined.",
                                        profile.id
                                    ));
                                    quarantined.push(item.clone());
                                } else {
                                    // Repaired fields: preserve the original.
                                    if lib.notices.len() > notices_before {
                                        quarantined.push(item.clone());
                                    }
                                    profiles.push(profile);
                                }
                            }
                            Err(reason) => {
                                lib.notices
                                    .push(format!("A grouping profile was quarantined: {reason}"));
                                quarantined.push(item.clone());
                            }
                        }
                    }
                    if profiles.is_empty() {
                        lib.notices.push(
                            "No valid grouping profiles remained; created Default.".to_string(),
                        );
                        profiles.push(default_profile());
                    }
                    lib.profiles = profiles;
                }
            }
            Some(other) => {
                lib.notices
                    .push("The profiles list was malformed and was reset.".to_string());
                quarantined.push(other.clone());
            }
        }

        match root.get("entries") {
            None => {}
            Some(Value::Array(items)) => {
                let mut seen_ids: HashSet<String> = HashSet::new();
                let mut seen_profiles: HashSet<String> = HashSet::new();
                for item in items {
                    let notices_before = lib.notices.len();
                    match parse_entry(item, &lib.profiles, !is_v2, &mut lib.notices) {
                        Ok(entry) => {
                            if !seen_ids.insert(entry.id.clone()) {
                                lib.notices.push(format!(
                                    "Duplicate entry id '{}' was quarantined.",
                                    entry.id
                                ));
                                quarantined.push(item.clone());
                            } else if !seen_profiles.insert(entry.profile.clone()) {
                                lib.notices.push(format!(
                                    "Entry '{}' shares isolated profile '{}' with another entry and was quarantined.",
                                    entry.id, entry.profile
                                ));
                                quarantined.push(item.clone());
                            } else {
                                if lib.notices.len() > notices_before {
                                    quarantined.push(item.clone());
                                }
                                lib.entries.push(entry);
                            }
                        }
                        Err(reason) => {
                            lib.notices
                                .push(format!("A library entry was quarantined: {reason}"));
                            quarantined.push(item.clone());
                        }
                    }
                }
            }
            Some(other) => {
                lib.notices
                    .push("The entries list was malformed and was reset.".to_string());
                quarantined.push(other.clone());
            }
        }

        match root.get("settings") {
            None => {}
            Some(Value::Object(map)) => {
                let notices_before = lib.notices.len();
                lib.settings = parse_settings(map, &mut lib.notices);
                if lib.notices.len() > notices_before {
                    // Repaired/reset settings: preserve the originals.
                    quarantined.push(Value::Object(map.clone()));
                }
            }
            Some(other) => {
                lib.notices
                    .push("Settings were malformed and were reset to defaults.".to_string());
                quarantined.push(other.clone());
            }
        }

        match root.get("active_profile") {
            Some(Value::String(id)) if lib.profiles.iter().any(|p| &p.id == id) => {
                lib.active_profile = id.clone();
            }
            Some(other) => {
                quarantined.push(other.clone());
                lib.active_profile = lib.profiles[0].id.clone();
                lib.notices.push(format!(
                    "The active profile was invalid; switched to '{}'.",
                    lib.profiles[0].name
                ));
            }
            None => {
                lib.active_profile = lib.profiles[0].id.clone();
            }
        }

        lib.migrate_generic_profiles(lock.is_some());
        if !quarantined.is_empty() {
            let payload = serde_json::json!({
                "quarantined_at": now_secs(),
                "items": quarantined,
            });
            // Recheck the fingerprint under the lock before writing the
            // quarantine side file: if the file changed since we read
            // it, our quarantine set no longer describes what is on
            // disk, so saving must not proceed from this snapshot.
            let unchanged = lock.is_some()
                && read_regular_capped(&file, LIBRARY_FILE_CAP)
                    .map(|now| fingerprint(&now) == fingerprint(&bytes))
                    .unwrap_or(false);
            if !unchanged {
                let reason = "library data needed quarantine but the library lock                               could not be held (or the file changed while opening);                               saving is blocked so nothing is silently discarded.                               Fix permissions / close other VaultPlay processes and reopen."
                    .to_string();
                lib.notices.push(format!("WARNING: {reason}"));
                lib.save_blocked = Some(reason);
            } else {
                match write_quarantine(&lib.base, &payload) {
                    Ok(path) => lib.notices.push(format!(
                        "Quarantined library data was preserved in {}.",
                        path.display()
                    )),
                    Err(e) => {
                        let reason = format!(
                            "could not preserve quarantined library data ({e});                              saving is blocked so the original entries/settings                              are not silently erased. Fix the library folder                              permissions and reopen."
                        );
                        lib.notices.push(format!("WARNING: {reason}"));
                        lib.save_blocked = Some(reason);
                    }
                }
            }
        }
        // `lock` drops here, after any quarantine write.
        drop(lock);
        Ok(lib)
    }

    /// Migrate an isolated profile literally named setup/install/
    /// installer (created by older builds) to a game-specific profile.
    /// The directory is renamed in place and installed_exe rewritten;
    /// on any failure the old profile is kept and a notice is shown.
    fn migrate_generic_profiles(&mut self, can_rename: bool) {
        let generic = ["setup", "install", "installer"];
        for index in 0..self.entries.len() {
            if !generic.contains(&self.entries[index].profile.as_str()) {
                continue;
            }
            let old_profile = self.entries[index].profile.clone();
            let name = self.entries[index].name.clone();
            if generic.contains(&fold(&name).as_str()) {
                continue;
            }
            let base_id = slugify(&name);
            let mut target = base_id.clone();
            let mut n = 2;
            while self
                .entries
                .iter()
                .enumerate()
                .any(|(i, e)| i != index && (e.profile == target || e.id == target))
                || self.base.join("profiles").join(&target).exists()
            {
                target = format!("{base_id}-{n}");
                n += 1;
            }
            let old_dir = self.base.join("profiles").join(&old_profile);
            let new_dir = self.base.join("profiles").join(&target);
            if old_dir.exists() {
                if !can_rename {
                    self.notices.push(format!(
                        "Entry '{}' still uses generic profile '{old_profile}'; reopen VaultPlay to migrate it to '{target}'.",
                        self.entries[index].id
                    ));
                    continue;
                }
                if let Err(e) = std::fs::rename(&old_dir, &new_dir) {
                    self.notices.push(format!(
                        "Could not migrate generic profile '{old_profile}' to '{target}': {e}"
                    ));
                    continue;
                }
            }
            if let Some(installed) = self.entries[index].installed_exe.clone() {
                if let Ok(rel) = Path::new(&installed).strip_prefix(&old_dir) {
                    self.entries[index].installed_exe =
                        Some(new_dir.join(rel).to_string_lossy().into_owned());
                }
            }
            self.entries[index].profile = target.clone();
            self.notices.push(format!(
                "Migrated '{name}' from generic profile '{old_profile}' to '{target}'."
            ));
        }
    }

    fn quarantine_corrupt(
        base: PathBuf,
        file: &Path,
        original_bytes: &[u8],
        have_lock: bool,
    ) -> Result<Library> {
        if !have_lock {
            // Renaming without the lock could move a file another
            // process just saved. Refuse to open rather than lose it.
            return Err(Error::msg(
                "library.json is corrupt and the library lock could not be taken                  (read-only folder or another VaultPlay process); not touching it",
            ));
        }
        // Fingerprint recheck immediately before the rename.
        let now = read_regular_capped(file, LIBRARY_FILE_CAP)?;
        if fingerprint(&now) != fingerprint(original_bytes) {
            return Err(Error::msg(
                "library.json changed while opening; reopen to retry",
            ));
        }
        let mut backup: Option<PathBuf> = None;
        for n in 0..100 {
            let name = if n == 0 {
                format!("library.json.corrupt-{}-{}", now_secs(), std::process::id())
            } else {
                format!(
                    "library.json.corrupt-{}-{}-{n}",
                    now_secs(),
                    std::process::id()
                )
            };
            let candidate = base.join(name);
            if !candidate.exists() {
                std::fs::rename(file, &candidate)?;
                backup = Some(candidate);
                break;
            }
        }
        let backup = match backup {
            Some(b) => b,
            None => {
                return Err(Error::msg(
                    "library.json is corrupt and no free quarantine name was found",
                ))
            }
        };
        let mut lib = Library::fresh(base, true);
        lib.notices.push(format!(
            "library.json was corrupt; it was preserved as {} and a fresh library was started.",
            backup.display()
        ));
        Ok(lib)
    }

    pub fn reload(&mut self) -> Result<()> {
        let fresh = Library::open(self.base.clone())?;
        *self = fresh;
        Ok(())
    }

    fn validate_state(&self) -> Result<()> {
        validate_limits(&self.settings.cpu, &self.settings.mem)?;
        for key in self.settings.extra.keys() {
            if SETTINGS_RESERVED_KEYS.contains(&key.as_str()) {
                return Err(Error::msg(format!(
                    "settings extra key '{key}' collides with a typed field"
                )));
            }
        }
        let mut profile_ids: HashSet<&str> = HashSet::new();
        for profile in &self.profiles {
            if !valid_id(&profile.id) || profile.name.trim().is_empty() {
                return Err(Error::msg(format!(
                    "invalid grouping profile '{}'",
                    profile.id
                )));
            }
            if !profile_ids.insert(profile.id.as_str()) {
                return Err(Error::msg(format!(
                    "duplicate grouping profile id '{}'",
                    profile.id
                )));
            }
            for key in profile.extra.keys() {
                if PROFILE_RESERVED_KEYS.contains(&key.as_str()) {
                    return Err(Error::msg(format!(
                        "profile '{}' extra key '{key}' collides with a typed field",
                        profile.id
                    )));
                }
            }
        }
        if self.profiles.is_empty() || !profile_ids.contains(self.active_profile.as_str()) {
            return Err(Error::msg("active profile does not exist"));
        }
        let mut ids: HashSet<&str> = HashSet::new();
        let mut dirs: HashSet<&str> = HashSet::new();
        for entry in &self.entries {
            if !valid_id(&entry.id) || !valid_id(&entry.profile) {
                return Err(Error::msg(format!(
                    "entry '{}' has an invalid id or profile name",
                    entry.id
                )));
            }
            if entry.name.trim().is_empty() || entry.source_exe.trim().is_empty() {
                return Err(Error::msg(format!(
                    "entry '{}' has an empty name or source",
                    entry.id
                )));
            }
            if entry.kind != "game" && entry.kind != "setup" {
                return Err(Error::msg(format!(
                    "entry '{}' has invalid kind '{}'",
                    entry.id, entry.kind
                )));
            }
            if !profile_ids.contains(entry.sandbox_profile.as_str()) {
                return Err(Error::msg(format!(
                    "entry '{}' references unknown grouping profile '{}'",
                    entry.id, entry.sandbox_profile
                )));
            }
            if !CATEGORIES.contains(&entry.category.as_str()) {
                return Err(Error::msg(format!(
                    "entry '{}' has invalid category '{}'",
                    entry.id, entry.category
                )));
            }
            validate_limits(&entry.cpu, &entry.mem)?;
            {
                let mut instances = entry.instances;
                let mut inputs = entry.instance_inputs.clone();
                let mut layout = entry.instance_layout.clone();
                let mut legacy = entry.input_device.clone();
                let clean =
                    normalize_multiplayer(&mut instances, &mut inputs, &mut layout, &mut legacy);
                if !clean
                    || instances != entry.instances
                    || inputs != entry.instance_inputs
                    || layout != entry.instance_layout
                    || legacy != entry.input_device
                {
                    return Err(Error::msg(format!(
                        "entry '{}' has invalid multiplayer input/layout settings",
                        entry.id
                    )));
                }
            }
            for key in entry.extra.keys() {
                if ENTRY_RESERVED_KEYS.contains(&key.as_str()) {
                    return Err(Error::msg(format!(
                        "entry '{}' extra key '{key}' collides with a typed field",
                        entry.id
                    )));
                }
            }
            if let Some(confirmed) = entry.extra.get(GENERIC_PARENT_CONFIRMED_KEY) {
                match confirmed.as_str() {
                    Some(path) if Path::new(path).is_absolute() => {}
                    _ => {
                        return Err(Error::msg(format!(
                            "entry '{}' has an invalid generic-parent confirmation",
                            entry.id
                        )))
                    }
                }
            }
            validate_source_path(&entry.source_exe).map_err(|reason| {
                Error::msg(format!("entry '{}' source_exe {reason}", entry.id))
            })?;
            if let Some(installed) = &entry.installed_exe {
                validate_source_path(installed).map_err(|reason| {
                    Error::msg(format!("entry '{}' installed_exe {reason}", entry.id))
                })?;
            }
            if let Some(cover) = &entry.cover {
                if cover.trim().is_empty() || !Path::new(cover).is_absolute() {
                    return Err(Error::msg(format!(
                        "entry '{}' cover must be an absolute path",
                        entry.id
                    )));
                }
            }
            for key in entry.exe_snapshot.keys() {
                if !valid_snapshot_key(key) {
                    return Err(Error::msg(format!(
                        "entry '{}' has an invalid exe_snapshot key '{key}'",
                        entry.id
                    )));
                }
            }
            if !ids.insert(entry.id.as_str()) || !dirs.insert(entry.profile.as_str()) {
                return Err(Error::msg(format!(
                    "duplicate entry id or profile '{}'",
                    entry.id
                )));
            }
        }
        Ok(())
    }

    /// Persist atomically under an exclusive lock. If the file changed on
    /// disk since load (another process saved), refuse to overwrite it:
    /// the caller must reload instead of silently losing the other write.
    pub fn save(&mut self) -> Result<()> {
        if let Some(reason) = &self.save_blocked {
            return Err(Error::msg(reason.clone()));
        }
        self.validate_state()?;
        ensure_dir_0700(&self.base)?;
        let _lock = acquire_lock(&self.base.join(".library.lock"))?;
        let file = self.file();
        let on_disk = match read_regular_capped(&file, LIBRARY_FILE_CAP) {
            Ok(bytes) => Some(fingerprint(&bytes)),
            Err(Error::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        };
        if on_disk != self.disk_fingerprint {
            return Err(Error::msg("library changed on disk; reload required"));
        }
        let mut root = self.root_extra.clone();
        root.insert(
            "schema_version".to_string(),
            Value::Number(SCHEMA_VERSION.into()),
        );
        root.insert("entries".to_string(), serde_json::to_value(&self.entries)?);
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
        // write_atomic treats the rename as the commit point, so an Ok
        // here means disk really holds `bytes` and the fingerprint
        // must advance with it.
        write_atomic(&file, &bytes)?;
        self.disk_fingerprint = Some(fingerprint(&bytes));
        Ok(())
    }

    /// Run a mutation and persist it; on any error the in-memory state is
    /// restored so memory and disk never diverge silently.
    fn transact<T>(&mut self, f: impl FnOnce(&mut Library) -> Result<T>) -> Result<T> {
        let entries = self.entries.clone();
        let profiles = self.profiles.clone();
        let active = self.active_profile.clone();
        let settings = self.settings.clone();
        match f(self).and_then(|value| self.save().map(|_| value)) {
            Ok(value) => Ok(value),
            Err(e) => {
                self.entries = entries;
                self.profiles = profiles;
                self.active_profile = active;
                self.settings = settings;
                Err(e)
            }
        }
    }

    pub fn get(&self, id: &str) -> Option<&Entry> {
        self.entries.iter().find(|e| e.id == id)
    }

    pub fn get_mut(&mut self, id: &str) -> Option<&mut Entry> {
        self.entries.iter_mut().find(|e| e.id == id)
    }

    pub fn profile(&self, id: &str) -> Option<&Profile> {
        self.profiles.iter().find(|p| p.id == id)
    }

    pub fn profile_dir(&self, entry: &Entry) -> PathBuf {
        self.base.join("profiles").join(&entry.profile)
    }

    pub fn covers_dir(&self) -> PathBuf {
        self.base.join("covers")
    }
}

fn write_quarantine(base: &Path, payload: &Value) -> Result<PathBuf> {
    ensure_dir_0700(base)?;
    let bytes = serde_json::to_vec_pretty(payload)?;
    for n in 0..100 {
        let name = if n == 0 {
            format!("library.json.quarantine-{}.json", now_secs())
        } else {
            format!(
                "library.json.quarantine-{}-{}-{n}.json",
                now_secs(),
                std::process::id()
            )
        };
        let path = base.join(name);
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
        {
            Ok(mut file) => {
                file.write_all(&bytes)?;
                file.sync_all()?;
                // The quarantine file exists and is fsynced; a
                // directory-sync failure is a durability warning, not
                // a reason to block saving.
                let _ = sync_dir(base);
                return Ok(path);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.into()),
        }
    }
    Err(Error::msg("no free quarantine file name"))
}

/// A stored source/installed path must be an absolute `.exe` path.
/// Existence is *not* required here: a deleted game must still load
/// and save (playability checks handle the missing file).
fn validate_source_path(path: &str) -> std::result::Result<(), String> {
    let p = Path::new(path);
    if path.trim().is_empty() || !p.is_absolute() {
        return Err(format!("'{path}' is not an absolute path"));
    }
    if !p
        .extension()
        .map(|e| e.to_string_lossy().eq_ignore_ascii_case("exe"))
        .unwrap_or(false)
    {
        return Err(format!("'{path}' is not a .exe path"));
    }
    Ok(())
}

/// Snapshot keys are profile-relative paths: no absolute paths, no
/// `..` / `.` components.
fn valid_snapshot_key(key: &str) -> bool {
    !key.is_empty()
        && !key.starts_with('/')
        && key
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..")
}

/// Strict per-profile parse. Identity problems quarantine the profile;
/// cosmetic fields with wrong types are repaired with a notice.
fn parse_profile(item: &Value, notices: &mut Vec<String>) -> std::result::Result<Profile, String> {
    let obj = item
        .as_object()
        .ok_or_else(|| "profile is not an object".to_string())?;
    let id = obj
        .get("id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "profile id is missing or not a string".to_string())?;
    if !valid_id(id) {
        return Err(format!("profile id '{id}' is invalid"));
    }
    let name = obj
        .get("name")
        .and_then(|v| v.as_str())
        .ok_or_else(|| format!("profile '{id}' name is missing or not a string"))?;
    if name.trim().is_empty() {
        return Err(format!("profile '{id}' has an empty name"));
    }
    let mut cleaned = obj.clone();
    for key in ["description", "icon"] {
        if let Some(value) = cleaned.get(key) {
            if !value.is_string() {
                notices.push(format!(
                    "Profile '{id}' had a non-string {key}; it was cleared."
                ));
                cleaned.insert(key.to_string(), Value::String(String::new()));
            }
        }
    }
    serde_json::from_value(Value::Object(cleaned))
        .map_err(|e| format!("profile '{id}' is malformed: {e}"))
}

/// Strict per-entry parse. Identity/kind/type problems quarantine the
/// entry; dangling grouping/category and invalid limit strings are
/// repaired to safe defaults with a notice.
fn parse_entry(
    item: &Value,
    profiles: &[Profile],
    is_v1: bool,
    notices: &mut Vec<String>,
) -> std::result::Result<Entry, String> {
    let obj = item
        .as_object()
        .ok_or_else(|| "entry is not an object".to_string())?;
    let get_str = |key: &str| obj.get(key).and_then(|v| v.as_str());
    let id = get_str("id").ok_or_else(|| "entry id is missing or not a string".to_string())?;
    if !valid_id(id) {
        return Err(format!("entry id '{id}' is invalid"));
    }
    let name =
        get_str("name").ok_or_else(|| format!("entry '{id}' name is missing or not a string"))?;
    if name.trim().is_empty() {
        return Err(format!("entry '{id}' has an empty name"));
    }
    let profile = get_str("profile")
        .ok_or_else(|| format!("entry '{id}' profile is missing or not a string"))?;
    if !valid_id(profile) {
        return Err(format!(
            "entry '{id}' profile '{profile}' is invalid (path traversal is rejected)"
        ));
    }
    let source = get_str("source_exe")
        .ok_or_else(|| format!("entry '{id}' source_exe is missing or not a string"))?;
    if source.trim().is_empty() {
        return Err(format!("entry '{id}' has an empty source_exe"));
    }
    if let Err(reason) = validate_source_path(source) {
        return Err(format!("entry '{id}' source_exe {reason}"));
    }
    let mut cleaned = obj.clone();
    match get_str("kind") {
        Some("game") | Some("setup") => {}
        // Schema v1 entries may predate `kind`: derive it from the
        // source stem instead of quarantining a legacy library.
        None if is_v1 && !obj.contains_key("kind") => {
            let stem = Path::new(source)
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            let kind = if is_setup_stem(&stem) {
                "setup"
            } else {
                "game"
            };
            cleaned.insert("kind".to_string(), Value::String(kind.to_string()));
        }
        other => return Err(format!("entry '{id}' has invalid kind {other:?}")),
    }
    // Older builds could persist a bare setup/installer stem as the
    // game name. The parent folder carries the identity; repair it so
    // cards and Playing/Installing labels name the game, not "setup".
    if matches!(fold(name).as_str(), "setup" | "install" | "installer") {
        if let Some(folder) = Path::new(source)
            .parent()
            .and_then(|parent| parent.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|n| !n.trim().is_empty())
        {
            notices.push(format!(
                "Entry '{id}' had generic name '{name}'; renamed to '{folder}' from its folder."
            ));
            cleaned.insert("name".to_string(), Value::String(folder));
        }
    }
    // Dangling grouping profile: repair instead of making the entry
    // invisible in every grouping.
    if let Some(value) = cleaned.get("sandbox_profile") {
        match value.as_str() {
            Some(pid) if profiles.iter().any(|p| p.id == pid) => {}
            Some(pid) => {
                let fallback = if profiles.iter().any(|p| p.id == "default") {
                    "default".to_string()
                } else {
                    profiles[0].id.clone()
                };
                notices.push(format!(
                    "Entry '{id}' referenced unknown grouping profile '{pid}'; moved to '{fallback}'."
                ));
                cleaned.insert("sandbox_profile".to_string(), Value::String(fallback));
            }
            None => return Err(format!("entry '{id}' sandbox_profile is not a string")),
        }
    }
    if let Some(value) = cleaned.get("category") {
        match value.as_str() {
            Some(cat) if CATEGORIES.contains(&cat) => {}
            Some(cat) => {
                notices.push(format!(
                    "Entry '{id}' had unknown category '{cat}'; moved to 'Games'."
                ));
                cleaned.insert("category".to_string(), Value::String("Games".to_string()));
            }
            None => return Err(format!("entry '{id}' category is not a string")),
        }
    }
    // Invalid limit strings repair to defaults; wrong types quarantine.
    if (obj.contains_key("cpu") && get_str("cpu").is_none())
        || (obj.contains_key("mem") && get_str("mem").is_none())
    {
        return Err(format!("entry '{id}' cpu/mem limits have wrong types"));
    }
    if obj.contains_key("cpu") || obj.contains_key("mem") {
        match validate_limits(
            get_str("cpu").unwrap_or("400%"),
            get_str("mem").unwrap_or("8G"),
        ) {
            Ok((cpu, mem)) => {
                cleaned.insert("cpu".to_string(), Value::String(cpu));
                cleaned.insert("mem".to_string(), Value::String(mem));
            }
            Err(_) => {
                notices.push(format!(
                    "Entry '{id}' had invalid CPU/RAM limits; reset to 400% / 8G."
                ));
                cleaned.insert("cpu".to_string(), Value::String(default_cpu()));
                cleaned.insert("mem".to_string(), Value::String(default_mem()));
            }
        }
    }
    for key in ["installed_exe", "cover"] {
        if let Some(Value::String(s)) = cleaned.get(key) {
            if s.trim().is_empty() {
                cleaned.insert(key.to_string(), Value::Null);
            }
        }
    }
    // An installed path that is not an absolute .exe can never be
    // valid inside the profile; clear it (original preserved via the
    // repair notice) instead of quarantining the whole entry.
    if let Some(Value::String(installed)) = cleaned.get("installed_exe").cloned() {
        if validate_source_path(&installed).is_err() {
            notices.push(format!(
                "Entry '{id}' had an invalid installed_exe '{installed}'; it was cleared."
            ));
            cleaned.insert("installed_exe".to_string(), Value::Null);
        }
    }
    if let Some(Value::String(cover)) = cleaned.get("cover").cloned() {
        if !Path::new(&cover).is_absolute() {
            notices.push(format!(
                "Entry '{id}' had a non-absolute cover path; it was cleared."
            ));
            cleaned.insert("cover".to_string(), Value::Null);
        }
    }
    if let Some(Value::Object(snapshot)) = cleaned.get("exe_snapshot").cloned() {
        let bad: Vec<String> = snapshot
            .keys()
            .filter(|k| !valid_snapshot_key(k))
            .cloned()
            .collect();
        if !bad.is_empty() {
            notices.push(format!(
                "Entry '{id}' had {} invalid exe_snapshot key(s); they were dropped.",
                bad.len()
            ));
            let mut snapshot = snapshot;
            for key in bad {
                snapshot.remove(&key);
            }
            cleaned.insert("exe_snapshot".to_string(), Value::Object(snapshot));
        }
    }
    for key in ["launch_args", "install_args"] {
        if let Some(value) = cleaned.get(key).cloned() {
            let parsed: std::result::Result<Vec<String>, _> = serde_json::from_value(value);
            match parsed {
                Ok(args) => match validate_command_args(&args) {
                    Ok(args) => {
                        cleaned.insert(key.to_string(), serde_json::json!(args));
                    }
                    Err(_) => {
                        notices.push(format!(
                            "Entry '{id}' had invalid {key}; they were cleared."
                        ));
                        cleaned.insert(key.to_string(), Value::Array(Vec::new()));
                    }
                },
                Err(_) => {
                    notices.push(format!(
                        "Entry '{id}' had malformed {key}; they were cleared."
                    ));
                    cleaned.insert(key.to_string(), Value::Array(Vec::new()));
                }
            }
        }
    }
    // Multiplayer assignment is a preference too: migrate the
    // legacy single controller, resize to the instance count, drop
    // duplicate/invalid tokens and repair the layout instead of
    // quarantining the game.
    {
        let mut instances = cleaned
            .get("instances")
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(1);
        let mut inputs: Vec<Vec<String>> = cleaned
            .get("instance_inputs")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default();
        let mut layout = get_str("instance_layout").unwrap_or_default().to_string();
        let mut legacy = get_str("input_device").map(str::to_string);
        let types_ok = cleaned.get("instances").map(Value::is_u64).unwrap_or(true)
            && cleaned
                .get("instance_inputs")
                .map(|v| serde_json::from_value::<Vec<Vec<String>>>(v.clone()).is_ok())
                .unwrap_or(true)
            && cleaned
                .get("instance_layout")
                .map(Value::is_string)
                .unwrap_or(true)
            && cleaned
                .get("input_device")
                .map(|v| v.is_string() || v.is_null())
                .unwrap_or(true);
        let clean = normalize_multiplayer(&mut instances, &mut inputs, &mut layout, &mut legacy);
        if !clean || !types_ok {
            notices.push(format!(
                "Entry '{id}' had invalid multiplayer input/layout settings; they were repaired."
            ));
        }
        cleaned.insert("instances".into(), serde_json::json!(instances));
        cleaned.insert("instance_inputs".into(), serde_json::json!(inputs));
        cleaned.insert("instance_layout".into(), Value::String(layout));
        cleaned.insert(
            "input_device".into(),
            legacy.map(Value::String).unwrap_or(Value::Null),
        );
    }
    // Graphics compatibility is a preference, not identity: repair
    // malformed values to Auto/Default instead of quarantining a
    // playable game because one compatibility field was hand-edited.
    {
        let renderer = get_str("graphics_renderer").unwrap_or(GRAPHICS_AUTO);
        let window_mode = get_str("window_mode").unwrap_or(WINDOW_DEFAULT);
        let resolution = get_str("window_resolution").unwrap_or(DEFAULT_WINDOW_RESOLUTION);
        let gpu = get_str("gpu_preference").unwrap_or(GPU_AUTO);
        let frame_rate = cleaned
            .get("frame_rate_limit")
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(0);
        let types_ok = [
            "graphics_renderer",
            "window_mode",
            "window_resolution",
            "gpu_preference",
        ]
        .iter()
        .all(|key| cleaned.get(*key).map(Value::is_string).unwrap_or(true))
            && cleaned
                .get("frame_rate_limit")
                .map(|v| v.as_u64().is_some())
                .unwrap_or(true);
        match validate_graphics_compatibility(renderer, window_mode, resolution, gpu, frame_rate) {
            Ok((renderer, window_mode, resolution, gpu, frame_rate)) if types_ok => {
                cleaned.insert("graphics_renderer".into(), Value::String(renderer));
                cleaned.insert("window_mode".into(), Value::String(window_mode));
                cleaned.insert("window_resolution".into(), Value::String(resolution));
                cleaned.insert("gpu_preference".into(), Value::String(gpu));
                cleaned.insert("frame_rate_limit".into(), serde_json::json!(frame_rate));
            }
            _ => {
                notices.push(format!(
                    "Entry '{id}' had invalid graphics compatibility settings; reset to Auto/Default."
                ));
                cleaned.insert(
                    "graphics_renderer".into(),
                    Value::String(default_graphics_renderer()),
                );
                cleaned.insert("window_mode".into(), Value::String(default_window_mode()));
                cleaned.insert(
                    "window_resolution".into(),
                    Value::String(default_window_resolution()),
                );
                cleaned.insert(
                    "gpu_preference".into(),
                    Value::String(default_gpu_preference()),
                );
                cleaned.insert("frame_rate_limit".into(), serde_json::json!(0));
            }
        }
    }
    {
        let raw = cleaned.get("proton_dir").cloned();
        let parsed = match raw.as_ref() {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(value)) => validate_proton_dir(Some(value)),
            Some(_) => Err(Error::msg("wrong type")),
        };
        match parsed {
            Ok(value) => {
                cleaned.insert(
                    "proton_dir".into(),
                    value.map(Value::String).unwrap_or(Value::Null),
                );
            }
            Err(_) => {
                notices.push(format!(
                    "Entry '{id}' had an invalid Proton build override; reset to the global choice."
                ));
                cleaned.insert("proton_dir".into(), Value::Null);
            }
        }
    }
    if let Some(confirmed) = cleaned.get(GENERIC_PARENT_CONFIRMED_KEY).cloned() {
        let ok = confirmed
            .as_str()
            .map(|path| Path::new(path).is_absolute())
            .unwrap_or(false);
        if !ok {
            notices.push(format!(
                "Entry '{id}' had an invalid generic-parent confirmation; it was cleared."
            ));
            cleaned.remove(GENERIC_PARENT_CONFIRMED_KEY);
        }
    }
    serde_json::from_value(Value::Object(cleaned))
        .map_err(|e| format!("entry '{id}' is malformed: {e}"))
}

/// Field-wise settings parse: a wrong-typed field falls back to its
/// default with a notice (the string "false" never becomes `true`).
fn parse_settings(map: &Map<String, Value>, notices: &mut Vec<String>) -> Settings {
    let mut settings = Settings::default();
    for (key, value) in map {
        match key.as_str() {
            "net" => match value.as_bool() {
                Some(v) => settings.net = v,
                None => notices.push("Setting 'net' had a wrong type; reset to off.".to_string()),
            },
            "steam_covers" => match value.as_bool() {
                Some(v) => settings.steam_covers = v,
                None => notices
                    .push("Setting 'steam_covers' had a wrong type; reset to off.".to_string()),
            },
            "update_checks" => match value.as_bool() {
                Some(v) => settings.update_checks = v,
                None => notices
                    .push("Setting 'update_checks' had a wrong type; reset to off.".to_string()),
            },
            "proton_dir" | "last_seen_version" => {
                let parsed = match value {
                    Value::Null => Some(None),
                    Value::String(v) if !v.trim().is_empty() => Some(Some(v.clone())),
                    _ => None,
                };
                match parsed {
                    Some(v) if key == "proton_dir" => settings.proton_dir = v,
                    Some(v) => settings.last_seen_version = v,
                    None => {
                        notices.push(format!("Setting '{key}' had a wrong type; it was cleared."))
                    }
                }
            }
            "proton_onboarding_dismissed" => match value.as_bool() {
                Some(v) => settings.proton_onboarding_dismissed = v,
                None => notices.push(
                    "Setting 'proton_onboarding_dismissed' had a wrong type; reset to off."
                        .to_string(),
                ),
            },
            "cpu" | "mem" => {}
            _ => {
                settings.extra.insert(key.clone(), value.clone());
            }
        }
    }
    let cpu = map.get("cpu").and_then(|v| v.as_str());
    let mem = map.get("mem").and_then(|v| v.as_str());
    if map.contains_key("cpu") || map.contains_key("mem") {
        match (cpu, mem) {
            (Some(cpu), Some(mem)) => match validate_limits(cpu, mem) {
                Ok((cpu, mem)) => {
                    settings.cpu = cpu;
                    settings.mem = mem;
                }
                Err(_) => notices
                    .push("Default CPU/RAM limits were invalid; reset to 400% / 8G.".to_string()),
            },
            _ => {
                if let Some(cpu) = cpu {
                    match validate_limits(cpu, &settings.mem) {
                        Ok((cpu, _)) => settings.cpu = cpu,
                        Err(_) => notices
                            .push("Default CPU limit was invalid; reset to 400%.".to_string()),
                    }
                } else if map.contains_key("cpu") {
                    notices.push("Setting 'cpu' had a wrong type; reset to 400%.".to_string());
                }
                if let Some(mem) = mem {
                    if let Ok((_, mem)) = validate_limits(&settings.cpu, mem) {
                        settings.mem = mem;
                    } else {
                        notices.push("Default RAM limit was invalid; reset to 8G.".to_string());
                    }
                } else if map.contains_key("mem") {
                    notices.push("Setting 'mem' had a wrong type; reset to 8G.".to_string());
                }
            }
        }
    }
    settings
}

/// Expand a leading `$HOME/` (as written in `user-dirs.dirs` and some
/// XDG env values) to the real home path.
fn expand_home_prefix(value: &str, home: Option<&str>) -> Option<PathBuf> {
    let value = value.trim();
    if value.is_empty() {
        return None;
    }
    if let Some(rest) = value.strip_prefix("$HOME/") {
        return home.map(|h| PathBuf::from(h).join(rest));
    }
    if value == "$HOME" {
        return home.map(PathBuf::from);
    }
    Some(PathBuf::from(value))
}

// ---------------------------------------------------------------------------
// Grouping profiles, add/remove
// ---------------------------------------------------------------------------

impl Library {
    fn check_profile_name(&self, name: &str, exclude_id: Option<&str>) -> Result<String> {
        let name = name.trim();
        if name.is_empty() {
            return Err(Error::msg("profile name is empty"));
        }
        if !name.chars().any(|c| c.is_alphanumeric()) {
            return Err(Error::msg(
                "profile name needs at least one letter or digit",
            ));
        }
        let folded = fold(name);
        if self
            .profiles
            .iter()
            .any(|p| Some(p.id.as_str()) != exclude_id && fold(&p.name) == folded)
        {
            return Err(Error::msg(format!(
                "a profile named '{name}' already exists"
            )));
        }
        Ok(name.to_string())
    }

    pub fn add_profile(&mut self, name: &str, description: &str) -> Result<Profile> {
        let name = self.check_profile_name(name, None)?;
        let description = if description.trim().is_empty() {
            "Custom profile".to_string()
        } else {
            description.trim().to_string()
        };
        let base_id = slugify(&name);
        let mut id = base_id.clone();
        let mut n = 2;
        while self.profile(&id).is_some() {
            id = format!("{base_id}-{n}");
            n += 1;
        }
        let profile = Profile {
            id,
            name,
            description,
            icon: "⬡".to_string(),
            extra: Map::new(),
        };
        let created = profile.clone();
        self.transact(|lib| {
            lib.active_profile = profile.id.clone();
            lib.profiles.push(profile);
            Ok(())
        })?;
        Ok(created)
    }

    pub fn update_profile(&mut self, id: &str, name: &str, description: &str) -> Result<()> {
        if self.profile(id).is_none() {
            return Err(Error::msg(format!("unknown profile '{id}'")));
        }
        let name = self.check_profile_name(name, Some(id))?;
        let description = description.trim().to_string();
        let id = id.to_string();
        self.transact(|lib| {
            if let Some(profile) = lib.profiles.iter_mut().find(|p| p.id == id) {
                profile.name = name;
                profile.description = description;
            }
            Ok(())
        })
    }

    /// Delete a grouping. Its entries move to another grouping (Default
    /// when present, else the first remaining); the last grouping cannot
    /// be deleted.
    pub fn delete_profile(&mut self, id: &str) -> Result<()> {
        if self.profile(id).is_none() {
            return Err(Error::msg(format!("unknown profile '{id}'")));
        }
        if self.profiles.len() <= 1 {
            return Err(Error::msg("cannot delete the last profile"));
        }
        let id = id.to_string();
        self.transact(|lib| {
            lib.profiles.retain(|p| p.id != id);
            let target = if lib.profiles.iter().any(|p| p.id == "default") {
                "default".to_string()
            } else {
                lib.profiles[0].id.clone()
            };
            for entry in &mut lib.entries {
                if entry.sandbox_profile == id {
                    entry.sandbox_profile = target.clone();
                }
            }
            if lib.active_profile == id {
                lib.active_profile = target;
            }
            Ok(())
        })
    }

    pub fn set_active_profile(&mut self, id: &str) -> Result<()> {
        if self.profile(id).is_none() {
            return Err(Error::msg(format!("unknown profile '{id}'")));
        }
        let id = id.to_string();
        self.transact(|lib| {
            lib.active_profile = id;
            Ok(())
        })
    }

    pub fn set_settings(&mut self, settings: Settings) -> Result<()> {
        let (cpu, mem) = validate_limits(&settings.cpu, &settings.mem)?;
        self.transact(|lib| {
            lib.settings = settings;
            lib.settings.cpu = cpu;
            lib.settings.mem = mem;
            Ok(())
        })
    }

    /// Mutate one entry transactionally. `id` and `profile` are identity
    /// and must not change; invalid results are rejected and reverted.
    pub fn update_entry(&mut self, id: &str, f: impl FnOnce(&mut Entry)) -> Result<()> {
        let entry = self
            .get(id)
            .ok_or_else(|| Error::msg(format!("unknown entry '{id}'")))?;
        let (orig_id, orig_profile, orig_source) = (
            entry.id.clone(),
            entry.profile.clone(),
            entry.source_exe.clone(),
        );
        let id = id.to_string();
        self.transact(|lib| {
            let entry = lib
                .entries
                .iter_mut()
                .find(|e| e.id == id)
                .ok_or_else(|| Error::msg(format!("unknown entry '{id}'")))?;
            f(entry);
            if entry.id != orig_id || entry.profile != orig_profile {
                return Err(Error::msg("entry id and profile cannot be changed"));
            }
            if entry.source_exe != orig_source {
                // A confirmation was for the old folder only; the new
                // source folder must be re-confirmed at request time.
                entry.extra.remove(GENERIC_PARENT_CONFIRMED_KEY);
            }
            let (cpu, mem) = validate_limits(&entry.cpu, &entry.mem)?;
            entry.cpu = cpu;
            entry.mem = mem;
            let (renderer, window_mode, resolution, gpu, frame_rate) =
                validate_graphics_compatibility(
                    &entry.graphics_renderer,
                    &entry.window_mode,
                    &entry.window_resolution,
                    &entry.gpu_preference,
                    entry.frame_rate_limit,
                )?;
            entry.graphics_renderer = renderer;
            entry.window_mode = window_mode;
            entry.window_resolution = resolution;
            entry.gpu_preference = gpu;
            entry.frame_rate_limit = frame_rate;
            entry.proton_dir = validate_proton_dir(entry.proton_dir.as_deref())?;
            if entry.instances == 0 || entry.instances > MAX_INSTANCES {
                return Err(Error::msg(format!(
                    "instances must be between 1 and {MAX_INSTANCES}"
                )));
            }
            normalize_multiplayer(
                &mut entry.instances,
                &mut entry.instance_inputs,
                &mut entry.instance_layout,
                &mut entry.input_device,
            );
            Ok(())
        })
    }

    /// Canonical generic folders that must never be bind-mounted,
    /// even with user confirmation: the filesystem root and `$HOME`
    /// itself (resolved through symlinks on both sides).
    fn hard_blocked_parent(parent: &Path) -> bool {
        if parent == Path::new("/") {
            return true;
        }
        if let Ok(home) = std::env::var("HOME") {
            if !home.trim().is_empty() {
                let home = PathBuf::from(home);
                if parent == home {
                    return true;
                }
                if let Ok(home_real) = home.canonicalize() {
                    if parent == home_real {
                        return true;
                    }
                }
            }
        }
        false
    }

    /// Well-known generic user folders (XDG user dirs): env overrides,
    /// `~/.config/user-dirs.dirs`, and the conventional names under
    /// `$HOME`. Returned canonicalized where they exist.
    fn generic_user_dirs() -> &'static [PathBuf] {
        // Cached: the guard runs on every playable()/request check and
        // must not re-read user-dirs.dirs each time.
        static CACHE: OnceLock<Vec<PathBuf>> = OnceLock::new();
        CACHE.get_or_init(Library::load_generic_user_dirs)
    }

    fn load_generic_user_dirs() -> Vec<PathBuf> {
        let mut dirs: Vec<PathBuf> = Vec::new();
        let home = std::env::var("HOME").ok().filter(|h| !h.trim().is_empty());
        for var in [
            "XDG_DOWNLOAD_DIR",
            "XDG_DESKTOP_DIR",
            "XDG_DOCUMENTS_DIR",
            "XDG_PICTURES_DIR",
            "XDG_MUSIC_DIR",
            "XDG_VIDEOS_DIR",
            "XDG_PUBLICSHARE_DIR",
            "XDG_TEMPLATES_DIR",
        ] {
            if let Ok(value) = std::env::var(var) {
                if let Some(path) = expand_home_prefix(&value, home.as_deref()) {
                    dirs.push(path);
                }
            }
        }
        if let Some(home) = &home {
            let config_home = std::env::var("XDG_CONFIG_HOME")
                .ok()
                .filter(|v| !v.trim().is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(home).join(".config"));
            if let Ok(text) = std::fs::read_to_string(config_home.join("user-dirs.dirs")) {
                for line in text.lines() {
                    let line = line.trim();
                    if line.starts_with('#') {
                        continue;
                    }
                    if let Some((key, value)) = line.split_once('=') {
                        if key.trim().starts_with("XDG_") && key.trim().ends_with("_DIR") {
                            let value = value.trim().trim_matches('"');
                            if let Some(path) = expand_home_prefix(value, Some(home)) {
                                dirs.push(path);
                            }
                        }
                    }
                }
            }
            for name in [
                "Downloads",
                "Desktop",
                "Documents",
                "Pictures",
                "Music",
                "Videos",
                "Public",
                "Templates",
            ] {
                dirs.push(PathBuf::from(home).join(name));
            }
        }
        dirs.iter()
            .map(|d| d.canonicalize().unwrap_or_else(|_| d.clone()))
            .collect()
    }

    /// Classify a canonical parent folder: `Some(true)` = hard-blocked
    /// (root / `$HOME`, confirmation cannot override), `Some(false)` =
    /// generic but confirmable, `None` = a folder of its own.
    fn generic_parent_kind(parent: &Path) -> Option<bool> {
        if Library::hard_blocked_parent(parent) {
            return Some(true);
        }
        let depth = parent
            .components()
            .filter(|c| matches!(c, Component::Normal(_)))
            .count();
        if depth <= 2 || Library::generic_user_dirs().iter().any(|d| d == parent) {
            return Some(false);
        }
        // A folder literally named like an XDG user dir is generic
        // wherever it sits (legacy entries may point at a Downloads
        // folder on another mount, outside $HOME).
        if let Some(base) = parent.file_name() {
            let base = fold(&base.to_string_lossy());
            if matches!(
                base.as_str(),
                "downloads"
                    | "desktop"
                    | "documents"
                    | "pictures"
                    | "music"
                    | "videos"
                    | "public"
                    | "templates"
            ) {
                return Some(false);
            }
        }
        None
    }

    /// Warning when adding/running `exe` would bind-mount a generic
    /// folder (home, Downloads, Desktop, Documents, Pictures, ...,
    /// filesystem root, or a shallow path), exposing every sibling
    /// file to the sandbox. Root and `$HOME` are hard-blocked: the
    /// warning says so and `add`/run requests refuse them even when
    /// the user confirmed.
    pub fn generic_parent_warning(exe: &Path) -> Option<String> {
        let parent = exe.parent()?;
        let parent = parent
            .canonicalize()
            .unwrap_or_else(|_| parent.to_path_buf());
        match Library::generic_parent_kind(&parent) {
            Some(true) => Some(format!(
                "The folder {} can never be exposed to the sandbox: it is the filesystem root or your home folder itself. Put the executable in its own folder first.",
                parent.display()
            )),
            Some(false) => Some(format!(
                "The folder {} will be exposed to the sandbox. It looks like a generic folder, so every file in it becomes visible to the game. Put the executable in its own folder, or confirm to continue.",
                parent.display()
            )),
            None => None,
        }
    }

    /// Enforce the generic-parent guard for a bind of `parent`
    /// (canonical). `entry` carries the persisted per-folder
    /// confirmation from add time; a legacy entry without one, or a
    /// source that moved to a different generic folder, is refused
    /// with the warning text so the UI can ask and re-add/confirm.
    fn check_bind_parent(entry: &Entry, parent: &Path) -> Result<()> {
        match Library::generic_parent_kind(parent) {
            Some(true) => Err(Error::msg(format!(
                "refusing to expose {} to the sandbox: the filesystem root and your home folder can never be bind-mounted. Move the executable into its own folder.",
                parent.display()
            ))),
            Some(false) => {
                let confirmed = entry
                    .extra
                    .get(GENERIC_PARENT_CONFIRMED_KEY)
                    .and_then(|v| v.as_str())
                    .map(Path::new)
                    .map(|p| p.canonicalize().unwrap_or_else(|_| p.to_path_buf()));
                if confirmed.as_deref() == Some(parent) {
                    Ok(())
                } else {
                    Err(Error::msg(
                        Library::generic_parent_warning(&parent.join("game.exe"))
                            .unwrap_or_else(|| {
                                format!(
                                    "The folder {} will be exposed to the sandbox; confirmation required.",
                                    parent.display()
                                )
                            }),
                    ))
                }
            }
            None => Ok(()),
        }
    }

    /// Record the user's generic-parent confirmation for an existing
    /// entry (e.g. a legacy entry whose source sits in Downloads),
    /// after the UI showed `generic_parent_warning`. Root/`$HOME`
    /// still cannot be confirmed.
    pub fn confirm_generic_parent(&mut self, id: &str) -> Result<()> {
        let entry = self
            .get(id)
            .cloned()
            .ok_or_else(|| Error::msg(format!("unknown entry '{id}'")))?;
        let parent = Path::new(&entry.source_exe)
            .parent()
            .ok_or_else(|| Error::msg("source executable has no parent folder"))?
            .canonicalize()
            .map_err(|_| Error::msg("source folder no longer exists"))?;
        if Library::hard_blocked_parent(&parent) {
            return Err(Error::msg(format!(
                "refusing to expose {} to the sandbox: the filesystem root and your home folder can never be bind-mounted.",
                parent.display()
            )));
        }
        let parent = parent.to_string_lossy().into_owned();
        let id = id.to_string();
        self.transact(|lib| {
            if let Some(entry) = lib.entries.iter_mut().find(|e| e.id == id) {
                entry.extra.insert(
                    GENERIC_PARENT_CONFIRMED_KEY.to_string(),
                    Value::String(parent),
                );
            }
            Ok(())
        })
    }

    pub fn add(&mut self, exe: &Path, opts: AddOptions) -> Result<Entry> {
        let canonical = exe
            .canonicalize()
            .map_err(|_| Error::msg(format!("file does not exist: {}", exe.display())))?;
        if !canonical.is_file() {
            return Err(Error::msg(format!("not a file: {}", canonical.display())));
        }
        let has_exe_ext = |p: &Path| {
            p.extension()
                .map(|e| e.to_string_lossy().eq_ignore_ascii_case("exe"))
                .unwrap_or(false)
        };
        if !has_exe_ext(exe) && !has_exe_ext(&canonical) {
            return Err(Error::msg(format!(
                "expected a .exe file: {}",
                canonical.display()
            )));
        }
        if !has_mz_magic(&canonical) {
            return Err(Error::msg(format!(
                "not a Windows executable (missing MZ header): {}",
                canonical.display()
            )));
        }
        for entry in &self.entries {
            let existing = Path::new(&entry.source_exe)
                .canonicalize()
                .unwrap_or_else(|_| PathBuf::from(&entry.source_exe));
            if existing == canonical {
                return Err(Error::msg(format!(
                    "already in the library: {}",
                    entry.name
                )));
            }
        }
        let canonical_parent = canonical
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| PathBuf::from("/"));
        // Root / $HOME are hard-blocked: confirmation cannot override.
        if Library::hard_blocked_parent(&canonical_parent) {
            return Err(Error::msg(
                Library::generic_parent_warning(&canonical).unwrap_or_else(|| {
                    "refusing to expose the filesystem root or your home folder".to_string()
                }),
            ));
        }
        let generic_parent = Library::generic_parent_kind(&canonical_parent).is_some();
        if generic_parent && !opts.confirmed_generic_parent {
            if let Some(warning) = Library::generic_parent_warning(&canonical) {
                return Err(Error::msg(warning));
            }
        }
        let stem = canonical
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let generic_stem = matches!(fold(&stem).as_str(), "setup" | "install" | "installer");
        let name = match opts.name.as_deref().map(str::trim) {
            Some(name) if !name.is_empty() => name.to_string(),
            _ if generic_stem || stem.trim().is_empty() => {
                let folder = canonical
                    .parent()
                    .and_then(|p| p.file_name())
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                if folder.trim().is_empty() {
                    return Err(Error::msg(
                        "cannot derive a game name: the setup is at the filesystem root; give it an explicit name",
                    ));
                }
                folder
            }
            _ => stem.clone(),
        };
        if name.trim().is_empty() {
            return Err(Error::msg("game name is empty"));
        }
        let sandbox_profile = match &opts.sandbox_profile {
            Some(id) => {
                if self.profile(id).is_none() {
                    return Err(Error::msg(format!("unknown profile '{id}'")));
                }
                id.clone()
            }
            None => self.active_profile.clone(),
        };
        let category = match &opts.category {
            Some(cat) => {
                if !CATEGORIES.contains(&cat.as_str()) {
                    return Err(Error::msg(format!("unknown category '{cat}'")));
                }
                cat.clone()
            }
            None => "Games".to_string(),
        };
        let (cpu, mem) = validate_limits(&self.settings.cpu, &self.settings.mem)?;
        // The id doubles as the isolated profile directory name: never
        // reuse one that already exists on disk, or the new entry would
        // inherit a stale prefix.
        let mut taken: HashSet<String> = self
            .entries
            .iter()
            .flat_map(|e| [e.id.clone(), e.profile.clone()])
            .collect();
        if let Ok(dirs) = std::fs::read_dir(self.base.join("profiles")) {
            for dir in dirs.flatten() {
                taken.insert(dir.file_name().to_string_lossy().into_owned());
            }
        }
        // Orphaned cover/retry files from a removed entry must not be
        // inherited by a re-added game that lands on the same id.
        if let Ok(files) = std::fs::read_dir(self.covers_dir()) {
            for file in files.flatten() {
                let name = file.file_name().to_string_lossy().into_owned();
                for suffix in [
                    ".jpg",
                    ".jpeg",
                    ".png",
                    ".webp",
                    ".ico",
                    "-steam.jpg",
                    "-icon.png",
                    "-icon.ico",
                    ".retry",
                ] {
                    if let Some(owner) = name.strip_suffix(suffix) {
                        taken.insert(owner.to_string());
                    }
                }
            }
        }
        let base_id = slugify(&name);
        let mut id = base_id.clone();
        let mut n = 2;
        while taken.contains(&id) {
            id = format!("{base_id}-{n}");
            n += 1;
        }
        let entry = Entry {
            id: id.clone(),
            name,
            profile: id,
            source_exe: canonical.to_string_lossy().into_owned(),
            kind: if is_setup_stem(&stem) {
                "setup".to_string()
            } else {
                "game".to_string()
            },
            installed_exe: None,
            cpu,
            mem,
            net: self.settings.network_mode != NETWORK_OFF,
            write_game_dir: false,
            exe_snapshot: BTreeMap::new(),
            created: now_secs(),
            last_run: None,
            sandbox_profile,
            category,
            play_seconds: 0,
            cover: None,
            launch_args: Vec::new(),
            install_args: Vec::new(),
            network_mode: self.settings.network_mode.clone(),
            instances: 1,
            input_device: None,
            instance_inputs: vec![vec![
                INPUT_AUTO_CONTROLLERS.to_string(),
                INPUT_SEAT.to_string(),
            ]],
            instance_layout: "auto".to_string(),
            instance_remote: Vec::new(),
            graphics_renderer: default_graphics_renderer(),
            window_mode: default_window_mode(),
            window_resolution: default_window_resolution(),
            gpu_preference: default_gpu_preference(),
            frame_rate_limit: 0,
            proton_dir: None,
            extra: {
                let mut extra = Map::new();
                if generic_parent && opts.confirmed_generic_parent {
                    // Persist the confirmation for exactly this folder;
                    // run requests revalidate against it.
                    extra.insert(
                        GENERIC_PARENT_CONFIRMED_KEY.to_string(),
                        Value::String(canonical_parent.to_string_lossy().into_owned()),
                    );
                }
                extra
            },
        };
        let created = entry.clone();
        self.transact(|lib| {
            lib.entries.push(entry);
            Ok(())
        })?;
        Ok(created)
    }

    /// Remove an entry and exactly its own cached covers
    /// (`covers/<id>.<ext>`, `<id>-steam.jpg`, `<id>.retry`, plus a manual
    /// cover inside `covers/`). Never a prefix glob: removing `game`
    /// must not touch `game-2` or `gameboy`. Deleting the isolated
    /// profile directory is the executor's job and happens before this.
    pub fn remove(&mut self, id: &str) -> Result<Entry> {
        let entry = self
            .get(id)
            .cloned()
            .ok_or_else(|| Error::msg(format!("unknown entry '{id}'")))?;
        let id_owned = id.to_string();
        self.transact(|lib| {
            lib.entries.retain(|e| e.id != id_owned);
            Ok(())
        })?;
        let covers = self.covers_dir();
        let mut victims: Vec<PathBuf> = ["jpg", "jpeg", "png", "webp", "ico"]
            .iter()
            .map(|ext| covers.join(format!("{id}.{ext}")))
            .collect();
        victims.push(covers.join(format!("{id}-steam.jpg")));
        victims.push(covers.join(format!("{id}-icon.ico")));
        victims.push(covers.join(format!("{id}-icon.png")));
        victims.push(covers.join(format!("{id}.retry")));
        if let Some(picked) = &entry.cover {
            let picked = PathBuf::from(picked);
            if let (Ok(picked_real), Ok(covers_real)) =
                (picked.canonicalize(), covers.canonicalize())
            {
                // A manual cover shared with another entry must survive
                // removing this one.
                let shared = self.entries.iter().any(|other| {
                    other
                        .cover
                        .as_deref()
                        .map(Path::new)
                        .and_then(|p| p.canonicalize().ok())
                        .map(|p| p == picked_real)
                        .unwrap_or(false)
                });
                if picked_real.starts_with(&covers_real) && !shared {
                    victims.push(picked_real);
                }
            }
        }
        for victim in victims {
            match std::fs::remove_file(&victim) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                // The entry is already removed and saved; surface the
                // cleanup failure instead of swallowing it silently.
                Err(e) => self.notices.push(format!(
                    "Could not delete cached cover {}: {e}",
                    victim.display()
                )),
            }
        }
        Ok(entry)
    }
}

// ---------------------------------------------------------------------------
// Detection, status, run requests
// ---------------------------------------------------------------------------

impl Library {
    /// Map of profile-relative `.exe` path -> `[size, mtime_nanos]`
    /// under the prefix `drive_c` and the profile `work` dir.
    /// Compatibility wrapper: prefer [`Library::snapshot_exes_report`],
    /// which signals when the scan was truncated. (Snapshots written
    /// by older versions stored mtime in seconds; detection compares
    /// those leniently.)
    pub fn snapshot_exes(&self, entry: &Entry) -> BTreeMap<String, [u64; 2]> {
        self.snapshot_exes_report(entry).exes
    }

    /// Snapshot scan with truncation signalling. Symlinks are not
    /// followed, Wine's own `windows/system32` / `syswow64` / `winsxs`
    /// trees are pruned whole (their tools must never be promoted to
    /// "the game" when the snapshot predates prefix creation), and
    /// only non-empty files with a real PE signature are recorded.
    pub fn snapshot_exes_report(&self, entry: &Entry) -> SnapshotReport {
        let prof = self.profile_dir(entry);
        let roots = [
            prof.join("home/proton-compat/pfx/drive_c"),
            prof.join("work"),
        ];
        let mut report = SnapshotReport::default();
        let mut stack: Vec<PathBuf> = roots.into_iter().collect();
        let mut visited_dirs = 0usize;
        while let Some(dir) = stack.pop() {
            if report.exes.len() >= SNAPSHOT_CAP || visited_dirs > SNAPSHOT_DIR_CAP {
                report.truncated = true;
                break;
            }
            visited_dirs += 1;
            let read = match std::fs::read_dir(&dir) {
                Ok(read) => read,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(_) => {
                    report.truncated = true;
                    continue;
                }
            };
            for item in read {
                if report.exes.len() >= SNAPSHOT_CAP {
                    report.truncated = true;
                    break;
                }
                let item = match item {
                    Ok(item) => item,
                    Err(_) => {
                        report.truncated = true;
                        continue;
                    }
                };
                let file_type = match item.file_type() {
                    Ok(t) => t,
                    Err(_) => continue,
                };
                if file_type.is_symlink() {
                    continue;
                }
                let path = item.path();
                if file_type.is_dir() {
                    if is_wine_system_dir(&prof, &path) {
                        continue;
                    }
                    stack.push(path);
                } else if file_type.is_file()
                    && path
                        .extension()
                        .map(|e| e.to_string_lossy().eq_ignore_ascii_case("exe"))
                        .unwrap_or(false)
                {
                    let meta = match item.metadata() {
                        Ok(m) => m,
                        Err(_) => continue,
                    };
                    if meta.len() == 0 || !is_pe_file(&path, meta.len()) {
                        continue;
                    }
                    // Nanosecond mtime: a same-size swap within the
                    // same second must still register as changed.
                    let mtime_nanos = meta
                        .modified()
                        .ok()
                        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                        .map(|d| d.as_nanos().min(u64::MAX as u128) as u64)
                        .unwrap_or(0);
                    if let Ok(rel) = path.strip_prefix(&prof) {
                        let rel = rel
                            .components()
                            .filter_map(|c| match c {
                                Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
                                _ => None,
                            })
                            .collect::<Vec<_>>()
                            .join("/");
                        report.exes.insert(rel, [meta.len(), mtime_nanos]);
                    }
                }
            }
        }
        report
    }

    /// Ranked game-executable candidates created/changed since the
    /// entry's snapshot. Compatibility wrapper: prefer
    /// [`Library::detect_installed_report`], which signals truncation.
    pub fn detect_installed(&self, entry: &Entry) -> Vec<Candidate> {
        self.detect_installed_report(entry).candidates
    }

    /// Ranked candidates with scan-truncation signalling. Helpers,
    /// launchers, updaters/patchers, redistributables, crash handlers
    /// and Wine's own tools are excluded by exact stem/token (plus
    /// known prefixes), so `Patchwork.exe` survives and
    /// `UE4PrereqSetup_x64.exe` never becomes a game.
    pub fn detect_installed_report(&self, entry: &Entry) -> DetectionReport {
        const EXCLUDED_TOKENS: &[&str] = &[
            "setup",
            "install",
            "installer",
            "launcher",
            "update",
            "updater",
            "patch",
            "patcher",
            "redist",
            "redistributable",
            "prereq",
            "prerequisite",
            "prerequisites",
            "vcredist",
            "dxsetup",
            "dxwebsetup",
            "directx",
            "dotnetfx",
            "dotnet",
            "windowsdesktop",
            "aspnetcore",
            "xnafx",
            "oalinst",
            "physx",
            "crashhandler",
            "unitycrashhandler",
            "crashpad",
            "crashreportclient",
            "bugreport",
            "wineboot",
            "winecfg",
            "regedit",
            "notepad",
            "explorer",
            "iexplore",
            "helper",
            "easyanticheat",
            "battleye",
        ];
        const EXCLUDED_PREFIXES: &[&str] = &[
            "unins",
            "vcredist",
            "dotnetfx",
            "ue4prereq",
            "ue5prereq",
            "unitycrashhandler",
            "crashhandler",
            "crashpad",
        ];
        const EXCLUDED_FOLDERS: &[&str] = &[
            "redist",
            "prerequisites",
            "prereq",
            "_commonredist",
            "commonredist",
        ];
        let name_tokens: Vec<String> = stem_tokens(&entry.name)
            .into_iter()
            .filter(|t| t.len() > 2)
            .collect();
        let snapshot = self.snapshot_exes_report(entry);
        let mut scored: Vec<((u8, u8, u64), Candidate)> = Vec::new();
        for (rel, meta) in snapshot.exes {
            if snapshot_entry_unchanged(entry.exe_snapshot.get(&rel), &meta) {
                continue;
            }
            let rel_path = Path::new(&rel);
            let stem = rel_path
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            let tokens = stem_tokens(&stem);
            if tokens.iter().any(|t| {
                EXCLUDED_TOKENS.contains(&t.as_str())
                    || EXCLUDED_PREFIXES.iter().any(|p| t.starts_with(p))
            }) {
                continue;
            }
            let folder_excluded = rel_path
                .parent()
                .map(|parent| {
                    parent.components().any(|c| match c {
                        Component::Normal(s) => {
                            EXCLUDED_FOLDERS.contains(&fold(&s.to_string_lossy()).as_str())
                        }
                        _ => false,
                    })
                })
                .unwrap_or(false);
            if folder_excluded {
                continue;
            }
            // Name-token match against stem tokens or folder tokens.
            let mut path_tokens = tokens.clone();
            for component in rel_path.components() {
                if let Component::Normal(s) = component {
                    path_tokens.extend(stem_tokens(&s.to_string_lossy()));
                }
            }
            let name_match = name_tokens
                .iter()
                .any(|t| path_tokens.iter().any(|p| p == t));
            let program_files = rel_path.components().any(|c| match c {
                Component::Normal(s) => {
                    let f = fold(&s.to_string_lossy());
                    f == "program files" || f == "program files (x86)"
                }
                _ => false,
            });
            let score = (name_match as u8, program_files as u8, meta[0]);
            scored.push((
                score,
                Candidate {
                    host_path: self.profile_dir(entry).join(&rel),
                    rel,
                    size: meta[0],
                },
            ));
        }
        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.rel.cmp(&b.1.rel)));
        DetectionReport {
            candidates: scored.into_iter().map(|(_, c)| c).collect(),
            truncated: snapshot.truncated,
        }
    }

    pub fn update_snapshot(&mut self, id: &str) -> Result<()> {
        let entry = self
            .get(id)
            .cloned()
            .ok_or_else(|| Error::msg(format!("unknown entry '{id}'")))?;
        let snapshot = self.snapshot_exes(&entry);
        let id = id.to_string();
        self.transact(|lib| {
            if let Some(entry) = lib.entries.iter_mut().find(|e| e.id == id) {
                entry.exe_snapshot = snapshot;
            }
            Ok(())
        })
    }

    /// Set or clear the installed executable. A set path must be a real
    /// (non-symlink) `.exe` file inside the entry's isolated profile.
    pub fn set_installed_exe(&mut self, id: &str, path: Option<PathBuf>) -> Result<()> {
        self.set_installed_exe_with_name(id, path, None)
    }

    /// Set the installed executable and, atomically with it, a display
    /// name derived from that executable. Entry id/profile identity is
    /// unchanged, so the isolated profile directory never moves.
    pub fn set_installed_exe_with_name(
        &mut self,
        id: &str,
        path: Option<PathBuf>,
        display_name: Option<&str>,
    ) -> Result<()> {
        let display_name = match display_name {
            Some(name) => {
                let name = name.trim();
                if name.is_empty() || name.chars().any(|c| c.is_control()) {
                    return Err(Error::msg("game name is empty or invalid"));
                }
                Some(name.to_string())
            }
            None => None,
        };
        let entry = self
            .get(id)
            .cloned()
            .ok_or_else(|| Error::msg(format!("unknown entry '{id}'")))?;
        let value = match path {
            None => None,
            Some(path) => {
                let meta = std::fs::symlink_metadata(&path)
                    .map_err(|_| Error::msg(format!("file does not exist: {}", path.display())))?;
                if meta.file_type().is_symlink() || !meta.is_file() {
                    return Err(Error::msg(format!(
                        "installed executable must be a real file, not a symlink: {}",
                        path.display()
                    )));
                }
                if !path
                    .extension()
                    .map(|e| e.to_string_lossy().eq_ignore_ascii_case("exe"))
                    .unwrap_or(false)
                {
                    return Err(Error::msg(format!(
                        "expected a .exe file: {}",
                        path.display()
                    )));
                }
                if meta.len() == 0 || !has_mz_magic(&path) {
                    return Err(Error::msg(format!(
                        "not a Windows executable (empty or missing MZ header): {}",
                        path.display()
                    )));
                }
                let canonical = path.canonicalize()?;
                let prof = self
                    .profile_dir(&entry)
                    .canonicalize()
                    .map_err(|_| Error::msg("isolated profile directory does not exist yet"))?;
                let rel = canonical
                    .strip_prefix(&prof)
                    .map_err(|_| Error::msg(format!("path outside profile: {}", path.display())))?;
                // Must live under home/ or work/ so host_to_sandbox can
                // map it; a file at the profile root is not playable.
                match rel.components().next() {
                    Some(Component::Normal(first))
                        if (first.to_str() == Some("home") || first.to_str() == Some("work"))
                            && rel.components().count() > 1 => {}
                    _ => {
                        return Err(Error::msg(format!(
                        "installed executable must be inside the profile home/ or work/ folder: {}",
                        path.display()
                    )))
                    }
                }
                Some(canonical.to_string_lossy().into_owned())
            }
        };
        let id = id.to_string();
        self.transact(|lib| {
            if let Some(entry) = lib.entries.iter_mut().find(|e| e.id == id) {
                entry.installed_exe = value;
                if let Some(name) = display_name {
                    entry.name = name;
                }
            }
            Ok(())
        })
    }

    /// The single canonical installed-executable check, used by
    /// status, playable and play: a real (non-symlink), non-empty
    /// `.exe` with an MZ header, canonically contained under the
    /// entry profile's `home/` or `work/` (so it is mappable into the
    /// sandbox). Returns the canonical host path.
    pub fn valid_installed(&self, entry: &Entry) -> Option<PathBuf> {
        let installed = entry.installed_exe.as_deref()?;
        let path = Path::new(installed);
        if validate_source_path(installed).is_err() {
            return None;
        }
        let meta = std::fs::symlink_metadata(path).ok()?;
        if meta.file_type().is_symlink() || !meta.is_file() || meta.len() == 0 {
            return None;
        }
        if !has_mz_magic(path) {
            return None;
        }
        let canonical = path.canonicalize().ok()?;
        let prof = self.profile_dir(entry).canonicalize().ok()?;
        let rel = canonical.strip_prefix(&prof).ok()?;
        match rel.components().next() {
            Some(Component::Normal(first))
                if (first.to_str() == Some("home") || first.to_str() == Some("work"))
                    && rel.components().count() > 1 =>
            {
                Some(canonical)
            }
            _ => None,
        }
    }

    /// True when the direct source executable exists as a real,
    /// non-empty `.exe` file (symlink to a real exe is followed, as
    /// at add time; the canonical folder is what gets bound).
    fn source_alive(entry: &Entry) -> bool {
        let source = Path::new(&entry.source_exe);
        validate_source_path(&entry.source_exe).is_ok()
            && std::fs::metadata(source)
                .map(|m| m.is_file() && m.len() > 0)
                .unwrap_or(false)
    }

    pub fn status(&self, entry: &Entry) -> &'static str {
        if self.valid_installed(entry).is_some() {
            "Installed"
        } else if entry.kind == "setup" {
            "Setup pending"
        } else if Library::source_alive(entry) {
            "Ready"
        } else {
            "Missing"
        }
    }

    /// A setup without a valid installed executable is never playable;
    /// there is no fallback to running the setup as the game. A direct
    /// game whose source is gone (or whose folder may not be bound:
    /// root/$HOME, or an unconfirmed generic folder) is not playable
    /// either, matching what `play_request` would do.
    pub fn playable(&self, entry: &Entry) -> bool {
        if self.valid_installed(entry).is_some() {
            return true;
        }
        if entry.kind != "game" || !Library::source_alive(entry) {
            return false;
        }
        let parent = match Path::new(&entry.source_exe)
            .parent()
            .and_then(|p| p.canonicalize().ok())
        {
            Some(parent) => parent,
            None => return false,
        };
        Library::check_bind_parent(entry, &parent).is_ok()
    }

    /// Executor input surface for one instance. A single instance
    /// is in-game split-screen and is never limited to one input:
    /// every controller stays available, plus any assigned
    /// keyboard/mouse evdev node. With multiple instances the auto
    /// token keeps the every-controller default and any other
    /// assignment is exact, so an instance never sees another
    /// player's pad.
    fn assigned_input_devices(entry: &Entry, instance: u32) -> (Vec<String>, bool) {
        let assigned = entry
            .instance_inputs
            .get(instance.saturating_sub(1) as usize)
            .cloned()
            .unwrap_or_default();
        if entry.instances <= 1 {
            return (
                assigned
                    .into_iter()
                    .filter(|t| is_physical_input_token(t))
                    .collect(),
                false,
            );
        }
        if assigned.iter().any(|t| t == INPUT_AUTO_CONTROLLERS) {
            return (Vec::new(), false);
        }
        (
            assigned
                .into_iter()
                .filter(|t| is_physical_input_token(t))
                .collect(),
            true,
        )
    }

    fn base_request(&self, entry: &Entry) -> Result<RunRequest> {
        if !valid_id(&entry.profile) {
            return Err(Error::msg(format!(
                "entry '{}' has an invalid profile name",
                entry.id
            )));
        }
        let (cpu, mem) = validate_limits(&entry.cpu, &entry.mem)?;
        let mode = effective_network_mode(entry);
        Ok(RunRequest {
            profile: entry.profile.clone(),
            cpu,
            mem,
            pids: DEFAULT_PIDS,
            net: mode != NETWORK_OFF,
            network_mode: mode.to_string(),
            proton: true,
            binds: Vec::new(),
            command: Vec::new(),
            cwd: None,
            input_devices: Self::assigned_input_devices(entry, 1).0,
            input_devices_explicit: Self::assigned_input_devices(entry, 1).1,
            extra_env: Vec::new(),
            window_mode: WINDOW_DEFAULT.to_string(),
            window_resolution: DEFAULT_WINDOW_RESOLUTION.to_string(),
        })
    }

    fn source_bind_request(&self, entry: &Entry, writable: bool) -> Result<RunRequest> {
        validate_source_path(&entry.source_exe)
            .map_err(|reason| Error::msg(format!("entry '{}' source_exe {reason}", entry.id)))?;
        // Hard-block root/$HOME on the lexical parent too, so the
        // refusal is clear even when the file itself is gone.
        if let Some(parent) = Path::new(&entry.source_exe).parent() {
            if Library::hard_blocked_parent(parent) {
                return Err(Error::msg(format!(
                    "refusing to expose {} to the sandbox: the filesystem root and your home folder can never be bind-mounted. Move the executable into its own folder.",
                    parent.display()
                )));
            }
        }
        // Canonicalize so a symlinked source binds (and is checked
        // against) its real folder, never the symlink's folder.
        let source = Path::new(&entry.source_exe).canonicalize().map_err(|_| {
            Error::msg(format!(
                "source executable no longer exists: {}",
                entry.source_exe
            ))
        })?;
        if !source.is_file() || !has_mz_magic(&source) {
            return Err(Error::msg(format!(
                "source is not a Windows executable (missing MZ header): {}",
                entry.source_exe
            )));
        }
        let parent = source
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .ok_or_else(|| Error::msg("source executable has no parent folder"))?;
        // Revalidate the generic-parent guard at request time: legacy
        // entries and moved/changed sources get no free pass, and
        // root/$HOME are refused even if somehow confirmed.
        Library::check_bind_parent(entry, parent)?;
        let file_name = source
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .ok_or_else(|| Error::msg("source executable has no file name"))?;
        let mut request = self.base_request(entry)?;
        request.binds.push(Bind {
            src: parent.to_path_buf(),
            dst: GAME_BIND_DST.to_string(),
            writable,
        });
        request.command = vec![format!("{GAME_BIND_DST}/{file_name}")];
        request.cwd = Some(GAME_BIND_DST.to_string());
        Ok(request)
    }

    fn apply_play_compatibility(entry: &Entry, request: &mut RunRequest) -> Result<()> {
        request.extra_env = graphics_compatibility_env(entry, true)?;
        let (_, window_mode, resolution, _, _) = validate_graphics_compatibility(
            &entry.graphics_renderer,
            &entry.window_mode,
            &entry.window_resolution,
            &entry.gpu_preference,
            entry.frame_rate_limit,
        )?;
        request.window_mode = window_mode.clone();
        request.window_resolution = resolution.clone();
        if window_mode == WINDOW_VIRTUAL_DESKTOP {
            // Wine's virtual desktop contains old fullscreen titles
            // in a real window instead of letting them seize/change
            // the host display mode. Pass the game as a Windows path:
            // some titles spawn helpers or inspect argv[0] and fail
            // when explorer hands them a Unix /work path, even though
            // the same path works in the direct game window.
            let mut command = vec![
                "explorer".to_string(),
                format!("/desktop=VaultPlay,{resolution}"),
            ];
            let mut game_command = std::mem::take(&mut request.command);
            if let Some(program) = game_command.first_mut() {
                if let Some(rest) = program.strip_prefix('/') {
                    *program = format!("Z:\\{}", rest.replace('/', "\\"));
                }
            }
            command.append(&mut game_command);
            request.command = command;
        }
        Ok(())
    }

    /// Run the setup with its folder bind-mounted read-only.
    pub fn install_request(&self, entry: &Entry) -> Result<RunRequest> {
        let mut request = self.source_bind_request(entry, false)?;
        // Installers run isolated even when the game defaults to LAN:
        // setup does not need localhost or broadcast discovery.
        request.net = false;
        request.network_mode = NETWORK_OFF.to_string();
        // Installers get no controller/keyboard evdev surface.
        request.input_devices = Vec::new();
        request.input_devices_explicit = true;
        request.extra_env = graphics_compatibility_env(entry, false)?;
        request
            .command
            .extend(validate_command_args(&entry.install_args)?);
        Ok(request)
    }

    /// Play: installed executable from inside the profile (no bind), or a
    /// direct game with its folder bound read-only/read-write. A pending
    /// setup is an error, never a fallback.
    pub fn play_request(&self, entry: &Entry) -> Result<RunRequest> {
        if let Some(installed) = self.valid_installed(entry) {
            let mut request = self.base_request(entry)?;
            // Bind the installed game root at Proton's expected game
            // drive. The profile home is already mounted, but Proton
            // validates STEAM_COMPAT_INSTALL_PATH=/work/steamapps/
            // common/game; without this bind it points at an empty
            // directory and can refuse or misidentify the game.
            let profile = self.profile_dir(entry);
            let mut game_root = installed
                .parent()
                .map(Path::to_path_buf)
                .ok_or_else(|| Error::msg("installed executable has no parent folder"))?;
            // Prefer Program Files/<Game> over a bin/ subfolder so
            // sibling data stays visible through the bind.
            let mut cursor = game_root.as_path();
            while let Some(parent) = cursor.parent() {
                if parent
                    .file_name()
                    .map(|n| {
                        let n = n.to_string_lossy();
                        n.eq_ignore_ascii_case("Program Files")
                            || n.eq_ignore_ascii_case("Program Files (x86)")
                    })
                    .unwrap_or(false)
                {
                    game_root = cursor.to_path_buf();
                    break;
                }
                if cursor == profile {
                    break;
                }
                cursor = parent;
            }
            let rel = installed
                .strip_prefix(&game_root)
                .map_err(|_| Error::msg("installed executable is outside its game folder"))?;
            let rel = rel
                .components()
                .filter_map(|c| match c {
                    Component::Normal(part) => Some(part.to_string_lossy().into_owned()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("/");
            request.binds.push(Bind {
                src: game_root,
                dst: GAME_BIND_DST.to_string(),
                writable: true,
            });
            request.cwd = Some(match rel.rsplit_once('/') {
                Some((dir, _)) => format!("{GAME_BIND_DST}/{dir}"),
                None => GAME_BIND_DST.to_string(),
            });
            request.command = vec![format!("{GAME_BIND_DST}/{rel}")];
            request
                .command
                .extend(validate_command_args(&entry.launch_args)?);
            Self::apply_play_compatibility(entry, &mut request)?;
            return Ok(request);
        }
        if entry.kind == "setup" {
            return Err(Error::msg(format!(
                "'{}' is a setup that has not been installed yet",
                entry.name
            )));
        }
        let mut request = self.source_bind_request(entry, entry.write_game_dir)?;
        request
            .command
            .extend(validate_command_args(&entry.launch_args)?);
        Self::apply_play_compatibility(entry, &mut request)?;
        Ok(request)
    }

    /// Isolated profile name for instance `n` (1-based) of an entry.
    /// Instance 1 keeps the entry profile; extra instances get their
    /// own profile and Wine prefix so several copies of the same game
    /// can run at once without prefix locks or save collisions.
    pub fn instance_profile(entry: &Entry, instance: u32) -> Result<String> {
        if instance == 0 || instance > 16 {
            return Err(Error::msg(format!(
                "instance must be between 1 and 16, got {instance}"
            )));
        }
        if instance == 1 {
            return Ok(entry.profile.clone());
        }
        let profile = format!("{}-{instance}", entry.profile);
        if !valid_id(&profile) {
            return Err(Error::msg(format!(
                "instance profile name '{profile}' is not valid"
            )));
        }
        Ok(profile)
    }

    /// Play request for one instance of a game. The installed game
    /// folder is shared (bind-mounted) from instance 1's profile;
    /// every instance keeps its own prefix, saves and settings.
    pub fn play_request_instance(&self, entry: &Entry, instance: u32) -> Result<RunRequest> {
        if instance == 0 || instance > MAX_INSTANCES {
            return Err(Error::msg(format!(
                "instance must be between 1 and {MAX_INSTANCES}, got {instance}"
            )));
        }
        let mut request = self.play_request(entry)?;
        request.profile = Self::instance_profile(entry, instance)?;
        let (devices, explicit) = Self::assigned_input_devices(entry, instance);
        request.input_devices = devices;
        request.input_devices_explicit = explicit;
        Ok(request)
    }

    /// Map a host path inside the isolated profile to its sandbox path.
    /// Symlink escapes and paths outside the profile are rejected.
    pub fn host_to_sandbox(&self, entry: &Entry, host_path: &Path) -> Result<String> {
        let prof = self
            .profile_dir(entry)
            .canonicalize()
            .map_err(|_| Error::msg(format!("path outside profile: {}", host_path.display())))?;
        let target = host_path
            .canonicalize()
            .map_err(|_| Error::msg(format!("path outside profile: {}", host_path.display())))?;
        let rel = target
            .strip_prefix(&prof)
            .map_err(|_| Error::msg(format!("path outside profile: {}", host_path.display())))?;
        let parts: Vec<String> = rel
            .components()
            .filter_map(|c| match c {
                Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
                _ => None,
            })
            .collect();
        match parts.first().map(|s| s.as_str()) {
            Some("home") if parts.len() > 1 => {
                Ok(format!("/home/sandbox/{}", parts[1..].join("/")))
            }
            Some("work") if parts.len() > 1 => Ok(format!("/work/{}", parts[1..].join("/"))),
            _ => Err(Error::msg(format!(
                "path outside profile: {}",
                host_path.display()
            ))),
        }
    }

    /// Record a run start. Call only after the process actually spawned.
    pub fn mark_run_started(&mut self, id: &str) -> Result<()> {
        if self.get(id).is_none() {
            return Err(Error::msg(format!("unknown entry '{id}'")));
        }
        let id = id.to_string();
        self.transact(|lib| {
            if let Some(entry) = lib.entries.iter_mut().find(|e| e.id == id) {
                entry.last_run = Some(now_secs());
            }
            Ok(())
        })
    }

    pub fn add_play_seconds(&mut self, id: &str, secs: u64) -> Result<()> {
        if self.get(id).is_none() {
            return Err(Error::msg(format!("unknown entry '{id}'")));
        }
        let id = id.to_string();
        self.transact(|lib| {
            if let Some(entry) = lib.entries.iter_mut().find(|e| e.id == id) {
                entry.play_seconds = entry.play_seconds.saturating_add(secs);
            }
            Ok(())
        })
    }

    /// Record a run start and return an opaque session token for
    /// idempotent playtime accounting (see `add_play_seconds_once`).
    pub fn mark_run_started_session(&mut self, id: &str) -> Result<String> {
        self.mark_run_started(id)?;
        let n = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        Ok(format!("{}-{}-{n}", now_secs(), std::process::id()))
    }

    /// Add playtime at most once per session token: a repeated call
    /// with the same token (retried completion handler, double
    /// signal) is a no-op instead of double-counting.
    pub fn add_play_seconds_once(
        &mut self,
        id: &str,
        session_token: &str,
        secs: u64,
    ) -> Result<()> {
        if session_token.trim().is_empty() || session_token.len() > 128 {
            return Err(Error::msg("invalid play session token"));
        }
        let entry = self
            .get(id)
            .ok_or_else(|| Error::msg(format!("unknown entry '{id}'")))?;
        if entry
            .extra
            .get("play_session_token")
            .and_then(|v| v.as_str())
            == Some(session_token)
        {
            return Ok(());
        }
        let id = id.to_string();
        let token = session_token.to_string();
        self.transact(|lib| {
            if let Some(entry) = lib.entries.iter_mut().find(|e| e.id == id) {
                entry.play_seconds = entry.play_seconds.saturating_add(secs);
                entry
                    .extra
                    .insert("play_session_token".to_string(), Value::String(token));
            }
            Ok(())
        })
    }
}

fn installed_exe_valid(entry: &Entry) -> bool {
    match &entry.installed_exe {
        Some(path) => {
            validate_source_path(path).is_ok()
                && std::fs::symlink_metadata(path)
                    .map(|m| m.is_file() && !m.file_type().is_symlink() && m.len() > 0)
                    .unwrap_or(false)
                && has_mz_magic(Path::new(path))
        }
        None => false,
    }
}

/// `"Installed"`, `"Setup pending"`, `"Ready"` or `"Missing"`.
/// Library-free approximation: without the library base it cannot
/// verify profile containment, so prefer `Library::status`, which is
/// the canonical check used by playable/play.
pub fn entry_status(entry: &Entry) -> &'static str {
    if installed_exe_valid(entry) {
        "Installed"
    } else if entry.kind == "setup" {
        "Setup pending"
    } else if Library::source_alive(entry) {
        "Ready"
    } else {
        "Missing"
    }
}

/// True for `drive_c/windows/{system32,syswow64,winsxs}` inside the
/// profile (case-insensitive): Wine/Windows' own trees, pruned whole.
fn is_wine_system_dir(profile_dir: &Path, dir: &Path) -> bool {
    let rel = match dir.strip_prefix(profile_dir) {
        Ok(rel) => rel,
        Err(_) => return false,
    };
    let parts: Vec<String> = rel
        .components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(fold(&s.to_string_lossy())),
            _ => None,
        })
        .collect();
    // .../drive_c/windows/<system tree>
    parts.windows(3).any(|w| {
        w[0] == "drive_c"
            && w[1] == "windows"
            && matches!(w[2].as_str(), "system32" | "syswow64" | "winsxs")
    })
}

/// Snapshot equality across formats: current values are
/// `[size, mtime_nanos]`; legacy values are `[size, mtime_secs]`, which
/// compare against the seconds part of the new value.
fn snapshot_entry_unchanged(stored: Option<&[u64; 2]>, current: &[u64; 2]) -> bool {
    match stored {
        Some(stored) => {
            stored[0] == current[0]
                && (stored[1] == current[1] || stored[1] == current[1] / 1_000_000_000)
        }
        None => false,
    }
}

// ---------------------------------------------------------------------------
// Covers
// ---------------------------------------------------------------------------

impl Library {
    /// Resolve a local cover, in spec order: manually chosen cover,
    /// stored `covers/<id>.*` (including `.ico`, so an icon stored by
    /// `store_cover` resolves), art beside the source executable, then
    /// the legacy Steam cache and icon cache. A broken, truncated,
    /// oversized or non-regular file never blocks the fallback.
    pub fn local_cover(&self, entry: &Entry) -> Option<PathBuf> {
        if !valid_id(&entry.id) {
            return None;
        }
        if let Some(picked) = &entry.cover {
            let picked = PathBuf::from(picked);
            if covers::valid_image_file(&picked) {
                return Some(picked);
            }
        }
        let covers = self.covers_dir();
        for ext in ["png", "jpg", "jpeg", "webp", "ico"] {
            let candidate = covers.join(format!("{}.{ext}", entry.id));
            if covers::valid_image_file(&candidate) {
                return Some(candidate);
            }
        }
        if let Some(src_dir) = Path::new(&entry.source_exe).parent() {
            for name in ["cover", "poster", "boxart", "folder", "artwork", "banner"] {
                for variant in [name.to_string(), capitalize(name)] {
                    for ext in ["png", "jpg", "jpeg", "webp"] {
                        let candidate = src_dir.join(format!("{variant}.{ext}"));
                        if covers::valid_image_file(&candidate) {
                            return Some(candidate);
                        }
                    }
                }
            }
        }
        for suffix in ["-steam.jpg", "-icon.png", "-icon.ico"] {
            let candidate = covers.join(format!("{}{suffix}", entry.id));
            if covers::valid_image_file(&candidate) {
                return Some(candidate);
            }
        }
        None
    }

    /// Store cover bytes for an entry atomically as `covers/<id>.<ext>`
    /// under the library lock, validating size and full image
    /// structure (not just magic), and removing older extensions of
    /// the same id so a stale file cannot shadow the new one.
    pub fn store_cover(&self, id: &str, bytes: &[u8], ext: &str) -> Result<PathBuf> {
        if !valid_id(id) || self.get(id).is_none() {
            return Err(Error::msg(format!("unknown entry '{id}'")));
        }
        if bytes.is_empty() || bytes.len() > covers::COVER_CAP {
            return Err(Error::msg(format!(
                "cover image must be between 1 byte and {} MiB",
                covers::COVER_CAP / (1024 * 1024)
            )));
        }
        let ext = ext.trim().trim_start_matches('.').to_ascii_lowercase();
        let kind = covers::valid_image_bytes(bytes).ok_or_else(|| {
            Error::msg("cover bytes are not a complete JPEG, PNG, WebP or ICO image")
        })?;
        let ext_ok = match kind {
            covers::ImageKind::Jpeg => ext == "jpg" || ext == "jpeg",
            covers::ImageKind::Png => ext == "png",
            covers::ImageKind::Webp => ext == "webp",
            covers::ImageKind::Ico => ext == "ico",
        };
        if !ext_ok {
            return Err(Error::msg(format!(
                "cover extension '.{ext}' does not match the image data"
            )));
        }
        ensure_dir_0700(&self.base)?;
        let _lock = acquire_lock(&self.base.join(".library.lock"))?;
        let covers = self.covers_dir();
        ensure_dir_0700(&covers)?;
        let path = covers.join(format!("{id}.{ext}"));
        write_atomic(&path, bytes)?;
        for other in ["jpg", "jpeg", "png", "webp", "ico"] {
            if other != ext {
                match std::fs::remove_file(covers.join(format!("{id}.{other}"))) {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => {
                        return Err(Error::msg(format!(
                            "cover stored as {}, but stale cover {id}.{other} could not be removed and may shadow it: {e}",
                            path.display()
                        )))
                    }
                }
            }
        }
        Ok(path)
    }

    /// True when an automatic Steam lookup may run for this entry: no
    /// no-match marker, or the marker is at least a week old. Invalid
    /// ids are never due (and never touch the filesystem).
    pub fn steam_retry_due(&self, id: &str) -> bool {
        if !valid_id(id) || self.get(id).is_none() {
            return false;
        }
        let marker = self.covers_dir().join(format!("{id}.retry"));
        match std::fs::metadata(&marker).and_then(|m| m.modified()) {
            Ok(modified) => modified
                .elapsed()
                .map(|d| d.as_secs() >= STEAM_RETRY_SECS)
                .unwrap_or(false),
            Err(_) => true,
        }
    }

    /// Record that Steam had no exact match, starting the retry
    /// cooldown. Call only on a definitive no-match, never on a
    /// network error. The id is validated exactly like `store_cover`:
    /// no path traversal, entry must exist.
    pub fn mark_steam_no_match(&self, id: &str) -> Result<()> {
        if !valid_id(id) || self.get(id).is_none() {
            return Err(Error::msg(format!("unknown entry '{id}'")));
        }
        ensure_dir_0700(&self.base)?;
        let _lock = acquire_lock(&self.base.join(".library.lock"))?;
        let covers = self.covers_dir();
        ensure_dir_0700(&covers)?;
        write_atomic(
            &covers.join(format!("{id}.retry")),
            now_secs().to_string().as_bytes(),
        )
    }

    /// Steam cover lookup for an entry with the core enforcing the
    /// opt-in setting and the retry cooldown, so no caller can send
    /// the game name out while the setting is off or hammer Steam
    /// inside the cooldown. `Skipped` made no network request and
    /// must not be recorded as a no-match.
    pub fn find_steam_cover_for(
        &self,
        entry: &Entry,
        fetch: &dyn Fn(&str) -> Result<Vec<u8>>,
    ) -> Result<SteamCoverOutcome> {
        if !self.settings.steam_covers {
            return Ok(SteamCoverOutcome::Skipped);
        }
        if !self.steam_retry_due(&entry.id) {
            return Ok(SteamCoverOutcome::Skipped);
        }
        match covers::find_steam_cover(&entry.name, fetch)? {
            Some((bytes, url)) => Ok(SteamCoverOutcome::Found(bytes, url)),
            None => Ok(SteamCoverOutcome::NoMatch),
        }
    }
}

fn capitalize(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

// ---------------------------------------------------------------------------
// Search and sort
// ---------------------------------------------------------------------------

/// Tokenized, accent/case-folded search over the entry name, the source
/// file stem and the category. Every query token must prefix-match a
/// haystack token; an empty query matches everything.
pub fn entry_matches(entry: &Entry, query: &str) -> bool {
    entry_matches_extra(entry, query, &[])
}

fn entry_matches_extra(entry: &Entry, query: &str, extra_haystack: &[String]) -> bool {
    let query_tokens = stem_tokens(query);
    if query_tokens.is_empty() {
        // A non-empty query with no alphanumeric tokens (punctuation
        // only) matches nothing, not everything.
        return query.trim().is_empty();
    }
    let mut haystack = stem_tokens(&entry.name);
    if let Some(stem) = Path::new(&entry.source_exe).file_stem() {
        haystack.extend(stem_tokens(&stem.to_string_lossy()));
    }
    if let Some(installed) = &entry.installed_exe {
        if let Some(stem) = Path::new(installed).file_stem() {
            haystack.extend(stem_tokens(&stem.to_string_lossy()));
        }
    }
    haystack.extend(stem_tokens(&entry.category));
    haystack.extend(extra_haystack.iter().cloned());
    query_tokens
        .iter()
        .all(|q| haystack.iter().any(|h| h.starts_with(q.as_str())))
}

impl Library {
    /// Search including the grouping profile's display name, which the
    /// library-free `entry_matches` cannot know.
    pub fn entry_matches(&self, entry: &Entry, query: &str) -> bool {
        let profile_tokens = self
            .profile(&entry.sandbox_profile)
            .map(|p| stem_tokens(&p.name))
            .unwrap_or_default();
        entry_matches_extra(entry, query, &profile_tokens)
    }
}

/// Natural title order: folded text, digit runs compared numerically.
fn natural_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    let a = fold(a);
    let b = fold(b);
    let (mut ai, mut bi) = (0usize, 0usize);
    let (ab, bb) = (a.as_bytes(), b.as_bytes());
    while ai < ab.len() && bi < bb.len() {
        if ab[ai].is_ascii_digit() && bb[bi].is_ascii_digit() {
            let a_start = ai;
            while ai < ab.len() && ab[ai].is_ascii_digit() {
                ai += 1;
            }
            let b_start = bi;
            while bi < bb.len() && bb[bi].is_ascii_digit() {
                bi += 1;
            }
            let a_num = a[a_start..ai].trim_start_matches('0');
            let b_num = b[b_start..bi].trim_start_matches('0');
            let ord = a_num.len().cmp(&b_num.len()).then_with(|| a_num.cmp(b_num));
            if ord != std::cmp::Ordering::Equal {
                return ord;
            }
        } else {
            // Compare whole chars so multi-byte text stays ordered sanely.
            let a_char_len = a[ai..].chars().next().map(|c| c.len_utf8()).unwrap_or(1);
            let b_char_len = b[bi..].chars().next().map(|c| c.len_utf8()).unwrap_or(1);
            let ord = a[ai..ai + a_char_len].cmp(&b[bi..bi + b_char_len]);
            if ord != std::cmp::Ordering::Equal {
                return ord;
            }
            ai += a_char_len;
            bi += b_char_len;
        }
    }
    (ab.len() - ai).cmp(&(bb.len() - bi))
}

/// Sort entries by `"recent"` (last run, then created, newest first),
/// `"title"` (natural A-Z) or `"status"` (Installed, then Ready, then
/// Setup pending; natural title inside each). Unknown modes sort by title.
pub fn sort_entries(entries: &mut Vec<&Entry>, mode: &str) {
    match mode {
        "recent" => entries.sort_by(|a, b| {
            b.last_run
                .cmp(&a.last_run)
                .then_with(|| b.created.cmp(&a.created))
                .then_with(|| natural_cmp(&a.name, &b.name))
        }),
        "status" => {
            let rank = |e: &Entry| match entry_status(e) {
                "Installed" => 0,
                "Ready" => 1,
                "Setup pending" => 2,
                _ => 3,
            };
            entries.sort_by(|a, b| {
                rank(a)
                    .cmp(&rank(b))
                    .then_with(|| natural_cmp(&a.name, &b.name))
            });
        }
        _ => entries.sort_by(|a, b| natural_cmp(&a.name, &b.name)),
    }
}

#[cfg(test)]
mod tests;
