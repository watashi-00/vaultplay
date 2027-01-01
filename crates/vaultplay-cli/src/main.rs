//! sandbox: run untrusted commands/apps isolated on this machine.
//!
//! Thin CLI over vaultplay-exec. All isolation policy lives in the exec
//! crate; this file only parses arguments, prints warnings, ensures the
//! profile after a successful pure build, and spawns argv directly
//! (never through a shell string).

use std::io::{BufRead, Write};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{exit, Command};

use vaultplay_core::{Bind, Library, RunRequest};
use vaultplay_exec::{
    base_dir, build_command, doctor, doctor_exit_code, ensure_profile, list_profiles, lock_profile,
    profile_dir, provision_host_dlls, remove_profile, running_scopes, validate_spawn_paths,
    ExecOptions, FsProbe, HostEnv,
};

const VERSION: &str = env!("CARGO_PKG_VERSION");

const HELP: &str = "\
sandbox: run untrusted commands/apps isolated on this machine.

Layers (defense in depth, not a VM):
  1. systemd-run --user --scope  -> dedicated cgroup v2 with CPUQuota,
     MemoryMax, MemorySwapMax=0 and TasksMax (pids) limits.
  2. bubblewrap                  -> user/mount/pid/ipc/uts/cgroup namespaces,
     network namespace WITHOUT connectivity by default, read-only system
     dirs, isolated HOME and /work per profile, all capabilities dropped,
     no access to the real home (no SSH keys, browser profile, tokens).

Usage:
  sandbox run [options] -- <command> [args...]
  sandbox shell [options]
  sandbox list
  sandbox rm <name> [--yes]
  sandbox doctor
  sandbox backup export DEST [--game ID]
  sandbox backup import SRC
  sandbox dlls <game.exe> [--name PROFILE] [--install --yes]
  sandbox dlls --package ID [--name PROFILE] --install --yes
  sandbox room <status|provision|grant|host|join> (see sandbox room --help)
  sandbox --version

Run/shell options:
  --name NAME     profile name (default: default). Each profile keeps its
                  own home/ and work/ under ~/.local/share/sandbox-manager/
                  (override with $SANDBOX_MANAGER_HOME).
  --cpu PERCENT   CPU quota, e.g. 50% or 200% for two cores.
                  Default: 200%, or 400% with --proton.
  --mem SIZE      memory cap, e.g. 512M, 4G.
                  Default: 4G, or 8G with --proton.
  --pids N        max processes/threads (8..65536).
                  Default: 512, or 1024 with --proton.
  --net           share the HOST network namespace (default: NO network).
                  Loopback services and the LAN become reachable, not just
                  the internet.
  --gui           expose one display transport and GPU render nodes.
                  Native programs follow the session (Wayland session ->
                  Wayland socket, X11 session -> single X11 socket);
                  --proton uses X11/XWayland first because Wine needs it.
  --audio         expose one audio socket (Pulse preferred, else
                  PipeWire). This grants microphone capture and
                  monitoring, not just playback.
  --input         expose joystick devices only (/dev/input/js*); keyboard
                  and mouse arrive through the display socket, never raw
                  evdev (evdev-only controllers will not work).
  --proton        run a Windows .exe through Proton: implies --gui --audio
                  --input, mounts Proton read-only at /proton, keeps the
                  Wine prefix inside the profile, network still OFF.
  --proton-dir DIR
                  Proton build to use (default: newest found under Steam's
                  compatibilitytools.d / steamapps/common, or
                  $SANDBOX_PROTON_DIR). An invalid explicit value is an
                  error, never a silent fallback.
                  Native Windows DLLs placed in
                  ~/.local/share/sandbox-manager/host-dlls/{i386,x86_64}
                  are copied into every profile's prefix (syswow64 /
                  system32) before each Proton run.
  --bind SRC:DST[:ro|rw]
                  extra bind mount; SRC must be absolute, DST absolute
                  inside the sandbox and may not shadow protected paths.
                  Sources that are the home directory, a credential store
                  (~/.ssh, ~/.config, ...), the session runtime dir, a
                  sandbox profile or a system tree (/etc, /sys, /proc,
                  /dev) are refused; a specific game folder inside the
                  home (~/Games/<game>) is allowed with a warning.
                  Repeatable.
                  Example: --bind ~/Downloads/game:/work/game:ro
  --mount SRC DST ro|rw
                  like --bind, for source paths containing ':'.
  --env KEY=VAL   extra environment variable from the exact allowlist
                  (locale/terminal, PRIME offload such as DRI_PRIME and
                  __NV_PRIME_RENDER_OFFLOAD, named MangoHud/DXVK/VKD3D/
                  Wine/Proton/SDL/Mesa tuning knobs). Prefixes are not
                  accepted. Repeatable.
  --steam-bridge APPID
                  limited Steam bridge (Proton only): bind only the host
                  steamclient.so libraries read-only and set SteamAppId,
                  so the game can talk to your running, logged-in Steam
                  client. No home, config or credential files enter.
  --window MODE[:RES]
                  default, virtual-desktop:1024x768 or
                  contained:1024x768 (gamescope; host focus loss does
                  not deactivate the game). Implies --gui.
  --print-cmd     print the systemd-run/bwrap command and exit, without
                  creating the profile or running anything. The printed
                  command presupposes the profile skeleton already
                  exists (a real run creates it); see the note printed
                  to stderr.

Boolean flags (--net, --gui, --audio, --input, --proton, --print-cmd)
accept an explicit value: --net=false really means no network.

Not applied, by design: no seccomp filter and no per-profile disk
quota. CPU, memory, swap and pids are capped via cgroup v2; a program
can still fill its profile directory and use any syscall the kernel
allows an unprivileged user.

Examples:
  sandbox run -- ./untrusted-binary
  sandbox run --name mygame --proton
      --bind ~/Downloads/MyGame:/work/steamapps/common/game:ro
      -- /work/steamapps/common/game/Game.exe
  sandbox shell --name test
";

fn die(msg: &str) -> ! {
    eprintln!("sandbox: {msg}");
    exit(2);
}

