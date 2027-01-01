use super::*;

#[test]
fn unpinned_override_is_rejected_without_executing_it() {
    // A directory whose easytier-core is not the pinned build
    // must be rejected by hash, and the binary must never be
    // executed for a version probe (it would leave a marker).
    let dir = std::env::temp_dir().join(format!(
        "vaultplay-unpinned-{}-{}",
        std::process::id(),
        new_session_id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let marker = dir.join("executed");
    for name in ["easytier-core", "easytier-cli"] {
        let script = format!(
            "#!/bin/sh\ntouch {}\necho easytier-core 2.6.4\n",
            marker.display()
        );
        std::fs::write(dir.join(name), script).unwrap();
        set_mode(&dir.join(name), 0o755).unwrap();
    }
    assert!(binaries_in(&dir, "env").is_none());
    assert!(!marker.exists(), "unpinned binary was executed");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn guest_slot_in_range() {
    for _ in 0..100 {
        let slot = random_guest_slot();
        assert!((ROOM_GUEST_MIN..=ROOM_GUEST_MAX).contains(&slot));
    }
}
fn snap(pid: i32, uid: Option<u32>, session: Option<&str>, owner: Option<i32>) -> ProcSnapshot {
    ProcSnapshot {
        pid,
        start_time: Some(12345),
        exe: PathBuf::from("/opt/easytier-core"),
        cmdline: vec![
            "/opt/easytier-core".into(),
            "--dev-name".into(),
            ROOM_DEV_NAME.into(),
        ],
        uid,
        session: session.map(str::to_string),
        owner_pid: owner,
        owner_start: owner.map(|_| 999),
    }
}

#[test]
fn preflight_classification_never_touches_foreign_or_unknown() {
    let alive = |_: i32, _: Option<u64>| true;
    let dead = |_: i32, _: Option<u64>| false;
    // Marked, owner dead: stale.
    assert_eq!(
        classify_sidecar(
            &snap(4242, Some(1000), Some("s1"), Some(111)),
            222,
            1000,
            dead
        ),
        SidecarDecision::Stale
    );
    // Marked, owner alive: another active session.
    assert_eq!(
        classify_sidecar(
            &snap(4242, Some(1000), Some("s1"), Some(111)),
            222,
            1000,
            alive
        ),
        SidecarDecision::ForeignActive
    );
    // Owner is this process: an active room here.
    assert_eq!(
        classify_sidecar(
            &snap(4242, Some(1000), Some("s1"), Some(222)),
            222,
            1000,
            dead
        ),
        SidecarDecision::ForeignActive
    );
    // Another user, even with markers and a dead owner.
    assert_eq!(
        classify_sidecar(
            &snap(4242, Some(1001), Some("s1"), Some(111)),
            222,
            1000,
            dead
        ),
        SidecarDecision::ForeignActive
    );
    // Legacy/unmarked: unknown, untouched.
    assert_eq!(
        classify_sidecar(&snap(4242, Some(1000), None, None), 222, 1000, dead),
        SidecarDecision::Unknown
    );
    assert_eq!(
        classify_sidecar(&snap(4242, None, Some("s1"), Some(111)), 222, 1000, dead),
        SidecarDecision::ForeignActive
    );
}

#[test]
fn pid_identity_revalidation_catches_reuse() {
    let captured = snap(4242, Some(1000), Some("s1"), Some(111));
    assert!(identity_matches(&captured, Some(&captured.clone())));
    let mut reused = captured.clone();
    reused.start_time = Some(54321);
    assert!(!identity_matches(&captured, Some(&reused)));
    let mut execed = captured.clone();
    execed.exe = PathBuf::from("/usr/bin/sleep");
    assert!(!identity_matches(&captured, Some(&execed)));
    let mut other_session = captured.clone();
    other_session.session = Some("s2".into());
    assert!(!identity_matches(&captured, Some(&other_session)));
    assert!(!identity_matches(&captured, None));
}

#[test]
fn cancelled_startup_spawns_nothing() {
    let base = std::env::temp_dir().join(format!("vaultplay-room-cancel-{}", std::process::id()));
    let invite = RoomInvite::mint("Game", &[3u8; 16]);
    let config = RoomConfig::new(base, invite, RoomRole::Host);
    config.cancel.cancel();
    let mut progress = |_: &str| {};
    let error = match start_room(config, &mut progress) {
        Ok(_) => panic!("cancelled startup must fail"),
        Err(e) => e.to_string(),
    };
    assert!(error.contains("cancelled"), "{error}");
}

#[test]
fn preflight_leaves_foreign_session_and_closes_stale() {
    // Fake easytier-core: a python copy that sleeps, invoked
    // with the managed cmdline shape and owner markers.
    let python = std::env::var("PATH")
        .unwrap_or_default()
        .split(':')
        .map(|dir| Path::new(dir).join("python3"))
        .find(|candidate| executable(candidate));
    let Some(python) = python else {
        eprintln!("skip: python3 not found");
        return;
    };
    let dir = std::env::temp_dir().join(format!(
        "vaultplay-preflight-{}-{}",
        std::process::id(),
        new_session_id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let core = dir.join("easytier-core");
    std::fs::copy(&python, &core).unwrap();
    // Spawning a just-copied binary can race another test
    // thread's fork inheriting the copy's write fd (ETXTBSY);
    // retry briefly instead of flaking the suite.
    fn spawn_retry(command: &mut Command) -> std::process::Child {
        for _ in 0..50 {
            match command.spawn() {
                Ok(child) => return child,
                Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(e) => panic!("spawn fake easytier-core: {e}"),
            }
        }
        panic!("spawn fake easytier-core: still busy");
    }
    let spawn_fake = |owner_pid: i32, owner_start: u64| {
        spawn_retry(
            Command::new(&core)
                .args([
                    "-c",
                    "import time; time.sleep(30)",
                    "--dev-name",
                    ROOM_DEV_NAME,
                ])
                .env(SESSION_ENV, new_session_id())
                .env(OWNER_PID_ENV, owner_pid.to_string())
                .env(OWNER_START_ENV, owner_start.to_string())
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null()),
        )
    };
    // Foreign active: owner is this (alive) test process.
    let self_pid = std::process::id() as i32;
    let mut foreign = spawn_fake(self_pid, proc_start_time(self_pid).unwrap_or(0));
    // Stale: owner already exited.
    let mut short = spawn_retry(
        Command::new(&core)
            .args(["-c", "pass"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null()),
    );
    let dead_pid = short.id() as i32;
    let dead_start = proc_start_time(dead_pid).unwrap_or(0);
    short.wait().unwrap();
    let mut stale = spawn_fake(dead_pid, dead_start);
    // Wait until both fakes have exec'd and are visible as
    // managed sidecars; a fixed sleep flakes under load.
    let core_canon = std::fs::canonicalize(&core).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let visible = [&foreign, &stale].iter().all(|child| {
            read_snapshot(child.id() as i32)
                .map(|snap| is_managed_sidecar(&snap, &core_canon, None))
                .unwrap_or(false)
        });
        if visible || Instant::now() > deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let cancel = RoomCancelToken::new();
    let mut progress = |_: &str| {};
    preflight_stale_sidecars(&core, None, &cancel, &mut progress);
    assert!(
        foreign.try_wait().unwrap().is_none(),
        "foreign active sidecar must be untouched"
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    while stale.try_wait().unwrap().is_none() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(
        stale.try_wait().unwrap().is_some(),
        "stale sidecar must be closed"
    );
    let _ = foreign.kill();
    let _ = foreign.wait();
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(test)]
mod log_seq_tests {
    use super::*;

    #[test]
    fn room_log_new_lines_flow_past_cap() {
        let inner = Arc::new(Mutex::new(SessionInner {
            state: RoomState::Starting,
            peers: Vec::new(),
            reflector_stats: String::new(),
            logs: VecDeque::new(),
            next_log_seq: 0,
        }));
        for i in 0..(LOG_CAP + 50) {
            push_log(&inner, "secret", format!("line {i}"));
        }
        let tail: Vec<(u64, String)> = inner.lock().unwrap().logs.iter().cloned().collect();
        assert_eq!(tail.len(), LOG_CAP);
        // Consumer that already saw up to seq LOG_CAP+40 still gets
        // the newest lines even though the tail length never grows.
        let new = room_log_new_lines(&tail, Some((LOG_CAP + 40) as u64));
        assert_eq!(new.len(), 9);
        assert_eq!(new.last().unwrap(), &format!("line {}", LOG_CAP + 49));
        assert_eq!(room_log_new_lines(&tail, None).len(), LOG_CAP);
    }
}
