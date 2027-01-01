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

use crate::{err, Result};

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

struct RawFdGuard(RawFd);
impl Drop for RawFdGuard {
    fn drop(&mut self) {
        unsafe { libc::close(self.0) };
    }
}

/// Send one UDP packet with an arbitrary source address.
/// Returns false when raw sockets are not permitted.
fn send_spoofed(src: SocketAddrV4, dst: SocketAddrV4, payload: &[u8]) -> bool {
    unsafe {
        let fd = libc::socket(libc::AF_INET, libc::SOCK_RAW, libc::IPPROTO_RAW);
        if fd < 0 {
            return false;
        }
        let _guard = RawFdGuard(fd);
        let one: libc::c_int = 1;
        if libc::setsockopt(
            fd,
            libc::IPPROTO_IP,
            libc::IP_HDRINCL,
            &one as *const libc::c_int as *const libc::c_void,
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        ) != 0
        {
            return false;
        }
        let total = 20 + 8 + payload.len();
        let mut packet = vec![0u8; total];
        packet[0] = 0x45; // IPv4, 20-byte header
        packet[2..4].copy_from_slice(&(total as u16).to_be_bytes());
        packet[6] = 0x40; // don't fragment
        packet[8] = 64; // TTL
        packet[9] = 17; // UDP
        packet[12..16].copy_from_slice(&src.ip().octets());
        packet[16..20].copy_from_slice(&dst.ip().octets());
        let checksum = ip_checksum(&packet[..20]);
        packet[10..12].copy_from_slice(&checksum.to_be_bytes());
        packet[20..22].copy_from_slice(&src.port().to_be_bytes());
        packet[22..24].copy_from_slice(&dst.port().to_be_bytes());
        packet[24..26].copy_from_slice(&((8 + payload.len()) as u16).to_be_bytes());
        // UDP checksum 0 = not computed (valid for IPv4).
        packet[28..].copy_from_slice(payload);
        let mut addr: libc::sockaddr_in = std::mem::zeroed();
        addr.sin_family = libc::AF_INET as libc::sa_family_t;
        addr.sin_port = dst.port().to_be();
        addr.sin_addr.s_addr = u32::from_ne_bytes(dst.ip().octets());
        libc::sendto(
            fd,
            packet.as_ptr() as *const libc::c_void,
            packet.len(),
            0,
            &addr as *const libc::sockaddr_in as *const libc::sockaddr,
            std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t,
        ) == packet.len() as isize
    }
}

