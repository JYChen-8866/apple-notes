//! Host embedding API for leaf-editor.
//!
//! The editor is a gpui-kit style component pair: an [`EditorState`] entity (document,
//! selection, editing, undo, menus, media) and an [`EditorState`](crate::editor::EditorState) element
//! with builder options. The host:
//!
//! 1. Calls [`init`] (or [`bind_keys`]) once at launch: data directory, key bindings,
//!    themes, fonts.
//! 2. Builds an [`EditorState`] with [`EditorState::new`](crate::editor::EditorState::new),
//!    `with_document`, [`EditorState::from_markdown`], [`EditorState::from_document`] or
//!    [`EditorState::open`], subscribes to its `EditorEvent`s, and renders
//!    `EditorState::new(&state)` with the parts it wants (`.title(bool)`, `.outline(bool)`, …).

use gpui::*;
use std::path::{Path, PathBuf};

use crate::editor::view::{EditorEvent, EditorState};
use crate::model::Document;
use crate::store::Store;
pub use crate::store::PageWidth;

/// The editor's key bindings (input fields, the editor itself, images and boards). Call once
/// after the application's own key bindings are registered.
pub fn bind_keys(cx: &mut App) {
    // The inline 电子表格 block's grid (leaf-sheet) has its own key context.
    leaf_sheet::bind_keys(cx);
    crate::input::bind_keys(cx);
    crate::editor::keymap::bind_keys(cx);
    crate::editor::image::bind_keys(cx);
    crate::board::bind_keys(cx);
    crate::board::bind_late_keys(cx);
}

/// Called once by the host before any editor is created.
///
/// `root` is the quiet-md library root: `preferences.json` and attachments (`.assets/`)
/// live under it. Unlike the standalone app, no `library.json` location pointer is
/// written: the host decides where the data lives.
pub fn init(root: PathBuf, cx: &mut App) {
    let _ = std::fs::create_dir_all(&root);
    Store::set_active_dir(&root);
    // The editor's own local state (device, locks, writers, caches) stays under the host's
    // data folder, never the standalone Quiet.md application data directory.
    crate::fdl_core::app_dirs::set_host_data_dir(root.join(".local"));
    cx.set_cursor_hide_mode(CursorHideMode::Never);
    // GPUI Kit's component globals (leaf-sheet's theme/inputs live there), then
    // Quiet's own design system and key contexts.
    gpui_kit::init(cx);
    crate::design::kit::init(cx);
    crate::rich_text::math::load_fonts(cx);
    crate::font_downloads::init(cx);
    crate::board::fonts::load(cx);
    crate::pictures::init_pictures(cx);
    bind_keys(cx);
    crate::prefs::load();
    crate::themes::load(&crate::prefs::prefs().theme_id(), false, || cx.text_system().all_font_names());
    crate::emoji_style::init(cx);
    crate::fonts::check_cjk_punct(cx);
}

/// Convert any path into a quiet-md library root (one subdirectory of the host's data dir).
pub fn library_root(data_dir: impl AsRef<Path>) -> PathBuf {
    data_dir.as_ref().join("quiet-md")
}

/// The host moved its library folder: point the editor's active library (attachments, local
/// state) at the new data root, as [`init`] did at launch. Call after moving the folder.
pub fn set_root(root: PathBuf) {
    let _ = std::fs::create_dir_all(&root);
    Store::set_active_dir(&root);
    crate::fdl_core::app_dirs::set_host_data_dir(root.join(".local"));
}

/// Host language code (`zh-CN`, `en`, `ja`, …) → quiet-md's [`Lang`].
pub fn lang_from(code: &str) -> crate::l10n::Lang {
    crate::l10n::lang_for_locale(code).unwrap_or(crate::l10n::Lang::En)
}

/// Follow the host's interface language.
pub fn set_language(code: &str) {
    #[cfg(not(target_family = "wasm"))]
    crate::prefs::show_lang(lang_from(code));
    #[cfg(target_family = "wasm")]
    let _ = code;
}

