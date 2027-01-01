//! VaultPlay Windows room companion (portable, no installer).
//!
//! Paste a `vaultplay://room/...` invite, join the EasyTier room
//! through the bundled sidecar, launch an already-installed game.
//! This is room mode only: the game runs with the normal Windows
//! account. VaultPlay isolation (bubblewrap/cgroups) is Linux-only;
//! see docs/windows.md. The invite parser mirrors
//! crates/vaultplay-core/src/room.rs (core links Linux-only deps).
//!
//! Privilege boundary: the elevated helper re-validates every
//! argument, verifies the bundled EasyTier/Wintun/WinDivert
//! files against pinned SHA-256 hashes before spawning anything
//! as administrator, scrubs inherited `ET_*` environment, and
//! creates only session-named, program/protocol/port-scoped
//! firewall rules whose netsh errors are surfaced.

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
/// The one EasyTier listener port the sidecar is pinned to, so
/// the firewall rule can scope by local port.
const EASYTIER_LISTEN_PORT: u16 = 11010;

/// Pinned EasyTier 2.6.4 Windows files (SHA-256 of the files
/// inside the official release zip; the zip itself is pinned in
/// packaging/windows/build-portable.sh). The elevated helper
/// verifies every file at runtime before spawning the sidecar:
/// the portable folder is user-writable, so a swapped
/// easytier-core.exe/wintun.dll must not become administrator
/// code. Bump together with the Linux pin in
/// crates/vaultplay-exec/src/privilege.rs.
#[cfg(target_arch = "x86_64")]
const PINNED_EASYTIER_FILES: [(&str, &str); 5] = [
    (
        "easytier-core.exe",
        "da7eb2d24b5416f3d3407636949e964a0750e3f9dc53a828cb6799a57ead445d",
    ),
    (
        "easytier-cli.exe",
        "d8783e851e944b44a9b71b39fd02f227ec0a2a82b3165c55ead5dd32dcde53a1",
    ),
    (
        "wintun.dll",
        "e5da8447dc2c320edc0fc52fa01885c103de8c118481f683643cacc3220dafce",
    ),
    (
        "Packet.dll",
        "c7c03a87eac7243ccbe331554624b18803010b740e311fc8cfddb573096eacac",
    ),
    (
        "WinDivert64.sys",
        "8da085332782708d8767bcace5327a6ec7283c17cfb85e40b03cd2323a90ddc2",
    ),
];
#[cfg(target_arch = "aarch64")]
const PINNED_EASYTIER_FILES: [(&str, &str); 5] = [
    (
        "easytier-core.exe",
        "da912e2befd4c59c81228c0dac7e19f0190aa4221475117108ad2f0045b3065d",
    ),
    (
        "easytier-cli.exe",
        "295852b6d68ab5c675437f19f37e975e90d41814ec76eabc135d3eb367bfccd0",
    ),
    (
        "wintun.dll",
        "f7ba89005544be9d85231a9e0d5f23b2d15b3311667e2dad0debd344918a3f80",
    ),
    (
        "Packet.dll",
        "fe56bf638c1f05751a4f36377d71f48fb7f43446e92475eda32dc0f4f2ebd60c",
    ),
    (
        "WinDivert64.sys",
        "bbd03d03ed6916e1e6e652cd44498163ad343295ca43204a53f145513f05fa0e",
    ),
];
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
const PINNED_EASYTIER_FILES: [(&str, &str); 0] = [];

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
    if !name.starts_with("vaultplay-") {
        return Err("invite code is not a VaultPlay room".into());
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
        // Pin the listeners to one known TCP/UDP port so the
        // firewall rule scopes by local port; no ws/wg listeners,
        // no SOCKS5, no port forwards, no subnet proxy.
        "--listeners".into(),
        format!("tcp://0.0.0.0:{EASYTIER_LISTEN_PORT}"),
        format!("udp://0.0.0.0:{EASYTIER_LISTEN_PORT}"),
        "--enable-udp-broadcast-relay".into(),
        "true".into(),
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
    // Bundled layout only: no fallback to loose binaries beside
    // the companion, and every file is hash-verified before use.
    exe_dir().join("easytier")
}

