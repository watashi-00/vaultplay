//! UDP broadcast reflector for EasyTier rooms.
//!
//! EasyTier's own UDP broadcast relay is Windows-only, so on Linux
//! LAN server-browser discovery needs this: capture UDP broadcast
//! on the room's discovery ports, encapsulate it to every room
//! peer, and reinject it on the other side with the origin peer's
//! room address as source so the game sees a joinable IP and
//! replies route back through the TUN.
//!
//! Capture uses an AF_PACKET socket (CAP_NET_RAW, granted once to
//! the `vaultplay-room-helper` binary through polkit) instead of
//! binding the discovery ports: binding them would break a game
//! that plain-binds the same port, in either start order (verified
//! empirically). A bind-based capture exists only as an explicit
//! test/fallback mode.
//!
//! This engine runs inside the helper process; the supervisor in
//! `room` owns the helper and feeds it peer updates.

use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddrV4, UdpSocket};
use std::os::unix::io::{FromRawFd, RawFd};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use vaultplay_core::{
    decode_reflector_packet, encode_reflector_packet, is_room_ip, reflector_dedup_key,
    ReflectorKind, ReflectorPacket, REFLECTOR_MAX_PAYLOAD,
};

/// Hard caps so a room peer (anyone with the invite) cannot grow
/// reflector state or thread count without bound. A room subnet
/// holds at most 249 guests; 64 active reflectors is far above a
/// real game lobby, and discovery ports are already capped at 16
/// in the invite.
pub const MAX_REFLECTOR_PEERS: usize = 64;
pub const MAX_DISCOVERY_PORTS: usize = 16;
pub const MAX_REPLY_CATCHERS: usize = 64;
const MAX_PENDING: usize = 256;
const MAX_SEEN: usize = 4096;
/// Peers that stop helloing / being fed by the supervisor expire:
/// a departed peer must not keep receiving relayed broadcasts.
pub const PEER_TTL: Duration = Duration::from_secs(30);
const RATE_LIMIT_PER_SEC: u32 = 300;

use crate::Result;

mod capture;

use capture::{bind_capture_loop, packet_capture_loop, send_spoofed};
pub use capture::{parse_udp_frame, CapturedBroadcast};
// The capability grant lives in `privilege` (pinned EasyTier,
// caller authorization); re-exported here for the helper binary.
pub use crate::privilege::{grant_capabilities, has_file_capability, helper_is_privileged};

#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureMode {
    /// AF_PACKET raw capture; needs CAP_NET_RAW. The real mode.
    Packet,
    /// Bind each discovery port with SO_REUSEADDR. Test/fallback
    /// only: a game plain-binding the same port will conflict.
    Bind,
    /// No capture; reinject/relay only.
    Off,
}

#[derive(Clone, Debug)]
pub struct ReflectorConfig {
    pub secret: String,
    /// This machine's room address; peers see it as packet origin.
    pub own_ipv4: Ipv4Addr,
    /// Address the control socket binds (room address in TUN mode,
    /// loopback in tests).
    pub control_bind: Ipv4Addr,
    pub control_port: u16,
    pub discovery_ports: Vec<u16>,
    /// Control addresses of peers known up front (the host, for a
    /// guest). More are learned from hellos and supervisor updates.
    /// (room address, control address) pairs.
    pub initial_peers: Vec<(Ipv4Addr, SocketAddrV4)>,
    pub capture: CaptureMode,
    /// Local address reinjected packets are sent from when raw
    /// source spoofing is unavailable (room address, or loopback
    /// in tests).
    pub reinject_bind: Ipv4Addr,
}

#[derive(Default, Debug)]
pub struct ReflectorStats {
    pub captured: AtomicU64,
    pub relayed: AtomicU64,
    pub reinjected: AtomicU64,
    pub replies: AtomicU64,
    pub dropped_auth: AtomicU64,
    pub dropped_duplicate: AtomicU64,
    pub dropped_rate: AtomicU64,
    pub dropped_subnet: AtomicU64,
    pub peers: AtomicU64,
}

