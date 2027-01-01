//! Sandbox process execution: spawn the argv built by vaultplay-exec
//! (never a shell), stream merged stdout/stderr into the log in ~50ms
//! batches, credit playtime while running, and handle Stop.

use std::io::{BufRead, BufReader, Read};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::app::{
    append_game_log, detect_flow, open_dialog_queued, refresh_all, refresh_detail, refresh_library,
    show_error, show_execution_error, show_info, sync_banner, with_app, AppState, DialogKind,
    DialogState, RunKind, RunState,
};
use crate::util;
use crate::AppWindow;

pub fn start_run(ui: &AppWindow, state: &mut AppState, entry_id: &str, kind: RunKind) {
    if state.backup_busy {
        show_execution_error(
            ui,
            state,
            entry_id,
            "a backup export/import is running; wait for it to finish before starting a game",
        );
        return;
    }
    if kind != RunKind::Redist && prescan_dlls(ui, state, entry_id, kind) {
        return;
    }
    start_run_inner(ui, state, entry_id, kind, None)
}

fn exe_stamp(path: &std::path::Path) -> Option<(u64, u128)> {
    let meta = std::fs::metadata(path).ok()?;
    let mtime = meta
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_nanos();
    Some((meta.len(), mtime))
}

fn missing_packages(
    entry: &vaultplay_core::Entry,
    profile_dir: &std::path::Path,
    exe: &std::path::Path,
    imports: &vaultplay_core::PeImports,
) -> (
    Vec<vaultplay_core::MissingDll>,
    Vec<&'static vaultplay_core::DllPackage>,
) {
    let game_dir = exe.parent().map(|d| d.to_path_buf());
    let missing: Vec<vaultplay_core::MissingDll> = imports
        .dlls
        .iter()
        .filter_map(|dll| {
            let package = vaultplay_core::package_for_dll(dll)?;
            if entry
                .dll_packages_installed
                .iter()
                .any(|id| id == package.id)
                || vaultplay_core::dll_present(profile_dir, game_dir.as_deref(), dll)
            {
                return None;
            }
            Some(vaultplay_core::MissingDll {
                dll: dll.clone(),
                package: Some(package),
            })
        })
        .collect();
    let packages = vaultplay_core::packages_for_missing_arch(&missing, imports.arch)
        .into_iter()
        .filter(|package| {
            !entry
                .dll_packages_installed
                .iter()
                .any(|id| id == package.id)
        })
        .collect();
    (missing, packages)
}