/// Follow the host's light/dark appearance; returns whether it changed (repaint when it did).
pub fn set_dark(dark: bool) -> bool {
    let changed = crate::theme::set_dark(dark);
    if changed {
        crate::themes::touch();
    }
    changed
}

/// Apply a document theme stylesheet supplied by the host and make it active; returns
/// false (keeping the current theme) when the stylesheet cannot be parsed.
pub fn set_theme_css(id: &str, css: &str) -> bool {
    crate::themes::set_custom(id, css)
}

/// A reminder written in a document, as the host's own reminder dialog wants it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReminderEdit {
    pub expire: i64,
    pub notify: i64,
    pub should_notify: bool,
    pub whole_day: bool,
}

/// A reminder due in a document, for the host to schedule.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NoteAlert {
    /// `"rm"`: an inline date reminder; `"cd"`: a countdown.
    pub kind: &'static str,
    pub due_ms: i64,
    pub notify_ms: i64,
}

fn collect_alerts(blocks: &[crate::model::Block], out: &mut Vec<NoteAlert>) {
    for b in blocks {
        if let crate::model::BlockKind::Countdown(cd) = &b.kind
            && cd.notify
            && cd.start > 0
            && cd.duration > 0.
        {
            let due = cd.start as i64 + (cd.duration.round() as i64) * 1000;
            out.push(NoteAlert { kind: "cd", due_ms: due, notify_ms: due });
        }
        for (_, marks) in b.text.spans() {
            let Some(crate::model::Inline { kind: crate::model::InlineKind::Reminder(r), .. }) = marks.inline.as_ref() else { continue };
            if r.should_notify {
                out.push(NoteAlert { kind: "rm", due_ms: r.expire, notify_ms: r.notify });
            }
        }
        collect_alerts(&b.children, out);
    }
}

impl EditorState {
    /// Build an editor from a Markdown string.
    pub fn from_markdown(
        text: &str,
        title: &str,
        modified: u64,
        page_width: PageWidth,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut doc = crate::markdown::parse_file(text, title, None);
        // Markdown has no syntax for countdowns or inline reminders: restore the
        // markers this layer writes on the way out (`persist`).
        persist::decode(&mut doc);
        Self::from_document(doc, modified, page_width, window, cx)
    }

    /// Build an editor from an already parsed [`Document`], following the window's light/dark
    /// appearance as it changes.
    pub fn from_document(
        doc: Document,
        modified: u64,
        page_width: PageWidth,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        set_dark(matches!(window.appearance(), WindowAppearance::Dark | WindowAppearance::VibrantDark));
        let mut state = Self::with_document(doc, modified, Some(page_width), window, cx);
        let appearance = cx.observe_window_appearance(window, |_, window, cx| {
            set_dark(matches!(window.appearance(), WindowAppearance::Dark | WindowAppearance::VibrantDark));
            cx.notify();
        });
        state._subs.push(appearance);
        state
    }

    /// Open a document from the quiet-md library (after [`init`]).
    pub fn open(doc_id: &str, page_width: PageWidth, window: &mut Window, cx: &mut Context<Self>) -> anyhow::Result<Self> {
        let root = crate::fdl_core::library_paths::active().unwrap_or_else(Store::legacy_dir);
        let mut store = Store::open_library(root)?;
        let doc = store.load(doc_id)?;
        let modified = store.list().into_iter().find(|e| e.id == doc_id).map_or_else(crate::time::now, |e| e.meta.modified);
        let mut state = Self::from_document(doc, modified, page_width, window, cx);
        state.doc_id = doc_id.to_string();
        Ok(state)
    }

