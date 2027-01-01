//! Split from the former single-file executor; see `lib.rs`.

use super::{
    collect_host_dlls, find_gamescope, find_proton_with_base, fs, host_libs_state, parse_display,
    room, run_capture, stderr_of, wayland_socket_path, Command, HashSet, HostEnv, HostLibs,
    MetadataExt, Path, PathBuf, PermissionsExt, SessionKind, Stdio,
};

/// One doctor finding. `fix` names the package or action that resolves a
/// failure; it is empty when `ok`. `required` separates prerequisites for
/// any run (bwrap, systemd, cgroup delegation, user namespaces) from
/// optional surfaces (Proton, display, audio): a headless host without a
/// display is not a broken sandbox, so only required failures fail the
/// doctor exit code.
#[derive(Debug, Clone)]
pub struct DoctorCheck {
    pub name: String,
    pub ok: bool,
    pub detail: String,
    pub fix: String,
    pub required: bool,
}

pub(crate) fn check(name: &str, ok: bool, detail: String, fix: &str) -> DoctorCheck {
    check_req(name, ok, detail, fix, true)
}

pub(crate) fn check_opt(name: &str, ok: bool, detail: String, fix: &str) -> DoctorCheck {
    check_req(name, ok, detail, fix, false)
}

pub(crate) fn check_req(
    name: &str,
    ok: bool,
    detail: String,
    fix: &str,
    required: bool,
) -> DoctorCheck {
    DoctorCheck {
        name: name.to_string(),
        ok,
        detail,
        fix: if ok { String::new() } else { fix.to_string() },
        required,
    }
}

/// Doctor exit code: 1 only when a required check failed. Optional
/// failures (no display/audio/Proton on a headless host) are warnings.
pub fn doctor_exit_code(checks: &[DoctorCheck]) -> i32 {
    if checks.iter().any(|c| c.required && !c.ok) {
        1
    } else {
        0
    }
}

pub(crate) fn which(program: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(program);
        if let Ok(md) = fs::metadata(&candidate) {
            if md.is_file() && md.permissions().mode() & 0o111 != 0 {
                return Some(candidate);
            }
        }
    }
    None
}

/// Judge cgroup delegation from the root controller list and the user
/// slice's `cgroup.subtree_control`. Root availability alone is a false
/// positive: limits only apply when cpu/memory/pids are delegated into
/// the user manager's subtree. Pure, so it is unit-testable without the
/// host. `user_subtree` is None when the user slice could not be read
/// (no session): that is "unverified", reported as not ok.
pub(crate) fn evaluate_controllers(root: &str, user_subtree: Option<&str>) -> (bool, String) {
    let root_have: HashSet<&str> = root.split_whitespace().collect();
    let missing_root: Vec<&str> = ["cpu", "memory", "pids"]
        .into_iter()
        .filter(|c| !root_have.contains(c))
        .collect();
    if !missing_root.is_empty() {
        return (
            false,
            format!(
                "controllers missing at cgroup root: {}",
                missing_root.join(", ")
            ),
        );
    }
    match user_subtree {
        None => (
            false,
            "cpu, memory, pids exist at the cgroup root, but the user \
             slice subtree_control could not be read; delegation to the \
             user session is unverified"
                .to_string(),
        ),
        Some(subtree) => {
            let have: HashSet<&str> = subtree.split_whitespace().collect();
            let missing: Vec<&str> = ["cpu", "memory", "pids"]
                .into_iter()
                .filter(|c| !have.contains(c))
                .collect();
            if missing.is_empty() {
                (
                    true,
                    "cpu, memory, pids delegated to the user session".to_string(),
                )
            } else {
                (
                    false,
                    format!(
                        "controllers not delegated to the user session: {} \
                         (subtree_control: {})",
                        missing.join(", "),
                        subtree.trim()
                    ),
                )
            }
        }
    }
}

pub(crate) fn user_subtree_control() -> Option<String> {
    let uid = fs::metadata("/proc/self").map(|m| m.uid()).ok()?;
    // systemd layout: user.slice/user-<uid>.slice/user@<uid>.service is
    // where scopes live; its parent slice is the fallback.
    let candidates = [
        format!(
            "/sys/fs/cgroup/user.slice/user-{uid}.slice/user@{uid}.service/cgroup.subtree_control"
        ),
        format!("/sys/fs/cgroup/user.slice/user-{uid}.slice/cgroup.subtree_control"),
    ];
    candidates.iter().find_map(|p| fs::read_to_string(p).ok())
}

