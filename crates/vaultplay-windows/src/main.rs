//! VaultPlay Windows room companion (portable, no installer).
//!
//! Paste a `vaultplay://room/...` invite, join the EasyTier room
//! through the bundled sidecar, launch an already-installed game.
//! This is room mode only: the game runs with the normal Windows
//! account. VaultPlay isolation (bubblewrap/cgroups) is Linux-only;
//! see docs/windows.md. The invite parser mirrors
//! crates/vaultplay-core/src/room.rs (core links Linux-only deps).

use std::env;
use std::fs;
use std::io::{self, BufRead, Read, Write};
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const VERSION: &str = env!("CARGO_PKG_VERSION");
const RELAYS: [&str; 6] = [
    // Project relay fallback (Oracle, sa-saopaulo-1), vaultplay-*
    // rooms only. Keep in sync with vaultplay-core DEFAULT_RELAYS.
    "tcp://147.15.1.242:11010",
    "udp://147.15.1.242:11010",
    "tcp://easytier.weiai.org.cn:11010",
    "udp://easytier.weiai.org.cn:11010",
    "tcp://225284.xyz:11010",
    "udp://us01.225284.xyz:11010",
];
const DEFAULT_PORTS: [u16; 5] = [9999, 27015, 27016, 7777, 28960];
const RPC_PORTAL: &str = "127.0.0.1:15888";

#[derive(Clone, Debug, PartialEq, Eq)]
struct Invite {
    name: String,
    secret: String,
    host: Ipv4Addr,
    ports: Vec<u16>,
}

fn parse_invite(code: &str) -> Result<Invite, String> {
    let rest = code
        .trim()
        .strip_prefix("vaultplay://room/")
        .ok_or("invite code must start with vaultplay://room/")?;
    let (path, query) = match rest.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (rest, None),
    };
    let (name, secret) = path
        .split_once('/')
        .ok_or("invite code is missing its secret")?;
    let valid = |s: &str| {
        !s.is_empty()
            && s.len() <= 64
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    };
    if !valid(name) || !valid(secret) {
        return Err("invite code contains invalid characters".into());
    }
    let mut invite = Invite {
        name: name.into(),
        secret: secret.into(),
        host: Ipv4Addr::new(10, 144, 144, 1),
        ports: DEFAULT_PORTS.to_vec(),
    };
    if let Some(query) = query {
        for pair in query.split('&') {
            let (key, value) = pair
                .split_once('=')
                .ok_or("invite code has a malformed parameter")?;
            match key {
                "host" => {
                    let ip: Ipv4Addr = value.parse().map_err(|_| "invite host is invalid")?;
                    let o = ip.octets();
                    if o[..3] != [10, 144, 144] || o[3] == 0 || o[3] == 255 {
                        return Err("invite host is outside the room subnet".into());
                    }
                    invite.host = ip;
                }
                "ports" => {
                    let mut ports = Vec::new();
                    for part in value.split(',') {
                        let part = part.trim();
                        if part.is_empty() {
                            continue;
                        }
                        let port: u16 =
                            part.parse().map_err(|_| format!("invalid port {part:?}"))?;
                        if port == 0 || port == 41414 {
                            return Err(format!("port {port} is not allowed"));
                        }
                        if !ports.contains(&port) {
                            ports.push(port);
                        }
                    }
                    if ports.is_empty() || ports.len() > 16 {
                        return Err("invite must carry 1 to 16 discovery ports".into());
                    }
                    invite.ports = ports;
                }
                _ => return Err("invite code has an unknown parameter".into()),
            }
        }
    }
    Ok(invite)
}

fn guest_ip() -> Ipv4Addr {
    // Random slot .2-.250, same scheme as the Linux guest; rejoining
    // re-rolls on the rare collision.
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let slot = 2 + ((nanos ^ (std::process::id() as u64).wrapping_mul(2654435761)) % 249) as u8;
    Ipv4Addr::new(10, 144, 144, slot)
}

