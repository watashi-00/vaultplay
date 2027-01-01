//! Split from the former single-file core; see `lib.rs`.

use super::{
    default_gpu_preference, default_graphics_renderer, default_network_mode, default_window_mode,
    default_window_resolution, is_default_gpu_preference, is_default_graphics_renderer,
    is_default_window_mode, is_default_window_resolution, is_zero, valid_network_mode, BTreeMap,
    Deserialize, Map, PathBuf, Serialize, Value, NETWORK_LAN, NETWORK_OFF,
};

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

pub(crate) fn default_cpu() -> String {
    "400%".to_string()
}
pub(crate) fn default_mem() -> String {
    "8G".to_string()
}
pub(crate) fn default_instances() -> u32 {
    1
}

pub(crate) fn default_sandbox_profile() -> String {
    "default".to_string()
}
pub(crate) fn default_category() -> String {
    "Games".to_string()
}
pub(crate) fn default_kind() -> String {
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
    /// New entries default to "off" (see Settings). When present it
    /// must agree with `net`; contradictory pairs are rejected on
    /// load and on save.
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
    /// DLL redistributable package ids already installed into this
    /// game's profile (verified in the prefix), and ids attempted
    /// but not verified. Persisted so prompts do not repeat forever
    /// and a failed download can be retried in a later session.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dll_packages_installed: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dll_packages_attempted: Vec<String>,
    /// Steam app id captured at import time from appmanifest_*.acf.
    /// Presence alone grants nothing; see `steam_bridge`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steam_app_id: Option<u32>,
    /// Opt-in limited Steam bridge for this game only: the executor
    /// bind-mounts just the host steamclient.so libraries (read-only)
    /// and sets SteamAppId, so Proton's lsteamclient can talk to the
    /// already-running, already-logged-in host Steam client. No home,
    /// config, loginusers or credential files enter the sandbox.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub steam_bridge: bool,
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
            network_mode: NETWORK_OFF.to_string(),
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
            dll_packages_installed: Vec::new(),
            dll_packages_attempted: Vec::new(),
            steam_app_id: None,
            steam_bridge: false,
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
    /// Network mode for newly added games: "off" by default, so a
    /// new game gets no connectivity until the user opts in (per
    /// game, or by switching this default to "lan" in Settings).
    /// Only "off"/"lan" are valid defaults; "room" is per-session.
    /// Must agree with `net`.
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

impl Entry {
    /// Set the network mode and the legacy `net` boolean together,
    /// so the persisted pair can never contradict itself. Unknown
    /// modes fail closed to "off".
    pub fn set_network_mode(&mut self, mode: &str) {
        let mode = if valid_network_mode(mode) {
            mode
        } else {
            NETWORK_OFF
        };
        self.network_mode = mode.to_string();
        self.net = mode != NETWORK_OFF;
    }
}

impl Settings {
    /// Set the default network mode for newly added games and the
    /// legacy `net` boolean together. Only "off"/"lan" are valid
    /// defaults; anything else (including "room") fails closed.
    pub fn set_network_default(&mut self, mode: &str) {
        let mode = if mode == NETWORK_LAN {
            NETWORK_LAN
        } else {
            NETWORK_OFF
        };
        self.network_mode = mode.to_string();
        self.net = mode != NETWORK_OFF;
    }
}

#[derive(Clone, Debug, Default)]
pub struct AddOptions {
    pub name: Option<String>,
    pub sandbox_profile: Option<String>,
    pub category: Option<String>,
    /// Set after the user confirmed a generic-parent exposure warning.
    pub confirmed_generic_parent: bool,
    pub steam_app_id: Option<u32>,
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

pub(crate) fn seed_profiles() -> Vec<Profile> {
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

pub(crate) fn default_profile() -> Profile {
    seed_profiles().into_iter().next().unwrap_or(Profile {
        id: "default".to_string(),
        name: "Default".to_string(),
        description: "General purpose".to_string(),
        icon: "⬡".to_string(),
        extra: Map::new(),
    })
}
