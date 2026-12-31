//! An embeddable whiteboard component for gpui-kit apps, extracted from leaf-editor.
//!
//! The board shares the document core (`leaf-core`) and UI foundation (`leaf-ui`) with
//! leaf-editor: themes, design primitives, localization, fonts and the document model.
//! The interactive board itself — `BoardView`, tools, chrome, rendering — lives here.

use gpui::*;

pub use leaf_ui::*;

pub mod board;
pub use board::{BoardEvent, BoardView, Kept, bind_keys, bind_late_keys};

/// The whiteboard state entity (the former `BoardView`), matching the `SheetState` / `EditorState`
/// naming of the other leaf components.
pub type BoardState = BoardView;

/// The whiteboard document data (Excalidraw-compatible scene).
pub type BoardData = board_model::Board;

/// The gpui-kit style whiteboard element: `Board::new(&state)`.
#[derive(IntoElement)]
pub struct Board {
    state: Entity<BoardState>,
}

impl Board {
    pub fn new(state: &Entity<BoardState>) -> Self {
        Self { state: state.clone() }
    }
}

impl RenderOnce for Board {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        self.state
    }
}


pub fn init(cx: &mut gpui::App) {
    crate::design::kit::init(cx);
    crate::font_downloads::init(cx);
    crate::board::fonts::load(cx);
    crate::pictures::init_pictures(cx);
}