    /// The document as Markdown, for the host to persist.
    ///
    /// Uses `in_place`: no `# title` line (the host keeps the title), images and files keep
    /// their sources, symmetric with [`from_markdown`](Self::from_markdown).
    pub fn markdown(&self) -> String {
        let mut doc = self.core.doc.clone();
        persist::encode(&mut doc);
        crate::markdown::export(&doc, &crate::markdown::Options { in_place: true, ..Default::default() }).text
    }

    /// Reminders in the document that asked to notify, for the host to schedule.
    pub fn alerts(&self) -> Vec<NoteAlert> {
        let mut out = Vec::new();
        collect_alerts(&self.core.doc.blocks, &mut out);
        out
    }
}

/// Markdown persistence: countdowns and inline date reminders have no Markdown syntax
/// (upstream writes countdowns as nothing), so the embed boundary converts both ways:
///
/// * countdown → fenced code whose first line is `quiet-md-countdown`, then `key=value` lines;
/// * date reminder → raw `<time …>…</time>` text (parsed back into an inline object).
mod persist {
    use crate::model::{Block, BlockKind, Countdown, Document, InlineKind, InlineReminder, Marks, RichText, Run};

    const MARKER: &str = "quiet-md-countdown";
    const CALLOUT_MARKER: &str = "leaf-callout";
    const PLACEHOLDER: char = '\u{fffc}';

    pub(super) fn encode(doc: &mut Document) {
        encode_blocks(&mut doc.blocks);
    }

    pub(super) fn decode(doc: &mut Document) {
        decode_blocks(&mut doc.blocks);
    }

    fn encode_blocks(blocks: &mut [Block]) {
        for block in blocks.iter_mut() {
            if let BlockKind::Countdown(c) = &block.kind {
                let text = format!("{MARKER}\n{}", payload(c));
                block.kind = BlockKind::code(MARKER);
                block.text = RichText::plain(text);
                block.children.clear();
                continue;
            }
            // A callout without `[!type]` (one made in the editor): Markdown writes it as a
            // plain quote (`> 💡 …`), so it travels as a fenced code block carrying its emoji,
            // colours and body, and is read back as the same callout.
            if matches!(&block.kind, BlockKind::Callout { md: None, .. }) {
                encode_blocks(&mut block.children);
                let body = crate::markdown::export(
                    &Document { blocks: block.children.clone(), ..Default::default() },
                    &crate::markdown::Options { in_place: true, ..Default::default() },
                )
                .text;
                if let BlockKind::Callout { emoji, bg, border, text_color, .. } = &block.kind {
                    let color = |c: &Option<crate::model::ColorName>| c.as_ref().map(|c| c.0.clone());
                    let payload = serde_json::json!({
                        "emoji": emoji,
                        "bg": color(bg),
                        "border": color(border),
                        "text_color": color(text_color),
                        "body": body,
                    });
                    block.kind = BlockKind::code(CALLOUT_MARKER);
                    block.text = RichText::plain(payload.to_string());
                    block.children.clear();
                }
                continue;
            }
            encode_text(&mut block.text);
            encode_blocks(&mut block.children);
            if let BlockKind::Table(t) = &mut block.kind {
                for row in &mut t.rows {
                    for cell in row {
                        encode_blocks(&mut cell.blocks);
                    }
                }
            }
        }
    }

    fn encode_text(rt: &mut RichText) {
        if !rt.text.contains(PLACEHOLDER) {
            return;
        }
        let mut text = String::with_capacity(rt.text.len());
        let mut runs: Vec<Run> = Vec::new();
        let mut pos = 0;
        for run in &rt.runs {
            let slice = &rt.text[pos..pos + run.len];
            pos += run.len;
            let mut marks = run.marks.clone();
            let reminder = matches!(&marks.inline, Some(i) if matches!(i.kind, InlineKind::Reminder(_)));
            if reminder {
                let xml = marks.inline.as_ref().map(|i| i.xml.clone()).unwrap_or_default();
                let start = text.len();
                for ch in slice.chars() {
                    if ch == PLACEHOLDER {
                        text.push_str(&xml);
                    } else {
                        text.push(ch);
                    }
                }
                marks.inline = None;
                push_run(&mut runs, text.len() - start, marks);
            } else {
                text.push_str(slice);
                push_run(&mut runs, slice.len(), marks);
            }
        }
        rt.text = text;
        rt.runs = runs;
    }

