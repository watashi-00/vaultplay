//! Split from the former single-file app module; see `app.rs`.

use super::{
    cached_local_cover, category_names, cover_image, entry_in_profile, now_unix,
    profile_display_name, proton_found, refresh_multiplayer, update_status_text, util, AppState,
    AppWindow, CandidateItem, CardItem, CardRow, DoctorItem, Entry, Instant, Model, ModelRc,
    PathBuf, ProfileItem, ProfileRow, SidebarGameItem, VecModel,
};

/// GPU list, cached: sysfs probing on every detail refresh is
/// wasted work; hardware does not change minute to minute.
pub fn cached_gpus(state: &mut AppState) -> Vec<vaultplay_core::GpuInfo> {
    if let Some((at, gpus)) = &state.gpu_cache {
        if at.elapsed() < std::time::Duration::from_secs(60) {
            return gpus.clone();
        }
    }
    let gpus = vaultplay_core::detect_gpus();
    state.gpu_cache = Some((Instant::now(), gpus.clone()));
    gpus
}

/// Installed Proton builds, cached for the same reason (directory
/// scans of several Steam bases per refresh). Invalidated when a
/// Proton install/choice changes.
pub fn cached_proton_dirs(state: &mut AppState) -> Vec<PathBuf> {
    if let Some((at, dirs)) = &state.proton_cache {
        if at.elapsed() < std::time::Duration::from_secs(30) {
            return dirs.clone();
        }
    }
    let home = vaultplay_exec::HostEnv::from_env().home;
    let dirs = vaultplay_exec::discover_proton_builds(&home, Some(&state.base));
    state.proton_cache = Some((Instant::now(), dirs.clone()));
    dirs
}

pub fn refresh_all(ui: &AppWindow, state: &mut AppState) {
    ui.set_page(state.view.page);
    refresh_library(ui, state);
    if state.view.page == 1 {
        refresh_detail(ui, state, false);
    }
    if state.view.page == 2 {
        refresh_settings(ui, state, false);
    }
    if state.view.page == 3 {
        refresh_multiplayer(ui, state, false);
    }
    refresh_dialog(ui, state);
}

/// One library card, shared by the full refresh and `refresh_entry`.
fn card_item(state: &mut AppState, entry: &Entry, searching: bool) -> CardItem {
    let (cover, has_cover) = cover_image(state, entry);
    let status = if state.removing_id.as_deref() == Some(entry.id.as_str()) {
        "Removing…".to_string()
    } else {
        util::display_status(
            state.lib.status(entry),
            std::path::Path::new(&entry.source_exe).is_file(),
            entry.installed_exe.is_some(),
        )
    };
    let meta = if searching {
        format!(
            "{} · {}",
            profile_display_name(state, entry),
            entry.category
        )
    } else {
        entry.category.clone()
    };
    CardItem {
        id: entry.id.clone().into(),
        name: entry.name.clone().into(),
        status: status.into(),
        meta: meta.into(),
        playtime: if entry.play_seconds == 0 {
            "Not played".into()
        } else {
            util::format_playtime(entry.play_seconds).into()
        },
        cover,
        has_cover,
        running: state.running.as_ref().map(|r| r.entry_id.as_str()) == Some(entry.id.as_str()),
        selected: state.view.selected_id.as_deref() == Some(entry.id.as_str()),
    }
}

/// One sidebar "My games" row, shared by refresh and `refresh_entry`.
fn sidebar_item(state: &mut AppState, entry: &Entry) -> SidebarGameItem {
    let (cover, has_cover) = cover_image(state, entry);
    SidebarGameItem {
        id: entry.id.clone().into(),
        name: entry.name.clone().into(),
        cover,
        has_cover,
        running: state.running.as_ref().map(|r| r.entry_id.as_str()) == Some(entry.id.as_str()),
        selected: state.view.page == 1
            && state.view.detail_id.as_deref() == Some(entry.id.as_str()),
    }
}

