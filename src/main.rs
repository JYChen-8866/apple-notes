//! Apple Note Pro — a pixel-level GPUI recreation of apple-notes-prototype.html on
//! gpui-base / gpui-kit, with leaf-editor as the note editor.
//!
//! ```sh
//! cargo run
//! # or drive it for screenshots and clicks:
//! printf 'screenshot /tmp/notes.png\n' | GPUI_KIT_DRIVER=stdin cargo run --features driver
//! ```

// Windows release builds are GUI apps: no console window behind the app.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
mod ai;
mod data;
mod icons;
mod quick_note;
mod runner;
mod share;
mod store;
mod sync;
mod theme;
mod ui;

use std::borrow::Cow;

use app::NotesApp;
use gpui_kit::*;

struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if let Some(bytes) = leaf_editor::assets::Assets.load(path)? {
            return Ok(Some(bytes));
        }
        gpui_kit::assets::Assets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut all = gpui_kit::assets::Assets.list(path)?;
        all.extend(leaf_editor::assets::Assets.list(path)?);
        Ok(all)
    }
}

fn main() {
    // Desktop: gpui-kit builds the platform (macOS AppKit / others). iOS: official GPUI takes
    // the UIKit-backed gpui_platform_ios platform from the host, as `gpui-kit` documents for
    // mobile.
    #[cfg(target_os = "ios")]
    let app = Application::with_platform(gpui_platform_ios::current_platform(false));
    #[cfg(not(target_os = "ios"))]
    let app = gpui_kit::application();
    app.with_assets(Assets).run(|cx| {
        // The library is a real folder (Quiet.md style); leaf-editor's own state lives in its
        // hidden `.apple-notes/editor/` subfolder.
        let library = store::Store::open();
        let editor_root = library.editor_root();
        let _ = std::fs::create_dir_all(&editor_root);
        // iOS: gpui-component's start-up probes its platform monospace default (DejaVu Sans Mono
        // off Linux) with gpui's resolve_font, which panics on iOS where none of gpui's desktop
        // fallback families resolve. Name `.SystemUIFont` up front so the probe sees a theme that
        // already chose its font and skips it.
        #[cfg(target_os = "ios")]
        {
            let mut theme = gpui_kit::component::Theme::default();
            theme.mono_font_family = ".SystemUIFont".into();
            cx.set_global(theme);
        }
        // leaf-editor's init also initializes GPUI Kit and its design system.
        leaf_editor::init(leaf_editor::library_root(&editor_root), cx);
        // 文档内查找 / 查找和替换: the shortcut registry below records them for 设置 › 快捷键 too.
        cx.bind_keys([
            KeyBinding::new("cmd-f", leaf_editor::shell::FindInDoc, None),
            KeyBinding::new("cmd-shift-h", leaf_editor::shell::ReplaceInDoc, None),
            KeyBinding::new("cmd-shift-a", app::ToggleAi, None),
        ]);
        // The shortcut registry behind 设置 › 快捷键 (records the bound keys; nothing to record).
        leaf_editor::shortcuts::init(cx);
        leaf_editor::set_language("zh-CN");
        // What a change of preferences does to the document (设置 › 外观): the same hooks Quiet.md
        // installs — text size, line height, paragraph gap, indent, and the font families.
        leaf_editor::prefs::on_apply(|p, _| {
            leaf_editor::themes::set_doc_size(&p.doc_size);
            leaf_editor::themes::set_spacing(&p.line_height, &p.para_gap, p.first_line_indent);
            leaf_editor::themes::set_doc_font(&p.doc_family);
            leaf_editor::themes::set_code_font(&p.code_family);
            leaf_editor::themes::set_fallback_font(&p.fallback_family);
            leaf_editor::theme::set_ui_family(&p.ui_family);
        });
        // The app's own preferences live in the library (`.apple-notes/preferences.json`), applied
        // before the first window opens (NotesApp::new).
        // leaf's stock feishu theme with only the code-block border / ring tokens overridden in
        // amber; typography, sizes and block margins stay exactly as leaf-editor ships them.
        leaf_editor::set_theme_css("apple-notes", app::THEME_CSS);
        // 速记: ⌥Space global hotkey (macOS) + ⌘⇧N inside the app → a small leaf-editor window.
        quick_note::install(cx);

        let bounds = Bounds::centered(None, size(px(1161.), px(662.)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(650.), px(480.))),
            titlebar: Some(TitlebarOptions {
                title: Some("备忘录".into()),
                appears_transparent: true,
                traffic_light_position: Some(point(px(19.), px(19.))),
            }),
            ..Default::default()
        };
        gpui_kit::open_window(options, cx, |window, cx| cx.new(|cx| NotesApp::new(window, cx)))
            .detach_and_log_err(cx);
    });
}