#[derive(Default)]
struct RunArgs {
    name: String,
    cpu: Option<String>,
    mem: Option<String>,
    pids: Option<u32>,
    net: bool,
    gui: bool,
    audio: bool,
    input: bool,
    proton: bool,
    proton_dir: Option<PathBuf>,
    binds: Vec<Bind>,
    env: Vec<(String, String)>,
    window_mode: String,
    window_resolution: String,
    print_cmd: bool,
    steam_bridge_app_id: Option<u32>,
}

fn expand_user(path: &str) -> PathBuf {
    if path == "~" {
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home);
        }
    } else if let Some(rest) = path.strip_prefix("~/") {
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home).join(rest);
        }
    }
    PathBuf::from(path)
}

/// Parse `--bind SRC:DST[:ro|rw]`. Paths containing ':' need --mount.
fn parse_bind(spec: &str) -> Result<Bind, String> {
    let (spec, writable) = if let Some(s) = spec.strip_suffix(":ro") {
        (s, false)
    } else if let Some(s) = spec.strip_suffix(":rw") {
        (s, true)
    } else {
        (spec, false)
    };
    let (src, dst) = spec.split_once(':').ok_or_else(|| {
        format!("--bind expects SRC:DST[:ro|rw], got {spec:?} (use --mount for paths with ':')")
    })?;
    if src.is_empty() || dst.is_empty() {
        return Err(format!("--bind expects SRC:DST[:ro|rw], got {spec:?}"));
    }
    Ok(Bind {
        src: expand_user(src),
        dst: dst.to_string(),
        writable,
    })
}

fn parse_env(spec: &str) -> Result<(String, String), String> {
    let (key, value) = spec
        .split_once('=')
        .ok_or_else(|| format!("--env expects KEY=VAL, got {spec:?}"))?;
    Ok((key.to_string(), value.to_string()))
}

/// Parse an inline boolean value (`--net=false`). Anything that is not
/// an explicit true/false is an error: silently treating `--net=false`
/// as "flag present" once shared the host network.
fn parse_bool(flag: &str, value: &str) -> Result<bool, String> {
    match value.to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" => Ok(true),
        "false" | "0" | "no" => Ok(false),
        _ => Err(format!(
            "{flag} expects true or false, got {value:?} (write {flag} or {flag}=false)"
        )),
    }
}

/// Value of a boolean flag: bare flag is true, `--flag=false` is false.
fn bool_flag(flag: &str, inline: &Option<String>) -> Result<bool, String> {
    match inline {
        None => Ok(true),
        Some(v) => parse_bool(flag, v),
    }
}

/// Parse run/shell options. Returns the options and the command (empty for
/// shell, or when the user gave none). The first non-option token, or
/// everything after `--`, is the command verbatim.
fn parse_run_args(args: &[String]) -> Result<(RunArgs, Vec<String>), String> {
    let mut opts = RunArgs {
        name: "default".to_string(),
        window_mode: "default".to_string(),
        window_resolution: "1280x720".to_string(),
        ..RunArgs::default()
    };
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--" {
            return Ok((opts, args[i + 1..].to_vec()));
        }
        // --flag=value form for value options.
        let (flag, inline_value) = match arg.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f.to_string(), Some(v.to_string())),
            _ => (arg.clone(), None),
        };
        let take_value = |i: &mut usize, what: &str| -> Result<String, String> {
            if let Some(v) = &inline_value {
                return Ok(v.clone());
            }
            *i += 1;
            args.get(*i)
                .cloned()
                .ok_or_else(|| format!("{what} expects a value"))
        };
        match flag.as_str() {
            "--name" => opts.name = take_value(&mut i, "--name")?,
            "--cpu" => opts.cpu = Some(take_value(&mut i, "--cpu")?),
            "--mem" => opts.mem = Some(take_value(&mut i, "--mem")?),
            "--pids" => {
                let v = take_value(&mut i, "--pids")?;
                opts.pids = Some(
                    v.parse::<u32>()
                        .map_err(|_| format!("--pids expects a number, got {v:?}"))?,
                );
            }
            "--proton-dir" => {
                let v = take_value(&mut i, "--proton-dir")?;
                opts.proton_dir = Some(expand_user(&v));
            }
            "--bind" => {
                let v = take_value(&mut i, "--bind")?;
                opts.binds.push(parse_bind(&v)?);
            }
            "--mount" => {
                if inline_value.is_some() {
                    return Err("--mount expects SRC DST ro|rw as separate arguments".to_string());
                }
                let src = take_value(&mut i, "--mount")?;
                let dst = take_value(&mut i, "--mount")?;
                let mode = take_value(&mut i, "--mount")?;
                let writable = match mode.as_str() {
                    "ro" => false,
                    "rw" => true,
                    other => return Err(format!("--mount mode must be ro or rw, got {other:?}")),
                };
                opts.binds.push(Bind {
                    src: expand_user(&src),
                    dst,
                    writable,
                });
            }
            "--window" => {
                let v = take_value(&mut i, "--window")?;
                let (mode, resolution) = match v.split_once(':') {
                    Some((mode, resolution)) => (mode, resolution),
                    None => (v.as_str(), "1280x720"),
                };
                if !["default", "virtual-desktop", "contained"].contains(&mode) {
                    return Err(format!(
                        "--window expects default, virtual-desktop[:RES] or contained[:RES], got {v:?}"
                    ));
                }
                opts.window_mode = mode.to_string();
                opts.window_resolution = resolution.to_string();
                opts.gui = true;
            }
            "--steam-bridge" => {
                let v = take_value(&mut i, "--steam-bridge")?;
                let id = v.parse::<u32>().ok().filter(|id| *id > 0).ok_or_else(|| {
                    format!("--steam-bridge expects a positive Steam app id, got {v:?}")
                })?;
                opts.steam_bridge_app_id = Some(id);
                opts.proton = true;
            }
            "--env" => {
                let v = take_value(&mut i, "--env")?;
                opts.env.push(parse_env(&v)?);
            }
            "--net" => opts.net = bool_flag("--net", &inline_value)?,
            "--gui" => opts.gui = bool_flag("--gui", &inline_value)?,
            "--audio" => opts.audio = bool_flag("--audio", &inline_value)?,
            "--input" => opts.input = bool_flag("--input", &inline_value)?,
            "--proton" => opts.proton = bool_flag("--proton", &inline_value)?,
            "--print-cmd" => opts.print_cmd = bool_flag("--print-cmd", &inline_value)?,
            "--help" | "-h" if inline_value.is_none() => {
                print!("{HELP}");
                exit(0);
            }
            other if other.starts_with('-') && other.len() > 1 => {
                return Err(format!("unknown option {other:?} (see sandbox --help)"));
            }
            _ => return Ok((opts, args[i..].to_vec())),
        }
        i += 1;
    }
    Ok((opts, Vec::new()))
}

