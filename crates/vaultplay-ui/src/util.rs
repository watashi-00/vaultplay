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

/// Lines for an execution/preparation error in the game log. The first
/// line is marked `error:`; continuation lines stay aligned under it.
pub fn execution_error_lines(message: &str) -> Vec<String> {
    let mut lines = message.lines();
    let first = lines.next().unwrap_or("unknown error");
    let mut out = vec![format!("error: {first}")];
    out.extend(lines.map(|line| format!("       {line}")));
    out
}

/// Incremental UTF-8 decoding for pipe chunks. A multi-byte character
/// split across reads is held in `pending` instead of becoming a
/// replacement character; genuinely invalid bytes are lossy-decoded.
pub fn decode_utf8_chunk(pending: &mut Vec<u8>, chunk: &[u8], finish: bool) -> String {
    pending.extend_from_slice(chunk);
    if finish {
        let text = String::from_utf8_lossy(pending).into_owned();
        pending.clear();
        return text;
    }
    match std::str::from_utf8(pending) {
        Ok(text) => {
            let text = text.to_string();
            pending.clear();
            text
        }
        Err(error) => {
            let valid_up_to = error.valid_up_to();
            if error.error_len().is_none() && valid_up_to > 0 {
                // Incomplete trailing sequence: emit the valid prefix
                // and keep the partial character for the next chunk.
                let text = String::from_utf8_lossy(&pending[..valid_up_to]).into_owned();
                pending.drain(..valid_up_to);
                text
            } else if valid_up_to == 0 && error.error_len().is_none() {
                String::new()
            } else {
                // Invalid byte sequence inside the chunk: decode the
                // whole buffer lossily rather than stalling the log.
                let text = String::from_utf8_lossy(pending).into_owned();
                pending.clear();
                text
            }
        }
    }
}

/// Reassembles complete log lines from arbitrary stdout/stderr chunks,
/// preserving empty lines and flushing a final partial line at EOF.
#[derive(Default)]
pub struct LogLineAssembler {
    partial: String,
}

impl LogLineAssembler {
    pub fn push_chunk(&mut self, chunk: &str) -> Vec<String> {
        self.partial.push_str(chunk);
        let mut lines = Vec::new();
        while let Some(index) = self.partial.find('\n') {
            let line: String = self.partial.drain(..=index).collect();
            lines.push(strip_ansi(line.trim_end_matches(['\n', '\r'])));
        }
        lines
    }

    /// Flush a partial line that has stopped growing (progress output
    /// without a newline) so it is visible while the process runs.
    pub fn take_partial(&mut self) -> Option<String> {
        self.finish()
    }

