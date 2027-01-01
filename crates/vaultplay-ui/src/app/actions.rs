//! Split from the former single-file app module; see `app.rs`.

use super::{
    category_names, close_dialog, entry_in_profile, invalidate_cover, open_dialog,
    open_dialog_queued, persist, refresh_all, refresh_detail, refresh_library, sb_args_commit,
    sb_compat_text_commit, sb_limits_commit, set_dialog_error, show_error, show_execution_error,
    show_info, util, with_app, AppState, AppWindow, DialogKind, DialogState, Library, PathBuf,
    RunKind, SystemTime, UNIX_EPOCH,
};

pub fn profile_clicked(ui: &AppWindow, state: &mut AppState, id: &str) {
    if id == "__new__" {
        open_dialog(
            ui,
            state,
            DialogState {
                kind: DialogKind::NewProfile,
                title: "New profile".to_string(),
                body: "Profiles group games in the library. Each game still gets its own isolated sandbox profile.".to_string(),
                confirm_label: "Create profile".to_string(),
                ..DialogState::default()
            },
        );
        return;
    }
    if !state.view.search.is_empty() {
        state.view.search.clear();
        ui.set_search_text(String::new().into());
    }
    match state.lib.set_active_profile(id) {
        Ok(()) => {
            persist(ui, state);
            refresh_library(ui, state);
            state.dialogs.chip_focus_token = state.dialogs.chip_focus_token.wrapping_add(1);
            ui.set_chip_focus_id(id.to_string().into());
            ui.set_chip_focus_token(state.dialogs.chip_focus_token);
        }
        Err(e) => show_error(ui, state, &format!("{e}")),
    }
}

pub fn profile_arrow(ui: &AppWindow, state: &mut AppState, id: &str, dir: i32) {
    // Arrows move focus between chips (including New Profile); they do
    // not activate the neighbouring profile. Enter/Space activates.
    let mut ids: Vec<String> = state.lib.profiles().iter().map(|p| p.id.clone()).collect();
    ids.push("__new__".to_string());
    let Some(pos) = ids.iter().position(|p| p == id) else {
        return;
    };
    let next = (pos as i32 + dir).clamp(0, ids.len().saturating_sub(1) as i32);
    if let Some(target) = ids.get(next as usize).cloned() {
        state.dialogs.chip_focus_token = state.dialogs.chip_focus_token.wrapping_add(1);
        ui.set_chip_focus_id(target.into());
        ui.set_chip_focus_token(state.dialogs.chip_focus_token);
    }
}

pub fn category_arrow(ui: &AppWindow, state: &mut AppState, index: i32, dir: i32) {
    let count = category_names().len() as i32 + 1;
    let next = (index + dir).clamp(0, count - 1);
    state.dialogs.cat_focus_token = state.dialogs.cat_focus_token.wrapping_add(1);
    ui.set_cat_focus_index(next);
    ui.set_cat_focus_token(state.dialogs.cat_focus_token);
}

pub fn profile_menu(ui: &AppWindow, state: &mut AppState, id: &str) {
    let Some(profile) = state.lib.profile(id).cloned() else {
        show_error(ui, state, "that profile no longer exists");
        refresh_library(ui, state);
        return;
    };
    state.models.menu_profile_id = Some(id.to_string());
    state.dialogs.restore_chip_id = Some(id.to_string());
    ui.set_menu_profile_name(profile.name.clone().into());
    open_dialog(
        ui,
        state,
        DialogState {
            kind: DialogKind::ProfileMenu,
            title: profile.name.clone(),
            target_id: Some(id.to_string()),
            ..DialogState::default()
        },
    );
    ui.set_menu_profile_name(profile.name.into());
}

