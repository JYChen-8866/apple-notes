//! A Markdown file opened on its own (打开文件…, the Finder's Open With, the Dock):
//! edited where it is, never listed in the sidebar, which holds top-level folders only
//! (folders opened the same way are `local_folders.rs`). From outside with Quiet running it gets
//! a window of its own (`Landing`), from inside Quiet a tab.
//! The library keeps an id for it, for 最近浏览 and so it opens as the same page.

use crate::l10n::tr;
use gpui::*;
use std::path::PathBuf;

/// What 打开文件… offers: Markdown, edited in place.
pub const MARKDOWN_EXTS: [&str; 4] = ["md", "markdown", "mdown", "mdx"];

pub fn is_markdown_path(p: &std::path::Path) -> bool {
    p.extension().and_then(|e| e.to_str()).is_some_and(|e| MARKDOWN_EXTS.contains(&e.to_ascii_lowercase().as_str()))
}

/// A file Quiet edits where it is, by the one list of what it opens
/// (`doc_kind::LIBRARY_FILES`): Markdown. `Store::open_local` keeps a 本机文件 as
/// Markdown only: a DocxXML page's file is named by its title and its links and
/// pictures are read from the library, a 数据库 is found by its place there, and a
/// 画板 keeps its pictures there, so those are not opened in place.
pub fn opens_here(p: &std::path::Path) -> bool {
    p.file_name().and_then(|n| n.to_str()).and_then(crate::fdl_core::doc_kind::kind_of_name).is_some_and(|(kind, markdown)| kind.is_doc() && markdown)
}

/// Markdown files to open: the system open panel, or a scripted answer.
pub fn pick(cx: &mut App) -> impl std::future::Future<Output = Option<Vec<PathBuf>>> + use<> {
    let picked = crate::devtools::take_pick();
    let _ = MARKDOWN_EXTS;
    let prompt = picked.is_none().then(|| cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: true, prompt: Some(tr("打开", "Open").into()) }));
    async move {
        match prompt {
            Some(p) => p.await.ok().and_then(Result::ok).flatten(),
            None => picked,
        }
    }
}

/// A `quietmd://` link (`crate::fdl_core::app_url`), as the system hands it over.
pub fn is_link(s: &str) -> bool { s.get(..crate::fdl_core::app_url::SCHEME.len() + 3).is_some_and(|p| p.eq_ignore_ascii_case(&format!("{}://", crate::fdl_core::app_url::SCHEME))) }

/// Opening it would run something (an app, a script, an installer): a link
/// in a note someone sent must not do so unasked (`external_link`), and an
/// attachment only shows in the Finder.
pub fn runs_program(p: &std::path::Path) -> bool {
    const RUN: &[&str] = &["app", "command", "tool", "terminal", "sh", "bash", "zsh", "csh", "fish", "py", "pyw", "pl", "rb", "php", "js", "jse",
        "scpt", "applescript", "workflow", "action", "pkg", "mpkg", "dmg", "jar", "exe", "com", "bat", "cmd", "msi", "msix", "ps1", "vbs", "vbe",
        "wsf", "wsh", "scr", "pif", "hta", "cpl", "reg", "lnk", "desktop", "appimage", "run", "url", "webloc", "inetloc", "fileloc",
        "prefpane", "mobileconfig", "msp", "psm1", "appref-ms", "jnlp"];
    // No extension: it may be a program.
    if p.extension().and_then(|e| e.to_str()).is_none_or(|e| RUN.contains(&e.to_ascii_lowercase().as_str())) { return true }
    // Linux runs a file marked executable whatever its name.
    #[cfg(target_os = "linux")]
    { use std::os::unix::fs::PermissionsExt; if std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0) { return true } }
    false
}

/// Files the system asked us to open (Finder's Open With, a double-click,
/// the command line), and `quietmd://` links (`quiet open`), waiting for a main window.
#[derive(Clone, Default)]
pub struct Incoming(pub std::rc::Rc<std::cell::RefCell<(Vec<PathBuf>, Vec<String>)>>);

/// The app in front and `window` its key window, the keyboard in it. A script never takes either.
pub fn bring_forward(window: &mut Window, cx: &mut App) {
    if crate::devtools::scripted() { return }
    cx.activate(true);
    window.activate_window();
}

