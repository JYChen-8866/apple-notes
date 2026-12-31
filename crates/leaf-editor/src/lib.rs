//! The embeddable block Markdown editor component for gpui-kit apps.
//!
//! The editing/rendering layer lives here; the shared document core is `leaf-core`,
//! the shared UI foundation is `leaf-ui`, and the whiteboard is `leaf-board`.

#![recursion_limit = "512"]
#![allow(clippy::type_complexity, clippy::too_many_arguments, clippy::needless_range_loop, clippy::large_enum_variant, clippy::field_reassign_with_default, clippy::wrong_self_convention, clippy::unusual_byte_groupings)]

#[allow(dead_code, unused_imports)]
pub use leaf_ui::*;
/// The extracted whiteboard crate, so editor code and hosts keep the old `board` path.
pub use leaf_board::board;

pub mod editor;
pub mod table;
pub mod embed;

pub use editor::{Editor, EditorEvent, EditorState, Features};
pub use editor::menus::SlashKind;
pub use editor::view::Mark;
pub use embed::{bind_keys, init, lang_from, library_root, set_dark, set_language, set_root, set_theme_css, NoteAlert, PageWidth, ReminderEdit, SelectionMode, SelectionSnapshot, SnapshotBlock};
pub use fdl_core::model::{BlockKind, ColorName};
