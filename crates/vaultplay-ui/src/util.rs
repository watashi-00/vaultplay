//! Pure helpers for the VaultPlay UI. Everything here is unit-tested and
//! free of Slint/core/exec types so it can be verified without a display.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};

/// Maximum number of lines kept in the execution log view.
pub const LOG_CAP_LINES: usize = 20_000;

/// Split `items` into rows of at most `columns` elements. `columns` is
/// clamped to at least 1 so a zero-width layout callback cannot panic.
pub fn chunk_rows<T: Clone>(items: &[T], columns: usize) -> Vec<Vec<T>> {
    let columns = columns.max(1);
    items.chunks(columns).map(|c| c.to_vec()).collect()
}

/// Number of grid columns that fit in `width` logical pixels, given the
/// fixed card width and the spacing/padding used by the library layout.
pub fn columns_for_width(width: f32) -> usize {
    const CARD: f32 = 204.0;
    const GAP: f32 = 16.0;
    const PADDING: f32 = 48.0; // 24px on each side of the content area
    if !width.is_finite() || width <= PADDING {
        return 1;
    }
    let usable = width - PADDING;
    let cols = ((usable + GAP) / (CARD + GAP)).floor();
    if cols < 1.0 {
        1
    } else if cols > 8.0 {
        8
    } else {
        cols as usize
    }
}

/// Number of profile chips per wrapped row for the given content width.
pub fn profile_columns_for_width(width: f32) -> usize {
    // Must match ProfileChip width in main.slint (184px) + 12px gap.
    const CHIP: f32 = 184.0;
    const GAP: f32 = 12.0;
    const PADDING: f32 = 48.0;
    if !width.is_finite() || width <= PADDING {
        return 1;
    }
    let usable = width - PADDING;
    let cols = ((usable + GAP) / (CHIP + GAP)).floor();
    if cols < 1.0 {
        1
    } else if cols > 6.0 {
        6
    } else {
        cols as usize
    }
}

/// Bounded execution log. Keeps at most [`LOG_CAP_LINES`] lines and a
/// mirrored text buffer so the UI does not re-join on every batch.
pub struct LogBuffer {
    lines: VecDeque<String>,
    text: String,
    cap: usize,
}

impl Default for LogBuffer {
    fn default() -> Self {
        Self::new()
    }
}

impl LogBuffer {
    pub fn new() -> Self {
        Self::with_cap(LOG_CAP_LINES)
    }

    pub fn with_cap(cap: usize) -> Self {
        LogBuffer {
            lines: VecDeque::new(),
            text: String::new(),
            cap: cap.max(1),
        }
    }

    pub fn clear(&mut self) {
        self.lines.clear();
        self.text.clear();
    }

