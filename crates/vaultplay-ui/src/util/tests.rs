use super::*;

#[test]
fn chunk_rows_respects_columns_and_clamps_zero() {
    let items: Vec<i32> = (0..7).collect();
    assert_eq!(
        chunk_rows(&items, 3),
        vec![vec![0, 1, 2], vec![3, 4, 5], vec![6]]
    );
    assert_eq!(chunk_rows(&items, 0).len(), 7);
    assert!(chunk_rows::<i32>(&[], 4).is_empty());
}

#[test]
fn columns_grow_with_width_and_clamp() {
    assert_eq!(columns_for_width(0.0), 1);
    assert_eq!(columns_for_width(800.0), 3);
    assert_eq!(columns_for_width(1280.0), 5);
    assert_eq!(columns_for_width(100_000.0), 8);
    assert_eq!(columns_for_width(f32::NAN), 1);
}

#[test]
fn profile_columns_wrap_without_overflow() {
    assert_eq!(profile_columns_for_width(760.0), 3);
    assert_eq!(profile_columns_for_width(100.0), 1);
}

#[test]
fn log_buffer_caps_and_rebuilds_text() {
    let mut log = LogBuffer::with_cap(3);
    assert!(!log.push_batch(&["a".into(), "b".into()]));
    assert_eq!(log.text(), "a\nb\n");
    assert!(log.push_batch(&["c".into(), "d".into(), "e".into()]));
    assert_eq!(log.line_count(), 3);
    assert_eq!(log.text(), "c\nd\ne\n");
    log.clear();
    assert_eq!(log.line_count(), 0);
    assert_eq!(log.text(), "");
}

#[test]
fn execution_log_capture_helpers() {
    assert_eq!(
        execution_error_lines("bind failed\nsource missing"),
        vec!["error: bind failed", "       source missing"]
    );

    let mut pending = Vec::new();
    assert_eq!(
        decode_utf8_chunk(&mut pending, "olá".as_bytes(), false),
        "olá"
    );
    let bytes = "ação".as_bytes();
    assert_eq!(decode_utf8_chunk(&mut pending, &bytes[..2], false), "a");
    assert_eq!(decode_utf8_chunk(&mut pending, &bytes[2..], true), "ção");

    let mut assembler = LogLineAssembler::default();
    assert_eq!(
        assembler.push_chunk("out one\n\npartial"),
        vec!["out one", ""]
    );
    assert_eq!(
        assembler.push_chunk(" line\r\nlast without newline"),
        vec!["partial line"]
    );
    assert_eq!(assembler.finish().as_deref(), Some("last without newline"));
    assert_eq!(assembler.finish(), None);
}

#[test]
fn playtime_formats() {
    assert_eq!(format_playtime(0), "0m");
    assert_eq!(format_playtime(59), "0m");
    assert_eq!(format_playtime(42 * 60), "42m");
    assert_eq!(format_playtime(3 * 3600 + 1800), "3.5h");
    assert_eq!(format_playtime(4 * 3600), "4h");
    assert_eq!(format_playtime(150 * 3600), "150h");
}

#[test]
fn elapsed_formats() {
    assert_eq!(format_elapsed(7), "0:07");
    assert_eq!(format_elapsed(754), "12:34");
    assert_eq!(format_elapsed(3723), "1:02:03");
}

#[test]
fn ago_formats() {
    let now = 1_800_000_000;
    assert_eq!(format_ago(now, 0), "Never");
    assert_eq!(format_ago(now, now - 30), "Just now");
    assert_eq!(format_ago(now, now - 120), "2 minutes ago");
    assert_eq!(format_ago(now, now - 3600), "1 hour ago");
    assert_eq!(format_ago(now, now - 86_400), "Yesterday");
    assert_eq!(format_ago(now, now - 86_400 * 10), "10 days ago");
    assert_eq!(format_ago(now, now - 86_400 * 400), "1 year ago");
}

