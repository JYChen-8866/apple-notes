# leaf-editor

An embeddable block Markdown editor for Leaf / gpui-kit apps: the editing and rendering layer
of [Quiet.md](https://github.com/s1dashu/quiet-md) 0.2.17, packaged as a gpui-kit style
component pair — an `EditorState` entity and an `Editor` element with builder options.

- **Block WYSIWYG**: headings, lists, to-dos, quotes, callouts, columns, code blocks, rules,
  tables, images, files, covers, embeds, sub-page lists, countdowns
- **Boards and databases**: Excalidraw-style whiteboards and data tables (数据表)
- **Inline spreadsheets**: a 电子表格 block shows a static `leaf-sheet` thumbnail; click it
  (or 编辑) to edit the sheet over the editor pane, with one undo step per session (slash menu
  → 电子表格); stored as a `<sheet type="leaf">` block (DocxXML) or a ```` ```leaf-sheet ````
  fenced JSON block (Markdown)
- **Rich content**: KaTeX equations, date reminders, buttons, document links, comments
- **Editing**: slash menu, find and replace, drag and drop, Vim mode, block/context menus,
  IME input, undo/redo
- **Themes**: Feishu (default), Craft, Notion, Obsidian; light and dark

```rust
use gpui::*;
use leaf_editor::{Editor, EditorEvent, EditorState, PageWidth};

struct Note {
    editor: Entity<EditorState>,
    _sub: Subscription,
}

impl Note {
    fn new(markdown: &str, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let editor = cx.new(|cx| {
            EditorState::from_markdown(markdown, "Note", 0, PageWidth::Standard, window, cx)
        });
        let focus = editor.read(cx).focus().clone();
        window.focus(&focus, cx);
        let _sub = cx.subscribe(&editor, |_this, editor, ev: &EditorEvent, cx| match ev {
            EditorEvent::Changed => { let _md = editor.read(cx).markdown(); }
            _ => {}
        });
        Self { editor, _sub }
    }
}

impl Render for Note {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(
            Editor::new(&self.editor)
                .title(true)
                .outline(true)
                .toolbar(true)
                .handles(true)
                .slash_menu(true)
                .context_menu(true)
                .scrollbars(true)
                .refs(true)
                .lightbox(true),
        )
    }
}
```

Register the plugin's setup once at launch (before creating any editor):

```rust
leaf_editor::init(leaf_editor::library_root(data_dir), cx);
// optional: follow the host language / appearance
leaf_editor::set_language("zh-CN");
leaf_editor::set_dark(dark);
```

The host must register the editor's asset source (`leaf_editor::assets::Assets`) for icons,
fonts and themes.

A runnable host is in `examples/host.rs`:

```sh
cargo run -p leaf-editor --example host
```

## `EditorState`

| Item | What it does |
| --- | --- |
| `EditorState::new(window, cx)` | An empty document. |
| `EditorState::with_document(doc, modified, page_width, window, cx)` | An editor taking over a parsed `Document`. |
| `EditorState::from_markdown(md, title, modified, page_width, window, cx)` | Parse Markdown (countdowns and date reminders included) into an editor. |
| `EditorState::from_document(doc, modified, page_width, window, cx)` | Same from a `Document`; follows the window's light/dark appearance. |
| `EditorState::open(doc_id, page_width, window, cx)` | Open a document from the initialized library. |
| `document(&self) -> &Document` | The document as it stands. |
| `markdown(&self) -> String` | The document as Markdown (symmetric with `from_markdown`). |
| `focus(&self) -> &FocusHandle` | Focus the editor so it takes the keyboard. |
| `set_read_only(&mut self, on, cx)` | Reading mode / editable. |
| `alerts(&self) -> Vec<NoteAlert>` | Reminders in the document that asked to notify. |

`EditorState` implements `EventEmitter<EditorEvent>`, `EntityInputHandler` (IME) and
`Focusable`. Subscribe to its events directly: `Changed`, `Save`, `Duplicate`, `OpenDoc`,
`OpenDocAt`, `OpenPath`, `Search`, `Mode`, `Info`, …

## `Editor` element (builder options, all on by default)

- `.title(bool)` — the page header: title, icon, cover, info row.
- `.outline(bool)` — the document outline (目录).
- `.toolbar(bool)` — the floating selection toolbars (formatting, table, image, file).
- `.handles(bool)` — block handles, fold arrows and the empty-line "+" handle.
- `.slash_menu(bool)` — the "/" slash menu and "+" insert panel.
- `.context_menu(bool)` — the right-click context menu.
- `.scrollbars(bool)` — the page's overlay scrollbar.
- `.refs(bool)` — the backlinks/reference list at the end of the page.
- `.lightbox(bool)` — the image / Mermaid zoom-and-pan viewer.

## Layout

- `src/editor/` — editor state, rendering, interactions, blocks; `Editor` element in `element.rs`
- `src/fdl_core/` — inline document engine (from upstream `crates/core`)
- `src/design/` — Quiet's design system on `gpui-base`
- `src/board/`, `src/table/`, `src/rich_text/` — whiteboards, databases, rich text
- `src/embed.rs` — host setup (`init`, `bind_keys`, language, appearance) and `EditorState`
  constructors / Markdown persistence
- `assets/` — icons, themes, fonts, covers
- `vendor/gpui/` — upstream's patched GPUI 0.3.0 (wired by the leaf workspace `[patch.crates-io]`)

See [PORTING.md](PORTING.md) for how the editor was extracted from Quiet.md and the
differences from upstream.

## License

MIT. Upstream Quiet.md is copyright s1dashu.
