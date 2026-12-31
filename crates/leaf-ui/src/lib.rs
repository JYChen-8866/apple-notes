//! The shared UI foundation for leaf components: design system, themes, localization,
//! preferences, input, rich text layout, fonts, pictures and editor chrome helpers.
//!
//! It depends on `leaf-core` for the document model and is shared by `leaf-board` and
//! `leaf-editor` (the editor-specific rendering stays in `leaf-editor`).

#![recursion_limit = "512"]
#![allow(clippy::type_complexity, clippy::too_many_arguments, clippy::needless_range_loop, clippy::large_enum_variant, clippy::field_reassign_with_default, clippy::wrong_self_convention, clippy::unusual_byte_groupings)]

pub use leaf_core::*;

pub const APP_ID: &str = "com.s1dashu.quietmd";

// Upstream is a bin crate whose `main.rs` imports the core modules at the crate
// root, so submodules reach them as `crate::model`, `crate::store`, … . As a lib
// the same paths come from re-exporting `fdl_core` here (local modules shadow
// the glob where names collide, e.g. `editor`, `board`, `table`, `highlight`).

pub mod assets;
pub mod clipboard;
pub mod design;
pub mod editor_theme;
pub mod editor_ui;
pub mod compat;

pub use leaf_core::model::{BlockKind, ColorName};
pub mod feishu_theme;
pub mod highlight;
pub mod http;
pub mod input;
pub mod l10n;
pub mod local_files;
pub mod prefs;
pub mod reminders;
pub mod rich_text;
pub mod shell;
pub mod shortcuts;
pub mod theme;
pub mod themes;
pub mod ui;

pub mod agent_context;
pub mod bidi;
pub mod curl;
pub mod emoji_style;
pub mod external_link;
pub mod font_classes;
pub mod font_downloads;
pub mod fonts;
pub mod mermaid;
pub mod pictures;
pub mod platform;
pub mod reduce_motion;
pub mod spelling;
pub mod typewriter;
pub mod urls;
#[cfg(target_os = "ios")]
pub mod url_session;

// Library store of the host (stubbed or kept from upstream as it is).
pub mod entries;
pub mod page_order;
pub mod shared_store;
pub mod disk_watch;

// Small host seams that the editor calls into: stubs with the upstream signatures.
pub mod crash;
pub mod hotpatch;
pub mod logging;
pub mod printing;
pub mod profile;

/// Upstream's devtools is a script driver (the `devtools` feature). The editor
/// only calls the probe hooks, so without the feature they are empty.
#[allow(dead_code)]
pub mod devtools {
    pub static RENDER_NS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    pub fn scripted() -> bool { false }
    pub fn mark(_: &str) {}
    pub fn set_driver(_: fn(&mut gpui::Window, &mut gpui::App)) {}
    pub fn start(_: &mut gpui::Window, _: &mut gpui::App) {}
    pub fn parked(options: gpui::WindowOptions, _: &gpui::App) -> gpui::WindowOptions { options }
    pub fn take_pick() -> Option<Vec<std::path::PathBuf>> { None }
    pub fn file_drag() -> bool { false }
    pub fn rows_begin(_: &gpui::Window) {}
    pub fn row_probe(_: impl Into<gpui::SharedString>) -> Option<gpui::AnyElement> { None }
    pub fn anchor_probe(_: impl Into<gpui::SharedString>) -> Option<gpui::AnyElement> { None }
    pub fn frame_begin() {}
    pub fn span(_: &'static str) -> Option<()> { None }
    pub fn parks() -> bool { false }
    pub fn hide_cursor(_cx: &mut gpui::App) {}
    pub fn before_windows() {}
}
