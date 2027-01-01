//! Split from the former single file; see the parent module.

use super::{
    base_dir, build_command, die, ensure_profile, exit, lock_profile, provision_host_dlls,
    validate_spawn_paths, Bind, Command, ExecOptions, ExitStatusExt, FsProbe, HostEnv, Path,
    PathBuf, RunRequest, HELP,
};

#[derive(Default)]
pub(crate) struct RunArgs {
    pub(crate) name: String,
    pub(crate) cpu: Option<String>,
    pub(crate) mem: Option<String>,
    pub(crate) pids: Option<u32>,
    pub(crate) net: bool,
    pub(crate) gui: bool,
    pub(crate) audio: bool,
    pub(crate) input: bool,
    pub(crate) proton: bool,
    pub(crate) proton_dir: Option<PathBuf>,
    pub(crate) binds: Vec<Bind>,
    pub(crate) env: Vec<(String, String)>,
    pub(crate) window_mode: String,
    pub(crate) window_resolution: String,
    pub(crate) print_cmd: bool,
    pub(crate) steam_bridge_app_id: Option<u32>,
}

pub(crate) fn expand_user(path: &str) -> PathBuf {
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
pub(crate) fn parse_bind(spec: &str) -> Result<Bind, String> {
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

pub(crate) fn parse_env(spec: &str) -> Result<(String, String), String> {
    let (key, value) = spec
        .split_once('=')
        .ok_or_else(|| format!("--env expects KEY=VAL, got {spec:?}"))?;
    Ok((key.to_string(), value.to_string()))
}

/// Parse an inline boolean value (`--net=false`). Anything that is not
/// an explicit true/false is an error: silently treating `--net=false`
/// as "flag present" once shared the host network.
pub(crate) fn parse_bool(flag: &str, value: &str) -> Result<bool, String> {
    match value.to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" => Ok(true),
        "false" | "0" | "no" => Ok(false),
        _ => Err(format!(
            "{flag} expects true or false, got {value:?} (write {flag} or {flag}=false)"
        )),
    }
}

/// Value of a boolean flag: bare flag is true, `--flag=false` is false.
pub(crate) fn bool_flag(flag: &str, inline: &Option<String>) -> Result<bool, String> {
    match inline {
        None => Ok(true),
        Some(v) => parse_bool(flag, v),
    }
}

/// Parse run/shell options. Returns the options and the command (empty for
/// shell, or when the user gave none). The first non-option token, or
/// everything after `--`, is the command verbatim.
pub(crate) fn parse_run_args(args: &[String]) -> Result<(RunArgs, Vec<String>), String> {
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
pub(crate) fn shell_quote(arg: &str) -> String {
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
pub(crate) fn run_defaults(opts: &RunArgs) -> (String, String, u32) {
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
pub(crate) fn print_cmd_note(base: &Path, name: &str) -> String {
    let prof = base.join("profiles").join(name);
    format!(
        "note: this command presupposes the profile skeleton exists at {}          (home/, work/steamapps/common/game, home/proton-compat,          home/steam-client, mode 0700); a real `sandbox run` creates it          under a per-profile lock before spawning",
        prof.display()
    )
}

pub(crate) fn cmd_run(args: &[String], shell: bool) -> i32 {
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
