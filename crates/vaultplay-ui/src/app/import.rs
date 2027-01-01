//! Split from the former single-file app module; see `app.rs`.

use super::{
    append_game_log, apply_installed, close_dialog, confirm_add, confirm_profile_dialog,
    confirm_remove, open_dialog, open_dialog_queued, persist, refresh_all, refresh_candidates,
    refresh_detail, refresh_dialog, refresh_library, refresh_multiplayer_target, refresh_settings,
    show_error, show_execution_error, show_info, with_app, AppState, AppWindow, DialogKind,
    DialogState, HashSet, ImportCandidate, Instant,
};

#[cfg(debug_assertions)]
pub fn open_import_preview_snapshot(
    ui: &AppWindow,
    state: &mut AppState,
    report: vaultplay_core::ImportReport,
) {
    open_import_preview(ui, state, "Import games", report)
}

pub(crate) fn open_import_preview(
    ui: &AppWindow,
    state: &mut AppState,
    title: &str,
    report: vaultplay_core::ImportReport,
) {
    let existing: HashSet<String> = state
        .lib
        .entries()
        .iter()
        .map(|e| e.source_exe.clone())
        .collect();
    let candidates: Vec<ImportCandidate> = report
        .candidates
        .into_iter()
        .filter(|c| !existing.contains(&c.exe.to_string_lossy().into_owned()))
        .collect();
    if candidates.is_empty() {
        show_info(ui, state, "No new games were found to import.");
        return;
    }
    let selected: HashSet<usize> = (0..candidates.len()).collect();
    // Async result: queue behind a dialog being edited instead of
    // replacing it and discarding the user's input.
    open_dialog_queued(
        ui,
        state,
        DialogState {
            kind: DialogKind::ImportPreview,
            title: title.to_string(),
            body: format!(
                "Select the games to add. Each gets its own isolated profile; nothing runs during import.{}",
                if report.truncated {
                    " The scan hit a safety cap, so some games may be missing."
                } else {
                    ""
                }
            ),
            confirm_label: format!("Import {} games", candidates.len()),
            import_candidates: candidates,
            import_selected: selected,
            ..DialogState::default()
        },
    );
}

pub fn import_folder_clicked(ui: &AppWindow, state: &mut AppState) {
    if state.import_loading {
        return;
    }
    state.import_loading = true;
    refresh_settings(ui, state, false);
    std::thread::spawn(|| {
        let picked = rfd::FileDialog::new()
            .set_title("Import games from a folder")
            .pick_folder();
        let result = picked.map(|folder| vaultplay_core::scan_import_folder(&folder));
        let _ = slint::invoke_from_event_loop(move || {
            with_app(move |ui, state| {
                state.import_loading = false;
                match result {
                    Some(Ok(report)) => {
                        open_import_preview(ui, state, "Import from folder", report)
                    }
                    Some(Err(e)) => show_error(ui, state, &format!("import scan failed: {e}")),
                    None => {}
                }
                refresh_settings(ui, state, false);
            });
        });
    });
}

pub fn import_steam_clicked(ui: &AppWindow, state: &mut AppState) {
    if state.import_loading {
        return;
    }
    state.import_loading = true;
    refresh_settings(ui, state, false);
    let home = vaultplay_exec::HostEnv::from_env().home;
    std::thread::spawn(move || {
        let report = vaultplay_core::scan_steam_library(&home);
        let _ = slint::invoke_from_event_loop(move || {
            with_app(move |ui, state| {
                state.import_loading = false;
                open_import_preview(ui, state, "Import Steam games", report);
                refresh_settings(ui, state, false);
            });
        });
    });
}

pub fn import_item_toggled(ui: &AppWindow, state: &mut AppState, index: i32) {
    if index < 0 || index as usize >= state.dialogs.current.import_candidates.len() {
        return;
    }
    let index = index as usize;
    if !state.dialogs.current.import_selected.remove(&index) {
        state.dialogs.current.import_selected.insert(index);
    }
    state.dialogs.current.confirm_label = format!(
        "Import {} games",
        state.dialogs.current.import_selected.len()
    );
    state.dialogs.current.confirm_enabled = !state.dialogs.current.import_selected.is_empty();
    refresh_dialog(ui, state);
    state.dialogs.focus_slot = 8 + index as i32;
    state.dialogs.focus_token = state.dialogs.focus_token.wrapping_add(1);
    ui.set_dlg_focus_index(state.dialogs.focus_slot);
    ui.set_dlg_focus_token(state.dialogs.focus_token);
}

