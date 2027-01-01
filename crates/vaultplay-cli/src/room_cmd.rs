//! Split from the former single file; see the parent module.

use super::{base_dir, die};

pub(crate) const ROOM_HELP: &str = "\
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

pub(crate) fn cmd_room(args: &[String]) -> i32 {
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
