//! S3 sync bridge (design: docs/all-space-sync.md + docs/s3-sync-implementation.md §9.2).
//!
//! One encrypted remote **all_space** registry lists every space (library) with a stable
//! `space_id`; every non-deleted space is synced regardless of `hide`. `locate` paths stay
//! device-local. The heavy lifting is in the `notes-sync` crate; this module owns the app-side
//! worker thread, the GPUI event channel and `sync.json` config (Secret Key / passphrase live in
//! the OS keychain).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, TryRecvError};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use notes_sync::allspace::{
    decrypt_allspace, encrypt_allspace, merge_allspace, AllSpace, SpaceKind, SpaceMeta, QUICK_SPACE_ID,
};
use notes_sync::crypto::{open as vault_open, VaultHeader, VaultKey};
use notes_sync::engine::RoundStats;
use notes_sync::remote::s3::{S3Config, S3Remote};
use notes_sync::remote::{PutOutcome, Remote};
use notes_sync::vault::{open_or_create_vault, probe, recovery_code_for, unlock_with_recovery};
use notes_sync::{Engine, SyncError};
use serde::{Deserialize, Serialize};

pub const SYNC_FILE: &str = "sync.json";

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SyncConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub endpoint: String,
    #[serde(default)]
    pub region: String,
    #[serde(default)]
    pub bucket: String,
    #[serde(default)]
    pub prefix: String,
    #[serde(default)]
    pub access_key: String,
    /// Secret key: kept in the OS keychain, never written to sync.json.
    #[serde(skip)]
    pub secret_key: String,
    /// Vault passphrase: kept in the OS keychain, never written to sync.json.
    #[serde(skip)]
    pub passphrase: String,
    /// Recovery code (in-memory only, never persisted): alternative way to unlock the vault.
    #[serde(skip)]
    pub recovery_code: String,
    /// Remote vault subdirectory under the prefix (generated once).
    #[serde(default)]
    pub sync_id: String,
    /// Legacy v0.1.x field (ignored by the v2 all_space model; kept for migration + serde compat).
    #[serde(default)]
    pub library_id: String,
}

const KEYCHAIN_SERVICE: &str = "apple-notes-sync";

fn kc_get(account: &str) -> Option<String> {
    let e = keyring::Entry::new(KEYCHAIN_SERVICE, account).ok()?;
    e.get_password().ok().filter(|v| !v.is_empty())
}

fn kc_set(account: &str, value: &str) {
    let current = kc_get(account);
    if current.as_deref() == Some(value) || (current.is_none() && value.is_empty()) {
        return;
    }
    if let Ok(e) = keyring::Entry::new(KEYCHAIN_SERVICE, account) {
        if value.is_empty() {
            let _ = e.delete_credential();
        } else {
            let _ = e.set_password(value);
        }
    }
}

fn env_secret() -> Option<String> {
    std::env::var("APPLE_NOTES_SYNC_SECRET_KEY").ok().filter(|s| !s.trim().is_empty())
}
fn env_passphrase() -> Option<String> {
    std::env::var("APPLE_NOTES_SYNC_PASSPHRASE").ok().filter(|s| !s.is_empty())
}

