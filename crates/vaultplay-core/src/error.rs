//! Split from the former single-file core; see `lib.rs`.

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Msg(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    /// An HTTP error status from a cover fetch, kept distinct so a
    /// definitive 404 is not mistaken for a transient transport error.
    #[error("HTTP {0}")]
    HttpStatus(u16),
}

impl Error {
    pub fn msg(message: impl Into<String>) -> Error {
        Error::Msg(message.into())
    }
}

impl From<&str> for Error {
    fn from(message: &str) -> Error {
        Error::Msg(message.to_string())
    }
}

impl From<String> for Error {
    fn from(message: String) -> Error {
        Error::Msg(message)
    }
}

impl From<vaultplay_room_proto::RoomError> for Error {
    fn from(e: vaultplay_room_proto::RoomError) -> Error {
        Error::Msg(e.0)
    }
}
