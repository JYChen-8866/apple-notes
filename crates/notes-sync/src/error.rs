//! Error types for the sync engine (spec §5.5).

use std::fmt;

#[derive(Debug)]
pub enum RemoteError {
    /// Transport-level failure; retryable.
    Network(String),
    /// 429 / 503; retryable.
    RateLimited(String),
    /// 5xx; retryable.
    Server(String),
    /// 401 / 403; not retryable.
    Auth(String),
    /// 404.
    NotFound,
    /// 400 / 3xx / signature problem; not retryable.
    Config(String),
    /// Anything else.
    Protocol(String),
}

impl fmt::Display for RemoteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RemoteError::Network(s) => write!(f, "network error: {s}"),
            RemoteError::RateLimited(s) => write!(f, "rate limited: {s}"),
            RemoteError::Server(s) => write!(f, "server error: {s}"),
            RemoteError::Auth(s) => write!(f, "auth error: {s}"),
            RemoteError::NotFound => write!(f, "not found"),
            RemoteError::Config(s) => write!(f, "config error: {s}"),
            RemoteError::Protocol(s) => write!(f, "protocol error: {s}"),
        }
    }
}

impl std::error::Error for RemoteError {}

impl RemoteError {
    /// Retryable transport-level errors (spec §5.1).
    pub fn retryable(&self) -> bool {
        matches!(
            self,
            RemoteError::Network(_) | RemoteError::RateLimited(_) | RemoteError::Server(_)
        )
    }
}

#[derive(Debug)]
pub enum SyncError {
    Io(std::io::Error),
    Json(String),
    UnsupportedFormat(String),
    CorruptManifest(String),
    CorruptBlob(String),
    CorruptState(String),
    WrongPassphrase,
    RecoveryCodeError,
    DecryptFailed,
    Auth(String),
    Config(String),
    Remote(RemoteError),
    RollbackSuspected(String),
    RemoteReset,
    TooLarge { path: String, size: u64 },
    UnsupportedProvider,
    InvalidPath(String),
    OsPath(String),
    Vault(String),
    InvalidInput(String),
    /// Internal: manifest CAS conflict (412); the engine retries the round.
    RetryConflict,
    /// Test-only: injected crash point left persistent files behind for recovery tests.
    SimulatedCrash,
}

impl fmt::Display for SyncError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SyncError::Io(e) => write!(f, "io error: {e}"),
            SyncError::Json(s) => write!(f, "json error: {s}"),
            SyncError::UnsupportedFormat(s) => write!(f, "unsupported format: {s}"),
            SyncError::CorruptManifest(s) => write!(f, "corrupt manifest: {s}"),
            SyncError::CorruptBlob(s) => write!(f, "corrupt blob: {s}"),
            SyncError::CorruptState(s) => write!(f, "corrupt local state: {s}"),
            SyncError::WrongPassphrase => write!(f, "wrong passphrase"),
            SyncError::RecoveryCodeError => write!(f, "invalid recovery code"),
            SyncError::DecryptFailed => write!(f, "decryption failed"),
            SyncError::Auth(s) => write!(f, "auth error: {s}"),
            SyncError::Config(s) => write!(f, "config error: {s}"),
            SyncError::Remote(e) => write!(f, "remote error: {e}"),
            SyncError::RollbackSuspected(s) => write!(f, "rollback suspected: {s}"),
            SyncError::RemoteReset => write!(f, "remote manifest was reset"),
            SyncError::TooLarge { path, size } => write!(f, "file too large: {path} ({size} bytes)"),
            SyncError::UnsupportedProvider => write!(f, "provider does not support conditional writes"),
            SyncError::InvalidPath(s) => write!(f, "invalid path: {s}"),
            SyncError::OsPath(s) => write!(f, "path cannot be written on this OS: {s}"),
            SyncError::Vault(s) => write!(f, "vault error: {s}"),
            SyncError::InvalidInput(s) => write!(f, "invalid input: {s}"),
            SyncError::RetryConflict => write!(f, "manifest conflict (retry)"),
            SyncError::SimulatedCrash => write!(f, "simulated crash"),
        }
    }
}

impl std::error::Error for SyncError {}

impl From<std::io::Error> for SyncError {
    fn from(e: std::io::Error) -> Self {
        SyncError::Io(e)
    }
}

impl From<RemoteError> for SyncError {
    fn from(e: RemoteError) -> Self {
        SyncError::Remote(e)
    }
}

impl From<serde_json::Error> for SyncError {
    fn from(e: serde_json::Error) -> Self {
        SyncError::Json(e.to_string())
    }
}
