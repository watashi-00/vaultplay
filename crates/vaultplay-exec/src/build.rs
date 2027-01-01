//! Split from the former single-file executor; see `lib.rs`.

use super::{
    err, file_name_str, find_proton_with_base, fs, is_joystick_name, profile_dir,
    require_absolute_base, synthetic_machine_id, valid_network_mode, validate_bind_dst,
    validate_bind_src, validate_env_key, validate_limits, validate_profile_name,
    validate_proton_dir, validate_spawn_paths, which, BuiltCommand, ExecError, ExecOptions,
    FsProbe, HashSet, HostEnv, Path, PathBuf, PermissionsExt, Result, RunRequest, SystemTime,
    ETC_WHITELIST, NETWORK_OFF, UNIX_EPOCH,
};

mod finish;
mod stages;

use finish::{stage_finish, stage_proton};
use stages::{stage_audio, stage_display, stage_extra_env, stage_input, stage_user_binds};

/// Parse a validated memory size (`512M`, `4G`, `1.5G`) to bytes, for the
/// sanity ceiling. `validate_limits` in core owns the format check.
pub(crate) fn mem_to_bytes(mem: &str) -> Option<u64> {
    let (num, mult) = match mem.chars().last()? {
        'K' | 'k' => (&mem[..mem.len() - 1], 1024u64),
        'M' | 'm' => (&mem[..mem.len() - 1], 1024 * 1024),
        'G' | 'g' => (&mem[..mem.len() - 1], 1024 * 1024 * 1024),
        'T' | 't' => (&mem[..mem.len() - 1], 1024 * 1024 * 1024 * 1024),
        _ => return None,
    };
    let value: f64 = num.parse().ok()?;
    if !value.is_finite() || value <= 0.0 {
        return None;
    }
    Some((value * mult as f64) as u64)
}

/// Memory ceiling: format-valid but absurd sizes (999999G) are rejected
/// instead of handed to systemd. 1 TiB is far above any gaming host.
pub(crate) const MAX_MEM_BYTES: u64 = 1024 * 1024 * 1024 * 1024;

/// Memory floor: below 16 MiB nothing useful starts, and a typo like
/// `0.1K` must not become a MemoryMax that kills the loader.
pub(crate) const MIN_MEM_BYTES: u64 = 16 * 1024 * 1024;

pub(crate) fn random_suffix() -> String {
    let mut buf = [0u8; 4];
    use std::io::Read;
    if let Ok(mut f) = fs::File::open("/dev/urandom") {
        if f.read_exact(&mut buf).is_ok() {
            return buf.iter().map(|b| format!("{b:02x}")).collect();
        }
    }
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    format!("{:08x}", nanos ^ std::process::id())
}

/// Parse a local X11 DISPLAY (`:0`, `:0.0`, `unix/:0`) to its display
/// number. Remote displays (`host:10`) are rejected: they would need the
/// host network, which is exactly what the sandbox withholds.
pub(crate) fn parse_display(display: &str) -> Option<u32> {
    let rest = display.strip_prefix("unix/").unwrap_or(display);
    let rest = rest.strip_prefix(':')?;
    let number = rest.split('.').next()?;
    if number.is_empty() || !number.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    number.parse().ok()
}

pub(crate) fn push_env(argv: &mut Vec<String>, key: &str, value: &str) {
    argv.push("--setenv".to_string());
    argv.push(key.to_string());
    argv.push(value.to_string());
}

pub(crate) fn push_bind(argv: &mut Vec<String>, kind: &str, src: &Path, dst: &str) {
    argv.push(kind.to_string());
    argv.push(src.to_string_lossy().into_owned());
    argv.push(dst.to_string());
}

/// Expand a grouped assignment token (`/dev/input/event7+event5`,
/// one physical device with several interfaces) into its nodes.
/// Anything malformed expands to itself and fails validation below.
pub(crate) fn expand_input_token(token: &str) -> Vec<String> {
    let mut parts = token.split('+');
    let Some(first) = parts.next() else {
        return Vec::new();
    };
    let mut nodes = vec![first.to_string()];
    for part in parts {
        nodes.push(format!("/dev/input/{part}"));
    }
    nodes
}

