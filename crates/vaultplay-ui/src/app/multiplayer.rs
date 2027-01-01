//! Split from the former single-file app module; see `app.rs`.

use super::{
    append_game_log, cover_image, open_detail, open_dialog, persist, refresh_detail, show_error,
    show_info, with_app, AppState, AppWindow, CardItem, DialogKind, DialogState, Entry,
    InputDeviceItem, InstanceSlotItem, InstanceSlotRow, Instant, LayoutPresetItem, ModelRc,
    PeerItem, VecModel,
};

pub(crate) fn multiplayer_target_id(state: &AppState) -> Option<String> {
    if state.view.page == 3 {
        state
            .mp
            .entry_id
            .clone()
            .or_else(|| state.view.detail_id.clone())
    } else {
        state.view.detail_id.clone()
    }
}

pub(crate) fn refresh_multiplayer_target(ui: &AppWindow, state: &mut AppState) {
    if state.view.page == 3 {
        refresh_multiplayer(ui, state, false);
    } else if state.view.page == 1 {
        refresh_detail(ui, state, false);
    }
}

pub fn sb_net_toggled(ui: &AppWindow, state: &mut AppState, on: bool) {
    let Some(entry_id) = multiplayer_target_id(state) else {
        return;
    };
    if on {
        let name = state
            .lib
            .get(&entry_id)
            .map(|e| e.name.clone())
            .unwrap_or_default();
        open_dialog(
            ui,
            state,
            DialogState {
                kind: DialogKind::NetworkOn,
                title: "Turn network on?".to_string(),
                body: format!(
                    "{name} will share the host network namespace: not just the internet, but also localhost services and your LAN. Everything else stays isolated.{}",
                    if state.running.is_some() {
                        " This applies from the next run; the current run keeps its settings."
                    } else {
                        ""
                    }
                ),
                confirm_label: "Turn network on".to_string(),
                target_id: Some(entry_id),
                ..DialogState::default()
            },
        );
        // The switch itself stays off until confirmed.
        refresh_multiplayer_target(ui, state);
    } else {
        if let Some(entry) = state.lib.get_mut(&entry_id) {
            entry.set_network_mode("off");
        }
        persist(ui, state);
        if state.running.is_some() {
            show_info(ui, state, "Network off applies from the next run.");
        }
        refresh_multiplayer_target(ui, state);
    }
}

pub fn sb_open_to_world(ui: &AppWindow, state: &mut AppState) {
    let Some(entry_id) = multiplayer_target_id(state) else {
        return;
    };
    if state.room.session.is_some() || state.room.busy {
        show_info(
            ui,
            state,
            "A room is already open; close it before opening another.",
        );
        return;
    }
    let name = state
        .lib
        .get(&entry_id)
        .map(|e| e.name.clone())
        .unwrap_or_default();
    let mut entropy = [0u8; 16];
    match std::fs::File::open("/dev/urandom")
        .and_then(|mut f| std::io::Read::read_exact(&mut f, &mut entropy))
    {
        Ok(()) => {}
        Err(e) => {
            show_error(ui, state, &format!("could not mint a room invite: {e}"));
            return;
        }
    }
    let invite = vaultplay_core::RoomInvite::mint(&name, &entropy);
    if let Some(entry) = state.lib.get_mut(&entry_id) {
        entry.set_network_mode("room");
    }
    persist(ui, state);
    start_room_session(
        ui,
        state,
        entry_id,
        invite,
        vaultplay_exec::room::RoomRole::Host,
    );
}

