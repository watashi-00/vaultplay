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
    InstanceSlotItem, InstanceSlotRow, LayoutPresetItem, ProfileItem, ProfileRow,
};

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
    pub room_status: String,
    pub room_last_state: String,
    pub room_log_lines: usize,
    /// Kept alive so Linux selection ownership keeps serving the
    /// copied invite until another app takes the clipboard.
    pub clipboard: Option<arboard::Clipboard>,
    pub invite_copied_at: Option<Instant>,
    pub mp_popup_open: bool,
    pub gs_join_status: String,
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
    pub dll_attempted: HashSet<(String, &'static str)>,
    pub dll_queue: VecDeque<(&'static DllPackage, usize)>,
    pub dll_entry_id: Option<String>,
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
            room_status: String::new(),
            room_last_state: String::new(),
            room_log_lines: 0,
            clipboard: None,
            invite_copied_at: None,
            mp_popup_open: false,
            gs_join_status: String::new(),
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
            dll_attempted: HashSet::new(),
            dll_queue: VecDeque::new(),
            dll_entry_id: None,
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
            sb_gpu_names_model: Rc::new(VecModel::default()),
            sb_proton_names_model: Rc::new(VecModel::default()),
            sb_proton_dirs: Vec::new(),
        }
    }
}

type PendingAction = Box<dyn FnOnce(&AppWindow, &mut AppState)>;

thread_local! {
    static UI: RefCell<Option<slint::Weak<AppWindow>>> = const { RefCell::new(None) };
    static STATE: RefCell<Option<Rc<RefCell<AppState>>>> = const { RefCell::new(None) };
    static PENDING: RefCell<VecDeque<PendingAction>> = const { RefCell::new(VecDeque::new()) };
}

pub fn install(ui: &AppWindow, state: Rc<RefCell<AppState>>) {
    use slint::ComponentHandle as _;
    UI.with(|slot| *slot.borrow_mut() = Some(ui.as_weak()));
    STATE.with(|slot| *slot.borrow_mut() = Some(state));
}

/// Run `f` with the window and state. Slint property writes can fire
/// callbacks synchronously (focus loss, width change); if that happens
/// while state is already borrowed, the action is queued and drained by
/// the outer call instead of panicking on the RefCell.
pub fn with_app<F>(f: F)
where
    F: FnOnce(&AppWindow, &mut AppState) + 'static,
{
    let ui = UI.with(|slot| slot.borrow().as_ref().and_then(|w| w.upgrade()));
    let state = STATE.with(|slot| slot.borrow().clone());
    let (Some(ui), Some(state)) = (ui, state) else {
        return;
    };
    let borrowed = state.try_borrow_mut();
    match borrowed {
        Ok(mut guard) => {
            f(&ui, &mut guard);
            loop {
                let next = PENDING.with(|q| q.borrow_mut().pop_front());
                match next {
                    Some(action) => action(&ui, &mut guard),
                    None => break,
                }
            }
        }
        Err(_) => {
            PENDING.with(|q| q.borrow_mut().push_back(Box::new(f)));
        }
    }
}

pub fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub fn sync_banner(ui: &AppWindow, state: &mut AppState) {
    match state.banner.current() {
        Some((message, is_error)) => {
            ui.set_banner(message.to_string().into());
            ui.set_banner_error(is_error);
        }
        None => ui.set_banner(String::new().into()),
    }
    ui.set_banner_more(state.banner.queued_count() as i32);
}

/// Errors queue behind a modal and behind an earlier error; they are
/// never overwritten by a later success (see util::BannerQueue).
pub fn show_error(ui: &AppWindow, state: &mut AppState, message: &str) {
    let prefix = util::error_prefix(message);
    let blocked = state.dialog.kind != DialogKind::None;
    state
        .banner
        .push(&format!("{prefix}: {message}"), true, blocked);
    state.banner_since = Some(Instant::now());
    sync_banner(ui, state);
}

/// Append lines to one game's execution log and mirror them when that
/// game is on screen. Used for preparation/execution errors, which must
/// remain in the log after the banner is dismissed.
pub fn append_game_log(ui: &AppWindow, state: &mut AppState, entry_id: &str, lines: &[String]) {
    if lines.is_empty() {
        return;
    }
    state.log_owner = Some(entry_id.to_string());
    let log = state.logs.entry(entry_id.to_string()).or_default();
    log.push_batch(lines);
    if state.detail_id.as_deref() == Some(entry_id) {
        ui.set_log_text(log.text().to_string().into());
        ui.set_log_count(log.line_count() as i32);
        if !state.log_user_toggled {
            ui.set_log_expanded(true);
        }
    }
}

/// Execution/preparation error: banner for immediate visibility and the
/// game's execution log for the complete record.
pub fn show_execution_error(ui: &AppWindow, state: &mut AppState, entry_id: &str, message: &str) {
    append_game_log(ui, state, entry_id, &util::execution_error_lines(message));
    show_error(ui, state, message);
}

pub fn show_info(ui: &AppWindow, state: &mut AppState, message: &str) {
    let blocked = state.dialog.kind != DialogKind::None;
    state.banner.push(message, false, blocked);
    state.banner_since = Some(Instant::now());
    sync_banner(ui, state);
}

pub fn dismiss_banner(ui: &AppWindow, state: &mut AppState) {
    let blocked = state.dialog.kind != DialogKind::None;
    state.banner.dismiss(blocked);
    state.banner_since = Some(Instant::now());
    sync_banner(ui, state);
}

pub fn set_dialog_error(ui: &AppWindow, state: &mut AppState, message: &str) {
    state.dialog.error = message.to_string();
    ui.set_dlg_error(message.into());
}

/// Save the library; on failure show the error and reload from disk so
/// memory never silently diverges from what is stored.
pub fn persist(ui: &AppWindow, state: &mut AppState) -> bool {
    match state.lib.save() {
        Ok(()) => true,
        Err(e) => {
            show_error(ui, state, &format!("could not save the library: {e}"));
            if let Err(re) = state.lib.reload() {
                show_error(ui, state, &format!("could not reload the library: {re}"));
            }
            refresh_all(ui, state);
            false
        }
    }
}

pub fn category_names() -> Vec<String> {
    vaultplay_core::CATEGORIES
        .iter()
        .map(|c| c.to_string())
        .collect()
}

fn profile_display_name(state: &AppState, entry: &Entry) -> String {
    state
        .lib
        .profiles
        .iter()
        .find(|p| p.id == entry.sandbox_profile || p.name == entry.sandbox_profile)
        .map(|p| p.name.clone())
        .unwrap_or_else(|| entry.sandbox_profile.clone())
}

fn entry_in_profile(entry: &Entry, profile_id: &str, profile_name: &str) -> bool {
    entry.sandbox_profile == profile_id || entry.sandbox_profile == profile_name
}

/// Cover image for an entry: local cover file if it decodes, otherwise
/// the gear placeholder. Broken covers are remembered so the cover
/// pipeline can replace them instead of being blocked forever.
pub fn cover_image(state: &mut AppState, entry: &Entry) -> (Image, bool) {
    if let Some(path) = state.lib.local_cover(entry) {
        let mtime = std::fs::metadata(&path)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let key = format!("{}|{}|{}", entry.id, path.display(), mtime);
        if let Some(img) = state.cover_cache.get(&key) {
            return (img.clone(), true);
        }
        match load_cover_image(&path) {
            Ok(img) => {
                state.cover_broken.remove(&entry.id);
                state.cover_cache.insert(key, img.clone());
                return (img, true);
            }
            Err(_) => {
                state.cover_broken.insert(entry.id.clone());
            }
        }
    }
    (state.placeholder.clone(), false)
}