fn easytier_args(invite: &Invite, hostname: &str, ip: Ipv4Addr) -> Vec<String> {
    let mut args = vec![
        "--network-name".into(),
        invite.name.clone(),
        "--hostname".into(),
        hostname.into(),
        "--ipv4".into(),
        format!("{ip}/24"),
        "--dev-name".into(),
        "vaultplay0".into(),
        "--rpc-portal".into(),
        RPC_PORTAL.into(),
        "--rpc-portal-whitelist".into(),
        "127.0.0.1/32".into(),
        "--relay-network-whitelist".into(),
        String::new(),
        "--latency-first".into(),
        "true".into(),
        "--console-log-level".into(),
        "warn".into(),
        "--peers".into(),
    ];
    args.extend(RELAYS.iter().map(|s| s.to_string()));
    args
}

fn redact(line: &str, secret: &str) -> String {
    if secret.is_empty() {
        line.to_string()
    } else {
        line.replace(secret, "<room-secret>")
    }
}

fn exe_dir() -> PathBuf {
    env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."))
}

fn easytier_dir() -> PathBuf {
    let bundled = exe_dir().join("easytier");
    if bundled.join("easytier-core.exe").exists() {
        bundled
    } else {
        exe_dir()
    }
}

fn prompt(label: &str) -> String {
    print!("{label}");
    let _ = io::stdout().flush();
    let mut line = String::new();
    let _ = io::stdin().lock().read_line(&mut line);
    line.trim().trim_matches('"').to_string()
}

fn state_file() -> Option<PathBuf> {
    env::var_os("LOCALAPPDATA").map(|d| PathBuf::from(d).join("VaultPlay").join("last-game.txt"))
}

fn powershell(script: &str, stdin_data: Option<&str>) -> io::Result<std::process::Output> {
    let mut child = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            script,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    if let Some(data) = stdin_data {
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(data.as_bytes());
        }
    }
    child.wait_with_output()
}

fn clipboard_text() -> Option<String> {
    let out = powershell("Get-Clipboard -Raw", None).ok()?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if text.starts_with("vaultplay://room/") {
        Some(text)
    } else {
        None
    }
}

fn browse_game() -> Option<String> {
    let script = "Add-Type -AssemblyName System.Windows.Forms; \
        $d = New-Object System.Windows.Forms.OpenFileDialog; \
        $d.Filter = 'Game executable (*.exe)|*.exe|All files (*.*)|*.*'; \
        $d.Title = 'Choose the game executable'; \
        if ($d.ShowDialog() -eq 'OK') { $d.FileName }";
    let out = powershell(script, None).ok()?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if text.is_empty() {
        None
    } else {
        Some(text)
    }
}

fn ps_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

// ---------------------------------------------------------------------
// Elevated helper: same exe with --helper. It supervises
// easytier-core (needs admin for the Wintun adapter and the UDP
// broadcast relay), manages scoped firewall rules, writes status to
// a file the UI polls, and tears everything down on stop-file,
// parent exit, or sidecar exit. The secret arrives via the
// environment (ET_NETWORK_SECRET), never argv or a file.
// ---------------------------------------------------------------------

struct HelperConfig {
    name: String,
    ip: String,
    hostname: String,
    game: String,
    status: PathBuf,
    stop: PathBuf,
    parent_pid: u32,
}