    fn payload(c: &Countdown) -> String {
        format!(
            "duration={}\nstart={}\nnotify={}\ncolor={}\nby_date={}\ndhms={},{},{},{}\ndate={}\ntime={}",
            c.duration, c.start, c.notify, c.color, c.by_date, c.dhms[0], c.dhms[1], c.dhms[2], c.dhms[3], c.date, c.time
        )
    }

    fn decode_blocks(blocks: &mut [Block]) {
        for block in blocks.iter_mut() {
            if let BlockKind::Code { lang, .. } = &block.kind {
                if lang == CALLOUT_MARKER {
                    if let Some(mut b) = parse_callout(&block.text.text) {
                        b.id = block.id;
                        b.align = block.align;
                        b.bg = block.bg.clone();
                        b.folded = block.folded;
                        b.comments = block.comments.clone();
                        *block = b;
                        continue;
                    }
                }
                if let Some(c) = parse_payload(&block.text.text) {
                    block.kind = BlockKind::Countdown(c);
                    block.text = RichText::default();
                    block.children.clear();
                    continue;
                }
            }
            decode_text(&mut block.text);
            decode_blocks(&mut block.children);
            if let BlockKind::Table(t) = &mut block.kind {
                for row in &mut t.rows {
                    for cell in row {
                        decode_blocks(&mut cell.blocks);
                    }
                }
            }
        }
    }

    fn decode_text(rt: &mut RichText) {
        if !rt.text.contains("<time ") {
            return;
        }
        let tokens = time_tokens(&rt.text);
        if tokens.is_empty() {
            return;
        }
        let starts: Vec<usize> = {
            let mut at = 0;
            rt.runs.iter().map(|run| { let start = at; at += run.len; start }).collect()
        };
        let mut text = String::with_capacity(rt.text.len());
        let mut runs: Vec<Run> = Vec::new();
        let (mut i, mut run_ix, mut token_ix) = (0, 0, 0);
        while i < rt.text.len() {
            if let Some((_, end, reminder)) = tokens.get(token_ix).filter(|t| t.0 == i) {
                while run_ix + 1 < starts.len() && i >= starts[run_ix + 1] {
                    run_ix += 1;
                }
                let mut marks = rt.runs[run_ix].marks.clone();
                marks.inline = Some(crate::docxml::to_inline(InlineKind::Reminder(*reminder)));
                text.push(PLACEHOLDER);
                push_run(&mut runs, PLACEHOLDER.len_utf8(), marks);
                i = *end;
                token_ix += 1;
                continue;
            }
            while run_ix + 1 < starts.len() && i >= starts[run_ix + 1] {
                run_ix += 1;
            }
            let ch = rt.text[i..].chars().next().unwrap_or_default();
            let marks = rt.runs[run_ix].marks.clone();
            text.push(ch);
            push_run(&mut runs, ch.len_utf8(), marks);
            i += ch.len_utf8();
        }
        rt.text = text;
        rt.runs = runs;
    }

    fn parse_callout(s: &str) -> Option<Block> {
        let v: serde_json::Value = serde_json::from_str(s).ok()?;
        let emoji = v.get("emoji")?.as_str()?.to_string();
        let color = |k: &str| v.get(k).and_then(|c| c.as_str()).map(|c| crate::model::ColorName(c.to_string()));
        let body = v.get("body").and_then(|b| b.as_str()).unwrap_or("");
        let mut kids = crate::markdown::parse_file(body, "", None).blocks;
        decode_blocks(&mut kids);
        let kind = BlockKind::Callout { emoji, bg: color("bg"), border: color("border"), text_color: color("text_color"), md: None };
        Some(Block::new(kind, RichText::default()).with_children(kids))
    }

