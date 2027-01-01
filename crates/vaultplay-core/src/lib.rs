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
mod room;
pub mod sha256;

pub use backup::*;
pub use covers::{fetch_url_capped, find_steam_cover, COVER_CAP, STEAM_RESPONSE_CAP};
pub use dll_catalog::*;
pub use features::*;
pub use gpu::*;
pub use input::*;
pub use pe::{extract_exe_icon, pe_imports, pe_imports_file, PeImports};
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
mod request;
mod search;
mod text;

pub use constants::*;
pub use error::*;
pub use library::*;
pub use library_detect::*;
pub use limits::*;
pub use model::*;
pub use request::*;
pub use search::*;
pub use text::*;

pub(crate) use fsutil::*;
pub(crate) use parse::*;

#[cfg(test)]
mod tests;