impl ReflectorStats {
    pub fn summary(&self) -> String {
        format!(
            "captured={} relayed={} reinjected={} replies={} peers={} dropped_auth={} dropped_duplicate={} dropped_rate={} dropped_subnet={}",
            self.captured.load(Ordering::Relaxed),
            self.relayed.load(Ordering::Relaxed),
            self.reinjected.load(Ordering::Relaxed),
            self.replies.load(Ordering::Relaxed),
            self.peers.load(Ordering::Relaxed),
            self.dropped_auth.load(Ordering::Relaxed),
            self.dropped_duplicate.load(Ordering::Relaxed),
            self.dropped_rate.load(Ordering::Relaxed),
            self.dropped_subnet.load(Ordering::Relaxed),
        )
    }
}

type Logger = Arc<dyn Fn(String) + Send + Sync>;

struct Shared {
    config: ReflectorConfig,
    log: Logger,
    stats: Arc<ReflectorStats>,
    stop: AtomicBool,
    /// Control addresses of room peers, keyed by room address,
    /// with last-seen time for expiry.
    peers: Mutex<HashMap<Ipv4Addr, (SocketAddrV4, Instant)>>,
    /// Recently relayed/reinjected packets, for dedup.
    seen: Mutex<HashMap<[u8; 16], Instant>>,
    /// Local game sockets that sent discovery packets, keyed by
    /// (discovery port, source port), so unicast replies relayed
    /// back can be delivered to the exact socket that asked.
    pending: Mutex<HashMap<(u16, u16), (SocketAddrV4, Instant)>>,
    /// Reply-catcher sockets already running, by origin port.
    catchers: Mutex<HashMap<u16, Instant>>,
    rate: Mutex<(Instant, u32)>,
}

impl Shared {
    fn log(&self, message: String) {
        (self.log)(message);
    }

    fn peer_addrs(&self) -> Vec<SocketAddrV4> {
        self.peer_addrs_at(Instant::now())
    }

    fn peer_addrs_at(&self, now: Instant) -> Vec<SocketAddrV4> {
        let Ok(mut peers) = self.peers.lock() else {
            return Vec::new();
        };
        peers.retain(|_, (_, seen)| now.duration_since(*seen) < PEER_TTL);
        self.stats
            .peers
            .store(peers.len() as u64, Ordering::Relaxed);
        peers.values().map(|(control, _)| *control).collect()
    }

    fn learn_peer(&self, room_ip: Ipv4Addr, control: SocketAddrV4) -> bool {
        self.learn_peer_at(room_ip, control, Instant::now())
    }

    /// Learn/refresh a peer. Only room-subnet origins count, and
    /// the control address must be that same room address (the
    /// production shape) or loopback (same-machine tests): a peer
    /// must not be able to point relayed traffic at an arbitrary
    /// LAN/internet victim. New peers past the cap are refused;
    /// refreshing a known peer always works.
    fn learn_peer_at(&self, room_ip: Ipv4Addr, control: SocketAddrV4, now: Instant) -> bool {
        if room_ip == self.config.own_ipv4
            || !is_room_ip(room_ip)
            || control.port() == 0
            || (*control.ip() != room_ip && !control.ip().is_loopback())
        {
            self.stats.dropped_subnet.fetch_add(1, Ordering::Relaxed);
            return false;
        }
        let Ok(mut peers) = self.peers.lock() else {
            return false;
        };
        peers.retain(|_, (_, seen)| now.duration_since(*seen) < PEER_TTL);
        if !peers.contains_key(&room_ip) && peers.len() >= MAX_REFLECTOR_PEERS {
            self.stats
                .peers
                .store(peers.len() as u64, Ordering::Relaxed);
            return false;
        }
        let is_new = peers.insert(room_ip, (control, now)).is_none();
        self.stats
            .peers
            .store(peers.len() as u64, Ordering::Relaxed);
        if is_new {
            self.log(format!("reflector: peer {room_ip} reachable at {control}"));
        }
        true
    }

    fn peer_control(&self, room_ip: Ipv4Addr) -> Option<SocketAddrV4> {
        let now = Instant::now();
        let mut peers = self.peers.lock().ok()?;
        peers.retain(|_, (_, seen)| now.duration_since(*seen) < PEER_TTL);
        peers.get(&room_ip).map(|(control, _)| *control)
    }

