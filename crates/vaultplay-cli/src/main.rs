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

mod backup_cmd;
mod dll_cmd;
mod room_cmd;
mod run_cmd;

use backup_cmd::cmd_backup;
use dll_cmd::cmd_dlls;
use room_cmd::cmd_room;
use run_cmd::{cmd_run, expand_user, parse_bool};
#[cfg(test)]
use run_cmd::{parse_run_args, print_cmd_note, run_defaults, shell_quote, RunArgs};

#[cfg(test)]
mod tests;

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
