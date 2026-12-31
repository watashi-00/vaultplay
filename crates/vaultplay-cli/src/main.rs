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

use vaultplay_core::{Bind, RunRequest};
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
    print_cmd: bool,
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

    let req = RunRequest {
        profile: opts.name.clone(),
        cpu,
        mem,
        pids,
        net: opts.net,
        proton: opts.proton,
        binds: opts.binds.clone(),
        command,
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
    let built = match build_command(&base, &req, &exec_opts, &host, &probe) {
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
