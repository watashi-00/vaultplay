//! Sandbox process execution: spawn the argv built by vaultplay-exec
//! (never a shell), stream merged stdout/stderr into the log in ~50ms
//! batches, credit playtime while running, and handle Stop.

use std::sync::atomic::Ordering;
use std::time::Duration;

use super::{prompt_dll_packages, start_next_redist};
use crate::app::{
    append_game_log, detect_flow, open_dialog_queued, refresh_all, refresh_detail, refresh_entry,
    refresh_library, show_error, show_execution_error, show_info, sync_banner, with_app, AppState,
    DialogKind, DialogState, RunKind,
};
use crate::util;
use crate::AppWindow;

pub(super) fn append_log_generation(
    ui: &AppWindow,
    state: &mut AppState,
    entry_id: &str,
    generation: u64,
    lines: &[String],
) {
    if state.log.generations.get(entry_id) == Some(&generation) {
        append_game_log(ui, state, entry_id, lines);
    }
}

pub(super) fn finish_run(
    ui: &AppWindow,
    state: &mut AppState,
    entry_id: &str,
    kind: RunKind,
    exit_code: Option<i32>,
    was_stopped: bool,
    final_lines: Vec<String>,
) {
    append_game_log(ui, state, entry_id, &final_lines);
    // Credit the remaining playtime for this session.
    if let Some(run) = &state.running {
        if run.entry_id == entry_id && kind == RunKind::Play {
            let elapsed = run.started.elapsed().as_secs();
            let remaining = elapsed.saturating_sub(run.credited_seconds);
            if remaining > 0 {
                if let Err(e) = state.lib.add_play_seconds(entry_id, remaining) {
                    show_execution_error(
                        ui,
                        state,
                        entry_id,
                        &format!("could not credit playtime: {e}"),
                    );
                }
            }
        }
    }
    state.running = None;
    if let Err(e) = state.lib.save() {
        show_execution_error(
            ui,
            state,
            entry_id,
            &format!("could not save the library: {e}"),
        );
    }

    let code_label = match exit_code {
        Some(code) => format!("exit code {code}"),
        None => "terminated by signal".to_string(),
    };
    append_game_log(ui, state, entry_id, &[format!("— finished ({code_label})")]);
    ui.set_busy(false);
    ui.set_stopping(false);

    if state.dll.timed_out {
        state.dll.timed_out = false;
        state.dll.queue.clear();
        state.dll.entry_id = None;
        state.dll.current = None;
        show_execution_error(
            ui,
            state,
            entry_id,
            "the redistributable installer timed out after 10 minutes and was stopped",
        );
        refresh_entry(ui, state, entry_id);
        return;
    }
    if was_stopped {
        // Stopping a redist install must leave no orphan DLL state:
        // queue/current/return are cleared and any DirectX
        // extraction is cleaned, exactly like a failed install.
        if kind == RunKind::Redist {
            if let Some((package, _)) = state.dll.current.take() {
                if package.id == "directx-jun2010" {
                    if let Some(dir) = state
                        .lib
                        .get(entry_id)
                        .map(|entry| state.lib.profile_dir(entry))
                    {
                        vaultplay_core::cleanup_directx_extraction(&dir);
                    }
                }
                if let Some(entry) = state.lib.get_mut(entry_id) {
                    if !entry
                        .dll_packages_attempted
                        .iter()
                        .any(|id| id == package.id)
                    {
                        entry.dll_packages_attempted.push(package.id.to_string());
                    }
                }
                let _ = state.lib.save();
            }
            state.dll.queue.clear();
            state.dll.entry_id = None;
            state.dll.return_kind = None;
            state.dll.missing.clear();
        }
        show_info(ui, state, "Stopped.");
        refresh_entry(ui, state, entry_id);
        return;
    }

    if kind != RunKind::Redist {
        // Borrow the log text; cloning up to 20k lines just to scan
        // for missing-DLL markers is pure waste.
        let missing = state
            .log
            .logs
            .get(entry_id)
            .map(|log| vaultplay_core::detect_missing_dlls(log.text()))
            .unwrap_or_default();
        if !missing.is_empty() {
            let entry = state.lib.get(entry_id).cloned();
            // Architecture from the pre-scan cache only: re-reading
            // the PE on the UI thread here would stall the window.
            let arch = entry.as_ref().and_then(|entry| {
                let exe = state
                    .lib
                    .valid_installed(entry)
                    .unwrap_or_else(|| std::path::PathBuf::from(&entry.source_exe));
                state
                    .dll
                    .prescan_cache
                    .get(&exe.to_string_lossy().into_owned())
                    .and_then(|(_, _, imports)| imports.as_ref())
                    .and_then(|imports| imports.arch)
            });
            let packages: Vec<&'static vaultplay_core::DllPackage> =
                vaultplay_core::packages_for_missing_arch(&missing, arch)
                    .into_iter()
                    .filter(|package| {
                        !entry
                            .as_ref()
                            .map(|e| e.dll_packages_installed.iter().any(|id| id == package.id))
                            .unwrap_or(false)
                    })
                    .collect();
            if !packages.is_empty() {
                prompt_dll_packages(
                    ui,
                    state,
                    entry_id,
                    &missing,
                    packages,
                    Some(kind),
                    "in the log",
                );
                return;
            }
            let unknown = vaultplay_core::unknown_missing_dlls(&missing);
            if !unknown.is_empty() && exit_code != Some(0) {
                append_game_log(
                    ui,
                    state,
                    entry_id,
                    &[format!(
                        "warning: missing DLL(s) with no known official package: {}",
                        unknown.join(", ")
                    )],
                );
                show_execution_error(
                    ui,
                    state,
                    entry_id,
                    &format!(
                        "missing DLL(s) {}: no official redistributable package is known. {}",
                        unknown.join(", "),
                        unknown
                            .iter()
                            .filter_map(|dll| vaultplay_core::dll_guidance(dll))
                            .collect::<Vec<_>>()
                            .join(" ")
                    ),
                );
                refresh_all(ui, state);
                return;
            }
        }
    }

    match kind {
        RunKind::Redist => {
            if vaultplay_core::redist_exit_is_success(exit_code) {
                let current = state.dll.current.take();
                if let Some((package, step)) = current {
                    let is_final = package.second_command.is_none() || step > 0;
                    if is_final {
                        let profile_dir = state
                            .lib
                            .get(entry_id)
                            .map(|entry| state.lib.profile_dir(entry));
                        let absent = profile_dir
                            .as_ref()
                            .map(|dir| {
                                vaultplay_core::verify_package_dlls(
                                    dir,
                                    package,
                                    &state.dll.missing,
                                )
                            })
                            .unwrap_or_default();
                        if package.id == "directx-jun2010" {
                            if let Some(dir) = &profile_dir {
                                vaultplay_core::cleanup_directx_extraction(dir);
                            }
                        }
                        if absent.is_empty() {
                            if let Some(entry) = state.lib.get_mut(entry_id) {
                                if !entry
                                    .dll_packages_installed
                                    .iter()
                                    .any(|id| id == package.id)
                                {
                                    entry.dll_packages_installed.push(package.id.to_string());
                                }
                                entry.dll_packages_attempted.retain(|id| id != package.id);
                            }
                            if let Err(e) = state.lib.save() {
                                show_execution_error(
                                    ui,
                                    state,
                                    entry_id,
                                    &format!("could not save the library: {e}"),
                                );
                            }
                        } else {
                            if let Some(entry) = state.lib.get_mut(entry_id) {
                                if !entry
                                    .dll_packages_attempted
                                    .iter()
                                    .any(|id| id == package.id)
                                {
                                    entry.dll_packages_attempted.push(package.id.to_string());
                                }
                            }
                            let _ = state.lib.save();
                            state.dll.queue.clear();
                            state.dll.entry_id = None;
                            state.dll.return_kind = None;
                            show_execution_error(
                                ui,
                                state,
                                entry_id,
                                &format!(
                                    "{} exited with {code_label} but {} still missing from the profile; not relaunching",
                                    package.name,
                                    absent.join(", ")
                                ),
                            );
                            refresh_all(ui, state);
                            return;
                        }
                    }
                }
                refresh_all(ui, state);
                start_next_redist(ui, state);
            } else {
                if let Some((package, _)) = state.dll.current.take() {
                    if let Some(entry) = state.lib.get_mut(entry_id) {
                        if !entry
                            .dll_packages_attempted
                            .iter()
                            .any(|id| id == package.id)
                        {
                            entry.dll_packages_attempted.push(package.id.to_string());
                        }
                    }
                    let _ = state.lib.save();
                }
                state.dll.queue.clear();
                state.dll.entry_id = None;
                state.dll.return_kind = None;
                show_execution_error(
                    ui,
                    state,
                    entry_id,
                    &format!("the redistributable installer exited with {code_label}"),
                );
                refresh_entry(ui, state, entry_id);
            }
        }
        RunKind::Install => {
            if exit_code == Some(0) {
                refresh_all(ui, state);
                // Detection only after a clean installer exit.
                detect_flow(ui, state, entry_id);
            } else {
                // A failed/cancelled setup never promotes a candidate.
                let name = state
                    .lib
                    .get(entry_id)
                    .map(|e| e.name.clone())
                    .unwrap_or_default();
                refresh_all(ui, state);
                open_dialog_queued(
                    ui,
                    state,
                    DialogState {
                        kind: DialogKind::Message,
                        title: "Install did not finish".to_string(),
                        body: format!(
                            "The setup exited with {code_label}, so VaultPlay did not guess which executable is the game. If the game did install, use \"Detect executable\" on the game page."
                        ),
                        ..DialogState::default()
                    },
                );
                show_execution_error(
                    ui,
                    state,
                    entry_id,
                    &format!("the setup for {name} did not finish cleanly ({code_label})"),
                );
            }
        }
        RunKind::Play => {
            if exit_code != Some(0) {
                show_execution_error(
                    ui,
                    state,
                    entry_id,
                    &format!("the game exited with {code_label}"),
                );
            }
            refresh_entry(ui, state, entry_id);
        }
    }
}

