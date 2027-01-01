use super::*;
use std::sync::atomic::{AtomicU64, Ordering};
use vaultplay_core::Bind;

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn temp_base(tag: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    std::env::temp_dir().join(format!(
        "vaultplay-exec-test-{tag}-{}-{nanos}-{n}",
        std::process::id()
    ))
}

fn host() -> HostEnv {
    HostEnv {
        home: PathBuf::from("/home/tester"),
        runtime_dir: PathBuf::from("/run/user/1000"),
        wayland_display: None,
        display: None,
        xauthority: None,
        session: SessionKind::Unknown,
    }
}

fn req() -> RunRequest {
    RunRequest {
        profile: "game".to_string(),
        cpu: "200%".to_string(),
        mem: "4G".to_string(),
        pids: 512,
        net: false,
        network_mode: "off".to_string(),
        proton: false,
        binds: Vec::new(),
        command: vec!["/bin/true".to_string()],
        cwd: None,
        input_devices: Vec::new(),
        input_devices_explicit: false,
        extra_env: Vec::new(),
        window_mode: "default".to_string(),
        window_resolution: "1280x720".to_string(),
        steam_bridge_app_id: None,
    }
}

fn probe_with_etc() -> FsProbe {
    FsProbe {
        etc_paths: vec![PathBuf::from("/etc/ssl"), PathBuf::from("/etc/passwd")],
        ..FsProbe::default()
    }
}

fn argv_contains(argv: &[String], needle: &str) -> bool {
    argv.iter().any(|a| a == needle)
}

fn argv_has_pair(argv: &[String], first: &str, second: &str) -> bool {
    argv.windows(2).any(|w| w[0] == first && w[1] == second)
}

#[test]
fn bind_dst_bypasses_are_denied() {
    for dst in [
        "//etc",
        "/./etc",
        "/work/../etc",
        "/etc/",
        "/etc/ssl",
        "/",
        "/home/sandbox",
        "//home/sandbox",
        "/work",
        "/work/",
        "/sandbox-libs",
        "/sandbox-libs/i386",
        "/usr/local",
        "/dev/dri",
        "/proton",
        "/tmp/x",
        "/run/user/1000",
        "relative/path",
        "",
    ] {
        assert!(
            validate_bind_dst(dst).is_err(),
            "expected denial for {dst:?}"
        );
    }
}

#[test]
fn bind_dst_allowed_paths_normalize() {
    assert_eq!(
        validate_bind_dst("/work/game").expect("work game"),
        "/work/game"
    );
    assert_eq!(
        validate_bind_dst("/work//game/").expect("normalize"),
        "/work/game"
    );
    assert_eq!(
        validate_bind_dst("/work/steamapps/common/game").expect("game dst"),
        "/work/steamapps/common/game"
    );
    assert_eq!(
        validate_bind_dst("/data/./mods/../mods").expect("dotdot inside"),
        "/data/mods"
    );
    assert_eq!(validate_bind_dst("/games").expect("top level"), "/games");
}

#[test]
fn env_allowlist_and_denylist() {
    for key in [
        "LANG",
        "LC_ALL",
        "TZ",
        "TERM",
        "COLORTERM",
        "NO_COLOR",
        "MANGOHUD",
        "MANGOHUD_CONFIG",
        "DXVK_HUD",
        "VKD3D_CONFIG",
        "WINEDEBUG",
        "WINEDLLOVERRIDES",
        "SDL_VIDEODRIVER",
        "__GL_SYNC_TO_VBLANK",
        "VK_LOADER_DEBUG",
        "MESA_GL_VERSION_OVERRIDE",
        "RADV_PERFTEST",
        "ANV_QUEUE_THREAD",
        "LIBVA_DRIVER_NAME",
        "PROTON_LOG",
        "PROTON_ENABLE_NVAPI",
    ] {
        assert!(validate_env_key(key).is_ok(), "expected allow for {key}");
    }
    for key in [
        "HOME",
        "PATH",
        "LD_PRELOAD",
        "LD_AUDIT",
        "LD_LIBRARY_PATH",
        "XAUTHORITY",
        "XDG_RUNTIME_DIR",
        "STEAM_COMPAT_DATA_PATH",
        "STEAM_COMPAT_INSTALL_PATH",
        "WINEPREFIX",
        "DBUS_SESSION_BUS_ADDRESS",
        "DISPLAY",
        "WAYLAND_DISPLAY",
        "SSLKEYLOGFILE",
        "PROTON_USE_WOW64",
        "SANDBOX_PROFILE",
        "FOO",
        "AWS_SECRET_ACCESS_KEY",
        "1BAD",
        "",
    ] {
        assert!(validate_env_key(key).is_err(), "expected denial for {key}");
    }
}

#[test]
fn profile_name_validation() {
    for name in ["a", "game", "my-game_1.2", "A9"] {
        assert!(
            validate_profile_name(name).is_ok(),
            "expected ok for {name}"
        );
    }
    for name in [
        "", "-game", ".game", "ga..me", "game.", "ga me", "ga/me", "../etc",
    ] {
        assert!(
            validate_profile_name(name).is_err(),
            "expected denial for {name:?}"
        );
    }
    assert!(validate_profile_name(&"a".repeat(64)).is_ok());
    assert!(validate_profile_name(&"a".repeat(65)).is_err());
}

#[test]
fn build_command_is_pure_and_isolated_by_default() {
    let base = temp_base("pure");
    let built = build_command(
        &base,
        &req(),
        &ExecOptions::default(),
        &host(),
        &probe_with_etc(),
    )
    .expect("build");
    assert!(!base.exists(), "build_command must not create the base dir");
    assert!(argv_contains(&built.argv, "--unshare-net"));
    assert!(argv_contains(&built.argv, "CPUQuota=200%"));
    assert!(argv_contains(&built.argv, "MemoryMax=4G"));
    assert!(argv_contains(&built.argv, "MemorySwapMax=0"));
    assert!(argv_contains(&built.argv, "TasksMax=512"));
    assert!(argv_has_pair(&built.argv, "--cap-drop", "ALL"));
    assert!(argv_has_pair(&built.argv, "--ro-bind", "/etc/ssl"));
    assert!(
        !argv_has_pair(&built.argv, "--ro-bind", "/etc"),
        "selective /etc expected"
    );
    assert!(built.unit.starts_with("sandbox-game-") && built.unit.ends_with(".scope"));
    assert!(built.proton_dir.is_none());
}

#[test]
fn build_command_etc_missing_essential_is_selective_and_warns() {
    let base = temp_base("etc-fallback");
    let built = build_command(
        &base,
        &req(),
        &ExecOptions::default(),
        &host(),
        &FsProbe::default(),
    )
    .expect("build");
    // Fail-closed: never the whole /etc, even with an empty probe.
    assert!(
        !argv_has_pair(&built.argv, "--ro-bind", "/etc"),
        "whole /etc must never be bound: {:?}",
        built.argv
    );
    assert!(built.warnings.iter().any(|w| w.contains("/etc")));
}

