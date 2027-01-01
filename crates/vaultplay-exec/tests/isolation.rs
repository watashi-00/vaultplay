//! Hermetic isolation integration tests: the 10 legacy `test_sandbox.py`
//! cases re-expressed against vaultplay-exec, plus rm-while-running.
//!
//! Each test uses its own temporary base directory (the equivalent of a
//! private `SANDBOX_MANAGER_HOME`) and a unique profile name, and cleans
//! up after itself. When the environment cannot run sandboxes at all (no
//! bwrap, no systemd user bus), tests SKIP with a named reason instead of
//! failing: CI stays green and honest about what did not run. Assertion
//! messages always carry the child's stderr.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use vaultplay_core::RunRequest;
use vaultplay_exec::{
    build_command, ensure_profile, list_profiles, lock_profile, remove_profile, running_scopes,
    stop_scope, validate_spawn_paths, BuiltCommand, ExecOptions, FsProbe, HostEnv,
};

static COUNTER: AtomicU64 = AtomicU64::new(0);

struct Ctx {
    base: PathBuf,
    profile: String,
    host: HostEnv,
    probe: FsProbe,
}

impl Drop for Ctx {
    fn drop(&mut self) {
        // Best-effort cleanup of our own temp tree only.
        let _ = fs::remove_dir_all(&self.base);
    }
}

fn which(program: &str) -> bool {
    match std::env::var_os("PATH") {
        Some(path) => std::env::split_paths(&path).any(|dir| {
            let candidate = dir.join(program);
            fs::metadata(&candidate)
                .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
                .unwrap_or(false)
        }),
        None => false,
    }
}

/// Named skip when the host cannot run sandboxes. Returns None (after
/// printing the reason) so the test returns early and passes as skipped.
fn ctx(tag: &str) -> Option<Ctx> {
    for tool in ["bwrap", "systemd-run", "systemctl"] {
        if !which(tool) {
            eprintln!("SKIP {tag}: {tool} not found in PATH");
            return None;
        }
    }
    // cgroup v2 controllers must exist; without them the scope limits
    // the tests assert cannot be applied at all.
    match fs::read_to_string("/sys/fs/cgroup/cgroup.controllers") {
        Ok(controllers)
            if ["cpu", "memory", "pids"]
                .iter()
                .all(|c| controllers.split_whitespace().any(|x| x == *c)) => {}
        Ok(controllers) => {
            eprintln!("SKIP {tag}: cgroup v2 controllers missing ({controllers})");
            return None;
        }
        Err(e) => {
            eprintln!("SKIP {tag}: no cgroup v2 hierarchy ({e})");
            return None;
        }
    }
    // Unprivileged user namespaces must actually work (AppArmor may
    // block them even with bwrap installed).
    let userns = Command::new("bwrap")
        .args([
            "--unshare-user",
            "--unshare-pid",
            "--unshare-net",
            "--ro-bind",
            "/usr",
            "/usr",
            "--symlink",
            "usr/bin",
            "/bin",
            "--symlink",
            "usr/lib",
            "/lib",
            "--symlink",
            "usr/lib64",
            "/lib64",
            "--proc",
            "/proc",
            "--dev",
            "/dev",
            "--tmpfs",
            "/tmp",
            "/bin/true",
        ])
        .stdin(Stdio::null())
        .output();
    match userns {
        Ok(output) if output.status.success() => {}
        Ok(output) => {
            eprintln!(
                "SKIP {tag}: unprivileged user namespaces unusable ({})",
                String::from_utf8_lossy(&output.stderr).trim()
            );
            return None;
        }
        Err(e) => {
            eprintln!("SKIP {tag}: cannot probe user namespaces: {e}");
            return None;
        }
    }
    let bus = Command::new("systemctl")
        .args(["--user", "show-environment"])
        .stdin(Stdio::null())
        .output();
    match bus {
        Ok(output) if output.status.success() => {}
        Ok(output) => {
            eprintln!(
                "SKIP {tag}: no systemd user bus ({})",
                String::from_utf8_lossy(&output.stderr).trim()
            );
            return None;
        }
        Err(e) => {
            eprintln!("SKIP {tag}: cannot run systemctl --user: {e}");
            return None;
        }
    }
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    let base = std::env::temp_dir().join(format!(
        "vaultplay-isolation-{tag}-{}-{nanos}-{n}",
        std::process::id()
    ));
    let profile = format!("iso-{tag}-{}-{n}", std::process::id());
    Some(Ctx {
        base,
        profile,
        host: HostEnv::from_env(),
        probe: FsProbe::real(),
    })
}

