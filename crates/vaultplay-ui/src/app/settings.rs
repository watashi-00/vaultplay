//! Split from the former single-file app module; see `app.rs`.

use super::{
    cached_gpus, close_dialog, open_dialog, persist, refresh_detail, refresh_doctor_summary,
    refresh_library, refresh_settings, set_dialog_error, show_error, show_info, util, with_app,
    AppState, AppWindow, ChangelogBlockItem, DialogKind, DialogState, Instant,
};

pub fn sb_compat_changed(
    ui: &AppWindow,
    state: &mut AppState,
    renderer_index: i32,
    window_index: i32,
    gpu_index: i32,
) {
    let Some(entry_id) = state.view.detail_id.clone() else {
        return;
    };
    if state.removing_id.as_deref() == Some(entry_id.as_str()) {
        refresh_detail(ui, state, false);
        return;
    }
    let renderer = match renderer_index {
        1 => vaultplay_core::GRAPHICS_DXVK,
        2 => vaultplay_core::GRAPHICS_WINED3D,
        _ => vaultplay_core::GRAPHICS_AUTO,
    };
    let window_mode = match window_index {
        1 => vaultplay_core::WINDOW_VIRTUAL_DESKTOP,
        2 => vaultplay_core::WINDOW_CONTAINED,
        _ => vaultplay_core::WINDOW_DEFAULT,
    };
    let gpu = match gpu_index {
        1 => vaultplay_core::GPU_DISCRETE,
        2 => vaultplay_core::GPU_INTEGRATED,
        _ => vaultplay_core::GPU_AUTO,
    };
    if let Some(entry) = state.lib.get_mut(&entry_id) {
        entry.graphics_renderer = renderer.to_string();
        entry.window_mode = window_mode.to_string();
        entry.gpu_preference = gpu.to_string();
    }
    ui.set_sb_compat_error(String::new().into());
    if persist(ui, state) {
        ui.set_sb_saved(true);
        state.sb_saved_at = Some(Instant::now());
        if state.running.is_some() {
            show_info(ui, state, "Compatibility changes apply from the next run.");
        }
    }
    refresh_detail(ui, state, false);
}

pub fn sb_compat_text_commit(
    ui: &AppWindow,
    state: &mut AppState,
    resolution: &str,
    frame_rate: &str,
) -> bool {
    let Some(entry_id) = state.view.detail_id.clone() else {
        return false;
    };
    let Some(entry) = state.lib.get(&entry_id).cloned() else {
        return false;
    };
    let frame_rate = match frame_rate.trim().parse::<u32>() {
        Ok(value) => value,
        Err(_) => {
            ui.set_sb_compat_error(
                "Frame-rate limit must be 0 (unlimited) or a whole number of FPS.".into(),
            );
            return false;
        }
    };
    let normalized = vaultplay_core::validate_graphics_compatibility(
        &entry.graphics_renderer,
        &entry.window_mode,
        resolution,
        &entry.gpu_preference,
        frame_rate,
    );
    let (_, _, resolution, _, frame_rate) = match normalized {
        Ok(values) => values,
        Err(e) => {
            ui.set_sb_compat_error(e.to_string().into());
            return false;
        }
    };
    ui.set_sb_compat_error(String::new().into());
    ui.set_sb_window_resolution(resolution.clone().into());
    ui.set_sb_frame_rate(frame_rate.to_string().into());
    let changed = entry.window_resolution != resolution || entry.frame_rate_limit != frame_rate;
    if changed {
        if let Some(entry) = state.lib.get_mut(&entry_id) {
            entry.window_resolution = resolution;
            entry.frame_rate_limit = frame_rate;
        }
        if persist(ui, state) {
            ui.set_sb_saved(true);
            state.sb_saved_at = Some(Instant::now());
        }
    }
    true
}