    /// True if this packet was already handled recently.
    fn already_seen(&self, key: [u8; 16]) -> bool {
        let now = Instant::now();
        if let Ok(mut seen) = self.seen.lock() {
            seen.retain(|_, at| now.duration_since(*at) < Duration::from_secs(3));
            if seen.contains_key(&key) {
                return true;
            }
            if seen.len() >= MAX_SEEN {
                // Bounded memory under a unique-payload flood:
                // drop rather than grow.
                return true;
            }
            seen.insert(key, now);
        }
        false
    }

    fn rate_ok(&self) -> bool {
        self.rate_ok_at(Instant::now())
    }

    /// One shared budget for capture relay, reinjection and reply
    /// relay: discovery is bursty but small, and a broadcast storm
    /// on any path must not amplify across the room.
    fn rate_ok_at(&self, now: Instant) -> bool {
        if let Ok(mut rate) = self.rate.lock() {
            if now.duration_since(rate.0) >= Duration::from_secs(1) {
                *rate = (now, 0);
            }
            rate.1 += 1;
            return rate.1 <= RATE_LIMIT_PER_SEC;
        }
        true
    }
}

pub struct ReflectorHandle {
    shared: Arc<Shared>,
    threads: Vec<std::thread::JoinHandle<()>>,
}

impl ReflectorHandle {
    pub fn stats(&self) -> Arc<ReflectorStats> {
        self.shared.stats.clone()
    }

    pub fn set_peers(&self, peers: &[(Ipv4Addr, SocketAddrV4)]) {
        for (room_ip, control) in peers {
            self.shared.learn_peer(*room_ip, *control);
        }
    }

    pub fn stop(mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
    }
}

/// UDP socket with SO_REUSEADDR set before bind.
pub fn udp_socket_reuse(bind: SocketAddrV4) -> std::io::Result<UdpSocket> {
    // SO_REUSEADDR must be set before bind, and std does not expose
    // it, so the socket is created through libc. Control/reply
    // sockets must coexist with a previous session and, for the
    // reply catcher, with the game's own bind when it allows reuse.
    unsafe {
        let fd = libc::socket(libc::AF_INET, libc::SOCK_DGRAM, 0);
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let one: libc::c_int = 1;
        libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_REUSEADDR,
            &one as *const libc::c_int as *const libc::c_void,
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        );
        let mut addr: libc::sockaddr_in = std::mem::zeroed();
        addr.sin_family = libc::AF_INET as libc::sa_family_t;
        addr.sin_port = bind.port().to_be();
        addr.sin_addr.s_addr = u32::from_ne_bytes(bind.ip().octets());
        if libc::bind(
            fd,
            &addr as *const libc::sockaddr_in as *const libc::sockaddr,
            std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t,
        ) != 0
        {
            let error = std::io::Error::last_os_error();
            libc::close(fd);
            return Err(error);
        }
        Ok(UdpSocket::from_raw_fd(fd))
    }
}

/// Dedupe/cap discovery ports: bind capture spawns a thread per
/// port, so the port list is a thread-count input. Port 0 and the
/// control port itself are never discovery ports.
fn sanitize_discovery_ports(ports: &[u16], control_port: u16) -> Vec<u16> {
    let mut clean: Vec<u16> = Vec::new();
    for port in ports {
        if *port != 0 && *port != control_port && !clean.contains(port) {
            clean.push(*port);
            if clean.len() >= MAX_DISCOVERY_PORTS {
                break;
            }
        }
    }
    clean
}

