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

pub use actions::*;
pub use banner::*;
pub use dialogs::*;
pub use import::*;
pub use multiplayer::*;
pub use refresh::*;
pub use settings::*;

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

pub struct AppState {
    pub lib: Library,
    pub base: PathBuf,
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
    pub mp_entry_id: Option<String>,
    pub mp_selected_instance: usize,
    pub mp_selected_device: Option<String>,
    pub mp_devices: Vec<vaultplay_core::InputDevice>,
    pub mp_room_invite: String,
    pub room_session: Option<Arc<vaultplay_exec::room::RoomSession>>,
    pub room_invite: Option<vaultplay_core::RoomInvite>,
    pub room_role: Option<vaultplay_exec::room::RoomRole>,
    pub room_entry_id: Option<String>,
    pub room_busy: bool,
    /// Generation of the current room operation. Async startup /
    /// grant callbacks capture it; closing (or starting another
    /// room) increments it, so a stale callback can never
    /// resurrect a closed room or clear a newer room's busy flag.
    pub room_generation: u64,
    /// Cancellation token for the room startup in flight.
    pub room_cancel: Option<vaultplay_exec::room::RoomCancelToken>,
    pub room_status: String,
    pub room_last_state: String,
    pub room_log_seq: Option<u64>,
    /// Kept alive so Linux selection ownership keeps serving the
    /// copied invite until another app takes the clipboard.
    pub clipboard: Option<arboard::Clipboard>,
    pub invite_copied_at: Option<Instant>,
    pub mp_popup_open: bool,
    pub gs_join_status: String,
    /// Signature of the peers model, so the 500ms room tick only
    /// rebuilds it when the peer set actually changes.
    pub gs_peers_sig: String,
    pub running: Option<RunState>,
    /// Per-game execution logs, keyed by entry id.
    pub logs: HashMap<String, util::LogBuffer>,
    pub log_generations: HashMap<String, u64>,
    pub next_log_generation: u64,
    pub log_owner: Option<String>,
    /// Once the user hides/shows the log manually, runs stop forcing it.
    pub log_user_toggled: bool,
    pub removing_id: Option<String>,
    pub banner: util::BannerQueue,
    pub banner_since: Option<Instant>,
    pub steam_error_shown: bool,
    pub dialog: DialogState,
    /// Async result dialogs waiting behind the dialog being edited.
    pub dialog_queue: VecDeque<DialogState>,
    pub dlg_focus_slot: i32,
    pub dlg_focus_token: i32,
    pub restore_target: i32,
    pub restore_token: i32,
    pub restore_chip_id: Option<String>,
    pub chip_focus_token: i32,
    pub cat_focus_token: i32,
    pub closing: bool,
    pub last_grid_activate: Option<Instant>,
    // Model signatures: identical rebuilds are skipped so keyboard
    // focus on chips/cards/combos survives unrelated refreshes.
    pub profile_sig: String,
    pub rows_sig: String,
    pub my_games_sig: String,
    pub combo_sig: String,
    pub candidates_sig: String,
    pub menu_profile_id: Option<String>,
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
    /// PE pre-scan in flight per entry, and its result cache keyed
    /// by executable path (validated by length + mtime).
    pub prescan_inflight: HashSet<String>,
    pub prescan_cache: HashMap<String, (u64, u128, Option<vaultplay_core::PeImports>)>,
    pub icon_inflight: usize,
    pub gpu_cache: Option<(Instant, Vec<vaultplay_core::GpuInfo>)>,
    pub proton_cache: Option<(Instant, Vec<PathBuf>)>,
    pub devices_detected_at: Option<Instant>,
    /// Resolved local cover path per entry id, with the signature it
    /// was resolved for and when; revalidated after a short TTL so
    /// refreshes do not stat/read dozens of candidates per entry.
    pub cover_path_cache: HashMap<String, (String, Instant, Option<PathBuf>)>,
    pub log_shown_sig: String,
    pub dll_queue: VecDeque<(&'static DllPackage, usize)>,
    pub dll_entry_id: Option<String>,
    pub dll_missing: Vec<String>,
    pub dll_current: Option<(&'static DllPackage, usize)>,
    pub dll_timed_out: bool,
    pub dll_return_kind: Option<RunKind>,
    /// Entry ids whose PE pre-scan prompt was already shown this
    /// session, so declining does not block every Play click.
    pub dll_prescan_prompted: HashSet<String>,
    /// Cancel flag for the redistributable download in flight;
    /// None when no download is running.
    pub dll_download_cancel: Option<Arc<AtomicBool>>,
    pub cover_cache: HashMap<String, Image>,
    pub cover_broken: HashSet<String>,
    pub cover_inflight: HashSet<String>,
    pub steam_inflight: usize,
    pub steam_failed: HashSet<String>,
    pub icon_attempted: HashSet<String>,
    pub placeholder: Image,
    pub tick: u64,
    pub sb_saved_at: Option<Instant>,
    pub set_saved_at: Option<Instant>,
    pub close_confirmed: bool,
    // Slint models, rebuilt in place.
    pub profile_rows_model: Rc<VecModel<ProfileRow>>,
    pub categories_model: Rc<VecModel<slint::SharedString>>,
    pub rows_model: Rc<VecModel<CardRow>>,
    pub my_games_model: Rc<VecModel<SidebarGameItem>>,
    pub profile_names_model: Rc<VecModel<slint::SharedString>>,
    pub category_names_model: Rc<VecModel<slint::SharedString>>,
    pub doctor_model: Rc<VecModel<DoctorItem>>,
    pub candidates_model: Rc<VecModel<CandidateItem>>,
    pub import_model: Rc<VecModel<CandidateItem>>,
    pub changelog_model: Rc<VecModel<ChangelogBlockItem>>,
    pub mp_game_names_model: Rc<VecModel<slint::SharedString>>,
    pub mp_devices_model: Rc<VecModel<InputDeviceItem>>,
    pub mp_slot_rows_model: Rc<VecModel<InstanceSlotRow>>,
    pub mp_layouts_model: Rc<VecModel<LayoutPresetItem>>,
    pub gs_games_model: Rc<VecModel<CardItem>>,
    pub gs_peers_model: Rc<VecModel<PeerItem>>,
    pub sb_gpu_names_model: Rc<VecModel<slint::SharedString>>,
    pub sb_proton_names_model: Rc<VecModel<slint::SharedString>>,
    /// Discovered Proton builds behind the combo, index 0 of the
    /// combo is Auto/global, so combo index N maps to dirs[N - 1].
    pub sb_proton_dirs: Vec<std::path::PathBuf>,
}

impl AppState {
    pub fn new(lib: Library) -> Self {
        let base = lib.base.clone();
        let placeholder =
            Image::load_from_svg_data(include_bytes!("../assets/gear.svg")).unwrap_or_default();
        AppState {
            lib,
            base,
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
            mp_entry_id: None,
            mp_selected_instance: 0,
            mp_selected_device: None,
            mp_devices: Vec::new(),
            mp_room_invite: String::new(),
            room_session: None,
            room_invite: None,
            room_role: None,
            room_entry_id: None,
            room_busy: false,
            room_generation: 0,
            room_cancel: None,
            room_status: String::new(),
            room_last_state: String::new(),
            room_log_seq: None,
            clipboard: None,
            invite_copied_at: None,
            mp_popup_open: false,
            gs_join_status: String::new(),
            gs_peers_sig: String::new(),
            running: None,
            logs: HashMap::new(),
            log_generations: HashMap::new(),
            next_log_generation: 0,
            log_owner: None,
            log_user_toggled: false,
            removing_id: None,
            banner: util::BannerQueue::new(),
            banner_since: None,
            steam_error_shown: false,
            dialog: DialogState::default(),
            dialog_queue: VecDeque::new(),
            dlg_focus_slot: 6,
            dlg_focus_token: 0,
            restore_target: 1,
            restore_token: 0,
            restore_chip_id: None,
            chip_focus_token: 0,
            cat_focus_token: 0,
            closing: false,
            last_grid_activate: None,
            profile_sig: String::new(),
            rows_sig: String::new(),
            my_games_sig: String::new(),
            combo_sig: String::new(),
            candidates_sig: String::new(),
            menu_profile_id: None,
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
            prescan_inflight: HashSet::new(),
            prescan_cache: HashMap::new(),
            icon_inflight: 0,
            gpu_cache: None,
            proton_cache: None,
            devices_detected_at: None,
            cover_path_cache: HashMap::new(),
            log_shown_sig: String::new(),
            dll_queue: VecDeque::new(),
            dll_entry_id: None,
            dll_missing: Vec::new(),
            dll_current: None,
            dll_timed_out: false,
            dll_return_kind: None,
            dll_prescan_prompted: HashSet::new(),
            dll_download_cancel: None,
            cover_cache: HashMap::new(),
            cover_broken: HashSet::new(),
            cover_inflight: HashSet::new(),
            steam_inflight: 0,
            steam_failed: HashSet::new(),
            icon_attempted: HashSet::new(),
            placeholder,
            tick: 0,
            sb_saved_at: None,
            set_saved_at: None,
            close_confirmed: false,
            profile_rows_model: Rc::new(VecModel::default()),
            categories_model: Rc::new(VecModel::default()),
            rows_model: Rc::new(VecModel::default()),
            my_games_model: Rc::new(VecModel::default()),
            profile_names_model: Rc::new(VecModel::default()),
            category_names_model: Rc::new(VecModel::default()),
            doctor_model: Rc::new(VecModel::default()),
            candidates_model: Rc::new(VecModel::default()),
            import_model: Rc::new(VecModel::default()),
            changelog_model: Rc::new(VecModel::default()),
            mp_game_names_model: Rc::new(VecModel::default()),
            mp_devices_model: Rc::new(VecModel::default()),
            mp_slot_rows_model: Rc::new(VecModel::default()),
            mp_layouts_model: Rc::new(VecModel::default()),
            gs_games_model: Rc::new(VecModel::default()),
            gs_peers_model: Rc::new(VecModel::default()),
            sb_gpu_names_model: Rc::new(VecModel::default()),
            sb_proton_names_model: Rc::new(VecModel::default()),
            sb_proton_dirs: Vec::new(),
        }
    }
}

pub(crate) type PendingAction = Box<dyn FnOnce(&AppWindow, &mut AppState)>;

thread_local! {
    static UI: RefCell<Option<slint::Weak<AppWindow>>> = const { RefCell::new(None) };
    static STATE: RefCell<Option<Rc<RefCell<AppState>>>> = const { RefCell::new(None) };
    static PENDING: RefCell<VecDeque<PendingAction>> = const { RefCell::new(VecDeque::new()) };
}