/// Shell-quote one argv element for --print-cmd display only. The quoted
/// form is never executed.
fn shell_quote(arg: &str) -> String {
    if !arg.is_empty()
        && arg.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(
                    b,
                    b'-' | b'_' | b'.' | b'/' | b':' | b'=' | b',' | b'+' | b'%'
                )
        })
    {
        arg.to_string()
    } else {
        format!("'{}'", arg.replace('\'', "'\\''"))
    }
}

/// Resource defaults differ with Proton (games need more headroom);
/// documented in --help so the divergence is a choice, not a surprise.
fn run_defaults(opts: &RunArgs) -> (String, String, u32) {
    if opts.proton {
        (
            opts.cpu.clone().unwrap_or_else(|| "400%".to_string()),
            opts.mem.clone().unwrap_or_else(|| "8G".to_string()),
            opts.pids.unwrap_or(1024),
        )
    } else {
        (
            opts.cpu.clone().unwrap_or_else(|| "200%".to_string()),
            opts.mem.clone().unwrap_or_else(|| "4G".to_string()),
            opts.pids.unwrap_or(512),
        )
    }
}

/// Note printed (stderr) with --print-cmd: the command alone does not
/// create the profile it mounts.
fn print_cmd_note(base: &Path, name: &str) -> String {
    let prof = base.join("profiles").join(name);
    format!(
        "note: this command presupposes the profile skeleton exists at {}          (home/, work/steamapps/common/game, home/proton-compat,          home/steam-client, mode 0700); a real `sandbox run` creates it          under a per-profile lock before spawning",
        prof.display()
    )
}

fn cmd_run(args: &[String], shell: bool) -> i32 {
    let (opts, command) = match parse_run_args(args) {
        Ok(v) => v,
        Err(e) => die(&e),
    };
    let command = if shell {
        if !command.is_empty() {
            die("shell takes no command argument");
        }
        // Inside the sandbox /bin is a symlink to usr/bin.
        let shell_path = if Path::new("/usr/bin/bash").exists() {
            "/bin/bash"
        } else {
            "/bin/sh"
        };
        vec![shell_path.to_string(), "-l".to_string()]
    } else {
        if command.is_empty() {
            die("no command given (use: sandbox run [options] -- <command>)");
        }
        command
    };

    let (cpu, mem, pids) = run_defaults(&opts);
    let command = if opts.window_mode == "virtual-desktop" && opts.proton && !shell {
        let mut wrapped = vec![
            "explorer".to_string(),
            format!("/desktop=VaultPlay,{}", opts.window_resolution),
        ];
        let mut game = command;
        if let Some(program) = game.first_mut() {
            if let Some(rest) = program.strip_prefix('/') {
                *program = format!("Z:\\{}", rest.replace('/', "\\"));
            }
        }
        wrapped.append(&mut game);
        wrapped
    } else {
        command
    };

    let req = RunRequest {
        profile: opts.name.clone(),
        cpu,
        mem,
        pids,
        net: opts.net,
        network_mode: if opts.net { "lan".into() } else { "off".into() },
        proton: opts.proton,
        binds: opts.binds.clone(),
        command,
        cwd: None,
        input_devices: Vec::new(),
        input_devices_explicit: false,
        extra_env: Vec::new(),
        window_mode: opts.window_mode.clone(),
        window_resolution: opts.window_resolution.clone(),
        steam_bridge_app_id: opts.steam_bridge_app_id,
    };
    let exec_opts = ExecOptions {
        gui: opts.gui,
        audio: opts.audio,
        input: opts.input,
        proton_dir: opts.proton_dir.clone(),
        extra_env: opts.env.clone(),
        wrap_proton: !shell,
    };

    let base = base_dir();
    let host = HostEnv::from_env();
    let probe = FsProbe::real();

    // Pure build first: validation failures and --print-cmd create nothing.
    let mut built = match build_command(&base, &req, &exec_opts, &host, &probe) {
        Ok(b) => b,
        Err(e) => die(&e.to_string()),
    };
    for warning in &built.warnings {
        eprintln!("sandbox: WARNING {warning}");
    }
    if let Some(proton_dir) = &built.proton_dir {
        eprintln!(
            "sandbox: Proton {} (read-only), prefix in profile {}, network {}",
            proton_dir.display(),
            opts.name,
            if opts.net { "SHARED with host" } else { "off" }
        );
    }

    if opts.print_cmd {
        eprintln!("sandbox: {}", print_cmd_note(&base, &opts.name));
        let line: Vec<String> = built.argv.iter().map(|a| shell_quote(a)).collect();
        println!("{}", line.join(" "));
        return 0;
    }

    // Shared profile lock across ensure+spawn+wait: `sandbox rm` takes it
    // exclusively and cannot delete the profile under this run.
    let _lock = match lock_profile(&base, &opts.name, false) {
        Ok(lock) => lock,
        Err(e) => die(&e.to_string()),
    };
    if let Err(e) = ensure_profile(&base, &opts.name) {
        die(&e.to_string());
    }
    // Rebuild after ensure so profile-local synthetic files such as
    // /etc/machine-id are included in the actual spawn argv.
    built = match build_command(&base, &req, &exec_opts, &host, &probe) {
        Ok(b) => b,
        Err(e) => die(&e.to_string()),
    };
    // Re-check planted symlinks at bind/cookie destinations now that the
    // skeleton exists, immediately before spawning.
    if let Err(e) = validate_spawn_paths(&base, &req) {
        die(&e.to_string());
    }
    if req.proton {
        match provision_host_dlls(&base, &opts.name) {
            Ok(dlls) if !dlls.is_empty() => eprintln!(
                "sandbox: provisioned native DLL(s) into profile {}: {}",
                opts.name,
                dlls.join(", ")
            ),
            Ok(_) => {}
            Err(e) => die(&e.to_string()),
        }
    }

    let (program, rest) = match built.argv.split_first() {
        Some(v) => v,
        None => die("internal error: empty command"),
    };
    let mut child = match Command::new(program).args(rest).spawn() {
        Ok(c) => c,
        Err(e) => die(&format!("cannot run {program}: {e} (run: sandbox doctor)")),
    };
    match child.wait() {
        Ok(status) => match status.code() {
            Some(code) => code,
            None => 128 + status.signal().unwrap_or(0),
        },
        Err(e) => die(&format!("cannot wait for {program}: {e}")),
    }
}

fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "K", "M", "G", "T"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes}B")
    } else {
        format!("{value:.1}{}", UNITS[unit])
    }
}

fn cmd_list() -> i32 {
    let base = base_dir();
    match list_profiles(&base) {
        Ok(profiles) if profiles.is_empty() => {
            println!("no profiles yet");
            0
        }
        Ok(profiles) => {
            for (name, size, path) in profiles {
                println!("{name}\t{}\t{}", human_size(size), path.display());
            }
            0
        }
        Err(e) => die(&e.to_string()),
    }
}

fn cmd_rm(args: &[String]) -> i32 {
    let mut name: Option<String> = None;
    let mut yes = false;
    for arg in args {
        match arg.as_str() {
            "--yes" | "-y" => yes = true,
            other if other.starts_with("--yes=") => {
                match parse_bool("--yes", &other["--yes=".len()..]) {
                    Ok(v) => yes = v,
                    Err(e) => die(&e),
                }
            }
            "--help" | "-h" => {
                println!("usage: sandbox rm <name> [--yes]");
                return 0;
            }
            other if other.starts_with('-') => die(&format!("unknown option {other:?}")),
            other => {
                if name.is_some() {
                    die("rm takes exactly one profile name");
                }
                name = Some(other.to_string());
            }
        }
    }
    let name = match name {
        Some(n) => n,
        None => die("usage: sandbox rm <name> [--yes]"),
    };
    let base = base_dir();
    match profile_dir(&base, &name) {
        Ok(dir) if dir.is_dir() => {}
        Ok(_) => die(&format!("profile does not exist: {name}")),
        Err(e) => die(&e.to_string()),
    }

    // Fail closed before prompting: unknown running state refuses.
    match running_scopes(&name) {
        Ok(running) if !running.is_empty() => {
            die(&format!(
                "profile {name} is running ({}); stop it before removing",
                running.join(", ")
            ));
        }
        Ok(_) => {}
        Err(e) => die(&e.to_string()),
    }

    if !yes {
        let dir = base.join("profiles").join(&name);
        print!(
            "Delete profile {name} and all its files in {}? [y/N] ",
            dir.display()
        );
        let _ = std::io::stdout().flush();
        let mut answer = String::new();
        if std::io::stdin().lock().read_line(&mut answer).is_err() {
            die("cannot read confirmation");
        }
        if !matches!(
            answer.trim().to_ascii_lowercase().as_str(),
            "y" | "yes" | "s" | "sim"
        ) {
            println!("aborted");
            return 1;
        }
    }

    // remove_profile re-checks running state and symlinks (fail closed).
    match remove_profile(&base, &name) {
        Ok(()) => {
            println!("removed {}", base.join("profiles").join(&name).display());
            0
        }
        Err(e) => die(&e.to_string()),
    }
}

