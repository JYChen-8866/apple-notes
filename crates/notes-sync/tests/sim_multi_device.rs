//! Multi-device simulator tests: real Engine + StateStore + temp directories + MemoryRemote.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use notes_sync::crypto::{create_vault, VaultKey};
use notes_sync::engine::{CrashPoint, Engine, RoundOutcome};
use notes_sync::remote::memory::MemoryRemote;
use notes_sync::remote::Remote;
use notes_sync::SyncError;

struct Device {
    root: PathBuf,
    state_dir: PathBuf,
    engine: Engine,
}

struct Sim {
    remote: Arc<MemoryRemote>,
    vault_id: String,
    sync_id: String,
    vk: VaultKey,
    devices: Vec<Device>,
}

impl Sim {
    fn new(n: usize) -> Self {
        let (_, vk) = create_vault("test-passphrase").unwrap();
        let remote = Arc::new(MemoryRemote::new());
        let vault_id = "0193f2a1-0000-7000-8000-000000000001".to_string();
        let sync_id = "0193f2a1-0000-7000-8000-000000000002".to_string();
        let base_dir = std::env::temp_dir().join(format!("notes-sync-sim-{}", uuid::Uuid::now_v7()));
        let mut devices = Vec::new();
        for i in 0..n {
            let root = base_dir.join(format!("d{i}-lib"));
            let state_dir = base_dir.join(format!("d{i}-state"));
            std::fs::create_dir_all(&root).unwrap();
            std::fs::create_dir_all(&state_dir).unwrap();
            let engine = Engine::open(
                root.clone(),
                state_dir.clone(),
                vault_id.clone(),
                sync_id.clone(),
                vk.clone(),
                remote.clone() as Arc<dyn Remote>,
            )
            .unwrap();
            devices.push(Device { root, state_dir, engine });
        }
        Sim { remote, vault_id, sync_id, vk, devices }
    }

    fn write(&self, i: usize, rel: &str, content: &[u8]) {
        let p = self.devices[i].root.join(rel);
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&p, content).unwrap();
    }

    fn read(&self, i: usize, rel: &str) -> String {
        std::fs::read_to_string(self.devices[i].root.join(rel)).unwrap()
    }

    fn exists(&self, i: usize, rel: &str) -> bool {
        self.devices[i].root.join(rel).exists()
    }

    fn remove(&self, i: usize, rel: &str) {
        std::fs::remove_file(self.devices[i].root.join(rel)).unwrap();
    }

    fn rename(&self, i: usize, from: &str, to: &str) {
        let dst = self.devices[i].root.join(to);
        if let Some(p) = dst.parent() {
            std::fs::create_dir_all(p).unwrap();
        }
        std::fs::rename(self.devices[i].root.join(from), dst).unwrap();
    }

    /// Simulates the app's own rename flow (Store::save/move_note): the file is renamed on disk
    /// AND the bridge notifies the engine, which is what lets a rename+edit keep its identity.
    fn rename_app(&mut self, i: usize, from: &str, to: &str) {
        self.rename(i, from, to);
        self.devices[i].engine.notify_rename(from, to).unwrap();
    }

    fn sync(&mut self, i: usize) -> RoundOutcome {
        self.sync_with(i, false).unwrap()
    }

    /// Run a sync that is expected to hit an injected crash point.
    fn sync_crash(&mut self, i: usize, cp: CrashPoint) -> SyncError {
        self.devices[i].engine.set_crash_point(Some(cp));
        let err = self.devices[i].engine.sync_round(&BTreeMap::new(), false).unwrap_err();
        self.devices[i].engine.set_crash_point(None);
        err
    }

    /// Simulate a process restart: reopen the engine from the same directories.
    fn reopen(&mut self, i: usize) {
        let root = self.devices[i].root.clone();
        let state_dir = self.devices[i].state_dir.clone();
        self.devices[i].engine = Engine::open(
            root,
            state_dir,
            self.vault_id.clone(),
            self.sync_id.clone(),
            self.vk.clone(),
            self.remote.clone() as Arc<dyn Remote>,
        )
        .unwrap();
    }

    fn sync_with(&mut self, i: usize, allow_reset: bool) -> Result<RoundOutcome, SyncError> {
        let overrides = BTreeMap::new();
        self.devices[i].engine.sync_round(&overrides, allow_reset)
    }

    fn manifest_key(&self) -> String {
        format!("v1/{}/manifest.bin", self.sync_id)
    }

    fn remote_manifest(&self) -> notes_sync::Manifest {
        let body = self.remote.peek(&self.manifest_key()).unwrap();
        notes_sync::decrypt_manifest(&self.vk, &self.vault_id, &self.sync_id, &body).unwrap()
    }

    fn list_files(&self, i: usize) -> Vec<String> {
        fn walk(root: &Path, rel: &str, out: &mut Vec<String>) {
            let dir = if rel.is_empty() { root.to_path_buf() } else { root.join(rel) };
            if let Ok(rd) = std::fs::read_dir(dir) {
                for e in rd.flatten() {
                    let name = e.file_name().to_string_lossy().to_string();
                    let r = if rel.is_empty() { name.clone() } else { format!("{rel}/{name}") };
                    if e.path().is_dir() {
                        walk(root, &r, out);
                    } else {
                        out.push(r);
                    }
                }
            }
        }
        let mut out = Vec::new();
        walk(&self.devices[i].root, "", &mut out);
        out.sort();
        out
    }
}

