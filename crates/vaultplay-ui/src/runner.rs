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
    append_game_log, open_dialog_queued, refresh_all, refresh_detail, refresh_library, show_error,
    show_execution_error, show_info, with_app, AppState, DialogKind, DialogState, RunKind,
    RunState,
};
use crate::util;
use crate::AppWindow;

mod lifecycle;

use lifecycle::{append_log_generation, finish_run};
pub use lifecycle::{request_close, stop_run, stop_run_sync, timer_tick};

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
    if state.running.is_some() || state.dll.prescan_prompted.contains(entry_id) {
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
        if let Some((len, mtime, imports)) = state.dll.prescan_cache.get(&cache_key) {
            if (*len, *mtime) == stamp {
                let Some(imports) = imports.clone() else {
                    return false;
                };
                let profile_dir = state.lib.profile_dir(&entry);
                let (missing, packages) = missing_packages(&entry, &profile_dir, &exe, &imports);
                if packages.is_empty() {
                    return false;
                }
                state.dll.prescan_prompted.insert(entry_id.to_string());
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
    if !state.dll.prescan_inflight.insert(entry_id.to_string()) {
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
                state.dll.prescan_inflight.remove(&entry_id_owned);
                if let Some((len, mtime)) = stamp {
                    state
                        .dll
                        .prescan_cache
                        .insert(cache_key, (len, mtime, imports));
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
                    state.dll.prescan_prompted.insert(entry_id_owned.clone());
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
    let Some(entry_id) = state.dll.entry_id.clone() else {
        return;
    };
    let Some((package, step)) = state.dll.queue.pop_front() else {
        state.dll.entry_id = None;
        state.dll.current = None;
        let return_kind = state.dll.return_kind.take();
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
    state.dll.current = Some((package, step));
    let Some(entry) = state.lib.get(&entry_id).cloned() else {
        state.dll.queue.clear();
        state.dll.entry_id = None;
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
                    state.dll.queue.push_front((package, 1));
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
            state.dll.queue.clear();
            state.dll.entry_id = None;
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
    state.log.next_generation += 1;
    let generation = state.log.next_generation;
    state
        .log
        .generations
        .insert(entry_id.to_string(), generation);
    state.log.owner = Some(entry_id.to_string());
    state
        .log
        .logs
        .entry(entry_id.to_string())
        .or_default()
        .clear();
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
            .or(state.lib.settings().proton_dir.as_ref())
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