fn ip_checksum(header: &[u8]) -> u16 {
    let mut sum: u32 = 0;
    let (pairs, _) = header.as_chunks::<2>();
    for pair in pairs {
        sum += u16::from_be_bytes(*pair) as u32;
    }
    while sum >> 16 != 0 {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}

/// Parsed UDP broadcast from a captured frame.
#[derive(Debug, PartialEq, Eq)]
pub struct CapturedBroadcast {
    pub src: SocketAddrV4,
    pub dst: Ipv4Addr,
    pub dst_port: u16,
    pub payload: Vec<u8>,
}

/// Parse an Ethernet (or TUN L3) frame down to a UDP packet.
/// Pure, so it is unit-tested with synthetic frames.
pub fn parse_udp_frame(frame: &[u8]) -> Option<CapturedBroadcast> {
    let ip = if frame.first().map(|b| b >> 4) == Some(4)
        && frame.len() >= 20
        && u16::from_be_bytes([frame[2], frame[3]]) as usize == frame.len()
    {
        frame // TUN / L3 device: no Ethernet header
    } else {
        if frame.len() < 14 {
            return None;
        }
        let mut offset = 12;
        let mut ethertype = u16::from_be_bytes([frame[offset], frame[offset + 1]]);
        if ethertype == 0x8100 {
            // 802.1Q VLAN tag
            if frame.len() < 18 {
                return None;
            }
            offset += 4;
            ethertype = u16::from_be_bytes([frame[offset], frame[offset + 1]]);
        }
        if ethertype != 0x0800 {
            return None;
        }
        &frame[offset + 2..]
    };
    if ip.len() < 20 || ip[0] >> 4 != 4 {
        return None;
    }
    let ihl = (ip[0] & 0x0f) as usize * 4;
    if ihl < 20 || ip.len() < ihl + 8 || ip[9] != 17 {
        return None;
    }
    // Fragmented discovery packets are not reassembled; games do
    // not fragment server-browser queries in practice.
    let frag = u16::from_be_bytes([ip[6], ip[7]]);
    if frag & 0x3fff != 0 {
        return None;
    }
    let total = u16::from_be_bytes([ip[2], ip[3]]) as usize;
    if total < ihl + 8 || total > ip.len() {
        return None;
    }
    let udp = &ip[ihl..total];
    let udp_len = u16::from_be_bytes([udp[4], udp[5]]) as usize;
    if udp_len < 8 || udp_len > udp.len() {
        return None;
    }
    Some(CapturedBroadcast {
        src: SocketAddrV4::new(
            Ipv4Addr::new(ip[12], ip[13], ip[14], ip[15]),
            u16::from_be_bytes([udp[0], udp[1]]),
        ),
        dst: Ipv4Addr::new(ip[16], ip[17], ip[18], ip[19]),
        dst_port: u16::from_be_bytes([udp[2], udp[3]]),
        payload: udp[8..udp_len].to_vec(),
    })
}

fn is_broadcast_or_multicast(ip: Ipv4Addr) -> bool {
    ip == Ipv4Addr::BROADCAST || ip.octets()[3] == 255 || ip.is_multicast()
}

fn packet_capture_loop(shared: &Arc<Shared>, control: &Arc<UdpSocket>) {
    let fd = unsafe {
        libc::socket(
            libc::AF_PACKET,
            libc::SOCK_RAW,
            (libc::ETH_P_ALL as u16).to_be() as libc::c_int,
        )
    };
    if fd < 0 {
        let error = std::io::Error::last_os_error();
        shared.log(format!(
            "reflector: broadcast capture unavailable ({error}); \
             grant CAP_NET_RAW to vaultplay-room-helper (Open to world \
             offers the one-time permission) — direct-IP join still works"
        ));
        return;
    }
    let _guard = RawFdGuard(fd);
    // 500ms receive timeout so stop is observed.
    unsafe {
        let timeout = libc::timeval {
            tv_sec: 0,
            tv_usec: 500_000,
        };
        libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_RCVTIMEO,
            &timeout as *const libc::timeval as *const libc::c_void,
            std::mem::size_of::<libc::timeval>() as libc::socklen_t,
        );
    }
    shared.log("reflector: AF_PACKET broadcast capture active".to_string());
    let mut buffer = vec![0u8; 65536];
    while !shared.stop.load(Ordering::Relaxed) {
        let received = unsafe {
            libc::recv(
                fd,
                buffer.as_mut_ptr() as *mut libc::c_void,
                buffer.len(),
                0,
            )
        };
        if received <= 0 {
            continue;
        }
        let Some(captured) = parse_udp_frame(&buffer[..received as usize]) else {
            continue;
        };
        if !shared.config.discovery_ports.contains(&captured.dst_port)
            || !is_broadcast_or_multicast(captured.dst)
        {
            continue;
        }
        relay_captured(
            shared,
            control,
            captured.src,
            captured.dst_port,
            &captured.payload,
        );
    }
}

fn bind_capture_loop(shared: &Arc<Shared>, control: &Arc<UdpSocket>, port: u16) {
    // Test/fallback capture. Retries because the game may hold the
    // port first; never fatal.
    let socket = loop {
        if shared.stop.load(Ordering::Relaxed) {
            return;
        }
        match udp_socket_reuse(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, port)) {
            Ok(socket) => break socket,
            Err(e) => {
                shared.log(format!(
                    "reflector: bind capture on {port} unavailable ({e}), retrying"
                ));
                std::thread::sleep(Duration::from_secs(2));
            }
        }
    };
    let _ = socket.set_read_timeout(Some(Duration::from_millis(500)));
    let mut buffer = vec![0u8; REFLECTOR_MAX_PAYLOAD];
    while !shared.stop.load(Ordering::Relaxed) {
        match socket.recv_from(&mut buffer) {
            Ok((len, from)) => {
                if let std::net::SocketAddr::V4(src) = from {
                    relay_captured(shared, control, src, port, &buffer[..len]);
                }
            }
            Err(e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut => {}
            Err(_) => std::thread::sleep(Duration::from_millis(200)),
        }
    }
}

