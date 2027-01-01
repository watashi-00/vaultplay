//! VaultPlay desktop application (Rust + Slint).
//!
//! The binary is intentionally thin: argument parsing, window creation,
//! callback wiring and the UI timer. State and actions live in
//! [`app`], process execution in [`runner`], covers in [`covers`].

mod app;
mod covers;
mod runner;
mod util;

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use slint::{ComponentHandle, ModelRc};

slint::include_modules!();

/// Debug-only offscreen platform: renders with the software renderer
/// into memory, never opening a window on the user's monitors. Used
/// for visual QA screenshots (VAULTPLAY_OFFSCREEN=1 +
/// VAULTPLAY_SNAPSHOT=<path.ppm>).
#[cfg(debug_assertions)]
struct OffscreenPlatform {
    window: std::rc::Rc<slint::platform::software_renderer::MinimalSoftwareWindow>,
}

#[cfg(debug_assertions)]
impl slint::platform::Platform for OffscreenPlatform {
    fn create_window_adapter(
        &self,
    ) -> Result<std::rc::Rc<dyn slint::platform::WindowAdapter>, slint::PlatformError> {
        Ok(self.window.clone())
    }
}

#[cfg(debug_assertions)]
fn apply_snapshot_page(ui: &AppWindow, state: &mut app::AppState, page: &str) {
    match page {
        "settings" => app::nav(ui, state, 2),
        "multiplayer" | "game-servers" => app::nav(ui, state, 3),
        "game-servers-room" => {
            app::nav(ui, state, 3);
            app::snapshot_room_online(ui, state);
        }
        "multiplayer-popup" => {
            if let Some(first) = state.lib.entries().first() {
                let id = first.id.clone();
                app::open_detail(ui, state, &id);
                app::mp_configure(ui, state);
            }
        }
        "about" => app::about_clicked(ui, state),
        "changelog" => app::changelog_clicked(ui, state),
        "proton-setup" => app::proton_setup_clicked(ui, state),
        "import" => {
            let report = vaultplay_core::ImportReport {
                candidates: vec![
                    vaultplay_core::ImportCandidate {
                        name: "Example Game".to_string(),
                        exe: std::path::PathBuf::from("/home/user/mygames/Example Game/game.exe"),
                        kind: "game".to_string(),
                        origin: "Folder /home/user/mygames".to_string(),
                        steam_app_id: None,
                    },
                    vaultplay_core::ImportCandidate {
                        name: "Steam Example".to_string(),
                        exe: std::path::PathBuf::from(
                            "/home/user/.local/share/Steam/steamapps/common/Steam Example/game.exe",
                        ),
                        kind: "game".to_string(),
                        origin: "Steam".to_string(),
                        steam_app_id: Some(620),
                    },
                ],
                truncated: false,
            };
            app::open_import_preview_snapshot(ui, state, report);
        }
        "new-profile" => app::profile_clicked(ui, state, "__new__"),
        "profile-menu" => app::profile_menu(ui, state, "gaming"),
        "search-none" => app::search_edited(ui, state, "zzzz-no-match"),
        "list" => {
            state.view.view_list = true;
            app::refresh_library(ui, state);
        }
        "detail" => {
            if let Some(first) = state.lib.entries().first() {
                let id = first.id.clone();
                app::open_detail(ui, state, &id);
            }
        }
        "remove" | "network" | "chooser" => {
            if let Some(first) = state.lib.entries().first() {
                let id = first.id.clone();
                app::open_detail(ui, state, &id);
                match page {
                    "remove" => app::remove_game_clicked(ui, state),
                    "network" => app::sb_net_toggled(ui, state, true),
                    _ => app::detect_clicked(ui, state),
                }
            }
        }
        "error" => {
            app::show_error(
                ui,
                state,
                "Example action error: the sandbox could not start (fixture).",
            );
        }
        _ => {}
    }
}

