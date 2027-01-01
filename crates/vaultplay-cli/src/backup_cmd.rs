//! Split from the former single file; see the parent module.

use super::{base_dir, die, expand_user, Library, PathBuf};

pub(crate) fn cmd_backup(args: &[String]) -> i32 {
    let usage = "usage: sandbox backup export DEST [--game ID] | sandbox backup import SRC";
    let Some((action, rest)) = args.split_first() else {
        die(usage);
    };
    match action.as_str() {
        "export" => {
            let mut dest: Option<PathBuf> = None;
            let mut game: Option<String> = None;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--game" => {
                        i += 1;
                        game = Some(rest.get(i).cloned().unwrap_or_else(|| die(usage)));
                    }
                    other if other.starts_with("--game=") => {
                        game = Some(other["--game=".len()..].to_string());
                    }
                    other if !other.starts_with('-') && dest.is_none() => {
                        dest = Some(expand_user(other));
                    }
                    _ => die(usage),
                }
                i += 1;
            }
            let dest = dest.unwrap_or_else(|| die(usage));
            let lib = Library::open(base_dir()).unwrap_or_else(|e| die(&e.to_string()));
            match lib.export_backup(&dest, game.as_deref()) {
                Ok(report) => {
                    println!(
                        "backup exported to {} ({} game(s), {} file(s), {} byte(s))",
                        report.path.display(),
                        report.entries,
                        report.files,
                        report.bytes
                    );
                    for warning in &report.warnings {
                        eprintln!("warning: {warning}");
                    }
                    0
                }
                Err(e) => die(&e.to_string()),
            }
        }
        "import" => {
            let [src] = rest else { die(usage) };
            let mut lib = Library::open(base_dir()).unwrap_or_else(|e| die(&e.to_string()));
            match lib.import_backup(&expand_user(src)) {
                Ok(report) => {
                    println!(
                        "backup imported: {} game(s) added, {} already in the library and left untouched",
                        report.entries, report.skipped_entries
                    );
                    for warning in &report.warnings {
                        eprintln!("warning: {warning}");
                    }
                    0
                }
                Err(e) => die(&e.to_string()),
            }
        }
        "--help" | "-h" | "help" => {
            println!("{usage}");
            println!("Export copies the library, covers and per-game saves/settings; the installed game itself is not copied. Import merges and never overwrites existing games.");
            0
        }
        _ => die(usage),
    }
}
