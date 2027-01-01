//! Regression suite: the 17 legacy Python cases re-expressed, plus the
//! quality-audit majors for the library logic.

use super::*;
use std::os::unix::fs::PermissionsExt;
use std::sync::atomic::AtomicU64;

static COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> TempDir {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("vaultplay-core-test-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        TempDir(path)
    }
    fn path(&self) -> &Path {
        &self.0
    }
    fn base(&self) -> PathBuf {
        self.0.join("data")
    }
    /// Create a fake .exe at `games/<rel>` (deep enough to not trip the
    /// generic-parent warning) and return its path.
    fn exe(&self, rel: &str, size: usize) -> PathBuf {
        let path = self.0.join("games").join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut bytes = b"MZ".to_vec();
        bytes.resize(size.max(2), 0);
        std::fs::write(&path, bytes).unwrap();
        path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn open(td: &TempDir) -> Library {
    Library::open(td.base()).unwrap()
}

fn add(lib: &mut Library, exe: &Path) -> Entry {
    lib.add(exe, AddOptions::default()).unwrap()
}

/// Structurally valid minimal JPEG (SOI, COM padding, SOF0 1x1, SOS,
/// scan bytes, EOI) of exactly `size` bytes (minimum 38).
fn jpeg(size: usize) -> Vec<u8> {
    let size = size.max(38);
    let mut bytes = vec![0xff, 0xd8];
    let mut padding = size - 38;
    while padding >= 4 {
        let segment = padding.min(65_535);
        let len = (segment - 2) as u16;
        bytes.extend_from_slice(&[0xff, 0xfe]);
        bytes.extend_from_slice(&len.to_be_bytes());
        bytes.resize(bytes.len() + segment - 4, b'x');
        padding -= segment;
    }
    // SOF0: length 17, 8-bit, 1x1, 3 components.
    bytes.extend_from_slice(&[0xff, 0xc0, 0, 17, 8, 0, 1, 0, 1, 3]);
    bytes.extend_from_slice(&[1, 0x22, 0, 2, 0x11, 1, 3, 0x11, 1]);
    // SOS: length 12, 3 components.
    bytes.extend_from_slice(&[0xff, 0xda, 0, 12, 3]);
    bytes.extend_from_slice(&[1, 0, 2, 0x11, 3, 0x11, 0, 63, 0]);
    bytes.resize(bytes.len() + 1 + padding, 0x11);
    bytes.extend_from_slice(&[0xff, 0xd9]);
    assert_eq!(bytes.len(), size);
    bytes
}

/// Structurally valid minimal PNG (signature, IHDR 1x1, optional tEXt
/// padding chunk, IEND) of exactly `size` bytes (minimum 45; sizes
/// 46..=56 cannot be formed and are not used).
fn png(size: usize) -> Vec<u8> {
    let size = size.max(45);
    let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
    bytes.extend_from_slice(&13u32.to_be_bytes());
    bytes.extend_from_slice(b"IHDR");
    bytes.extend_from_slice(&1u32.to_be_bytes());
    bytes.extend_from_slice(&1u32.to_be_bytes());
    bytes.extend_from_slice(&[8, 2, 0, 0, 0]);
    bytes.extend_from_slice(&[0; 4]); // CRC (not checked)
    let padding = size - 45;
    if padding > 0 {
        assert!(padding >= 12, "png size {size} cannot be formed");
        bytes.extend_from_slice(&((padding - 12) as u32).to_be_bytes());
        bytes.extend_from_slice(b"tEXt");
        bytes.resize(bytes.len() + padding - 12, b'x');
        bytes.extend_from_slice(&[0; 4]);
    }
    bytes.extend_from_slice(&[0, 0, 0, 0]);
    bytes.extend_from_slice(b"IEND");
    bytes.extend_from_slice(&[0xae, 0x42, 0x60, 0x82]);
    assert_eq!(bytes.len(), size);
    bytes
}

/// Minimal PE: MZ, e_lfanew=0x80, PE signature, zero padding.
fn pe_bytes(size: usize) -> Vec<u8> {
    let mut bytes = vec![0u8; size.max(0x84)];
    bytes[0..2].copy_from_slice(b"MZ");
    bytes[0x3c..0x40].copy_from_slice(&0x80u32.to_le_bytes());
    bytes[0x80..0x84].copy_from_slice(b"PE\0\0");
    bytes
}

/// Minimal valid ICO with one 32x32 entry.
fn ico_bytes() -> Vec<u8> {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(&[0, 0, 1, 0, 1, 0]);
    bytes.extend_from_slice(&[32, 32, 0, 0, 1, 0, 32, 0]);
    bytes.extend_from_slice(&32u32.to_le_bytes()); // image size
    bytes.extend_from_slice(&22u32.to_le_bytes()); // image offset
    bytes.resize(22 + 32, 0);
    bytes
}

// --- legacy cases -----------------------------------------------------------

#[test]
fn setup_detected_name_from_folder() {
    let td = TempDir::new();
    let mut lib = open(&td);
    let setup = add(&mut lib, &td.exe("My Game/setup.exe", 102));
    assert_eq!(setup.kind, "setup");
    assert_eq!(setup.name, "My Game");
}

#[test]
fn install_request_binds_source_ro_net_off() {
    let td = TempDir::new();
    let mut lib = open(&td);
    let exe = td.exe("My Game/setup.exe", 102);
    let setup = add(&mut lib, &exe);
    let request = lib.install_request(&setup).unwrap();
    assert_eq!(request.binds.len(), 1);
    assert_eq!(request.binds[0].dst, GAME_BIND_DST);
    assert!(!request.binds[0].writable);
    assert_eq!(
        request.binds[0].src,
        exe.parent().unwrap().canonicalize().unwrap()
    );
    assert!(!request.net);
    assert!(request.proton);
    assert_eq!(request.command, vec![format!("{GAME_BIND_DST}/setup.exe")]);
}

#[test]
fn detect_finds_game_skips_uninstaller_and_wineboot() {
    let td = TempDir::new();
    let mut lib = open(&td);
    let setup = add(&mut lib, &td.exe("My Game/setup.exe", 102));
    let drive_c = lib
        .profile_dir(&setup)
        .join("home/proton-compat/pfx/drive_c");
    let game_dir = drive_c.join("Program Files/My Game");
    std::fs::create_dir_all(&game_dir).unwrap();
    std::fs::write(game_dir.join("MyGame.exe"), pe_bytes(900_000)).unwrap();
    std::fs::write(game_dir.join("unins000.exe"), pe_bytes(800_000)).unwrap();
    let system32 = drive_c.join("windows/system32");
    std::fs::create_dir_all(&system32).unwrap();
    std::fs::write(system32.join("wineboot.exe"), pe_bytes(10_000)).unwrap();

    let mut entry = setup.clone();
    entry.exe_snapshot = BTreeMap::new();
    let candidates = lib.detect_installed(&entry);
    assert!(!candidates.is_empty());
    assert!(candidates[0].rel.ends_with("MyGame.exe"));
    assert!(candidates.iter().all(|c| !c.rel.contains("unins")));
    assert!(candidates.iter().all(|c| !c.rel.contains("wineboot")));
}

#[test]
fn play_runs_installed_exe_from_profile_home() {
    let td = TempDir::new();
    let mut lib = open(&td);
    let setup = add(&mut lib, &td.exe("My Game/setup.exe", 102));
    let installed = lib
        .profile_dir(&setup)
        .join("home/proton-compat/pfx/drive_c/Program Files/My Game/MyGame.exe");
    std::fs::create_dir_all(installed.parent().unwrap()).unwrap();
    std::fs::write(&installed, b"MZ").unwrap();
    lib.set_installed_exe(&setup.id, Some(installed)).unwrap();
    let entry = lib.get(&setup.id).unwrap().clone();
    let request = lib.play_request(&entry).unwrap();
    assert_eq!(request.binds.len(), 1);
    assert_eq!(request.binds[0].dst, GAME_BIND_DST);
    assert!(request.binds[0].writable);
    assert!(request.binds[0].src.ends_with("Program Files/My Game"));
    assert_eq!(request.command, vec![format!("{GAME_BIND_DST}/MyGame.exe")]);
    assert_eq!(lib.status(&entry), "Installed");
    assert!(lib.playable(&entry));
}

#[test]
fn direct_game_playable_and_net_toggle() {
    let td = TempDir::new();
    let mut lib = open(&td);
    let direct = add(&mut lib, &td.exe("My Game/MyGame.exe", 5000));
    assert_eq!(direct.kind, "game");
    assert!(lib.playable(&direct));
    assert_eq!(lib.status(&direct), "Ready");
    // New games default to network off everywhere: entry, request
    // and settings agree.
    assert!(!direct.net);
    assert_eq!(direct.network_mode, "off");
    assert!(!lib.settings.net);
    assert_eq!(lib.settings.network_mode, "off");
    let request = lib.play_request(&direct).unwrap();
    assert!(!request.net);
    assert_eq!(request.network_mode, "off");
    assert_eq!(request.cwd.as_deref(), Some(GAME_BIND_DST));
    lib.update_entry(&direct.id, |e| e.set_network_mode("lan"))
        .unwrap();
    let entry = lib.get(&direct.id).unwrap().clone();
    assert!(lib.play_request(&entry).unwrap().net);
    // Extra instances get their own profile/prefix.
    let second = lib.play_request_instance(&entry, 2).unwrap();
    assert_eq!(second.profile, format!("{}-2", entry.profile));
}

#[test]
fn library_persists_and_remove_drops_entry() {
    let td = TempDir::new();
    let mut lib = open(&td);
    let setup = add(&mut lib, &td.exe("My Game/setup.exe", 102));
    let direct = add(&mut lib, &td.exe("My Game/MyGame.exe", 5000));
    let installed = lib
        .profile_dir(&setup)
        .join("home/proton-compat/pfx/drive_c/MyGame.exe");
    std::fs::create_dir_all(installed.parent().unwrap()).unwrap();
    std::fs::write(&installed, b"MZ").unwrap();
    lib.set_installed_exe(&setup.id, Some(installed)).unwrap();

    let reloaded = open(&td);
    assert_eq!(reloaded.entries.len(), 2);
    assert!(reloaded.get(&setup.id).unwrap().installed_exe.is_some());

    lib.remove(&direct.id).unwrap();
    assert!(lib.get(&direct.id).is_none());
}

#[test]
fn default_profiles_seeded() {
    let td = TempDir::new();
    let mut lib = open(&td);
    let setup = add(&mut lib, &td.exe("My Game/setup.exe", 102));
    let ids: Vec<&str> = lib.profiles.iter().map(|p| p.id.as_str()).collect();
    assert_eq!(ids, ["default", "gaming", "work", "research"]);
    assert_eq!(setup.sandbox_profile, "default");
    assert_eq!(setup.category, "Games");
}

#[test]
fn profiles_persist_active_saved() {
    let td = TempDir::new();
    let mut lib = open(&td);
    let profile = lib.add_profile("Retro", "Old games").unwrap();
    lib.set_active_profile("gaming").unwrap();
    let reloaded = open(&td);
    assert_eq!(reloaded.profile(&profile.id).unwrap().name, "Retro");
    assert_eq!(reloaded.active_profile, "gaming");
}

#[test]
fn duplicate_source_rejected() {
    let td = TempDir::new();
    let mut lib = open(&td);
    let exe = td.exe("My Game/setup.exe", 102);
    add(&mut lib, &exe);
    assert!(lib.add(&exe, AddOptions::default()).is_err());
}

#[test]
fn limits_normalized_and_invalid_rejected() {
    assert_eq!(
        validate_limits("400%", "8g").unwrap(),
        ("400%".to_string(), "8G".to_string())
    );
    for (cpu, mem) in [
        ("0%", "8G"),
        ("400", "8G"),
        ("400%", "8"),
        ("99999%", "8G"),
        ("6401%", "8G"),
        ("400%", "0G"),
        ("400%", "2T"),
        ("400%", "1025G"),
        ("400%", "999999999G"),
        ("400%", "0.05G"),
        ("", "8G"),
        ("400%", ""),
        ("-5%", "8G"),
        ("400%", "8GB"),
    ] {
        assert!(validate_limits(cpu, mem).is_err(), "{cpu} {mem}");
    }
    // Audit fix: fractional RAM below 1 unit is legitimate.
    assert_eq!(validate_limits("1%", "0.5G").unwrap().1, "0.5G");
    assert_eq!(validate_limits("6400%", "1T").unwrap().1, "1T");
    assert_eq!(validate_limits("6400%", "1024G").unwrap().1, "1024G");
    assert_eq!(
        validate_limits("0400%", "1.50g").unwrap(),
        ("400%".into(), "1.5G".into())
    );
}

#[test]
fn host_max_limits_are_valid_and_formatted() {
    assert_eq!(format_cpu_limit(0), "100%");
    assert_eq!(format_cpu_limit(1), "100%");
    assert_eq!(format_cpu_limit(16), "1600%");
    assert_eq!(format_cpu_limit(64), "6400%");
    assert_eq!(format_cpu_limit(256), "6400%");

    let gib = 1024u64 * 1024 * 1024;
    assert_eq!(format_ram_limit(gib / 2), "512M");
    assert_eq!(format_ram_limit(8 * gib), "8G");
    assert_eq!(format_ram_limit(16 * gib), "16G");
    assert_eq!(format_ram_limit(8 * gib + 200 * 1024 * 1024), "8.1G");
    assert_eq!(format_ram_limit(30 * gib + 384 * 1024 * 1024), "30.3G");
    assert_eq!(format_ram_limit(1024 * gib), "1T");
    assert_eq!(format_ram_limit(2 * 1024 * gib), "1T");

    let cpu = host_max_cpu_limit();
    let mem = host_max_mem_limit();
    assert!(validate_limits(&cpu, &mem).is_ok(), "{cpu} {mem}");
}

#[test]
fn remove_deletes_cached_covers() {
    let td = TempDir::new();
    let mut lib = open(&td);
    let setup = add(&mut lib, &td.exe("My Game/setup.exe", 102));
    let cover = td.base().join(format!("covers/{}-steam.jpg", setup.id));
    std::fs::create_dir_all(cover.parent().unwrap()).unwrap();
    std::fs::write(&cover, jpeg(100)).unwrap();
    lib.remove(&setup.id).unwrap();
    assert!(!cover.exists());
}

#[test]
fn corrupt_library_backed_up_not_lost() {
    let td = TempDir::new();
    let dir = td.path().join("corrupt");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("library.json"), "{not json").unwrap();
    let mut lib = Library::open(dir.clone()).unwrap();
    assert!(lib.entries.is_empty());
    assert!(!lib.notices.is_empty());
    lib.save().unwrap();
    let backups: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().contains("corrupt"))
        .collect();
    assert_eq!(backups.len(), 1);
    assert_eq!(
        std::fs::read_to_string(backups[0].path()).unwrap(),
        "{not json"
    );
}