/// Exact `/dev/dri/renderD<n>` shape; a probe entry like
/// `/dev/dri/renderD128/../../etc/shadow` or `card0` never passes.
pub(crate) fn is_render_node(path: &Path) -> bool {
    if path.parent() != Some(Path::new("/dev/dri")) {
        return false;
    }
    match file_name_str(path).strip_prefix("renderD") {
        Some(rest) => !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()),
        None => false,
    }
}

/// Enumerated NVIDIA nodes: `nvidia<n>`, `nvidiactl`, `nvidia-uvm`.
/// Prefix matching also admitted `nvidia-uvm-tools` (profiling),
/// `nvidia-modeset` (display control) and `nvidia-caps*` (capability
/// ioctls); none of those enter.
pub(crate) fn is_nvidia_node(path: &Path) -> bool {
    if path.parent() != Some(Path::new("/dev")) {
        return false;
    }
    let name = file_name_str(path);
    if name == "nvidiactl" || name == "nvidia-uvm" || name == "nvidia-modeset" {
        return true;
    }
    match name.strip_prefix("nvidia") {
        Some(rest) => !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()),
        None => false,
    }
}

pub(crate) fn is_joystick_node(path: &Path) -> bool {
    path.parent() == Some(Path::new("/dev/input")) && is_joystick_name(&file_name_str(path))
}

/// A gamescope binary run OUTSIDE the sandbox. Gamescope needs the
/// host DRM primary node for Vulkan compositing; exposing a KMS card
/// node to the game would break the sandbox, so gamescope owns the
/// outer window and only its nested Xwayland socket enters bwrap.
/// A provisioned copy under `<base>/gamescope/root` (extracted distro
/// packages, no sudo) carries its private libs via LD_LIBRARY_PATH
/// scoped to the gamescope process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Gamescope {
    pub(crate) library_path: Option<String>,
    /// Provisioned tree bin dirs for gamescopereaper/gamescopectl.
    pub(crate) path_prefix: Option<String>,
    pub(crate) host_path: PathBuf,
}

/// Placeholder substituted by `vaultplay-room-helper contained-exec`
/// once gamescope has chosen its nested Xwayland display number.
pub(crate) const CONTAINED_DISPLAY_TOKEN: &str = "__VAULTPLAY_CONTAINED_DISPLAY__";
pub(crate) const CONTAINED_SOCKET_TOKEN: &str = "__VAULTPLAY_CONTAINED_SOCKET__";

pub(crate) fn find_contained_helper(base: &Path, home: &Path) -> Option<PathBuf> {
    let mut candidates = vec![base.join("bin/vaultplay-room-helper")];
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("vaultplay-room-helper"));
        }
    }
    candidates.push(home.join(".local/bin/vaultplay-room-helper"));
    candidates.push(PathBuf::from("/usr/bin/vaultplay-room-helper"));
    // No PATH fallback and no Flatpak /app path (Flatpak is
    // withdrawn): a PATH entry must not substitute the helper
    // that carries (or will carry) CAP_NET_RAW.
    candidates.into_iter().find(|c| executable_file(c))
}

