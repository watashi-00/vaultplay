//! Split from the former single-file app module; see `app.rs`.

use super::{
    category_names, persist, profile_display_name, refresh_detail, refresh_dialog, refresh_library,
    refresh_multiplayer, refresh_settings, set_dialog_error, show_error, show_info, sync_banner,
    util, with_app, AppState, AppWindow, DialogKind, DialogState, Instant, PathBuf,
};

pub(crate) fn capture_restore_target(state: &mut AppState) {
    // 0 search, 1 grid, 2 Add button, 3 detail Back, 4 Settings nav.
    state.dialogs.restore_target = match state.view.page {
        1 => 3,
        2 => 4,
        _ => {
            if state.lib.entries().is_empty() {
                2
            } else {
                1
            }
        }
    };
}

/// Open a dialog now, replacing any current one. Used for transitions
/// the user explicitly initiated (menu -> rename, manage -> delete).
pub fn open_dialog(ui: &AppWindow, state: &mut AppState, dialog: DialogState) {
    if state.dialogs.current.kind == DialogKind::None {
        capture_restore_target(state);
    }
    state.dialogs.current = dialog;
    // Populate editable fields once, before the overlay is created.
    ui.set_dlg_name(state.dialogs.current.name.clone().into());
    ui.set_dlg_desc(state.dialogs.current.desc.clone().into());
    ui.set_dlg_ack(false);
    ui.set_dlg_profile_index(state.dialogs.current.profile_index);
    ui.set_dlg_category_index(state.dialogs.current.category_index);
    state.dialogs.focus_slot = util::dialog_initial_slot(
        state.dialogs.current.kind.as_i32(),
        if state.dialogs.current.kind == DialogKind::ImportPreview {
            state.dialogs.current.import_candidates.len()
        } else {
            state.dialogs.current.candidates.len()
        },
    );
    state.dialogs.focus_token = state.dialogs.focus_token.wrapping_add(1);
    ui.set_dlg_focus_index(state.dialogs.focus_slot);
    ui.set_dlg_focus_token(state.dialogs.focus_token);
    refresh_dialog(ui, state);
    // Bump again after the overlay exists so the initial-focus element
    // takes focus whether it was just created or already present.
    state.dialogs.focus_token = state.dialogs.focus_token.wrapping_add(1);
    ui.set_dlg_focus_token(state.dialogs.focus_token);
}

/// Mouse/touch focus inside the dialog keeps the trap slot in sync.
pub fn dialog_focus_slot(_ui: &AppWindow, state: &mut AppState, slot: i32) {
    if state.dialogs.current.kind != DialogKind::None {
        state.dialogs.focus_slot = slot;
    }
}

/// Open an asynchronously produced dialog (install result, detected
/// chooser, close request). If the user is editing another dialog it
/// queues behind it instead of discarding their input.
pub fn open_dialog_queued(ui: &AppWindow, state: &mut AppState, dialog: DialogState) {
    if util::dialog_must_queue(state.dialogs.current.kind.as_i32()) {
        state.dialogs.queue.push_back(dialog);
    } else {
        open_dialog(ui, state, dialog);
    }
}

/// Tab / Shift-Tab inside the modal: cycle the trap slots for the
/// current kind. The token bump makes the target element take focus.
pub fn dialog_tab(ui: &AppWindow, state: &mut AppState, shift: bool) {
    if state.dialogs.current.kind == DialogKind::None {
        return;
    }
    let confirm_enabled = state.dialogs.current.confirm_enabled
        && (state.dialogs.current.warning.is_empty() || ui.get_dlg_ack())
        && (!matches!(
            state.dialogs.current.kind,
            DialogKind::Add
                | DialogKind::NewProfile
                | DialogKind::RenameProfile
                | DialogKind::ManageProfile
        ) || !ui.get_dlg_name().trim().is_empty());
    let sequence = util::dialog_focus_sequence(
        state.dialogs.current.kind.as_i32(),
        !state.dialogs.current.warning.is_empty(),
        if state.dialogs.current.kind == DialogKind::ImportPreview {
            state.dialogs.current.import_candidates.len()
        } else {
            state.dialogs.current.candidates.len()
        },
        confirm_enabled,
    );
    state.dialogs.focus_slot = util::next_focus_slot(&sequence, state.dialogs.focus_slot, shift);
    state.dialogs.focus_token = state.dialogs.focus_token.wrapping_add(1);
    ui.set_dlg_focus_index(state.dialogs.focus_slot);
    ui.set_dlg_focus_token(state.dialogs.focus_token);
}

pub(crate) fn restore_focus(ui: &AppWindow, state: &mut AppState) {
    if let Some(chip_id) = state.dialogs.restore_chip_id.take() {
        state.dialogs.chip_focus_token = state.dialogs.chip_focus_token.wrapping_add(1);
        ui.set_chip_focus_id(chip_id.into());
        ui.set_chip_focus_token(state.dialogs.chip_focus_token);
        return;
    }
    state.dialogs.restore_token = state.dialogs.restore_token.wrapping_add(1);
    ui.set_restore_focus_target(state.dialogs.restore_target);
    ui.set_restore_focus_token(state.dialogs.restore_token);
}