    fn parse_payload(s: &str) -> Option<Countdown> {
        let mut lines = s.lines();
        if lines.next()?.trim() != MARKER {
            return None;
        }
        let mut c = Countdown::default();
        for line in lines {
            let Some((key, value)) = line.split_once('=') else { continue };
            let value = value.trim();
            match key.trim() {
                "duration" => c.duration = value.parse().ok()?,
                "start" => c.start = value.parse().ok()?,
                "notify" => c.notify = matches!(value, "true" | "1"),
                "color" => c.color = value.to_string(),
                "by_date" => c.by_date = matches!(value, "true" | "1"),
                "dhms" => {
                    for (i, part) in value.split(',').take(4).enumerate() {
                        c.dhms[i] = part.trim().parse().ok()?;
                    }
                }
                "date" => c.date = value.to_string(),
                "time" => c.time = value.to_string(),
                _ => {}
            }
        }
        Some(c)
    }

    fn time_tokens(text: &str) -> Vec<(usize, usize, InlineReminder)> {
        let mut out = Vec::new();
        let mut from = 0;
        while let Some(offset) = text[from..].find("<time ") {
            let start = from + offset;
            let Some(close) = text[start..].find("</time>") else { break };
            let end = start + close + "</time>".len();
            if let Some(reminder) = parse_time(&text[start..end]) {
                out.push((start, end, reminder));
            }
            from = end;
        }
        out
    }

    fn parse_time(xml: &str) -> Option<InlineReminder> {
        let expire = attr(xml, "expire-time")?.trim().parse().ok()?;
        let notify = attr(xml, "notify-time").and_then(|v| v.trim().parse().ok()).unwrap_or(expire);
        Some(InlineReminder {
            expire,
            notify,
            should_notify: attr(xml, "should-notify") != Some("false"),
            whole_day: attr(xml, "is-whole-day") == Some("true"),
            countdown: false,
        })
    }