#[test]
fn host_path_outside_profile_rejected() {
    let td = TempDir::new();
    let mut lib = open(&td);
    let setup = add(&mut lib, &td.exe("My Game/setup.exe", 102));
    let outside = td.exe("elsewhere/outside.exe", 10);
    assert!(lib.host_to_sandbox(&setup, &outside).is_err());
}

#[test]
fn steam_cover_exact_title_match() {
    let fetch = |url: &str| -> Result<Vec<u8>> {
        if url.contains("storesearch") {
            Ok(
                br#"{"items":[{"id":999,"name":"Other Game"},{"id":123,"name":"My Game"}]}"#
                    .to_vec(),
            )
        } else {
            assert!(url.contains("/123/"), "{url}");
            Ok(jpeg(9000))
        }
    };
    let found = find_steam_cover("My Game", &fetch).unwrap();
    let (bytes, url) = found.unwrap();
    assert!(url.contains("/123/"));
    assert!(bytes.len() > 8000);
    assert_eq!(normalize_game_name("My Game!"), "mygame");
}

#[test]
fn icon_extractor_rejects_non_pe() {
    assert!(extract_exe_icon(b"not an exe").is_none());
    assert!(extract_exe_icon(b"").is_none());
}

// --- audit majors -----------------------------------------------------------

#[test]
fn lost_update_is_detected_not_overwritten() {
    let td = TempDir::new();
    let mut first = open(&td);
    let mut second = open(&td);
    add(&mut first, &td.exe("Game One/game.exe", 10));
    // Second instance still holds the pre-add state: its save must fail
    // and its in-memory mutation must be reverted.
    let result = second.add(&td.exe("Game Two/game.exe", 10), AddOptions::default());
    assert!(result.is_err());
    assert!(second.entries.is_empty());
    // After reload the add goes through and both entries survive.
    second.reload().unwrap();
    add(&mut second, &td.exe("Game Two/game.exe", 10));
    let reloaded = open(&td);
    assert_eq!(reloaded.entries.len(), 2);
}

#[test]
fn bad_entries_quarantined_library_survives() {
    let td = TempDir::new();
    std::fs::create_dir_all(td.base()).unwrap();
    let good = serde_json::json!({
        "id": "good", "name": "Good", "profile": "good",
        "source_exe": "/games/good/game.exe", "kind": "game"
    });
    let data = serde_json::json!({
        "schema_version": 2,
        "entries": [
            good.clone(),
            {"id": "bad-kind", "name": "Bad", "profile": "bad-kind",
             "source_exe": "/x.exe", "kind": "banana"},
            {"id": "escape", "name": "Escape", "profile": "../../outside",
             "source_exe": "/x.exe", "kind": "game"},
            {"id": "wrong-type", "name": "Wrong", "profile": "wrong-type",
             "source_exe": "/x.exe", "kind": "game", "net": "false"},
            good,
            {"id": "dangling", "name": "Dangling", "profile": "dangling",
             "source_exe": "/y.exe", "kind": "game",
             "sandbox_profile": "nope", "category": "Banana"}
        ],
        "profiles": [{"id": "default", "name": "Default"}],
        "active_profile": "default",
        "settings": {"net": "false", "cpu": "bogus", "mem": "8G"}
    });
    std::fs::write(
        td.base().join("library.json"),
        serde_json::to_vec(&data).unwrap(),
    )
    .unwrap();
    let lib = open(&td);
    let ids: Vec<&str> = lib.entries.iter().map(|e| e.id.as_str()).collect();
    assert_eq!(ids, ["good", "dangling"]);
    let dangling = lib.get("dangling").unwrap();
    assert_eq!(dangling.sandbox_profile, "default");
    assert_eq!(dangling.category, "Games");
    assert!(!lib.settings.net, "string \"false\" must not become true");
    assert_eq!(lib.settings.cpu, "400%");
    assert!(lib.notices.len() >= 4, "{:?}", lib.notices);
    let quarantined: Vec<_> = std::fs::read_dir(td.base())
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().contains("quarantine"))
        .collect();
    assert_eq!(quarantined.len(), 1);
}

#[test]
fn remove_does_not_delete_other_games_covers() {
    let td = TempDir::new();
    let mut lib = open(&td);
    let game = add(&mut lib, &td.exe("game/game.exe", 10));
    let game2 = add(&mut lib, &td.exe("game two/game.exe", 10));
    let gameboy = add(&mut lib, &td.exe("gameboy/game.exe", 10));
    assert_eq!(game.id, "game");
    let covers = td.base().join("covers");
    std::fs::create_dir_all(&covers).unwrap();
    for name in [
        "game.jpg".to_string(),
        "game-steam.jpg".to_string(),
        "game.retry".to_string(),
        format!("{}.jpg", game2.id),
        format!("{}.jpg", gameboy.id),
        format!("{}.retry", gameboy.id),
    ] {
        std::fs::write(covers.join(name), jpeg(50)).unwrap();
    }
    lib.remove("game").unwrap();
    assert!(!covers.join("game.jpg").exists());
    assert!(!covers.join("game-steam.jpg").exists());
    assert!(!covers.join("game.retry").exists());
    assert!(covers.join(format!("{}.jpg", game2.id)).exists());
    assert!(covers.join(format!("{}.jpg", gameboy.id)).exists());
    assert!(covers.join(format!("{}.retry", gameboy.id)).exists());
}