pub(crate) fn executable_file(path: &Path) -> bool {
    fs::metadata(path)
        .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

pub(crate) fn find_gamescope(base: &Path) -> Option<Gamescope> {
    for root in [base.join("gamescope/root"), base.join("gamescope")] {
        for rel in ["usr/games/gamescope", "usr/bin/gamescope", "gamescope"] {
            let candidate = root.join(rel);
            if executable_file(&candidate) {
                let library_path = [
                    "usr/lib/x86_64-linux-gnu",
                    "usr/lib/aarch64-linux-gnu",
                    "usr/lib64",
                    "usr/lib",
                ]
                .into_iter()
                .map(|dir| root.join(dir))
                .find(|dir| dir.is_dir())
                .map(|dir| dir.to_string_lossy().into_owned());
                return Some(Gamescope {
                    library_path,
                    path_prefix: Some(format!(
                        "{}:{}",
                        root.join("usr/games").display(),
                        root.join("usr/bin").display()
                    )),
                    host_path: candidate,
                });
            }
        }
    }
    for candidate in [
        PathBuf::from("/usr/games/gamescope"),
        PathBuf::from("/usr/bin/gamescope"),
        PathBuf::from("/opt/gamescope/bin/gamescope"),
    ] {
        if executable_file(&candidate) {
            return Some(Gamescope {
                library_path: None,
                path_prefix: None,
                host_path: candidate,
            });
        }
    }
    which("gamescope")
        .filter(|path| path.starts_with("/usr") || path.starts_with("/opt"))
        .map(|path| Gamescope {
            library_path: None,
            path_prefix: None,
            host_path: path,
        })
}

pub(crate) fn parse_window_resolution(value: &str) -> Result<(u32, u32)> {
    let normalized = vaultplay_core::validate_window_resolution(value)
        .map_err(|e| ExecError::Message(e.to_string()))?;
    let (width, height) = normalized.split_once('x').unwrap();
    Ok((width.parse().unwrap(), height.parse().unwrap()))
}

/// Everything `build_command` validated before assembling argv.
/// Validation is a separate stage so a rejected request can never
/// leave a half-built command behind.
struct Validated {
    cpu: String,
    mem: String,
    contained: Option<(Gamescope, (u32, u32), PathBuf)>,
    warnings: Vec<String>,
    binds: Vec<(PathBuf, String, bool)>,
    extra_env: Vec<(String, String)>,
    proton_dir: Option<PathBuf>,
    steam_libs: Vec<(PathBuf, String)>,
    gui: bool,
    audio: bool,
    input: bool,
    unit: String,
    prof: PathBuf,
}

/// Shared state threaded through the assembly stages. Each stage
/// appends only its own surface (mounts, display, audio, input,
/// binds, env, Proton) to `bw`, in the order `build_command`
/// calls them; bwrap applies options in argv order, so stage
/// order is part of the isolation contract.
struct BuildCtx<'a> {
    base: &'a Path,
    req: &'a RunRequest,
    opts: &'a ExecOptions,
    host: &'a HostEnv,
    probe: &'a FsProbe,
    cpu: String,
    mem: String,
    contained: Option<(Gamescope, (u32, u32), PathBuf)>,
    warnings: Vec<String>,
    binds: Vec<(PathBuf, String, bool)>,
    extra_env: Vec<(String, String)>,
    proton_dir: Option<PathBuf>,
    steam_libs: Vec<(PathBuf, String)>,
    gui: bool,
    audio: bool,
    input: bool,
    unit: String,
    prof: PathBuf,
    argv: Vec<String>,
    bw: Vec<String>,
}

/// Limited Steam bridge surface: only the steamclient.so libraries
/// (and the IPC pipe, when the client is running) from the host Steam
/// install. Never the Steam config, loginusers or credential files.
fn find_steam_bridge_libs(home: &Path) -> Vec<(PathBuf, String)> {
    let roots = [
        home.join(".local/share/Steam"),
        home.join(".steam/steam"),
        home.join(".steam/root"),
        home.join(".var/app/com.valvesoftware.Steam/.local/share/Steam"),
    ];
    for root in &roots {
        let mut libs = Vec::new();
        for arch in ["linux64", "linux32"] {
            let lib = root.join(arch).join("steamclient.so");
            if lib.is_file() {
                if let Ok(real) = fs::canonicalize(&lib) {
                    libs.push((
                        real,
                        format!("/home/sandbox/steam-client/{arch}/steamclient.so"),
                    ));
                }
            }
        }
        if !libs.is_empty() {
            for pipe in [home.join(".steam/steam.pipe"), root.join("steam.pipe")] {
                if pipe.exists() {
                    libs.push((pipe, "/home/sandbox/.steam/steam.pipe".to_string()));
                    break;
                }
            }
            return libs;
        }
    }
    Vec::new()
}