/// Targeted refresh for one entry (cover arrived, run finished,
/// playtime credited): update its card, sidebar row and Game
/// Servers card in place and the detail page if it shows this
/// entry, instead of rebuilding every model via `refresh_all`.
/// Falls back to a full library refresh when the entry is gone
/// (removal changes counts/order, which is not a targeted update).
/// Model signatures are left stale on purpose: the next full
/// refresh rebuilds and re-signs, so nothing can drift.
pub fn refresh_entry(ui: &AppWindow, state: &mut AppState, entry_id: &str) {
    let Some(entry) = state.lib.get(entry_id).cloned() else {
        refresh_library(ui, state);
        return;
    };
    let searching = !state.view.search.trim().is_empty();
    let card = card_item(state, &entry, searching);
    for row in &state.models.row_cards {
        for index in 0..row.row_count() {
            if row
                .row_data(index)
                .map(|c| c.id == card.id)
                .unwrap_or(false)
            {
                row.set_row_data(index, card.clone());
            }
        }
    }
    let sidebar = sidebar_item(state, &entry);
    for index in 0..state.models.my_games.row_count() {
        if state
            .models
            .my_games
            .row_data(index)
            .map(|item| item.id == sidebar.id)
            .unwrap_or(false)
        {
            state.models.my_games.set_row_data(index, sidebar.clone());
        }
    }
    for index in 0..state.models.games.row_count() {
        if let Some(mut gs_card) = state.models.games.row_data(index) {
            if gs_card.id == card.id {
                gs_card.status = state.lib.status(&entry).into();
                gs_card.cover = card.cover.clone();
                gs_card.has_cover = card.has_cover;
                gs_card.running = card.running;
                state.models.games.set_row_data(index, gs_card);
            }
        }
    }
    ui.set_busy(state.running.is_some());
    ui.set_stopping(state.running.as_ref().map(|r| r.stopping).unwrap_or(false));
    if state.view.page == 1 && state.view.detail_id.as_deref() == Some(entry_id) {
        refresh_detail(ui, state, false);
    }
}