fn cmd_dlls(args: &[String]) -> i32 {
    let mut exe: Option<PathBuf> = None;
    let mut profile = "default".to_string();
    let mut install = false;
    let mut yes = false;
    let mut package_id: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--name" => {
                i += 1;
                profile = args
                    .get(i)
                    .cloned()
                    .unwrap_or_else(|| die("--name expects a value"));
            }
            "--install" => install = true,
            "--package" => {
                i += 1;
                package_id = Some(
                    args.get(i)
                        .cloned()
                        .unwrap_or_else(|| die("--package expects a catalog id")),
                );
            }
            "--yes" | "-y" => yes = true,
            "--help" | "-h" => {
                println!("usage: sandbox dlls <game.exe> [--name PROFILE] [--install --yes]");
                println!("       sandbox dlls --package ID [--name PROFILE] --install --yes");
                for package in vaultplay_core::DLL_PACKAGES {
                    println!("  package: {} ({})", package.id, package.name);
                }
                return 0;
            }
            other if !other.starts_with("--") && exe.is_none() => exe = Some(expand_user(other)),
            other => die(&format!("unknown dlls option {other:?}")),
        }
        i += 1;
    }
    if let Some(id) = &package_id {
        let Some(package) = vaultplay_core::package_by_id(id) else {
            die(&format!(
                "unknown dll package {id:?}; run sandbox dlls --help"
            ));
        };
        if !install || !yes {
            die("--package downloads and runs official redistributable installers in the profile; pass --install --yes to confirm");
        }
        let base = base_dir();
        let profile_dir = base.join("profiles").join(&profile);
        let missing = vec![vaultplay_core::MissingDll {
            dll: package.dlls.first().copied().unwrap_or("").to_string(),
            package: Some(package),
        }];
        let mut packages = vaultplay_core::packages_for_missing(&missing);
        if !packages.iter().any(|p| p.id == package.id) {
            packages.push(package);
        }
        // packages_for_missing also returns siblings sharing the
        // anchor DLL (dotnet 4.0/4.8 share clr.dll); keep only the
        // requested package and its prerequisites.
        let mut keep: Vec<&str> = vec![package.id];
        let mut stack: Vec<&str> = package.requires.to_vec();
        while let Some(req) = stack.pop() {
            keep.push(req);
            if let Some(req_package) = vaultplay_core::package_by_id(req) {
                stack.extend(req_package.requires.iter().copied());
            }
        }
        packages.retain(|p| keep.contains(&p.id));
        let requested: Vec<String> = package.dlls.iter().map(|d| d.to_string()).collect();
        return install_dll_packages(&base, &profile_dir, &profile, packages, &requested);
    }
    let exe = exe.unwrap_or_else(|| {
        die("usage: sandbox dlls <game.exe> [--name PROFILE] [--install --yes]")
    });
    let imports = vaultplay_core::pe_imports_file(&exe)
        .unwrap_or_else(|| die(&format!("cannot parse PE imports of {}", exe.display())));
    println!("arch: {}", imports.arch.unwrap_or("unknown"));
    let base = base_dir();
    let profile_dir = base.join("profiles").join(&profile);
    let game_dir = exe.parent().map(|d| d.to_path_buf());
    let mut missing = Vec::new();
    for dll in &imports.dlls {
        let package = vaultplay_core::package_for_dll(dll);
        let present = vaultplay_core::dll_present(&profile_dir, game_dir.as_deref(), dll);
        match package {
            Some(package) if !present => {
                println!("missing: {dll} (official package available)");
                missing.push(vaultplay_core::MissingDll {
                    dll: dll.clone(),
                    package: Some(package),
                });
            }
            Some(_) => println!("present: {dll}"),
            None => {
                if let Some(guidance) = vaultplay_core::dll_guidance(dll) {
                    println!("missing: {dll} (no automatable official package)");
                    println!("  {guidance}");
                }
            }
        }
    }
    if missing.is_empty() {
        println!("no catalog DLLs missing for profile {profile}");
        return 0;
    }
    let packages = vaultplay_core::packages_for_missing_arch(&missing, imports.arch);
    if !install {
        println!("run with --install --yes to download (SHA-256 pinned) and install into profile {profile}");
        return 1;
    }
    if !yes {
        die("--install downloads and runs official redistributable installers in the profile; pass --yes to confirm");
    }
    let requested: Vec<String> = missing.iter().map(|m| m.dll.clone()).collect();
    install_dll_packages(&base, &profile_dir, &profile, packages, &requested)
}

fn install_dll_packages(
    base: &Path,
    profile_dir: &Path,
    profile: &str,
    packages: Vec<&'static vaultplay_core::DllPackage>,
    requested: &[String],
) -> i32 {
    for package in packages {
        println!("downloading {} ...", package.name);
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let mut last_mb = u64::MAX;
        let mut progress = |downloaded: u64| {
            let mb = downloaded / (1024 * 1024);
            if mb != last_mb {
                last_mb = mb;
                println!("  {} MB downloaded", mb);
            }
        };
        if let Err(e) =
            vaultplay_core::download_dll_package_progress(base, package, &cancel, &mut progress)
        {
            die(&e.to_string());
        }
        let steps: Vec<(Vec<String>, Option<String>)> = {
            let mut first = if package.file_name.ends_with(".msi") {
                vec![
                    "msiexec.exe".to_string(),
                    "/i".to_string(),
                    format!("/work/redist/{}", package.file_name),
                ]
            } else {
                vec![format!("/work/redist/{}", package.file_name)]
            };
            first.extend(package.install_args.iter().map(|a| a.to_string()));
            let mut steps = vec![(first, None)];
            if let Some(second) = package.second_command {
                steps.push((
                    second.iter().map(|a| a.to_string()).collect(),
                    package.second_command_cwd.map(|cwd| cwd.to_string()),
                ));
            }
            steps
        };
        for (command, cwd) in steps {
            let _ = std::fs::create_dir_all(profile_dir.join("work/redist"));
            let req = RunRequest {
                profile: profile.to_string(),
                cpu: "400%".into(),
                mem: "8G".into(),
                pids: 1024,
                net: false,
                network_mode: "off".into(),
                proton: true,
                binds: vec![Bind {
                    src: base.join("redist").join(package.file_name),
                    dst: format!("/work/redist/{}", package.file_name),
                    writable: false,
                }],
                command,
                cwd,
                input_devices: Vec::new(),
                input_devices_explicit: true,
                extra_env: Vec::new(),
                window_mode: "default".into(),
                window_resolution: "1280x720".into(),
                steam_bridge_app_id: None,
            };
            let exec_opts = ExecOptions {
                gui: true,
                audio: false,
                input: false,
                proton_dir: None,
                extra_env: Vec::new(),
                wrap_proton: true,
            };
            let host = HostEnv::from_env();
            let probe = FsProbe::real();
            let _lock = lock_profile(base, profile, false).unwrap_or_else(|e| die(&e.to_string()));
            ensure_profile(base, profile).unwrap_or_else(|e| die(&e.to_string()));
            let built = build_command(base, &req, &exec_opts, &host, &probe)
                .unwrap_or_else(|e| die(&e.to_string()));
            validate_spawn_paths(base, &req).unwrap_or_else(|e| die(&e.to_string()));
            let (program, rest) = built
                .argv
                .split_first()
                .unwrap_or_else(|| die("empty command"));
            let status = Command::new(program)
                .args(rest)
                .status()
                .unwrap_or_else(|e| die(&format!("cannot run installer: {e}")));
            if !vaultplay_core::redist_exit_is_success(status.code()) {
                die(&format!(
                    "{} installer exited with {}",
                    package.name, status
                ));
            }
        }
        if package.id == "directx-jun2010" {
            vaultplay_core::cleanup_directx_extraction(profile_dir);
        }
        let absent = vaultplay_core::verify_package_dlls(profile_dir, package, requested);
        if !absent.is_empty() {
            die(&format!(
                "{} installed but {} still missing from profile",
                package.name,
                absent.join(", ")
            ));
        }
        println!("installed and verified: {}", package.name);
    }
    0
}