/// Start the reflector engine. Fails only when the control socket
/// cannot bind; capture problems are logged and reflected in stats
/// so direct-IP play still works without discovery relay.
pub fn start_reflector(mut config: ReflectorConfig, log: Logger) -> Result<ReflectorHandle> {
    config.discovery_ports = sanitize_discovery_ports(&config.discovery_ports, config.control_port);
    config.initial_peers.truncate(MAX_REFLECTOR_PEERS);
    let control = udp_socket_reuse(SocketAddrV4::new(config.control_bind, config.control_port))
        .map_err(|e| {
            crate::ExecError::Message(format!(
                "reflector control socket {}:{} cannot bind: {e}",
                config.control_bind, config.control_port
            ))
        })?;
    control
        .set_read_timeout(Some(Duration::from_millis(500)))
        .ok();
    let shared = Arc::new(Shared {
        log,
        stats: Arc::new(ReflectorStats::default()),
        stop: AtomicBool::new(false),
        peers: Mutex::new(HashMap::new()),
        seen: Mutex::new(HashMap::new()),
        pending: Mutex::new(HashMap::new()),
        catchers: Mutex::new(HashMap::new()),
        rate: Mutex::new((Instant::now(), 0)),
        config,
    });
    for (room_ip, control) in shared.config.initial_peers.clone() {
        shared.learn_peer(room_ip, control);
    }
    let control = Arc::new(control);
    let mut threads = Vec::new();

    // Control receive: hellos, broadcasts to reinject, replies.
    {
        let shared = shared.clone();
        let control = control.clone();
        threads.push(std::thread::spawn(move || control_loop(&shared, &control)));
    }
    // Hello + peer refresh.
    {
        let shared = shared.clone();
        let control = control.clone();
        threads.push(std::thread::spawn(move || hello_loop(&shared, &control)));
    }
    // Capture.
    match shared.config.capture {
        CaptureMode::Packet => {
            let shared = shared.clone();
            let control = control.clone();
            threads.push(std::thread::spawn(move || {
                packet_capture_loop(&shared, &control)
            }));
        }
        CaptureMode::Bind => {
            for port in shared.config.discovery_ports.clone() {
                let shared = shared.clone();
                let control = control.clone();
                threads.push(std::thread::spawn(move || {
                    bind_capture_loop(&shared, &control, port)
                }));
            }
        }
        CaptureMode::Off => {}
    }
    shared.log(format!(
        "reflector: control on {}:{}, discovery ports {:?}, capture {:?}",
        shared.config.control_bind,
        shared.config.control_port,
        shared.config.discovery_ports,
        shared.config.capture
    ));
    Ok(ReflectorHandle { shared, threads })
}

fn send_packet(shared: &Shared, control: &UdpSocket, to: SocketAddrV4, packet: &ReflectorPacket) {
    if let Some(encoded) = encode_reflector_packet(&shared.config.secret, packet) {
        let _ = control.send_to(&encoded, to);
    }
}