/// Decode a cover file (PNG/JPEG/WebP/ICO) into a Slint image.
/// Slint's own path loader rejects .ico, which is exactly what the
/// embedded-icon pipeline stores, so decode here with dimension and
/// size caps instead of marking every icon cover broken.
fn load_cover_image(path: &std::path::Path) -> Result<Image, String> {
    use std::io::Read;
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut bytes = Vec::new();
    file.take(16 * 1024 * 1024 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() > 16 * 1024 * 1024 {
        return Err("cover file is too large".to_string());
    }
    let decoded = image::load_from_memory(&bytes).map_err(|e| e.to_string())?;
    let decoded = decoded.thumbnail(600, 900);
    let rgba = decoded.to_rgba8();
    let (width, height) = rgba.dimensions();
    let buffer = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(
        rgba.as_raw(),
        width,
        height,
    );
    Ok(Image::from_rgba8(buffer))
}

pub fn invalidate_cover(state: &mut AppState, entry_id: &str) {
    let prefix = format!("{entry_id}|");
    state.cover_cache.retain(|k, _| !k.starts_with(&prefix));
    state.cover_broken.remove(entry_id);
    state.icon_attempted.remove(entry_id);
}

pub fn refresh_all(ui: &AppWindow, state: &mut AppState) {
    ui.set_page(state.page);
    refresh_library(ui, state);
    if state.page == 1 {
        refresh_detail(ui, state, false);
    }
    if state.page == 2 {
        refresh_settings(ui, state, false);
    }
    if state.page == 3 {
        refresh_multiplayer(ui, state, false);
    }
    refresh_dialog(ui, state);
}

pub fn refresh_library(ui: &AppWindow, state: &mut AppState) {
    // Profile chips (wrapped rows computed from the content width).
    let mut items: Vec<ProfileItem> = state
        .lib
        .profiles
        .iter()
        .map(|p| {
            let count = state
                .lib
                .entries
                .iter()
                .filter(|e| entry_in_profile(e, &p.id, &p.name))
                .count();
            ProfileItem {
                id: p.id.clone().into(),
                name: p.name.clone().into(),
                description: p.description.clone().into(),
                count: count as i32,
                active: state.lib.active_profile == p.id || state.lib.active_profile == p.name,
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
        state.profile_columns,
        items
            .iter()
            .map(|i| format!(
                "{}:{}:{}:{}:{}",
                i.id, i.name, i.description, i.count, i.active
            ))
            .collect::<Vec<_>>()
    );
    if profile_sig != state.profile_sig {
        state.profile_sig = profile_sig;
        let profile_rows: Vec<ProfileRow> = util::chunk_rows(&items, state.profile_columns)
            .into_iter()
            .map(|row| ProfileRow {
                items: ModelRc::new(VecModel::from(row)),
            })
            .collect();
        state.profile_rows_model.set_vec(profile_rows);
    }

    if state.categories_model.row_count() == 0 {
        let mut cats: Vec<slint::SharedString> = vec!["All".into()];
        cats.extend(category_names().into_iter().map(Into::into));
        state.categories_model.set_vec(cats);
    }
    ui.set_busy(state.running.is_some());
    ui.set_stopping(state.running.as_ref().map(|r| r.stopping).unwrap_or(false));
    ui.set_category_index(state.category_index as i32);
    ui.set_sort_index(state.sort_index as i32);
    ui.set_view_list(state.view_list);

    // Filter: search covers every profile; otherwise the active one.
    let searching = !state.search.trim().is_empty();
    let active = state.lib.active_profile.clone();
    let active_name = state
        .lib
        .profiles
        .iter()
        .find(|p| p.id == active || p.name == active)
        .map(|p| p.name.clone())
        .unwrap_or_else(|| active.clone());
    let wanted_category: Option<String> = if state.category_index == 0 {
        None
    } else {
        category_names().get(state.category_index - 1).cloned()
    };
    let query = state.search.clone();
    let mut refs: Vec<&Entry> = state
        .lib
        .entries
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
    let mode = match state.sort_index {
        1 => "title",
        2 => "status",
        _ => "recent",
    };
    vaultplay_core::sort_entries(&mut refs, mode);
    let entries: Vec<Entry> = refs.into_iter().cloned().collect();
    state.visible_ids = entries.iter().map(|e| e.id.clone()).collect();
    if !state
        .selected_id
        .as_ref()
        .map(|id| state.visible_ids.contains(id))
        .unwrap_or(false)
    {
        state.selected_id = state.visible_ids.first().cloned();
    }

    let running_id = state.running.as_ref().map(|r| r.entry_id.clone());
    let mut cards: Vec<CardItem> = Vec::with_capacity(entries.len());
    for entry in &entries {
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
        cards.push(CardItem {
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
            running: running_id.as_deref() == Some(entry.id.as_str()),
            selected: state.selected_id.as_deref() == Some(entry.id.as_str()),
        });
    }
    let columns = if state.view_list { 1 } else { state.columns };
    let rows_sig = format!(
        "{}|{}|{:?}",
        columns,
        state.view_list,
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
            state
                .lib
                .local_cover(e)
                .map(|p| p.display().to_string())
                .unwrap_or_default()
        })
        .collect();
    let rows_sig = format!("{rows_sig}|{cover_paths:?}");
    if rows_sig != state.rows_sig {
        state.rows_sig = rows_sig;
        let rows: Vec<CardRow> = util::chunk_rows(&cards, columns)
            .into_iter()
            .map(|row| CardRow {
                cards: ModelRc::new(VecModel::from(row)),
            })
            .collect();
        state.rows_model.set_vec(rows);
    }

    let empty_kind = if state.lib.entries.is_empty() {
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

    crate::covers::pump_covers(state);
}

pub fn refresh_detail(ui: &AppWindow, state: &mut AppState, force_fields: bool) {
    let Some(detail_id) = state.detail_id.clone() else {
        return;
    };
    let Some(entry) = state.lib.get(&detail_id).cloned() else {
        state.page = 0;
        state.detail_id = None;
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
        .profiles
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
    state.sb_gpu_names_model.set_vec(
        vaultplay_core::gpu_dropdown_labels(&vaultplay_core::detect_gpus())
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
        let home = vaultplay_exec::HostEnv::from_env().home;
        let mut dirs = vaultplay_exec::discover_proton_builds(&home, Some(&state.base));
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
        state.sb_proton_names_model.set_vec(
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
        state.sb_proton_dirs = dirs;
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
    let (log_text, log_count) = state
        .logs
        .get(&entry.id)
        .map(|l| (l.text().to_string(), l.line_count()))
        .unwrap_or_default();
    ui.set_log_text(log_text.into());
    ui.set_log_count(log_count as i32);
    ui.set_log_title(format!("Execution log — {}", entry.name).into());
}

pub fn refresh_settings(ui: &AppWindow, state: &mut AppState, force_fields: bool) {
    ui.set_set_net(state.lib.settings.net);
    ui.set_steam_covers(state.lib.settings.steam_covers);
    ui.set_update_checks(state.lib.settings.update_checks);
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
            .settings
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
        ui.set_set_cpu(state.lib.settings.cpu.clone().into());
        ui.set_set_mem(state.lib.settings.mem.clone().into());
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
    state.doctor_model.set_vec(items);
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
    let names: Vec<String> = state.lib.profiles.iter().map(|p| p.name.clone()).collect();
    let sig = format!("{:?}|{:?}", names, category_names());
    if sig == state.combo_sig {
        return;
    }
    state.combo_sig = sig;
    state.profile_names_model.set_vec(
        names
            .into_iter()
            .map(slint::SharedString::from)
            .collect::<Vec<_>>(),
    );
    state.category_names_model.set_vec(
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
    let d = &state.dialog;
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
        .dialog
        .import_candidates
        .iter()
        .enumerate()
        .map(|(i, c)| CandidateItem {
            label: c.name.clone().into(),
            detail: format!("{} · {} · {}", c.kind, c.origin, c.exe.display()).into(),
            selected: state.dialog.import_selected.contains(&i),
        })
        .collect();
    state.import_model.set_vec(items);
}

pub fn refresh_candidates(_ui: &AppWindow, state: &mut AppState) {
    let sig = format!(
        "{}|{:?}",
        state.dialog.candidate_index,
        state
            .dialog
            .candidates
            .iter()
            .map(|c| format!("{}:{}", c.rel, c.size))
            .collect::<Vec<_>>()
    );
    if sig == state.candidates_sig {
        return;
    }
    state.candidates_sig = sig;
    let items: Vec<CandidateItem> = state
        .dialog
        .candidates
        .iter()
        .enumerate()
        .map(|(i, c)| CandidateItem {
            label: c.rel.clone().into(),
            detail: util::format_size(c.size).into(),
            selected: i == state.dialog.candidate_index,
        })
        .collect();
    state.candidates_model.set_vec(items);
}

fn capture_restore_target(state: &mut AppState) {
    // 0 search, 1 grid, 2 Add button, 3 detail Back, 4 Settings nav.
    state.restore_target = match state.page {
        1 => 3,
        2 => 4,
        _ => {
            if state.lib.entries.is_empty() {
                2
            } else {
                1
            }
        }
    };
}

/// Open a dialog now, replacing any current one. Used for transitions
/// the user explicitly initiated (menu -> rename, manage -> delete).
pub fn open_dialog(ui: &AppWindow, state: &mut AppState, dialog: DialogState) {
    if state.dialog.kind == DialogKind::None {
        capture_restore_target(state);
    }
    state.dialog = dialog;
    // Populate editable fields once, before the overlay is created.
    ui.set_dlg_name(state.dialog.name.clone().into());
    ui.set_dlg_desc(state.dialog.desc.clone().into());
    ui.set_dlg_ack(false);
    ui.set_dlg_profile_index(state.dialog.profile_index);
    ui.set_dlg_category_index(state.dialog.category_index);
    state.dlg_focus_slot = util::dialog_initial_slot(
        state.dialog.kind.as_i32(),
        if state.dialog.kind == DialogKind::ImportPreview {
            state.dialog.import_candidates.len()
        } else {
            state.dialog.candidates.len()
        },
    );
    state.dlg_focus_token = state.dlg_focus_token.wrapping_add(1);
    ui.set_dlg_focus_index(state.dlg_focus_slot);
    ui.set_dlg_focus_token(state.dlg_focus_token);
    refresh_dialog(ui, state);
    // Bump again after the overlay exists so the initial-focus element
    // takes focus whether it was just created or already present.
    state.dlg_focus_token = state.dlg_focus_token.wrapping_add(1);
    ui.set_dlg_focus_token(state.dlg_focus_token);
}

/// Mouse/touch focus inside the dialog keeps the trap slot in sync.
pub fn dialog_focus_slot(_ui: &AppWindow, state: &mut AppState, slot: i32) {
    if state.dialog.kind != DialogKind::None {
        state.dlg_focus_slot = slot;
    }
}

/// Open an asynchronously produced dialog (install result, detected
/// chooser, close request). If the user is editing another dialog it
/// queues behind it instead of discarding their input.
pub fn open_dialog_queued(ui: &AppWindow, state: &mut AppState, dialog: DialogState) {
    if util::dialog_must_queue(state.dialog.kind.as_i32()) {
        state.dialog_queue.push_back(dialog);
    } else {
        open_dialog(ui, state, dialog);
    }
}

/// Tab / Shift-Tab inside the modal: cycle the trap slots for the
/// current kind. The token bump makes the target element take focus.
pub fn dialog_tab(ui: &AppWindow, state: &mut AppState, shift: bool) {
    if state.dialog.kind == DialogKind::None {
        return;
    }
    let confirm_enabled = state.dialog.confirm_enabled
        && (state.dialog.warning.is_empty() || ui.get_dlg_ack())
        && (!matches!(
            state.dialog.kind,
            DialogKind::Add
                | DialogKind::NewProfile
                | DialogKind::RenameProfile
                | DialogKind::ManageProfile
        ) || !ui.get_dlg_name().trim().is_empty());
    let sequence = util::dialog_focus_sequence(
        state.dialog.kind.as_i32(),
        !state.dialog.warning.is_empty(),
        if state.dialog.kind == DialogKind::ImportPreview {
            state.dialog.import_candidates.len()
        } else {
            state.dialog.candidates.len()
        },
        confirm_enabled,
    );
    state.dlg_focus_slot = util::next_focus_slot(&sequence, state.dlg_focus_slot, shift);
    state.dlg_focus_token = state.dlg_focus_token.wrapping_add(1);
    ui.set_dlg_focus_index(state.dlg_focus_slot);
    ui.set_dlg_focus_token(state.dlg_focus_token);
}

fn restore_focus(ui: &AppWindow, state: &mut AppState) {
    if let Some(chip_id) = state.restore_chip_id.take() {
        state.chip_focus_token = state.chip_focus_token.wrapping_add(1);
        ui.set_chip_focus_id(chip_id.into());
        ui.set_chip_focus_token(state.chip_focus_token);
        return;
    }
    state.restore_token = state.restore_token.wrapping_add(1);
    ui.set_restore_focus_target(state.restore_target);
    ui.set_restore_focus_token(state.restore_token);
}

/// Close the current dialog, then drain queued result dialogs and the
/// add queue (drops during any dialog, not only Add), or restore focus
/// to where the user was when nothing else opens.
pub fn close_dialog(ui: &AppWindow, state: &mut AppState) {
    state.dialog = DialogState::default();
    ui.set_dialog_kind(0);
    ui.set_dlg_error(String::new().into());
    state.banner.unblock();
    sync_banner(ui, state);
    if state.closing {
        return;
    }
    if let Some(next) = state.dialog_queue.pop_front() {
        open_dialog(ui, state, next);
        return;
    }
    if !state.add_queue.is_empty() {
        open_next_add(ui, state);
        return;
    }
    restore_focus(ui, state);
}

// ---------------------------------------------------------------------
// Navigation and library actions
// ---------------------------------------------------------------------

pub fn nav(ui: &AppWindow, state: &mut AppState, page: i32) {
    let was_detail = state.page == 1;
    state.page = page;
    ui.set_page(page);
    match page {
        0 => {
            refresh_library(ui, state);
            if was_detail {
                // Returning from a game: focus the grid, not nowhere.
                state.restore_target = 1;
                state.restore_token = state.restore_token.wrapping_add(1);
                ui.set_restore_focus_target(1);
                ui.set_restore_focus_token(state.restore_token);
            }
        }
        2 => refresh_settings(ui, state, true),
        3 => {
            if was_detail {
                state.mp_entry_id = state.detail_id.clone();
            }
            refresh_multiplayer(ui, state, true);
        }
        _ => {}
    }
}

pub fn log_toggled(_ui: &AppWindow, state: &mut AppState, _expanded: bool) {
    state.log_user_toggled = true;
}

pub fn category_changed(ui: &AppWindow, state: &mut AppState, index: i32) {
    state.category_index = index.max(0) as usize;
    refresh_library(ui, state);
    state.cat_focus_token = state.cat_focus_token.wrapping_add(1);
    ui.set_cat_focus_index(index.max(0));
    ui.set_cat_focus_token(state.cat_focus_token);
}

pub fn open_detail(ui: &AppWindow, state: &mut AppState, entry_id: &str) {
    state.detail_id = Some(entry_id.to_string());
    state.selected_id = Some(entry_id.to_string());
    state.page = 1;
    ui.set_page(1);
    refresh_detail(ui, state, true);
}

pub fn search_edited(ui: &AppWindow, state: &mut AppState, text: &str) {
    state.search = text.to_string();
    refresh_library(ui, state);
}

pub fn clear_search(ui: &AppWindow, state: &mut AppState) {
    state.search.clear();
    state.category_index = 0;
    ui.set_search_text(String::new().into());
    refresh_library(ui, state);
}

pub fn library_resized(ui: &AppWindow, state: &mut AppState, width: f32) {
    if !width.is_finite() || width <= 0.0 {
        return;
    }
    state.lib_width = width;
    let columns = util::columns_for_width(width);
    let profile_columns = util::profile_columns_for_width(width);
    if columns != state.columns || profile_columns != state.profile_columns {
        state.columns = columns;
        state.profile_columns = profile_columns;
        if state.page == 0 {
            refresh_library(ui, state);
        }
    }
}

pub fn grid_move(ui: &AppWindow, state: &mut AppState, dx: i32, dy: i32) {
    if state.visible_ids.is_empty() {
        return;
    }
    let columns = if state.view_list { 1 } else { state.columns } as i32;
    let current = state
        .selected_id
        .as_ref()
        .and_then(|id| state.visible_ids.iter().position(|v| v == id))
        .unwrap_or(0) as i32;
    let next = (current + dx + dy * columns).clamp(0, state.visible_ids.len() as i32 - 1);
    state.selected_id = state.visible_ids.get(next as usize).cloned();
    refresh_library(ui, state);
    // Keep the keyboard selection on screen.
    let row = (next / columns) as usize;
    let row_height = if state.view_list { 88.0 } else { 292.0 };
    let visible = ui.get_grid_visible_height();
    let current_offset = ui.get_grid_viewport_y();
    ui.set_grid_viewport_y(util::grid_scroll_offset(
        row,
        row_height,
        visible,
        current_offset,
    ));
}

pub fn grid_activate(ui: &AppWindow, state: &mut AppState) {
    // Held Space/Enter repeats must not re-activate.
    let now = Instant::now();
    if let Some(last) = state.last_grid_activate {
        if last.elapsed() < std::time::Duration::from_millis(300) {
            return;
        }
    }
    state.last_grid_activate = Some(now);
    if let Some(id) = state.selected_id.clone() {
        open_detail(ui, state, &id);
    }
}

// ---------------------------------------------------------------------
// Add flow (picker + drag and drop share the queue)
// ---------------------------------------------------------------------

pub fn add_clicked(_ui: &AppWindow, _state: &mut AppState) {
    std::thread::spawn(|| {
        let picked = rfd::FileDialog::new()
            .set_title("Add a game or setup executable")
            .add_filter("Windows executable", &["exe"])
            .pick_file();
        if let Some(path) = picked {
            let _ = slint::invoke_from_event_loop(move || {
                with_app(|ui, state| queue_add(ui, state, vec![path]));
            });
        }
    });
}

pub fn queue_add(ui: &AppWindow, state: &mut AppState, paths: Vec<PathBuf>) {
    let mut rejected = 0usize;
    for path in paths {
        if util::is_exe(&path) {
            state.add_queue.push_back(path);
        } else {
            rejected += 1;
        }
    }
    if rejected > 0 {
        show_error(
            ui,
            state,
            &format!("only .exe files can be added ({rejected} ignored)"),
        );
    }
    if state.dialog.kind == DialogKind::None {
        open_next_add(ui, state);
    }
}

fn open_next_add(ui: &AppWindow, state: &mut AppState) {
    let Some(path) = state.add_queue.pop_front() else {
        return;
    };
    let warning = vaultplay_core::Library::generic_parent_warning(&path).unwrap_or_default();
    let profile_index = state
        .lib
        .profiles
        .iter()
        .position(|p| p.id == state.lib.active_profile || p.name == state.lib.active_profile)
        .unwrap_or(0) as i32;
    open_dialog(
        ui,
        state,
        DialogState {
            kind: DialogKind::Add,
            title: "Add to VaultPlay".to_string(),
            body: "The executable runs in its own isolated profile. Your real home stays invisible inside the sandbox.".to_string(),
            info: util::add_defaults_info(
                state.lib.settings.net,
                &state.lib.settings.cpu,
                &state.lib.settings.mem,
            ),
            info_warn: state.lib.settings.net,
            name: util::derive_name(&path),
            warning,
            confirm_label: "Add".to_string(),
            profile_index,
            category_index: 0,
            path: Some(path),
            ..DialogState::default()
        },
    );
}

fn confirm_add(ui: &AppWindow, state: &mut AppState) {
    let Some(path) = state.dialog.path.clone() else {
        close_dialog(ui, state);
        return;
    };
    let name = ui.get_dlg_name().trim().to_string();
    if name.is_empty() {
        set_dialog_error(ui, state, "Give the game a name first.");
        return;
    }
    let ack = ui.get_dlg_ack();
    let profile_index = ui.get_dlg_profile_index().max(0) as usize;
    let category_index = ui.get_dlg_category_index().max(0) as usize;
    let grouping = state.lib.profiles.get(profile_index).map(|p| p.id.clone());
    let category = category_names()
        .get(category_index)
        .cloned()
        .unwrap_or_else(|| "Games".to_string());
    let options = vaultplay_core::AddOptions {
        name: Some(name),
        sandbox_profile: grouping,
        category: Some(category),
        confirmed_generic_parent: ack || state.dialog.warning.is_empty(),
    };
    match state.lib.add(&path, options) {
        Ok(entry) => {
            if let Err(e) = vaultplay_exec::ensure_profile(&state.base, &entry.profile) {
                show_error(
                    ui,
                    state,
                    &format!("added, but the isolated profile could not be created: {e}"),
                );
            }
            state.selected_id = Some(entry.id.clone());
            // Make the new entry visible instead of hiding it behind a
            // search, a different category, or a different profile.
            state.search.clear();
            ui.set_search_text(String::new().into());
            state.category_index = category_names()
                .iter()
                .position(|c| c.eq_ignore_ascii_case(&entry.category))
                .map(|i| i + 1)
                .unwrap_or(0);
            let grouping_name = profile_display_name(state, &entry);
            if state.lib.active_profile != entry.sandbox_profile {
                let _ = state.lib.set_active_profile(&entry.sandbox_profile);
            }
            state.page = 0;
            ui.set_page(0);
            if persist(ui, state) {
                show_info(
                    ui,
                    state,
                    &format!("{} added to your library in {}.", entry.name, grouping_name),
                );
            }
            refresh_library(ui, state);
            // close_dialog drains the rest of the add queue.
            close_dialog(ui, state);
        }
        Err(e) => {
            // Keep the dialog open with the error where the user is.
            set_dialog_error(ui, state, &format!("{e}"));
        }
    }
}

// ---------------------------------------------------------------------
// Grouping profiles
// ---------------------------------------------------------------------

pub fn profile_clicked(ui: &AppWindow, state: &mut AppState, id: &str) {
    if id == "__new__" {
        open_dialog(
            ui,
            state,
            DialogState {
                kind: DialogKind::NewProfile,
                title: "New profile".to_string(),
                body: "Profiles group games in the library. Each game still gets its own isolated sandbox profile.".to_string(),
                confirm_label: "Create profile".to_string(),
                ..DialogState::default()
            },
        );
        return;
    }
    if !state.search.is_empty() {
        state.search.clear();
        ui.set_search_text(String::new().into());
    }
    match state.lib.set_active_profile(id) {
        Ok(()) => {
            persist(ui, state);
            refresh_library(ui, state);
            state.chip_focus_token = state.chip_focus_token.wrapping_add(1);
            ui.set_chip_focus_id(id.to_string().into());
            ui.set_chip_focus_token(state.chip_focus_token);
        }
        Err(e) => show_error(ui, state, &format!("{e}")),
    }
}

pub fn profile_arrow(ui: &AppWindow, state: &mut AppState, id: &str, dir: i32) {
    // Arrows move focus between chips (including New Profile); they do
    // not activate the neighbouring profile. Enter/Space activates.
    let mut ids: Vec<String> = state.lib.profiles.iter().map(|p| p.id.clone()).collect();
    ids.push("__new__".to_string());
    let Some(pos) = ids.iter().position(|p| p == id) else {
        return;
    };
    let next = (pos as i32 + dir).clamp(0, ids.len().saturating_sub(1) as i32);
    if let Some(target) = ids.get(next as usize).cloned() {
        state.chip_focus_token = state.chip_focus_token.wrapping_add(1);
        ui.set_chip_focus_id(target.into());
        ui.set_chip_focus_token(state.chip_focus_token);
    }
}

pub fn category_arrow(ui: &AppWindow, state: &mut AppState, index: i32, dir: i32) {
    let count = category_names().len() as i32 + 1;
    let next = (index + dir).clamp(0, count - 1);
    state.cat_focus_token = state.cat_focus_token.wrapping_add(1);
    ui.set_cat_focus_index(next);
    ui.set_cat_focus_token(state.cat_focus_token);
}

pub fn profile_menu(ui: &AppWindow, state: &mut AppState, id: &str) {
    let Some(profile) = state.lib.profile(id).cloned() else {
        show_error(ui, state, "that profile no longer exists");
        refresh_library(ui, state);
        return;
    };
    state.menu_profile_id = Some(id.to_string());
    state.restore_chip_id = Some(id.to_string());
    ui.set_menu_profile_name(profile.name.clone().into());
    open_dialog(
        ui,
        state,
        DialogState {
            kind: DialogKind::ProfileMenu,
            title: profile.name.clone(),
            target_id: Some(id.to_string()),
            ..DialogState::default()
        },
    );
    ui.set_menu_profile_name(profile.name.into());
}

pub fn dialog_menu_action(ui: &AppWindow, state: &mut AppState, action: i32) {
    let Some(id) = state.menu_profile_id.clone() else {
        close_dialog(ui, state);
        return;
    };
    let Some(profile) = state.lib.profile(&id).cloned() else {
        close_dialog(ui, state);
        show_error(ui, state, "that profile no longer exists");
        refresh_library(ui, state);
        return;
    };
    let count = state
        .lib
        .entries
        .iter()
        .filter(|e| entry_in_profile(e, &profile.id, &profile.name))
        .count();
    match action {
        0 => open_dialog(
            ui,
            state,
            DialogState {
                kind: DialogKind::RenameProfile,
                title: format!("Rename \"{}\"", profile.name),
                name: profile.name.clone(),
                desc: profile.description.clone(),
                confirm_label: "Rename".to_string(),
                target_id: Some(id),
                ..DialogState::default()
            },
        ),
        1 => open_dialog(
            ui,
            state,
            DialogState {
                kind: DialogKind::ManageProfile,
                title: format!("Manage \"{}\"", profile.name),
                name: profile.name.clone(),
                desc: profile.description.clone(),
                info: format!("{} in this profile.", util::items_label(count)),
                confirm_label: "Save".to_string(),
                target_id: Some(id),
                ..DialogState::default()
            },
        ),
        _ => open_delete_profile(ui, state, &id, &profile.name, count),
    }
}

fn open_delete_profile(ui: &AppWindow, state: &mut AppState, id: &str, name: &str, count: usize) {
    if state.lib.profiles.len() <= 1 {
        // Pre-check: never promise a move with nowhere to move to.
        open_dialog(
            ui,
            state,
            DialogState {
                kind: DialogKind::Message,
                title: "Cannot delete the last profile".to_string(),
                body: format!(
                    "\"{name}\" is the only profile. Create another profile first, then delete this one."
                ),
                ..DialogState::default()
            },
        );
        return;
    }
    let destination = state
        .lib
        .profiles
        .iter()
        .find(|p| p.id == "default" && p.id != id)
        .or_else(|| state.lib.profiles.iter().find(|p| p.id != id))
        .map(|p| p.name.clone())
        .unwrap_or_default();
    let body = if count == 0 {
        format!("Delete the profile \"{name}\"? It has no items.")
    } else {
        format!(
            "Delete the profile \"{name}\"? Its {} move to \"{destination}\". Their isolated data is not deleted.",
            util::items_label(count)
        )
    };
    open_dialog(
        ui,
        state,
        DialogState {
            kind: DialogKind::DeleteProfile,
            title: "Delete profile".to_string(),
            body,
            confirm_label: "Delete profile".to_string(),
            danger: true,
            target_id: Some(id.to_string()),
            ..DialogState::default()
        },
    );
}

pub fn dialog_delete_profile(ui: &AppWindow, state: &mut AppState) {
    // From the Manage dialog: switch to the delete confirmation for the
    // same profile that was being managed.
    let Some(id) = state.dialog.target_id.clone() else {
        return;
    };
    let Some(profile) = state.lib.profile(&id).cloned() else {
        close_dialog(ui, state);
        return;
    };
    let count = state
        .lib
        .entries
        .iter()
        .filter(|e| entry_in_profile(e, &profile.id, &profile.name))
        .count();
    open_delete_profile(ui, state, &id, &profile.name, count);
}

fn confirm_profile_dialog(ui: &AppWindow, state: &mut AppState) {
    let kind = state.dialog.kind;
    let name = ui.get_dlg_name().trim().to_string();
    let desc = ui.get_dlg_desc().trim().to_string();
    match kind {
        DialogKind::NewProfile => {
            if name.is_empty() {
                set_dialog_error(ui, state, "Give the profile a name first.");
                return;
            }
            match state.lib.add_profile(&name, &desc) {
                Ok(profile) => {
                    let _ = state.lib.set_active_profile(&profile.id);
                    close_dialog(ui, state);
                    persist(ui, state);
                    refresh_library(ui, state);
                }
                Err(e) => set_dialog_error(ui, state, &format!("{e}")),
            }
        }
        DialogKind::RenameProfile | DialogKind::ManageProfile => {
            if name.is_empty() {
                set_dialog_error(ui, state, "Give the profile a name first.");
                return;
            }
            let Some(id) = state.dialog.target_id.clone() else {
                close_dialog(ui, state);
                return;
            };
            match state.lib.update_profile(&id, &name, &desc) {
                Ok(()) => {
                    close_dialog(ui, state);
                    persist(ui, state);
                    refresh_all(ui, state);
                }
                Err(e) => set_dialog_error(ui, state, &format!("{e}")),
            }
        }
        DialogKind::DeleteProfile => {
            let Some(id) = state.dialog.target_id.clone() else {
                close_dialog(ui, state);
                return;
            };
            match state.lib.delete_profile(&id) {
                Ok(()) => {
                    close_dialog(ui, state);
                    persist(ui, state);
                    show_info(
                        ui,
                        state,
                        "Profile deleted. Its items were moved, not removed.",
                    );
                    refresh_all(ui, state);
                }
                Err(e) => set_dialog_error(ui, state, &format!("{e}")),
            }
        }
        _ => {}
    }
}

// ---------------------------------------------------------------------
// Detail actions
// ---------------------------------------------------------------------

pub fn primary_action(ui: &AppWindow, state: &mut AppState) {
    let Some(entry_id) = state.detail_id.clone() else {
        return;
    };
    if state.removing_id.as_deref() == Some(entry_id.as_str()) {
        return;
    }
    // A limit typed but not yet committed (field still focused) must
    // be validated/applied now, never silently play with the old one.
    let cpu = ui.get_sb_cpu().to_string();
    let mem = ui.get_sb_mem().to_string();
    if vaultplay_core::validate_limits(cpu.trim(), mem.trim()).is_err() {
        sb_limits_commit(ui, state, &cpu, &mem);
        show_execution_error(ui, state, &entry_id, "fix the CPU/RAM limit before playing");
        return;
    }
    sb_limits_commit(ui, state, &cpu, &mem);
    let launch_args = ui.get_sb_launch_args().to_string();
    let install_args = ui.get_sb_install_args().to_string();
    if !sb_args_commit(ui, state, &launch_args, &install_args) {
        show_execution_error(
            ui,
            state,
            &entry_id,
            "fix the launch arguments before playing",
        );
        return;
    }
    let resolution = ui.get_sb_window_resolution().to_string();
    let frame_rate = ui.get_sb_frame_rate().to_string();
    if !sb_compat_text_commit(ui, state, &resolution, &frame_rate) {
        show_execution_error(
            ui,
            state,
            &entry_id,
            "fix the compatibility settings before playing",
        );
        return;
    }
    let Some(entry) = state.lib.get(&entry_id).cloned() else {
        return;
    };
    let kind = if state.lib.playable(&entry) {
        RunKind::Play
    } else {
        RunKind::Install
    };
    crate::runner::start_run(ui, state, &entry_id, kind);
}

pub fn detect_clicked(ui: &AppWindow, state: &mut AppState) {
    if let Some(entry_id) = state.detail_id.clone() {
        if state.removing_id.as_deref() == Some(entry_id.as_str()) {
            return;
        }
        detect_flow(ui, state, &entry_id);
    }
}

/// Shared 0/1/N detection handling for manual Detect and post-install.
pub fn detect_flow(ui: &AppWindow, state: &mut AppState, entry_id: &str) {
    let Some(entry) = state.lib.get(entry_id).cloned() else {
        return;
    };
    let report = state.lib.detect_installed_report(&entry);
    let candidates = report.candidates;
    if report.truncated {
        show_execution_error(
            ui,
            state,
            entry_id,
            "the executable scan was truncated (too many files or an unreadable folder), so detection may be incomplete; use Browse if the game is not listed",
        );
    }
    if let Err(e) = state.lib.update_snapshot(entry_id) {
        show_execution_error(
            ui,
            state,
            entry_id,
            &format!("could not update the install snapshot: {e}"),
        );
    }
    match candidates.len() {
        0 => {
            open_dialog_queued(
                ui,
                state,
                DialogState {
                    kind: DialogKind::Chooser,
                    title: "No executable found".to_string(),
                    body: format!(
                        "VaultPlay could not find a game executable inside the isolated profile of {}. If the setup installed somewhere custom, browse to the executable yourself.",
                        entry.name
                    ),
                    confirm_label: "Use selected".to_string(),
                    target_id: Some(entry_id.to_string()),
                    candidates,
                    ..DialogState::default()
                },
            );
        }
        1 => {
            let candidate = candidates.into_iter().next().expect("one candidate");
            apply_installed(ui, state, entry_id, candidate.host_path.clone());
        }
        _ => {
            open_dialog_queued(
                ui,
                state,
                DialogState {
                    kind: DialogKind::Chooser,
                    title: "Which executable is the game?".to_string(),
                    body: "Several new executables appeared during install. Pick the one VaultPlay should launch.".to_string(),
                    confirm_label: "Use selected".to_string(),
                    target_id: Some(entry_id.to_string()),
                    candidates,
                    ..DialogState::default()
                },
            );
        }
    }
}

pub fn apply_installed(ui: &AppWindow, state: &mut AppState, entry_id: &str, installed: PathBuf) {
    // A setup entry still named after its source setup folder takes the
    // installed game's name (Program Files folder / executable stem).
    // A custom Add-dialog name is preserved.
    let display_name = state.lib.get(entry_id).and_then(|entry| {
        util::installed_name_replaces_source(
            &entry.kind,
            &entry.name,
            std::path::Path::new(&entry.source_exe),
        )
        .then(|| util::derive_installed_name(&installed))
    });
    match state
        .lib
        .set_installed_exe_with_name(entry_id, Some(installed), display_name.as_deref())
    {
        Ok(()) => {
            if let Err(e) = state.lib.update_snapshot(entry_id) {
                show_execution_error(
                    ui,
                    state,
                    entry_id,
                    &format!("could not update the install snapshot: {e}"),
                );
            }
            persist(ui, state);
            show_info(ui, state, "Executable saved. The game is ready to play.");
            refresh_all(ui, state);
        }
        Err(e) => {
            show_execution_error(
                ui,
                state,
                entry_id,
                &format!("could not save the executable: {e}"),
            );
            let _ = state.lib.reload();
            refresh_all(ui, state);
        }
    }
}

pub fn browse_exe(_ui: &AppWindow, state: &mut AppState) {
    let Some(entry_id) = state.detail_id.clone() else {
        return;
    };
    if state.removing_id.as_deref() == Some(entry_id.as_str()) {
        return;
    }
    // The chooser (if open) stays open behind the file picker; picking
    // a file applies it and closes the chooser, cancelling returns to it.
    let start_dir = state.lib.get(&entry_id).map(|entry| {
        let installed = state.lib.valid_installed(entry);
        util::installed_browse_start_dir(&state.lib.profile_dir(entry), installed.as_deref())
    });
    std::thread::spawn(move || {
        let mut dialog = rfd::FileDialog::new()
            .set_title("Choose the game executable (inside the isolated profile)");
        if let Some(dir) = start_dir {
            dialog = dialog.set_directory(dir);
        }
        let picked = dialog
            .add_filter("Windows executable", &["exe"])
            .pick_file();
        if let Some(path) = picked {
            let _ = slint::invoke_from_event_loop(move || {
                with_app(move |ui, state| {
                    let was_chooser = state.dialog.kind == DialogKind::Chooser;
                    apply_installed(ui, state, &entry_id, path);
                    if was_chooser {
                        close_dialog(ui, state);
                    }
                });
            });
        }
    });
}

pub fn clear_installed(ui: &AppWindow, state: &mut AppState) {
    let Some(entry_id) = state.detail_id.clone() else {
        return;
    };
    if state.removing_id.as_deref() == Some(entry_id.as_str()) || state.running.is_some() {
        return;
    }
    match state.lib.set_installed_exe(&entry_id, None) {
        Ok(()) => {
            persist(ui, state);
            show_info(
                ui,
                state,
                "Installed executable cleared. Run Detect or Browse to set it again.",
            );
            refresh_all(ui, state);
        }
        Err(e) => show_error(ui, state, &format!("{e}")),
    }
}

pub fn change_cover(_ui: &AppWindow, state: &mut AppState) {
    let Some(entry_id) = state.detail_id.clone() else {
        return;
    };
    if state.removing_id.as_deref() == Some(entry_id.as_str()) {
        return;
    }
    std::thread::spawn(move || {
        let picked = rfd::FileDialog::new()
            .set_title("Choose cover art")
            .add_filter("Image", &["png", "jpg", "jpeg", "webp", "ico"])
            .pick_file();
        let Some(path) = picked else {
            return;
        };
        let ext = path
            .extension()
            .map(|e| e.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_else(|| "png".to_string());
        if !util::is_supported_cover_ext(&ext) {
            let _ = slint::invoke_from_event_loop(move || {
                with_app(|ui, state| {
                    show_error(ui, state, "cover must be a PNG, JPEG, WebP or ICO image")
                });
            });
            return;
        }
        let result = std::fs::File::open(&path).and_then(|f| {
            use std::io::Read;
            let mut buf = Vec::new();
            f.take(16 * 1024 * 1024).read_to_end(&mut buf)?;
            Ok(buf)
        });
        let _ = slint::invoke_from_event_loop(move || {
            with_app(move |ui, state| match result {
                Ok(bytes) if !bytes.is_empty() => {
                    match state.lib.store_cover(&entry_id, &bytes, &ext) {
                        Ok(_) => {
                            invalidate_cover(state, &entry_id);
                            persist(ui, state);
                            refresh_all(ui, state);
                        }
                        Err(e) => show_error(ui, state, &format!("could not save the cover: {e}")),
                    }
                }
                Ok(_) => show_error(ui, state, "that image file is empty"),
                Err(e) => show_error(ui, state, &format!("could not read the image: {e}")),
            });
        });
    });
}

pub fn remove_game_clicked(ui: &AppWindow, state: &mut AppState) {
    let Some(entry_id) = state.detail_id.clone() else {
        return;
    };
    let Some(entry) = state.lib.get(&entry_id).cloned() else {
        return;
    };
    if state.removing_id.is_some() {
        show_error(ui, state, "another removal is already in progress");
        return;
    }
    if state
        .running
        .as_ref()
        .map(|r| r.entry_id == entry_id)
        .unwrap_or(false)
    {
        show_error(ui, state, "stop the game before removing it");
        return;
    }
    open_dialog(
        ui,
        state,
        DialogState {
            kind: DialogKind::RemoveGame,
            title: format!("Remove {}?", entry.name),
            body: "This deletes the isolated profile, including the installed game, saves and settings inside it, and removes the entry from your library. The original executable folder is not touched. This cannot be undone.".to_string(),
            confirm_label: "Remove".to_string(),
            danger: true,
            target_id: Some(entry_id),
            ..DialogState::default()
        },
    );
}

fn confirm_remove(ui: &AppWindow, state: &mut AppState) {
    let Some(entry_id) = state.dialog.target_id.clone() else {
        close_dialog(ui, state);
        return;
    };
    let Some(entry) = state.lib.get(&entry_id).cloned() else {
        close_dialog(ui, state);
        return;
    };
    // Lock the entry for the whole async removal: Detail actions for
    // it stay disabled until the profile is really gone (or failed).
    state.removing_id = Some(entry_id.clone());
    let base = state.base.clone();
    let sandbox_profile = entry.profile.clone();
    show_info(ui, state, &format!("Removing {}…", entry.name));
    refresh_detail(ui, state, false);
    refresh_library(ui, state);
    close_dialog(ui, state);
    // Executor first (it refuses while the scope is running), library
    // entry only after the isolated profile is really gone.
    std::thread::spawn(move || {
        let result = (|| -> Result<(), String> {
            let scopes = vaultplay_exec::running_scopes(&sandbox_profile)
                .map_err(|e| format!("could not check whether it is running: {e}"))?;
            if !scopes.is_empty() {
                return Err(format!(
                    "the isolated profile is still running ({})",
                    scopes.join(", ")
                ));
            }
            vaultplay_exec::remove_profile(&base, &sandbox_profile).map_err(|e| format!("{e}"))
        })();
        let _ = slint::invoke_from_event_loop(move || {
            with_app(move |ui, state| {
                state.removing_id = None;
                match result {
                    Ok(()) => match state.lib.remove(&entry_id) {
                        Ok(_removed) => {
                            state.logs.remove(&entry_id);
                            state.detail_id = None;
                            state.page = 0;
                            ui.set_page(0);
                            persist(ui, state);
                            show_info(ui, state, "Game removed.");
                            refresh_library(ui, state);
                        }
                        Err(e) => {
                            show_error(
                            ui,
                            state,
                            &format!(
                                "isolated profile deleted, but the library entry could not be removed: {e}"
                            ),
                        );
                            let _ = state.lib.reload();
                            refresh_all(ui, state);
                        }
                    },
                    Err(e) => {
                        show_error(ui, state, &format!("could not remove the game: {e}"));
                        refresh_all(ui, state);
                    }
                }
            });
        });
    });
}

// ---------------------------------------------------------------------
// Per-game sandbox panel and settings
// ---------------------------------------------------------------------

pub fn sb_profile_changed(ui: &AppWindow, state: &mut AppState, index: i32) {
    if state.removing_id.is_some() && state.removing_id == state.detail_id {
        refresh_detail(ui, state, false);
        return;
    }
    let (Some(entry_id), Some(profile)) = (
        state.detail_id.clone(),
        state.lib.profiles.get(index.max(0) as usize).cloned(),
    ) else {
        return;
    };
    if let Some(entry) = state.lib.get_mut(&entry_id) {
        entry.sandbox_profile = profile.id.clone();
    }
    persist(ui, state);
    refresh_library(ui, state);
    refresh_detail(ui, state, false);
}

pub fn sb_category_changed(ui: &AppWindow, state: &mut AppState, index: i32) {
    if state.removing_id.is_some() && state.removing_id == state.detail_id {
        refresh_detail(ui, state, false);
        return;
    }
    let (Some(entry_id), Some(category)) = (
        state.detail_id.clone(),
        category_names().get(index.max(0) as usize).cloned(),
    ) else {
        return;
    };
    if let Some(entry) = state.lib.get_mut(&entry_id) {
        entry.category = category;
    }
    persist(ui, state);
    refresh_library(ui, state);
    refresh_detail(ui, state, false);
}

fn multiplayer_target_id(state: &AppState) -> Option<String> {
    if state.page == 3 {
        state
            .mp_entry_id
            .clone()
            .or_else(|| state.detail_id.clone())
    } else {
        state.detail_id.clone()
    }
}

fn refresh_multiplayer_target(ui: &AppWindow, state: &mut AppState) {
    if state.page == 3 {
        refresh_multiplayer(ui, state, false);
    } else if state.page == 1 {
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
            entry.net = false;
            entry.network_mode = "off".to_string();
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
    if state.room_session.is_some() || state.room_busy {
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
        entry.net = true;
        entry.network_mode = "room".to_string();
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
fn start_room_session(
    ui: &AppWindow,
    state: &mut AppState,
    entry_id: String,
    invite: vaultplay_core::RoomInvite,
    role: vaultplay_exec::room::RoomRole,
) {
    state.room_busy = true;
    state.room_entry_id = Some(entry_id.clone());
    state.room_invite = Some(invite.clone());
    state.room_role = Some(role);
    state.mp_room_invite = invite.code();
    state.room_status = "Starting room (provisioning EasyTier if needed)…".to_string();
    state.room_last_state.clear();
    state.room_log_lines = 0;
    state.invite_copied_at = None;
    sync_room_ui(ui, state);
    let base = state.base.clone();
    std::thread::spawn(move || {
        let config = vaultplay_exec::room::RoomConfig::new(base, invite, role);
        let mut progress = |_message: &str| {};
        let result =
            vaultplay_exec::room::start_room(config, &mut progress).map_err(|e| e.to_string());
        let _ = slint::invoke_from_event_loop(move || {
            with_app(move |ui, state| {
                state.room_busy = false;
                match result {
                    Ok(session) => {
                        let snapshot = session.snapshot();
                        state.room_session = Some(session);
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
                        state.room_status = format!("Room failed to start: {error}");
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
        .room_invite
        .as_ref()
        .map(|invite| invite.code())
        .unwrap_or_else(|| state.mp_room_invite.trim().to_string());
    if invite.is_empty() {
        show_error(ui, state, "No room invite to copy yet.");
        return;
    }
    if state.clipboard.is_none() {
        match arboard::Clipboard::new() {
            Ok(clipboard) => state.clipboard = Some(clipboard),
            Err(e) => {
                show_error(ui, state, &format!("Could not open the clipboard: {e}"));
                return;
            }
        }
    }
    let result = state
        .clipboard
        .as_mut()
        .expect("clipboard initialized above")
        .set_text(invite);
    match result {
        Ok(()) => {
            state.invite_copied_at = Some(Instant::now());
            sync_room_ui(ui, state);
            show_info(ui, state, "Invite copied to clipboard.");
        }
        Err(e) => {
            state.clipboard = None;
            state.invite_copied_at = None;
            sync_room_ui(ui, state);
            show_error(ui, state, &format!("Could not copy the invite: {e}"));
        }
    }
}

/// Debug screenshot fixture: show Game Servers with a room online
/// without starting sidecars or minting a real invite.
#[cfg(debug_assertions)]
pub fn snapshot_room_online(ui: &AppWindow, state: &mut AppState) {
    state.mp_room_invite =
        "vaultplay://room/vaultplay-example/0123456789abcdef?host=10.144.144.1&ports=9999"
            .to_string();
    state.room_busy = true;
    state.room_status =
        "Room waiting for peers as host at 10.144.144.1 (TUN). Peers: none yet.".to_string();
    sync_room_ui(ui, state);
}

pub fn sb_close_room(ui: &AppWindow, state: &mut AppState) {
    if let Some(session) = state.room_session.take() {
        session.stop();
    }
    if let Some(entry_id) = state.room_entry_id.take() {
        if let Some(entry) = state.lib.get_mut(&entry_id) {
            if entry.network_mode == "room" {
                entry.network_mode = "lan".to_string();
            }
        }
        persist(ui, state);
    }
    state.room_invite = None;
    state.room_role = None;
    state.mp_room_invite.clear();
    state.invite_copied_at = None;
    state.room_status = "Room closed. The invite code no longer works.".to_string();
    state.room_last_state.clear();
    sync_room_ui(ui, state);
    refresh_multiplayer_target(ui, state);
    show_info(ui, state, "Room closed.");
}

/// One-time polkit grant (CAP_NET_ADMIN + CAP_NET_RAW). After a
/// successful grant, a degraded no-TUN room restarts itself with
/// the same invite so the code players already have keeps working.
pub fn sb_room_grant(ui: &AppWindow, state: &mut AppState) {
    if state.room_busy {
        return;
    }
    state.room_busy = true;
    state.room_status = "Waiting for the system permission prompt…".to_string();
    sync_room_ui(ui, state);
    let base = state.base.clone();
    std::thread::spawn(move || {
        let mut progress = |_message: &str| {};
        let result = vaultplay_exec::room::ensure_easytier(&base, &mut progress)
            .and_then(|_| vaultplay_exec::room::grant_room_capabilities(&base))
            .map_err(|e| e.to_string());
        let _ = slint::invoke_from_event_loop(move || {
            with_app(move |ui, state| {
                state.room_busy = false;
                match result {
                    Ok(()) => {
                        show_info(
                            ui,
                            state,
                            "Room permission granted (TUN + broadcast capture).",
                        );
                        let restart = match (
                            state.room_session.take(),
                            state.room_entry_id.clone(),
                            state.room_invite.clone(),
                            state.room_role,
                        ) {
                            (Some(session), Some(entry_id), Some(invite), Some(role)) => {
                                session.stop();
                                Some((entry_id, invite, role))
                            }
                            (session, _, _, _) => {
                                state.room_session = session;
                                None
                            }
                        };
                        if let Some((entry_id, invite, role)) = restart {
                            start_room_session(ui, state, entry_id, invite, role);
                            return;
                        }
                    }
                    Err(error) => {
                        state.room_status = format!("Permission not granted: {error}");
                        show_error(ui, state, &format!("Permission not granted: {error}"));
                    }
                }
                sync_room_ui(ui, state);
            });
        });
    });
}

fn sync_room_ui(ui: &AppWindow, state: &AppState) {
    ui.set_mp_room_invite(state.mp_room_invite.clone().into());
    ui.set_sb_room_invite(state.mp_room_invite.clone().into());
    ui.set_mp_room_status(state.room_status.clone().into());
    ui.set_mp_room_active(state.room_session.is_some() || state.room_busy);
    ui.set_mp_invite_copied(state.invite_copied_at.is_some());
}

/// Called from the 500ms UI timer: reflect sidecar state, peers
/// and log lines into the Game Servers page and the game log.
pub fn room_tick(ui: &AppWindow, state: &mut AppState) {
    let Some(session) = state.room_session.clone() else {
        return;
    };
    let snapshot = session.snapshot();
    if snapshot.log_tail.len() > state.room_log_lines {
        if let Some(entry_id) = state.room_entry_id.clone() {
            let lines: Vec<String> = snapshot
                .log_tail
                .iter()
                .skip(state.room_log_lines)
                .cloned()
                .collect();
            append_game_log(ui, state, &entry_id, &lines);
        }
        state.room_log_lines = snapshot.log_tail.len();
    }
    let peers: Vec<String> = snapshot
        .peers
        .iter()
        .filter(|peer| {
            !peer.is_local() && peer.ipv4.map(vaultplay_core::is_room_ip).unwrap_or(false)
        })
        .map(|peer| {
            format!(
                "{} {} ({} ms)",
                peer.hostname,
                peer.ipv4.map(|ip| ip.to_string()).unwrap_or_default(),
                peer.lat_ms
            )
        })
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
    if status != state.room_status {
        state.room_status = status;
        sync_room_ui(ui, state);
    }
    let state_label = snapshot.state.label();
    if state_label != state.room_last_state {
        if state_label == "connected" {
            show_info(ui, state, "Room connected: a peer joined the room LAN.");
        } else if state_label.starts_with("failed") {
            show_error(ui, state, &format!("Room {state_label}"));
        }
        state.room_last_state = state_label;
    }
}

// ---------------------------------------------------------------------
// Multiplayer page: detected input devices, per-instance assignment
// and screen layout. No device path is ever typed by the user.
// ---------------------------------------------------------------------

fn mp_entries(state: &AppState) -> Vec<Entry> {
    let mut entries = state.lib.entries.clone();
    entries.sort_by(|a, b| {
        a.name
            .to_ascii_lowercase()
            .cmp(&b.name.to_ascii_lowercase())
            .then_with(|| a.id.cmp(&b.id))
    });
    entries
}

fn mp_normalized(entry: &Entry) -> Entry {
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
    if detect || state.mp_devices.is_empty() {
        state.mp_devices = vaultplay_core::detect_input_devices();
    }
    let entries = mp_entries(state);
    let names: Vec<slint::SharedString> = entries.iter().map(|e| e.name.clone().into()).collect();
    state.mp_game_names_model.set_vec(names);
    if state
        .mp_entry_id
        .as_ref()
        .map(|id| !entries.iter().any(|e| &e.id == id))
        .unwrap_or(true)
    {
        state.mp_entry_id = state
            .detail_id
            .clone()
            .filter(|id| entries.iter().any(|e| &e.id == id))
            .or_else(|| {
                state
                    .selected_id
                    .clone()
                    .filter(|id| entries.iter().any(|e| &e.id == id))
            })
            .or_else(|| entries.first().map(|e| e.id.clone()));
    }
    let Some(entry_id) = state.mp_entry_id.clone() else {
        ui.set_mp_has_game(false);
        ui.set_mp_game_index(0);
        ui.set_mp_devices(ModelRc::from(state.mp_devices_model.clone()));
        state.mp_devices_model.set_vec(Vec::new());
        state.mp_slot_rows_model.set_vec(Vec::new());
        state.mp_layouts_model.set_vec(Vec::new());
        ui.set_mp_device_count(state.mp_devices.len() as i32);
        return;
    };
    let index = entries.iter().position(|e| e.id == entry_id).unwrap_or(0);
    ui.set_mp_game_index(index as i32);
    let Some(raw_entry) = entries.get(index).cloned() else {
        ui.set_mp_has_game(false);
        return;
    };
    let entry = mp_normalized(&raw_entry);
    state.mp_selected_instance = state
        .mp_selected_instance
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
    ui.set_mp_room_invite(state.mp_room_invite.clone().into());
    ui.set_mp_invite_copied(state.invite_copied_at.is_some());
    ui.set_mp_device_count(state.mp_devices.len() as i32);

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
    state.mp_layouts_model.set_vec(layouts);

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
    let mut cards: Vec<vaultplay_core::InputDevice> = state.mp_devices.clone();
    for assigned in &entry.instance_inputs {
        for token in assigned {
            if vaultplay_core::is_physical_input_token(token)
                && !cards.iter().any(|card| &card.id == token)
            {
                cards.push(vaultplay_core::input_device_card(token, &state.mp_devices));
            }
        }
    }
    let selected_name = state
        .mp_selected_device
        .as_ref()
        .and_then(|token| cards.iter().find(|card| &card.id == token))
        .map(|card| card.name.clone())
        .unwrap_or_default();
    if selected_name.is_empty() {
        state.mp_selected_device = None;
    }
    ui.set_mp_selected_device(selected_name.into());
    state.mp_devices_model.set_vec(
        cards
            .iter()
            .map(|card| InputDeviceItem {
                id: card.id.clone().into(),
                name: card.name.clone().into(),
                kind: card.kind.as_str().into(),
                detail: card.detail.clone().into(),
                assigned_instance: assigned_instance(&card.id),
                selected: state.mp_selected_device.as_deref() == Some(card.id.as_str()),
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
                                    vaultplay_core::input_device_card(token, &state.mp_devices);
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
                    selected: state.mp_selected_instance == index,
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
    state.mp_slot_rows_model.set_vec(slot_rows);
}

fn mp_mutate(ui: &AppWindow, state: &mut AppState, mutate: impl FnOnce(&mut Entry)) {
    let Some(entry_id) = state.mp_entry_id.clone() else {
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
        state.mp_entry_id = Some(entry.id.clone());
        state.mp_selected_instance = 0;
        state.mp_selected_device = None;
        if state.room_session.is_none() && !state.room_busy {
            state.mp_room_invite.clear();
            state.invite_copied_at = None;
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
            state.mp_devices.len()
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
    if state.mp_selected_device.as_deref() == Some(token) {
        state.mp_selected_device = None;
    } else if vaultplay_core::valid_input_token(token) {
        state.mp_selected_device = Some(token.to_string());
    }
    refresh_multiplayer(ui, state, false);
}

pub fn mp_device_unassign(ui: &AppWindow, state: &mut AppState, token: &str) {
    let token = token.to_string();
    if state.mp_selected_device.as_deref() == Some(token.as_str()) {
        state.mp_selected_device = None;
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
    state.mp_selected_instance = index as usize;
    if let Some(token) = state.mp_selected_device.take() {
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
    state.mp_selected_instance = index as usize;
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
    state.mp_selected_instance = instance;
    state.mp_selected_device = None;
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
    if let Some(entry_id) = state.mp_entry_id.clone() {
        open_detail(ui, state, &entry_id);
    }
}

/// Multiplayer configuration lives in a popup on the game page;
/// Game Servers is only for finding/joining/hosting sessions.
pub fn mp_configure(ui: &AppWindow, state: &mut AppState) {
    if let Some(entry_id) = state.detail_id.clone() {
        state.mp_entry_id = Some(entry_id);
    }
    state.mp_popup_open = true;
    ui.set_mp_popup_open(true);
    refresh_multiplayer(ui, state, true);
}

pub fn mp_popup_close(ui: &AppWindow, state: &mut AppState) {
    state.mp_popup_open = false;
    ui.set_mp_popup_open(false);
}

/// Host cedes an instance to a remote player (or takes it back).
/// Local input assignment for a remote slot is cleared and refused.
pub fn mp_slot_remote(ui: &AppWindow, state: &mut AppState, index: i32) {
    if index < 0 {
        return;
    }
    let instance = index as usize;
    state.mp_selected_instance = instance;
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
            state.gs_join_status = format!("Invalid invite: {error}");
            ui.set_gs_join_status(state.gs_join_status.clone().into());
            return;
        }
    };
    if mode == 1 {
        // Instance ceded by the host is the future remote-streaming
        // slice (docs/remote-multiplayer.md); never pretend it runs.
        state.gs_join_status = "Invite valid, but playing on an instance ceded by the host is not implemented yet (remote streaming is a future slice). Choose \"My own local instance\" to join the room LAN from this computer.".to_string();
        ui.set_gs_join_status(state.gs_join_status.clone().into());
        return;
    }
    let Some(entry_id) = multiplayer_target_id(state) else {
        state.gs_join_status = "Add a game first, then join with it.".to_string();
        ui.set_gs_join_status(state.gs_join_status.clone().into());
        return;
    };
    if state.room_session.is_some() || state.room_busy {
        state.gs_join_status =
            "A room is already open; close it before joining another.".to_string();
        ui.set_gs_join_status(state.gs_join_status.clone().into());
        return;
    }
    if let Some(entry) = state.lib.get_mut(&entry_id) {
        entry.net = true;
        entry.network_mode = "room".to_string();
    }
    persist(ui, state);
    state.gs_join_status = format!(
        "Joining room {} as guest; host is at {}. Configure instances and input in the game's Multiplayer popup, then Play.",
        parsed.network_name, parsed.host_ipv4
    );
    ui.set_gs_join_status(state.gs_join_status.clone().into());
    start_room_session(
        ui,
        state,
        entry_id,
        parsed,
        vaultplay_exec::room::RoomRole::Guest,
    );
}

pub fn sb_compat_changed(
    ui: &AppWindow,
    state: &mut AppState,
    renderer_index: i32,
    window_index: i32,
    gpu_index: i32,
) {
    let Some(entry_id) = state.detail_id.clone() else {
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
    let Some(entry_id) = state.detail_id.clone() else {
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
    let Some(entry_id) = state.detail_id.clone() else {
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
            .sb_proton_dirs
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
    let Some(entry_id) = state.detail_id.clone() else {
        return;
    };
    if state.removing_id.as_deref() == Some(entry_id.as_str()) {
        refresh_detail(ui, state, false);
        return;
    }
    let has_integrated = vaultplay_core::detect_gpus()
        .iter()
        .any(|gpu| !gpu.discrete);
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
    let Some(entry_id) = state.detail_id.clone() else {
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

fn set_limit_errors(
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
    let Some(entry_id) = state.detail_id.clone() else {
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
    if on && !state.lib.settings.net {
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
    state.lib.settings.net = on;
    persist(ui, state);
    refresh_settings(ui, state, false);
}

pub fn steam_toggled(ui: &AppWindow, state: &mut AppState, on: bool) {
    state.lib.settings.steam_covers = on;
    persist(ui, state);
    refresh_settings(ui, state, false);
    if on {
        state.steam_failed.clear();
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
    if state.lib.settings.cpu == cpu && state.lib.settings.mem == mem {
        return;
    }
    state.lib.settings.cpu = cpu;
    state.lib.settings.mem = mem;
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
    include_str!("../../../CHANGELOG.md")
}

fn changelog_blocks(markdown: &str) -> Vec<ChangelogBlockItem> {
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
        .changelog_model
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

fn update_status_text(state: &AppState) -> String {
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
    state.lib.settings.update_checks = on;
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

fn proton_found(state: &AppState) -> bool {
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
                        state.lib.settings.proton_onboarding_dismissed = true;
                        persist(ui, state);
                        show_info(ui, state, "Proton is ready.");
                        close_dialog(ui, state);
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
                            state.lib.settings.proton_dir =
                                Some(found.to_string_lossy().into_owned());
                            state.lib.settings.proton_onboarding_dismissed = true;
                            state.proton_status = format!("Using Proton: {}", found.display());
                            persist(ui, state);
                            show_info(ui, state, "Proton folder saved.");
                            close_dialog(ui, state);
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
    state.lib.settings.proton_dir = None;
    state.proton_status = "Using automatic Proton discovery.".to_string();
    persist(ui, state);
    refresh_settings(ui, state, false);
    doctor_refresh(ui, state);
}

pub fn maybe_proton_onboarding(ui: &AppWindow, state: &mut AppState) {
    if state.lib.entries.is_empty()
        && !state.lib.settings.proton_onboarding_dismissed
        && !state.doctor.is_empty()
        && !proton_found(state)
        && state.dialog.kind == DialogKind::None
    {
        proton_setup_clicked(ui, state);
    }
}

#[cfg(debug_assertions)]
pub fn open_import_preview_snapshot(
    ui: &AppWindow,
    state: &mut AppState,
    report: vaultplay_core::ImportReport,
) {
    open_import_preview(ui, state, "Import games", report)
}

fn open_import_preview(
    ui: &AppWindow,
    state: &mut AppState,
    title: &str,
    report: vaultplay_core::ImportReport,
) {
    let existing: HashSet<String> = state
        .lib
        .entries
        .iter()
        .map(|e| e.source_exe.clone())
        .collect();
    let candidates: Vec<ImportCandidate> = report
        .candidates
        .into_iter()
        .filter(|c| !existing.contains(&c.exe.to_string_lossy().into_owned()))
        .collect();
    if candidates.is_empty() {
        show_info(ui, state, "No new games were found to import.");
        return;
    }
    let selected: HashSet<usize> = (0..candidates.len()).collect();
    open_dialog(
        ui,
        state,
        DialogState {
            kind: DialogKind::ImportPreview,
            title: title.to_string(),
            body: format!(
                "Select the games to add. Each gets its own isolated profile; nothing runs during import.{}",
                if report.truncated {
                    " The scan hit a safety cap, so some games may be missing."
                } else {
                    ""
                }
            ),
            confirm_label: format!("Import {} games", candidates.len()),
            import_candidates: candidates,
            import_selected: selected,
            ..DialogState::default()
        },
    );
}

pub fn import_folder_clicked(ui: &AppWindow, state: &mut AppState) {
    if state.import_loading {
        return;
    }
    state.import_loading = true;
    refresh_settings(ui, state, false);
    std::thread::spawn(|| {
        let picked = rfd::FileDialog::new()
            .set_title("Import games from a folder")
            .pick_folder();
        let result = picked.map(|folder| vaultplay_core::scan_import_folder(&folder));
        let _ = slint::invoke_from_event_loop(move || {
            with_app(move |ui, state| {
                state.import_loading = false;
                match result {
                    Some(Ok(report)) => {
                        open_import_preview(ui, state, "Import from folder", report)
                    }
                    Some(Err(e)) => show_error(ui, state, &format!("import scan failed: {e}")),
                    None => {}
                }
                refresh_settings(ui, state, false);
            });
        });
    });
}

pub fn import_steam_clicked(ui: &AppWindow, state: &mut AppState) {
    if state.import_loading {
        return;
    }
    state.import_loading = true;
    refresh_settings(ui, state, false);
    let home = vaultplay_exec::HostEnv::from_env().home;
    std::thread::spawn(move || {
        let report = vaultplay_core::scan_steam_library(&home);
        let _ = slint::invoke_from_event_loop(move || {
            with_app(move |ui, state| {
                state.import_loading = false;
                open_import_preview(ui, state, "Import Steam games", report);
                refresh_settings(ui, state, false);
            });
        });
    });
}

pub fn import_item_toggled(ui: &AppWindow, state: &mut AppState, index: i32) {
    if index < 0 || index as usize >= state.dialog.import_candidates.len() {
        return;
    }
    let index = index as usize;
    if !state.dialog.import_selected.remove(&index) {
        state.dialog.import_selected.insert(index);
    }
    state.dialog.confirm_label = format!("Import {} games", state.dialog.import_selected.len());
    state.dialog.confirm_enabled = !state.dialog.import_selected.is_empty();
    refresh_dialog(ui, state);
    state.dlg_focus_slot = 8 + index as i32;
    state.dlg_focus_token = state.dlg_focus_token.wrapping_add(1);
    ui.set_dlg_focus_index(state.dlg_focus_slot);
    ui.set_dlg_focus_token(state.dlg_focus_token);
}

fn confirm_import(ui: &AppWindow, state: &mut AppState) {
    let selected: Vec<ImportCandidate> = state
        .dialog
        .import_candidates
        .iter()
        .enumerate()
        .filter(|(i, _)| state.dialog.import_selected.contains(i))
        .map(|(_, c)| c.clone())
        .collect();
    let mut added = 0usize;
    let mut skipped = Vec::new();
    for candidate in selected {
        let options = vaultplay_core::AddOptions {
            name: Some(candidate.name.clone()),
            sandbox_profile: Some(state.lib.active_profile.clone()),
            category: Some("Games".to_string()),
            confirmed_generic_parent: false,
        };
        match state.lib.add(&candidate.exe, options) {
            Ok(entry) => {
                if let Err(e) = vaultplay_exec::ensure_profile(&state.base, &entry.profile) {
                    skipped.push(format!("{}: {e}", candidate.name));
                } else {
                    added += 1;
                }
            }
            Err(e) => skipped.push(format!("{}: {e}", candidate.name)),
        }
    }
    persist(ui, state);
    close_dialog(ui, state);
    refresh_library(ui, state);
    if added > 0 {
        show_info(ui, state, &format!("Imported {added} game(s)."));
    }
    if !skipped.is_empty() {
        show_error(
            ui,
            state,
            &format!("Some imports were skipped: {}", skipped.join("; ")),
        );
    }
}

pub fn sb_args_edited(ui: &AppWindow, _state: &mut AppState, launch: &str, install: &str) {
    let error = vaultplay_core::parse_command_args(launch)
        .and_then(|_| vaultplay_core::parse_command_args(install))
        .err()
        .map(|e| e.to_string())
        .unwrap_or_default();
    ui.set_sb_args_error(error.into());
}

pub fn sb_args_commit(ui: &AppWindow, state: &mut AppState, launch: &str, install: &str) -> bool {
    let Some(entry_id) = state.detail_id.clone() else {
        return false;
    };
    let launch_args = match vaultplay_core::parse_command_args(launch) {
        Ok(args) => args,
        Err(e) => {
            ui.set_sb_args_error(e.to_string().into());
            return false;
        }
    };
    let install_args = match vaultplay_core::parse_command_args(install) {
        Ok(args) => args,
        Err(e) => {
            ui.set_sb_args_error(e.to_string().into());
            return false;
        }
    };
    ui.set_sb_args_error(String::new().into());
    ui.set_sb_launch_args(vaultplay_core::format_command_args(&launch_args).into());
    ui.set_sb_install_args(vaultplay_core::format_command_args(&install_args).into());
    let changed = state
        .lib
        .get(&entry_id)
        .map(|e| e.launch_args != launch_args || e.install_args != install_args)
        .unwrap_or(false);
    if changed {
        if let Some(entry) = state.lib.get_mut(&entry_id) {
            entry.launch_args = launch_args;
            entry.install_args = install_args;
        }
        if persist(ui, state) {
            ui.set_sb_saved(true);
            state.sb_saved_at = Some(Instant::now());
        }
    }
    true
}

fn confirm_dll_prompt(ui: &AppWindow, state: &mut AppState) {
    let Some(entry_id) = state.dialog.target_id.clone() else {
        close_dialog(ui, state);
        return;
    };
    let packages = state.dialog.dll_packages.clone();
    for package in &packages {
        state.dll_attempted.insert((entry_id.clone(), package.id));
    }
    close_dialog(ui, state);
    show_info(
        ui,
        state,
        "Downloading official Microsoft redistributable(s)…",
    );
    let base = state.base.clone();
    std::thread::spawn(move || {
        let result: std::result::Result<Vec<PathBuf>, String> = packages
            .iter()
            .map(|package| {
                vaultplay_core::download_dll_package(&base, package).map_err(|e| e.to_string())
            })
            .collect();
        let _ = slint::invoke_from_event_loop(move || {
            with_app(move |ui, state| match result {
                Ok(_) => {
                    state.dll_entry_id = Some(entry_id.clone());
                    state.dll_queue = packages.into_iter().map(|package| (package, 0)).collect();
                    crate::runner::start_next_redist(ui, state);
                }
                Err(e) => show_execution_error(
                    ui,
                    state,
                    &entry_id,
                    &format!("redistributable download failed: {e}"),
                ),
            });
        });
    });
}

// ---------------------------------------------------------------------
// Dialog dispatch
// ---------------------------------------------------------------------

pub fn dialog_confirm(ui: &AppWindow, state: &mut AppState) {
    match state.dialog.kind {
        DialogKind::Add => confirm_add(ui, state),
        DialogKind::NewProfile
        | DialogKind::RenameProfile
        | DialogKind::ManageProfile
        | DialogKind::DeleteProfile => confirm_profile_dialog(ui, state),
        DialogKind::RemoveGame => confirm_remove(ui, state),
        DialogKind::NetworkOn => {
            if let Some(entry_id) = state.dialog.target_id.clone() {
                if let Some(entry) = state.lib.get_mut(&entry_id) {
                    entry.net = true;
                    entry.network_mode = "lan".to_string();
                }
                persist(ui, state);
                refresh_multiplayer_target(ui, state);
                close_dialog(ui, state);
            } else {
                // Settings default (no target entry).
                state.lib.settings.net = true;
                state.lib.settings.network_mode = "lan".to_string();
                persist(ui, state);
                refresh_settings(ui, state, false);
                close_dialog(ui, state);
            }
        }
        DialogKind::WriteFolder => {
            if let Some(entry_id) = state.dialog.target_id.clone() {
                if let Some(entry) = state.lib.get_mut(&entry_id) {
                    entry.write_game_dir = true;
                }
                persist(ui, state);
                refresh_detail(ui, state, false);
            }
            close_dialog(ui, state);
        }
        DialogKind::GenericParent => {
            let target = state.dialog.target_id.clone();
            let pending = state.dialog.pending_run;
            close_dialog(ui, state);
            if let Some(entry_id) = target {
                match state.lib.confirm_generic_parent(&entry_id) {
                    Ok(()) => {
                        persist(ui, state);
                        if let Some(kind) = pending {
                            crate::runner::start_run(ui, state, &entry_id, kind);
                        }
                    }
                    Err(e) => show_execution_error(ui, state, &entry_id, &format!("{e}")),
                }
            }
        }
        DialogKind::Chooser => {
            let target = state.dialog.target_id.clone();
            let candidate = state
                .dialog
                .candidates
                .get(state.dialog.candidate_index)
                .cloned();
            if let (Some(entry_id), Some(candidate)) = (target, candidate) {
                apply_installed(ui, state, &entry_id, candidate.host_path.clone());
            }
            close_dialog(ui, state);
        }
        DialogKind::CloseRunning => {
            // Stop synchronously first; only quit once the sandbox is
            // actually down (or definitively killed).
            if crate::runner::stop_run_sync(ui, state) {
                state.close_confirmed = true;
                state.closing = true;
                close_dialog(ui, state);
                let _ = slint::quit_event_loop();
            } else {
                close_dialog(ui, state);
                if let Some(entry_id) = state.running.as_ref().map(|run| run.entry_id.clone()) {
                    show_execution_error(
                        ui,
                        state,
                        &entry_id,
                        "the sandbox did not stop, so VaultPlay stayed open",
                    );
                } else {
                    show_error(
                        ui,
                        state,
                        "the sandbox did not stop, so VaultPlay stayed open",
                    );
                }
            }
        }
        DialogKind::ImportPreview => confirm_import(ui, state),
        DialogKind::DllPrompt => confirm_dll_prompt(ui, state),
        DialogKind::Changelog => {
            state.lib.settings.last_seen_version = Some(env!("CARGO_PKG_VERSION").to_string());
            persist(ui, state);
            close_dialog(ui, state);
        }
        DialogKind::ProtonSetup => close_dialog(ui, state),
        DialogKind::Message | DialogKind::About | DialogKind::ProfileMenu | DialogKind::None => {
            close_dialog(ui, state)
        }
    }
}

pub fn dialog_cancel(ui: &AppWindow, state: &mut AppState) {
    if state.dialog.kind == DialogKind::ProtonSetup {
        state.lib.settings.proton_onboarding_dismissed = true;
        persist(ui, state);
    }
    if state.dialog.kind == DialogKind::Changelog {
        state.lib.settings.last_seen_version = Some(env!("CARGO_PKG_VERSION").to_string());
        persist(ui, state);
    }
    // close_dialog drains queued dialogs and the add queue for every
    // kind, and restores focus when nothing else opens.
    close_dialog(ui, state);
    if state.page == 1 {
        refresh_detail(ui, state, false);
    }
    if state.page == 2 {
        refresh_settings(ui, state, false);
    }
}

/// Enter key: confirms, except on destructive dialogs where Cancel is
/// the safe default.
pub fn dialog_enter(ui: &AppWindow, state: &mut AppState) {
    match state.dialog.kind {
        DialogKind::RemoveGame
        | DialogKind::DeleteProfile
        | DialogKind::CloseRunning
        | DialogKind::WriteFolder
        | DialogKind::NetworkOn
        | DialogKind::DllPrompt => dialog_cancel(ui, state),
        DialogKind::ProfileMenu | DialogKind::ProtonSetup => {}
        DialogKind::Add => {
            if state.dialog.warning.is_empty() || ui.get_dlg_ack() {
                dialog_confirm(ui, state);
            }
        }
        _ => dialog_confirm(ui, state),
    }
}

pub fn candidate_clicked(ui: &AppWindow, state: &mut AppState, index: i32) {
    if index >= 0 && (index as usize) < state.dialog.candidates.len() {
        state.dialog.candidate_index = index as usize;
        refresh_candidates(ui, state);
        // The model rebuild recreates the buttons; put focus back.
        state.dlg_focus_slot = 8 + index;
        state.dlg_focus_token = state.dlg_focus_token.wrapping_add(1);
        ui.set_dlg_focus_index(state.dlg_focus_slot);
        ui.set_dlg_focus_token(state.dlg_focus_token);
    }
}

pub fn about_clicked(ui: &AppWindow, state: &mut AppState) {
    open_dialog(
        ui,
        state,
        DialogState {
            kind: DialogKind::About,
            title: format!("VaultPlay {}", env!("CARGO_PKG_VERSION")),
            body: "An isolated game library for Linux. Games run in a per-game profile with your real home invisible; network and limits follow the defaults shown when you add each game.".to_string(),
            ..DialogState::default()
        },
    );
}

pub fn open_url(_ui: &AppWindow, _state: &mut AppState, url: &str) {
    // Only the fixed attribution link is ever passed here.
    if url == "https://slint.dev" {
        let _ = std::process::Command::new("xdg-open").arg(url).spawn();
    }
}
