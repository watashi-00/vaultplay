//! Per-game command arguments, folder/Steam import discovery and
//! VaultPlay update checks. Discovery only reads metadata and
//! executable headers; it never executes a discovered file.

use crate::{fetch_url_capped, fold, has_mz_magic, is_setup_stem, Error, Result};
use serde_json::Value;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

pub const MAX_COMMAND_ARGS: usize = 128;
pub const MAX_COMMAND_ARG_BYTES: usize = 4096;
const IMPORT_MAX_DEPTH: usize = 5;
const IMPORT_MAX_DIRS: usize = 20_000;
const IMPORT_MAX_EXES: usize = 20_000;
const UPDATE_RESPONSE_CAP: usize = 256 * 1024;
pub const VAULTPLAY_LATEST_RELEASE_URL: &str =
    "https://api.github.com/repos/watashi-00/vaultplay/releases/latest";

/// Validate arguments that will be passed as separate argv entries.
/// They are never shell-joined for execution.
pub fn validate_command_args(args: &[String]) -> Result<Vec<String>> {
    if args.len() > MAX_COMMAND_ARGS {
        return Err(Error::msg(format!(
            "too many command arguments (maximum {MAX_COMMAND_ARGS})"
        )));
    }
    for arg in args {
        if arg.len() > MAX_COMMAND_ARG_BYTES {
            return Err(Error::msg(format!(
                "command argument is too long (maximum {MAX_COMMAND_ARG_BYTES} bytes)"
            )));
        }
        if arg.contains('\0') {
            return Err(Error::msg("command arguments cannot contain NUL"));
        }
    }
    Ok(args.to_vec())
}

/// Parse a user-edited argument string. Whitespace separates arguments;
/// single/double quotes group, and backslash escapes the next character
/// outside single quotes. This is only an editing format: execution
/// always uses the resulting argv vector directly.
pub fn parse_command_args(input: &str) -> Result<Vec<String>> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut started = false;
    for c in input.chars() {
        if escaped {
            current.push(c);
            escaped = false;
            started = true;
            continue;
        }
        match quote {
            Some('\'') => {
                if c == '\'' {
                    quote = None;
                } else {
                    current.push(c);
                }
            }
            Some('"') => match c {
                '"' => quote = None,
                '\\' => escaped = true,
                _ => current.push(c),
            },
            _ => match c {
                '\'' | '"' => {
                    quote = Some(c);
                    started = true;
                }
                '\\' => {
                    escaped = true;
                    started = true;
                }
                c if c.is_whitespace() => {
                    if started {
                        args.push(std::mem::take(&mut current));
                        started = false;
                    }
                }
                _ => {
                    current.push(c);
                    started = true;
                }
            },
        }
    }
    if escaped {
        return Err(Error::msg("command arguments end with a dangling escape"));
    }
    if quote.is_some() {
        return Err(Error::msg("command arguments have an unclosed quote"));
    }
    if started {
        args.push(current);
    }
    validate_command_args(&args)
}

