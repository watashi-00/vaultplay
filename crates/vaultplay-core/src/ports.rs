//! IO port for `library.json` persistence.
//!
//! `Library` owns the model and the quarantine/validation logic; every
//! filesystem touch on the library file itself goes through
//! [`LibraryIo`] so tests (and future embedders) can substitute an
//! in-memory store instead of a real directory. The production
//! implementation is [`FsLibraryIo`], delegating to the hardened
//! helpers in `fsutil` (regular-file checks, size caps, atomic
//! rename, 0700 dirs, advisory lock). Profile directories, covers
//! and game files are executor/UI concerns and stay on the real fs.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::Value;

use crate::{Error, Result};

/// Filesystem operations `Library::open`/`save` need. The lock guard
/// is opaque: dropping it releases the lock.
pub trait LibraryIo: Send + Sync {
    fn exists(&self, path: &Path) -> bool;
    fn is_dir(&self, path: &Path) -> bool;
    fn read_capped(&self, path: &Path, cap: u64) -> Result<Vec<u8>>;
    fn write_atomic(&self, path: &Path, bytes: &[u8]) -> Result<()>;
    fn ensure_dir(&self, path: &Path) -> Result<()>;
    fn acquire_lock(&self, path: &Path) -> Result<Box<dyn Send>>;
    fn rename(&self, from: &Path, to: &Path) -> Result<()>;
    fn write_quarantine(&self, base: &Path, payload: &Value) -> Result<PathBuf>;
}

/// Production [`LibraryIo`] on the real filesystem.
#[derive(Clone, Copy, Default)]
pub struct FsLibraryIo;

impl LibraryIo for FsLibraryIo {
    fn exists(&self, path: &Path) -> bool {
        path.exists()
    }
    fn is_dir(&self, path: &Path) -> bool {
        path.is_dir()
    }
    fn read_capped(&self, path: &Path, cap: u64) -> Result<Vec<u8>> {
        crate::read_regular_capped(path, cap)
    }
    fn write_atomic(&self, path: &Path, bytes: &[u8]) -> Result<()> {
        crate::write_atomic(path, bytes)
    }
    fn ensure_dir(&self, path: &Path) -> Result<()> {
        crate::ensure_dir_0700(path)
    }
    fn acquire_lock(&self, path: &Path) -> Result<Box<dyn Send>> {
        Ok(Box::new(crate::acquire_lock(path)?))
    }
    fn rename(&self, from: &Path, to: &Path) -> Result<()> {
        std::fs::rename(from, to).map_err(Error::from)
    }
    fn write_quarantine(&self, base: &Path, payload: &Value) -> Result<PathBuf> {
        crate::write_quarantine(base, payload)
    }
}

pub(crate) fn fs_io() -> Arc<dyn LibraryIo> {
    Arc::new(FsLibraryIo)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Library;
    use std::collections::HashMap;
    use std::sync::Mutex;

    /// In-memory [`LibraryIo`]: proves open/save/quarantine run with
    /// no real directory behind the port.
    #[derive(Default)]
    struct MemIo {
        files: Mutex<HashMap<PathBuf, Vec<u8>>>,
    }

    impl LibraryIo for MemIo {
        fn exists(&self, path: &Path) -> bool {
            self.files.lock().unwrap().contains_key(path)
        }
        fn is_dir(&self, _path: &Path) -> bool {
            true
        }
        fn read_capped(&self, path: &Path, _cap: u64) -> Result<Vec<u8>> {
            self.files
                .lock()
                .unwrap()
                .get(path)
                .cloned()
                .ok_or_else(|| Error::from(std::io::Error::from(std::io::ErrorKind::NotFound)))
        }
        fn write_atomic(&self, path: &Path, bytes: &[u8]) -> Result<()> {
            self.files
                .lock()
                .unwrap()
                .insert(path.to_path_buf(), bytes.to_vec());
            Ok(())
        }
        fn ensure_dir(&self, _path: &Path) -> Result<()> {
            Ok(())
        }
        fn acquire_lock(&self, _path: &Path) -> Result<Box<dyn Send>> {
            Ok(Box::new(()))
        }
        fn rename(&self, from: &Path, to: &Path) -> Result<()> {
            let mut files = self.files.lock().unwrap();
            let bytes = files
                .remove(from)
                .ok_or_else(|| Error::from(std::io::Error::from(std::io::ErrorKind::NotFound)))?;
            files.insert(to.to_path_buf(), bytes);
            Ok(())
        }
        fn write_quarantine(&self, base: &Path, payload: &Value) -> Result<PathBuf> {
            let path = base.join("quarantine.json");
            self.write_atomic(&path, payload.to_string().as_bytes())?;
            Ok(path)
        }
    }

    #[test]
    fn library_round_trips_through_memory_io() {
        let io = Arc::new(MemIo::default());
        let base = PathBuf::from("/mem/vaultplay");
        let mut lib = Library::open_with(base.clone(), io.clone()).expect("open fresh");
        assert!(lib.entries().is_empty());
        lib.save().expect("save through port");
        let reopened = Library::open_with(base, io).expect("reopen");
        assert_eq!(reopened.profiles().len(), lib.profiles().len());
        assert_eq!(reopened.active_profile(), lib.active_profile());
    }
}
