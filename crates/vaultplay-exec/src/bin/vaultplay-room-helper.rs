//! vaultplay-room-helper: the only VaultPlay binary that ever
//! carries file capabilities.
//!
//! Modes:
//!   reflect   UDP broadcast reflector for an EasyTier room.
//!             Config arrives as one JSON line on stdin (it
//!             contains the room secret, so it never touches argv
//!             or disk); peer updates and quit follow as JSON
//!             lines. Logs and `STATS ...` lines go to stdout.
//!             Carries CAP_NET_RAW after the one-time grant, so
//!             the caller is authenticated first: when the
//!             process holds the capability, the real uid must be
//!             on the root-owned authorized list written by the
//!             grant. Other local users cannot borrow it.
//!   grant     Run through pkexec as root: set CAP_NET_ADMIN on
//!             the pinned easytier-core and CAP_NET_RAW on this
//!             helper, after validating both (see
//!             `vaultplay_exec::privilege`).
//!   contained-exec
//!             Gamescope child: substitute its nested DISPLAY and
//!             Xwayland socket into the following argv, then exec
//!             it. Needs no capability, so it drops all of them
//!             unconditionally before doing anything else; the
//!             exec'd command never inherits CAP_NET_RAW.
//!   --version Print version.

use std::io::{BufRead, Write};
use std::net::{Ipv4Addr, SocketAddrV4};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use vaultplay_exec::privilege::{authorize_helper_caller, drop_all_capabilities};
use vaultplay_exec::reflector::{
    grant_capabilities, start_reflector, CaptureMode, ReflectorConfig,
};

fn main() -> std::process::ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(|s| s.as_str()) {
        Some("--version") | Some("-V") if args.len() == 1 => {
            println!("vaultplay-room-helper {}", env!("CARGO_PKG_VERSION"));
            std::process::ExitCode::SUCCESS
        }
        Some("grant") => {
            if args.len() != 3 {
                eprintln!("usage: vaultplay-room-helper grant <easytier-core> <helper>");
                return std::process::ExitCode::from(2);
            }
            match grant_capabilities(&PathBuf::from(&args[1]), &PathBuf::from(&args[2])) {
                Ok(()) => std::process::ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("vaultplay-room-helper grant: {e}");
                    std::process::ExitCode::FAILURE
                }
            }
        }
        Some("reflect") if args.len() == 1 => reflect(),
        Some("contained-exec") => contained_exec(&args[1..]),
        _ => {
            eprintln!("usage: vaultplay-room-helper <reflect|grant|contained-exec|--version>");
            std::process::ExitCode::from(2)
        }
    }
}

