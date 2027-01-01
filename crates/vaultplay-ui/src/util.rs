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

/// One block of the changelog Markdown document.
///
/// Slint's `StyledText` renders paragraphs, lists, emphasis, links and
/// inline code, but not headings or fenced code. The changelog is split
/// here so headings and code fences can use dedicated elements while
/// each body chunk keeps its Markdown structure (blank lines, list
/// indentation and hard breaks) for `StyledText::from_markdown`, with
/// soft source wrapping reflowed to the dialog width.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MarkdownBlock {
    Heading { level: u8, text: String },
    Body(String),
    Code(String),
    Rule,
}

fn markdown_plain_inline(text: &str) -> String {
    // Headings are rendered as plain Text. Keep their words readable if
    // a release title ever contains emphasis, inline code or a link.
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '`' | '*' | '~' => {}
            '_' => {
                // Preserve underscores inside identifiers such as
                // `sandbox_manager`; drop emphasis delimiters at edges.
                if out
                    .chars()
                    .last()
                    .map(|c| c.is_alphanumeric())
                    .unwrap_or(false)
                    && chars.peek().map(|c| c.is_alphanumeric()).unwrap_or(false)
                {
                    out.push('_');
                }
            }
            '[' => {
                let label: String = chars.by_ref().take_while(|c| *c != ']').collect();
                if chars.peek() == Some(&'(') {
                    let _ = chars.by_ref().take_while(|c| *c != ')').count();
                }
                out.push_str(&markdown_plain_inline(&label));
            }
            '\\' => {
                if let Some(next) = chars.next() {
                    out.push(next);
                }
            }
            _ => out.push(ch),
        }
    }
    out.trim().to_string()
}

fn markdown_heading(line: &str) -> Option<(u8, String)> {
    let trimmed = line.trim_start();
    if line.len() - trimmed.len() > 3 {
        return None;
    }
    let level = trimmed.bytes().take_while(|b| *b == b'#').count();
    if !(1..=6).contains(&level) {
        return None;
    }
    let rest = &trimmed[level..];
    if !rest.is_empty() && !rest.starts_with([' ', '\t']) {
        return None;
    }
    let text = rest.trim().trim_end_matches('#').trim();
    Some((level as u8, markdown_plain_inline(text)))
}

fn markdown_fence(line: &str) -> Option<(char, usize)> {
    let trimmed = line.trim_start();
    if line.len() - trimmed.len() > 3 {
        return None;
    }
    let marker = trimmed.chars().next()?;
    if marker != '`' && marker != '~' {
        return None;
    }
    let count = trimmed.chars().take_while(|c| *c == marker).count();
    if count < 3 {
        return None;
    }
    // An info string on a backtick fence cannot itself contain backticks.
    if marker == '`' && trimmed[count..].contains('`') {
        return None;
    }
    Some((marker, count))
}

fn markdown_rule(line: &str) -> bool {
    let trimmed = line.trim();
    let mut chars = trimmed.chars().filter(|c| !c.is_whitespace());
    let Some(marker) = chars.next() else {
        return false;
    };
    matches!(marker, '-' | '*' | '_')
        && trimmed.chars().filter(|c| *c == marker).count() >= 3
        && chars.all(|c| c == marker)
}

fn markdown_list_item(line: &str) -> bool {
    let indent = line.len() - line.trim_start_matches(' ').len();
    if indent > 8 {
        return false;
    }
    let trimmed = line.trim_start();
    if matches!(trimmed.chars().next(), Some('-' | '*' | '+'))
        && trimmed[1..].starts_with([' ', '\t'])
    {
        return true;
    }
    let digits = trimmed.bytes().take_while(|b| b.is_ascii_digit()).count();
    digits > 0
        && digits <= 9
        && trimmed[digits..].starts_with(['.', ')'])
        && trimmed[digits + 1..].starts_with([' ', '\t'])
}

