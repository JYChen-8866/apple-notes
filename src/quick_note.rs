//! 速记 (quick note): a small leaf-editor window, like Quiet.md's 快速笔记 — global hotkey
//! ⌥Space on macOS (Carbon RegisterEventHotKey) or ⌘⇧N inside the app. The document is written
//! into 快速备忘录 on the first edit; the title is the capture time (`2026/12/31 14:39`), plus
//! ` - <标题>` when the user names it.
use gpui_kit::*;

use crate::data::{self, Note};
use crate::store::Store;

actions!(quick_note, [QuickNew]);

struct QuickNoteWindow {
    store: Store,
    note: Note,
    initial_title: String,
    editor: Entity<leaf_editor::EditorState>,
    _sub: Subscription,
    focus: FocusHandle,
}

impl QuickNoteWindow {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let store = Store::open();
        let now = chrono::Local::now();
        let date = format!("{}/{}/{}", now.format("%Y"), now.format("%-m"), now.format("%-d"));
        let time = now.format("%H:%M").to_string();
        let stamp = format!("{date} {time}");
        let yaml = data::compose_yaml(&date, &time, &[]);
        let note = Note {
            id: String::new(),
            dir: "快速备忘录".to_string(),
            title: stamp.clone(),
            tags: Vec::new(),
            date,
            time,
            body: String::new(),
            yaml,
            dirty: true,
            mtime: now.timestamp().max(0) as u64,
        };
        let modified = note.mtime;
        let editor = cx.new(|cx| {
            let mut ed = leaf_editor::EditorState::from_markdown("", &stamp, modified, leaf_editor::PageWidth::Full, window, cx);
            ed.markdown = true;
            ed.core.markdown = true;
            ed
        });
        let sub = cx.subscribe_in(&editor, window, |this: &mut Self, _ed, ev: &leaf_editor::EditorEvent, _w, cx| {
            if matches!(ev, leaf_editor::EditorEvent::Changed) {
                this.persist(cx);
            }
        });
        let f = editor.read(cx).focus().clone();
        window.focus(&f, cx);
        Self { store, note, initial_title: stamp, editor, _sub: sub, focus: cx.focus_handle() }
    }

    /// Write the document into 快速备忘录 on every edit; the first edit creates the file.
    fn persist(&mut self, cx: &mut Context<Self>) {
        let (md, raw_title) = {
            let ed = self.editor.read(cx);
            (ed.markdown(), ed.document().title.text.trim().to_string())
        };
        let body = md.trim_end().to_string();
        let unchanged_title = raw_title.is_empty() || raw_title == self.initial_title;
        if body.is_empty() && unchanged_title && self.note.id.is_empty() {
            return;
        }
        let title = if unchanged_title {
            self.initial_title.clone()
        } else if raw_title.starts_with(&self.initial_title) {
            raw_title.clone()
        } else {
            format!("{} - {}", self.initial_title, raw_title.chars().take(40).collect::<String>())
        };
        self.note.body = body;
        self.note.title = title;
        self.note.dirty = true;
        if let Ok(new_id) = self.store.save(&self.note) {
            self.note.id = new_id;
            self.note.dirty = false;
        }
        cx.notify();
    }
}

impl Render for QuickNoteWindow {
    fn render(&mut self, window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let mut root = div()
            .size_full()
            .bg(rgb(0xffffff))
            .text_color(rgb(0x1D1D1D))
            .flex()
            .flex_col()
            .pt(px(44.))
            .child(
                div().flex_1().min_h(px(0.)).w_full().overflow_hidden().child(
                    leaf_editor::Editor::new(&self.editor)
                        .title(true)
                        .outline(false)
                        .doc_face(false)
                        .handles(true)
                        .refs(false)
                        .scrollbars(true)
                        .toolbar(true)
                        .slash_menu(true)
                        .context_menu(true)
                        .lightbox(true),
                ),
            );
        if let Some(controls) = leaf_editor::ui::window_controls(window) {
            root = root.child(controls);
        }
        root
    }
}

