//! Document persistence, modelled on Quiet.md's library: the sidebar mirrors a real folder.
//!
//! ```text
//! ~/Documents/Apple Notes 原型库/          ← app directory (can be moved into iCloud 云盘)
//! ├── settings.json                        ← app-level settings (editor preferences)
//! ├── layout.json                          ← app-level layout (list column width)
//! ├── libraries.json                       ← the 文档库 list (iCloud / QQ / user libraries)
//! ├── trash/                               ← 垃圾箱: deleted notes from every library
//! ├── 快速备忘录/                          ← Quick Notes (app-level special folder)
//! ├── iCloud/                              ← a 文档库
//! │   ├── 备忘录/                          ← folder = directory
//! │   │   └── <标题>.md                    ← note = file named after its title
//! │   ├── <用户文件夹>/
//! │   ├── .conf/                           ← library-level settings (smart folders, pinned, …)
//! │   └── assets/                          ← images referenced by notes
//! └── QQ/                                  ← another 文档库 (备忘录/, .conf/, assets/)
//! ```
//!
//! * The library location lives in `~/Library/Application Support/apple-notes/library.json`
//!   (`{"path": ...}`); `APPLE_NOTES_HOME` overrides it (Quiet.md's `QUIET_MD_HOME`).
//! * Duplicate titles get Quiet.md's ` (2)`, ` (3)` … suffix; illegal filename characters are
//!   mapped to their full-width forms (`data::file_name`).
//! * Each file is YAML front matter (时间, tags properties) + Markdown body.
//! * Writes are atomic (temp file + rename); deleting moves the file to `trash/`.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use crate::data::{self, Note};

pub const ENV_HOME: &str = "APPLE_NOTES_HOME";
pub const QUICK_DIR: &str = "快速备忘录";
pub const ICLOUD_DIR: &str = "iCloud";
/// The library's built-in folders, as paths relative to the app root.
pub const BUILTIN_DIRS: [&str; 3] = ["快速备忘录", "iCloud/备忘录", "QQ/备忘录"];
/// Per-library folders: `<library>/.conf` (library-level JSON) and `<library>/assets`.
pub const CONF: &str = ".conf";
pub const ASSETS: &str = "assets";
/// App-level files / directories directly under the root.
/// App-level settings directory: `<root>/.conf/` (hidden). Holds `settings.json`, `layout.json`,
/// `libraries.json`; `ai.json` (the AI assistant config) lives here too.
pub fn app_conf_dir(root: &Path) -> PathBuf { root.join(CONF) }
pub const SETTINGS_FILE: &str = "settings.json";
pub const LAYOUT_FILE: &str = "layout.json";
pub const LIBRARIES_FILE: &str = "libraries.json";
pub const TRASH_DIR: &str = "trash";
/// Earlier builds kept everything in `.apple-notes/` + `.assets/`; migrated on open.
pub const LEGACY_INTERNAL: &str = ".apple-notes";
pub const LEGACY_ASSETS: &str = ".assets";
pub const IMAGE_FILE: &str = "editor_img.png";

#[derive(Clone, Debug)]
pub struct Store {
    pub root: PathBuf,
}

/// An item in `trash/`: its name, the note/folder title, when it was deleted, whether it is a
/// folder (a deleted user folder moved here whole) and how many notes it holds.
#[derive(Clone, Debug, PartialEq)]
pub struct TrashEntry {
    pub file: String,
    pub title: String,
    pub deleted: String,
    pub folder: bool,
    pub count: usize,
}

/// `20261231-100000-标题[.md]` → (`2026/12/31 10:00`, `标题`).
pub fn parse_trash_name(name: &str) -> (String, String) {
    let rest = name.strip_suffix(".md").unwrap_or(name);
    if let Some((a, b)) = rest.split_once('-') {
        if a.len() == 8 && b.len() > 6 && b.as_bytes()[6] == b'-' {
            let t = &b[..6];
            let deleted = format!("{}/{}/{} {}:{}", &a[0..4], &a[4..6], &a[6..8], &t[0..2], &t[2..4]);
            return (deleted, b[7..].to_string());
        }
    }
    (String::new(), rest.to_string())
}

/// What 回收站 › 恢复 put back: the restored note's id, or the restored folder's relative path.
pub enum Restored {
    Note(String),
    Folder(String),
}

/// One 文档库 (library) listed in the sidebar as a section, as Quiet.md lists its top-level
/// folders (`folders.json`) — here kept in the app-level `libraries.json`.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Library {
    /// Stable key (`icloud`, `qq`, `lib-<millis>`).
    pub id: String,
    /// Sidebar section heading.
    pub name: String,
    /// The directory under the root holding this library's notes, `.conf/` and `assets/`
    /// (`iCloud`, `QQ`, or `<name>` for a new library).
    pub dir: String,
    /// Absolute folder path when the library lives outside the app root (Quiet.md's folders.json).
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub builtin: bool,
    /// 移出侧边栏: kept on disk, not listed.
    #[serde(default)]
    pub hidden: bool,
    /// Stable sync identity in the remote `all_space` registry (UUID; quick notes use "quick").
    #[serde(default)]
    pub space_id: String,
}

impl Library {
    pub fn is_icloud(&self) -> bool { self.id == "icloud" }
    /// The directory of its 备忘录 folder (notes written there show 备忘录 in their card).
    pub fn memo_dir(&self) -> String { format!("{}/备忘录", self.dir) }
    /// Library-level settings directory: `<library>/.conf`.
    pub fn conf_dir(&self) -> String { format!("{}/{}", self.dir, CONF) }
    /// Attachments directory: `<library>/assets`.
    pub fn assets_dir(&self) -> String { format!("{}/{}", self.dir, ASSETS) }
    pub fn disk_root(&self, app_root: &Path) -> PathBuf {
        self.path.as_ref().filter(|p| !p.trim().is_empty()).map(PathBuf::from).unwrap_or_else(|| app_root.join(&self.dir))
    }
}

/// Per-note metadata that Markdown cannot hold, kept in `.conf/note-meta.json` keyed by note id
/// (Quiet.md keeps the same in its library Meta): table column widths.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct NoteMeta {
    #[serde(default)]
    pub tables: Vec<Vec<f32>>,
}

/// Column widths the user dragged (`layout.json`): the note list's width with the
/// sidebar open (default 235) and with it folded away (default 284).
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct UiLayout {
    #[serde(default = "default_list_open")]
    pub list_open: f32,
    #[serde(default = "default_list_closed")]
    pub list_closed: f32,
}
fn default_list_open() -> f32 { 235.0 }
fn default_list_closed() -> f32 { 284.0 }
impl Default for UiLayout {
    fn default() -> Self {
        UiLayout { list_open: default_list_open(), list_closed: default_list_closed() }
    }
}

/// What the external-change poll compares: (relative path, mtime millis, byte length).
pub type Fingerprint = Vec<(String, u64, u64)>;