/// Start (or restart) the EasyTier room sidecars on a worker
/// thread: first use downloads the pinned EasyTier release, so
/// this must never block the UI.
pub(crate) fn start_room_session(
    ui: &AppWindow,
    state: &mut AppState,
    entry_id: String,
    invite: vaultplay_core::RoomInvite,
    role: vaultplay_exec::room::RoomRole,
) {
    state.room.generation = state.room.generation.wrapping_add(1);
    let generation = state.room.generation;
    let cancel = vaultplay_exec::room::RoomCancelToken::new();
    state.room.cancel = Some(cancel.clone());
    state.room.busy = true;
    state.room.entry_id = Some(entry_id.clone());
    state.room.invite = Some(invite.clone());
    state.room.role = Some(role);
    state.mp.room_invite = invite.code();
    state.room.status = "Starting room (provisioning EasyTier if needed)…".to_string();
    state.room.last_state.clear();
    state.room.log_seq = None;
    state.room.invite_copied_at = None;
    sync_room_ui(ui, state);
    let base = state.base.clone();
    std::thread::spawn(move || {
        let mut config = vaultplay_exec::room::RoomConfig::new(base, invite, role);
        config.cancel = cancel;
        let mut progress = |_message: &str| {};
        let result =
            vaultplay_exec::room::start_room(config, &mut progress).map_err(|e| e.to_string());
        let _ = slint::invoke_from_event_loop(move || {
            with_app(move |ui, state| {
                if generation != state.room.generation {
                    // Closed (or superseded) during startup: stop
                    // anything that still spawned, touch nothing.
                    if let Ok(session) = result {
                        session.stop();
                    }
                    return;
                }
                state.room.busy = false;
                state.room.cancel = None;
                match result {
                    Ok(session) => {
                        let snapshot = session.snapshot();
                        state.room.session = Some(session);
                        show_info(
                            ui,
                            state,
                            &format!(
                                "Room open as {} at {}. Invite: {}",
                                snapshot.role.label(),
                                snapshot.own_ipv4,
                                snapshot.invite_code
                            ),
                        );
                    }
                    Err(error) => {
                        state.room.status = format!("Room failed to start: {error}");
                        show_error(ui, state, &format!("Could not open room: {error}"));
                    }
                }
                sync_room_ui(ui, state);
                refresh_multiplayer_target(ui, state);
            });
        });
    });
}

/// Copy the active room invite to the system clipboard. The
/// Clipboard object stays in AppState: on X11/Wayland the copying
/// app owns the selection and must keep serving paste requests.
pub fn sb_copy_invite(ui: &AppWindow, state: &mut AppState) {
    let invite = state
        .room
        .invite
        .as_ref()
        .map(|invite| invite.code())
        .unwrap_or_else(|| state.mp.room_invite.trim().to_string());
    if invite.is_empty() {
        show_error(ui, state, "No room invite to copy yet.");
        return;
    }
    if state.room.clipboard.is_none() {
        match arboard::Clipboard::new() {
            Ok(clipboard) => state.room.clipboard = Some(clipboard),
            Err(e) => {
                show_error(ui, state, &format!("Could not open the clipboard: {e}"));
                return;
            }
        }
    }
    let result = state
        .room
        .clipboard
        .as_mut()
        .expect("clipboard initialized above")
        .set_text(invite);
    match result {
        Ok(()) => {
            state.room.invite_copied_at = Some(Instant::now());
            sync_room_ui(ui, state);
            show_info(ui, state, "Invite copied to clipboard.");
        }
        Err(e) => {
            state.room.clipboard = None;
            state.room.invite_copied_at = None;
            sync_room_ui(ui, state);
            show_error(ui, state, &format!("Could not copy the invite: {e}"));
        }
    }
}

/// Debug screenshot fixture: show Game Servers with a room online
/// without starting sidecars or minting a real invite.
#[cfg(debug_assertions)]
pub fn snapshot_room_online(ui: &AppWindow, state: &mut AppState) {
    state.mp.room_invite =
        "vaultplay://room/vaultplay-example/0123456789abcdef?host=10.144.144.1&ports=9999"
            .to_string();
    state.room.busy = true;
    state.room.status =
        "Room connected as host at 10.144.144.1 (TUN). Host: 10.144.144.1.".to_string();
    set_gs_peers(
        state,
        vec![
            (
                "friend-pc".to_string(),
                "10.144.144.2 \u{b7} 18 ms".to_string(),
            ),
            (
                "laptop".to_string(),
                "10.144.144.3 \u{b7} 24 ms".to_string(),
            ),
        ],
    );
    sync_room_ui(ui, state);
}