fn validate_request(
    base: &Path,
    req: &RunRequest,
    opts: &ExecOptions,
    host: &HostEnv,
) -> Result<Validated> {
    // ---- validate everything before assembling anything ----
    require_absolute_base(base)?;
    if !host.home.is_absolute() {
        return err(
            "HOME is not set to an absolute path; refusing to guess the \
             real home directory",
        );
    }
    if !host.runtime_dir.is_absolute() {
        return err(format!(
            "XDG_RUNTIME_DIR must be absolute, got {:?}",
            host.runtime_dir.display().to_string()
        ));
    }
    validate_profile_name(&req.profile)?;
    if req.command.is_empty() || req.command[0].is_empty() {
        return err("no command given");
    }
    if req.command.iter().any(|a| a.contains('\0')) {
        return err("command contains a NUL byte");
    }
    let (cpu, mem) = validate_limits(&req.cpu, &req.mem)?;
    match mem_to_bytes(&mem) {
        Some(bytes) if bytes > MAX_MEM_BYTES => {
            return err(format!("--mem {mem} exceeds the 1T ceiling"))
        }
        Some(bytes) if bytes < MIN_MEM_BYTES => {
            return err(format!(
                "--mem {mem} is below the 16M floor; a sandbox that small \
                 only dies in the loader"
            ))
        }
        Some(_) => {}
        None => return err(format!("--mem expects a size like 4G, got {mem:?}")),
    }
    // net and network_mode are two spellings of one decision; a
    // contradictory pair (net=true, mode="off" above all) must
    // never reach namespace assembly, where `net` alone decides.
    if req.network_mode.is_empty()
        || !valid_network_mode(&req.network_mode)
        || req.net != (req.network_mode != NETWORK_OFF)
    {
        return err(format!(
            "contradictory network settings: net={} with network_mode={:?} \
             (expected off, lan or room, agreeing with net)",
            req.net, req.network_mode
        ));
    }
    if !(8..=65536).contains(&req.pids) {
        return err(format!(
            "--pids must be between 8 and 65536, got {}",
            req.pids
        ));
    }

    let contained = match req.window_mode.as_str() {
        "default" | "virtual-desktop" => None,
        "contained" => {
            let resolution = parse_window_resolution(&req.window_resolution)?;
            let gamescope = find_gamescope(base).ok_or_else(|| {
                ExecError::Message(
                    "contained window mode needs gamescope: install it (sudo apt install gamescope xwayland) or choose Game default / Virtual desktop for this game"
                        .to_string(),
                )
            })?;
            let helper = find_contained_helper(base, &host.home).ok_or_else(|| {
                ExecError::Message(
                    "contained window mode needs vaultplay-room-helper next to the VaultPlay binary; reinstall VaultPlay".to_string(),
                )
            })?;
            Some((gamescope, resolution, helper))
        }
        other => {
            return err(format!(
                "invalid window mode {other:?}: expected default, virtual-desktop or contained"
            ))
        }
    };

    let mut warnings: Vec<String> = Vec::new();
    let mut binds: Vec<(PathBuf, String, bool)> = Vec::new();
    let mut seen_dst: HashSet<String> = HashSet::new();
    for bind in &req.binds {
        let dst = validate_bind_dst(&bind.dst)?;
        if !seen_dst.insert(dst.clone()) {
            return err(format!("duplicate bind destination: {dst:?}"));
        }
        if !bind.src.is_absolute() {
            return err(format!(
                "bind source must be absolute (relative paths would depend \
                 on the caller's working directory): {}",
                bind.src.display()
            ));
        }
        let src = match fs::canonicalize(&bind.src) {
            Ok(p) => p,
            Err(e) => {
                return err(format!(
                    "bind source does not exist: {} ({e})",
                    bind.src.display()
                ))
            }
        };
        warnings.extend(validate_bind_src(
            &src,
            bind.writable,
            base,
            &req.profile,
            host,
        )?);
        binds.push((src, dst, bind.writable));
    }
    // A symlink planted at a destination inside an existing profile must
    // refuse the build, not just the spawn (the UI builds after ensure).
    validate_spawn_paths(base, req)?;

    // Per-game compatibility env (from the library entry) and
    // executor-option env share one exact allowlist. Request values
    // win on duplicate keys so a saved per-game renderer/GPU choice
    // cannot be silently overridden by a generic caller default.
    let mut extra_env: Vec<(String, String)> = Vec::new();
    for (key, value) in opts.extra_env.iter().chain(req.extra_env.iter()) {
        validate_env_key(key)?;
        // GLX vendor is a name glvnd turns into libGLX_<name>.so;
        // only the two system vendors may ever be selected.
        if key == "__GLX_VENDOR_LIBRARY_NAME" && !["nvidia", "mesa"].contains(&value.as_str()) {
            return err(format!(
                "__GLX_VENDOR_LIBRARY_NAME must be nvidia or mesa, not {value:?}"
            ));
        }
        if value.contains('\0') {
            return err(format!("--env {key} value contains a NUL byte"));
        }
        if let Some(existing) = extra_env.iter_mut().find(|(k, _)| k == key) {
            existing.1 = value.clone();
        } else {
            extra_env.push((key.clone(), value.clone()));
        }
    }

    let proton_dir = if req.proton {
        let env_override = std::env::var("SANDBOX_PROTON_DIR").ok();
        let dir = find_proton_with_base(
            opts.proton_dir.as_deref(),
            env_override.as_deref(),
            &host.home,
            Some(base),
        )?;
        Some(validate_proton_dir(&dir, base, host)?)
    } else {
        None
    };

    let steam_libs = match req.steam_bridge_app_id {
        Some(0) => return err("Steam bridge app id must be positive"),
        Some(_) if !req.proton => {
            return err("Steam bridge needs Proton; it is a Steamworks bridge for Windows games")
        }
        Some(_) => {
            let libs = find_steam_bridge_libs(&host.home);
            if libs.is_empty() {
                return err(
                    "Steam bridge is on but no host steamclient.so was found under ~/.local/share/Steam or ~/.steam; install/start Steam or turn the bridge off",
                );
            }
            warnings.push(
                "Steam bridge on: only steamclient.so (read-only) and the Steam IPC pipe enter the sandbox; the game can talk to your logged-in Steam client, but no home/config/credential files are exposed"
                    .to_string(),
            );
            libs
        }
        None => Vec::new(),
    };

    // Proton implies the full game surface.
    let gui = opts.gui || req.proton || contained.is_some();
    let audio = opts.audio || req.proton;
    let input = opts.input || req.proton;

    let unit = format!(
        "sandbox-{}-{}-{}.scope",
        req.profile,
        std::process::id(),
        random_suffix()
    );
    let prof = profile_dir(base, &req.profile)?;
    Ok(Validated {
        cpu,
        mem,
        contained,
        warnings,
        binds,
        extra_env,
        proton_dir,
        steam_libs,
        gui,
        audio,
        input,
        unit,
        prof,
    })
}

