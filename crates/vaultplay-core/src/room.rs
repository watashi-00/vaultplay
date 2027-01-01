//! Multiplayer rooms ("Open to world").
//!
//! Default play is network-off: a new game gets no connectivity
//! until the user opts in. LAN mode shares the host network
//! namespace, so localhost servers and LAN broadcast discovery work
//! with no setup. Opening a game to the world starts an EasyTier
//! room: every participant joins the same virtual LAN through a
//! public relay, UDP broadcast discovery is relayed inside the room
//! by the VaultPlay reflector, and the invite code is the only thing
//! players exchange.
//!
//! This module is pure: it mints/parses invite codes, builds the
//! `easytier-core` command line, parses `easytier-cli` peer output
//! and defines the reflector wire format. Spawning and supervising
//! the sidecars belongs to vaultplay-exec. See docs/multiplayer.md.

use crate::{Error, Result};
use std::net::Ipv4Addr;

/// Shared EasyTier nodes used when a room is opened. Rooms still
/// work peer-to-peer when NAT allows; shared nodes only help
/// discovery and carry traffic that cannot go direct. Broadcast
/// stays inside the room network. The old official
/// public.easytier.cn/top nodes stopped resolving in late 2026, so
/// these are long-lived community shared nodes; `--relay` (CLI)
/// or a self-hosted node replaces them.
pub const DEFAULT_RELAYS: [&str; 6] = [
    // Project relay fallback (Oracle, sa-saopaulo-1): relays only
    // vaultplay-* rooms, so it cannot be abused as a public relay.
    "tcp://147.15.1.242:11010",
    "udp://147.15.1.242:11010",
    "tcp://easytier.weiai.org.cn:11010",
    "udp://easytier.weiai.org.cn:11010",
    "tcp://225284.xyz:11010",
    "udp://us01.225284.xyz:11010",
];

/// Room subnet. The host is always `.1` (announced in the invite so
/// guests and direct-IP joins have a stable target); guests take a
/// random slot in `.2..=.250` and the supervisor re-rolls on the
/// rare collision with a peer already in the room. DHCP is never
/// used: it can renumber a guest mid-session and break a game host
/// already announced by address.
pub const ROOM_NETWORK: Ipv4Addr = Ipv4Addr::new(10, 144, 144, 0);
pub const ROOM_HOST_IP: Ipv4Addr = Ipv4Addr::new(10, 144, 144, 1);
pub const ROOM_BROADCAST: Ipv4Addr = Ipv4Addr::new(10, 144, 144, 255);
pub const ROOM_GUEST_MIN: u8 = 2;
pub const ROOM_GUEST_MAX: u8 = 250;

/// UDP port the broadcast reflector uses between room peers. It is
/// bound on the room address only, so only room members can reach
/// it, and every packet is tagged with the room secret.
pub const REFLECTOR_PORT: u16 = 41414;

/// Generic LAN-discovery UDP ports relayed by default. This is a
/// starting set of well-known discovery ports, not a per-game
/// hardcode: the invite carries the port list and the host can
/// override it, so any game's discovery port can be relayed.
pub const DEFAULT_DISCOVERY_PORTS: [u16; 5] = [9999, 27015, 27016, 7777, 28960];

/// TUN interface name for the room.
pub const ROOM_DEV_NAME: &str = "vaultplay0";

pub fn room_ip(slot: u8) -> Ipv4Addr {
    Ipv4Addr::new(10, 144, 144, slot)
}

pub fn is_room_ip(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    octets[..3] == [10, 144, 144] && octets[3] != 0 && octets[3] != 255
}

/// A room invite: network name + secret, encoded as one code the
/// host shares. Anyone with the code can join the room, so it is
/// generated per room and never reused across games by default.
/// The code also carries the host's room address and the discovery
/// ports to relay, so a guest needs nothing else.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoomInvite {
    pub network_name: String,
    pub network_secret: String,
    pub host_ipv4: Ipv4Addr,
    pub discovery_ports: Vec<u16>,
}