pub fn dialog_menu_action(ui: &AppWindow, state: &mut AppState, action: i32) {
    let Some(id) = state.models.menu_profile_id.clone() else {
        close_dialog(ui, state);
        return;
    };
    let Some(profile) = state.lib.profile(&id).cloned() else {
        close_dialog(ui, state);
        show_error(ui, state, "that profile no longer exists");
        refresh_library(ui, state);
        return;
    };
    let count = state
        .lib
        .entries()
        .iter()
        .filter(|e| entry_in_profile(e, &profile.id, &profile.name))
        .count();
    match action {
        0 => open_dialog(
            ui,
            state,
            DialogState {
                kind: DialogKind::RenameProfile,
                title: format!("Rename \"{}\"", profile.name),
                name: profile.name.clone(),
                desc: profile.description.clone(),
                confirm_label: "Rename".to_string(),
                target_id: Some(id),
                ..DialogState::default()
            },
        ),
        1 => open_dialog(
            ui,
            state,
            DialogState {
                kind: DialogKind::ManageProfile,
                title: format!("Manage \"{}\"", profile.name),
                name: profile.name.clone(),
                desc: profile.description.clone(),
                info: format!("{} in this profile.", util::items_label(count)),
                confirm_label: "Save".to_string(),
                target_id: Some(id),
                ..DialogState::default()
            },
        ),
        _ => open_delete_profile(ui, state, &id, &profile.name, count),
    }
}

pub(crate) fn open_delete_profile(
    ui: &AppWindow,
    state: &mut AppState,
    id: &str,
    name: &str,
    count: usize,
) {
    if state.lib.profiles().len() <= 1 {
        // Pre-check: never promise a move with nowhere to move to.
        open_dialog(
            ui,
            state,
            DialogState {
                kind: DialogKind::Message,
                title: "Cannot delete the last profile".to_string(),
                body: format!(
                    "\"{name}\" is the only profile. Create another profile first, then delete this one."
                ),
                ..DialogState::default()
            },
        );
        return;
    }
    let destination = state
        .lib
        .profiles()
        .iter()
        .find(|p| p.id == "default" && p.id != id)
        .or_else(|| state.lib.profiles().iter().find(|p| p.id != id))
        .map(|p| p.name.clone())
        .unwrap_or_default();
    let body = if count == 0 {
        format!("Delete the profile \"{name}\"? It has no items.")
    } else {
        format!(
            "Delete the profile \"{name}\"? Its {} move to \"{destination}\". Their isolated data is not deleted.",
            util::items_label(count)
        )
    };
    open_dialog(
        ui,
        state,
        DialogState {
            kind: DialogKind::DeleteProfile,
            title: "Delete profile".to_string(),
            body,
            confirm_label: "Delete profile".to_string(),
            danger: true,
            target_id: Some(id.to_string()),
            ..DialogState::default()
        },
    );
}

pub fn dialog_delete_profile(ui: &AppWindow, state: &mut AppState) {
    // From the Manage dialog: switch to the delete confirmation for the
    // same profile that was being managed.
    let Some(id) = state.dialogs.current.target_id.clone() else {
        return;
    };
    let Some(profile) = state.lib.profile(&id).cloned() else {
        close_dialog(ui, state);
        return;
    };
    let count = state
        .lib
        .entries()
        .iter()
        .filter(|e| entry_in_profile(e, &profile.id, &profile.name))
        .count();
    open_delete_profile(ui, state, &id, &profile.name, count);
}

pub(crate) fn confirm_profile_dialog(ui: &AppWindow, state: &mut AppState) {
    let kind = state.dialogs.current.kind;
    let name = ui.get_dlg_name().trim().to_string();
    let desc = ui.get_dlg_desc().trim().to_string();
    match kind {
        DialogKind::NewProfile => {
            if name.is_empty() {
                set_dialog_error(ui, state, "Give the profile a name first.");
                return;
            }
            match state.lib.add_profile(&name, &desc) {
                Ok(profile) => {
                    let _ = state.lib.set_active_profile(&profile.id);
                    close_dialog(ui, state);
                    persist(ui, state);
                    refresh_library(ui, state);
                }
                Err(e) => set_dialog_error(ui, state, &format!("{e}")),
            }
        }
        DialogKind::RenameProfile | DialogKind::ManageProfile => {
            if name.is_empty() {
                set_dialog_error(ui, state, "Give the profile a name first.");
                return;
            }
            let Some(id) = state.dialogs.current.target_id.clone() else {
                close_dialog(ui, state);
                return;
            };
            match state.lib.update_profile(&id, &name, &desc) {
                Ok(()) => {
                    close_dialog(ui, state);
                    persist(ui, state);
                    refresh_all(ui, state);
                }
                Err(e) => set_dialog_error(ui, state, &format!("{e}")),
            }
        }
        DialogKind::DeleteProfile => {
            let Some(id) = state.dialogs.current.target_id.clone() else {
                close_dialog(ui, state);
                return;
            };
            match state.lib.delete_profile(&id) {
                Ok(()) => {
                    close_dialog(ui, state);
                    persist(ui, state);
                    show_info(
                        ui,
                        state,
                        "Profile deleted. Its items were moved, not removed.",
                    );
                    refresh_all(ui, state);
                }
                Err(e) => set_dialog_error(ui, state, &format!("{e}")),
            }
        }
        _ => {}
    }
}

