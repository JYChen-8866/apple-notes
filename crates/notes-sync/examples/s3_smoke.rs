//! Live end-to-end smoke test against a real S3-compatible bucket (two devices in temp dirs).
//! Env: S3_ENDPOINT S3_REGION S3_BUCKET S3_ACCESS_KEY S3_SECRET_KEY [S3_PREFIX]

use std::collections::BTreeMap;
use std::sync::Arc;

use notes_sync::remote::s3::{S3Config, S3Remote};
use notes_sync::remote::Remote;
use notes_sync::vault::{open_or_create_vault, recovery_code_for, unlock_with_recovery};
use notes_sync::engine::RoundOutcome;
use notes_sync::Engine;

fn env(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("set {name}"))
}

fn sync(engine: &mut Engine) -> RoundOutcome {
    engine.sync_round(&BTreeMap::new(), false).expect("sync round")
}

fn main() {
    let prefix_root = std::env::var("S3_PREFIX").unwrap_or_else(|_| "notes-sync-smoke".into());
    let run_id = uuid::Uuid::now_v7().to_string();
    let prefix = format!("{prefix_root}/{run_id}");
    let pass = "smoke-test-passphrase";
    let cfg = S3Config {
        endpoint: env("S3_ENDPOINT"),
        region: env("S3_REGION"),
        bucket: env("S3_BUCKET"),
        prefix: prefix.clone(),
        access_key: env("S3_ACCESS_KEY"),
        secret_key: env("S3_SECRET_KEY"),
    };
    let remote: Arc<dyn Remote> = Arc::new(S3Remote::new(cfg.clone()).expect("s3 config"));
    let base = std::env::temp_dir().join(format!("notes-sync-smoke-{run_id}"));
    let dirs: Vec<_> = (0..2)
        .map(|i| {
            let root = base.join(format!("d{i}-lib"));
            let state = base.join(format!("d{i}-state"));
            std::fs::create_dir_all(&root).unwrap();
            std::fs::create_dir_all(&state).unwrap();
            (root, state)
        })
        .collect();

    // Vault creation, recovery-code unlock, passphrase re-unlock (fresh HTTP clients each call).
    let (hdr, _vk, _) = open_or_create_vault(remote.as_ref(), pass).expect("create vault");
    let vk = {
        let (_h, vk, _) = open_or_create_vault(remote.as_ref(), pass).expect("unwrap vault");
        vk
    };
    let code = recovery_code_for(&vk);
    let (_h, vk_rec, _) = unlock_with_recovery(remote.as_ref(), &code).expect("recovery unlock");
    assert_eq!(vk.raw_for_test(), vk_rec.raw_for_test());

    let sync_id = uuid::Uuid::now_v7().to_string();
    let open = |i: usize| {
        Engine::open(
            dirs[i].0.clone(),
            dirs[i].1.clone(),
            hdr.vault_id.clone(),
            sync_id.clone(),
            vk.clone(),
            remote.clone(),
        )
        .unwrap()
    };
    let mut a = open(0);
    let mut b = open(1);

    // 1. A creates a note, pushes; B restores it.
    std::fs::create_dir_all(dirs[0].0.join("备忘录")).unwrap();
    std::fs::write(dirs[0].0.join("备忘录/会议.md"), "第一段。第二段。".as_bytes()).unwrap();
    sync(&mut a);
    sync(&mut b);
    assert_eq!(std::fs::read_to_string(dirs[1].0.join("备忘录/会议.md")).unwrap(), "第一段。第二段。");
    println!("[ok] push + new-device restore");

    // 2. Different sentences edited on both devices auto-merge.
    std::fs::write(dirs[0].0.join("备忘录/会议.md"), "第一段改。第二段。".as_bytes()).unwrap();
    std::fs::write(dirs[1].0.join("备忘录/会议.md"), "第一段。第二段改。".as_bytes()).unwrap();
    sync(&mut a);
    let out = sync(&mut b);
    match &out {
        RoundOutcome::Synced(s) => println!("[ok] merge round: uploaded={} downloaded={} merged={} conflicts={}", s.uploaded_blobs, s.downloaded_blobs, s.merged_notes, s.conflicts),
        _ => println!("[ok] merge round: unchanged (unexpected)"),
    }
    sync(&mut a);
    let ta = std::fs::read_to_string(dirs[0].0.join("备忘录/会议.md")).unwrap();
    let tb = std::fs::read_to_string(dirs[1].0.join("备忘录/会议.md")).unwrap();
    assert_eq!(ta, "第一段改。第二段改。");
    assert_eq!(tb, ta);
    println!("[ok] auto-merge different sentences = {ta:?}");

    // 3. Same-sentence conflict: deterministic winner + history preserved.
    std::fs::write(dirs[0].0.join("备忘录/会议.md"), "第一段改。第二段X。".as_bytes()).unwrap();
    std::fs::write(dirs[1].0.join("备忘录/会议.md"), "第一段改。第二段Y。".as_bytes()).unwrap();
    sync(&mut a);
    let out = sync(&mut b);
    if let RoundOutcome::Synced(s) = &out {
        println!("[ok] conflict round: merged={} conflicts={}", s.merged_notes, s.conflicts);
    }
    sync(&mut a);
    let ta = std::fs::read_to_string(dirs[0].0.join("备忘录/会议.md")).unwrap();
    let tb = std::fs::read_to_string(dirs[1].0.join("备忘录/会议.md")).unwrap();
    assert_eq!(ta, tb);
    assert!(ta == "第一段改。第二段X。" || ta == "第一段改。第二段Y。", "got {ta:?}");
    println!("[ok] same-sentence conflict converged = {ta:?}");

    // 4. Delete vs edit: edit survives.
    std::fs::remove_file(dirs[0].0.join("备忘录/会议.md")).unwrap();
    std::fs::write(dirs[1].0.join("备忘录/会议.md"), format!("{ta}尾巴。").as_bytes()).unwrap();
    sync(&mut a);
    sync(&mut b);
    sync(&mut a);
    let ta = std::fs::read_to_string(dirs[0].0.join("备忘录/会议.md")).unwrap();
    assert!(ta.ends_with("尾巴。"), "delete vs edit should keep the edit: {ta:?}");
    println!("[ok] delete-vs-edit kept edit = {ta:?}");

    // 5. Rename propagates.
    std::fs::create_dir_all(dirs[0].0.join("备忘录")).unwrap();
    std::fs::rename(dirs[0].0.join("备忘录/会议.md"), dirs[0].0.join("备忘录/归档.md")).unwrap();
    sync(&mut a);
    sync(&mut b);
    assert!(!dirs[1].0.join("备忘录/会议.md").exists());
    assert!(dirs[1].0.join("备忘录/归档.md").exists());
    println!("[ok] rename propagated");

    // 6. Remote manifest is encrypted: no plaintext path in bucket listing content.
    let body = remote.get(&format!("v1/{sync_id}/manifest.bin")).unwrap().unwrap().body;
    assert!(!body.windows("归档".len()).any(|w| w == "归档".as_bytes()));
    println!("[ok] manifest is ciphertext on the real bucket (prefix={prefix})");

    let _ = std::fs::remove_dir_all(&base);
    println!("ALL OK");
}
