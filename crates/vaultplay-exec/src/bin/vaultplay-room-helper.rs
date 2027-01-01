//! vaultplay-room-helper: the only VaultPlay binary that ever
//! carries file capabilities.
//!
//! Modes:
//!   reflect   UDP broadcast reflector for an EasyTier room.
//!             Config arrives as one JSON line on stdin (it
//!             contains the room secret, so it never touches argv
//!             or disk); peer updates and quit follow as JSON
//!             lines. Logs and `STATS ...` lines go to stdout.
//!             Carries CAP_NET_RAW after the one-time grant.
//!   grant     Run through pkexec as root: set CAP_NET_ADMIN on
//!             easytier-core and CAP_NET_RAW on this helper, after
//!             validating both belong to the invoking user.
//!   contained-exec
//!             Gamescope child: substitute its nested DISPLAY and
//!             Xwayland socket into the following argv, then exec it.
//!   --version Print version.

use std::io::{BufRead, Write};
use std::net::{Ipv4Addr, SocketAddrV4};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use vaultplay_exec::reflector::{
    grant_capabilities, start_reflector, CaptureMode, ReflectorConfig,
};

fn main() -> std::process::ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(|s| s.as_str()) {
        Some("--version") | Some("-V") => {
            println!("vaultplay-room-helper {}", env!("CARGO_PKG_VERSION"));
            std::process::ExitCode::SUCCESS
        }
        Some("grant") => {
            let (Some(core), Some(helper)) = (args.get(1), args.get(2)) else {
                eprintln!("usage: vaultplay-room-helper grant <easytier-core> <helper>");
                return std::process::ExitCode::from(2);
            };
            match grant_capabilities(&PathBuf::from(core), &PathBuf::from(helper)) {
                Ok(()) => std::process::ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("vaultplay-room-helper grant: {e}");
                    std::process::ExitCode::FAILURE
                }
            }
        }
        Some("reflect") => reflect(),
        Some("contained-exec") => contained_exec(&args[1..]),
        _ => {
            eprintln!("usage: vaultplay-room-helper <reflect|grant|contained-exec|--version>");
            std::process::ExitCode::from(2)
        }
    }
}

fn reflect() -> std::process::ExitCode {
    let stdin = std::io::stdin();
    let mut lines = stdin.lock().lines();
    let Some(Ok(first)) = lines.next() else {
        eprintln!("reflector: missing config line on stdin");
        return std::process::ExitCode::from(2);
    };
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
    let ip = |key: &str, fallback: Ipv4Addr| text(key).parse().unwrap_or(fallback);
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
        "bind" => CaptureMode::Bind,
        "off" => CaptureMode::Off,
        _ => CaptureMode::Packet,
    };
    let reflector_config = ReflectorConfig {
        secret: text("secret"),
        own_ipv4: ip("own_ipv4", Ipv4Addr::LOCALHOST),
        control_bind: ip("control_bind", Ipv4Addr::LOCALHOST),
        control_port: config
            .get("control_port")
            .and_then(|v| v.as_u64())
            .and_then(|port| u16::try_from(port).ok())
            .unwrap_or(vaultplay_core::REFLECTOR_PORT),
        discovery_ports,
        initial_peers: peers,
        capture,
        reinject_bind: ip("reinject_bind", Ipv4Addr::LOCALHOST),
    };
    if reflector_config.secret.is_empty() {
        eprintln!("reflector: config carries no room secret");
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
    use std::os::unix::process::CommandExt;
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
    if !std::path::Path::new(&socket).exists() {
        eprintln!("contained-exec: nested Xwayland socket {socket} does not exist");
        return std::process::ExitCode::FAILURE;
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