    pub fn line_count(&self) -> usize {
        self.lines.len()
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// Append a batch of lines (without trailing newlines). Returns true
    /// when old lines were evicted and the text buffer was rebuilt.
    pub fn push_batch(&mut self, batch: &[String]) -> bool {
        let mut evicted = false;
        for line in batch {
            self.lines.push_back(line.clone());
            self.text.push_str(line);
            self.text.push('\n');
            while self.lines.len() > self.cap {
                self.lines.pop_front();
                evicted = true;
            }
        }
        if evicted {
            self.text.clear();
            for line in &self.lines {
                self.text.push_str(line);
                self.text.push('\n');
            }
        }
        evicted
    }
}

/// Human playtime: `0m`, `42m`, `3.5h`, `120h`.
pub fn format_playtime(seconds: u64) -> String {
    if seconds < 3600 {
        format!("{}m", seconds / 60)
    } else {
        let hours = seconds as f64 / 3600.0;
        if hours >= 100.0 {
            format!("{}h", hours.round() as u64)
        } else {
            let s = format!("{hours:.1}");
            let s = s.strip_suffix(".0").unwrap_or(&s);
            format!("{s}h")
        }
    }
}

/// Elapsed run time for the busy indicator: `0:07`, `12:34`, `1:02:03`.
pub fn format_elapsed(seconds: u64) -> String {
    let h = seconds / 3600;
    let m = (seconds % 3600) / 60;
    let s = seconds % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// Relative last-run label. `now` and `then` are unix seconds; `then <= 0`
/// means "never".
pub fn format_ago(now: i64, then: i64) -> String {
    if then <= 0 {
        return "Never".to_string();
    }
    let diff = now.saturating_sub(then);
    if diff < 60 {
        "Just now".to_string()
    } else if diff < 3600 {
        let m = diff / 60;
        if m == 1 {
            "1 minute ago".to_string()
        } else {
            format!("{m} minutes ago")
        }
    } else if diff < 86_400 {
        let h = diff / 3600;
        if h == 1 {
            "1 hour ago".to_string()
        } else {
            format!("{h} hours ago")
        }
    } else if diff < 86_400 * 30 {
        let d = diff / 86_400;
        if d == 1 {
            "Yesterday".to_string()
        } else {
            format!("{d} days ago")
        }
    } else if diff < 86_400 * 365 {
        let mo = diff / (86_400 * 30);
        if mo == 1 {
            "1 month ago".to_string()
        } else {
            format!("{mo} months ago")
        }
    } else {
        let y = diff / (86_400 * 365);
        if y == 1 {
            "1 year ago".to_string()
        } else {
            format!("{y} years ago")
        }
    }
}

/// File size for the executable chooser: `812 KB`, `4.2 MB`, `1.1 GB`.
pub fn format_size(bytes: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = 1024 * KB;
    const GB: u64 = 1024 * MB;
    if bytes < KB {
        format!("{bytes} B")
    } else if bytes < MB {
        format!("{} KB", bytes / KB)
    } else if bytes < GB {
        format!("{:.1} MB", bytes as f64 / MB as f64)
    } else {
        format!("{:.1} GB", bytes as f64 / GB as f64)
    }
}

/// Textual spinner frame for the busy state (no animated widget needed).
pub fn spinner_frame(tick: u64) -> &'static str {
    const FRAMES: [&str; 4] = ["|", "/", "-", "\\"];
    FRAMES[(tick % 4) as usize]
}

/// Strip ANSI CSI escape sequences from a log line. Installer output is
/// untrusted; the log view renders plain text only.
pub fn strip_ansi(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            match chars.peek() {
                Some('[') => {
                    chars.next();
                    // Consume until the final byte of the CSI sequence.
                    for n in chars.by_ref() {
                        if ('\u{40}'..='\u{7e}').contains(&n) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    chars.next();
                    // OSC: consume until BEL or ST (ESC \).
                    let mut prev = '\0';
                    for n in chars.by_ref() {
                        if n == '\u{7}' || (prev == '\u{1b}' && n == '\\') {
                            break;
                        }
                        prev = n;
                    }
                }
                _ => {
                    // Single-character escape: drop the next char too.
                    chars.next();
                }
            }
        } else if c == '\r' {
            // Carriage returns from progress bars: keep only the last
            // segment, which is what a terminal would show.
            out.clear();
        } else if c != '\u{7}' {
            out.push(c);
        }
    }
    out
}

/// Derive a display name from an executable path: file stem with `_`/`-`
/// turned into spaces and common setup suffixes trimmed.
pub fn derive_name(path: &Path) -> String {
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut name = stem.replace(['_', '-'], " ");
    for suffix in [" setup", " Setup", " installer", " Installer", " install"] {
        if let Some(trimmed) = name.strip_suffix(suffix) {
            if !trimmed.trim().is_empty() {
                name = trimmed.to_string();
            }
            break;
        }
    }
    let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
    if name.is_empty() || name == ".exe" {
        "Untitled".to_string()
    } else {
        name
    }
}

pub fn is_exe(path: &Path) -> bool {
    path.extension()
        .map(|e| e.eq_ignore_ascii_case("exe"))
        .unwrap_or(false)
}

/// Coarse classification of an error message for banner styling/copy.
/// The original message is always shown; this only picks the prefix.
pub fn classify_error(message: &str) -> &'static str {
    let m = message.to_ascii_lowercase();
    if m.contains("already") && (m.contains("library") || m.contains("exists")) {
        "duplicate"
    } else if m.contains("permission") || m.contains("denied") || m.contains("read-only") {
        "permission"
    } else if m.contains("proton") {
        "proton"
    } else if m.contains("not found") || m.contains("no such") || m.contains("missing") {
        "missing"
    } else if m.contains("running") {
        "running"
    } else if m.contains("invalid") || m.contains("must be") || m.contains("expected") {
        "validation"
    } else {
        "generic"
    }
}

pub fn error_prefix(message: &str) -> &'static str {
    match classify_error(message) {
        "duplicate" => "Already in your library",
        "permission" => "Permission problem",
        "missing" => "Something is missing",
        "running" => "Still running",
        "proton" => "Proton problem",
        "validation" => "Check the value",
        _ => "Something went wrong",
    }
}

