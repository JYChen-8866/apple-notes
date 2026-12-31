//! 电子表格 block: an inline `leaf-sheet` spreadsheet shown as a static thumbnail
//! (like the board block); clicking it opens the sheet in an editing view over
//! the editor pane, and closing writes the edits back to the block.
//!
//! The page preview keeps no `SheetState` entity: one cached `SheetPreviewData`
//! per block paints the thumbnail, so a document with many sheets stays light.
//! Only the sheet being edited has a `SheetState` (and its input handler).

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use gpui::*;

use super::render::{Env, R};
use super::view::EditorState;
use crate::design::{Button, ButtonSize};
use crate::editor_theme::Theme;
use crate::model::{Block, BlockKind, BlockId, SheetBlock, SheetCell};
use crate::ui::TipExt;
use leaf_sheet::{Cell, Pos, SheetData, SheetEvent, SheetPreview, SheetPreviewData, SheetState};

/// Height of the thumbnail in the page.
pub const SHEET_PREVIEW_H: f32 = 260.;

struct OpenSheet {
    id: BlockId,
    state: Entity<SheetState>,
    /// The snapshot the block and the sheet state last agreed on.
    synced: SheetBlock,
    _sub: Subscription,
}

/// The open sheet (if one is being edited) and the cached static previews.
#[derive(Default)]
pub struct SheetUi {
    open: Option<OpenSheet>,
    /// The open sheet has written a change back; later ones join its undo step.
    saved_once: bool,
    /// Thumbnails by block: its snapshot and the painted data; rebuilt when the block changes.
    thumbs: RefCell<HashMap<BlockId, (SheetBlock, Rc<SheetPreviewData>)>>,
}

/// Convert a `leaf-sheet` sheet into the document snapshot.
pub fn snapshot(sheet: &SheetData) -> SheetBlock {
    let cells = sheet
        .cells()
        .iter()
        .map(|(p, c)| SheetCell {
            col: p.col,
            row: p.row,
            input: c.input.to_string(),
            style: (c.style != leaf_sheet::Style::default())
                .then(|| serde_json::to_value(&c.style).ok())
                .flatten(),
            image: c.image.as_ref().map(|s| s.to_string()),
        })
        .collect();
    let widths = sheet.widths().iter().map(|(c, w)| (*c, *w)).collect();
    SheetBlock { cols: sheet.cols(), rows: sheet.rows(), header: sheet.header, widths, cells }
}

/// Convert a document snapshot into a `leaf-sheet` sheet.
pub fn sheet_data(block: &SheetBlock) -> SheetData {
    let mut sheet = SheetData::default();
    sheet.header = block.header;
    for (col, width) in &block.widths {
        sheet.set_width(*col, *width);
    }
    for cell in &block.cells {
        let style = cell
            .style
            .as_ref()
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default();
        sheet.put(
            Pos::new(cell.col, cell.row),
            Cell { input: cell.input.as_str().into(), style, image: cell.image.as_deref().map(Into::into) },
        );
    }
    sheet
}

