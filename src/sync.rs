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

/// Resolve the library folder and the per-sync state directory for a config.
pub fn resolve_paths(root: &Path, c: &SyncConfig) -> (PathBuf, PathBuf) {
    let store = crate::store::Store { root: root.to_path_buf() };
    let libs = store.load_libraries();
    let want = if c.library_id.trim().is_empty() { "icloud" } else { c.library_id.trim() };
    let lib = libs
        .iter()
        .find(|l| l.id == want)
        .or_else(|| libs.iter().find(|l| l.is_icloud()));
    let lib_root = lib
        .map(|l| l.disk_root(root))
        .unwrap_or_else(|| root.join(crate::store::ICLOUD_DIR));
    let sync_id = if c.sync_id.trim().is_empty() { "default" } else { c.sync_id.trim() };
    let state_dir = crate::store::app_conf_dir(root).join("sync").join(sync_id);
    (lib_root, state_dir)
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
                let (_lib_root, state_dir) = resolve_paths(&root, &c);
                let store = notes_sync::state::StateStore::new(state_dir);
                if let Err(e) = notes_sync::engine::rename_in_state(&store, &old, &new) {
                    send(SyncEvent::Log(format!("记录改名失败：{e}")));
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
                let (library_root, state_dir) = resolve_paths(&root, &c);
                // Snapshot the open note before the round (base for a rebase if the user keeps
                // typing while the worker is running).
                let focus_before = focus
                    .as_ref()
                    .and_then(|p| std::fs::read(library_root.join(p)).ok());
                busy.store(true, Ordering::SeqCst);
                send(SyncEvent::Status(SyncStatus::Syncing));
                match sync_once_worker(&c, &root, &library_root, &state_dir, &overrides, allow_reset) {
                    Ok((outcome, synced_changed)) => {
                        if synced_changed {
                            let (m, cv) = (Mutex::new(false), Condvar::new());
                            let ack: ReloadAck = Arc::new((m, cv));
                            send(SyncEvent::Reload {
                                overrides_used: overrides.clone(),
                                focus_before,
                                ack: ack.clone(),
                            });
                            // Hold the gate until the UI applied the reload (or 5s timeout).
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
                        send(SyncEvent::Status(SyncStatus::Idle {
                            last_ok: Some(now_secs()),
                            detail: match outcome {
                                RoundSummary::Unchanged => "无变化".into(),
                                RoundSummary::Synced(stats) => format!(
                                    "上传 {} · 下载 {} · 合并 {} · 冲突 {}",
                                    stats.uploaded_blobs, stats.downloaded_blobs, stats.merged_notes, stats.conflicts
                                ),
                            },
                        }));
                    }
                    Err(e) => {
                        busy.store(false, Ordering::SeqCst);
                        let msg = match &e {
                            notes_sync::SyncError::RemoteReset => {
                                "云端同步数据已被清空/丢失。如确认要用本机内容重建云端，请在设置里点「重新初始化远端」".to_string()
                            }
                            other => other.to_string(),
                        };
                        send(SyncEvent::Status(SyncStatus::Error(msg)));
                    }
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
    _root: &Path,
    library_root: &Path,
    state_dir: &Path,
    overrides: &BTreeMap<String, Vec<u8>>,
    allow_reset: bool,
) -> Result<(RoundSummary, bool), notes_sync::SyncError> {
    let remote: Arc<dyn Remote> = Arc::new(S3Remote::new(c.s3()).map_err(|e| notes_sync::SyncError::Config(e.to_string()))?);
    let (hdr, vk, _etag) = if !c.passphrase.is_empty() {
        open_or_create_vault(remote.as_ref(), &c.passphrase)?
    } else if !c.recovery_code.trim().is_empty() {
        unlock_with_recovery(remote.as_ref(), &c.recovery_code)?
    } else {
        return Err(notes_sync::SyncError::Vault("未填写口令或恢复码".into()));
    };
    let _hdr = hdr;
    let mut engine = Engine::open(
        library_root.to_path_buf(),
        state_dir.to_path_buf(),
        _hdr.vault_id.clone(),
        c.sync_id.clone(),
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
