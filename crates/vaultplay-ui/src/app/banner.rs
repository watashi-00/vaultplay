//! Split from the former single-file app module; see `app.rs`.

use super::{
    refresh_all, util, AppState, AppWindow, DialogKind, Entry, Image, Instant, PathBuf, Rc,
    RefCell, SystemTime, PENDING, STATE, UI, UNIX_EPOCH,
};

pub fn install(ui: &AppWindow, state: Rc<RefCell<AppState>>) {
    use slint::ComponentHandle as _;
    UI.with(|slot| *slot.borrow_mut() = Some(ui.as_weak()));
    STATE.with(|slot| *slot.borrow_mut() = Some(state));
}

/// Run `f` with the window and state. Slint property writes can fire
/// callbacks synchronously (focus loss, width change); if that happens
/// while state is already borrowed, the action is queued and drained by
/// the outer call instead of panicking on the RefCell.
pub fn with_app<F>(f: F)
where
    F: FnOnce(&AppWindow, &mut AppState) + 'static,
{
    let ui = UI.with(|slot| slot.borrow().as_ref().and_then(|w| w.upgrade()));
    let state = STATE.with(|slot| slot.borrow().clone());
    let (Some(ui), Some(state)) = (ui, state) else {
        return;
    };
    let borrowed = state.try_borrow_mut();
    match borrowed {
        Ok(mut guard) => {
            f(&ui, &mut guard);
            loop {
                let next = PENDING.with(|q| q.borrow_mut().pop_front());
                match next {
                    Some(action) => action(&ui, &mut guard),
                    None => break,
                }
            }
        }
        Err(_) => {
            PENDING.with(|q| q.borrow_mut().push_back(Box::new(f)));
        }
    }
}

pub fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub fn sync_banner(ui: &AppWindow, state: &mut AppState) {
    match state.banner.current() {
        Some((message, is_error)) => {
            ui.set_banner(message.to_string().into());
            ui.set_banner_error(is_error);
        }
        None => ui.set_banner(String::new().into()),
    }
    ui.set_banner_more(state.banner.queued_count() as i32);
}

/// Errors queue behind a modal and behind an earlier error; they are
/// never overwritten by a later success (see util::BannerQueue).
pub fn show_error(ui: &AppWindow, state: &mut AppState, message: &str) {
    let prefix = util::error_prefix(message);
    let blocked = state.dialogs.current.kind != DialogKind::None;
    state
        .banner
        .push(&format!("{prefix}: {message}"), true, blocked);
    state.banner_since = Some(Instant::now());
    sync_banner(ui, state);
}

/// Append lines to one game's execution log and mirror them when that
/// game is on screen. Used for preparation/execution errors, which must
/// remain in the log after the banner is dismissed.
pub fn append_game_log(ui: &AppWindow, state: &mut AppState, entry_id: &str, lines: &[String]) {
    if lines.is_empty() {
        return;
    }
    state.log.owner = Some(entry_id.to_string());
    let log = state.log.logs.entry(entry_id.to_string()).or_default();
    log.push_batch(lines);
    if state.view.detail_id.as_deref() == Some(entry_id) {
        ui.set_log_text(log.text().into());
        ui.set_log_count(log.line_count() as i32);
        if !state.log.user_toggled {
            ui.set_log_expanded(true);
        }
    }
}

/// Execution/preparation error: banner for immediate visibility and the
/// game's execution log for the complete record.
pub fn show_execution_error(ui: &AppWindow, state: &mut AppState, entry_id: &str, message: &str) {
    append_game_log(ui, state, entry_id, &util::execution_error_lines(message));
    show_error(ui, state, message);
}

pub fn show_info(ui: &AppWindow, state: &mut AppState, message: &str) {
    let blocked = state.dialogs.current.kind != DialogKind::None;
    state.banner.push(message, false, blocked);
    state.banner_since = Some(Instant::now());
    sync_banner(ui, state);
}

pub fn dismiss_banner(ui: &AppWindow, state: &mut AppState) {
    let blocked = state.dialogs.current.kind != DialogKind::None;
    state.banner.dismiss(blocked);
    state.banner_since = Some(Instant::now());
    sync_banner(ui, state);
}

pub fn set_dialog_error(ui: &AppWindow, state: &mut AppState, message: &str) {
    state.dialogs.current.error = message.to_string();
    ui.set_dlg_error(message.into());
}