pub(crate) fn confirm_import(ui: &AppWindow, state: &mut AppState) {
    let selected: Vec<ImportCandidate> = state
        .dialogs
        .current
        .import_candidates
        .iter()
        .enumerate()
        .filter(|(i, _)| state.dialogs.current.import_selected.contains(i))
        .map(|(_, c)| c.clone())
        .collect();
    let mut added = 0usize;
    let mut skipped = Vec::new();
    for candidate in selected {
        let options = vaultplay_core::AddOptions {
            name: Some(candidate.name.clone()),
            sandbox_profile: Some(state.lib.active_profile().to_string()),
            category: Some("Games".to_string()),
            confirmed_generic_parent: false,
            steam_app_id: candidate.steam_app_id,
        };
        match state.lib.add(&candidate.exe, options) {
            Ok(entry) => {
                if let Err(e) = vaultplay_exec::ensure_profile(&state.base, &entry.profile) {
                    // Roll the entry back out: a skipped import must
                    // not leave (or save) a half-added game.
                    state.lib.discard_entry(&entry.id);
                    skipped.push(format!("{}: {e}", candidate.name));
                } else {
                    added += 1;
                }
            }
            Err(e) => skipped.push(format!("{}: {e}", candidate.name)),
        }
    }
    // Nothing added (all skipped): do not save at all.
    if added > 0 {
        persist(ui, state);
    }
    close_dialog(ui, state);
    refresh_library(ui, state);
    if added > 0 {
        show_info(ui, state, &format!("Imported {added} game(s)."));
    }
    if !skipped.is_empty() {
        show_error(
            ui,
            state,
            &format!("Some imports were skipped: {}", skipped.join("; ")),
        );
    }
}

pub fn sb_args_edited(ui: &AppWindow, _state: &mut AppState, launch: &str, install: &str) {
    let error = vaultplay_core::parse_command_args(launch)
        .and_then(|_| vaultplay_core::parse_command_args(install))
        .err()
        .map(|e| e.to_string())
        .unwrap_or_default();
    ui.set_sb_args_error(error.into());
}

pub fn sb_args_commit(ui: &AppWindow, state: &mut AppState, launch: &str, install: &str) -> bool {
    let Some(entry_id) = state.view.detail_id.clone() else {
        return false;
    };
    let launch_args = match vaultplay_core::parse_command_args(launch) {
        Ok(args) => args,
        Err(e) => {
            ui.set_sb_args_error(e.to_string().into());
            return false;
        }
    };
    let install_args = match vaultplay_core::parse_command_args(install) {
        Ok(args) => args,
        Err(e) => {
            ui.set_sb_args_error(e.to_string().into());
            return false;
        }
    };
    ui.set_sb_args_error(String::new().into());
    ui.set_sb_launch_args(vaultplay_core::format_command_args(&launch_args).into());
    ui.set_sb_install_args(vaultplay_core::format_command_args(&install_args).into());
    let changed = state
        .lib
        .get(&entry_id)
        .map(|e| e.launch_args != launch_args || e.install_args != install_args)
        .unwrap_or(false);
    if changed {
        if let Some(entry) = state.lib.get_mut(&entry_id) {
            entry.launch_args = launch_args;
            entry.install_args = install_args;
        }
        if persist(ui, state) {
            ui.set_sb_saved(true);
            state.sb_saved_at = Some(Instant::now());
        }
    }
    true
}