pub fn sb_proton_changed(ui: &AppWindow, state: &mut AppState, index: i32) {
    let Some(entry_id) = state.view.detail_id.clone() else {
        return;
    };
    if state.removing_id.as_deref() == Some(entry_id.as_str()) {
        refresh_detail(ui, state, false);
        return;
    }
    let chosen = if index <= 0 {
        None
    } else {
        state
            .models
            .proton_dirs
            .get((index - 1) as usize)
            .map(|dir| dir.display().to_string())
    };
    if index > 0 && chosen.is_none() {
        refresh_detail(ui, state, false);
        return;
    }
    if let Some(entry) = state.lib.get_mut(&entry_id) {
        entry.proton_dir = chosen;
    }
    ui.set_sb_compat_error(String::new().into());
    if persist(ui, state) {
        ui.set_sb_saved(true);
        state.sb_saved_at = Some(Instant::now());
        if state.running.is_some() {
            show_info(ui, state, "Proton build changes apply from the next run.");
        }
    }
    refresh_detail(ui, state, false);
}

pub fn sb_legacy_preset(ui: &AppWindow, state: &mut AppState) {
    let Some(entry_id) = state.view.detail_id.clone() else {
        return;
    };
    if state.removing_id.as_deref() == Some(entry_id.as_str()) {
        refresh_detail(ui, state, false);
        return;
    }
    let has_integrated = cached_gpus(state).iter().any(|gpu| !gpu.discrete);
    if let Some(entry) = state.lib.get_mut(&entry_id) {
        vaultplay_core::apply_legacy_compatibility(entry, has_integrated);
    }
    ui.set_sb_compat_error(String::new().into());
    if persist(ui, state) {
        ui.set_sb_saved(true);
        state.sb_saved_at = Some(Instant::now());
        show_info(
            ui,
            state,
            "Legacy preset applied: DXVK, 1024x768 virtual desktop, 30 FPS cap. Applies from the next run.",
        );
    }
    refresh_detail(ui, state, true);
}

pub fn sb_write_toggled(ui: &AppWindow, state: &mut AppState, on: bool) {
    let Some(entry_id) = state.view.detail_id.clone() else {
        return;
    };
    if state.removing_id.as_deref() == Some(entry_id.as_str()) {
        refresh_detail(ui, state, false);
        return;
    }
    if on {
        let Some(entry) = state.lib.get(&entry_id).cloned() else {
            return;
        };
        let folder = util::source_folder(&entry.source_exe);
        open_dialog(
            ui,
            state,
            DialogState {
                kind: DialogKind::WriteFolder,
                title: "Allow writing to the game folder?".to_string(),
                body: format!(
                    "{} will be able to modify files in its own folder:\n{folder}\n\nEverything else stays isolated.{}",
                    entry.name,
                    if state.running.is_some() {
                        " This applies from the next run."
                    } else {
                        ""
                    }
                ),
                confirm_label: "Allow writing".to_string(),
                target_id: Some(entry_id),
                ..DialogState::default()
            },
        );
        // The switch stays off until confirmed.
        refresh_detail(ui, state, false);
        return;
    }
    if let Some(entry) = state.lib.get_mut(&entry_id) {
        entry.write_game_dir = false;
    }
    persist(ui, state);
    if state.running.is_some() {
        show_info(ui, state, "Write access off applies from the next run.");
    }
    refresh_detail(ui, state, false);
}

