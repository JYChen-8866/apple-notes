//! Local state directory handling: state.json, cached manifest and content-addressed base
//! snapshots (spec §3.5).

use std::fs;
use std::path::{Path, PathBuf};

use crate::crypto::sha256_hex;
use crate::error::SyncError;
use crate::format::{LocalState, Manifest};

pub fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), SyncError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".tmp-{}", uuid::Uuid::now_v7()));
    let tmp = PathBuf::from(tmp);
    fs::write(&tmp, bytes)?;
    match fs::rename(&tmp, path) {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = fs::remove_file(&tmp);
            Err(e.into())
        }
    }
}

#[derive(Clone, Debug)]
pub struct StateStore {
    pub dir: PathBuf,
}

impl StateStore {
    pub fn new(dir: PathBuf) -> Self {
        StateStore { dir }
    }

    pub fn state_path(&self) -> PathBuf {
        self.dir.join("state.json")
    }

    pub fn cached_manifest_path(&self) -> PathBuf {
        self.dir.join("manifest.cached.json")
    }

    /// File not found -> fresh device (default state). Parse/IO errors are fatal CorruptState.
    pub fn load_state(&self) -> Result<LocalState, SyncError> {
        match fs::read(self.state_path()) {
            Ok(bytes) => LocalState::parse(&bytes),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(LocalState::default()),
            Err(e) => Err(SyncError::CorruptState(format!("read state.json: {e}"))),
        }
    }

    pub fn save_state(&self, state: &LocalState) -> Result<(), SyncError> {
        atomic_write(&self.state_path(), &state.to_bytes()?)
    }

    pub fn load_cached_manifest(&self) -> Result<Option<Manifest>, SyncError> {
        match fs::read(self.cached_manifest_path()) {
            Ok(bytes) => {
                let m: Manifest = serde_json::from_slice(&bytes)
                    .map_err(|e| SyncError::CorruptManifest(format!("cached manifest: {e}")))?;
                m.validate()?;
                Ok(Some(m))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(SyncError::CorruptManifest(format!("read cached manifest: {e}"))),
        }
    }

    pub fn save_cached_manifest(&self, manifest: &Manifest) -> Result<(), SyncError> {
        let bytes = serde_json::to_vec_pretty(manifest).map_err(|e| SyncError::CorruptManifest(e.to_string()))?;
        atomic_write(&self.cached_manifest_path(), &bytes)
    }

    fn base_dir(&self, uuid: &str) -> PathBuf {
        self.dir.join("base").join(uuid)
    }

    /// Read a base snapshot; returns None when missing or when the content hash does not match.
    pub fn load_base(&self, uuid: &str, sha: &str) -> Option<Vec<u8>> {
        let p = self.base_dir(uuid).join(sha);
        let bytes = fs::read(p).ok()?;
        if sha256_hex(&bytes) == sha {
            Some(bytes)
        } else {
            None
        }
    }

    pub fn save_base(&self, uuid: &str, sha: &str, bytes: &[u8]) -> Result<(), SyncError> {
        atomic_write(&self.base_dir(uuid).join(sha), bytes)
    }

    /// Remove base snapshots other than `keep` for this uuid.
    pub fn cleanup_bases(&self, uuid: &str, keep: &str) {
        let dir = self.base_dir(uuid);
        if let Ok(rd) = fs::read_dir(&dir) {
            for e in rd.flatten() {
                if let Some(name) = e.file_name().to_str() {
                    if name != keep {
                        let _ = fs::remove_file(e.path());
                    }
                }
            }
        }
    }
}
