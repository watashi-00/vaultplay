//! VaultPlay core library model: `library.json` persistence with strict
//! per-entry validation and quarantine, grouping profiles, install/play
//! request building, installed-executable detection, cover resolution and
//! search/sort. No UI and no process spawning: the executor contract is
//! the typed [`RunRequest`].

mod backup;
mod covers;
mod dll_catalog;
mod features;
mod gpu;
mod input;
mod pe;
pub use vaultplay_room_proto as room;
pub use vaultplay_room_proto::sha256;

pub use backup::{BackupReport, BACKUP_FORMAT, BACKUP_VERSION};
pub use covers::{fetch_url_capped, find_steam_cover, COVER_CAP, STEAM_RESPONSE_CAP};
pub use dll_catalog::{
    authenticode_present, authenticode_present_bytes, cleanup_directx_extraction,
    detect_missing_dlls, dll_guidance, dll_present, download_dll_package,
    download_dll_package_progress, package_by_id, package_for_dll, packages_for_missing,
    packages_for_missing_arch, redist_exit_is_success, sha256_file, unknown_missing_dlls,
    verify_package_dlls, DllPackage, MissingDll, DLL_PACKAGES,
};
pub use features::{
    check_for_update, format_command_args, parse_command_args, parse_latest_release,
    scan_import_folder, scan_steam_library, validate_command_args, ImportCandidate, ImportReport,
    UpdateInfo, MAX_COMMAND_ARGS, MAX_COMMAND_ARG_BYTES, VAULTPLAY_LATEST_RELEASE_URL,
};
pub use gpu::{detect_gpus, gpu_dropdown_labels, pci_name, sysfs_gpu_present, GpuInfo};
pub use input::{
    assign_input, assign_input_guarded, detect_input_devices, effective_instance_layout,
    input_device_card, input_token_nodes, instance_layout_presets, is_physical_input_token,
    normalize_multiplayer, normalize_remote_instances, parse_input_devices, parse_instance_layout,
    valid_input_token, InputDevice, InputKind, INPUT_AUTO_CONTROLLERS, INPUT_SEAT, MAX_INSTANCES,
};
pub use pe::{extract_exe_icon, pe_imports, pe_imports_file, PeImports};
pub use room::{
    decode_reflector_packet, easytier_command, easytier_env, encode_reflector_packet, is_room_ip,
    parse_discovery_ports, parse_peer_list, redact_room_secret, reflector_dedup_key, room_ip,
    EasytierOptions, ReflectorKind, ReflectorPacket, RoomError, RoomInvite, RoomPeer,
    RoomTransport, DEFAULT_DISCOVERY_PORTS, DEFAULT_RELAYS, REFLECTOR_MAGIC, REFLECTOR_MAX_PAYLOAD,
    REFLECTOR_PORT, ROOM_BROADCAST, ROOM_DEV_NAME, ROOM_GUEST_MAX, ROOM_GUEST_MIN, ROOM_HOST_IP,
    ROOM_NETWORK,
};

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

// Module map: `error`, `constants`, `text` (fold/slugify),
// `limits`, `request` (RunRequest + compatibility env), `model`
// (Profile/Entry/Settings), `fsutil` (atomic write/locks),
// `library` (open/save), `parse` (library.json validation),
// `library_profiles` (profiles/add/remove), `library_detect`
// (installed detection + run requests), `library_covers`,
// `search` (match/sort).

mod constants;
mod error;
mod fsutil;
mod library;
mod library_covers;
mod library_detect;
mod library_profiles;
mod limits;
mod model;
mod parse;
mod ports;
mod request;
mod search;
mod text;

pub use constants::{CATEGORIES, DEFAULT_PIDS, GAME_BIND_DST};
pub(crate) use constants::{
    ENTRY_RESERVED_KEYS, GENERIC_PARENT_CONFIRMED_KEY, LIBRARY_FILE_CAP, PROFILE_RESERVED_KEYS,
    SCHEMA_VERSION, SETTINGS_RESERVED_KEYS, SNAPSHOT_CAP, SNAPSHOT_DIR_CAP, STEAM_RETRY_SECS,
};
pub use error::{Error, Result};
pub use library::Library;
pub use library_detect::entry_status;
#[cfg(test)]
pub(crate) use limits::{format_cpu_limit, format_ram_limit};
pub use limits::{host_max_cpu_limit, host_max_mem_limit, validate_limits};
pub(crate) use model::{default_cpu, default_mem, default_profile, seed_profiles};
pub use model::{
    AddOptions, Candidate, DetectionReport, Entry, Profile, Settings, SnapshotReport,
    SteamCoverOutcome,
};
pub use ports::{FsLibraryIo, LibraryIo};
pub use request::{
    apply_legacy_compatibility, default_network_mode, effective_network_mode, gpu_preference_env,
    graphics_compatibility_env, valid_network_mode, validate_graphics_compatibility,
    validate_proton_dir, validate_window_resolution, Bind, RunRequest, DEFAULT_WINDOW_RESOLUTION,
    GPU_AUTO, GPU_DISCRETE, GPU_INTEGRATED, GRAPHICS_AUTO, GRAPHICS_DXVK, GRAPHICS_WINED3D,
    NETWORK_LAN, NETWORK_OFF, NETWORK_ROOM, WINDOW_CONTAINED, WINDOW_DEFAULT,
    WINDOW_VIRTUAL_DESKTOP,
};
pub(crate) use request::{
    default_gpu_preference, default_graphics_renderer, default_window_mode,
    default_window_resolution, is_default_gpu_preference, is_default_graphics_renderer,
    is_default_window_mode, is_default_window_resolution, is_zero, network_fields_agree,
};
pub(crate) use search::capitalize;
pub use search::{entry_matches, sort_entries};
pub(crate) use text::now_secs;
pub use text::{fold, normalize_game_name, slugify};

pub(crate) use fsutil::{
    acquire_lock, ensure_dir_0700, fingerprint, has_mz_magic, is_pe_file, is_setup_stem,
    read_regular_capped, stem_tokens, sync_dir, valid_id, write_atomic, TMP_COUNTER,
};
pub(crate) use parse::{
    expand_home_prefix, parse_entry, parse_profile, parse_settings, valid_snapshot_key,
    validate_source_path, write_quarantine,
};

#[cfg(test)]
mod tests;

#[cfg(test)]
pub(crate) use fsutil::{acquire_lock_timeout, write_atomic_with_dir_sync};