/// Open the 速记 window (640 × 780, centered).
pub fn open(cx: &mut App) {
    let bounds = Bounds::centered(None, size(px(640.), px(780.)), cx);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        window_min_size: Some(size(px(420.), px(360.))),
        titlebar: Some(TitlebarOptions {
            title: Some("备忘录 · 速记".into()),
            appears_transparent: true,
            traffic_light_position: Some(point(px(14.), px(14.))),
        }),
        ..Default::default()
    };
    cx.activate(true);
    gpui_kit::open_window(options, cx, |window, cx| cx.new(|cx| QuickNoteWindow::new(window, cx)));
}

/* ── macOS global hotkey ⌥Space (Carbon), as Quiet.md does ── */

#[cfg(target_os = "macos")]
mod hotkey {
    use gpui_kit::*;
    use std::{cell::RefCell, ffi::c_void, ptr};
    type Ref = *mut c_void;
    #[repr(C)]
    struct EventType {
        class: u32,
        kind: u32,
    }
    #[repr(C)]
    struct HotkeyId {
        signature: u32,
        id: u32,
    }
    #[link(name = "Carbon", kind = "framework")]
    unsafe extern "C" {
        fn GetApplicationEventTarget() -> Ref;
        fn InstallEventHandler(target: Ref, handler: unsafe extern "C" fn(Ref, Ref, Ref) -> i32, count: u32, types: *const EventType, data: Ref, out: *mut Ref) -> i32;
        fn RegisterEventHotKey(key: u32, modifiers: u32, id: HotkeyId, target: Ref, options: u32, out: *mut Ref) -> i32;
        fn GetEventParameter(event: Ref, name: u32, kind: u32, actual: *mut u32, size: usize, actual_size: *mut usize, data: Ref) -> i32;
        fn GetEventKind(event: Ref) -> u32;
    }
    thread_local! {
        static APP: RefCell<Option<AsyncApp>> = const { RefCell::new(None) };
    }
    unsafe extern "C" fn pressed(_: Ref, event: Ref, _: Ref) -> i32 {
        let mut id = HotkeyId { signature: 0, id: 0 };
        unsafe {
            if GetEventParameter(event, u32::from_be_bytes(*b"----"), u32::from_be_bytes(*b"hkid"), ptr::null_mut(), std::mem::size_of::<HotkeyId>(), ptr::null_mut(), &mut id as *mut _ as Ref) != 0 || id.signature != u32::from_be_bytes(*b"AnQt") || id.id != 1 {
                return -9874;
            }
            // key down is 5, key up 6: act on key down only.
            if GetEventKind(event) != 5 {
                return 0;
            }
        }
        APP.with(|app| {
            if let Some(cx) = app.borrow().clone() {
                cx.foreground_executor().clone().spawn(async move { cx.update(|cx| super::open(cx)); }).detach();
            }
        });
        0
    }
    pub fn install(cx: &mut App) -> bool {
        unsafe {
            let target = GetApplicationEventTarget();
            if APP.with(|a| a.borrow().is_none()) {
                let events = [EventType { class: u32::from_be_bytes(*b"keyb"), kind: 5 }, EventType { class: u32::from_be_bytes(*b"keyb"), kind: 6 }];
                let mut handler = ptr::null_mut();
                if InstallEventHandler(target, pressed, 2, events.as_ptr(), ptr::null_mut(), &mut handler) != 0 {
                    return false;
                }
                APP.with(|app| *app.borrow_mut() = Some(cx.to_async()));
            }
            let mut key = ptr::null_mut();
            // keycode 49 = Space; optionKey = 1 << 11.
            if RegisterEventHotKey(49, 1 << 11, HotkeyId { signature: u32::from_be_bytes(*b"AnQt"), id: 1 }, target, 0, &mut key) != 0 {
                return false;
            }
            true
        }
    }
}

pub fn install(cx: &mut App) {
    cx.on_action(|_: &QuickNew, cx| open(cx));
    cx.bind_keys([KeyBinding::new("cmd-shift-n", QuickNew, None)]);
    #[cfg(target_os = "macos")]
    {
        if !hotkey::install(cx) {
            eprintln!("全局快捷键 ⌥Space 注册失败（可能被系统占用）");
        }
    }
}
