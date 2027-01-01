//! Application state and UI refresh/actions. All state lives on the UI
//! thread in an `Rc<RefCell<AppState>>`; background threads only send
//! plain data back through `slint::invoke_from_event_loop`.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::process::Child;
use std::rc::Rc;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use slint::{Image, Model, ModelRc, VecModel};
use vaultplay_core::{Candidate, DllPackage, Entry, ImportCandidate, Library, UpdateInfo};
use vaultplay_exec::DoctorCheck;

use crate::util;
use crate::{
    AppWindow, CandidateItem, CardItem, CardRow, ChangelogBlockItem, DoctorItem, InputDeviceItem,
    InstanceSlotItem, InstanceSlotRow, LayoutPresetItem, PeerItem, ProfileItem, ProfileRow,
    SidebarGameItem,
};

mod actions;
mod banner;
mod dialogs;
mod import;
mod multiplayer;
mod refresh;
mod settings;

pub use actions::{
    apply_installed, browse_exe, category_arrow, change_cover, clear_installed, detect_clicked,
    detect_flow, dialog_delete_profile, dialog_menu_action, export_backup_clicked,
    export_game_backup_clicked, import_backup_clicked, primary_action, profile_arrow,
    profile_clicked, profile_menu, reinstall_game_clicked, remove_game_clicked,
    sb_category_changed, sb_profile_changed,
};
pub(crate) use actions::{confirm_profile_dialog, confirm_remove};
pub use banner::{
    append_game_log, cached_local_cover, category_names, cover_image, dismiss_banner, install,
    invalidate_cover, now_unix, persist, set_dialog_error, show_error, show_execution_error,
    show_info, sync_banner, with_app,
};
pub(crate) use banner::{entry_in_profile, profile_display_name};
pub(crate) use dialogs::confirm_add;
pub use dialogs::{
    add_clicked, category_changed, clear_search, close_dialog, dialog_focus_slot, dialog_tab,
    grid_activate, grid_move, library_resized, log_toggled, nav, open_detail, open_dialog,
    open_dialog_queued, queue_add, search_edited,
};
#[cfg(debug_assertions)]
pub use import::open_import_preview_snapshot;
pub use import::{
    about_clicked, candidate_clicked, dialog_cancel, dialog_confirm, dialog_enter,
    dll_download_cancel_clicked, import_folder_clicked, import_item_toggled, import_steam_clicked,
    open_url, sb_args_commit, sb_args_edited,
};
pub(crate) use multiplayer::refresh_multiplayer_target;
#[cfg(debug_assertions)]
pub use multiplayer::snapshot_room_online;
pub use multiplayer::{
    gs_join, mp_configure, mp_device_clicked, mp_device_unassign, mp_game_changed,
    mp_input_dropped, mp_instances_delta, mp_layout_selected, mp_open_game, mp_popup_close,
    mp_refresh_devices, mp_slot_clear, mp_slot_clicked, mp_slot_remote, refresh_multiplayer,
    room_tick, sb_close_room, sb_copy_invite, sb_net_toggled, sb_open_to_world, sb_room_grant,
};
pub use refresh::{
    cached_gpus, refresh_all, refresh_candidates, refresh_detail, refresh_dialog,
    refresh_doctor_summary, refresh_entry, refresh_library, refresh_settings,
};
pub use settings::{
    changelog_clicked, doctor_refresh, open_release, proton_choose_clicked, proton_clear_clicked,
    proton_install_clicked, proton_setup_clicked, sb_compat_changed, sb_compat_text_commit,
    sb_cpu_max, sb_legacy_preset, sb_limits_commit, sb_limits_edited, sb_mem_max,
    sb_proton_changed, sb_steam_bridge_toggled, sb_write_toggled, set_cpu_max, set_limits_commit,
    set_limits_edited, set_mem_max, set_net_toggled, steam_toggled, update_check, update_toggled,
};
pub(crate) use settings::{proton_found, update_status_text};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DialogKind {
    None,
    Add,
    NewProfile,
    RenameProfile,
    DeleteProfile,
    ManageProfile,
    RemoveGame,
    NetworkOn,
    Chooser,
    Message,
    CloseRunning,
    ProfileMenu,
    About,
    WriteFolder,
    GenericParent,
    Changelog,
    ProtonSetup,
    ImportPreview,
    DllPrompt,
}

