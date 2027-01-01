use super::*;

fn parse(args: &[&str]) -> Result<(RunArgs, Vec<String>), String> {
    let owned: Vec<String> = args.iter().map(|s| s.to_string()).collect();
    parse_run_args(&owned)
}

#[test]
fn boolean_flags_parse_inline_values() {
    // Every boolean: bare = true, =false really off, =true on,
    // garbage is an error (never silently on).
    for flag in [
        "--net",
        "--gui",
        "--audio",
        "--input",
        "--proton",
        "--print-cmd",
    ] {
        let get = |opts: &RunArgs| match flag {
            "--net" => opts.net,
            "--gui" => opts.gui,
            "--audio" => opts.audio,
            "--input" => opts.input,
            "--proton" => opts.proton,
            _ => opts.print_cmd,
        };
        let (opts, _) = parse(&[flag]).expect("bare flag");
        assert!(get(&opts), "{flag} bare must be true");
        let (opts, _) = parse(&[&format!("{flag}=false")]).expect("=false");
        assert!(!get(&opts), "{flag}=false must be false");
        let (opts, _) = parse(&[&format!("{flag}=true")]).expect("=true");
        assert!(get(&opts), "{flag}=true must be true");
        let (opts, _) = parse(&[&format!("{flag}=0")]).expect("=0");
        assert!(!get(&opts), "{flag}=0 must be false");
        assert!(
            parse(&[&format!("{flag}=maybe")]).is_err(),
            "{flag}=maybe must error"
        );
        assert!(parse(&[&format!("{flag}=")]).is_err(), "{flag}= must error");
    }
    // --net=false after --net turns it back off.
    let (opts, _) = parse(&["--net", "--net=false"]).expect("toggle");
    assert!(!opts.net);
}

#[test]
fn parser_values_and_command_split() {
    let (opts, cmd) = parse(&[
        "--name=game",
        "--cpu",
        "50%",
        "--mem=512M",
        "--pids",
        "64",
        "--env",
        "DXVK_HUD=1",
        "--",
        "/bin/echo",
        "--net",
    ])
    .expect("parse");
    assert_eq!(opts.name, "game");
    assert_eq!(opts.cpu.as_deref(), Some("50%"));
    assert_eq!(opts.mem.as_deref(), Some("512M"));
    assert_eq!(opts.pids, Some(64));
    assert_eq!(opts.env, vec![("DXVK_HUD".to_string(), "1".to_string())]);
    assert_eq!(cmd, vec!["/bin/echo".to_string(), "--net".to_string()]);
    assert!(!opts.net, "command args are not options");
    assert!(parse(&["--bogus"]).is_err());
    assert!(parse(&["--pids", "many"]).is_err());
    assert!(parse(&["--mount=/x"]).is_err());
}

#[test]
fn defaults_differ_for_proton() {
    let (opts, _) = parse(&[]).expect("defaults");
    assert_eq!(
        run_defaults(&opts),
        ("200%".to_string(), "4G".to_string(), 512)
    );
    let (opts, _) = parse(&["--proton"]).expect("proton defaults");
    assert_eq!(
        run_defaults(&opts),
        ("400%".to_string(), "8G".to_string(), 1024)
    );
    let (opts, _) = parse(&["--proton", "--mem=2G"]).expect("explicit wins");
    assert_eq!(run_defaults(&opts).1, "2G");
}

#[test]
fn shell_quote_escapes_for_display() {
    assert_eq!(shell_quote("/usr/bin/bwrap"), "/usr/bin/bwrap");
    assert_eq!(shell_quote("CPUQuota=200%"), "CPUQuota=200%");
    assert_eq!(shell_quote(""), "''");
    assert_eq!(shell_quote("a b"), "'a b'");
    assert_eq!(shell_quote("a'b"), "'a'\\''b'");
    assert_eq!(shell_quote("$(rm -rf /)"), "'$(rm -rf /)'");
}

#[test]
fn print_cmd_note_names_profile_skeleton() {
    let note = print_cmd_note(Path::new("/base"), "game");
    assert!(note.contains("/base/profiles/game"), "{note}");
    assert!(note.contains("presupposes"), "{note}");
}