pub fn refresh_library(ui: &AppWindow, state: &mut AppState) {
    // Profile chips (wrapped rows computed from the content width).
    let mut items: Vec<ProfileItem> = state
        .lib
        .profiles()
        .iter()
        .map(|p| {
            let count = state
                .lib
                .entries()
                .iter()
                .filter(|e| entry_in_profile(e, &p.id, &p.name))
                .count();
            ProfileItem {
                id: p.id.clone().into(),
                name: p.name.clone().into(),
                description: p.description.clone().into(),
                count: count as i32,
                active: state.lib.active_profile() == p.id || state.lib.active_profile() == p.name,
                is_new: false,
            }
        })
        .collect();
    items.push(ProfileItem {
        id: "__new__".into(),
        name: "New Profile".into(),
        description: String::new().into(),
        count: 0,
        active: false,
        is_new: true,
    });
    let profile_sig = format!(
        "{}|{:?}",
        state.view.profile_columns,
        items
            .iter()
            .map(|i| format!(
                "{}:{}:{}:{}:{}",
                i.id, i.name, i.description, i.count, i.active
            ))
            .collect::<Vec<_>>()
    );
    if profile_sig != state.models.profile_sig {
        state.models.profile_sig = profile_sig;
        let profile_rows: Vec<ProfileRow> = util::chunk_rows(&items, state.view.profile_columns)
            .into_iter()
            .map(|row| ProfileRow {
                items: ModelRc::new(VecModel::from(row)),
            })
            .collect();
        state.models.profile_rows.set_vec(profile_rows);
    }

    if state.models.categories.row_count() == 0 {
        let mut cats: Vec<slint::SharedString> = vec!["All".into()];
        cats.extend(category_names().into_iter().map(Into::into));
        state.models.categories.set_vec(cats);
    }
    ui.set_busy(state.running.is_some());
    ui.set_stopping(state.running.as_ref().map(|r| r.stopping).unwrap_or(false));
    ui.set_category_index(state.view.category_index as i32);
    ui.set_sort_index(state.view.sort_index as i32);
    ui.set_view_list(state.view.view_list);

    // Filter: search covers every profile; otherwise the active one.
    let searching = !state.view.search.trim().is_empty();
    let active = state.lib.active_profile().to_string();
    let active_name = state
        .lib
        .profiles()
        .iter()
        .find(|p| p.id == active || p.name == active)
        .map(|p| p.name.clone())
        .unwrap_or_else(|| active.clone());
    let wanted_category: Option<String> = if state.view.category_index == 0 {
        None
    } else {
        category_names().get(state.view.category_index - 1).cloned()
    };
    let query = state.view.search.clone();
    let mut refs: Vec<&Entry> = state
        .lib
        .entries()
        .iter()
        .filter(|e| {
            if let Some(cat) = &wanted_category {
                if !e.category.eq_ignore_ascii_case(cat) {
                    return false;
                }
            }
            if searching {
                vaultplay_core::entry_matches(e, &query)
                    || util::extra_search_match(
                        &query,
                        &profile_display_name(state, e),
                        state.lib.status(e),
                    )
            } else {
                entry_in_profile(e, &active, &active_name)
            }
        })
        .collect();
    let mode = match state.view.sort_index {
        1 => "title",
        2 => "status",
        _ => "recent",
    };
    vaultplay_core::sort_entries(&mut refs, mode);
    let entries: Vec<Entry> = refs.into_iter().cloned().collect();
    state.view.visible_ids = entries.iter().map(|e| e.id.clone()).collect();
    if !state
        .view
        .selected_id
        .as_ref()
        .map(|id| state.view.visible_ids.contains(id))
        .unwrap_or(false)
    {
        state.view.selected_id = state.view.visible_ids.first().cloned();
    }

    let mut cards: Vec<CardItem> = Vec::with_capacity(entries.len());
    for entry in &entries {
        cards.push(card_item(state, entry, searching));
    }
    let columns = if state.view.view_list {
        1
    } else {
        state.view.columns
    };
    let rows_sig = format!(
        "{}|{}|{:?}",
        columns,
        state.view.view_list,
        cards
            .iter()
            .map(|c| format!(
                "{}:{}:{}:{}:{}:{}:{}:{}",
                c.id, c.name, c.status, c.meta, c.playtime, c.has_cover, c.selected, c.running
            ))
            .collect::<Vec<_>>()
    );
    // Cover bytes can change under the same has_cover flag (manual
    // cover replacing a Steam one), so include the resolved path.
    let cover_paths: Vec<String> = entries
        .iter()
        .map(|e| {
            cached_local_cover(state, e)
                .map(|p| p.display().to_string())
                .unwrap_or_default()
        })
        .collect();
    let rows_sig = format!("{rows_sig}|{cover_paths:?}");
    if rows_sig != state.models.rows_sig {
        state.models.rows_sig = rows_sig;
        state.models.row_cards = util::chunk_rows(&cards, columns)
            .into_iter()
            .map(|row| std::rc::Rc::new(VecModel::from(row)))
            .collect();
        let rows: Vec<CardRow> = state
            .models
            .row_cards
            .iter()
            .map(|row| CardRow {
                cards: ModelRc::from(row.clone()),
            })
            .collect();
        state.models.rows.set_vec(rows);
    }

    let empty_kind = if state.lib.entries().is_empty() {
        1
    } else if cards.is_empty() && searching {
        2
    } else if cards.is_empty() {
        3
    } else {
        0
    };
    ui.set_empty_kind(empty_kind);
    ui.set_result_count(cards.len() as i32);
    ui.set_searching(searching);

    refresh_my_games(state);
    crate::covers::pump_covers(state);
}

/// Sidebar "My games": every library entry (not just the active
/// profile or search result), most recently played first, with its
/// cover icon. Clicking a row opens that game (see
/// `on_my_game_clicked` in main). Rebuilt only when the signature
/// changes so sidebar focus survives unrelated refreshes.
pub fn refresh_my_games(state: &mut AppState) {
    let mut refs: Vec<&Entry> = state.lib.entries().iter().collect();
    vaultplay_core::sort_entries(&mut refs, "recent");
    let entries: Vec<Entry> = refs.into_iter().cloned().collect();
    let mut items: Vec<SidebarGameItem> = Vec::with_capacity(entries.len());
    for entry in &entries {
        items.push(sidebar_item(state, entry));
    }
    let cover_paths: Vec<String> = entries
        .iter()
        .map(|e| {
            cached_local_cover(state, e)
                .map(|p| p.display().to_string())
                .unwrap_or_default()
        })
        .collect();
    let sig = format!(
        "{:?}|{cover_paths:?}",
        items
            .iter()
            .map(|i| format!(
                "{}:{}:{}:{}:{}",
                i.id, i.name, i.has_cover, i.running, i.selected
            ))
            .collect::<Vec<_>>()
    );
    if sig != state.models.my_games_sig {
        state.models.my_games_sig = sig;
        state.models.my_games.set_vec(items);
    }
}

