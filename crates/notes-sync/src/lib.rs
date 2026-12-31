//! `notes-sync` — S3-based, end-to-end encrypted, conflict-free sync engine for the
//! Apple Notes library. See `docs/s3-sync-implementation.md`.

pub mod allspace;
pub mod crypto;
pub mod engine;
pub mod error;
pub mod format;
pub mod merge;
pub mod remote;
pub mod scan;
pub mod state;
pub mod vault;

pub use allspace::{AllSpace, SpaceKind, SpaceMeta};
pub use crypto::VaultKey;
pub use engine::Engine;
pub use error::{RemoteError, SyncError};
pub use format::{decrypt_manifest, encrypt_manifest, Entry, HistoryRef, Kind, LocalState, Manifest, NoteState};
pub use merge::{merge_note, MergeResult};
pub use remote::{FetchResult, PutOutcome, Remote};
