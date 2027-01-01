//! Split from the former single-file executor; see `lib.rs`.

use super::{
    err, fs, path_within, profile_dir, reject_symlink, HostEnv, Path, PathBuf, Result, RunRequest,
};

/// Home subdirectories that are credential/config stores. Binding any of
/// these (or anything under them) hands the game the very data the
/// sandbox exists to withhold. Steam library paths under dot-dirs are the
/// one legitimate exception, handled separately.
pub(crate) const SENSITIVE_HOME_DIRS: &[&str] = &[
    ".ssh",
    ".gnupg",
    ".aws",
    ".azure",
    ".kube",
    ".docker",
    ".config",
    ".mozilla",
    ".thunderbird",
    ".password-store",
    ".local/share/keyrings",
    ".var/app/com.valvesoftware.Steam/.local/share/Steam/config",
];

/// Whole-collection home directories: binding `~/Downloads` itself is a
/// generic exposure; binding `~/Downloads/<game>` is the normal case.
pub(crate) const GENERIC_HOME_DIRS: &[&str] = &[
    "Documents",
    "Downloads",
    "Desktop",
    "Pictures",
    "Videos",
    "Music",
    "Games",
    "snap",
];

/// Canonicalize as much of `path` as exists: the sandbox base may
/// not be created yet when a command is built (`--print-cmd`), but
/// a symlinked ancestor of it must still resolve so ancestor /
/// profile checks compare real locations.
pub(crate) fn canonicalize_lenient(path: &Path) -> PathBuf {
    let mut suffix: Vec<std::ffi::OsString> = Vec::new();
    let mut current = path;
    loop {
        if let Ok(canon) = fs::canonicalize(current) {
            let mut resolved = canon;
            for part in suffix.iter().rev() {
                resolved.push(part);
            }
            return resolved;
        }
        match (current.parent(), current.file_name()) {
            (Some(parent), Some(name)) => {
                suffix.push(name.to_os_string());
                current = parent;
            }
            _ => return path.to_path_buf(),
        }
    }
}

pub(crate) fn is_steam_library_game(home: &Path, src: &Path) -> bool {
    // <steam base>/steamapps/common/<game>[/...] under the known bases.
    let bases = [
        home.join(".local/share/Steam"),
        home.join(".steam/steam"),
        home.join(".steam/root"),
        home.join(".var/app/com.valvesoftware.Steam/.local/share/Steam"),
    ];
    bases.iter().any(|base| {
        let common = base.join("steamapps/common");
        src.starts_with(&common) && src != common
    })
}

