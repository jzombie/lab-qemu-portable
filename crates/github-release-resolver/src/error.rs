//! Typed errors. The [`ErrorKind`] is what CLI frontends map to distinct
//! exit codes (resolution vs download vs verification vs extraction).

use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    /// Repo/ref/asset could not be resolved (missing, ambiguous, bad pin).
    Resolution,
    /// Streaming download failed (network, HTTP status, truncated body).
    Download,
    /// Checksum/size verification failed, or no checksum source is available.
    Verification,
    /// Archive extraction failed or was rejected as unsafe.
    Extraction,
    /// Local IO / cache problems (including lock contention and missing
    /// cached trees).
    Io,
}

impl ErrorKind {
    /// Stable lowercase name used in `--json` error output.
    pub fn as_str(&self) -> &'static str {
        match self {
            ErrorKind::Resolution => "resolution",
            ErrorKind::Download => "download",
            ErrorKind::Verification => "verification",
            ErrorKind::Extraction => "extraction",
            ErrorKind::Io => "io",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Error {
    kind: ErrorKind,
    message: String,
}

impl Error {
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Error {
            kind,
            message: message.into(),
        }
    }
    pub fn resolution(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Resolution, message)
    }
    pub fn download(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Download, message)
    }
    pub fn verification(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Verification, message)
    }
    pub fn extraction(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Extraction, message)
    }
    pub fn io(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Io, message)
    }
    pub fn kind(&self) -> ErrorKind {
        self.kind
    }
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.kind.as_str(), self.message)
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::io(e.to_string())
    }
}

pub type Result<T> = std::result::Result<T, Error>;