/// Reflow soft-wrapped source lines before handing a body chunk to
/// Slint. Its renderer preserves authored line breaks, so a changelog
/// wrapped at 72 columns would otherwise stay narrow inside a wide
/// dialog. Paragraph breaks, list-item boundaries and explicit hard
/// breaks (two trailing spaces or a trailing backslash) are preserved.
fn normalize_markdown_body(lines: &[String]) -> String {
    let mut output: Vec<String> = Vec::new();
    let mut current: Option<String> = None;

    let flush = |output: &mut Vec<String>, current: &mut Option<String>| {
        if let Some(line) = current.take() {
            output.push(line);
        }
    };

    for line in lines {
        if line.trim().is_empty() {
            flush(&mut output, &mut current);
            if output.last().map(|l| !l.is_empty()).unwrap_or(false) {
                output.push(String::new());
            }
            continue;
        }

        let hard_break = line.ends_with("  ") || line.trim_end().ends_with('\\');
        let content = line.trim_end().trim_end_matches('\\').trim_end();
        let indented_code = line.starts_with("    ") || line.starts_with('\t');
        let standalone = indented_code
            || content.trim_start().starts_with('|')
            || content.trim_start().starts_with('>');

        if markdown_list_item(line) || standalone {
            flush(&mut output, &mut current);
            current = Some(if standalone {
                line.clone()
            } else {
                content.to_string()
            });
        } else if let Some(existing) = &mut current {
            if !existing.ends_with(' ') {
                existing.push(' ');
            }
            existing.push_str(content.trim());
        } else {
            current = Some(content.trim().to_string());
        }

        if hard_break {
            if let Some(existing) = &mut current {
                existing.push_str("  ");
            }
            flush(&mut output, &mut current);
        }
    }
    flush(&mut output, &mut current);
    while output.first().map(|l| l.is_empty()).unwrap_or(false) {
        output.remove(0);
    }
    while output.last().map(|l| l.is_empty()).unwrap_or(false) {
        output.pop();
    }
    output.join("\n")
}

fn flush_markdown_body(blocks: &mut Vec<MarkdownBlock>, body: &mut Vec<String>) {
    let normalized = normalize_markdown_body(body);
    if !normalized.is_empty() {
        blocks.push(MarkdownBlock::Body(normalized));
    }
    body.clear();
}

/// Split changelog Markdown into heading, body, fenced-code and rule
/// blocks. Soft-wrapped body lines are reflowed; paragraph breaks,
/// list-item boundaries and trailing-space hard breaks are preserved.
pub fn parse_markdown_blocks(markdown: &str) -> Vec<MarkdownBlock> {
    let normalized = markdown.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<&str> = normalized.lines().collect();
    let mut blocks = Vec::new();
    let mut body: Vec<String> = Vec::new();
    let mut i = 0;

    while i < lines.len() {
        let line = lines[i];

        if let Some((marker, opening_count)) = markdown_fence(line) {
            flush_markdown_body(&mut blocks, &mut body);
            i += 1;
            let mut code: Vec<&str> = Vec::new();
            while i < lines.len() {
                if let Some((closing_marker, closing_count)) = markdown_fence(lines[i]) {
                    if closing_marker == marker && closing_count >= opening_count {
                        break;
                    }
                }
                code.push(lines[i]);
                i += 1;
            }
            if i < lines.len() {
                i += 1; // closing fence
            }
            while code.last().map(|l| l.trim().is_empty()).unwrap_or(false) {
                code.pop();
            }
            blocks.push(MarkdownBlock::Code(code.join("\n")));
            continue;
        }

        if let Some((level, text)) = markdown_heading(line) {
            flush_markdown_body(&mut blocks, &mut body);
            blocks.push(MarkdownBlock::Heading { level, text });
            i += 1;
            continue;
        }

        // Setext headings (title underlined with === or ---). A --- line
        // after a blank line remains a thematic break below.
        if !line.trim().is_empty() && i + 1 < lines.len() {
            let underline = lines[i + 1].trim();
            let level = if !underline.is_empty() && underline.chars().all(|c| c == '=') {
                Some(1)
            } else if underline.len() >= 3 && underline.chars().all(|c| c == '-') {
                Some(2)
            } else {
                None
            };
            if let Some(level) = level {
                flush_markdown_body(&mut blocks, &mut body);
                blocks.push(MarkdownBlock::Heading {
                    level,
                    text: markdown_plain_inline(line.trim()),
                });
                i += 2;
                continue;
            }
        }

        if markdown_rule(line) {
            flush_markdown_body(&mut blocks, &mut body);
            blocks.push(MarkdownBlock::Rule);
            i += 1;
            continue;
        }

        body.push(line.to_string());
        i += 1;
    }
    flush_markdown_body(&mut blocks, &mut body);
    blocks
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
        let game_dir =
            profile.join("home/proton-compat/pfx/drive_c/Program Files (x86)/Example Game");
        std::fs::create_dir_all(&game_dir).unwrap();
        std::fs::create_dir_all(profile.join("home/proton-compat/pfx/drive_c/Program Files"))
            .unwrap();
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
}