impl RoomInvite {
    /// Mint a fresh invite for a game. `entropy` is 16 random bytes
    /// from the caller (the core never reads /dev/urandom itself so
    /// tests stay deterministic).
    pub fn mint(game_name: &str, entropy: &[u8; 16]) -> RoomInvite {
        let slug: String = game_name
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .take(16)
            .collect::<String>()
            .to_ascii_lowercase();
        let slug = if slug.is_empty() { "game".into() } else { slug };
        RoomInvite {
            network_name: format!("vaultplay-{slug}-{}", hex(&entropy[..4])),
            network_secret: hex(&entropy[4..]),
            host_ipv4: ROOM_HOST_IP,
            discovery_ports: DEFAULT_DISCOVERY_PORTS.to_vec(),
        }
    }

    /// Single-line code shown in the UI and pasted by guests:
    /// `vaultplay://room/<name>/<secret>?host=<ip>&ports=<csv>`.
    pub fn code(&self) -> String {
        let ports: Vec<String> = self.discovery_ports.iter().map(|p| p.to_string()).collect();
        format!(
            "vaultplay://room/{}/{}?host={}&ports={}",
            self.network_name,
            self.network_secret,
            self.host_ipv4,
            ports.join(",")
        )
    }

    pub fn parse(code: &str) -> Result<RoomInvite> {
        let rest = code
            .trim()
            .strip_prefix("vaultplay://room/")
            .ok_or_else(|| Error::msg("invite code must start with vaultplay://room/"))?;
        let (path, query) = match rest.split_once('?') {
            Some((path, query)) => (path, Some(query)),
            None => (rest, None),
        };
        let (name, secret) = path
            .split_once('/')
            .ok_or_else(|| Error::msg("invite code is missing its secret"))?;
        let valid = |s: &str| {
            !s.is_empty()
                && s.len() <= 64
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        };
        if !valid(name) || !valid(secret) {
            return Err(Error::msg("invite code contains invalid characters"));
        }
        // Legacy codes without a query keep the defaults.
        let mut invite = RoomInvite {
            network_name: name.to_string(),
            network_secret: secret.to_string(),
            host_ipv4: ROOM_HOST_IP,
            discovery_ports: DEFAULT_DISCOVERY_PORTS.to_vec(),
        };
        if let Some(query) = query {
            for pair in query.split('&') {
                let Some((key, value)) = pair.split_once('=') else {
                    return Err(Error::msg("invite code has a malformed parameter"));
                };
                match key {
                    "host" => {
                        let ip: Ipv4Addr = value
                            .parse()
                            .map_err(|_| Error::msg("invite host address is invalid"))?;
                        if !is_room_ip(ip) {
                            return Err(Error::msg(
                                "invite host address is outside the room subnet",
                            ));
                        }
                        invite.host_ipv4 = ip;
                    }
                    "ports" => {
                        invite.discovery_ports = parse_discovery_ports(value)?;
                    }
                    _ => return Err(Error::msg("invite code has an unknown parameter")),
                }
            }
        }
        Ok(invite)
    }
}

/// Parse a comma-separated discovery port list: 1-16 unique ports,
/// never the reflector control port itself.
pub fn parse_discovery_ports(text: &str) -> Result<Vec<u16>> {
    let mut ports: Vec<u16> = Vec::new();
    for part in text.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let port: u16 = part
            .parse()
            .map_err(|_| Error::msg(format!("invalid discovery port {part:?}")))?;
        if port == 0 || port == REFLECTOR_PORT {
            return Err(Error::msg(format!("discovery port {port} is not allowed")));
        }
        if !ports.contains(&port) {
            ports.push(port);
        }
    }
    if ports.is_empty() || ports.len() > 16 {
        return Err(Error::msg("invite must carry 1 to 16 discovery ports"));
    }
    Ok(ports)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// How the room sidecar attaches to the machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RoomTransport {
    /// TUN device: the room looks like a real LAN interface, so
    /// broadcast discovery (via the reflector) and direct IP join
    /// both work. Creating the TUN device needs CAP_NET_ADMIN,
    /// granted once to the managed easytier-core binary through
    /// polkit; the game itself never gets privileges.
    Tun,
    /// No TUN: SOCKS5 + port forwards only. Direct-IP games can be
    /// forwarded, broadcast discovery cannot. Fallback when the
    /// user declines the privilege prompt.
    NoTun,
}