fn parse_helper(args: &[String]) -> Option<HelperConfig> {
    let get = |key: &str| {
        args.iter()
            .position(|a| a == key)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    Some(HelperConfig {
        name: get("--name")?,
        ip: get("--ip")?,
        hostname: get("--hostname")?,
        game: get("--game")?,
        status: PathBuf::from(get("--status")?),
        stop: PathBuf::from(get("--stop")?),
        parent_pid: get("--parent")?.parse().ok()?,
    })
}

fn write_status(path: &Path, lines: &[String]) {
    let tmp = path.with_extension("tmp");
    if fs::write(&tmp, lines.join("\n")).is_ok() {
        let _ = fs::rename(&tmp, path);
    }
}

fn netsh(args: &[&str]) -> bool {
    Command::new("netsh.exe")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn firewall(game: &str, easytier_core: &Path, add: bool) {
    for name in ["VaultPlayRoomSidecar", "VaultPlayRoomGame"] {
        netsh(&[
            "advfirewall",
            "firewall",
            "delete",
            "rule",
            &format!("name={name}"),
        ]);
    }
    if !add {
        return;
    }
    netsh(&[
        "advfirewall",
        "firewall",
        "add",
        "rule",
        "name=VaultPlayRoomSidecar",
        "dir=in",
        "action=allow",
        &format!("program={}", easytier_core.display()),
        "protocol=any",
        "profile=any",
    ]);
    if !game.is_empty() {
        netsh(&[
            "advfirewall",
            "firewall",
            "add",
            "rule",
            "name=VaultPlayRoomGame",
            "dir=in",
            "action=allow",
            &format!("program={game}"),
            "protocol=any",
            "remoteip=10.144.144.0/24",
            "profile=any",
        ]);
    }
}

fn parent_alive(pid: u32) -> bool {
    let out = Command::new("tasklist.exe")
        .args(["/FI", &format!("PID eq {pid}"), "/NH"])
        .stdin(Stdio::null())
        .output();
    match out {
        Ok(out) => String::from_utf8_lossy(&out.stdout).contains(&pid.to_string()),
        Err(_) => true,
    }
}

fn run_helper(cfg: HelperConfig) -> i32 {
    let secret = env::var("ET_NETWORK_SECRET").unwrap_or_default();
    let mut log: Vec<String> = Vec::new();
    let push = |log: &mut Vec<String>, line: String| {
        log.push(redact(&line, &secret));
        if log.len() > 200 {
            log.drain(..log.len() - 200);
        }
        write_status(&cfg.status, log);
    };
    if secret.is_empty() {
        push(&mut log, "error: room secret missing in environment".into());
        return 1;
    }
    let dir = easytier_dir();
    let core = dir.join("easytier-core.exe");
    let cli = dir.join("easytier-cli.exe");
    if !core.exists() {
        push(
            &mut log,
            format!("error: easytier-core.exe not found in {}", dir.display()),
        );
        return 1;
    }
    let invite = Invite {
        name: cfg.name.clone(),
        secret: secret.clone(),
        host: Ipv4Addr::new(10, 144, 144, 1),
        ports: DEFAULT_PORTS.to_vec(),
    };
    let ip: Ipv4Addr = cfg.ip.parse().unwrap_or(Ipv4Addr::new(10, 144, 144, 2));
    firewall(&cfg.game, &core, true);
    push(&mut log, "firewall: scoped room rules added".into());
    let mut child: Child = match Command::new(&core)
        .args(easytier_args(&invite, &cfg.hostname, ip))
        .env("ET_NETWORK_SECRET", &secret)
        .env("ET_ENABLE_UDP_BROADCAST_RELAY", "true")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            push(&mut log, format!("error: cannot start easytier-core: {e}"));
            firewall("", &core, false);
            return 1;
        }
    };
    // Drain sidecar output into the status log (redacted).
    for stream in [
        child
            .stdout
            .take()
            .map(|s| Box::new(s) as Box<dyn Read + Send>),
        child
            .stderr
            .take()
            .map(|s| Box::new(s) as Box<dyn Read + Send>),
    ]
    .into_iter()
    .flatten()
    {
        let status = cfg.status.clone();
        let secret = secret.clone();
        thread::spawn(move || {
            let mut reader = io::BufReader::new(stream);
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        let mut lines: Vec<String> = fs::read_to_string(&status)
                            .map(|s| s.lines().map(|l| l.to_string()).collect())
                            .unwrap_or_default();
                        lines.push(redact(line.trim_end(), &secret));
                        if lines.len() > 200 {
                            lines.drain(..lines.len() - 200);
                        }
                        write_status(&status, &lines);
                    }
                }
            }
        });
    }
    push(
        &mut log,
        format!("room: joining as {ip} (host 10.144.144.1)"),
    );
    let mut last_peer_poll = Instant::now() - Duration::from_secs(10);
    let mut parent_check = Instant::now();
    let exit_code;
    loop {
        if cfg.stop.exists() {
            push(&mut log, "room: stop requested".into());
            exit_code = 0;
            break;
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                push(
                    &mut log,
                    format!("error: easytier-core exited with {status}"),
                );
                exit_code = 1;
                break;
            }
            Ok(None) => {}
            Err(e) => {
                push(&mut log, format!("error: sidecar wait failed: {e}"));
                exit_code = 1;
                break;
            }
        }
        if parent_check.elapsed() > Duration::from_secs(5) {
            parent_check = Instant::now();
            if !parent_alive(cfg.parent_pid) {
                push(&mut log, "room: companion closed, leaving".into());
                exit_code = 0;
                break;
            }
        }
        if last_peer_poll.elapsed() > Duration::from_secs(2) && cli.exists() {
            last_peer_poll = Instant::now();
            if let Ok(out) = Command::new(&cli)
                .args(["-p", RPC_PORTAL, "-o", "json", "peer", "list"])
                .stdin(Stdio::null())
                .output()
            {
                let text = String::from_utf8_lossy(&out.stdout);
                // More than the local row means a peer (the host) is in.
                let host_seen = text.matches("\"ipv4\"").count() > 1;
                let summary = if host_seen {
                    "peers: host visible in room".to_string()
                } else {
                    "peers: waiting for host".to_string()
                };
                if log.last().map(|l| l.as_str()) != Some(summary.as_str()) {
                    // Re-read: drain threads may have appended lines.
                    if let Ok(current) = fs::read_to_string(&cfg.status) {
                        log = current.lines().map(|l| l.to_string()).collect();
                    }
                    push(&mut log, summary);
                }
            }
        }
        thread::sleep(Duration::from_millis(300));
    }
    let _ = child.kill();
    let _ = child.wait();
    firewall("", &core, false);
    if let Ok(current) = fs::read_to_string(&cfg.status) {
        log = current.lines().map(|l| l.to_string()).collect();
    }
    push(&mut log, "room: left, firewall rules removed".into());
    exit_code
}