impl Drop for Sim {
    fn drop(&mut self) {
        if let Some(d) = self.devices.first() {
            if let Some(base) = d.root.parent() {
                let _ = std::fs::remove_dir_all(base);
            }
        }
    }
}

#[test]
fn push_then_new_device_restores() {
    let mut sim = Sim::new(2);
    sim.write(0, "备忘录/周会.md", "第一段。第二段。".as_bytes());
    sim.sync(0);
    assert!(matches!(sim.sync(0), RoundOutcome::Unchanged));

    sim.sync(1);
    assert_eq!(sim.read(1, "备忘录/周会.md"), "第一段。第二段。");
    assert_eq!(sim.list_files(0), sim.list_files(1));

    // End-to-end encryption: remote must not contain plaintext paths or content.
    let raw = sim.remote.peek(&sim.manifest_key()).unwrap();
    assert!(!raw.windows("周会".len()).any(|w| w == "周会".as_bytes()));
    for k in sim.remote.keys() {
        if k.contains("/blobs/") {
            let b = sim.remote.peek(&k).unwrap();
            assert!(!b.windows("第一段".len()).any(|w| w == "第一段".as_bytes()));
        }
    }
}

#[test]
fn different_sentences_merge_without_conflict() {
    let mut sim = Sim::new(2);
    sim.write(0, "备忘录/a.md", "第一段。第二段。".as_bytes());
    sim.sync(0);
    sim.sync(1);

    sim.write(0, "备忘录/a.md", "第一段改。第二段。".as_bytes());
    sim.write(1, "备忘录/a.md", "第一段。第二段改。".as_bytes());
    sim.sync(0);
    let out1 = sim.sync(1);
    let stats = match out1 {
        RoundOutcome::Synced(s) => s,
        _ => panic!("expected synced"),
    };
    assert_eq!(stats.conflicts, 0);
    assert_eq!(sim.read(1, "备忘录/a.md"), "第一段改。第二段改。");
    sim.sync(0);
    assert_eq!(sim.read(0, "备忘录/a.md"), "第一段改。第二段改。");
    assert_eq!(sim.list_files(0), sim.list_files(1));
}

#[test]
fn same_sentence_concurrent_edits_both_kept_and_converge() {
    let mut sim = Sim::new(2);
    sim.write(0, "备忘录/a.md", "甲乙丙。".as_bytes());
    sim.sync(0);
    sim.sync(1);

    sim.write(0, "备忘录/a.md", "甲X丙。".as_bytes());
    sim.write(1, "备忘录/a.md", "甲Y丙。".as_bytes());
    sim.sync(0);
    let out = sim.sync(1);
    let stats = match out {
        RoundOutcome::Synced(s) => s,
        _ => panic!("expected synced"),
    };
    assert_eq!(stats.conflicts, 0, "both edits kept, nothing lost");
    let m1 = sim.read(1, "备忘录/a.md");
    assert!(m1.contains('X') && m1.contains('Y'), "got {m1:?}");
    assert!(m1.starts_with('甲') && m1.ends_with("丙。"), "got {m1:?}");
    sim.sync(0);
    assert_eq!(sim.read(0, "备忘录/a.md"), m1);
    let manifest = sim.remote_manifest();
    let entry = manifest.entries.values().next().unwrap();
    assert_eq!(entry.history.len(), 0, "nothing lost -> no history entry");
    assert_eq!(sim.list_files(0), sim.list_files(1));
}