pub fn sb_close_room(ui: &AppWindow, state: &mut AppState) {
    // Invalidate any async startup/grant callback and cancel the
    // startup in flight, so closing during startup cannot
    // resurrect sidecars when the worker finishes.
    state.room.generation = state.room.generation.wrapping_add(1);
    if let Some(cancel) = state.room.cancel.take() {
        cancel.cancel();
    }
    state.room.busy = false;
    if let Some(session) = state.room.session.take() {
        session.stop();
    }
    if let Some(entry_id) = state.room.entry_id.take() {
        if let Some(entry) = state.lib.get_mut(&entry_id) {
            if entry.network_mode == "room" {
                entry.set_network_mode("lan");
            }
        }
        persist(ui, state);
    }
    state.room.invite = None;
    state.room.role = None;
    state.mp.room_invite.clear();
    state.room.invite_copied_at = None;
    set_gs_peers(state, Vec::new());
    state.room.status = "Room closed. The invite code no longer works.".to_string();
    state.room.last_state.clear();
    sync_room_ui(ui, state);
    refresh_multiplayer_target(ui, state);
    show_info(ui, state, "Room closed.");
}

/// One-time polkit grant (CAP_NET_ADMIN + CAP_NET_RAW, prompt
/// shows the exact paths). Rooms require the grant to start at
/// all; after a successful grant an open room restarts itself
/// with the same invite so the reflector picks up CAP_NET_RAW
/// and the code players already have keeps working.
pub fn sb_room_grant(ui: &AppWindow, state: &mut AppState) {
    if state.room.busy {
        return;
    }
    state.room.generation = state.room.generation.wrapping_add(1);
    let generation = state.room.generation;
    state.room.busy = true;
    state.room.status = "Waiting for the system permission prompt…".to_string();
    sync_room_ui(ui, state);
    let base = state.base.clone();
    std::thread::spawn(move || {
        let mut progress = |_message: &str| {};
        let result = vaultplay_exec::room::ensure_easytier(&base, &mut progress)
            .and_then(|_| vaultplay_exec::room::grant_room_capabilities(&base))
            .map_err(|e| e.to_string());
        let _ = slint::invoke_from_event_loop(move || {
            with_app(move |ui, state| {
                if generation != state.room.generation {
                    // Room closed while the prompt was up: do not
                    // restart it.
                    return;
                }
                state.room.busy = false;
                match result {
                    Ok(()) => {
                        show_info(
                            ui,
                            state,
                            "Room permission granted (TUN + broadcast capture).",
                        );
                        let restart = match (
                            state.room.session.take(),
                            state.room.entry_id.clone(),
                            state.room.invite.clone(),
                            state.room.role,
                        ) {
                            (Some(session), Some(entry_id), Some(invite), Some(role)) => {
                                session.stop();
                                Some((entry_id, invite, role))
                            }
                            (session, _, _, _) => {
                                state.room.session = session;
                                None
                            }
                        };
                        if let Some((entry_id, invite, role)) = restart {
                            start_room_session(ui, state, entry_id, invite, role);
                            return;
                        }
                    }
                    Err(error) => {
                        state.room.status = format!("Permission not granted: {error}");
                        show_error(ui, state, &format!("Permission not granted: {error}"));
                    }
                }
                sync_room_ui(ui, state);
            });
        });
    });
}

pub(crate) fn sync_room_ui(ui: &AppWindow, state: &AppState) {
    ui.set_mp_room_invite(state.mp.room_invite.clone().into());
    ui.set_sb_room_invite(state.mp.room_invite.clone().into());
    ui.set_mp_room_status(state.room.status.clone().into());
    ui.set_mp_room_active(state.room.session.is_some() || state.room.busy);
    ui.set_mp_invite_copied(state.room.invite_copied_at.is_some());
}

/// Rebuild the Peers Connection Viewer model only when the peer
/// set changed, so the 500ms tick does not churn focus/layout.
pub(crate) fn set_gs_peers(state: &mut AppState, peers: Vec<(String, String)>) {
    let sig = format!("{peers:?}");
    if sig == state.room.peers_sig {
        return;
    }
    state.room.peers_sig = sig;
    state.models.peers.set_vec(
        peers
            .into_iter()
            .map(|(name, detail)| PeerItem {
                name: name.into(),
                detail: detail.into(),
            })
            .collect::<Vec<_>>(),
    );
}