/// Guard a canonicalized user bind source. The destination denylist alone
/// is not enough: `--bind ~:/work/x` or `--bind ~/.ssh:/work/x` would
/// mount the real home into the sandbox. Specific game folders inside the
/// home (`~/Games/<game>`, `~/Downloads/<game>`, Steam library games)
/// stay allowed and earn a warning; generic or sensitive sources are
/// refused. Returns warnings for allowed-but-notable sources.
pub(crate) fn validate_bind_src(
    src: &Path,
    writable: bool,
    base: &Path,
    profile: &str,
    host: &HostEnv,
) -> Result<Vec<String>> {
    use std::os::unix::fs::FileTypeExt;
    let mut warnings = Vec::new();
    let shown = src.display();
    if src == Path::new("/") {
        return err("bind source must not be the filesystem root");
    }
    if let Ok(md) = fs::symlink_metadata(src) {
        let ft = md.file_type();
        if ft.is_socket() || ft.is_fifo() || ft.is_char_device() || ft.is_block_device() {
            return err(format!(
                "bind source {shown} is a device/socket/fifo; devices enter                  only through the executor's own GPU/joystick surface"
            ));
        }
    }
    for root in ["/sys", "/proc", "/dev", "/etc", "/root", "/boot"] {
        if path_within(src, Path::new(root)) {
            return err(format!(
                "bind source {shown} is inside {root}: system trees are                  exposed only through the executor's selective binds"
            ));
        }
    }
    // Runtime dir (session bus, audio/display sockets, keyring) and the
    // wider /run, except removable media mounts.
    if path_within(src, &host.runtime_dir) || host.runtime_dir.starts_with(src) {
        return err(format!(
            "bind source {shown} covers the session runtime directory {}",
            host.runtime_dir.display()
        ));
    }
    if path_within(src, Path::new("/run")) && !src.starts_with("/run/media") {
        return err(format!(
            "bind source {shown} is inside /run: session sockets and              service state are not bindable (removable media under              /run/media/<user>/<label> is allowed)"
        ));
    }
    if src == Path::new("/run/media") || src.parent() == Some(Path::new("/run/media")) {
        return err(format!(
            "bind source {shown} is a generic removable-media directory;              bind the specific folder on the device instead"
        ));
    }
    // An installed game lives inside its own profile and is bound at
    // Proton's game-drive path. Allow exactly that profile's home/work
    // trees (already the sandbox's own mounts), compared canonically so
    // a symlink into another profile still resolves outside and is
    // refused below. The profile root itself stays unbindable.
    let canonical_base = canonicalize_lenient(base);
    let own_profile = canonical_base.join("profiles").join(profile);
    if let Ok(own_profile) = fs::canonicalize(&own_profile) {
        if path_within(src, &own_profile.join("home"))
            || path_within(src, &own_profile.join("work"))
        {
            return Ok(warnings);
        }
    }
    // The redistributable cache is VaultPlay's own verified download
    // store: a single read-only installer file directly under
    // <base>/redist may be bound for DLL automation. The directory
    // itself and writable binds stay refused.
    let redist = canonical_base.join("redist");
    if !writable
        && src.parent() == Some(redist.as_path())
        && fs::symlink_metadata(src)
            .map(|m| m.is_file())
            .unwrap_or(false)
    {
        return Ok(warnings);
    }
    // Other profiles (and the base itself) are never bindable: that would
    // cross the per-profile isolation boundary. Ancestors of the
    // base/profiles tree are refused too: binding the folder that
    // *contains* the base exposes every profile under it just as
    // surely as binding `profiles/` itself (the own-profile
    // home/work allowance above is a descendant, never an ancestor).
    let profiles = canonical_base.join("profiles");
    if src == canonical_base || path_within(src, &profiles) {
        return err(format!(
            "bind source {shown} is inside the sandbox base {}; profiles              are isolated from each other",
            base.display()
        ));
    }
    if canonical_base.starts_with(src) || profiles.starts_with(src) {
        return err(format!(
            "bind source {shown} is an ancestor of the sandbox base {};              it would expose every profile under it; bind the specific              game folder instead",
            base.display()
        ));
    }
    // Another user's home: the whole directory or its hidden stores are
    // never a legitimate game bind.
    if let Ok(rel) = src.strip_prefix("/home") {
        let comps: Vec<String> = rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect();
        let own = host.home.is_absolute() && path_within(src, &host.home);
        if !own
            && !comps.is_empty()
            && (comps.len() == 1 || comps.get(1).map(|c| c.starts_with('.')).unwrap_or(false))
        {
            return err(format!(
                "bind source {shown} is another user's home directory or a                  hidden store inside it; refusing"
            ));
        }
    }
    let home = &host.home;
    if home.is_absolute() {
        if src == home || home.starts_with(src) {
            return err(format!(
                "bind source {shown} is the real home directory (or a                  parent of it); bind the specific game folder instead"
            ));
        }
        if let Ok(rel) = src.strip_prefix(home) {
            let first = rel
                .components()
                .next()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .unwrap_or_default();
            let depth = rel.components().count();
            let sensitive = SENSITIVE_HOME_DIRS
                .iter()
                .any(|d| path_within(src, &home.join(d)));
            if sensitive {
                return err(format!(
                    "bind source {shown} is inside a credential/config                      store under the real home; refusing"
                ));
            }
            if first.starts_with('.') && !is_steam_library_game(home, src) {
                return err(format!(
                    "bind source {shown} is inside a hidden directory of                      the real home ({first}); only Steam library games                      under the known Steam bases may be bound from there"
                ));
            }
            if depth == 1 && GENERIC_HOME_DIRS.contains(&first.as_str()) {
                return err(format!(
                    "bind source {shown} is the whole ~/{first} collection;                      bind the specific game folder inside it instead"
                ));
            }
            warnings.push(format!(
                "bind source {shown} is inside the real home directory{};                  the program can {} everything under it",
                if writable { " and writable" } else { "" },
                if writable { "read and modify" } else { "read" }
            ));
        }
    }
    if writable && warnings.is_empty() {
        warnings.push(format!(
            "writable bind {shown}: the program can modify everything under it"
        ));
    }
    Ok(warnings)
}

