//! Sync round engine (spec §8), synchronous single-threaded implementation used by tests, the
//! simulator and the app worker. It implements the persistent crash-safety protocol:
//! commit-intent (§8.7), staging+journal apply transactions (§8.6), pending state promotion and
//! rollback/RemoteReset guards. (The app's UI-thread ApplyRequest split is layered on top by the
//! bridge; this module performs the same transaction synchronously.)

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::crypto::{decrypt_blob, encrypt_blob, sha256_hex, VaultKey};
use crate::error::SyncError;
use crate::format::{
    decrypt_manifest, encrypt_manifest, Entry, HistoryRef, Kind, LocalState, Manifest, NoteState, MAX_HISTORY,
    MAX_OBJECT_SIZE,
};
use crate::merge::merge_note;
use crate::remote::{FetchResult, PutOutcome, Remote};
use crate::scan::{scan, LocalSnapshot};
use crate::state::{atomic_write, StateStore};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocalChange {
    Unchanged { uuid: String },
    Modified { uuid: String, path: String, sha: String },
    Deleted { uuid: String },
    New { uuid: String, path: String, sha: String },
    Gone { uuid: String, path: String },
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RoundStats {
    pub uploaded_blobs: usize,
    pub downloaded_blobs: usize,
    pub merged_notes: usize,
    pub conflicts: usize,
    pub skipped: Vec<(String, String)>, // (uuid, reason)
    /// Number of filesystem operations applied to the library by this round.
    pub applied_ops: usize,
    /// Library-relative paths touched by `applied_ops` (Write/Delete path, Rename from+to).
    pub applied_paths: Vec<String>,
}

fn record_applied_ops(stats: &mut RoundStats, ops: &[ApplyOp]) {
    stats.applied_ops = ops.len();
    stats.applied_paths.clear();
    for op in ops {
        match op {
            ApplyOp::Write { path, .. } | ApplyOp::Delete { path } => stats.applied_paths.push(path.clone()),
            ApplyOp::Rename { from, to } => {
                stats.applied_paths.push(from.clone());
                stats.applied_paths.push(to.clone());
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RoundOutcome {
    Unchanged,
    Synced(RoundStats),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApplyOp {
    Write { path: String, bytes: Vec<u8> },
    Delete { path: String },
    Rename { from: String, to: String },
}

/// Test hook: return `Err(SimulatedCrash)` at a specific point of a round, leaving all
/// persistent artifacts exactly as a real crash would.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CrashPoint {
    AfterIntentWritten,
    AfterPutBeforeJournal,
    AfterJournalWritten,
    MidStage,
    AfterInstallBeforeState,
    AfterStatePromote,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
struct CommitIntent {
    v: u8,
    seq: u64,
    body_sha256: String,
    manifest: Manifest,
    new_state: LocalState,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
enum FinalSource {
    Bytes { idx: usize, sha: String },
    RenamedFrom { from: String, sha: String },
}

#[derive(Serialize, Deserialize, Clone, Debug)]
struct FinalEntry {
    path: String,
    source: FinalSource,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
struct ApplyJournal {
    v: u8,
    seq: u64,
    finals: Vec<FinalEntry>,
    deletes: Vec<String>,
    affected: Vec<String>,
    new_state: LocalState,
    cached_manifest: Manifest,
}

fn change_uuid(c: &LocalChange) -> &str {
    match c {
        LocalChange::Unchanged { uuid }
        | LocalChange::Modified { uuid, .. }
        | LocalChange::Deleted { uuid }
        | LocalChange::New { uuid, .. }
        | LocalChange::Gone { uuid, .. } => uuid,
    }
}

/* ── classification (spec §6.2) ── */

pub fn classify(state: &LocalState, snap: &LocalSnapshot) -> Vec<LocalChange> {
    let mut out = Vec::new();
    let mut claimed: BTreeSet<String> = BTreeSet::new();
    // Pass 1: claim paths of active records that still exist on disk.
    for (uuid, rec) in &state.notes {
        if rec.gone {
            continue;
        }
        if snap.files.contains_key(&rec.path) {
            claimed.insert(rec.path.clone());
            let f = &snap.files[&rec.path];
            if rec.base_sha.as_deref() == Some(f.sha.as_str())
                && rec.base_path.as_deref() == Some(rec.path.as_str())
            {
                out.push(LocalChange::Unchanged { uuid: uuid.clone() });
            } else {
                out.push(LocalChange::Modified { uuid: uuid.clone(), path: rec.path.clone(), sha: f.sha.clone() });
            }
        }
    }
    // Pass 2: active records whose path vanished -> rename by content hash, else deleted.
    for (uuid, rec) in &state.notes {
        if rec.gone || snap.files.contains_key(&rec.path) {
            continue;
        }
        let base_sha = rec.base_sha.clone();
        let cand = base_sha.as_ref().and_then(|bs| {
            snap.files
                .values()
                .find(|f| !claimed.contains(&f.path) && &f.sha == bs)
                .map(|f| f.path.clone())
        });
        match cand {
            Some(p) => {
                claimed.insert(p.clone());
                let f = &snap.files[&p];
                out.push(LocalChange::Modified { uuid: uuid.clone(), path: p, sha: f.sha.clone() });
            }
            None => out.push(LocalChange::Deleted { uuid: uuid.clone() }),
        }
    }
    // Pass 3: gone records -> revived if their path is back, otherwise stay gone.
    for (uuid, rec) in &state.notes {
        if !rec.gone {
            continue;
        }
        if let Some(f) = snap.files.get(&rec.path) {
            if !claimed.contains(&rec.path) {
                claimed.insert(rec.path.clone());
                out.push(LocalChange::New { uuid: uuid.clone(), path: rec.path.clone(), sha: f.sha.clone() });
                continue;
            }
        }
        out.push(LocalChange::Gone { uuid: uuid.clone(), path: rec.path.clone() });
    }
    // Pass 4: unclaimed files are new notes/assets.
    for (path, f) in &snap.files {
        if claimed.contains(path) {
            continue;
        }
        let uuid = uuid::Uuid::now_v7().to_string();
        out.push(LocalChange::New { uuid, path: path.clone(), sha: f.sha.clone() });
    }
    out
}

/* ── path helpers ── */

fn add_suffix(path: &str, n: u32) -> String {
    let (dir, file) = match path.rfind('/') {
        Some(i) => (&path[..=i], &path[i + 1..]),
        None => ("", path),
    };
    let suffix = format!(" ({n})");
    match file.rfind('.') {
        Some(dot) if dot > 0 => format!("{dir}{}{}{}", &file[..dot], suffix, &file[dot..]),
        _ => format!("{dir}{file}{suffix}"),
    }
}

/// Deterministic rename of colliding live paths (spec §8.2): group by path, uuid sort ascending,
/// first keeps the path, the rest get ` (2)`, ` (3)` … avoiding every live path.
fn dedupe_paths(manifest: &mut Manifest, state: &mut LocalState) {
    let mut groups: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (uuid, e) in &manifest.entries {
        if !e.deleted {
            groups.entry(e.path.clone()).or_default().push(uuid.clone());
        }
    }
    let mut occupied: BTreeSet<String> = manifest
        .entries
        .values()
        .filter(|e| !e.deleted)
        .map(|e| e.path.clone())
        .collect();
    let colliding: Vec<(String, Vec<String>)> = groups
        .into_iter()
        .filter(|(_, ids)| ids.len() > 1)
        .map(|(p, mut ids)| {
            ids.sort();
            (p, ids)
        })
        .collect();
    for (path, ids) in colliding {
        // The first uuid keeps the original path; remove the rest from occupied temporarily.
        for uuid in ids.iter().skip(1) {
            let old = manifest.entries.get(uuid).map(|e| e.path.clone()).unwrap_or_default();
            occupied.remove(&old);
        }
        for uuid in ids.iter().skip(1) {
            let mut n = 2u32;
            let mut cand = add_suffix(&path, n);
            while occupied.contains(&cand) {
                n += 1;
                cand = add_suffix(&path, n);
            }
            occupied.insert(cand.clone());
            if let Some(e) = manifest.entries.get_mut(uuid) {
                e.path = cand.clone();
            }
            if let Some(ns) = state.notes.get_mut(uuid) {
                ns.path = cand.clone();
                if ns.base_path.is_some() {
                    ns.base_path = Some(cand.clone());
                }
            }
        }
    }
}

/// Update the persisted local path mapping without needing the vault key (used by the app
/// worker for `WorkerCmd::Renamed`). Returns true when a record changed.
pub fn rename_in_state(store: &StateStore, old_path: &str, new_path: &str) -> Result<bool, SyncError> {
    let mut state = store.load_state()?;
    let mut changed = false;
    for rec in state.notes.values_mut() {
        if !rec.gone && rec.path == old_path {
            rec.path = new_path.to_string();
            changed = true;
            break;
        }
    }
    if changed {
        store.save_state(&state)?;
    }
    Ok(changed)
}

/* ── engine ── */

pub struct Engine {
    pub vault_id: String,
    pub sync_id: String,
    pub vault_key: VaultKey,
    pub remote: Arc<dyn Remote>,
    pub store: StateStore,
    pub library_root: PathBuf,
    pub state: LocalState,
    crash_point: Option<CrashPoint>,
}

impl Engine {
    pub fn open(
        library_root: PathBuf,
        state_dir: PathBuf,
        vault_id: String,
        sync_id: String,
        vault_key: VaultKey,
        remote: Arc<dyn Remote>,
    ) -> Result<Self, SyncError> {
        let store = StateStore::new(state_dir);
        let state = store.load_state()?;
        Ok(Engine { vault_id, sync_id, vault_key, remote, store, library_root, state, crash_point: None })
    }

    pub fn set_crash_point(&mut self, cp: Option<CrashPoint>) {
        self.crash_point = cp;
    }

    fn maybe_crash(&self, pt: CrashPoint) -> Result<(), SyncError> {
        if self.crash_point == Some(pt) {
            Err(SyncError::SimulatedCrash)
        } else {
            Ok(())
        }
    }

    fn intent_path(&self) -> PathBuf {
        self.store.dir.join("commit-intent.json")
    }

    fn journal_path(&self) -> PathBuf {
        self.store.dir.join("apply-journal.json")
    }

    fn staging_dir(&self, seq: u64) -> PathBuf {
        self.store.dir.join("staging").join(seq.to_string())
    }

    /// Hidden staging path in the same directory as `path` (atomic same-volume rename).
    fn stage_path(&self, seq: u64, path: &str) -> PathBuf {
        let p = Path::new(path);
        let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("file");
        let staged = format!(".{name}.syncstage-{seq}");
        match p.parent() {
            Some(dir) if !dir.as_os_str().is_empty() => self.library_root.join(dir).join(staged),
            _ => self.library_root.join(staged),
        }
    }

    /// App-level rename notification (spec `WorkerCmd::Renamed`): update the local path mapping
    /// and persist state immediately so a crash doesn't lose the mapping.
    pub fn notify_rename(&mut self, old_path: &str, new_path: &str) -> Result<(), SyncError> {
        if rename_in_state(&self.store, old_path, new_path)? {
            self.state = self.store.load_state()?;
        }
        Ok(())
    }

    fn manifest_key(&self) -> String {
        format!("v1/{}/manifest.bin", self.sync_id)
    }

    fn blob_key(&self, hash: &str) -> String {
        format!("v1/{}/blobs/{}/{}", self.sync_id, &hash[..2], hash)
    }

    fn read_local(&self, path: &str, overrides: &BTreeMap<String, Vec<u8>>, expect_sha: &str) -> Result<Vec<u8>, SyncError> {
        let bytes = match overrides.get(path) {
            Some(b) => b.clone(),
            None => std::fs::read(self.library_root.join(path))?,
        };
        if sha256_hex(&bytes) != expect_sha {
            // Local changed after the snapshot: report as a retryable race.
            return Err(SyncError::RetryConflict);
        }
        Ok(bytes)
    }

    fn remote_plain(&self, entry: &Entry, downloaded: &mut usize) -> Result<Vec<u8>, SyncError> {
        let key = self.blob_key(&entry.blob);
        let obj = self.remote.get(&key)?.ok_or_else(|| SyncError::CorruptBlob(format!("missing blob {key}")))?;
        *downloaded += 1;
        decrypt_blob(&self.vault_key, &self.vault_id, &self.sync_id, &entry.plain_sha, &obj.body)
    }

    fn queue_blob(&self, uploads: &mut BTreeMap<String, Vec<u8>>, plain: &[u8]) -> (String, String) {
        let (key, ct, sha) = encrypt_blob(&self.vault_key, &self.vault_id, &self.sync_id, plain);
        uploads.entry(key.clone()).or_insert(ct);
        (key, sha)
    }

    fn push_history(
        &self,
        history: &[HistoryRef],
        losers: &[Vec<u8>],
        uploads: &mut BTreeMap<String, Vec<u8>>,
    ) -> Vec<HistoryRef> {
        let mut out = history.to_vec();
        for l in losers {
            let sha = sha256_hex(l);
            if out.iter().any(|h| h.plain_sha == sha) {
                continue;
            }
            let (key, ct, _) = encrypt_blob(&self.vault_key, &self.vault_id, &self.sync_id, l);
            uploads.entry(key.clone()).or_insert(ct);
            out.push(HistoryRef { blob: key, plain_sha: sha });
        }
        while out.len() > MAX_HISTORY {
            out.remove(0);
        }
        out
    }

    /// Run one sync round; retries internally on manifest CAS conflicts (412).
    pub fn sync_round(
        &mut self,
        overrides: &BTreeMap<String, Vec<u8>>,
        allow_remote_reset: bool,
    ) -> Result<RoundOutcome, SyncError> {
        for _ in 0..6 {
            match self.sync_once(overrides, allow_remote_reset) {
                Err(SyncError::RetryConflict) => continue,
                other => return other,
            }
        }
        Err(SyncError::RetryConflict)
    }

    fn sync_once(
        &mut self,
        overrides: &BTreeMap<String, Vec<u8>>,
        allow_remote_reset: bool,
    ) -> Result<RoundOutcome, SyncError> {
        let manifest_key = self.manifest_key();

        // ── 0. crash recovery: finish an interrupted apply transaction, then a commit intent ──
        let mut dl_dummy = 0usize;
        let recovered_paths = self.recover_journal()?.unwrap_or_default();
        if let Some(out) = self.recover_intent(overrides, &mut dl_dummy)? {
            return Ok(out);
        }

        // ── 1. fetch remote manifest ──
        let mut remote_unchanged = false;
        let mut remote_body_sha: Option<String> = None;
        let (remote_manifest, remote_etag): (Manifest, Option<String>) =
            match self.remote.get_if_changed(&manifest_key, self.state.last_etag.as_deref())? {
                FetchResult::NotModified => {
                    remote_unchanged = true;
                    let cached = self
                        .store
                        .load_cached_manifest()?
                        .ok_or_else(|| SyncError::CorruptManifest("304 without cached manifest".into()))?;
                    (cached, self.state.last_etag.clone())
                }
                FetchResult::Missing => {
                    if self.state.last_etag.is_some() || self.state.last_seq > 0 {
                        if !allow_remote_reset {
                            return Err(SyncError::RemoteReset);
                        }
                    }
                    (Manifest::empty(), None)
                }
                FetchResult::Modified(obj) => {
                    let sha = sha256_hex(&obj.body);
                    let m = decrypt_manifest(&self.vault_key, &self.vault_id, &self.sync_id, &obj.body)?;
                    if m.seq < self.state.last_seq
                        || (m.seq == self.state.last_seq
                            && self
                                .state
                                .last_manifest_sha
                                .as_deref()
                                .is_some_and(|s| s != sha.as_str()))
                    {
                        return Err(SyncError::RollbackSuspected(format!(
                            "seq {} < last_seq {}",
                            m.seq, self.state.last_seq
                        )));
                    }
                    remote_body_sha = Some(sha);
                    (m, Some(obj.etag))
                }
            };

        // ── 2/3. snapshot + classify ──
        let snap = scan(&self.library_root, overrides)?;
        let mut changes = classify(&self.state, &snap);
        // First-ever sync on this device: pair pre-existing local files with remote entries by
        // path (spec §8.2). Non-first sync never pairs by path (dedupe renames instead).
        let fresh = self.state.last_etag.is_none() && self.state.last_seq == 0 && self.state.notes.is_empty();
        if fresh {
            let remote_by_path: BTreeMap<String, String> = remote_manifest
                .entries
                .iter()
                .filter(|(_, e)| !e.deleted)
                .map(|(u, e)| (e.path.clone(), u.clone()))
                .collect();
            let mut remapped: BTreeMap<String, LocalChange> = BTreeMap::new();
            for ch in changes.drain(..) {
                match ch {
                    LocalChange::New { uuid, path, sha } => match remote_by_path.get(&path) {
                        Some(ru) => {
                            remapped.insert(
                                ru.clone(),
                                LocalChange::Modified { uuid: ru.clone(), path, sha },
                            );
                        }
                        None => {
                            remapped.insert(uuid.clone(), LocalChange::New { uuid, path, sha });
                        }
                    },
                    other => {
                        let u = change_uuid(&other).to_string();
                        remapped.insert(u, other);
                    }
                }
            }
            changes = remapped.into_values().collect();
        }
        let all_unchanged = changes.iter().all(|c| matches!(c, LocalChange::Unchanged { .. }));
        if all_unchanged && remote_unchanged {
            if recovered_paths.is_empty() {
                return Ok(RoundOutcome::Unchanged);
            }
            // A crash-interrupted apply was completed during recovery: report the touched paths
            // so the UI reloads the changed files even though the round itself was a no-op.
            let mut stats = RoundStats::default();
            stats.applied_ops = recovered_paths.len();
            stats.applied_paths = recovered_paths;
            return Ok(RoundOutcome::Synced(stats));
        }

        let mut stats = RoundStats::default();
        let mut skipped_paths: BTreeSet<String> = BTreeSet::new();
        let mut uploads: BTreeMap<String, Vec<u8>> = BTreeMap::new(); // blob_key -> ciphertext
        let mut new_manifest = remote_manifest.clone(); // seq stays remote.seq until commit
        let mut new_state = self.state.clone();
        let changes_by_uuid: BTreeMap<String, &LocalChange> = changes
            .iter()
            .map(|c| {
                let uuid = match c {
                    LocalChange::Unchanged { uuid }
                    | LocalChange::Modified { uuid, .. }
                    | LocalChange::Deleted { uuid }
                    | LocalChange::New { uuid, .. }
                    | LocalChange::Gone { uuid, .. } => uuid.clone(),
                };
                (uuid, c)
            })
            .collect();

        let mut uuids: BTreeSet<String> = BTreeSet::new();
        uuids.extend(self.state.notes.keys().cloned());
        uuids.extend(changes_by_uuid.keys().cloned());
        uuids.extend(remote_manifest.entries.keys().cloned());

        for uuid in &uuids {
            let st_old = self.state.notes.get(uuid).cloned();
            let ch = changes_by_uuid.get(uuid).copied();

            #[derive(Clone)]
            enum L {
                Same { path: String, sha: String },
                Edit { path: String, sha: String },
                Del,
                None,
                Gone,
            }
            let l = match ch {
                Some(LocalChange::Unchanged { .. }) => {
                    let s = st_old.as_ref().expect("unchanged implies state record");
                    L::Same { path: s.path.clone(), sha: s.base_sha.clone().unwrap_or_default() }
                }
                Some(LocalChange::Modified { path, sha, .. }) => L::Edit { path: path.clone(), sha: sha.clone() },
                Some(LocalChange::New { path, sha, .. }) => L::Edit { path: path.clone(), sha: sha.clone() },
                Some(LocalChange::Deleted { .. }) => L::Del,
                Some(LocalChange::Gone { .. }) => L::Gone,
                None => L::None,
            };
            // The kind of the locally known file (for new local entries).
            let local_kind = match &l {
                L::Edit { path, .. } => snap.files.get(path).map(|f| f.kind).unwrap_or(Kind::Note),
                _ => Kind::Note,
            };
            if let L::Edit { path, .. } = &l {
                if snap.files.get(path).map(|f| f.size > MAX_OBJECT_SIZE).unwrap_or(false) {
                    stats.skipped.push((uuid.clone(), format!("file too large: {path}")));
                    skipped_paths.insert(path.clone());
                    continue;
                }
            }

            let r_old = remote_manifest.entries.get(uuid);
            enum R<'a> {
                None,
                Del(&'a Entry),
                Same(&'a Entry),
                Edit(&'a Entry),
            }
            let base_sha = st_old.as_ref().and_then(|s| s.base_sha.clone());
            let base_path = st_old.as_ref().and_then(|s| s.base_path.clone());
            let r = match r_old {
                None => R::None,
                Some(e) if e.deleted => R::Del(e),
                Some(e) => match (&base_sha, &base_path) {
                    (Some(bs), Some(bp)) if bs == &e.plain_sha && bp.as_str() == e.path.as_str() => R::Same(e),
                    _ => R::Edit(e),
                },
            };

            // Helper closures for state updates.
            let set_active = |ns: &mut LocalState, path: &str, sha: &str| {
                ns.notes.insert(
                    uuid.clone(),
                    NoteState { path: path.to_string(), base_path: Some(path.to_string()), base_sha: Some(sha.to_string()), gone: false },
                );
            };
            let set_gone = |ns: &mut LocalState, path: &str| {
                ns.notes.insert(
                    uuid.clone(),
                    NoteState { path: path.to_string(), base_path: None, base_sha: None, gone: true },
                );
            };

            match (l, r) {
                (L::None, R::None) => {}
                (L::None, R::Del(e)) => {
                    set_gone(&mut new_state, &e.path);
                }
                (L::None, R::Same(e)) | (L::None, R::Edit(e)) => {
                    set_active(&mut new_state, &e.path, &e.plain_sha);
                }
                (L::Gone, R::None) => {
                    new_state.notes.remove(uuid);
                }
                (L::Gone, R::Del(e)) => {
                    set_gone(&mut new_state, &e.path);
                }
                (L::Gone, R::Same(e)) => {
                    set_gone(&mut new_state, &e.path);
                }
                (L::Gone, R::Edit(e)) => {
                    set_active(&mut new_state, &e.path, &e.plain_sha);
                }
                (L::Same { .. }, R::Same(_)) => {}
                (L::Same { .. }, R::Edit(e)) => {
                    set_active(&mut new_state, &e.path, &e.plain_sha);
                }
                (L::Same { path, .. }, R::Del(e)) => {
                    let _ = e;
                    set_gone(&mut new_state, &path);
                }
                (L::Same { path, sha }, R::None) => {
                    // Remote lost the entry (only reachable after an explicit remote reset).
                    if let Some((key, _sha)) = match remote_manifest.find_reusable_blob(&sha) {
                        Some(blob) => Some((blob, sha.clone())),
                        None => None,
                    } {
                        let e = Entry {
                            kind: snap.files.get(&path).map(|f| f.kind).unwrap_or(Kind::Note),
                            path: path.clone(),
                            blob: key,
                            plain_sha: sha.clone(),
                            size: snap.files.get(&path).map(|f| f.size).unwrap_or(0),
                            deleted: false,
                            history: vec![],
                        };
                        new_manifest.entries.insert(uuid.clone(), e);
                    } else {
                        let bytes = self.read_local(&path, overrides, &sha)?;
                        let (key, psha) = self.queue_blob(&mut uploads, &bytes);
                        let e = Entry {
                            kind: snap.files.get(&path).map(|f| f.kind).unwrap_or(Kind::Note),
                            path: path.clone(),
                            blob: key,
                            plain_sha: psha.clone(),
                            size: bytes.len() as u64,
                            deleted: false,
                            history: vec![],
                        };
                        new_manifest.entries.insert(uuid.clone(), e);
                    }
                    set_active(&mut new_state, &path, &sha);
                }
                (L::Edit { path, sha }, R::Same(e)) => {
                    // Only local changed: content and/or path.
                    if Some(&sha) == base_sha.as_ref() {
                        // Path-only change: reuse the existing blob/history.
                        let mut e2 = e.clone();
                        e2.path = path.clone();
                        new_manifest.entries.insert(uuid.clone(), e2);
                    } else {
                        let bytes = self.read_local(&path, overrides, &sha)?;
                        let (key, psha) = match remote_manifest.find_reusable_blob(&sha) {
                            Some(b) => (b, sha.clone()),
                            None => self.queue_blob(&mut uploads, &bytes),
                        };
                        let e2 = Entry {
                            kind: local_kind,
                            path: path.clone(),
                            blob: key,
                            plain_sha: psha.clone(),
                            size: bytes.len() as u64,
                            deleted: false,
                            history: e.history.clone(),
                        };
                        new_manifest.entries.insert(uuid.clone(), e2);
                    }
                    set_active(&mut new_state, &path, &sha);
                }
                (L::Edit { path, sha }, R::None) => {
                    let bytes = self.read_local(&path, overrides, &sha)?;
                    let (key, psha) = match remote_manifest.find_reusable_blob(&sha) {
                        Some(b) => (b, sha.clone()),
                        None => self.queue_blob(&mut uploads, &bytes),
                    };
                    let e2 = Entry {
                        kind: local_kind,
                        path: path.clone(),
                        blob: key,
                        plain_sha: psha.clone(),
                        size: bytes.len() as u64,
                        deleted: false,
                        history: vec![],
                    };
                    new_manifest.entries.insert(uuid.clone(), e2);
                    set_active(&mut new_state, &path, &sha);
                }
                (L::Edit { path, sha }, R::Del(e)) => {
                    // Delete vs edit: keep the edit (resurrect), preserving remote history.
                    let bytes = self.read_local(&path, overrides, &sha)?;
                    let (key, psha) = match remote_manifest.find_reusable_blob(&sha) {
                        Some(b) => (b, sha.clone()),
                        None => self.queue_blob(&mut uploads, &bytes),
                    };
                    let e2 = Entry {
                        kind: local_kind,
                        path: path.clone(),
                        blob: key,
                        plain_sha: psha.clone(),
                        size: bytes.len() as u64,
                        deleted: false,
                        history: e.history.clone(),
                    };
                    new_manifest.entries.insert(uuid.clone(), e2);
                    set_active(&mut new_state, &path, &sha);
                }
                (L::Edit { path: lpath, sha: lsha }, R::Edit(re)) => {
                    // Both changed: merge content and path.
                    let local_bytes = self.read_local(&lpath, overrides, &lsha)?;
                    let remote_bytes = if re.plain_sha == lsha {
                        local_bytes.clone()
                    } else {
                        self.remote_plain(re, &mut stats.downloaded_blobs)?
                    };
                    let (merged, conflicts, losers) = if lsha == re.plain_sha {
                        (local_bytes.clone(), 0usize, Vec::new())
                    } else if re.kind == Kind::Asset {
                        let (w, l) = if lsha >= re.plain_sha {
                            (local_bytes.clone(), remote_bytes.clone())
                        } else {
                            (remote_bytes.clone(), local_bytes.clone())
                        };
                        (w, 1usize, vec![l])
                    } else {
                        let base_bytes = st_old
                            .as_ref()
                            .and_then(|s| s.base_sha.as_ref())
                            .and_then(|bs| self.store.load_base(uuid, bs));
                        let m = merge_note(base_bytes.as_deref(), &local_bytes, &remote_bytes);
                        (m.text, m.conflicts, m.losers)
                    };
                    stats.merged_notes += 1;
                    stats.conflicts += conflicts;
                    let merged_sha = sha256_hex(&merged);

                    let path_l_changed = match &base_path {
                        Some(bp) => lpath.as_str() != bp.as_str(),
                        None => true,
                    };
                    let path_r_changed = match &base_path {
                        Some(bp) => re.path.as_str() != bp.as_str(),
                        None => true,
                    };
                    let chosen_path = if path_l_changed && !path_r_changed {
                        lpath.clone()
                    } else if path_r_changed && !path_l_changed {
                        re.path.clone()
                    } else if path_l_changed && path_r_changed {
                        if lpath == re.path {
                            lpath.clone()
                        } else if sha256_hex(lpath.as_bytes()) >= sha256_hex(re.path.as_bytes()) {
                            lpath.clone()
                        } else {
                            re.path.clone()
                        }
                    } else {
                        base_path.clone().unwrap_or_else(|| lpath.clone())
                    };

                    let blob = if merged_sha == re.plain_sha {
                        re.blob.clone()
                    } else if merged_sha == lsha {
                        match remote_manifest.find_reusable_blob(&merged_sha) {
                            Some(b) => b,
                            None => self.queue_blob(&mut uploads, &merged).0,
                        }
                    } else {
                        self.queue_blob(&mut uploads, &merged).0
                    };
                    let history = self.push_history(&re.history, &losers, &mut uploads);
                    let e2 = Entry {
                        kind: re.kind,
                        path: chosen_path.clone(),
                        blob,
                        plain_sha: merged_sha.clone(),
                        size: merged.len() as u64,
                        deleted: false,
                        history,
                    };
                    new_manifest.entries.insert(uuid.clone(), e2);
                    set_active(&mut new_state, &chosen_path, &merged_sha);
                    // Remember merged content so reconcile picks it up if needed (also uploaded).
                    let _ = local_kind;
                }
                (L::Del, R::Same(e)) => {
                    // Only local delete: tombstone, keeping blob fields.
                    let mut e2 = e.clone();
                    e2.deleted = true;
                    new_manifest.entries.insert(uuid.clone(), e2);
                    let p = st_old.as_ref().map(|s| s.path.clone()).unwrap_or_else(|| e.path.clone());
                    set_gone(&mut new_state, &p);
                }
                (L::Del, R::Edit(e)) => {
                    // Local delete vs remote edit: keep the edit.
                    set_active(&mut new_state, &e.path, &e.plain_sha);
                }
                (L::Del, R::Del(e)) => {
                    set_gone(&mut new_state, &e.path);
                }
                (L::Del, R::None) => {
                    new_state.notes.remove(uuid);
                }
            }
        }

        // Path uniqueness across live entries.
        dedupe_paths(&mut new_manifest, &mut new_state);

        // ── upload blobs ──
        let upload_keys: Vec<String> = uploads.keys().cloned().collect();
        for key in upload_keys {
            let ct = &uploads[&key];
            let k = self.blob_key(&key);
            match self.remote.put_create(&k, ct)? {
                PutOutcome::Written { .. } | PutOutcome::PreconditionFailed => {
                    stats.uploaded_blobs += 1;
                }
            }
        }

        // ── commit manifest (with commit-intent journal, spec §8.7) ──
        let entries_changed = new_manifest.entries != remote_manifest.entries;
        let (new_etag, new_seq, new_body_sha): (Option<String>, u64, Option<String>) = if entries_changed {
            new_manifest.seq = remote_manifest.seq + 1;
            let body = encrypt_manifest(&self.vault_key, &self.vault_id, &self.sync_id, &new_manifest)?;
            let body_sha = sha256_hex(&body);
            let intent = CommitIntent {
                v: 1,
                seq: new_manifest.seq,
                body_sha256: body_sha.clone(),
                manifest: new_manifest.clone(),
                new_state: new_state.clone(),
            };
            atomic_write(&self.intent_path(), &serde_json::to_vec(&intent)?)?;
            self.maybe_crash(CrashPoint::AfterIntentWritten)?;
            let res = match &remote_etag {
                Some(etag) => self.remote.put_update(&manifest_key, &body, etag),
                None => self.remote.put_create(&manifest_key, &body),
            };
            let etag = match res {
                Ok(PutOutcome::Written { etag }) => etag,
                Ok(PutOutcome::PreconditionFailed) => {
                    let _ = std::fs::remove_file(self.intent_path());
                    return Err(SyncError::RetryConflict);
                }
                Err(e) => {
                    let _ = std::fs::remove_file(self.intent_path());
                    return Err(e.into());
                }
            };
            (Some(etag), new_manifest.seq, Some(body_sha))
        } else {
            (
                remote_etag.clone().or_else(|| self.state.last_etag.clone()),
                remote_manifest.seq,
                remote_body_sha.clone().or_else(|| self.state.last_manifest_sha.clone()),
            )
        };

        let mut final_state = new_state;
        final_state.last_etag = new_etag;
        final_state.last_seq = new_seq;
        final_state.last_manifest_sha = new_body_sha;

        // Crash after PUT landed but before any local work: intent recovery must finish without
        // re-running merge (spec §8.7).
        if entries_changed {
            self.write_bases(&new_manifest, &final_state, overrides, &mut stats.downloaded_blobs)?;
            self.maybe_crash(CrashPoint::AfterPutBeforeJournal)?;
        } else {
            self.write_bases(&new_manifest, &final_state, overrides, &mut stats.downloaded_blobs)?;
        }
        let ops = self.reconcile_ops(&new_manifest, &self.state, overrides, &mut stats.downloaded_blobs, &skipped_paths)?;
        record_applied_ops(&mut stats, &ops);
        if !recovered_paths.is_empty() {
            stats.applied_ops += recovered_paths.len();
            stats.applied_paths.extend(recovered_paths);
        }
        if ops.is_empty() {
            self.store.save_cached_manifest(&new_manifest)?;
            self.store.save_state(&final_state)?;
            self.maybe_crash(CrashPoint::AfterStatePromote)?;
        } else {
            self.run_apply(new_manifest.seq, &ops, &final_state, &new_manifest)?;
        }
        if entries_changed {
            let _ = std::fs::remove_file(self.intent_path());
        }
        self.state = final_state;

        Ok(RoundOutcome::Synced(stats))
    }

    /* ── crash-safety helpers (spec §8.6, §8.7) ── */

    fn write_bases(
        &self,
        manifest: &Manifest,
        state: &LocalState,
        overrides: &BTreeMap<String, Vec<u8>>,
        downloaded: &mut usize,
    ) -> Result<(), SyncError> {
        let mut writes: Vec<(String, String, Vec<u8>)> = Vec::new();
        let mut keeps: Vec<(String, String)> = Vec::new();
        for (uuid, ns) in &state.notes {
            if ns.gone {
                continue;
            }
            let Some(bsha) = ns.base_sha.clone() else { continue };
            let Some(e) = manifest.entries.get(uuid).filter(|e| !e.deleted) else { continue };
            if e.plain_sha != bsha {
                continue;
            }
            let from_disk = std::fs::read(self.library_root.join(&e.path))
                .ok()
                .filter(|b| sha256_hex(b) == bsha);
            let bytes = match from_disk {
                Some(b) => Some(b),
                None => self.desired_bytes(e, overrides, downloaded).ok(),
            };
            if let Some(b) = bytes {
                writes.push((uuid.clone(), bsha.clone(), b));
                keeps.push((uuid.clone(), bsha));
            }
        }
        for (uuid, sha, bytes) in writes {
            self.store.save_base(&uuid, &sha, &bytes)?;
        }
        for (uuid, keep) in keeps {
            self.store.cleanup_bases(&uuid, &keep);
        }
        Ok(())
    }

    /// Final manifest vs physical disk reconciliation (spec §8.1). Re-scans the library so it can
    /// also be used by intent recovery.
    fn reconcile_ops(
        &self,
        new_manifest: &Manifest,
        old_state: &LocalState,
        overrides: &BTreeMap<String, Vec<u8>>,
        downloaded: &mut usize,
        skipped_paths: &BTreeSet<String>,
    ) -> Result<Vec<ApplyOp>, SyncError> {
        let snap = scan(&self.library_root, overrides)?;
        let changes = classify(old_state, &snap);
        let fresh = old_state.last_etag.is_none() && old_state.last_seq == 0 && old_state.notes.is_empty();
        let remote_by_path: BTreeMap<String, String> = if fresh {
            new_manifest
                .entries
                .iter()
                .filter(|(_, e)| !e.deleted)
                .map(|(u, e)| (e.path.clone(), u.clone()))
                .collect()
        } else {
            BTreeMap::new()
        };
        let mut local_disk: BTreeMap<String, (String, Option<String>)> = BTreeMap::new();
        for ch in &changes {
            match ch {
                LocalChange::Unchanged { uuid } => {
                    if let Some(st) = old_state.notes.get(uuid) {
                        if !skipped_paths.contains(&st.path) {
                            let disk = snap.files.get(&st.path).and_then(|f| f.disk_sha.clone());
                            local_disk.insert(uuid.clone(), (st.path.clone(), disk));
                        }
                    }
                }
                LocalChange::Modified { uuid, path, .. } => {
                    if !skipped_paths.contains(path) {
                        let disk = snap.files.get(path).and_then(|f| f.disk_sha.clone());
                        local_disk.insert(uuid.clone(), (path.clone(), disk));
                    }
                }
                LocalChange::New { uuid, path, .. } => {
                    if skipped_paths.contains(path) {
                        continue;
                    }
                    let disk = snap.files.get(path).and_then(|f| f.disk_sha.clone());
                    if let Some(ru) = remote_by_path.get(path) {
                        local_disk.insert(ru.clone(), (path.clone(), disk));
                    } else {
                        local_disk.insert(uuid.clone(), (path.clone(), disk));
                    }
                }
                LocalChange::Deleted { .. } | LocalChange::Gone { .. } => {}
            }
        }

        let mut ops: Vec<ApplyOp> = Vec::new();
        let live_uuids: BTreeSet<String> = new_manifest
            .entries
            .iter()
            .filter(|(_, e)| !e.deleted)
            .map(|(u, _)| u.clone())
            .collect();
        let mut all_uuids: BTreeSet<String> = live_uuids;
        all_uuids.extend(local_disk.keys().cloned());
        for uuid in &all_uuids {
            let desired = new_manifest.entries.get(uuid).filter(|e| !e.deleted);
            let disk = local_disk.get(uuid);
            // A skipped (oversized/invalid) local file must never be clobbered or deleted by the
            // reconcile pass: leave it untouched for a later round.
            if desired.is_some_and(|e| skipped_paths.contains(&e.path))
                || disk.is_some_and(|(p, _)| skipped_paths.contains(p))
            {
                continue;
            }
            match (disk, desired) {
                (None, None) => {}
                (None, Some(e)) => {
                    let bytes = self.desired_bytes(e, overrides, downloaded)?;
                    ops.push(ApplyOp::Write { path: e.path.clone(), bytes });
                }
                (Some((dpath, _)), None) => {
                    // Never delete a local file the engine has no record of (e.g. a brand-new file
                    // skipped this round): only records we already track can be tombstoned.
                    if old_state.notes.contains_key(uuid) {
                        ops.push(ApplyOp::Delete { path: dpath.clone() });
                    }
                }
                (Some((dpath, dsha)), Some(e)) => {
                    let same_path = dpath == &e.path;
                    let same_sha = dsha.as_deref() == Some(e.plain_sha.as_str());
                    if same_path && same_sha {
                    } else if same_sha {
                        ops.push(ApplyOp::Rename { from: dpath.clone(), to: e.path.clone() });
                    } else if same_path {
                        let bytes = self.desired_bytes(e, overrides, downloaded)?;
                        ops.push(ApplyOp::Write { path: e.path.clone(), bytes });
                    } else {
                        let bytes = self.desired_bytes(e, overrides, downloaded)?;
                        ops.push(ApplyOp::Write { path: e.path.clone(), bytes });
                        ops.push(ApplyOp::Delete { path: dpath.clone() });
                    }
                }
            }
        }
        Ok(ops)
    }

    fn run_apply(
        &self,
        seq: u64,
        ops: &[ApplyOp],
        new_state: &LocalState,
        cached: &Manifest,
    ) -> Result<(), SyncError> {
        let sdir = self.staging_dir(seq);
        let _ = std::fs::remove_dir_all(&sdir);
        std::fs::create_dir_all(&sdir)?;
        let mut finals: Vec<FinalEntry> = Vec::new();
        let mut deletes: Vec<String> = Vec::new();
        let mut affected: BTreeSet<String> = BTreeSet::new();
        let mut idx = 0usize;
        let mut writes: Vec<(usize, Vec<u8>)> = Vec::new();
        for op in ops {
            match op {
                ApplyOp::Write { path, bytes } => {
                    let sha = sha256_hex(bytes);
                    writes.push((idx, bytes.clone()));
                    finals.push(FinalEntry { path: path.clone(), source: FinalSource::Bytes { idx, sha } });
                    affected.insert(path.clone());
                    idx += 1;
                }
                ApplyOp::Rename { from, to } => {
                    let sha = std::fs::read(self.library_root.join(from)).map(|b| sha256_hex(&b)).unwrap_or_default();
                    finals.push(FinalEntry {
                        path: to.clone(),
                        source: FinalSource::RenamedFrom { from: from.clone(), sha },
                    });
                    affected.insert(from.clone());
                    affected.insert(to.clone());
                }
                ApplyOp::Delete { path } => {
                    deletes.push(path.clone());
                    affected.insert(path.clone());
                }
            }
        }
        for (i, b) in &writes {
            atomic_write(&sdir.join(format!("{i}.bin")), b)?;
        }
        let affected: Vec<String> = affected.into_iter().collect();
        let journal = ApplyJournal {
            v: 1,
            seq,
            finals: finals.clone(),
            deletes: deletes.clone(),
            affected: affected.clone(),
            new_state: new_state.clone(),
            cached_manifest: cached.clone(),
        };
        atomic_write(&self.journal_path(), &serde_json::to_vec(&journal)?)?;
        self.maybe_crash(CrashPoint::AfterJournalWritten)?;
        self.execute_transaction(seq, &finals, &affected, new_state, cached)
    }

    /// Idempotent staging transaction (spec §8.6 steps 3–7 + pending state promotion).
    fn execute_transaction(
        &self,
        seq: u64,
        finals: &[FinalEntry],
        affected: &[String],
        new_state: &LocalState,
        cached: &Manifest,
    ) -> Result<(), SyncError> {
        let target_sha: BTreeMap<&str, &str> = finals
            .iter()
            .map(|f| {
                let sha = match &f.source {
                    FinalSource::Bytes { sha, .. } | FinalSource::RenamedFrom { sha, .. } => sha.as_str(),
                };
                (f.path.as_str(), sha)
            })
            .collect();

        // 3. Stage every existing affected path (skip an already-correct final target).
        let mut staged_any = false;
        for path in affected {
            if let Some(tsha) = target_sha.get(path.as_str()) {
                if let Ok(b) = std::fs::read(self.library_root.join(path)) {
                    if sha256_hex(&b) == *tsha {
                        continue;
                    }
                }
            }
            let p = self.library_root.join(path);
            let sp = self.stage_path(seq, path);
            if p.exists() && !sp.exists() {
                if let Some(par) = sp.parent() {
                    std::fs::create_dir_all(par)?;
                }
                std::fs::rename(&p, &sp)?;
                if !staged_any {
                    staged_any = true;
                    self.maybe_crash(CrashPoint::MidStage)?;
                }
            }
        }

        // 4. Install finals (path order, idempotent).
        let mut sorted: Vec<&FinalEntry> = finals.iter().collect();
        sorted.sort_by(|a, b| a.path.cmp(&b.path));
        for f in sorted {
            let tsha = match &f.source {
                FinalSource::Bytes { sha, .. } | FinalSource::RenamedFrom { sha, .. } => sha.as_str(),
            };
            let dest = self.library_root.join(&f.path);
            if let Ok(b) = std::fs::read(&dest) {
                if sha256_hex(&b) == tsha {
                    continue;
                }
            }
            match &f.source {
                FinalSource::Bytes { idx, .. } => {
                    let src = self.staging_dir(seq).join(format!("{idx}.bin"));
                    let Ok(bytes) = std::fs::read(&src) else { continue };
                    atomic_write(&dest, &bytes)?;
                }
                FinalSource::RenamedFrom { from, .. } => {
                    let sp = self.stage_path(seq, from);
                    if sp.exists() {
                        if let Some(par) = dest.parent() {
                            std::fs::create_dir_all(par)?;
                        }
                        std::fs::rename(&sp, &dest)?;
                    }
                }
            }
        }
        self.maybe_crash(CrashPoint::AfterInstallBeforeState)?;

        // 5. Remove staged leftovers (deletions and replaced sources).
        for path in affected {
            let sp = self.stage_path(seq, path);
            if sp.exists() {
                let _ = std::fs::remove_file(&sp);
            }
        }
        // 6/7. Promote cached manifest + state, then clean the journal.
        self.store.save_cached_manifest(cached)?;
        self.store.save_state(new_state)?;
        self.maybe_crash(CrashPoint::AfterStatePromote)?;
        let jp = self.journal_path();
        if jp.exists() {
            let _ = std::fs::remove_file(&jp);
        }
        let _ = std::fs::remove_dir_all(self.staging_dir(seq));
        Ok(())
    }

    fn recover_journal(&mut self) -> Result<Option<Vec<String>>, SyncError> {
        let jp = self.journal_path();
        if !jp.exists() {
            return Ok(None);
        }
        let j: ApplyJournal = serde_json::from_slice(&std::fs::read(&jp)?)
            .map_err(|e| SyncError::CorruptState(format!("apply journal: {e}")))?;
        self.execute_transaction(j.seq, &j.finals, &j.affected, &j.new_state, &j.cached_manifest)?;
        let _ = std::fs::remove_file(self.intent_path());
        self.state = self.store.load_state()?;
        Ok(Some(j.affected))
    }

    /// Spec §8.7: finish a commit whose PUT outcome is unknown without re-running merge.
    fn recover_intent(
        &mut self,
        overrides: &BTreeMap<String, Vec<u8>>,
        downloaded: &mut usize,
    ) -> Result<Option<RoundOutcome>, SyncError> {
        let ip = self.intent_path();
        if !ip.exists() {
            return Ok(None);
        }
        let intent: CommitIntent = match serde_json::from_slice(&std::fs::read(&ip)?) {
            Ok(i) => i,
            Err(e) => {
                return Err(SyncError::CorruptState(format!("commit intent: {e}")));
            }
        };
        let manifest_key = self.manifest_key();
        let Some(obj) = self.remote.get(&manifest_key)? else {
            let _ = std::fs::remove_file(&ip);
            return Ok(None);
        };
        let m = decrypt_manifest(&self.vault_key, &self.vault_id, &self.sync_id, &obj.body)?;
        if m.seq == intent.manifest.seq && m.entries == intent.manifest.entries {
            // Our PUT landed: complete locally from the intent, never re-merging.
            let mut ns = intent.new_state.clone();
            ns.last_etag = Some(obj.etag.clone());
            ns.last_seq = m.seq;
            ns.last_manifest_sha = Some(sha256_hex(&obj.body));
            self.write_bases(&m, &ns, overrides, downloaded)?;
            let ops = self.reconcile_ops(&m, &self.state, overrides, downloaded, &BTreeSet::new())?;
            let mut stats = RoundStats::default();
            record_applied_ops(&mut stats, &ops);
            if ops.is_empty() {
                self.store.save_cached_manifest(&m)?;
                self.store.save_state(&ns)?;
            } else {
                self.run_apply(m.seq, &ops, &ns, &m)?;
            }
            let _ = std::fs::remove_file(&ip);
            self.state = self.store.load_state()?;
            return Ok(Some(RoundOutcome::Synced(stats)));
        }
        if m.seq > intent.manifest.seq {
            // Superseded: first advance our base to our own committed manifest, then let the
            // normal round adopt the newer remote (fast path base == local).
            let mut ns = intent.new_state.clone();
            ns.last_etag = None;
            ns.last_seq = intent.manifest.seq;
            ns.last_manifest_sha = Some(intent.body_sha256.clone());
            self.write_bases(&intent.manifest, &ns, overrides, downloaded)?;
            let ops = self.reconcile_ops(&intent.manifest, &self.state, overrides, downloaded, &BTreeSet::new())?;
            if ops.is_empty() {
                self.store.save_cached_manifest(&intent.manifest)?;
                self.store.save_state(&ns)?;
            } else {
                self.run_apply(intent.manifest.seq, &ops, &ns, &intent.manifest)?;
            }
            let _ = std::fs::remove_file(&ip);
            self.state = self.store.load_state()?;
            return Ok(None);
        }
        // PUT never landed.
        let _ = std::fs::remove_file(&ip);
        Ok(None)
    }

    /// Bytes for a desired live manifest entry: local override/disk content if it matches the
    /// target hash, otherwise download + decrypt the blob.
    fn desired_bytes(
        &self,
        entry: &Entry,
        overrides: &BTreeMap<String, Vec<u8>>,
        downloaded: &mut usize,
    ) -> Result<Vec<u8>, SyncError> {
        if let Some(b) = overrides.get(&entry.path) {
            if sha256_hex(b) == entry.plain_sha {
                return Ok(b.clone());
            }
        }
        if let Ok(b) = std::fs::read(self.library_root.join(&entry.path)) {
            if sha256_hex(&b) == entry.plain_sha {
                return Ok(b);
            }
        }
        self.remote_plain(entry, downloaded)
    }
}

#[allow(dead_code)]
fn _unused(_: &Path) {}