/// Called from the 500ms UI timer: reflect sidecar state, peers
/// and log lines into the Game Servers page and the game log.
pub fn room_tick(ui: &AppWindow, state: &mut AppState) {
    let Some(session) = state.room.session.clone() else {
        return;
    };
    let snapshot = session.snapshot();
    // Sequence-based: lines keep arriving after the 300-line tail
    // cap, where an index into the tail would go stale.
    let new_lines =
        vaultplay_exec::room::room_log_new_lines(&snapshot.log_tail, state.room.log_seq);
    if !new_lines.is_empty() {
        if let Some(entry_id) = state.room.entry_id.clone() {
            append_game_log(ui, state, &entry_id, &new_lines);
        }
    }
    if let Some((seq, _)) = snapshot.log_tail.last() {
        state.room.log_seq = Some(*seq);
    }
    let peer_rows: Vec<(String, String)> = snapshot
        .peers
        .iter()
        .filter(|peer| {
            !peer.is_local() && peer.ipv4.map(vaultplay_core::is_room_ip).unwrap_or(false)
        })
        .map(|peer| {
            (
                peer.hostname.clone(),
                format!(
                    "{} \u{b7} {} ms",
                    peer.ipv4.map(|ip| ip.to_string()).unwrap_or_default(),
                    peer.lat_ms
                ),
            )
        })
        .collect();
    set_gs_peers(state, peer_rows.clone());
    let peers: Vec<String> = peer_rows
        .iter()
        .map(|(name, detail)| format!("{name} {detail}"))
        .collect();
    let mut status = format!(
        "Room {} as {} at {} ({}). Host: {}. Peers: {}.",
        snapshot.state.label(),
        snapshot.role.label(),
        snapshot.own_ipv4,
        snapshot.transport.label(),
        snapshot.host_ipv4,
        if peers.is_empty() {
            "none yet".to_string()
        } else {
            peers.join(", ")
        }
    );
    if !snapshot.reflector_stats.is_empty() {
        status.push_str(&format!(" Reflector: {}.", snapshot.reflector_stats));
    }
    if status != state.room.status {
        state.room.status = status;
        sync_room_ui(ui, state);
    }
    let state_label = snapshot.state.label();
    if state_label != state.room.last_state {
        if state_label == "connected" {
            show_info(ui, state, "Room connected: a peer joined the room LAN.");
        } else if state_label.starts_with("failed") {
            show_error(ui, state, &format!("Room {state_label}"));
        }
        state.room.last_state = state_label;
    }
}

// ---------------------------------------------------------------------
// Multiplayer page: detected input devices, per-instance assignment
// and screen layout. No device path is ever typed by the user.
// ---------------------------------------------------------------------

pub(crate) fn mp_entries(state: &AppState) -> Vec<Entry> {
    let mut entries = state.lib.entries().to_vec();
    entries.sort_by(|a, b| {
        a.name
            .to_ascii_lowercase()
            .cmp(&b.name.to_ascii_lowercase())
            .then_with(|| a.id.cmp(&b.id))
    });
    entries
}

pub(crate) fn mp_normalized(entry: &Entry) -> Entry {
    let mut entry = entry.clone();
    vaultplay_core::normalize_multiplayer(
        &mut entry.instances,
        &mut entry.instance_inputs,
        &mut entry.instance_layout,
        &mut entry.input_device,
    );
    vaultplay_core::normalize_remote_instances(
        &mut entry.instance_inputs,
        &mut entry.instance_remote,
        entry.instances,
    );
    entry
}