pub fn refresh_detail(ui: &AppWindow, state: &mut AppState, force_fields: bool) {
    let Some(detail_id) = state.view.detail_id.clone() else {
        return;
    };
    let Some(entry) = state.lib.get(&detail_id).cloned() else {
        state.view.page = 0;
        state.view.detail_id = None;
        ui.set_page(0);
        refresh_library(ui, state);
        return;
    };
    let (cover, has_cover) = cover_image(state, &entry);
    ui.set_d_cover(cover);
    ui.set_d_has_cover(has_cover);
    ui.set_d_name(entry.name.clone().into());
    let removing = state.removing_id.as_deref() == Some(entry.id.as_str());
    ui.set_d_removing(removing);
    let status = if removing {
        "Removing…".to_string()
    } else {
        util::display_status(
            state.lib.status(&entry),
            std::path::Path::new(&entry.source_exe).is_file(),
            entry.installed_exe.is_some(),
        )
    };
    ui.set_d_status(status.clone().into());
    ui.set_d_grouping(
        format!(
            "{} · {}",
            profile_display_name(state, &entry),
            entry.category
        )
        .into(),
    );
    ui.set_d_source(entry.source_exe.clone().into());
    ui.set_d_isolated(entry.profile.clone().into());
    ui.set_d_exe(
        entry
            .installed_exe
            .as_ref()
            .map(|p| {
                let profile_dir = state.lib.profile_dir(&entry);
                std::path::Path::new(p)
                    .strip_prefix(&profile_dir)
                    .map(|rel| rel.display().to_string())
                    .unwrap_or_else(|_| p.clone())
            })
            .unwrap_or_else(|| "Not installed yet".to_string())
            .into(),
    );
    ui.set_d_last(util::format_ago(now_unix(), entry.last_run.unwrap_or(0)).into());
    ui.set_d_playtime(
        if entry.play_seconds == 0 {
            "Not played yet".to_string()
        } else {
            util::format_playtime(entry.play_seconds)
        }
        .into(),
    );
    ui.set_d_can_clear(entry.installed_exe.is_some());
    ui.set_d_can_reinstall(entry.kind == "setup" && entry.installed_exe.is_some());

    let running_this = state
        .running
        .as_ref()
        .map(|r| r.entry_id == entry.id)
        .unwrap_or(false);
    ui.set_d_running(running_this);
    ui.set_busy(state.running.is_some());
    ui.set_stopping(state.running.as_ref().map(|r| r.stopping).unwrap_or(false));
    if let Some(run) = &state.running {
        if !running_this {
            ui.set_busy_label(format!("{} is running…", run.entry_name).into());
        }
    }

    let playable = state.lib.playable(&entry);
    let status_lower = status.to_ascii_lowercase();
    let setup_pending = status_lower.contains("setup") || status_lower.contains("pending");
    let source_missing = status == "Source missing";
    if removing {
        ui.set_d_primary("Removing…".into());
        ui.set_d_primary_enabled(false);
        ui.set_d_primary_install(false);
        ui.set_d_hint("Removing the isolated profile. Actions unlock when it finishes.".into());
    } else if running_this {
        ui.set_d_primary("Running…".into());
        ui.set_d_primary_enabled(false);
        ui.set_d_primary_install(false);
        ui.set_d_hint(String::new().into());
    } else if state.running.is_some() {
        ui.set_d_primary((if playable { "Play" } else { "Install" }).into());
        ui.set_d_primary_enabled(false);
        ui.set_d_primary_install(!playable);
        ui.set_d_hint("Another game is running. VaultPlay runs one sandbox at a time.".into());
    } else if source_missing {
        ui.set_d_primary("Play".into());
        ui.set_d_primary_enabled(false);
        ui.set_d_primary_install(false);
        ui.set_d_hint(
            "The source executable is missing, so this cannot launch. Put the file back or remove the entry."
                .into(),
        );
    } else if playable {
        ui.set_d_primary("Play".into());
        ui.set_d_primary_enabled(true);
        ui.set_d_primary_install(false);
        ui.set_d_hint(String::new().into());
    } else if setup_pending {
        ui.set_d_primary("Install".into());
        ui.set_d_primary_enabled(true);
        ui.set_d_primary_install(true);
        ui.set_d_hint(String::new().into());
    } else {
        ui.set_d_primary("Play".into());
        ui.set_d_primary_enabled(false);
        ui.set_d_primary_install(false);
        ui.set_d_hint(
            "No playable executable found. Use Detect executable or Browse executable.".into(),
        );
    }

    refresh_combo_models(state);
    let sb_profile = state
        .lib
        .profiles()
        .iter()
        .position(|p| p.id == entry.sandbox_profile || p.name == entry.sandbox_profile)
        .unwrap_or(0);
    ui.set_sb_profile_index(sb_profile as i32);
    let sb_category = category_names()
        .iter()
        .position(|c| c.eq_ignore_ascii_case(&entry.category))
        .unwrap_or(0);
    ui.set_sb_category_index(sb_category as i32);
    ui.set_sb_net(vaultplay_core::effective_network_mode(&entry) != "off");
    ui.set_sb_network_mode(vaultplay_core::effective_network_mode(&entry).into());
    ui.set_sb_write(entry.write_game_dir);
    ui.set_sb_steam_bridge(entry.steam_bridge);
    ui.set_sb_steam_known(entry.steam_app_id.is_some());
    ui.set_sb_renderer_index(match entry.graphics_renderer.as_str() {
        vaultplay_core::GRAPHICS_DXVK => 1,
        vaultplay_core::GRAPHICS_WINED3D => 2,
        _ => 0,
    });
    ui.set_sb_window_index(match entry.window_mode.as_str() {
        vaultplay_core::WINDOW_VIRTUAL_DESKTOP => 1,
        vaultplay_core::WINDOW_CONTAINED => 2,
        _ => 0,
    });
    let gpu_labels = vaultplay_core::gpu_dropdown_labels(&cached_gpus(state));
    state.models.gpu_names.set_vec(
        gpu_labels
            .into_iter()
            .map(slint::SharedString::from)
            .collect::<Vec<_>>(),
    );
    ui.set_sb_gpu_index(match entry.gpu_preference.as_str() {
        vaultplay_core::GPU_DISCRETE => 1,
        vaultplay_core::GPU_INTEGRATED => 2,
        _ => 0,
    });
    {
        let mut dirs = cached_proton_dirs(state);
        // A saved override that is no longer installed stays visible
        // and selected; launching then fails explicitly naming it,
        // instead of silently running a different Proton.
        if let Some(saved) = entry.proton_dir.as_deref() {
            let saved_path = std::path::PathBuf::from(saved);
            if !dirs.iter().any(|dir| dir == &saved_path) {
                dirs.insert(0, saved_path);
            }
        }
        let mut labels = vec!["Auto (global Proton choice)".to_string()];
        labels.extend(dirs.iter().map(|dir| {
            let name = dir
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| dir.display().to_string());
            if dir.join("proton").is_file() {
                name
            } else {
                format!("Missing: {name}")
            }
        }));
        state.models.proton_names.set_vec(
            labels
                .into_iter()
                .map(slint::SharedString::from)
                .collect::<Vec<_>>(),
        );
        ui.set_sb_proton_index(match entry.proton_dir.as_deref() {
            Some(saved) => dirs
                .iter()
                .position(|dir| dir == &std::path::PathBuf::from(saved))
                .map(|pos| pos as i32 + 1)
                .unwrap_or(0),
            None => 0,
        });
        state.models.proton_dirs = dirs;
    }
    ui.set_d_is_setup(entry.kind == "setup" && !playable);
    if force_fields {
        ui.set_sb_launch_args(vaultplay_core::format_command_args(&entry.launch_args).into());
        ui.set_sb_install_args(vaultplay_core::format_command_args(&entry.install_args).into());
        ui.set_sb_args_error(String::new().into());
        ui.set_sb_window_resolution(entry.window_resolution.clone().into());
        ui.set_sb_frame_rate(entry.frame_rate_limit.to_string().into());
        ui.set_sb_compat_error(String::new().into());
        ui.set_sb_cpu(entry.cpu.clone().into());
        ui.set_sb_mem(entry.mem.clone().into());
        ui.set_sb_error(String::new().into());
        ui.set_sb_cpu_error(String::new().into());
        ui.set_sb_mem_error(String::new().into());
        ui.set_sb_saved(false);
        state.sb_saved_at = None;
    }
    // Log is per game: only this entry's own output is shown, and the
    // user's Hide/Show choice is never overridden by a refresh.
    // Only push the (potentially 20k-line) log text into Slint when
    // it actually changed; refreshes happen far more often.
    let (log_sig, log_count) = state
        .log
        .logs
        .get(&entry.id)
        .map(|l| {
            (
                format!("{}:{}:{}", entry.id, l.line_count(), l.text().len()),
                l.line_count(),
            )
        })
        .unwrap_or_default();
    if log_sig != state.log.shown_sig {
        state.log.shown_sig = log_sig;
        let empty = String::new();
        let log_text = state
            .log
            .logs
            .get(&entry.id)
            .map(|l| l.text())
            .unwrap_or(&empty);
        ui.set_log_text(log_text.into());
    }
    ui.set_log_count(log_count as i32);
    ui.set_log_title(format!("Execution log — {}", entry.name).into());
}

