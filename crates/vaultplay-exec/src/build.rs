//! Split from the former single-file executor; see `lib.rs`.

use super::*;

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
    candidates.push(PathBuf::from("/app/bin/vaultplay-room-helper"));
    // No PATH fallback: a PATH entry must not substitute the
    // helper that carries (or will carry) CAP_NET_RAW.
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

#[allow(unused_variables)] // stages destructure the whole BuildCtx
fn stage_display(ctx: &mut BuildCtx) {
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
    // ---- GUI: exactly one display transport ----
    if gui {
        let x11 = host
            .display
            .as_deref()
            .and_then(parse_display)
            .and_then(|n| {
                let socket = PathBuf::from(format!("/tmp/.X11-unix/X{n}"));
                if probe.x11_sockets.contains(&socket) {
                    Some((n, socket))
                } else {
                    None
                }
            });
        let wayland = if probe.wayland_socket_exists {
            wayland_socket_path(host)
        } else {
            None
        };
        if contained.is_some() {
            // Only gamescope's nested Xwayland socket enters; the host
            // display socket does not. The display number is chosen by
            // gamescope at runtime, hence the placeholders the helper
            // substitutes before exec'ing systemd-run/bwrap.
            push_bind(
                bw,
                "--bind",
                Path::new(CONTAINED_SOCKET_TOKEN),
                CONTAINED_SOCKET_TOKEN,
            );
            push_env(bw, "DISPLAY", CONTAINED_DISPLAY_TOKEN);
            if let (Some(cookie), true) = (&host.xauthority, probe.xauthority_exists) {
                let canonical = fs::canonicalize(cookie).unwrap_or_else(|_| cookie.clone());
                if path_within(&canonical, &host.home) || path_within(&canonical, &host.runtime_dir)
                {
                    push_bind(bw, "--ro-bind", cookie, "/home/sandbox/.Xauthority");
                    push_env(bw, "XAUTHORITY", "/home/sandbox/.Xauthority");
                }
            }
        } else {
            // Proton/Wine runs on XWayland, so Proton keeps X11 first (an
            // explicit, documented choice). Native programs follow the
            // session; unknown sessions prefer the safer Wayland socket.
            let prefer_x11 = req.proton || host.session == SessionKind::X11;
            let use_x11 = match (&x11, &wayland) {
                (Some(_), Some(_)) => prefer_x11,
                (Some(_), None) => true,
                _ => false,
            };
            if use_x11 {
                let (n, socket) = x11.expect("use_x11 implies x11 present");
                // Single socket only, never the whole /tmp/.X11-unix directory,
                // and no Wayland socket alongside it.
                push_bind(bw, "--bind", &socket, &format!("/tmp/.X11-unix/X{n}"));
                push_env(bw, "DISPLAY", &format!(":{n}"));
                warnings.push(
                    "X11 transport exposed: X11 clients can observe and inject input \
                 into other X11 windows"
                        .to_string(),
                );
                let cookie = match (&host.xauthority, probe.xauthority_exists) {
                    (Some(cookie), true) => {
                        // The cookie must be a plain file under the real home
                        // or the runtime dir; anything else (e.g. an
                        // XAUTHORITY pointing at a system file) is refused.
                        let canonical = fs::canonicalize(cookie).unwrap_or_else(|_| cookie.clone());
                        if path_within(&canonical, &host.home)
                            || path_within(&canonical, &host.runtime_dir)
                        {
                            Some(cookie.clone())
                        } else {
                            warnings.push(format!(
                                "Xauthority cookie {} is outside the home and \
                             runtime directories; not binding it",
                                cookie.display()
                            ));
                            None
                        }
                    }
                    _ => None,
                };
                match cookie {
                    Some(cookie) => {
                        // Only this cookie file, read-only; nothing else from
                        // the real home. A symlinked destination was already
                        // refused by validate_spawn_paths.
                        push_bind(bw, "--ro-bind", &cookie, "/home/sandbox/.Xauthority");
                        push_env(bw, "XAUTHORITY", "/home/sandbox/.Xauthority");
                    }
                    None => warnings.push(
                        "X11 transport without an Xauthority cookie: the X server \
                     may reject the connection"
                            .to_string(),
                    ),
                }
            } else if let Some((socket, name)) = wayland {
                let dst = format!("/run/sandbox-runtime/{name}");
                push_bind(bw, "--bind", &socket, &dst);
                push_env(bw, "WAYLAND_DISPLAY", &name);
            } else {
                warnings.push(
                    "GUI requested but no display transport found (no local X11 socket, \
                 no Wayland socket); the program will run without a display"
                        .to_string(),
                );
            }
        }

        // GPU: render nodes only. KMS card* nodes can modeset and capture
        // the framebuffer under seat ACLs, so they never enter.
        let mut render_nodes: Vec<&PathBuf> = probe
            .dri_render_nodes
            .iter()
            .filter(|p| is_render_node(p))
            .collect();
        render_nodes.sort();
        render_nodes.dedup();
        if !render_nodes.is_empty() {
            bw.push("--dir".into());
            bw.push("/dev/dri".into());
            for node in &render_nodes {
                let dst = node.to_string_lossy().into_owned();
                push_bind(bw, "--dev-bind", node, &dst);
            }
        }
        // Enumerated NVIDIA nodes only (see is_nvidia_node).
        let mut nvidia_nodes: Vec<&PathBuf> = probe
            .nvidia_nodes
            .iter()
            .filter(|p| is_nvidia_node(p))
            .collect();
        nvidia_nodes.sort();
        nvidia_nodes.dedup();
        for node in &nvidia_nodes {
            let dst = node.to_string_lossy().into_owned();
            push_bind(bw, "--dev-bind", node, &dst);
        }
        if render_nodes.is_empty() && nvidia_nodes.is_empty() {
            warnings.push(
                "GUI requested but no GPU render node found (/dev/dri/renderD* \
                 or NVIDIA); rendering will fall back to software"
                    .to_string(),
            );
        }
        // Mesa/NVIDIA/Vulkan enumerate devices via sysfs. Only the device
        // trees, read-only: all of /sys would also expose /sys/fs/cgroup,
        // whose submounts may not inherit read-only and could let a game
        // loosen its own limits. /sys/devices still leaks hardware
        // serials/identifiers; that is warned, not hidden.
        if probe.sys_dev {
            push_bind(bw, "--ro-bind", Path::new("/sys/dev"), "/sys/dev");
        }
        if probe.sys_devices {
            push_bind(bw, "--ro-bind", Path::new("/sys/devices"), "/sys/devices");
            warnings.push(
                "/sys/devices is exposed read-only for GPU enumeration; it \
                 leaks hardware identifiers (serials, topology)"
                    .to_string(),
            );
        }
        if probe.proc_driver_nvidia && !nvidia_nodes.is_empty() {
            push_bind(
                bw,
                "--ro-bind",
                Path::new("/proc/driver/nvidia"),
                "/proc/driver/nvidia",
            );
        }
    }
}