pub(crate) fn set_limit_errors(
    ui: &AppWindow,
    cpu: &str,
    mem: &str,
    settings: bool,
) -> Result<(String, String), String> {
    match vaultplay_core::validate_limits(cpu.trim(), mem.trim()) {
        Ok(normalized) => {
            if settings {
                ui.set_set_error(String::new().into());
                ui.set_set_cpu_error(String::new().into());
                ui.set_set_mem_error(String::new().into());
            } else {
                ui.set_sb_error(String::new().into());
                ui.set_sb_cpu_error(String::new().into());
                ui.set_sb_mem_error(String::new().into());
            }
            Ok(normalized)
        }
        Err(e) => {
            let message = format!("{e}");
            // Associate the error with the field it belongs to.
            let (cpu_err, mem_err) = match util::limit_error_is_cpu(&message) {
                Some(true) => (message.clone(), String::new()),
                Some(false) => (String::new(), message.clone()),
                None => (String::new(), String::new()),
            };
            if settings {
                ui.set_set_error(message.clone().into());
                ui.set_set_cpu_error(cpu_err.into());
                ui.set_set_mem_error(mem_err.into());
            } else {
                ui.set_sb_error(message.clone().into());
                ui.set_sb_cpu_error(cpu_err.into());
                ui.set_sb_mem_error(mem_err.into());
            }
            Err(message)
        }
    }
}

pub fn sb_limits_edited(ui: &AppWindow, _state: &mut AppState, cpu: &str, mem: &str) {
    let _ = set_limit_errors(ui, cpu, mem, false);
}

pub fn sb_cpu_max(ui: &AppWindow, state: &mut AppState) {
    let cpu = vaultplay_core::host_max_cpu_limit();
    let mem = ui.get_sb_mem().to_string();
    sb_limits_commit(ui, state, &cpu, &mem);
}

pub fn sb_mem_max(ui: &AppWindow, state: &mut AppState) {
    let cpu = ui.get_sb_cpu().to_string();
    let mem = vaultplay_core::host_max_mem_limit();
    sb_limits_commit(ui, state, &cpu, &mem);
}

pub fn sb_limits_commit(ui: &AppWindow, state: &mut AppState, cpu: &str, mem: &str) {
    let Some(entry_id) = state.view.detail_id.clone() else {
        return;
    };
    let (cpu, mem) = match set_limit_errors(ui, cpu, mem, false) {
        Ok(normalized) => normalized,
        Err(_) => {
            // Never save an invalid limit silently; keep the text and
            // the inline error so the user can fix it.
            ui.set_sb_saved(false);
            return;
        }
    };
    ui.set_sb_cpu(cpu.clone().into());
    ui.set_sb_mem(mem.clone().into());
    ui.set_sb_error(String::new().into());
    let changed = state
        .lib
        .get(&entry_id)
        .map(|e| e.cpu != cpu || e.mem != mem)
        .unwrap_or(false);
    if !changed {
        return;
    }
    if let Some(entry) = state.lib.get_mut(&entry_id) {
        entry.cpu = cpu;
        entry.mem = mem;
    }
    if persist(ui, state) {
        ui.set_sb_saved(true);
        state.sb_saved_at = Some(Instant::now());
    }
}

pub fn set_net_toggled(ui: &AppWindow, state: &mut AppState, on: bool) {
    if on && !state.lib.settings().net {
        // Turning the default on affects every future add; confirm it
        // explicitly instead of applying it silently.
        open_dialog(
            ui,
            state,
            DialogState {
                kind: DialogKind::NetworkOn,
                title: "Turn network on by default?".to_string(),
                body: "Every game you add from now on will share the host network namespace: not just the internet, but also localhost services and your LAN. Existing games keep their own setting. The Add dialog will show this default before you confirm each game.".to_string(),
                confirm_label: "Turn default on".to_string(),
                target_id: None,
                ..DialogState::default()
            },
        );
        refresh_settings(ui, state, false);
        return;
    }
    state
        .lib
        .settings_mut()
        .set_network_default(if on { "lan" } else { "off" });
    persist(ui, state);
    refresh_settings(ui, state, false);
}

pub fn steam_toggled(ui: &AppWindow, state: &mut AppState, on: bool) {
    state.lib.settings_mut().steam_covers = on;
    persist(ui, state);
    refresh_settings(ui, state, false);
    if on {
        state.covers.steam_failed.clear();
        crate::covers::pump_covers(state);
        refresh_library(ui, state);
    }
}