pub fn refresh_settings(ui: &AppWindow, state: &mut AppState, force_fields: bool) {
    ui.set_set_net(state.lib.settings().net);
    ui.set_steam_covers(state.lib.settings().steam_covers);
    ui.set_update_checks(state.lib.settings().update_checks);
    ui.set_update_loading(state.update_loading);
    ui.set_update_status(update_status_text(state).into());
    ui.set_update_available(
        state
            .update_info
            .as_ref()
            .map(|info| info.update_available)
            .unwrap_or(false),
    );
    ui.set_proton_path(
        state
            .lib
            .settings()
            .proton_dir
            .clone()
            .unwrap_or_default()
            .into(),
    );
    ui.set_proton_loading(state.proton_loading);
    ui.set_proton_status(state.proton_status.clone().into());
    ui.set_proton_found(proton_found(state));
    ui.set_import_loading(state.import_loading);
    if force_fields {
        ui.set_set_cpu(state.lib.settings().cpu.clone().into());
        ui.set_set_mem(state.lib.settings().mem.clone().into());
        ui.set_set_error(String::new().into());
        ui.set_set_cpu_error(String::new().into());
        ui.set_set_mem_error(String::new().into());
        ui.set_set_saved(false);
        state.set_saved_at = None;
    }
    let items: Vec<DoctorItem> = state
        .doctor
        .iter()
        .map(|c| DoctorItem {
            name: c.name.clone().into(),
            ok: c.ok,
            detail: if c.required {
                c.detail.clone()
            } else {
                format!("optional: {}", c.detail)
            }
            .into(),
            fix: c.fix.clone().into(),
        })
        .collect();
    state.models.doctor.set_vec(items);
    ui.set_doctor_loading(state.doctor_loading);
    refresh_doctor_summary(ui, state);
}