fn main() -> std::process::ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let home = match util::parse_args(args.iter().map(|s| s.as_str())) {
        util::ArgsAction::Version => {
            println!("vaultplay {}", env!("CARGO_PKG_VERSION"));
            return std::process::ExitCode::SUCCESS;
        }
        util::ArgsAction::Help => {
            println!("{}", util::USAGE);
            return std::process::ExitCode::SUCCESS;
        }
        util::ArgsAction::Error(message) => {
            eprintln!("vaultplay: {message}\n\n{}", util::USAGE);
            return std::process::ExitCode::from(2);
        }
        util::ArgsAction::Run { home } => home,
    };

    let base = home.unwrap_or_else(vaultplay_core::Library::default_base);
    let lib = match vaultplay_core::Library::open(base) {
        Ok(lib) => lib,
        Err(e) => {
            eprintln!("vaultplay: could not open the library: {e}");
            return std::process::ExitCode::FAILURE;
        }
    };
    let notices = lib.notices().to_vec();

    #[cfg(debug_assertions)]
    let offscreen_window = if std::env::var("VAULTPLAY_OFFSCREEN").is_ok()
        && std::env::var("VAULTPLAY_SNAPSHOT").is_ok()
    {
        let window = slint::platform::software_renderer::MinimalSoftwareWindow::new(
            slint::platform::software_renderer::RepaintBufferType::NewBuffer,
        );
        let _ = slint::platform::set_platform(Box::new(OffscreenPlatform {
            window: window.clone(),
        }));
        Some(window)
    } else {
        None
    };
    #[cfg(not(debug_assertions))]
    let _offscreen_window: Option<()> = None;

    let ui = match AppWindow::new() {
        Ok(ui) => ui,
        Err(e) => {
            eprintln!("vaultplay: could not create the window: {e}");
            return std::process::ExitCode::FAILURE;
        }
    };
    ui.set_version(env!("CARGO_PKG_VERSION").into());
    ui.set_host_cpu_max(vaultplay_core::host_max_cpu_limit().into());
    ui.set_host_mem_max(vaultplay_core::host_max_mem_limit().into());

    let state = Rc::new(RefCell::new(app::AppState::new(lib)));
    app::install(&ui, state.clone());

    // Bind the shared models once; refreshes rebuild them in place.
    {
        let st = state.borrow();
        ui.set_profile_rows(ModelRc::from(st.models.profile_rows.clone()));
        ui.set_categories(ModelRc::from(st.models.categories.clone()));
        ui.set_rows(ModelRc::from(st.models.rows.clone()));
        ui.set_my_games(ModelRc::from(st.models.my_games.clone()));
        ui.set_profile_names(ModelRc::from(st.models.profile_names.clone()));
        ui.set_category_names(ModelRc::from(st.models.category_names.clone()));
        ui.set_doctor(ModelRc::from(st.models.doctor.clone()));
        ui.set_candidates(ModelRc::from(st.models.candidates.clone()));
        ui.set_import_items(ModelRc::from(st.models.import.clone()));
        ui.set_changelog_blocks(ModelRc::from(st.models.changelog.clone()));
        ui.set_mp_game_names(ModelRc::from(st.models.game_names.clone()));
        ui.set_mp_devices(ModelRc::from(st.models.devices.clone()));
        ui.set_mp_slot_rows(ModelRc::from(st.models.slot_rows.clone()));
        ui.set_mp_layouts(ModelRc::from(st.models.layouts.clone()));
        ui.set_gs_games(ModelRc::from(st.models.games.clone()));
        ui.set_gs_peers(ModelRc::from(st.models.peers.clone()));
        ui.set_sb_gpu_names(ModelRc::from(st.models.gpu_names.clone()));
        ui.set_sb_proton_names(ModelRc::from(st.models.proton_names.clone()));
    }

    wire_callbacks(&ui);

    // Closing while a sandbox is running asks first.
    ui.window().on_close_requested(|| {
        let may_close = std::rc::Rc::new(std::cell::Cell::new(true));
        let flag = may_close.clone();
        app::with_app(move |ui, state| {
            flag.set(runner::request_close(ui, state));
        });
        if may_close.get() {
            slint::CloseRequestResponse::HideWindow
        } else {
            slint::CloseRequestResponse::KeepWindowShown
        }
    });

    // 500ms UI timer: busy spinner/elapsed, playtime credit, saved fade.
    let timer = slint::Timer::default();
    timer.start(
        slint::TimerMode::Repeated,
        Duration::from_millis(500),
        || {
            app::with_app(runner::timer_tick);
        },
    );

    app::with_app(move |ui, state| {
        app::refresh_all(ui, state);
        if !notices.is_empty() {
            // Load notices (e.g. a quarantined corrupt library) are
            // shown, never swallowed.
            for notice in &notices {
                app::show_error(ui, state, notice);
            }
        }
        if std::env::var("VAULTPLAY_OFFSCREEN").is_err() {
            app::doctor_refresh(ui, state);
            if state.lib.settings().update_checks {
                app::update_check(ui, state, false);
            }
            let current = env!("CARGO_PKG_VERSION");
            if !state.lib.entries().is_empty()
                && state.lib.settings().last_seen_version.as_deref() != Some(current)
            {
                app::changelog_clicked(ui, state);
            } else if state.lib.settings().last_seen_version.is_none() {
                state.lib.settings_mut().last_seen_version = Some(current.to_string());
                let _ = state.lib.save();
            }
        }
    });

    // Offscreen snapshot: render one frame into memory and exit,
    // without ever opening a window or running the event loop.
    #[cfg(debug_assertions)]
    if let Some(window) = &offscreen_window {
        let path = std::env::var("VAULTPLAY_SNAPSHOT").unwrap_or_default();
        let page = std::env::var("VAULTPLAY_SNAPSHOT_PAGE").unwrap_or_default();
        let (mut width, mut height) = (1280u32, 800u32);
        if let Ok(size) = std::env::var("VAULTPLAY_SNAPSHOT_SIZE") {
            if let Some((w, h)) = size.split_once('x') {
                if let (Ok(w), Ok(h)) = (w.parse::<u32>(), h.parse::<u32>()) {
                    width = w;
                    height = h;
                }
            }
        }
        window.set_size(slint::PhysicalSize::new(width, height));
        app::with_app(move |ui, state| {
            // Doctor synchronously: no event loop to deliver the
            // async result, and Settings must show real checks.
            let checks = vaultplay_exec::doctor(&state.base, &vaultplay_exec::HostEnv::from_env());
            state.doctor = checks;
            state.doctor_loading = false;
            apply_snapshot_page(ui, state, &page);
            app::refresh_all(ui, state);
            app::refresh_doctor_summary(ui, state);
        });
        let _ = ui.show();
        slint::platform::update_timers_and_animations();
        let mut buffer = vec![
            slint::platform::software_renderer::PremultipliedRgbaColor::default();
            (width * height) as usize
        ];
        window.draw_if_needed(|renderer| {
            renderer.render(&mut buffer, width as usize);
        });
        let mut ppm = format!("P6\n{width} {height}\n255\n").into_bytes();
        for px in &buffer {
            ppm.extend_from_slice(&[px.red, px.green, px.blue]);
        }
        return match std::fs::write(&path, ppm) {
            Ok(()) => std::process::ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("vaultplay: could not write snapshot: {e}");
                std::process::ExitCode::FAILURE
            }
        };
    }

    // Debug builds only: VAULTPLAY_SNAPSHOT=<path.ppm> renders one frame
    // to a file for visual QA (fixture + real-library screenshots). The
    // hook does not exist in release builds.
    #[cfg(debug_assertions)]
    if let Ok(path) = std::env::var("VAULTPLAY_SNAPSHOT") {
        let page = std::env::var("VAULTPLAY_SNAPSHOT_PAGE").unwrap_or_default();
        if let Ok(size) = std::env::var("VAULTPLAY_SNAPSHOT_SIZE") {
            if let Some((w, h)) = size.split_once('x') {
                if let (Ok(w), Ok(h)) = (w.parse::<f32>(), h.parse::<f32>()) {
                    ui.window().set_size(slint::LogicalSize::new(w, h));
                }
            }
        }
        let weak = ui.as_weak();
        let snap_timer = slint::Timer::default();
        snap_timer.start(
            slint::TimerMode::SingleShot,
            Duration::from_millis(900),
            move || {
                let page = page.clone();
                app::with_app(move |ui, state| apply_snapshot_page(ui, state, &page));
                if let Some(ui) = weak.upgrade() {
                    // Give the page switch one frame before capturing.
                    let weak2 = ui.as_weak();
                    let path2 = path.clone();
                    slint::Timer::single_shot(Duration::from_millis(400), move || {
                        if let Some(ui) = weak2.upgrade() {
                            match ui.window().take_snapshot() {
                                Ok(buffer) => {
                                    let (w, h) = (buffer.width(), buffer.height());
                                    let mut ppm = format!("P6\n{w} {h}\n255\n").into_bytes();
                                    for px in buffer.as_slice() {
                                        ppm.extend_from_slice(&[px.r, px.g, px.b]);
                                    }
                                    let _ = std::fs::write(&path2, ppm);
                                }
                                Err(e) => eprintln!("snapshot failed: {e}"),
                            }
                        }
                        let _ = slint::quit_event_loop();
                    });
                }
            },
        );
        // Keep the timer alive until it fires.
        std::mem::forget(snap_timer);
    }

    match ui.run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("vaultplay: {e}");
            std::process::ExitCode::FAILURE
        }
    }
}

