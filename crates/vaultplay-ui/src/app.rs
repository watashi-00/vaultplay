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
use vaultplay_core::{Candidate, Entry, Library};
use vaultplay_exec::DoctorCheck;

use crate::util;
use crate::{AppWindow, CandidateItem, CardItem, CardRow, DoctorItem, ProfileItem, ProfileRow};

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
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RunKind {
    Install,
    Play,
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
    pub running: Option<RunState>,
    /// Per-game execution logs, keyed by entry id.
    pub logs: HashMap<String, util::LogBuffer>,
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
            running: None,
            logs: HashMap::new(),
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
    ui.set_sb_net(entry.net);
    ui.set_sb_write(entry.write_game_dir);
    if force_fields {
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
    // Kind last: the overlay (and its initial-focus elements) is only
    // created once every bound property already holds its final value.
    ui.set_dialog_kind(kind.as_i32());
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
    state.dlg_focus_slot =
        util::dialog_initial_slot(state.dialog.kind.as_i32(), state.dialog.candidates.len());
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
        state.dialog.candidates.len(),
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
        show_error(ui, state, "fix the CPU/RAM limit before playing");
        return;
    }
    sb_limits_commit(ui, state, &cpu, &mem);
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
        show_error(
            ui,
            state,
            "the executable scan was truncated (too many files or an unreadable folder), so detection may be incomplete; use Browse if the game is not listed",
        );
    }
    if let Err(e) = state.lib.update_snapshot(entry_id) {
        show_error(
            ui,
            state,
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
    match state.lib.set_installed_exe(entry_id, Some(installed)) {
        Ok(()) => {
            if let Err(e) = state.lib.update_snapshot(entry_id) {
                show_error(
                    ui,
                    state,
                    &format!("could not update the install snapshot: {e}"),
                );
            }
            persist(ui, state);
            show_info(ui, state, "Executable saved. The game is ready to play.");
            refresh_all(ui, state);
        }
        Err(e) => {
            show_error(ui, state, &format!("could not save the executable: {e}"));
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
    let start_dir = state.lib.get(&entry_id).map(|e| state.lib.profile_dir(e));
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

pub fn sb_net_toggled(ui: &AppWindow, state: &mut AppState, on: bool) {
    let Some(entry_id) = state.detail_id.clone() else {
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
        refresh_detail(ui, state, false);
    } else {
        if let Some(entry) = state.lib.get_mut(&entry_id) {
            entry.net = false;
        }
        persist(ui, state);
        if state.running.is_some() {
            show_info(ui, state, "Network off applies from the next run.");
        }
        refresh_detail(ui, state, false);
    }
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
                }
                persist(ui, state);
                refresh_detail(ui, state, false);
                close_dialog(ui, state);
            } else {
                // Settings default (no target entry).
                state.lib.settings.net = true;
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
                    Err(e) => show_error(ui, state, &format!("{e}")),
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
                show_error(
                    ui,
                    state,
                    "the sandbox did not stop, so VaultPlay stayed open",
                );
            }
        }
        DialogKind::Message | DialogKind::About | DialogKind::ProfileMenu | DialogKind::None => {
            close_dialog(ui, state)
        }
    }
}

pub fn dialog_cancel(ui: &AppWindow, state: &mut AppState) {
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
        | DialogKind::NetworkOn => dialog_cancel(ui, state),
        DialogKind::ProfileMenu => {}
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
