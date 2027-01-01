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