// ---------------------------------------------------------------------
// Detail actions
// ---------------------------------------------------------------------

pub fn primary_action(ui: &AppWindow, state: &mut AppState) {
    let Some(entry_id) = state.view.detail_id.clone() else {
        return;
    };
    if state.removing_id.as_deref() == Some(entry_id.as_str()) {
        return;
    }
    // A limit typed but not yet committed (field still focused) must
    // be validated/applied now, never silently play with the old one.
    let cpu = ui.get_sb_cpu().to_string();
    let mem = ui.get_sb_mem().to_string();
    if vaultplay_core::validate_limits(cpu.trim(), mem.trim()).is_err() {
        sb_limits_commit(ui, state, &cpu, &mem);
        show_execution_error(ui, state, &entry_id, "fix the CPU/RAM limit before playing");
        return;
    }
    sb_limits_commit(ui, state, &cpu, &mem);
    let launch_args = ui.get_sb_launch_args().to_string();
    let install_args = ui.get_sb_install_args().to_string();
    if !sb_args_commit(ui, state, &launch_args, &install_args) {
        show_execution_error(
            ui,
            state,
            &entry_id,
            "fix the launch arguments before playing",
        );
        return;
    }
    let resolution = ui.get_sb_window_resolution().to_string();
    let frame_rate = ui.get_sb_frame_rate().to_string();
    if !sb_compat_text_commit(ui, state, &resolution, &frame_rate) {
        show_execution_error(
            ui,
            state,
            &entry_id,
            "fix the compatibility settings before playing",
        );
        return;
    }
    let Some(entry) = state.lib.get(&entry_id).cloned() else {
        return;
    };
    let kind = if state.lib.playable(&entry) {
        RunKind::Play
    } else {
        RunKind::Install
    };
    crate::runner::start_run(ui, state, &entry_id, kind);
}

pub fn detect_clicked(ui: &AppWindow, state: &mut AppState) {
    if let Some(entry_id) = state.view.detail_id.clone() {
        if state.removing_id.as_deref() == Some(entry_id.as_str()) {
            return;
        }
        detect_flow(ui, state, &entry_id);
    }
}

/// Shared 0/1/N detection handling for manual Detect and post-install.
pub fn detect_flow(ui: &AppWindow, state: &mut AppState, entry_id: &str) {
    let Some(entry) = state.lib.get(entry_id).cloned() else {
        return;
    };
    let report = state.lib.detect_installed_report(&entry);
    let candidates = report.candidates;
    if report.truncated {
        show_execution_error(
            ui,
            state,
            entry_id,
            "the executable scan was truncated (too many files or an unreadable folder), so detection may be incomplete; use Browse if the game is not listed",
        );
    }
    if let Err(e) = state.lib.update_snapshot(entry_id) {
        show_execution_error(
            ui,
            state,
            entry_id,
            &format!("could not update the install snapshot: {e}"),
        );
    }
    match candidates.len() {
        0 => {
            open_dialog_queued(
                ui,
                state,
                DialogState {
                    kind: DialogKind::Chooser,
                    title: "No executable found".to_string(),
                    body: format!(
                        "VaultPlay could not find a game executable inside the isolated profile of {}. If the setup installed somewhere custom, browse to the executable yourself.",
                        entry.name
                    ),
                    confirm_label: "Use selected".to_string(),
                    target_id: Some(entry_id.to_string()),
                    candidates,
                    ..DialogState::default()
                },
            );
        }
        1 => {
            let candidate = candidates.into_iter().next().expect("one candidate");
            apply_installed(ui, state, entry_id, candidate.host_path.clone());
        }
        _ => {
            open_dialog_queued(
                ui,
                state,
                DialogState {
                    kind: DialogKind::Chooser,
                    title: "Which executable is the game?".to_string(),
                    body: "Several new executables appeared during install. Pick the one VaultPlay should launch.".to_string(),
                    confirm_label: "Use selected".to_string(),
                    target_id: Some(entry_id.to_string()),
                    candidates,
                    ..DialogState::default()
                },
            );
        }
    }
}