/// Format argv for the editor, quoting only arguments that need it.
pub fn format_command_args(args: &[String]) -> String {
    args.iter()
        .map(|arg| {
            if !arg.is_empty()
                && !arg
                    .chars()
                    .any(|c| c.is_whitespace() || matches!(c, '\'' | '"' | '\\'))
            {
                arg.clone()
            } else {
                format!("\"{}\"", arg.replace('\\', "\\\\").replace('"', "\\\""))
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportCandidate {
    pub name: String,
    pub exe: PathBuf,
    /// `"game"` or `"setup"`, matching `Entry::kind`.
    pub kind: String,
    /// Human-readable origin, e.g. `Steam` or the scanned folder.
    pub origin: String,
    /// Steam app id when discovered from an appmanifest; the bridge
    /// itself stays off until the user enables it per game.
    pub steam_app_id: Option<u32>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImportReport {
    pub candidates: Vec<ImportCandidate>,
    pub truncated: bool,
}

fn is_exe(path: &Path) -> bool {
    path.extension()
        .map(|e| e.to_string_lossy().eq_ignore_ascii_case("exe"))
        .unwrap_or(false)
}

fn stem(path: &Path) -> String {
    path.file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn ignored_exe(path: &Path) -> bool {
    let folded = fold(&stem(path)).replace(['_', '-'], " ");
    let compact: String = folded.chars().filter(|c| c.is_alphanumeric()).collect();
    matches!(
        compact.as_str(),
        "unins000"
            | "uninstall"
            | "uninstaller"
            | "crashhandler"
            | "crashpadhandler"
            | "dxsetup"
            | "dxwebsetup"
            | "vcredist"
            | "vc redist"
            | "dotnetfx"
            | "oalinst"
            | "physx"
            | "easyanticheat"
            | "battleye"
    ) || compact.starts_with("unins")
        || compact.contains("crashhandler")
        || compact.contains("crashpad")
}

struct ScanState {
    dirs: usize,
    exes: usize,
    truncated: bool,
}

fn collect_exes(root: &Path, state: &mut ScanState, out: &mut Vec<PathBuf>) {
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    while let Some((dir, depth)) = stack.pop() {
        if state.dirs >= IMPORT_MAX_DIRS {
            state.truncated = true;
            return;
        }
        state.dirs += 1;
        let Ok(entries) = std::fs::read_dir(&dir) else {
            state.truncated = true;
            continue;
        };
        let mut children: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        children.sort();
        for path in children {
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_dir() {
                if depth < IMPORT_MAX_DEPTH {
                    stack.push((path, depth + 1));
                } else {
                    state.truncated = true;
                }
            } else if meta.is_file() && is_exe(&path) {
                if state.exes >= IMPORT_MAX_EXES {
                    state.truncated = true;
                    return;
                }
                state.exes += 1;
                if has_mz_magic(&path) && !ignored_exe(&path) {
                    out.push(path);
                }
            }
        }
    }
}

fn choose_exe(root: &Path, exes: &[PathBuf]) -> Option<PathBuf> {
    let root_name = fold(
        &root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
    );
    exes.iter()
        .max_by_key(|path| {
            let name = stem(path);
            let folded = fold(&name);
            let setup = is_setup_stem(&name);
            let depth = path
                .strip_prefix(root)
                .map(|p| p.components().count())
                .unwrap_or(usize::MAX);
            let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
            (!setup, folded == root_name, std::cmp::Reverse(depth), size)
        })
        .cloned()
}

fn candidate_name(root: &Path, exe: &Path) -> String {
    let exe_stem = stem(exe);
    if is_setup_stem(&exe_stem) || exe_stem.trim().is_empty() {
        root.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|n| !n.trim().is_empty())
            .unwrap_or(exe_stem)
    } else {
        root.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|n| !n.trim().is_empty())
            .unwrap_or(exe_stem)
    }
}

fn candidate_for_root(root: &Path, origin: &str, state: &mut ScanState) -> Option<ImportCandidate> {
    let mut exes = Vec::new();
    collect_exes(root, state, &mut exes);
    let exe = choose_exe(root, &exes)?;
    Some(ImportCandidate {
        steam_app_id: None,
        name: candidate_name(root, &exe),
        kind: if is_setup_stem(&stem(&exe)) {
            "setup".to_string()
        } else {
            "game".to_string()
        },
        exe,
        origin: origin.to_string(),
    })
}

/// Scan a folder such as `~/mygames`. Each immediate child folder is
/// treated as one installed game/setup and its best executable is
/// proposed; executables directly in the selected folder are proposed
/// individually. Symlinks are not followed.
pub fn scan_import_folder(folder: &Path) -> Result<ImportReport> {
    let root = folder
        .canonicalize()
        .map_err(|_| Error::msg(format!("folder does not exist: {}", folder.display())))?;
    if !root.is_dir() {
        return Err(Error::msg(format!("not a folder: {}", root.display())));
    }
    let mut state = ScanState {
        dirs: 0,
        exes: 0,
        truncated: false,
    };
    let mut report = ImportReport::default();
    let mut seen = HashSet::new();
    let entries = std::fs::read_dir(&root)?;
    let mut children: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    children.sort();
    let mut has_child_dirs = false;
    for child in &children {
        let Ok(meta) = std::fs::symlink_metadata(child) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            has_child_dirs = true;
            if let Some(candidate) =
                candidate_for_root(child, &format!("Folder {}", root.display()), &mut state)
            {
                if seen.insert(candidate.exe.clone()) {
                    report.candidates.push(candidate);
                }
            }
        } else if meta.is_file() && is_exe(child) && has_mz_magic(child) && !ignored_exe(child) {
            let candidate = ImportCandidate {
                steam_app_id: None,
                name: candidate_name(&root, child),
                kind: if is_setup_stem(&stem(child)) {
                    "setup".to_string()
                } else {
                    "game".to_string()
                },
                exe: child.clone(),
                origin: format!("Folder {}", root.display()),
            };
            if seen.insert(candidate.exe.clone()) {
                report.candidates.push(candidate);
            }
        }
    }
    if !has_child_dirs && report.candidates.is_empty() {
        if let Some(candidate) =
            candidate_for_root(&root, &format!("Folder {}", root.display()), &mut state)
        {
            report.candidates.push(candidate);
        }
    }
    report.truncated = state.truncated;
    report.candidates.sort_by_key(|a| fold(&a.name));
    Ok(report)
}

fn vdf_string(text: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\"");
    let mut search = text;
    while let Some(pos) = search.find(&needle) {
        let rest = search[pos + needle.len()..].trim_start();
        if let Some(rest) = rest.strip_prefix('"') {
            let mut value = String::new();
            let mut escaped = false;
            for c in rest.chars() {
                if escaped {
                    value.push(match c {
                        'n' => '\n',
                        't' => '\t',
                        other => other,
                    });
                    escaped = false;
                } else if c == '\\' {
                    escaped = true;
                } else if c == '"' {
                    return Some(value);
                } else {
                    value.push(c);
                }
            }
            return None;
        }
        search = &search[pos + needle.len()..];
    }
    None
}

fn steam_library_roots(home: &Path) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    for base in [
        home.join(".local/share/Steam"),
        home.join(".steam/steam"),
        home.join(".var/app/com.valvesoftware.Steam/.local/share/Steam"),
    ] {
        if base.is_dir() && !roots.contains(&base) {
            roots.push(base.clone());
        }
        let folders = base.join("steamapps/libraryfolders.vdf");
        if let Ok(text) = std::fs::read_to_string(&folders) {
            // libraryfolders.vdf repeats "path" for every library.
            let mut rest = text.as_str();
            while let Some(pos) = rest.find("\"path\"") {
                let tail = &rest[pos..];
                if let Some(path) = vdf_string(tail, "path") {
                    let path = PathBuf::from(path);
                    if path.is_dir() && !roots.contains(&path) {
                        roots.push(path);
                    }
                }
                rest = &tail[6..];
            }
        }
    }
    roots
}

/// Discover installed Steam games from `libraryfolders.vdf` and
/// `appmanifest_*.acf`, choosing the best Windows executable in each
/// `steamapps/common/<installdir>`. Native-only installs with no .exe
/// are skipped because VaultPlay launches through Proton.
pub fn scan_steam_library(home: &Path) -> ImportReport {
    let mut report = ImportReport::default();
    let mut state = ScanState {
        dirs: 0,
        exes: 0,
        truncated: false,
    };
    let mut seen = HashSet::new();
    for root in steam_library_roots(home) {
        let steamapps = root.join("steamapps");
        let Ok(entries) = std::fs::read_dir(&steamapps) else {
            continue;
        };
        let mut manifests: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .map(|n| n.to_string_lossy().starts_with("appmanifest_"))
                    .unwrap_or(false)
                    && p.extension().map(|e| e == "acf").unwrap_or(false)
            })
            .collect();
        manifests.sort();
        for manifest in manifests {
            let Ok(text) = std::fs::read_to_string(&manifest) else {
                continue;
            };
            let Some(installdir) = vdf_string(&text, "installdir") else {
                continue;
            };
            if installdir.contains('/') || installdir.contains('\\') || installdir == ".." {
                continue;
            }
            let game_root = steamapps.join("common").join(&installdir);
            if !game_root.is_dir() {
                continue;
            }
            if let Some(mut candidate) = candidate_for_root(&game_root, "Steam", &mut state) {
                if let Some(name) = vdf_string(&text, "name").filter(|n| !n.trim().is_empty()) {
                    candidate.name = name;
                }
                candidate.steam_app_id = vdf_string(&text, "appid")
                    .and_then(|v| v.trim().parse::<u32>().ok())
                    .filter(|id| *id > 0);
                if seen.insert(candidate.exe.clone()) {
                    report.candidates.push(candidate);
                }
            }
        }
    }
    report.truncated = state.truncated;
    report.candidates.sort_by_key(|a| fold(&a.name));
    report
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateInfo {
    pub current_version: String,
    pub latest_version: String,
    pub release_url: String,
    pub update_available: bool,
}