#[allow(unused_variables)] // stages destructure the whole BuildCtx
fn stage_audio(ctx: &mut BuildCtx) {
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
    // ---- audio: one sound-server socket, capture included ----
    // Prefer the Pulse socket (Wine and most games speak Pulse; on
    // PipeWire systems pulse/native is pipewire-pulse). Binding both
    // PipeWire and Pulse doubles the capture surface for no gain.
    if audio {
        let chosen = ["pulse/native", "pipewire-0"]
            .into_iter()
            .find(|name| probe.audio_sockets.iter().any(|s| s == name));
        match chosen {
            Some(name) => {
                let socket = host.runtime_dir.join(name);
                let dst = format!("/run/sandbox-runtime/{name}");
                if let Some(parent) = Path::new(&dst).parent() {
                    bw.push("--dir".into());
                    bw.push(parent.to_string_lossy().into_owned());
                }
                push_bind(bw, "--bind", &socket, &dst);
                warnings.push(format!(
                    "audio socket exposed ({name}): the program can capture \
                     the microphone and monitor other audio sources, not \
                     just play sound"
                ));
            }
            None => warnings.push("audio requested but no PipeWire/Pulse socket found".to_string()),
        }
    }
}

#[allow(unused_variables)] // stages destructure the whole BuildCtx
fn stage_input(ctx: &mut BuildCtx) -> Result<()> {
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
    // ---- input devices ----
    // Default (non-explicit): every joystick node, plus any evdev
    // node explicitly assigned to this instance (single-instance
    // split-screen keeps every controller and adds its assigned
    // keyboard/mouse). Explicit per-instance assignment binds
    // exactly the detected nodes the user dragged onto that instance
    // in Multiplayer, including evdev-only Bluetooth pads and, only
    // by that explicit choice, a keyboard/mouse node.
    if input {
        if req.input_devices.is_empty() && req.input_devices_explicit {
            warnings.push(
                "no input device assigned to this instance in the Multiplayer popup; \
                 keyboard and mouse still follow window focus if that seat is assigned"
                    .to_string(),
            );
        } else if !req.input_devices_explicit {
            let mut joysticks: Vec<PathBuf> = probe
                .joysticks
                .iter()
                .filter(|p| is_joystick_node(p))
                .cloned()
                .collect();
            for device in &req
                .input_devices
                .iter()
                .flat_map(|token| expand_input_token(token))
                .collect::<Vec<_>>()
            {
                let name = device.strip_prefix("/dev/input/").unwrap_or("");
                let valid = (is_joystick_name(name)
                    || (name.starts_with("event")
                        && name[5..].bytes().all(|b| b.is_ascii_digit())
                        && name.len() > 5))
                    && !name.contains('/');
                if !valid {
                    return err(format!(
                        "invalid input device {device:?}: expected /dev/input/js<N> or /dev/input/event<N>"
                    ));
                }
                if name.starts_with("event") {
                    warnings.push(format!(
                        "evdev node {device} exposed by explicit assignment; \
                         if it is a keyboard, the game can read keys typed outside its window"
                    ));
                }
                joysticks.push(PathBuf::from(device));
            }
            joysticks.sort();
            joysticks.dedup();
            if joysticks.is_empty() {
                warnings.push(
                    "input requested but no joystick node (/dev/input/js*) found; \
                     controllers will not work (assign one per instance in the \
                     game's Multiplayer popup, including Bluetooth gamepads)"
                        .to_string(),
                );
            } else {
                bw.push("--dir".into());
                bw.push("/dev/input".into());
                for dev in &joysticks {
                    let dst = dev.to_string_lossy().into_owned();
                    push_bind(bw, "--dev-bind", dev, &dst);
                }
            }
        } else {
            // Per-instance assignment: exactly the nodes the user
            // picked for this instance enter the sandbox, so two
            // instances never fight over the same controller. An
            // evdev node is allowed only by this explicit choice.
            bw.push("--dir".into());
            bw.push("/dev/input".into());
            for device in &req
                .input_devices
                .iter()
                .flat_map(|token| expand_input_token(token))
                .collect::<Vec<_>>()
            {
                let name = device.strip_prefix("/dev/input/").unwrap_or("");
                let valid = (is_joystick_name(name)
                    || (name.starts_with("event")
                        && name[5..].bytes().all(|b| b.is_ascii_digit())
                        && name.len() > 5))
                    && !name.contains('/');
                if !valid {
                    return err(format!(
                        "invalid input device {device:?}: expected /dev/input/js<N> or /dev/input/event<N>"
                    ));
                }
                if name.starts_with("event") {
                    warnings.push(format!(
                        "evdev node {device} exposed by explicit per-instance assignment; \
                         if it is a keyboard, the game can read keys typed outside its window"
                    ));
                }
                push_bind(bw, "--dev-bind", Path::new(device), device);
            }
        }
    }
    Ok(())
}