pub fn set_limits_edited(ui: &AppWindow, _state: &mut AppState, cpu: &str, mem: &str) {
    let _ = set_limit_errors(ui, cpu, mem, true);
}

pub fn set_cpu_max(ui: &AppWindow, state: &mut AppState) {
    let cpu = vaultplay_core::host_max_cpu_limit();
    let mem = ui.get_set_mem().to_string();
    set_limits_commit(ui, state, &cpu, &mem);
}

pub fn set_mem_max(ui: &AppWindow, state: &mut AppState) {
    let cpu = ui.get_set_cpu().to_string();
    let mem = vaultplay_core::host_max_mem_limit();
    set_limits_commit(ui, state, &cpu, &mem);
}

pub fn set_limits_commit(ui: &AppWindow, state: &mut AppState, cpu: &str, mem: &str) {
    let (cpu, mem) = match set_limit_errors(ui, cpu, mem, true) {
        Ok(normalized) => normalized,
        Err(_) => {
            ui.set_set_saved(false);
            return;
        }
    };
    ui.set_set_cpu(cpu.clone().into());
    ui.set_set_mem(mem.clone().into());
    ui.set_set_error(String::new().into());
    if state.lib.settings_mut().cpu == cpu && state.lib.settings_mut().mem == mem {
        return;
    }
    state.lib.settings_mut().cpu = cpu;
    state.lib.settings_mut().mem = mem;
    if persist(ui, state) {
        ui.set_set_saved(true);
        state.set_saved_at = Some(Instant::now());
    }
}

pub fn doctor_refresh(ui: &AppWindow, state: &mut AppState) {
    if state.doctor_loading {
        return;
    }
    state.doctor_loading = true;
    refresh_settings(ui, state, false);
    refresh_doctor_summary(ui, state);
    let base = state.base.clone();
    std::thread::spawn(move || {
        let checks = vaultplay_exec::doctor(&base, &vaultplay_exec::HostEnv::from_env());
        let _ = slint::invoke_from_event_loop(move || {
            with_app(|ui, state| {
                state.doctor = checks;
                state.doctor_loading = false;
                refresh_settings(ui, state, false);
                refresh_doctor_summary(ui, state);
                maybe_proton_onboarding(ui, state);
            });
        });
    });
}

// ---------------------------------------------------------------------
// Changelog, updates, Proton onboarding, import and launch arguments
// ---------------------------------------------------------------------

pub fn changelog_text() -> &'static str {
    include_str!("../../../../CHANGELOG.md")
}

pub(crate) fn changelog_blocks(markdown: &str) -> Vec<ChangelogBlockItem> {
    let mut blocks = util::parse_markdown_blocks(markdown);
    // The dialog title already says "What's new in VaultPlay <version>";
    // repeating the document's own "# Changelog" heading is noise.
    if matches!(
        blocks.first(),
        Some(util::MarkdownBlock::Heading { level: 1, text }) if text.eq_ignore_ascii_case("changelog")
    ) {
        blocks.remove(0);
    }
    blocks
        .into_iter()
        .map(|block| match block {
            util::MarkdownBlock::Heading { level, text } => ChangelogBlockItem {
                kind: i32::from(level),
                text: text.into(),
                body: slint::StyledText::from_plain_text(""),
            },
            util::MarkdownBlock::Body(markdown) => ChangelogBlockItem {
                kind: 0,
                text: String::new().into(),
                body: slint::StyledText::from_markdown(&markdown)
                    .unwrap_or_else(|_| slint::StyledText::from_plain_text(&markdown)),
            },
            util::MarkdownBlock::Code(code) => ChangelogBlockItem {
                kind: 7,
                text: code.into(),
                body: slint::StyledText::from_plain_text(""),
            },
            util::MarkdownBlock::Rule => ChangelogBlockItem {
                kind: 8,
                text: String::new().into(),
                body: slint::StyledText::from_plain_text(""),
            },
        })
        .collect()
}

