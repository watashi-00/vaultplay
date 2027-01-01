//! Split from the former single-file executor; see `lib.rs`.

use super::Path;

/// Errors from the executor. Messages are user-facing (the CLI prints them
/// as `sandbox: <msg>`), so each one names the offending value and, where
/// useful, the fix.
#[derive(Debug, thiserror::Error)]
pub enum ExecError {
    #[error("{0}")]
    Message(String),
    /// Validation failure reported by vaultplay-core (limits etc.).
    #[error("{0}")]
    Core(String),
}

impl From<vaultplay_core::Error> for ExecError {
    fn from(e: vaultplay_core::Error) -> Self {
        ExecError::Core(e.to_string())
    }
}

pub type Result<T> = std::result::Result<T, ExecError>;

pub(crate) fn err<T>(msg: impl Into<String>) -> Result<T> {
    Err(ExecError::Message(msg.into()))
}

pub(crate) fn io_err<T>(what: &str, path: &Path, e: &std::io::Error) -> Result<T> {
    Err(io_error(what, path, e))
}

pub(crate) fn io_error(what: &str, path: &Path, e: &std::io::Error) -> ExecError {
    ExecError::Message(format!("{what} {}: {e}", path.display()))
}

impl From<vaultplay_room_proto::RoomError> for ExecError {
    fn from(e: vaultplay_room_proto::RoomError) -> Self {
        ExecError::Core(e.0)
    }
}