impl RoomTransport {
    pub fn label(self) -> &'static str {
        match self {
            RoomTransport::Tun => "TUN",
            RoomTransport::NoTun => "no-TUN (SOCKS5/port-forward)",
        }
    }
}

/// Environment carrying the room secret to the sidecar, kept out
/// of argv. The runner merges this into the child environment.
pub fn easytier_env(invite: &RoomInvite) -> Vec<(String, String)> {
    vec![(
        "ET_NETWORK_SECRET".to_string(),
        invite.network_secret.clone(),
    )]
}

/// Options for one participant's `easytier-core` invocation beyond
/// the invite itself.
#[derive(Clone, Debug)]
pub struct EasytierOptions {
    pub hostname: String,
    pub ipv4: Ipv4Addr,
    pub transport: RoomTransport,
    pub relays: Vec<String>,
    /// RPC portal for easytier-cli status queries, loopback only.
    pub rpc_portal: String,
    /// Extra listeners (tests / LAN-only rooms). Empty keeps the
    /// EasyTier defaults, which NAT traversal needs.
    pub listeners: Vec<String>,
    /// NoTun only: UDP port forwards `local -> host room address`
    /// for the discovery/game ports, so a guest can at least reach
    /// the host by unicast. Empty in TUN mode.
    pub port_forwards: Vec<String>,
    /// NoTun only: SOCKS5 listen port on loopback. Chosen free by
    /// the supervisor so two rooms on one machine do not collide.
    pub socks5_port: u16,
}

/// Build the `easytier-core` argv for one room participant.
/// `program` is the resolved binary path; the secret never appears
/// in argv (see [`easytier_env`]).
pub fn easytier_command(
    program: &str,
    invite: &RoomInvite,
    options: &EasytierOptions,
) -> Vec<String> {
    let mut argv = vec![
        program.to_string(),
        "--network-name".into(),
        invite.network_name.clone(),
        "--hostname".into(),
        options.hostname.clone(),
        "--ipv4".into(),
        options.ipv4.to_string(),
        "--dev-name".into(),
        ROOM_DEV_NAME.into(),
        "--rpc-portal".into(),
        options.rpc_portal.clone(),
        "--rpc-portal-whitelist".into(),
        "127.0.0.1/32".into(),
        // Never relay foreign networks through this machine: the
        // room is invite-only and this PC is not a public relay.
        "--relay-network-whitelist".into(),
        String::new(),
        "--latency-first".into(),
        "true".into(),
        // EasyTier dumps its full config (secret included) at INFO;
        // keep the sidecar at WARN and redact on capture as well.
        "--console-log-level".into(),
        "warn".into(),
    ];
    match options.transport {
        RoomTransport::Tun => {}
        RoomTransport::NoTun => {
            argv.push("--no-tun".into());
            argv.push("true".into());
            argv.push("--socks5".into());
            argv.push(options.socks5_port.to_string());
            for forward in &options.port_forwards {
                argv.push("--port-forward".into());
                argv.push(forward.clone());
            }
        }
    }
    if !options.listeners.is_empty() {
        argv.push("--listeners".into());
        argv.extend(options.listeners.iter().cloned());
    }
    if !options.relays.is_empty() {
        argv.push("--peers".into());
        argv.extend(options.relays.iter().cloned());
    }
    argv
}

/// One peer as reported by `easytier-cli -o json peer list`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoomPeer {
    pub ipv4: Option<Ipv4Addr>,
    pub hostname: String,
    /// "Local" for this machine, otherwise the path cost label
    /// EasyTier reports (direct/relay hops).
    pub cost: String,
    pub lat_ms: String,
    pub version: String,
}

