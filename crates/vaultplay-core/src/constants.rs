//! Split from the former single-file core; see `lib.rs`.

/// Where the source game folder is bind-mounted inside the sandbox, using
/// the Steam library layout Proton expects.
pub const GAME_BIND_DST: &str = "/work/steamapps/common/game";
pub const CATEGORIES: [&str; 4] = ["Games", "Tools", "Apps", "Others"];
/// Default `TasksMax` for a run, matching the Python executor.
pub const DEFAULT_PIDS: u32 = 1024;
pub(crate) const SCHEMA_VERSION: u64 = 2;
pub(crate) const SNAPSHOT_CAP: usize = 20_000;
pub(crate) const SNAPSHOT_DIR_CAP: usize = 100_000;
pub(crate) const STEAM_RETRY_SECS: u64 = 7 * 24 * 3600;
/// Refuse to read a `library.json` larger than this into memory.
pub(crate) const LIBRARY_FILE_CAP: u64 = 64 * 1024 * 1024;
/// `Entry::extra` key holding the canonical generic parent folder the
/// user confirmed exposing for this entry (see generic-parent guard).
pub(crate) const GENERIC_PARENT_CONFIRMED_KEY: &str = "generic_parent_confirmed";
/// Keys owned by typed fields; they must never appear in a flattened
/// `extra` map, where they would collide with / shadow the real field
/// on serialization.
pub(crate) const ENTRY_RESERVED_KEYS: &[&str] = &[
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
    "dll_packages_installed",
    "dll_packages_attempted",
];
pub(crate) const PROFILE_RESERVED_KEYS: &[&str] = &["id", "name", "description", "icon"];
pub(crate) const SETTINGS_RESERVED_KEYS: &[&str] = &[
    "net",
    "cpu",
    "mem",
    "steam_covers",
    "update_checks",
    "proton_dir",
    "last_seen_version",
    "proton_onboarding_dismissed",
    "network_mode",
];