#[test]
fn build_command_validates_limits_and_binds() {
    let base = temp_base("validate");
    let mut bad_pids = req();
    bad_pids.pids = 4;
    assert!(build_command(
        &base,
        &bad_pids,
        &ExecOptions::default(),
        &host(),
        &probe_with_etc()
    )
    .is_err());
    let mut huge_mem = req();
    huge_mem.mem = "999999G".to_string();
    assert!(build_command(
        &base,
        &huge_mem,
        &ExecOptions::default(),
        &host(),
        &probe_with_etc()
    )
    .is_err());
    let mut bad_bind = req();
    bad_bind.binds = vec![Bind {
        src: PathBuf::from("/usr"),
        dst: "//etc".to_string(),
        writable: false,
    }];
    assert!(build_command(
        &base,
        &bad_bind,
        &ExecOptions::default(),
        &host(),
        &probe_with_etc()
    )
    .is_err());
    let mut missing_src = req();
    missing_src.binds = vec![Bind {
        src: base.join("nope"),
        dst: "/work/game".to_string(),
        writable: false,
    }];
    assert!(build_command(
        &base,
        &missing_src,
        &ExecOptions::default(),
        &host(),
        &probe_with_etc()
    )
    .is_err());
    let mut empty_cmd = req();
    empty_cmd.command = Vec::new();
    assert!(build_command(
        &base,
        &empty_cmd,
        &ExecOptions::default(),
        &host(),
        &probe_with_etc()
    )
    .is_err());
    let bad_env = ExecOptions {
        extra_env: vec![("LD_PRELOAD".to_string(), "/tmp/x.so".to_string())],
        ..ExecOptions::default()
    };
    assert!(build_command(&base, &req(), &bad_env, &host(), &probe_with_etc()).is_err());
}

#[test]
fn gui_exposes_exactly_one_transport() {
    let base = temp_base("transport");
    // X11 session with both available: X11 wins, Wayland stays out.
    let mut h = host();
    h.session = SessionKind::X11;
    h.display = Some(":0".to_string());
    h.wayland_display = Some("wayland-0".to_string());
    let mut probe = probe_with_etc();
    probe.x11_sockets = vec![PathBuf::from("/tmp/.X11-unix/X0")];
    probe.wayland_socket_exists = true;
    let opts = ExecOptions {
        gui: true,
        ..ExecOptions::default()
    };
    let built = build_command(&base, &req(), &opts, &h, &probe).expect("build x11");
    assert!(argv_contains(&built.argv, "/tmp/.X11-unix/X0"));
    assert!(!argv_contains(&built.argv, "WAYLAND_DISPLAY"));
    assert!(!built.argv.iter().any(|a| a.contains("wayland-0")));

    // No X11 socket: Wayland only, no DISPLAY.
    probe.x11_sockets = Vec::new();
    let built = build_command(&base, &req(), &opts, &h, &probe).expect("build wayland");
    assert!(argv_contains(&built.argv, "WAYLAND_DISPLAY"));
    assert!(!argv_contains(&built.argv, "DISPLAY"));
    assert!(!built.argv.iter().any(|a| a.contains(".X11-unix")));
}

#[test]
fn gpu_render_nodes_only() {
    let base = temp_base("gpu");
    let mut probe = probe_with_etc();
    probe.dri_render_nodes = vec![
        PathBuf::from("/dev/dri/card0"),
        PathBuf::from("/dev/dri/renderD128"),
    ];
    probe.nvidia_nodes = vec![
        PathBuf::from("/dev/nvidia0"),
        PathBuf::from("/dev/nvidiactl"),
        PathBuf::from("/dev/nvidia-uvm"),
        PathBuf::from("/dev/nvidia-modeset"),
    ];
    probe.sys_dev = true;
    probe.sys_devices = true;
    let opts = ExecOptions {
        gui: true,
        ..ExecOptions::default()
    };
    let built = build_command(&base, &req(), &opts, &host(), &probe).expect("build");
    assert!(argv_contains(&built.argv, "/dev/dri/renderD128"));
    assert!(!argv_contains(&built.argv, "/dev/dri/card0"));
    assert!(argv_contains(&built.argv, "/dev/nvidia0"));
    // Modeset is required for NVIDIA Vulkan enumeration in-sandbox.
    assert!(argv_contains(&built.argv, "/dev/nvidia-modeset"));
    assert!(argv_contains(&built.argv, "/dev/nvidia-uvm"));
    assert!(argv_contains(&built.argv, "/dev/nvidia-modeset"));
    assert!(argv_has_pair(&built.argv, "--ro-bind", "/sys/dev"));
    assert!(argv_has_pair(&built.argv, "--ro-bind", "/sys/devices"));
    assert!(!argv_has_pair(&built.argv, "--ro-bind", "/sys"));
    assert!(!built.argv.iter().any(|a| a.contains("/sys/fs/cgroup")));
}

#[test]
fn proton_explicit_invalid_is_an_error() {
    let base = temp_base("proton-invalid");
    let missing = base.join("NotProton");
    let err = find_proton(Some(&missing), None, Path::new("/home/tester"))
        .expect_err("explicit invalid proton must error");
    assert!(
        err.to_string().contains("NotProton"),
        "error names the path: {err}"
    );
    // Even when a valid build could be auto-discovered, no fallback.
    let err = find_proton(None, Some("/nonexistent/Proton"), Path::new("/home/tester"))
        .expect_err("env invalid proton must error");
    assert!(err.to_string().contains("SANDBOX_PROTON_DIR"), "{err}");
}

#[test]
fn proton_auto_discovery_picks_newest() {
    let home = temp_base("proton-home");
    let older = home.join(".local/share/Steam/compatibilitytools.d/Older");
    let newer = home.join(".local/share/Steam/steamapps/common/Proton - Experimental");
    for dir in [&older, &newer] {
        fs::create_dir_all(dir).expect("mkdir proton");
        let bin = dir.join("proton");
        fs::write(&bin, "#!/bin/sh\n").expect("write proton");
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).expect("chmod proton");
    }
    // Make the second build strictly newer.
    std::thread::sleep(std::time::Duration::from_millis(20));
    let bin = newer.join("proton");
    fs::write(&bin, "#!/bin/sh\n# newer\n").expect("rewrite proton");
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).expect("chmod proton");
    let found = find_proton(None, None, &home).expect("discover");
    assert_eq!(found, newer);
    // Per-game selection lists every build newest-first, and an
    // aliased Steam base does not duplicate the same build.
    let alias = home.join(".steam/root");
    fs::create_dir_all(alias.parent().unwrap()).expect("mkdir alias parent");
    std::os::unix::fs::symlink(home.join(".local/share/Steam"), &alias).expect("alias steam base");
    assert_eq!(discover_proton_builds(&home, None), vec![newer, older]);
    let _ = fs::remove_dir_all(&home);
}