/// Open a grant target without following symlinks and validate the
/// opened file itself (fstat), so the file that was checked is the
/// file that later receives the capability through the same fd.
/// There is no check-then-set window for a symlink swap.
fn open_grant_target(path: &std::path::Path, uid: u32) -> Result<std::fs::File> {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;
    if !path.is_absolute() {
        return err(format!("grant path must be absolute: {}", path.display()));
    }
    let c_path = std::ffi::CString::new(path.as_os_str().as_bytes())
        .map_err(|_| crate::ExecError::Message("path contains NUL".to_string()))?;
    let fd = unsafe {
        libc::open(
            c_path.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return err(format!(
            "cannot open grant target {}: {}",
            path.display(),
            std::io::Error::last_os_error()
        ));
    }
    let file = unsafe { std::fs::File::from_raw_fd(fd) };
    let meta = file
        .metadata()
        .map_err(|e| crate::ExecError::Message(format!("{}: {e}", path.display())))?;
    if !meta.is_file() {
        return err(format!(
            "grant target is not a regular file: {}",
            path.display()
        ));
    }
    // The invoking user's own provisioned binary, or a root-owned
    // package binary. A root-owned target must not be writable by
    // group/other, or the capability would be handed to whoever can
    // replace its contents.
    if meta.uid() == uid {
        // User-owned: the designed case for the provisioned
        // easytier-core.
    } else if meta.uid() == 0 {
        if meta.mode() & 0o022 != 0 {
            return err(format!(
                "grant target {} is root-owned but group/other-writable",
                path.display()
            ));
        }
    } else {
        return err(format!(
            "grant target {} is owned by uid {}, not the invoking user or root",
            path.display(),
            meta.uid()
        ));
    }
    if meta.mode() & 0o111 == 0 {
        return err(format!("grant target {} is not executable", path.display()));
    }
    Ok(file)
}

/// Is this helper binary safe to run as root through pkexec and to
/// carry a file capability? It must be root-owned, not
/// group/other-writable, and live in a root-owned directory that is
/// not group/other-writable, so an unprivileged process cannot
/// replace the binary (or swap it through its directory) between
/// the polkit prompt and execution. A helper in `~/.local/bin`
/// fails this on purpose: pkexec must never execute a
/// user-writable binary as root.
pub fn helper_is_privileged(path: &std::path::Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let Ok(canonical) = std::fs::canonicalize(path) else {
        return false;
    };
    let Ok(meta) = std::fs::metadata(&canonical) else {
        return false;
    };
    if !meta.is_file() || meta.uid() != 0 || meta.mode() & 0o022 != 0 {
        return false;
    }
    let Some(parent) = canonical.parent() else {
        return false;
    };
    match std::fs::metadata(parent) {
        Ok(dir) => dir.uid() == 0 && dir.mode() & 0o022 == 0,
        Err(_) => false,
    }
}

/// Grant-mode entry for the helper binary (run through pkexec as
/// root): set exactly one file capability on each of the two
/// binaries. This is the whole privilege surface of room mode:
/// easytier-core gets CAP_NET_ADMIN (create the TUN), the reflector
/// helper gets CAP_NET_RAW (capture broadcast, spoof reinject
/// source). The game and the VaultPlay UI never get capabilities.
///
/// Hardening, because this runs as root on paths named by an
/// unprivileged caller:
/// - The helper itself must be root-owned and not replaceable by
///   the invoking user (`helper_is_privileged` on `/proc/self/exe`);
///   pkexec executing a user-writable binary would be a root code
///   execution hole behind a plausible-looking prompt.
/// - The helper target must be this very executable (same device
///   and inode), and the EasyTier target must be named
///   `easytier-core`; no arbitrary paths.
/// - Both targets are opened with `O_NOFOLLOW` and validated with
///   `fstat` on the open fd before anything is granted, and the
///   capability is set with `fsetxattr` on that fd, so there is no
///   symlink-swap window between check and set and no partial
///   grant when validation fails. If the second set fails, the
///   first is rolled back.
pub fn grant_capabilities(easytier_core: &std::path::Path, helper: &std::path::Path) -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    use std::os::unix::io::AsRawFd;
    if unsafe { libc::geteuid() } != 0 {
        return err("grant must run as root through pkexec");
    }
    let uid: u32 = std::env::var("PKEXEC_UID")
        .ok()
        .and_then(|v| v.parse().ok())
        .filter(|uid| *uid != 0)
        .ok_or_else(|| crate::ExecError::Message("PKEXEC_UID missing".to_string()))?;
    let self_exe = std::fs::canonicalize("/proc/self/exe")
        .map_err(|e| crate::ExecError::Message(format!("cannot resolve own executable: {e}")))?;
    if !helper_is_privileged(&self_exe) {
        return err(format!(
            "refusing to run grant from {}: the privileged helper must be \
             root-owned and not user-writable (install it to /usr/bin or \
             /usr/local/libexec/vaultplay, or grant manually with setcap)",
            self_exe.display()
        ));
    }
    if easytier_core
        .file_name()
        .map(|n| n != "easytier-core")
        .unwrap_or(true)
    {
        return err(format!(
            "grant target {} is not named easytier-core",
            easytier_core.display()
        ));
    }
    // Validate everything before granting anything.
    let core_file = open_grant_target(easytier_core, uid)?;
    let helper_file = open_grant_target(helper, uid)?;
    let self_meta = std::fs::metadata(&self_exe)
        .map_err(|e| crate::ExecError::Message(format!("{}: {e}", self_exe.display())))?;
    let helper_meta = helper_file
        .metadata()
        .map_err(|e| crate::ExecError::Message(format!("{}: {e}", helper.display())))?;
    if helper_meta.dev() != self_meta.dev() || helper_meta.ino() != self_meta.ino() {
        return err(format!(
            "grant helper target {} is not this executable ({})",
            helper.display(),
            self_exe.display()
        ));
    }
    set_file_capability_fd(helper_file.as_raw_fd(), libc::CAP_NET_RAW).map_err(|e| {
        crate::ExecError::Message(format!(
            "cannot grant CAP_NET_RAW to {}: {e}",
            helper.display()
        ))
    })?;
    if let Err(e) = set_file_capability_fd(core_file.as_raw_fd(), libc::CAP_NET_ADMIN) {
        // Roll back so a failed grant never leaves half of it behind.
        remove_file_capability_fd(helper_file.as_raw_fd());
        return err(format!(
            "cannot grant CAP_NET_ADMIN to {}: {e}",
            easytier_core.display()
        ));
    }
    println!("granted CAP_NET_RAW to {}", helper.display());
    println!("granted CAP_NET_ADMIN to {}", easytier_core.display());
    Ok(())
}