impl Store {
    /// Open the library, creating it (and writing the seed notes as real files) on first run.
    pub fn open() -> Self {
        let store = Store { root: Self::locate() };
        store.migrate_legacy();
        store.migrate_app_conf();
        let _ = fs::create_dir_all(store.root.join(CONF));
        let _ = fs::create_dir_all(store.root.join(TRASH_DIR));
        let hidden = store.load_hidden_folders();
        if !hidden.iter().any(|x| x == QUICK_DIR) {
            let _ = fs::create_dir_all(store.root.join(QUICK_DIR));
        }
        if !store.app_file(LIBRARIES_FILE).exists() {
            store.save_libraries(&store.load_libraries());
        }
        for lib in store.load_libraries() {
            // A deleted iCloud library stays gone: no folder is recreated until it is restored
            // or a note is written into it.
            if lib.is_icloud() && lib.hidden {
                continue;
            }
            if lib.path.is_some() || store.root.join(&lib.dir).exists() || lib.is_icloud() || lib.builtin {
                // A library created empty (no 备忘录 folder) stays empty; iCloud, built-in and
                // libraries that already have a 备忘录 keep the default folder.
                if lib.is_icloud() || lib.builtin || store.disk(&lib.memo_dir()).is_dir() {
                    store.ensure_library_dirs(&lib.dir);
                } else {
                    store.ensure_lib_conf_assets(&lib.dir);
                }
            }
        }
        // Built-in folders deleted from the sidebar stay deleted across launches: drop the empty
        // default folder the app used to recreate for them.
        for dir in ["iCloud/备忘录", QUICK_DIR] {
            if hidden.iter().any(|x| x == dir) {
                let p = store.disk(dir);
                let empty = fs::read_dir(&p).map(|mut rd| rd.next().is_none()).unwrap_or(false);
                if empty {
                    let _ = fs::remove_dir(&p);
                }
            }
        }
        if !store.has_any_note() && !store.app_file(".seeded").exists() {
            store.seed();
        }
        // The library folder may have been moved (into iCloud 云盘 by hand, or by an older
        // build): rebase absolute image/file paths in the notes that still point at the old place.
        store.repair_paths();
        store
    }

    /// Create the standard directories inside a library folder: `备忘录/`, `.conf/`, `assets/`,
    /// and leaf-editor's own root under `.conf/editor`.
    pub fn ensure_library_dirs(&self, dir: &str) {
        if dir.is_empty() || dir.starts_with('.') || dir.contains('/') {
            return;
        }
        let lib = self.lib_root_by_key(dir);
        let _ = fs::create_dir_all(lib.join("备忘录"));
        self.ensure_lib_conf_assets(dir);
    }

    /// Only the hidden `.conf/editor` and `assets/` of a library — no default 备忘录 folder, so a
    /// library created from 新建文档库 starts empty and gets its folders from 新建文件夹.
    pub fn ensure_lib_conf_assets(&self, dir: &str) {
        if dir.is_empty() || dir.starts_with('.') || dir.contains('/') {
            return;
        }
        let lib = self.lib_root_by_key(dir);
        let _ = fs::create_dir_all(lib.join(CONF).join("editor"));
        let _ = fs::create_dir_all(lib.join(ASSETS));
    }

    /// On-disk root for a library key (`iCloud`, `QQ`, or an added library's key).
    pub fn lib_root_by_key(&self, key: &str) -> PathBuf {
        self.load_libraries().into_iter()
            .find(|l| l.dir == key || (l.is_icloud() && key == ICLOUD_DIR))
            .map(|l| l.disk_root(&self.root))
            .unwrap_or_else(|| self.root.join(key))
    }

    /// Virtual path (root-relative: `iCloud/备忘录/x.md`, `QQ/备忘录/x.md`, `工作/备忘录/x.md`,
    /// `快速备忘录/x.md`) → real file on disk, honouring each library's custom `path`.
    pub fn disk(&self, rel: &str) -> PathBuf {
        if let Some((first, rest)) = rel.split_once('/') {
            if let Some(lib) = self.load_libraries().into_iter().find(|l| l.dir == first || (l.is_icloud() && first == ICLOUD_DIR)) {
                return lib.disk_root(&self.root).join(rest);
            }
        }
        self.root.join(rel)
    }

    /// Path of an app-level config file inside the hidden `<root>/.conf/` directory.
    pub fn app_file(&self, name: &str) -> PathBuf { self.root.join(CONF).join(name) }

    /// Move app-level JSON files from the root into the hidden `<root>/.conf/` directory
    /// (`settings.json`, `layout.json`, `libraries.json`, `ai.json`). Idempotent.
    fn migrate_app_conf(&self) {
        let conf = self.root.join(CONF);
        let _ = fs::create_dir_all(&conf);
        for name in [SETTINGS_FILE, LAYOUT_FILE, LIBRARIES_FILE, "ai.json"] {
            let src = self.root.join(name);
            if !src.is_file() {
                continue;
            }
            let dst = conf.join(name);
            if dst.exists() {
                // `.conf/` already has the real file: drop the stale root copy.
                let _ = fs::remove_file(&src);
            } else if fs::rename(&src, &dst).is_err() {
                let _ = fs::copy(&src, &dst);
                let _ = fs::remove_file(&src);
            }
        }
    }

    /// Earlier builds kept everything in `<root>/.apple-notes/` with iCloud's notes directly
    /// under the root (and QQ as `QQ/备忘录`). Move them to the per-library layout once:
    /// 备忘录 + user folders → `iCloud/`, `.assets` → `iCloud/assets`, `.apple-notes/editor`
    /// → `iCloud/.conf/editor`, the library JSONs → `iCloud/.conf/`, `trash/` →
    /// `<root>/trash`, `preferences.json` → `settings.json`, `layout.json` → `layout.json`,
    /// `libraries.json` → the app root. Idempotent.
    fn migrate_legacy(&self) {
        let old = self.root.join(LEGACY_INTERNAL);
        let icloud = self.root.join(ICLOUD_DIR);
        let old_memo = self.root.join("备忘录");
        if !old.exists() && !old_memo.exists() {
            return;
        }
        let _ = fs::create_dir_all(icloud.join(CONF));
        let _ = fs::create_dir_all(icloud.join(CONF).join("editor"));
        let _ = fs::create_dir_all(icloud.join(ASSETS));
        let _ = fs::create_dir_all(self.root.join(TRASH_DIR));
        // Which top-level dirs were libraries in the old layout?
        let mut lib_dirs: Vec<String> = Vec::new();
        if let Ok(text) = fs::read_to_string(old.join("libraries.json")) {
            if let Ok(mut v) = serde_json::from_str::<serde_json::Value>(&text) {
                if let Some(arr) = v.get_mut("libraries").and_then(|l| l.as_array_mut()) {
                    for l in arr {
                        let is_icloud = l.get("id").and_then(|i| i.as_str()) == Some("icloud");
                        if is_icloud {
                            l["dir"] = serde_json::Value::String(ICLOUD_DIR.into());
                        } else if let Some(d) = l.get("dir").and_then(|d| d.as_str()) {
                            if !d.is_empty() { lib_dirs.push(d.to_string()); }
                        }
                    }
                }
                let _ = fs::create_dir_all(self.root.join(CONF));
                if !self.app_file(LIBRARIES_FILE).exists() {
                    if let Ok(t) = serde_json::to_string_pretty(&v) {
                        let _ = atomic_write(&self.app_file(LIBRARIES_FILE), &t);
                    }
                }
            }
        }
        if !lib_dirs.iter().any(|d| d == "QQ") { lib_dirs.push("QQ".into()); }
        // iCloud's notes folders → iCloud/.
        if old_memo.is_dir() {
            move_dir(&old_memo, &icloud.join("备忘录"));
        }
        if let Ok(rd) = fs::read_dir(&self.root) {
            for e in rd.flatten() {
                let Some(name) = e.file_name().to_str().map(|s| s.to_string()) else { continue };
                if name.starts_with('.') || name == QUICK_DIR || name == ICLOUD_DIR || name == TRASH_DIR || lib_dirs.contains(&name) {
                    continue;
                }
                if e.path().is_dir() {
                    move_dir(&e.path(), &icloud.join(&name));
                }
            }
        }
        if self.root.join(LEGACY_ASSETS).is_dir() {
            move_dir(&self.root.join(LEGACY_ASSETS), &icloud.join(ASSETS));
        }
        if old.is_dir() {
            for f in ["seed-notes.json", "smart-folders.json", "builtin-smart.json", "hidden-folders.json", "pinned.json"] {
                let src = old.join(f);
                if src.is_file() {
                    let _ = fs::rename(&src, icloud.join(CONF).join(f));
                }
            }
            if old.join("editor").is_dir() {
                move_dir(&old.join("editor"), &icloud.join(CONF).join("editor"));
            }
            if old.join("preferences.json").is_file() {
                let _ = fs::rename(old.join("preferences.json"), self.root.join(SETTINGS_FILE));
            }
            if old.join("layout.json").is_file() {
                let _ = fs::rename(old.join("layout.json"), self.root.join(LAYOUT_FILE));
            }
            if let Ok(rd) = fs::read_dir(old.join(TRASH_DIR)) {
                for e in rd.flatten() {
                    let dst = self.root.join(TRASH_DIR).join(e.file_name());
                    if fs::rename(e.path(), &dst).is_err() {
                        let _ = fs::copy(e.path(), &dst);
                        let _ = fs::remove_file(e.path());
                    }
                }
            }
            let _ = fs::remove_dir_all(&old);
        }
        // libraries at the root keep their folders; give each `.conf/` and `assets/`.
        for d in &lib_dirs {
            if d != ICLOUD_DIR {
                self.ensure_library_dirs(d);
            }
        }
        // Rewrite absolute picture/project paths in the notes: `.assets/` → `iCloud/assets/`,
        // `.apple-notes/` → `iCloud/.conf/`.
        let root_plain = self.root.to_string_lossy().to_string();
        let root_enc = data::encode_url_path(&root_plain);
        let mut pairs: Vec<(String, String)> = Vec::new();
        for (r, enc) in [(&root_plain, false), (&root_enc, true)] {
            let sep = if enc { "%2F" } else { "/" };
            pairs.push((format!("{r}{sep}{LEGACY_ASSETS}{sep}"), format!("{r}{sep}{ICLOUD_DIR}{sep}{ASSETS}{sep}")));
            pairs.push((format!("{r}{sep}{LEGACY_INTERNAL}{sep}"), format!("{r}{sep}{ICLOUD_DIR}{sep}{CONF}{sep}")));
        }
        let folders = self.folders();
        for rel_dir in &folders {
            let Ok(rd) = fs::read_dir(self.root.join(rel_dir)) else { continue };
            for e in rd.flatten() {
                let path = e.path();
                if !is_note_file(&path) { continue }
                let Ok(text) = fs::read_to_string(&path) else { continue };
                let mut out = text.clone();
                for (from, to) in &pairs {
                    if out.contains(from.as_str()) {
                        out = out.replace(from.as_str(), to.as_str());
                    }
                }
                if out != text {
                    let _ = atomic_write(&path, &out);
                }
            }
        }
    }