fn cmd_doctor() -> i32 {
    let base = base_dir();
    let host = HostEnv::from_env();
    let checks = doctor(&base, &host);
    for check in &checks {
        if check.ok {
            println!("ok    {}: {}", check.name, check.detail);
        } else if check.required {
            println!("FAIL  {}: {}", check.name, check.detail);
            if !check.fix.is_empty() {
                println!("      fix: {}", check.fix);
            }
        } else {
            // Optional surface (display/audio/Proton): a headless host is
            // not a broken sandbox, so this warns without failing.
            println!("WARN  {} (optional): {}", check.name, check.detail);
            if !check.fix.is_empty() {
                println!("      fix: {}", check.fix);
            }
        }
    }
    doctor_exit_code(&checks)
}

const ROOM_HELP: &str = "\
sandbox room: EasyTier multiplayer rooms (Open to world).

Usage:
  sandbox room status
  sandbox room provision
  sandbox room grant
  sandbox room host [--name GAME] [--ports 9999,27015] [options]
  sandbox room join <invite-code> [options]

Host mints an invite code and stays in the foreground; guests run
join with that code on their own machine. Each side runs its own
game instance; the room is a virtual LAN (host 10.144.144.1) with
UDP broadcast discovery relayed between peers. Ctrl-C closes the
room and the invite dies with it.

Options:
  --name GAME     game name used in the room name (host only)
  --ports CSV     discovery UDP ports to relay (host only; default
                  9999,27015,27016,7777,28960)
  Rooms always use the TUN device; there is no no-TUN/SOCKS5
  fallback. Without the one-time grant, host/join fail naming it.
  --relay URL     EasyTier relay/peer URL (repeatable; replaces the
                  public defaults)
  --no-relay      no relay peers (direct/LAN only, pair with
                  --listen on the host and --relay tcp://host:port
                  on the guest)
  --listen URL    easytier-core listener URL (repeatable)
  --capture-bind  reflector captures by binding discovery ports
                  (testing/fallback; can conflict with the game)
  --control-bind IP --control-port N --peer-control IP:PORT
                  reflector control addressing overrides (testing
                  two rooms on one machine)
  --grant         run the one-time polkit permission grant first
                  (CAP_NET_ADMIN for the TUN, CAP_NET_RAW for the
                  broadcast reflector)
";