// ---------------------------------------------------------------------
// Dialog focus trap (pure slot arithmetic; main.slint binds each slot
// to one focusable element, app.rs owns the current slot + token).
// Slots: 0 close-X, 1 name, 2 description, 3 profile combo,
// 4 category combo, 5 acknowledgement, 6 cancel/close, 7 confirm,
// 8.. body actions (menu items / candidates / browse / delete).
// ---------------------------------------------------------------------

/// Tab order for a dialog kind (see DialogKind::as_i32). A disabled
/// confirm button is excluded so Tab never lands on a dead element.
pub fn dialog_focus_sequence(
    kind: i32,
    has_warning: bool,
    candidate_count: usize,
    confirm_enabled: bool,
) -> Vec<i32> {
    let mut seq: Vec<i32> = match kind {
        1 => {
            let mut v = vec![1, 3, 4];
            if has_warning {
                v.push(5);
            }
            v.push(6);
            v
        }
        2 | 3 => vec![1, 2, 6],
        5 => vec![1, 2, 8, 6],
        8 => {
            let mut v: Vec<i32> = (0..candidate_count.max(1)).map(|i| 8 + i as i32).collect();
            v.push(6);
            v
        }
        11 => vec![8, 9, 10],
        12 => vec![8, 6],
        9 => vec![6],
        // Destructive / consequential confirmations and anything else:
        // Cancel first, never the dangerous action.
        _ => vec![6],
    };
    let has_confirm = !matches!(kind, 9 | 11 | 12) && !(kind == 8 && candidate_count == 0);
    if has_confirm && confirm_enabled {
        seq.push(7);
    }
    seq.push(0);
    seq
}

/// Slot that receives focus when the dialog opens: the first field for
/// editing dialogs, Cancel for destructive/consequential ones, the
/// first body action for menus/chooser.
pub fn dialog_initial_slot(kind: i32, candidate_count: usize) -> i32 {
    let _ = candidate_count;
    match kind {
        1 | 2 | 3 | 5 => 1,
        8 | 11 => 8,
        _ => 6,
    }
}

/// Next slot in the trap, wrapping at both ends. An unknown current
/// slot (focus was elsewhere) enters at the first/last slot.
pub fn next_focus_slot(sequence: &[i32], current: i32, shift: bool) -> i32 {
    if sequence.is_empty() {
        return current;
    }
    match sequence.iter().position(|s| *s == current) {
        Some(pos) => {
            let len = sequence.len() as i32;
            let next = if shift {
                (pos as i32 - 1).rem_euclid(len)
            } else {
                (pos as i32 + 1).rem_euclid(len)
            };
            sequence[next as usize]
        }
        None => {
            if shift {
                *sequence.last().unwrap()
            } else {
                sequence[0]
            }
        }
    }
}

/// Whether an asynchronously produced dialog (install result, detected
/// executable chooser, close request) must wait behind the dialog the
/// user is currently editing instead of replacing it.
pub fn dialog_must_queue(current_kind: i32) -> bool {
    current_kind != 0
}

// ---------------------------------------------------------------------
// Banner queue: one visible banner, FIFO behind it. An error preempts
// a visible info banner; an info never overwrites a visible error;
// identical messages are de-duplicated; while a modal dialog is open
// new banners queue instead of appearing behind it.
// ---------------------------------------------------------------------

#[derive(Default)]
pub struct BannerQueue {
    current: Option<(String, bool)>, // (message, is_error)
    queue: VecDeque<(String, bool)>,
}

impl BannerQueue {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn current(&self) -> Option<(&str, bool)> {
        self.current.as_ref().map(|(m, e)| (m.as_str(), *e))
    }

    pub fn queued_count(&self) -> usize {
        self.queue.len()
    }

    pub fn push(&mut self, message: &str, is_error: bool, blocked: bool) {
        let message = message.trim();
        if message.is_empty() {
            return;
        }
        let duplicate = self
            .current
            .as_ref()
            .map(|(m, _)| m == message)
            .unwrap_or(false)
            || self.queue.iter().any(|(m, _)| m == message);
        if duplicate {
            return;
        }
        if blocked {
            self.queue.push_back((message.to_string(), is_error));
            return;
        }
        match &self.current {
            None => self.current = Some((message.to_string(), is_error)),
            Some((_, false)) if is_error => {
                // Error preempts a visible success/info banner.
                self.current = Some((message.to_string(), true));
            }
            Some(_) => self.queue.push_back((message.to_string(), is_error)),
        }
    }