    /// Absolute paths written in the notes (`<img src="…">`, `![…](…)`) that no longer exist,
    /// and whose file does exist under the library root, are rewritten to point at the current
    /// root (spaces percent-encoded when the original was). Lets a library moved between folders
    /// keep its pictures.
    pub fn repair_paths(&self) {
        for rel_dir in self.folders() {
            let Ok(rd) = fs::read_dir(self.disk(&rel_dir)) else { continue };
            for e in rd.flatten() {
                let path = e.path();
                if !is_note_file(&path) { continue }
                let Ok(text) = fs::read_to_string(&path) else { continue };
                let mut out = String::with_capacity(text.len());
                let mut rest = text.as_str();
                let mut changed = false;
                while let Some((at, open, close)) = next_path_token(rest) {
                    out.push_str(&rest[..at]);
                    let value = &rest[at..at + open];
                    if let Some(fixed) = self.rebase_path(value) {
                        out.push_str(&fixed);
                        changed = true;
                    } else {
                        out.push_str(value);
                    }
                    rest = &rest[at + open..];
                    // `open` runs to the closing delimiter or the text's end
                    let _ = close;
                }
                out.push_str(rest);
                if changed {
                    let _ = atomic_write(&path, &out);
                }
            }
        }
    }

    /// `raw` is an absolute path that doesn't exist here: if its tail is found under the current
    /// root, the path rewritten for where the library is now.
    fn rebase_path(&self, raw: &str) -> Option<String> {
        if raw.len() < 2 || !raw.starts_with('/') {
            return None;
        }
        let decoded = data::decode_url_path(raw);
        let p = Path::new(&decoded);
        if p.exists() {
            return None;
        }
        let comps: Vec<_> = p.components().collect();
        // Try the longest tail that names something inside the app directory (`.conf/…`,
        // `assets/…`, `iCloud/…`, a note folder …), deepest first.
        for k in 1..comps.len() {
            let tail: PathBuf = comps[k..].iter().collect();
            let first = tail.components().next().map(|c| c.as_os_str().to_string_lossy().to_string()).unwrap_or_default();
            let looks_in_library = first == CONF || first == ASSETS || first == QUICK_DIR || first == ICLOUD_DIR || first == "QQ" || first.contains(".md");
            if !looks_in_library {
                continue;
            }
            let candidate = self.root.join(&tail);
            if candidate.exists() {
                let enc = raw.contains('%');
                let sep = if raw.ends_with('/') || tail.to_string_lossy().is_empty() { "" } else { "/" };
                let root = self.root.to_string_lossy().to_string();
                return Some(if enc {
                    format!("{}{sep}{}", data::encode_url_path(&root), data::encode_url_path(&tail.to_string_lossy()))
                } else {
                    format!("{root}{sep}{}", tail.to_string_lossy())
                });
            }
        }
        None
    }

