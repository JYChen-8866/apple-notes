//! Test helper: seed a prefix with TWO old v0.2 registries (different old sync_ids) plus a
//! v0.1.x legacy libs group, using a fresh vault. Env: S3_* PREFIX PASS
use notes_sync::allspace::{encrypt_allspace, AllSpace, SpaceKind, SpaceMeta};
use notes_sync::crypto::{create_vault, encrypt_blob, seal, VaultHeader, VaultKey};
use notes_sync::format::Kind;
use notes_sync::remote::s3::{S3Config, S3Remote};
use notes_sync::remote::Remote;
use notes_sync::{encrypt_manifest, Entry, Manifest};

fn env(n: &str) -> String { std::env::var(n).unwrap_or_else(|_| panic!("set {n}")) }

fn main() {
    let prefix = env("PREFIX");
    let pass = env("PASS");
    let cfg = S3Config {
        endpoint: env("S3_ENDPOINT"), region: env("S3_REGION"), bucket: env("S3_BUCKET"),
        prefix: prefix.clone(), access_key: env("S3_ACCESS_KEY"), secret_key: env("S3_SECRET_KEY"),
    };
    let remote = S3Remote::new(cfg).unwrap();
    let (hdr, vk): (VaultHeader, VaultKey) = if remote.get("vault.json").unwrap().is_none() {
        let (h, k) = create_vault(&pass).unwrap();
        remote.put_create("vault.json", &serde_json::to_vec(&h).unwrap()).unwrap();
        (h, k)
    } else {
        let (_h, k, _) = notes_sync::vault::open_or_create_vault(&remote, &pass).unwrap();
        let o = remote.get("vault.json").unwrap().unwrap();
        let h: VaultHeader = serde_json::from_slice(&o.body).unwrap();
        (h, k)
    };
    let vid = hdr.vault_id.clone();

    let mut add_notes = |engine_sid: &str, notes: &[(&str, &str)], base_uuid: u32, m: &mut Manifest| {
        for (i, (path, content)) in notes.iter().enumerate() {
            let (bk, ct, ps) = encrypt_blob(&vk, &vid, engine_sid, content.as_bytes());
            remote.put_create(&format!("v1/{engine_sid}/blobs/{}/{}", &bk[..2], bk), &ct).unwrap();
            m.entries.insert(format!("00000000-0000-7000-8000-{:012}", base_uuid + i as u32), Entry {
                kind: Kind::Note, path: (*path).into(), blob: bk, plain_sha: ps,
                size: content.len() as u64, deleted: false, history: vec![],
            });
        }
    };
    let mut write_old_registry = |sid: &str, metas: Vec<SpaceMeta>| {
        let mut a = AllSpace::empty(); a.seq = 1;
        for m in metas { a.spaces.insert(m.space_id.clone(), m); }
        let body = encrypt_allspace(&vk, &vid, sid, &a).unwrap();
        remote.put_create(&format!("v1/{sid}/all_space.json"), &body).unwrap();
    };
    let meta = |id: &str, name: &str, kind: SpaceKind| SpaceMeta {
        space_id: id.into(), name: name.into(), hide: false, deleted: false, kind, order: 0, hint_path: None, touched: 0,
    };

    // old sid A: space "sp-1" = note; quick with 1 note
    {
        let sid = "sid-old-1";
        let eng = format!("{sid}/spaces/sp-1");
        let mut m = Manifest::empty(); m.seq = 1;
        add_notes(&eng, &[("备忘录/来自旧A.md", "来自旧A的note。\n")], 1, &mut m);
        remote.put_create(&format!("v1/{eng}/manifest.bin"), &encrypt_manifest(&vk, &vid, &eng, &m).unwrap()).unwrap();
        let engq = format!("{sid}/spaces/quick");
        let mut q = Manifest::empty(); q.seq = 1;
        add_notes(&engq, &[("速记A.md", "速记A内容。\n")], 10, &mut q);
        remote.put_create(&format!("v1/{engq}/manifest.bin"), &encrypt_manifest(&vk, &vid, &engq, &q).unwrap()).unwrap();
        write_old_registry(sid, vec![meta("sp-1", "note", SpaceKind::Library), meta("quick", "快速备忘录", SpaceKind::Quick)]);
    }
    // old sid B: space "sp-2" = 文档B; quick with 2 notes; duplicate 快速备忘录 library (skip); legacy libs/oldkey
    {
        let sid = "sid-old-2";
        let eng = format!("{sid}/spaces/sp-2");
        let mut m = Manifest::empty(); m.seq = 1;
        add_notes(&eng, &[("备忘录/来自旧B.md", "来自旧B的文档。\n")], 20, &mut m);
        remote.put_create(&format!("v1/{eng}/manifest.bin"), &encrypt_manifest(&vk, &vid, &eng, &m).unwrap()).unwrap();
        let engq = format!("{sid}/spaces/quick");
        let mut q = Manifest::empty(); q.seq = 1;
        add_notes(&engq, &[("速记B1.md", "速记B1内容。\n"), ("速记B2.md", "速记B2内容。\n")], 30, &mut q);
        remote.put_create(&format!("v1/{engq}/manifest.bin"), &encrypt_manifest(&vk, &vid, &engq, &q).unwrap()).unwrap();
        let engdup = format!("{sid}/spaces/sp-dup");
        let mut d = Manifest::empty(); d.seq = 1;
        add_notes(&engdup, &[("旧速记副本.md", "不该出现的重复副本。\n")], 40, &mut d);
        remote.put_create(&format!("v1/{engdup}/manifest.bin"), &encrypt_manifest(&vk, &vid, &engdup, &d).unwrap()).unwrap();
        write_old_registry(sid, vec![
            meta("sp-2", "文档B", SpaceKind::Library),
            meta("quick", "快速备忘录", SpaceKind::Quick),
            meta("sp-dup", "快速备忘录", SpaceKind::Library),
        ]);

        // legacy libs/<oldkey>/ for a library named 旧库
        let name = "旧库";
        let key = format!("lib-{}", &notes_sync::crypto::sha256_hex(name.as_bytes())[..12]);
        let lsrc = format!("{sid}/libs/{key}");
        let mut lm = Manifest::empty(); lm.seq = 1;
        add_notes(&lsrc, &[("备忘录/来自legacy旧库.md", "来自legacy旧库。\n")], 50, &mut lm);
        remote.put_create(&format!("v1/{lsrc}/manifest.bin"), &encrypt_manifest(&vk, &vid, &lsrc, &lm).unwrap()).unwrap();
        let meta = serde_json::json!({"v":1,"name":name}).to_string();
        remote.put_create(&format!("v1/{lsrc}/lib.json"), &seal(&vk, format!("lib-meta-v1:{vid}:{lsrc}").as_bytes(), meta.as_bytes())).unwrap();
    }
    println!("seeded old-v2 registries under prefix={prefix}");
}