struct VerifiedEasytier {
    core: PathBuf,
    cli: PathBuf,
}

/// Verify every bundled EasyTier file against the pinned
/// SHA-256 table. An unpinned WinDivert32.sys (not shipped
/// upstream) is refused so no unverified driver can load.
fn verify_bundled_easytier(dir: &Path) -> Result<VerifiedEasytier, String> {
    if PINNED_EASYTIER_FILES.is_empty() {
        return Err("no pinned EasyTier build for this architecture".into());
    }
    if dir.join("WinDivert32.sys").exists() {
        return Err(
            "unexpected WinDivert32.sys in the easytier folder; refusing unverified driver".into(),
        );
    }
    for (name, expected) in PINNED_EASYTIER_FILES {
        let path = dir.join(name);
        // Packet.dll (Npcap) is not redistributed (its license
        // forbids it), so its absence is fine -- direct-IP join
        // is the supported path. A copy dropped beside the
        // sidecar, however, would load into the elevated
        // sidecar, so it must match the pin like the rest.
        if name == "Packet.dll" && !path.exists() {
            continue;
        }
        let actual = sha256_file(&path)
            .map_err(|e| format!("cannot read bundled {name} at {}: {e}", path.display()))?;
        if actual != expected {
            return Err(format!(
                "bundled {name} SHA-256 mismatch (got {actual}, pinned {expected}); \
                 refusing to run it elevated — reinstall VaultPlay for Windows"
            ));
        }
    }
    Ok(VerifiedEasytier {
        core: dir.join("easytier-core.exe"),
        cli: dir.join("easytier-cli.exe"),
    })
}

fn sha256_file(path: &Path) -> io::Result<String> {
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

/// Minimal SHA-256 (FIPS 180-4), mirroring
/// crates/vaultplay-core/src/sha256.rs: the Windows crate cannot
/// depend on core (Linux-only deps), and two small verified
/// implementations beat a crypto dependency for one hash check.
struct Sha256 {
    state: [u32; 8],
    buffer: [u8; 64],
    buffer_len: usize,
    total_len: u64,
}

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

impl Sha256 {
    fn new() -> Sha256 {
        Sha256 {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
                0x5be0cd19,
            ],
            buffer: [0u8; 64],
            buffer_len: 0,
            total_len: 0,
        }
    }

    fn update(&mut self, mut data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len() as u64);
        if self.buffer_len > 0 {
            let take = (64 - self.buffer_len).min(data.len());
            self.buffer[self.buffer_len..self.buffer_len + take].copy_from_slice(&data[..take]);
            self.buffer_len += take;
            data = &data[take..];
            if self.buffer_len == 64 {
                let block = self.buffer;
                self.compress(&block);
                self.buffer_len = 0;
            }
        }
        while data.len() >= 64 {
            let (block, rest) = data.split_at(64);
            let mut owned = [0u8; 64];
            owned.copy_from_slice(block);
            self.compress(&owned);
            data = rest;
        }
        if !data.is_empty() {
            self.buffer[..data.len()].copy_from_slice(data);
            self.buffer_len = data.len();
        }
    }

    fn finalize(mut self) -> [u8; 32] {
        let bit_len = self.total_len.wrapping_mul(8);
        self.update(&[0x80]);
        while self.buffer_len != 56 {
            self.update(&[0]);
        }
        self.buffer[56..64].copy_from_slice(&bit_len.to_be_bytes());
        let block = self.buffer;
        self.compress(&block);
        let mut out = [0u8; 32];
        for (i, word) in self.state.iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
        }
        out
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let (mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h) = (
            self.state[0],
            self.state[1],
            self.state[2],
            self.state[3],
            self.state[4],
            self.state[5],
            self.state[6],
            self.state[7],
        );
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ (!e & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA256_K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        for (slot, value) in self.state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
            *slot = slot.wrapping_add(value);
        }
    }
}