    /// `APPLE_NOTES_HOME` → `library.json` `{"path": …}` → `~/Documents/Apple Notes 原型库`.
    pub fn locate() -> PathBuf {
        if let Ok(p) = std::env::var(ENV_HOME) {
            if !p.trim().is_empty() {
                return PathBuf::from(p);
            }
        }
        let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
        let app_dir = PathBuf::from(&home).join("Library/Application Support/apple-notes");
        let pointer = app_dir.join("library.json");
        if let Ok(text) = fs::read_to_string(&pointer) {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) {
                if let Some(p) = v.get("path").and_then(|p| p.as_str()) {
                    if !p.trim().is_empty() {
                        return PathBuf::from(p);
                    }
                }
            }
        }
        let default = Self::local_default();
        let _ = fs::create_dir_all(&app_dir);
        Self::save_pointer(&default);
        default
    }

    /// The library's home on this Mac: `~/Documents/Apple Notes 原型库`.
    pub fn local_default() -> PathBuf {
        let home = std::env::var("HOME").unwrap_or_default();
        PathBuf::from(home).join("Documents/Apple Notes 原型库")
    }

    /// iCloud 云盘's folder (`~/Library/Mobile Documents/com~apple~CloudDocs`), when this Mac
    /// has one (signed in to iCloud with iCloud Drive on).
    pub fn icloud_drive() -> Option<PathBuf> {
        let home = std::env::var("HOME").ok()?;
        let dir = PathBuf::from(home).join("Library/Mobile Documents/com~apple~CloudDocs");
        dir.is_dir().then_some(dir)
    }

    /// Write `library.json` (`{"path": …}`) so the next launch opens `root`. With
    /// `APPLE_NOTES_HOME` set the environment decides the location, so no pointer is kept.
    pub fn save_pointer(root: &Path) {
        if std::env::var(ENV_HOME).map(|v| !v.trim().is_empty()).unwrap_or(false) {
            return;
        }
        let home = std::env::var("HOME").unwrap_or_default();
        let app_dir = PathBuf::from(&home).join("Library/Application Support/apple-notes");
        let _ = fs::create_dir_all(&app_dir);
        let json_path = serde_json::to_string(&root.to_string_lossy()).unwrap_or_else(|_| "\"\"".into());
        let _ = fs::write(app_dir.join("library.json"), format!("{{\"path\": {json_path}}}\n"));
    }

    /// Whether the library lives in iCloud 云盘: under its folder, or (Documents/Desktop with
    /// "Desktop & Documents Folders" on) flagged ubiquitous by macOS.
    pub fn in_icloud_drive(path: &Path) -> bool {
        let home = std::env::var("HOME").unwrap_or_default();
        let drive = PathBuf::from(home).join("Library/Mobile Documents/com~apple~CloudDocs");
        path.starts_with(&drive) || ubiquitous(path)
    }

    /// A short, human place for a library path: `iCloud 云盘 › Apple Notes 原型库`.
    pub fn short_location(path: &Path) -> String {
        let home = std::env::var("HOME").unwrap_or_default();
        let places: [(PathBuf, &str); 3] = [
            (PathBuf::from(&home).join("Library/Mobile Documents/com~apple~CloudDocs"), "iCloud 云盘"),
            (PathBuf::from(&home).join("Documents"), "文稿"),
            (PathBuf::from(&home).join("Desktop"), "桌面"),
        ];
        for (base, name) in places {
            if let Ok(rest) = path.strip_prefix(&base) {
                let r = rest.to_string_lossy();
                return if r.is_empty() { name.to_string() } else { format!("{name} › {r}") };
            }
        }
        path.display().to_string()
    }

    /// Move the whole library (notes, `.apple-notes`, `.assets`) to `dest` and point the pointer
    /// there. An existing empty folder is taken over; a non-empty one is another library, so the
    /// moved one gets the next free numbered name beside it. Returns where it landed.
    pub fn move_to(&mut self, dest: &Path) -> io::Result<PathBuf> {
        if dest == self.root {
            return Ok(self.root.clone());
        }
        let parent = dest.parent().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no parent folder"))?;
        fs::create_dir_all(parent)?;
        let base = dest.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "Apple Notes 原型库".into());
        let mut target = dest.to_path_buf();
        let mut n = 1;
        while target.exists() {
            let empty = fs::read_dir(&target).map(|mut rd| rd.next().is_none()).unwrap_or(false);
            if empty {
                let _ = fs::remove_dir(&target);
                break;
            }
            n += 1;
            target = parent.join(format!("{base} ({n})"));
        }
        if fs::rename(&self.root, &target).is_err() {
            copy_dir(&self.root, &target)?;
            fs::remove_dir_all(&self.root)?;
        }
        self.root = target.clone();
        Self::save_pointer(&self.root);
        Ok(target)
    }

    /// Files of the library still only in iCloud: macOS 13 and earlier leave `.Name.md.icloud`
    /// stand-ins, which are asked to download here (and counted for 设置 › 文档库).
    pub fn pending_downloads(&self) -> usize {
        let mut n = 0;
        for rel_dir in self.folders() {
            let Ok(rd) = fs::read_dir(self.disk(&rel_dir)) else { continue };
            for e in rd.flatten() {
                let p = e.path();
                let Some(name) = p.file_name().and_then(|s| s.to_str()) else { continue };
                if let Some(real) = placeholder_name(name) {
                    n += 1;
                    request_download(&self.disk(&rel_dir).join(real));
                    request_download(&p);
                }
            }
        }
        n
    }

    /// Every folder in the app, as paths relative to the root: 快速备忘录, iCloud's subfolders
    /// (备忘录 and the user-made ones), then each other library's 备忘录 folder (QQ/备忘录,
    /// 工作/备忘录 …).
    pub fn folders(&self) -> Vec<String> {
        let libs = self.load_libraries();
        let icloud_dir = libs.iter().find(|l| l.is_icloud()).map(|l| l.dir.clone()).unwrap_or_else(|| ICLOUD_DIR.to_string());
        let mut out: Vec<String> = vec![QUICK_DIR.to_string()];
        let subdirs = |root: PathBuf| -> Vec<String> {
            let mut subs: Vec<String> = fs::read_dir(root)
                .map(|rd| {
                    rd.flatten()
                        .filter(|e| e.path().is_dir())
                        .filter_map(|e| e.file_name().to_str().map(|s| s.to_string()))
                        .filter(|n| !n.starts_with('.') && n != ASSETS)
                        .collect()
                })
                .unwrap_or_default();
            subs.sort();
            subs
        };
        for s in subdirs(self.lib_root_by_key(&icloud_dir)) {
            out.push(format!("{icloud_dir}/{s}"));
        }
        for l in &libs {
            if !l.is_icloud() {
                for s in subdirs(self.lib_root_by_key(&l.dir)) {
                    out.push(format!("{}/{s}", l.dir));
                }
            }
        }
        out
    }

    /// Create a user folder inside the iCloud library: `iCloud/<name>` (Quiet.md's file-name
    /// rules, numbered ` (2)` … when taken). Returns the directory path relative to the root.
    pub fn create_folder(&self, name: &str) -> io::Result<String> {
        self.create_folder_in(ICLOUD_DIR, name)
    }

    /// Create a folder inside any library: `<library>/<name>` (Quiet.md's file-name rules,
    /// numbered ` (2)` … when taken). `lib_key` is a library's `dir` (`iCloud`, `TT`, …).
    pub fn create_folder_in(&self, lib_key: &str, name: &str) -> io::Result<String> {
        let key = if lib_key.is_empty() { ICLOUD_DIR } else { lib_key };
        let base = data::file_name(name);
        let parent = self.lib_root_by_key(key);
        let mut dir = base.clone();
        let mut n = 2;
        while parent.join(&dir).exists() || (key == ICLOUD_DIR && (dir == "备忘录" || BUILTIN_DIRS.contains(&format!("{ICLOUD_DIR}/{dir}").as_str()))) {
            dir = data::numbered(&base, n);
            n += 1;
        }
        fs::create_dir_all(&parent)?;
        fs::create_dir_all(parent.join(&dir))?;
        Ok(format!("{key}/{dir}"))
    }

    /// The iCloud library's `.conf` directory (holds smart folders, pinned notes, seed data).
    pub fn icloud_conf(&self) -> PathBuf {
        let dir = self.load_libraries().into_iter().find(|l| l.is_icloud()).map(|l| l.dir).unwrap_or_else(|| ICLOUD_DIR.to_string());
        self.root.join(dir).join(CONF)
    }

    /// Saved smart folders (sidebar entries that aren't directories), from
    /// `iCloud/.conf/smart-folders.json`: `{name, all, conds:[…]}` objects. A bare string
    /// (the first format) is read as a tag condition `#name`.
    pub fn load_smart_folders(&self) -> Vec<data::SmartFolderDef> {
        let path = self.icloud_conf().join("smart-folders.json");
        let Some(text) = fs::read_to_string(path).ok() else { return Vec::new() };
        let Some(arr) = serde_json::from_str::<serde_json::Value>(&text).ok().and_then(|v| v.as_array().cloned()) else { return Vec::new() };
        arr.into_iter()
            .filter_map(|v| match v {
                serde_json::Value::String(name) => Some(data::SmartFolderDef {
                    all: true,
                    conds: vec![data::CondDef::Tag { op: "all".into(), tags: vec![format!("#{name}")] }],
                    name,
                }),
                other => serde_json::from_value::<data::SmartFolderDef>(other).ok(),
            })
            .collect()
    }

    pub fn save_smart_folders(&self, list: &[data::SmartFolderDef]) {
        let path = self.icloud_conf().join("smart-folders.json");
        let _ = fs::create_dir_all(self.icloud_conf());
        if let Ok(text) = serde_json::to_string_pretty(list) {
            let _ = atomic_write(&path, &text);
        }
    }

    /// Renamed / edited built-in smart folders (Python, Rust, Linux), keyed by their id, in
    /// `iCloud/.conf/builtin-smart.json`.
    pub fn load_builtin_smart(&self) -> std::collections::HashMap<String, data::SmartFolderDef> {
        let path = self.icloud_conf().join("builtin-smart.json");
        fs::read_to_string(path)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    pub fn save_builtin_smart(&self, map: &std::collections::HashMap<String, data::SmartFolderDef>) {
        let path = self.icloud_conf().join("builtin-smart.json");
        let _ = fs::create_dir_all(self.icloud_conf());
        if let Ok(text) = serde_json::to_string_pretty(map) {
            let _ = atomic_write(&path, &text);
        }
    }

    /// Built-in smart folders deleted from the sidebar (hidden until restored on disk).
    pub fn load_hidden_folders(&self) -> Vec<String> {
        let path = self.icloud_conf().join("hidden-folders.json");
        fs::read_to_string(path).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
    }

    pub fn save_hidden_folders(&self, list: &[String]) {
        let path = self.icloud_conf().join("hidden-folders.json");
        let _ = fs::create_dir_all(self.icloud_conf());
        if let Ok(text) = serde_json::to_string_pretty(list) {
            let _ = atomic_write(&path, &text);
        }
    }

    /// The 文档库 sections (app-level `libraries.json`): iCloud and QQ by default. Each is a
    /// directory under the app root with its own folders, `.conf/` and `assets/`.
    pub fn load_libraries(&self) -> Vec<Library> {
        let path = self.app_file(LIBRARIES_FILE);
        let mut def = |id: &str, name: &str, dir: &str, builtin: bool| Library { id: id.into(), name: name.into(), dir: dir.into(), path: None, builtin, hidden: false, space_id: String::new() };
        if let Ok(text) = fs::read_to_string(&path) {
            #[derive(serde::Deserialize)]
            struct File { libraries: Vec<Library> }
            if let Ok(mut f) = serde_json::from_str::<File>(&text) {
                for l in f.libraries.iter_mut() {
                    // Old layout: iCloud was the root itself (`dir: ""`).
                    if l.is_icloud() { l.dir = ICLOUD_DIR.into(); }
                }
                if !f.libraries.iter().any(|l| l.is_icloud()) {
                    f.libraries.insert(0, def("icloud", "iCloud", ICLOUD_DIR, true));
                }
                return f.libraries;
            }
        }
        vec![
            def("icloud", "iCloud", ICLOUD_DIR, true),
            def("qq", "QQ", "QQ", true),
        ]
    }

    pub fn save_libraries(&self, list: &[Library]) {
        #[derive(serde::Serialize)]
        struct File<'a> { libraries: &'a [Library] }
        let _ = fs::create_dir_all(self.root.join(CONF));
        if let Ok(text) = serde_json::to_string_pretty(&File { libraries: list }) {
            let _ = atomic_write(&self.app_file(LIBRARIES_FILE), &text);
        }
    }

    /// Per-note metadata from `.conf/note-meta.json`.
    pub fn load_note_meta(&self) -> std::collections::HashMap<String, NoteMeta> {
        fs::read_to_string(self.app_file("note-meta.json")).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
    }

    pub fn save_note_meta(&self, map: &std::collections::HashMap<String, NoteMeta>) {
        let _ = fs::create_dir_all(self.root.join(CONF));
        if let Ok(t) = serde_json::to_string_pretty(map) {
            let _ = atomic_write(&self.app_file("note-meta.json"), &t);
        }
    }

    /// The note list's dragged width (`.conf/layout.json` at the app root).
    pub fn load_ui_layout(&self) -> UiLayout {
        let path = self.app_file(LAYOUT_FILE);
        fs::read_to_string(path).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
    }

    pub fn save_ui_layout(&self, layout: &UiLayout) {
        let _ = fs::create_dir_all(self.root.join(CONF));
        let path = self.app_file(LAYOUT_FILE);
        if let Ok(text) = serde_json::to_string_pretty(layout) {
            let _ = atomic_write(&path, &text);
        }
    }

    /// Absolute path of the seed image inside `iCloud/assets/` (referenced by seeded notes).
    pub fn image_abs(&self) -> String {
        self.root.join(ICLOUD_DIR).join(ASSETS).join(IMAGE_FILE).to_string_lossy().to_string()
    }

    /// leaf-editor's data root for a library: `<library>/.conf/editor`.
    pub fn editor_root_in(&self, lib_dir: &str) -> PathBuf {
        self.lib_root_by_key(lib_dir).join(CONF).join("editor")
    }

    /// The library directory a note belongs to (its folder path's first component when that is a
    /// known library, else iCloud). 快速备忘录 lives in iCloud.
    pub fn library_dir_of(&self, note_dir: &str) -> String {
        let first = note_dir.split('/').next().unwrap_or("");
        if self.load_libraries().iter().any(|l| l.dir == first) {
            first.to_string()
        } else {
            ICLOUD_DIR.to_string()
        }
    }

    pub fn editor_root(&self) -> PathBuf {
        self.editor_root_in(ICLOUD_DIR)
    }

    pub fn has_any_note(&self) -> bool {
        self.folders().iter().any(|d| {
            fs::read_dir(self.disk(d))
                .map(|rd| rd.flatten().any(|e| is_note_file(&e.path())))
                .unwrap_or(false)
        })
    }

    /// First run: write the prototype's 98 seed notes as real files, one per folder, plus the
    /// image they embed.
    fn seed(&self) {
        // The prototype's seed dataset is written into iCloud's `.conf/seed-notes.json` and read
        // from there — the library owns its data, not the app's assets. (The crate keeps a
        // template for first runs only.)
        let conf = self.icloud_conf();
        let _ = fs::create_dir_all(&conf);
        let seed_file = conf.join("seed-notes.json");
        let _ = fs::write(&seed_file, include_str!("../seed/notes.json"));
        let img = self.root.join(ICLOUD_DIR).join(ASSETS).join(IMAGE_FILE);
        let _ = fs::create_dir_all(img.parent().unwrap());
        let _ = fs::write(&img, include_bytes!("../assets/editor_img.png"));
        let _ = fs::write(self.app_file(".seeded"), "1");
        let img_abs = self.image_abs();
        for s in data::seed_notes() {
            let dir: &str = match s.folder.as_str() {
                "quick" => QUICK_DIR,
                "qq" => "QQ/备忘录",
                _ => "iCloud/备忘录",
            };
            let yaml = data::compose_yaml(&s.date, &s.time, &s.tags);
            let body = data::seed_body(&s, &img_abs);
            let stem = self.unique_stem(dir, &s.title);
            let path = self.disk(dir).join(format!("{stem}.md"));
            let _ = fs::create_dir_all(path.parent().unwrap());
            let _ = atomic_write(&path, &compose_file(&yaml, &body));
        }
    }

    /// Scan every folder (built-in and user-made): every visible `.md` file is a note.
    pub fn scan(&self) -> Vec<Note> {
        let mut notes = Vec::new();
        for rel_dir in self.folders() {
            let Ok(rd) = fs::read_dir(self.disk(&rel_dir)) else { continue };
            let all: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
            for p in &all {
                if let Some(name) = p.file_name().and_then(|s| s.to_str()).and_then(placeholder_name) {
                    // `.Note.md.icloud`: still only in iCloud; ask macOS to download it.
                    request_download(&self.disk(&rel_dir).join(name));
                    request_download(p);
                }
            }
            let mut entries: Vec<PathBuf> = all.into_iter().filter(|p| is_note_file(p)).collect();
            entries.sort();
            for path in entries {
                let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else { continue };
                let Ok(text) = fs::read_to_string(&path) else { continue };
                let (yaml, body) = split_front(&text);
                let (date, time) = data::parse_time_prop(&yaml).unwrap_or_else(|| ("2026/1/1".into(), "00:00".into()));
                let mtime = fs::metadata(&path)
                    .ok()
                    .and_then(|m| m.modified().ok())
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                let mut note = Note {
                    id: format!("{rel_dir}/{stem}.md"),
                    dir: rel_dir.clone(),
                    title: data::display_title(&rel_dir, stem),
                    tags: Vec::new(),
                    date,
                    time,
                    body,
                    yaml,
                    dirty: false,
                    mtime,
                };
                // front matter `tags` + inline `#标签` in the body
                note.refresh_tags();
                notes.push(note);
            }
        }
        notes
    }

    /// A stem no file in `dir` (a folder relative to the root) uses yet: `title`, then
    /// `title (2)`, `title (3)` …
    pub fn unique_stem(&self, dir: &str, title: &str) -> String {
        let base = data::file_name(title);
        let dir = self.disk(dir);
        let mut stem = base.clone();
        let mut n = 2;
        while dir.join(format!("{stem}.md")).exists() {
            stem = data::numbered(&base, n);
            n += 1;
        }
        stem
    }

    /// Write a note to disk (temp + rename) under its title's file name. If the title changed,
    /// the file is renamed and the old name removed — the new relative path is returned.
    pub fn save(&self, note: &Note) -> io::Result<String> {
        let rel_dir = note.dir.clone();
        let dir = self.disk(&rel_dir);
        fs::create_dir_all(&dir)?;
        let base = data::file_name(&note.title);
        let cur: Option<PathBuf> = if note.id.is_empty() { None } else { Some(self.disk(&note.id)) };
        let text = compose_file(&note.yaml, &note.body);
        let mut stem = base.clone();
        let mut n = 2;
        loop {
            let path = dir.join(format!("{stem}.md"));
            let is_cur = cur.as_ref().is_some_and(|c| c == &path);
            if is_cur || !path.exists() {
                atomic_write(&path, &text)?;
                if let Some(c) = &cur {
                    if c != &path {
                        let _ = fs::remove_file(c);
                    }
                }
                return Ok(format!("{rel_dir}/{stem}.md"));
            }
            stem = data::numbered(&base, n);
            n += 1;
        }
    }

    /// Remove a user folder's directory (`iCloud/<name>` only; its notes are moved to the
    /// trash first by the caller). Refuses built-in/nested paths.
    pub fn delete_folder(&self, dir: &str) -> io::Result<()> {
        let name = dir.strip_prefix(&format!("{ICLOUD_DIR}/")).unwrap_or("");
        let bad = name.is_empty() || name.contains('/') || name.starts_with('.') || name == "备忘录" || crate::store::BUILTIN_DIRS.contains(&dir);
        if bad {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a user folder"));
        }
        let path = if dir == ICLOUD_DIR || dir.is_empty() { self.root.join(dir) } else { self.lib_root_by_key(dir) };
        if path.is_dir() { fs::remove_dir_all(path) } else { Ok(()) }
    }

    /// Remove the iCloud library's folder (its notes are already in the trash).
    pub fn remove_library_dir_lib(&self, dir: &str) -> io::Result<()> {
        let path = self.lib_root_by_key(dir);
        if path.is_dir() { fs::remove_dir_all(path) } else { Ok(()) }
    }

    /// Remove a 文档库's whole directory (after its notes were moved to the trash).
    pub fn remove_library_dir(&self, dir: &str) -> io::Result<()> {
        if dir.is_empty() || dir == ICLOUD_DIR || dir.contains('/') || dir.starts_with('.') {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a removable library"));
        }
        let path = self.lib_root_by_key(dir);
        if path.is_dir() { fs::remove_dir_all(path) } else { Ok(()) }
    }

    /// Delete → move the file into the app-level `trash/` (timestamped, never destroyed).
    pub fn trash(&self, note: &Note) -> io::Result<()> {
        let src = self.disk(&note.id);
        if !src.exists() {
            return Ok(());
        }
        let trash_dir = self.root.join(TRASH_DIR);
        fs::create_dir_all(&trash_dir)?;
        let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
        let base = data::file_name(&note.title);
        let mut name = format!("{stamp}-{base}.md");
        let mut n = 2;
        while trash_dir.join(&name).exists() {
            name = format!("{stamp}-{}.md", data::numbered(&base, n));
            n += 1;
        }
        let dst = trash_dir.join(name);
        if fs::rename(&src, &dst).is_err() {
            fs::copy(&src, &dst)?;
            let _ = fs::remove_file(&src);
        }
        Ok(())
    }

    /// Where a trashed folder came from: `<trash file name> → original relative folder path`
    /// (e.g. `20261231-154603-工作 → TT/工作`), in `trash/.origins.json`.
    fn trash_origins_file(&self) -> PathBuf {
        self.root.join(TRASH_DIR).join(".origins.json")
    }

    fn load_trash_origins(&self) -> std::collections::HashMap<String, String> {
        fs::read_to_string(self.trash_origins_file()).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
    }

    fn save_trash_origins(&self, map: &std::collections::HashMap<String, String>) {
        let _ = fs::create_dir_all(self.root.join(TRASH_DIR));
        if let Ok(t) = serde_json::to_string_pretty(map) {
            let _ = atomic_write(&self.trash_origins_file(), &t);
        }
    }

    /// Delete a user folder → move the whole directory into `trash/` as a folder entry
    /// (timestamped, never destroyed). Restoring puts the folder back.
    pub fn trash_folder(&self, dir: &str) -> io::Result<()> {
        let src = self.disk(dir);
        if !src.is_dir() {
            return Ok(());
        }
        let name = dir.rsplit('/').next().unwrap_or(dir);
        let trash_dir = self.root.join(TRASH_DIR);
        fs::create_dir_all(&trash_dir)?;
        let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
        let base = data::file_name(name);
        let mut fname = format!("{stamp}-{base}");
        let mut n = 2;
        while trash_dir.join(&fname).exists() {
            fname = format!("{stamp}-{}", data::numbered(&base, n));
            n += 1;
        }
        let dst = trash_dir.join(&fname);
        if fs::rename(&src, &dst).is_err() {
            copy_dir(&src, &dst)?;
            let _ = fs::remove_dir_all(&src);
        }
        let mut origins = self.load_trash_origins();
        origins.insert(fname, dir.to_string());
        self.save_trash_origins(&origins);
        Ok(())
    }

    /// The notes and folders in `trash/` (newest first), as the 回收站 page lists them.
    pub fn trash_entries(&self) -> Vec<TrashEntry> {
        let dir = self.root.join(TRASH_DIR);
        let mut out: Vec<TrashEntry> = fs::read_dir(&dir)
            .map(|rd| {
                rd.flatten()
                    .filter_map(|e| {
                        let path = e.path();
                        let file = e.file_name().to_str()?.to_string();
                        if file.starts_with('.') {
                            return None;
                        }
                        if path.is_dir() {
                            let count = fs::read_dir(&path)
                                .map(|r| r.flatten().filter(|x| is_note_file(&x.path())).count())
                                .unwrap_or(0);
                            let (deleted, title) = parse_trash_name(&file);
                            Some(TrashEntry { file, title, deleted, folder: true, count })
                        } else if file.ends_with(".md") {
                            let (deleted, title) = parse_trash_name(&file);
                            Some(TrashEntry { file, title, deleted, folder: false, count: 1 })
                        } else {
                            None
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();
        out.sort_by(|a, b| b.file.cmp(&a.file));
        out
    }

    /// Put a trashed item back: a note goes into iCloud's 备忘录 under its title (numbered
    /// ` (2)` when taken); a folder goes back into the library it came from under its name (an
    /// empty default `备忘录` / `快速备忘录` folder left behind is taken over).
    pub fn restore_trash(&self, file: &str) -> io::Result<Restored> {
        if file.is_empty() || file.contains('/') || file.starts_with('.') {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a trash file"));
        }
        let src = self.root.join(TRASH_DIR).join(file);
        if !src.exists() {
            return Err(io::Error::new(io::ErrorKind::NotFound, "gone"));
        }
        let (_, title) = parse_trash_name(file);
        if src.is_dir() {
            let mut origins = self.load_trash_origins();
            let origin = origins.remove(file).filter(|o| !o.trim().is_empty());
            let base = data::file_name(if title.is_empty() { "恢复的文件夹" } else { &title });
            // Back into the library the folder came from: its original parent (the library root
            // for `TT/工作` → `TT`, `iCloud/工作` → `iCloud`, the app root for `快速备忘录`). Old
            // entries without a recorded origin go to iCloud.
            let (parent, rel_parent) = match origin.as_deref() {
                Some(o) => match o.rsplit_once('/') {
                    Some((p, _)) => (self.disk(&format!("{p}/")), Some(p.to_string())),
                    None => (self.root.clone(), None),
                },
                None => (self.lib_root_by_key(ICLOUD_DIR), Some(ICLOUD_DIR.to_string())),
            };
            fs::create_dir_all(&parent)?;
            let mut name = base.clone();
            let mut n = 2;
            while parent.join(&name).exists() {
                // An empty built-in folder left behind by the app is taken over by the restored one.
                if name == base && (base == "备忘录" || base == QUICK_DIR) {
                    let d = parent.join(&name);
                    let empty = fs::read_dir(&d).map(|mut rd| rd.next().is_none()).unwrap_or(false);
                    if empty {
                        let _ = fs::remove_dir(&d);
                        break;
                    }
                }
                name = data::numbered(&base, n);
                n += 1;
            }
            let dst = parent.join(&name);
            if fs::rename(&src, &dst).is_err() {
                copy_dir(&src, &dst)?;
                fs::remove_dir_all(&src)?;
            }
            self.save_trash_origins(&origins);
            let rel = match rel_parent {
                Some(p) => format!("{p}/{name}"),
                None => name,
            };
            return Ok(Restored::Folder(rel));
        }
        let memo = format!("{ICLOUD_DIR}/备忘录");
        let stem = self.unique_stem(&memo, &title);
        let dir = self.disk(&memo);
        fs::create_dir_all(&dir)?;
        let dst = dir.join(format!("{stem}.md"));
        if fs::rename(&src, &dst).is_err() {
            fs::copy(&src, &dst)?;
            fs::remove_file(&src)?;
        }
        Ok(Restored::Note(format!("{memo}/{stem}.md")))
    }

    /// 永久删除 one trashed note or folder.
    pub fn purge_trash(&self, file: &str) -> io::Result<()> {
        if file.is_empty() || file.contains('/') || file.starts_with('.') {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a trash file"));
        }
        let path = self.root.join(TRASH_DIR).join(file);
        let mut origins = self.load_trash_origins();
        if origins.remove(file).is_some() {
            self.save_trash_origins(&origins);
        }
        if path.is_dir() {
            fs::remove_dir_all(path)
        } else if path.is_file() {
            fs::remove_file(path)
        } else {
            Ok(())
        }
    }

    /// 清空回收站.
    pub fn empty_trash(&self) {
        let dir = self.root.join(TRASH_DIR);
        if let Ok(rd) = fs::read_dir(&dir) {
            for e in rd.flatten() {
                let p = e.path();
                if p.is_dir() {
                    let _ = fs::remove_dir_all(p);
                } else if p.is_file() {
                    let _ = fs::remove_file(p);
                }
            }
        }
        let _ = fs::remove_file(self.trash_origins_file());
    }

    /// 移动到: move a note's file into another folder directory (same title, ` (2)` if taken).
    /// Returns the note's new relative path.
    pub fn move_note(&self, note: &Note, dir: &str) -> io::Result<String> {
        if note.dir == dir {
            return Ok(note.id.clone());
        }
        let src = self.disk(&note.id);
        let dest_dir = self.disk(dir);
        fs::create_dir_all(&dest_dir)?;
        let stem = note.id.rsplit('/').next().unwrap_or(&note.id).trim_end_matches(".md").to_string();
        let mut name = stem.clone();
        let mut n = 2;
        while dest_dir.join(format!("{name}.md")).exists() {
            name = data::numbered(&stem, n);
            n += 1;
        }
        let dst = dest_dir.join(format!("{name}.md"));
        if fs::rename(&src, &dst).is_err() {
            fs::copy(&src, &dst)?;
            let _ = fs::remove_file(&src);
        }
        Ok(format!("{dir}/{name}.md"))
    }

    /// Pinned notes (ids), `iCloud/.conf/pinned.json`.
    pub fn load_pinned(&self) -> Vec<String> {
        let path = self.icloud_conf().join("pinned.json");
        fs::read_to_string(path).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
    }

    pub fn save_pinned(&self, ids: &[String]) {
        let path = self.icloud_conf().join("pinned.json");
        let _ = fs::create_dir_all(self.icloud_conf());
        if let Ok(text) = serde_json::to_string_pretty(ids) {
            let _ = atomic_write(&path, &text);
        }
    }

    /// Snapshot of the note files on disk, for spotting changes made outside the app.
    pub fn fingerprint(&self) -> Fingerprint {
        let mut fp = Fingerprint::new();
        for rel_dir in self.folders() {
            let Ok(rd) = fs::read_dir(self.disk(&rel_dir)) else { continue };
            for e in rd.flatten() {
                let path = e.path();
                if !is_note_file(&path) {
                    continue;
                }
                let Ok(md) = fs::metadata(&path) else { continue };
                let mtime = md
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_millis() as u64)
                    .unwrap_or(0);
                if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                    fp.push((format!("{rel_dir}/{name}"), mtime, md.len()));
                }
            }
        }
        fp.sort();
        fp
    }
}

fn is_note_file(p: &Path) -> bool {
    let Some(name) = p.file_name().and_then(|n| n.to_str()) else { return false };
    if name.starts_with('.') || !p.is_file() {
        return false;
    }
    p.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("md"))
}

fn atomic_write(path: &Path, text: &str) -> io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    fs::write(&tmp, text)?;
    fs::rename(&tmp, path)
}