#[allow(unused_variables)] // stages destructure the whole BuildCtx
fn stage_scope(ctx: &mut BuildCtx) {
    let BuildCtx {
        base,
        req,
        opts,
        host,
        probe,
        cpu,
        mem,
        contained,
        warnings,
        binds,
        extra_env,
        proton_dir,
        steam_libs,
        gui,
        audio,
        input,
        unit,
        prof,
        argv,
        bw,
    } = ctx;
    let (base, req, opts, host, probe) = (*base, *req, *opts, *host, *probe);
    let (cpu, mem, unit, prof) = (cpu.as_str(), mem.as_str(), unit.as_str(), &*prof);
    let (gui, audio, input) = (*gui, *audio, *input);
    // ---- systemd scope: cgroup v2 limits ----
    *argv = vec![
        "systemd-run".into(),
        "--user".into(),
        "--scope".into(),
        "--quiet".into(),
        format!("--unit={unit}"),
        format!("--description=Sandbox profile {}", req.profile),
        "-p".into(),
        format!("CPUQuota={cpu}"),
        "-p".into(),
        format!("MemoryMax={mem}"),
        "-p".into(),
        "MemorySwapMax=0".into(),
        "-p".into(),
        format!("TasksMax={}", req.pids),
        "--".into(),
    ];
}

