//! Two reflectors on loopback (bind capture, legitimate fixture
//! sockets): a broadcast discovery query on one side must be
//! reinjected on the other with the origin port preserved, and a
//! reply must find its way back. Skips with a named reason when
//! the host forbids UDP broadcast.

use std::net::{Ipv4Addr, SocketAddrV4, UdpSocket};
use std::sync::Arc;
use std::time::Duration;

use vaultplay_core::{room_ip, REFLECTOR_PORT};
use vaultplay_exec::reflector::{start_reflector, udp_socket_reuse, CaptureMode, ReflectorConfig};

fn free_udp_port() -> u16 {
    UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))
        .and_then(|socket| socket.local_addr())
        .map(|addr| addr.port())
        .unwrap_or(REFLECTOR_PORT)
}

fn logger() -> Arc<dyn Fn(String) + Send + Sync> {
    Arc::new(|line: String| eprintln!("{line}"))
}

#[test]
fn broadcast_query_is_relayed_and_reply_returns() {
    let discovery_port = free_udp_port();
    let mut host_control = free_udp_port();
    while host_control == discovery_port {
        host_control = free_udp_port();
    }
    let mut guest_control = free_udp_port();
    while guest_control == discovery_port || guest_control == host_control {
        guest_control = free_udp_port();
    }

    let secret = "test-room-secret".to_string();
    // Guest reflector first: bind-captures the discovery port.
    let guest = start_reflector(
        ReflectorConfig {
            secret: secret.clone(),
            own_ipv4: room_ip(7),
            control_bind: Ipv4Addr::LOCALHOST,
            control_port: guest_control,
            discovery_ports: vec![discovery_port],
            initial_peers: vec![(
                room_ip(1),
                SocketAddrV4::new(Ipv4Addr::LOCALHOST, host_control),
            )],
            capture: CaptureMode::Bind,
            reinject_bind: Ipv4Addr::LOCALHOST,
        },
        logger(),
    )
    .expect("guest reflector");
    std::thread::sleep(Duration::from_millis(500));

    // Fixture game server on the host side: loopback only, so the
    // client's LAN broadcast cannot reach it directly; only the
    // host reflector's reinjection can.
    let server = match udp_socket_reuse(SocketAddrV4::new(Ipv4Addr::LOCALHOST, discovery_port)) {
        Ok(socket) => socket,
        Err(e) => {
            eprintln!("skip: cannot bind fixture server: {e}");
            guest.stop();
            return;
        }
    };
    server
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("timeout");
    let server_thread = std::thread::spawn(move || {
        let mut buffer = [0u8; 2048];
        let (len, from) = server.recv_from(&mut buffer).expect("server query");
        assert_eq!(&buffer[..len], b"find-servers");
        server.send_to(b"server-here", from).expect("server reply");
        from
    });

    // Host reflector: reinjects guest queries to the fixture
    // server. Capture off (the server owns the port here).
    let host = start_reflector(
        ReflectorConfig {
            secret,
            own_ipv4: room_ip(1),
            control_bind: Ipv4Addr::LOCALHOST,
            control_port: host_control,
            discovery_ports: vec![discovery_port],
            initial_peers: vec![(
                room_ip(7),
                SocketAddrV4::new(Ipv4Addr::LOCALHOST, guest_control),
            )],
            capture: CaptureMode::Off,
            reinject_bind: Ipv4Addr::LOCALHOST,
        },
        logger(),
    )
    .expect("host reflector");
    std::thread::sleep(Duration::from_millis(700));

    // Fixture game client on the guest side: broadcast query.
    let lan_ip = {
        let probe = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).expect("probe bind");
        if probe.connect((Ipv4Addr::new(8, 8, 8, 8), 53)).is_err() {
            eprintln!("skip: no LAN address to bind the fixture client");
            host.stop();
            guest.stop();
            return;
        }
        match probe.local_addr() {
            Ok(std::net::SocketAddr::V4(addr)) => *addr.ip(),
            _ => Ipv4Addr::UNSPECIFIED,
        }
    };
    let client = UdpSocket::bind((lan_ip, 0)).expect("client bind");
    client.set_broadcast(true).expect("broadcast");
    client
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("timeout");
    if let Err(e) = client.send_to(b"find-servers", (Ipv4Addr::BROADCAST, discovery_port)) {
        eprintln!("skip: UDP broadcast not permitted on this host: {e}");
        host.stop();
        guest.stop();
        return;
    }

    // The client must get the server's reply back (directly or
    // relayed); the server must have seen the query.
    let mut buffer = [0u8; 2048];
    let reply = client.recv_from(&mut buffer);
    let server_saw = server_thread.join().expect("server thread");
    assert_eq!(server_saw.port(), client.local_addr().unwrap().port());
    let (len, _) = reply.expect("client reply");
    assert_eq!(&buffer[..len], b"server-here");

    let guest_stats = guest.stats();
    let host_stats = host.stats();
    assert!(
        guest_stats
            .captured
            .load(std::sync::atomic::Ordering::Relaxed)
            >= 1,
        "guest reflector captured nothing: {}",
        guest_stats.summary()
    );
    assert!(
        host_stats
            .reinjected
            .load(std::sync::atomic::Ordering::Relaxed)
            >= 1,
        "host reflector reinjected nothing: {}",
        host_stats.summary()
    );
    host.stop();
    guest.stop();
}

#[test]
fn wrong_secret_packets_are_dropped() {
    let control = free_udp_port();
    let reflector = start_reflector(
        ReflectorConfig {
            secret: "right-secret".to_string(),
            own_ipv4: room_ip(1),
            control_bind: Ipv4Addr::LOCALHOST,
            control_port: control,
            discovery_ports: vec![9999],
            initial_peers: Vec::new(),
            capture: CaptureMode::Off,
            reinject_bind: Ipv4Addr::LOCALHOST,
        },
        logger(),
    )
    .expect("reflector");
    let attacker = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).expect("attacker bind");
    let forged = vaultplay_core::encode_reflector_packet(
        "wrong-secret",
        &vaultplay_core::ReflectorPacket {
            kind: vaultplay_core::ReflectorKind::Broadcast,
            origin_ipv4: room_ip(9),
            origin_port: 51000,
            discovery_port: 9999,
            payload: b"forged".to_vec(),
        },
    )
    .expect("encode");
    attacker
        .send_to(&forged, (Ipv4Addr::LOCALHOST, control))
        .expect("send forged");
    std::thread::sleep(Duration::from_millis(500));
    let stats = reflector.stats();
    assert_eq!(
        stats
            .dropped_auth
            .load(std::sync::atomic::Ordering::Relaxed),
        1
    );
    assert_eq!(
        stats.reinjected.load(std::sync::atomic::Ordering::Relaxed),
        0
    );
    reflector.stop();
}