/// `---\n{yaml}\n---\n\n{body}\n` (omitting whichever half is empty).
pub fn compose_file(yaml: &str, body: &str) -> String {
    let yaml = yaml.trim();
    let body = body.trim_end();
    if yaml.is_empty() {
        if body.is_empty() { String::new() } else { format!("{body}\n") }
    } else if body.is_empty() {
        format!("---\n{yaml}\n---\n")
    } else {
        format!("---\n{yaml}\n---\n\n{body}\n")
    }
}

/// Split a note file into (front matter YAML, body). Files without front matter have empty YAML.
pub fn split_front(text: &str) -> (String, String) {
    let text = text.replace("\r\n", "\n");
    let Some(rest) = text.strip_prefix("---\n") else { return (String::new(), text.trim().to_string()) };
    // The closing delimiter is a line that is exactly `---`.
    let mut offset = 0usize;
    for line in rest.split_inclusive('\n') {
        let trimmed = line.trim_end_matches('\n');
        if trimmed == "---" || trimmed == "..." {
            let yaml = rest[..offset].trim_end().to_string();
            let body = rest[offset + line.len()..].trim_start_matches('\n').trim_end().to_string();
            return (yaml, body);
        }
        offset += line.len();
    }
    // No closing delimiter: treat the whole thing as body.
    (String::new(), text.trim().to_string())
}


