//! Split from the former single file; see the parent module.

use super::PathBuf;

/// Held-key repeat guard for activations that must fire once.
#[cfg(test)]
pub fn activation_allowed(now_ms: u128, last_ms: Option<u128>, window_ms: u128) -> bool {
    match last_ms {
        None => true,
        Some(last) => now_ms.saturating_sub(last) >= window_ms,
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum ArgsAction {
    Run { home: Option<PathBuf> },
    Version,
    Help,
    Error(String),
}

pub const USAGE: &str = "\
VaultPlay — isolated game library for Linux

Usage: vaultplay [--home DIR]

Options:
  --home DIR   Use DIR as the VaultPlay data directory
               (default: ~/.local/share/sandbox-manager)
  --version    Print the version and exit
  --help       Print this help and exit";

/// Parse process arguments (without argv[0]). Unknown arguments are a
/// hard error so a typo never silently opens the wrong library.
pub fn parse_args<I, S>(args: I) -> ArgsAction
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut home: Option<PathBuf> = None;
    let mut iter = args.into_iter();
    while let Some(arg) = iter.next() {
        let arg = arg.as_ref();
        match arg {
            "--version" | "-V" => return ArgsAction::Version,
            "--help" | "-h" => return ArgsAction::Help,
            "--home" => match iter.next() {
                Some(dir) => {
                    let dir = dir.as_ref();
                    if dir.is_empty() || dir.starts_with("--") {
                        return ArgsAction::Error("--home needs a directory argument".to_string());
                    }
                    if home.is_some() {
                        return ArgsAction::Error("--home given twice".to_string());
                    }
                    home = Some(PathBuf::from(dir));
                }
                None => return ArgsAction::Error("--home needs a directory argument".to_string()),
            },
            other => {
                if let Some(dir) = other.strip_prefix("--home=") {
                    if dir.is_empty() {
                        return ArgsAction::Error("--home needs a directory argument".to_string());
                    }
                    if home.is_some() {
                        return ArgsAction::Error("--home given twice".to_string());
                    }
                    home = Some(PathBuf::from(dir));
                } else {
                    return ArgsAction::Error(format!("unknown argument: {other}"));
                }
            }
        }
    }
    ArgsAction::Run { home }
}