pub(crate) fn confirm_dll_prompt(ui: &AppWindow, state: &mut AppState) {
    let Some(entry_id) = state.dialogs.current.target_id.clone() else {
        close_dialog(ui, state);
        return;
    };
    if state.dll.download_cancel.is_some() {
        show_info(ui, state, "A redistributable download is already running.");
        close_dialog(ui, state);
        return;
    }
    let packages = state.dialogs.current.dll_packages.clone();
    state.dll.missing = state.dialogs.current.dll_missing.clone();
    state.dll.return_kind = state.dialogs.current.pending_run;
    close_dialog(ui, state);
    let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    state.dll.download_cancel = Some(cancel.clone());
    ui.set_dll_download_label("Downloading official redistributable(s)…".into());
    let base = state.base.clone();
    let total = packages.len();
    std::thread::spawn(move || {
        let mut result: std::result::Result<(), String> = Ok(());
        for (index, package) in packages.iter().enumerate() {
            let name = package.name;
            let mut last_mb = u64::MAX;
            let mut progress = |downloaded: u64| {
                // Update the row at most once per downloaded MB.
                let mb = downloaded / (1024 * 1024);
                if mb == last_mb {
                    return;
                }
                last_mb = mb;
                let label = format!(
                    "Downloading {} ({}/{}) — {} MB downloaded",
                    name,
                    index + 1,
                    total,
                    mb
                );
                let _ = slint::invoke_from_event_loop(move || {
                    with_app(move |ui, _state| {
                        ui.set_dll_download_label(label.into());
                    });
                });
            };
            if let Err(e) = vaultplay_core::download_dll_package_progress(
                &base,
                package,
                &cancel,
                &mut progress,
            ) {
                result = Err(e.to_string());
                break;
            }
        }
        let _ = slint::invoke_from_event_loop(move || {
            with_app(move |ui, state| {
                state.dll.download_cancel = None;
                ui.set_dll_download_label(String::new().into());
                match result {
                    Ok(()) => {
                        state.dll.entry_id = Some(entry_id.clone());
                        state.dll.queue =
                            packages.into_iter().map(|package| (package, 0)).collect();
                        crate::runner::start_next_redist(ui, state);
                    }
                    Err(e) if e.contains("cancelled") => {
                        state.dll.return_kind = None;
                        state.dll.missing.clear();
                        state.dll.queue.clear();
                        state.dll.entry_id = None;
                        state.dll.current = None;
                        append_game_log(
                            ui,
                            state,
                            &entry_id,
                            &["redistributable download cancelled; nothing was installed"
                                .to_string()],
                        );
                        show_info(ui, state, "Redistributable download cancelled.");
                        refresh_all(ui, state);
                    }
                    Err(e) => {
                        state.dll.return_kind = None;
                        state.dll.missing.clear();
                        state.dll.queue.clear();
                        state.dll.entry_id = None;
                        state.dll.current = None;
                        show_execution_error(
                            ui,
                            state,
                            &entry_id,
                            &format!("redistributable download failed: {e}"),
                        );
                    }
                }
            });
        });
    });
}

pub fn dll_download_cancel_clicked(ui: &AppWindow, state: &mut AppState) {
    if let Some(cancel) = &state.dll.download_cancel {
        cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        ui.set_dll_download_label("Cancelling download…".into());
    }
}

// ---------------------------------------------------------------------
// Dialog dispatch
// ---------------------------------------------------------------------

pub fn dialog_confirm(ui: &AppWindow, state: &mut AppState) {
    if state.backup_busy
        && !matches!(
            state.dialogs.current.kind,
            DialogKind::Message
                | DialogKind::About
                | DialogKind::ProfileMenu
                | DialogKind::None
                | DialogKind::CloseRunning
        )
    {
        show_error(
            ui,
            state,
            "a backup export/import is running; wait for it to finish before editing",
        );
        return;
    }
    match state.dialogs.current.kind {
        DialogKind::Add => confirm_add(ui, state),
        DialogKind::NewProfile
        | DialogKind::RenameProfile
        | DialogKind::ManageProfile
        | DialogKind::DeleteProfile => confirm_profile_dialog(ui, state),
        DialogKind::RemoveGame => confirm_remove(ui, state),
        DialogKind::NetworkOn => {
            if let Some(entry_id) = state.dialogs.current.target_id.clone() {
                if let Some(entry) = state.lib.get_mut(&entry_id) {
                    entry.set_network_mode("lan");
                }
                persist(ui, state);
                refresh_multiplayer_target(ui, state);
                close_dialog(ui, state);
            } else {
                // Settings default (no target entry).
                state.lib.settings_mut().set_network_default("lan");
                persist(ui, state);
                refresh_settings(ui, state, false);
                close_dialog(ui, state);
            }
        }
        DialogKind::WriteFolder => {
            if let Some(entry_id) = state.dialogs.current.target_id.clone() {
                if let Some(entry) = state.lib.get_mut(&entry_id) {
                    entry.write_game_dir = true;
                }
                persist(ui, state);
                refresh_detail(ui, state, false);
            }
            close_dialog(ui, state);
        }
        DialogKind::GenericParent => {
            let target = state.dialogs.current.target_id.clone();
            let pending = state.dialogs.current.pending_run;
            close_dialog(ui, state);
            if let Some(entry_id) = target {
                match state.lib.confirm_generic_parent(&entry_id) {
                    Ok(()) => {
                        persist(ui, state);
                        if let Some(kind) = pending {
                            crate::runner::start_run(ui, state, &entry_id, kind);
                        }
                    }
                    Err(e) => show_execution_error(ui, state, &entry_id, &format!("{e}")),
                }
            }
        }
        DialogKind::Chooser => {
            let target = state.dialogs.current.target_id.clone();
            let candidate = state
                .dialogs
                .current
                .candidates
                .get(state.dialogs.current.candidate_index)
                .cloned();
            if let (Some(entry_id), Some(candidate)) = (target, candidate) {
                apply_installed(ui, state, &entry_id, candidate.host_path.clone());
            }
            close_dialog(ui, state);
        }
        DialogKind::CloseRunning => {
            // Stop synchronously first; only quit once the sandbox is
            // actually down (or definitively killed).
            if crate::runner::stop_run_sync(ui, state) {
                state.close_confirmed = true;
                state.closing = true;
                close_dialog(ui, state);
                let _ = slint::quit_event_loop();
            } else {
                close_dialog(ui, state);
                if let Some(entry_id) = state.running.as_ref().map(|run| run.entry_id.clone()) {
                    show_execution_error(
                        ui,
                        state,
                        &entry_id,
                        "the sandbox did not stop, so VaultPlay stayed open",
                    );
                } else {
                    show_error(
                        ui,
                        state,
                        "the sandbox did not stop, so VaultPlay stayed open",
                    );
                }
            }
        }
        DialogKind::ImportPreview => confirm_import(ui, state),
        DialogKind::DllPrompt => confirm_dll_prompt(ui, state),
        DialogKind::Changelog => {
            state.lib.settings_mut().last_seen_version =
                Some(env!("CARGO_PKG_VERSION").to_string());
            persist(ui, state);
            close_dialog(ui, state);
        }
        DialogKind::ProtonSetup => close_dialog(ui, state),
        DialogKind::Message | DialogKind::About | DialogKind::ProfileMenu | DialogKind::None => {
            close_dialog(ui, state)
        }
    }
}

