//! S3 sync bridge (spec §9.2): config persistence, worker thread and the UI-side event queue.
//!
//! The heavy lifting lives in the `notes-sync` crate (pure Rust, no GPUI). This module owns the
//! app-side glue: a dedicated worker thread per app, an `mpsc` event channel drained by a GPUI
//! task, and the flat `sync.json` config (prototype: credentials/passphrase live beside the
//! config like `ai.json`'s API key; moving them to the OS keychain is TODO).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, TryRecvError};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use notes_sync::crypto::{open as vault_open, seal as vault_seal, VaultHeader, VaultKey};
use notes_sync::remote::s3::{S3Config, S3Remote};
use notes_sync::remote::Remote;
use notes_sync::vault::{open_or_create_vault, probe, recovery_code_for, unlock_with_recovery};
use notes_sync::Engine;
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
    /// Recovery code (in-memory only, never persisted): alternative way to unlock the vault when
    /// the passphrase is unknown (new device / forgotten passphrase).
    #[serde(skip)]
    pub recovery_code: String,
    /// Per-library remote subdirectory under the prefix (generated once).
    #[serde(default)]
    pub sync_id: String,
    /// Local library (sidebar `libraries.json` id) whose folder is synced. Default: iCloud.
    #[serde(default = "default_library_id")]
    pub library_id: String,
}

fn default_library_id() -> String {
    "icloud".into()
}

/// Stable remote/state key of a library: built-ins use their id; custom libraries use a hash
/// of their display name so two devices with a same-named library map to the same remote folder.
pub fn library_key(lib: &crate::store::Library) -> String {
    if lib.builtin || lib.is_icloud() {
        lib.id.clone()
    } else {
        format!("lib-{}", &notes_sync::crypto::sha256_hex(lib.name.as_bytes())[..12])
    }
}

/// Everything the sidebar shows that holds notes: the root-level 快速备忘录 folder (not an entry in
/// `libraries.json`) plus every library in `libraries.json` — hidden-from-sidebar ones included,
/// since hiding only declutters the sidebar and does not opt out of sync.
pub fn visible_libraries(root: &Path) -> Vec<crate::store::Library> {
    let store = crate::store::Store { root: root.to_path_buf() };
    let mut libs: Vec<crate::store::Library> = store.load_libraries().into_iter().collect();
    if !libs.iter().any(|l| l.id == "quick") {
        libs.insert(
            0,
            crate::store::Library {
                id: "quick".into(),
                name: crate::store::QUICK_DIR.into(),
                dir: crate::store::QUICK_DIR.into(),
                path: None,
                builtin: true,
                hidden: false,
            },
        );
    }
    libs
}

/// Paths for one library: (local root, per-library engine sync_id, state dir).
/// Remote layout: `v1/<base sync_id>/libs/<library_key>/manifest.bin`.
pub fn library_paths(root: &Path, base_sync_id: &str, lib: &crate::store::Library) -> (PathBuf, String, PathBuf) {
    let key = library_key(lib);
    let base = if base_sync_id.trim().is_empty() { "default" } else { base_sync_id.trim() };
    let engine_sync_id = format!("{base}/libs/{key}");
    let state_dir = crate::store::app_conf_dir(root).join("sync").join(base).join("libs").join(&key);
    (lib.disk_root(root), engine_sync_id, state_dir)
}

const KEYCHAIN_SERVICE: &str = "apple-notes-sync";

fn kc_get(account: &str) -> Option<String> {
    let e = keyring::Entry::new(KEYCHAIN_SERVICE, account).ok()?;
    e.get_password().ok().filter(|v| !v.is_empty())
}