/// Guard a resolved Proton directory: it is bound read-only at /proton,
/// so `--proton-dir ~` must not mount the whole home. A Proton build
/// inside a profile or the runtime dir is likewise refused; builds under
/// Steam bases or a plain folder are the normal case.
pub(crate) fn validate_proton_dir(dir: &Path, base: &Path, host: &HostEnv) -> Result<PathBuf> {
    let canonical = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let shown = canonical.display();
    if canonical == Path::new("/") {
        return err("proton directory must not be the filesystem root");
    }
    if host.home.is_absolute() && (canonical == host.home || host.home.starts_with(&canonical)) {
        return err(format!(
            "proton directory {shown} is the real home directory (or a              parent of it); point --proton-dir at the Proton build folder"
        ));
    }
    let canonical_base = canonicalize_lenient(base);
    if path_within(&canonical, &canonical_base.join("profiles"))
        || canonical_base.starts_with(&canonical)
    {
        return err(format!(
            "proton directory {shown} is inside (or an ancestor of) the              sandbox profiles; Proton must live outside the profiles it serves"
        ));
    }
    if path_within(&canonical, &host.runtime_dir) {
        return err(format!(
            "proton directory {shown} is inside the session runtime directory"
        ));
    }
    Ok(canonical)
}

/// Refuse when any existing host component equivalent to a bind
/// destination is a symlink. Destinations under /work map to
/// `<profile>/work/...`; a link planted there (`work/x -> /etc`) would
/// otherwise redirect bwrap's mount-point creation outside the profile.
/// The cookie destination `<profile>/home/.Xauthority` is checked the
/// same way. Call after `ensure_profile`, immediately before spawning;
/// `build_command` also runs it for profiles that already exist.
pub fn validate_spawn_paths(base: &Path, req: &RunRequest) -> Result<()> {
    let prof = profile_dir(base, &req.profile)?;
    for sub in ["home", "work"] {
        reject_symlink(&prof.join(sub), "profile directory")?;
    }
    reject_symlink(
        &prof.join("home/.Xauthority"),
        "Xauthority cookie destination",
    )?;
    for bind in &req.binds {
        let dst = validate_bind_dst(&bind.dst)?;
        if let Some(rel) = dst.strip_prefix("/work/") {
            let mut current = prof.join("work");
            for comp in rel.split('/') {
                current.push(comp);
                reject_symlink(&current, "bind destination inside profile")?;
            }
        }
    }
    Ok(())
}

/// Top-level directories a user bind may never shadow, nor anything under
/// them. `/work` itself is denied but `/work/<anything>` is the normal
/// game bind; `/home/sandbox` is denied with the rest of `/home`.
pub(crate) const DENIED_BIND_ROOTS: &[&str] = &[
    "bin",
    "dev",
    "etc",
    "home",
    "lib",
    "lib64",
    "opt",
    "proc",
    "proton",
    "run",
    "sbin",
    "sys",
    "tmp",
    "usr",
    "sandbox-libs",
];