#[test]
fn concurrent_typing_same_place_both_kept() {
    // User scenario: device A types "111", device B types "222" in the same note.
    let mut sim = Sim::new(2);
    sim.write(0, "备忘录/a.md", "第一段。".as_bytes());
    sim.sync(0);
    sim.sync(1);

    sim.write(0, "备忘录/a.md", "第一段。111".as_bytes());
    sim.write(1, "备忘录/a.md", "第一段。222".as_bytes());
    sim.sync(0);
    sim.sync(1);
    let m1 = sim.read(1, "备忘录/a.md");
    assert!(m1.contains("111") && m1.contains("222"), "B lost input: {m1:?}");
    sim.sync(0);
    assert_eq!(sim.read(0, "备忘录/a.md"), m1, "A must converge to the same text");
    sim.sync(1);
    assert_eq!(sim.read(1, "备忘录/a.md"), m1);

    // Both type the very first characters of an empty body.
    sim.write(0, "备忘录/空.md", "".as_bytes());
    sim.sync(0);
    sim.sync(1);
    sim.write(0, "备忘录/空.md", "aaa".as_bytes());
    sim.write(1, "备忘录/空.md", "bbb".as_bytes());
    sim.sync(1);
    sim.sync(0);
    let m = sim.read(0, "备忘录/空.md");
    assert!(m.contains("aaa") && m.contains("bbb"), "empty-body typing lost input: {m:?}");
    sim.sync(1);
    assert_eq!(sim.read(1, "备忘录/空.md"), m);
}

/// Protocol-level stress: 3 devices type concurrently in one note, sync in random order, and
/// must converge exactly, never losing any typed marker.
#[test]
fn concurrent_typing_three_devices_converge_without_loss() {
    use rand::rngs::StdRng;
    use rand::{Rng, SeedableRng};
    for seed in 0..12u64 {
        let mut rng = StdRng::seed_from_u64(seed);
        let mut sim = Sim::new(3);
        let base = String::from("第一段。");
        sim.write(0, "备忘录/聊.md", base.as_bytes());
        sim.sync(0);
        sim.sync(1);
        sim.sync(2);
        let mut expected = vec!["第一段。".to_string()];
        for round in 0..4 {
            // Each device types a unique marker at the end of the note before anyone syncs
            // (simultaneous appends — the classic "both typed at the cursor" case).
            for d in 0..3 {
                let marker = format!("[{d}{round}]");
                let mut cur = sim.read(d, "备忘录/聊.md");
                cur.push_str(&marker);
                sim.write(d, "备忘录/聊.md", cur.as_bytes());
                expected.push(marker);
            }
            // Random sync order with interleaved repeats.
            let order = [rng.gen_range(0..3usize), rng.gen_range(0..3usize), rng.gen_range(0..3usize), 0, 1, 2];
            for d in order {
                let _ = sim.sync_with(d, false).expect("sync during typing stress");
            }
        }
        for _ in 0..3 {
            for d in 0..3 {
                let _ = sim.sync_with(d, false).unwrap_or_else(|e| panic!("seed {seed} final sync d{d}: {e}"));
            }
        }
        let c0 = sim.read(0, "备忘录/聊.md");
        for d in 1..3 {
            assert_eq!(sim.read(d, "备忘录/聊.md"), c0, "seed {seed}: device {d} diverged");
        }
        for m in &expected {
            assert!(c0.contains(m.as_str()), "seed {seed}: lost {m} in {c0:?}");
        }
        let _ = base;
    }
}