    fn attr<'a>(xml: &'a str, name: &str) -> Option<&'a str> {
        let pat = format!("{name}=\"");
        let start = xml.find(&pat)? + pat.len();
        let rest = &xml[start..];
        Some(&rest[..rest.find('"')?])
    }

    fn push_run(runs: &mut Vec<Run>, len: usize, marks: Marks) {
        if len == 0 {
            return;
        }
        match runs.last_mut() {
            Some(last) if last.marks == marks => last.len += len,
            _ => runs.push(Run { len, marks }),
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn round_trip(doc: &mut Document) -> Document {
            encode(doc);
            let md = crate::markdown::export(doc, &crate::markdown::Options { in_place: true, ..Default::default() }).text;
            let mut back = crate::markdown::parse_file(&md, "", None);
            decode(&mut back);
            back
        }

        #[test]
        fn callout_made_in_the_editor_round_trips() {
            for emoji in ["💡", "✍️", "🥖"] {
                let kind = BlockKind::Callout {
                    emoji: emoji.into(),
                    bg: Some(crate::model::ColorName("light-orange".into())),
                    border: Some(crate::model::ColorName("orange".into())),
                    text_color: None,
                    md: None,
                };
                let line = Block::new(BlockKind::Text, RichText::plain("正文"));
                let bullet = Block::new(BlockKind::Bullet, RichText::plain("一条"));
                let callout = Block::new(kind.clone(), RichText::default()).with_children(vec![line, bullet]);
                let mut doc = Document { blocks: vec![callout], ..Default::default() };
                let back = round_trip(&mut doc);
                assert_eq!(back.blocks.len(), 1, "{emoji}");
                assert_eq!(back.blocks[0].kind, kind);
                assert_eq!(back.blocks[0].children.len(), 2);
                assert_eq!(back.blocks[0].children[0].text.text, "正文");
                assert_eq!(back.blocks[0].children[1].text.text, "一条");
            }
        }

        #[test]
        fn empty_callout_round_trips() {
            let kind = BlockKind::Callout { emoji: "💡".into(), bg: None, border: None, text_color: Some(crate::model::ColorName("red".into())), md: None };
            let callout = Block::new(kind.clone(), RichText::default()).with_children(vec![Block::text("")]);
            let mut doc = Document { blocks: vec![callout], ..Default::default() };
            let back = round_trip(&mut doc);
            assert_eq!(back.blocks[0].kind, kind);
            assert_eq!(back.blocks[0].children.len(), 1);
            assert!(back.blocks[0].children[0].text.is_empty());
        }

        #[test]
        fn typed_markdown_callout_stays_markdown() {
            let mut doc = crate::markdown::parse_file("> [!tip] 标题\n> 正文\n", "", None);
            let before = doc.blocks[0].kind.clone();
            encode(&mut doc);
            assert!(matches!(doc.blocks[0].kind, BlockKind::Callout { .. }));
            let md = crate::markdown::export(&doc, &crate::markdown::Options { in_place: true, ..Default::default() }).text;
            assert!(md.starts_with("> [!tip]"), "{md}");
            let mut back = crate::markdown::parse_file(&md, "", None);
            decode(&mut back);
            assert_eq!(back.blocks[0].kind, before);
        }

        #[test]
        fn nested_blocks_in_callout_round_trip() {
            let inner = Block::new(
                BlockKind::Callout { emoji: "📌".into(), bg: None, border: None, text_color: None, md: None },
                RichText::default(),
            )
            .with_children(vec![Block::new(BlockKind::Text, RichText::plain("里层"))]);
            let outer = Block::new(
                BlockKind::Callout { emoji: "💡".into(), bg: None, border: None, text_color: None, md: None },
                RichText::default(),
            )
            .with_children(vec![Block::new(BlockKind::Text, RichText::plain("外层")), inner]);
            let mut doc = Document { blocks: vec![outer], ..Default::default() };
            let back = round_trip(&mut doc);
            let kids = &back.blocks[0].children;
            assert_eq!(kids.len(), 2);
            assert!(matches!(&kids[1].kind, BlockKind::Callout { emoji, md: None, .. } if emoji == "📌"));
            assert_eq!(kids[1].children[0].text.text, "里层");
        }
    }
}

/* ─────────────────────────── 宿主 AI 选区 API ─────────────────────────── */

use crate::fdl_core::editor::core::{DropPlace, Pos, Selection, TITLE};
use crate::model::{Block, BlockId, BlockKind};

/// What the AI target is: whole blocks, a text range inside one block, or the caret's block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectionMode {
    WholeBlocks,
    TextRange,
    CaretBlock,
}

/// One selected block as sent to the host's AI assistant.
#[derive(Clone, Debug)]
pub struct SnapshotBlock {
    pub id: u64,
    /// A short type name (`heading 2`, `paragraph`, `todo`, `table`, …).
    pub kind: String,
    /// The block as Markdown (callouts / countdowns use the persistence encoding).
    pub markdown: String,
    /// Plain text of the block.
    pub text: String,
}

/// What was selected when the assistant's target was captured.
#[derive(Clone, Debug)]
pub struct SelectionSnapshot {
    pub blocks: Vec<SnapshotBlock>,
    pub mode: SelectionMode,
    /// For `TextRange`: the selected substring of the block.
    pub range_text: Option<String>,
    pub note_title: String,
    /// Internal target: block ids (in document order) and, for `TextRange`, (block id, start, end).
    pub block_ids: Vec<u64>,
    pub text_range: Option<(u64, usize, usize)>,
}