#[test]
fn proton_build_wraps_and_sets_protected_env() {
    let base = temp_base("proton-build");
    let proton = base.join("FakeProton");
    fs::create_dir_all(&proton).expect("mkdir fake proton");
    let bin = proton.join("proton");
    fs::write(&bin, "#!/bin/sh\n").expect("write fake proton");
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).expect("chmod fake proton");

    let mut r = req();
    r.proton = true;
    r.cpu = "400%".to_string();
    r.mem = "8G".to_string();
    r.pids = 1024;
    r.command = vec!["/work/game/Game.exe".to_string()];
    let opts = ExecOptions {
        proton_dir: Some(proton.clone()),
        ..ExecOptions::default()
    };
    let built = build_command(&base, &r, &opts, &host(), &probe_with_etc()).expect("build proton");
    assert_eq!(built.proton_dir.as_deref(), Some(proton.as_path()));
    assert!(argv_has_pair(
        &built.argv,
        "--ro-bind",
        &proton.to_string_lossy()
    ));
    assert!(argv_contains(&built.argv, "STEAM_COMPAT_DATA_PATH"));
    assert!(argv_contains(&built.argv, "/home/sandbox/proton-compat"));
    assert!(argv_contains(&built.argv, "WINEPREFIX"));
    assert!(argv_contains(
        &built.argv,
        "/home/sandbox/proton-compat/pfx"
    ));
    assert!(argv_contains(&built.argv, "PROTON_USE_WOW64"));
    assert!(argv_contains(&built.argv, "--unshare-net"));
    let tail = &built.argv[built.argv.len() - 3..];
    assert_eq!(tail, ["/proton/proton", "run", "/work/game/Game.exe"]);
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn ensure_profile_creates_skeleton_0700_and_rejects_symlink() {
    let base = temp_base("ensure");
    let dir = ensure_profile(&base, "game").expect("ensure");
    for sub in [
        "home",
        "work",
        "work/steamapps/common/game",
        "home/proton-compat",
        "home/steam-client",
    ] {
        let path = dir.join(sub);
        assert!(path.is_dir(), "missing {sub}");
        let mode = fs::metadata(&path).expect("metadata").permissions().mode() & 0o777;
        assert_eq!(mode, 0o700, "{sub} must be 0700");
    }
    // Symlinked profile dir is refused.
    let outside = temp_base("ensure-outside");
    fs::create_dir_all(&outside).expect("mkdir outside");
    std::os::unix::fs::symlink(&outside, base.join("profiles/linked")).expect("symlink");
    assert!(ensure_profile(&base, "linked").is_err());
    assert!(profile_dir(&base, "linked").is_err());
    let _ = fs::remove_dir_all(&base);
    let _ = fs::remove_dir_all(&outside);
}

#[test]
fn provision_host_dlls_copies_regular_dlls_by_arch() {
    let base = temp_base("hostdlls");
    let prof = ensure_profile(&base, "game").expect("ensure");
    // No host-dlls directory: no-op, prefix untouched.
    assert!(provision_host_dlls(&base, "game")
        .expect("missing dir is no-op")
        .is_empty());
    assert!(!prof.join("home/proton-compat/pfx").exists());

    fs::create_dir_all(base.join("host-dlls/i386")).expect("mkdir i386");
    fs::create_dir_all(base.join("host-dlls/x86_64")).expect("mkdir x86_64");
    fs::write(base.join("host-dlls/i386/mfc42.dll"), b"mfc32").expect("write mfc");
    fs::write(base.join("host-dlls/i386/notes.txt"), b"ignore").expect("write note");
    fs::write(base.join("host-dlls/x86_64/runtime.DLL"), b"rt64").expect("write rt");
    let changed = provision_host_dlls(&base, "game").expect("provision");
    assert_eq!(changed, vec!["mfc42.dll", "runtime.DLL"]);
    let syswow64 = prof.join("home/proton-compat/pfx/drive_c/windows/syswow64");
    let system32 = prof.join("home/proton-compat/pfx/drive_c/windows/system32");
    assert_eq!(
        fs::read(syswow64.join("mfc42.dll")).expect("read"),
        b"mfc32"
    );
    assert_eq!(
        fs::read(system32.join("runtime.DLL")).expect("read"),
        b"rt64"
    );
    assert!(!syswow64.join("notes.txt").exists());
    assert!(!system32.join("mfc42.dll").exists());

    // Identical sources are left alone (nothing reported as changed).
    assert!(provision_host_dlls(&base, "game")
        .expect("second run")
        .is_empty());
    // Changed source is replaced.
    fs::write(base.join("host-dlls/i386/mfc42.dll"), b"mfc32-v2").expect("update src");
    assert_eq!(
        provision_host_dlls(&base, "game").expect("third run"),
        vec!["mfc42.dll"]
    );
    assert_eq!(
        fs::read(syswow64.join("mfc42.dll")).expect("read"),
        b"mfc32-v2"
    );
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn provision_host_dlls_replaces_destination_symlink_without_following() {
    let base = temp_base("hostdlls-dstlink");
    let prof = ensure_profile(&base, "game").expect("ensure");
    fs::create_dir_all(base.join("host-dlls/i386")).expect("mkdir host dlls");
    fs::write(base.join("host-dlls/i386/mfc42.dll"), b"real-dll").expect("write dll");
    let outside = temp_base("hostdlls-outside");
    fs::create_dir_all(&outside).expect("mkdir outside");
    fs::write(outside.join("victim.dll"), b"untouched").expect("write victim");
    let syswow64 = prof.join("home/proton-compat/pfx/drive_c/windows/syswow64");
    fs::create_dir_all(&syswow64).expect("mkdir syswow64");
    std::os::unix::fs::symlink(outside.join("victim.dll"), syswow64.join("mfc42.dll"))
        .expect("plant link");
    assert_eq!(
        provision_host_dlls(&base, "game").expect("provision"),
        vec!["mfc42.dll"]
    );
    assert_eq!(
        fs::read(outside.join("victim.dll")).expect("victim"),
        b"untouched"
    );
    let md = fs::symlink_metadata(syswow64.join("mfc42.dll")).expect("meta");
    assert!(md.is_file() && !md.file_type().is_symlink());
    assert_eq!(
        fs::read(syswow64.join("mfc42.dll")).expect("read"),
        b"real-dll"
    );
    let _ = fs::remove_dir_all(&base);
    let _ = fs::remove_dir_all(&outside);
}

#[test]
fn provision_host_dlls_refuses_symlinked_components() {
    let base = temp_base("hostdlls-symlink");
    let prof = ensure_profile(&base, "game").expect("ensure");
    // Symlinked host-dlls root.
    let outside = temp_base("hostdlls-symsrc");
    fs::create_dir_all(outside.join("i386")).expect("mkdir outside");
    fs::write(outside.join("i386/mfc42.dll"), b"x").expect("write");
    std::os::unix::fs::symlink(&outside, base.join("host-dlls")).expect("link root");
    assert!(provision_host_dlls(&base, "game").is_err());
    fs::remove_file(base.join("host-dlls")).expect("unlink root");
    fs::remove_dir_all(&outside).expect("rm outside");

    // Symlinked DLL file inside host-dlls/i386.
    fs::create_dir_all(base.join("host-dlls/i386")).expect("mkdir i386");
    let target = temp_base("hostdlls-filetarget");
    fs::write(&target, b"x").expect("write target");
    std::os::unix::fs::symlink(&target, base.join("host-dlls/i386/mfc42.dll")).expect("link");
    assert!(provision_host_dlls(&base, "game").is_err());
    fs::remove_file(base.join("host-dlls/i386/mfc42.dll")).expect("unlink dll");
    fs::write(base.join("host-dlls/i386/mfc42.dll"), b"x").expect("write real");

    // Symlinked destination component inside the profile.
    let outside_dir = temp_base("hostdlls-dstdir");
    fs::create_dir_all(&outside_dir).expect("mkdir outside dir");
    let windows = prof.join("home/proton-compat/pfx/drive_c/windows");
    fs::create_dir_all(&windows).expect("mkdir windows");
    std::os::unix::fs::symlink(&outside_dir, windows.join("syswow64")).expect("link dir");
    assert!(provision_host_dlls(&base, "game").is_err());
    assert!(!outside_dir.join("mfc42.dll").exists());
    let _ = fs::remove_dir_all(&base);
    let _ = fs::remove_dir_all(&outside_dir);
    let _ = fs::remove_file(&target);
}

#[test]
fn list_profiles_ignores_symlinks() {
    let base = temp_base("list");
    ensure_profile(&base, "alpha").expect("ensure alpha");
    fs::write(base.join("profiles/alpha/work/marker.txt"), "hello").expect("write marker");
    let outside = temp_base("list-outside");
    fs::create_dir_all(&outside).expect("mkdir outside");
    std::os::unix::fs::symlink(&outside, base.join("profiles/linked")).expect("symlink");
    let listed = list_profiles(&base).expect("list");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].0, "alpha");
    assert!(listed[0].1 >= 5);
    let _ = fs::remove_dir_all(&base);
    let _ = fs::remove_dir_all(&outside);
}

