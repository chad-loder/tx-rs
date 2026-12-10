//! The errors tx reports. Each prints as one line after `tx: ` and exits 2.

use std::path::PathBuf;

/// Anything that stops a run.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A bad argument: a pattern, glob, duration or path. The message names
    /// the input and, where there is one, the fix.
    #[error("{0}")]
    Usage(String),

    /// A file or directory that could not be read.
    #[error("{}: {source}", path.display())]
    Io {
        /// The path that failed.
        path: PathBuf,
        /// What the OS reported.
        source: std::io::Error,
    },
}

impl Error {
    /// A [`Error::Usage`] from any message.
    pub fn usage(msg: impl Into<String>) -> Self {
        Self::Usage(msg.into())
    }
}

/// tx's result type.
pub type Result<T, E = Error> = std::result::Result<T, E>;
