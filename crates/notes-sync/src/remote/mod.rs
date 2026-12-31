//! Remote storage abstraction (spec §5.1).

pub mod memory;
pub mod s3;

use crate::error::RemoteError;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteObject {
    pub body: Vec<u8>,
    pub etag: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PutOutcome {
    Written { etag: String },
    PreconditionFailed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FetchResult {
    Modified(RemoteObject),
    NotModified,
    Missing,
}

pub trait Remote: Send + Sync {
    /// Conditional GET: `if_none_match = Some(etag)` -> 304 becomes `NotModified`; `None` behaves
    /// like a plain GET except that 404 is reported as `Missing`.
    fn get_if_changed(&self, key: &str, if_none_match: Option<&str>) -> Result<FetchResult, RemoteError>;
    fn get(&self, key: &str) -> Result<Option<RemoteObject>, RemoteError>;
    /// PUT with `If-None-Match: *`.
    fn put_create(&self, key: &str, body: &[u8]) -> Result<PutOutcome, RemoteError>;
    /// PUT with `If-Match: <etag>`.
    fn put_update(&self, key: &str, body: &[u8], etag: &str) -> Result<PutOutcome, RemoteError>;
    /// Optional LIST (restore-by-picking and GC); `(key, size)` pairs.
    fn list(&self, prefix: &str) -> Result<Vec<(String, u64)>, RemoteError>;
}

/// Shared retry helper: retries only retryable transport errors (spec §5.1).
pub(crate) fn with_retry<T>(mut f: impl FnMut() -> Result<T, RemoteError>) -> Result<T, RemoteError> {
    let mut attempt = 0u32;
    loop {
        match f() {
            Ok(v) => return Ok(v),
            Err(e) if e.retryable() && attempt < 5 => {
                let base = 300u64 * (1u64 << attempt);
                let jitter = rand::random::<u64>() % 200;
                std::thread::sleep(std::time::Duration::from_millis(base + jitter));
                attempt += 1;
            }
            Err(e) => return Err(e),
        }
    }
}