#[test]
fn delete_vs_edit_keeps_the_edit() {
    let mut sim = Sim::new(2);
    sim.write(0, "备忘录/a.md", "原文。".as_bytes());
    sim.sync(0);
    sim.sync(1);

    sim.remove(0, "备忘录/a.md");
    sim.write(1, "备忘录/a.md", "原文改。".as_bytes());
    sim.sync(0);
    sim.sync(1); // resurrects
    assert_eq!(sim.read(1, "备忘录/a.md"), "原文改。");
    sim.sync(0);
    assert_eq!(sim.read(0, "备忘录/a.md"), "原文改。");
}

#[test]
fn both_delete_removes_everywhere() {
    let mut sim = Sim::new(2);
    sim.write(0, "备忘录/a.md", "x".as_bytes());
    sim.sync(0);
    sim.sync(1);
    sim.remove(0, "备忘录/a.md");
    sim.remove(1, "备忘录/a.md");
    assert!(matches!(sim.sync(0), RoundOutcome::Synced(_)));
    assert!(matches!(sim.sync(1), RoundOutcome::Synced(_)));
    assert!(!sim.exists(0, "备忘录/a.md"));
    assert!(!sim.exists(1, "备忘录/a.md"));
    let manifest = sim.remote_manifest();
    assert!(manifest.entries.values().all(|e| e.deleted));
}

#[test]
fn rename_propagates() {
    let mut sim = Sim::new(2);
    sim.write(0, "备忘录/old.md", "内容。".as_bytes());
    sim.sync(0);
    sim.sync(1);

    sim.rename(0, "备忘录/old.md", "备忘录/new.md");
    sim.sync(0);
    sim.sync(1);
    assert!(!sim.exists(1, "备忘录/old.md"));
    assert_eq!(sim.read(1, "备忘录/new.md"), "内容。");
    let manifest = sim.remote_manifest();
    assert_eq!(manifest.entries.len(), 1);
    assert_eq!(manifest.entries.values().next().unwrap().path, "备忘录/new.md");
}

#[test]
fn rename_plus_edit_on_one_side_and_edit_on_other() {
    let mut sim = Sim::new(2);
    sim.write(0, "备忘录/a.md", "第一段。第二段。".as_bytes());
    sim.sync(0);
    sim.sync(1);

    sim.rename_app(0, "备忘录/a.md", "备忘录/b.md");
    sim.write(0, "备忘录/b.md", "第一段改。第二段。".as_bytes());
    sim.write(1, "备忘录/a.md", "第一段。第二段改。".as_bytes());
    sim.sync(0);
    sim.sync(1);
    sim.sync(0);
    assert!(!sim.exists(0, "备忘录/a.md"));
    assert!(!sim.exists(1, "备忘录/a.md"));
    assert_eq!(sim.read(0, "备忘录/b.md"), "第一段改。第二段改。");
    assert_eq!(sim.read(1, "备忘录/b.md"), "第一段改。第二段改。");
}

#[test]
fn same_name_new_notes_on_both_devices_are_deduplicated() {
    let mut sim = Sim::new(2);
    // Seed one note so this is NOT a first-sync path pairing situation.
    sim.write(0, "备忘录/seed.md", "seed".as_bytes());
    sim.sync(0);
    sim.sync(1);

    sim.write(0, "备忘录/same.md", "from-d0".as_bytes());
    sim.write(1, "备忘录/same.md", "from-d1".as_bytes());
    sim.sync(0);
    sim.sync(1);
    sim.sync(0);
    let files0 = sim.list_files(0);
    let files1 = sim.list_files(1);
    assert_eq!(files0, files1);
    let mut contents: Vec<String> = files0
        .iter()
        .filter(|p| p.starts_with("备忘录/same"))
        .map(|p| sim.read(0, p))
        .collect();
    contents.sort();
    assert_eq!(contents, vec!["from-d0".to_string(), "from-d1".to_string()]);
}

#[test]
fn offline_many_edits_replay() {
    let mut sim = Sim::new(2);
    sim.write(0, "备忘录/a.md", "0。".as_bytes());
    sim.sync(0);
    sim.sync(1);

    for i in 1..=5 {
        sim.write(0, "备忘录/a.md", format!("{i}。").as_bytes());
        sim.sync(0);
    }
    for i in 1..=5 {
        sim.write(1, "备忘录/b.md", format!("b{i}。").as_bytes());
        sim.sync(1);
    }
    sim.sync(0);
    assert_eq!(sim.read(0, "备忘录/a.md"), "5。");
    assert_eq!(sim.read(0, "备忘录/b.md"), "b5。");
    assert_eq!(sim.list_files(0), sim.list_files(1));
}