/// Normalize a bind destination by path components and check it against
/// the denylist. Component-wise normalization is the point: `//etc`,
/// `/./etc`, `/work/../etc` and `/etc/` all resolve to `/etc` before the
/// check, so lexical tricks cannot bypass it (the Python version's
/// `normpath` preserved a leading `//` and let `//etc` through).
/// Returns the normalized destination.
pub fn validate_bind_dst(dst: &str) -> Result<String> {
    if !dst.starts_with('/') {
        return err(format!(
            "bind destination must be absolute inside the sandbox: {dst:?}"
        ));
    }
    if dst.contains('\0') {
        return err(format!("bind destination contains a NUL byte: {dst:?}"));
    }
    let mut parts: Vec<&str> = Vec::new();
    for comp in dst.split('/') {
        match comp {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    if parts.is_empty() {
        return err("bind destination would shadow a protected path: \"/\"");
    }
    let normalized = format!("/{}", parts.join("/"));
    let root = parts[0];
    if DENIED_BIND_ROOTS.contains(&root) {
        return err(format!(
            "bind destination would shadow a protected path: {normalized:?}"
        ));
    }
    if root == "work" && parts.len() == 1 {
        return err("bind destination would shadow a protected path: \"/work\" (bind under /work/<name> instead)");
    }
    Ok(normalized)
}

/// Environment keys the executor owns; `--env` may never set them.
pub(crate) const DENIED_ENV_EXACT: &[&str] = &[
    "HOME",
    "PATH",
    "XAUTHORITY",
    "DISPLAY",
    "WAYLAND_DISPLAY",
    "SSLKEYLOGFILE",
    "WINEPREFIX",
    "PROTON_USE_WOW64",
    "SANDBOX_PROFILE",
    // Loader/driver selection by path or name: these turn a tuning knob
    // into code loading from a bind-mounted folder.
    "VK_ICD_FILENAMES",
    "VK_DRIVER_FILES",
    "VK_LAYER_PATH",
    "VK_INSTANCE_LAYERS",
    "VK_DEVICE_LAYERS",
    "VK_LOADER_DRIVERS_SELECT",
    "VK_LOADER_DRIVERS_DISABLE",
    "MESA_LOADER_DRIVER_OVERRIDE",
    "LIBVA_DRIVERS_PATH",
    "WINEDLLPATH",
    "WINELOADER",
    "PROTON_REMOTE_DEBUG_CMD",
    "PROTON_NVIDIA_LIBS",
    "MANGOHUD_DLSYM",
];
pub(crate) const DENIED_ENV_PREFIXES: &[&str] = &["LD_", "XDG_", "STEAM_COMPAT_", "DBUS_"];

/// Exact allowlist for `--env`: locale/terminal plus named graphics,
/// Wine and Proton tuning knobs. Prefixes (WINE*, PROTON*, VK_*, MESA*,
/// DXVK*) are deliberately NOT allowed: they also match loader and
/// command-execution variables (WINEDLLPATH, PROTON_REMOTE_DEBUG_CMD,
/// VK_ICD_FILENAMES, ...). PRIME render-offload knobs are included so
/// hybrid-GPU laptops can select the discrete GPU.
pub(crate) const ALLOWED_ENV_EXACT: &[&str] = &[
    // locale / terminal
    "LANG",
    "TZ",
    "TERM",
    "COLORTERM",
    "NO_COLOR",
    // PRIME / hybrid GPU offload
    "__NV_PRIME_RENDER_OFFLOAD",
    "__NV_PRIME_RENDER_OFFLOAD_PROVIDER",
    "__VK_LAYER_NV_optimus",
    "DRI_PRIME",
    "__GLX_VENDOR_LIBRARY_NAME",
    // MangoHud
    "MANGOHUD",
    "MANGOHUD_CONFIG",
    "MANGOHUD_CONFIGFILE",
    // DXVK / VKD3D
    "DXVK_HUD",
    "DXVK_CONFIG",
    "DXVK_CONFIG_FILE",
    "DXVK_LOG_LEVEL",
    "DXVK_LOG_PATH",
    "DXVK_STATE_CACHE",
    "DXVK_STATE_CACHE_PATH",
    "DXVK_FRAME_RATE",
    "DXVK_FILTER_DEVICE_NAME",
    "DXVK_ASYNC",
    "VKD3D_CONFIG",
    "VKD3D_DEBUG",
    "VKD3D_FEATURE_LEVEL",
    "VKD3D_VULKAN_DEVICE",
    "VKD3D_SHADER_DEBUG",
    // Wine tuning (no loader paths)
    "WINEDEBUG",
    "WINEDLLOVERRIDES",
    "WINEESYNC",
    "WINEFSYNC",
    "WINENTSYNC",
    "WINEARCH",
    "WINE_LARGE_ADDRESS_AWARE",
    "WINE_CPU_TOPOLOGY",
    "WINE_HEAP_DELAY_FREE",
    "WINE_HIDE_EXPORTS",
    "WINE_MONO_OVERRIDES",
    "WINE_GECKO_OVERRIDES",
    // Proton tuning (executor-owned PROTON_USE_WOW64 stays denied)
    "PROTON_LOG",
    "PROTON_LOG_DIR",
    "PROTON_ENABLE_NVAPI",
    "PROTON_ENABLE_NGX_UPDATER",
    "PROTON_HIDE_NVIDIA_GPU",
    "PROTON_FORCE_LARGE_ADDRESS_AWARE",
    "PROTON_NO_ESYNC",
    "PROTON_NO_FSYNC",
    "PROTON_USE_WINED3D",
    "PROTON_DXVK_D3D8",
    "PROTON_OLD_GL_STRING",
    "PROTON_NO_D3D11",
    "PROTON_NO_D3D10",
    "PROTON_NO_D3D9",
    "PROTON_SET_GAME_DRIVE",
    "PROTON_VKD3D_HEAP",
    "PROTON_HEAP_DELAY_FREE",
    "PROTON_MEDIA_USE_GST",
    "PROTON_DUMP_DEBUG_COMMANDS",
    "PROTON_WINE_DEBUG",
    // SDL
    "SDL_VIDEODRIVER",
    "SDL_AUDIODRIVER",
    "SDL_RENDER_DRIVER",
    "SDL_GAMECONTROLLERCONFIG",
    "SDL_JOYSTICK_HIDAPI",
    "SDL_VIDEO_MINIMIZE_ON_FOCUS_LOSS",
    "SDL_MOUSE_RELATIVE_MODE_CENTER",
    // Mesa / RADV / ANV / VA-API tuning
    "MESA_GL_VERSION_OVERRIDE",
    "MESA_GLSL_VERSION_OVERRIDE",
    "MESA_EXTENSION_OVERRIDE",
    "MESA_NO_ERROR",
    "MESA_DEBUG",
    "MESA_VK_WSI_PRESENT_MODE",
    "MESA_SHADER_CACHE_DISABLE",
    "MESA_SHADER_CACHE_MAX_SIZE",
    "RADV_PERFTEST",
    "RADV_DEBUG",
    "ANV_QUEUE_THREAD",
    "ANV_DEBUG",
    "LIBVA_DRIVER_NAME",
    "VK_LOADER_DEBUG",
    // NVIDIA GL tuning
    "__GL_SYNC_TO_VBLANK",
    "__GL_THREADED_OPTIMIZATIONS",
    "__GL_SHADER_DISK_CACHE",
    "__GL_MaxFramesAllowed",
    "__GL_YIELD",
    "__GL_GSYNC_ALLOWED",
    "__GL_VRR_ALLOWED",
    "__GL_ALLOW_UNOFFICIAL_PROTOCOL",
];
/// The only allowed prefixes: locale categories and SDL hints carry no
/// loader semantics.
pub(crate) const ALLOWED_ENV_PREFIXES: &[&str] = &["LC_", "SDL_HINT_"];

pub fn validate_env_key(key: &str) -> Result<()> {
    let valid_name = !key.is_empty()
        && key
            .bytes()
            .next()
            .map(|b| b.is_ascii_alphabetic() || b == b'_')
            .unwrap_or(false)
        && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    if !valid_name {
        return err(format!("invalid environment variable name: {key:?}"));
    }
    if DENIED_ENV_EXACT.contains(&key) || DENIED_ENV_PREFIXES.iter().any(|p| key.starts_with(p)) {
        return err(format!(
            "--env may not override protected variable {key} (the sandbox sets it itself,              or it selects loaders/drivers by path)"
        ));
    }
    if ALLOWED_ENV_EXACT.contains(&key) || ALLOWED_ENV_PREFIXES.iter().any(|p| key.starts_with(p)) {
        return Ok(());
    }
    err(format!(
        "--env {key} is not in the exact allowlist (locale/terminal, PRIME offload:          __NV_PRIME_RENDER_OFFLOAD, DRI_PRIME, __VK_LAYER_NV_optimus; named MangoHud,          DXVK/VKD3D, Wine, Proton, SDL, Mesa/RADV/ANV and __GL tuning knobs).          Prefixes like WINE*/VK_* are not accepted because they also match loader variables"
    ))
}