// ---------------------------------------------------------------------
// Companion UI (console): invite, game, join, launch, stop.
// ---------------------------------------------------------------------

fn run_companion(invite_arg: Option<String>) -> i32 {
    println!("VaultPlay for Windows {VERSION} - room companion");
    println!("Room mode only: the game runs with your normal Windows account");
    println!("and can access your files. VaultPlay isolation is Linux-only.");
    println!("Anyone with the invite is on a virtual LAN with this PC while");
    println!("the room is up. Close the room when you finish playing.\n");

    let code = match invite_arg {
        Some(c) => c,
        None => {
            let typed = prompt("Paste the invite code (Enter = use clipboard): ");
            if typed.is_empty() {
                match clipboard_text() {
                    Some(c) => {
                        println!("Invite read from clipboard.");
                        c
                    }
                    None => {
                        eprintln!("No invite typed and none found in the clipboard.");
                        return 1;
                    }
                }
            } else {
                typed
            }
        }
    };
    let invite = match parse_invite(&code) {
        Ok(i) => i,
        Err(e) => {
            eprintln!("Invalid invite: {e}");
            return 1;
        }
    };

    let remembered = state_file()
        .and_then(|f| fs::read_to_string(f).ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && Path::new(s).exists());
    let game = loop {
        let label = match &remembered {
            Some(g) => format!("Game executable [Enter = {g}, 'browse' = picker]: "),
            None => "Game executable path ('browse' = picker, Enter = join only): ".into(),
        };
        let typed = prompt(&label);
        if typed.is_empty() {
            break remembered.clone().unwrap_or_default();
        }
        if typed.eq_ignore_ascii_case("browse") {
            match browse_game() {
                Some(g) => break g,
                None => println!("No file chosen."),
            }
            continue;
        }
        if Path::new(&typed).exists() {
            break typed;
        }
        println!("File not found: {typed}");
    };
    if !game.is_empty() {
        if let Some(f) = state_file() {
            if let Some(parent) = f.parent() {
                let _ = fs::create_dir_all(parent);
            }
            let _ = fs::write(&f, &game);
        }
    }
    let game_args = if game.is_empty() {
        String::new()
    } else {
        prompt("Extra game arguments (Enter = none): ")
    };

    let ip = guest_ip();
    let hostname = env::var("USERNAME").unwrap_or_else(|_| "vaultplay-guest".into());
    let session = env::temp_dir().join(format!("vaultplay-room-{}", std::process::id()));
    let _ = fs::create_dir_all(&session);
    let status = session.join("status.txt");
    let stop = session.join("stop");
    let _ = fs::remove_file(&stop);
    let _ = fs::remove_file(&status);

    println!("\nJoining room as {ip}. Windows will ask for administrator");
    println!("permission to create the virtual network adapter.");
    println!("The game itself will NOT run as administrator.");
    let exe = env::current_exe().unwrap_or_else(|_| PathBuf::from("vaultplay-windows.exe"));
    let arg_list = [
        "--helper".to_string(),
        "--name".into(),
        invite.name.clone(),
        "--ip".into(),
        ip.to_string(),
        "--hostname".into(),
        hostname,
        "--game".into(),
        game.clone(),
        "--status".into(),
        status.to_string_lossy().into_owned(),
        "--stop".into(),
        stop.to_string_lossy().into_owned(),
        "--parent".into(),
        std::process::id().to_string(),
    ]
    .iter()
    .map(|a| ps_quote(a))
    .collect::<Vec<_>>()
    .join(",");
    // Secret travels on stdin to PowerShell, into the environment of
    // the elevated helper; never argv, never a file, never logged.
    let script = format!(
        "$env:ET_NETWORK_SECRET = [Console]::In.ReadLine(); \
         Start-Process -FilePath {} -ArgumentList @({}) -Verb RunAs -WindowStyle Hidden",
        ps_quote(&exe.to_string_lossy()),
        arg_list
    );
    match powershell(&script, Some(&format!("{}\n", invite.secret))) {
        Ok(out) if out.status.success() => {}
        Ok(out) => {
            eprintln!(
                "Could not start the elevated helper (UAC declined?). {}",
                redact(&String::from_utf8_lossy(&out.stderr), &invite.secret)
            );
            return 1;
        }
        Err(e) => {
            eprintln!("Could not run PowerShell: {e}");
            return 1;
        }
    }

    // Poll helper status until the host is visible or we time out.
    let deadline = Instant::now() + Duration::from_secs(90);
    let mut shown = 0usize;
    let mut host_seen = false;
    loop {
        if let Ok(text) = fs::read_to_string(&status) {
            let lines: Vec<&str> = text.lines().collect();
            for line in lines.iter().skip(shown) {
                println!("{}", redact(line, &invite.secret));
                if line.contains("host visible") {
                    host_seen = true;
                }
                if line.starts_with("error:") {
                    eprintln!("Room failed. Diagnostics above; secret redacted.");
                    let _ = fs::write(&stop, "stop");
                    return 1;
                }
            }
            shown = lines.len();
        }
        if host_seen || Instant::now() > deadline {
            break;
        }
        thread::sleep(Duration::from_millis(500));
    }
    if host_seen {
        println!("\nRoom is up. Host address in-game: {}", invite.host);
    } else {
        println!(
            "\nHost not visible yet (NAT/relay can take a while). \
             You can still launch and use the server browser, or direct IP {}.",
            invite.host
        );
    }
    println!("Discovery ports relayed: {:?}", invite.ports);

    let mut game_child: Option<Child> = None;
    if !game.is_empty() {
        let answer = prompt("Press Enter to launch the game (or type 'skip'): ");
        if !answer.eq_ignore_ascii_case("skip") {
            let game_path = Path::new(&game);
            let cwd = game_path.parent().unwrap_or(Path::new("."));
            let mut cmd = Command::new(game_path);
            cmd.current_dir(cwd);
            if !game_args.is_empty() {
                cmd.args(game_args.split_whitespace());
            }
            match cmd.spawn() {
                Ok(child) => {
                    println!("Game launched (pid {}).", child.id());
                    game_child = Some(child);
                }
                Err(e) => eprintln!("Could not launch the game: {e}"),
            }
        }
    }
    println!(
        "\nPlay now. In the game, join the LAN server or connect to {}.",
        invite.host
    );
    let _ = prompt("Press Enter here when you finish to leave the room: ");
    if let Some(mut child) = game_child {
        match child.try_wait() {
            Ok(Some(status)) => println!("Game exited with {status}."),
            _ => {
                println!("Game still running; leaving it open, closing only the room.");
            }
        }
    }
    let _ = fs::write(&stop, "stop");
    thread::sleep(Duration::from_secs(2));
    let _ = fs::remove_dir_all(&session);
    println!("Left the room.");
    0
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let code = if args.first().map(|a| a.as_str()) == Some("--helper") {
        match parse_helper(&args) {
            Some(cfg) => run_helper(cfg),
            None => {
                eprintln!("helper: missing arguments");
                2
            }
        }
    } else if args.first().map(|a| a.as_str()) == Some("--check") {
        match args.get(1).map(|c| parse_invite(c)) {
            Some(Ok(invite)) => {
                println!(
                    "invite ok: room {} host {} ports {:?} guest {}",
                    invite.name,
                    invite.host,
                    invite.ports,
                    guest_ip()
                );
                0
            }
            Some(Err(e)) => {
                eprintln!("invalid invite: {e}");
                1
            }
            None => {
                eprintln!("usage: vaultplay-windows --check <invite>");
                2
            }
        }
    } else if args.first().map(|a| a.as_str()) == Some("--version") {
        println!("vaultplay-windows {VERSION}");
        0
    } else {
        run_companion(args.into_iter().next())
    };
    std::process::exit(code);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invite_parses_like_linux() {
        let invite = parse_invite(
            "vaultplay://room/vaultplay-game-abcd/0123abcd?host=10.144.144.1&ports=9999,27015",
        )
        .unwrap();
        assert_eq!(invite.name, "vaultplay-game-abcd");
        assert_eq!(invite.host, Ipv4Addr::new(10, 144, 144, 1));
        assert_eq!(invite.ports, vec![9999, 27015]);
        let legacy = parse_invite("vaultplay://room/n/s").unwrap();
        assert_eq!(legacy.ports, DEFAULT_PORTS.to_vec());
        assert!(parse_invite("https://example.com").is_err());
        assert!(parse_invite("vaultplay://room/n/s?host=192.168.1.5").is_err());
        assert!(parse_invite("vaultplay://room/n/s?ports=41414").is_err());
    }

    #[test]
    fn easytier_args_never_carry_secret() {
        let invite = parse_invite("vaultplay://room/room-x/s3cr3tvalue").unwrap();
        let args = easytier_args(&invite, "friend", Ipv4Addr::new(10, 144, 144, 2));
        assert!(!args.iter().any(|a| a.contains("s3cr3tvalue")));
        assert!(args.iter().any(|a| a == "10.144.144.2/24"));
        assert!(args.iter().any(|a| a == "vaultplay0"));
    }

    #[test]
    fn redaction_and_guest_slot() {
        assert_eq!(redact("secret=abc", "abc"), "secret=<room-secret>");
        let ip = guest_ip();
        assert_eq!(ip.octets()[..3], [10, 144, 144]);
        assert!((2..=250).contains(&ip.octets()[3]));
    }
}