#[test]
fn remote_reset_requires_explicit_confirmation() {
    let mut sim = Sim::new(1);
    sim.write(0, "备忘录/a.md", "内容。".as_bytes());
    sim.sync(0);
    sim.remote.force_remove(&sim.manifest_key());
    assert!(matches!(sim.sync_with(0, false), Err(SyncError::RemoteReset)));
    sim.sync_with(0, true).unwrap();
    let m = sim.remote_manifest();
    assert_eq!(m.entries.len(), 1);
    assert_eq!(sim.read(0, "备忘录/a.md"), "内容。");
}

#[test]
fn rollback_is_detected() {
    let mut sim = Sim::new(1);
    sim.write(0, "备忘录/a.md", "v1。".as_bytes());
    sim.sync(0);
    let old_body = sim.remote.peek(&sim.manifest_key()).unwrap();
    sim.write(0, "备忘录/a.md", "v2。".as_bytes());
    sim.sync(0);
    // Put an older manifest back into the bucket.
    sim.remote.force_put(&sim.manifest_key(), old_body);
    assert!(matches!(sim.sync_with(0, false), Err(SyncError::RollbackSuspected(_))));
}

#[test]
fn assets_sync_and_binary_conflict_converges() {
    let mut sim = Sim::new(2);
    sim.write(0, "assets/pic.bin", &[1, 2, 3, 4]);
    sim.sync(0);
    sim.sync(1);
    assert_eq!(std::fs::read(sim.devices[1].root.join("assets/pic.bin")).unwrap(), vec![1, 2, 3, 4]);

    sim.write(0, "assets/pic.bin", &[9, 9, 9, 9]);
    sim.write(1, "assets/pic.bin", &[7, 7, 7, 7]);
    sim.sync(0);
    let out = sim.sync(1);
    assert!(matches!(out, RoundOutcome::Synced(_)));
    sim.sync(0);
    let b0 = std::fs::read(sim.devices[0].root.join("assets/pic.bin")).unwrap();
    let b1 = std::fs::read(sim.devices[0].root.join("assets/pic.bin")).unwrap();
    sim.sync(1);
    let b1b = std::fs::read(sim.devices[1].root.join("assets/pic.bin")).unwrap();
    assert_eq!(b1, b1b);
    assert_eq!(b0, b1);
    assert!(b1 == vec![9, 9, 9, 9] || b1 == vec![7, 7, 7, 7]);
}

#[test]
fn gone_record_and_revive_same_path() {
    let mut sim = Sim::new(2);
    sim.write(0, "备忘录/a.md", "原文。".as_bytes());
    sim.sync(0);
    sim.sync(1);
    sim.remove(0, "备忘录/a.md");
    sim.sync(0);
    sim.sync(1);
    assert!(!sim.exists(1, "备忘录/a.md"));
    // Recreate at the same path on device 1: revives the same uuid.
    sim.write(1, "备忘录/a.md", "新的。".as_bytes());
    sim.sync(1);
    sim.sync(0);
    assert_eq!(sim.read(0, "备忘录/a.md"), "新的。");
}

#[test]
fn crash_after_put_recovers_via_intent_without_merge() {
    let mut sim = Sim::new(2);
    sim.write(0, "备忘录/a.md", "第一段。第二段。".as_bytes());
    sim.sync(0);
    sim.sync(1);
    // d1 pushes a remote change; d0 has a local change to a different sentence.
    sim.write(1, "备忘录/a.md", "第一段。第二段改。".as_bytes());
    sim.sync(1);
    sim.write(0, "备忘录/a.md", "第一段改。第二段。".as_bytes());
    // d0 merges, commits the manifest, then "crashes" before writing any journal/state.
    let err = sim.sync_crash(0, CrashPoint::AfterPutBeforeJournal);
    assert!(matches!(err, SyncError::SimulatedCrash));
    let committed = sim.remote_manifest();
    let committed_text = committed.entries.values().next().unwrap().plain_sha.clone();
    assert!(!committed_text.is_empty());
    // Restart: recovery must finish from the commit intent WITHOUT re-running merge.
    sim.reopen(0);
    let out = sim.sync(0);
    let stats = match out {
        RoundOutcome::Synced(s) => s,
        other => panic!("expected Synced after intent recovery, got {other:?}"),
    };
    assert_eq!(stats.merged_notes, 0, "recovery must not re-run merge");
    assert_eq!(sim.read(0, "备忘录/a.md"), "第一段改。第二段改。");
    sim.sync(1);
    assert_eq!(sim.read(1, "备忘录/a.md"), "第一段改。第二段改。");
    assert_eq!(sim.list_files(0), sim.list_files(1));
}

