//! Sandbox process execution: spawn the argv built by vaultplay-exec
//! (never a shell), stream merged stdout/stderr into the log in ~50ms
//! batches, credit playtime while running, and handle Stop.

use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::app::{
    detect_flow, open_dialog_queued, refresh_all, refresh_detail, refresh_library, show_error,
    show_info, sync_banner, with_app, AppState, DialogKind, DialogState, RunKind, RunState,
};
use crate::util;
use crate::AppWindow;

pub fn start_run(ui: &AppWindow, state: &mut AppState, entry_id: &str, kind: RunKind) {
    if let Some(run) = &state.running {
        show_error(
            ui,
            state,
            &format!("{} is already running; stop it first", run.entry_name),
        );
        return;
    }
    let Some(entry) = state.lib.get(entry_id).cloned() else {
        show_error(ui, state, "that game no longer exists");
        refresh_library(ui, state);
        return;
    };

    let request = match kind {
        RunKind::Install => state.lib.install_request(&entry),
        RunKind::Play => state.lib.play_request(&entry),
    };
    let request = match request {
        Ok(r) => r,
        Err(e) => {
            let message = format!("{e}");
            // Legacy entry in a generic folder (Downloads etc.) with no
            // persisted confirmation: ask explicitly, naming the folder,
            // then retry. Root/$HOME are hard-blocked by core and never
            // reach this branch (their message says "can never").
            if message.contains("will be exposed to the sandbox") && !message.contains("can never")
            {
                open_dialog_queued(
                    ui,
                    state,
                    DialogState {
                        kind: DialogKind::GenericParent,
                        title: "Expose this folder to the sandbox?".to_string(),
                        body: message,
                        confirm_label: "Expose folder and continue".to_string(),
                        danger: true,
                        target_id: Some(entry_id.to_string()),
                        pending_run: Some(kind),
                        ..DialogState::default()
                    },
                );
            } else {
                show_error(ui, state, &message);
            }
            refresh_detail(ui, state, false);
            return;
        }
    };

    // Shared profile lock for the whole run: removal takes it
    // exclusively, so it cannot delete a starting/running profile.
    let profile_lock = match vaultplay_exec::lock_profile(&state.base, &entry.profile, false) {
        Ok(lock) => lock,
        Err(e) => {
            show_error(ui, state, &format!("{e}"));
            refresh_detail(ui, state, false);
            return;
        }
    };

    if let Err(e) = vaultplay_exec::ensure_profile(&state.base, &entry.profile) {
        show_error(
            ui,
            state,
            &format!("could not create the isolated profile: {e}"),
        );
        return;
    }

    if let Err(e) = vaultplay_exec::validate_spawn_paths(&state.base, &request) {
        show_error(ui, state, &format!("{e}"));
        refresh_detail(ui, state, false);
        return;
    }

    let options = vaultplay_exec::ExecOptions::default();
    let env = vaultplay_exec::HostEnv::from_env();
    let probe = vaultplay_exec::FsProbe::real();
    let built = match vaultplay_exec::build_command(&state.base, &request, &options, &env, &probe) {
        Ok(b) => b,
        Err(e) => {
            show_error(ui, state, &format!("{e}"));
            refresh_detail(ui, state, false);
            return;
        }
    };
    if built.argv.is_empty() {
        show_error(ui, state, "the executor produced an empty command");
        return;
    }
    let mut dll_note: Option<String> = None;
    if request.proton {
        match vaultplay_exec::provision_host_dlls(&state.base, &entry.profile) {
            Ok(dlls) if !dlls.is_empty() => {
                dll_note = Some(format!(
                    "provisioned native host DLL(s): {}",
                    dlls.join(", ")
                ));
            }
            Ok(_) => {}
            Err(e) => {
                show_error(ui, state, &format!("{e}"));
                refresh_detail(ui, state, false);
                return;
            }
        }
    }

    // Pre-install snapshot so detection can diff afterwards. Persist
    // it (a discarded snapshot would diff against stale state) and
    // surface truncation instead of silently guessing later.
    let mut snapshot_warning: Option<String> = None;
    if kind == RunKind::Install {
        let report = state.lib.snapshot_exes_report(&entry);
        if report.truncated {
            snapshot_warning = Some(
                "executable snapshot was truncated; detection after install may be incomplete"
                    .to_string(),
            );
        }
        if let Err(e) = state.lib.update_snapshot(entry_id) {
            show_error(
                ui,
                state,
                &format!("could not save the install snapshot: {e}"),
            );
        } else if let Err(e) = state.lib.save() {
            show_error(ui, state, &format!("could not save the library: {e}"));
        }
    }

    // Per-game log: this run replaces only this entry's log.
    state.log_owner = Some(entry_id.to_string());
    state.logs.entry(entry_id.to_string()).or_default().clear();
    let mut header = vec![
        format!(
            "{} {}",
            if kind == RunKind::Install {
                "Installing"
            } else {
                "Playing"
            },
            entry.name
        ),
        format!("$ {}", built.argv.join(" ")),
    ];
    for warning in &built.warnings {
        header.push(format!("warning: {warning}"));
    }
    if let Some(warning) = &snapshot_warning {
        header.push(format!("warning: {warning}"));
    }
    if let Some(note) = &dll_note {
        header.push(note.clone());
    }
    state
        .logs
        .entry(entry_id.to_string())
        .or_default()
        .push_batch(&header);
    if !state.log_user_toggled {
        ui.set_log_expanded(true);
    }

    let mut command = Command::new(&built.argv[0]);
    command
        .args(&built.argv[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = match command.spawn() {
        Ok(c) => c,
        Err(e) => {
            state
                .logs
                .entry(entry_id.to_string())
                .or_default()
                .push_batch(&[format!("failed to start: {e}")]);
            show_error(ui, state, &format!("could not start the sandbox: {e}"));
            refresh_detail(ui, state, false);
            return;
        }
    };

    // Only now, after a successful spawn, is the run recorded.
    // Failures are reported, never swallowed.
    if let Err(e) = state.lib.mark_run_started(entry_id) {
        show_error(ui, state, &format!("could not record the run start: {e}"));
    }
    if let Err(e) = state.lib.save() {
        show_error(ui, state, &format!("could not save the library: {e}"));
    }

    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let child = Arc::new(Mutex::new(Some(child)));
    let finished = Arc::new(AtomicBool::new(false));
    let stopped = Arc::new(AtomicBool::new(false));

    state.running = Some(RunState {
        entry_id: entry_id.to_string(),
        entry_name: entry.name.clone(),
        unit: built.unit.clone(),
        kind,
        started: Instant::now(),
        credited_seconds: 0,
        stopping: false,
        child: child.clone(),
        finished: finished.clone(),
        stopped: stopped.clone(),
        _profile_lock: Some(profile_lock),
    });
    ui.set_busy_label(
        format!(
            "{} {}… 0:00",
            if kind == RunKind::Install {
                "Installing"
            } else {
                "Playing"
            },
            entry.name
        )
        .into(),
    );
    ui.set_busy(true);
    ui.set_stopping(false);
    refresh_detail(ui, state, false);
    refresh_library(ui, state);

    // Reader threads merge both pipes into one channel; a batcher
    // forwards to the UI every ~50ms and watches for exit.
    let (tx, rx) = mpsc::channel::<String>();
    for pipe in [
        stdout.map(|p| Box::new(p) as Box<dyn std::io::Read + Send>),
        stderr.map(|p| Box::new(p) as Box<dyn std::io::Read + Send>),
    ]
    .into_iter()
    .flatten()
    {
        {
            let tx = tx.clone();
            std::thread::spawn(move || {
                let mut reader = BufReader::new(pipe);
                let mut raw: Vec<u8> = Vec::new();
                loop {
                    raw.clear();
                    match reader.read_until(b'\n', &mut raw) {
                        Ok(0) => break,
                        Ok(_) => {
                            let text = String::from_utf8_lossy(&raw);
                            for line in text.lines() {
                                if tx.send(util::strip_ansi(line)).is_err() {
                                    return;
                                }
                            }
                            if !text.ends_with('\n') && !text.is_empty() {
                                // Partial final line already sent above.
                            }
                        }
                        Err(_) => break,
                    }
                }
            });
        }
    }
    drop(tx);

    let entry_id_owned = entry_id.to_string();
    std::thread::spawn(move || {
        let mut batch: Vec<String> = Vec::new();
        let exit_code: Option<i32>;
        loop {
            match rx.recv_timeout(Duration::from_millis(50)) {
                Ok(line) => {
                    batch.push(line);
                    while let Ok(more) = rx.try_recv() {
                        batch.push(more);
                        if batch.len() >= 1000 {
                            break;
                        }
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => {}
            }
            if !batch.is_empty() {
                let lines = std::mem::take(&mut batch);
                let _ = slint::invoke_from_event_loop(move || {
                    with_app(move |ui, state| append_log(ui, state, &lines));
                });
            }
            let status = {
                let mut guard = child.lock().unwrap_or_else(|p| p.into_inner());
                match guard.as_mut() {
                    Some(c) => match c.try_wait() {
                        Ok(Some(status)) => Some(status),
                        Ok(None) => None,
                        Err(_) => None,
                    },
                    None => None,
                }
            };
            if let Some(status) = status {
                exit_code = status.code();
                // Drain whatever the readers still deliver.
                let deadline = Instant::now() + Duration::from_millis(300);
                loop {
                    match rx.recv_timeout(Duration::from_millis(20)) {
                        Ok(line) => batch.push(line),
                        Err(_) => {
                            if Instant::now() >= deadline {
                                break;
                            }
                        }
                    }
                }
                if !batch.is_empty() {
                    let lines = std::mem::take(&mut batch);
                    let _ = slint::invoke_from_event_loop(move || {
                        with_app(move |ui, state| append_log(ui, state, &lines));
                    });
                }
                break;
            }
        }
        finished.store(true, Ordering::SeqCst);
        let was_stopped = stopped.load(Ordering::SeqCst);
        let _ = slint::invoke_from_event_loop(move || {
            with_app(move |ui, state| {
                finish_run(ui, state, &entry_id_owned, kind, exit_code, was_stopped)
            });
        });
    });
}

fn append_log(ui: &AppWindow, state: &mut AppState, lines: &[String]) {
    let Some(owner) = state.log_owner.clone() else {
        return;
    };
    let log = state.logs.entry(owner.clone()).or_default();
    log.push_batch(lines);
    // Only mirror into the visible log when that game is on screen.
    if state.detail_id.as_deref() == Some(owner.as_str()) {
        ui.set_log_text(log.text().to_string().into());
        ui.set_log_count(log.line_count() as i32);
    }
}

fn finish_run(
    ui: &AppWindow,
    state: &mut AppState,
    entry_id: &str,
    kind: RunKind,
    exit_code: Option<i32>,
    was_stopped: bool,
) {
    // Credit the remaining playtime for this session.
    if let Some(run) = &state.running {
        if run.entry_id == entry_id {
            let elapsed = run.started.elapsed().as_secs();
            let remaining = elapsed.saturating_sub(run.credited_seconds);
            if remaining > 0 {
                if let Err(e) = state.lib.add_play_seconds(entry_id, remaining) {
                    show_error(ui, state, &format!("could not credit playtime: {e}"));
                }
            }
        }
    }
    state.running = None;
    if let Err(e) = state.lib.save() {
        show_error(ui, state, &format!("could not save the library: {e}"));
    }

    let code_label = match exit_code {
        Some(code) => format!("exit code {code}"),
        None => "terminated by signal".to_string(),
    };
    let log = state.logs.entry(entry_id.to_string()).or_default();
    log.push_batch(&[format!("— finished ({code_label})")]);
    if state.detail_id.as_deref() == Some(entry_id) {
        ui.set_log_text(log.text().to_string().into());
        ui.set_log_count(log.line_count() as i32);
    }
    ui.set_busy(false);
    ui.set_stopping(false);

    if was_stopped {
        show_info(ui, state, "Stopped.");
        refresh_all(ui, state);
        return;
    }

    match kind {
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
                show_error(
                    ui,
                    state,
                    &format!("the setup for {name} did not finish cleanly ({code_label})"),
                );
            }
        }
        RunKind::Play => {
            if exit_code != Some(0) {
                show_error(ui, state, &format!("the game exited with {code_label}"));
            }
            refresh_all(ui, state);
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
    let unit = run.unit.clone();
    let child = run.child.clone();
    let finished = run.finished.clone();
    ui.set_stopping(true);
    ui.set_busy_label("Stopping…".into());
    show_info(ui, state, "Stopping…");
    refresh_detail(ui, state, false);
    refresh_library(ui, state);
    std::thread::spawn(move || {
        // Preferred: stop the systemd scope so the whole cgroup dies.
        let scope_ok = vaultplay_exec::stop_scope(&unit).is_ok();
        if !scope_ok {
            // Fallback: kill the direct child.
            let mut guard = child.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(c) = guard.as_mut() {
                let _ = c.kill();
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
        let mut guard = child.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(c) = guard.as_mut() {
            let _ = c.kill();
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
    let unit = run.unit.clone();
    let child = run.child.clone();
    let finished = run.finished.clone();
    ui.set_stopping(true);
    ui.set_busy_label("Stopping\u{2026}".into());

    let _ = vaultplay_exec::stop_scope(&unit);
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
                let _ = c.kill();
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
                    show_error(ui, state, &format!("could not credit playtime: {e}"));
                }
            }
        }
        if let Err(e) = state.lib.save() {
            show_error(ui, state, &format!("could not save the library: {e}"));
        }
    }
    stopped
}

/// Timer tick (500ms): spinner/elapsed label and periodic playtime
/// credit so a GUI crash loses at most ~30s of playtime.
pub fn timer_tick(ui: &AppWindow, state: &mut AppState) {
    state.tick += 1;
    // Saved indicators fade after a few seconds.
    if let Some(at) = state.sb_saved_at {
        if at.elapsed() > Duration::from_secs(3) {
            state.sb_saved_at = None;
            ui.set_sb_saved(false);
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
            let blocked = state.dialog.kind != DialogKind::None;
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
        } else {
            "Playing"
        };
        let credit = if elapsed >= run.credited_seconds + 30 {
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
                    show_error(ui, state, &format!("could not save playtime: {e}"));
                }
            }
            Err(e) => {
                show_error(ui, state, &format!("could not credit playtime: {e}"));
            }
        }
    }
}

pub fn request_close(ui: &AppWindow, state: &mut AppState) -> bool {
    // Returns true when the window may close now.
    if state.running.is_none() || state.close_confirmed {
        return true;
    }
    if state.dialog.kind == DialogKind::CloseRunning
        || state
            .dialog_queue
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