    pub fn finish(&mut self) -> Option<String> {
        if self.partial.is_empty() {
            None
        } else {
            Some(strip_ansi(&std::mem::take(&mut self.partial)))
        }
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
    // A bare setup/installer stem carries no game identity: fall back to
    // the parent folder, matching the core, so the entry id and its
    // isolated profile are named after the game, not "setup".
    let stem = if matches!(
        stem.to_ascii_lowercase().as_str(),
        "setup" | "install" | "installer"
    ) {
        path.parent()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|n| !n.trim().is_empty())
            .unwrap_or(stem)
    } else {
        stem
    };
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

fn clean_display_name(name: &str) -> String {
    name.replace(['_', '-'], " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Display name for an installed executable. The game folder under
/// `Program Files`/`Program Files (x86)` is the identity installers
/// chose (for example `.../Program Files/Need for Speed Most Wanted
/// 2005/speed.exe`), so it wins over a terse executable stem and over
/// the source setup's folder. Outside Program Files, a meaningful exe
/// stem wins; generic stems fall back to their containing game folder.
pub fn derive_installed_name(path: &Path) -> String {
    let components: Vec<String> = path
        .components()
        .filter_map(|c| match c {
            std::path::Component::Normal(part) => Some(part.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect();
    for (index, component) in components.iter().enumerate() {
        if (component.eq_ignore_ascii_case("Program Files")
            || component.eq_ignore_ascii_case("Program Files (x86)"))
            && index + 2 < components.len()
        {
            let name = clean_display_name(&components[index + 1]);
            if !name.is_empty() {
                return name;
            }
        }
    }

    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let generic_stem = matches!(
        stem.to_ascii_lowercase().as_str(),
        "game"
            | "launcher"
            | "main"
            | "play"
            | "start"
            | "client"
            | "setup"
            | "install"
            | "installer"
    );
    if generic_stem {
        let mut folder = path.parent();
        while let Some(dir) = folder {
            let Some(name) = dir.file_name().map(|n| n.to_string_lossy().into_owned()) else {
                break;
            };
            if !matches!(
                name.to_ascii_lowercase().as_str(),
                "bin" | "binaries" | "win32" | "win64" | "x86" | "x64" | "game"
            ) {
                let name = clean_display_name(&name);
                if !name.is_empty() {
                    return name;
                }
            }
            folder = dir.parent();
        }
    }
    derive_name(path)
}

/// Whether applying an installed executable may replace the entry name.
/// Only a setup entry whose current name still comes from its source
/// setup (its stem or containing folder) is renamed; a name the user
/// typed in the Add dialog is preserved.
pub fn installed_name_replaces_source(kind: &str, current_name: &str, source_exe: &Path) -> bool {
    if kind != "setup" {
        return false;
    }
    let current = clean_display_name(current_name).to_ascii_lowercase();
    let source_derived = clean_display_name(&derive_name(source_exe)).to_ascii_lowercase();
    let source_folder = source_exe
        .parent()
        .and_then(|p| p.file_name())
        .map(|n| clean_display_name(&n.to_string_lossy()).to_ascii_lowercase())
        .unwrap_or_default();
    current.is_empty()
        || matches!(
            current.as_str(),
            "setup" | "install" | "installer" | "untitled"
        )
        || current == source_derived
        || current == source_folder
}

/// Initial folder for Browse executable: the installed executable's own
/// folder when known, otherwise the Program Files tree inside the
/// isolated profile that actually contains installed folders. Falls
/// back through drive_c and the profile home/work trees.
pub fn installed_browse_start_dir(profile_dir: &Path, installed_exe: Option<&Path>) -> PathBuf {
    if let Some(parent) = installed_exe.and_then(|p| p.parent()) {
        if parent.is_dir() {
            return parent.to_path_buf();
        }
    }
    let drive_c = profile_dir.join("home/proton-compat/pfx/drive_c");
    let program_files = [
        drive_c.join("Program Files"),
        drive_c.join("Program Files (x86)"),
    ];
    let child_dirs = |dir: &Path| {
        std::fs::read_dir(dir)
            .map(|entries| {
                entries
                    .flatten()
                    .filter(|entry| entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false))
                    .count()
            })
            .unwrap_or(0)
    };
    let mut best: Option<(usize, PathBuf)> = None;
    for candidate in program_files {
        if candidate.is_dir() {
            let score = child_dirs(&candidate);
            if best
                .as_ref()
                .map(|(best_score, _)| score > *best_score)
                .unwrap_or(true)
            {
                best = Some((score, candidate));
            }
        }
    }
    if let Some((_, dir)) = best {
        return dir;
    }
    for candidate in [
        drive_c,
        profile_dir.join("home"),
        profile_dir.join("work"),
        profile_dir.to_path_buf(),
    ] {
        if candidate.is_dir() {
            return candidate;
        }
    }
    profile_dir.to_path_buf()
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
        15 => vec![6],
        16 => vec![8, 9, 10, 6],
        17 => {
            let mut v: Vec<i32> = (0..candidate_count).map(|i| 8 + i as i32).collect();
            v.push(6);
            v
        }
        9 => vec![6],
        // Destructive / consequential confirmations and anything else:
        // Cancel first, never the dangerous action.
        _ => vec![6],
    };
    let has_confirm = !matches!(kind, 9 | 11 | 12 | 15) && !(kind == 8 && candidate_count == 0);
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
        8 | 11 | 16 => 8,
        17 if candidate_count > 0 => 8,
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

/// In-flight async work that closing the window must account for:
/// quitting mid-copy/mid-removal would orphan partial state, so
/// these block the close (with a named reason) until they finish.
#[derive(Default, Clone, Copy)]
pub struct InflightWork {
    pub backup: bool,
    pub removing: bool,
    pub redist_download: bool,
    pub room_busy: bool,
    pub import_scan: bool,
    pub proton_install: bool,
}

pub fn close_blockers(work: InflightWork) -> Vec<&'static str> {
    let mut blockers = Vec::new();
    if work.backup {
        blockers.push("a backup export/import is still running");
    }
    if work.removing {
        blockers.push("a game removal is still running");
    }
    if work.redist_download {
        blockers.push("a redistributable download is still running (cancel it first)");
    }
    if work.room_busy {
        blockers.push("a room is still opening or closing");
    }
    if work.import_scan {
        blockers.push("an import scan is still running");
    }
    if work.proton_install {
        blockers.push("a Proton install is still running");
    }
    blockers
}

/// Whether an async completion may close the currently open dialog:
/// only the dialog it belongs to, never one the user opened since.
pub fn async_may_close_dialog(current_kind: i32, owner_kind: i32) -> bool {
    current_kind != 0 && current_kind == owner_kind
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

mod args;
mod markdown;

#[cfg(test)]
pub use args::activation_allowed;
pub use args::{parse_args, ArgsAction, USAGE};
pub use markdown::{parse_markdown_blocks, MarkdownBlock};

#[cfg(test)]
mod tests;