pub fn apply_installed(ui: &AppWindow, state: &mut AppState, entry_id: &str, installed: PathBuf) {
    // A setup entry still named after its source setup folder takes the
    // installed game's name (Program Files folder / executable stem).
    // A custom Add-dialog name is preserved.
    let display_name = state.lib.get(entry_id).and_then(|entry| {
        util::installed_name_replaces_source(
            &entry.kind,
            &entry.name,
            std::path::Path::new(&entry.source_exe),
        )
        .then(|| util::derive_installed_name(&installed))
    });
    match state
        .lib
        .set_installed_exe_with_name(entry_id, Some(installed), display_name.as_deref())
    {
        Ok(()) => {
            if let Err(e) = state.lib.update_snapshot(entry_id) {
                show_execution_error(
                    ui,
                    state,
                    entry_id,
                    &format!("could not update the install snapshot: {e}"),
                );
            }
            persist(ui, state);
            show_info(ui, state, "Executable saved. The game is ready to play.");
            refresh_all(ui, state);
        }
        Err(e) => {
            show_execution_error(
                ui,
                state,
                entry_id,
                &format!("could not save the executable: {e}"),
            );
            if !state.lib.has_unsaved_changes() {
                let _ = state.lib.reload();
            }
            refresh_all(ui, state);
        }
    }
}

pub fn browse_exe(_ui: &AppWindow, state: &mut AppState) {
    let Some(entry_id) = state.view.detail_id.clone() else {
        return;
    };
    if state.removing_id.as_deref() == Some(entry_id.as_str()) {
        return;
    }
    // The chooser (if open) stays open behind the file picker; picking
    // a file applies it and closes the chooser, cancelling returns to it.
    let start_dir = state.lib.get(&entry_id).map(|entry| {
        let installed = state.lib.valid_installed(entry);
        util::installed_browse_start_dir(&state.lib.profile_dir(entry), installed.as_deref())
    });
    std::thread::spawn(move || {
        let mut dialog = rfd::FileDialog::new()
            .set_title("Choose the game executable (inside the isolated profile)");
        if let Some(dir) = start_dir {
            dialog = dialog.set_directory(dir);
        }
        let picked = dialog
            .add_filter("Windows executable", &["exe"])
            .pick_file();
        if let Some(path) = picked {
            let _ = slint::invoke_from_event_loop(move || {
                with_app(move |ui, state| {
                    apply_installed(ui, state, &entry_id, path);
                    // Close only the chooser this picker belonged
                    // to, never a dialog opened in the meantime.
                    if util::async_may_close_dialog(
                        state.dialogs.current.kind.as_i32(),
                        DialogKind::Chooser.as_i32(),
                    ) {
                        close_dialog(ui, state);
                    }
                });
            });
        }
    });
}

pub fn clear_installed(ui: &AppWindow, state: &mut AppState) {
    let Some(entry_id) = state.view.detail_id.clone() else {
        return;
    };
    if state.removing_id.as_deref() == Some(entry_id.as_str()) || state.running.is_some() {
        return;
    }
    match state.lib.set_installed_exe(&entry_id, None) {
        Ok(()) => {
            persist(ui, state);
            show_info(
                ui,
                state,
                "Installed executable cleared. Run Detect or Browse to set it again.",
            );
            refresh_all(ui, state);
        }
        Err(e) => show_error(ui, state, &format!("{e}")),
    }
}