fn request(ctx: &Ctx, command: Vec<String>) -> RunRequest {
    RunRequest {
        profile: ctx.profile.clone(),
        cpu: "200%".to_string(),
        mem: "4G".to_string(),
        pids: 512,
        net: false,
        network_mode: "off".to_string(),
        proton: false,
        binds: Vec::new(),
        command,
        cwd: None,
        input_devices: Vec::new(),
        input_devices_explicit: false,
        extra_env: Vec::new(),
        window_mode: "default".to_string(),
        window_resolution: "1280x720".to_string(),
        steam_bridge_app_id: None,
    }
}

fn build(ctx: &Ctx, req: &RunRequest, opts: &ExecOptions) -> BuiltCommand {
    build_command(&ctx.base, req, opts, &ctx.host, &ctx.probe).expect("build_command")
}

fn require_python3(tag: &str) -> bool {
    if which("python3") {
        true
    } else {
        eprintln!("SKIP {tag}: python3 not found in PATH");
        false
    }
}

/// Build, lock, ensure profile, spawn, capture. Mirrors the CLI run flow.
fn run(ctx: &Ctx, req: &RunRequest, opts: &ExecOptions) -> Output {
    let built = build(ctx, req, opts);
    let _lock = lock_profile(&ctx.base, &ctx.profile, false).expect("profile lock");
    ensure_profile(&ctx.base, &ctx.profile).expect("ensure_profile");
    validate_spawn_paths(&ctx.base, req).expect("validate spawn paths");
    let (program, rest) = built.argv.split_first().expect("argv");
    Command::new(program)
        .args(rest)
        .output()
        .expect("spawn sandbox")
}