#[test]
fn size_formats() {
    assert_eq!(format_size(512), "512 B");
    assert_eq!(format_size(812 * 1024), "812 KB");
    assert_eq!(format_size(4_400_000), "4.2 MB");
}

#[test]
fn ansi_is_stripped_and_cr_keeps_last_segment() {
    assert_eq!(strip_ansi("\u{1b}[31mred\u{1b}[0m plain"), "red plain");
    assert_eq!(strip_ansi("10%\r20%\r100%"), "100%");
    assert_eq!(strip_ansi("no escapes"), "no escapes");
}

#[test]
fn derive_name_from_exe() {
    assert_eq!(derive_name(Path::new("/x/SimCity_setup.exe")), "SimCity");
    assert_eq!(derive_name(Path::new("/x/my-game.exe")), "my game");
    assert_eq!(derive_name(Path::new("/x/My Game/setup.exe")), "My Game");
    assert_eq!(
        derive_name(Path::new("/x/My Game/installer.exe")),
        "My Game"
    );
    assert_eq!(derive_name(Path::new("/setup.exe")), "setup");
    assert_eq!(derive_name(Path::new("/x/.exe")), "Untitled");
}

#[test]
fn installed_name_and_browse_dir_use_program_files() {
    let installed = Path::new(
        "/base/profiles/mw/home/proton-compat/pfx/drive_c/Program Files/Need for Speed Most Wanted 2005/speed.exe",
    );
    assert_eq!(
        derive_installed_name(installed),
        "Need for Speed Most Wanted 2005"
    );
    assert_eq!(
        derive_installed_name(Path::new(
            "/base/profiles/x/home/proton-compat/pfx/drive_c/Program Files (x86)/My_Game/bin/launcher.exe"
        )),
        "My Game"
    );
    assert_eq!(
        derive_installed_name(Path::new("/base/profiles/x/work/CoolGame.exe")),
        "CoolGame"
    );
    assert!(installed_name_replaces_source(
        "setup",
        "MWanted05",
        Path::new("/downloads/MWanted05/setup.exe")
    ));
    assert!(!installed_name_replaces_source(
        "setup",
        "My Custom Name",
        Path::new("/downloads/MWanted05/setup.exe")
    ));
    assert!(!installed_name_replaces_source(
        "game",
        "MWanted05",
        Path::new("/downloads/MWanted05/setup.exe")
    ));

    let profile =
        std::env::temp_dir().join(format!("vaultplay-browse-start-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&profile);
    let game_dir = profile.join("home/proton-compat/pfx/drive_c/Program Files (x86)/Example Game");
    std::fs::create_dir_all(&game_dir).unwrap();
    std::fs::create_dir_all(profile.join("home/proton-compat/pfx/drive_c/Program Files")).unwrap();
    assert_eq!(
        installed_browse_start_dir(&profile, None),
        profile.join("home/proton-compat/pfx/drive_c/Program Files (x86)")
    );
    let exe = game_dir.join("ExampleGame.exe");
    std::fs::write(&exe, b"MZ").unwrap();
    assert_eq!(installed_browse_start_dir(&profile, Some(&exe)), game_dir);
    let _ = std::fs::remove_dir_all(&profile);
}

#[test]
fn error_classification() {
    assert_eq!(classify_error("entry already in library"), "duplicate");
    assert_eq!(classify_error("Permission denied"), "permission");
    assert_eq!(classify_error("Proton not found"), "proton");
    assert_eq!(classify_error("boom"), "generic");
}

#[test]
fn args_parse() {
    assert_eq!(
        parse_args(Vec::<&str>::new()),
        ArgsAction::Run { home: None }
    );
    assert_eq!(parse_args(["--version"]), ArgsAction::Version);
    assert_eq!(parse_args(["--help"]), ArgsAction::Help);
    assert_eq!(
        parse_args(["--home", "/tmp/vp"]),
        ArgsAction::Run {
            home: Some(PathBuf::from("/tmp/vp"))
        }
    );
    assert_eq!(
        parse_args(["--home=/tmp/vp"]),
        ArgsAction::Run {
            home: Some(PathBuf::from("/tmp/vp"))
        }
    );
    assert!(matches!(parse_args(["--home"]), ArgsAction::Error(_)));
    assert!(matches!(parse_args(["--nope"]), ArgsAction::Error(_)));
    assert!(matches!(parse_args(["game.exe"]), ArgsAction::Error(_)));
}

#[test]
fn profile_columns_match_chip_width_at_1280() {
    // 1280 window - 240 sidebar = 1040 content; 4 profiles + the
    // New Profile chip (5 x 184 + 4 x 12 = 968) fit one row.
    assert_eq!(profile_columns_for_width(1040.0), 5);
}

#[test]
fn dialog_focus_trap_sequences() {
    assert_eq!(
        dialog_focus_sequence(1, false, 0, true),
        vec![1, 3, 4, 6, 7, 0]
    );
    assert_eq!(
        dialog_focus_sequence(1, true, 0, false),
        vec![1, 3, 4, 5, 6, 0]
    );
    assert_eq!(dialog_focus_sequence(6, false, 0, true), vec![6, 7, 0]);
    assert_eq!(
        dialog_focus_sequence(8, false, 3, true),
        vec![8, 9, 10, 6, 7, 0]
    );
    assert_eq!(dialog_focus_sequence(8, false, 0, true), vec![8, 6, 0]);
    assert_eq!(dialog_focus_sequence(11, false, 0, true), vec![8, 9, 10, 0]);
    assert_eq!(dialog_initial_slot(1, 0), 1);
    assert_eq!(dialog_initial_slot(6, 0), 6);
    assert_eq!(dialog_initial_slot(10, 0), 6);
    assert_eq!(dialog_initial_slot(8, 2), 8);
    let seq = dialog_focus_sequence(6, false, 0, true);
    assert_eq!(next_focus_slot(&seq, 6, false), 7);
    assert_eq!(next_focus_slot(&seq, 0, false), 6);
    assert_eq!(next_focus_slot(&seq, 6, true), 0);
    assert_eq!(next_focus_slot(&seq, 99, false), 6);
    assert!(dialog_must_queue(1));
    assert!(!dialog_must_queue(0));
    assert!(close_blockers(InflightWork::default()).is_empty());
    let blockers = close_blockers(InflightWork {
        backup: true,
        redist_download: true,
        ..InflightWork::default()
    });
    assert_eq!(blockers.len(), 2);
    assert!(async_may_close_dialog(16, 16));
    assert!(!async_may_close_dialog(1, 16));
    assert!(!async_may_close_dialog(0, 16));
}

#[test]
fn banner_queue_never_loses_errors() {
    let mut b = BannerQueue::new();
    b.push("saved", false, false);
    b.push("boom", true, false); // error preempts info
    assert_eq!(b.current(), Some(("boom", true)));
    b.push("done", false, false); // info queues behind error
    assert_eq!(b.current(), Some(("boom", true)));
    b.push("done", false, false); // duplicate ignored
    assert_eq!(b.queued_count(), 1);
    b.dismiss(false);
    assert_eq!(b.current(), Some(("done", false)));
    // While a modal is open, banners queue instead of showing.
    b.push("behind modal", true, true);
    assert_eq!(b.current(), Some(("done", false)));
    b.unblock(); // queued error preempts visible info
    assert_eq!(b.current(), Some(("behind modal", true)));
    b.dismiss(true);
    assert_eq!(b.current(), None);
}

#[test]
fn grid_scroll_keeps_selection_visible() {
    // Row 5 (top 500) below a 300px viewport at offset 0.
    assert_eq!(grid_scroll_offset(5, 100.0, 300.0, 0.0), -300.0);
    // Row 0 above a viewport scrolled to -300.
    assert_eq!(grid_scroll_offset(0, 100.0, 300.0, -300.0), 0.0);
    // Already visible: no movement.
    assert_eq!(grid_scroll_offset(1, 100.0, 300.0, 0.0), 0.0);
    assert_eq!(grid_scroll_offset(2, 100.0, 0.0, -50.0), -50.0);
}

#[test]
fn search_status_and_misc_helpers() {
    assert!(extra_search_match("gaming", "Gaming", "Installed"));
    assert!(extra_search_match("installed", "Gaming", "Installed"));
    assert!(!extra_search_match("gaming ready", "Gaming", "Installed"));
    assert!(!extra_search_match("", "Gaming", "Installed"));
    assert_eq!(display_status("Ready", false, false), "Source missing");
    assert_eq!(display_status("Ready", true, false), "Ready");
    assert_eq!(display_status("Installed", false, true), "Installed");
    assert!(any_exe(&[PathBuf::from("a.txt"), PathBuf::from("b.EXE")]));
    assert!(!any_exe(&[PathBuf::from("a.txt")]));
    assert!(is_supported_cover_ext("PNG"));
    assert!(!is_supported_cover_ext("bmp"));
    assert_eq!(items_label(1), "1 item");
    assert_eq!(items_label(3), "3 items");
    assert!(add_defaults_info(true, "400%", "8G").contains("network ON"));
    assert!(add_defaults_info(false, "400%", "8G").contains("network off"));
    assert_eq!(source_folder("/games/doom/doom.exe"), "/games/doom");
    assert_eq!(
        limit_error_is_cpu("CPU limit must look like 400%"),
        Some(true)
    );
    assert_eq!(
        limit_error_is_cpu("RAM limit must look like 8G"),
        Some(false)
    );
    assert_eq!(limit_error_is_cpu("other"), None);
    assert!(activation_allowed(1000, None, 300));
    assert!(!activation_allowed(1100, Some(1000), 300));
    assert!(activation_allowed(1400, Some(1000), 300));
}

#[test]
fn markdown_blocks_split_headings_lists_code_and_breaks() {
    let markdown = "# Changelog\r\n\r\n## Unreleased\r\n\r\n- Add **Use max** for `CPU`\r\n  wrapped list item\r\n- Second item\r\n\r\nParagraph with a hard break  \r\nnext line.\r\n\r\n```sh\r\nsandbox run --proton\r\n  -- /work/game.exe\r\n```\r\n\r\n---\r\n\r\n### `0.2.0` — [notes](https://example.invalid)\r\n";
    assert_eq!(
        parse_markdown_blocks(markdown),
        vec![
            MarkdownBlock::Heading {
                level: 1,
                text: "Changelog".to_string(),
            },
            MarkdownBlock::Heading {
                level: 2,
                text: "Unreleased".to_string(),
            },
            MarkdownBlock::Body(
                "- Add **Use max** for `CPU` wrapped list item\n- Second item\n\nParagraph with a hard break  \nnext line."
                    .to_string(),
            ),
            MarkdownBlock::Code(
                "sandbox run --proton\n  -- /work/game.exe".to_string(),
            ),
            MarkdownBlock::Rule,
            MarkdownBlock::Heading {
                level: 3,
                text: "0.2.0 — notes".to_string(),
            },
        ]
    );
}

#[test]
fn markdown_blocks_handle_setext_unclosed_fence_and_hash_text() {
    assert_eq!(
        parse_markdown_blocks(
            "Release notes\n=============\n\n#not-a-heading\n\n~~~\ncode\n# still code"
        ),
        vec![
            MarkdownBlock::Heading {
                level: 1,
                text: "Release notes".to_string(),
            },
            MarkdownBlock::Body("#not-a-heading".to_string()),
            MarkdownBlock::Code("code\n# still code".to_string()),
        ]
    );
}

#[test]
fn exe_extension_check() {
    assert!(is_exe(Path::new("a/b.EXE")));
    assert!(!is_exe(Path::new("a/b.dll")));
    assert!(!is_exe(Path::new("a/exe")));
}