#[test]
fn detection_token_exclusions_and_ranking() {
    let td = TempDir::new();
    let mut lib = open(&td);
    let setup = add(&mut lib, &td.exe("Patchwork Tales/setup.exe", 10));
    let drive_c = lib
        .profile_dir(&setup)
        .join("home/proton-compat/pfx/drive_c");
    for (rel, size) in [
        ("Patchwork Tales/Patchwork.exe", 1000usize),
        ("Patchwork Tales/updater.exe", 999_999),
        ("Patchwork Tales/crashpad_handler.exe", 999_999),
        ("Patchwork Tales/UnityCrashHandler64.exe", 999_999),
        ("windows/system32/wineboot.exe", 999_999),
        ("Program Files/Other/BigGame.exe", 500_000),
    ] {
        let path = drive_c.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, pe_bytes(size)).unwrap();
    }
    let candidates = lib.detect_installed(&setup);
    let rels: Vec<&str> = candidates.iter().map(|c| c.rel.as_str()).collect();
    // Name-token match ranks first even though it is the smallest.
    assert!(rels[0].ends_with("Patchwork.exe"), "{rels:?}");
    assert!(rels.iter().any(|r| r.ends_with("BigGame.exe")));
    for excluded in ["updater", "crashpad", "UnityCrashHandler", "wineboot"] {
        assert!(
            rels.iter().all(|r| !r.contains(excluded)),
            "{excluded} in {rels:?}"
        );
    }
}

#[test]
fn installment_is_game_updater_is_setup() {
    let td = TempDir::new();
    let mut lib = open(&td);
    let installment = add(&mut lib, &td.exe("Stories/Installment.exe", 10));
    assert_eq!(installment.kind, "game");
    let updater = add(&mut lib, &td.exe("Stories/updater.exe", 10));
    assert_eq!(updater.kind, "setup");
    assert!(!lib.playable(&updater));
    assert!(lib.play_request(&updater).is_err());
    let setup2 = add(&mut lib, &td.exe("Other/Game-Setup-v2.exe", 10));
    assert_eq!(setup2.kind, "setup");
}

#[test]
fn generic_parent_requires_confirmation() {
    // Pure path checks (no files created in the real home).
    assert!(Library::generic_parent_warning(Path::new("/setup.exe")).is_some());
    let home = std::env::var("HOME").unwrap();
    let downloads = PathBuf::from(&home).join("Downloads/setup.exe");
    let warning = Library::generic_parent_warning(&downloads).unwrap();
    assert!(warning.contains("Downloads"), "{warning}");
    assert!(Library::generic_parent_warning(Path::new("/a/b/c/d/game.exe")).is_none());

    let td = TempDir::new();
    let mut lib = open(&td);
    // Directly in the temp root: parent depth is 2, i.e. generic.
    let exe = td.path().join("loose.exe");
    std::fs::write(&exe, b"MZ").unwrap();
    let err = lib.add(&exe, AddOptions::default()).unwrap_err();
    assert!(format!("{err}").contains("exposed"), "{err}");
    assert!(lib.entries.is_empty());
    let entry = lib
        .add(
            &exe,
            AddOptions {
                confirmed_generic_parent: true,
                ..AddOptions::default()
            },
        )
        .unwrap();
    assert_eq!(entry.name, "loose");
}

#[test]
fn schema_v1_migrates_and_unknown_keys_preserved() {
    let td = TempDir::new();
    std::fs::create_dir_all(td.base()).unwrap();
    let data = serde_json::json!({
        "future_root_key": {"keep": true},
        "entries": [{
            "id": "old", "name": "Old Game", "profile": "old",
            "source_exe": "/games/old/game.exe", "kind": "game",
            "installed_exe": null, "cpu": "400%", "mem": "8G",
            "net": false, "write_game_dir": false, "exe_snapshot": {},
            "created": 1700000000, "last_run": null,
            "future_entry_key": 42
        }],
        "profiles": [{"id": "default", "name": "Default", "future": "x"}],
        "active_profile": "default",
        "settings": {"net": false, "cpu": "400%", "mem": "8G", "future": 1}
    });
    std::fs::write(
        td.base().join("library.json"),
        serde_json::to_vec(&data).unwrap(),
    )
    .unwrap();
    let mut lib = open(&td);
    let entry = lib.get("old").unwrap();
    assert_eq!(entry.sandbox_profile, "default");
    assert_eq!(entry.category, "Games");
    assert_eq!(entry.play_seconds, 0);
    assert!(!lib.settings.steam_covers);
    lib.save().unwrap();
    let saved: Value =
        serde_json::from_slice(&std::fs::read(td.base().join("library.json")).unwrap()).unwrap();
    assert_eq!(saved["schema_version"], 2);
    assert_eq!(saved["future_root_key"]["keep"], true);
    assert_eq!(saved["entries"][0]["future_entry_key"], 42);
    assert_eq!(saved["profiles"][0]["future"], "x");
    assert_eq!(saved["settings"]["future"], 1);
}

#[test]
fn v2_empty_profiles_not_resurrected() {
    let td = TempDir::new();
    std::fs::create_dir_all(td.base()).unwrap();
    std::fs::write(
        td.base().join("library.json"),
        br#"{"schema_version":2,"entries":[],"profiles":[],"active_profile":"gaming","settings":{}}"#,
    )
    .unwrap();
    let lib = open(&td);
    assert_eq!(lib.profiles.len(), 1);
    assert_eq!(lib.profiles[0].id, "default");
    assert_eq!(lib.active_profile, "default");
}

#[test]
fn steam_no_match_vs_transient_error() {
    let no_match = |url: &str| -> Result<Vec<u8>> {
        assert!(url.contains("storesearch"));
        Ok(br#"{"items":[{"id":999,"name":"Other Game"}]}"#.to_vec())
    };
    assert!(find_steam_cover("My Game", &no_match).unwrap().is_none());

    let down = |_url: &str| -> Result<Vec<u8>> { Err(Error::msg("network down")) };
    assert!(find_steam_cover("My Game", &down).is_err());

    let oversized = |_url: &str| -> Result<Vec<u8>> { Ok(vec![b'x'; STEAM_RESPONSE_CAP + 1]) };
    assert!(find_steam_cover("My Game", &oversized).is_err());

    // Non-numeric app id is never interpolated into a URL, and an
    // exact match with an unusable id is malformed (transient), not a
    // no-match that would start the 7-day cooldown.
    let evil = |url: &str| -> Result<Vec<u8>> {
        assert!(url.contains("storesearch"), "must not fetch {url}");
        Ok(br#"{"items":[{"id":"../../etc","name":"My Game"}]}"#.to_vec())
    };
    assert!(find_steam_cover("My Game", &evil).is_err());
}

#[test]
fn steam_retry_marker() {
    let td = TempDir::new();
    let mut lib = open(&td);
    let entry = add(&mut lib, &td.exe("My Game/game.exe", 10));
    assert!(lib.steam_retry_due(&entry.id));
    lib.mark_steam_no_match(&entry.id).unwrap();
    assert!(!lib.steam_retry_due(&entry.id));
}

#[test]
fn broken_cover_does_not_block_fallback() {
    let td = TempDir::new();
    let mut lib = open(&td);
    let exe = td.exe("My Game/game.exe", 10);
    let entry = add(&mut lib, &exe);
    // Zero-byte manual cover and zero-byte cached cover.
    let manual = td.path().join("manual.jpg");
    std::fs::write(&manual, b"").unwrap();
    lib.update_entry(&entry.id, |e| {
        e.cover = Some(manual.to_string_lossy().into_owned())
    })
    .unwrap();
    let covers = td.base().join("covers");
    std::fs::create_dir_all(&covers).unwrap();
    std::fs::write(covers.join(format!("{}.jpg", entry.id)), b"not an image").unwrap();
    // Art beside the exe is the fallback that must win.
    let art = exe.parent().unwrap().join("cover.png");
    std::fs::write(&art, png(100)).unwrap();
    let entry = lib.get(&entry.id).unwrap().clone();
    assert_eq!(lib.local_cover(&entry), Some(art));
}

#[test]
fn store_cover_validates_and_replaces_extensions() {
    let td = TempDir::new();
    let mut lib = open(&td);
    let entry = add(&mut lib, &td.exe("My Game/game.exe", 10));
    let jpg = lib.store_cover(&entry.id, &jpeg(1000), "jpg").unwrap();
    assert!(jpg.exists());
    let png_path = lib.store_cover(&entry.id, &png(1000), ".png").unwrap();
    assert!(png_path.exists());
    assert!(!jpg.exists(), "old extension must be removed");
    assert!(lib.store_cover(&entry.id, b"garbage", "jpg").is_err());
    assert!(lib.store_cover(&entry.id, &jpeg(100), "png").is_err());
    assert!(lib
        .store_cover(&entry.id, &jpeg(COVER_CAP + 1), "jpg")
        .is_err());
    assert!(lib.store_cover("nope", &jpeg(100), "jpg").is_err());
}

#[test]
fn profile_crud_and_delete_reassigns() {
    let td = TempDir::new();
    let mut lib = open(&td);
    assert!(lib.add_profile("  ", "").is_err());
    let retro = lib.add_profile("Retro", "Old").unwrap();
    assert!(
        lib.add_profile("retro", "").is_err(),
        "duplicate, case-insensitive"
    );
    assert!(lib.update_profile(&retro.id, "", "").is_err());
    lib.update_profile(&retro.id, "Retro Games", "Older")
        .unwrap();
    assert_eq!(lib.profile(&retro.id).unwrap().name, "Retro Games");

    let entry = lib
        .add(
            &td.exe("My Game/game.exe", 10),
            AddOptions {
                sandbox_profile: Some(retro.id.clone()),
                ..AddOptions::default()
            },
        )
        .unwrap();
    lib.set_active_profile(&retro.id).unwrap();
    lib.delete_profile(&retro.id).unwrap();
    assert!(lib.profile(&retro.id).is_none());
    assert_eq!(lib.get(&entry.id).unwrap().sandbox_profile, "default");
    assert_eq!(lib.active_profile, "default");

    // The last remaining profile cannot be deleted.
    for id in ["gaming", "work", "research"] {
        lib.delete_profile(id).unwrap();
    }
    assert!(lib.delete_profile("default").is_err());
    assert!(lib.set_active_profile("nope").is_err());
}

#[test]
fn add_id_avoids_existing_profile_dirs() {
    let td = TempDir::new();
    let mut lib = open(&td);
    // Stale prefix from a previously removed entry.
    std::fs::create_dir_all(td.base().join("profiles/game")).unwrap();
    let entry = add(&mut lib, &td.exe("My Game/game.exe", 10));
    assert_eq!(entry.id, "game-2");
    assert_eq!(entry.profile, "game-2");
}

#[test]
fn setup_pending_never_playable() {
    let td = TempDir::new();
    let mut lib = open(&td);
    let setup = add(&mut lib, &td.exe("My Game/setup.exe", 10));
    assert_eq!(lib.status(&setup), "Setup pending");
    assert!(!lib.playable(&setup));
    assert!(lib.play_request(&setup).is_err());
    // Dangling installed_exe does not resurrect playability.
    lib.update_entry(&setup.id, |e| {
        e.installed_exe = Some("/nonexistent/game.exe".to_string())
    })
    .unwrap();
    let entry = lib.get(&setup.id).unwrap().clone();
    assert_eq!(lib.status(&entry), "Setup pending");
    assert!(!lib.playable(&entry));
}

#[test]
fn set_installed_exe_validates_profile_and_symlink() {
    let td = TempDir::new();
    let mut lib = open(&td);
    let setup = add(&mut lib, &td.exe("My Game/setup.exe", 10));
    let outside = td.exe("elsewhere/game.exe", 10);
    assert!(lib.set_installed_exe(&setup.id, Some(outside)).is_err());
    let inside = lib
        .profile_dir(&setup)
        .join("home/proton-compat/pfx/drive_c/game.exe");
    std::fs::create_dir_all(inside.parent().unwrap()).unwrap();
    std::fs::write(&inside, b"MZ").unwrap();
    let link = inside.with_file_name("link.exe");
    std::os::unix::fs::symlink(&inside, &link).unwrap();
    assert!(lib.set_installed_exe(&setup.id, Some(link)).is_err());
    lib.set_installed_exe_with_name(&setup.id, Some(inside), Some("Installed Game Name"))
        .unwrap();
    let renamed = lib.get(&setup.id).unwrap();
    assert!(renamed.installed_exe.is_some());
    assert_eq!(renamed.name, "Installed Game Name");
    assert_eq!(renamed.id, setup.id);
    assert_eq!(renamed.profile, setup.profile);
    lib.set_installed_exe(&setup.id, None).unwrap();
    assert!(lib.get(&setup.id).unwrap().installed_exe.is_none());
}

#[test]
fn host_to_sandbox_rejects_symlink_escape() {
    let td = TempDir::new();
    let mut lib = open(&td);
    let setup = add(&mut lib, &td.exe("My Game/setup.exe", 10));
    let home = lib.profile_dir(&setup).join("home");
    std::fs::create_dir_all(&home).unwrap();
    let outside = td.exe("elsewhere/secret.exe", 10);
    let link = home.join("escape.exe");
    std::os::unix::fs::symlink(&outside, &link).unwrap();
    assert!(lib.host_to_sandbox(&setup, &link).is_err());
    let work_file = lib.profile_dir(&setup).join("work/tool.exe");
    std::fs::create_dir_all(work_file.parent().unwrap()).unwrap();
    std::fs::write(&work_file, b"MZ").unwrap();
    assert_eq!(
        lib.host_to_sandbox(&setup, &work_file).unwrap(),
        "/work/tool.exe"
    );
}

#[test]
fn snapshot_skips_symlinks() {
    let td = TempDir::new();
    let mut lib = open(&td);
    let setup = add(&mut lib, &td.exe("My Game/setup.exe", 10));
    let drive_c = lib
        .profile_dir(&setup)
        .join("home/proton-compat/pfx/drive_c");
    std::fs::create_dir_all(&drive_c).unwrap();
    std::fs::write(drive_c.join("real.exe"), pe_bytes(128)).unwrap();
    let outside = td.exe("elsewhere/big.exe", 100_000);
    std::os::unix::fs::symlink(&outside, drive_c.join("linked.exe")).unwrap();
    let snapshot = lib.snapshot_exes(&setup);
    assert_eq!(snapshot.len(), 1);
    assert!(snapshot.keys().next().unwrap().ends_with("real.exe"));
}

#[test]
fn search_folds_accents_and_tokens() {
    let entry = Entry {
        name: "Ação nas Estrelas 2".to_string(),
        source_exe: "/games/acao/Estrelas2.exe".to_string(),
        category: "Games".to_string(),
        ..Entry::default()
    };
    assert!(entry_matches(&entry, ""));
    assert!(entry_matches(&entry, "acao"));
    assert!(entry_matches(&entry, "AÇÃO estr"));
    assert!(entry_matches(&entry, "games"));
    assert!(!entry_matches(&entry, "acao corrida"));
    assert!(!entry_matches(&entry, "exe"), "extension must not match");
}

#[test]
fn sort_modes() {
    let td = TempDir::new();
    let live = td.exe("live/game.exe", 10);
    let make = |name: &str, kind: &str, last: Option<i64>| Entry {
        name: name.to_string(),
        kind: kind.to_string(),
        last_run: last,
        source_exe: live.to_string_lossy().into_owned(),
        ..Entry::default()
    };
    let a = make("Game 10", "game", Some(100));
    let b = make("Game 2", "setup", Some(300));
    let c = make("Ábc", "game", None);
    let mut entries = vec![&a, &b, &c];
    sort_entries(&mut entries, "title");
    let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, ["Ábc", "Game 2", "Game 10"], "natural + folded");

    let mut entries = vec![&a, &b, &c];
    sort_entries(&mut entries, "recent");
    let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, ["Game 2", "Game 10", "Ábc"]);

    let mut entries = vec![&a, &b, &c];
    sort_entries(&mut entries, "status");
    let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(
        names,
        ["Ábc", "Game 10", "Game 2"],
        "Ready before Setup pending"
    );
}

