//! Split from the former single-file core; see `lib.rs`.

use super::{
    default_cpu, default_gpu_preference, default_graphics_renderer, default_mem,
    default_window_mode, default_window_resolution, ensure_dir_0700, fold, is_setup_stem,
    normalize_multiplayer, now_secs, sync_dir, valid_id, valid_network_mode, validate_command_args,
    validate_graphics_compatibility, validate_limits, validate_proton_dir, Entry, Error, Map,
    OpenOptionsExt, Path, PathBuf, Profile, Result, Settings, Value, Write, CATEGORIES,
    DEFAULT_WINDOW_RESOLUTION, GENERIC_PARENT_CONFIRMED_KEY, GPU_AUTO, GRAPHICS_AUTO, NETWORK_LAN,
    NETWORK_OFF, WINDOW_DEFAULT,
};

pub(crate) fn write_quarantine(base: &Path, payload: &Value) -> Result<PathBuf> {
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
pub(crate) fn validate_source_path(path: &str) -> std::result::Result<(), String> {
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
pub(crate) fn valid_snapshot_key(key: &str) -> bool {
    !key.is_empty()
        && !key.starts_with('/')
        && key
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..")
}

/// Strict per-profile parse. Identity problems quarantine the profile;
/// cosmetic fields with wrong types are repaired with a notice.
pub(crate) fn parse_profile(
    item: &Value,
    notices: &mut Vec<String>,
) -> std::result::Result<Profile, String> {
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
pub(crate) fn parse_entry(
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
    // Network is a security boundary, not a cosmetic preference:
    // `net` and `network_mode` must agree, and an unknown mode is
    // rejected (quarantined) rather than repaired into a guess.
    // A missing field is derived from the present one; both
    // missing defaults to off.
    {
        let net = match cleaned.get("net") {
            None => None,
            Some(Value::Bool(v)) => Some(*v),
            Some(_) => return Err(format!("entry '{id}' net is not a boolean")),
        };
        let mode = match cleaned.get("network_mode") {
            None => None,
            Some(Value::String(v)) if v.is_empty() => None,
            Some(Value::String(v)) if valid_network_mode(v) => Some(v.clone()),
            Some(other) => return Err(format!("entry '{id}' has invalid network_mode {other:?}")),
        };
        let (net, mode) = match (net, mode) {
            (Some(net), Some(mode)) => {
                if net != (mode != NETWORK_OFF) {
                    return Err(format!(
                        "entry '{id}' has contradictory net={net} and \
                         network_mode={mode:?}; refusing to guess whether \
                         the network is on"
                    ));
                }
                (net, mode)
            }
            (Some(net), None) => (net, if net { NETWORK_LAN } else { NETWORK_OFF }.to_string()),
            (None, Some(mode)) => (mode != NETWORK_OFF, mode),
            (None, None) => (false, NETWORK_OFF.to_string()),
        };
        cleaned.insert("net".into(), Value::Bool(net));
        cleaned.insert("network_mode".into(), Value::String(mode));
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
pub(crate) fn parse_settings(map: &Map<String, Value>, notices: &mut Vec<String>) -> Settings {
    let mut settings = Settings::default();
    // Raw network fields, resolved together after the loop so a
    // contradictory pair is rejected (reset to off) instead of
    // whichever field happened to be applied last winning.
    let mut raw_net: Option<bool> = None;
    let mut raw_mode: Option<String> = None;
    let mut network_invalid = false;
    for (key, value) in map {
        match key.as_str() {
            "net" => match value.as_bool() {
                Some(v) => raw_net = Some(v),
                None => {
                    network_invalid = true;
                    notices.push("Setting 'net' had a wrong type; reset to off.".to_string());
                }
            },
            "network_mode" => match value.as_str() {
                Some(mode @ (NETWORK_OFF | NETWORK_LAN)) => raw_mode = Some(mode.to_string()),
                _ => {
                    network_invalid = true;
                    notices.push("Setting 'network_mode' was invalid; reset to off.".to_string());
                }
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
    if network_invalid {
        settings.set_network_default(NETWORK_OFF);
    } else {
        match (raw_net, raw_mode.as_deref()) {
            (Some(net), Some(mode)) if net != (mode != NETWORK_OFF) => {
                notices.push(format!(
                    "Settings had contradictory net={net} and \
                     network_mode={mode:?}; reset to off."
                ));
                settings.set_network_default(NETWORK_OFF);
            }
            (_, Some(mode)) => settings.set_network_default(mode),
            (Some(true), None) => settings.set_network_default(NETWORK_LAN),
            (Some(false), None) | (None, None) => settings.set_network_default(NETWORK_OFF),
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
pub(crate) fn expand_home_prefix(value: &str, home: Option<&str>) -> Option<PathBuf> {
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