#[allow(unused_variables)] // stages destructure the whole BuildCtx
fn stage_mounts(ctx: &mut BuildCtx) -> Result<()> {
    let BuildCtx {
        base,
        req,
        opts,
        host,
        probe,
        cpu,
        mem,
        contained,
        warnings,
        binds,
        extra_env,
        proton_dir,
        steam_libs,
        gui,
        audio,
        input,
        unit,
        prof,
        argv,
        bw,
    } = ctx;
    let (base, req, opts, host, probe) = (*base, *req, *opts, *host, *probe);
    let (cpu, mem, unit, prof) = (cpu.as_str(), mem.as_str(), unit.as_str(), &*prof);
    let (gui, audio, input) = (*gui, *audio, *input);
    // ---- bubblewrap: namespaces and mounts ----
    *bw = vec![
        "bwrap".into(),
        "--die-with-parent".into(),
        "--new-session".into(),
        "--unshare-user".into(),
        "--unshare-pid".into(),
        "--unshare-ipc".into(),
        "--unshare-uts".into(),
        "--unshare-cgroup".into(),
    ];
    if !req.net {
        bw.push("--unshare-net".into());
    } else {
        warnings.push(
            "network is SHARED with the host namespace (--net): loopback services \
             and the LAN are reachable, not just the internet"
                .to_string(),
        );
    }
    bw.extend([
        "--cap-drop".into(),
        "ALL".into(),
        "--hostname".into(),
        "sandbox".into(),
        "--ro-bind".into(),
        "/usr".into(),
        "/usr".into(),
        "--symlink".into(),
        "usr/lib".into(),
        "/lib".into(),
        "--symlink".into(),
        "usr/lib64".into(),
        "/lib64".into(),
        "--symlink".into(),
        "usr/bin".into(),
        "/bin".into(),
        "--symlink".into(),
        "usr/sbin".into(),
        "/sbin".into(),
    ]);

    // /etc: whitelisted entries only, re-filtered against the exact list
    // so a probe cannot inject /etc/shadow. Never the whole directory:
    // when an essential entry is missing the selective binds still happen
    // (fail-closed) and a strong warning names the breakage.
    let etc_paths: Vec<PathBuf> = {
        let mut v: Vec<PathBuf> = probe
            .etc_paths
            .iter()
            .filter(|p| ETC_WHITELIST.iter().any(|w| p.as_path() == Path::new(w)))
            .cloned()
            .collect();
        v.sort();
        v.dedup();
        v
    };
    let etc_has = |p: &str| etc_paths.iter().any(|e| e == Path::new(p));
    if !etc_has("/etc/ssl") || !etc_has("/etc/passwd") {
        warnings.push(
            "essential /etc entries (ssl and/or passwd) not found on this host; \
             binding only the selective /etc whitelist anyway (never all of \
             /etc): TLS and user lookups inside may fail"
                .to_string(),
        );
    }
    // tmpfs mount point so the final --remount-ro has a mount to act on.
    bw.push("--tmpfs".into());
    bw.push("/etc".into());
    for path in &etc_paths {
        let dst = path.to_string_lossy().into_owned();
        // Hosts data only enters when the network does.
        if !req.net && dst == "/etc/hosts" {
            continue;
        }
        push_bind(bw, "--ro-bind", path, &dst);
    }
    if let Some(machine_id) = synthetic_machine_id(prof) {
        push_bind(bw, "--ro-bind", &machine_id, "/etc/machine-id");
    }
    if probe.opt {
        push_bind(bw, "--ro-bind", Path::new("/opt"), "/opt");
        warnings.push(
            "/opt is exposed read-only as a whole tree (vendor installs live \
             there); anything installed under /opt is readable by the program"
                .to_string(),
        );
    }

    bw.extend([
        "--proc".into(),
        "/proc".into(),
        "--dev".into(),
        "/dev".into(),
        "--tmpfs".into(),
        "/tmp".into(),
        "--tmpfs".into(),
        "/run".into(),
        "--tmpfs".into(),
        "/dev/shm".into(),
        "--dir".into(),
        "/run/sandbox-runtime".into(),
    ]);

    // DNS, after the /run tmpfs: resolv.conf usually symlinks into /run,
    // and a bind placed before the tmpfs would be covered by it. Only the
    // resolved file enters, and only when the network does.
    if req.net {
        match &probe.resolv_target {
            Some(target)
                if target.is_absolute()
                    && (target.starts_with("/run") || target.starts_with("/etc")) =>
            {
                push_bind(bw, "--ro-bind", target, "/etc/resolv.conf");
            }
            Some(target) => warnings.push(format!(
                "resolv.conf resolves to {}, outside /run and /etc; not \
                 binding it, DNS inside may fail",
                target.display()
            )),
            None => warnings.push(
                "network is on but no /etc/resolv.conf target was found; \
                 DNS inside may fail"
                    .to_string(),
            ),
        }
    }
    // The /etc directory bwrap creates for these binds is writable by
    // default; remount it read-only (after the resolv.conf bind) so
    // nothing can be added to /etc.
    bw.push("--remount-ro".into());
    bw.push("/etc".into());

    // Isolated, persistent per profile. The real home is never mounted.
    push_bind(bw, "--bind", &prof.join("home"), "/home/sandbox");
    push_bind(bw, "--bind", &prof.join("work"), "/work");
    // Working directory: the game folder for Proton titles (Steam
    // launches from the install dir; titles that load data relative
    // to cwd exit immediately from /work), /work otherwise. Only
    // sandbox-internal paths under /work or /home/sandbox are valid.
    let cwd = match &req.cwd {
        Some(cwd) => {
            let ok = (cwd == "/work"
                || cwd.starts_with("/work/")
                || cwd == "/home/sandbox"
                || cwd.starts_with("/home/sandbox/"))
                && !cwd.contains('\0')
                && !cwd.split('/').any(|part| part == "..");
            if !ok {
                return err(format!("invalid working directory: {cwd:?}"));
            }
            cwd.clone()
        }
        None => "/work".to_string(),
    };
    bw.push("--chdir".into());
    bw.push(cwd);

    // Cleared environment with a fixed allowlist. TERM/LANG are fixed
    // defaults (not inherited) so building stays deterministic; --env can
    // override both through the allowlist.
    bw.push("--clearenv".into());
    for (key, value) in [
        ("HOME", "/home/sandbox"),
        ("USER", "sandbox"),
        ("LOGNAME", "sandbox"),
        ("PATH", "/usr/local/bin:/usr/bin:/bin"),
        ("TERM", "xterm-256color"),
        ("LANG", "C.UTF-8"),
        ("XDG_CACHE_HOME", "/home/sandbox/.cache"),
        ("XDG_CONFIG_HOME", "/home/sandbox/.config"),
        ("XDG_DATA_HOME", "/home/sandbox/.local/share"),
        ("XDG_RUNTIME_DIR", "/run/sandbox-runtime"),
        ("SANDBOX_PROFILE", req.profile.as_str()),
    ] {
        push_env(bw, key, value);
    }
    Ok(())
}