/// PE import pre-scan: before launching, check the executable's
/// imported DLLs against the catalog and the prefix. Only catalog
/// DLLs that are actually absent prompt; unknown imports are left to
/// the post-crash log scan. Returns true when a prompt was shown or
/// the scan is running off the UI thread (reading up to 256 MiB of
/// PE must never block the window); results are cached by
/// path+length+mtime so repeat launches are instant.
fn prescan_dlls(ui: &AppWindow, state: &mut AppState, entry_id: &str, kind: RunKind) -> bool {
    if state.running.is_some() || state.dll_prescan_prompted.contains(entry_id) {
        return false;
    }
    let Some(entry) = state.lib.get(entry_id).cloned() else {
        return false;
    };
    let exe = state
        .lib
        .valid_installed(&entry)
        .unwrap_or_else(|| std::path::PathBuf::from(&entry.source_exe));
    let cache_key = exe.to_string_lossy().into_owned();
    if let Some(stamp) = exe_stamp(&exe) {
        if let Some((len, mtime, imports)) = state.prescan_cache.get(&cache_key) {
            if (*len, *mtime) == stamp {
                let Some(imports) = imports.clone() else {
                    return false;
                };
                let profile_dir = state.lib.profile_dir(&entry);
                let (missing, packages) = missing_packages(&entry, &profile_dir, &exe, &imports);
                if packages.is_empty() {
                    return false;
                }
                state.dll_prescan_prompted.insert(entry_id.to_string());
                prompt_dll_packages(
                    ui,
                    state,
                    entry_id,
                    &missing,
                    packages,
                    Some(kind),
                    "before launch",
                );
                return true;
            }
        }
    }
    if !state.prescan_inflight.insert(entry_id.to_string()) {
        return true; // already scanning; ignore repeat clicks
    }
    let profile_dir = state.lib.profile_dir(&entry);
    let entry_id_owned = entry_id.to_string();
    std::thread::spawn(move || {
        let stamp = exe_stamp(&exe);
        let imports = vaultplay_core::pe_imports_file(&exe);
        let (missing, packages) = match &imports {
            Some(imports) => missing_packages(&entry, &profile_dir, &exe, imports),
            None => (Vec::new(), Vec::new()),
        };
        let _ = slint::invoke_from_event_loop(move || {
            with_app(move |ui, state| {
                state.prescan_inflight.remove(&entry_id_owned);
                if let Some((len, mtime)) = stamp {
                    state.prescan_cache.insert(cache_key, (len, mtime, imports));
                }
                // The world may have moved on while scanning.
                if state.running.is_some()
                    || state.backup_busy
                    || state.lib.get(&entry_id_owned).is_none()
                {
                    return;
                }
                if packages.is_empty() {
                    start_run_inner(ui, state, &entry_id_owned, kind, None);
                } else {
                    state.dll_prescan_prompted.insert(entry_id_owned.clone());
                    prompt_dll_packages(
                        ui,
                        state,
                        &entry_id_owned,
                        &missing,
                        packages,
                        Some(kind),
                        "before launch",
                    );
                }
            });
        });
    });
    true
}

fn prompt_dll_packages(
    ui: &AppWindow,
    state: &mut AppState,
    entry_id: &str,
    missing: &[vaultplay_core::MissingDll],
    packages: Vec<&'static vaultplay_core::DllPackage>,
    return_kind: Option<RunKind>,
    when: &str,
) {
    let dlls = missing
        .iter()
        .map(|item| item.dll.clone())
        .collect::<Vec<_>>();
    let unknown = vaultplay_core::unknown_missing_dlls(missing);
    let package_names = packages
        .iter()
        .map(|package| package.name)
        .collect::<Vec<_>>()
        .join("\n\u{2022} ");
    let unknown_note = if unknown.is_empty() {
        String::new()
    } else {
        let guidance: Vec<String> = unknown
            .iter()
            .filter_map(|dll| vaultplay_core::dll_guidance(dll).map(|g| g.to_string()))
            .collect();
        if guidance.is_empty() {
            format!(
                "\n\nNo official package is known for: {}. You can provision those manually via host-dlls (see README).",
                unknown.join(", ")
            )
        } else {
            format!("\n\n{}", guidance.join("\n\n"))
        }
    };
    append_game_log(
        ui,
        state,
        entry_id,
        &[format!(
            "warning: missing DLL(s) detected {when}: {}",
            dlls.join(", ")
        )],
    );
    refresh_all(ui, state);
    open_dialog_queued(
        ui,
        state,
        DialogState {
            kind: DialogKind::DllPrompt,
            title: "Missing Windows DLL detected".to_string(),
            body: format!(
                "Missing DLL(s): {}.\n\nVaultPlay can download the official redistributable(s) below (SHA-256 pinned) and install them only inside this game's isolated profile:\n\u{2022} {}{}\n\nDownload and install now?",
                dlls.join(", "),
                package_names,
                unknown_note
            ),
            confirm_label: "Download and install".to_string(),
            target_id: Some(entry_id.to_string()),
            dll_packages: packages,
            dll_missing: dlls,
            pending_run: return_kind,
            ..DialogState::default()
        },
    );
}