pub fn dialog_cancel(ui: &AppWindow, state: &mut AppState) {
    if state.dialogs.current.kind == DialogKind::ProtonSetup {
        state.lib.settings_mut().proton_onboarding_dismissed = true;
        persist(ui, state);
    }
    if state.dialogs.current.kind == DialogKind::Changelog {
        state.lib.settings_mut().last_seen_version = Some(env!("CARGO_PKG_VERSION").to_string());
        persist(ui, state);
    }
    // close_dialog drains queued dialogs and the add queue for every
    // kind, and restores focus when nothing else opens.
    close_dialog(ui, state);
    if state.view.page == 1 {
        refresh_detail(ui, state, false);
    }
    if state.view.page == 2 {
        refresh_settings(ui, state, false);
    }
}

/// Enter key: confirms, except on destructive dialogs where Cancel is
/// the safe default.
pub fn dialog_enter(ui: &AppWindow, state: &mut AppState) {
    match state.dialogs.current.kind {
        DialogKind::RemoveGame
        | DialogKind::DeleteProfile
        | DialogKind::CloseRunning
        | DialogKind::WriteFolder
        | DialogKind::NetworkOn
        | DialogKind::DllPrompt => dialog_cancel(ui, state),
        DialogKind::ProfileMenu | DialogKind::ProtonSetup => {}
        DialogKind::Add => {
            if state.dialogs.current.warning.is_empty() || ui.get_dlg_ack() {
                dialog_confirm(ui, state);
            }
        }
        _ => dialog_confirm(ui, state),
    }
}

pub fn candidate_clicked(ui: &AppWindow, state: &mut AppState, index: i32) {
    if index >= 0 && (index as usize) < state.dialogs.current.candidates.len() {
        state.dialogs.current.candidate_index = index as usize;
        refresh_candidates(ui, state);
        // The model rebuild recreates the buttons; put focus back.
        state.dialogs.focus_slot = 8 + index;
        state.dialogs.focus_token = state.dialogs.focus_token.wrapping_add(1);
        ui.set_dlg_focus_index(state.dialogs.focus_slot);
        ui.set_dlg_focus_token(state.dialogs.focus_token);
    }
}

pub fn about_clicked(ui: &AppWindow, state: &mut AppState) {
    open_dialog(
        ui,
        state,
        DialogState {
            kind: DialogKind::About,
            title: format!("VaultPlay {}", env!("CARGO_PKG_VERSION")),
            body: "An isolated game library for Linux. Games run in a per-game profile with your real home invisible; network and limits follow the defaults shown when you add each game.".to_string(),
            ..DialogState::default()
        },
    );
}

pub fn open_url(_ui: &AppWindow, _state: &mut AppState, url: &str) {
    // Only the fixed attribution link is ever passed here.
    if url == "https://slint.dev" {
        let _ = std::process::Command::new("xdg-open").arg(url).spawn();
    }
}
