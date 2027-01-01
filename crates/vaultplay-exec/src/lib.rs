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

pub use build::*;
pub use doctor::*;
pub use error::*;
pub use host::*;
pub use host_dlls::*;
pub use profile::*;
pub use proton::*;
pub use scope::*;
pub use validate::*;

#[cfg(test)]
mod tests;