pub fn changelog_clicked(ui: &AppWindow, state: &mut AppState) {
    state
        .models
        .changelog
        .set_vec(changelog_blocks(changelog_text()));
    open_dialog(
        ui,
        state,
        DialogState {
            kind: DialogKind::Changelog,
            title: format!("What's new in VaultPlay {}", env!("CARGO_PKG_VERSION")),
            confirm_label: "Close".to_string(),
            ..DialogState::default()
        },
    );
}

pub(crate) fn update_status_text(state: &AppState) -> String {
    if state.update_loading {
        return "Checking GitHub releases…".to_string();
    }
    if !state.update_error.is_empty() {
        return state.update_error.clone();
    }
    match &state.update_info {
        Some(info) if info.update_available => format!(
            "VaultPlay {} is available — you have {}.",
            info.latest_version, info.current_version
        ),
        Some(info) => format!("VaultPlay {} is up to date.", info.current_version),
        None => "No update check has run yet.".to_string(),
    }
}

pub fn update_toggled(ui: &AppWindow, state: &mut AppState, on: bool) {
    state.lib.settings_mut().update_checks = on;
    persist(ui, state);
    refresh_settings(ui, state, false);
}

pub fn update_check(ui: &AppWindow, state: &mut AppState, manual: bool) {
    if state.update_loading {
        return;
    }
    state.update_loading = true;
    state.update_error.clear();
    refresh_settings(ui, state, false);
    std::thread::spawn(move || {
        let result = vaultplay_core::check_for_update(env!("CARGO_PKG_VERSION"));
        let _ = slint::invoke_from_event_loop(move || {
            with_app(move |ui, state| {
                state.update_loading = false;
                match result {
                    Ok(info) => {
                        if info.update_available {
                            show_info(
                                ui,
                                state,
                                &format!("VaultPlay {} is available.", info.latest_version),
                            );
                        } else if manual {
                            show_info(ui, state, "VaultPlay is up to date.");
                        }
                        state.update_info = Some(info);
                    }
                    Err(e) => {
                        state.update_error = format!("Update check failed: {e}");
                        if manual {
                            show_error(ui, state, &state.update_error.clone());
                        }
                    }
                }
                refresh_settings(ui, state, false);
            });
        });
    });
}

pub fn open_release(ui: &AppWindow, state: &mut AppState) {
    if let Some(info) = &state.update_info {
        let _ = std::process::Command::new("xdg-open")
            .arg(&info.release_url)
            .spawn();
    } else {
        show_error(ui, state, "run an update check first");
    }
}

pub(crate) fn proton_found(state: &AppState) -> bool {
    state
        .doctor
        .iter()
        .any(|check| check.name == "Proton" && check.ok)
}

pub fn proton_setup_clicked(ui: &AppWindow, state: &mut AppState) {
    open_dialog(
        ui,
        state,
        DialogState {
            kind: DialogKind::ProtonSetup,
            title: "Set up Proton".to_string(),
            body: "Windows games run through Proton. VaultPlay can download the latest UMU-Proton into its own managed folder after verifying the publisher SHA-512 checksum, or you can choose an existing Proton folder. Nothing is installed into Steam or system folders.".to_string(),
            confirm_label: "Close".to_string(),
            ..DialogState::default()
        },
    );
}

