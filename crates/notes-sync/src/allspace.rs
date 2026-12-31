//! `all_space` registry: the encrypted remote directory of spaces (libraries) — spec
//! docs/all-space-sync.md. Holds per-space metadata (name/hide/deleted/kind/order/touched) and
//! the deterministic 3-way merge used by the app worker.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};

use serde::{Deserialize, Serialize};

use crate::crypto::{open, seal, sha256_hex, VaultKey};
use crate::error::SyncError;

pub const ALLSPACE_FORMAT: u8 = 2;
pub const QUICK_SPACE_ID: &str = "quick";

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Default)]
#[serde(rename_all = "lowercase")]
pub enum SpaceKind {
    #[default]
    Library,
    Quick,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct SpaceMeta {
    pub space_id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub hide: bool,
    #[serde(default)]
    pub deleted: bool,
    #[serde(default)]
    pub kind: SpaceKind,
    #[serde(default)]
    pub order: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint_path: Option<String>,
    /// Content-change counter: bumped after a sync round that uploaded/merged notes in this
    /// space; used by the delete-vs-edit rule (edits win over a delete).
    #[serde(default)]
    pub touched: u64,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct AllSpace {
    pub v: u8,
    #[serde(default)]
    pub seq: u64,
    #[serde(default)]
    pub spaces: BTreeMap<String, SpaceMeta>,
}

impl AllSpace {
    pub fn empty() -> Self {
        AllSpace { v: ALLSPACE_FORMAT, seq: 0, spaces: BTreeMap::new() }
    }
    pub fn validate(&self) -> Result<(), SyncError> {
        if self.v != ALLSPACE_FORMAT {
            return Err(SyncError::UnsupportedFormat(format!("all_space v{}", self.v)));
        }
        for (id, m) in &self.spaces {
            if id.is_empty() || id.len() > 128 || id.contains('/') {
                return Err(SyncError::CorruptManifest(format!("bad space id {id:?}")));
            }
            if m.space_id != *id {
                return Err(SyncError::CorruptManifest(format!("space id mismatch {id:?}")));
            }
            if m.kind == SpaceKind::Quick && id != QUICK_SPACE_ID {
                return Err(SyncError::CorruptManifest(format!("quick space must use id {QUICK_SPACE_ID}")));
            }
        }
        Ok(())
    }
}

fn allspace_aad(vault_id: &str, base: &str) -> Vec<u8> {
    format!("all-space-v1:{vault_id}:{base}").into_bytes()
}

fn gzip(data: &[u8]) -> Result<Vec<u8>, SyncError> {
    let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::new(6));
    enc.write_all(data)?;
    Ok(enc.finish()?)
}

fn gunzip(data: &[u8]) -> Result<Vec<u8>, SyncError> {
    let mut dec = flate2::read::GzDecoder::new(data);
    let mut out = Vec::new();
    dec.read_to_end(&mut out).map_err(|e| SyncError::CorruptManifest(format!("all_space gunzip: {e}")))?;
    Ok(out)
}

pub fn encrypt_allspace(vk: &VaultKey, vault_id: &str, base: &str, a: &AllSpace) -> Result<Vec<u8>, SyncError> {
    a.validate()?;
    let json = serde_json::to_vec(a)?;
    let gz = gzip(&json)?;
    Ok(seal(vk, &allspace_aad(vault_id, base), &gz))
}

pub fn decrypt_allspace(vk: &VaultKey, vault_id: &str, base: &str, body: &[u8]) -> Result<AllSpace, SyncError> {
    let gz = open(vk, &allspace_aad(vault_id, base), body)
        .map_err(|_| SyncError::CorruptManifest("all_space decrypt failed".into()))?;
    let json = gunzip(&gz)?;
    let a: AllSpace = serde_json::from_slice(&json)
        .map_err(|e| SyncError::CorruptManifest(format!("all_space json: {e}")))?;
    a.validate()?;
    Ok(a)
}

fn pick_str(base: Option<&str>, l: &str, r: &str) -> String {
    if l == r {
        return l.to_string();
    }
    match base {
        Some(b) if l == b => r.to_string(),
        Some(b) if r == b => l.to_string(),
        _ => {
            // Deterministic tie-break independent of which side is called local.
            if sha256_hex(l.as_bytes()) >= sha256_hex(r.as_bytes()) {
                l.to_string()
            } else {
                r.to_string()
            }
        }
    }
}

fn pick_bool(base: Option<bool>, l: bool, r: bool) -> bool {
    if l == r {
        return l;
    }
    match base {
        Some(b) if l == b => r,
        Some(b) if r == b => l,
        _ => l && r, // both changed differently: hidden wins (conservative)
    }
}

fn pick_u64(base: Option<u64>, l: u64, r: u64) -> u64 {
    if l == r {
        return l;
    }
    match base {
        Some(b) if l == b => r,
        Some(b) if r == b => l,
        _ => l.max(r),
    }
}

fn pick_opt_str(base: Option<&Option<String>>, l: &Option<String>, r: &Option<String>) -> Option<String> {
    if l == r {
        return l.clone();
    }
    match base {
        Some(b) if l == b => r.clone(),
        Some(b) if r == b => l.clone(),
        _ => {
            let ls = l.clone().unwrap_or_default();
            let rs = r.clone().unwrap_or_default();
            if sha256_hex(ls.as_bytes()) >= sha256_hex(rs.as_bytes()) { l.clone() } else { r.clone() }
        }
    }
}

/// Merge two changed entries for the same space (both differ from base).
fn merge_changed(base: Option<&SpaceMeta>, l: &SpaceMeta, r: &SpaceMeta) -> SpaceMeta {
    let touched = l.touched.max(r.touched);
    // Delete vs edit: a real delete only wins when the other side neither edited content
    // (`touched` unchanged) nor changed any metadata relative to base.
    if l.deleted != r.deleted {
        let (del, keep) = if l.deleted { (l, r) } else { (r, l) };
        let keep_edited = match base {
            Some(b) => {
                keep.touched > b.touched
                    || keep.name != b.name
                    || keep.hide != b.hide
                    || keep.order != b.order
                    || keep.kind != b.kind
            }
            None => true, // added on one side while deleted on the other: keep it
        };
        if keep_edited {
            let mut out = keep.clone();
            out.deleted = false;
            out.touched = touched.max(del.touched);
            return out;
        }
        let mut out = del.clone();
        out.deleted = true;
        out.touched = touched;
        return out;
    }
    // Both not deleted (or both deleted): field-level 3-way merge.
    let b = base;
    SpaceMeta {
        space_id: l.space_id.clone(),
        name: pick_str(b.map(|x| x.name.as_str()), &l.name, &r.name),
        hide: pick_bool(b.map(|x| x.hide), l.hide, r.hide),
        deleted: l.deleted && r.deleted,
        kind: if l.kind == r.kind {
            l.kind
        } else {
            match b {
                Some(x) if l.kind == x.kind => r.kind,
                Some(x) if r.kind == x.kind => l.kind,
                _ => l.kind.min(r.kind),
            }
        },
        order: pick_u64(b.map(|x| x.order as u64), l.order as u64, r.order as u64) as u32,
        hint_path: pick_opt_str(b.map(|x| &x.hint_path), &l.hint_path, &r.hint_path),
        touched,
    }
}

/// Deterministic, symmetric 3-way merge of the registry (spec docs/all-space-sync.md §3).
pub fn merge_allspace(base: Option<&AllSpace>, local: &AllSpace, remote: &AllSpace) -> AllSpace {
    let mut ids: BTreeSet<&String> = BTreeSet::new();
    ids.extend(local.spaces.keys());
    ids.extend(remote.spaces.keys());
    if let Some(b) = base {
        ids.extend(b.spaces.keys());
    }
    let mut out = AllSpace::empty();
    for id in ids {
        let b = base.and_then(|b| b.spaces.get(id));
        let l = local.spaces.get(id);
        let r = remote.spaces.get(id);
        let merged = match (b, l, r) {
            (_, Some(l), Some(r)) => {
                if l == r {
                    Some(l.clone())
                } else if b == Some(l) {
                    Some(r.clone())
                } else if b == Some(r) {
                    Some(l.clone())
                } else {
                    Some(merge_changed(b, l, r))
                }
            }
            (Some(b), Some(l), None) => {
                if l == b {
                    // Remote removed it from the registry while we did not change it: treat as
                    // deleted locally (only possible for spaces outside the normal tombstones).
                    let mut d = l.clone();
                    d.deleted = true;
                    Some(d)
                } else {
                    Some(l.clone())
                }
            }
            (Some(b), None, Some(r)) => {
                if r == b {
                    let mut d = r.clone();
                    d.deleted = true;
                    Some(d)
                } else {
                    Some(r.clone())
                }
            }
            (None, Some(l), None) => Some(l.clone()),
            (None, None, Some(r)) => Some(r.clone()),
            (Some(_), None, None) => None,
            (None, None, None) => None,
        };
        if let Some(m) = merged {
            out.spaces.insert(id.clone(), m);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::create_vault;

    fn meta(id: &str, name: &str) -> SpaceMeta {
        SpaceMeta {
            space_id: id.into(),
            name: name.into(),
            hide: false,
            deleted: false,
            kind: SpaceKind::Library,
            order: 0,
            hint_path: None,
            touched: 0,
        }
    }
    fn reg(ms: &[SpaceMeta]) -> AllSpace {
        let mut a = AllSpace::empty();
        for m in ms {
            a.spaces.insert(m.space_id.clone(), m.clone());
        }
        a
    }

    #[test]
    fn encrypt_roundtrip_and_tamper() {
        let (hdr, vk) = create_vault("p").unwrap();
        let a = reg(&[meta("s1", "note")]);
        let body = encrypt_allspace(&vk, &hdr.vault_id, "base", &a).unwrap();
        assert_eq!(decrypt_allspace(&vk, &hdr.vault_id, "base", &body).unwrap(), a);
        assert!(decrypt_allspace(&vk, &hdr.vault_id, "other", &body).is_err());
        let mut bad = body.clone();
        let n = bad.len();
        bad[n - 1] ^= 1;
        assert!(decrypt_allspace(&vk, &hdr.vault_id, "base", &bad).is_err());
    }

    #[test]
    fn merge_is_symmetric_and_handles_fields() {
        let b = reg(&[meta("s1", "old"), meta("s2", "two")]);
        let mut l = b.clone();
        l.spaces.get_mut("s1").unwrap().name = "renamed".into();
        l.spaces.get_mut("s2").unwrap().hide = true;
        let mut r = b.clone();
        r.spaces.get_mut("s2").unwrap().hide = true; // same change
        r.spaces.get_mut("s1").unwrap().order = 3;
        r.spaces.insert("s3".into(), meta("s3", "new-remote"));
        let a = merge_allspace(Some(&b), &l, &r);
        let c = merge_allspace(Some(&b), &r, &l);
        assert_eq!(a, c, "merge must be symmetric");
        assert_eq!(a.spaces["s1"].name, "renamed");
        assert_eq!(a.spaces["s1"].order, 3);
        assert!(a.spaces["s2"].hide);
        assert!(a.spaces.contains_key("s3"));
    }

    #[test]
    fn delete_vs_edit_keeps_edit() {
        let b = reg(&[meta("s1", "note")]);
        let mut del = b.clone();
        del.spaces.get_mut("s1").unwrap().deleted = true;
        // other side edited content: touched grew
        let mut edit = b.clone();
        edit.spaces.get_mut("s1").unwrap().touched = 1;
        let a = merge_allspace(Some(&b), &del, &edit);
        assert!(!a.spaces["s1"].deleted, "edit beats delete");
        assert_eq!(a.spaces["s1"].touched, 1);
        let c = merge_allspace(Some(&b), &edit, &del);
        assert_eq!(a, c);
        // untouched other side: delete wins
        let b2 = b.clone();
        let a2 = merge_allspace(Some(&b), &del, &b2);
        assert!(a2.spaces["s1"].deleted);
        let c2 = merge_allspace(Some(&b), &b2, &del);
        assert_eq!(a2, c2);
    }

    #[test]
    fn both_rename_differently_is_deterministic() {
        let b = reg(&[meta("s1", "note")]);
        let mut l = b.clone();
        l.spaces.get_mut("s1").unwrap().name = "alpha".into();
        let mut r = b.clone();
        r.spaces.get_mut("s1").unwrap().name = "beta".into();
        let a = merge_allspace(Some(&b), &l, &r);
        let c = merge_allspace(Some(&b), &r, &l);
        assert_eq!(a, c);
        assert!(a.spaces["s1"].name == "alpha" || a.spaces["s1"].name == "beta");
    }

    #[test]
    fn same_name_spaces_with_different_ids_coexist() {
        let b = AllSpace::empty();
        let l = reg(&[meta("id-a", "note")]);
        let r = reg(&[meta("id-b", "note")]);
        let a = merge_allspace(Some(&b), &l, &r);
        assert_eq!(a.spaces.len(), 2);
    }
}