#[test]
fn slugify_and_fold() {
    assert_eq!(slugify("Ação: Edição 2!"), "acao-edicao-2");
    assert_eq!(slugify("!!!"), "game");
    assert_eq!(fold("Ünïcodé"), "unicode");
    assert_eq!(normalize_game_name("Half-Life 2"), "halflife2");
}

#[test]
fn playtime_and_last_run() {
    let td = TempDir::new();
    let mut lib = open(&td);
    let entry = add(&mut lib, &td.exe("My Game/game.exe", 10));
    assert!(lib.get(&entry.id).unwrap().last_run.is_none());
    lib.mark_run_started(&entry.id).unwrap();
    lib.add_play_seconds(&entry.id, 3600).unwrap();
    let reloaded = open(&td);
    let entry = reloaded.get(&entry.id).unwrap();
    assert!(entry.last_run.is_some());
    assert_eq!(entry.play_seconds, 3600);
    assert!(lib.mark_run_started("nope").is_err());
}

#[test]
fn save_failure_reverts_mutation() {
    let td = TempDir::new();
    let mut lib = open(&td);
    let entry = add(&mut lib, &td.exe("My Game/game.exe", 10));
    // Corrupt the in-memory state via pub fields; save must refuse and
    // the transactional mutator must revert its own change.
    lib.entries[0].cpu = "bogus".to_string();
    assert!(lib.add_profile("Retro", "").is_err());
    assert!(lib.profile("retro").is_none());
    assert_eq!(lib.entries[0].id, entry.id);
}

// --- internal audit: lock, quarantine, commit semantics ---------------------

#[test]
fn flock_held_lock_survives_backdated_mtime_and_drop_keeps_file() {
    let td = TempDir::new();
    let lock_path = td.path().join(".library.lock");
    let first = acquire_lock_timeout(&lock_path, Duration::from_millis(50)).unwrap();
    // Backdate the lock file far into the past: the old O_EXCL scheme
    // would have broken this live lock as "stale".
    let old = libc::timespec {
        tv_sec: 1_000_000,
        tv_nsec: 0,
    };
    let times = [old, old];
    let c_path = std::ffi::CString::new(lock_path.to_string_lossy().into_owned()).unwrap();
    let rc = unsafe { libc::utimensat(libc::AT_FDCWD, c_path.as_ptr(), times.as_ptr(), 0) };
    assert_eq!(rc, 0);
    assert!(
        acquire_lock_timeout(&lock_path, Duration::from_millis(50)).is_err(),
        "live flock must not be broken by an old mtime"
    );
    drop(first);
    // Drop must not unlink: the file stays, and the next holder's lock
    // is a real kernel lock again.
    assert!(lock_path.exists());
    let second = acquire_lock_timeout(&lock_path, Duration::from_millis(50)).unwrap();
    assert!(acquire_lock_timeout(&lock_path, Duration::from_millis(50)).is_err());
    drop(second);
    assert!(lock_path.exists());
    // A leftover lock file with no holder (crashed process) is free.
    let third = acquire_lock_timeout(&lock_path, Duration::from_millis(50)).unwrap();
    drop(third);
}

#[test]
fn quarantine_preservation_failure_blocks_save_and_keeps_original() {
    if unsafe { libc::geteuid() } == 0 {
        eprintln!("skip: root bypasses the read-only directory this test relies on");
        return;
    }
    let td = TempDir::new();
    std::fs::create_dir_all(td.base()).unwrap();
    let data = serde_json::json!({
        "schema_version": 2,
        "entries": [
            {"id": "good", "name": "Good", "profile": "good",
             "source_exe": "/games/good/game.exe", "kind": "game"},
            {"id": "bad", "name": "Bad", "profile": "bad",
             "source_exe": "/x.exe", "kind": "banana"}
        ],
        "profiles": [{"id": "default", "name": "Default"}],
        "active_profile": "default",
        "settings": {"net": "false"}
    });
    let file = td.base().join("library.json");
    std::fs::write(&file, serde_json::to_vec(&data).unwrap()).unwrap();
    let original = std::fs::read(&file).unwrap();
    // Read-only library folder: quarantine side file cannot be written.
    std::fs::set_permissions(td.base(), std::fs::Permissions::from_mode(0o500)).unwrap();
    let mut lib = Library::open(td.base()).unwrap();
    assert_eq!(lib.entries.len(), 1);
    assert!(lib.save().is_err(), "save must be blocked");
    assert!(
        lib.add_profile("Retro", "").is_err(),
        "transactional mutation must be blocked and reverted"
    );
    assert!(lib.profile("retro").is_none());
    std::fs::set_permissions(td.base(), std::fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(
        std::fs::read(&file).unwrap(),
        original,
        "bad entry and settings must not be erased"
    );
    // After fixing permissions, reopening preserves quarantine and saves.
    let mut lib = Library::open(td.base()).unwrap();
    lib.save().unwrap();
    let quarantined: Vec<_> = std::fs::read_dir(td.base())
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().contains("quarantine"))
        .collect();
    assert_eq!(quarantined.len(), 1);
}

#[test]
fn write_atomic_rename_is_commit_even_if_dir_sync_fails() {
    let td = TempDir::new();
    let path = td.path().join("library.json");
    std::fs::write(&path, b"old").unwrap();
    let failing_sync = |_: &Path| -> Result<()> { Err(Error::msg("fsync boom")) };
    write_atomic_with_dir_sync(&path, b"new", &failing_sync).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"new");
}

