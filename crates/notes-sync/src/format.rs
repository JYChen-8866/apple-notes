//! On-the-wire formats: manifest, local state and their (de)serialisation (spec §3.4, §3.5).

use std::collections::BTreeMap;
use std::io::{Read, Write};

use serde::{Deserialize, Serialize};

use crate::crypto::{manifest_aad, open, seal, VaultKey, FORMAT_V1};
use crate::error::SyncError;

pub const MAX_HISTORY: usize = 8;
pub const MAX_OBJECT_SIZE: u64 = 64 * 1024 * 1024;

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Note,
    Asset,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct HistoryRef {
    pub blob: String,
    pub plain_sha: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub kind: Kind,
    pub path: String,
    pub blob: String,
    pub plain_sha: String,
    pub size: u64,
    #[serde(default)]
    pub deleted: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub history: Vec<HistoryRef>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Manifest {
    pub v: u8,
    pub seq: u64,
    pub entries: BTreeMap<String, Entry>,
}

fn is_hex64(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Path rules (spec §3.4): relative, `/` separated, no leading/trailing slash, no `.`/`..`/`\` segments.
pub fn validate_path(path: &str) -> Result<(), SyncError> {
    if path.is_empty() || path.starts_with('/') || path.ends_with('/') || path.contains('\\') || path.contains('\0') {
        return Err(SyncError::CorruptManifest(format!("bad path: {path:?}")));
    }
    for seg in path.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return Err(SyncError::CorruptManifest(format!("bad path segment: {path:?}")));
        }
    }
    Ok(())
}

impl Manifest {
    pub fn empty() -> Self {
        Manifest { v: FORMAT_V1, seq: 0, entries: BTreeMap::new() }
    }

    /// Validate structure and contents. Returns CorruptManifest on any violation.
    pub fn validate(&self) -> Result<(), SyncError> {
        if self.v != FORMAT_V1 {
            return Err(SyncError::UnsupportedFormat(format!("manifest v{}", self.v)));
        }
        let mut live_paths = std::collections::HashSet::new();
        for e in self.entries.values() {
            if !is_hex64(&e.blob) || !is_hex64(&e.plain_sha) {
                return Err(SyncError::CorruptManifest("bad hash".into()));
            }
            if e.size > MAX_OBJECT_SIZE {
                return Err(SyncError::CorruptManifest(format!("size too large: {}", e.size)));
            }
            validate_path(&e.path)?;
            for h in &e.history {
                if !is_hex64(&h.blob) || !is_hex64(&h.plain_sha) {
                    return Err(SyncError::CorruptManifest("bad history hash".into()));
                }
            }
            if e.history.len() > MAX_HISTORY {
                return Err(SyncError::CorruptManifest("history too long".into()));
            }
            if !e.deleted && !live_paths.insert(e.path.as_str()) {
                return Err(SyncError::CorruptManifest(format!("duplicate live path: {}", e.path)));
            }
        }
        Ok(())
    }

    /// Deterministic blob reuse rule (spec §8.2): scan every entry (incl. tombstones and
    /// history), return the lexicographically smallest blob hash with this plaintext sha.
    pub fn find_reusable_blob(&self, plain_sha: &str) -> Option<String> {
        let mut best: Option<String> = None;
        let mut consider = |b: &str| {
            if best.as_deref().map(|cur| b < cur).unwrap_or(true) {
                best = Some(b.to_string());
            }
        };
        for e in self.entries.values() {
            if e.plain_sha == plain_sha {
                consider(&e.blob);
            }
            for h in &e.history {
                if h.plain_sha == plain_sha {
                    consider(&h.blob);
                }
            }
        }
        best
    }
}

fn gzip(data: &[u8]) -> Result<Vec<u8>, SyncError> {
    let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::new(6));
    enc.write_all(data)?;
    Ok(enc.finish()?)
}

fn gunzip(data: &[u8]) -> Result<Vec<u8>, SyncError> {
    let mut dec = flate2::read::GzDecoder::new(data);
    let mut out = Vec::new();
    dec.read_to_end(&mut out)
        .map_err(|e| SyncError::CorruptManifest(format!("gunzip: {e}")))?;
    Ok(out)
}

pub fn encrypt_manifest(
    vk: &VaultKey,
    vault_id: &str,
    sync_id: &str,
    manifest: &Manifest,
) -> Result<Vec<u8>, SyncError> {
    manifest.validate()?;
    let json = serde_json::to_vec(manifest)?;
    let gz = gzip(&json)?;
    Ok(seal(vk, &manifest_aad(vault_id, sync_id), &gz))
}

pub fn decrypt_manifest(
    vk: &VaultKey,
    vault_id: &str,
    sync_id: &str,
    body: &[u8],
) -> Result<Manifest, SyncError> {
    let gz = open(vk, &manifest_aad(vault_id, sync_id), body)
        .map_err(|_| SyncError::CorruptManifest("manifest decrypt failed".into()))?;
    let json = gunzip(&gz)?;
    let manifest: Manifest = serde_json::from_slice(&json)
        .map_err(|e| SyncError::CorruptManifest(format!("manifest json: {e}")))?;
    manifest.validate()?;
    Ok(manifest)
}

/* ── local state.json (spec §3.5) ── */

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct NoteState {
    pub path: String,
    #[serde(default)]
    pub base_path: Option<String>,
    #[serde(default)]
    pub base_sha: Option<String>,
    #[serde(default)]
    pub gone: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct LocalState {
    pub v: u8,
    pub device_id: String,
    #[serde(default)]
    pub last_etag: Option<String>,
    #[serde(default)]
    pub last_seq: u64,
    #[serde(default)]
    pub last_manifest_sha: Option<String>,
    #[serde(default)]
    pub notes: BTreeMap<String, NoteState>,
}

impl Default for LocalState {
    fn default() -> Self {
        LocalState {
            v: FORMAT_V1,
            device_id: uuid::Uuid::now_v7().to_string(),
            last_etag: None,
            last_seq: 0,
            last_manifest_sha: None,
            notes: BTreeMap::new(),
        }
    }
}

impl LocalState {
    pub fn parse(bytes: &[u8]) -> Result<Self, SyncError> {
        let st: LocalState = serde_json::from_slice(bytes)
            .map_err(|e| SyncError::CorruptState(format!("state json: {e}")))?;
        if st.v != FORMAT_V1 {
            return Err(SyncError::UnsupportedFormat(format!("state v{}", st.v)));
        }
        Ok(st)
    }

    pub fn to_bytes(&self) -> Result<Vec<u8>, SyncError> {
        serde_json::to_vec_pretty(self).map_err(|e| SyncError::CorruptState(e.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::create_vault;

    fn entry(path: &str, sha: &str) -> Entry {
        Entry {
            kind: Kind::Note,
            path: path.into(),
            blob: "a".repeat(64),
            plain_sha: sha.into(),
            size: 10,
            deleted: false,
            history: vec![],
        }
    }

    #[test]
    fn manifest_encrypt_roundtrip_and_tamper() {
        let (_, vk) = create_vault("p").unwrap();
        let mut m = Manifest::empty();
        m.entries.insert("u1".into(), entry("dir/a.md", &"b".repeat(64)));
        let body = encrypt_manifest(&vk, "vault", "sync1", &m).unwrap();
        let m2 = decrypt_manifest(&vk, "vault", "sync1", &body).unwrap();
        assert_eq!(m, m2);
        assert!(decrypt_manifest(&vk, "vault", "sync2", &body).is_err());
        let mut bad = body.clone();
        let n = bad.len();
        bad[n - 1] ^= 1;
        assert!(decrypt_manifest(&vk, "vault", "sync1", &bad).is_err());
    }

    #[test]
    fn manifest_validation_rejects_bad_paths_and_duplicates() {
        let mut m = Manifest::empty();
        m.entries.insert("u1".into(), entry("../a.md", &"b".repeat(64)));
        assert!(m.validate().is_err());

        let mut m = Manifest::empty();
        m.entries.insert("u1".into(), entry("a.md", &"b".repeat(64)));
        m.entries.insert("u2".into(), entry("a.md", &"c".repeat(64)));
        assert!(m.validate().is_err());
        // a tombstone may share a live path
        m.entries.get_mut("u2").unwrap().deleted = true;
        assert!(m.validate().is_ok());
    }

    #[test]
    fn reusable_blob_is_lexicographically_smallest_including_history() {
        let mut m = Manifest::empty();
        let sha = "d".repeat(64);
        let mut e1 = entry("a.md", &sha);
        e1.blob = "f".repeat(64);
        let mut e2 = entry("b.md", &sha);
        e2.blob = "1".repeat(64);
        e2.deleted = true;
        let mut e3 = entry("c.md", &"e".repeat(64));
        e3.history.push(HistoryRef { blob: "0".repeat(64), plain_sha: sha.clone() });
        m.entries.insert("u1".into(), e1);
        m.entries.insert("u2".into(), e2);
        m.entries.insert("u3".into(), e3);
        assert_eq!(m.find_reusable_blob(&sha), Some("0".repeat(64)));
        assert_eq!(m.find_reusable_blob(&"9".repeat(64)), None);
    }

    #[test]
    fn state_parse_rejects_corruption() {
        assert!(matches!(LocalState::parse(b"{not json"), Err(SyncError::CorruptState(_))));
        let st = LocalState::default();
        let bytes = st.to_bytes().unwrap();
        assert_eq!(LocalState::parse(&bytes).unwrap(), st);
    }
}