thread_local! {
    /// The latest files and links that came were only links asking to stay behind.
    pub static BEHIND: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// The next main window opens without the keyboard (`open_behind`).
    static OPEN_BEHIND: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether what the system handed over last asked to stay behind: a launch for it does not
/// activate the app (`main`), as macOS's `open -g` does not.
#[cfg(not(target_family = "wasm"))]
pub fn came_behind() -> bool { BEHIND.get() }

/// The next main window opens without taking the keyboard (a launch, or a window reopened, for a
/// link that asks to stay behind).
pub fn open_behind() { OPEN_BEHIND.set(true) }

/// Whether the main window being opened is to stay behind; asked once per window.
pub fn opening_behind() -> bool { OPEN_BEHIND.replace(false) }

/// Where a file opened goes when no tab shows it yet.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Landing {
    /// A new tab of the window (打开文件…, an attachment opened from a document).
    Tab,
    /// A window of its own: opened from outside with Quiet running (the Finder, the Dock, another
    /// program, a second copy started with it), as a browser opens a link from outside.
    Window,
    /// In place of the window's page: the window just started for it.
    Here,
}

thread_local! { pub static DELIVERING: std::cell::RefCell<Option<Incoming>> = const { std::cell::RefCell::new(None) }; }

/// `file://` and `quietmd://` links handed over as the system hands them (`on_open_urls`): a
/// script's `openfile`.
#[cfg(feature = "devtools")]
pub fn hand_over(urls: Vec<String>) { DELIVERING.with(|d| if let Some(i) = &*d.borrow() { i.push_urls(urls) }) }

/// Wakes `Incoming::deliver` when files or links arrive (from any thread).
static ARRIVED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static WAITER: std::sync::Mutex<Option<std::task::Waker>> = std::sync::Mutex::new(None);
#[cfg(not(target_family = "wasm"))]
pub fn arrived() {
    ARRIVED.store(true, std::sync::atomic::Ordering::Release);
    if let Some(w) = WAITER.lock().ok().and_then(|mut w| w.take()) { w.wake(); }
}
pub fn next_arrival() -> impl std::future::Future<Output = ()> {
    use std::sync::atomic::Ordering;
    std::future::poll_fn(|cx| {
        if ARRIVED.swap(false, Ordering::AcqRel) { return std::task::Poll::Ready(()) }
        if let Ok(mut w) = WAITER.lock() { *w = Some(cx.waker().clone()); }
        // one that arrived while the waker was being stored
        if ARRIVED.swap(false, Ordering::AcqRel) { std::task::Poll::Ready(()) } else { std::task::Poll::Pending }
    })
}

/// Whether this system can show a file where it lives: not the browser (files in memory), not
/// Android (the app's files are its own; no file manager sees them).
pub fn can_reveal() -> bool { !cfg!(any(target_family = "wasm", target_os = "android")) }

/// "在访达中显示", in the system's words.
pub fn show_in_files() -> &'static str {
    if cfg!(target_os = "ios") { tr("在“文件”中打开", "Open in Files") } else if cfg!(target_os = "macos") { tr("在访达中显示", "Show in Finder") } else if cfg!(target_os = "windows") { tr("在文件资源管理器中显示", "Show in File Explorer") } else { tr("在文件管理器中显示", "Show in File Manager") }
}

#[cfg(test)]
mod tests {
    #[test]
    fn programs_only_show() {
        for p in ["a/报告.pdf", "幻灯片.PPTX", "页.html", "表.xlsx"] { assert!(!super::runs_program(std::path::Path::new(p)), "{p}"); }
        for p in ["安装.pkg", "x.command", "run.SH", "a.app", "setup.exe", "无扩展名"] { assert!(super::runs_program(std::path::Path::new(p)), "{p}"); }
    }

    /// What `open_link` says, by its Chinese key.
    #[test]
    fn every_language_says_why_a_link_did_not_open() {
        const TEXTS: [&str; 5] = ["无法打开链接：{}", "找不到这篇文档：它可能已被移走或删除，或者所在的文件夹不在侧栏里", "已打开文档，但找不到那个块：文档可能已经改过", "找不到这个文件夹：它不在侧栏里", "找不到这个文件夹：它可能已被移走或删除"];
        for l in crate::l10n::Lang::ALL.into_iter().filter(|l| !matches!(l, crate::l10n::Lang::Zh | crate::l10n::Lang::En)) {
            for k in TEXTS { assert!(crate::l10n::get(l, k).is_some(), "{l:?}: {k}"); }
        }
    }

    /// Only Markdown is edited where it is; the list is `doc_kind::LIBRARY_FILES`.
    #[test]
    fn markdown_opens_here() {
        for p in ["a/会议记录.md", ".assets/files/x/notes.MD", "b.markdown", "c.mdown"] { assert!(super::opens_here(std::path::Path::new(p)), "{p}"); }
        for p in ["报告.pdf", "页.xml", "图.excalidraw", "表.sqlite", "幻灯片.pptx", "a.txt", ".md", "无扩展名"] { assert!(!super::opens_here(std::path::Path::new(p)), "{p}"); }
        for (ext, _, markdown) in crate::fdl_core::doc_kind::LIBRARY_FILES { assert_eq!(super::opens_here(std::path::Path::new(&format!("x.{ext}"))), markdown, "{ext}"); }
    }
}