// --- internal audit: generic parent guard -----------------------------------

#[test]
fn legacy_downloads_entry_refused_until_confirmed() {
    let td = TempDir::new();
    std::fs::create_dir_all(td.base()).unwrap();
    let setup = td.exe("Downloads/setup.exe", 10);
    // Schema v1 entry, no kind, no generic-parent confirmation.
    let data = serde_json::json!({
        "entries": [{
            "id": "old", "name": "Old", "profile": "old",
            "source_exe": setup.to_string_lossy(),
        }],
        "profiles": [{"id": "default", "name": "Default"}],
        "active_profile": "default",
        "settings": {}
    });
    std::fs::write(
        td.base().join("library.json"),
        serde_json::to_vec(&data).unwrap(),
    )
    .unwrap();
    let mut lib = open(&td);
    let entry = lib.get("old").unwrap().clone();
    assert_eq!(entry.kind, "setup", "v1 kind derived from stem");
    let err = lib.install_request(&entry).unwrap_err();
    assert!(format!("{err}").contains("Downloads"), "{err}");
    assert!(lib.play_request(&entry).is_err());
    // Explicit confirmation for exactly this folder unblocks it, and
    // the confirmation persists across reopen.
    lib.confirm_generic_parent("old").unwrap();
    let entry = lib.get("old").unwrap().clone();
    assert!(lib.install_request(&entry).is_ok());
    let lib = open(&td);
    let entry = lib.get("old").unwrap().clone();
    assert!(lib.install_request(&entry).is_ok());
}

#[test]
fn root_and_home_parents_hard_blocked_even_confirmed() {
    let td = TempDir::new();
    let mut lib = open(&td);
    // Entry pointing at the filesystem root (legacy/hand-edited).
    lib.entries.push(Entry {
        id: "rooty".to_string(),
        name: "Rooty".to_string(),
        profile: "rooty".to_string(),
        source_exe: "/setup.exe".to_string(),
        kind: "setup".to_string(),
        extra: {
            let mut extra = Map::new();
            extra.insert(
                GENERIC_PARENT_CONFIRMED_KEY.to_string(),
                Value::String("/".to_string()),
            );
            extra
        },
        ..Entry::default()
    });
    let entry = lib.get("rooty").unwrap().clone();
    let err = lib.install_request(&entry).unwrap_err();
    assert!(format!("{err}").contains("never"), "{err}");
    assert!(lib.confirm_generic_parent("rooty").is_err());
    // $HOME itself as parent.
    let home = std::env::var("HOME").unwrap();
    lib.entries[0].source_exe = format!("{home}/setup.exe");
    let entry = lib.get("rooty").unwrap().clone();
    assert!(lib.install_request(&entry).is_err());
    let warning = Library::generic_parent_warning(Path::new(&format!("{home}/setup.exe")));
    assert!(warning.unwrap().contains("can never"));
    // XDG-style folders are generic warnings.
    for folder in ["Documents", "Pictures", "Music", "Videos", "Desktop"] {
        let path = PathBuf::from(&home).join(folder).join("setup.exe");
        assert!(Library::generic_parent_warning(&path).is_some(), "{folder}");
    }
}

#[test]
fn confirmed_generic_parent_persisted_on_add_and_revalidated() {
    let td = TempDir::new();
    let mut lib = open(&td);
    let exe = td.exe("Downloads/game.exe", 10);
    assert!(lib.add(&exe, AddOptions::default()).is_err());
    let entry = lib
        .add(
            &exe,
            AddOptions {
                confirmed_generic_parent: true,
                ..AddOptions::default()
            },
        )
        .unwrap();
    assert!(lib.playable(&entry));
    assert!(lib.play_request(&entry).is_ok());
    // Moving the source to another generic folder voids the
    // confirmation (update_entry clears it; request revalidates).
    let moved = td.exe("Documents/game.exe", 10);
    lib.update_entry(&entry.id, |e| {
        e.source_exe = moved.to_string_lossy().into_owned()
    })
    .unwrap();
    let entry = lib.get(&entry.id).unwrap().clone();
    assert!(!lib.playable(&entry));
    assert!(lib.play_request(&entry).is_err());
}

// --- internal audit: detection ----------------------------------------------

#[test]
fn detection_wine_prefix_populated_only_game() {
    let td = TempDir::new();
    let mut lib = open(&td);
    let setup = add(&mut lib, &td.exe("My Game/setup.exe", 10));
    let drive_c = lib
        .profile_dir(&setup)
        .join("home/proton-compat/pfx/drive_c");
    // Wine's own trees, fully populated with real PEs.
    for rel in [
        "windows/system32/wineboot.exe",
        "windows/system32/notepad.exe",
        "windows/system32/conhost.exe",
        "windows/syswow64/wineboot.exe",
        "windows/syswow64/regedit.exe",
        "windows/winsxs/amd64_microsoft.windows.common-controls/comctl32.exe",
    ] {
        let path = drive_c.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, pe_bytes(50_000)).unwrap();
    }
    // Helpers/redists beside the game.
    for rel in [
        "Program Files/My Game/Launcher.exe",
        "Program Files/My Game/Update.exe",
        "Program Files/My Game/Patcher.exe",
        "Program Files/My Game/UE4PrereqSetup_x64.exe",
        "Program Files/My Game/VC_redist.x64.exe",
        "Program Files/My Game/dotnetfx35setup.exe",
        "Program Files/My Game/redist/vcredist_x64.exe",
        "Program Files/My Game/_CommonRedist/DirectX/dxsetup.exe",
    ] {
        let path = drive_c.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, pe_bytes(60_000)).unwrap();
    }
    // Zero-byte and non-PE .exe files are never candidates.
    let game_dir = drive_c.join("Program Files/My Game");
    std::fs::write(game_dir.join("Empty.exe"), b"").unwrap();
    std::fs::write(game_dir.join("Notes.exe"), vec![b'x'; 10_000]).unwrap();
    std::fs::write(game_dir.join("MyGame.exe"), pe_bytes(40_000)).unwrap();

    let report = lib.detect_installed_report(&setup);
    assert!(!report.truncated);
    let rels: Vec<&str> = report.candidates.iter().map(|c| c.rel.as_str()).collect();
    assert_eq!(rels.len(), 1, "{rels:?}");
    assert!(rels[0].ends_with("MyGame.exe"), "{rels:?}");
}

#[test]
fn snapshot_truncation_is_signalled() {
    let td = TempDir::new();
    let mut lib = open(&td);
    let setup = add(&mut lib, &td.exe("My Game/setup.exe", 10));
    let work = lib.profile_dir(&setup).join("work");
    std::fs::create_dir_all(&work).unwrap();
    let seed = work.join("seed.exe");
    std::fs::write(&seed, pe_bytes(128)).unwrap();
    for n in 0..SNAPSHOT_CAP {
        std::fs::hard_link(&seed, work.join(format!("game-{n}.exe"))).unwrap();
    }
    let report = lib.snapshot_exes_report(&setup);
    assert!(report.truncated, "cap hit must be signalled");
    assert_eq!(report.exes.len(), SNAPSHOT_CAP);
    assert!(lib.detect_installed_report(&setup).truncated);
}

// --- internal audit: installed/playable single source ------------------------

#[test]
fn valid_installed_containment_drives_status_and_play() {
    let td = TempDir::new();
    let mut lib = open(&td);
    let setup = add(&mut lib, &td.exe("My Game/setup.exe", 10));
    // Installed pointing outside the profile: not Installed, not playable.
    let outside = td.exe("elsewhere/game.exe", 10);
    lib.update_entry(&setup.id, |e| {
        e.installed_exe = Some(outside.to_string_lossy().into_owned())
    })
    .unwrap();
    let entry = lib.get(&setup.id).unwrap().clone();
    assert!(lib.valid_installed(&entry).is_none());
    assert_eq!(lib.status(&entry), "Setup pending");
    assert!(!lib.playable(&entry));
    assert!(lib.play_request(&entry).is_err());

    // Symlink inside the profile escaping it: invalid.
    let home = lib.profile_dir(&setup).join("home");
    std::fs::create_dir_all(&home).unwrap();
    let link = home.join("game.exe");
    std::os::unix::fs::symlink(&outside, &link).unwrap();
    lib.update_entry(&setup.id, |e| {
        e.installed_exe = Some(link.to_string_lossy().into_owned())
    })
    .unwrap();
    let entry = lib.get(&setup.id).unwrap().clone();
    assert!(lib.valid_installed(&entry).is_none());
    assert_eq!(lib.status(&entry), "Setup pending");

    // Real file at the profile root (not home//work/): invalid, and
    // set_installed_exe refuses it up front.
    let root_file = lib.profile_dir(&setup).join("game.exe");
    std::fs::write(&root_file, b"MZ").unwrap();
    assert!(lib
        .set_installed_exe(&setup.id, Some(root_file.clone()))
        .is_err());
    lib.update_entry(&setup.id, |e| {
        e.installed_exe = Some(root_file.to_string_lossy().into_owned())
    })
    .unwrap();
    let entry = lib.get(&setup.id).unwrap().clone();
    assert!(lib.valid_installed(&entry).is_none());
    assert!(!lib.playable(&entry));
}

#[test]
fn direct_game_with_dead_source_is_missing_not_ready() {
    let td = TempDir::new();
    let mut lib = open(&td);
    let exe = td.exe("My Game/game.exe", 10);
    let entry = add(&mut lib, &exe);
    assert_eq!(lib.status(&entry), "Ready");
    std::fs::remove_file(&exe).unwrap();
    assert_eq!(lib.status(&entry), "Missing");
    assert!(!lib.playable(&entry));
    assert!(lib.play_request(&entry).is_err());
}