impl SyncConfig {
    pub fn load(root: &Path) -> Self {
        let path = crate::store::app_conf_dir(root).join(SYNC_FILE);
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        let mut cfg: SyncConfig = serde_json::from_str(&text).unwrap_or_default();
        cfg.secret_key = env_secret().or_else(|| kc_get("secret_key")).unwrap_or_default();
        cfg.passphrase = env_passphrase().or_else(|| kc_get("passphrase")).unwrap_or_default();
        if cfg.secret_key.is_empty() || cfg.passphrase.is_empty() {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) {
                let legacy_sk = v.get("secret_key").and_then(|x| x.as_str()).unwrap_or("");
                let legacy_pp = v.get("passphrase").and_then(|x| x.as_str()).unwrap_or("");
                let mut migrated = false;
                if cfg.secret_key.is_empty() && !legacy_sk.is_empty() {
                    cfg.secret_key = legacy_sk.to_string();
                    kc_set("secret_key", &cfg.secret_key);
                    migrated = true;
                }
                if cfg.passphrase.is_empty() && !legacy_pp.is_empty() {
                    cfg.passphrase = legacy_pp.to_string();
                    kc_set("passphrase", &cfg.passphrase);
                    migrated = true;
                }
                if migrated {
                    cfg.save(root);
                }
            }
        }
        cfg
    }

    pub fn save(&self, root: &Path) {
        let dir = crate::store::app_conf_dir(root);
        let _ = std::fs::create_dir_all(&dir);
        if env_secret().is_none() {
            kc_set("secret_key", &self.secret_key);
        }
        if env_passphrase().is_none() {
            kc_set("passphrase", &self.passphrase);
        }
        if let Ok(t) = serde_json::to_string_pretty(self) {
            let _ = std::fs::write(dir.join(SYNC_FILE), t);
        }
    }

    fn normalized(&self) -> Self {
        let mut c = self.clone();
        c.endpoint = c.endpoint.trim().trim_end_matches('/').to_string();
        c.region = c.region.trim().to_string();
        c.bucket = c.bucket.trim().to_string();
        c.prefix = c.prefix.trim().trim_matches('/').to_string();
        c.access_key = c.access_key.trim().to_string();
        c.secret_key = c.secret_key.trim().to_string();
        c
    }

    pub fn missing(&self) -> Vec<&'static str> {
        let mut m = Vec::new();
        if self.endpoint.trim().is_empty() {
            m.push("Endpoint");
        }
        if self.region.trim().is_empty() {
            m.push("Region");
        }
        if self.bucket.trim().is_empty() {
            m.push("Bucket");
        }
        if self.access_key.trim().is_empty() {
            m.push("Access Key");
        }
        if self.secret_key.trim().is_empty() {
            m.push("Secret Key");
        }
        if self.passphrase.is_empty() && self.recovery_code.trim().is_empty() {
            m.push("口令");
        }
        m
    }

    fn s3(&self) -> S3Config {
        let c = self.normalized();
        S3Config {
            endpoint: c.endpoint,
            region: c.region,
            bucket: c.bucket,
            prefix: c.prefix,
            access_key: c.access_key,
            secret_key: c.secret_key,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SyncStatus {
    Disabled,
    Idle { last_ok: Option<u64>, detail: String },
    Syncing,
    Error(String),
    Untested,
}

impl SyncStatus {
    pub fn label(&self) -> String {
        match self {
            SyncStatus::Disabled => "未启用".into(),
            SyncStatus::Untested => "未同步".into(),
            SyncStatus::Syncing => "同步中…".into(),
            SyncStatus::Idle { detail, .. } => format!("已同步：{detail}"),
            SyncStatus::Error(e) => format!("同步失败：{e}"),
        }
    }
}

pub type ReloadAck = Arc<(Mutex<bool>, Condvar)>;

#[derive(Clone)]
pub struct ReloadInfo {
    pub overrides_used: BTreeMap<String, Vec<u8>>,
    pub focus_before: Option<Vec<u8>>,
    /// App-relative note ids whose files the worker wrote/renamed/deleted on disk this round.
    /// Notes outside this set kept their old disk bytes, so the UI can keep its newer buffer.
    pub written_paths: BTreeSet<String>,
    pub ack: ReloadAck,
}

impl ReloadInfo {
    pub fn acknowledge(&self) {
        let (m, cv) = &*self.ack;
        let mut g = m.lock().unwrap();
        *g = true;
        cv.notify_all();
    }
}

#[derive(Clone, Debug)]
pub enum SyncEvent {
    Status(SyncStatus),
    Reload {
        overrides_used: BTreeMap<String, Vec<u8>>,
        focus_before: Option<Vec<u8>>,
        written_paths: BTreeSet<String>,
        ack: ReloadAck,
    },
    Log(String),
    RecoveryCode(String),
}

enum SyncCmd {
    Wake { overrides: BTreeMap<String, Vec<u8>>, focus: Option<String> },
    ResetRemote,
    Probe,
    ShowRecovery,
    Renamed { old: String, new: String },
    Stop,
}

pub struct SyncController {
    cfg: Arc<Mutex<SyncConfig>>,
    root: PathBuf,
    tx: Option<Sender<SyncCmd>>,
    handle: Option<JoinHandle<()>>,
    pub rx: Receiver<SyncEvent>,
    pub status: SyncStatus,
    pub last_log: Vec<String>,
    pub recovery_code: Option<String>,
    busy: Arc<AtomicBool>,
}

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// The single 总空间 lives at `<prefix>/v1/`: there is no per-device/sync ID anymore.
const ROOT_BASE: &str = "v1";
const ALLSPACE_KEY: &str = "v1/all_space.json";

fn space_engine_sync_id(space_id: &str) -> String {
    format!("spaces/{space_id}")
}

fn unlock_vault(remote: &dyn Remote, c: &SyncConfig) -> Result<(VaultHeader, VaultKey), SyncError> {
    if !c.passphrase.is_empty() {
        let (hdr, vk, _etag) = open_or_create_vault(remote, &c.passphrase)?;
        Ok((hdr, vk))
    } else if !c.recovery_code.trim().is_empty() {
        let (hdr, vk, _etag) = unlock_with_recovery(remote, &c.recovery_code)?;
        Ok((hdr, vk))
    } else {
        Err(SyncError::Vault("未填写口令或恢复码".into()))
    }
}

/// Cached vault key for the worker: Argon2id (KEK derivation) is expensive, so it runs once per
/// config/passphrase instead of once per space per round. Cleared on any round error (remote
/// vault wiped/recreated) or when the config changes (cache key mismatch).
#[derive(Clone)]
struct VaultCache {
    key: String,
    hdr: VaultHeader,
    vk: VaultKey,
}

fn vault_cache_key(c: &SyncConfig) -> String {
    let n = c.normalized();
    notes_sync::crypto::sha256_hex(
        format!("{}\n{}\n{}\n{}\n{}\n{}", n.endpoint, n.region, n.bucket, n.prefix, n.passphrase, n.recovery_code).as_bytes(),
    )
}

fn cached_unlock(remote: &dyn Remote, c: &SyncConfig, cache: &mut Option<VaultCache>) -> Result<(VaultHeader, VaultKey), SyncError> {
    let key = vault_cache_key(c);
    if let Some(v) = cache.as_ref() {
        if v.key == key {
            return Ok((v.hdr.clone(), v.vk.clone()));
        }
    }
    let (hdr, vk) = unlock_vault(remote, c)?;
    *cache = Some(VaultCache { key, hdr: hdr.clone(), vk: vk.clone() });
    Ok((hdr, vk))
}

/* ── local all_space state + libraries ── */

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
struct LocalAllSpaceState {
    #[serde(default)]
    snapshot: Option<AllSpace>,
    #[serde(default)]
    dismissed: Vec<String>,
    #[serde(default)]
    legacy_map: BTreeMap<String, String>,
}

fn allspace_state_path(root: &Path) -> PathBuf {
    crate::store::app_conf_dir(root).join("sync").join("all_space.local.json")
}

fn load_allspace_state(root: &Path) -> LocalAllSpaceState {
    std::fs::read_to_string(allspace_state_path(root))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

fn save_allspace_state(root: &Path, st: &LocalAllSpaceState) {
    let p = allspace_state_path(root);
    if let Some(dir) = p.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(t) = serde_json::to_string_pretty(st) {
        let _ = std::fs::write(p, t);
    }
}

fn quick_library() -> crate::store::Library {
    crate::store::Library {
        id: QUICK_SPACE_ID.into(),
        name: crate::store::QUICK_DIR.into(),
        dir: crate::store::QUICK_DIR.into(),
        path: None,
        builtin: true,
        hidden: false,
        space_id: QUICK_SPACE_ID.into(),
    }
}

/// libraries.json entries (all, including hidden) + the built-in quick space first.
fn load_sync_libraries(root: &Path) -> Vec<crate::store::Library> {
    let store = crate::store::Store { root: root.to_path_buf() };
    let mut libs: Vec<crate::store::Library> = store.load_libraries();
    libs.insert(0, quick_library());
    libs
}

fn save_sync_libraries(root: &Path, libs: &[crate::store::Library]) {
    let store = crate::store::Store { root: root.to_path_buf() };
    let user: Vec<crate::store::Library> = libs.iter().filter(|l| l.id != QUICK_SPACE_ID).cloned().collect();
    store.save_libraries(&user);
}

/// Give libraries their stable `space_id`: first adopt an unclaimed remote space with the same
/// display name (so upgrading both devices from v0.1.x matches the existing remote space instead
/// of creating a duplicate), otherwise assign a fresh UUID. Returns true if anything changed.
fn adopt_or_assign_space_ids(libs: &mut [crate::store::Library], remote: &AllSpace) -> bool {
    let mut changed = false;
    let mut claimed: BTreeSet<String> = libs
        .iter()
        .filter(|l| l.id != QUICK_SPACE_ID && !l.space_id.trim().is_empty())
        .map(|l| l.space_id.clone())
        .collect();
    for lib in libs.iter_mut() {
        if lib.id == QUICK_SPACE_ID {
            if lib.space_id != QUICK_SPACE_ID {
                lib.space_id = QUICK_SPACE_ID.into();
                changed = true;
            }
            continue;
        }
        if !lib.space_id.trim().is_empty() {
            continue;
        }
        if let Some(m) = remote
            .spaces
            .values()
            .find(|m| m.kind == SpaceKind::Library && !m.deleted && m.name == lib.name && !claimed.contains(&m.space_id))
        {
            lib.space_id = m.space_id.clone();
        } else {
            lib.space_id = uuid::Uuid::now_v7().to_string();
        }
        claimed.insert(lib.space_id.clone());
        changed = true;
    }
    changed
}

fn build_local_registry(libs: &[crate::store::Library], state: &LocalAllSpaceState) -> AllSpace {
    let dismissed: BTreeSet<&String> = state.dismissed.iter().collect();
    let mut reg = AllSpace::empty();
    for (i, lib) in libs.iter().enumerate() {
        if lib.id != QUICK_SPACE_ID && dismissed.contains(&lib.space_id) {
            continue;
        }
        let base_meta = state.snapshot.as_ref().and_then(|b| b.spaces.get(&lib.space_id));
        let kind = if lib.id == QUICK_SPACE_ID { SpaceKind::Quick } else { SpaceKind::Library };
        reg.spaces.insert(
            lib.space_id.clone(),
            SpaceMeta {
                space_id: lib.space_id.clone(),
                name: lib.name.clone(),
                hide: lib.hidden,
                deleted: false,
                kind,
                order: i as u32,
                hint_path: lib.path.clone(),
                touched: base_meta.map(|m| m.touched).unwrap_or(0),
            },
        );
    }
    if let Some(base) = &state.snapshot {
        for (id, m) in &base.spaces {
            if m.deleted || m.kind == SpaceKind::Quick || reg.spaces.contains_key(id) || dismissed.contains(id) {
                continue;
            }
            // Present in the last snapshot but missing locally: a local deletion.
            let mut d = m.clone();
            d.deleted = true;
            reg.spaces.insert(id.clone(), d);
        }
    }
    reg
}

/// Apply the merged registry to the local libraries (create discovered ones, update name/hide,
/// delete removed ones including their folder). Returns log lines.
fn apply_registry(
    root: &Path,
    libs: &mut Vec<crate::store::Library>,
    merged: &AllSpace,
    state: &mut LocalAllSpaceState,
) -> (Vec<String>, bool) {
    let mut logs = Vec::new();
    let mut changed = false;
    let mut dismissed: BTreeSet<String> = state.dismissed.iter().cloned().collect();
    let ids: Vec<String> = merged.spaces.keys().cloned().collect();
    for id in ids {
        let m = &merged.spaces[&id];
        if m.kind == SpaceKind::Quick || id == QUICK_SPACE_ID {
            continue;
        }
        if m.deleted {
            if let Some(pos) = libs.iter().position(|l| l.space_id == id) {
                let lib = libs.remove(pos);
                let folder = lib.disk_root(root);
                let sane = folder != root && folder.parent().is_some() && folder.file_name().is_some();
                if sane && folder.exists() {
                    if let Err(e) = std::fs::remove_dir_all(&folder) {
                        logs.push(format!("删除本地库 {} 失败：{e}", lib.name));
                    }
                }
                dismissed.insert(id.clone());
                changed = true;
                logs.push(format!("已删除远端移除的文档库：{}", lib.name));
            } else {
                dismissed.insert(id.clone());
            }
            continue;
        }
        if let Some(lib) = libs.iter_mut().find(|l| l.space_id == id) {
            if lib.name != m.name {
                lib.name = m.name.clone();
                changed = true;
            }
            if lib.hidden != m.hide {
                lib.hidden = m.hide;
                changed = true;
            }
        } else {
            let base_dir = crate::data::file_name(&m.name);
            let mut dir = base_dir.clone();
            let mut n = 2;
            while libs.iter().any(|l| l.dir == dir) || root.join(&dir).exists() {
                dir = crate::data::numbered(&base_dir, n);
                n += 1;
            }
            let lib_root = root.join(&dir);
            let _ = std::fs::create_dir_all(lib_root.join("备忘录"));
            let _ = std::fs::create_dir_all(lib_root.join(crate::store::CONF).join("editor"));
            let _ = std::fs::create_dir_all(lib_root.join(crate::store::ASSETS));
            libs.push(crate::store::Library {
                id: format!("lib-{}", uuid::Uuid::now_v7()),
                name: m.name.clone(),
                dir,
                path: None,
                builtin: false,
                hidden: m.hide,
                space_id: id.clone(),
            });
            dismissed.remove(&id);
            changed = true;
            logs.push(format!("发现远端文档库：{}", m.name));
        }
    }
    dismissed.retain(|id| merged.spaces.get(id).map(|m| m.deleted).unwrap_or(false));
    state.dismissed = dismissed.into_iter().collect();
    (logs, changed)
}

/* ── legacy v0.1.x migration ── */

fn legacy_library_key(lib: &crate::store::Library) -> String {
    if lib.builtin || lib.is_icloud() {
        lib.id.clone()
    } else {
        format!("lib-{}", &notes_sync::crypto::sha256_hex(lib.name.as_bytes())[..12])
    }
}

fn put_overwrite(remote: &dyn Remote, key: &str, body: &[u8]) -> Result<(), SyncError> {
    match remote.put_create(key, body)? {
        PutOutcome::Written { .. } => Ok(()),
        PutOutcome::PreconditionFailed => {
            if let Some(o) = remote.get(key)? {
                match remote.put_update(key, body, &o.etag)? {
                    PutOutcome::Written { .. } => Ok(()),
                    PutOutcome::PreconditionFailed => Err(SyncError::RetryConflict),
                }
            } else {
                Ok(())
            }
        }
    }
}

/// Legacy manifests/blobs had their `sync_id` (path) bound into the AEAD AAD, so they cannot be
/// copied byte-for-byte into a new `spaces/<id>/` path. Decrypt with the legacy sync id, then
/// re-encrypt the manifest and every referenced blob with `new_sync_id`.
fn reencrypt_legacy_manifest(
    remote: &dyn Remote,
    vk: &VaultKey,
    vault_id: &str,
    legacy_sync_id: &str,
    legacy_manifest_body: &[u8],
    new_sync_id: &str,
) -> Result<(), SyncError> {
    let mut m = notes_sync::decrypt_manifest(vk, vault_id, legacy_sync_id, legacy_manifest_body)?;
    let mut reencrypt_blob = |old_blob: &str, plain_sha: &str| -> Result<String, SyncError> {
        let old_key = format!("v1/{legacy_sync_id}/blobs/{}/{}", &old_blob[..2], old_blob);
        let old_obj = remote
            .get(&old_key)?
            .ok_or_else(|| SyncError::CorruptBlob(format!("legacy blob missing: {old_key}")))?;
        let plain = notes_sync::crypto::decrypt_blob(vk, vault_id, legacy_sync_id, plain_sha, &old_obj.body)?;
        let (new_key, ct, _) = notes_sync::crypto::encrypt_blob(vk, vault_id, new_sync_id, &plain);
        let new_obj_key = format!("v1/{new_sync_id}/blobs/{}/{}", &new_key[..2], new_key);
        match remote.put_create(&new_obj_key, &ct)? {
            PutOutcome::Written { .. } | PutOutcome::PreconditionFailed => {}
        }
        Ok(new_key)
    };
    let keys: Vec<String> = m.entries.keys().cloned().collect();
    for k in keys {
        let Some(e) = m.entries.get_mut(&k) else { continue };
        let old_blob = e.blob.clone();
        let was_deleted = e.deleted;
        match reencrypt_blob(&old_blob, &e.plain_sha) {
            Ok(new_key) => e.blob = new_key,
            Err(err) => {
                // A tombstone's blob is never needed for syncing; keep the legacy key rather than
                // failing the whole space migration if that object is gone.
                if !was_deleted {
                    return Err(err);
                }
            }
        }
        let old_hist = std::mem::take(&mut e.history);
        for h in old_hist {
            if let Ok(new_key) = reencrypt_blob(&h.blob, &h.plain_sha) {
                e.history.push(notes_sync::HistoryRef { blob: new_key, plain_sha: h.plain_sha });
            }
        }
    }
    let new_body = notes_sync::encrypt_manifest(vk, vault_id, new_sync_id, &m)?;
    put_overwrite(remote, &format!("v1/{new_sync_id}/manifest.bin"), &new_body)?;
    Ok(())
}

/// Merge a candidate (old-encrypted) manifest into the already-migrated manifest of the same
/// space at `new_sync_id` (used when the same space_id — typically `quick` — exists in several
/// old layouts/devices). Entries are unioned by path; re-encrypts candidate blobs to the new AAD.
fn merge_manifest_into_new(
    remote: &dyn Remote,
    vk: &VaultKey,
    vault_id: &str,
    new_sync_id: &str,
    candidate_decrypt_id: &str,
    candidate_body: &[u8],
) -> Result<(), SyncError> {
    let key = format!("v1/{new_sync_id}/manifest.bin");
    let Some(existing) = remote.get(&key)? else {
        return reencrypt_legacy_manifest(remote, vk, vault_id, candidate_decrypt_id, candidate_body, new_sync_id);
    };
    let Ok(mut base_m) = notes_sync::decrypt_manifest(vk, vault_id, new_sync_id, &existing.body) else {
        return reencrypt_legacy_manifest(remote, vk, vault_id, candidate_decrypt_id, candidate_body, new_sync_id);
    };
    let mut cand = notes_sync::decrypt_manifest(vk, vault_id, candidate_decrypt_id, candidate_body)?;
    let mut reencrypt_blob = |old_blob: &str, plain_sha: &str| -> Result<String, SyncError> {
        let old_key = format!("v1/{candidate_decrypt_id}/blobs/{}/{}", &old_blob[..2], old_blob);
        let old_obj = remote
            .get(&old_key)?
            .ok_or_else(|| SyncError::CorruptBlob(format!("legacy blob missing: {old_key}")))?;
        let plain = notes_sync::crypto::decrypt_blob(vk, vault_id, candidate_decrypt_id, plain_sha, &old_obj.body)?;
        let (new_key, ct, _) = notes_sync::crypto::encrypt_blob(vk, vault_id, new_sync_id, &plain);
        let new_obj_key = format!("v1/{new_sync_id}/blobs/{}/{}", &new_key[..2], new_key);
        match remote.put_create(&new_obj_key, &ct)? {
            PutOutcome::Written { .. } | PutOutcome::PreconditionFailed => {}
        }
        Ok(new_key)
    };
    for e in cand.entries.values_mut() {
        let old_blob = e.blob.clone();
        if let Ok(nb) = reencrypt_blob(&old_blob, &e.plain_sha) {
            e.blob = nb;
        } else if !e.deleted {
            return Err(SyncError::CorruptBlob(format!("candidate blob missing for {}", e.path)));
        }
        let old_hist = std::mem::take(&mut e.history);
        for h in old_hist {
            if let Ok(nb) = reencrypt_blob(&h.blob, &h.plain_sha) {
                e.history.push(notes_sync::HistoryRef { blob: nb, plain_sha: h.plain_sha });
            }
        }
    }
    let mut by_path: BTreeMap<String, String> = base_m.entries.iter().map(|(k, e)| (e.path.clone(), k.clone())).collect();
    for (ck, ce) in cand.entries {
        if let Some(ek) = by_path.get(&ce.path).cloned() {
            let Some(ee) = base_m.entries.get(&ek) else { continue };
            if ee.plain_sha == ce.plain_sha && ee.deleted == ce.deleted {
                continue;
            }
            if ce.deleted && !ee.deleted {
                continue; // live beats tombstone
            }
            if ee.deleted && !ce.deleted {
                base_m.entries.remove(&ek);
                by_path.insert(ce.path.clone(), ck.clone());
                base_m.entries.insert(ck, ce);
                continue;
            }
            if ce.deleted && ee.deleted {
                continue;
            }
            // Both live with different content: deterministic winner (larger plain_sha).
            if ce.plain_sha >= ee.plain_sha {
                base_m.entries.remove(&ek);
                by_path.insert(ce.path.clone(), ck.clone());
                base_m.entries.insert(ck, ce);
            }
        } else {
            by_path.insert(ce.path.clone(), ck.clone());
            base_m.entries.insert(ck, ce);
        }
    }
    let body = notes_sync::encrypt_manifest(vk, vault_id, new_sync_id, &base_m)?;
    put_overwrite(remote, &key, &body)
}

/// First v3 sync: the bucket still holds objects from the v0.2 (`v1/<sync_id>/all_space.json` +
/// `v1/<sync_id>/spaces/<id>/…`) and/or v0.1.x (`v1/<sync_id>/libs/<key>/…`, `v1/<sync_id>/manifest.bin`)
/// layouts. Merge everything found into the single new 总空间 (`v1/all_space.json` +
/// `v1/spaces/<space_id>/…`), re-encrypting manifest/blobs from their old path-bound AAD to the
/// new `spaces/<space_id>` AAD. Old objects are left in place as a backup.
fn migrate_all_old(
    remote: &dyn Remote,
    hdr: &VaultHeader,
    vk: &VaultKey,
) -> Result<AllSpace, SyncError> {
    let vault_id = &hdr.vault_id;
    let raw = remote.list("v1/")?;
    let rels: Vec<String> = raw
        .into_iter()
        .filter_map(|(k, _)| k.strip_prefix("v1/").map(|x| x.to_string()))
        .collect();

    // Legacy manifest candidates (for repairing raw-copied old manifests with mismatched AAD).
    let mut legacy_manifests: Vec<(String /*legacy_sync_id*/, String /*key*/)> = Vec::new();
    for rel in &rels {
        if rel == "all_space.json" {
            continue;
        }
        let segs: Vec<&str> = rel.split('/').collect();
        if segs.len() == 2 && segs[1] == "manifest.bin" {
            legacy_manifests.push((segs[0].to_string(), format!("v1/{rel}")));
        } else if segs.len() == 4 && segs[1] == "libs" && segs[3] == "manifest.bin" {
            legacy_manifests.push((format!("{}/libs/{}", segs[0], segs[2]), format!("v1/{rel}")));
        }
    }

    let mut out = AllSpace::empty();
    let mut live_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut handled_sids: BTreeSet<String> = BTreeSet::new();

    // Resolve an old manifest: decrypt with its old sync id, or (raw-copied broken case) find a
    // byte-identical legacy source that decrypts with its legacy AAD. Returns (decrypt_id, body).
    let resolve = |old_sync_id: &str, body: &[u8]| -> Option<(String, Vec<u8>)> {
        if notes_sync::decrypt_manifest(vk, vault_id, old_sync_id, body).is_ok() {
            return Some((old_sync_id.to_string(), body.to_vec()));
        }
        for (lid, key) in &legacy_manifests {
            if let Ok(Some(o)) = remote.get(key) {
                if o.body == body && notes_sync::decrypt_manifest(vk, vault_id, lid, &o.body).is_ok() {
                    return Some((lid.clone(), o.body));
                }
            }
        }
        None
    };
    let count_live = |decrypt_id: &str, body: &[u8]| -> usize {
        notes_sync::decrypt_manifest(vk, vault_id, decrypt_id, body)
            .map(|m| m.entries.values().filter(|e| !e.deleted).count())
            .unwrap_or(0)
    };

    // 1. v0.2 registries: v1/<sid>/all_space.json
    let mut old_registry_sids: Vec<String> = rels
        .iter()
        .filter_map(|rel| {
            let mut it = rel.split('/');
            let sid = it.next()?;
            let file = it.next()?;
            if file == "all_space.json" && it.next().is_none() && !sid.is_empty() {
                Some(sid.to_string())
            } else {
                None
            }
        })
        .collect();
    old_registry_sids.sort();
    old_registry_sids.dedup();
    for sid in &old_registry_sids {
        handled_sids.insert(sid.clone());
        let Some(obj) = remote.get(&format!("v1/{sid}/all_space.json"))? else { continue };
        let Ok(old) = decrypt_allspace(vk, vault_id, sid, &obj.body) else { continue };
        for (space_id, meta) in old.spaces {
            if meta.kind == SpaceKind::Library && meta.name == crate::store::QUICK_DIR {
                // Old migration duplicated 快速备忘录 as a library; the built-in quick space wins.
                continue;
            }
            let old_engine = format!("{sid}/spaces/{space_id}");
            let Some(man) = remote.get(&format!("v1/{old_engine}/manifest.bin"))? else { continue };
            let Some((decrypt_id, body)) = resolve(&old_engine, &man.body) else { continue };
            let live = count_live(&decrypt_id, &body);
            let new_engine = space_engine_sync_id(&space_id);
            if let Some(prev) = live_counts.get(&space_id) {
                merge_manifest_into_new(remote, vk, vault_id, &new_engine, &decrypt_id, &body)?;
                live_counts.insert(space_id.clone(), prev + live);
                continue;
            }
            if live > 0 || decrypt_id != old_engine {
                reencrypt_legacy_manifest(remote, vk, vault_id, &decrypt_id, &body, &new_engine)?;
            }
            let mut m = meta;
            m.space_id = space_id.clone();
            if space_id == QUICK_SPACE_ID {
                m.kind = SpaceKind::Quick;
                m.name = crate::store::QUICK_DIR.into();
            }
            out.spaces.insert(space_id.clone(), m);
            live_counts.insert(space_id, live);
        }
    }

    // 2. v0.1.x per-library layout: v1/<sid>/libs/<key>/manifest.bin (+ optional lib.json)
    let mut lib_groups: BTreeMap<(String, String), ()> = BTreeMap::new();
    for rel in &rels {
        let segs: Vec<&str> = rel.split('/').collect();
        if segs.len() >= 4 && segs[1] == "libs" && !segs[2].is_empty() {
            lib_groups.insert((segs[0].to_string(), segs[2].to_string()), ());
        }
    }
    for ((sid, key), ()) in lib_groups {
        let legacy_sync_id = format!("{sid}/libs/{key}");
        let Some(man) = remote.get(&format!("v1/{legacy_sync_id}/manifest.bin"))? else { continue };
        let Ok(parsed) = notes_sync::decrypt_manifest(vk, vault_id, &legacy_sync_id, &man.body) else { continue };
        let live = parsed.entries.values().filter(|e| !e.deleted).count();
        // Display name from legacy lib.json when available.
        let mut name: Option<String> = None;
        if let Some(meta_obj) = remote.get(&format!("v1/{legacy_sync_id}/lib.json"))? {
            let aad = format!("lib-meta-v1:{vault_id}:{legacy_sync_id}").into_bytes();
            if let Ok(plain) = vault_open(vk, &aad, &meta_obj.body) {
                if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&plain) {
                    if let Some(n) = v.get("name").and_then(|x| x.as_str()) {
                        if !n.trim().is_empty() {
                            name = Some(n.trim().to_string());
                        }
                    }
                }
            }
        }
        let is_quick = key == QUICK_SPACE_ID || name.as_deref() == Some(crate::store::QUICK_DIR);
        let (space_id, kind, final_name) = if is_quick {
            (QUICK_SPACE_ID.to_string(), SpaceKind::Quick, crate::store::QUICK_DIR.to_string())
        } else {
            // Already migrated from a v0.2 registry with the same display name? keep that one.
            if let Some(n) = &name {
                if out.spaces.values().any(|m| m.kind == SpaceKind::Library && m.name == *n) {
                    continue;
                }
            }
            (format!("legacy-{key}"), SpaceKind::Library, name.unwrap_or_else(|| key.clone()))
        };
        let new_engine = space_engine_sync_id(&space_id);
        if let Some(prev) = live_counts.get(&space_id) {
            merge_manifest_into_new(remote, vk, vault_id, &new_engine, &legacy_sync_id, &man.body)?;
            live_counts.insert(space_id.clone(), prev + live);
            continue;
        }
        reencrypt_legacy_manifest(remote, vk, vault_id, &legacy_sync_id, &man.body, &new_engine)?;
        out.spaces.insert(
            space_id.clone(),
            SpaceMeta {
                space_id: space_id.clone(),
                name: final_name,
                hide: false,
                deleted: false,
                kind,
                order: out.spaces.len() as u32,
                hint_path: None,
                touched: 0,
            },
        );
        live_counts.insert(space_id, live);
    }

    // 3. v0.1.6 single-library layout: v1/<sid>/manifest.bin (only for sids without registry/libs)
    let mut single_sids: Vec<String> = rels
        .iter()
        .filter_map(|rel| {
            let mut it = rel.split('/');
            let sid = it.next()?;
            let file = it.next()?;
            if file == "manifest.bin" && it.next().is_none() && !sid.is_empty() {
                Some(sid.to_string())
            } else {
                None
            }
        })
        .collect();
    single_sids.sort();
    single_sids.dedup();
    for sid in single_sids {
        if handled_sids.contains(&sid) {
            continue;
        }
        let Some(man) = remote.get(&format!("v1/{sid}/manifest.bin"))? else { continue };
        let Ok(parsed) = notes_sync::decrypt_manifest(vk, vault_id, &sid, &man.body) else { continue };
        let live = parsed.entries.values().filter(|e| !e.deleted).count();
        if live == 0 {
            continue;
        }
        let space_id = format!("legacy-{}", &sid[..sid.len().min(8)]);
        reencrypt_legacy_manifest(remote, vk, vault_id, &sid, &man.body, &space_engine_sync_id(&space_id))?;
        out.spaces.insert(
            space_id.clone(),
            SpaceMeta {
                space_id,
                name: "恢复的文档库".into(),
                hide: false,
                deleted: false,
                kind: SpaceKind::Library,
                order: out.spaces.len() as u32,
                hint_path: None,
                touched: 0,
            },
        );
    }

    Ok(out)
}

/* ── one all_space round ── */

struct RoundReport {
    total: RoundStats,
    /// The worker wrote/renamed/deleted note files on disk this round (remote changes applied).
    disk_changed: bool,
    /// A local library was created/renamed/hidden/deleted from the merged registry.
    registry_changed: bool,
    /// App-relative note ids touched on disk by the worker.
    written_paths: BTreeSet<String>,
    combined_overrides: BTreeMap<String, Vec<u8>>,
    combined_focus_before: Option<Vec<u8>>,
    errors: Vec<String>,
    logs: Vec<String>,
    spaces: usize,
}

fn run_all_round(
    root: &Path,
    c: &SyncConfig,
    overrides: &BTreeMap<String, Vec<u8>>,
    focus: Option<&str>,
    allow_reset: bool,
    vault_cache: &mut Option<VaultCache>,
) -> RoundReport {
    let mut rep = RoundReport {
        total: RoundStats::default(),
        disk_changed: false,
        registry_changed: false,
        written_paths: BTreeSet::new(),
        combined_overrides: BTreeMap::new(),
        combined_focus_before: None,
        errors: Vec::new(),
        logs: Vec::new(),
        spaces: 0,
    };
    if let Err(e) = run_all_round_inner(root, c, overrides, focus, allow_reset, vault_cache, &mut rep) {
        rep.errors.push(e.to_string());
    }
    rep
}

fn run_all_round_inner(
    root: &Path,
    c: &SyncConfig,
    overrides: &BTreeMap<String, Vec<u8>>,
    focus: Option<&str>,
    allow_reset: bool,
    vault_cache: &mut Option<VaultCache>,
    rep: &mut RoundReport,
) -> Result<(), SyncError> {
    let remote: Arc<dyn Remote> = Arc::new(S3Remote::new(c.s3()).map_err(|e| SyncError::Config(e.to_string()))?);
    let (hdr, vk) = cached_unlock(remote.as_ref(), c, vault_cache)?;
    let key = ALLSPACE_KEY.to_string();
    let mut lstate = load_allspace_state(root);
    let mut libs = load_sync_libraries(root);

    // Fetch + merge + CAS commit the registry (retry on 412).
    let mut merged_final: Option<AllSpace> = None;
    let mut etag_final: Option<String> = None;
    let mut migrated = false;
    for _attempt in 0..5 {
        let current = remote.get(&key)?;
        let (remote_reg, etag) = match &current {
            Some(o) => (decrypt_allspace(&vk, &hdr.vault_id, ROOT_BASE, &o.body)?, Some(o.etag.clone())),
            None => {
                if !migrated && lstate.snapshot.is_none() {
                    migrated = true;
                    let m = migrate_all_old(remote.as_ref(), &hdr, &vk)?;
                    (m, None)
                } else {
                    (AllSpace::empty(), None)
                }
            }
        };
        if adopt_or_assign_space_ids(&mut libs, &remote_reg) {
            save_sync_libraries(root, &libs);
        }
        let local_reg = build_local_registry(&libs, &lstate);
        let mut merged = merge_allspace(lstate.snapshot.as_ref(), &local_reg, &remote_reg);
        let differs = match &current {
            Some(_) => merged.spaces != remote_reg.spaces,
            None => !merged.spaces.is_empty(),
        };
        if differs {
            merged.seq = remote_reg.seq + 1;
            let body = encrypt_allspace(&vk, &hdr.vault_id, ROOT_BASE, &merged)?;
            let res = match &etag {
                Some(e) => remote.put_update(&key, &body, e),
                None => remote.put_create(&key, &body),
            };
            match res {
                Ok(PutOutcome::Written { etag: new_etag }) => {
                    merged_final = Some(merged);
                    etag_final = Some(new_etag);
                    break;
                }
                Ok(PutOutcome::PreconditionFailed) => continue,
                Err(e) => return Err(e.into()),
            }
        } else {
            merged.seq = remote_reg.seq;
            merged_final = Some(merged);
            etag_final = etag;
            break;
        }
    }
    let mut merged = merged_final.ok_or(SyncError::RetryConflict)?;
    rep.spaces = merged.spaces.values().filter(|m| !m.deleted).count();

    // Apply the registry to local libraries.
    let (logs, registry_changed) = apply_registry(root, &mut libs, &merged, &mut lstate);
    rep.logs.extend(logs);
    rep.registry_changed |= registry_changed;
    save_sync_libraries(root, &libs);

    // Sync the content of every non-deleted space (hide is irrelevant to syncing).
    let space_ids: Vec<String> = merged.spaces.keys().cloned().collect();
    let mut touched_ids: Vec<String> = Vec::new();
    for sid in &space_ids {
        let meta = merged.spaces[sid].clone();
        if meta.deleted {
            continue;
        }
        let Some(lib) = libs.iter().find(|l| l.space_id == *sid).cloned() else {
            continue;
        };
        let dir_prefix = format!("{}/", lib.dir);
        let lib_overrides: BTreeMap<String, Vec<u8>> = overrides
            .iter()
            .filter_map(|(k, v)| k.strip_prefix(&dir_prefix).map(|rel| (rel.to_string(), v.clone())))
            .collect();
        let focus_rel = focus.and_then(|p| p.strip_prefix(&dir_prefix).map(|s| s.to_string()));
        let lib_root = lib.disk_root(root);
        let focus_before = focus_rel.as_ref().and_then(|p| std::fs::read(lib_root.join(p)).ok());
        let engine_sync_id = space_engine_sync_id(sid);
        let state_dir = crate::store::app_conf_dir(root).join("sync").join("spaces").join(sid);
        match sync_once_worker(c, &hdr, &vk, &lib_root, &engine_sync_id, &state_dir, &lib_overrides, allow_reset) {
            Ok((outcome, _changed)) => {
                if let RoundSummary::Synced(st) = &outcome {
                    let content_changed = st.uploaded_blobs + st.downloaded_blobs + st.merged_notes + st.conflicts > 0;
                    rep.total.uploaded_blobs += st.uploaded_blobs;
                    rep.total.downloaded_blobs += st.downloaded_blobs;
                    rep.total.merged_notes += st.merged_notes;
                    rep.total.conflicts += st.conflicts;
                    rep.total.skipped.extend(st.skipped.clone());
                    if content_changed {
                        touched_ids.push(sid.clone());
                    }
                    // Only files the engine actually rewrote/renamed/deleted on disk need a UI
                    // reload; a round that merely uploaded our own edits must not rebuild the
                    // editor (that would steal focus / interrupt IME composition while typing).
                    if st.applied_ops > 0 {
                        rep.disk_changed = true;
                        for p in &st.applied_paths {
                            rep.written_paths.insert(format!("{dir_prefix}{p}"));
                        }
                    }
                }
                // Always record what the worker saw as "before" for every space: the reload may
                // be triggered by a different space (or the registry), and the UI needs the
                // base bytes of any still-dirty buffer to rebase/preserve it.
                for (k, v) in &lib_overrides {
                    rep.combined_overrides.insert(format!("{dir_prefix}{k}"), v.clone());
                }
                if focus_rel.is_some() {
                    rep.combined_focus_before = focus_before;
                }
            }
            Err(e) => {
                let msg = match &e {
                    SyncError::RemoteReset => "云端同步数据已被清空/丢失。如确认要用本机内容重建云端，请点「重新初始化远端」".to_string(),
                    other => other.to_string(),
                };
                rep.errors.push(format!("{}：{msg}", lib.name));
            }
        }
    }

    // Bump touched counters for spaces whose content changed, then re-commit all_space.
    if !touched_ids.is_empty() {
        for sid in &touched_ids {
            if let Some(m) = merged.spaces.get_mut(sid) {
                m.touched = m.touched.saturating_add(1);
            }
        }
        merged.seq = merged.seq.saturating_add(1);
        if let Ok(body) = encrypt_allspace(&vk, &hdr.vault_id, ROOT_BASE, &merged) {
            match &etag_final {
                Some(e) => {
                    let _ = remote.put_update(&key, &body, e);
                }
                None => {
                    let _ = remote.put_create(&key, &body);
                }
            }
        }
    }

    lstate.snapshot = Some(merged);
    save_allspace_state(root, &lstate);
    Ok(())
}

enum RoundSummary {
    Unchanged,
    Synced(RoundStats),
}

fn sync_once_worker(
    c: &SyncConfig,
    hdr: &VaultHeader,
    vk: &VaultKey,
    library_root: &Path,
    engine_sync_id: &str,
    state_dir: &Path,
    overrides: &BTreeMap<String, Vec<u8>>,
    allow_reset: bool,
) -> Result<(RoundSummary, bool), SyncError> {
    let remote: Arc<dyn Remote> = Arc::new(S3Remote::new(c.s3()).map_err(|e| SyncError::Config(e.to_string()))?);
    let mut engine = Engine::open(
        library_root.to_path_buf(),
        state_dir.to_path_buf(),
        hdr.vault_id.clone(),
        engine_sync_id.to_string(),
        vk.clone(),
        remote,
    )?;
    match engine.sync_round(overrides, allow_reset)? {
        notes_sync::engine::RoundOutcome::Unchanged => Ok((RoundSummary::Unchanged, false)),
        notes_sync::engine::RoundOutcome::Synced(stats) => {
            let changed = stats.uploaded_blobs > 0
                || stats.downloaded_blobs > 0
                || stats.merged_notes > 0
                || stats.conflicts > 0;
            Ok((RoundSummary::Synced(stats), changed))
        }
    }
}

fn run_worker(
    cfg: Arc<Mutex<SyncConfig>>,
    root: PathBuf,
    rx: Receiver<SyncCmd>,
    tx: Sender<SyncEvent>,
    busy: Arc<AtomicBool>,
) {
    let send = |ev: SyncEvent| {
        let _ = tx.send(ev);
    };
    let mut vault_cache: Option<VaultCache> = None;
    loop {
        // Idle pull: remote changes from other devices arrive within this interval even when
        // this app is not being edited (the vault key is cached, so a poll is just a few
        // conditional GETs).
        let cmd = match rx.recv_timeout(Duration::from_secs(5)) {
            Ok(c) => c,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => SyncCmd::Wake { overrides: BTreeMap::new(), focus: None },
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        };
        match cmd {
            SyncCmd::Stop => break,
            SyncCmd::Renamed { old, new } => {
                for lib in load_sync_libraries(&root) {
                    if lib.space_id.trim().is_empty() {
                        continue;
                    }
                    let prefix = format!("{}/", lib.dir);
                    if let (Some(o), Some(n)) = (old.strip_prefix(&prefix), new.strip_prefix(&prefix)) {
                        let state_dir = crate::store::app_conf_dir(&root).join("sync").join("spaces").join(&lib.space_id);
                        let store = notes_sync::state::StateStore::new(state_dir);
                        if let Err(e) = notes_sync::engine::rename_in_state(&store, o, n) {
                            send(SyncEvent::Log(format!("记录改名失败（{}）：{e}", lib.name)));
                        }
                    }
                }
            }
            SyncCmd::ShowRecovery => {
                let c = cfg.lock().unwrap().clone().normalized();
                if !c.passphrase.is_empty() && S3Remote::new(c.s3()).is_ok() {
                    let remote = S3Remote::new(c.s3()).unwrap();
                    match open_or_create_vault(&remote, &c.passphrase) {
                        Ok((_hdr, vk, _etag)) => send(SyncEvent::RecoveryCode(recovery_code_for(&vk))),
                        Err(e) => send(SyncEvent::Status(SyncStatus::Error(format!("无法读取密钥：{e}")))),
                    }
                } else {
                    send(SyncEvent::Log("先填好 S3 配置与口令再获取恢复码".into()));
                }
            }
            SyncCmd::Probe => {
                let c = cfg.lock().unwrap().clone().normalized();
                match S3Remote::new(c.s3()) {
                    Ok(remote) => {
                        let report = probe(&remote);
                        if report.ok {
                            send(SyncEvent::Status(SyncStatus::Untested));
                            send(SyncEvent::Log(format!("连接测试通过（条件写支持：{}）", report.supports_conditional_put)));
                        } else {
                            let fail = report
                                .steps
                                .iter()
                                .find(|s| !s.ok)
                                .map(|s| format!("{}: {}", s.name, s.detail))
                                .unwrap_or_else(|| "条件写不受支持".into());
                            send(SyncEvent::Status(SyncStatus::Error(format!("连接测试失败（{fail}）"))));
                        }
                    }
                    Err(e) => send(SyncEvent::Status(SyncStatus::Error(format!("配置错误：{e}")))),
                }
            }
            SyncCmd::ResetRemote | SyncCmd::Wake { .. } => {
                let allow_reset = matches!(cmd, SyncCmd::ResetRemote);
                if allow_reset {
                    vault_cache = None;
                }
                let (overrides, focus) = match cmd {
                    SyncCmd::Wake { overrides, focus } => (overrides, focus),
                    _ => (BTreeMap::new(), None),
                };
                let c = cfg.lock().unwrap().clone().normalized();
                if !c.enabled {
                    send(SyncEvent::Status(SyncStatus::Disabled));
                    continue;
                }
                if !c.missing().is_empty() {
                    send(SyncEvent::Status(SyncStatus::Error(format!("缺少配置：{}", c.missing().join("、")))));
                    continue;
                }
                busy.store(true, Ordering::SeqCst);
                send(SyncEvent::Status(SyncStatus::Syncing));
                let rep = run_all_round(&root, &c, &overrides, focus.as_deref(), allow_reset, &mut vault_cache);
                if !rep.errors.is_empty() {
                    vault_cache = None;
                }
                for l in &rep.logs {
                    send(SyncEvent::Log(l.clone()));
                }
                if rep.disk_changed || rep.registry_changed {
                    let (m, cv) = (Mutex::new(false), Condvar::new());
                    let ack: ReloadAck = Arc::new((m, cv));
                    send(SyncEvent::Reload {
                        overrides_used: rep.combined_overrides,
                        focus_before: rep.combined_focus_before,
                        written_paths: rep.written_paths,
                        ack: ack.clone(),
                    });
                    let (m, cv) = &*ack;
                    let mut g = m.lock().unwrap();
                    let deadline = std::time::Instant::now() + Duration::from_secs(5);
                    while !*g {
                        let rem = deadline.saturating_duration_since(std::time::Instant::now());
                        if rem.is_zero() {
                            break;
                        }
                        let (ng, _) = cv.wait_timeout(g, rem).unwrap();
                        g = ng;
                    }
                }
                busy.store(false, Ordering::SeqCst);
                if !rep.errors.is_empty() {
                    send(SyncEvent::Status(SyncStatus::Error(rep.errors.join("；"))));
                } else {
                    let nothing = rep.total.uploaded_blobs
                        + rep.total.downloaded_blobs
                        + rep.total.merged_notes
                        + rep.total.conflicts
                        == 0;
                    let spaces = rep.spaces;
                    send(SyncEvent::Status(SyncStatus::Idle {
                        last_ok: Some(now_secs()),
                        detail: if nothing {
                            format!("{spaces} 个空间，已是最新")
                        } else {
                            format!(
                                "{spaces} 个空间：上传 {} · 下载 {} · 合并 {} · 冲突 {}",
                                rep.total.uploaded_blobs, rep.total.downloaded_blobs, rep.total.merged_notes, rep.total.conflicts
                            )
                        },
                    }));
                }
            }
        }
    }
}

impl SyncController {
    pub fn new(cfg: SyncConfig, root: PathBuf) -> Self {
        let (tx, rx_cmd) = std::sync::mpsc::channel::<SyncCmd>();
        let (tx_ev, rx_ev) = std::sync::mpsc::channel::<SyncEvent>();
        let shared = Arc::new(Mutex::new(cfg.clone()));
        let shared2 = shared.clone();
        let root2 = root.clone();
        let busy = Arc::new(AtomicBool::new(false));
        let busy2 = busy.clone();
        let handle = std::thread::Builder::new()
            .name("notes-sync-worker".into())
            .spawn(move || run_worker(shared2, root2, rx_cmd, tx_ev, busy2))
            .ok();
        SyncController {
            cfg: shared,
            root,
            tx: Some(tx),
            handle,
            rx: rx_ev,
            status: if cfg.enabled { SyncStatus::Untested } else { SyncStatus::Disabled },
            last_log: Vec::new(),
            recovery_code: None,
            busy,
        }
    }

    pub fn config(&self) -> SyncConfig {
        self.cfg.lock().unwrap().clone()
    }

    pub fn update(&mut self, f: impl FnOnce(&mut SyncConfig)) {
        let mut g = self.cfg.lock().unwrap();
        f(&mut g);
        g.save(&self.root);
        if !g.enabled {
            self.status = SyncStatus::Disabled;
        }
    }

    pub fn wake(&self, overrides: BTreeMap<String, Vec<u8>>, focus: Option<String>) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(SyncCmd::Wake { overrides, focus });
        }
    }

    pub fn is_busy(&self) -> bool {
        self.busy.load(Ordering::SeqCst)
    }

    pub fn reset_remote(&self) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(SyncCmd::ResetRemote);
        }
    }

    pub fn probe(&self) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(SyncCmd::Probe);
        }
    }

    pub fn show_recovery(&self) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(SyncCmd::ShowRecovery);
        }
    }

    pub fn notify_rename(&self, old: &str, new: &str) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(SyncCmd::Renamed { old: old.to_string(), new: new.to_string() });
        }
    }

    /// Drain pending worker events; returns Some when the UI must reload the library from disk.
    pub fn poll(&mut self) -> Option<ReloadInfo> {
        let mut reload = None;
        loop {
            match self.rx.try_recv() {
                Ok(SyncEvent::Status(s)) => self.status = s,
                Ok(SyncEvent::Reload { overrides_used, focus_before, written_paths, ack }) => {
                    reload = Some(ReloadInfo { overrides_used, focus_before, written_paths, ack });
                }
                Ok(SyncEvent::Log(l)) => {
                    self.last_log.push(l);
                    if self.last_log.len() > 50 {
                        self.last_log.remove(0);
                    }
                }
                Ok(SyncEvent::RecoveryCode(code)) => self.recovery_code = Some(code),
                Err(TryRecvError::Empty) | Err(TryRecvError::Disconnected) => break,
            }
        }
        reload
    }
}

impl Drop for SyncController {
    fn drop(&mut self) {
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(SyncCmd::Stop);
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}
