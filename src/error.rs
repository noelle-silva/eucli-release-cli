//! Crate-wide error type.

/// Convenience result alias used throughout the crate.
pub type Result<T> = std::result::Result<T, EucliReleaseError>;

/// Every recoverable failure surfaced by the crate.
#[derive(Debug, thiserror::Error)]
pub enum EucliReleaseError {
    #[error("validation error: {0}")]
    Validation(String),
    #[error("index error: {0}")]
    Index(String),
    #[error("gh CLI error: {0}")]
    Gh(String),
    #[error("conflict updating remote repository: {0}")]
    Conflict(String),
    #[error("io error ({context}): {source}")]
    Io {
        context: String,
        #[source]
        source: std::io::Error,
    },
}
