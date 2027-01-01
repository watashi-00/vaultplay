//! Split from the former single file; see the parent module.

use super::{
    relay_captured, udp_socket_reuse, Arc, Duration, Ipv4Addr, Ordering, RawFd, Shared,
    SocketAddrV4, UdpSocket, REFLECTOR_MAX_PAYLOAD,
};

pub(super) struct RawFdGuard(RawFd);
impl Drop for RawFdGuard {
    fn drop(&mut self) {
        unsafe { libc::close(self.0) };
    }
}

/// Send one UDP packet with an arbitrary source address.
/// Returns false when raw sockets are not permitted.
pub(super) fn send_spoofed(src: SocketAddrV4, dst: SocketAddrV4, payload: &[u8]) -> bool {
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

pub(super) fn ip_checksum(header: &[u8]) -> u16 {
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

pub(super) fn is_broadcast_or_multicast(ip: Ipv4Addr) -> bool {
    ip == Ipv4Addr::BROADCAST || ip.octets()[3] == 255 || ip.is_multicast()
}

pub(super) fn packet_capture_loop(shared: &Arc<Shared>, control: &Arc<UdpSocket>) {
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

pub(super) fn bind_capture_loop(shared: &Arc<Shared>, control: &Arc<UdpSocket>, port: u16) {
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