pub fn refresh_doctor_summary(ui: &AppWindow, state: &AppState) {
    // doctor-state: 0 unknown/checking, 1 ok, 2 issues. Never green
    // before a check has actually completed.
    if state.doctor_loading {
        ui.set_doctor_summary("Doctor: checking…".into());
        ui.set_doctor_ok(false);
        ui.set_doctor_state(0);
        return;
    }
    let failed = state.doctor.iter().filter(|c| c.required && !c.ok).count();
    let optional_failed = state.doctor.iter().filter(|c| !c.required && !c.ok).count();
    if state.doctor.is_empty() {
        ui.set_doctor_summary("Doctor: not checked".into());
        ui.set_doctor_ok(false);
        ui.set_doctor_state(0);
    } else if failed == 0 {
        ui.set_doctor_summary(
            if optional_failed == 0 {
                "Doctor: all checks OK".to_string()
            } else {
                format!("Doctor: required checks OK ({optional_failed} optional unavailable)")
            }
            .into(),
        );
        ui.set_doctor_ok(true);
        ui.set_doctor_state(1);
    } else if failed == 1 {
        ui.set_doctor_summary("Doctor: 1 issue".into());
        ui.set_doctor_ok(false);
        ui.set_doctor_state(2);
    } else {
        ui.set_doctor_summary(format!("Doctor: {failed} issues").into());
        ui.set_doctor_ok(false);
        ui.set_doctor_state(2);
    }
}