/// security.capability xattr, VFS revision 2:
/// magic_etc (revision | effective bit), permitted[2], inheritable[2].
fn capability_xattr(cap: i32) -> [u8; 20] {
    let mut data = [0u8; 20];
    let magic: u32 = 0x0200_0000 | 1; // revision 2, effective
    data[0..4].copy_from_slice(&magic.to_ne_bytes());
    if (0..32).contains(&cap) {
        let permitted: u32 = 1u32 << cap;
        data[4..8].copy_from_slice(&permitted.to_ne_bytes());
    }
    data
}

fn set_file_capability_fd(fd: RawFd, cap: i32) -> std::io::Result<()> {
    let name = std::ffi::CString::new("security.capability").expect("static");
    let data = capability_xattr(cap);
    let rc = unsafe {
        libc::fsetxattr(
            fd,
            name.as_ptr(),
            data.as_ptr() as *const libc::c_void,
            data.len(),
            0,
        )
    };
    if rc != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

fn remove_file_capability_fd(fd: RawFd) {
    let name = std::ffi::CString::new("security.capability").expect("static");
    unsafe { libc::fremovexattr(fd, name.as_ptr()) };
}

/// Does this file carry the given file capability? Used for
/// status/doctor without spawning getcap.
pub fn has_file_capability(path: &std::path::Path, cap: i32) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(c_path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    let name = match std::ffi::CString::new("security.capability") {
        Ok(name) => name,
        Err(_) => return false,
    };
    let mut data = [0u8; 20];
    let len = unsafe {
        libc::getxattr(
            c_path.as_ptr(),
            name.as_ptr(),
            data.as_mut_ptr() as *mut libc::c_void,
            data.len(),
        )
    };
    if len < 8 || !(0..32).contains(&cap) {
        return false;
    }
    let permitted = u32::from_ne_bytes(data[4..8].try_into().expect("4 bytes"));
    permitted & (1u32 << cap) != 0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn udp_frame(src: Ipv4Addr, dst: Ipv4Addr, sport: u16, dport: u16, payload: &[u8]) -> Vec<u8> {
        let total = 20 + 8 + payload.len();
        let mut frame = vec![0u8; 14 + total];
        frame[12..14].copy_from_slice(&0x0800u16.to_be_bytes());
        let ip = &mut frame[14..];
        ip[0] = 0x45;
        ip[2..4].copy_from_slice(&(total as u16).to_be_bytes());
        ip[8] = 64;
        ip[9] = 17;
        ip[12..16].copy_from_slice(&src.octets());
        ip[16..20].copy_from_slice(&dst.octets());
        ip[20..22].copy_from_slice(&sport.to_be_bytes());
        ip[22..24].copy_from_slice(&dport.to_be_bytes());
        ip[24..26].copy_from_slice(&((8 + payload.len()) as u16).to_be_bytes());
        ip[28..].copy_from_slice(payload);
        frame
    }

    #[test]
    fn parses_ethernet_and_tun_frames() {
        let frame = udp_frame(
            Ipv4Addr::new(192, 168, 1, 5),
            Ipv4Addr::BROADCAST,
            51000,
            9999,
            b"query",
        );
        let parsed = parse_udp_frame(&frame).expect("ethernet");
        assert_eq!(parsed.dst_port, 9999);
        assert_eq!(parsed.payload, b"query");
        // TUN L3: strip the Ethernet header.
        let parsed = parse_udp_frame(&frame[14..]).expect("tun");
        assert_eq!(parsed.src.port(), 51000);
        assert!(parse_udp_frame(b"junk").is_none());
        assert!(parse_udp_frame(&frame[..20]).is_none());
    }

    #[test]
    fn grant_target_rejects_symlink_and_wrong_owner() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let dir = std::env::temp_dir().join(format!("vaultplay-grant-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("easytier-core");
        std::fs::write(&target, b"bin").unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755)).unwrap();
        let uid = std::fs::metadata(&target).unwrap().uid();
        assert!(open_grant_target(&target, uid).is_ok());
        // Wrong invoking uid and not root-owned: refused.
        if uid != 0 {
            assert!(open_grant_target(&target, uid + 4242).is_err());
        }
        // Symlink to a valid file: O_NOFOLLOW refuses it.
        let link = dir.join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(open_grant_target(&link, uid).is_err());
        // Relative path: refused.
        assert!(open_grant_target(std::path::Path::new("easytier-core"), uid).is_err());
        // Non-executable: refused.
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(open_grant_target(&target, uid).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn user_writable_helper_is_not_privileged() {
        // The test binary itself lives in a user-writable tree.
        let exe = std::env::current_exe().unwrap();
        assert!(!helper_is_privileged(&exe));
        assert!(!helper_is_privileged(std::path::Path::new(
            "/nonexistent/helper"
        )));
    }

    #[test]
    fn capability_xattr_layout() {
        let data = capability_xattr(libc::CAP_NET_ADMIN);
        let magic = u32::from_ne_bytes(data[0..4].try_into().unwrap());
        let permitted = u32::from_ne_bytes(data[4..8].try_into().unwrap());
        assert_eq!(magic, 0x0200_0001);
        assert_eq!(permitted, 1 << 12);
    }
    fn test_shared() -> Shared {
        Shared {
            config: ReflectorConfig {
                secret: "s".into(),
                own_ipv4: Ipv4Addr::new(10, 144, 144, 1),
                control_bind: Ipv4Addr::LOCALHOST,
                control_port: 41414,
                discovery_ports: vec![9999],
                initial_peers: Vec::new(),
                capture: CaptureMode::Off,
                reinject_bind: Ipv4Addr::LOCALHOST,
            },
            log: Arc::new(|_| {}),
            stats: Arc::new(ReflectorStats::default()),
            stop: AtomicBool::new(false),
            peers: Mutex::new(HashMap::new()),
            seen: Mutex::new(HashMap::new()),
            pending: Mutex::new(HashMap::new()),
            catchers: Mutex::new(HashMap::new()),
            rate: Mutex::new((Instant::now(), 0)),
        }
    }

    #[test]
    fn peer_learning_validates_subnet_and_control() {
        let shared = test_shared();
        let room = |n: u8| Ipv4Addr::new(10, 144, 144, n);
        // Valid: room origin, control on its room address or loopback.
        assert!(shared.learn_peer(room(2), SocketAddrV4::new(room(2), 41414)));
        assert!(shared.learn_peer(room(3), SocketAddrV4::new(Ipv4Addr::LOCALHOST, 40000)));
        // Foreign origin, own address, broadcast/network addresses.
        assert!(!shared.learn_peer(
            Ipv4Addr::new(8, 8, 8, 8),
            SocketAddrV4::new(Ipv4Addr::new(8, 8, 8, 8), 41414)
        ));
        assert!(!shared.learn_peer(room(1), SocketAddrV4::new(room(1), 41414)));
        assert!(!shared.learn_peer(room(255), SocketAddrV4::new(room(255), 41414)));
        assert!(!shared.learn_peer(room(0), SocketAddrV4::new(room(0), 41414)));
        // Control pointing at a third party (relay amplification).
        assert!(!shared.learn_peer(
            room(4),
            SocketAddrV4::new(Ipv4Addr::new(192, 168, 1, 50), 53)
        ));
        assert!(!shared.learn_peer(room(4), SocketAddrV4::new(room(5), 41414)));
        assert_eq!(shared.peer_addrs().len(), 2);
        assert!(shared.stats.dropped_subnet.load(Ordering::Relaxed) >= 5);
    }

    #[test]
    fn peers_expire_and_are_capped() {
        let shared = test_shared();
        let room = |n: u8| Ipv4Addr::new(10, 144, 144, n);
        let t0 = Instant::now();
        assert!(shared.learn_peer_at(room(2), SocketAddrV4::new(room(2), 41414), t0));
        assert_eq!(
            shared
                .peer_addrs_at(t0 + PEER_TTL - Duration::from_secs(1))
                .len(),
            1
        );
        assert_eq!(
            shared
                .peer_addrs_at(t0 + PEER_TTL + Duration::from_secs(1))
                .len(),
            0
        );
        // Refresh extends life.
        assert!(shared.learn_peer_at(room(2), SocketAddrV4::new(room(2), 41414), t0 + PEER_TTL));
        assert_eq!(
            shared
                .peer_addrs_at(t0 + PEER_TTL + Duration::from_secs(5))
                .len(),
            1
        );
        // Cap: fill to MAX, one more new peer refused, refresh ok.
        let shared = test_shared();
        for n in 2..(2 + MAX_REFLECTOR_PEERS as u8) {
            assert!(
                shared.learn_peer_at(room(n), SocketAddrV4::new(room(n), 41414), t0),
                "{n}"
            );
        }
        let extra = room(2 + MAX_REFLECTOR_PEERS as u8);
        assert!(!shared.learn_peer_at(extra, SocketAddrV4::new(extra, 41414), t0));
        assert!(shared.learn_peer_at(room(2), SocketAddrV4::new(room(2), 41414), t0));
        assert_eq!(shared.peer_addrs_at(t0).len(), MAX_REFLECTOR_PEERS);
    }

    #[test]
    fn discovery_ports_sanitized_and_rate_limited() {
        let mut ports: Vec<u16> = (0..100u16).map(|i| 10000 + i).collect();
        ports.push(10000);
        ports.push(0);
        ports.push(41414);
        let clean = sanitize_discovery_ports(&ports, 41414);
        assert_eq!(clean.len(), MAX_DISCOVERY_PORTS);
        assert!(!clean.contains(&0) && !clean.contains(&41414));
        let shared = test_shared();
        let t0 = Instant::now();
        for _ in 0..RATE_LIMIT_PER_SEC {
            assert!(shared.rate_ok_at(t0));
        }
        assert!(!shared.rate_ok_at(t0));
        assert!(shared.rate_ok_at(t0 + Duration::from_secs(1)));
    }
}
