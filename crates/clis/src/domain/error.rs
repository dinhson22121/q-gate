use thiserror::Error;

#[derive(Debug, Error)]
pub enum CliError {
    #[error("unknown CLI component '{0}'")]
    UnknownCli(String),

    #[error("invalid version policy: {0}")]
    InvalidPolicy(String),

    #[error("unsupported platform: {0}")]
    UnsupportedPlatform(String),

    #[error("disallowed URL: {0}")]
    DisallowedUrl(String),

    #[error("invalid manifest: {0}")]
    InvalidManifest(String),

    #[error("download failed: {0}")]
    DownloadFailed(String),

    #[error("download size {actual} exceeds limit {limit}")]
    SizeLimitExceeded { actual: u64, limit: u64 },

    #[error("download size mismatch: expected {expected} bytes, got {actual}")]
    SizeMismatch { expected: u64, actual: u64 },

    #[error("insufficient disk space: need {required} bytes, only {available} available")]
    InsufficientDiskSpace { required: u64, available: u64 },

    #[error("checksum mismatch: expected {expected}, got {actual}")]
    ChecksumMismatch { expected: String, actual: String },

    #[error("archive extraction failed: {0}")]
    ArchiveError(String),

    #[error("smoke check failed: {0}")]
    SmokeCheckFailed(String),

    #[error("operation cancelled")]
    Cancelled,

    #[error("component '{0}' is busy with active runs")]
    InUse(String),

    #[error("component '{0}' is managed outside qgate")]
    ExternallyManaged(String),

    #[error("component '{0}' is not ready")]
    NotReady(String),

    #[error("store lock failed: {0}")]
    LockFailed(String),

    #[error("I/O error: {0}")]
    Io(String),
}