/// Close the current dialog, then drain queued result dialogs and the
/// add queue (drops during any dialog, not only Add), or restore focus
/// to where the user was when nothing else opens.
pub fn close_dialog(ui: &AppWindow, state: &mut AppState) {
    state.dialogs.current = DialogState::default();
    ui.set_dialog_kind(0);
    ui.set_dlg_error(String::new().into());
    state.banner.unblock();
    sync_banner(ui, state);
    if state.closing {
        return;
    }
    if let Some(next) = state.dialogs.queue.pop_front() {
        open_dialog(ui, state, next);
        return;
    }
    if !state.add_queue.is_empty() {
        open_next_add(ui, state);
        return;
    }
    restore_focus(ui, state);
}

// ---------------------------------------------------------------------
// Navigation and library actions
// ---------------------------------------------------------------------

pub fn nav(ui: &AppWindow, state: &mut AppState, page: i32) {
    let was_detail = state.view.page == 1;
    state.view.page = page;
    ui.set_page(page);
    match page {
        0 => {
            refresh_library(ui, state);
            if was_detail {
                // Returning from a game: focus the grid, not nowhere.
                state.dialogs.restore_target = 1;
                state.dialogs.restore_token = state.dialogs.restore_token.wrapping_add(1);
                ui.set_restore_focus_target(1);
                ui.set_restore_focus_token(state.dialogs.restore_token);
            }
        }
        2 => refresh_settings(ui, state, true),
        3 => {
            if was_detail {
                state.mp.entry_id = state.view.detail_id.clone();
            }
            refresh_multiplayer(ui, state, true);
        }
        _ => {}
    }
}

pub fn log_toggled(_ui: &AppWindow, state: &mut AppState, _expanded: bool) {
    state.log.user_toggled = true;
}

pub fn category_changed(ui: &AppWindow, state: &mut AppState, index: i32) {
    state.view.category_index = index.max(0) as usize;
    refresh_library(ui, state);
    state.dialogs.cat_focus_token = state.dialogs.cat_focus_token.wrapping_add(1);
    ui.set_cat_focus_index(index.max(0));
    ui.set_cat_focus_token(state.dialogs.cat_focus_token);
}

pub fn open_detail(ui: &AppWindow, state: &mut AppState, entry_id: &str) {
    state.view.detail_id = Some(entry_id.to_string());
    state.view.selected_id = Some(entry_id.to_string());
    state.view.page = 1;
    ui.set_page(1);
    refresh_detail(ui, state, true);
}

pub fn search_edited(ui: &AppWindow, state: &mut AppState, text: &str) {
    state.view.search = text.to_string();
    refresh_library(ui, state);
}

pub fn clear_search(ui: &AppWindow, state: &mut AppState) {
    state.view.search.clear();
    state.view.category_index = 0;
    ui.set_search_text(String::new().into());
    refresh_library(ui, state);
}

pub fn library_resized(ui: &AppWindow, state: &mut AppState, width: f32) {
    if !width.is_finite() || width <= 0.0 {
        return;
    }
    state.view.lib_width = width;
    let columns = util::columns_for_width(width);
    let profile_columns = util::profile_columns_for_width(width);
    if columns != state.view.columns || profile_columns != state.view.profile_columns {
        state.view.columns = columns;
        state.view.profile_columns = profile_columns;
        if state.view.page == 0 {
            refresh_library(ui, state);
        }
    }
}

pub fn grid_move(ui: &AppWindow, state: &mut AppState, dx: i32, dy: i32) {
    if state.view.visible_ids.is_empty() {
        return;
    }
    let columns = if state.view.view_list {
        1
    } else {
        state.view.columns
    } as i32;
    let current = state
        .view
        .selected_id
        .as_ref()
        .and_then(|id| state.view.visible_ids.iter().position(|v| v == id))
        .unwrap_or(0) as i32;
    let next = (current + dx + dy * columns).clamp(0, state.view.visible_ids.len() as i32 - 1);
    state.view.selected_id = state.view.visible_ids.get(next as usize).cloned();
    refresh_library(ui, state);
    // Keep the keyboard selection on screen.
    let row = (next / columns) as usize;
    let row_height = if state.view.view_list { 88.0 } else { 292.0 };
    let visible = ui.get_grid_visible_height();
    let current_offset = ui.get_grid_viewport_y();
    ui.set_grid_viewport_y(util::grid_scroll_offset(
        row,
        row_height,
        visible,
        current_offset,
    ));
}

pub fn grid_activate(ui: &AppWindow, state: &mut AppState) {
    // Held Space/Enter repeats must not re-activate.
    let now = Instant::now();
    if let Some(last) = state.last_grid_activate {
        if last.elapsed() < std::time::Duration::from_millis(300) {
            return;
        }
    }
    state.last_grid_activate = Some(now);
    if let Some(id) = state.view.selected_id.clone() {
        open_detail(ui, state, &id);
    }
}

