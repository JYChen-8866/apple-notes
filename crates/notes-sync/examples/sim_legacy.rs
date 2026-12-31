//! Test helper: seed a test prefix with v0.1.x legacy objects (and optionally a broken v0.2.0
//! raw-copied manifest + all_space.json) using a fresh vault.
//! Env: S3_ENDPOINT S3_REGION S3_BUCKET S3_ACCESS_KEY S3_SECRET_KEY
//!      PREFIX SID PASS MODE(legacy|broken) [LIBNAME=iCloud文档]
use notes_sync::allspace::{encrypt_allspace, AllSpace, SpaceKind, SpaceMeta};
use notes_sync::crypto::{create_vault, encrypt_blob, seal, VaultHeader, VaultKey};
use notes_sync::format::Kind;
use notes_sync::remote::s3::{S3Config, S3Remote};
use notes_sync::remote::Remote;
use notes_sync::{encrypt_manifest, Entry, Manifest};

fn env(n: &str) -> String { std::env::var(n).unwrap_or_else(|_| panic!("set {n}")) }
fn sha_hex(b: &[u8]) -> String { notes_sync::crypto::sha256_hex(b) }

fn main() {
    let prefix = env("PREFIX");
    let sid = env("SID");
    let pass = env("PASS");
    let mode = env("MODE");
    let libname = std::env::var("LIBNAME").unwrap_or_else(|_| "iCloud文档".into());
    let cfg = S3Config {
        endpoint: env("S3_ENDPOINT"), region: env("S3_REGION"), bucket: env("S3_BUCKET"),
        prefix: prefix.clone(), access_key: env("S3_ACCESS_KEY"), secret_key: env("S3_SECRET_KEY"),
    };
    let remote = S3Remote::new(cfg).unwrap();
    // Fresh vault at this prefix (passphrase known to the test).
    let hdr: VaultHeader;
    let vk: VaultKey;
    if remote.get("vault.json").unwrap().is_none() {
        let (h, k) = create_vault(&pass).unwrap();
        let body = serde_json::to_vec(&h).unwrap();
        remote.put_create("vault.json", &body).unwrap();
        hdr = h; vk = k;
        let _ = &hdr; let _ = &vk;
    } else {
        // reuse: unwrap with PASS
        let o = remote.get("vault.json").unwrap().unwrap();
        let h: VaultHeader = serde_json::from_slice(&o.body).unwrap();
        let (_h, k, _e) = notes_sync::vault::open_or_create_vault(&remote, &pass).unwrap();
        hdr = h; vk = k;
    }
    let vault_id = hdr.vault_id.clone();
    let lib_key = format!("lib-{}", &sha_hex(libname.as_bytes())[..12]);
    let legacy_sid = format!("{sid}/libs/{lib_key}");
    let note_uuid = "0193aaaa-0000-7000-8000-000000000001";
    let plain = "来自旧设备。\n".as_bytes();
    let (blob_key, ct, plain_sha) = encrypt_blob(&vk, &vault_id, &legacy_sid, plain);
    remote.put_create(&format!("v1/{legacy_sid}/blobs/{}/{}", &blob_key[..2], blob_key), &ct).unwrap();
    let mut m = Manifest::empty();
    m.seq = 1;
    m.entries.insert(note_uuid.into(), Entry {
        kind: Kind::Note, path: "备忘录/旧笔记.md".into(), blob: blob_key.clone(),
        plain_sha: plain_sha.clone(), size: plain.len() as u64, deleted: false, history: vec![],
    });
    let man_body = encrypt_manifest(&vk, &vault_id, &legacy_sid, &m).unwrap();
    remote.put_create(&format!("v1/{legacy_sid}/manifest.bin"), &man_body).unwrap();
    let meta = serde_json::json!({"v":1,"name":libname}).to_string();
    let sealed = seal(&vk, format!("lib-meta-v1:{vault_id}:{legacy_sid}").as_bytes(), meta.as_bytes());
    remote.put_create(&format!("v1/{legacy_sid}/lib.json"), &sealed).unwrap();

    // Legacy single-library layout (v0.1.6 style, AAD = base sid).
    let plain2 = "旧单库笔记。\n".as_bytes();
    let (bk2, ct2, ps2) = encrypt_blob(&vk, &vault_id, &sid, plain2);
    remote.put_create(&format!("v1/{sid}/blobs/{}/{}", &bk2[..2], bk2), &ct2).unwrap();
    let mut m2 = Manifest::empty();
    m2.seq = 1;
    m2.entries.insert("0193aaaa-0000-7000-8000-000000000002".into(), Entry {
        kind: Kind::Note, path: "备忘录/旧单库笔记.md".into(), blob: bk2.clone(),
        plain_sha: ps2.clone(), size: plain2.len() as u64, deleted: false, history: vec![],
    });
    remote.put_create(&format!("v1/{sid}/manifest.bin"), &encrypt_manifest(&vk, &vault_id, &sid, &m2).unwrap()).unwrap();

    if mode == "broken" {
        // Simulate the v0.2.0 migration bug: raw-copy the legacy manifest/blob into a space path
        // (AAD now mismatches) and commit an all_space.json pointing at that space.
        let space_id = "0193bbbb-0000-7000-8000-000000000001".to_string();
        remote.put_create(&format!("v1/{sid}/spaces/{space_id}/manifest.bin"), &man_body).unwrap();
        remote.put_create(&format!("v1/{sid}/spaces/{space_id}/blobs/{}/{}", &blob_key[..2], blob_key), &ct).unwrap();
        let mut a = AllSpace::empty();
        a.seq = 1;
        a.spaces.insert(space_id.clone(), SpaceMeta {
            space_id: space_id.clone(), name: libname.clone(), hide: false, deleted: false,
            kind: SpaceKind::Library, order: 0, hint_path: None, touched: 0,
        });
        let body = encrypt_allspace(&vk, &vault_id, &sid, &a).unwrap();
        remote.put_create(&format!("v1/{sid}/all_space.json"), &body).unwrap();
    }
    println!("seeded mode={mode} prefix={prefix} sid={sid} legacy_sid={legacy_sid}");
}