pub fn start_next_redist(ui: &AppWindow, state: &mut AppState) {
    let Some(entry_id) = state.dll_entry_id.clone() else {
        return;
    };
    let Some((package, step)) = state.dll_queue.pop_front() else {
        state.dll_entry_id = None;
        state.dll_current = None;
        let return_kind = state.dll_return_kind.take();
        show_info(
            ui,
            state,
            "Official redistributable(s) installed and verified in the isolated profile.",
        );
        refresh_all(ui, state);
        if let Some(kind) = return_kind {
            start_run(ui, state, &entry_id, kind);
        }
        return;
    };
    state.dll_current = Some((package, step));
    let Some(entry) = state.lib.get(&entry_id).cloned() else {
        state.dll_queue.clear();
        state.dll_entry_id = None;
        return;
    };
    let mut request = if state.lib.playable(&entry) {
        state.lib.play_request(&entry)
    } else {
        state.lib.install_request(&entry)
    };
    match &mut request {
        Ok(request) => {
            request.net = false;
            request.network_mode = vaultplay_core::NETWORK_OFF.to_string();
            // A redistributable installer is not gameplay: no frame
            // cap, even when the request was derived from Play.
            request.extra_env.retain(|(key, _)| {
                !matches!(
                    key.as_str(),
                    "DXVK_FRAME_RATE"
                        | "__NV_PRIME_RENDER_OFFLOAD"
                        | "__VK_LAYER_NV_optimus"
                        | "__GLX_VENDOR_LIBRARY_NAME"
                        | "DRI_PRIME"
                )
            });
            // Silent installer: plain window, no contained/virtual
            // desktop or GPU pinning inherited from the game preset.
            request.window_mode = vaultplay_core::WINDOW_DEFAULT.to_string();
            let _ = std::fs::create_dir_all(state.lib.profile_dir(&entry).join("work/redist"));
            request.binds.push(vaultplay_core::Bind {
                src: state.base.join("redist").join(package.file_name),
                dst: format!("/work/redist/{}", package.file_name),
                writable: false,
            });
            if step == 0 {
                // MSI packages (XNA) run through the prefix's
                // msiexec; Proton does not execute .msi directly.
                request.command = if package.file_name.ends_with(".msi") {
                    vec![
                        "msiexec.exe".to_string(),
                        "/i".to_string(),
                        format!("/work/redist/{}", package.file_name),
                    ]
                } else {
                    vec![format!("/work/redist/{}", package.file_name)]
                };
                request
                    .command
                    .extend(package.install_args.iter().map(|arg| arg.to_string()));
                if package.second_command.is_some() {
                    state.dll_queue.push_front((package, 1));
                }
            } else {
                request.command = package
                    .second_command
                    .expect("second redist step")
                    .iter()
                    .map(|arg| arg.to_string())
                    .collect();
                // DXSETUP spawns helpers (infinst.exe) by bare
                // name; from any other cwd it aborts with -9
                // before installing the later cabinets.
                if let Some(cwd) = package.second_command_cwd {
                    request.cwd = Some(cwd.to_string());
                }
            }
        }
        Err(e) => {
            show_execution_error(
                ui,
                state,
                &entry_id,
                &format!("could not prepare redistributable install: {e}"),
            );
            state.dll_queue.clear();
            state.dll_entry_id = None;
            return;
        }
    }
    let label = format!("Installing {} for {}", package.name, entry.name);
    start_run_inner(
        ui,
        state,
        &entry_id,
        RunKind::Redist,
        Some((request.expect("checked"), label)),
    );
}

fn begin_game_log(ui: &AppWindow, state: &mut AppState, entry_id: &str, label: String) -> u64 {
    state.next_log_generation += 1;
    let generation = state.next_log_generation;
    state
        .log_generations
        .insert(entry_id.to_string(), generation);
    state.log_owner = Some(entry_id.to_string());
    state.logs.entry(entry_id.to_string()).or_default().clear();
    append_game_log(ui, state, entry_id, &[label]);
    generation
}