#[test]
fn stop_scope_validates_unit() {
    assert!(stop_scope("sshd.service").is_err());
    assert!(stop_scope("sandbox-game-1-ab.scope; rm -rf /").is_err());
    assert!(stop_scope("../sandbox-game.scope").is_err());
}

#[test]
fn doctor_has_no_side_effects() {
    let base = temp_base("doctor");
    let checks = doctor(&base, &host());
    assert!(!checks.is_empty());
    assert!(checks.iter().any(|c| c.name == "bwrap"));
    assert!(checks.iter().any(|c| c.name == "native host DLLs"));
    assert!(
        checks.iter().all(|c| c.ok || !c.fix.is_empty()),
        "every failure names a fix"
    );
    assert!(
        !base.exists(),
        "doctor must not create the base dir or a profile"
    );
}
fn fake_proton(dir: &Path) {
    fs::create_dir_all(dir).expect("mkdir fake proton");
    let bin = dir.join("proton");
    fs::write(&bin, "#!/bin/sh\n").expect("write fake proton");
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).expect("chmod fake proton");
}

#[test]
fn scope_unit_parse_is_exact() {
    assert!(is_scope_unit_for(
        "sandbox-game-1234-ab12cd34.scope",
        "game"
    ));
    // Neighbour profile must not match by prefix.
    assert!(!is_scope_unit_for(
        "sandbox-game-2-1234-ab12cd34.scope",
        "game"
    ));
    assert!(is_scope_unit_for(
        "sandbox-game-2-1234-ab12cd34.scope",
        "game-2"
    ));
    for bad in [
        "sandbox-game.scope",
        "sandbox-game-1234.scope",
        "sandbox-game-1234-ab12cd3.scope",
        "sandbox-game-1234-ab12cd345.scope",
        "sandbox-game-12a4-ab12cd34.scope",
        "sandbox-game-1234-ab12cd3g.scope",
        "sandbox--1234-ab12cd34.scope",
        "other-game-1234-ab12cd34.scope",
        "sandbox-game-1234-ab12cd34.service",
    ] {
        assert!(!is_scope_unit_for(bad, "game"), "expected no match: {bad}");
        assert!(scope_unit_profile(bad).is_none(), "expected invalid: {bad}");
    }
    assert!(stop_scope("sandbox-game-1234-ab12cd3.scope").is_err());
}