// ---------------------------------------------------------------------
// Add flow (picker + drag and drop share the queue)
// ---------------------------------------------------------------------

pub fn add_clicked(_ui: &AppWindow, _state: &mut AppState) {
    std::thread::spawn(|| {
        let picked = rfd::FileDialog::new()
            .set_title("Add a game or setup executable")
            .add_filter("Windows executable", &["exe"])
            .pick_file();
        if let Some(path) = picked {
            let _ = slint::invoke_from_event_loop(move || {
                with_app(|ui, state| queue_add(ui, state, vec![path]));
            });
        }
    });
}

pub fn queue_add(ui: &AppWindow, state: &mut AppState, paths: Vec<PathBuf>) {
    let mut rejected = 0usize;
    for path in paths {
        if util::is_exe(&path) {
            state.add_queue.push_back(path);
        } else {
            rejected += 1;
        }
    }
    if rejected > 0 {
        show_error(
            ui,
            state,
            &format!("only .exe files can be added ({rejected} ignored)"),
        );
    }
    if state.dialogs.current.kind == DialogKind::None {
        open_next_add(ui, state);
    }
}

pub(crate) fn open_next_add(ui: &AppWindow, state: &mut AppState) {
    let Some(path) = state.add_queue.pop_front() else {
        return;
    };
    let warning = vaultplay_core::Library::generic_parent_warning(&path).unwrap_or_default();
    let profile_index = state
        .lib
        .profiles()
        .iter()
        .position(|p| p.id == state.lib.active_profile() || p.name == state.lib.active_profile())
        .unwrap_or(0) as i32;
    open_dialog(
        ui,
        state,
        DialogState {
            kind: DialogKind::Add,
            title: "Add to VaultPlay".to_string(),
            body: "The executable runs in its own isolated profile. Your real home stays invisible inside the sandbox.".to_string(),
            info: util::add_defaults_info(
                state.lib.settings().net,
                &state.lib.settings().cpu,
                &state.lib.settings().mem,
            ),
            info_warn: state.lib.settings().net,
            name: util::derive_name(&path),
            warning,
            confirm_label: "Add".to_string(),
            profile_index,
            category_index: 0,
            path: Some(path),
            ..DialogState::default()
        },
    );
}

pub(crate) fn confirm_add(ui: &AppWindow, state: &mut AppState) {
    let Some(path) = state.dialogs.current.path.clone() else {
        close_dialog(ui, state);
        return;
    };
    let name = ui.get_dlg_name().trim().to_string();
    if name.is_empty() {
        set_dialog_error(ui, state, "Give the game a name first.");
        return;
    }
    let ack = ui.get_dlg_ack();
    let profile_index = ui.get_dlg_profile_index().max(0) as usize;
    let category_index = ui.get_dlg_category_index().max(0) as usize;
    let grouping = state
        .lib
        .profiles()
        .get(profile_index)
        .map(|p| p.id.clone());
    let category = category_names()
        .get(category_index)
        .cloned()
        .unwrap_or_else(|| "Games".to_string());
    let options = vaultplay_core::AddOptions {
        name: Some(name),
        sandbox_profile: grouping,
        category: Some(category),
        confirmed_generic_parent: ack || state.dialogs.current.warning.is_empty(),
        steam_app_id: None,
    };
    match state.lib.add(&path, options) {
        Ok(entry) => {
            if let Err(e) = vaultplay_exec::ensure_profile(&state.base, &entry.profile) {
                show_error(
                    ui,
                    state,
                    &format!("added, but the isolated profile could not be created: {e}"),
                );
            }
            state.view.selected_id = Some(entry.id.clone());
            // Make the new entry visible instead of hiding it behind a
            // search, a different category, or a different profile.
            state.view.search.clear();
            ui.set_search_text(String::new().into());
            state.view.category_index = category_names()
                .iter()
                .position(|c| c.eq_ignore_ascii_case(&entry.category))
                .map(|i| i + 1)
                .unwrap_or(0);
            let grouping_name = profile_display_name(state, &entry);
            if state.lib.active_profile() != entry.sandbox_profile {
                let _ = state.lib.set_active_profile(&entry.sandbox_profile);
            }
            state.view.page = 0;
            ui.set_page(0);
            if persist(ui, state) {
                show_info(
                    ui,
                    state,
                    &format!("{} added to your library in {}.", entry.name, grouping_name),
                );
            }
            refresh_library(ui, state);
            // close_dialog drains the rest of the add queue.
            close_dialog(ui, state);
        }
        Err(e) => {
            // Keep the dialog open with the error where the user is.
            set_dialog_error(ui, state, &format!("{e}"));
        }
    }
}

// ---------------------------------------------------------------------
// Grouping profiles
// ---------------------------------------------------------------------