/// Save the library; on failure show the error and reload from disk so
/// memory never silently diverges from what is stored.
pub fn persist(ui: &AppWindow, state: &mut AppState) -> bool {
    if state.backup_busy {
        // Editing during a backup copy would race the snapshot the
        // worker thread opened; refuse the save (without reloading,
        // which would discard the edit) and say why.
        show_error(
            ui,
            state,
            "a backup export/import is running; wait for it to finish before editing",
        );
        return false;
    }
    match state.lib.save() {
        Ok(()) => true,
        Err(e) => {
            show_error(ui, state, &format!("could not save the library: {e}"));
            // Never reload over unsaved edits: that would silently
            // discard the change that just failed to save.
            if state.lib.has_unsaved_changes() {
                show_error(
                    ui,
                    state,
                    "your change was kept in memory but is not saved yet; fix the problem and save again",
                );
            } else if let Err(re) = state.lib.reload() {
                show_error(ui, state, &format!("could not reload the library: {re}"));
            }
            refresh_all(ui, state);
            false
        }
    }
}

pub fn category_names() -> Vec<String> {
    vaultplay_core::CATEGORIES
        .iter()
        .map(|c| c.to_string())
        .collect()
}

pub(crate) fn profile_display_name(state: &AppState, entry: &Entry) -> String {
    state
        .lib
        .profiles()
        .iter()
        .find(|p| p.id == entry.sandbox_profile || p.name == entry.sandbox_profile)
        .map(|p| p.name.clone())
        .unwrap_or_else(|| entry.sandbox_profile.clone())
}

pub(crate) fn entry_in_profile(entry: &Entry, profile_id: &str, profile_name: &str) -> bool {
    entry.sandbox_profile == profile_id || entry.sandbox_profile == profile_name
}

/// Cover image for an entry: local cover file if it decodes, otherwise
/// the gear placeholder. Broken covers are remembered so the cover
/// pipeline can replace them instead of being blocked forever.
/// Resolved local cover path, cached per entry for a few seconds:
/// resolution stats/reads dozens of candidates, and refreshes run
/// on every tick-driven update.
pub fn cached_local_cover(state: &mut AppState, entry: &Entry) -> Option<PathBuf> {
    let sig = format!(
        "{}|{}",
        entry.cover.as_deref().unwrap_or_default(),
        entry.source_exe
    );
    if let Some((cached_sig, at, path)) = state.covers.path_cache.get(&entry.id) {
        if *cached_sig == sig && at.elapsed() < std::time::Duration::from_secs(5) {
            return path.clone();
        }
    }
    let path = state.lib.local_cover(entry);
    state
        .covers
        .path_cache
        .insert(entry.id.clone(), (sig, Instant::now(), path.clone()));
    path
}

pub fn cover_image(state: &mut AppState, entry: &Entry) -> (Image, bool) {
    if let Some(path) = cached_local_cover(state, entry) {
        let mtime = std::fs::metadata(&path)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let key = format!("{}|{}|{}", entry.id, path.display(), mtime);
        if let Some(img) = state.covers.cache.get(&key) {
            return (img.clone(), true);
        }
        match load_cover_image(&path) {
            Ok(img) => {
                state.covers.broken.remove(&entry.id);
                state.covers.cache.insert(key, img.clone());
                return (img, true);
            }
            Err(_) => {
                state.covers.broken.insert(entry.id.clone());
            }
        }
    }
    (state.covers.placeholder.clone(), false)
}

/// Decode a cover file (PNG/JPEG/WebP/ICO) into a Slint image.
/// Slint's own path loader rejects .ico, which is exactly what the
/// embedded-icon pipeline stores, so decode here with dimension and
/// size caps instead of marking every icon cover broken.
pub(crate) fn load_cover_image(path: &std::path::Path) -> Result<Image, String> {
    use std::io::Read;
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut bytes = Vec::new();
    file.take(16 * 1024 * 1024 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() > 16 * 1024 * 1024 {
        return Err("cover file is too large".to_string());
    }
    let decoded = image::load_from_memory(&bytes).map_err(|e| e.to_string())?;
    let decoded = decoded.thumbnail(600, 900);
    let rgba = decoded.to_rgba8();
    let (width, height) = rgba.dimensions();
    let buffer = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(
        rgba.as_raw(),
        width,
        height,
    );
    Ok(Image::from_rgba8(buffer))
}

pub fn invalidate_cover(state: &mut AppState, entry_id: &str) {
    state.covers.path_cache.remove(entry_id);
    let prefix = format!("{entry_id}|");
    state.covers.cache.retain(|k, _| !k.starts_with(&prefix));
    state.covers.broken.remove(entry_id);
    state.covers.icon_attempted.remove(entry_id);
}