impl DialogKind {
    pub fn as_i32(self) -> i32 {
        match self {
            DialogKind::None => 0,
            DialogKind::Add => 1,
            DialogKind::NewProfile => 2,
            DialogKind::RenameProfile => 3,
            DialogKind::DeleteProfile => 4,
            DialogKind::ManageProfile => 5,
            DialogKind::RemoveGame => 6,
            DialogKind::NetworkOn => 7,
            DialogKind::Chooser => 8,
            DialogKind::Message => 9,
            DialogKind::CloseRunning => 10,
            DialogKind::ProfileMenu => 11,
            DialogKind::About => 12,
            DialogKind::WriteFolder => 13,
            DialogKind::GenericParent => 14,
            DialogKind::Changelog => 15,
            DialogKind::ProtonSetup => 16,
            DialogKind::ImportPreview => 17,
            DialogKind::DllPrompt => 18,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RunKind {
    Install,
    Play,
    Redist,
}

pub struct RunState {
    pub entry_id: String,
    pub entry_name: String,
    pub unit: String,
    pub kind: RunKind,
    pub started: Instant,
    pub credited_seconds: u64,
    pub stopping: bool,
    pub child: Arc<Mutex<Option<Child>>>,
    pub finished: Arc<AtomicBool>,
    pub stopped: Arc<AtomicBool>,
    /// Shared profile lock held for the whole run so removal cannot
    /// race a starting/running sandbox.
    pub _profile_lock: Option<vaultplay_exec::ProfileLock>,
}

pub struct DialogState {
    pub kind: DialogKind,
    pub title: String,
    pub body: String,
    pub name: String,
    pub desc: String,
    pub path: Option<PathBuf>,
    pub warning: String,
    pub confirm_label: String,
    pub danger: bool,
    pub confirm_enabled: bool,
    pub profile_index: i32,
    pub category_index: i32,
    pub error: String,
    pub info: String,
    pub info_warn: bool,
    /// Profile id or entry id the dialog acts on, depending on kind.
    pub target_id: Option<String>,
    pub candidates: Vec<Candidate>,
    pub candidate_index: usize,
    pub import_candidates: Vec<ImportCandidate>,
    pub import_selected: HashSet<usize>,
    pub dll_packages: Vec<&'static DllPackage>,
    pub dll_missing: Vec<String>,
    /// Run to retry after a generic-parent confirmation.
    pub pending_run: Option<RunKind>,
}

impl Default for DialogState {
    fn default() -> Self {
        DialogState {
            kind: DialogKind::None,
            title: String::new(),
            body: String::new(),
            name: String::new(),
            desc: String::new(),
            path: None,
            warning: String::new(),
            confirm_label: "OK".to_string(),
            danger: false,
            confirm_enabled: true,
            profile_index: 0,
            category_index: 0,
            error: String::new(),
            info: String::new(),
            info_warn: false,
            target_id: None,
            candidates: Vec::new(),
            candidate_index: 0,
            import_candidates: Vec::new(),
            import_selected: HashSet::new(),
            dll_packages: Vec::new(),
            dll_missing: Vec::new(),
            pending_run: None,
        }
    }
}

/// Grouped `AppState.view` fields (see `AppState`).
pub struct LibraryView {
    pub page: i32,
    pub search: String,
    pub category_index: usize, // 0 = All, then core CATEGORIES
    pub sort_index: usize,
    pub view_list: bool,
    pub columns: usize,
    pub profile_columns: usize,
    pub lib_width: f32,
    pub visible_ids: Vec<String>,
    pub selected_id: Option<String>,
    pub detail_id: Option<String>,
}

/// Grouped `AppState.mp` fields (see `AppState`).
pub struct MultiplayerState {
    pub entry_id: Option<String>,
    pub selected_instance: usize,
    pub selected_device: Option<String>,
    pub devices: Vec<vaultplay_core::InputDevice>,
    pub room_invite: String,
    pub popup_open: bool,
    /// When input devices were last probed (cached briefly).
    pub devices_detected_at: Option<Instant>,
}

/// Grouped `AppState.room` fields (see `AppState`).
pub struct RoomState {
    pub session: Option<Arc<vaultplay_exec::room::RoomSession>>,
    pub invite: Option<vaultplay_core::RoomInvite>,
    pub role: Option<vaultplay_exec::room::RoomRole>,
    pub entry_id: Option<String>,
    pub busy: bool,
    /// Generation of the current room operation. Async startup /
    /// grant callbacks capture it; closing (or starting another
    /// room) increments it, so a stale callback can never
    /// resurrect a closed room or clear a newer room's busy flag.
    pub generation: u64,
    /// Cancellation token for the room startup in flight.
    pub cancel: Option<vaultplay_exec::room::RoomCancelToken>,
    pub status: String,
    pub last_state: String,
    /// Last room-log sequence shown (sequence-based, survives the
    /// 300-line tail cap).
    pub log_seq: Option<u64>,
    /// Kept alive so Linux selection ownership keeps serving the
    /// copied invite until another app takes the clipboard.
    pub clipboard: Option<arboard::Clipboard>,
    pub invite_copied_at: Option<Instant>,
    pub join_status: String,
    /// Signature of the peers model, so the 500ms room tick only
    /// rebuilds it when the peer set actually changes.
    pub peers_sig: String,
}

/// Grouped `AppState.log` fields (see `AppState`).
pub struct LogState {
    /// Per-game execution logs, keyed by entry id.
    pub logs: HashMap<String, util::LogBuffer>,
    pub generations: HashMap<String, u64>,
    pub next_generation: u64,
    pub owner: Option<String>,
    /// Once the user hides/shows the log manually, runs stop forcing it.
    pub user_toggled: bool,
    /// Signature of the log text last pushed into Slint.
    pub shown_sig: String,
}

/// Grouped `AppState.dll` fields (see `AppState`).
pub struct DllState {
    pub queue: VecDeque<(&'static DllPackage, usize)>,
    pub entry_id: Option<String>,
    pub missing: Vec<String>,
    pub current: Option<(&'static DllPackage, usize)>,
    pub timed_out: bool,
    pub return_kind: Option<RunKind>,
    /// Entry ids whose PE pre-scan prompt was already shown this
    /// session, so declining does not block every Play click.
    pub prescan_prompted: HashSet<String>,
    /// Cancel flag for the redistributable download in flight;
    /// None when no download is running.
    pub download_cancel: Option<Arc<AtomicBool>>,
    /// PE pre-scan in flight per entry, and its result cache keyed
    /// by executable path (validated by length + mtime).
    pub prescan_inflight: HashSet<String>,
    pub prescan_cache: HashMap<String, (u64, u128, Option<vaultplay_core::PeImports>)>,
}

/// Grouped `AppState.covers` fields (see `AppState`).
pub struct CoverState {
    pub cache: HashMap<String, Image>,
    pub broken: HashSet<String>,
    pub inflight: HashSet<String>,
    pub steam_inflight: usize,
    pub steam_failed: HashSet<String>,
    pub icon_attempted: HashSet<String>,
    pub placeholder: Image,
    /// Icon extraction threads currently running (bounded).
    pub icon_inflight: usize,
    /// Resolved local cover path per entry id, with the signature it
    /// was resolved for and when; revalidated after a short TTL so
    /// refreshes do not stat/read dozens of candidates per entry.
    pub path_cache: HashMap<String, (String, Instant, Option<PathBuf>)>,
}

/// Grouped `AppState.dialogs` fields (see `AppState`).
pub struct DialogUiState {
    pub current: DialogState,
    /// Async result dialogs waiting behind the dialog being edited.
    pub queue: VecDeque<DialogState>,
    pub focus_slot: i32,
    pub focus_token: i32,
    pub restore_target: i32,
    pub restore_token: i32,
    pub restore_chip_id: Option<String>,
    pub chip_focus_token: i32,
    pub cat_focus_token: i32,
}

/// Grouped `AppState.models` fields (see `AppState`).
pub struct UiModels {
    // Model signatures: identical rebuilds are skipped so keyboard
    // focus on chips/cards/combos survives unrelated refreshes.
    pub profile_sig: String,
    pub rows_sig: String,
    pub my_games_sig: String,
    pub combo_sig: String,
    pub candidates_sig: String,
    pub menu_profile_id: Option<String>,
    // Slint models, rebuilt in place.
    pub profile_rows: Rc<VecModel<ProfileRow>>,
    pub categories: Rc<VecModel<slint::SharedString>>,
    pub rows: Rc<VecModel<CardRow>>,
    pub my_games: Rc<VecModel<SidebarGameItem>>,
    pub profile_names: Rc<VecModel<slint::SharedString>>,
    pub category_names: Rc<VecModel<slint::SharedString>>,
    pub doctor: Rc<VecModel<DoctorItem>>,
    pub candidates: Rc<VecModel<CandidateItem>>,
    pub import: Rc<VecModel<CandidateItem>>,
    pub changelog: Rc<VecModel<ChangelogBlockItem>>,
    pub game_names: Rc<VecModel<slint::SharedString>>,
    pub devices: Rc<VecModel<InputDeviceItem>>,
    pub slot_rows: Rc<VecModel<InstanceSlotRow>>,
    pub layouts: Rc<VecModel<LayoutPresetItem>>,
    pub games: Rc<VecModel<CardItem>>,
    pub peers: Rc<VecModel<PeerItem>>,
    pub gpu_names: Rc<VecModel<slint::SharedString>>,
    pub proton_names: Rc<VecModel<slint::SharedString>>,
    /// Discovered Proton builds behind the combo, index 0 of the
    /// combo is Auto/global, so combo index N maps to dirs[N - 1].
    pub proton_dirs: Vec<std::path::PathBuf>,
    /// Per-row card models behind `rows`, kept so a single
    /// entry can be refreshed in place (refresh_entry).
    pub row_cards: Vec<Rc<VecModel<CardItem>>>,
}

pub struct AppState {
    pub lib: Library,
    pub base: PathBuf,
    pub running: Option<RunState>,
    pub removing_id: Option<String>,
    pub banner: util::BannerQueue,
    pub banner_since: Option<Instant>,
    pub steam_error_shown: bool,
    pub closing: bool,
    pub last_grid_activate: Option<Instant>,
    pub add_queue: VecDeque<PathBuf>,
    pub doctor: Vec<DoctorCheck>,
    pub doctor_loading: bool,
    pub update_loading: bool,
    pub update_info: Option<UpdateInfo>,
    pub update_error: String,
    pub proton_loading: bool,
    pub proton_status: String,
    pub import_loading: bool,
    /// Backup export/import in flight (picker + copy). While set,
    /// starting a game, editing the library and closing are blocked
    /// so the async copy cannot race a running game or edits, and
    /// its completion reload cannot discard changes.
    pub backup_busy: bool,
    pub gpu_cache: Option<(Instant, Vec<vaultplay_core::GpuInfo>)>,
    pub proton_cache: Option<(Instant, Vec<PathBuf>)>,
    pub tick: u64,
    pub sb_saved_at: Option<Instant>,
    pub set_saved_at: Option<Instant>,
    pub close_confirmed: bool,
    pub view: LibraryView,
    pub mp: MultiplayerState,
    pub room: RoomState,
    pub log: LogState,
    pub dll: DllState,
    pub covers: CoverState,
    pub dialogs: DialogUiState,
    pub models: UiModels,
}

impl AppState {
    pub fn new(lib: Library) -> Self {
        let base = lib.base().clone();
        let placeholder =
            Image::load_from_svg_data(include_bytes!("../assets/gear.svg")).unwrap_or_default();
        AppState {
            lib,
            base,
            running: None,
            removing_id: None,
            banner: util::BannerQueue::new(),
            banner_since: None,
            steam_error_shown: false,
            closing: false,
            last_grid_activate: None,
            add_queue: VecDeque::new(),
            doctor: Vec::new(),
            doctor_loading: false,
            update_loading: false,
            update_info: None,
            update_error: String::new(),
            proton_loading: false,
            proton_status: String::new(),
            import_loading: false,
            backup_busy: false,
            gpu_cache: None,
            proton_cache: None,
            tick: 0,
            sb_saved_at: None,
            set_saved_at: None,
            close_confirmed: false,
            view: LibraryView {
                page: 0,
                search: String::new(),
                category_index: 0,
                sort_index: 0,
                view_list: false,
                columns: 5,
                profile_columns: 4,
                lib_width: 1280.0,
                visible_ids: Vec::new(),
                selected_id: None,
                detail_id: None,
            },
            mp: MultiplayerState {
                entry_id: None,
                selected_instance: 0,
                selected_device: None,
                devices: Vec::new(),
                room_invite: String::new(),
                popup_open: false,
                devices_detected_at: None,
            },
            room: RoomState {
                session: None,
                invite: None,
                role: None,
                entry_id: None,
                busy: false,
                generation: 0,
                cancel: None,
                status: String::new(),
                last_state: String::new(),
                log_seq: None,
                clipboard: None,
                invite_copied_at: None,
                join_status: String::new(),
                peers_sig: String::new(),
            },
            log: LogState {
                logs: HashMap::new(),
                generations: HashMap::new(),
                next_generation: 0,
                owner: None,
                user_toggled: false,
                shown_sig: String::new(),
            },
            dll: DllState {
                queue: VecDeque::new(),
                entry_id: None,
                missing: Vec::new(),
                current: None,
                timed_out: false,
                return_kind: None,
                prescan_prompted: HashSet::new(),
                download_cancel: None,
                prescan_inflight: HashSet::new(),
                prescan_cache: HashMap::new(),
            },
            covers: CoverState {
                cache: HashMap::new(),
                broken: HashSet::new(),
                inflight: HashSet::new(),
                steam_inflight: 0,
                steam_failed: HashSet::new(),
                icon_attempted: HashSet::new(),
                placeholder,
                icon_inflight: 0,
                path_cache: HashMap::new(),
            },
            dialogs: DialogUiState {
                current: DialogState::default(),
                queue: VecDeque::new(),
                focus_slot: 6,
                focus_token: 0,
                restore_target: 1,
                restore_token: 0,
                restore_chip_id: None,
                chip_focus_token: 0,
                cat_focus_token: 0,
            },
            models: UiModels {
                profile_sig: String::new(),
                rows_sig: String::new(),
                my_games_sig: String::new(),
                combo_sig: String::new(),
                candidates_sig: String::new(),
                menu_profile_id: None,
                profile_rows: Rc::new(VecModel::default()),
                categories: Rc::new(VecModel::default()),
                rows: Rc::new(VecModel::default()),
                my_games: Rc::new(VecModel::default()),
                profile_names: Rc::new(VecModel::default()),
                category_names: Rc::new(VecModel::default()),
                doctor: Rc::new(VecModel::default()),
                candidates: Rc::new(VecModel::default()),
                import: Rc::new(VecModel::default()),
                changelog: Rc::new(VecModel::default()),
                game_names: Rc::new(VecModel::default()),
                devices: Rc::new(VecModel::default()),
                slot_rows: Rc::new(VecModel::default()),
                layouts: Rc::new(VecModel::default()),
                games: Rc::new(VecModel::default()),
                peers: Rc::new(VecModel::default()),
                gpu_names: Rc::new(VecModel::default()),
                proton_names: Rc::new(VecModel::default()),
                proton_dirs: Vec::new(),
                row_cards: Vec::new(),
            },
        }
    }
}

pub(crate) type PendingAction = Box<dyn FnOnce(&AppWindow, &mut AppState)>;

thread_local! {
    static UI: RefCell<Option<slint::Weak<AppWindow>>> = const { RefCell::new(None) };
    static STATE: RefCell<Option<Rc<RefCell<AppState>>>> = const { RefCell::new(None) };
    static PENDING: RefCell<VecDeque<PendingAction>> = const { RefCell::new(VecDeque::new()) };
}