impl RoomPeer {
    pub fn is_local(&self) -> bool {
        self.cost == "Local"
    }
}

/// Parse `easytier-cli -o json peer list` output. Unknown fields
/// are ignored so a pinned-version bump does not break status.
pub fn parse_peer_list(json: &str) -> Result<Vec<RoomPeer>> {
    let value: serde_json::Value = serde_json::from_str(json)
        .map_err(|e| Error::msg(format!("invalid easytier-cli peer output: {e}")))?;
    let Some(rows) = value.as_array() else {
        return Err(Error::msg("easytier-cli peer output is not a list"));
    };
    let text = |row: &serde_json::Value, key: &str| {
        row.get(key)
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string()
    };
    Ok(rows
        .iter()
        .map(|row| RoomPeer {
            ipv4: text(row, "ipv4").parse().ok(),
            hostname: text(row, "hostname"),
            cost: text(row, "cost"),
            lat_ms: text(row, "lat_ms"),
            version: text(row, "version"),
        })
        .collect())
}

/// Redact the room secret (and anything shaped like the invite
/// code) from a captured sidecar log line before it is stored or
/// shown. EasyTier prints its config, secret included, at INFO.
pub fn redact_room_secret(line: &str, secret: &str) -> String {
    if secret.is_empty() {
        return line.to_string();
    }
    line.replace(secret, "<room-secret>")
}

// ---------------------------------------------------------------------
// Broadcast reflector wire format.
//
// EasyTier's own UDP broadcast relay is Windows-only, so on Linux
// VaultPlay relays discovery itself: a helper captures UDP
// broadcast on the discovery ports (AF_PACKET, no bind that could
// break the game's own bind), encapsulates each packet to every
// room peer's reflector port, and the receiving helper reinjects
// it locally with the origin peer's room address as source, so
// server browsers see a joinable room IP and replies route back
// through the TUN. Packets are tagged with a truncated keyed hash
// of the room secret; anything without a valid tag is dropped.
// ---------------------------------------------------------------------

