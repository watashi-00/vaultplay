//! Split from the former single-file core; see `lib.rs`.

use super::{detect_gpus, Entry, Error, GpuInfo, Path, PathBuf, Result};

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
    /// "off" | "lan" | "room". Off is the default for new entries:
    /// no connectivity unless the user opts in. "lan" shares the
    /// host network namespace (localhost + LAN broadcast); "room"
    /// additionally requires the EasyTier room sidecar (see
    /// docs/multiplayer.md). Must agree with `net`
    /// (`net == (network_mode != "off")`); contradictory requests
    /// are rejected by the executor.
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
    /// Limited Steam bridge: Some(app_id) asks the executor to bind
    /// only the host steamclient.so libraries read-only into the
    /// sandbox HOME and set SteamAppId/SteamGameId. None (default)
    /// keeps Steam fully outside. Play runs only; installers and
    /// redistributables never get it.
    pub steam_bridge_app_id: Option<u32>,
}

pub const NETWORK_OFF: &str = "off";
pub const NETWORK_LAN: &str = "lan";
pub const NETWORK_ROOM: &str = "room";

pub fn default_network_mode() -> String {
    NETWORK_OFF.to_string()
}

/// Is `mode` a known network mode?
pub fn valid_network_mode(mode: &str) -> bool {
    matches!(mode, NETWORK_OFF | NETWORK_LAN | NETWORK_ROOM)
}

/// Do the legacy `net` boolean and `network_mode` agree?
/// An empty mode is the legacy form and agrees with either boolean
/// (the mode is derived from it); a present mode must match.
pub fn network_fields_agree(net: bool, mode: &str) -> bool {
    mode.is_empty() || (valid_network_mode(mode) && net == (mode != NETWORK_OFF))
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

pub(crate) fn default_graphics_renderer() -> String {
    GRAPHICS_AUTO.to_string()
}
pub(crate) fn default_window_mode() -> String {
    WINDOW_DEFAULT.to_string()
}
pub(crate) fn default_window_resolution() -> String {
    DEFAULT_WINDOW_RESOLUTION.to_string()
}
pub(crate) fn default_gpu_preference() -> String {
    GPU_AUTO.to_string()
}
pub(crate) fn is_default_graphics_renderer(value: &str) -> bool {
    value == GRAPHICS_AUTO
}
pub(crate) fn is_default_window_mode(value: &str) -> bool {
    value == WINDOW_DEFAULT
}
pub(crate) fn is_default_window_resolution(value: &str) -> bool {
    value == DEFAULT_WINDOW_RESOLUTION
}
pub(crate) fn is_default_gpu_preference(value: &str) -> bool {
    value == GPU_AUTO
}
pub(crate) fn is_zero(value: &u32) -> bool {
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
        "" if entry.net => NETWORK_LAN,
        // Unknown modes fail closed: a hand-edited mode must never
        // turn into shared networking via the legacy boolean.
        _ => NETWORK_OFF,
    }
}