#[test]
fn crash_before_put_redoes_normally() {
    let mut sim = Sim::new(1);
    sim.write(0, "备忘录/a.md", "原文。".as_bytes());
    sim.sync(0);
    sim.write(0, "备忘录/a.md", "新文。".as_bytes());
    let err = sim.sync_crash(0, CrashPoint::AfterIntentWritten);
    assert!(matches!(err, SyncError::SimulatedCrash));
    // PUT never happened: remote still has the old manifest.
    assert_eq!(sim.remote_manifest().entries.values().next().unwrap().plain_sha.len(), 64);
    sim.reopen(0);
    assert!(matches!(sim.sync(0), RoundOutcome::Synced(_)));
    assert_eq!(sim.read(0, "备忘录/a.md"), "新文。");
    assert!(matches!(sim.sync(0), RoundOutcome::Unchanged));
}

#[test]
fn crash_during_apply_is_completed_by_journal() {
    for cp in [
        CrashPoint::AfterJournalWritten,
        CrashPoint::MidStage,
        CrashPoint::AfterInstallBeforeState,
        CrashPoint::AfterStatePromote,
    ] {
        let mut sim = Sim::new(2);
        sim.write(0, "备忘录/a.md", "内容。".as_bytes());
        sim.sync(0);
        sim.sync(1);
        // d1 changes the content remotely; d0 renames the file locally (app rename flow).
        sim.write(1, "备忘录/a.md", "内容改。".as_bytes());
        sim.sync(1);
        sim.rename_app(0, "备忘录/a.md", "备忘录/b.md");
        let err = sim.sync_crash(0, cp);
        assert!(matches!(err, SyncError::SimulatedCrash), "crash point {cp:?}");
        sim.reopen(0);
        let out = sim.sync_with(0, false).unwrap_or_else(|e| panic!("recovery after {cp:?} failed: {e}"));
        let _ = out;
        assert!(!sim.exists(0, "备忘录/a.md"), "old path must be gone after {cp:?}");
        assert_eq!(sim.read(0, "备忘录/b.md"), "内容改。", "content after {cp:?}");
        sim.sync(1);
        assert!(!sim.exists(1, "备忘录/a.md"));
        assert_eq!(sim.read(1, "备忘录/b.md"), "内容改。");
        assert_eq!(sim.list_files(0), sim.list_files(1));
        // No stray staging/journal files left in the library.
        assert!(sim.list_files(0).iter().all(|p| !p.contains("syncstage") && !p.contains(".tmp")));
    }
}

#[test]
fn first_sync_with_preexisting_local_file_pairs_by_path() {
    let mut sim = Sim::new(2);
    sim.write(0, "备忘录/x.md", "remote-version。".as_bytes());
    sim.sync(0);
    // Device 1 has never synced but already has a file at the same path.
    sim.write(1, "备忘录/x.md", "local-version。".as_bytes());
    sim.sync(1);
    let m = sim.remote_manifest();
    assert_eq!(m.entries.len(), 1, "must pair with the remote entry, not create a duplicate");
    let entry = m.entries.values().next().unwrap();
    assert_eq!(entry.history.len(), 1, "no-base LWW keeps the loser in history");
    sim.sync(0);
    assert_eq!(sim.list_files(0), sim.list_files(1));
    assert_eq!(sim.list_files(0).iter().filter(|p| p.contains("x.md")).count(), 1);
    assert_eq!(sim.read(0, "备忘录/x.md"), sim.read(1, "备忘录/x.md"));
}

