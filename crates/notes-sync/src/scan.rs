//! Local library scanning (spec §6.1).
//!
//! Walks the library root and produces a snapshot of hashes. The docs directory itself is
//! never written to by the sync engine (only via reconciled apply transactions).

use std::collections::BTreeMap;
use std::path::Path;

use crate::crypto::sha256_hex;
use crate::format::Kind;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalFile {
    pub path: String,
    pub kind: Kind,
    /// Logical sha: sha of override content when an override exists, else the disk content.
    pub sha: String,
    pub size: u64,
    /// Physical disk sha at scan time (None if the file only exists as an override).
    pub disk_sha: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LocalSnapshot {
    pub files: BTreeMap<String, LocalFile>,
}

fn is_note_name(name: &str) -> bool {
    if name.starts_with('.') || name.ends_with(".tmp") {
        return false;
    }
    name.rsplit_once('.').map(|(_, ext)| ext.eq_ignore_ascii_case("md")).unwrap_or(false)
}

fn walk(root: &Path, rel_dir: &str, out: &mut BTreeMap<String, LocalFile>) -> std::io::Result<()> {
    let dir = if rel_dir.is_empty() { root.to_path_buf() } else { root.join(rel_dir) };
    let rd = match std::fs::read_dir(&dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else { continue };
        let ft = entry.file_type()?;
        if ft.is_symlink() {
            continue;
        }
        let rel = if rel_dir.is_empty() { name_str.to_string() } else { format!("{rel_dir}/{name_str}") };
        if ft.is_dir() {
            if name_str.starts_with('.') {
                continue;
            }
            if rel == "assets" {
                walk_assets(root, "assets", out)?;
                continue;
            }
            walk(root, &rel, out)?;
        } else if ft.is_file() {
            if name_str.starts_with('.') || name_str.ends_with(".tmp") || name_str.ends_with(".icloud") {
                continue;
            }
            if !is_note_name(name_str) {
                continue;
            }
            let full = entry.path();
            let bytes = std::fs::read(&full)?;
            let sha = sha256_hex(&bytes);
            out.insert(
                rel.clone(),
                LocalFile { path: rel, kind: Kind::Note, sha: sha.clone(), size: bytes.len() as u64, disk_sha: Some(sha) },
            );
        }
    }
    Ok(())
}

fn walk_assets(root: &Path, rel_dir: &str, out: &mut BTreeMap<String, LocalFile>) -> std::io::Result<()> {
    let dir = root.join(rel_dir);
    let rd = match std::fs::read_dir(&dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else { continue };
        let ft = entry.file_type()?;
        if ft.is_symlink() || name_str.starts_with('.') || name_str.ends_with(".tmp") || name_str.ends_with(".icloud") {
            continue;
        }
        let rel = format!("{rel_dir}/{name_str}");
        if ft.is_dir() {
            walk_assets(root, &rel, out)?;
        } else if ft.is_file() {
            let bytes = std::fs::read(entry.path())?;
            let sha = sha256_hex(&bytes);
            out.insert(
                rel.clone(),
                LocalFile { path: rel, kind: Kind::Asset, sha: sha.clone(), size: bytes.len() as u64, disk_sha: Some(sha) },
            );
        }
    }
    Ok(())
}

/// Scan the library root. `overrides` maps relative path -> full file bytes for dirty notes.
pub fn scan(root: &Path, overrides: &BTreeMap<String, Vec<u8>>) -> std::io::Result<LocalSnapshot> {
    let mut files = BTreeMap::new();
    walk(root, "", &mut files)?;
    for (path, bytes) in overrides {
        let sha = sha256_hex(bytes);
        if let Some(f) = files.get_mut(path) {
            f.sha = sha;
            f.size = bytes.len() as u64;
        } else {
            let kind = if path.starts_with("assets/") { Kind::Asset } else { Kind::Note };
            files.insert(
                path.clone(),
                LocalFile { path: path.clone(), kind, sha, size: bytes.len() as u64, disk_sha: None },
            );
        }
    }
    Ok(LocalSnapshot { files })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scan_finds_notes_assets_and_ignores_internal_files() {
        let root = std::env::temp_dir().join(format!("notes-sync-scan-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(root.join("备忘录")).unwrap();
        std::fs::create_dir_all(root.join(".conf")).unwrap();
        std::fs::create_dir_all(root.join("assets/sub")).unwrap();
        std::fs::write(root.join("备忘录/周会.md"), b"# hi").unwrap();
        std::fs::write(root.join(".conf/settings.json"), b"{}").unwrap();
        std::fs::write(root.join("备忘录/.hidden.md"), b"x").unwrap();
        std::fs::write(root.join("备忘录/a.md.icloud"), b"x").unwrap();
        std::fs::write(root.join("assets/pic.png"), b"png").unwrap();
        std::fs::write(root.join("assets/sub/b.bin"), b"bin").unwrap();
        std::fs::write(root.join("notes.txt"), b"ignored").unwrap();

        let snap = scan(&root, &BTreeMap::new()).unwrap();
        let mut keys: Vec<&str> = snap.files.keys().map(|s| s.as_str()).collect();
        keys.sort();
        assert_eq!(keys, vec!["assets/pic.png", "assets/sub/b.bin", "备忘录/周会.md"]);
        assert_eq!(snap.files["assets/pic.png"].kind, Kind::Asset);
        assert_eq!(snap.files["备忘录/周会.md"].kind, Kind::Note);
        assert!(snap.files["备忘录/周会.md"].disk_sha.is_some());

        // override changes the logical sha, keeps disk_sha
        let mut ov = BTreeMap::new();
        ov.insert("备忘录/周会.md".to_string(), b"# hi2".to_vec());
        let snap2 = scan(&root, &ov).unwrap();
        let f = &snap2.files["备忘录/周会.md"];
        assert_eq!(f.sha, sha256_hex(b"# hi2"));
        assert_eq!(f.disk_sha.as_deref(), Some(sha256_hex(b"# hi").as_str()));
        let _ = std::fs::remove_dir_all(&root);
    }
}