impl EditorState {
    /// Follow document changes while a sheet is open (undo, reload): push the
    /// block's new snapshot into the sheet state, or close when it is gone.
    pub(crate) fn sync_sheet_open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = self.sheets.open.as_ref() else { return };
        let id = open.id;
        let Some(BlockKind::Sheet(sh)) = self.core.block(id).map(|b| b.kind.clone()) else {
            self.close_sheet(window, cx);
            return;
        };
        if sh != open.synced {
            let current = snapshot(open.state.read(cx).sheet());
            if current != sh {
                let data = sheet_data(&sh);
                let state = open.state.clone();
                state.update(cx, |s, cx| s.set_sheet(data, window, cx));
            }
            if let Some(o) = self.sheets.open.as_mut() {
                o.synced = sh;
            }
        }
    }

    /// Open the 电子表格 block `id` in the editing view.
    pub(super) fn open_sheet(&mut self, id: BlockId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(BlockKind::Sheet(sh)) = self.core.block(id).map(|b| b.kind.clone()) else { return };
        let data = sheet_data(&sh);
        let state = cx.new(|cx| SheetState::with_sheet(data, window, cx));
        let sub = cx.subscribe_in(&state, window, move |this: &mut EditorState, state, ev: &SheetEvent, window, cx| match ev {
            SheetEvent::Changed => {
                let next = snapshot(state.read(cx).sheet());
                if this.core.set_sheet(id, next.clone(), this.sheets.saved_once) {
                    this.sheets.saved_once = true;
                    if let Some(o) = this.sheets.open.as_mut().filter(|o| o.id == id) {
                        o.synced = next;
                    }
                    this.changed_preserving_viewport(window, cx);
                }
            }
            // Esc with nothing left to cancel: back to the document (like a board's Close).
            SheetEvent::Close => this.close_sheet(window, cx),
        });
        self.sheets.saved_once = false;
        self.menu = None;
        self.slash = None;
        let focus = state.read(cx).focus().clone();
        window.focus(&focus, cx);
        self.sheets.open = Some(OpenSheet { id, state, synced: sh, _sub: sub });
        cx.notify();
    }

    /// Leave the sheet editing view, writing any pending edit back. Called by Esc
    /// (the sheet emits `SheetEvent::Close` once nothing is left to cancel) or by the host.
    pub fn close_sheet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = self.sheets.open.take() else { return };
        let next = snapshot(open.state.read(cx).sheet());
        if self.core.set_sheet(open.id, next, self.sheets.saved_once) {
            self.changed_preserving_viewport(window, cx);
        }
        self.sheets.saved_once = false;
        window.focus(&self.focus, cx);
        cx.notify();
    }

    /// Whether a 电子表格 is open in the editing view.
    pub fn sheet_open(&self) -> bool {
        self.sheets.open.is_some()
    }

    /// The open sheet's block.
    pub fn open_sheet_id(&self) -> Option<BlockId> {
        self.sheets.open.as_ref().map(|o| o.id)
    }

    /// The open sheet, filling the editor pane. The breadcrumb (document title › 电子表格)
    /// sits at the left of the sheet's own toolbar through leaf-sheet's `.header(..)` slot;
    /// clicking the document title returns to the page (like the board's breadcrumb), as does
    /// Esc with nothing left to cancel.
    pub(super) fn sheet_el(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(open) = self.sheets.open.as_ref() else { return div().into_any_element() };
        let state = open.state.clone();
        let title = crate::l10n::display_title(&self.core.doc.title.text).to_string();
        let crumb = div()
            .flex()
            .items_center()
            .min_w_0()
            .text_size(px(crate::ui::CRUMB_SIZE))
            .line_height(px(20.))
            .child(
                crate::ui::document_crumb("crumb-sheet-doc", title)
                    .on_click(cx.listener(|e, _, window, cx| e.close_sheet(window, cx))),
            )
            .child(div().mx(px(3.)).flex_none().child(crate::ui::icon("chevron-right", 12., crate::ui::crumb_ink())))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_color(crate::ui::crumb_page())
                    .child(crate::ui::ui_text(crate::l10n::label("电子表格")).optical()),
            );
        div()
            .size_full()
            .bg(Theme::bg_body())
            .child(
                leaf_sheet::Sheet::new(&state)
                    .header(crumb)
                    .toolbar(true)
                    .formula_bar(true)
                    .scrollbars(true)
                    .context_menu(true)
                    .images(false)
                    .lightbox(false),
            )
            .into_any_element()
    }
}