pub const REFLECTOR_MAGIC: &[u8; 4] = b"VPR1";
pub const REFLECTOR_MAX_PAYLOAD: usize = 8192;
const REFLECTOR_HEADER: usize = 4 + 1 + 4 + 2 + 2 + 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReflectorKind {
    /// Liveness + peer learning. Payload empty.
    Hello = 1,
    /// A captured broadcast discovery packet to reinject.
    Broadcast = 2,
    /// A unicast reply caught by the reinjector, sent back to the
    /// peer whose query caused it.
    Reply = 3,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReflectorPacket {
    pub kind: ReflectorKind,
    /// Room address of the peer that captured the packet (the
    /// address the receiving game should see as source).
    pub origin_ipv4: Ipv4Addr,
    /// Original source port of the game packet.
    pub origin_port: u16,
    /// Discovery port the packet was captured on / replies to.
    pub discovery_port: u16,
    pub payload: Vec<u8>,
}

fn reflector_tag(secret: &str, body: &[u8]) -> [u8; 8] {
    let mut hasher = crate::sha256::Sha256::new();
    hasher.update(secret.as_bytes());
    hasher.update(&[0]);
    hasher.update(body);
    let digest = hasher.finalize();
    digest[..8].try_into().expect("8 bytes")
}

pub fn encode_reflector_packet(secret: &str, packet: &ReflectorPacket) -> Option<Vec<u8>> {
    if packet.payload.len() > REFLECTOR_MAX_PAYLOAD {
        return None;
    }
    let mut out = Vec::with_capacity(REFLECTOR_HEADER + packet.payload.len());
    out.extend_from_slice(REFLECTOR_MAGIC);
    out.push(packet.kind as u8);
    out.extend_from_slice(&packet.origin_ipv4.octets());
    out.extend_from_slice(&packet.origin_port.to_be_bytes());
    out.extend_from_slice(&packet.discovery_port.to_be_bytes());
    let tag_at = out.len();
    out.extend_from_slice(&[0u8; 8]);
    out.extend_from_slice(&packet.payload);
    let mut tagged = out.clone();
    tagged[tag_at..tag_at + 8].fill(0);
    let tag = reflector_tag(secret, &tagged);
    out[tag_at..tag_at + 8].copy_from_slice(&tag);
    Some(out)
}

pub fn decode_reflector_packet(secret: &str, data: &[u8]) -> Option<ReflectorPacket> {
    if data.len() < REFLECTOR_HEADER || &data[..4] != REFLECTOR_MAGIC {
        return None;
    }
    if data.len() - REFLECTOR_HEADER > REFLECTOR_MAX_PAYLOAD {
        return None;
    }
    let tag_at = REFLECTOR_HEADER - 8;
    let mut tagged = data.to_vec();
    let presented: [u8; 8] = tagged[tag_at..tag_at + 8].try_into().ok()?;
    tagged[tag_at..tag_at + 8].fill(0);
    if reflector_tag(secret, &tagged) != presented {
        return None;
    }
    let kind = match data[4] {
        1 => ReflectorKind::Hello,
        2 => ReflectorKind::Broadcast,
        3 => ReflectorKind::Reply,
        _ => return None,
    };
    Some(ReflectorPacket {
        kind,
        origin_ipv4: Ipv4Addr::new(data[5], data[6], data[7], data[8]),
        origin_port: u16::from_be_bytes([data[9], data[10]]),
        discovery_port: u16::from_be_bytes([data[11], data[12]]),
        payload: data[REFLECTOR_HEADER..].to_vec(),
    })
}

/// Dedup key for a captured broadcast: the same packet seen on
/// several interfaces, or reinjected and captured again, must be
/// relayed once. Keyed on content + origin, not on interface.
pub fn reflector_dedup_key(
    origin_ipv4: Ipv4Addr,
    origin_port: u16,
    discovery_port: u16,
    payload: &[u8],
) -> [u8; 16] {
    let mut hasher = crate::sha256::Sha256::new();
    hasher.update(&origin_ipv4.octets());
    hasher.update(&origin_port.to_be_bytes());
    hasher.update(&discovery_port.to_be_bytes());
    hasher.update(payload);
    let digest = hasher.finalize();
    digest[..16].try_into().expect("16 bytes")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invite_round_trips() {
        let invite = RoomInvite::mint("My Game!", &[7u8; 16]);
        assert!(invite.network_name.starts_with("vaultplay-mygame-"));
        assert_eq!(invite.host_ipv4, ROOM_HOST_IP);
        let parsed = RoomInvite::parse(&invite.code()).expect("parse");
        assert_eq!(parsed, invite);
        assert!(RoomInvite::parse("https://example.com").is_err());
        assert!(RoomInvite::parse("vaultplay://room/only-name").is_err());
        assert!(RoomInvite::parse("vaultplay://room/a b/c").is_err());
    }

    #[test]
    fn legacy_invite_and_custom_ports_parse() {
        let legacy =
            RoomInvite::parse("vaultplay://room/vaultplay-game-abcd/0123abcd").expect("legacy");
        assert_eq!(legacy.host_ipv4, ROOM_HOST_IP);
        assert_eq!(legacy.discovery_ports, DEFAULT_DISCOVERY_PORTS.to_vec());
        let custom =
            RoomInvite::parse("vaultplay://room/n/s?host=10.144.144.1&ports=9999,12345,9999")
                .expect("custom");
        assert_eq!(custom.discovery_ports, vec![9999, 12345]);
        // Host outside the room subnet and reflector port are refused.
        assert!(RoomInvite::parse("vaultplay://room/n/s?host=192.168.1.5").is_err());
        assert!(RoomInvite::parse("vaultplay://room/n/s?ports=41414").is_err());
        assert!(RoomInvite::parse("vaultplay://room/n/s?bogus=1").is_err());
    }

    #[test]
    fn command_carries_room_and_relays_without_secret() {
        let invite = RoomInvite::mint("Game", &[1u8; 16]);
        let argv = easytier_command(
            "/opt/easytier-core",
            &invite,
            &EasytierOptions {
                hostname: "host".into(),
                ipv4: ROOM_HOST_IP,
                transport: RoomTransport::Tun,
                relays: DEFAULT_RELAYS.iter().map(|s| s.to_string()).collect(),
                rpc_portal: "127.0.0.1:15888".into(),
                listeners: Vec::new(),
                port_forwards: Vec::new(),
                socks5_port: 1080,
            },
        );
        assert!(argv.iter().any(|a| a == "--network-name"));
        assert!(argv.iter().any(|a| a == "10.144.144.1"));
        assert!(!argv.iter().any(|a| a == "--no-tun"));
        assert!(!argv.iter().any(|a| a.contains(&invite.network_secret)));
        let guest = easytier_command(
            "easytier-core",
            &invite,
            &EasytierOptions {
                hostname: "guest".into(),
                ipv4: room_ip(7),
                transport: RoomTransport::NoTun,
                relays: Vec::new(),
                rpc_portal: "127.0.0.1:15889".into(),
                listeners: Vec::new(),
                port_forwards: vec!["udp://127.0.0.1:9999/10.144.144.1:9999".into()],
                socks5_port: 11080,
            },
        );
        assert!(guest.iter().any(|a| a == "--no-tun"));
        assert!(guest.iter().any(|a| a == "--socks5"));
        assert!(guest
            .iter()
            .any(|a| a == "udp://127.0.0.1:9999/10.144.144.1:9999"));
        assert!(!guest.iter().any(|a| a == "--dhcp"));
    }

    #[test]
    fn peer_list_parses_cli_json() {
        // Shape captured from easytier-cli 2.6.4 `-o json peer list`.
        let json = r#"[
          {"cidr":"10.144.144.1/24","ipv4":"10.144.144.1","hostname":"host",
           "cost":"Local","lat_ms":"-","loss_rate":"-","rx_bytes":"-",
           "tx_bytes":"-","tunnel_proto":"-","nat_type":"Unknown",
           "id":"3568677620","version":"2.6.4-8428a89d"},
          {"cidr":"10.144.144.7/24","ipv4":"10.144.144.7","hostname":"guest",
           "cost":"p2p","lat_ms":"12.3","version":"2.6.4-8428a89d"}
        ]"#;
        let peers = parse_peer_list(json).expect("parse");
        assert_eq!(peers.len(), 2);
        assert!(peers[0].is_local());
        assert_eq!(peers[1].ipv4, Some(room_ip(7)));
        assert!(parse_peer_list("not json").is_err());
    }

    #[test]
    fn reflector_packet_round_trips_and_rejects_wrong_secret() {
        let packet = ReflectorPacket {
            kind: ReflectorKind::Broadcast,
            origin_ipv4: room_ip(7),
            origin_port: 51000,
            discovery_port: 9999,
            payload: b"server query".to_vec(),
        };
        let encoded = encode_reflector_packet("s3cret", &packet).expect("encode");
        assert_eq!(
            decode_reflector_packet("s3cret", &encoded),
            Some(packet.clone())
        );
        assert_eq!(decode_reflector_packet("wrong", &encoded), None);
        let mut tampered = encoded.clone();
        tampered.push(0);
        assert_eq!(decode_reflector_packet("s3cret", &tampered), None);
        assert_eq!(decode_reflector_packet("s3cret", b"junk"), None);
        let oversized = ReflectorPacket {
            payload: vec![0u8; REFLECTOR_MAX_PAYLOAD + 1],
            ..packet
        };
        assert!(encode_reflector_packet("s3cret", &oversized).is_none());
    }

    #[test]
    fn secret_redaction() {
        assert_eq!(
            redact_room_secret("network_secret = \"abc123\"", "abc123"),
            "network_secret = \"<room-secret>\""
        );
    }
}