fn inside(ctx: &Ctx, script: &str) -> Output {
    let req = request(ctx, vec!["/bin/sh".into(), "-c".into(), script.into()]);
    run(ctx, &req, &ExecOptions::default())
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn detail(output: &Output) -> String {
    format!(
        "status={:?} stdout={:?} stderr={:?}",
        output.status.code(),
        stdout(output),
        String::from_utf8_lossy(&output.stderr)
    )
}

#[test]
fn isolated_home_profile_and_work() {
    let Some(ctx) = ctx("home") else { return };
    let out = inside(&ctx, "echo $HOME; echo $SANDBOX_PROFILE; pwd");
    let text = stdout(&out);
    assert!(text.contains("/home/sandbox"), "{}", detail(&out));
    assert!(text.contains(&ctx.profile), "{}", detail(&out));
    assert!(text.contains("/work"), "{}", detail(&out));
}

#[test]
fn real_home_and_credentials_invisible() {
    let Some(ctx) = ctx("realhome") else { return };
    let real_home = ctx.host.home.to_string_lossy().replace('\'', "'\\''");
    let script = format!(
        "ls /home; test ! -e ~/.ssh && echo no-ssh; test ! -e '{real_home}' && echo no-real-home"
    );
    let out = inside(&ctx, &script);
    let text = stdout(&out);
    assert!(text.contains("no-ssh"), "{}", detail(&out));
    assert!(text.contains("no-real-home"), "{}", detail(&out));
    assert!(
        !text.contains(&*ctx.host.home.to_string_lossy()),
        "{}",
        detail(&out)
    );
}

#[test]
fn system_dirs_read_only() {
    let Some(ctx) = ctx("readonly") else { return };
    let out = inside(
        &ctx,
        "touch /usr/sandbox-write-test 2>/dev/null && echo usr-writable || echo usr-readonly; \
         touch /etc/sandbox-write-test 2>/dev/null && echo etc-writable || echo etc-readonly",
    );
    let text = stdout(&out);
    assert!(text.contains("usr-readonly"), "{}", detail(&out));
    assert!(text.contains("etc-readonly"), "{}", detail(&out));
}

#[test]
fn network_off_by_default() {
    let Some(ctx) = ctx("netoff") else { return };
    if !require_python3("netoff") {
        return;
    }
    let out = inside(
        &ctx,
        "python3 -c \"import socket; s=socket.socket(); s.settimeout(3); \
         print(s.connect_ex(('1.1.1.1',53)))\"",
    );
    let text = stdout(&out);
    let code = text.trim();
    assert!(!code.is_empty() && code != "0", "{}", detail(&out));
}

#[test]
fn profile_work_persists_across_runs() {
    let Some(ctx) = ctx("persist") else { return };
    let out = inside(&ctx, "echo persisted > /work/marker.txt; echo ok");
    assert!(stdout(&out).contains("ok"), "{}", detail(&out));
    let out = inside(&ctx, "cat /work/marker.txt");
    assert!(stdout(&out).contains("persisted"), "{}", detail(&out));
}

#[test]
fn cgroup_scope_has_cpu_mem_pids_limits() {
    let Some(ctx) = ctx("cgroup") else { return };
    let mut req = request(&ctx, vec!["/bin/sleep".into(), "10".into()]);
    req.cpu = "50%".to_string();
    req.mem = "256M".to_string();
    req.pids = 64;
    let built = build(&ctx, &req, &ExecOptions::default());
    ensure_profile(&ctx.base, &ctx.profile).expect("ensure_profile");
    let (program, rest) = built.argv.split_first().expect("argv");
    let mut child = Command::new(program)
        .args(rest)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn sandbox sleep");

    // Poll for the scope, then read the limits back from systemd.
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut unit = String::new();
    while Instant::now() < deadline {
        if let Ok(scopes) = running_scopes(&ctx.profile) {
            if let Some(first) = scopes.first() {
                unit = first.clone();
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let mut props = String::new();
    if !unit.is_empty() {
        if let Ok(output) = Command::new("systemctl")
            .args([
                "--user",
                "show",
                &unit,
                "-p",
                "CPUQuotaPerSecUSec",
                "-p",
                "MemoryMax",
                "-p",
                "TasksMax",
                "-p",
                "ControlGroup",
            ])
            .output()
        {
            props = String::from_utf8_lossy(&output.stdout).into_owned();
        }
    }
    // Cleanup before asserting so a failure cannot leak the scope.
    if !unit.is_empty() {
        let _ = stop_scope(&unit);
    }
    let _ = child.kill();
    let _ = child.wait();

    assert!(!unit.is_empty(), "scope never appeared for {}", ctx.profile);
    assert!(
        props.contains("CPUQuotaPerSecUSec=500ms"),
        "unit={unit} props={props}"
    );
    assert!(
        props.contains("MemoryMax=268435456"),
        "unit={unit} props={props}"
    );
    assert!(props.contains("TasksMax=64"), "unit={unit} props={props}");
}

#[test]
fn list_and_rm_profile() {
    let Some(ctx) = ctx("listrm") else { return };
    ensure_profile(&ctx.base, &ctx.profile).expect("ensure_profile");
    let listed = list_profiles(&ctx.base).expect("list_profiles");
    assert!(
        listed.iter().any(|(name, _, _)| name == &ctx.profile),
        "listed={listed:?}"
    );
    remove_profile(&ctx.base, &ctx.profile).expect("remove_profile");
    let listed = list_profiles(&ctx.base).expect("list_profiles after rm");
    assert!(
        !listed.iter().any(|(name, _, _)| name == &ctx.profile),
        "listed={listed:?}"
    );
}

#[test]
fn rm_while_running_is_refused() {
    let Some(ctx) = ctx("rmrunning") else { return };
    let req = request(&ctx, vec!["/bin/sleep".into(), "10".into()]);
    let built = build(&ctx, &req, &ExecOptions::default());
    ensure_profile(&ctx.base, &ctx.profile).expect("ensure_profile");
    let (program, rest) = built.argv.split_first().expect("argv");
    let mut child = Command::new(program)
        .args(rest)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn sandbox sleep");

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut running = Vec::new();
    while Instant::now() < deadline {
        if let Ok(scopes) = running_scopes(&ctx.profile) {
            if !scopes.is_empty() {
                running = scopes;
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let rm_result = remove_profile(&ctx.base, &ctx.profile);
    for unit in &running {
        let _ = stop_scope(unit);
    }
    let _ = child.kill();
    let _ = child.wait();

    assert!(
        !running.is_empty(),
        "scope never appeared for {}",
        ctx.profile
    );
    assert!(
        rm_result.is_err(),
        "rm while running must fail closed, got {rm_result:?}"
    );
    // After stopping, removal succeeds.
    remove_profile(&ctx.base, &ctx.profile).expect("remove after stop");
}

fn write_fake_proton(dir: &Path) {
    fs::create_dir_all(dir).expect("mkdir fake proton");
    let script = "#!/bin/sh\n\
        echo proton-args:$@\n\
        echo compat:$STEAM_COMPAT_DATA_PATH prefix:$WINEPREFIX\n\
        echo home:$HOME; ls /home\n\
        test -w /proton && echo proton-writable || echo proton-readonly\n\
        python3 -c \"import socket; s=socket.socket(); s.settimeout(3); \
        print('net', s.connect_ex(('1.1.1.1',53)))\"\n";
    let bin = dir.join("proton");
    fs::write(&bin, script).expect("write fake proton");
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).expect("chmod fake proton");
}

#[test]
fn fake_proton_wraps_with_prefix_readonly_and_net_off() {
    let Some(ctx) = ctx("proton") else { return };
    if !require_python3("proton") {
        return;
    }
    let fake = ctx.base.join("FakeProton");
    write_fake_proton(&fake);

    let mut req = request(&ctx, vec!["/work/game/Game.exe".into(), "-windowed".into()]);
    req.proton = true;
    req.cpu = "400%".to_string();
    req.mem = "8G".to_string();
    req.pids = 1024;
    let opts = ExecOptions {
        proton_dir: Some(fake.clone()),
        ..ExecOptions::default()
    };
    let out = run(&ctx, &req, &opts);
    let text = stdout(&out);
    assert!(
        text.contains("proton-args:run /work/game/Game.exe -windowed"),
        "{}",
        detail(&out)
    );
    assert!(
        text.contains("compat:/home/sandbox/proton-compat"),
        "{}",
        detail(&out)
    );
    assert!(
        text.contains("prefix:/home/sandbox/proton-compat/pfx"),
        "{}",
        detail(&out)
    );
    assert!(text.contains("proton-readonly"), "{}", detail(&out));
    assert!(
        !text.contains(&*ctx.host.home.to_string_lossy()),
        "{}",
        detail(&out)
    );
    assert!(!text.contains("net 0"), "{}", detail(&out));
}

#[test]
fn print_cmd_equivalent_creates_no_profile() {
    // build_command is what --print-cmd runs; it must be side-effect free
    // and carry the cgroup caps, network isolation and Proton surface.
    let Some(ctx) = ctx("printcmd") else { return };
    let fake = ctx.base.join("FakeProton");
    write_fake_proton(&fake);

    let mut req = request(&ctx, vec!["/work/game/Game.exe".into()]);
    req.proton = true;
    req.cpu = "400%".to_string();
    req.mem = "8G".to_string();
    req.pids = 1024;
    let opts = ExecOptions {
        proton_dir: Some(fake),
        ..ExecOptions::default()
    };
    let built = build(&ctx, &req, &opts);
    let argv = built.argv.join(" ");
    assert!(argv.contains("CPUQuota=400%"), "{argv}");
    assert!(argv.contains("MemoryMax=8G"), "{argv}");
    assert!(argv.contains("--unshare-net"), "{argv}");
    assert!(
        !ctx.base.join("profiles").join(&ctx.profile).exists(),
        "build/print-cmd must not create the profile"
    );
}

#[test]
fn network_shared_reaches_loopback_listener() {
    // Positive control for network_off_by_default: with --net the shared
    // namespace really can reach a host loopback listener, so the
    // off-by-default failure is isolation, not a broken network stack.
    let Some(ctx) = ctx("neton") else { return };
    if !require_python3("neton") {
        return;
    }
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let port = listener.local_addr().expect("addr").port();
    let script = format!(
        "python3 -c \"import socket; s=socket.create_connection(('127.0.0.1',{port}),3); print('connected')\""
    );
    let mut req = request(&ctx, vec!["/bin/sh".into(), "-c".into(), script]);
    req.net = true;
    let out = run(&ctx, &req, &ExecOptions::default());
    assert!(stdout(&out).contains("connected"), "{}", detail(&out));
    // And without --net the same listener is unreachable.
    let script = format!(
        "python3 -c \"import socket; s=socket.socket(); s.settimeout(3); print(s.connect_ex(('127.0.0.1',{port})))\""
    );
    let req = request(&ctx, vec!["/bin/sh".into(), "-c".into(), script]);
    let out = run(&ctx, &req, &ExecOptions::default());
    let code = stdout(&out);
    assert!(
        !code.trim().is_empty() && code.trim() != "0",
        "{}",
        detail(&out)
    );
}

#[test]
fn rm_refused_while_run_lock_held() {
    let Some(ctx) = ctx("rmlock") else { return };
    ensure_profile(&ctx.base, &ctx.profile).expect("ensure_profile");
    let lock = lock_profile(&ctx.base, &ctx.profile, false).expect("shared lock");
    let result = remove_profile(&ctx.base, &ctx.profile);
    assert!(
        result.is_err(),
        "rm under a held run lock must refuse, got {result:?}"
    );
    drop(lock);
    remove_profile(&ctx.base, &ctx.profile).expect("remove after lock released");
}
