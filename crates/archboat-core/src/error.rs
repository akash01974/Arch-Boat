use std::path::PathBuf;
use thiserror::Error;

/// Unified error type for `archboat-core`.
#[derive(Debug, Error)]
pub enum ArchBoatError {
    #[error("I/O error at {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("Failed to parse TOML config at {path}: {source}")]
    TomlRead {
        path: PathBuf,
        #[source]
        source: toml::de::Error,
    },

    #[error("Failed to serialize TOML config: {0}")]
    TomlWrite(#[from] toml::ser::Error),

    #[error("Invalid shared folder '{path}': {reason}")]
    InvalidSharedFolder { path: PathBuf, reason: String },

    #[error("Environment error: {0}")]
    Environment(String),
}

pub type Result<T> = std::result::Result<T, ArchBoatError>;