pub fn refresh_multiplayer(ui: &AppWindow, state: &mut AppState, detect: bool) {
    // Device probing reads /proc and stats nodes; cache briefly so
    // page refreshes do not redo it, while an explicit refresh
    // after plugging a controller still sees it within seconds.
    let stale = state
        .mp
        .devices_detected_at
        .map(|at| at.elapsed() >= std::time::Duration::from_secs(5))
        .unwrap_or(true);
    if (detect && stale) || state.mp.devices.is_empty() && stale {
        state.mp.devices = vaultplay_core::detect_input_devices();
        state.mp.devices_detected_at = Some(Instant::now());
    }
    let entries = mp_entries(state);
    let names: Vec<slint::SharedString> = entries.iter().map(|e| e.name.clone().into()).collect();
    state.models.game_names.set_vec(names);
    if state
        .mp
        .entry_id
        .as_ref()
        .map(|id| !entries.iter().any(|e| &e.id == id))
        .unwrap_or(true)
    {
        state.mp.entry_id = state
            .view
            .detail_id
            .clone()
            .filter(|id| entries.iter().any(|e| &e.id == id))
            .or_else(|| {
                state
                    .view
                    .selected_id
                    .clone()
                    .filter(|id| entries.iter().any(|e| &e.id == id))
            })
            .or_else(|| entries.first().map(|e| e.id.clone()));
    }
    let Some(entry_id) = state.mp.entry_id.clone() else {
        ui.set_mp_has_game(false);
        ui.set_mp_game_index(0);
        ui.set_mp_devices(ModelRc::from(state.models.devices.clone()));
        state.models.devices.set_vec(Vec::new());
        state.models.slot_rows.set_vec(Vec::new());
        state.models.layouts.set_vec(Vec::new());
        state.models.games.set_vec(Vec::new());
        ui.set_mp_device_count(state.mp.devices.len() as i32);
        return;
    };
    let index = entries.iter().position(|e| e.id == entry_id).unwrap_or(0);
    ui.set_mp_game_index(index as i32);
    // Available Games: the host selector. Selecting a row hosts
    // that game; status/cover mirror the library cards.
    let running_id = state.running.as_ref().map(|r| r.entry_id.clone());
    let mut gs_games: Vec<CardItem> = Vec::with_capacity(entries.len());
    for entry in &entries {
        let (cover, has_cover) = cover_image(state, entry);
        gs_games.push(CardItem {
            id: entry.id.clone().into(),
            name: entry.name.clone().into(),
            status: state.lib.status(entry).into(),
            meta: String::new().into(),
            playtime: String::new().into(),
            cover,
            has_cover,
            running: running_id.as_deref() == Some(entry.id.as_str()),
            selected: entry.id == entry_id,
        });
    }
    state.models.games.set_vec(gs_games);
    let Some(raw_entry) = entries.get(index).cloned() else {
        ui.set_mp_has_game(false);
        return;
    };
    let entry = mp_normalized(&raw_entry);
    state.mp.selected_instance = state
        .mp
        .selected_instance
        .min(entry.instances.saturating_sub(1) as usize);
    ui.set_mp_has_game(true);
    ui.set_mp_game_name(entry.name.clone().into());
    ui.set_mp_game_status(state.lib.status(&raw_entry).into());
    ui.set_mp_instances(entry.instances as i32);
    let (cols, rows) =
        vaultplay_core::effective_instance_layout(&entry.instance_layout, entry.instances);
    ui.set_mp_layout_cols(cols as i32);
    ui.set_mp_layout_rows(rows as i32);
    ui.set_mp_layout_label(format!("{cols} x {rows}").into());
    ui.set_mp_net(vaultplay_core::effective_network_mode(&entry) != "off");
    ui.set_mp_network_mode(vaultplay_core::effective_network_mode(&entry).into());
    ui.set_mp_room_invite(state.mp.room_invite.clone().into());
    ui.set_mp_invite_copied(state.room.invite_copied_at.is_some());
    ui.set_mp_device_count(state.mp.devices.len() as i32);

    // Layout presets: Auto plus every grid that holds the instances.
    let mut layouts = vec![LayoutPresetItem {
        label: "Auto".into(),
        cols: 0,
        rows: 0,
        selected: entry.instance_layout == "auto" || entry.instance_layout.is_empty(),
    }];
    for (preset_cols, preset_rows) in vaultplay_core::instance_layout_presets(entry.instances) {
        layouts.push(LayoutPresetItem {
            label: format!("{preset_cols} x {preset_rows}").into(),
            cols: preset_cols as i32,
            rows: preset_rows as i32,
            selected: entry.instance_layout == format!("{preset_cols}x{preset_rows}"),
        });
    }
    state.models.layouts.set_vec(layouts);

    // Device pool: virtual assignments first, then every detected
    // physical device, then disconnected assignments so they stay
    // visible and removable.
    let assigned_instance = |token: &str| -> i32 {
        entry
            .instance_inputs
            .iter()
            .position(|assigned| assigned.iter().any(|t| t == token))
            .map(|i| i as i32 + 1)
            .unwrap_or(0)
    };
    // Physical devices only. The focused keyboard/mouse seat and
    // the all-controllers pool are defaults, not selectable cards:
    // showing them beside the real keyboard/mouse duplicated them.
    let mut cards: Vec<vaultplay_core::InputDevice> = state.mp.devices.clone();
    for assigned in &entry.instance_inputs {
        for token in assigned {
            if vaultplay_core::is_physical_input_token(token)
                && !cards.iter().any(|card| &card.id == token)
            {
                cards.push(vaultplay_core::input_device_card(token, &state.mp.devices));
            }
        }
    }
    let selected_name = state
        .mp
        .selected_device
        .as_ref()
        .and_then(|token| cards.iter().find(|card| &card.id == token))
        .map(|card| card.name.clone())
        .unwrap_or_default();
    if selected_name.is_empty() {
        state.mp.selected_device = None;
    }
    ui.set_mp_selected_device(selected_name.into());
    state.models.devices.set_vec(
        cards
            .iter()
            .map(|card| InputDeviceItem {
                id: card.id.clone().into(),
                name: card.name.clone().into(),
                kind: card.kind.as_str().into(),
                detail: card.detail.clone().into(),
                assigned_instance: assigned_instance(&card.id),
                selected: state.mp.selected_device.as_deref() == Some(card.id.as_str()),
                connected: card.connected,
            })
            .collect::<Vec<_>>(),
    );

    // Instance slots in the chosen screen layout, with empty cells
    // when the grid is larger than the instance count.
    let mut slot_rows: Vec<InstanceSlotRow> = Vec::new();
    for row in 0..rows {
        let mut slots: Vec<InstanceSlotItem> = Vec::new();
        for col in 0..cols {
            let index = (row * cols + col) as usize;
            if index < entry.instances as usize {
                let remote_person = entry
                    .instance_remote
                    .get(index)
                    .cloned()
                    .unwrap_or_default();
                let devices = if !remote_person.trim().is_empty() {
                    format!(
                        "Remote player: {remote_person}\nInput comes from their session; local devices are disabled for this instance."
                    )
                } else {
                    let physical: Vec<&String> = entry
                        .instance_inputs
                        .get(index)
                        .map(|assigned| {
                            assigned
                                .iter()
                                .filter(|t| vaultplay_core::is_physical_input_token(t))
                                .collect()
                        })
                        .unwrap_or_default();
                    if physical.is_empty() {
                        if entry.instances == 1 {
                            "Focused keyboard + mouse and every controller (split-screen)"
                                .to_string()
                        } else {
                            "No input assigned\nDrop a device here".to_string()
                        }
                    } else {
                        physical
                            .iter()
                            .map(|token| {
                                let card =
                                    vaultplay_core::input_device_card(token, &state.mp.devices);
                                format!("\u{2022} {} ({})", card.name, card.kind.as_str())
                            })
                            .collect::<Vec<_>>()
                            .join("\n")
                    }
                };
                slots.push(InstanceSlotItem {
                    index: index as i32,
                    label: format!("Instance {}", index + 1).into(),
                    profile: if index == 0 {
                        format!("Profile {}", entry.profile).into()
                    } else {
                        format!("Profile {}-{}", entry.profile, index + 1).into()
                    },
                    devices: devices.into(),
                    selected: state.mp.selected_instance == index,
                    empty: false,
                    remote: !entry
                        .instance_remote
                        .get(index)
                        .map(|person| person.trim().is_empty())
                        .unwrap_or(true),
                });
            } else {
                slots.push(InstanceSlotItem {
                    index: -1,
                    label: "Empty".into(),
                    profile: String::new().into(),
                    devices: String::new().into(),
                    selected: false,
                    empty: true,
                    remote: false,
                });
            }
        }
        slot_rows.push(InstanceSlotRow {
            slots: ModelRc::new(VecModel::from(slots)),
        });
    }
    state.models.slot_rows.set_vec(slot_rows);
}