fn wire_callbacks(ui: &AppWindow) {
    ui.on_nav(|page| app::with_app(move |ui, st| app::nav(ui, st, page)));
    ui.on_add_clicked(|| app::with_app(app::add_clicked));
    ui.on_about_clicked(|| app::with_app(app::about_clicked));
    ui.on_search_edited(|text| {
        let text = text.to_string();
        app::with_app(move |ui, st| app::search_edited(ui, st, &text));
    });
    ui.on_clear_search(|| app::with_app(app::clear_search));
    ui.on_profile_clicked(|id| {
        let id = id.to_string();
        app::with_app(move |ui, st| app::profile_clicked(ui, st, &id));
    });
    ui.on_profile_menu(|id| {
        let id = id.to_string();
        app::with_app(move |ui, st| app::profile_menu(ui, st, &id));
    });
    ui.on_profile_arrow(|id, dir| {
        let id = id.to_string();
        app::with_app(move |ui, st| app::profile_arrow(ui, st, &id, dir));
    });
    ui.on_category_changed(|index| {
        app::with_app(move |ui, st| app::category_changed(ui, st, index));
    });
    ui.on_category_arrow(|index, dir| {
        app::with_app(move |ui, st| app::category_arrow(ui, st, index, dir));
    });
    ui.on_dialog_tab(|shift| app::with_app(move |ui, st| app::dialog_tab(ui, st, shift)));
    ui.on_dialog_focus_slot(|slot| {
        app::with_app(move |ui, st| app::dialog_focus_slot(ui, st, slot));
    });
    ui.on_log_toggled(|expanded| {
        app::with_app(move |ui, st| app::log_toggled(ui, st, expanded));
    });
    ui.on_sort_changed(|index| {
        app::with_app(move |ui, st| {
            st.view.sort_index = index.max(0) as usize;
            app::refresh_library(ui, st);
        });
    });
    ui.on_view_changed(|list| {
        app::with_app(move |ui, st| {
            st.view.view_list = list;
            app::refresh_library(ui, st);
        });
    });
    ui.on_card_clicked(|id| {
        let id = id.to_string();
        app::with_app(move |ui, st| app::open_detail(ui, st, &id));
    });
    ui.on_my_game_clicked(|id| {
        let id = id.to_string();
        app::with_app(move |ui, st| app::open_detail(ui, st, &id));
    });
    ui.on_grid_move(|dx, dy| app::with_app(move |ui, st| app::grid_move(ui, st, dx, dy)));
    ui.on_grid_activate(|| app::with_app(app::grid_activate));
    ui.on_library_resized(|width| {
        app::with_app(move |ui, st| app::library_resized(ui, st, width));
    });
    ui.on_back(|| app::with_app(|ui, st| app::nav(ui, st, 0)));
    ui.on_primary_action(|| app::with_app(app::primary_action));
    ui.on_stop_run(|| app::with_app(runner::stop_run));
    ui.on_detect(|| app::with_app(app::detect_clicked));
    ui.on_change_cover(|| app::with_app(app::change_cover));
    ui.on_browse_exe(|| app::with_app(app::browse_exe));
    ui.on_clear_installed(|| app::with_app(app::clear_installed));
    ui.on_remove_game(|| app::with_app(app::remove_game_clicked));
    ui.on_export_backup(|| app::with_app(app::export_backup_clicked));
    ui.on_import_backup(|| app::with_app(app::import_backup_clicked));
    ui.on_export_game_backup(|| app::with_app(app::export_game_backup_clicked));
    ui.on_reinstall_game(|| app::with_app(app::reinstall_game_clicked));
    ui.on_sb_profile_changed(|index| {
        app::with_app(move |ui, st| app::sb_profile_changed(ui, st, index));
    });
    ui.on_sb_category_changed(|index| {
        app::with_app(move |ui, st| app::sb_category_changed(ui, st, index));
    });
    ui.on_sb_net_toggled(|on| app::with_app(move |ui, st| app::sb_net_toggled(ui, st, on)));
    ui.on_sb_open_to_world(|| app::with_app(app::sb_open_to_world));
    ui.on_sb_close_room(|| app::with_app(app::sb_close_room));
    ui.on_sb_copy_invite(|| app::with_app(app::sb_copy_invite));
    ui.on_sb_room_grant(|| app::with_app(app::sb_room_grant));
    ui.on_mp_game_changed(|index| {
        app::with_app(move |ui, st| app::mp_game_changed(ui, st, index));
    });
    ui.on_mp_refresh_devices(|| app::with_app(app::mp_refresh_devices));
    ui.on_mp_instances_delta(|delta| {
        app::with_app(move |ui, st| app::mp_instances_delta(ui, st, delta));
    });
    ui.on_mp_layout_selected(|cols, rows| {
        app::with_app(move |ui, st| app::mp_layout_selected(ui, st, cols, rows));
    });
    ui.on_mp_device_clicked(|id| {
        let id = id.to_string();
        app::with_app(move |ui, st| app::mp_device_clicked(ui, st, &id));
    });
    ui.on_mp_device_unassign(|id| {
        let id = id.to_string();
        app::with_app(move |ui, st| app::mp_device_unassign(ui, st, &id));
    });
    ui.on_mp_slot_clicked(|index| {
        app::with_app(move |ui, st| app::mp_slot_clicked(ui, st, index));
    });
    ui.on_mp_slot_clear(|index| {
        app::with_app(move |ui, st| app::mp_slot_clear(ui, st, index));
    });
    ui.on_mp_input_dropped(|index, payload| {
        let payload = payload.to_string();
        app::with_app(move |ui, st| app::mp_input_dropped(ui, st, index, &payload));
    });
    ui.on_mp_instance_dropped(|index, payload| {
        let payload = payload.to_string();
        app::with_app(move |ui, st| app::mp_input_dropped(ui, st, index, &payload));
    });
    ui.on_mp_open_game(|| app::with_app(app::mp_open_game));
    ui.on_mp_configure(|| app::with_app(app::mp_configure));
    ui.on_mp_popup_close(|| app::with_app(app::mp_popup_close));
    ui.on_mp_slot_remote(|index| {
        app::with_app(move |ui, st| app::mp_slot_remote(ui, st, index));
    });
    ui.on_gs_join(|invite, mode| {
        let invite = invite.to_string();
        app::with_app(move |ui, st| app::gs_join(ui, st, &invite, mode));
    });
    ui.on_mp_string_to_transfer(|value| value.into());
    ui.on_mp_can_drop(|data| {
        data.plain_text()
            .map(|text| {
                text.starts_with("vaultplay-input:") || text.starts_with("vaultplay-instance:")
            })
            .unwrap_or(false)
    });
    ui.on_mp_transfer_to_string(|data| data.plain_text().unwrap_or_default());
    ui.on_sb_compat_changed(|renderer, window, gpu| {
        app::with_app(move |ui, st| app::sb_compat_changed(ui, st, renderer, window, gpu));
    });
    ui.on_sb_compat_text_commit(|resolution, frame_rate| {
        let (resolution, frame_rate) = (resolution.to_string(), frame_rate.to_string());
        app::with_app(move |ui, st| {
            app::sb_compat_text_commit(ui, st, &resolution, &frame_rate);
        });
    });
    ui.on_sb_proton_changed(|index| {
        app::with_app(move |ui, st| app::sb_proton_changed(ui, st, index));
    });
    ui.on_sb_legacy_preset(|| app::with_app(app::sb_legacy_preset));
    ui.on_sb_steam_bridge_toggled(|on| {
        app::with_app(move |ui, st| app::sb_steam_bridge_toggled(ui, st, on));
    });
    ui.on_sb_write_toggled(|on| {
        app::with_app(move |ui, st| app::sb_write_toggled(ui, st, on));
    });
    ui.on_sb_limits_edited(|cpu, mem| {
        let (cpu, mem) = (cpu.to_string(), mem.to_string());
        app::with_app(move |ui, st| app::sb_limits_edited(ui, st, &cpu, &mem));
    });
    ui.on_sb_limits_commit(|cpu, mem| {
        let (cpu, mem) = (cpu.to_string(), mem.to_string());
        app::with_app(move |ui, st| app::sb_limits_commit(ui, st, &cpu, &mem));
    });
    ui.on_sb_cpu_max(|| app::with_app(app::sb_cpu_max));
    ui.on_sb_mem_max(|| app::with_app(app::sb_mem_max));
    ui.on_sb_args_edited(|launch, install| {
        let (launch, install) = (launch.to_string(), install.to_string());
        app::with_app(move |ui, st| app::sb_args_edited(ui, st, &launch, &install));
    });
    ui.on_sb_args_commit(|launch, install| {
        let (launch, install) = (launch.to_string(), install.to_string());
        app::with_app(move |ui, st| {
            app::sb_args_commit(ui, st, &launch, &install);
        });
    });
    ui.on_set_net_toggled(|on| {
        app::with_app(move |ui, st| app::set_net_toggled(ui, st, on));
    });
    ui.on_steam_toggled(|on| app::with_app(move |ui, st| app::steam_toggled(ui, st, on)));
    ui.on_set_limits_edited(|cpu, mem| {
        let (cpu, mem) = (cpu.to_string(), mem.to_string());
        app::with_app(move |ui, st| app::set_limits_edited(ui, st, &cpu, &mem));
    });
    ui.on_set_limits_commit(|cpu, mem| {
        let (cpu, mem) = (cpu.to_string(), mem.to_string());
        app::with_app(move |ui, st| app::set_limits_commit(ui, st, &cpu, &mem));
    });
    ui.on_set_cpu_max(|| app::with_app(app::set_cpu_max));
    ui.on_set_mem_max(|| app::with_app(app::set_mem_max));
    ui.on_doctor_refresh(|| app::with_app(app::doctor_refresh));
    ui.on_doctor_clicked(|| {
        app::with_app(|ui, st| {
            app::nav(ui, st, 2);
            app::doctor_refresh(ui, st);
        });
    });
    ui.on_changelog_clicked(|| app::with_app(app::changelog_clicked));
    ui.on_update_toggled(|on| app::with_app(move |ui, st| app::update_toggled(ui, st, on)));
    ui.on_update_check(|| app::with_app(|ui, st| app::update_check(ui, st, true)));
    ui.on_open_release(|| app::with_app(app::open_release));
    ui.on_proton_setup_clicked(|| app::with_app(app::proton_setup_clicked));
    ui.on_proton_install(|| app::with_app(app::proton_install_clicked));
    ui.on_proton_choose(|| app::with_app(app::proton_choose_clicked));
    ui.on_proton_clear(|| app::with_app(app::proton_clear_clicked));
    ui.on_import_folder(|| app::with_app(app::import_folder_clicked));
    ui.on_import_steam(|| app::with_app(app::import_steam_clicked));
    ui.on_import_item_toggled(|index| {
        app::with_app(move |ui, st| app::import_item_toggled(ui, st, index));
    });
    ui.on_open_url(|url| {
        let url = url.to_string();
        app::with_app(move |ui, st| app::open_url(ui, st, &url));
    });
    ui.on_dialog_confirm(|| app::with_app(app::dialog_confirm));
    ui.on_dialog_cancel(|| app::with_app(app::dialog_cancel));
    ui.on_dialog_enter(|| app::with_app(app::dialog_enter));
    ui.on_dialog_menu_action(|action| {
        app::with_app(move |ui, st| app::dialog_menu_action(ui, st, action));
    });
    ui.on_dialog_delete_profile(|| {
        app::with_app(app::dialog_delete_profile);
    });
    ui.on_dialog_browse(|| app::with_app(app::browse_exe));
    ui.on_candidate_clicked(|index| {
        app::with_app(move |ui, st| app::candidate_clicked(ui, st, index));
    });
    ui.on_dismiss_banner(|| {
        app::with_app(app::dismiss_banner);
    });
    ui.on_dll_download_cancel(|| {
        app::with_app(app::dll_download_cancel_clicked);
    });
    // Only accept the drop when at least one .exe is in it; accepting
    // everything and rejecting afterwards is a broken promise.
    ui.on_can_drop_files(|data| match data.file_paths() {
        Ok(paths) => {
            let paths: Vec<std::path::PathBuf> = paths.map(|p| p.to_path_buf()).collect();
            util::any_exe(&paths)
        }
        Err(_) => false,
    });
    ui.on_files_dropped(|data| {
        let paths: Vec<std::path::PathBuf> = match data.file_paths() {
            Ok(paths) => paths.map(|p| p.to_path_buf()).collect(),
            Err(_) => Vec::new(),
        };
        if !paths.is_empty() {
            app::with_app(move |ui, st| app::queue_add(ui, st, paths));
        }
    });
}