fn kc_set(account: &str, value: &str) {
    // Avoid redundant keychain writes (and prompts) when the value did not change.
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

impl SyncConfig {
    pub fn load(root: &Path) -> Self {
        let path = crate::store::app_conf_dir(root).join(SYNC_FILE);
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        let mut cfg: SyncConfig = serde_json::from_str(&text).unwrap_or_default();
        cfg.secret_key = kc_get("secret_key").unwrap_or_default();
        cfg.passphrase = kc_get("passphrase").unwrap_or_default();
        // Migrate legacy plaintext fields (prototype wrote secret/passphrase into sync.json).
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
        // Secrets go to the OS keychain; sync.json holds only non-sensitive fields.
        kc_set("secret_key", &self.secret_key);
        kc_set("passphrase", &self.passphrase);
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

    /// Missing required fields (for UI hints / disabling sync).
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

/// Context handed to the UI thread when the worker finished a round that changed disk files.
/// The worker keeps the sync gate busy until `ack` is signalled, so UI autosave cannot write a
/// stale buffer over the merged files in between.
#[derive(Clone)]
pub struct ReloadInfo {
    pub overrides_used: BTreeMap<String, Vec<u8>>,
    pub focus_before: Option<Vec<u8>>,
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
    /// The round changed files on disk (or recovered a journal): refresh the library view.
    Reload {
        overrides_used: BTreeMap<String, Vec<u8>>,
        focus_before: Option<Vec<u8>>,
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
    /// True while the worker is mutating the library (or waiting for the UI to reload): the UI
    /// defers its own autosave / disk polling during this window.
    busy: Arc<AtomicBool>,
}

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn base_sync_id(c: &SyncConfig) -> String {
    if c.sync_id.trim().is_empty() {
        "default".into()
    } else {
        c.sync_id.trim().to_string()
    }
}

fn unlock_vault(remote: &dyn Remote, c: &SyncConfig) -> Result<(VaultHeader, VaultKey), notes_sync::SyncError> {
    if !c.passphrase.is_empty() {
        let (hdr, vk, _etag) = open_or_create_vault(remote, &c.passphrase)?;
        Ok((hdr, vk))
    } else if !c.recovery_code.trim().is_empty() {
        let (hdr, vk, _etag) = unlock_with_recovery(remote, &c.recovery_code)?;
        Ok((hdr, vk))
    } else {
        Err(notes_sync::SyncError::Vault("未填写口令或恢复码".into()))
    }
}

fn lib_meta_aad(vault_id: &str, engine_sync_id: &str) -> Vec<u8> {
    format!("lib-meta-v1:{vault_id}:{engine_sync_id}").into_bytes()
}

/// Publish this library's display name (encrypted) so other devices can discover remote
/// libraries whose local key is just a hash of the name. Best-effort: existing meta wins.
fn write_lib_meta(remote: &dyn Remote, vault_id: &str, vk: &VaultKey, engine_sync_id: &str, name: &str) {
    let key = format!("v1/{engine_sync_id}/lib.json");
    let plain = serde_json::json!({"v": 1, "name": name}).to_string();
    let sealed = vault_seal(vk, &lib_meta_aad(vault_id, engine_sync_id), plain.as_bytes());
    let _ = remote.put_create(&key, &sealed);
}

/// Discover libraries that exist only on the remote (`v1/<base>/libs/<key>/lib.json`): create a
/// matching local library (same display name → same key) and append it to `libs`.
fn discover_remote_libraries(
    root: &Path,
    c: &SyncConfig,
    libs: &mut Vec<crate::store::Library>,
) -> Result<usize, notes_sync::SyncError> {
    let remote = S3Remote::new(c.s3()).map_err(|e| notes_sync::SyncError::Config(e.to_string()))?;
    let (hdr, vk) = unlock_vault(&remote, c)?;
    let base = base_sync_id(c);
    let list_prefix = format!("v1/{base}/libs/");
    let keys = remote.list(&list_prefix)?;
    let local_keys: std::collections::BTreeSet<String> = libs.iter().map(library_key).collect();
    let mut created = 0usize;
    for (obj_key, _) in keys {
        let Some(rest) = obj_key.strip_prefix(&list_prefix) else { continue };
        let Some(libkey) = rest.strip_suffix("/lib.json") else { continue };
        if libkey.is_empty() || libkey.contains('/') || local_keys.contains(libkey) {
            continue;
        }
        let engine_sync_id = format!("{base}/libs/{libkey}");
        let meta_key = format!("v1/{engine_sync_id}/lib.json");
        let Some(obj) = remote.get(&meta_key)? else { continue };
        let Ok(plain) = vault_open(&vk, &lib_meta_aad(&hdr.vault_id, &engine_sync_id), &obj.body) else { continue };
        let Ok(v) = serde_json::from_slice::<serde_json::Value>(&plain) else { continue };
        let name = v.get("name").and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
        if name.is_empty() {
            continue;
        }
        let store = crate::store::Store { root: root.to_path_buf() };
        let mut entries = store.load_libraries();
        if entries.iter().any(|l| l.name == name) {
            continue;
        }
        // Unique folder directory for the new local library.
        let base_dir = crate::data::file_name(&name);
        let mut dir = base_dir.clone();
        let mut n = 2;
        while entries.iter().any(|l| l.dir == dir) || root.join(&dir).exists() {
            dir = crate::data::numbered(&base_dir, n);
            n += 1;
        }
        let lib_dir = root.join(&dir);
        let _ = std::fs::create_dir_all(lib_dir.join("备忘录"));
        let _ = std::fs::create_dir_all(lib_dir.join(crate::store::CONF).join("editor"));
        let _ = std::fs::create_dir_all(lib_dir.join(crate::store::ASSETS));
        let lib = crate::store::Library {
            id: format!("lib-{}", chrono::Utc::now().timestamp_millis()),
            name: name.clone(),
            dir: dir.clone(),
            path: None,
            builtin: false,
            hidden: false,
        };
        entries.push(lib.clone());
        store.save_libraries(&entries);
        libs.push(lib);
        created += 1;
    }
    Ok(created)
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
    loop {
        let cmd = match rx.recv_timeout(Duration::from_secs(20)) {
            Ok(c) => c,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => SyncCmd::Wake { overrides: BTreeMap::new(), focus: None },
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        };
        match cmd {
            SyncCmd::Stop => break,
            SyncCmd::Renamed { old, new } => {
                let c = cfg.lock().unwrap().clone();
                for lib in visible_libraries(&root) {
                    let prefix = format!("{}/", lib.dir);
                    if let (Some(o), Some(n)) = (old.strip_prefix(&prefix), new.strip_prefix(&prefix)) {
                        let (_lr, _sid, state_dir) = library_paths(&root, &c.sync_id, &lib);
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
                    send(SyncEvent::Status(SyncStatus::Error(format!(
                        "缺少配置：{}",
                        c.missing().join("、")
                    ))));
                    continue;
                }
                let mut libs = visible_libraries(&root);
                match discover_remote_libraries(&root, &c, &mut libs) {
                    Ok(n) if n > 0 => {
                        send(SyncEvent::Log(format!("发现远端文档库 {n} 个，已创建到本机")));
                    }
                    Ok(_) => {}
                    Err(e) => {
                        send(SyncEvent::Log(format!("发现远端文档库失败：{e}")));
                    }
                }
                if libs.is_empty() {
                    send(SyncEvent::Status(SyncStatus::Idle {
                        last_ok: Some(now_secs()),
                        detail: "没有可见的文档库".into(),
                    }));
                    continue;
                }
                busy.store(true, Ordering::SeqCst);
                send(SyncEvent::Status(SyncStatus::Syncing));
                let mut total = notes_sync::engine::RoundStats::default();
                let mut any_changed = false;
                let mut combined_overrides: BTreeMap<String, Vec<u8>> = BTreeMap::new();
                let mut combined_focus_before: Option<Vec<u8>> = None;
                let mut errors: Vec<String> = Vec::new();
                for lib in &libs {
                    let prefix = format!("{}/", lib.dir);
                    // Engine paths are library-relative; app note ids are root-relative.
                    let lib_overrides: BTreeMap<String, Vec<u8>> = overrides
                        .iter()
                        .filter_map(|(k, v)| k.strip_prefix(&prefix).map(|rel| (rel.to_string(), v.clone())))
                        .collect();
                    let focus_rel = focus.as_ref().and_then(|p| p.strip_prefix(&prefix).map(|s| s.to_string()));
                    let (lib_root, engine_sync_id, state_dir) = library_paths(&root, &c.sync_id, lib);
                    let focus_before = focus_rel.as_ref().and_then(|p| std::fs::read(lib_root.join(p)).ok());
                    match sync_once_worker(&c, &lib_root, &engine_sync_id, &state_dir, &lib_overrides, allow_reset, &lib.name) {
                        Ok((outcome, changed)) => {
                            if let RoundSummary::Synced(st) = &outcome {
                                total.uploaded_blobs += st.uploaded_blobs;
                                total.downloaded_blobs += st.downloaded_blobs;
                                total.merged_notes += st.merged_notes;
                                total.conflicts += st.conflicts;
                                total.skipped.extend(st.skipped.clone());
                            }
                            if changed {
                                any_changed = true;
                                for (k, v) in &lib_overrides {
                                    combined_overrides.insert(format!("{prefix}{k}"), v.clone());
                                }
                                if focus_rel.is_some() {
                                    combined_focus_before = focus_before;
                                }
                            }
                        }
                        Err(e) => {
                            let msg = match &e {
                                notes_sync::SyncError::RemoteReset => {
                                    "云端同步数据已被清空/丢失。如确认要用本机内容重建云端，请点「重新初始化远端」".to_string()
                                }
                                other => other.to_string(),
                            };
                            errors.push(format!("{}：{msg}", lib.name));
                        }
                    }
                }
                if any_changed {
                    let (m, cv) = (Mutex::new(false), Condvar::new());
                    let ack: ReloadAck = Arc::new((m, cv));
                    send(SyncEvent::Reload { overrides_used: combined_overrides, focus_before: combined_focus_before, ack: ack.clone() });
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
                if !errors.is_empty() {
                    send(SyncEvent::Status(SyncStatus::Error(errors.join("；"))));
                } else {
                    let nothing = total.uploaded_blobs + total.downloaded_blobs + total.merged_notes + total.conflicts == 0;
                    send(SyncEvent::Status(SyncStatus::Idle {
                        last_ok: Some(now_secs()),
                        detail: if nothing {
                            format!("{} 个库，已是最新", libs.len())
                        } else {
                            format!(
                                "{} 个库：上传 {} · 下载 {} · 合并 {} · 冲突 {}",
                                libs.len(), total.uploaded_blobs, total.downloaded_blobs, total.merged_notes, total.conflicts
                            )
                        },
                    }));
                }
            }
        }
    }
}

enum RoundSummary {
    Unchanged,
    Synced(notes_sync::engine::RoundStats),
}

fn sync_once_worker(
    c: &SyncConfig,
    library_root: &Path,
    engine_sync_id: &str,
    state_dir: &Path,
    overrides: &BTreeMap<String, Vec<u8>>,
    allow_reset: bool,
    lib_name: &str,
) -> Result<(RoundSummary, bool), notes_sync::SyncError> {
    let remote: Arc<dyn Remote> = Arc::new(S3Remote::new(c.s3()).map_err(|e| notes_sync::SyncError::Config(e.to_string()))?);
    let (hdr, vk) = unlock_vault(remote.as_ref(), c)?;
    // Publish the library display name so other devices can auto-create the matching library.
    write_lib_meta(remote.as_ref(), &hdr.vault_id, &vk, engine_sync_id, lib_name);
    let mut engine = Engine::open(
        library_root.to_path_buf(),
        state_dir.to_path_buf(),
        hdr.vault_id.clone(),
        engine_sync_id.to_string(),
        vk,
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

    /// Mutate + persist the config. Generates `sync_id` on first use.
    pub fn update(&mut self, f: impl FnOnce(&mut SyncConfig)) {
        let mut g = self.cfg.lock().unwrap();
        f(&mut g);
        if g.sync_id.trim().is_empty() {
            g.sync_id = uuid::Uuid::now_v7().to_string();
        }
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

    /// True while the worker owns the library files (sync round or waiting for reload ack).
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

    /// Report an app-level rename (flush_save / move_note) so the sync state follows it without
    /// waiting for the next scan.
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
                Ok(SyncEvent::Reload { overrides_used, focus_before, ack }) => {
                    reload = Some(ReloadInfo { overrides_used, focus_before, ack });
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