#[test]
fn bind_src_guards_home_runtime_profiles_and_system() {
    let home_dir = temp_base("bindhome");
    let base = temp_base("bindbase");
    for sub in [
        "Games/Game1",
        ".ssh",
        "Downloads",
        "Downloads/Game2",
        ".local/share/Steam/steamapps/common/SteamGame",
        ".config/app",
    ] {
        fs::create_dir_all(home_dir.join(sub)).expect("mkdir home sub");
    }
    fs::create_dir_all(base.join("profiles/other/work")).expect("mkdir other profile");
    for sub in [
        "profiles/game/home/proton-compat/pfx/drive_c/Program Files/Installed Game",
        "profiles/game/work/Installed Game",
        "profiles/other/home/proton-compat/pfx/drive_c/Program Files/Installed Game",
    ] {
        fs::create_dir_all(base.join(sub)).expect("mkdir installed game");
    }
    std::os::unix::fs::symlink(
        base.join("profiles/other/home"),
        base.join("profiles/game/home/escape"),
    )
    .expect("plant cross-profile symlink");
    let home_canon = fs::canonicalize(&home_dir).expect("canon home");
    let mut h = host();
    h.home = home_canon.clone();
    h.runtime_dir = home_canon.join("runtime");
    fs::create_dir_all(&h.runtime_dir).expect("mkdir runtime");

    let build_with = |src: PathBuf, writable: bool| {
        let mut r = req();
        r.binds = vec![Bind {
            src,
            dst: "/work/game".to_string(),
            writable,
        }];
        build_command(&base, &r, &ExecOptions::default(), &h, &probe_with_etc())
    };

    // Specific game folders inside the home stay allowed, with warning.
    for ok_src in [
        home_canon.join("Games/Game1"),
        home_canon.join("Downloads/Game2"),
        home_canon.join(".local/share/Steam/steamapps/common/SteamGame"),
    ] {
        let built = build_with(ok_src.clone(), false)
            .unwrap_or_else(|e| panic!("expected allow for {}: {e}", ok_src.display()));
        assert!(
            built.warnings.iter().any(|w| w.contains("real home")),
            "home bind must warn: {:?}",
            built.warnings
        );
    }
    // The installed game inside this request's own profile is the
    // one profile bind allowed (Proton game drive), in home or work.
    for ok_src in [
        base.join("profiles/game/home/proton-compat/pfx/drive_c/Program Files/Installed Game"),
        base.join("profiles/game/work/Installed Game"),
    ] {
        build_with(ok_src.clone(), true)
            .unwrap_or_else(|e| panic!("expected own-profile allow for {}: {e}", ok_src.display()));
    }
    // Generic/sensitive sources are refused.
    for bad_src in [
        home_canon.clone(),
        home_canon.join(".ssh"),
        home_canon.join(".config/app"),
        home_canon.join("Downloads"),
        home_canon.join("Games"),
        h.runtime_dir.clone(),
        base.clone(),
        base.join("profiles"),
        base.join("profiles/game"),
        base.join("profiles/other"),
        base.join("profiles/other/work"),
        base.join("profiles/other/home/proton-compat/pfx/drive_c/Program Files/Installed Game"),
        base.join("profiles/game/home/escape"),
        PathBuf::from("/etc"),
        PathBuf::from("/sys"),
        PathBuf::from("/proc"),
        PathBuf::from("/dev/null"),
    ] {
        assert!(
            build_with(bad_src.clone(), false).is_err(),
            "expected refusal for {}",
            bad_src.display()
        );
    }
    // Relative source refused (cwd-dependent).
    assert!(build_with(PathBuf::from("relative/game"), false).is_err());
    // Writable bind outside home warns.
    let outside = temp_base("bindoutside");
    fs::create_dir_all(&outside).expect("mkdir outside");
    let built = build_with(outside.clone(), true).expect("rw outside");
    assert!(built.warnings.iter().any(|w| w.contains("writable bind")));
    let _ = fs::remove_dir_all(&home_dir);
    let _ = fs::remove_dir_all(&base);
    let _ = fs::remove_dir_all(&outside);
}