fn block_kind_name(kind: &BlockKind) -> String {
    match kind {
        BlockKind::Text => "paragraph".into(),
        BlockKind::Heading { level, .. } => format!("heading {level}"),
        BlockKind::Bullet => "bullet".into(),
        BlockKind::Ordered { .. } => "ordered list".into(),
        BlockKind::Todo { done } => if *done { "todo (done)" } else { "todo" }.into(),
        BlockKind::Code { lang, .. } => {
            if lang.is_empty() { "code".into() } else { format!("code {lang}") }
        }
        BlockKind::Quote => "quote".into(),
        BlockKind::Callout { .. } => "callout".into(),
        BlockKind::Divider => "divider".into(),
        BlockKind::Image { .. } => "image".into(),
        BlockKind::Table(_) => "table".into(),
        BlockKind::Grid => "grid".into(),
        BlockKind::Column { .. } => "column".into(),
        BlockKind::SubPageList => "subpage list".into(),
        BlockKind::Html(_) => "html".into(),
        BlockKind::Countdown(_) => "countdown".into(),
        BlockKind::File(_) => "file".into(),
        BlockKind::Embed { .. } => "embed".into(),
        BlockKind::Board(_) => "whiteboard".into(),
        _ => "block".into(),
    }
}

fn export_block_markdown(b: &Block) -> String {
    let mut doc = Document { blocks: vec![b.clone()], ..Default::default() };
    persist::encode(&mut doc);
    crate::markdown::export(&doc, &crate::markdown::Options { in_place: true, ..Default::default() }).text.trim_end().to_string()
}

impl EditorState {
    /// The current selection (text range, caret block or whole-block selection) in a form the
    /// host's AI assistant can send to a model and hand back to `apply_markdown_to_target`.
    pub fn selection_snapshot(&self) -> SelectionSnapshot {
        let core = &self.core;
        let mut snap = SelectionSnapshot {
            blocks: Vec::new(),
            mode: SelectionMode::CaretBlock,
            range_text: None,
            note_title: core.doc.title.text.clone(),
            block_ids: Vec::new(),
            text_range: None,
        };
        let mut ids: Vec<BlockId> = Vec::new();
        if core.block_sel.is_some() {
            snap.mode = SelectionMode::WholeBlocks;
            ids = core.selected_blocks();
        } else {
            let (a, h) = (core.sel.anchor, core.sel.head);
            if core.sel.is_collapsed() {
                snap.mode = SelectionMode::CaretBlock;
                if a.block != TITLE && core.block(a.block).is_some() {
                    ids.push(a.block);
                }
            } else if a.block == h.block && a.block != TITLE {
                snap.mode = SelectionMode::TextRange;
                let (mut lo, mut hi) = if a.offset <= h.offset { (a.offset, h.offset) } else { (h.offset, a.offset) };
                if let Some(t) = core.text_of(a.block) {
                    let len = t.text.len();
                    lo = lo.min(len);
                    hi = hi.min(len);
                    while lo > 0 && !t.text.is_char_boundary(lo) { lo -= 1; }
                    while hi < len && !t.text.is_char_boundary(hi) { hi += 1; }
                    snap.range_text = Some(t.text[lo..hi].to_string());
                    snap.text_range = Some((a.block.0, lo, hi));
                    ids.push(a.block);
                }
            } else {
                snap.mode = SelectionMode::WholeBlocks;
                ids = core.selected_blocks();
            }
        }
        for id in ids {
            let Some(b) = core.block(id) else { continue };
            if snap.block_ids.contains(&id.0) { continue; }
            snap.block_ids.push(id.0);
            snap.blocks.push(SnapshotBlock {
                id: id.0,
                kind: block_kind_name(&b.kind),
                markdown: export_block_markdown(b),
                text: b.text.plain_text(),
            });
        }
        snap
    }

    /// The selection as Markdown (the blocks, or the selected substring for a text range).
    pub fn selection_markdown(&self) -> String {
        let snap = self.selection_snapshot();
        if snap.mode == SelectionMode::TextRange {
            if let Some(t) = &snap.range_text { return t.clone(); }
        }
        snap.blocks.iter().map(|b| b.markdown.as_str()).collect::<Vec<_>>().join("\n\n")
    }