/// Check every prerequisite and name the fix for each failure. Creates
/// nothing: in particular no `doctor` profile (the Python doctor ran a
/// real sandbox run and left a profile behind). The user-namespace probe
/// runs `/bin/true` in a bwrap with the same namespace/capability flags
/// as a real run, without any profile bind.
pub fn doctor(base: &Path, host: &HostEnv) -> Vec<DoctorCheck> {
    let mut checks = Vec::new();

    for (tool, fix) in [
        ("bwrap", "install bubblewrap (sudo apt install bubblewrap)"),
        (
            "systemd-run",
            "install systemd (sudo apt install systemd) and log into a systemd user session",
        ),
        (
            "systemctl",
            "install systemd (sudo apt install systemd) and log into a systemd user session",
        ),
    ] {
        match which(tool) {
            Some(path) => checks.push(check(tool, true, path.display().to_string(), "")),
            None => checks.push(check(tool, false, "not found in PATH".to_string(), fix)),
        }
    }

    // cgroup v2 controllers delegated to the user session (not just
    // present at the root).
    let root_controllers =
        fs::read_to_string("/sys/fs/cgroup/cgroup.controllers").unwrap_or_default();
    let (ok, detail) = evaluate_controllers(&root_controllers, user_subtree_control().as_deref());
    checks.push(check(
        "cgroup v2 controllers",
        ok,
        detail,
        "boot with the unified cgroup v2 hierarchy and Delegate=yes for the user session (systemd default on Ubuntu 22.04+)",
    ));

    // User bus reachable (scopes live there). show-environment is read-only.
    match run_capture("systemctl", &["--user", "show-environment"]) {
        Ok(output) if output.status.success() => {
            checks.push(check("systemd user bus", true, "reachable".to_string(), ""))
        }
        Ok(output) => checks.push(check(
            "systemd user bus",
            false,
            format!("systemctl --user failed: {}", stderr_of(&output)),
            "log into a graphical session, or run: loginctl enable-linger $USER (SSH sessions often have no user bus)",
        )),
        Err(e) => checks.push(check(
            "systemd user bus",
            false,
            e.to_string(),
            "install systemd and log into a systemd user session",
        )),
    }

    // Unprivileged user namespaces actually usable, probed with the same
    // flags a real run uses (some kernels/AppArmor profiles disable them
    // even when bwrap is installed; a weaker probe would false-positive).
    let probe = Command::new("bwrap")
        .args([
            "--die-with-parent",
            "--new-session",
            "--unshare-user",
            "--unshare-pid",
            "--unshare-ipc",
            "--unshare-uts",
            "--unshare-cgroup",
            "--unshare-net",
            "--cap-drop",
            "ALL",
            "--hostname",
            "sandbox",
            "--ro-bind",
            "/usr",
            "/usr",
            "--symlink",
            "usr/lib",
            "/lib",
            "--symlink",
            "usr/lib64",
            "/lib64",
            "--symlink",
            "usr/bin",
            "/bin",
            "--symlink",
            "usr/sbin",
            "/sbin",
            "--proc",
            "/proc",
            "--dev",
            "/dev",
            "--tmpfs",
            "/tmp",
            "--tmpfs",
            "/run",
            "--clearenv",
            "/bin/true",
        ])
        .stdin(Stdio::null())
        .output();
    match probe {
        Ok(output) if output.status.success() => {
            checks.push(check("unprivileged user namespaces", true, "bwrap probe succeeded".to_string(), ""))
        }
        Ok(output) => checks.push(check(
            "unprivileged user namespaces",
            false,
            format!("bwrap probe failed: {}", stderr_of(&output)),
            "enable unprivileged user namespaces (sudo sysctl kernel.unprivileged_userns_clone=1; on Ubuntu 24.04+ check kernel.apparmor_restrict_unprivileged_userns)",
        )),
        Err(e) => checks.push(check(
            "unprivileged user namespaces",
            false,
            format!("cannot run bwrap: {e}"),
            "install bubblewrap (sudo apt install bubblewrap)",
        )),
    }

    // Proton discovery (explicit env override honored, invalid = failure).
    // Optional: native runs do not need it.
    let env_override = std::env::var("SANDBOX_PROTON_DIR").ok();
    match find_proton_with_base(None, env_override.as_deref(), &host.home, Some(base)) {
        Ok(dir) => checks.push(check_opt("Proton", true, dir.display().to_string(), "")),
        Err(e) => checks.push(check_opt(
            "Proton",
            false,
            e.to_string(),
            "use Proton setup in VaultPlay, install a Proton build in Steam (Settings > Compatibility), or set SANDBOX_PROTON_DIR to a Proton directory",
        )),
    }

    // Display transport. Optional (headless runs are legitimate). An X11
    // socket without a cookie is not "ok": the server may reject us.
    let x11_socket = host
        .display
        .as_deref()
        .and_then(parse_display)
        .map(|n| PathBuf::from(format!("/tmp/.X11-unix/X{n}")))
        .filter(|p| p.exists());
    let wayland_socket = wayland_socket_path(host)
        .map(|(p, _)| p)
        .filter(|p| p.exists());
    let cookie_ok = host
        .xauthority
        .as_ref()
        .map(|p| p.is_file())
        .unwrap_or(false);
    if let Some(socket) = &wayland_socket {
        if host.session == SessionKind::Wayland || x11_socket.is_none() {
            checks.push(check_opt(
                "display",
                true,
                format!("Wayland socket {}", socket.display()),
                "",
            ));
        } else if cookie_ok {
            checks.push(check_opt(
                "display",
                true,
                format!(
                    "X11 socket {} with cookie (Proton uses X11; native \
                     follows the session)",
                    x11_socket.as_deref().unwrap_or(Path::new("")).display()
                ),
                "",
            ));
        } else {
            checks.push(check_opt(
                "display",
                false,
                format!(
                    "X11 socket {} without an Xauthority cookie; Wayland \
                     socket {} also present",
                    x11_socket.as_deref().unwrap_or(Path::new("")).display(),
                    socket.display()
                ),
                "check XAUTHORITY / ~/.Xauthority, or run native programs on the Wayland socket",
            ));
        }
    } else if let Some(socket) = &x11_socket {
        if cookie_ok {
            checks.push(check_opt(
                "display",
                true,
                format!("X11 socket {} with cookie", socket.display()),
                "",
            ));
        } else {
            checks.push(check_opt(
                "display",
                false,
                format!(
                    "X11 socket {} found but no Xauthority cookie; the X \
                     server may reject the connection",
                    socket.display()
                ),
                "check XAUTHORITY / ~/.Xauthority in the graphical session",
            ));
        }
    } else {
        checks.push(check_opt(
            "display",
            false,
            "no X11 or Wayland socket found".to_string(),
            "run from a graphical session (DISPLAY or WAYLAND_DISPLAY must point at a live socket); headless runs do not need this",
        ));
    }

    // Audio sockets. Optional.
    let audio: Vec<&str> = ["pipewire-0", "pulse/native"]
        .into_iter()
        .filter(|name| host.runtime_dir.join(name).exists())
        .collect();
    if audio.is_empty() {
        checks.push(check_opt(
            "audio",
            false,
            "no PipeWire/Pulse socket in the runtime dir".to_string(),
            "start PipeWire/PulseAudio in the user session (systemctl --user start pipewire pipewire-pulse); runs without --audio do not need this",
        ));
    } else {
        checks.push(check_opt("audio", true, audio.join(", "), ""));
    }

    // Optional i386 host libs: informational, never a failure. A symlinked
    // component is reported, since runs refuse it.
    checks.push(check_opt(
        "i386 host libs",
        host_libs_state(base) != HostLibs::Symlinked,
        match host_libs_state(base) {
            HostLibs::Present => format!(
                "present at {}",
                base.join("host-libs/i386/libfreetype.so.6").display()
            ),
            HostLibs::Absent => "absent; 32-bit installers rely on Proton WoW64".to_string(),
            HostLibs::Symlinked => format!(
                "symlinked component under {}; Proton runs refuse it",
                base.join("host-libs").display()
            ),
        },
        "replace the symlink with the real provisioned directory",
    ));

    // Optional native Windows DLLs: copied into every Proton prefix
    // before launch. Informational; a symlinked component is an error
    // for actual runs, so doctor reports it with the fix.
    match collect_host_dlls(base) {
        Ok(dlls) => {
            let i386 = dlls.iter().filter(|d| d.target_rel.ends_with("syswow64")).count();
            let x86_64 = dlls.len() - i386;
            let detail = if dlls.is_empty() {
                format!(
                    "none under {} (optional: 32-bit DLLs in host-dlls/i386, 64-bit in host-dlls/x86_64)",
                    base.join("host-dlls").display()
                )
            } else {
                format!(
                    "{i386} i386, {x86_64} x86_64 under {}",
                    base.join("host-dlls").display()
                )
            };
            checks.push(check_opt("native host DLLs", true, detail, ""));
        }
        Err(e) => checks.push(check_opt(
            "native host DLLs",
            false,
            e.to_string(),
            "replace symlinks or non-directory entries under host-dlls with real directories and regular .dll files",
        )),
    }

    // Contained window mode (gamescope). Optional: only games set to
    // Contained need it, but it is the fix for focus-loss crashes.
    match find_gamescope(base) {
        Some(gamescope) => checks.push(check_opt(
            "contained window (gamescope)",
            true,
            gamescope.host_path.display().to_string(),
            "",
        )),
        None => checks.push(check_opt(
            "contained window (gamescope)",
            false,
            "gamescope not found; contained window mode is unavailable".to_string(),
            "install gamescope and Xwayland (sudo apt install gamescope xwayland)",
        )),
    }

    // EasyTier rooms (Open to world). Informational: provisioning
    // happens on first use, the permission grant is one-time.
    let (ok, detail, fix) = room::room_doctor_detail(base);
    checks.push(check_opt("multiplayer room", ok, detail, fix));

    checks
}