#[test]
fn proton_dir_home_root_and_profile_refused() {
    let home_dir = temp_base("protonhome");
    fake_proton(&home_dir);
    let home_canon = fs::canonicalize(&home_dir).expect("canon home");
    let mut h = host();
    h.home = home_canon.clone();
    assert!(find_proton(Some(&home_canon), None, &home_canon).is_err());
    assert!(find_proton(Some(Path::new("/")), None, &home_canon).is_err());

    let base = temp_base("protonbase");
    let in_profile = base.join("profiles/game/FakeProton");
    fake_proton(&in_profile);
    let mut r = req();
    r.proton = true;
    let opts = ExecOptions {
        proton_dir: Some(in_profile),
        ..ExecOptions::default()
    };
    assert!(
        build_command(&base, &r, &opts, &h, &probe_with_etc()).is_err(),
        "proton inside a profile must be refused"
    );
    let _ = fs::remove_dir_all(&home_dir);
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn planted_symlink_dst_and_cookie_refused() {
    let base = temp_base("symlinkdst");
    let prof = ensure_profile(&base, "game").expect("ensure");
    std::os::unix::fs::symlink("/etc", prof.join("work/x")).expect("plant link");
    let game = temp_base("symlinkgame");
    fs::create_dir_all(&game).expect("mkdir game");
    let mut r = req();
    r.binds = vec![Bind {
        src: game.clone(),
        dst: "/work/x/game".to_string(),
        writable: false,
    }];
    assert!(validate_spawn_paths(&base, &r).is_err());
    assert!(
        build_command(
            &base,
            &r,
            &ExecOptions::default(),
            &host(),
            &probe_with_etc()
        )
        .is_err(),
        "build must refuse planted symlink destination"
    );
    // Cookie destination symlink.
    std::os::unix::fs::symlink("/etc/passwd", prof.join("home/.Xauthority"))
        .expect("plant cookie link");
    assert!(validate_spawn_paths(&base, &req()).is_err());
    let _ = fs::remove_dir_all(&base);
    let _ = fs::remove_dir_all(&game);
}

#[test]
fn profile_lock_shared_vs_exclusive() {
    let base = temp_base("lock");
    ensure_profile(&base, "game").expect("ensure");
    let run_lock = lock_profile(&base, "game", false).expect("shared lock");
    // Second shared (another run) is fine; exclusive (rm) is not.
    let run_lock2 = lock_profile(&base, "game", false).expect("second shared");
    assert!(lock_profile(&base, "game", true).is_err());
    assert!(
        remove_profile(&base, "game").is_err(),
        "rm under a held run lock must refuse before deleting"
    );
    assert!(base.join("profiles/game").is_dir());
    drop(run_lock);
    drop(run_lock2);
    let _rm_lock = lock_profile(&base, "game", true).expect("exclusive after release");
    assert!(lock_profile(&base, "game", false).is_err());
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn display_transport_follows_session_and_proton() {
    let base = temp_base("session");
    let mut probe = probe_with_etc();
    probe.x11_sockets = vec![PathBuf::from("/tmp/.X11-unix/X0")];
    probe.wayland_socket_exists = true;
    let opts = ExecOptions {
        gui: true,
        ..ExecOptions::default()
    };
    let mut h = host();
    h.display = Some(":0".to_string());
    h.wayland_display = Some("wayland-0".to_string());

    // Wayland session, native: Wayland wins.
    h.session = SessionKind::Wayland;
    let built = build_command(&base, &req(), &opts, &h, &probe).expect("wayland native");
    assert!(argv_contains(&built.argv, "WAYLAND_DISPLAY"));
    assert!(!argv_contains(&built.argv, "DISPLAY"));

    // Unknown session, native: Wayland first (safer).
    h.session = SessionKind::Unknown;
    let built = build_command(&base, &req(), &opts, &h, &probe).expect("unknown native");
    assert!(argv_contains(&built.argv, "WAYLAND_DISPLAY"));

    // Proton on a Wayland session: X11 first (Wine/XWayland), and the
    // missing cookie is warned, not silent.
    let proton = temp_base("session-proton");
    fake_proton(&proton);
    let mut r = req();
    r.proton = true;
    let popts = ExecOptions {
        proton_dir: Some(proton.clone()),
        ..ExecOptions::default()
    };
    h.session = SessionKind::Wayland;
    let built = build_command(&base, &r, &popts, &h, &probe).expect("proton x11");
    assert!(argv_contains(&built.argv, "DISPLAY"));
    assert!(!argv_contains(&built.argv, "WAYLAND_DISPLAY"));
    assert!(
        built
            .warnings
            .iter()
            .any(|w| w.contains("Xauthority cookie")),
        "cookie absence must warn: {:?}",
        built.warnings
    );
    let _ = fs::remove_dir_all(&proton);
}

#[test]
fn wayland_absolute_path_validated_in_runtime() {
    let base = temp_base("wayland-abs");
    let mut probe = probe_with_etc();
    probe.wayland_socket_exists = true;
    let opts = ExecOptions {
        gui: true,
        ..ExecOptions::default()
    };
    let mut h = host();
    h.session = SessionKind::Wayland;
    h.wayland_display = Some("/run/user/1000/wayland-1".to_string());
    let built = build_command(&base, &req(), &opts, &h, &probe).expect("abs wayland");
    assert!(argv_contains(&built.argv, "/run/user/1000/wayland-1"));
    assert!(argv_contains(&built.argv, "/run/sandbox-runtime/wayland-1"));
    assert!(
        argv_has_pair(&built.argv, "WAYLAND_DISPLAY", "wayland-1")
            || built
                .argv
                .windows(3)
                .any(|w| w[0] == "--setenv" && w[1] == "WAYLAND_DISPLAY" && w[2] == "wayland-1")
    );

    // Absolute path outside the runtime dir is refused.
    h.wayland_display = Some("/tmp/wayland-1".to_string());
    let built = build_command(&base, &req(), &opts, &h, &probe).expect("outside wayland");
    assert!(!argv_contains(&built.argv, "WAYLAND_DISPLAY"));
    assert!(built.warnings.iter().any(|w| w.contains("no display")));
}

#[test]
fn etc_selective_refilter_and_resolv_order() {
    let base = temp_base("etc-order");
    let mut probe = probe_with_etc();
    probe.etc_paths.push(PathBuf::from("/etc/shadow"));
    probe.etc_paths.push(PathBuf::from("/etc/services"));
    probe.etc_paths.push(PathBuf::from("/etc/hosts"));
    probe.resolv_target = Some(PathBuf::from("/run/systemd/resolve/stub-resolv.conf"));
    let mut r = req();
    r.net = true;
    r.network_mode = "lan".to_string();
    let built = build_command(&base, &r, &ExecOptions::default(), &host(), &probe).expect("build");
    assert!(
        !argv_contains(&built.argv, "/etc/shadow"),
        "probe must be re-filtered"
    );
    assert!(argv_has_pair(&built.argv, "--ro-bind", "/etc/services"));
    let idx = |needle: &str| {
        built
            .argv
            .iter()
            .position(|a| a == needle)
            .unwrap_or_else(|| panic!("missing {needle} in {:?}", built.argv))
    };
    // resolv.conf bind comes after the /run tmpfs (not covered by it)
    // and before the /etc remount-ro.
    let run_tmpfs = built
        .argv
        .windows(2)
        .position(|w| w[0] == "--tmpfs" && w[1] == "/run")
        .expect("run tmpfs");
    assert!(idx("/etc/resolv.conf") > run_tmpfs);
    assert!(idx("--remount-ro") > idx("/etc/resolv.conf"));
}

#[test]
fn gpu_input_audio_refilter_and_warnings() {
    let base = temp_base("refilter");
    let mut probe = probe_with_etc();
    probe.dri_render_nodes = vec![
        PathBuf::from("/dev/dri/renderD128"),
        PathBuf::from("/dev/dri/card0"),
        PathBuf::from("/tmp/renderD129"),
    ];
    probe.nvidia_nodes = vec![
        PathBuf::from("/dev/nvidia0"),
        PathBuf::from("/dev/nvidia-uvm-tools"),
        PathBuf::from("/dev/nvidia-caps-imex-channels"),
        PathBuf::from("/dev/nvidia-modeset"),
        PathBuf::from("/tmp/nvidia1"),
    ];
    probe.joysticks = vec![
        PathBuf::from("/dev/input/event0"),
        PathBuf::from("/tmp/js0"),
    ];
    probe.audio_sockets = vec!["pipewire-0".to_string(), "pulse/native".to_string()];
    probe.opt = true;
    probe.sys_devices = true;
    let opts = ExecOptions {
        gui: true,
        audio: true,
        input: true,
        ..ExecOptions::default()
    };
    let built = build_command(&base, &req(), &opts, &host(), &probe).expect("build");
    assert!(argv_contains(&built.argv, "/dev/dri/renderD128"));
    assert!(!argv_contains(&built.argv, "/tmp/renderD129"));
    assert!(argv_contains(&built.argv, "/dev/nvidia0"));
    for denied in [
        "/dev/nvidia-uvm-tools",
        "/dev/nvidia-caps-imex-channels",
        "/tmp/nvidia1",
        "/dev/input/event0",
        "/tmp/js0",
    ] {
        assert!(!argv_contains(&built.argv, denied), "{denied} leaked");
    }
    // Exactly one audio socket: pulse/native preferred.
    assert!(argv_contains(
        &built.argv,
        "/run/sandbox-runtime/pulse/native"
    ));
    assert!(!argv_contains(
        &built.argv,
        "/run/sandbox-runtime/pipewire-0"
    ));
    for needle in ["no joystick", "/opt is exposed", "/sys/devices is exposed"] {
        assert!(
            built.warnings.iter().any(|w| w.contains(needle)),
            "missing warning {needle}: {:?}",
            built.warnings
        );
    }
}

#[test]
fn env_prime_allowed_loaders_denied() {
    for key in [
        "__NV_PRIME_RENDER_OFFLOAD",
        "__NV_PRIME_RENDER_OFFLOAD_PROVIDER",
        "__VK_LAYER_NV_optimus",
        "DRI_PRIME",
        "__GLX_VENDOR_LIBRARY_NAME",
        "SDL_HINT_VIDEO_WAYLAND_ALLOW_LIBDECOR",
    ] {
        assert!(validate_env_key(key).is_ok(), "expected allow {key}");
    }
    for key in [
        "VK_ICD_FILENAMES",
        "VK_LAYER_PATH",
        "VK_INSTANCE_LAYERS",
        "MESA_LOADER_DRIVER_OVERRIDE",
        "WINEDLLPATH",
        "WINELOADER",
        "PROTON_REMOTE_DEBUG_CMD",
        "WINEPREFIX",
        "DXVK_SOMETHING_NEW",
        "PROTON_SOMETHING_NEW",
        "MESA_SOMETHING_NEW",
    ] {
        assert!(validate_env_key(key).is_err(), "expected denial {key}");
    }
}

#[test]
fn limits_floor_and_absolute_bases() {
    let base = temp_base("floor");
    let mut tiny = req();
    tiny.mem = "0.1K".to_string();
    assert!(build_command(
        &base,
        &tiny,
        &ExecOptions::default(),
        &host(),
        &probe_with_etc()
    )
    .is_err());
    tiny.mem = "15M".to_string();
    assert!(build_command(
        &base,
        &tiny,
        &ExecOptions::default(),
        &host(),
        &probe_with_etc()
    )
    .is_err());
    tiny.mem = "16M".to_string();
    assert!(build_command(
        &base,
        &tiny,
        &ExecOptions::default(),
        &host(),
        &probe_with_etc()
    )
    .is_ok());
    // Relative base / missing HOME are refused, not cwd-resolved.
    assert!(build_command(
        Path::new("relative/base"),
        &req(),
        &ExecOptions::default(),
        &host(),
        &probe_with_etc()
    )
    .is_err());
    let mut h = host();
    h.home = PathBuf::new();
    assert!(build_command(
        &base,
        &req(),
        &ExecOptions::default(),
        &h,
        &probe_with_etc()
    )
    .is_err());
}

#[test]
fn proton_game_bind_and_host_libs() {
    let base = temp_base("proton-game");
    let proton = temp_base("proton-game-build");
    fake_proton(&proton);
    let mut r = req();
    r.proton = true;
    let opts = ExecOptions {
        proton_dir: Some(proton.clone()),
        ..ExecOptions::default()
    };
    // No game bind: warning names the empty install path.
    let built =
        build_command(&base, &r, &opts, &host(), &probe_with_etc()).expect("proton no bind");
    assert!(
        built
            .warnings
            .iter()
            .any(|w| w.contains("STEAM_COMPAT_INSTALL_PATH")),
        "{:?}",
        built.warnings
    );
    // With the game bound at GAME_BIND_DST: no such warning.
    let game = temp_base("proton-game-src");
    fs::create_dir_all(&game).expect("mkdir game");
    r.binds = vec![Bind {
        src: game.clone(),
        dst: GAME_BIND_DST.to_string(),
        writable: false,
    }];
    let built = build_command(&base, &r, &opts, &host(), &probe_with_etc()).expect("proton bind");
    assert!(
        !built
            .warnings
            .iter()
            .any(|w| w.contains("STEAM_COMPAT_INSTALL_PATH")),
        "{:?}",
        built.warnings
    );
    // Symlinked host-libs: refused.
    let outside = temp_base("hostlibs-outside");
    fs::create_dir_all(outside.join("i386")).expect("mkdir outside libs");
    fs::write(outside.join("i386/libfreetype.so.6"), "x").expect("write lib");
    fs::create_dir_all(&base).expect("mkdir base");
    std::os::unix::fs::symlink(&outside, base.join("host-libs")).expect("link host-libs");
    assert!(
        build_command(&base, &r, &opts, &host(), &probe_with_etc()).is_err(),
        "symlinked host-libs must be refused"
    );
    // Real host-libs: bound, LD_LIBRARY_PATH warned. The library
    // is a normal soname symlink to a sibling file.
    fs::remove_file(base.join("host-libs")).expect("unlink");
    fs::create_dir_all(base.join("host-libs/i386")).expect("mkdir libs");
    fs::write(base.join("host-libs/i386/libfreetype.so.6.20.5"), "x").expect("write lib");
    std::os::unix::fs::symlink(
        "libfreetype.so.6.20.5",
        base.join("host-libs/i386/libfreetype.so.6"),
    )
    .expect("soname link");
    let mut probe = probe_with_etc();
    probe.host_libs_i386 = true;
    let built = build_command(&base, &r, &opts, &host(), &probe).expect("proton libs");
    assert!(argv_contains(&built.argv, "LD_LIBRARY_PATH"));
    assert!(built.warnings.iter().any(|w| w.contains("LD_LIBRARY_PATH")));
    let _ = fs::remove_dir_all(&base);
    let _ = fs::remove_dir_all(&proton);
    let _ = fs::remove_dir_all(&game);
    let _ = fs::remove_dir_all(&outside);
}

#[test]
fn doctor_severity_and_controllers_are_pure() {
    // Root-only controllers: false positive before, not ok now.
    let (ok, _) = evaluate_controllers("cpu memory pids io", None);
    assert!(!ok);
    let (ok, _) = evaluate_controllers("cpu memory pids", Some("cpu memory"));
    assert!(!ok);
    let (ok, _) = evaluate_controllers("cpu memory pids", Some("cpu memory pids"));
    assert!(ok);
    let (ok, _) = evaluate_controllers("cpu pids", Some("cpu memory pids"));
    assert!(!ok);
    // Optional failures do not fail the exit code; required do.
    let optional_fail = vec![check_opt("display", false, "none".into(), "fix")];
    assert_eq!(doctor_exit_code(&optional_fail), 0);
    let required_fail = vec![check("bwrap", false, "none".into(), "fix")];
    assert_eq!(doctor_exit_code(&required_fail), 1);
}
#[test]
fn synthetic_machine_id_is_stable_and_bound() {
    let base = temp_base("machine-id");
    let profile = ensure_profile(&base, "game").expect("ensure profile");
    let path = profile.join(".machine-id");
    let first = fs::read_to_string(&path).expect("read machine-id");
    assert_eq!(first.trim().len(), 32);
    assert!(first.trim().bytes().all(|b| b.is_ascii_hexdigit()));
    ensure_profile(&base, "game").expect("ensure again");
    assert_eq!(fs::read_to_string(&path).unwrap(), first);
    let built = build_command(
        &base,
        &req(),
        &ExecOptions::default(),
        &host(),
        &probe_with_etc(),
    )
    .expect("build command");
    assert!(argv_has_pair(
        &built.argv,
        &path.to_string_lossy(),
        "/etc/machine-id"
    ));
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn contained_window_wraps_command_in_gamescope() {
    let base = temp_base("contained");
    let root = base.join("gamescope/root");
    let bin = root.join("usr/games/gamescope");
    fs::create_dir_all(bin.parent().unwrap()).unwrap();
    fs::create_dir_all(root.join("usr/lib/x86_64-linux-gnu")).unwrap();
    fs::write(&bin, b"#!/bin/sh\n").unwrap();
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
    let helper = base.join("bin/vaultplay-room-helper");
    fs::create_dir_all(helper.parent().unwrap()).unwrap();
    fs::write(&helper, b"#!/bin/sh\n").unwrap();
    fs::set_permissions(&helper, fs::Permissions::from_mode(0o755)).unwrap();
    let mut r = req();
    r.window_mode = "contained".to_string();
    r.window_resolution = "1024x768".to_string();
    let built = build_command(
        &base,
        &r,
        &ExecOptions::default(),
        &host(),
        &probe_with_etc(),
    )
    .expect("build contained");
    // Gamescope outside, game inside: outer argv starts with env +
    // gamescope, bwrap only sees the nested socket placeholder.
    assert_eq!(built.argv[0], "/usr/bin/env");
    assert!(built
        .argv
        .iter()
        .any(|a| a.ends_with("/gamescope/root/usr/games/gamescope")));
    assert!(argv_has_pair(
        &built.argv,
        "--nested-unfocused-refresh",
        "30"
    ));
    assert!(built.argv.contains(&"contained-exec".to_string()));
    assert!(built
        .argv
        .contains(&"__VAULTPLAY_CONTAINED_SOCKET__".to_string()));
    assert!(built.argv.windows(3).any(|w| {
        w[0] == "--setenv" && w[1] == "DISPLAY" && w[2] == "__VAULTPLAY_CONTAINED_DISPLAY__"
    }));
    assert_eq!(built.argv.last().map(String::as_str), Some("/bin/true"));
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn request_compatibility_env_wins_and_is_allowlisted() {
    let base = temp_base("compat-env");
    let mut r = req();
    r.extra_env = vec![
        ("PROTON_USE_WINED3D".into(), "1".into()),
        ("DRI_PRIME".into(), "1".into()),
    ];
    let opts = ExecOptions {
        extra_env: vec![
            ("PROTON_USE_WINED3D".into(), "0".into()),
            ("DXVK_HUD".into(), "1".into()),
        ],
        ..ExecOptions::default()
    };
    let built = build_command(&base, &r, &opts, &host(), &probe_with_etc())
        .expect("build compatibility env");
    assert!(built
        .argv
        .windows(3)
        .any(|w| { w[0] == "--setenv" && w[1] == "PROTON_USE_WINED3D" && w[2] == "1" }));
    assert!(!built
        .argv
        .windows(3)
        .any(|w| { w[0] == "--setenv" && w[1] == "PROTON_USE_WINED3D" && w[2] == "0" }));
    assert!(built
        .argv
        .windows(3)
        .any(|w| w[0] == "--setenv" && w[1] == "DXVK_HUD" && w[2] == "1"));

    r.extra_env = vec![("VK_ICD_FILENAMES".into(), "/tmp/evil.json".into())];
    assert!(build_command(
        &base,
        &r,
        &ExecOptions::default(),
        &host(),
        &probe_with_etc()
    )
    .is_err());
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn steam_bridge_binds_only_steamclient_and_sets_app_id() {
    let base = temp_base("steam-bridge");
    let home = temp_base("steam-home");
    let proton = base.join("FakeProton");
    fs::create_dir_all(&proton).unwrap();
    let bin = proton.join("proton");
    fs::write(&bin, "#!/bin/sh\n").unwrap();
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
    for arch in ["linux64", "linux32"] {
        let dir = home.join(".local/share/Steam").join(arch);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("steamclient.so"), b"fake").unwrap();
    }
    // Credential-shaped files beside the libs must never enter argv.
    fs::write(home.join(".local/share/Steam/config.vdf"), b"secret").unwrap();
    let mut h = host();
    h.home = home.clone();
    let mut r = req();
    r.proton = true;
    r.steam_bridge_app_id = Some(620);
    r.command = vec!["/work/game/Game.exe".into()];
    let opts = ExecOptions {
        proton_dir: Some(proton),
        ..ExecOptions::default()
    };
    let built = build_command(&base, &r, &opts, &h, &probe_with_etc()).expect("build bridge");
    assert!(argv_has_pair(
        &built.argv,
        "--ro-bind",
        &home
            .join(".local/share/Steam/linux64/steamclient.so")
            .to_string_lossy()
    ));
    assert!(built
        .argv
        .windows(3)
        .any(|w| w[0] == "--setenv" && w[1] == "SteamAppId" && w[2] == "620"));
    assert!(built
        .argv
        .windows(3)
        .any(|w| w[0] == "--setenv" && w[1] == "STEAM_COMPAT_APP_ID" && w[2] == "620"));
    assert!(!built.argv.iter().any(|a| a.contains("config.vdf")));
    // Missing client is an explicit error, never a silent no-op.
    let mut h2 = host();
    h2.home = temp_base("steam-empty");
    assert!(build_command(&base, &r, &opts, &h2, &probe_with_etc()).is_err());
    let _ = fs::remove_dir_all(&base);
    let _ = fs::remove_dir_all(&home);
}

#[test]
fn contradictory_network_request_rejected() {
    let base = temp_base("netcontra");
    fs::create_dir_all(&base).expect("mkdir base");
    for (net, mode) in [
        (true, "off"),
        (false, "lan"),
        (false, "room"),
        (true, "banana"),
        (false, ""),
        (true, ""),
    ] {
        let mut r = req();
        r.net = net;
        r.network_mode = mode.to_string();
        assert!(
            build_command(
                &base,
                &r,
                &ExecOptions::default(),
                &host(),
                &probe_with_etc()
            )
            .is_err(),
            "net={net} mode={mode:?} must be rejected"
        );
    }
    for (net, mode) in [(false, "off"), (true, "lan"), (true, "room")] {
        let mut r = req();
        r.net = net;
        r.network_mode = mode.to_string();
        assert!(
            build_command(
                &base,
                &r,
                &ExecOptions::default(),
                &host(),
                &probe_with_etc()
            )
            .is_ok(),
            "net={net} mode={mode:?} must build"
        );
    }
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn bind_ancestor_of_profiles_rejected() {
    // Base nested inside a would-be game folder: binding that
    // folder (or any ancestor of the base) would expose every
    // profile, even though the source is not *inside* profiles/.
    let outer = temp_base("bindancestor");
    let base = outer.join("vaultplay-data");
    fs::create_dir_all(base.join("profiles/other/work")).expect("mkdir profiles");
    fs::create_dir_all(outer.join("game")).expect("mkdir game");
    let build_with = |src: PathBuf| {
        let mut r = req();
        r.binds = vec![Bind {
            src,
            dst: "/work/game".to_string(),
            writable: false,
        }];
        build_command(
            &base,
            &r,
            &ExecOptions::default(),
            &host(),
            &probe_with_etc(),
        )
    };
    let outer_canon = fs::canonicalize(&outer).expect("canon outer");
    for bad in [
        outer_canon.clone(),
        outer_canon.parent().unwrap().to_path_buf(),
        fs::canonicalize(&base).unwrap(),
    ] {
        assert!(
            build_with(bad.clone()).is_err(),
            "ancestor bind {} must be refused",
            bad.display()
        );
    }
    // A sibling game folder stays allowed.
    assert!(build_with(outer.join("game")).is_ok());
    // Base not created yet, reached through a symlinked parent:
    // the ancestor check still compares real locations.
    std::os::unix::fs::symlink(&outer_canon, outer.join("link")).expect("symlink parent");
    let future_base = outer.join("link/future-data");
    let mut r = req();
    r.binds = vec![Bind {
        src: outer_canon.clone(),
        dst: "/work/game".to_string(),
        writable: false,
    }];
    assert!(
        build_command(
            &future_base,
            &r,
            &ExecOptions::default(),
            &host(),
            &probe_with_etc()
        )
        .is_err(),
        "ancestor of a not-yet-created base must be refused"
    );
    let _ = fs::remove_dir_all(&outer);
}