pub(crate) fn mp_mutate(ui: &AppWindow, state: &mut AppState, mutate: impl FnOnce(&mut Entry)) {
    let Some(entry_id) = state.mp.entry_id.clone() else {
        return;
    };
    if let Some(entry) = state.lib.get_mut(&entry_id) {
        mutate(entry);
        vaultplay_core::normalize_multiplayer(
            &mut entry.instances,
            &mut entry.instance_inputs,
            &mut entry.instance_layout,
            &mut entry.input_device,
        );
        vaultplay_core::normalize_remote_instances(
            &mut entry.instance_inputs,
            &mut entry.instance_remote,
            entry.instances,
        );
    }
    persist(ui, state);
    refresh_multiplayer(ui, state, false);
}

pub fn mp_game_changed(ui: &AppWindow, state: &mut AppState, index: i32) {
    let entries = mp_entries(state);
    if let Some(entry) = entries.get(index.max(0) as usize) {
        state.mp.entry_id = Some(entry.id.clone());
        state.mp.selected_instance = 0;
        state.mp.selected_device = None;
        if state.room.session.is_none() && !state.room.busy {
            state.mp.room_invite.clear();
            state.room.invite_copied_at = None;
        }
    }
    refresh_multiplayer(ui, state, true);
}

pub fn mp_refresh_devices(ui: &AppWindow, state: &mut AppState) {
    refresh_multiplayer(ui, state, true);
    show_info(
        ui,
        state,
        &format!(
            "Detected {} input device(s) on this computer.",
            state.mp.devices.len()
        ),
    );
}