pub fn proton_install_clicked(ui: &AppWindow, state: &mut AppState) {
    if state.proton_loading {
        return;
    }
    state.proton_loading = true;
    state.proton_status = "Preparing Proton download…".to_string();
    refresh_settings(ui, state, false);
    let base = state.base.clone();
    std::thread::spawn(move || {
        let mut progress = |message: &str| {
            let message = message.to_string();
            let _ = slint::invoke_from_event_loop(move || {
                with_app(move |ui, state| {
                    state.proton_status = message;
                    refresh_settings(ui, state, false);
                });
            });
        };
        let result = vaultplay_exec::install_managed_proton(&base, &mut progress);
        let _ = slint::invoke_from_event_loop(move || {
            with_app(move |ui, state| {
                state.proton_loading = false;
                match result {
                    Ok(path) => {
                        state.proton_status = format!("Proton installed: {}", path.display());
                        state.lib.settings_mut().proton_onboarding_dismissed = true;
                        state.proton_cache = None;
                        persist(ui, state);
                        show_info(ui, state, "Proton is ready.");
                        if util::async_may_close_dialog(
                            state.dialogs.current.kind.as_i32(),
                            DialogKind::ProtonSetup.as_i32(),
                        ) {
                            close_dialog(ui, state);
                        }
                        doctor_refresh(ui, state);
                    }
                    Err(e) => {
                        state.proton_status = format!("Proton setup failed: {e}");
                        show_error(ui, state, &state.proton_status.clone());
                    }
                }
                refresh_settings(ui, state, false);
            });
        });
    });
}

pub fn proton_choose_clicked(_ui: &AppWindow, _state: &mut AppState) {
    std::thread::spawn(|| {
        let picked = rfd::FileDialog::new()
            .set_title("Choose a Proton build folder")
            .pick_folder();
        if let Some(path) = picked {
            let _ = slint::invoke_from_event_loop(move || {
                with_app(move |ui, state| {
                    let home = vaultplay_exec::HostEnv::from_env().home;
                    match vaultplay_exec::find_proton(Some(&path), None, &home) {
                        Ok(found) => {
                            state.lib.settings_mut().proton_dir =
                                Some(found.to_string_lossy().into_owned());
                            state.lib.settings_mut().proton_onboarding_dismissed = true;
                            state.proton_status = format!("Using Proton: {}", found.display());
                            state.proton_cache = None;
                            persist(ui, state);
                            show_info(ui, state, "Proton folder saved.");
                            if util::async_may_close_dialog(
                                state.dialogs.current.kind.as_i32(),
                                DialogKind::ProtonSetup.as_i32(),
                            ) {
                                close_dialog(ui, state);
                            }
                            doctor_refresh(ui, state);
                        }
                        Err(e) => set_dialog_error(ui, state, &format!("{e}")),
                    }
                    refresh_settings(ui, state, false);
                });
            });
        }
    });
}

pub fn proton_clear_clicked(ui: &AppWindow, state: &mut AppState) {
    state.lib.settings_mut().proton_dir = None;
    state.proton_cache = None;
    state.proton_status = "Using automatic Proton discovery.".to_string();
    persist(ui, state);
    refresh_settings(ui, state, false);
    doctor_refresh(ui, state);
}

pub fn maybe_proton_onboarding(ui: &AppWindow, state: &mut AppState) {
    if state.lib.entries().is_empty()
        && !state.lib.settings().proton_onboarding_dismissed
        && !state.doctor.is_empty()
        && !proton_found(state)
        && state.dialogs.current.kind == DialogKind::None
    {
        proton_setup_clicked(ui, state);
    }
}

pub fn sb_steam_bridge_toggled(ui: &AppWindow, state: &mut AppState, on: bool) {
    let Some(entry_id) = state.view.detail_id.clone() else {
        return;
    };
    if on {
        let known = state
            .lib
            .get(&entry_id)
            .map(|e| e.steam_app_id.is_some())
            .unwrap_or(false);
        if !known {
            show_error(
                ui,
                state,
                "No Steam app id known for this game; re-import it from Steam first.",
            );
            refresh_detail(ui, state, false);
            return;
        }
    }
    if let Some(entry) = state.lib.get_mut(&entry_id) {
        entry.steam_bridge = on;
    }
    persist(ui, state);
    if state.running.is_some() {
        show_info(ui, state, "Steam bridge change applies from the next run.");
    }
    refresh_detail(ui, state, false);
}