/// `.Name.md.icloud` → `Name.md`: an undownloaded note's placeholder on macOS 13 and earlier.
pub fn placeholder_name(name: &str) -> Option<&str> {
    let inner = name.strip_prefix('.')?.strip_suffix(".icloud")?;
    let md = Path::new(inner).extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("md"));
    (md && !inner.starts_with('.')).then_some(inner)
}

fn move_dir(from: &Path, to: &Path) -> io::Result<()> {
    if !from.exists() {
        return Ok(());
    }
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent)?;
    }
    if to.exists() {
        let _ = fs::remove_dir_all(to);
    }
    if fs::rename(from, to).is_err() {
        copy_dir(from, to)?;
        let _ = fs::remove_dir_all(from);
    }
    Ok(())
}

fn copy_dir(from: &Path, to: &Path) -> io::Result<()> {
    fs::create_dir_all(to)?;
    for e in fs::read_dir(from)? {
        let e = e?;
        let (src, dst) = (e.path(), to.join(e.file_name()));
        if e.file_type()?.is_dir() {
            copy_dir(&src, &dst)?;
        } else {
            fs::copy(&src, &dst)?;
        }
    }
    Ok(())
}

/// Whether macOS says `path` is an iCloud item (also true for Documents/Desktop with
/// "Desktop & Documents Folders" on, which are not under com~apple~CloudDocs).
#[cfg(target_os = "macos")]
#[allow(unexpected_cfgs)]
fn ubiquitous(path: &Path) -> bool {
    use objc::runtime::{BOOL, NO, Object};
    use objc::{class, msg_send, sel, sel_impl};
    let mut p: &Path = path;
    while !p.exists() {
        match p.parent() {
            Some(q) => p = q,
            None => return false,
        }
    }
    let s = p.to_string_lossy();
    unsafe {
        let ns: *mut Object = msg_send![class!(NSString), alloc];
        let ns: *mut Object = msg_send![ns, initWithBytes: s.as_ptr() length: s.len() encoding: 4usize];
        let url: *mut Object = msg_send![class!(NSURL), fileURLWithPath: ns];
        let _: () = msg_send![ns, release];
        let mut value: *mut Object = std::ptr::null_mut();
        let ok: BOOL = msg_send![url, getResourceValue: &mut value forKey: NSURLIsUbiquitousItemKey error: std::ptr::null_mut::<*mut Object>()];
        if ok == NO || value.is_null() {
            return false;
        }
        let on: BOOL = msg_send![value, boolValue];
        on != NO
    }
}