fn hello_loop(shared: &Arc<Shared>, control: &Arc<UdpSocket>) {
    while !shared.stop.load(Ordering::Relaxed) {
        let hello = ReflectorPacket {
            kind: ReflectorKind::Hello,
            origin_ipv4: shared.config.own_ipv4,
            origin_port: shared.config.control_port,
            discovery_port: 0,
            payload: Vec::new(),
        };
        for peer in shared.peer_addrs() {
            send_packet(shared, control, peer, &hello);
        }
        for _ in 0..20 {
            if shared.stop.load(Ordering::Relaxed) {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

fn control_loop(shared: &Arc<Shared>, control: &Arc<UdpSocket>) {
    let mut buffer = vec![0u8; REFLECTOR_MAX_PAYLOAD + 1024];
    while !shared.stop.load(Ordering::Relaxed) {
        let (len, from) = match control.recv_from(&mut buffer) {
            Ok((len, from)) => (len, from),
            Err(e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut =>
            {
                continue;
            }
            Err(_) => {
                std::thread::sleep(Duration::from_millis(200));
                continue;
            }
        };
        let Some(packet) = decode_reflector_packet(&shared.config.secret, &buffer[..len]) else {
            shared.stats.dropped_auth.fetch_add(1, Ordering::Relaxed);
            continue;
        };
        let from_v4 = match from {
            std::net::SocketAddr::V4(addr) => addr,
            _ => continue,
        };
        // Origin must be a room-subnet peer other than ourselves:
        // reinjection spoofs this address as source, so accepting
        // an arbitrary origin would let any invite holder spoof
        // any IP into local games. The sender address is learned
        // only through the same validation (room address itself,
        // or loopback in same-machine tests).
        if packet.origin_ipv4 == shared.config.own_ipv4 || !is_room_ip(packet.origin_ipv4) {
            shared.stats.dropped_subnet.fetch_add(1, Ordering::Relaxed);
            continue;
        }
        shared.learn_peer(packet.origin_ipv4, from_v4);
        match packet.kind {
            ReflectorKind::Hello => {}
            ReflectorKind::Broadcast | ReflectorKind::Reply => {
                // Relay path shares the capture rate budget.
                if !shared.rate_ok() {
                    shared.stats.dropped_rate.fetch_add(1, Ordering::Relaxed);
                    continue;
                }
                if packet.kind == ReflectorKind::Broadcast {
                    reinject(shared, control, &packet);
                } else {
                    deliver_reply(shared, &packet);
                }
            }
        }
    }
}

/// A captured local broadcast: encapsulate to every known peer.
fn relay_captured(
    shared: &Arc<Shared>,
    control: &Arc<UdpSocket>,
    src: SocketAddrV4,
    discovery_port: u16,
    payload: &[u8],
) {
    if payload.is_empty() || payload.len() > REFLECTOR_MAX_PAYLOAD {
        return;
    }
    if !shared.rate_ok() {
        shared.stats.dropped_rate.fetch_add(1, Ordering::Relaxed);
        return;
    }
    let key = reflector_dedup_key(shared.config.own_ipv4, src.port(), discovery_port, payload);
    if shared.already_seen(key) {
        shared
            .stats
            .dropped_duplicate
            .fetch_add(1, Ordering::Relaxed);
        return;
    }
    shared.stats.captured.fetch_add(1, Ordering::Relaxed);
    if let Ok(mut pending) = shared.pending.lock() {
        pending.retain(|_, (_, at)| at.elapsed() < Duration::from_secs(30));
        if pending.len() < MAX_PENDING || pending.contains_key(&(discovery_port, src.port())) {
            pending.insert((discovery_port, src.port()), (src, Instant::now()));
        }
    }
    let packet = ReflectorPacket {
        kind: ReflectorKind::Broadcast,
        origin_ipv4: shared.config.own_ipv4,
        origin_port: src.port(),
        discovery_port,
        payload: payload.to_vec(),
    };
    for peer in shared.peer_addrs() {
        send_packet(shared, control, peer, &packet);
        shared.stats.relayed.fetch_add(1, Ordering::Relaxed);
    }
}

/// Reinject a peer's broadcast locally. Source is the origin
/// peer's room address (raw-spoofed when CAP_NET_RAW allows) so
/// the game browser shows a joinable room IP; destination is
/// loopback on the discovery port, which reaches games listening
/// on 0.0.0.0 without spraying the physical LAN again.
fn reinject(shared: &Arc<Shared>, control: &Arc<UdpSocket>, packet: &ReflectorPacket) {
    if !shared
        .config
        .discovery_ports
        .contains(&packet.discovery_port)
        || packet.origin_port == 0
    {
        return;
    }
    let key = reflector_dedup_key(
        packet.origin_ipv4,
        packet.origin_port,
        packet.discovery_port,
        &packet.payload,
    );
    if shared.already_seen(key) {
        shared
            .stats
            .dropped_duplicate
            .fetch_add(1, Ordering::Relaxed);
        return;
    }
    // Mark the non-spoofed form too, so our own capture of the
    // reinjected packet does not relay it back.
    let _ = shared.already_seen(reflector_dedup_key(
        shared.config.own_ipv4,
        packet.origin_port,
        packet.discovery_port,
        &packet.payload,
    ));
    let dst = SocketAddrV4::new(Ipv4Addr::LOCALHOST, packet.discovery_port);
    let src = SocketAddrV4::new(packet.origin_ipv4, packet.origin_port);
    if !send_spoofed(src, dst, &packet.payload) {
        // Fallback: send from our room address with the origin
        // port preserved. The game sees our address as source;
        // replies land on the catcher below and are relayed back.
        match udp_socket_reuse(SocketAddrV4::new(
            shared.config.reinject_bind,
            packet.origin_port,
        ))
        .or_else(|_| UdpSocket::bind((shared.config.reinject_bind, 0)))
        {
            Ok(socket) => {
                let _ = socket.set_broadcast(true);
                let _ = socket.send_to(&packet.payload, dst);
            }
            Err(e) => {
                shared.log(format!("reflector: reinject send failed: {e}"));
                return;
            }
        }
    }
    shared.stats.reinjected.fetch_add(1, Ordering::Relaxed);
    start_reply_catcher(shared, control, packet);
}

/// Catch unicast replies addressed to (our room address, origin
/// port) — the fallback path when the game replies to the
/// reinjector instead of routing straight to the origin peer —
/// and relay them back encapsulated.
fn start_reply_catcher(shared: &Arc<Shared>, control: &Arc<UdpSocket>, packet: &ReflectorPacket) {
    {
        let mut catchers = match shared.catchers.lock() {
            Ok(catchers) => catchers,
            Err(_) => return,
        };
        catchers.retain(|_, at| at.elapsed() < Duration::from_secs(15));
        if catchers.contains_key(&packet.origin_port) || catchers.len() >= MAX_REPLY_CATCHERS {
            // One thread per catcher: cap them like every other
            // reflector resource a peer can trigger.
            return;
        }
        catchers.insert(packet.origin_port, Instant::now());
    }
    let bind = SocketAddrV4::new(shared.config.reinject_bind, packet.origin_port);
    let socket = match udp_socket_reuse(bind) {
        Ok(socket) => socket,
        Err(_) => return, // game owns the port; direct route only
    };
    let shared = shared.clone();
    let control = control.clone();
    let origin = packet.origin_ipv4;
    let origin_port = packet.origin_port;
    let discovery_port = packet.discovery_port;
    std::thread::spawn(move || {
        let _ = socket.set_read_timeout(Some(Duration::from_millis(500)));
        let deadline = Instant::now() + Duration::from_secs(15);
        let mut buffer = vec![0u8; REFLECTOR_MAX_PAYLOAD];
        while Instant::now() < deadline && !shared.stop.load(Ordering::Relaxed) {
            match socket.recv_from(&mut buffer) {
                Ok((len, from)) => {
                    if !shared.rate_ok() {
                        shared.stats.dropped_rate.fetch_add(1, Ordering::Relaxed);
                        continue;
                    }
                    let from_port = from.port();
                    let reply = ReflectorPacket {
                        kind: ReflectorKind::Reply,
                        origin_ipv4: shared.config.own_ipv4,
                        origin_port: from_port,
                        discovery_port,
                        payload: buffer[..len].to_vec(),
                    };
                    if let Some(peer) = shared.peer_control(origin) {
                        send_packet(&shared, &control, peer, &reply);
                        shared.stats.replies.fetch_add(1, Ordering::Relaxed);
                    }
                }
                Err(e)
                    if e.kind() == std::io::ErrorKind::WouldBlock
                        || e.kind() == std::io::ErrorKind::TimedOut => {}
                Err(_) => break,
            }
        }
        if let Ok(mut catchers) = shared.catchers.lock() {
            catchers.remove(&origin_port);
        }
    });
}

/// Deliver a relayed reply to the local game socket that asked.
fn deliver_reply(shared: &Arc<Shared>, packet: &ReflectorPacket) {
    if !shared
        .config
        .discovery_ports
        .contains(&packet.discovery_port)
        || packet.origin_port == 0
    {
        return;
    }
    let target = shared.pending.lock().ok().and_then(|pending| {
        pending
            .iter()
            .find(|((port, _), (_, at))| {
                *port == packet.discovery_port && at.elapsed() < Duration::from_secs(30)
            })
            .map(|(_, (addr, _))| *addr)
    });
    let Some(target) = target else {
        return;
    };
    let src = SocketAddrV4::new(packet.origin_ipv4, packet.origin_port);
    if !send_spoofed(src, target, &packet.payload) {
        if let Ok(socket) = UdpSocket::bind((shared.config.reinject_bind, packet.origin_port))
            .or_else(|_| UdpSocket::bind((shared.config.reinject_bind, 0)))
        {
            let _ = socket.send_to(&packet.payload, target);
        }
    }
    shared.stats.replies.fetch_add(1, Ordering::Relaxed);
}

// ---------------------------------------------------------------------
// Raw sockets (AF_PACKET capture, IP_HDRINCL spoofed reinject).
// Both need CAP_NET_RAW; failure is reported, never fatal.
// ---------------------------------------------------------------------