/// Combo models shared by detail/dialog; rebuilt only when the names
/// actually change so an open combo / focused field keeps its focus.
pub fn refresh_combo_models(state: &mut AppState) {
    let names: Vec<String> = state
        .lib
        .profiles()
        .iter()
        .map(|p| p.name.clone())
        .collect();
    let sig = format!("{:?}|{:?}", names, category_names());
    if sig == state.models.combo_sig {
        return;
    }
    state.models.combo_sig = sig;
    state.models.profile_names.set_vec(
        names
            .into_iter()
            .map(slint::SharedString::from)
            .collect::<Vec<_>>(),
    );
    state.models.category_names.set_vec(
        category_names()
            .into_iter()
            .map(slint::SharedString::from)
            .collect::<Vec<_>>(),
    );
}

/// Push dialog chrome (title/body/labels) without touching the fields
/// the user may be editing. Field values are populated exactly once,
/// in open_dialog, so an async refresh (covers, run completion) can
/// never erase typed input or reset the acknowledgement.
pub fn refresh_dialog(ui: &AppWindow, state: &mut AppState) {
    let d = &state.dialogs.current;
    ui.set_dlg_title(d.title.clone().into());
    ui.set_dlg_body(d.body.clone().into());
    ui.set_dlg_path(
        d.path
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_default()
            .into(),
    );
    ui.set_dlg_warning(d.warning.clone().into());
    ui.set_dlg_confirm(d.confirm_label.clone().into());
    ui.set_dlg_danger(d.danger);
    ui.set_dlg_confirm_enabled(d.confirm_enabled);
    ui.set_dlg_error(d.error.clone().into());
    ui.set_dlg_info(d.info.clone().into());
    ui.set_dlg_info_warn(d.info_warn);
    let kind = d.kind;
    refresh_combo_models(state);
    refresh_candidates(ui, state);
    refresh_import_candidates(ui, state);
    // Kind last: the overlay (and its initial-focus elements) is only
    // created once every bound property already holds its final value.
    ui.set_dialog_kind(kind.as_i32());
}

pub fn refresh_import_candidates(_ui: &AppWindow, state: &mut AppState) {
    let items: Vec<CandidateItem> = state
        .dialogs
        .current
        .import_candidates
        .iter()
        .enumerate()
        .map(|(i, c)| CandidateItem {
            label: c.name.clone().into(),
            detail: format!("{} · {} · {}", c.kind, c.origin, c.exe.display()).into(),
            selected: state.dialogs.current.import_selected.contains(&i),
        })
        .collect();
    state.models.import.set_vec(items);
}

pub fn refresh_candidates(_ui: &AppWindow, state: &mut AppState) {
    let sig = format!(
        "{}|{:?}",
        state.dialogs.current.candidate_index,
        state
            .dialogs
            .current
            .candidates
            .iter()
            .map(|c| format!("{}:{}", c.rel, c.size))
            .collect::<Vec<_>>()
    );
    if sig == state.models.candidates_sig {
        return;
    }
    state.models.candidates_sig = sig;
    let items: Vec<CandidateItem> = state
        .dialogs
        .current
        .candidates
        .iter()
        .enumerate()
        .map(|(i, c)| CandidateItem {
            label: c.rel.clone().into(),
            detail: util::format_size(c.size).into(),
            selected: i == state.dialogs.current.candidate_index,
        })
        .collect();
    state.models.candidates.set_vec(items);
}