#[test]
fn update_entry_rejects_extra_collisions_and_invalid_paths() {
    let td = TempDir::new();
    let mut lib = open(&td);
    let entry = add(&mut lib, &td.exe("My Game/game.exe", 10));
    // Flattened extra colliding with identity.
    assert!(lib
        .update_entry(&entry.id, |e| {
            e.extra
                .insert("id".to_string(), Value::String("evil".to_string()));
        })
        .is_err());
    assert!(!lib.get(&entry.id).unwrap().extra.contains_key("id"));
    assert!(lib
        .update_entry(&entry.id, |e| e.source_exe =
            "relative/game.exe".to_string())
        .is_err());
    assert!(lib
        .update_entry(&entry.id, |e| e.source_exe = "/games/game.txt".to_string())
        .is_err());
    assert!(lib
        .update_entry(&entry.id, |e| {
            e.installed_exe = Some("../../etc/passwd.exe".to_string())
        })
        .is_err());
    assert!(lib
        .update_entry(&entry.id, |e| e.cover = Some("cover.jpg".to_string()))
        .is_err());
    // Nothing was persisted by the rejected mutations.
    let reloaded = open(&td);
    let entry = reloaded.get(&entry.id).unwrap();
    assert!(entry.source_exe.ends_with("game.exe"));
    assert!(entry.installed_exe.is_none());
}

// --- internal audit: Steam ----------------------------------------------------

#[test]
fn steam_core_enforces_optin_retry_and_name() {
    let td = TempDir::new();
    let mut lib = open(&td);
    let entry = add(&mut lib, &td.exe("My Game/game.exe", 10));
    let calls = std::cell::Cell::new(0usize);
    let fetch = |_url: &str| -> Result<Vec<u8>> {
        calls.set(calls.get() + 1);
        Ok(br#"{"items":[]}"#.to_vec())
    };
    // Opt-in off: skipped, no network.
    assert_eq!(
        lib.find_steam_cover_for(&entry, &fetch).unwrap(),
        SteamCoverOutcome::Skipped
    );
    assert_eq!(calls.get(), 0);
    // Opt-in on but inside the no-match cooldown: skipped.
    let mut settings = lib.settings.clone();
    settings.steam_covers = true;
    lib.set_settings(settings).unwrap();
    lib.mark_steam_no_match(&entry.id).unwrap();
    assert_eq!(
        lib.find_steam_cover_for(&entry, &fetch).unwrap(),
        SteamCoverOutcome::Skipped
    );
    assert_eq!(calls.get(), 0);
    // Cooldown cleared: lookup runs and reports a definitive no-match.
    std::fs::remove_file(td.base().join(format!("covers/{}.retry", entry.id))).unwrap();
    assert_eq!(
        lib.find_steam_cover_for(&entry, &fetch).unwrap(),
        SteamCoverOutcome::NoMatch
    );
    assert_eq!(calls.get(), 1);
    // Empty/un-normalizable name never reaches the network.
    let fetch_panic = |_url: &str| -> Result<Vec<u8>> { panic!("must not fetch") };
    assert!(find_steam_cover("!!!", &fetch_panic).unwrap().is_none());
    assert!(find_steam_cover("", &fetch_panic).unwrap().is_none());
}

#[test]
fn steam_malformed_and_404_distinguished_from_transport() {
    // Missing items array: malformed, not no-match.
    let malformed = |_url: &str| -> Result<Vec<u8>> { Ok(br#"{"total":3}"#.to_vec()) };
    assert!(find_steam_cover("My Game", &malformed).is_err());
    let search = br#"{"items":[{"id":123,"name":"My Game"}]}"#.to_vec();
    // Every capsule 404: definitive no-match.
    let all_404 = |url: &str| -> Result<Vec<u8>> {
        if url.contains("storesearch") {
            Ok(search.clone())
        } else {
            Err(Error::HttpStatus(404))
        }
    };
    assert!(find_steam_cover("My Game", &all_404).unwrap().is_none());
    // 404 mixed with a transport failure: transient.
    let mixed = |url: &str| -> Result<Vec<u8>> {
        if url.contains("storesearch") {
            Ok(search.clone())
        } else if url.contains("library_600x900_2x") {
            Err(Error::HttpStatus(404))
        } else {
            Err(Error::msg("connection reset"))
        }
    };
    assert!(find_steam_cover("My Game", &mixed).is_err());
}

#[test]
fn read_capped_enforces_cap_during_read() {
    let mut reader = std::io::Cursor::new(vec![b'x'; 10_000]);
    assert!(crate::covers::read_capped(&mut reader, 100).is_err());
    let mut reader = std::io::Cursor::new(vec![b'x'; 100]);
    assert_eq!(
        crate::covers::read_capped(&mut reader, 100).unwrap().len(),
        100
    );
}

#[test]
fn mark_steam_no_match_rejects_traversal() {
    let td = TempDir::new();
    let mut lib = open(&td);
    let entry = add(&mut lib, &td.exe("My Game/game.exe", 10));
    assert!(lib.mark_steam_no_match("../../x").is_err());
    assert!(lib.mark_steam_no_match("nope").is_err());
    assert!(!td.path().join("x.retry").exists());
    assert!(!lib.steam_retry_due("../../x"));
    lib.mark_steam_no_match(&entry.id).unwrap();
    assert!(!lib.steam_retry_due(&entry.id));
}

// --- internal audit: covers ---------------------------------------------------

#[test]
fn cover_order_art_before_steam_and_ico_resolves() {
    let td = TempDir::new();
    let mut lib = open(&td);
    let exe = td.exe("My Game/game.exe", 10);
    let entry = add(&mut lib, &exe);
    // Stored ICO resolves via local_cover.
    let ico_path = lib.store_cover(&entry.id, &ico_bytes(), "ico").unwrap();
    assert_eq!(lib.local_cover(&entry), Some(ico_path.clone()));
    std::fs::remove_file(&ico_path).unwrap();
    // Local art beside the exe beats the Steam cache; broken manual
    // cover (magic-only truncated JPEG) does not block either.
    let manual = td.path().join("manual.jpg");
    std::fs::write(&manual, [0xff, 0xd8, 0xff, 0xe0]).unwrap();
    lib.update_entry(&entry.id, |e| {
        e.cover = Some(manual.to_string_lossy().into_owned())
    })
    .unwrap();
    let covers = td.base().join("covers");
    std::fs::create_dir_all(&covers).unwrap();
    let steam = covers.join(format!("{}-steam.jpg", entry.id));
    std::fs::write(&steam, jpeg(100)).unwrap();
    let art = exe.parent().unwrap().join("cover.png");
    std::fs::write(&art, png(100)).unwrap();
    let entry = lib.get(&entry.id).unwrap().clone();
    assert_eq!(lib.local_cover(&entry), Some(art.clone()));
    std::fs::remove_file(&art).unwrap();
    assert_eq!(lib.local_cover(&entry), Some(steam));
}

#[test]
fn cover_fifo_oversized_and_truncated_rejected() {
    let td = TempDir::new();
    let mut lib = open(&td);
    let exe = td.exe("My Game/game.exe", 10);
    let entry = add(&mut lib, &exe);
    let art = exe.parent().unwrap().join("cover.png");
    std::fs::write(&art, png(100)).unwrap();
    // FIFO as manual cover: must be rejected from metadata, not block.
    let fifo = td.path().join("fifo.jpg");
    let c_path = std::ffi::CString::new(fifo.to_string_lossy().into_owned()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0);
    lib.update_entry(&entry.id, |e| {
        e.cover = Some(fifo.to_string_lossy().into_owned())
    })
    .unwrap();
    let entry_now = lib.get(&entry.id).unwrap().clone();
    assert_eq!(lib.local_cover(&entry_now), Some(art.clone()));
    // Oversized sparse file with a valid header: rejected by cap.
    let big = td.path().join("big.jpg");
    std::fs::write(&big, jpeg(100)).unwrap();
    let file = std::fs::OpenOptions::new().write(true).open(&big).unwrap();
    file.set_len(COVER_CAP as u64 + 1).unwrap();
    drop(file);
    lib.update_entry(&entry.id, |e| {
        e.cover = Some(big.to_string_lossy().into_owned())
    })
    .unwrap();
    let entry_now = lib.get(&entry.id).unwrap().clone();
    assert_eq!(lib.local_cover(&entry_now), Some(art));
    // Truncated / magic-only bytes are refused by store_cover.
    assert!(lib
        .store_cover(&entry.id, &[0xff, 0xd8, 0xff, 0xe0, 0, 16], "jpg")
        .is_err());
    assert!(lib
        .store_cover(&entry.id, b"\x89PNG\r\n\x1a\n", "png")
        .is_err());
    let mut truncated = jpeg(1000);
    truncated.truncate(500);
    assert!(lib.store_cover(&entry.id, &truncated, "jpg").is_err());
}

// --- minors -------------------------------------------------------------------

#[test]
fn remove_keeps_shared_manual_cover() {
    let td = TempDir::new();
    let mut lib = open(&td);
    let one = add(&mut lib, &td.exe("Game One/game.exe", 10));
    let two = add(&mut lib, &td.exe("Game Two/game.exe", 10));
    let covers = td.base().join("covers");
    std::fs::create_dir_all(&covers).unwrap();
    let shared = covers.join("shared.jpg");
    std::fs::write(&shared, jpeg(100)).unwrap();
    for id in [&one.id, &two.id] {
        lib.update_entry(id, |e| {
            e.cover = Some(shared.to_string_lossy().into_owned())
        })
        .unwrap();
    }
    lib.remove(&one.id).unwrap();
    assert!(shared.exists(), "shared manual cover must survive");
    lib.remove(&two.id).unwrap();
    assert!(!shared.exists(), "last owner removal deletes it");
}

#[test]
fn readd_does_not_inherit_orphan_cover_or_retry() {
    let td = TempDir::new();
    let mut lib = open(&td);
    let covers = td.base().join("covers");
    std::fs::create_dir_all(&covers).unwrap();
    std::fs::write(covers.join("game.jpg"), jpeg(100)).unwrap();
    std::fs::write(covers.join("game.retry"), b"123").unwrap();
    let entry = add(&mut lib, &td.exe("My Game/game.exe", 10));
    assert_eq!(entry.id, "game-2");
    assert!(lib.steam_retry_due(&entry.id));
    assert!(lib.local_cover(&entry).is_none());
}

#[test]
fn search_profile_name_installed_stem_and_cjk() {
    let td = TempDir::new();
    let mut lib = open(&td);
    let entry = add(&mut lib, &td.exe("My Game/game.exe", 10));
    lib.update_entry(&entry.id, |e| {
        e.installed_exe = Some("/profiles/x/home/Starfall.exe".to_string())
    })
    .unwrap();
    let entry = lib.get(&entry.id).unwrap().clone();
    assert!(lib.entry_matches(&entry, "default"), "profile name");
    assert!(lib.entry_matches(&entry, "starf"), "installed stem");
    assert!(
        !entry_matches(&entry, "原神"),
        "CJK query must not match all"
    );
    let cjk = Entry {
        name: "原神".to_string(),
        source_exe: "/games/genshin/game.exe".to_string(),
        ..Entry::default()
    };
    assert!(entry_matches(&cjk, "原神"));
    assert!(!entry_matches(&cjk, "崩坏"));
    assert!(
        !entry_matches(&cjk, "!!!"),
        "punctuation-only matches nothing"
    );
    assert!(entry_matches(&cjk, ""));
}

#[test]
fn slug_cjk_distinct_and_truncated() {
    assert_ne!(slugify("原神"), slugify("崩坏"));
    assert!(slugify("原神").starts_with('u'));
    let long = slugify(&"a very long game title ".repeat(20));
    assert!(long.len() <= 100, "{}", long.len());
    assert!(valid_id(&long));
}

#[test]
fn schema_zero_rejected_untouched() {
    let td = TempDir::new();
    std::fs::create_dir_all(td.base()).unwrap();
    let file = td.base().join("library.json");
    std::fs::write(&file, br#"{"schema_version":0,"entries":[]}"#).unwrap();
    assert!(Library::open(td.base()).is_err());
    assert_eq!(
        std::fs::read(&file).unwrap(),
        br#"{"schema_version":0,"entries":[]}"#
    );
}

#[test]
fn ensure_dir_does_not_chmod_existing_shared_dir() {
    let td = TempDir::new();
    let shared = td.path().join("shared");
    std::fs::create_dir_all(&shared).unwrap();
    std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o755)).unwrap();
    ensure_dir_0700(&shared).unwrap();
    let mode = std::fs::metadata(&shared).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o755);
    let fresh = td.path().join("fresh");
    ensure_dir_0700(&fresh).unwrap();
    let mode = std::fs::metadata(&fresh).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o700);
}

