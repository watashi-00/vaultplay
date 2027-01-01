//! Split from the former single-file core; see `lib.rs`.

use super::{
    acquire_lock, capitalize, covers, ensure_dir_0700, now_secs, valid_id, write_atomic, Entry,
    Error, Library, Path, PathBuf, Result, SteamCoverOutcome, STEAM_RETRY_SECS,
};

impl Library {
    /// Resolve a local cover, in spec order: manually chosen cover,
    /// stored `covers/<id>.*` (including `.ico`, so an icon stored by
    /// `store_cover` resolves), art beside the source executable, then
    /// the legacy Steam cache and icon cache. A broken, truncated,
    /// oversized or non-regular file never blocks the fallback.
    pub fn local_cover(&self, entry: &Entry) -> Option<PathBuf> {
        if !valid_id(&entry.id) {
            return None;
        }
        if let Some(picked) = &entry.cover {
            let picked = PathBuf::from(picked);
            if covers::valid_image_file(&picked) {
                return Some(picked);
            }
        }
        let covers = self.covers_dir();
        for ext in ["png", "jpg", "jpeg", "webp", "ico"] {
            let candidate = covers.join(format!("{}.{ext}", entry.id));
            if covers::valid_image_file(&candidate) {
                return Some(candidate);
            }
        }
        if let Some(src_dir) = Path::new(&entry.source_exe).parent() {
            for name in ["cover", "poster", "boxart", "folder", "artwork", "banner"] {
                for variant in [name.to_string(), capitalize(name)] {
                    for ext in ["png", "jpg", "jpeg", "webp"] {
                        let candidate = src_dir.join(format!("{variant}.{ext}"));
                        if covers::valid_image_file(&candidate) {
                            return Some(candidate);
                        }
                    }
                }
            }
        }
        for suffix in ["-steam.jpg", "-icon.png", "-icon.ico"] {
            let candidate = covers.join(format!("{}{suffix}", entry.id));
            if covers::valid_image_file(&candidate) {
                return Some(candidate);
            }
        }
        None
    }

    /// Store cover bytes for an entry atomically as `covers/<id>.<ext>`
    /// under the library lock, validating size and full image
    /// structure (not just magic), and removing older extensions of
    /// the same id so a stale file cannot shadow the new one.
    pub fn store_cover(&self, id: &str, bytes: &[u8], ext: &str) -> Result<PathBuf> {
        if !valid_id(id) || self.get(id).is_none() {
            return Err(Error::msg(format!("unknown entry '{id}'")));
        }
        if bytes.is_empty() || bytes.len() > covers::COVER_CAP {
            return Err(Error::msg(format!(
                "cover image must be between 1 byte and {} MiB",
                covers::COVER_CAP / (1024 * 1024)
            )));
        }
        let ext = ext.trim().trim_start_matches('.').to_ascii_lowercase();
        let kind = covers::valid_image_bytes(bytes).ok_or_else(|| {
            Error::msg("cover bytes are not a complete JPEG, PNG, WebP or ICO image")
        })?;
        let ext_ok = match kind {
            covers::ImageKind::Jpeg => ext == "jpg" || ext == "jpeg",
            covers::ImageKind::Png => ext == "png",
            covers::ImageKind::Webp => ext == "webp",
            covers::ImageKind::Ico => ext == "ico",
        };
        if !ext_ok {
            return Err(Error::msg(format!(
                "cover extension '.{ext}' does not match the image data"
            )));
        }
        ensure_dir_0700(&self.base)?;
        let _lock = acquire_lock(&self.base.join(".library.lock"))?;
        let covers = self.covers_dir();
        ensure_dir_0700(&covers)?;
        let path = covers.join(format!("{id}.{ext}"));
        write_atomic(&path, bytes)?;
        for other in ["jpg", "jpeg", "png", "webp", "ico"] {
            if other != ext {
                match std::fs::remove_file(covers.join(format!("{id}.{other}"))) {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => {
                        return Err(Error::msg(format!(
                            "cover stored as {}, but stale cover {id}.{other} could not be removed and may shadow it: {e}",
                            path.display()
                        )))
                    }
                }
            }
        }
        Ok(path)
    }

    /// True when an automatic Steam lookup may run for this entry: no
    /// no-match marker, or the marker is at least a week old. Invalid
    /// ids are never due (and never touch the filesystem).
    pub fn steam_retry_due(&self, id: &str) -> bool {
        if !valid_id(id) || self.get(id).is_none() {
            return false;
        }
        let marker = self.covers_dir().join(format!("{id}.retry"));
        match std::fs::metadata(&marker).and_then(|m| m.modified()) {
            Ok(modified) => modified
                .elapsed()
                .map(|d| d.as_secs() >= STEAM_RETRY_SECS)
                .unwrap_or(false),
            Err(_) => true,
        }
    }

    /// Record that Steam had no exact match, starting the retry
    /// cooldown. Call only on a definitive no-match, never on a
    /// network error. The id is validated exactly like `store_cover`:
    /// no path traversal, entry must exist.
    pub fn mark_steam_no_match(&self, id: &str) -> Result<()> {
        if !valid_id(id) || self.get(id).is_none() {
            return Err(Error::msg(format!("unknown entry '{id}'")));
        }
        ensure_dir_0700(&self.base)?;
        let _lock = acquire_lock(&self.base.join(".library.lock"))?;
        let covers = self.covers_dir();
        ensure_dir_0700(&covers)?;
        write_atomic(
            &covers.join(format!("{id}.retry")),
            now_secs().to_string().as_bytes(),
        )
    }

    /// Steam cover lookup for an entry with the core enforcing the
    /// opt-in setting and the retry cooldown, so no caller can send
    /// the game name out while the setting is off or hammer Steam
    /// inside the cooldown. `Skipped` made no network request and
    /// must not be recorded as a no-match.
    pub fn find_steam_cover_for(
        &self,
        entry: &Entry,
        fetch: &dyn Fn(&str) -> Result<Vec<u8>>,
    ) -> Result<SteamCoverOutcome> {
        if !self.settings.steam_covers {
            return Ok(SteamCoverOutcome::Skipped);
        }
        if !self.steam_retry_due(&entry.id) {
            return Ok(SteamCoverOutcome::Skipped);
        }
        match covers::find_steam_cover(&entry.name, fetch)? {
            Some((bytes, url)) => Ok(SteamCoverOutcome::Found(bytes, url)),
            None => Ok(SteamCoverOutcome::NoMatch),
        }
    }
}