#[allow(unused_variables)] // stages destructure the whole BuildCtx
fn stage_user_binds(ctx: &mut BuildCtx) {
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
    // ---- user binds, after the internal ones ----
    for (src, dst, writable) in binds.iter() {
        push_bind(bw, if *writable { "--bind" } else { "--ro-bind" }, src, dst);
    }

    if contained.is_some() {
        warnings.push(
            "contained window: gamescope owns the game's display, so host focus loss/minimize does not deactivate the game device"
                .to_string(),
        );
    }
}

#[allow(unused_variables)] // stages destructure the whole BuildCtx
fn stage_extra_env(ctx: &mut BuildCtx) {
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
    // ---- extra env first; protected Proton env overwrites after ----
    // validate_env_key already rejects protected keys; applying extra env
    // before the executor's own values is defense in depth.
    for (key, value) in extra_env.iter() {
        push_env(bw, key, value);
    }
}

#[allow(unused_variables)] // stages destructure the whole BuildCtx
fn stage_proton(ctx: &mut BuildCtx) -> Result<()> {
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
    // ---- Proton ----
    if let Some(dir) = &proton_dir {
        push_bind(bw, "--ro-bind", dir, "/proton");
        // Proton validates the game-drive library: the install path must
        // end in "steamapps", its parent must be writable and on the same
        // device. /work is the profile bind, so this layout passes; bind
        // the game at GAME_BIND_DST (or anywhere under /work).
        let game_bound = binds.iter().any(|(_, dst, _)| {
            dst == GAME_BIND_DST
                || GAME_BIND_DST.starts_with(&format!("{dst}/"))
                || dst.starts_with(&format!("{GAME_BIND_DST}/"))
        });
        if !game_bound {
            warnings.push(format!(
                "no bind at {GAME_BIND_DST}: STEAM_COMPAT_INSTALL_PATH \
                 points at the empty profile game directory; bind the game \
                 there (or install it inside the profile) or Proton may \
                 refuse to launch"
            ));
        }
        if req.network_mode == "room" {
            warnings.push(
                "network mode is room: the EasyTier room sidecar must be \
                 running (Open to world) or only LAN/localhost peers are reachable"
                    .to_string(),
            );
        }
        // Loader errors must reach the game log: Proton silences Wine
        // by default, which also blinds missing-DLL detection. Default
        // to err level unless the user set WINEDEBUG explicitly.
        if !extra_env.iter().any(|(k, _)| k == "WINEDEBUG") {
            push_env(bw, "WINEDEBUG", "+err");
        }
        for (key, value) in [
            ("STEAM_COMPAT_DATA_PATH", "/home/sandbox/proton-compat"),
            (
                "STEAM_COMPAT_CLIENT_INSTALL_PATH",
                "/home/sandbox/steam-client",
            ),
            ("STEAM_COMPAT_INSTALL_PATH", GAME_BIND_DST),
            ("STEAM_COMPAT_LIBRARY_PATHS", "/work/steamapps"),
            (
                "STEAM_COMPAT_APP_ID",
                &req.steam_bridge_app_id
                    .map(|id| id.to_string())
                    .unwrap_or_else(|| "0".to_string()),
            ),
            ("WINEPREFIX", "/home/sandbox/proton-compat/pfx"),
            // WoW64: 32-bit .exe runs on 64-bit Wine unix libs, so amd64
            // libfreetype loads; without it Wine wants i386 FreeType,
            // absent on hosts without the i386 architecture enabled.
            ("PROTON_USE_WOW64", "1"),
        ] {
            push_env(bw, key, value);
        }
        if let Some(app_id) = req.steam_bridge_app_id {
            for (src, dst) in steam_libs.iter() {
                push_bind(bw, "--ro-bind", src, dst);
            }
            push_env(bw, "SteamAppId", &app_id.to_string());
            push_env(bw, "SteamGameId", &app_id.to_string());
        }
        // 32-bit Wine (old setup.exe) dlopens libfreetype.so.6; Ubuntu
        // without the i386 arch only ships amd64. Provisioned i386 libs
        // live in <base>/host-libs/i386 (extracted .debs, nothing installed
        // system-wide) and are mounted read-only. LD_LIBRARY_PATH is set
        // only inside this sandbox, never inherited from the host. The
        // probe cross-checks the default base; the bind itself always
        // comes from the base this command actually uses, and a symlinked
        // component is refused rather than followed.
        match host_libs_state(base) {
            HostLibs::Present => {
                if !probe.host_libs_i386 {
                    warnings.push(
                        "i386 host libs present under this base but not under \
                         the probe's default base; binding this base's copy"
                            .to_string(),
                    );
                }
                push_bind(
                    bw,
                    "--ro-bind",
                    &base.join("host-libs/i386"),
                    "/sandbox-libs/i386",
                );
                push_env(bw, "LD_LIBRARY_PATH", "/sandbox-libs/i386");
                warnings.push(
                    "LD_LIBRARY_PATH set inside the sandbox to the provisioned \
                     i386 host libs (/sandbox-libs/i386)"
                        .to_string(),
                );
            }
            HostLibs::Symlinked => {
                return err(format!(
                    "i386 host libs under {} contain a symlink; refusing to \
                     put a followed link on LD_LIBRARY_PATH",
                    base.join("host-libs").display()
                ));
            }
            HostLibs::Absent => {
                if probe.host_libs_i386 {
                    warnings.push(
                        "probe reported i386 host libs under the default base, \
                         but none exist under this base; 32-bit installers \
                         rely on Proton WoW64"
                            .to_string(),
                    );
                }
            }
        }
    }
    Ok(())
}