#[cfg(target_os = "macos")]
#[link(name = "Foundation", kind = "framework")]
unsafe extern "C" {
    static NSURLIsUbiquitousItemKey: *mut objc::runtime::Object;
}

#[cfg(not(target_os = "macos"))]
fn ubiquitous(_path: &Path) -> bool {
    false
}

/// Ask macOS to download a file that is still only in iCloud.
#[cfg(target_os = "macos")]
#[allow(unexpected_cfgs)]
fn request_download(path: &Path) {
    use objc::runtime::{BOOL, Object};
    use objc::{class, msg_send, sel, sel_impl};
    let s = path.to_string_lossy();
    unsafe {
        let ns: *mut Object = msg_send![class!(NSString), alloc];
        let ns: *mut Object = msg_send![ns, initWithBytes: s.as_ptr() length: s.len() encoding: 4usize];
        let url: *mut Object = msg_send![class!(NSURL), fileURLWithPath: ns];
        let _: () = msg_send![ns, release];
        let fm: *mut Object = msg_send![class!(NSFileManager), defaultManager];
        let mut err: *mut Object = std::ptr::null_mut();
        let _: BOOL = msg_send![fm, startDownloadingUbiquitousItemAtURL: url error: &mut err];
    }
}

#[cfg(not(target_os = "macos"))]
fn request_download(_path: &Path) {}