pub fn mp_instances_delta(ui: &AppWindow, state: &mut AppState, delta: i32) {
    mp_mutate(ui, state, |entry| {
        let next = (entry.instances as i32 + delta).clamp(1, vaultplay_core::MAX_INSTANCES as i32);
        entry.instances = next as u32;
        if let Some((cols, rows)) = vaultplay_core::parse_instance_layout(&entry.instance_layout) {
            if cols * rows < entry.instances {
                entry.instance_layout = "auto".to_string();
            }
        }
    });
}

pub fn mp_layout_selected(ui: &AppWindow, state: &mut AppState, cols: i32, rows: i32) {
    mp_mutate(ui, state, |entry| {
        entry.instance_layout = if cols <= 0 || rows <= 0 {
            "auto".to_string()
        } else {
            format!("{cols}x{rows}")
        };
    });
}

pub fn mp_device_clicked(ui: &AppWindow, state: &mut AppState, token: &str) {
    if state.mp.selected_device.as_deref() == Some(token) {
        state.mp.selected_device = None;
    } else if vaultplay_core::valid_input_token(token) {
        state.mp.selected_device = Some(token.to_string());
    }
    refresh_multiplayer(ui, state, false);
}

pub fn mp_device_unassign(ui: &AppWindow, state: &mut AppState, token: &str) {
    let token = token.to_string();
    if state.mp.selected_device.as_deref() == Some(token.as_str()) {
        state.mp.selected_device = None;
    }
    mp_mutate(ui, state, |entry| {
        for assigned in &mut entry.instance_inputs {
            assigned.retain(|t| t != &token);
        }
    });
}

pub fn mp_slot_clicked(ui: &AppWindow, state: &mut AppState, index: i32) {
    if index < 0 {
        return;
    }
    state.mp.selected_instance = index as usize;
    if let Some(token) = state.mp.selected_device.take() {
        let instance = index as usize;
        mp_mutate(ui, state, |entry| {
            vaultplay_core::assign_input_guarded(
                &mut entry.instance_inputs,
                &entry.instance_remote.clone(),
                instance,
                &token,
            );
        });
    } else {
        refresh_multiplayer(ui, state, false);
    }
}

pub fn mp_slot_clear(ui: &AppWindow, state: &mut AppState, index: i32) {
    if index < 0 {
        return;
    }
    state.mp.selected_instance = index as usize;
    let instance = index as usize;
    mp_mutate(ui, state, |entry| {
        if let Some(assigned) = entry.instance_inputs.get_mut(instance) {
            assigned.clear();
        }
    });
}