#[allow(unused_variables)] // stages destructure the whole BuildCtx
fn stage_finish(ctx: &mut BuildCtx) {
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
    argv.extend(std::mem::take(bw));
    argv.push("--".into());
    if proton_dir.is_some() && opts.wrap_proton {
        argv.push("/proton/proton".into());
        argv.push("run".into());
    }
    argv.extend(req.command.iter().cloned());

    if let Some((gamescope, (width, height), helper)) = &contained {
        // Gamescope runs outside the sandbox (it needs the host DRM
        // primary node; the game must never see a KMS card node). Its
        // outer SDL window can lose focus or minimize without the game
        // seeing WM_ACTIVATEAPP(FALSE)/device-lost, because the game
        // stays fullscreen on gamescope's nested Xwayland display.
        // The helper substitutes the nested DISPLAY/socket into the
        // bwrap argv, then execs it inside the systemd scope.
        let mut outer: Vec<String> = vec!["/usr/bin/env".into(), "SDL_VIDEODRIVER=x11".into()];
        if let Some(lib) = &gamescope.library_path {
            outer.push(format!("LD_LIBRARY_PATH={lib}"));
        }
        if let Some(prefix) = &gamescope.path_prefix {
            let inherited = std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".to_string());
            outer.push(format!("PATH={prefix}:{inherited}"));
        }
        outer.extend([
            gamescope.host_path.to_string_lossy().into_owned(),
            "-W".into(),
            width.to_string(),
            "-H".into(),
            height.to_string(),
            "-w".into(),
            width.to_string(),
            "-h".into(),
            height.to_string(),
            "--backend".into(),
            "sdl".into(),
            "--force-windows-fullscreen".into(),
            "--nested-unfocused-refresh".into(),
            "30".into(),
            "--scaler".into(),
            "fit".into(),
            "--".into(),
            "/usr/bin/env".into(),
            "-u".into(),
            "SDL_VIDEODRIVER".into(),
            "-u".into(),
            "LD_LIBRARY_PATH".into(),
            helper.to_string_lossy().into_owned(),
            "contained-exec".into(),
            "--".into(),
        ]);
        outer.extend(std::mem::take(argv));
        *argv = outer;
    }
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