fn valid_secret(secret: &str) -> bool {
    !secret.is_empty()
        && secret.len() <= 64
        && secret
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Room address, or loopback for same-machine tests. Anything
/// else would let a caller point capture/reinjection at a
/// foreign network with CAP_NET_RAW.
fn valid_reflector_ip(ip: Ipv4Addr) -> bool {
    vaultplay_core::is_room_ip(ip) || ip.is_loopback()
}

fn reflect() -> std::process::ExitCode {
    // Authenticate before reading config or touching sockets:
    // with CAP_NET_RAW held, only a uid that completed the
    // polkit grant may drive capture/reinjection.
    if let Err(e) = authorize_helper_caller() {
        eprintln!("reflector: {e}");
        return std::process::ExitCode::FAILURE;
    }
    let stdin = std::io::stdin();
    let mut lines = stdin.lock().lines();
    let Some(Ok(first)) = lines.next() else {
        eprintln!("reflector: missing config line on stdin");
        return std::process::ExitCode::from(2);
    };
    if first.len() > 16 * 1024 {
        eprintln!("reflector: config line too large");
        return std::process::ExitCode::from(2);
    }
    let config: serde_json::Value = match serde_json::from_str(&first) {
        Ok(config) => config,
        Err(e) => {
            eprintln!("reflector: invalid config JSON: {e}");
            return std::process::ExitCode::from(2);
        }
    };
    let text = |key: &str| {
        config
            .get(key)
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string()
    };
    let parse_peers = |value: Option<&serde_json::Value>| -> Vec<(Ipv4Addr, SocketAddrV4)> {
        value
            .and_then(|v| v.as_array())
            .map(|rows| {
                rows.iter()
                    .take(64)
                    .filter_map(|row| {
                        let room: Ipv4Addr = row.get("room")?.as_str()?.parse().ok()?;
                        let control: SocketAddrV4 = row.get("control")?.as_str()?.parse().ok()?;
                        Some((room, control))
                    })
                    .collect()
            })
            .unwrap_or_default()
    };
    let peers = parse_peers(config.get("peers"));
    let discovery_ports: Vec<u16> = config
        .get("discovery_ports")
        .and_then(|v| v.as_array())
        .map(|rows| {
            rows.iter()
                .take(64)
                .filter_map(|row| row.as_u64())
                .filter_map(|port| u16::try_from(port).ok())
                .collect()
        })
        .unwrap_or_default();
    let capture = match text("capture").as_str() {
        "packet" => CaptureMode::Packet,
        "bind" => CaptureMode::Bind,
        "off" => CaptureMode::Off,
        other => {
            eprintln!("reflector: unknown capture mode {other:?}");
            return std::process::ExitCode::from(2);
        }
    };
    let ip = |key: &str| text(key).parse::<Ipv4Addr>().ok();
    let (Some(own_ipv4), Some(control_bind), Some(reinject_bind)) =
        (ip("own_ipv4"), ip("control_bind"), ip("reinject_bind"))
    else {
        eprintln!("reflector: config carries an invalid IPv4 address");
        return std::process::ExitCode::from(2);
    };
    if !valid_reflector_ip(own_ipv4)
        || !valid_reflector_ip(control_bind)
        || !valid_reflector_ip(reinject_bind)
    {
        eprintln!("reflector: addresses must be room-subnet or loopback");
        return std::process::ExitCode::from(2);
    }
    let control_port = config
        .get("control_port")
        .and_then(|v| v.as_u64())
        .and_then(|port| u16::try_from(port).ok())
        .filter(|port| *port != 0)
        .unwrap_or(vaultplay_core::REFLECTOR_PORT);
    let reflector_config = ReflectorConfig {
        secret: text("secret"),
        own_ipv4,
        control_bind,
        control_port,
        discovery_ports,
        initial_peers: peers,
        capture,
        reinject_bind,
    };
    if !valid_secret(&reflector_config.secret) {
        eprintln!("reflector: config carries no valid room secret");
        return std::process::ExitCode::from(2);
    }
    let logger: Arc<dyn Fn(String) + Send + Sync> = Arc::new(|line: String| {
        let mut stdout = std::io::stdout().lock();
        let _ = writeln!(stdout, "{line}");
        let _ = stdout.flush();
    });
    let handle = match start_reflector(reflector_config, logger) {
        Ok(handle) => handle,
        Err(e) => {
            eprintln!("reflector: {e}");
            return std::process::ExitCode::FAILURE;
        }
    };
    println!("READY reflector up");
    let _ = std::io::stdout().flush();
    let stats = handle.stats();
    let stats_thread = std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_secs(2));
        let mut stdout = std::io::stdout().lock();
        if writeln!(stdout, "STATS {}", stats.summary()).is_err() {
            return;
        }
        let _ = stdout.flush();
    });
    for line in lines {
        let Ok(line) = line else { break };
        if line.len() > 16 * 1024 {
            continue;
        }
        let Ok(update) = serde_json::from_str::<serde_json::Value>(&line) else {
            continue;
        };
        if update.get("quit").and_then(|v| v.as_bool()) == Some(true) {
            break;
        }
        let peers = parse_peers(update.get("peers"));
        if !peers.is_empty() {
            handle.set_peers(&peers);
        }
    }
    handle.stop();
    drop(stats_thread);
    std::process::ExitCode::SUCCESS
}

fn contained_exec(args: &[String]) -> std::process::ExitCode {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    use std::os::unix::process::CommandExt;
    // This mode needs no privilege: shed the file capability
    // before doing anything, so invoking it can never lend
    // CAP_NET_RAW to the exec'd command or its children. (The
    // reflect mode authenticates instead, because it needs the
    // capability; contained window mode must keep working for
    // users who never ran the room grant.)
    if let Err(e) = drop_all_capabilities() {
        eprintln!("contained-exec: {e}");
        return std::process::ExitCode::FAILURE;
    }
    let argv: Vec<String> = match args.first().map(|s| s.as_str()) {
        Some("--") => args[1..].to_vec(),
        _ => args.to_vec(),
    };
    if argv.is_empty() {
        eprintln!("contained-exec: no command given");
        return std::process::ExitCode::from(2);
    }
    let display = std::env::var("DISPLAY").unwrap_or_default();
    let number = display
        .strip_prefix(':')
        .and_then(|rest| rest.split('.').next())
        .and_then(|digits| digits.parse::<u32>().ok());
    let Some(number) = number else {
        eprintln!("contained-exec: gamescope did not provide a local DISPLAY (got {display:?})");
        return std::process::ExitCode::FAILURE;
    };
    let socket = format!("/tmp/.X11-unix/X{number}");
    // The nested Xwayland socket must be a real socket owned by
    // this user, not a symlink or another user's display.
    match std::fs::symlink_metadata(&socket) {
        Ok(meta) if meta.file_type().is_socket() && meta.uid() == unsafe { libc::getuid() } => {}
        Ok(_) => {
            eprintln!("contained-exec: {socket} is not a socket owned by this user");
            return std::process::ExitCode::FAILURE;
        }
        Err(_) => {
            eprintln!("contained-exec: nested Xwayland socket {socket} does not exist");
            return std::process::ExitCode::FAILURE;
        }
    }
    let argv: Vec<String> = argv
        .into_iter()
        .map(|arg| {
            arg.replace("__VAULTPLAY_CONTAINED_DISPLAY__", &format!(":{number}"))
                .replace("__VAULTPLAY_CONTAINED_SOCKET__", &socket)
        })
        .collect();
    let error = std::process::Command::new(&argv[0]).args(&argv[1..]).exec();
    eprintln!("contained-exec: cannot exec {}: {error}", argv[0]);
    std::process::ExitCode::FAILURE
}
