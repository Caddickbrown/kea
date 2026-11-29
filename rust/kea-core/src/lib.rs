//! Kea's core: comic sources, the shared downloader, file naming and packaging.
//!
//! A site is one file under [`sources`] implementing [`sources::Source`]; everything else
//! (ranges, folders, file names, CBZ / PDF / image output) is shared.

pub mod downloader;
pub mod formats;
pub mod http;
pub mod jpeg;
pub mod models;
pub mod naming;
pub mod natural;
pub mod netpath;
pub mod packaging;
pub mod pdf;
pub mod sources;

pub use formats::SaveFormat;

/// Errors carry a plain message, which ends up in the job list as the chapter's error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// The job was cancelled, or the server is stopping.
    Cancelled,
    /// A request came back with a non-success status.
    Status { status: u16, message: String },
    /// Anything else.
    Msg(String),
}

impl Error {
    pub fn msg(m: impl Into<String>) -> Self {
        Error::Msg(m.into())
    }

    pub fn is_cancelled(&self) -> bool {
        matches!(self, Error::Cancelled)
    }

    pub fn status(&self) -> Option<u16> {
        match self {
            Error::Status { status, .. } => Some(*status),
            _ => None,
        }
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Cancelled => f.write_str("The operation was canceled."),
            Error::Status { message, .. } | Error::Msg(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Msg(e.to_string())
    }
}

impl From<zip::result::ZipError> for Error {
    fn from(e: zip::result::ZipError) -> Self {
        match e {
            zip::result::ZipError::Io(io) => io.into(),
            other => Error::Msg(format!("Could not read the archive: {other}")),
        }
    }
}