/// Absolute path to a System32 tool. The elevated helper must
/// never resolve netsh/tasklist/PowerShell through PATH or the
/// current directory.
fn system32_exe(relative: &str) -> PathBuf {
    let root = env::var("SystemRoot")
        .ok()
        .filter(|root| valid_windows_absolute_path(root))
        .unwrap_or_else(|| "C:\\Windows".to_string());
    PathBuf::from(root).join("System32").join(relative)
}

/// Remove every inherited `ET_*` variable from a sidecar
/// command: EasyTier reads config file, proxy networks, SOCKS5,
/// port forwards and exit nodes from the environment, so the
/// elevated helper sets exactly the variables it means to set.
fn scrub_et_env(command: &mut Command) {
    for (key, _) in env::vars_os() {
        if key.to_string_lossy().starts_with("ET_") {
            command.env_remove(&key);
        }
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
    let mut child = Command::new(system32_exe("WindowsPowerShell\\v1.0\\powershell.exe"))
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
//
// Every argument is re-validated here, in the elevated process:
// the companion is not trusted to have checked anything.
// ---------------------------------------------------------------------

struct HelperConfig {
    name: String,
    ip: Ipv4Addr,
    hostname: String,
    game: String,
    ports: Vec<u16>,
    status: PathBuf,
    stop: PathBuf,
    parent_pid: u32,
}

fn valid_token(value: &str, max: usize) -> bool {
    !value.is_empty()
        && value.len() <= max
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// `C:\...` absolute local-drive path, string-checked so the
/// validation is identical on the Linux test runner. No UNC, no
/// `..`/`.` components, no quotes, wildcards or control
/// characters (the value reaches netsh and a status file write
/// as administrator).
fn valid_windows_absolute_path(path: &str) -> bool {
    let bytes = path.as_bytes();
    if bytes.len() < 3
        || !bytes[0].is_ascii_alphabetic()
        || bytes[1] != b':'
        || (bytes[2] != b'\\' && bytes[2] != b'/')
    {
        return false;
    }
    if path
        .chars()
        .any(|c| c.is_control() || matches!(c, '"' | '*' | '?' | '<' | '>' | '|'))
    {
        return false;
    }
    path[3..]
        .split(['\\', '/'])
        .all(|part| !part.is_empty() && part != "." && part != "..")
}

fn valid_game_path(game: &str) -> bool {
    game.is_empty()
        || (valid_windows_absolute_path(game) && game.to_ascii_lowercase().ends_with(".exe"))
}

/// Status/stop must be the exact session files the companion
/// creates (`%TEMP%\vaultplay-room-<pid>\status.txt` and
/// `...\stop`, same directory): the elevated helper writes the
/// status file, so an arbitrary path here would be an
/// administrator file write.
fn valid_session_file(path: &str, file_name: &str) -> bool {
    if !valid_windows_absolute_path(path) {
        return false;
    }
    let parts: Vec<&str> = path.split(['\\', '/']).collect();
    if parts.len() < 3 || parts[parts.len() - 1] != file_name {
        return false;
    }
    let dir = parts[parts.len() - 2];
    match dir.strip_prefix("vaultplay-room-") {
        Some(pid) => !pid.is_empty() && pid.bytes().all(|b| b.is_ascii_digit()),
        None => false,
    }
}

fn session_dir_of(path: &str) -> String {
    match path.rfind(['\\', '/']) {
        Some(at) => path[..at].to_ascii_lowercase(),
        None => String::new(),
    }
}

fn parse_helper(args: &[String], own_pid: u32) -> Result<HelperConfig, String> {
    if args.first().map(|a| a.as_str()) != Some("--helper") {
        return Err("helper: missing --helper".into());
    }
    let rest = &args[1..];
    if rest.len() % 2 != 0 {
        return Err("helper: arguments must be --flag value pairs".into());
    }
    let mut values: Vec<(&str, &str)> = Vec::new();
    for pair in rest.as_chunks::<2>().0 {
        let (flag, value) = (pair[0].as_str(), pair[1].as_str());
        const KNOWN: [&str; 8] = [
            "--name",
            "--ip",
            "--hostname",
            "--game",
            "--ports",
            "--status",
            "--stop",
            "--parent",
        ];
        if !KNOWN.contains(&flag) {
            return Err(format!("helper: unknown argument {flag:?}"));
        }
        if values.iter().any(|(seen, _)| *seen == flag) {
            return Err(format!("helper: duplicate argument {flag}"));
        }
        values.push((flag, value));
    }
    let get = |flag: &str| -> Result<&str, String> {
        values
            .iter()
            .find(|(seen, _)| *seen == flag)
            .map(|(_, value)| *value)
            .ok_or_else(|| format!("helper: missing {flag}"))
    };
    let name = get("--name")?;
    if !valid_token(name, 64) || !name.starts_with("vaultplay-") {
        return Err("helper: --name is not a VaultPlay room name".into());
    }
    let ip: Ipv4Addr = get("--ip")?
        .parse()
        .map_err(|_| "helper: --ip is not an IPv4 address".to_string())?;
    let octets = ip.octets();
    if octets[..3] != [10, 144, 144] || !(2..=250).contains(&octets[3]) {
        return Err("helper: --ip is outside the guest room range 10.144.144.2-250".into());
    }
    let hostname = get("--hostname")?;
    if !valid_token(hostname, 63) {
        return Err("helper: --hostname is invalid".into());
    }
    let game = get("--game")?;
    if !valid_game_path(game) {
        return Err("helper: --game must be empty or an absolute .exe path".into());
    }
    let mut ports: Vec<u16> = Vec::new();
    for part in get("--ports")?.split(',') {
        let port: u16 = part
            .trim()
            .parse()
            .map_err(|_| format!("helper: invalid --ports entry {part:?}"))?;
        if port == 0 || port == 41414 {
            return Err(format!("helper: --ports entry {port} is not allowed"));
        }
        if !ports.contains(&port) {
            ports.push(port);
        }
    }
    if ports.is_empty() || ports.len() > 16 {
        return Err("helper: --ports must carry 1 to 16 ports".into());
    }
    let status = get("--status")?;
    let stop = get("--stop")?;
    if !valid_session_file(status, "status.txt") || !valid_session_file(stop, "stop") {
        return Err("helper: --status/--stop are not VaultPlay session files".into());
    }
    if session_dir_of(status) != session_dir_of(stop) {
        return Err("helper: --status and --stop are in different session directories".into());
    }
    let parent_pid: u32 = get("--parent")?
        .parse()
        .map_err(|_| "helper: --parent is not a pid".to_string())?;
    if parent_pid == 0 || parent_pid == own_pid {
        return Err("helper: --parent pid is invalid".into());
    }
    Ok(HelperConfig {
        name: name.to_string(),
        ip,
        hostname: hostname.to_string(),
        game: game.to_string(),
        ports,
        status: PathBuf::from(status),
        stop: PathBuf::from(stop),
        parent_pid,
    })
}

fn write_status(path: &Path, lines: &[String]) {
    let tmp = path.with_extension("tmp");
    if fs::write(&tmp, lines.join("\n")).is_ok() {
        let _ = fs::rename(&tmp, path);
    }
}

fn netsh(args: &[String]) -> Result<(), String> {
    let output = Command::new(system32_exe("netsh.exe"))
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("cannot run netsh: {e}"))?;
    if output.status.success() {
        Ok(())
    } else {
        let detail = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        Err(format!(
            "netsh {} failed ({}): {}",
            args.join(" "),
            output.status,
            detail.trim()
        ))
    }
}

#[derive(Debug, PartialEq, Eq)]
struct FirewallRule {
    name: String,
    add_args: Vec<String>,
}

impl FirewallRule {
    fn delete_args(&self) -> Vec<String> {
        vec![
            "advfirewall".into(),
            "firewall".into(),
            "delete".into(),
            "rule".into(),
            format!("name={}", self.name),
        ]
    }
}

/// Session-named, scoped rules. No fixed global names (deleting
/// those could remove another session's or user's rules), no
/// protocol=any, no any/any inbound: the sidecar is scoped by
/// program + TCP/UDP + its pinned listener port, the game by
/// program + TCP/UDP + the invite discovery ports + the room
/// subnet as the only remote addresses. Profiles stay `any`
/// because the Wintun adapter lands in Public; the scoping
/// above is what limits exposure.
fn firewall_rules(
    session: &str,
    game: &str,
    ports: &[u16],
    easytier_core: &Path,
) -> Vec<FirewallRule> {
    let mut rules = Vec::new();
    for (label, protocol) in [("SidecarTcp", "TCP"), ("SidecarUdp", "UDP")] {
        let name = format!("VaultPlayRoom-{session}-{label}");
        rules.push(FirewallRule {
            add_args: vec![
                "advfirewall".into(),
                "firewall".into(),
                "add".into(),
                "rule".into(),
                format!("name={name}"),
                "dir=in".into(),
                "action=allow".into(),
                format!("program={}", easytier_core.display()),
                format!("protocol={protocol}"),
                format!("localport={EASYTIER_LISTEN_PORT}"),
                "profile=any".into(),
            ],
            name,
        });
    }
    if !game.is_empty() {
        let local_ports = ports
            .iter()
            .map(|port| port.to_string())
            .collect::<Vec<_>>()
            .join(",");
        for (label, protocol) in [("GameTcp", "TCP"), ("GameUdp", "UDP")] {
            let name = format!("VaultPlayRoom-{session}-{label}");
            rules.push(FirewallRule {
                add_args: vec![
                    "advfirewall".into(),
                    "firewall".into(),
                    "add".into(),
                    "rule".into(),
                    format!("name={name}"),
                    "dir=in".into(),
                    "action=allow".into(),
                    format!("program={game}"),
                    format!("protocol={protocol}"),
                    format!("localport={local_ports}"),
                    "remoteip=10.144.144.0/24".into(),
                    "profile=any".into(),
                ],
                name,
            });
        }
    }
    rules
}

/// Add every rule; on failure remove the ones already added and
/// surface the netsh error instead of claiming success.
fn firewall_add(rules: &[FirewallRule]) -> Result<(), String> {
    let mut added: Vec<&FirewallRule> = Vec::new();
    for rule in rules {
        match netsh(&rule.add_args) {
            Ok(()) => added.push(rule),
            Err(e) => {
                for done in added {
                    let _ = netsh(&done.delete_args());
                }
                return Err(e);
            }
        }
    }
    Ok(())
}

/// Remove exactly this session's rules by their unique names;
/// errors are returned for the status log, never swallowed.
fn firewall_remove(rules: &[FirewallRule]) -> Vec<String> {
    rules
        .iter()
        .filter_map(|rule| netsh(&rule.delete_args()).err())
        .collect()
}

/// Parse `tasklist /FO CSV /NH` output for one pid into its
/// image name. Pure, so it is unit-tested off Windows.
fn tasklist_image(csv: &str, pid: u32) -> Option<String> {
    for line in csv.lines() {
        let fields: Vec<&str> = line.split("\",\"").collect();
        if fields.len() >= 2 {
            let image = fields[0].trim_start_matches('"');
            let listed_pid = fields[1].trim_end_matches('"');
            if listed_pid.parse::<u32>().ok() == Some(pid) {
                return Some(image.to_string());
            }
        }
    }
    None
}

fn parent_image(pid: u32) -> Option<String> {
    let output = Command::new(system32_exe("tasklist.exe"))
        .args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"])
        .stdin(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    tasklist_image(&String::from_utf8_lossy(&output.stdout), pid)
}

fn parent_alive(pid: u32) -> bool {
    // Image-checked, not just pid-present: a reused pid belonging
    // to another program means the companion is gone. The parent
    // must be this same executable (whatever it was renamed to).
    let own_image = env::current_exe()
        .ok()
        .and_then(|exe| {
            exe.file_name()
                .map(|name| name.to_string_lossy().into_owned())
        })
        .unwrap_or_else(|| "vaultplay-windows.exe".to_string());
    parent_image(pid)
        .map(|image| image.eq_ignore_ascii_case(&own_image))
        .unwrap_or(false)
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
    if !valid_token(&secret, 64) {
        push(
            &mut log,
            "error: room secret missing or invalid in environment".into(),
        );
        return 1;
    }
    // The status directory must be a real directory, not a
    // junction/symlink redirecting the administrator write.
    if let Some(parent) = cfg.status.parent() {
        match fs::symlink_metadata(parent) {
            Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => {}
            _ => {
                push(
                    &mut log,
                    format!(
                        "error: session directory {} is missing or a link",
                        parent.display()
                    ),
                );
                return 1;
            }
        }
    }
    // The parent must be the companion executable, not just any
    // process that learned the helper's argument shape.
    if !parent_alive(cfg.parent_pid) {
        push(
            &mut log,
            "error: parent process is not the VaultPlay companion".into(),
        );
        return 1;
    }
    // Verify the bundled sidecar/driver files before anything
    // runs elevated or any firewall rule is created.
    let verified = match verify_bundled_easytier(&easytier_dir()) {
        Ok(verified) => verified,
        Err(e) => {
            push(&mut log, format!("error: {e}"));
            return 1;
        }
    };
    let core = verified.core;
    let cli = verified.cli;
    let invite = Invite {
        name: cfg.name.clone(),
        secret: secret.clone(),
        host: Ipv4Addr::new(10, 144, 144, 1),
        ports: cfg.ports.clone(),
    };
    let ip = cfg.ip;
    let session = format!("{}-{}", cfg.parent_pid, std::process::id());
    let rules = firewall_rules(&session, &cfg.game, &cfg.ports, &core);
    if let Err(e) = firewall_add(&rules) {
        push(&mut log, format!("error: firewall setup failed: {e}"));
        return 1;
    }
    push(
        &mut log,
        format!(
            "firewall: {} scoped room rules added (session {session})",
            rules.len()
        ),
    );
    let mut sidecar = Command::new(&core);
    sidecar
        .args(easytier_args(&invite, &cfg.hostname, ip))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    scrub_et_env(&mut sidecar);
    sidecar.env("ET_NETWORK_SECRET", &secret);
    let mut child: Child = match sidecar.spawn() {
        Ok(c) => c,
        Err(e) => {
            push(&mut log, format!("error: cannot start easytier-core: {e}"));
            for error in firewall_remove(&rules) {
                push(&mut log, format!("error: firewall cleanup: {error}"));
            }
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
        if last_peer_poll.elapsed() > Duration::from_secs(2) {
            last_peer_poll = Instant::now();
            let mut query = Command::new(&cli);
            query
                .args(["-p", RPC_PORTAL, "-o", "json", "peer", "list"])
                .stdin(Stdio::null());
            scrub_et_env(&mut query);
            if let Ok(out) = query.output() {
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
    let remove_errors = firewall_remove(&rules);
    if let Ok(current) = fs::read_to_string(&cfg.status) {
        log = current.lines().map(|l| l.to_string()).collect();
    }
    if remove_errors.is_empty() {
        push(&mut log, "room: left, firewall rules removed".into());
    } else {
        for error in remove_errors {
            push(&mut log, format!("error: firewall cleanup: {error}"));
        }
        push(
            &mut log,
            "room: left, but some firewall rules could not be removed (see above)".into(),
        );
    }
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
        .filter(|s| valid_game_path(s) && Path::new(s).is_file());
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
        if valid_game_path(&typed) && Path::new(&typed).is_file() {
            break typed;
        }
        println!("Not an absolute .exe path to an existing file: {typed}");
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

    // Fail before the UAC prompt when the bundled sidecar does
    // not match the pin; the helper verifies again elevated.
    if let Err(e) = verify_bundled_easytier(&easytier_dir()) {
        eprintln!("{e}");
        return 1;
    }
    let ip = guest_ip();
    let hostname: String = env::var("USERNAME")
        .unwrap_or_default()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(32)
        .collect();
    let hostname = if hostname.is_empty() {
        "vaultplay-guest".to_string()
    } else {
        hostname
    };
    let session = env::temp_dir().join(format!("vaultplay-room-{}", std::process::id()));
    if fs::symlink_metadata(&session)
        .map(|meta| meta.file_type().is_symlink())
        .unwrap_or(false)
    {
        eprintln!(
            "Session directory {} is a link; refusing",
            session.display()
        );
        return 1;
    }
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
        "--ports".into(),
        invite
            .ports
            .iter()
            .map(|port| port.to_string())
            .collect::<Vec<_>>()
            .join(","),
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
        match parse_helper(&args, std::process::id()) {
            Ok(cfg) => run_helper(cfg),
            Err(e) => {
                eprintln!("{e}");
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
        let legacy = parse_invite("vaultplay://room/vaultplay-legacy/s").unwrap();
        assert_eq!(legacy.ports, DEFAULT_PORTS.to_vec());
        assert!(parse_invite("https://example.com").is_err());
        assert!(parse_invite("vaultplay://room/vaultplay-x/s?host=192.168.1.5").is_err());
        assert!(parse_invite("vaultplay://room/vaultplay-x/s?ports=41414").is_err());
        // Foreign EasyTier networks are not VaultPlay rooms.
        assert!(parse_invite("vaultplay://room/other-network/s").is_err());
    }

    #[test]
    fn easytier_args_never_carry_secret_or_socks() {
        let invite = parse_invite("vaultplay://room/vaultplay-x/s3cr3tvalue").unwrap();
        let args = easytier_args(&invite, "friend", Ipv4Addr::new(10, 144, 144, 2));
        assert!(!args.iter().any(|a| a.contains("s3cr3tvalue")));
        assert!(args.iter().any(|a| a == "10.144.144.2/24"));
        assert!(args.iter().any(|a| a == "vaultplay0"));
        assert!(args.iter().any(|a| a == "tcp://0.0.0.0:11010"));
        assert!(args.iter().any(|a| a == "udp://0.0.0.0:11010"));
        for forbidden in ["--socks5", "--no-tun", "--port-forward", "--proxy-networks"] {
            assert!(!args.iter().any(|a| a == forbidden), "{forbidden}");
        }
    }

    #[test]
    fn redaction_and_guest_slot() {
        assert_eq!(redact("secret=abc", "abc"), "secret=<room-secret>");
        let ip = guest_ip();
        assert_eq!(ip.octets()[..3], [10, 144, 144]);
        assert!((2..=250).contains(&ip.octets()[3]));
    }

    fn helper_args() -> Vec<String> {
        [
            "--helper",
            "--name",
            "vaultplay-game-abcd",
            "--ip",
            "10.144.144.7",
            "--hostname",
            "friend-pc",
            "--game",
            r"C:\Games\Game\game.exe",
            "--ports",
            "9999,27015",
            "--status",
            r"C:\Users\friend\AppData\Local\Temp\vaultplay-room-1234\status.txt",
            "--stop",
            r"C:\Users\friend\AppData\Local\Temp\vaultplay-room-1234\stop",
            "--parent",
            "1234",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect()
    }

    #[test]
    fn helper_args_validate_strictly() {
        let cfg = parse_helper(&helper_args(), 9999).unwrap();
        assert_eq!(cfg.ip, Ipv4Addr::new(10, 144, 144, 7));
        assert_eq!(cfg.ports, vec![9999, 27015]);
        assert_eq!(cfg.parent_pid, 1234);

        let mutate = |index: usize, value: &str| {
            let mut args = helper_args();
            args[index] = value.to_string();
            parse_helper(&args, 9999)
        };
        // --ip outside the guest range / host address / foreign.
        assert!(mutate(4, "10.144.144.1").is_err());
        assert!(mutate(4, "10.144.144.251").is_err());
        assert!(mutate(4, "192.168.1.5").is_err());
        assert!(mutate(4, "not-an-ip").is_err());
        // --game: relative, non-exe, UNC, wildcard, traversal.
        assert!(mutate(8, r"Games\game.exe").is_err());
        assert!(mutate(8, r"C:\Games\game.bat").is_err());
        assert!(mutate(8, r"\\server\share\game.exe").is_err());
        assert!(mutate(8, r"C:\Games\*.exe").is_err());
        assert!(mutate(8, r"C:\Games\..\game.exe").is_err());
        assert!(mutate(8, "").is_ok());
        // --status/--stop: arbitrary administrator write targets.
        assert!(mutate(12, r"C:\Windows\System32\status.txt").is_err());
        assert!(mutate(12, r"C:\Temp\vaultplay-room-1234\evil.txt").is_err());
        assert!(mutate(
            14,
            r"C:\Users\friend\AppData\Local\Temp\vaultplay-room-5678\stop"
        )
        .is_err());
        // --parent: zero, self, non-numeric.
        assert!(mutate(16, "0").is_err());
        assert!(mutate(16, "9999").is_err());
        assert!(mutate(16, "abc").is_err());
        // --name/--hostname/--ports.
        assert!(mutate(2, "other-network").is_err());
        assert!(mutate(6, "friend pc").is_err());
        assert!(mutate(10, "41414").is_err());
        assert!(mutate(10, "").is_err());
        // Unknown, duplicate and missing flags.
        let mut args = helper_args();
        args.push("--socks5".into());
        args.push("1080".into());
        assert!(parse_helper(&args, 9999).is_err());
        let mut args = helper_args();
        args.push("--ip".into());
        args.push("10.144.144.8".into());
        assert!(parse_helper(&args, 9999).is_err());
        let args = helper_args()[..15].to_vec();
        assert!(parse_helper(&args, 9999).is_err());
    }

    #[test]
    fn firewall_rules_are_scoped_and_session_named() {
        let rules = firewall_rules(
            "1234-5678",
            r"C:\Games\Game\game.exe",
            &[9999, 27015],
            Path::new(r"C:\VaultPlay\easytier\easytier-core.exe"),
        );
        assert_eq!(rules.len(), 4);
        for rule in &rules {
            assert!(
                rule.name.starts_with("VaultPlayRoom-1234-5678-"),
                "{}",
                rule.name
            );
            let joined = rule.add_args.join(" ");
            assert!(!joined.contains("protocol=any"), "{joined}");
            assert!(joined.contains("program="), "{joined}");
            assert!(joined.contains("localport="), "{joined}");
            // Delete targets exactly this session's rule name.
            assert_eq!(
                rule.delete_args().last().unwrap(),
                &format!("name={}", rule.name)
            );
        }
        let sidecar = rules[0].add_args.join(" ");
        assert!(sidecar.contains("protocol=TCP"));
        assert!(sidecar.contains("localport=11010"));
        let game = rules[2].add_args.join(" ");
        assert!(game.contains("localport=9999,27015"));
        assert!(game.contains("remoteip=10.144.144.0/24"));
        // No game: sidecar rules only.
        assert_eq!(
            firewall_rules("1-2", "", &[9999], Path::new("core.exe")).len(),
            2
        );
    }

    #[test]
    fn sha256_vectors_and_pin_mismatch() {
        let mut hasher = Sha256::new();
        hasher.update(b"abc");
        let digest: String = hasher
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_eq!(
            digest,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        for (_, hash) in PINNED_EASYTIER_FILES {
            assert_eq!(hash.len(), 64);
            assert!(hash.bytes().all(|b| b.is_ascii_hexdigit()));
        }
        // A folder of wrong bytes fails verification by name.
        let dir = env::temp_dir().join(format!("vaultplay-win-pin-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        for (name, _) in PINNED_EASYTIER_FILES {
            fs::write(dir.join(name), b"tampered").unwrap();
        }
        let error = match verify_bundled_easytier(&dir) {
            Ok(_) => panic!("tampered bundle must not verify"),
            Err(e) => e,
        };
        assert!(error.contains("SHA-256 mismatch"), "{error}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn tasklist_image_parsing() {
        let csv = "\"vaultplay-windows.exe\",\"1234\",\"Console\",\"1\",\"10,000 K\"\r\n\
                   \"other.exe\",\"5678\",\"Console\",\"1\",\"5,000 K\"\r\n";
        assert_eq!(
            tasklist_image(csv, 1234).as_deref(),
            Some("vaultplay-windows.exe")
        );
        assert_eq!(tasklist_image(csv, 9999), None);
        assert_eq!(tasklist_image("INFO: No tasks are running", 1234), None);
    }
}
