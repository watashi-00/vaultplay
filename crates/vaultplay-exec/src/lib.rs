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

use vaultplay_core::{valid_network_mode, validate_limits, RunRequest, GAME_BIND_DST, NETWORK_OFF};

// Module map: `error` (ExecError), `host` (HostEnv/FsProbe),
// `host_dlls` (i386/DLL provisioning), `validate` (bind/env/spawn
// validation), `privilege` (pinned EasyTier, capability grant,
// helper caller auth), `profile` (profile dirs/machine-id/listing),
// `proton` (discovery/install), `build` (`build_command` stages:
// validate, scope, mounts, display, audio, input, binds, env,
// Proton, finish), `scope` (systemd scope lifecycle), `doctor`
// (prerequisite checks), `room`/`reflector` (EasyTier rooms).

mod build;
mod doctor;
mod error;
mod host;
mod host_dlls;
mod profile;
mod proton;
mod scope;
mod validate;

pub mod privilege;
pub mod reflector;
pub mod room;

pub use build::build_command;
pub(crate) use build::{find_gamescope, parse_display};
pub(crate) use doctor::which;
#[cfg(test)]
pub(crate) use doctor::{check, check_opt, evaluate_controllers};
pub use doctor::{doctor, doctor_exit_code, DoctorCheck};
pub(crate) use error::{err, io_err, io_error};
pub use error::{ExecError, Result};
pub(crate) use host::{
    env_nonempty, file_name_str, is_joystick_name, list_dir_names, wayland_socket_path,
    ETC_WHITELIST,
};
pub use host::{BuiltCommand, ExecOptions, FsProbe, HostEnv, SessionKind};
pub use host_dlls::provision_host_dlls;
pub(crate) use host_dlls::{collect_host_dlls, host_libs_state, path_within, HostLibs};
pub use profile::{
    base_dir, ensure_profile, list_profiles, profile_dir, remove_profile, validate_profile_name,
};
pub(crate) use profile::{
    create_dir_0700, reject_symlink, require_absolute_base, synthetic_machine_id,
};
pub(crate) use proton::download_https;
pub use proton::{
    discover_proton_builds, find_proton, find_proton_with_base, install_managed_proton,
    UMU_PROTON_LATEST_URL,
};
#[cfg(test)]
pub(crate) use scope::{is_scope_unit_for, scope_unit_profile};
pub use scope::{lock_profile, running_scopes, stop_scope, ProfileLock};
pub(crate) use scope::{run_capture, stderr_of};
pub use validate::{validate_bind_dst, validate_env_key, validate_spawn_paths};
pub(crate) use validate::{validate_bind_src, validate_proton_dir};

#[cfg(test)]
mod tests;