#[test]
fn randomized_multi_device_operations_converge() {
    use rand::rngs::StdRng;
    use rand::{Rng, SeedableRng};

    for seed in 0..10u64 {
        let mut rng = StdRng::seed_from_u64(seed);
        let mut sim = Sim::new(3);
        for i in 0..3 {
            sim.write(0, &format!("备忘录/n{i}.md"), format!("初始{i}。").as_bytes());
        }
        sim.sync(0);
        sim.sync(1);
        sim.sync(2);

        for step in 0..50 {
            let dev = rng.gen_range(0..3usize);
            match rng.gen_range(0..6) {
                0 | 1 => {
                    let file = format!("备忘录/n{}.md", rng.gen_range(0..5));
                    if sim.exists(dev, &file) {
                        let cur = sim.read(dev, &file);
                        let add = ["甲", "乙", "丙"][rng.gen_range(0..3)];
                        let next = format!("{}{}。", cur, add);
                        sim.write(dev, &file, next.as_bytes());
                    } else {
                        sim.write(dev, &file, format!("新{step}。").as_bytes());
                    }
                }
                2 => {
                    let file = format!("备忘录/n{}.md", rng.gen_range(0..5));
                    if sim.exists(dev, &file) {
                        sim.remove(dev, &file);
                    }
                }
                3 => {
                    let file = format!("备忘录/n{}.md", rng.gen_range(0..5));
                    let to = format!("备忘录/r{}.md", rng.gen_range(0..5));
                    if file != to && sim.exists(dev, &file) && !sim.exists(dev, &to) {
                        sim.rename_app(dev, &file, &to);
                    }
                }
                4 => {
                    let b = [rng.r#gen::<u8>(), rng.r#gen::<u8>(), rng.r#gen::<u8>()];
                    sim.write(dev, "assets/a.bin", &b);
                }
                _ => {
                    let _ = sim.sync_with(dev, false).expect("sync during random ops");
                }
            }
            if rng.gen_bool(0.5) {
                let _ = sim.sync_with(dev, false).expect("periodic sync");
            }
        }
        // Final convergence: every device syncs a few rounds.
        for _ in 0..4 {
            for d in 0..3 {
                let _ = sim.sync_with(d, false).unwrap_or_else(|e| panic!("seed {seed} final sync d{d}: {e}"));
            }
        }
        let f0 = sim.list_files(0);
        for d in 1..3 {
            assert_eq!(sim.list_files(d), f0, "seed {seed}: device {d} file list differs");
        }
        for f in &f0 {
            let c0 = std::fs::read(sim.devices[0].root.join(f)).unwrap();
            for d in 1..3 {
                let cd = std::fs::read(sim.devices[d].root.join(f)).unwrap();
                assert_eq!(cd, c0, "seed {seed}: device {d} content differs for {f}");
            }
        }
    }
}

#[test]
fn override_buffer_is_persisted_and_merged() {
    let mut sim = Sim::new(2);
    sim.write(0, "备忘录/a.md", "第一段。第二段。".as_bytes());
    sim.sync(0);
    sim.sync(1);

    // d1 pushes a remote change; d0 has an in-memory edit that is NOT on disk yet (override).
    sim.write(1, "备忘录/a.md", "第一段。第二段改。".as_bytes());
    sim.sync(1);
    let mut ov = BTreeMap::new();
    ov.insert("备忘录/a.md".to_string(), "第一段改。第二段。".as_bytes().to_vec());
    let out = sim.devices[0].engine.sync_round(&ov, false).unwrap();
    match out {
        RoundOutcome::Synced(stats) => {
            assert_eq!(stats.merged_notes, 1);
            assert_eq!(stats.conflicts, 0);
        }
        other => panic!("expected Synced, got {other:?}"),
    }
    // The override buffer was merged and written to disk by the reconcile pass.
    assert_eq!(sim.read(0, "备忘录/a.md"), "第一段改。第二段改。");
    sim.sync(1);
    assert_eq!(sim.read(1, "备忘录/a.md"), "第一段改。第二段改。");
    assert_eq!(sim.list_files(0), sim.list_files(1));
}

#[test]
fn oversized_file_is_skipped_per_uuid_others_still_sync() {
    let mut sim = Sim::new(1);
    sim.write(0, "备忘录/ok.md", "正常。".as_bytes());
    // 64 MiB + 1 byte -> over MAX_OBJECT_SIZE.
    let big = vec![7u8; 64 * 1024 * 1024 + 1];
    std::fs::create_dir_all(sim.devices[0].root.join("assets")).unwrap();
    std::fs::write(sim.devices[0].root.join("assets/big.bin"), &big).unwrap();
    let out = sim.sync(0);
    match out {
        RoundOutcome::Synced(stats) => {
            assert!(stats.skipped.iter().any(|(_, reason)| reason.contains("too large")), "skipped: {:?}", stats.skipped);
        }
        other => panic!("expected Synced, got {other:?}"),
    }
    let m = sim.remote_manifest();
    assert_eq!(m.entries.len(), 1, "only the small note is in the manifest");
    assert_eq!(m.entries.values().next().unwrap().path, "备忘录/ok.md");
    // Remove the oversized file: next round reaches Unchanged and does not loop on it.
    std::fs::remove_file(sim.devices[0].root.join("assets/big.bin")).unwrap();
    assert!(matches!(sim.sync(0), RoundOutcome::Unchanged));
}

/// The UI only reloads the library from disk when the engine actually rewrote files: a round
/// that merely uploads our own local edit must report zero applied ops (otherwise the editor
/// would be rebuilt and lose focus while typing).
#[test]
fn upload_only_round_reports_no_applied_ops() {
    let mut sim = Sim::new(2);
    sim.write(0, "备忘录/打字.md", "第一句。".as_bytes());
    let stats = match sim.sync(0) {
        RoundOutcome::Synced(s) => s,
        _ => panic!("expected synced"),
    };
    assert!(stats.uploaded_blobs >= 1);
    assert_eq!(stats.applied_ops, 0, "own upload must not touch disk: {:?}", stats.applied_paths);
    assert!(stats.applied_paths.is_empty());

    // A second device downloading that note DOES apply it to disk and names the path.
    let stats = match sim.sync(1) {
        RoundOutcome::Synced(s) => s,
        _ => panic!("expected synced"),
    };
    assert!(stats.applied_ops >= 1);
    assert!(stats.applied_paths.iter().any(|p| p == "备忘录/打字.md"), "paths: {:?}", stats.applied_paths);
    assert_eq!(sim.read(1, "备忘录/打字.md"), "第一句。");

    // Editing the note locally again (same path) is still upload-only on that device.
    sim.write(1, "备忘录/打字.md", "第一句。第二句。".as_bytes());
    let stats = match sim.sync(1) {
        RoundOutcome::Synced(s) => s,
        _ => panic!("expected synced"),
    };
    assert!(stats.uploaded_blobs >= 1);
    assert_eq!(stats.applied_ops, 0, "own edit must not touch disk: {:?}", stats.applied_paths);
}

/// A remote rename+edit applied locally lists both the old and new path, so the UI knows the
/// open note was rewritten/renamed by the worker.
#[test]
fn remote_rename_reports_paths() {
    let mut sim = Sim::new(2);
    sim.write(0, "备忘录/旧名.md", "正文。".as_bytes());
    sim.sync(0);
    sim.sync(1);

    sim.rename_app(0, "备忘录/旧名.md", "备忘录/新名.md");
    sim.write(0, "备忘录/新名.md", "正文改。".as_bytes());
    sim.sync(0);
    let stats = match sim.sync(1) {
        RoundOutcome::Synced(s) => s,
        _ => panic!("expected synced"),
    };
    assert!(stats.applied_ops >= 2, "rename should apply as delete+write or rename: {stats:?}");
    assert!(stats.applied_paths.iter().any(|p| p == "备忘录/新名.md"), "paths: {:?}", stats.applied_paths);
    assert!(stats.applied_paths.iter().any(|p| p == "备忘录/旧名.md"), "paths: {:?}", stats.applied_paths);
    assert!(!sim.exists(1, "备忘录/旧名.md"));
    assert_eq!(sim.read(1, "备忘录/新名.md"), "正文改。");
}
