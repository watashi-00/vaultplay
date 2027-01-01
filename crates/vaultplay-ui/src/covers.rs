//! Cover pipeline: local cover first, then (only with the opt-in
//! setting on) a Steam lookup, then the embedded PE icon. Everything
//! runs off the UI thread; Steam concurrency is capped at 2 and no
//! lookup ever happens while the opt-in is off.

use std::io::Read;

use crate::app::{
    cached_local_cover, invalidate_cover, persist, refresh_entry, show_error, with_app, AppState,
};

const STEAM_CONCURRENCY: usize = 2;
/// Icon extraction reads up to 64 MiB of PE per game; bound the
/// threads like Steam lookups instead of spawning one per entry.
const ICON_CONCURRENCY: usize = 2;
const STEAM_FETCH_CAP: usize = 8 * 1024 * 1024;
const PE_READ_CAP: u64 = 64 * 1024 * 1024;

/// Start cover work for entries that have no usable local cover.
/// Called after library refreshes; cheap when nothing is missing.
pub fn pump_covers(state: &mut AppState) {
    let steam_on = state.lib.settings().steam_covers;
    let mut steam_jobs: Vec<(String, String)> = Vec::new(); // (id, name)
    let mut icon_jobs: Vec<(String, std::path::PathBuf)> = Vec::new();

    // Cloned: cached_local_cover needs &mut state for its cache.
    for entry in state.lib.entries().to_vec() {
        let entry = &entry;
        if state.covers.inflight.contains(&entry.id) {
            continue;
        }
        let has_local =
            cached_local_cover(state, entry).is_some() && !state.covers.broken.contains(&entry.id);
        if has_local {
            continue;
        }
        if steam_on
            && !state.covers.steam_failed.contains(&entry.id)
            && state.lib.steam_retry_due(&entry.id)
        {
            if state.covers.steam_inflight + steam_jobs.len() < STEAM_CONCURRENCY {
                steam_jobs.push((entry.id.clone(), entry.name.clone()));
            }
            // While a Steam lookup is pending for this entry, do not
            // pre-empt it with the PE icon.
            continue;
        }
        if !state.covers.icon_attempted.contains(&entry.id)
            && state.covers.icon_inflight + icon_jobs.len() < ICON_CONCURRENCY
        {
            icon_jobs.push((
                entry.id.clone(),
                std::path::PathBuf::from(&entry.source_exe),
            ));
        }
    }

    for (entry_id, name) in steam_jobs {
        state.covers.inflight.insert(entry_id.clone());
        state.covers.steam_inflight += 1;
        std::thread::spawn(move || {
            let result = vaultplay_core::find_steam_cover(&name, &|url| {
                vaultplay_core::fetch_url_capped(url, STEAM_FETCH_CAP)
            })
            .map_err(|e| format!("{e}"));
            let _ = slint::invoke_from_event_loop(move || {
                with_app(move |ui, state| {
                    state.covers.inflight.remove(&entry_id);
                    state.covers.steam_inflight = state.covers.steam_inflight.saturating_sub(1);
                    match result {
                        Ok(Some((bytes, _url))) => {
                            // Steam capsules fetched by core are JPEG;
                            // the second return value is the source URL,
                            // not a file extension.
                            match state.lib.store_cover(&entry_id, &bytes, "jpg") {
                                Ok(_) => {
                                    invalidate_cover(state, &entry_id);
                                    persist(ui, state);
                                }
                                Err(e) => {
                                    show_error(ui, state, &format!("could not save the cover: {e}"))
                                }
                            }
                        }
                        Ok(None) => {
                            if let Err(e) = state.lib.mark_steam_no_match(&entry_id) {
                                show_error(
                                    ui,
                                    state,
                                    &format!("could not record the cover lookup: {e}"),
                                );
                            }
                            persist(ui, state);
                        }
                        Err(e) => {
                            // Transient failure: do not mark no-match
                            // (weekly retry stays), but do not retry
                            // again this session either.
                            state.covers.steam_failed.insert(entry_id.clone());
                            // One banner per session, not one per game:
                            // the lookup retries next session anyway.
                            if !state.steam_error_shown {
                                state.steam_error_shown = true;
                                show_error(
                                    ui,
                                    state,
                                    &format!(
                                        "Steam cover lookup failed (further failures this session are not shown): {e}"
                                    ),
                                );
                            }
                        }
                    }
                    refresh_entry(ui, state, &entry_id);
                });
            });
        });
    }

    for (entry_id, source_exe) in icon_jobs {
        state.covers.icon_attempted.insert(entry_id.clone());
        state.covers.inflight.insert(entry_id.clone());
        state.covers.icon_inflight += 1;
        std::thread::spawn(move || {
            let icon = std::fs::File::open(&source_exe).ok().and_then(|f| {
                let mut buf = Vec::new();
                f.take(PE_READ_CAP).read_to_end(&mut buf).ok()?;
                vaultplay_core::extract_exe_icon(&buf)
            });
            let _ = slint::invoke_from_event_loop(move || {
                with_app(move |ui, state| {
                    state.covers.inflight.remove(&entry_id);
                    state.covers.icon_inflight = state.covers.icon_inflight.saturating_sub(1);
                    if let Some(bytes) = icon {
                        // A real cover may have arrived meanwhile; only
                        // store the icon if there is still nothing.
                        let still_missing = match state.lib.get(&entry_id).cloned() {
                            Some(entry) => {
                                cached_local_cover(state, &entry).is_none()
                                    || state.covers.broken.contains(&entry_id)
                            }
                            None => false,
                        };
                        if still_missing {
                            match state.lib.store_cover(&entry_id, &bytes, "ico") {
                                Ok(_) => {
                                    invalidate_cover(state, &entry_id);
                                    persist(ui, state);
                                }
                                Err(e) => show_error(
                                    ui,
                                    state,
                                    &format!("could not save the cover icon: {e}"),
                                ),
                            }
                        }
                    }
                    refresh_entry(ui, state, &entry_id);
                });
            });
        });
    }
}