/// The next absolute path written in a note: `<img src="…">` / `src='…'` / `![alt](…)`, as
/// `(offset of the path, length of the path, closing delimiter)`. The path starts with `/`.
fn next_path_token(s: &str) -> Option<(usize, usize, char)> {
    let mut best: Option<(usize, usize, char)> = None;
    let mut consider = |cand: (usize, usize, char)| {
        if best.is_none_or(|b| cand.0 < b.0) {
            best = Some(cand);
        }
    };
    for (pat, close) in [("src=\"", '"'), ("src='", '\'')] {
        let mut from = 0;
        while let Some(i) = s[from..].find(pat) {
            let start = from + i + pat.len();
            let rest = &s[start..];
            let len = rest.find(close).unwrap_or(rest.len());
            if rest[..len].starts_with('/') {
                consider((start, len, close));
                break;
            }
            from = start;
        }
    }
    let mut from = 0;
    while let Some(i) = s[from..].find("](") {
        let start0 = from + i + 2;
        let rest = &s[start0..];
        let (skip, r) = if let Some(r) = rest.strip_prefix('<') { (1, r) } else { (0, rest) };
        if r.starts_with('/') {
            let len = r.find(')').unwrap_or(r.len());
            consider((start0 + skip, len, ')'));
            break;
        }
        from = start0;
    }
    best
}

#[cfg(test)]
mod folder_delete_tests {
    use super::*;
    #[test]
    fn delete_icloud_user_folder_moves_to_trash() {
        let root = std::env::temp_dir().join(format!("an-del-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let s = Store { root: root.clone() };
        s.save_libraries(&s.load_libraries());
        s.ensure_library_dirs(ICLOUD_DIR);
        let dir = s.create_folder("工作").unwrap();
        assert_eq!(dir, "iCloud/工作");
        fs::write(root.join("iCloud/工作/a.md"), "x").unwrap();
        s.trash_folder(&dir).unwrap();
        assert!(!root.join("iCloud/工作").exists(), "folder should be moved to trash");
        s.delete_folder(&dir).unwrap();
        assert!(s.trash_entries().iter().any(|t| t.folder && t.title == "工作"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn deleted_memo_folder_restores_over_empty_default() {
        let root = std::env::temp_dir().join(format!("an-del-memo-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let s = Store { root: root.clone() };
        s.save_libraries(&s.load_libraries());
        s.ensure_library_dirs(ICLOUD_DIR);
        fs::write(root.join("iCloud/备忘录/a.md"), "x").unwrap();
        s.trash_folder("iCloud/备忘录").unwrap();
        assert!(!root.join("iCloud/备忘录").exists());
        // the app recreates the empty default folder; restoring takes its place
        s.ensure_library_dirs(ICLOUD_DIR);
        let entry = s.trash_entries().into_iter().find(|t| t.folder && t.title == "备忘录").unwrap();
        s.restore_trash(&entry.file).unwrap();
        assert!(root.join("iCloud/备忘录/a.md").exists());
        assert!(!root.join("iCloud/备忘录 (2)").exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn library_folder_trash_and_restore_back_to_same_library() {
        let root = std::env::temp_dir().join(format!("an-lib-folder-{}", std::process::id()));
        let ext = std::env::temp_dir().join(format!("an-lib-folder-ext-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&ext);
        fs::create_dir_all(&ext).unwrap();
        let s = Store { root: root.clone() };
        let mut libs = s.load_libraries();
        libs.push(Library { id: "lib-t".into(), name: "TT".into(), dir: "TT".into(), path: Some(ext.to_string_lossy().to_string()), builtin: false, hidden: false, space_id: String::new() });
        s.save_libraries(&libs);
        s.ensure_lib_conf_assets("TT");
        assert!(ext.join(".conf/editor").is_dir());
        assert!(!ext.join("备忘录").exists(), "empty library has no default folder");
        let dir = s.create_folder_in("TT", "工作").unwrap();
        assert_eq!(dir, "TT/工作");
        assert!(ext.join("工作").is_dir());
        fs::write(ext.join("工作/a.md"), "x").unwrap();
        assert!(s.folders().contains(&"TT/工作".to_string()));
        s.trash_folder(&dir).unwrap();
        assert!(!ext.join("工作").exists());
        let entry = s.trash_entries().into_iter().find(|t| t.folder && t.title == "工作").unwrap();
        match s.restore_trash(&entry.file).unwrap() {
            Restored::Folder(rel) => assert_eq!(rel, "TT/工作"),
            _ => panic!("folder expected"),
        }
        assert!(ext.join("工作/a.md").exists(), "restored into the TT library");
        assert!(!root.join("iCloud/工作").exists(), "not into iCloud");
        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&ext);
    }
}
