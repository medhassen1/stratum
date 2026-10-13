//! Error type shared across the crate.

use std::fmt;
use std::io;

/// All errors Stratum can report.
#[derive(Debug)]
pub enum Error {
    /// An underlying I/O operation failed.
    Io(io::Error),
    /// Data on disk failed a checksum or structural check.
    Corruption(String),
    /// A caller passed an argument the engine cannot accept.
    InvalidArgument(String),
    /// The database directory is already open or otherwise unavailable.
    Busy(String),
    /// A background flush or compaction failed; writes are refused until it is cleared.
    Background(String),
    /// A peer sent something that is not valid protocol, or replied with an error.
    Protocol(String),
}

/// Convenience alias used throughout the crate.
pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub(crate) fn corruption(msg: impl Into<String>) -> Self {
        Error::Corruption(msg.into())
    }

    pub(crate) fn invalid(msg: impl Into<String>) -> Self {
        Error::InvalidArgument(msg.into())
    }

    /// True when the error indicates damaged data rather than a transient failure.
    pub fn is_corruption(&self) -> bool {
        matches!(self, Error::Corruption(_))
    }

    #[allow(dead_code)] // used by the protocol and client modules
    pub(crate) fn protocol(msg: impl Into<String>) -> Self {
        Error::Protocol(msg.into())
    }

    /// True when a background task failed and writes are being refused.
    pub fn is_background(&self) -> bool {
        matches!(self, Error::Background(_))
    }

    /// True for protocol violations and error replies from a server.
    pub fn is_protocol(&self) -> bool {
        matches!(self, Error::Protocol(_))
    }

    /// True when another process holds the database directory.
    pub fn is_busy(&self) -> bool {
        matches!(self, Error::Busy(_))
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io(e) => write!(f, "io error: {e}"),
            Error::Corruption(m) => write!(f, "corruption: {m}"),
            Error::InvalidArgument(m) => write!(f, "invalid argument: {m}"),
            Error::Busy(m) => write!(f, "busy: {m}"),
            Error::Background(m) => write!(f, "background task failed: {m}"),
            Error::Protocol(m) => write!(f, "protocol error: {m}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Error::Io(e)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn displays_each_variant() {
        assert_eq!(
            Error::corruption("bad crc").to_string(),
            "corruption: bad crc"
        );
        assert_eq!(
            Error::invalid("empty key").to_string(),
            "invalid argument: empty key"
        );
        assert_eq!(Error::Busy("locked".into()).to_string(), "busy: locked");
        let io = Error::from(io::Error::new(io::ErrorKind::NotFound, "gone"));
        assert_eq!(io.to_string(), "io error: gone");
    }

    #[test]
    fn classifies_corruption() {
        assert!(Error::corruption("x").is_corruption());
        assert!(!Error::invalid("x").is_corruption());
    }

    #[test]
    fn classifies_busy() {
        assert!(Error::Busy("x".into()).is_busy());
        assert!(!Error::corruption("x").is_busy());
    }

    #[test]
    fn displays_network_variants() {
        assert_eq!(
            Error::Background("disk full".into()).to_string(),
            "background task failed: disk full"
        );
        assert_eq!(
            Error::protocol("bad frame").to_string(),
            "protocol error: bad frame"
        );
    }

    #[test]
    fn classifies_background_and_protocol() {
        assert!(Error::Background("x".into()).is_background());
        assert!(!Error::protocol("x").is_background());
        assert!(Error::protocol("x").is_protocol());
        assert!(!Error::invalid("x").is_protocol());
    }

    #[test]
    fn io_source_is_exposed() {
        use std::error::Error as _;
        let err = Error::from(io::Error::other("disk"));
        assert!(err.source().is_some());
        assert!(Error::invalid("x").source().is_none());
    }
}