pub fn mp_input_dropped(ui: &AppWindow, state: &mut AppState, index: i32, payload: &str) {
    if index < 0 {
        return;
    }
    let instance = index as usize;
    state.mp.selected_instance = instance;
    state.mp.selected_device = None;
    if let Some(token) = payload.strip_prefix("vaultplay-input:") {
        let token = token.to_string();
        mp_mutate(ui, state, |entry| {
            vaultplay_core::assign_input_guarded(
                &mut entry.instance_inputs,
                &entry.instance_remote.clone(),
                instance,
                &token,
            );
        });
    } else if let Some(source) = payload
        .strip_prefix("vaultplay-instance:")
        .and_then(|value| value.parse::<usize>().ok())
    {
        mp_mutate(ui, state, |entry| {
            let remote = |index: usize| {
                entry
                    .instance_remote
                    .get(index)
                    .map(|person| !person.trim().is_empty())
                    .unwrap_or(false)
            };
            if source < entry.instance_inputs.len()
                && instance < entry.instance_inputs.len()
                && source != instance
                && !remote(source)
                && !remote(instance)
            {
                entry.instance_inputs.swap(source, instance);
            }
        });
    }
}

pub fn mp_open_game(ui: &AppWindow, state: &mut AppState) {
    if let Some(entry_id) = state.mp.entry_id.clone() {
        open_detail(ui, state, &entry_id);
    }
}

/// Multiplayer configuration lives in a popup on the game page;
/// Game Servers is only for finding/joining/hosting sessions.
pub fn mp_configure(ui: &AppWindow, state: &mut AppState) {
    if let Some(entry_id) = state.view.detail_id.clone() {
        state.mp.entry_id = Some(entry_id);
    }
    state.mp.popup_open = true;
    ui.set_mp_popup_open(true);
    refresh_multiplayer(ui, state, true);
}

pub fn mp_popup_close(ui: &AppWindow, state: &mut AppState) {
    state.mp.popup_open = false;
    ui.set_mp_popup_open(false);
}

/// Host cedes an instance to a remote player (or takes it back).
/// Local input assignment for a remote slot is cleared and refused.
pub fn mp_slot_remote(ui: &AppWindow, state: &mut AppState, index: i32) {
    if index < 0 {
        return;
    }
    let instance = index as usize;
    state.mp.selected_instance = instance;
    mp_mutate(ui, state, |entry| {
        if entry.instance_remote.len() < entry.instances as usize {
            entry
                .instance_remote
                .resize(entry.instances as usize, String::new());
        }
        if let Some(person) = entry.instance_remote.get_mut(instance) {
            *person = if person.trim().is_empty() {
                "Remote player".to_string()
            } else {
                String::new()
            };
        }
    });
}

/// Game Servers join: validate the invite and record how this
/// player enters. Mode 0 = own local instance (input configured
/// in the game's Multiplayer popup); mode 1 = instance ceded by
/// the host (no local input mapping, input is sent to the host).
pub fn gs_join(ui: &AppWindow, state: &mut AppState, invite: &str, mode: i32) {
    let parsed = match vaultplay_core::RoomInvite::parse(invite) {
        Ok(parsed) => parsed,
        Err(error) => {
            state.room.join_status = format!("Invalid invite: {error}");
            ui.set_gs_join_status(state.room.join_status.clone().into());
            return;
        }
    };
    if mode == 1 {
        // Instance ceded by the host is the future remote-streaming
        // slice (docs/remote-multiplayer.md); never pretend it runs.
        state.room.join_status = "Invite valid, but playing on an instance ceded by the host is not implemented yet (remote streaming is a future slice). Choose \"My own local instance\" to join the room LAN from this computer.".to_string();
        ui.set_gs_join_status(state.room.join_status.clone().into());
        return;
    }
    let Some(entry_id) = multiplayer_target_id(state) else {
        state.room.join_status = "Add a game first, then join with it.".to_string();
        ui.set_gs_join_status(state.room.join_status.clone().into());
        return;
    };
    if state.room.session.is_some() || state.room.busy {
        state.room.join_status =
            "A room is already open; close it before joining another.".to_string();
        ui.set_gs_join_status(state.room.join_status.clone().into());
        return;
    }
    if let Some(entry) = state.lib.get_mut(&entry_id) {
        entry.set_network_mode("room");
    }
    persist(ui, state);
    state.room.join_status = format!(
        "Joining room {} as guest; host is at {}. Configure instances and input in the game's Multiplayer popup, then Play.",
        parsed.network_name, parsed.host_ipv4
    );
    ui.set_gs_join_status(state.room.join_status.clone().into());
    start_room_session(
        ui,
        state,
        entry_id,
        parsed,
        vaultplay_exec::room::RoomRole::Guest,
    );
}
