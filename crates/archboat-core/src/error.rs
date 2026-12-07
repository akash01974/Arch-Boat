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

    #[error("Unmanaged or unlabeled Docker resource '{name}' ({kind}): {reason}")]
    UnmanagedResource {
        kind: String,
        name: String,
        reason: String,
    },

    #[error("Insufficient disk space: {avail_gib:.2} GiB free, projected {projected_gib:.2} GiB after operation (minimum 10.00 GiB required)")]
    InsufficientDiskSpace {
        avail_gib: f64,
        projected_gib: f64,
    },

    #[error("Docker command failed ({command}): {message}")]
    DockerCommand { command: String, message: String },

    #[error("Container '{0}' requires confirmation: {1}")]
    ConfirmationRequired(String, String),

    #[error("Invalid package name '{name}': {reason}")]
    InvalidPackageName { name: String, reason: String },

    #[error("Package command failed ({command}): {message}")]
    PackageCommand { command: String, message: String },

    #[error("AUR build declined by user for '{pkgname}'")]
    AurReviewDeclined { pkgname: String },

    #[error("Invalid desktop entry: {reason}")]
    InvalidDesktopEntry { reason: String },
}

pub type Result<T> = std::result::Result<T, ArchBoatError>;