fn cmd_room(args: &[String]) -> i32 {
    use vaultplay_exec::room::{
        ensure_easytier, grant_room_capabilities, install_stop_signal_handler, room_prerequisites,
        start_room, RoomConfig, RoomRole,
    };
    let base = base_dir();
    let Some((action, rest)) = args.split_first() else {
        print!("{ROOM_HELP}");
        return 2;
    };
    match action.as_str() {
        "--help" | "-h" | "help" => {
            print!("{ROOM_HELP}");
            0
        }
        "status" => {
            let prerequisites = room_prerequisites(&base);
            match &prerequisites.easytier {
                Some(binaries) => println!(
                    "easytier: {} ({}) at {}",
                    binaries.version,
                    binaries.source,
                    binaries.core.display()
                ),
                None => println!(
                    "easytier: pinned build not provisioned (sandbox room provision downloads it; unpinned overrides are rejected)"
                ),
            }
            match &prerequisites.helper {
                Some(helper) => println!("reflector helper: {}", helper.display()),
                None => println!("reflector helper: not found next to the sandbox binary"),
            }
            println!(
                "TUN permission (CAP_NET_ADMIN): {}",
                if prerequisites.tun_capability {
                    "granted"
                } else {
                    "not granted"
                }
            );
            println!(
                "broadcast capture permission (CAP_NET_RAW): {}",
                if prerequisites.capture_capability {
                    "granted"
                } else {
                    "not granted"
                }
            );
            println!(
                "helper caller authorization: {}",
                if vaultplay_exec::privilege::current_uid_is_authorized() {
                    "authorized"
                } else {
                    "not authorized (run sandbox room grant)"
                }
            );
            0
        }
        "provision" => {
            let mut progress = |message: &str| println!("{message}");
            match ensure_easytier(&base, &mut progress) {
                Ok(binaries) => {
                    println!("ready: {} ({})", binaries.core.display(), binaries.version);
                    0
                }
                Err(e) => die(&e.to_string()),
            }
        }
        "grant" => {
            let mut progress = |message: &str| println!("{message}");
            if let Err(e) = ensure_easytier(&base, &mut progress) {
                die(&e.to_string());
            }
            match grant_room_capabilities(&base) {
                Ok(()) => {
                    println!("room permissions granted (TUN + broadcast capture)");
                    0
                }
                Err(e) => die(&e.to_string()),
            }
        }
        "host" | "join" => {
            let role = if action == "host" {
                RoomRole::Host
            } else {
                RoomRole::Guest
            };
            let mut name = "game".to_string();
            let mut ports: Option<Vec<u16>> = None;
            let mut grant = false;
            let mut relays: Vec<String> = Vec::new();
            let mut no_relay = false;
            let mut listeners: Vec<String> = Vec::new();
            let mut capture_bind = false;
            let mut control_bind: Option<std::net::Ipv4Addr> = None;
            let mut control_port: Option<u16> = None;
            let mut peer_control: Option<std::net::SocketAddrV4> = None;
            let mut invite_code: Option<String> = None;
            let mut index = 0;
            while index < rest.len() {
                let arg = &rest[index];
                let mut value = |flag: &str| -> String {
                    index += 1;
                    rest.get(index)
                        .cloned()
                        .unwrap_or_else(|| die(&format!("{flag} needs a value")))
                };
                match arg.as_str() {
                    "--name" => name = value("--name"),
                    "--ports" => {
                        let csv = value("--ports");
                        ports = Some(
                            vaultplay_core::parse_discovery_ports(&csv)
                                .unwrap_or_else(|e| die(&e.to_string())),
                        );
                    }
                    "--grant" => grant = true,
                    "--relay" => relays.push(value("--relay")),
                    "--no-relay" => no_relay = true,
                    "--listen" => listeners.push(value("--listen")),
                    "--capture-bind" => capture_bind = true,
                    "--control-bind" => {
                        let text = value("--control-bind");
                        control_bind =
                            Some(text.parse().unwrap_or_else(|_| {
                                die(&format!("invalid --control-bind {text:?}"))
                            }));
                    }
                    "--control-port" => {
                        let text = value("--control-port");
                        control_port =
                            Some(text.parse().unwrap_or_else(|_| {
                                die(&format!("invalid --control-port {text:?}"))
                            }));
                    }
                    "--peer-control" => {
                        let text = value("--peer-control");
                        peer_control =
                            Some(text.parse().unwrap_or_else(|_| {
                                die(&format!("invalid --peer-control {text:?}"))
                            }));
                    }
                    other if !other.starts_with("--") && invite_code.is_none() => {
                        invite_code = Some(other.to_string());
                    }
                    other => die(&format!(
                        "unknown room option {other:?} (see sandbox room --help)"
                    )),
                }
                index += 1;
            }
            let invite = match role {
                RoomRole::Host => {
                    let mut entropy = [0u8; 16];
                    use std::io::Read;
                    std::fs::File::open("/dev/urandom")
                        .and_then(|mut file| file.read_exact(&mut entropy))
                        .unwrap_or_else(|e| die(&format!("cannot mint invite: {e}")));
                    let mut invite = vaultplay_core::RoomInvite::mint(&name, &entropy);
                    if let Some(ports) = ports {
                        invite.discovery_ports = ports;
                    }
                    invite
                }
                RoomRole::Guest => {
                    let Some(code) = invite_code else {
                        die("usage: sandbox room join <invite-code>");
                    };
                    vaultplay_core::RoomInvite::parse(&code)
                        .unwrap_or_else(|e| die(&format!("invalid invite: {e}")))
                }
            };
            if grant {
                let mut progress = |message: &str| println!("{message}");
                if let Err(e) = ensure_easytier(&base, &mut progress) {
                    die(&e.to_string());
                }
                if let Err(e) = grant_room_capabilities(&base) {
                    die(&e.to_string());
                }
            }
            let mut config = RoomConfig::new(base.clone(), invite, role);
            if no_relay {
                config.relays = Vec::new();
            } else if !relays.is_empty() {
                config.relays = relays;
            }
            config.listeners = listeners;
            config.capture_bind_fallback = capture_bind;
            config.control_bind = control_bind;
            if let Some(port) = control_port {
                config.control_port = port;
            }
            config.peer_control = peer_control;
            // Ctrl-C during startup cancels it instead of letting
            // sidecars spawn after the user asked to close.
            let stop = install_stop_signal_handler();
            let cancel = config.cancel.clone();
            std::thread::spawn(move || {
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
                cancel.cancel();
            });
            let mut progress = |message: &str| println!("{message}");
            let session = match start_room(config, &mut progress) {
                Ok(session) => session,
                Err(e) => die(&e.to_string()),
            };
            let snapshot = session.snapshot();
            println!("room invite: {}", snapshot.invite_code);
            println!(
                "you are the {} at {}; host is at {}. Ctrl-C closes the room.",
                snapshot.role.label(),
                snapshot.own_ipv4,
                snapshot.host_ipv4
            );
            let mut printed_log_seq: Option<u64> = None;
            let mut last_state = String::new();
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                let snapshot = session.snapshot();
                for line in
                    vaultplay_exec::room::room_log_new_lines(&snapshot.log_tail, printed_log_seq)
                {
                    println!("{line}");
                }
                if let Some((seq, _)) = snapshot.log_tail.last() {
                    printed_log_seq = Some(*seq);
                }
                let peers: Vec<String> = snapshot
                    .peers
                    .iter()
                    .filter(|peer| {
                        !peer.is_local()
                            && peer.ipv4.map(vaultplay_core::is_room_ip).unwrap_or(false)
                    })
                    .map(|peer| {
                        format!(
                            "{} ({}, {} ms)",
                            peer.ipv4.map(|ip| ip.to_string()).unwrap_or_default(),
                            peer.hostname,
                            peer.lat_ms
                        )
                    })
                    .collect();
                let state = format!(
                    "{}; peers: {}",
                    snapshot.state.label(),
                    if peers.is_empty() {
                        "none yet".to_string()
                    } else {
                        peers.join(", ")
                    }
                );
                if state != last_state {
                    println!("room: {state}");
                    if !snapshot.reflector_stats.is_empty() {
                        println!("reflector: {}", snapshot.reflector_stats);
                    }
                    last_state = state;
                }
                std::thread::sleep(std::time::Duration::from_millis(500));
            }
            println!("closing room…");
            session.stop();
            0
        }
        other => die(&format!(
            "unknown room command {other:?} (see sandbox room --help)"
        )),
    }
}