#[test]
fn play_seconds_once_is_idempotent_per_session() {
    let td = TempDir::new();
    let mut lib = open(&td);
    let entry = add(&mut lib, &td.exe("My Game/game.exe", 10));
    let token = lib.mark_run_started_session(&entry.id).unwrap();
    lib.add_play_seconds_once(&entry.id, &token, 600).unwrap();
    lib.add_play_seconds_once(&entry.id, &token, 600).unwrap();
    assert_eq!(lib.get(&entry.id).unwrap().play_seconds, 600);
    let token2 = lib.mark_run_started_session(&entry.id).unwrap();
    lib.add_play_seconds_once(&entry.id, &token2, 60).unwrap();
    assert_eq!(lib.get(&entry.id).unwrap().play_seconds, 660);
    assert!(lib.add_play_seconds_once(&entry.id, "", 60).is_err());
}

// --- PE icon ----------------------------------------------------------------

fn put_u16(data: &mut [u8], off: usize, value: u16) {
    data[off..off + 2].copy_from_slice(&value.to_le_bytes());
}
fn put_u32(data: &mut [u8], off: usize, value: u32) {
    data[off..off + 4].copy_from_slice(&value.to_le_bytes());
}

/// Hand-built minimal PE32+ with one RT_GROUP_ICON (id 1) referencing one
/// RT_ICON (id 1, 32x32). Resource section RVA 0x1000 at file offset 0x200.
fn minimal_pe_with_icon() -> Vec<u8> {
    let mut data = vec![0u8; 0x200 + 512];
    data[0..2].copy_from_slice(b"MZ");
    put_u32(&mut data, 0x3c, 0x80); // PE header offset
    data[0x80..0x84].copy_from_slice(b"PE\0\0");
    let coff = 0x84;
    put_u16(&mut data, coff + 2, 1); // one section
    put_u16(&mut data, coff + 16, 240); // optional header size
    let opt = coff + 20;
    put_u16(&mut data, opt, 0x20b); // PE32+
    let dir_base = opt + 112;
    put_u32(&mut data, dir_base + 16, 0x1000); // resource RVA
    put_u32(&mut data, dir_base + 20, 512);
    let sec = opt + 240;
    data[sec..sec + 5].copy_from_slice(b".rsrc");
    put_u32(&mut data, sec + 8, 512); // virtual size
    put_u32(&mut data, sec + 12, 0x1000); // virtual address
    put_u32(&mut data, sec + 16, 512); // raw size
    put_u32(&mut data, sec + 20, 0x200); // raw pointer

    let r = 0x200; // resource base file offset
    let dir = |data: &mut [u8], off: usize, entries: &[(u32, u32)]| {
        put_u16(data, r + off + 14, entries.len() as u16);
        for (i, (name, target)) in entries.iter().enumerate() {
            put_u32(data, r + off + 16 + i * 8, *name);
            put_u32(data, r + off + 20 + i * 8, *target);
        }
    };
    // Layout (offsets relative to resource base):
    // root 0, group name dir 32, group lang dir 56, group data entry 80,
    // icon name dir 96, icon lang dir 120, icon data entry 144,
    // group blob 160 (20 bytes), icon image 180 (32 bytes).
    dir(
        &mut data,
        0,
        &[(14, 0x8000_0000 | 32), (3, 0x8000_0000 | 96)],
    );
    dir(&mut data, 32, &[(1, 0x8000_0000 | 56)]);
    dir(&mut data, 56, &[(0x409, 80)]);
    dir(&mut data, 96, &[(1, 0x8000_0000 | 120)]);
    dir(&mut data, 120, &[(0x409, 144)]);
    put_u32(&mut data, r + 80, 0x1000 + 160); // group blob RVA
    put_u32(&mut data, r + 84, 20);
    put_u32(&mut data, r + 144, 0x1000 + 180); // icon image RVA
    put_u32(&mut data, r + 148, 32);
    // Group blob: reserved, type=1, count=1, one 14-byte entry.
    put_u16(&mut data, r + 160 + 2, 1);
    put_u16(&mut data, r + 160 + 4, 1);
    let e = r + 160 + 6;
    data[e] = 32; // width
    data[e + 1] = 32; // height
    put_u16(&mut data, e + 4, 1); // planes
    put_u16(&mut data, e + 6, 32); // bit count
    put_u32(&mut data, e + 8, 32); // size
    put_u16(&mut data, e + 12, 1); // icon id
                                   // Icon image payload (PNG magic, content is opaque to the parser).
    data[r + 180..r + 188].copy_from_slice(b"\x89PNG\r\n\x1a\n");
    data
}

#[test]
fn icon_extractor_valid_pe() {
    let ico = extract_exe_icon(&minimal_pe_with_icon()).unwrap();
    assert_eq!(&ico[0..4], b"\0\0\x01\0");
    assert_eq!(u16::from_le_bytes([ico[4], ico[5]]), 1);
    assert_eq!(ico[6], 32); // width
    assert_eq!(ico.len(), 6 + 16 + 32);
    assert_eq!(&ico[22..30], b"\x89PNG\r\n\x1a\n");
}

#[test]
fn icon_extractor_hostile_inputs_do_not_panic() {
    let pe = minimal_pe_with_icon();
    // Every truncation.
    for len in (0..pe.len()).step_by(7) {
        let _ = extract_exe_icon(&pe[..len]);
    }
    // Byte flips across the headers and resource tree.
    for off in (0..0x200 + 220).step_by(3) {
        for value in [0x00u8, 0xff, 0x7f] {
            let mut mutated = pe.clone();
            mutated[off] = value;
            let _ = extract_exe_icon(&mutated);
        }
    }
    // Absurd section count.
    let mut mutated = pe.clone();
    put_u16(&mut mutated, 0x84 + 2, 0xffff);
    assert!(extract_exe_icon(&mutated).is_none());
}

#[test]
fn legacy_generic_setup_name_and_profile_migrate_to_game() {
    let td = TempDir::new();
    let mut lib = open(&td);
    let setup = add(&mut lib, &td.exe("Example Game/setup.exe", 102));
    let old_profile_dir = lib.profile_dir(&setup);
    let generic_dir = td.base().join("profiles/setup");
    std::fs::create_dir_all(
        generic_dir.join("home/proton-compat/pfx/drive_c/Program Files/Example Game/bin"),
    )
    .unwrap();
    let installed = generic_dir
        .join("home/proton-compat/pfx/drive_c/Program Files/Example Game/bin/ExampleGame.exe");
    std::fs::write(&installed, b"MZ").unwrap();
    if old_profile_dir.exists() {
        let _ = std::fs::remove_dir_all(&old_profile_dir);
    }
    {
        let entry = lib.get_mut(&setup.id).unwrap();
        entry.name = "setup".to_string();
        entry.profile = "setup".to_string();
        entry.installed_exe = Some(installed.to_string_lossy().into_owned());
    }
    lib.save().unwrap();
    drop(lib);

    let lib = open(&td);
    let entry = lib.get(&setup.id).unwrap();
    assert_eq!(entry.name, "Example Game");
    assert_eq!(entry.profile, "example-game");
    assert!(!generic_dir.exists());
    assert!(td.base().join("profiles/example-game").is_dir());
    assert!(entry
        .installed_exe
        .as_deref()
        .unwrap()
        .contains("profiles/example-game/"));
    let request = lib.play_request(entry).unwrap();
    assert_eq!(request.binds.len(), 1);
    assert_eq!(request.binds[0].dst, GAME_BIND_DST);
    assert!(request.binds[0].src.ends_with("Program Files/Example Game"));
    assert_eq!(
        request.command,
        vec![format!("{GAME_BIND_DST}/bin/ExampleGame.exe")]
    );
}