fn parse_version(version: &str) -> Option<(u64, u64, u64)> {
    let version = version.trim().trim_start_matches('v');
    let core = version.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next().unwrap_or("0").parse().ok()?;
    let patch = parts.next().unwrap_or("0").parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

pub fn parse_latest_release(current_version: &str, body: &[u8]) -> Result<UpdateInfo> {
    let value: Value = serde_json::from_slice(body)
        .map_err(|e| Error::msg(format!("invalid update response: {e}")))?;
    let tag = value
        .get("tag_name")
        .and_then(Value::as_str)
        .ok_or_else(|| Error::msg("update response has no tag_name"))?;
    let latest = tag.trim().trim_start_matches('v').to_string();
    let current = parse_version(current_version)
        .ok_or_else(|| Error::msg(format!("invalid current version {current_version}")))?;
    let latest_parsed =
        parse_version(&latest).ok_or_else(|| Error::msg(format!("invalid release tag {tag}")))?;
    let release_url = value
        .get("html_url")
        .and_then(Value::as_str)
        .filter(|url| url.starts_with("https://github.com/watashi-00/vaultplay/"))
        .unwrap_or("https://github.com/watashi-00/vaultplay/releases")
        .to_string();
    Ok(UpdateInfo {
        current_version: current_version.trim().trim_start_matches('v').to_string(),
        latest_version: latest,
        release_url,
        update_available: latest_parsed > current,
    })
}

/// Explicit/opt-in update check. This sends only a normal HTTPS request
/// to GitHub; no library or game data is included.
pub fn check_for_update(current_version: &str) -> Result<UpdateInfo> {
    let body = fetch_url_capped(VAULTPLAY_LATEST_RELEASE_URL, UPDATE_RESPONSE_CAP)?;
    parse_latest_release(current_version, &body)
}