fn cmd_backup(args: &[String]) -> i32 {
    let usage = "usage: sandbox backup export DEST [--game ID] | sandbox backup import SRC";
    let Some((action, rest)) = args.split_first() else {
        die(usage);
    };
    match action.as_str() {
        "export" => {
            let mut dest: Option<PathBuf> = None;
            let mut game: Option<String> = None;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--game" => {
                        i += 1;
                        game = Some(rest.get(i).cloned().unwrap_or_else(|| die(usage)));
                    }
                    other if other.starts_with("--game=") => {
                        game = Some(other["--game=".len()..].to_string());
                    }
                    other if !other.starts_with('-') && dest.is_none() => {
                        dest = Some(expand_user(other));
                    }
                    _ => die(usage),
                }
                i += 1;
            }
            let dest = dest.unwrap_or_else(|| die(usage));
            let lib = Library::open(base_dir()).unwrap_or_else(|e| die(&e.to_string()));
            match lib.export_backup(&dest, game.as_deref()) {
                Ok(report) => {
                    println!(
                        "backup exported to {} ({} game(s), {} file(s), {} byte(s))",
                        report.path.display(),
                        report.entries,
                        report.files,
                        report.bytes
                    );
                    for warning in &report.warnings {
                        eprintln!("warning: {warning}");
                    }
                    0
                }
                Err(e) => die(&e.to_string()),
            }
        }
        "import" => {
            let [src] = rest else { die(usage) };
            let mut lib = Library::open(base_dir()).unwrap_or_else(|e| die(&e.to_string()));
            match lib.import_backup(&expand_user(src)) {
                Ok(report) => {
                    println!(
                        "backup imported: {} game(s) added, {} already in the library and left untouched",
                        report.entries, report.skipped_entries
                    );
                    for warning in &report.warnings {
                        eprintln!("warning: {warning}");
                    }
                    0
                }
                Err(e) => die(&e.to_string()),
            }
        }
        "--help" | "-h" | "help" => {
            println!("{usage}");
            println!("Export copies the library, covers and per-game saves/settings; the installed game itself is not copied. Import merges and never overwrites existing games.");
            0
        }
        _ => die(usage),
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (action, rest) = match args.split_first() {
        Some((a, r)) => (a.as_str(), r),
        None => {
            print!("{HELP}");
            exit(2);
        }
    };
    let code = match action {
        "run" => cmd_run(rest, false),
        "shell" => cmd_run(rest, true),
        "list" => {
            if rest.iter().any(|a| a == "--help" || a == "-h") {
                println!("usage: sandbox list");
                0
            } else if rest.is_empty() {
                cmd_list()
            } else {
                die("list takes no arguments");
            }
        }
        "rm" => cmd_rm(rest),
        "room" => cmd_room(rest),
        "dlls" => cmd_dlls(rest),
        "backup" => cmd_backup(rest),
        "doctor" => {
            if rest.iter().any(|a| a == "--help" || a == "-h") {
                println!("usage: sandbox doctor");
                0
            } else if rest.is_empty() {
                cmd_doctor()
            } else {
                die("doctor takes no arguments");
            }
        }
        "--version" | "-V" | "version" => {
            println!("sandbox {VERSION}");
            0
        }
        "--help" | "-h" | "help" => {
            print!("{HELP}");
            0
        }
        other => die(&format!("unknown command {other:?} (see sandbox --help)")),
    };
    exit(code);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<(RunArgs, Vec<String>), String> {
        let owned: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        parse_run_args(&owned)
    }

    #[test]
    fn boolean_flags_parse_inline_values() {
        // Every boolean: bare = true, =false really off, =true on,
        // garbage is an error (never silently on).
        for flag in [
            "--net",
            "--gui",
            "--audio",
            "--input",
            "--proton",
            "--print-cmd",
        ] {
            let get = |opts: &RunArgs| match flag {
                "--net" => opts.net,
                "--gui" => opts.gui,
                "--audio" => opts.audio,
                "--input" => opts.input,
                "--proton" => opts.proton,
                _ => opts.print_cmd,
            };
            let (opts, _) = parse(&[flag]).expect("bare flag");
            assert!(get(&opts), "{flag} bare must be true");
            let (opts, _) = parse(&[&format!("{flag}=false")]).expect("=false");
            assert!(!get(&opts), "{flag}=false must be false");
            let (opts, _) = parse(&[&format!("{flag}=true")]).expect("=true");
            assert!(get(&opts), "{flag}=true must be true");
            let (opts, _) = parse(&[&format!("{flag}=0")]).expect("=0");
            assert!(!get(&opts), "{flag}=0 must be false");
            assert!(
                parse(&[&format!("{flag}=maybe")]).is_err(),
                "{flag}=maybe must error"
            );
            assert!(parse(&[&format!("{flag}=")]).is_err(), "{flag}= must error");
        }
        // --net=false after --net turns it back off.
        let (opts, _) = parse(&["--net", "--net=false"]).expect("toggle");
        assert!(!opts.net);
    }

    #[test]
    fn parser_values_and_command_split() {
        let (opts, cmd) = parse(&[
            "--name=game",
            "--cpu",
            "50%",
            "--mem=512M",
            "--pids",
            "64",
            "--env",
            "DXVK_HUD=1",
            "--",
            "/bin/echo",
            "--net",
        ])
        .expect("parse");
        assert_eq!(opts.name, "game");
        assert_eq!(opts.cpu.as_deref(), Some("50%"));
        assert_eq!(opts.mem.as_deref(), Some("512M"));
        assert_eq!(opts.pids, Some(64));
        assert_eq!(opts.env, vec![("DXVK_HUD".to_string(), "1".to_string())]);
        assert_eq!(cmd, vec!["/bin/echo".to_string(), "--net".to_string()]);
        assert!(!opts.net, "command args are not options");
        assert!(parse(&["--bogus"]).is_err());
        assert!(parse(&["--pids", "many"]).is_err());
        assert!(parse(&["--mount=/x"]).is_err());
    }

    #[test]
    fn defaults_differ_for_proton() {
        let (opts, _) = parse(&[]).expect("defaults");
        assert_eq!(
            run_defaults(&opts),
            ("200%".to_string(), "4G".to_string(), 512)
        );
        let (opts, _) = parse(&["--proton"]).expect("proton defaults");
        assert_eq!(
            run_defaults(&opts),
            ("400%".to_string(), "8G".to_string(), 1024)
        );
        let (opts, _) = parse(&["--proton", "--mem=2G"]).expect("explicit wins");
        assert_eq!(run_defaults(&opts).1, "2G");
    }

    #[test]
    fn shell_quote_escapes_for_display() {
        assert_eq!(shell_quote("/usr/bin/bwrap"), "/usr/bin/bwrap");
        assert_eq!(shell_quote("CPUQuota=200%"), "CPUQuota=200%");
        assert_eq!(shell_quote(""), "''");
        assert_eq!(shell_quote("a b"), "'a b'");
        assert_eq!(shell_quote("a'b"), "'a'\\''b'");
        assert_eq!(shell_quote("$(rm -rf /)"), "'$(rm -rf /)'");
    }

    #[test]
    fn print_cmd_note_names_profile_skeleton() {
        let note = print_cmd_note(Path::new("/base"), "game");
        assert!(note.contains("/base/profiles/game"), "{note}");
        assert!(note.contains("presupposes"), "{note}");
    }
}