    /// Dismiss the visible banner and promote the next queued one
    /// (unless a modal still blocks display).
    pub fn dismiss(&mut self, blocked: bool) {
        self.current = None;
        self.promote(blocked);
    }

    /// A modal closed: promote a queued banner, letting a queued error
    /// preempt a visible info banner.
    pub fn unblock(&mut self) {
        if let Some((_, false)) = &self.current {
            if let Some(pos) = self.queue.iter().position(|(_, e)| *e) {
                let (msg, _) = self.queue.remove(pos).expect("position exists");
                self.current = Some((msg, true));
                return;
            }
        }
        self.promote(false);
    }

    fn promote(&mut self, blocked: bool) {
        if !blocked && self.current.is_none() {
            self.current = self.queue.pop_front();
        }
    }
}

/// Grid scroll offset (ListView viewport-y, <= 0) that keeps the
/// selected row visible, moving as little as possible.
pub fn grid_scroll_offset(
    selected_row: usize,
    row_height: f32,
    visible_height: f32,
    current_offset: f32,
) -> f32 {
    if row_height <= 0.0 || visible_height <= 0.0 {
        return current_offset.min(0.0);
    }
    let top = selected_row as f32 * row_height;
    let bottom = top + row_height;
    let view_top = -current_offset.min(0.0);
    let view_bottom = view_top + visible_height;
    let offset = if top < view_top {
        -top
    } else if bottom > view_bottom {
        visible_height - bottom
    } else {
        current_offset
    };
    offset.min(0.0)
}

/// Extra search haystacks the core matcher does not cover: grouping
/// profile name and install status. Every query token must appear in
/// the combined text (case-insensitive substring is enough here; the
/// core matcher already handles name/file/category prefix matching).
pub fn extra_search_match(query: &str, profile_name: &str, status: &str) -> bool {
    let haystack = format!("{} {}", profile_name, status).to_ascii_lowercase();
    let tokens: Vec<&str> = query.split_whitespace().collect();
    !tokens.is_empty()
        && tokens
            .iter()
            .all(|t| haystack.contains(&t.to_ascii_lowercase()))
}

/// Status shown on cards/detail. A direct (non-setup) entry whose
/// source executable vanished is not "Ready": Play would only fail.
pub fn display_status(status: &str, source_exists: bool, has_installed: bool) -> String {
    if status == "Ready" && !source_exists && !has_installed {
        "Source missing".to_string()
    } else {
        status.to_string()
    }
}

pub fn any_exe(paths: &[PathBuf]) -> bool {
    paths.iter().any(|p| is_exe(p))
}

/// Cover formats the core actually accepts (no .bmp).
pub fn is_supported_cover_ext(ext: &str) -> bool {
    matches!(
        ext.trim_start_matches('.').to_ascii_lowercase().as_str(),
        "png" | "jpg" | "jpeg" | "webp" | "ico"
    )
}

/// "1 item" / "N items" — profiles can hold Tools/Apps, not only games.
pub fn items_label(count: usize) -> String {
    if count == 1 {
        "1 item".to_string()
    } else {
        format!("{count} items")
    }
}

/// The defaults a newly added game will actually get, shown in the Add
/// dialog so a network-on default is never applied silently.
pub fn add_defaults_info(net: bool, cpu: &str, mem: &str) -> String {
    format!(
        "Defaults for this game (from Settings): network {}, CPU limit {}, RAM limit {}. You can change them later in the game's Sandbox panel.",
        if net { "ON" } else { "off" },
        cpu,
        mem
    )
}

/// Folder that write-to-game-folder would expose, for the confirmation.
pub fn source_folder(source_exe: &str) -> String {
    Path::new(source_exe)
        .parent()
        .map(|p| p.display().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| source_exe.to_string())
}

/// Which limit field a core validation message belongs to, so the
/// error can be shown under that field: Some(true)=CPU, Some(false)=RAM.
pub fn limit_error_is_cpu(message: &str) -> Option<bool> {
    let m = message.to_ascii_lowercase();
    if m.contains("cpu") {
        Some(true)
    } else if m.contains("ram") || m.contains("memory") {
        Some(false)
    } else {
        None
    }
}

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

#[cfg(test)]
mod tests {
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
        assert_eq!(derive_name(Path::new("/x/setup.exe")), "setup");
        assert_eq!(derive_name(Path::new("/x/.exe")), "Untitled");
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
    fn exe_extension_check() {
        assert!(is_exe(Path::new("a/b.EXE")));
        assert!(!is_exe(Path::new("a/b.dll")));
        assert!(!is_exe(Path::new("a/exe")));
    }
}