    /// Replace the captured target with `md` as one undo step. For a `TextRange` target the
    /// selected substring is replaced (with inline Markdown rules); `whole_blocks` forces the
    /// containing blocks to be replaced instead. Emits `EditorEvent::Changed` on success.
    pub fn apply_markdown_to_target(
        &mut self,
        target: &SelectionSnapshot,
        md: &str,
        whole_blocks: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let ids: Vec<BlockId> = target.block_ids.iter().map(|id| BlockId(*id)).collect();
        if ids.is_empty() {
            return Err("没有可替换的选区：请先在笔记正文里选中内容".into());
        }
        if ids.iter().any(|id| self.core.block(*id).is_none()) {
            return Err("原选区所在的块已被修改或删除，请重新选择".into());
        }
        let inline = target.mode == SelectionMode::TextRange && !whole_blocks && target.text_range.is_some();
        self.core.begin_group();
        let res: Result<(), String> = if inline {
            let (bid, start, end) = target.text_range.unwrap();
            let block = BlockId(bid);
            match self.core.text_of(block) {
                Some(t) if end <= t.text.len() && t.text.is_char_boundary(start) && t.text.is_char_boundary(end) => {
                    self.core.block_sel = None;
                    self.core.cell_sel = None;
                    self.core.sel = Selection { anchor: Pos::new(block, start), head: Pos::new(block, end) };
                    self.core.paste_markdown(md);
                    Ok(())
                }
                _ => Err("选中的文字范围已失效，请重新选择".into()),
            }
        } else {
            // Whole blocks: turn the block selection into an empty paragraph in place, then
            // let paste_markdown parse and insert the new blocks there (one undo group).
            self.core.select_blocks(ids[0], *ids.last().unwrap());
            self.core.paste_over_block_sel();
            self.core.paste_markdown(md);
            Ok(())
        };
        self.core.end_group();
        self.core.break_coalescing();
        res?;
        self.changed(window, cx);
        Ok(())
    }

    /// Insert `md` as new blocks right after the target's last block (one undo step).
    pub fn insert_markdown_after_target(
        &mut self,
        target: &SelectionSnapshot,
        md: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let ids: Vec<BlockId> = target.block_ids.iter().map(|id| BlockId(*id)).collect();
        if ids.is_empty() {
            return Err("没有可定位的选区".into());
        }
        if ids.iter().any(|id| self.core.block(*id).is_none()) {
            return Err("原选区所在的块已被修改或删除，请重新选择".into());
        }
        let off = crate::fdl_core::paste::Off { bullet: false, ordered: false, todo: false, quote: false, code_divider: false, file: false, alt: false };
        let blocks = crate::fdl_core::paste::markdown_to_blocks(md, off);
        if blocks.is_empty() {
            return Err("没有可插入的内容".into());
        }
        self.core.begin_group();
        self.core.insert_blocks_at(blocks, *ids.last().unwrap(), DropPlace::After);
        self.core.end_group();
        self.core.break_coalescing();
        self.changed(window, cx);
        Ok(())
    }

    /// Replace the whole note body (title and front matter untouched) with `md` (one undo step).
    pub fn replace_note_body_markdown(&mut self, md: &str, window: &mut Window, cx: &mut Context<Self>) -> Result<(), String> {
        let ids: Vec<BlockId> = self.core.doc.blocks.iter().map(|b| b.id).collect();
        self.core.begin_group();
        if let (Some(first), Some(last)) = (ids.first().copied(), ids.last().copied()) {
            self.core.select_blocks(first, last);
            self.core.paste_over_block_sel();
        }
        self.core.paste_markdown(md);
        self.core.end_group();
        self.core.break_coalescing();
        self.changed(window, cx);
        Ok(())
    }
}
