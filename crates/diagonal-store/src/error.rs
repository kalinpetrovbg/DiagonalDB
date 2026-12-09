use std::fmt;

/// Everything that can go wrong in the store.
#[derive(Debug)]
pub enum Error {
    /// The operating system refused a file operation.
    Io(std::io::Error),
    /// A file on disk does not have the expected format or checksum.
    Corrupt(String),
    /// Text passed as JSON is not valid JSON.
    Json(String),
    /// A field path is not valid (see [`crate::json::parse_path`]).
    Path(String),
    /// The options do not describe a valid layout.
    Options(String),
    /// An earlier write failed half-way; reopen the store to recover.
    Poisoned,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io(e) => write!(f, "I/O error: {e}"),
            Error::Corrupt(m) => write!(f, "corrupt data: {m}"),
            Error::Json(m) => write!(f, "invalid JSON: {m}"),
            Error::Path(m) => write!(f, "invalid path: {m}"),
            Error::Options(m) => write!(f, "invalid options: {m}"),
            Error::Poisoned => f.write_str("an earlier write failed; reopen the store"),
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}

pub type Result<T> = std::result::Result<T, Error>;