fn start_run_inner(
    ui: &AppWindow,
    state: &mut AppState,
    entry_id: &str,
    kind: RunKind,
    custom: Option<(vaultplay_core::RunRequest, String)>,
) {
    if let Some(run) = &state.running {
        let running_id = run.entry_id.clone();
        let running_name = run.entry_name.clone();
        if running_id != entry_id {
            if let Some(entry) = state.lib.get(entry_id).cloned() {
                begin_game_log(
                    ui,
                    state,
                    entry_id,
                    format!(
                        "{} {}",
                        if kind == RunKind::Install {
                            "Installing"
                        } else {
                            "Playing"
                        },
                        entry.name
                    ),
                );
            }
        }
        show_execution_error(
            ui,
            state,
            entry_id,
            &format!("{running_name} is already running; stop it first"),
        );
        return;
    }
    let Some(entry) = state.lib.get(entry_id).cloned() else {
        show_error(ui, state, "that game no longer exists");
        refresh_library(ui, state);
        return;
    };
    let log_generation = begin_game_log(
        ui,
        state,
        entry_id,
        custom
            .as_ref()
            .map(|(_, label)| label.clone())
            .unwrap_or_else(|| {
                format!(
                    "{} {}",
                    if kind == RunKind::Install {
                        "Installing"
                    } else {
                        "Playing"
                    },
                    entry.name
                )
            }),
    );

    let (request, custom_label) = match custom {
        Some((request, label)) => (Ok(request), Some(label)),
        None => (
            match kind {
                RunKind::Install => state.lib.install_request(&entry),
                RunKind::Play => state.lib.play_request(&entry),
                RunKind::Redist => Err(vaultplay_core::Error::msg(
                    "redistributable run has no request",
                )),
            },
            None,
        ),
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
                append_game_log(ui, state, entry_id, &[format!("warning: {message}")]);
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
                show_execution_error(ui, state, entry_id, &message);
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
            show_execution_error(ui, state, entry_id, &format!("{e}"));
            refresh_detail(ui, state, false);
            return;
        }
    };

    if let Err(e) = vaultplay_exec::ensure_profile(&state.base, &entry.profile) {
        show_execution_error(
            ui,
            state,
            entry_id,
            &format!("could not create the isolated profile: {e}"),
        );
        return;
    }

    if let Err(e) = vaultplay_exec::validate_spawn_paths(&state.base, &request) {
        show_execution_error(ui, state, entry_id, &format!("{e}"));
        refresh_detail(ui, state, false);
        return;
    }

    let options = vaultplay_exec::ExecOptions {
        // Per-game Proton override wins over the global choice; a
        // missing override is an explicit executor error, never a
        // silent fallback to another build.
        proton_dir: entry
            .proton_dir
            .as_ref()
            .or(state.lib.settings.proton_dir.as_ref())
            .map(std::path::PathBuf::from),
        ..vaultplay_exec::ExecOptions::default()
    };
    let env = vaultplay_exec::HostEnv::from_env();
    let probe = vaultplay_exec::FsProbe::real();
    let built = match vaultplay_exec::build_command(&state.base, &request, &options, &env, &probe) {
        Ok(b) => b,
        Err(e) => {
            show_execution_error(ui, state, entry_id, &format!("{e}"));
            refresh_detail(ui, state, false);
            return;
        }
    };
    if built.argv.is_empty() {
        show_execution_error(
            ui,
            state,
            entry_id,
            "the executor produced an empty command",
        );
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
                show_execution_error(ui, state, entry_id, &format!("{e}"));
                refresh_detail(ui, state, false);
                return;
            }
        }
    }

    let mut header = vec![format!("$ {}", built.argv.join(" "))];
    for warning in &built.warnings {
        header.push(format!("warning: {warning}"));
    }
    if let Some(note) = &dll_note {
        header.push(note.clone());
    }
    append_game_log(ui, state, entry_id, &header);

    // Pre-install snapshot so detection can diff afterwards. Persist
    // it (a discarded snapshot would diff against stale state) and
    // surface truncation instead of silently guessing later.
    if kind == RunKind::Install {
        let report = state.lib.snapshot_exes_report(&entry);
        if report.truncated {
            append_game_log(
                ui,
                state,
                entry_id,
                &["warning: executable snapshot was truncated; detection after install may be incomplete".to_string()],
            );
        }
        if let Err(e) = state.lib.update_snapshot(entry_id) {
            show_execution_error(
                ui,
                state,
                entry_id,
                &format!("could not save the install snapshot: {e}"),
            );
        } else if let Err(e) = state.lib.save() {
            show_execution_error(
                ui,
                state,
                entry_id,
                &format!("could not save the library: {e}"),
            );
        }
    }

    let mut command = Command::new(&built.argv[0]);
    command
        .args(&built.argv[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // Die with VaultPlay: no orphan gamescope/scope wrapper holding
    // the display or the profile after the UI closes or crashes.
    {
        use std::os::unix::process::CommandExt;
        let parent = std::process::id() as libc::pid_t;
        unsafe {
            command.pre_exec(move || {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if libc::getppid() != parent {
                    libc::raise(libc::SIGTERM);
                }
                Ok(())
            });
        }
    }
    let mut child = match command.spawn() {
        Ok(c) => c,
        Err(e) => {
            show_execution_error(
                ui,
                state,
                entry_id,
                &format!("could not start the sandbox: {e}"),
            );
            refresh_detail(ui, state, false);
            return;
        }
    };

    // Only now, after a successful spawn, is the run recorded.
    // Failures are reported, never swallowed.
    if let Err(e) = state.lib.mark_run_started(entry_id) {
        show_execution_error(
            ui,
            state,
            entry_id,
            &format!("could not record the run start: {e}"),
        );
    }
    if let Err(e) = state.lib.save() {
        show_execution_error(
            ui,
            state,
            entry_id,
            &format!("could not save the library: {e}"),
        );
    }

    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let child = Arc::new(Mutex::new(Some(child)));
    let finished = Arc::new(AtomicBool::new(false));
    let stopped = Arc::new(AtomicBool::new(false));

    state.running = Some(RunState {
        entry_id: entry_id.to_string(),
        entry_name: custom_label.clone().unwrap_or_else(|| entry.name.clone()),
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
            "{}… 0:00",
            custom_label.unwrap_or_else(|| {
                format!(
                    "{} {}",
                    if kind == RunKind::Install {
                        "Installing"
                    } else {
                        "Playing"
                    },
                    entry.name
                )
            })
        )
        .into(),
    );
    ui.set_busy(true);
    ui.set_stopping(false);
    refresh_detail(ui, state, false);
    refresh_library(ui, state);

    // Reader threads capture both stdout and stderr in chunks (so a
    // partial final line is not held hostage to a newline), decode
    // UTF-8 incrementally, and report EOF per pipe. The batcher joins
    // that EOF before finishing whenever the pipes close promptly.
    enum PipeMessage {
        Chunk(usize, String),
        Eof(usize),
        Error(usize, String),
    }
    let (tx, rx) = mpsc::channel::<PipeMessage>();
    let pipes: Vec<(usize, Box<dyn Read + Send>)> = [
        stdout.map(|p| (0usize, Box::new(p) as Box<dyn Read + Send>)),
        stderr.map(|p| (1usize, Box::new(p) as Box<dyn Read + Send>)),
    ]
    .into_iter()
    .flatten()
    .collect();
    let pipe_count = pipes.len();
    for (source, pipe) in pipes {
        let tx = tx.clone();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(pipe);
            let mut pending: Vec<u8> = Vec::new();
            loop {
                match reader.fill_buf() {
                    Ok([]) => {
                        let text = util::decode_utf8_chunk(&mut pending, &[], true);
                        if !text.is_empty() && tx.send(PipeMessage::Chunk(source, text)).is_err() {
                            return;
                        }
                        let _ = tx.send(PipeMessage::Eof(source));
                        return;
                    }
                    Ok(buf) => {
                        let chunk = buf.to_vec();
                        let len = chunk.len();
                        reader.consume(len);
                        let text = util::decode_utf8_chunk(&mut pending, &chunk, false);
                        if !text.is_empty() && tx.send(PipeMessage::Chunk(source, text)).is_err() {
                            return;
                        }
                    }
                    Err(e) => {
                        let _ = tx.send(PipeMessage::Error(
                            source,
                            format!(
                                "could not read {}: {e}",
                                if source == 0 { "stdout" } else { "stderr" }
                            ),
                        ));
                        let _ = tx.send(PipeMessage::Eof(source));
                        return;
                    }
                }
            }
        });
    }
    drop(tx);

    let entry_id_owned = entry_id.to_string();
    std::thread::spawn(move || {
        let mut assemblers = [
            util::LogLineAssembler::default(),
            util::LogLineAssembler::default(),
        ];
        let mut eof = [pipe_count == 0, pipe_count <= 1];
        let mut batch: Vec<String> = Vec::new();

        let process = |message: PipeMessage,
                       assemblers: &mut [util::LogLineAssembler; 2],
                       eof: &mut [bool; 2],
                       batch: &mut Vec<String>| {
            match message {
                PipeMessage::Chunk(source, text) => {
                    batch.extend(assemblers[source].push_chunk(&text));
                }
                PipeMessage::Error(source, message) => {
                    if let Some(line) = assemblers[source].finish() {
                        batch.push(line);
                    }
                    batch.extend(util::execution_error_lines(&message));
                }
                PipeMessage::Eof(source) => {
                    if let Some(line) = assemblers[source].finish() {
                        batch.push(line);
                    }
                    eof[source] = true;
                }
            }
        };
        let send_batch = |batch: &mut Vec<String>| {
            if batch.is_empty() {
                return;
            }
            let lines = std::mem::take(batch);
            let entry_id = entry_id_owned.clone();
            let _ = slint::invoke_from_event_loop(move || {
                with_app(move |ui, state| {
                    append_log_generation(ui, state, &entry_id, log_generation, &lines)
                });
            });
        };

        let exit_code: Option<i32>;
        let mut wait_error: Option<String> = None;
        let mut last_flush = Instant::now();
        let mut last_message = Instant::now();
        loop {
            match rx.recv_timeout(Duration::from_millis(50)) {
                Ok(message) => {
                    last_message = Instant::now();
                    process(message, &mut assemblers, &mut eof, &mut batch);
                    while let Ok(more) = rx.try_recv() {
                        process(more, &mut assemblers, &mut eof, &mut batch);
                        if batch.len() >= 1000 {
                            break;
                        }
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if last_message.elapsed() >= Duration::from_millis(250) {
                        for assembler in &mut assemblers {
                            if let Some(line) = assembler.take_partial() {
                                batch.push(line);
                            }
                        }
                        last_message = Instant::now();
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    eof = [true, true];
                }
            }
            if batch.len() >= 1000 || last_flush.elapsed() >= Duration::from_millis(50) {
                send_batch(&mut batch);
                last_flush = Instant::now();
            }
            let status = {
                let mut guard = child.lock().unwrap_or_else(|p| p.into_inner());
                match guard.as_mut() {
                    Some(c) => match c.try_wait() {
                        Ok(status) => status,
                        Err(e) => {
                            wait_error = Some(format!("could not wait for the sandbox: {e}"));
                            Some(std::process::ExitStatus::default())
                        }
                    },
                    None => None,
                }
            };
            if let Some(status) = status {
                exit_code = if wait_error.is_some() {
                    None
                } else {
                    status.code()
                };
                break;
            }
        }

        // Drain stdout/stderr to EOF after exit. A descendant can keep
        // a pipe open after the main process ends; give it a bounded
        // grace period, then keep capturing in the background under
        // this run's generation instead of hanging the UI forever.
        let deadline = Instant::now() + Duration::from_secs(5);
        while !(eof[0] && eof[1]) && Instant::now() < deadline {
            match rx.recv_timeout(Duration::from_millis(50)) {
                Ok(message) => process(message, &mut assemblers, &mut eof, &mut batch),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    eof = [true, true];
                }
            }
        }
        let pipes_still_open = !(eof[0] && eof[1]);
        if pipes_still_open {
            batch.push(
                "warning: output pipes are still open after process exit; continuing to capture in the background"
                    .to_string(),
            );
        }
        if let Some(error) = wait_error {
            batch.extend(util::execution_error_lines(&error));
        }
        let final_lines = std::mem::take(&mut batch);
        finished.store(true, Ordering::SeqCst);
        let was_stopped = stopped.load(Ordering::SeqCst);
        let entry_id_for_finish = entry_id_owned.clone();
        let _ = slint::invoke_from_event_loop(move || {
            with_app(move |ui, state| {
                finish_run(
                    ui,
                    state,
                    &entry_id_for_finish,
                    kind,
                    exit_code,
                    was_stopped,
                    final_lines,
                )
            });
        });

        if pipes_still_open {
            while !(eof[0] && eof[1]) {
                match rx.recv_timeout(Duration::from_millis(250)) {
                    Ok(message) => {
                        process(message, &mut assemblers, &mut eof, &mut batch);
                        while let Ok(more) = rx.try_recv() {
                            process(more, &mut assemblers, &mut eof, &mut batch);
                        }
                        send_batch(&mut batch);
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
            send_batch(&mut batch);
        }
    });
}

fn append_log_generation(
    ui: &AppWindow,
    state: &mut AppState,
    entry_id: &str,
    generation: u64,
    lines: &[String],
) {
    if state.log_generations.get(entry_id) == Some(&generation) {
        append_game_log(ui, state, entry_id, lines);
    }
}

fn finish_run(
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

    if state.dll_timed_out {
        state.dll_timed_out = false;
        state.dll_queue.clear();
        state.dll_entry_id = None;
        state.dll_current = None;
        show_execution_error(
            ui,
            state,
            entry_id,
            "the redistributable installer timed out after 10 minutes and was stopped",
        );
        refresh_all(ui, state);
        return;
    }
    if was_stopped {
        // Stopping a redist install must leave no orphan DLL state:
        // queue/current/return are cleared and any DirectX
        // extraction is cleaned, exactly like a failed install.
        if kind == RunKind::Redist {
            if let Some((package, _)) = state.dll_current.take() {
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
            state.dll_queue.clear();
            state.dll_entry_id = None;
            state.dll_return_kind = None;
            state.dll_missing.clear();
        }
        show_info(ui, state, "Stopped.");
        refresh_all(ui, state);
        return;
    }

    if kind != RunKind::Redist {
        // Borrow the log text; cloning up to 20k lines just to scan
        // for missing-DLL markers is pure waste.
        let missing = state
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
                let current = state.dll_current.take();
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
                                    &state.dll_missing,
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
                            state.dll_queue.clear();
                            state.dll_entry_id = None;
                            state.dll_return_kind = None;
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
                if let Some((package, _)) = state.dll_current.take() {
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
                state.dll_queue.clear();
                state.dll_entry_id = None;
                state.dll_return_kind = None;
                show_execution_error(
                    ui,
                    state,
                    entry_id,
                    &format!("the redistributable installer exited with {code_label}"),
                );
                refresh_all(ui, state);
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
        state.dll_timed_out = true;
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
    if let Some(at) = state.invite_copied_at {
        if at.elapsed() > Duration::from_secs(3) {
            state.invite_copied_at = None;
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
        state.room_generation = state.room_generation.wrapping_add(1);
        if let Some(cancel) = state.room_cancel.take() {
            cancel.cancel();
        }
        if let Some(session) = state.room_session.take() {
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
            redist_download: state.dll_download_cancel.is_some(),
            room_busy: state.room_busy,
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
        state.room_generation = state.room_generation.wrapping_add(1);
        if let Some(cancel) = state.room_cancel.take() {
            cancel.cancel();
        }
        if let Some(session) = state.room_session.take() {
            session.stop();
        }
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