pub fn stop_run(ui: &AppWindow, state: &mut AppState) {
    let Some(run) = &mut state.running else {
        return;
    };
    if run.stopping {
        return; // repeated Stop clicks are ignored
    }
    run.stopping = true;
    run.stopped.store(true, Ordering::SeqCst);
    let entry_id = run.entry_id.clone();
    let unit = run.unit.clone();
    let child = run.child.clone();
    let finished = run.finished.clone();
    ui.set_stopping(true);
    ui.set_busy_label("Stopping…".into());
    show_info(ui, state, "Stopping…");
    refresh_detail(ui, state, false);
    refresh_library(ui, state);
    std::thread::spawn(move || {
        let report = |message: String| {
            let entry_id = entry_id.clone();
            let _ = slint::invoke_from_event_loop(move || {
                with_app(move |ui, state| show_execution_error(ui, state, &entry_id, &message));
            });
        };
        // Preferred: stop the systemd scope so the whole cgroup dies.
        if let Err(scope_error) = vaultplay_exec::stop_scope(&unit) {
            // Fallback: kill the direct child.
            let kill_result = {
                let mut guard = child.lock().unwrap_or_else(|p| p.into_inner());
                match guard.as_mut() {
                    Some(c) => c.kill().map_err(|e| e.to_string()),
                    None => Ok(()),
                }
            };
            match kill_result {
                Ok(()) => report(format!(
                    "could not stop the sandbox scope ({scope_error}); killed the direct process instead"
                )),
                Err(kill_error) => report(format!(
                    "could not stop the sandbox scope ({scope_error}) or kill the process ({kill_error})"
                )),
            }
            return;
        }
        // If the scope stop did not end the process, kill as a fallback.
        for _ in 0..40 {
            if finished.load(Ordering::SeqCst) {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let kill_result = {
            let mut guard = child.lock().unwrap_or_else(|p| p.into_inner());
            match guard.as_mut() {
                Some(c) => c.kill().map_err(|e| e.to_string()),
                None => Ok(()),
            }
        };
        if let Err(kill_error) = kill_result {
            report(format!(
                "the sandbox did not stop and killing the process failed: {kill_error}"
            ));
        }
    });
}

/// Synchronous stop for "Stop and close": stop the scope, wait for the
/// process to actually exit, kill as a fallback, and only then report
/// success. Quitting first and hoping the thread wins the race could
/// leave the sandbox running.
pub fn stop_run_sync(ui: &AppWindow, state: &mut AppState) -> bool {
    let Some(run) = &mut state.running else {
        return true;
    };
    run.stopping = true;
    run.stopped.store(true, Ordering::SeqCst);
    let entry_id = run.entry_id.clone();
    let unit = run.unit.clone();
    let child = run.child.clone();
    let finished = run.finished.clone();
    ui.set_stopping(true);
    ui.set_busy_label("Stopping\u{2026}".into());

    if let Err(e) = vaultplay_exec::stop_scope(&unit) {
        append_game_log(
            ui,
            state,
            &entry_id,
            &util::execution_error_lines(&format!("could not stop the sandbox scope: {e}")),
        );
    }
    // Give the scope up to ~2.5s to bring the process down.
    let mut stopped = false;
    for _ in 0..25 {
        if finished.load(Ordering::SeqCst) {
            stopped = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    if !stopped {
        {
            let mut guard = child.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(c) = guard.as_mut() {
                if let Err(e) = c.kill() {
                    append_game_log(
                        ui,
                        state,
                        &entry_id,
                        &util::execution_error_lines(&format!(
                            "could not kill the sandbox process: {e}"
                        )),
                    );
                }
            }
        }
        for _ in 0..20 {
            if finished.load(Ordering::SeqCst) {
                stopped = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    if !stopped {
        let mut guard = child.lock().unwrap_or_else(|p| p.into_inner());
        stopped = match guard.as_mut() {
            Some(c) => matches!(c.try_wait(), Ok(Some(_))),
            None => true,
        };
    }
    if stopped {
        // Credit + persist now: after quit, finish_run may never run.
        if let Some(run) = &mut state.running {
            let elapsed = run.started.elapsed().as_secs();
            let remaining = elapsed.saturating_sub(run.credited_seconds);
            run.credited_seconds = elapsed;
            let entry_id = run.entry_id.clone();
            if remaining > 0 {
                if let Err(e) = state.lib.add_play_seconds(&entry_id, remaining) {
                    show_execution_error(
                        ui,
                        state,
                        &entry_id,
                        &format!("could not credit playtime: {e}"),
                    );
                }
            }
        }
        if let Err(e) = state.lib.save() {
            show_execution_error(
                ui,
                state,
                &entry_id,
                &format!("could not save the library: {e}"),
            );
        }
    } else {
        show_execution_error(ui, state, &entry_id, "the sandbox process did not stop");
    }
    stopped
}

/// Timer tick (500ms): spinner/elapsed label and periodic playtime
/// credit so a GUI crash loses at most ~30s of playtime.
pub fn timer_tick(ui: &AppWindow, state: &mut AppState) {
    state.tick += 1;
    let redist_timed_out = state
        .running
        .as_ref()
        .map(|run| {
            run.kind == RunKind::Redist
                && !run.stopping
                && run.started.elapsed() > Duration::from_secs(600)
        })
        .unwrap_or(false);
    if redist_timed_out {
        state.dll.timed_out = true;
        stop_run(ui, state);
    }
    crate::app::room_tick(ui, state);
    // Saved indicators fade after a few seconds.
    if let Some(at) = state.sb_saved_at {
        if at.elapsed() > Duration::from_secs(3) {
            state.sb_saved_at = None;
            ui.set_sb_saved(false);
        }
    }
    if let Some(at) = state.room.invite_copied_at {
        if at.elapsed() > Duration::from_secs(3) {
            state.room.invite_copied_at = None;
            ui.set_mp_invite_copied(false);
        }
    }
    if let Some(at) = state.set_saved_at {
        if at.elapsed() > Duration::from_secs(3) {
            state.set_saved_at = None;
            ui.set_set_saved(false);
        }
    }
    // Info banners expire; errors stay until dismissed. Expiry
    // promotes the next queued banner.
    if let Some(at) = state.banner_since {
        let is_info = matches!(state.banner.current(), Some((_, false)));
        if is_info && at.elapsed() > Duration::from_secs(6) {
            let blocked = state.dialogs.current.kind != DialogKind::None;
            state.banner.dismiss(blocked);
            state.banner_since = Some(std::time::Instant::now());
            sync_banner(ui, state);
        }
    }
    let (elapsed, verb, entry_name, credit) = {
        let Some(run) = &mut state.running else {
            return;
        };
        let elapsed = run.started.elapsed().as_secs();
        let verb = if run.stopping {
            "Stopping"
        } else if run.kind == RunKind::Install {
            "Installing"
        } else if run.kind == RunKind::Redist {
            "Installing redistributable"
        } else {
            "Playing"
        };
        let credit = if run.kind == RunKind::Play && elapsed >= run.credited_seconds + 30 {
            let delta = elapsed - run.credited_seconds;
            run.credited_seconds = elapsed;
            Some((run.entry_id.clone(), delta))
        } else {
            None
        };
        (elapsed, verb, run.entry_name.clone(), credit)
    };
    ui.set_busy_label(
        format!(
            "{} {} {}… {}",
            util::spinner_frame(state.tick),
            verb,
            entry_name,
            util::format_elapsed(elapsed)
        )
        .into(),
    );
    if let Some((entry_id, delta)) = credit {
        match state.lib.add_play_seconds(&entry_id, delta) {
            Ok(()) => {
                if let Err(e) = state.lib.save() {
                    show_execution_error(
                        ui,
                        state,
                        &entry_id,
                        &format!("could not save playtime: {e}"),
                    );
                }
            }
            Err(e) => {
                show_execution_error(
                    ui,
                    state,
                    &entry_id,
                    &format!("could not credit playtime: {e}"),
                );
            }
        }
    }
}

pub fn request_close(ui: &AppWindow, state: &mut AppState) -> bool {
    // Returns true when the window may close now.
    if state.close_confirmed {
        state.room.generation = state.room.generation.wrapping_add(1);
        if let Some(cancel) = state.room.cancel.take() {
            cancel.cancel();
        }
        if let Some(session) = state.room.session.take() {
            session.stop();
        }
        return true;
    }
    if state.running.is_none() {
        // In-flight async work (backup copy, removal, redist
        // download, room, import scan, Proton install) blocks the
        // close instead of being orphaned mid-write.
        let blockers = util::close_blockers(util::InflightWork {
            backup: state.backup_busy,
            removing: state.removing_id.is_some(),
            redist_download: state.dll.download_cancel.is_some(),
            room_busy: state.room.busy,
            import_scan: state.import_loading,
            proton_install: state.proton_loading,
        });
        if !blockers.is_empty() {
            show_error(
                ui,
                state,
                &format!("cannot close yet: {}", blockers.join("; ")),
            );
            return false;
        }
        state.room.generation = state.room.generation.wrapping_add(1);
        if let Some(cancel) = state.room.cancel.take() {
            cancel.cancel();
        }
        if let Some(session) = state.room.session.take() {
            session.stop();
        }
        return true;
    }
    if state.dialogs.current.kind == DialogKind::CloseRunning
        || state
            .dialogs
            .queue
            .iter()
            .any(|d| d.kind == DialogKind::CloseRunning)
    {
        return false;
    }
    let name = state
        .running
        .as_ref()
        .map(|r| r.entry_name.clone())
        .unwrap_or_default();
    open_dialog_queued(
        ui,
        state,
        DialogState {
            kind: DialogKind::CloseRunning,
            title: "A game is still running".to_string(),
            body: format!(
                "{name} is running in its sandbox. Closing VaultPlay stops it. Keep it running, or stop it and close?"
            ),
            confirm_label: "Stop and close".to_string(),
            danger: true,
            ..DialogState::default()
        },
    );
    false
}