#[test]
fn graphics_compatibility_wined3d_virtual_desktop_and_gpu_env() {
    let td = TempDir::new();
    let mut lib = open(&td);
    let game = add(&mut lib, &td.exe("Old Game/OldGame.exe", 5000));
    lib.update_entry(&game.id, |entry| {
        entry.graphics_renderer = GRAPHICS_WINED3D.to_string();
        entry.window_mode = WINDOW_VIRTUAL_DESKTOP.to_string();
        entry.window_resolution = "1024x768".to_string();
        entry.gpu_preference = GPU_DISCRETE.to_string();
        entry.frame_rate_limit = 60;
        entry.launch_args = vec!["-windowed".to_string()];
    })
    .unwrap();

    // Persisted per game, not a global/default mutation.
    let lib = open(&td);
    let entry = lib.get(&game.id).unwrap();
    assert_eq!(entry.graphics_renderer, GRAPHICS_WINED3D);
    assert_eq!(entry.window_mode, WINDOW_VIRTUAL_DESKTOP);
    assert_eq!(entry.window_resolution, "1024x768");
    assert_eq!(entry.gpu_preference, GPU_DISCRETE);
    assert_eq!(entry.frame_rate_limit, 60);

    let request = lib.play_request(entry).unwrap();
    assert_eq!(
        request.command,
        vec![
            "explorer".to_string(),
            "/desktop=VaultPlay,1024x768".to_string(),
            format!(
                "Z:\\{}",
                format!("{GAME_BIND_DST}/OldGame.exe")
                    .trim_start_matches("/")
                    .replace("/", "\\")
            ),
            "-windowed".to_string(),
        ]
    );
    assert!(request
        .extra_env
        .contains(&("PROTON_USE_WINED3D".into(), "1".into())));
    assert!(request
        .extra_env
        .contains(&("__NV_PRIME_RENDER_OFFLOAD".into(), "1".into())));
    // DRI_PRIME depends on the detected discrete vendor (never set
    // for proprietary NVIDIA); covered deterministically below.
    // The frame cap is DXVK-only; WineD3D must not receive it.
    assert!(!request
        .extra_env
        .iter()
        .any(|(key, _)| key == "DXVK_FRAME_RATE"));
}

#[test]
fn graphics_compatibility_dxvk_frame_cap_and_integrated_gpu() {
    let td = TempDir::new();
    let mut lib = open(&td);
    let setup = add(&mut lib, &td.exe("Example Game/setup.exe", 102));
    lib.update_entry(&setup.id, |entry| {
        entry.graphics_renderer = GRAPHICS_DXVK.to_string();
        entry.gpu_preference = GPU_INTEGRATED.to_string();
        entry.frame_rate_limit = 30;
    })
    .unwrap();
    let entry = lib.get(&setup.id).unwrap().clone();

    let play_env = graphics_compatibility_env(&entry, true).unwrap();
    assert!(play_env.contains(&("PROTON_USE_WINED3D".into(), "0".into())));
    assert!(play_env.contains(&("PROTON_DXVK_D3D8".into(), "1".into())));
    assert!(play_env.contains(&("DXVK_FRAME_RATE".into(), "30".into())));
    assert!(play_env.contains(&("DRI_PRIME".into(), "0".into())));

    // Installers get renderer/GPU choices but no presentation cap,
    // and never the virtual-desktop wrapper.
    let install = lib.install_request(&entry).unwrap();
    assert_eq!(install.command, vec![format!("{GAME_BIND_DST}/setup.exe")]);
    assert!(!install
        .extra_env
        .iter()
        .any(|(key, _)| key == "DXVK_FRAME_RATE"));
}

#[test]
fn graphics_compatibility_validation_rejects_bad_values() {
    assert!(validate_window_resolution("1280x720").is_ok());
    assert!(validate_window_resolution("1280X720").is_ok());
    assert!(validate_window_resolution("1280*720").is_err());
    assert!(validate_window_resolution("319x720").is_err());
    assert!(validate_window_resolution("1280x4321").is_err());
    assert!(validate_graphics_compatibility(
        "vulkan",
        WINDOW_DEFAULT,
        DEFAULT_WINDOW_RESOLUTION,
        GPU_AUTO,
        0,
    )
    .is_err());
    assert!(validate_graphics_compatibility(
        GRAPHICS_AUTO,
        WINDOW_DEFAULT,
        DEFAULT_WINDOW_RESOLUTION,
        GPU_AUTO,
        1001,
    )
    .is_err());
}

#[test]
fn discrete_nvidia_env_never_sets_dri_prime() {
    let gpus = vec![
        GpuInfo {
            name: "Intel UHD Graphics".into(),
            vendor: 0x8086,
            discrete: false,
            render_node: "/dev/dri/renderD128".into(),
        },
        GpuInfo {
            name: "NVIDIA GeForce RTX 4050 Max-Q / Mobile".into(),
            vendor: 0x10de,
            discrete: true,
            render_node: "/dev/dri/renderD129".into(),
        },
    ];
    let env = gpu_preference_env(GPU_DISCRETE, &gpus);
    assert!(env.contains(&("__NV_PRIME_RENDER_OFFLOAD".into(), "1".into())));
    assert!(env.contains(&("__GLX_VENDOR_LIBRARY_NAME".into(), "nvidia".into())));
    assert!(!env.iter().any(|(key, _)| key == "DRI_PRIME"));
    let amd = vec![GpuInfo {
        name: "AMD Radeon RX 6900 XT".into(),
        vendor: 0x1002,
        discrete: true,
        render_node: "/dev/dri/renderD129".into(),
    }];
    assert!(gpu_preference_env(GPU_DISCRETE, &amd).contains(&("DRI_PRIME".into(), "1".into())));
}

#[test]
fn legacy_preset_and_per_game_proton_override_persist() {
    let td = TempDir::new();
    let mut lib = open(&td);
    let game = add(&mut lib, &td.exe("Legacy Game/Legacy.exe", 5000));
    lib.update_entry(&game.id, |entry| {
        apply_legacy_compatibility(entry, true);
        entry.proton_dir = Some("/opt/proton/GE-Proton9-20".to_string());
    })
    .unwrap();

    let lib = open(&td);
    let entry = lib.get(&game.id).unwrap();
    assert_eq!(entry.graphics_renderer, GRAPHICS_DXVK);
    assert_eq!(entry.window_mode, WINDOW_CONTAINED);
    assert_eq!(entry.window_resolution, "1024x768");
    assert_eq!(entry.gpu_preference, GPU_INTEGRATED);
    assert_eq!(entry.frame_rate_limit, 30);
    assert_eq!(
        entry.proton_dir.as_deref(),
        Some("/opt/proton/GE-Proton9-20")
    );

    let request = lib.play_request(entry).unwrap();
    assert_eq!(request.window_mode, WINDOW_CONTAINED);
    assert_eq!(request.window_resolution, "1024x768");
    assert_eq!(request.command, vec![format!("{GAME_BIND_DST}/Legacy.exe")]);
    assert!(request
        .extra_env
        .contains(&("DXVK_FRAME_RATE".into(), "30".into())));
    assert!(request
        .extra_env
        .contains(&("__VK_LAYER_NV_optimus".into(), "non_NVIDIA_only".into())));

    // Discrete-only hosts must not be forced onto a nonexistent
    // integrated GPU, and relative Proton paths are rejected.
    let mut discrete_only = entry.clone();
    apply_legacy_compatibility(&mut discrete_only, false);
    assert_eq!(discrete_only.gpu_preference, GPU_AUTO);
    assert!(validate_proton_dir(Some("relative/Proton")).is_err());
    assert_eq!(validate_proton_dir(Some("  ")).unwrap(), None);
}

#[test]
fn network_off_survives_save_reload_and_contradictions_rejected() {
    // Settings off (explicitly chosen after being on) round-trips:
    // the old parse dropped network_mode into `extra`, resurrecting
    // the LAN default on reload.
    let td = TempDir::new();
    let mut lib = open(&td);
    lib.settings.set_network_default("lan");
    lib.save().unwrap();
    let mut lib = open(&td);
    assert!(lib.settings.net);
    assert_eq!(lib.settings.network_mode, "lan");
    lib.settings.set_network_default("off");
    let game = add(&mut lib, &td.exe("Off Game/game.exe", 5000));
    assert_eq!(game.network_mode, "off");
    lib.save().unwrap();
    let saved: Value =
        serde_json::from_slice(&std::fs::read(td.base().join("library.json")).unwrap()).unwrap();
    assert_eq!(saved["settings"]["net"], false);
    assert_eq!(saved["settings"]["network_mode"], "off");
    assert_eq!(saved["entries"][0]["net"], false);
    assert_eq!(saved["entries"][0]["network_mode"], "off");
    let lib = open(&td);
    assert!(!lib.settings.net);
    assert_eq!(lib.settings.network_mode, "off");
    let entry = lib.get(&game.id).unwrap();
    assert!(!entry.net);
    assert_eq!(entry.network_mode, "off");
    assert!(!lib.play_request(entry).unwrap().net);

    // Contradictory entry pair: quarantined, not guessed.
    // Contradictory settings pair: reset to off with a notice.
    // Unknown mode: quarantined. Legacy net-only still derives.
    let td = TempDir::new();
    std::fs::create_dir_all(td.base()).unwrap();
    let data = serde_json::json!({
        "schema_version": 2,
        "entries": [
            {"id": "contra", "name": "Contra", "profile": "contra",
             "source_exe": "/g/contra/game.exe", "kind": "game",
             "net": true, "network_mode": "off"},
            {"id": "contra2", "name": "Contra2", "profile": "contra2",
             "source_exe": "/g/contra2/game.exe", "kind": "game",
             "net": false, "network_mode": "room"},
            {"id": "bogus", "name": "Bogus", "profile": "bogus",
             "source_exe": "/g/bogus/game.exe", "kind": "game",
             "net": true, "network_mode": "banana"},
            {"id": "legacy", "name": "Legacy", "profile": "legacy",
             "source_exe": "/g/legacy/game.exe", "kind": "game",
             "net": true},
            {"id": "mode-only", "name": "ModeOnly", "profile": "mode-only",
             "source_exe": "/g/mode/game.exe", "kind": "game",
             "network_mode": "off"}
        ],
        "profiles": [{"id": "default", "name": "Default"}],
        "active_profile": "default",
        "settings": {"net": true, "network_mode": "off"}
    });
    std::fs::write(
        td.base().join("library.json"),
        serde_json::to_vec(&data).unwrap(),
    )
    .unwrap();
    let lib = open(&td);
    let ids: Vec<&str> = lib.entries.iter().map(|e| e.id.as_str()).collect();
    assert_eq!(ids, ["legacy", "mode-only"], "notices: {:?}", lib.notices);
    assert_eq!(lib.get("legacy").unwrap().network_mode, "lan");
    assert!(lib.get("legacy").unwrap().net);
    assert!(!lib.get("mode-only").unwrap().net);
    assert!(!lib.settings.net);
    assert_eq!(lib.settings.network_mode, "off");
    assert!(
        lib.notices.iter().any(|n| n.contains("contradictory")),
        "{:?}",
        lib.notices
    );

    // In-memory contradiction cannot be saved either.
    let td = TempDir::new();
    let mut lib = open(&td);
    let game = add(&mut lib, &td.exe("Save Game/game.exe", 5000));
    lib.get_mut(&game.id).unwrap().net = true; // mode stays "off"
    assert!(lib.save().is_err());
}