/// Build the full `systemd-run` + `bwrap` argv for a run request.
///
/// Pure: validates everything up front (profile name, limits, bind
/// sources and destinations, env, Proton, command) and creates nothing
/// on disk, so `--print-cmd` and validation failures have no side
/// effects. It reads the filesystem only through `probe`, bind-source
/// canonicalization, existing-profile symlink checks and Proton
/// discovery, plus `$SANDBOX_PROTON_DIR` when Proton is requested
/// without an explicit directory. The printed command presupposes the
/// profile skeleton exists (`ensure_profile`); it does not create it.
///
/// Exposure summary: network off unless `req.net`; exactly one display
/// transport, chosen by session for native programs (Wayland session ->
/// Wayland socket, X11 session -> X11 socket, unknown -> Wayland first)
/// and X11-first for Proton, because Wine runs on XWayland (validated
/// with real Proton titles); GPU render nodes only, never KMS card
/// nodes; `/sys/dev` and `/sys/devices` read-only with a warning, never
/// all of `/sys` (its cgroup submount must not become reachable);
/// joystick nodes only, never evdev; no session D-Bus; `/etc` is always
/// the selective whitelist, never the whole directory.
///
/// IO bandwidth cgroup properties (IOReadBandwidthMax/IOWriteBandwidthMax)
/// are deliberately not set: unmeasured caps break Proton prefix creation
/// and shader-cache writes, and disk-fill protection needs a quota design,
/// not a guessed number. No seccomp filter is applied either.
pub fn build_command(
    base: &Path,
    req: &RunRequest,
    opts: &ExecOptions,
    host: &HostEnv,
    probe: &FsProbe,
) -> Result<BuiltCommand> {
    let validated = validate_request(base, req, opts, host)?;
    let mut ctx = BuildCtx {
        base,
        req,
        opts,
        host,
        probe,
        cpu: validated.cpu,
        mem: validated.mem,
        contained: validated.contained,
        warnings: validated.warnings,
        binds: validated.binds,
        extra_env: validated.extra_env,
        proton_dir: validated.proton_dir,
        steam_libs: validated.steam_libs,
        gui: validated.gui,
        audio: validated.audio,
        input: validated.input,
        unit: validated.unit,
        prof: validated.prof,
        argv: Vec::new(),
        bw: Vec::new(),
    };
    stage_scope(&mut ctx);
    stage_mounts(&mut ctx)?;
    stage_display(&mut ctx);
    stage_audio(&mut ctx);
    stage_input(&mut ctx)?;
    stage_user_binds(&mut ctx);
    stage_extra_env(&mut ctx);
    stage_proton(&mut ctx)?;
    stage_finish(&mut ctx);
    Ok(BuiltCommand {
        argv: ctx.argv,
        unit: ctx.unit,
        proton_dir: ctx.proton_dir,
        warnings: ctx.warnings,
    })
}