impl R<'_> {
    pub(super) fn sheet_block(&self, b: &Block, sh: &SheetBlock, _env: Env, cx: &mut Context<EditorState>) -> AnyElement {
        let _ = cx;
        let id = b.id;
        let data = {
            let mut cache = self.ed.sheets.thumbs.borrow_mut();
            let stale = cache.get(&id).is_none_or(|(s, _)| s != sh);
            if stale {
                cache.insert(id, (sh.clone(), Rc::new(SheetPreviewData::new(sheet_data(sh)))));
            }
            cache.get(&id).map(|(_, d)| d.clone()).unwrap()
        };
        let group = SharedString::from(format!("sheet-preview-{}", id.0));
        let edit_btn = Button::outline(("sheet-open", id.0))
            .sized(ButtonSize::Tool)
            .absolute()
            .top(px(10.))
            .right(px(10.))
            .invisible()
            .group_hover(group.clone(), |s| s.visible())
            .icon("table")
            .label(crate::l10n::label("编辑"))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |e, _, window, cx| e.open_sheet(id, window, cx)));
        div()
            .id(("sheet-block", id.0))
            .group(group)
            .relative()
            .w_full()
            .h(px(SHEET_PREVIEW_H))
            .rounded(px(8.))
            .border_1()
            .border_color(Theme::line_border())
            .bg(Theme::bg_body())
            .overflow_hidden()
            .cursor_pointer()
            .child(SheetPreview::new(&data))
            .child(edit_btn)
            .tip_above("点击编辑电子表格", None)
            .on_click(cx.listener(move |e, _, window, cx| e.open_sheet(id, window, cx)))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{sheet_data, snapshot};
    use crate::editor::element::TestHost;
    use crate::editor::view::EditorState;
    use crate::model::{Block, BlockKind, RichText, SheetBlock, SheetCell};
    use gpui::{AppContext, TestAppContext};
    use leaf_sheet::Pos;

    fn sample() -> SheetBlock {
        SheetBlock {
            cols: 26,
            rows: 200,
            header: true,
            widths: vec![(0, 140.0)],
            cells: vec![
                SheetCell { col: 0, row: 0, input: "Item".into(), style: None, image: None },
                SheetCell { col: 0, row: 1, input: "Apples".into(), style: None, image: None },
                SheetCell { col: 1, row: 0, input: "Qty".into(), style: None, image: None },
                SheetCell { col: 1, row: 1, input: "3".into(), style: None, image: None },
                SheetCell { col: 1, row: 2, input: "=B2+2".into(), style: None, image: None },
            ],
        }
    }

    #[test]
    fn snapshot_round_trips_through_leaf_sheet() {
        let block = sample();
        let data = sheet_data(&block);
        assert_eq!(data.header, true);
        assert_eq!(data.input(Pos::new(1, 2)), "=B2+2");
        assert_eq!(data.width(0), 140.0);
        assert_eq!(snapshot(&data), block);
    }

    #[test]
    fn sheet_block_previews_and_edits_write_back() {
        let mut cx = TestAppContext::single();
        let block = Block::new(BlockKind::Sheet(sample()), RichText::default());
        let id = block.id;
        let doc = crate::model::Document { title: RichText::plain("sheet"), blocks: vec![block], ..Default::default() };
        let (host, mut vcx) = crate::design::kit::test_window(&mut cx, |window, cx| {
            gpui_kit::init(cx);
            crate::embed::bind_keys(cx);
            let state = cx.new(|cx| EditorState::with_document(doc, 0, None, window, cx));
            cx.new(|_| TestHost { state })
        });
        vcx.simulate_resize(gpui::size(gpui::px(1000.), gpui::px(800.)));
        vcx.run_until_parked();
        vcx.update(|window, cx| { window.refresh(); let a = window.draw(cx); a.clear(cx); });
        let editor = vcx.update(|_, cx| host.read(cx).state.clone());
        // The page preview is a cached thumbnail, no SheetState is made yet.
        assert!(editor.read_with(&vcx, |e, _| e.sheets.thumbs.borrow().contains_key(&id)));
        assert!(!editor.read_with(&vcx, |e, _| e.sheet_open()));
        // Open the editing view (as clicking the thumbnail does).
        vcx.update(|window, cx| editor.update(cx, |e, cx| e.open_sheet(id, window, cx)));
        vcx.run_until_parked();
        vcx.update(|window, cx| { window.refresh(); let a = window.draw(cx); a.clear(cx); });
        let sheet = editor.read_with(&vcx, |e, _| e.sheets.open.as_ref().map(|o| o.state.clone())).expect("sheet open");
        // Edit in the sheet: bold cell A1. The sheet marks itself dirty and its next render emits Changed.
        vcx.update(|window, cx| { sheet.update(cx, |s, cx| { s.command("bold", window, cx); }); });
        vcx.run_until_parked();
        vcx.update(|window, cx| { window.refresh(); let a = window.draw(cx); a.clear(cx); });
        vcx.run_until_parked();
        let stored = editor.read_with(&vcx, |e, _| match &e.core.block(id).unwrap().kind { BlockKind::Sheet(sh) => sh.clone(), _ => panic!("not a sheet") });
        let bold = stored.cells.iter().find(|c| c.col == 0 && c.row == 0).and_then(|c| c.style.clone()).and_then(|v| v.get("bold").and_then(|b| b.as_bool())).unwrap_or(false);
        assert!(bold, "the sheet edit reaches the document block: {stored:?}");
        // Esc with nothing left to cancel closes the editing view and comes back to the page.
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        vcx.update(|window, cx| { window.refresh(); let a = window.draw(cx); a.clear(cx); });
        assert!(!editor.read_with(&vcx, |e, _| e.sheet_open()));
        // Markdown round-trip keeps the sheet.
        let md = editor.read_with(&vcx, |e, _| e.markdown());
        assert!(md.contains("```leaf-sheet"), "{md}");
        let restored = vcx.update(|window, cx| cx.new(|cx| EditorState::from_markdown(&md, "sheet", 0, crate::embed::PageWidth::Standard, window, cx)));
        let back = restored.read_with(&vcx, |e, _| e.document().blocks.iter().find_map(|b| match &b.kind { BlockKind::Sheet(sh) => Some(sh.clone()), _ => None }).unwrap());
        assert_eq!(back, stored);
    }
}