pub fn change_cover(_ui: &AppWindow, state: &mut AppState) {
    let Some(entry_id) = state.view.detail_id.clone() else {
        return;
    };
    if state.removing_id.as_deref() == Some(entry_id.as_str()) {
        return;
    }
    std::thread::spawn(move || {
        let picked = rfd::FileDialog::new()
            .set_title("Choose cover art")
            .add_filter("Image", &["png", "jpg", "jpeg", "webp", "ico"])
            .pick_file();
        let Some(path) = picked else {
            return;
        };
        let ext = path
            .extension()
            .map(|e| e.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_else(|| "png".to_string());
        if !util::is_supported_cover_ext(&ext) {
            let _ = slint::invoke_from_event_loop(move || {
                with_app(|ui, state| {
                    show_error(ui, state, "cover must be a PNG, JPEG, WebP or ICO image")
                });
            });
            return;
        }
        let result = std::fs::File::open(&path).and_then(|f| {
            use std::io::Read;
            let mut buf = Vec::new();
            f.take(16 * 1024 * 1024).read_to_end(&mut buf)?;
            Ok(buf)
        });
        let _ = slint::invoke_from_event_loop(move || {
            with_app(move |ui, state| match result {
                Ok(bytes) if !bytes.is_empty() => {
                    match state.lib.store_cover(&entry_id, &bytes, &ext) {
                        Ok(_) => {
                            invalidate_cover(state, &entry_id);
                            persist(ui, state);
                            refresh_all(ui, state);
                        }
                        Err(e) => show_error(ui, state, &format!("could not save the cover: {e}")),
                    }
                }
                Ok(_) => show_error(ui, state, "that image file is empty"),
                Err(e) => show_error(ui, state, &format!("could not read the image: {e}")),
            });
        });
    });
}

pub fn remove_game_clicked(ui: &AppWindow, state: &mut AppState) {
    let Some(entry_id) = state.view.detail_id.clone() else {
        return;
    };
    let Some(entry) = state.lib.get(&entry_id).cloned() else {
        return;
    };
    if state.removing_id.is_some() {
        show_error(ui, state, "another removal is already in progress");
        return;
    }
    if state
        .running
        .as_ref()
        .map(|r| r.entry_id == entry_id)
        .unwrap_or(false)
    {
        show_error(ui, state, "stop the game before removing it");
        return;
    }
    open_dialog(
        ui,
        state,
        DialogState {
            kind: DialogKind::RemoveGame,
            title: format!("Remove {}?", entry.name),
            body: "This deletes the isolated profile, including the installed game, saves and settings inside it, and removes the entry from your library. The original executable folder is not touched. This cannot be undone.".to_string(),
            confirm_label: "Remove".to_string(),
            danger: true,
            target_id: Some(entry_id),
            ..DialogState::default()
        },
    );
}

pub(crate) fn confirm_remove(ui: &AppWindow, state: &mut AppState) {
    let Some(entry_id) = state.dialogs.current.target_id.clone() else {
        close_dialog(ui, state);
        return;
    };
    let Some(entry) = state.lib.get(&entry_id).cloned() else {
        close_dialog(ui, state);
        return;
    };
    // Lock the entry for the whole async removal: Detail actions for
    // it stay disabled until the profile is really gone (or failed).
    state.removing_id = Some(entry_id.clone());
    let base = state.base.clone();
    let sandbox_profile = entry.profile.clone();
    show_info(ui, state, &format!("Removing {}…", entry.name));
    refresh_detail(ui, state, false);
    refresh_library(ui, state);
    close_dialog(ui, state);
    // Executor first (it refuses while the scope is running), library
    // entry only after the isolated profile is really gone.
    std::thread::spawn(move || {
        let result = (|| -> Result<(), String> {
            let scopes = vaultplay_exec::running_scopes(&sandbox_profile)
                .map_err(|e| format!("could not check whether it is running: {e}"))?;
            if !scopes.is_empty() {
                return Err(format!(
                    "the isolated profile is still running ({})",
                    scopes.join(", ")
                ));
            }
            vaultplay_exec::remove_profile(&base, &sandbox_profile).map_err(|e| format!("{e}"))
        })();
        let _ = slint::invoke_from_event_loop(move || {
            with_app(move |ui, state| {
                state.removing_id = None;
                match result {
                    Ok(()) => match state.lib.remove(&entry_id) {
                        Ok(_removed) => {
                            state.log.logs.remove(&entry_id);
                            state.view.detail_id = None;
                            state.view.page = 0;
                            ui.set_page(0);
                            persist(ui, state);
                            show_info(ui, state, "Game removed.");
                            refresh_library(ui, state);
                        }
                        Err(e) => {
                            show_error(
                            ui,
                            state,
                            &format!(
                                "isolated profile deleted, but the library entry could not be removed: {e}"
                            ),
                        );
                            if !state.lib.has_unsaved_changes() {
                                let _ = state.lib.reload();
                            }
                            refresh_all(ui, state);
                        }
                    },
                    Err(e) => {
                        show_error(ui, state, &format!("could not remove the game: {e}"));
                        refresh_all(ui, state);
                    }
                }
            });
        });
    });
}

// ---------------------------------------------------------------------
// Per-game sandbox panel and settings
// ---------------------------------------------------------------------

pub fn sb_profile_changed(ui: &AppWindow, state: &mut AppState, index: i32) {
    if state.removing_id.is_some() && state.removing_id == state.view.detail_id {
        refresh_detail(ui, state, false);
        return;
    }
    let (Some(entry_id), Some(profile)) = (
        state.view.detail_id.clone(),
        state.lib.profiles().get(index.max(0) as usize).cloned(),
    ) else {
        return;
    };
    if let Some(entry) = state.lib.get_mut(&entry_id) {
        entry.sandbox_profile = profile.id.clone();
    }
    persist(ui, state);
    refresh_library(ui, state);
    refresh_detail(ui, state, false);
}

pub fn sb_category_changed(ui: &AppWindow, state: &mut AppState, index: i32) {
    if state.removing_id.is_some() && state.removing_id == state.view.detail_id {
        refresh_detail(ui, state, false);
        return;
    }
    let (Some(entry_id), Some(category)) = (
        state.view.detail_id.clone(),
        category_names().get(index.max(0) as usize).cloned(),
    ) else {
        return;
    };
    if let Some(entry) = state.lib.get_mut(&entry_id) {
        entry.category = category;
    }
    persist(ui, state);
    refresh_library(ui, state);
    refresh_detail(ui, state, false);
}

// --------------------------------------------------------------------
// Backup/export, restore and reinstall (issue #3)
// --------------------------------------------------------------------

fn backup_stamp() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

pub fn export_backup_clicked(ui: &AppWindow, state: &mut AppState) {
    export_backup_flow(ui, state, None);
}

pub fn export_game_backup_clicked(ui: &AppWindow, state: &mut AppState) {
    let Some(entry_id) = state.view.detail_id.clone() else {
        return;
    };
    export_backup_flow(ui, state, Some(entry_id));
}

fn export_backup_flow(ui: &AppWindow, state: &mut AppState, only: Option<String>) {
    if state.backup_busy {
        show_error(ui, state, "a backup export/import is already running");
        return;
    }
    if state.running.is_some() {
        show_error(
            ui,
            state,
            "stop the running game before exporting a backup, so saves are not copied mid-write",
        );
        return;
    }
    if !persist(ui, state) {
        return;
    }
    state.backup_busy = true;
    show_info(ui, state, "Preparing backup…");
    let base = state.base.clone();
    std::thread::spawn(move || {
        let picked = rfd::FileDialog::new()
            .set_title("Choose where to create the backup folder")
            .pick_folder();
        let result = picked.map(|folder| {
            let name = match &only {
                Some(id) => format!("vaultplay-{id}-backup-{}", backup_stamp()),
                None => format!("vaultplay-backup-{}", backup_stamp()),
            };
            let dest = folder.join(name);
            Library::open(base)
                .and_then(|lib| lib.export_backup(&dest, only.as_deref()))
                .map_err(|e| format!("{e}"))
        });
        let _ = slint::invoke_from_event_loop(move || {
            with_app(move |ui, state| {
                state.backup_busy = false;
                match result {
                    Some(Ok(report)) => {
                        show_info(
                            ui,
                            state,
                            &format!(
                                "Backup exported to {} ({} game(s), {} file(s)). The installed game itself is not copied; it reinstalls from its source.",
                                report.path.display(),
                                report.entries,
                                report.files
                            ),
                        );
                        for warning in &report.warnings {
                            show_error(ui, state, &format!("backup warning: {warning}"));
                        }
                    }
                    Some(Err(e)) => show_error(ui, state, &format!("could not export backup: {e}")),
                    None => {}
                }
            });
        });
    });
}

pub fn import_backup_clicked(ui: &AppWindow, state: &mut AppState) {
    if state.backup_busy {
        show_error(ui, state, "a backup export/import is already running");
        return;
    }
    if state.running.is_some() {
        show_error(ui, state, "stop the running game before importing a backup");
        return;
    }
    if !persist(ui, state) {
        return;
    }
    state.backup_busy = true;
    show_info(ui, state, "Preparing backup import…");
    let base = state.base.clone();
    std::thread::spawn(move || {
        let picked = rfd::FileDialog::new()
            .set_title("Choose a VaultPlay backup folder")
            .pick_folder();
        let result = picked.map(|folder| {
            Library::open(base)
                .and_then(|mut lib| lib.import_backup(&folder))
                .map_err(|e| format!("{e}"))
        });
        let _ = slint::invoke_from_event_loop(move || {
            with_app(move |ui, state| {
                state.backup_busy = false;
                match result {
                    Some(Ok(report)) => {
                        // Reload only when it cannot discard edits;
                        // backup_busy already blocked editing, so
                        // this is the belt-and-braces check.
                        if state.lib.has_unsaved_changes() {
                            show_error(
                                ui,
                                state,
                                "backup imported, but unsaved changes were kept instead of reloading; save and reopen to see the imported games",
                            );
                        } else if let Err(e) = state.lib.reload() {
                            show_error(
                                ui,
                                state,
                                &format!(
                                    "backup imported, but the library could not be reloaded: {e}"
                                ),
                            );
                        }
                        refresh_all(ui, state);
                        show_info(
                            ui,
                            state,
                            &format!(
                                "Backup imported: {} game(s) added, {} already in the library and left untouched.",
                                report.entries, report.skipped_entries
                            ),
                        );
                        for warning in &report.warnings {
                            show_error(ui, state, &format!("backup warning: {warning}"));
                        }
                    }
                    Some(Err(e)) => show_error(ui, state, &format!("could not import backup: {e}")),
                    None => {}
                }
            });
        });
    });
}

/// Reinstall from the setup executable over the existing isolated
/// profile: saves, settings and the Wine prefix stay; only the
/// installed-executable pointer is cleared before Install runs.
pub fn reinstall_game_clicked(ui: &AppWindow, state: &mut AppState) {
    let Some(entry_id) = state.view.detail_id.clone() else {
        return;
    };
    if state.running.is_some() || state.removing_id.as_deref() == Some(entry_id.as_str()) {
        show_error(ui, state, "stop the game before reinstalling it");
        return;
    }
    match state.lib.prepare_reinstall(&entry_id) {
        Ok(entry) => {
            persist(ui, state);
            show_info(
                ui,
                state,
                &format!(
                    "Reinstalling {} over its existing profile; saves and settings are kept.",
                    entry.name
                ),
            );
            refresh_all(ui, state);
            crate::runner::start_run(ui, state, &entry_id, RunKind::Install);
        }
        Err(e) => show_error(ui, state, &format!("{e}")),
    }
}
