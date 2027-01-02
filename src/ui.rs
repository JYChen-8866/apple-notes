//! Views for the Apple Notes prototype — sidebar, note list, editor toolbar and document pane.

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;

use gpui_kit::component::input::{Input, InputState};
use gpui_kit::base::{ResizeHandleRenderer, ResizeHandleState};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::ai::{AiStatus, ToolStatus, UiItem};
use crate::runner::{RunPanel, RunStatus};
use crate::app::{AttachCmd, DlgMenu, FormatCmd, FilterRow, MenuKind, NewFolderDlg, NotesApp, PillState, PopoverKind, PopoverState, SettingsPage, ToolbarCmd, op_label, op_options, op_pill_w, CtxSub, GroupMode, SidebarTarget, SortMode, NoteSub, SearchDlg};
use crate::data::{FolderId, MONTHS, Note};
use crate::store::Store;
use crate::icons;
use crate::theme::*;

/// The payload of the note list's edge drag (gpui drags are told apart by payload type), and
/// its invisible preview: the width follows the pointer through `on_drag_move`.
#[derive(Clone)]
struct ListResize;
struct ListResizeGhost;
impl Render for ListResizeGhost {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div().size(px(0.))
    }
}

/// The list edge's appearance: the resting 1px #DFDFDF hairline it always had, with an amber
/// pill that grows as the pointer engages it (gpui-kit's resize-handle states).
fn list_resize_appearance() -> ResizeHandleRenderer {
    std::rc::Rc::new(|handle, _window, _cx| {
        let (len, alpha) = match handle.state() {
            ResizeHandleState::Idle => (0., 0.),
            ResizeHandleState::Hovered => (20., 0.35),
            ResizeHandleState::Pressed => (28., 0.6),
            ResizeHandleState::Dragging => (44., 0.9),
        };
        let mut line = div().flex_none().flex().w(px(1.)).h_full().items_center().bg(c(LINE));
        if len > 0. {
            line = line.child(div().flex_none().w(px(3.)).h(px(len)).ml(px(-1.)).rounded(px(1.5)).bg(ca(0xF3C670, alpha)));
        }
        Some(line.into_any_element())
    })
}

/* ═══════════════════════════ root ═══════════════════════════ */

pub fn root(this: &NotesApp, window: &mut Window, cx: &mut Context<NotesApp>) -> impl IntoElement {
    let mut root = div()
        .id("app")
        .relative()
        .flex()
        .flex_row()
        .size_full()
        .bg(rgb(0xffffff))
        .font(ui_font(400.0))
        .text_color(c(INK))
        .overflow_hidden()
        .track_focus(&this.focus)
        // 文档内查找 / 查找和替换 (⌘F / ⇧⌘H): leaf-editor's own find box over the page.
        .on_action(cx.listener(|this: &mut NotesApp, _: &leaf_editor::shell::FindInDoc, window, cx| this.find_in_doc(false, window, cx)))
        .on_action(cx.listener(|this: &mut NotesApp, _: &leaf_editor::shell::ReplaceInDoc, window, cx| this.find_in_doc(true, window, cx)))
        .on_action(cx.listener(|this: &mut NotesApp, _: &crate::app::ToggleAi, window, cx| this.toggle_ai(window, cx)))

        .on_key_down(cx.listener(|this: &mut NotesApp, ev: &KeyDownEvent, window, cx| {
            if ev.keystroke.key == "escape" && this.escape_top(window, cx) {
                cx.stop_propagation();
                return;
            }
            let list_focused = this.focus.is_focused(window)
                && !this.settings_open
                && !this.trash_open
                && !this.ai_open
                && this.quick_capture.is_none()
                && this.menu.is_none()
                && this.popover.is_none()
                && this.ctx_menu.is_none()
                && this.note_menu.is_none()
                && this.lib_menu.is_none();
            if (ev.keystroke.key == "up" || ev.keystroke.key == "down") && list_focused {
                let delta = if ev.keystroke.key == "up" { -1 } else { 1 };
                this.move_note_selection(delta, ev.keystroke.modifiers.shift, window, cx);
                cx.stop_propagation();
            } else if (ev.keystroke.key == "delete" || ev.keystroke.key == "backspace")
                && list_focused
                && ev.keystroke.modifiers.number_of_modifiers() == 0
            {
                // Delete / Backspace in the note list moves the selected note(s) to 回收站.
                this.delete_selected_notes(window, cx);
                cx.stop_propagation();
            }
        }));
    // The note list's edge drag: the column follows the pointer across the window.
    let weak = cx.entity().downgrade();
    root = root.on_drag_move::<ListResize>(move |ev: &DragMoveEvent<ListResize>, window, cx: &mut App| {
        let win_w = f32::from(window.viewport_size().width);
        let _ = weak.update(cx, |this, cx| this.drag_list_to(f32::from(ev.event.position.x), win_w, cx));
    });

    if this.sidebar {
        root = root.child(sidebar(this, window, cx));
    }
    if this.settings_open {
        root = root.child(settings_panel(this, window, cx));
    } else if this.trash_open {
        root = root.child(trash_panel(this, window, cx));
    } else {
        root = root.child(list_panel(this, window, cx));
        root = root.child(editor_panel(this, window, cx));
    }
    // AI 助手 panel: floats over the right side of the editor (not in settings / trash views).
    if this.ai_open && !this.settings_open && !this.trash_open {
        root = root.child(ai_panel(this, window, cx));
    }

    if let Some(menu) = &this.menu {
        if menu.kind == MenuKind::TagMode {
            // 「所有已选 ⇕」: match all selected tags (AND) or any of them (OR)
            let mut popup = div()
                .id("tag-mode-menu")
                .absolute()
                .left(px(menu.x))
                .top(px(menu.y))
                .min_w(px(110.))
                .p(px(5.))
                .rounded(px(10.))
                .bg(ca(0xFAFAFA, 0.985))
                .shadow(vec![BoxShadow {
                    color: ca(0x000000, 0.2),
                    offset: point(px(0.), px(10.)),
                    blur_radius: px(34.),
                    spread_radius: px(0.),
                    inset: false,
                }])
                .flex()
                .flex_col();
            for (label, any) in [("所有已选", false), ("任一已选", true)] {
                let on = this.tag.any == any;
                popup = popup.child(
                    div()
                        .id(if any { "tag-mode-any" } else { "tag-mode-all" })
                        .px(px(10.))
                        .py(px(6.))
                        .rounded(px(6.))
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(12.))
                        .ui(13.0, 400.0)
                        .text_color(c(0x1D1D1D))
                        .cursor_pointer()
                        .hover(|s| s.bg(c(0x0A7AFF)).text_color(rgb(0xffffff)))
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.set_tag_mode(any, window, cx)))
                        .child(label)
                        .when(on, |d| d.child(icon_svg(icons::CHECK_MARK, 11., 11.))),
                );
            }
            root = root.child(menu_backdrop(cx)).child(popup);
            return root;
        }
        let items: Vec<(&'static str, bool, MenuAction)> = match menu.kind {
            MenuKind::EditorMore => vec![
                ("复制全文", false, MenuAction::Copy),
                ("运行代码块", false, MenuAction::RunCode),
                ("删除备忘录", true, MenuAction::Delete),
            ],
            MenuKind::ListMore => vec![
                ("新建备忘录", false, MenuAction::New),
                ("删除所选备忘录", true, MenuAction::DeleteSelected),
            ],
            MenuKind::TagMode => Vec::new(),
        };
        let mut popup = div()
            .id("menu")
            .absolute()
            .left(px(menu.x))
            .top(px(menu.y))
            .min_w(px(152.))
            .p(px(5.))
            .rounded(px(10.))
            .bg(ca(0xFAFAFA, 0.985))
            .shadow(vec![BoxShadow {
                color: ca(0x000000, 0.2),
                offset: point(px(0.), px(10.)),
                blur_radius: px(34.),
                spread_radius: px(0.),
                inset: false,
            }])
            .flex()
            .flex_col();
        for (i, (label, danger, action)) in items.into_iter().enumerate() {
            let div_before = match menu.kind {
                MenuKind::EditorMore => i == 2,
                MenuKind::ListMore => i == 1,
                _ => false,
            };
            if div_before {
                popup = popup.child(div().h(px(1.)).mx(px(8.)).my(px(5.)).bg(ca(0x000000, 0.1)));
            }
            let ink = if danger { c(0xFF3B30) } else { c(0x1D1D1D) };
            let hover_bg = if danger { c(0xFF3B30) } else { c(0x0A7AFF) };
            let id = match (menu.kind, i) {
                (MenuKind::EditorMore, 0) => "menu-copy",
                (MenuKind::EditorMore, 1) => "menu-run-code",
                (MenuKind::EditorMore, _) => "menu-delete",
                (MenuKind::ListMore, 0) => "menu-new",
                (MenuKind::ListMore, _) => "menu-delete",
                (MenuKind::TagMode, _) => "menu-other",
            };
            popup = popup.child(
                div()
                    .id(id)
                    .px(px(10.))
                    .py(px(6.))
                    .rounded(px(6.))
                    .ui(13.0, 400.0)
                    .text_color(ink)
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg).text_color(rgb(0xffffff)))
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| match action {
                        MenuAction::Copy => {
                            this.menu = None;
                            cx.notify();
                        }
                        MenuAction::RunCode => this.run_code_block(window, cx),
                        MenuAction::Delete => this.delete_note(window, cx),
                        MenuAction::DeleteSelected => this.delete_selected_notes(window, cx),
                        MenuAction::New => {
                            this.menu = None;
                            this.new_note(window, cx);
                        }
                    }))
                    .child(label),
            );
        }
        root = root.child(menu_backdrop(cx)).child(popup);
    }

    // 格式 / 附件 浮层：一层透明背板（点外面收起）+ 浮层本体
    if let Some(pop) = this.popover {
        root = root.child(
            div()
                .id("pop-backdrop")
                .absolute()
                .left(px(0.))
                .top(px(0.))
                .size_full()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _: &MouseDownEvent, _w, cx| {
                        this.popover = None;
                        cx.notify();
                    }),
                ),
        );
        root = root.child(match pop.kind {
            PopoverKind::Format => format_popover(this, pop, cx),
            PopoverKind::Attach => attach_popover(this, pop, cx),
            PopoverKind::Ai => ai_popover(this, pop, cx),
        });
    }

    // Sidebar folder context menu (right-click): 新建文件夹 / 重命名 / 删除 / 排序 / 分组 / 编辑.
    if let Some(menu) = &this.ctx_menu {
        root = root.child(ctx_menu_layer(this, menu, window, cx));
    }

    // Note card context menu (right-click on a note in the list).
    if let Some(menu) = &this.note_menu {
        root = root.child(note_menu_layer(this, menu, window, cx));
    }

    // 文档库 heading context menu (新建文档库 / 移出侧边栏 / 删除文档库 with confirmation / 恢复).
    if let Some(menu) = &this.lib_menu {
        root = root.child(lib_menu_layer(this, menu, window, cx));
    }
    // 「新建文档库」 dialog.
    if let Some(dlg) = &this.new_lib {
        root = root.child(new_lib_dialog(this, dlg, window, cx));
    }
    // 删除文档库 confirmation dialog (centred card, like 新建文件夹).
    if let Some(idx) = this.delete_lib_confirm {
        root = root.child(delete_lib_dialog(this, idx, window, cx));
    }

    // 「新建文件夹 / 新建智能文件夹」 dialog (from the sidebar's folder-plus button).
    if let Some(dlg) = &this.new_folder {
        root = root.child(folder_dialog(this, dlg, window, cx));
    }

    // 文档库内搜索 dialog (clicking an inline `#tag` in the editor emits EditorEvent::Search).
    if let Some(dlg) = &this.search_dlg {
        root = root.child(search_dialog_layer(this, dlg, window, cx));
    }


    // 字体选择面板 (设置 › 外观 字体下拉框): searchable list of installed families, Quiet.md style.
    if let Some(target) = this.font_picker {
        root = root.child(font_picker_layer(this, target, window, cx));
    }
    // Windows / Linux: caption buttons (native hit-test areas) at the top-right, as Quiet.md does.
    if let Some(controls) = leaf_editor::ui::window_controls(window) {
        root = root.child(controls);
    }
    root
}

/* ═══════════════════════════ 文档库内搜索 dialog ═══════════════════════════ */

/// The search dialog Quiet.md opens on `EditorEvent::Search`: a centred card over a scrim with
/// the query field (prefilled `tag:…` when a tag was clicked) and the matching notes; click a
/// hit or press Enter to open it, Esc / click outside to close.
fn search_dialog_layer(this: &NotesApp, dlg: &SearchDlg, window: &mut Window, cx: &mut Context<NotesApp>) -> AnyElement {
    let vp = window.viewport_size();
    let (vw, vh) = (f32::from(vp.width), f32::from(vp.height));
    let q = dlg.input.read(cx).value().to_string();
    let results = if q.trim().is_empty() { Vec::new() } else { this.search_query(&q) };
    let shown = results.len().min(8);
    let list_h = if shown == 0 { 60.0 } else { 46.0 * shown as f32 + 8.0 };
    let (cw, ch) = (540.0_f32, 60.0 + 1.0 + list_h);
    let field_focused = input_focused(&dlg.input, window, cx);
    let left = ((vw - cw) / 2.0).max(6.0);
    let top = ((vh - ch) / 2.0).clamp(24.0, 140.0);

    let mut card = div()
        .id("search-dialog")
        .absolute()
        .left(px(left))
        .top(px(top))
        .w(px(cw))
        .h(px(ch))
        .rounded(px(14.))
        .bg(rgb(0xffffff))
        .shadow(vec![
            BoxShadow { color: ca(0x000000, 0.22), offset: point(px(0.), px(16.)), blur_radius: px(48.), spread_radius: px(0.), inset: false },
            BoxShadow { color: ca(0x000000, 0.10), offset: point(px(0.), px(2.)), blur_radius: px(8.), spread_radius: px(0.), inset: false },
        ])
        .overflow_hidden()
        // block hits below the card so a click inside the dialog never reaches the scrim
        .occlude()
        .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
            if ev.keystroke.key == "escape" {
                this.close_search_dialog(window, cx);
            }
        }));

    // Field: an inset rounded box that shows the amber focus ring while the field has focus.
    card = card.child(
        div().w_full().px(px(12.)).pt(px(10.)).pb(px(10.)).child(
            div()
                .h(px(40.))
                .w_full()
                .rounded(px(10.))
                .bg(rgb(0xffffff))
                .when(field_focused, |d| d.border_4().border_color(c(0xF3C670)))
                .when(!field_focused, |d| d.border_1().border_color(c(0xE4E4E6)))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.))
                .pl(px(12.))
                .pr(px(10.))
                .child(icon_svg_t(icons::SEARCH_SOLO, 18., 18., c(0x8E8E93)))
                .child(
                    div().flex_1().min_w(px(0.)).child(
                        Input::new(&dlg.input)
                            .id("search-dialog-input")
                            .appearance(false)
                            .bordered(false)
                            .h(px(28.))
                            .w_full()
                            .px(px(0.))
                            .text_size(px(15.0))
                            .text_color(c(INK)),
                    ),
                ),
        ),
    );
    card = card.child(div().h(px(1.)).w_full().bg(c(0xE8E8E8)));

    if shown == 0 {
        card = card.child(
            div()
                .h(px(60.))
                .w_full()
                .flex()
                .items_center()
                .justify_center()
                .ui(13.0, 400.0)
                .text_color(c(0x8E8E93))
                .child(if q.trim().is_empty() { "输入以搜索备忘录" } else { "未找到匹配的备忘录" }),
        );
    } else {
        let mut rows = div().flex().flex_col().w_full().py(px(4.));
        for (i, n) in results.iter().take(8).enumerate() {
            let id = n.id.clone();
            let tags = n.tags.join(" ");
            let sub = if tags.is_empty() { n.date.clone() } else { format!("{}  {}", n.date, tags) };
            rows = rows.child(
                div()
                    .id(("search-hit", i))
                    .h(px(46.))
                    .mx(px(6.))
                    .px(px(10.))
                    .rounded(px(8.))
                    .flex()
                    .flex_col()
                    .justify_center()
                    .cursor_pointer()
                    .hover(|h| h.bg(c(0xF3F3F4)))
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.search_dlg_open_note(&id, window, cx)))
                    .child(div().ui(13.5, 600.0).text_color(c(INK)).whitespace_nowrap().overflow_hidden().text_ellipsis().child(n.title.clone()))
                    .child(div().mt(px(1.)).ui(11.5, 400.0).text_color(c(0x7B7B80)).whitespace_nowrap().overflow_hidden().text_ellipsis().child(sub)),
            );
        }
        card = card.child(rows);
    }

    div()
        .absolute()
        .left(px(0.))
        .top(px(0.))
        .size_full()
        .child(
            div()
                .id("search-dialog-scrim")
                .absolute()
                .left(px(0.))
                .top(px(0.))
                .size_full()
                .bg(ca(0x000000, 0.22))
                .occlude()
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.close_search_dialog(window, cx))),
        )
        .child(card)
        .into_any_element()
}

/* ═══════════════════════════ sidebar context menu ═══════════════════════════ */

/// The context menu of a sidebar folder row. Regular folders get
/// 新建文件夹 · 排序方式 › · 按日期分组 ›; smart folders (built-in Python/Rust/Linux and user
/// smart folders) get 重新命名文件夹 · 删除文件夹 · 排序方式 › · 按日期分组 › · 编辑智能文件夹.
/// The two › items open fly-out submenus on hover.
fn ctx_menu_layer(this: &NotesApp, m: &crate::app::CtxMenu, window: &mut Window, cx: &mut Context<NotesApp>) -> AnyElement {
    let (vw, vh) = (f32::from(window.viewport_size().width), f32::from(window.viewport_size().height));
    let smart = match m.target {
        SidebarTarget::Builtin(f) => f.smart_id().is_some(),
        SidebarTarget::Extra(i) => this.extra_folders.get(i).is_some_and(|e| e.is_smart()),
    };
    // Built-in virtual views (iCloud 全部) have nothing to delete; 快速备忘录 / 备忘录 are real
    // folders and can be deleted (their notes go to the trash).
    let deletable = !matches!(m.target, SidebarTarget::Builtin(FolderId::All));
    let menu_w = if smart { 188.0 } else { 150.0 };
    let (n_items, n_seps, first_sep_rows) = if smart { (5, 2, 2) } else if deletable { (4, 1, 2) } else { (3, 1, 1) };
    // Renaming replaces the first 28px row with the field's 34px box (6px of margin round it).
    let menu_h = 10.0 + 28.0 * n_items as f32 + 9.0 * n_seps as f32 + if smart && m.renaming.is_some() { 6.0 } else { 0.0 };
    let mx = m.x.clamp(6.0, (vw - menu_w - 6.0).max(6.0));
    let my = m.y.clamp(6.0, (vh - menu_h - 6.0).max(6.0));
    // Where the two › rows sit (for the fly-out).
    let first_y = my + 5.0;
    let (sort_y, group_y) = (first_y + 28.0 * first_sep_rows as f32 + 9.0, first_y + 28.0 * (first_sep_rows + 1) as f32 + 9.0);

    let sep = || div().h(px(1.)).mx(px(6.)).my(px(4.)).bg(ca(0x000000, 0.09));
    let card = || {
        div()
            .absolute()
            .rounded(px(10.))
            .bg(ca(0xFAFAFA, 0.985))
            .shadow(vec![BoxShadow { color: ca(0x000000, 0.22), offset: point(px(0.), px(10.)), blur_radius: px(34.), spread_radius: px(0.), inset: false }])
            .p(px(5.))
            .flex()
            .flex_col()
    };

    let mut menu = card().id("ctx-menu").left(px(mx)).top(px(my)).w(px(menu_w));

    if smart {
        // First row: the inline rename field while 重新命名文件夹 is active, else the item.
        if let Some(input) = &m.renaming {
            let renaming_focused = input_focused(input, window, cx);
            // The field keeps a margin round it inside the menu card: the 4px amber focus ring
            // sits in its own 28px box, 3px clear of the card's edge and items.
            menu = menu.child(
                div().py(px(3.)).px(px(3.)).flex().items_center().child(
                    div().flex_1().min_w(px(0.)).h(px(28.)).rounded(px(8.)).bg(rgb(0xffffff))
                        .when(renaming_focused, |d| d.border_4().border_color(c(0xF3C670)))
                        .when(!renaming_focused, |d| d.border_1().border_color(c(0xE6E6E6)))
                        .px(px(7.)).flex().items_center().child(
                        Input::new(input)
                            .id("ctx-rename")
                            .appearance(false)
                            .bordered(false)
                            .h(px(20.))
                            .w_full()
                            .px(px(0.))
                            .text_size(px(13.0))
                            .text_color(c(INK)),
                    ),
                ),
            );
        } else {
            menu = menu.child(
                ctx_item(
                    "ctx-rename-start",
                    "重新命名文件夹".to_string(),
                    false,
                    cx.listener(|this, _: &ClickEvent, window, cx| this.ctx_begin_rename(window, cx)),
                )
                .on_hover(cx.listener(|this, hovered: &bool, _w, cx| if *hovered { this.ctx_clear_sub(cx); })),
            );
            menu = menu.child(
                ctx_item(
                    "ctx-delete",
                    "删除文件夹".to_string(),
                    false,
                    cx.listener(|this, _: &ClickEvent, window, cx| this.ctx_delete_folder(window, cx)),
                )
                .on_hover(cx.listener(|this, hovered: &bool, _w, cx| if *hovered { this.ctx_clear_sub(cx); })),
            );
        }
        menu = menu.child(sep());
        menu = menu.child(ctx_sub_item("ctx-sort", "排序方式", CtxSub::Sort, cx));
        menu = menu.child(ctx_sub_item("ctx-group", "按日期分组", CtxSub::Group, cx));
        menu = menu.child(sep());
        menu = menu.child(
            ctx_item(
                "ctx-edit-smart",
                "编辑智能文件夹".to_string(),
                false,
                cx.listener(|this, _: &ClickEvent, window, cx| this.ctx_edit_smart(window, cx)),
            )
            .on_hover(cx.listener(|this, hovered: &bool, _w, cx| if *hovered { this.ctx_clear_sub(cx); })),
        );
    } else {
        menu = menu.child(
            ctx_item(
                "ctx-new-folder",
                "新建文件夹".to_string(),
                false,
                cx.listener(|this, _: &ClickEvent, window, cx| this.ctx_new_folder(window, cx)),
            )
            .on_hover(cx.listener(|this, hovered: &bool, _w, cx| if *hovered { this.ctx_clear_sub(cx); })),
        );
        if deletable {
            menu = menu.child(
                ctx_item(
                    "ctx-delete",
                    "删除文件夹".to_string(),
                    false,
                    cx.listener(|this, _: &ClickEvent, window, cx| this.ctx_delete_folder(window, cx)),
                )
                .on_hover(cx.listener(|this, hovered: &bool, _w, cx| if *hovered { this.ctx_clear_sub(cx); })),
            );
        }
        menu = menu.child(sep());
        menu = menu.child(ctx_sub_item("ctx-sort", "排序方式", CtxSub::Sort, cx));
        menu = menu.child(ctx_sub_item("ctx-group", "按日期分组", CtxSub::Group, cx));
    }

    // The fly-out's rectangle (if open) — the backdrop must not treat clicks there as outside.
    let sub_rect: Option<(f32, f32, f32, f32)> = match (m.sub, m.renaming.is_none()) {
        (Some(sub), true) => {
            let sx = (mx + menu_w + 2.0).min((vw - 136.0 - 6.0).max(6.0));
            let sy = if sub == CtxSub::Sort { sort_y } else { group_y };
            let n = match sub {
                CtxSub::Sort => SortMode::ALL.len(),
                CtxSub::Group => GroupMode::ALL.len(),
            };
            Some((sx, sy, 136.0, 10.0 + 28.0 * n as f32))
        }
        _ => None,
    };
    let (bx0, by0, bx1, by1) = (mx - 4.0, my - 4.0, mx + menu_w + 4.0, my + menu_h + 4.0);
    let mut layer = div().absolute().left(px(0.)).top(px(0.)).size_full().child(
        div()
            .id("ctx-backdrop")
            .absolute()
            .left(px(0.))
            .top(px(0.))
            .size_full()
            .occlude()
            .on_click(cx.listener(move |this, ev: &ClickEvent, _w, cx| {
                let p = ev.position();
                let (px_, py_) = (f32::from(p.x), f32::from(p.y));
                let inside_main = px_ >= bx0 && px_ <= bx1 && py_ >= by0 && py_ <= by1;
                let inside_sub = sub_rect.is_some_and(|(sx, sy, sw, sh)| px_ >= sx - 2.0 && px_ <= sx + sw + 2.0 && py_ >= sy - 2.0 && py_ <= sy + sh + 2.0);
                if !inside_main && !inside_sub {
                    this.ctx_close(cx);
                }
            })),
    );
    layer = layer.child(menu);

    if let Some(sub) = m.sub {
        if m.renaming.is_none() {
            let sub_w = 136.0;
            let (sx, sy) = sub_rect.map(|(x, y, _, _)| (x, y)).unwrap_or((mx + menu_w + 2.0, sort_y));
            let mut sm = card().id("ctx-submenu").left(px(sx)).top(px(sy)).w(px(sub_w));
            match sub {
                CtxSub::Sort => {
                    for mode in SortMode::ALL {
                        sm = sm.child(ctx_check_item(
                            ("ctx-sort-opt", mode as usize),
                            mode.label().to_string(),
                            this.sort_mode == mode,
                            cx.listener(move |this, _: &ClickEvent, _w, cx| this.ctx_set_sort(mode, cx)),
                        ));
                    }
                }
                CtxSub::Group => {
                    for mode in GroupMode::ALL {
                        sm = sm.child(ctx_check_item(
                            ("ctx-group-opt", mode as usize),
                            mode.label().to_string(),
                            this.group_mode == mode,
                            cx.listener(move |this, _: &ClickEvent, _w, cx| this.ctx_set_group(mode, cx)),
                        ));
                    }
                }
            }
            layer = layer.child(sm);
        }
    }
    layer.into_any_element()
}

/// A context-menu row: 28px tall, radius 6, amber hover with white text.
fn ctx_item(id: &'static str, label: String, _arrow: bool, f: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Stateful<Div> {
    div()
        .id(id)
        .h(px(28.))
        .px(px(10.))
        .rounded(px(6.))
        .flex()
        .flex_row()
        .items_center()
        .ui(13.0, 400.0)
        .text_color(c(0x1D1D1D))
        .cursor_pointer()
        .hover(|s| s.bg(c(0xFAAB1F)).text_color(rgb(0xffffff)))
        .on_click(f)
        .child(label)
}

/// A context-menu row with a › that opens the fly-out (排序方式 / 按日期分组).
fn ctx_sub_item(id: &'static str, label: &'static str, sub: CtxSub, cx: &mut Context<NotesApp>) -> Stateful<Div> {
    div()
        .id(id)
        .h(px(28.))
        .px(px(10.))
        .rounded(px(6.))
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(10.))
        .ui(13.0, 400.0)
        .text_color(c(0x1D1D1D))
        .cursor_pointer()
        .hover(|s| s.bg(c(0xFAAB1F)).text_color(rgb(0xffffff)))
        .on_hover(cx.listener(move |this, hovered: &bool, _w, cx| {
            if *hovered {
                this.ctx_sub(sub, cx);
            }
        }))
        .on_click(cx.listener(move |this, _: &ClickEvent, _w, cx| this.ctx_sub(sub, cx)))
        .child(label)
        .child(div().ui(15.0, 500.0).child("›"))
}

/// A submenu option with a trailing ✓ when it is the current choice.
fn ctx_check_item(id: impl Into<ElementId>, label: String, checked: bool, f: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Stateful<Div> {
    div()
        .id(id)
        .h(px(28.))
        .px(px(10.))
        .rounded(px(6.))
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(10.))
        .ui(13.0, 400.0)
        .text_color(c(0x1D1D1D))
        .cursor_pointer()
        .hover(|s| s.bg(c(0xFAAB1F)).text_color(rgb(0xffffff)))
        .on_click(f)
        .child(label)
        .child(div().w(px(12.)).ui(13.0, 600.0).when(checked, |d| d.child("✓")))
}

/* ═══════════════════════════ note context menu ═══════════════════════════ */

/// Right-click menu of a note card in the list: 在新窗口中打开备忘录 · 在上层文件夹中显示 ──
/// 置顶（取消置顶）备忘录 · 锁定备忘录 ── 新建备忘录 · 复制备忘录 ── 共享备忘录 ── 标签 › ──
/// 移动到 › ── 删除. 标签 and 移动到 open fly-out submenus on hover.
fn note_menu_layer(this: &NotesApp, m: &crate::app::NoteMenu, window: &mut Window, cx: &mut Context<NotesApp>) -> AnyElement {
    let (vw, vh) = (f32::from(window.viewport_size().width), f32::from(window.viewport_size().height));
    let menu_w = 200.0;
    let menu_h = 10.0 + 28.0 * 10.0 + 9.0 * 6.0;
    let mx = m.x.clamp(6.0, (vw - menu_w - 6.0).max(6.0));
    let my = m.y.clamp(6.0, (vh - menu_h - 6.0).max(6.0));
    let id_owned = m.note_id.clone();
    let note_id = id_owned.as_str();
    let pinned = this.is_pinned(note_id);

    let sep = || div().h(px(1.)).mx(px(6.)).my(px(4.)).bg(ca(0x000000, 0.09));
    let card = || {
        div()
            .absolute()
            .rounded(px(10.))
            .bg(ca(0xFAFAFA, 0.985))
            .shadow(vec![BoxShadow { color: ca(0x000000, 0.22), offset: point(px(0.), px(10.)), blur_radius: px(34.), spread_radius: px(0.), inset: false }])
            .p(px(5.))
            .flex()
            .flex_col()
    };
    let clear_on_hover = |d: Stateful<Div>, cx: &mut Context<NotesApp>| -> Stateful<Div> {
        d.on_hover(cx.listener(|this, hovered: &bool, _w, cx| {
            if *hovered {
                this.note_menu_clear_sub(cx);
            }
        }))
    };

    // Row offsets from the menu top (5px padding, 28px rows, 9px separators).
    let rel_tags = 5.0 + 28.0 * 7.0 + 9.0 * 4.0; // 237
    let rel_move = 5.0 + 28.0 * 8.0 + 9.0 * 5.0; // 274

    let mut menu = card().id("note-menu").left(px(mx)).top(px(my)).w(px(menu_w));
    menu = menu.child(clear_on_hover(note_menu_item(
        "nm-open-window",
        "在新窗口中打开备忘录".to_string(),
        Some(icons::SHARE),
        false,
        cx.listener(|this, _: &ClickEvent, window, cx| {
            let _ = window;
            let Some(id) = this.note_menu.as_ref().map(|m| m.note_id.clone()) else { return };
            this.note_menu = None;
            this.select_note(&id, window, cx);
        }),
    ), cx));
    menu = menu.child(clear_on_hover(note_menu_item(
        "nm-reveal",
        "在上层文件夹中显示".to_string(),
        None,
        false,
        cx.listener(|this, _: &ClickEvent, window, cx| {
            if let Some(id) = this.note_menu.as_ref().map(|m| m.note_id.clone()) {
                this.note_menu_reveal(&id, window, cx);
            }
        }),
    ), cx));
    menu = menu.child(sep());
    menu = menu.child(clear_on_hover(note_menu_item(
        "nm-pin",
        if pinned { "取消置顶备忘录".to_string() } else { "置顶备忘录".to_string() },
        None,
        false,
        cx.listener(|this, _: &ClickEvent, _w, cx| {
            if let Some(id) = this.note_menu.as_ref().map(|m| m.note_id.clone()) {
                this.note_menu_pin(&id, cx);
            }
        }),
    ), cx));
    menu = menu.child(clear_on_hover(note_menu_item(
        "nm-lock",
        "锁定备忘录".to_string(),
        None,
        false,
        cx.listener(|this, _: &ClickEvent, _w, cx| this.note_menu_close(cx)),
    ), cx));
    menu = menu.child(sep());
    menu = menu.child(clear_on_hover(note_menu_item(
        "nm-new",
        "新建备忘录".to_string(),
        None,
        false,
        cx.listener(|this, _: &ClickEvent, window, cx| this.note_menu_new(window, cx)),
    ), cx));
    menu = menu.child(clear_on_hover(note_menu_item(
        "nm-duplicate",
        "复制备忘录".to_string(),
        None,
        false,
        cx.listener(|this, _: &ClickEvent, window, cx| {
            if let Some(id) = this.note_menu.as_ref().map(|m| m.note_id.clone()) {
                this.note_menu_duplicate(&id, window, cx);
            }
        }),
    ), cx));
    menu = menu.child(sep());
    menu = menu.child(clear_on_hover(note_menu_item(
        "nm-share",
        "共享备忘录".to_string(),
        Some(icons::SHARE),
        false,
        cx.listener(|this, ev: &ClickEvent, window, cx| {
            let id = this.note_menu.as_ref().map(|m| m.note_id.clone());
            let p = ev.position();
            let ids = id.as_ref().map(|id| this.batch_ids(id)).unwrap_or_default();
            this.note_menu_close(cx);
            if !ids.is_empty() {
                this.share_notes(&ids, Some((f32::from(p.x), f32::from(p.y))), window, cx);
            }
        }),
    ), cx));
    menu = menu.child(sep());
    menu = menu.child(
        note_menu_sub_item("nm-tags", "标签", NoteSub::Tags, cx).on_hover(cx.listener(|this, hovered: &bool, _w, cx| {
            if *hovered {
                this.note_menu_sub(NoteSub::Tags, cx);
            }
        })),
    );
    menu = menu.child(sep());
    menu = menu.child(
        note_menu_sub_item("nm-move", "移动到", NoteSub::Move, cx).on_hover(cx.listener(|this, hovered: &bool, _w, cx| {
            if *hovered {
                this.note_menu_sub(NoteSub::Move, cx);
            }
        })),
    );
    menu = menu.child(sep());
    menu = menu.child(clear_on_hover(note_menu_item(
        "nm-delete",
        "删除".to_string(),
        None,
        false,
        cx.listener(|this, _: &ClickEvent, window, cx| {
            if let Some(id) = this.note_menu.as_ref().map(|m| m.note_id.clone()) {
                this.note_menu_delete(&id, window, cx);
            }
        }),
    ), cx));

    // Fly-out sizes (for the backdrop hit test and placement).
    let sub_w = 160.0;
    let tags: Vec<String> = crate::data::ordered_tags(this.notes.iter());
    let note_tags: Vec<String> = this.notes.iter().find(|n| n.id == note_id).map(|n| n.tags.clone()).unwrap_or_default();
    let moves: Vec<(String, String)> = {
        let mut v: Vec<(String, String)> = vec![
            ("快速备忘录".into(), "快速备忘录".into()),
            ("iCloud/备忘录".into(), "备忘录".into()),
            ("QQ/备忘录".into(), "QQ 备忘录".into()),
        ];
        for e in this.extra_folders.iter().filter(|e| !e.is_smart()) {
            v.push((e.dir_path().to_string(), e.name.clone()));
        }
        v
    };
    let sub_rect: Option<(f32, f32, f32, f32)> = m.sub.map(|sub| {
        let sx = (mx + menu_w + 2.0).min((vw - sub_w - 6.0).max(6.0));
        let sy = if sub == NoteSub::Tags { my + rel_tags } else { my + rel_move };
        let n = match sub {
            NoteSub::Tags => tags.len().max(1),
            NoteSub::Move => moves.len(),
        };
        (sx, sy, sub_w, 10.0 + 28.0 * n as f32)
    });
    let (bx0, by0, bx1, by1) = (mx - 4.0, my - 4.0, mx + menu_w + 4.0, my + menu_h + 4.0);
    let mut layer = div().absolute().left(px(0.)).top(px(0.)).size_full().child(
        div()
            .id("note-menu-backdrop")
            .absolute()
            .left(px(0.))
            .top(px(0.))
            .size_full()
            .occlude()
            .on_click(cx.listener(move |this, ev: &ClickEvent, _w, cx| {
                let p = ev.position();
                let (px_, py_) = (f32::from(p.x), f32::from(p.y));
                let in_main = px_ >= bx0 && px_ <= bx1 && py_ >= by0 && py_ <= by1;
                let in_sub = sub_rect.is_some_and(|(sx, sy, sw, sh)| px_ >= sx - 2.0 && px_ <= sx + sw + 2.0 && py_ >= sy - 2.0 && py_ <= sy + sh + 2.0);
                if !in_main && !in_sub {
                    this.note_menu_close(cx);
                }
            })),
    );
    layer = layer.child(menu);

    if let Some((sx, sy, _, _)) = sub_rect {
        let sub = m.sub.unwrap_or(NoteSub::Tags);
        let mut sm = card().id("note-submenu").left(px(sx)).top(px(sy)).w(px(sub_w));
        match sub {
            NoteSub::Tags => {
                if tags.is_empty() {
                    sm = sm.child(div().h(px(28.)).px(px(10.)).flex().items_center().ui(13.0, 400.0).text_color(c(SIDE_COUNT)).child("暂无标签"));
                }
                for (ti, tag) in tags.iter().enumerate() {
                    let checked = note_tags.iter().any(|t| t.eq_ignore_ascii_case(tag));
                    let id = id_owned.clone();
                    let tg = tag.clone();
                    sm = sm.child(ctx_check_item(
                        ("nm-tag", ti),
                        tag.clone(),
                        checked,
                        cx.listener(move |this, _: &ClickEvent, window, cx| this.note_menu_toggle_tag(&id, &tg, window, cx)),
                    ));
                }
            }
            NoteSub::Move => {
                let cur_dir = this.notes.iter().find(|n| n.id == note_id).map(|n| n.dir.clone()).unwrap_or_default();
                for (i, (dir, label)) in moves.iter().enumerate() {
                    let checked = cur_dir == *dir;
                    let id = id_owned.clone();
                    let d = dir.clone();
                    sm = sm.child(ctx_check_item(
                        ("nm-move", i),
                        label.clone(),
                        checked,
                        cx.listener(move |this, _: &ClickEvent, window, cx| this.note_menu_move(&id, &d, window, cx)),
                    ));
                }
            }
        }
        layer = layer.child(sm);
    }
    layer.into_any_element()
}

/// A row of the note context menu: optional leading 16px icon, 28px tall, amber hover.
fn note_menu_item(id: &'static str, label: String, icon: Option<&'static str>, arrow: bool, f: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Stateful<Div> {
    let mut row = div()
        .id(id)
        .h(px(28.))
        .px(px(10.))
        .rounded(px(6.))
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(6.))
        .ui(13.0, 400.0)
        .text_color(c(0x1D1D1D))
        .cursor_pointer()
        .hover(|s| s.bg(c(0xFAAB1F)).text_color(rgb(0xffffff)))
        .on_click(f);
    let mut left = div().flex().flex_row().items_center().gap(px(6.));
    if let Some(data) = icon {
        left = left.child(icon_svg_t(data, 15., 15., c(0x1D1D1D)));
    }
    left = left.child(label);
    row = row.child(left);
    if arrow {
        row = row.child(div().ui(15.0, 500.0).child("›"));
    }
    row
}

/// 标签 › / 移动到 › rows of the note context menu.
fn note_menu_sub_item(id: &'static str, label: &'static str, _sub: NoteSub, cx: &mut Context<NotesApp>) -> Stateful<Div> {
    div()
        .id(id)
        .h(px(28.))
        .px(px(10.))
        .rounded(px(6.))
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(10.))
        .ui(13.0, 400.0)
        .text_color(c(0x1D1D1D))
        .cursor_pointer()
        .hover(|s| s.bg(c(0xFAAB1F)).text_color(rgb(0xffffff)))
        .on_click(cx.listener(move |this, _: &ClickEvent, _w, cx| this.note_menu_clear_sub(cx)))
        .child(label)
        .child(div().ui(15.0, 500.0).child("›"))
}

/* ═══════════════════════════ 新建文件夹 dialog ═══════════════════════════ */

/// The dialog: a 30% dim over the window and the white card. Plain mode is 400×207; checked as
/// 制作智能文件夹 it becomes the 686-wide filter builder — 42px per condition row between the
/// 「包含匹配下列…」 line (y 187) and the buttons.
/// The 文档库 heading's context menu: 新建文档库…, 移出侧边栏, 删除文档库 (a second-level
/// confirmation fly-out: 取消 / 删除), and 恢复已移出的文档库 when something is hidden.
fn lib_menu_layer(this: &NotesApp, m: &crate::app::LibMenu, window: &mut Window, cx: &mut Context<NotesApp>) -> AnyElement {
    let (vw, vh) = (f32::from(window.viewport_size().width), f32::from(window.viewport_size().height));
    let Some(lib) = this.libraries.get(m.idx) else { return div().into_any_element() };
    let is_icloud = lib.is_icloud();
    let hidden_count = this.libraries.iter().filter(|l| l.hidden).count();
    let has_restore = hidden_count > 0;
    let rows_n = 4 + if has_restore { 1 } else { 0 };
    let menu_w = 208.0_f32;
    let menu_h = 10.0 + 28.0 * rows_n as f32;
    let mx = m.x.clamp(6.0, (vw - menu_w - 6.0).max(6.0));
    let my = m.y.clamp(6.0, (vh - menu_h - 6.0).max(6.0));
    let card_shadow = || vec![BoxShadow { color: ca(0x000000, 0.22), offset: point(px(0.), px(10.)), blur_radius: px(34.), spread_radius: px(0.), inset: false }];
    let item = |id: SharedString, label: String, danger: bool| {
        div()
            .id(id)
            .h(px(28.))
            .px(px(10.))
            .rounded(px(6.))
            .flex()
            .items_center()
            .ui(13.0, 400.0)
            .text_color(c(if danger { 0xFF3B30 } else { 0x1D1D1D }))
            .cursor_pointer()
            .hover(move |s| s.bg(c(if danger { 0xFF3B30 } else { 0x0A7AFF })).text_color(rgb(0xffffff)))
            .child(label)
    };
    let mut menu = div()
        .id("lib-menu")
        .absolute()
        .left(px(mx))
        .top(px(my))
        .w(px(menu_w))
        .rounded(px(10.))
        .bg(ca(0xFAFAFA, 0.985))
        .shadow(card_shadow())
        .p(px(5.))
        .flex()
        .flex_col()
        .child(item("lib-menu-new".into(), "新建文档库…".to_string(), false).on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.open_new_lib_dialog(window, cx))));
    let folder_idx = m.idx;
    menu = menu.child(item("lib-menu-newfolder".into(), "新建文件夹".to_string(), false).on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.new_folder_in_lib(folder_idx, window, cx))));
    let hide_idx = m.idx;
    menu = menu.child(item("lib-menu-hide".into(), "移出侧边栏".to_string(), false).on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.hide_library(hide_idx, window, cx))));
    let del_idx = m.idx;
    menu = menu.child(
        item("lib-menu-delete".into(), "删除文档库…".to_string(), true).on_click(cx.listener(move |this, _: &ClickEvent, _w, cx| this.ask_delete_library(del_idx, cx))),
    );
    if has_restore {
        menu = menu.child(item("lib-menu-restore".into(), "恢复已移出的文档库 ›".to_string(), false).on_click(cx.listener(|this, _: &ClickEvent, _w, cx| {
            if let Some(menu) = &mut this.lib_menu {
                menu.restore = true;
                menu.confirm = false;
            }
            cx.notify();
        })));
    }

    // The second-level fly-out: confirmation for 删除文档库, or the hidden libraries to restore.
    let fly_w = 250.0_f32;
    let fx = if mx + menu_w + 6.0 + fly_w <= vw - 6.0 { mx + menu_w + 4.0 } else { (mx - fly_w - 4.0).max(6.0) };
    let mut fly: Option<AnyElement> = None;
    if m.confirm {
        let n = this.count_lib(lib);
        let mut f = div()
            .id("lib-confirm")
            .absolute()
            .left(px(fx))
            .top(px(my + 5.0 + 84.0))
            .w(px(fly_w))
            .rounded(px(10.))
            .bg(ca(0xFAFAFA, 0.985))
            .shadow(card_shadow())
            .p(px(12.))
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(div().ui(13.0, 600.0).text_color(c(INK)).child(format!("删除文档库「{}」？", lib.name)))
            .child(div().ui(12.0, 400.0).text_color(c(SECOND)).child(if n > 0 {
                format!("其中的 {n} 篇备忘录会移到回收站，文档库文件夹会被删除。删除后无法从侧边栏恢复。")
            } else {
                "文档库文件夹会被删除，删除后无法从侧边栏恢复。".to_string()
            }));
        let idx = m.idx;
        f = f.child(
            div()
                .flex()
                .justify_end()
                .gap(px(8.))
                .child(
                    div().id("lib-confirm-cancel").h(px(26.)).px(px(12.)).rounded(px(7.)).bg(c(0xE7E7E7)).flex().items_center().cursor_pointer().hover(|s| s.bg(c(0xDDDDDD)))
                        .child(div().ui(13.0, 600.0).text_color(c(INK)).child("取消"))
                        .on_click(cx.listener(|this, _: &ClickEvent, _w, cx| {
                            if let Some(menu) = &mut this.lib_menu { menu.confirm = false; }
                            cx.notify();
                        })),
                )
                .child(
                    div().id("lib-confirm-delete").h(px(26.)).px(px(12.)).rounded(px(7.)).bg(c(0xFF3B30)).flex().items_center().cursor_pointer().hover(|s| s.opacity(0.85))
                        .child(div().ui(13.0, 600.0).text_color(rgb(0xffffff)).child("删除"))
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.delete_library(idx, window, cx))),
                ),
        );
        fly = Some(f.into_any_element());
    } else if m.restore && has_restore {
        let mut list = div().flex().flex_col().child(div().px(px(6.)).pb(px(4.)).ui(11.5, 600.0).text_color(c(SIDE_HDR)).child("已移出的文档库"));
        for (i, l) in this.libraries.iter().enumerate() {
            if !l.hidden {
                continue;
            }
            list = list.child(
                div().id(("lib-restore-row", i)).h(px(28.)).px(px(8.)).rounded(px(6.)).flex().items_center().cursor_pointer().ui(13.0, 400.0).text_color(c(INK)).hover(|s| s.bg(c(0xEDEDEF)))
                    .child(l.name.clone())
                    .on_click(cx.listener(move |this, _: &ClickEvent, _w, cx| this.restore_library(i, cx))),
            );
        }
        fly = Some(
            div()
                .id("lib-restore-fly")
                .absolute()
                .left(px(fx))
                .top(px(my + 5.0 + 28.0))
                .w(px(fly_w.min(180.)))
                .rounded(px(10.))
                .bg(ca(0xFAFAFA, 0.985))
                .shadow(card_shadow())
                .p(px(5.))
                .flex()
                .flex_col()
                .on_mouse_down(MouseButton::Left, cx_stop())
                .child(list)
                .into_any_element(),
        );
    }

    // The backdrop closes the menu, but a click on the menu (or its fly-out) itself must not:
    // both receive the click, so ignore the ones inside their rectangles.
    let (bx0, by0, bx1, by1) = (mx - 4.0, my - 4.0, mx + menu_w + 4.0, my + menu_h + 4.0);
    let fly_rect: Option<(f32, f32)> = if m.confirm && !is_icloud { Some((fx, fly_w + 4.0)) } else if m.restore && has_restore { Some((fx, 190.0)) } else { None };
    let (ftop, fh) = (if m.confirm && !is_icloud { my + 5.0 + 84.0 } else { my + 5.0 + 28.0 }, if m.confirm && !is_icloud { 120.0 } else { 220.0 });
    let mut layer = div()
        .absolute()
        .left(px(0.))
        .top(px(0.))
        .size_full()
        .child(
            div()
                .id("lib-menu-backdrop")
                .absolute()
                .left(px(0.))
                .top(px(0.))
                .size_full()
                .occlude()
                .on_click(cx.listener(move |this, ev: &ClickEvent, _w, cx| {
                    let p = ev.position();
                    let (px_, py_) = (f32::from(p.x), f32::from(p.y));
                    let in_main = px_ >= bx0 && px_ <= bx1 && py_ >= by0 && py_ <= by1;
                    let in_fly = fly_rect.is_some_and(|(x, w)| px_ >= x - 2.0 && px_ <= x + w && py_ >= ftop - 4.0 && py_ <= ftop + fh);
                    if !in_main && !in_fly {
                        this.lib_menu_close(cx);
                    }
                })),
        )
        .child(menu);
    if let Some(f) = fly {
        layer = layer.child(f);
    }
    layer.into_any_element()
}

/// 「新建文档库」: the 新建文件夹 sheet's 400-wide look with one name field and 取消 / 好.
fn new_lib_dialog(this: &NotesApp, dlg: &crate::app::NewLibDlg, window: &mut Window, cx: &mut Context<NotesApp>) -> AnyElement {
    let vp = window.viewport_size();
    let (vw, vh) = (f32::from(vp.width), f32::from(vp.height));
    let (dw, dh) = (400.0_f32, 207.0_f32);
    let (left, top) = (((vw - dw) / 2.0).max(0.0), ((vh - dh) / 2.0).max(0.0));
    let focused = input_focused(&dlg.input, window, cx);
    let can = !dlg.input.read(cx).value().trim().is_empty();
    div()
        .id("new-lib-dialog-layer")
        .absolute()
        .left(px(0.))
        .top(px(0.))
        .size_full()
        .child(
            div()
                .id("new-lib-scrim")
                .absolute()
                .left(px(0.))
                .top(px(0.))
                .size_full()
                .bg(ca(0x000000, 0.30))
                .occlude()
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.close_new_lib_dialog(window, cx))),
        )
        .child(
            div()
                .id("new-lib-dialog")
                .absolute()
                .left(px(left))
                .top(px(top))
                .w(px(dw))
                .h(px(dh))
                .rounded(px(12.))
                .bg(rgb(0xffffff))
                .shadow(vec![
                    BoxShadow { color: ca(0x000000, 0.20), offset: point(px(0.), px(14.)), blur_radius: px(44.), spread_radius: px(0.), inset: false },
                    BoxShadow { color: ca(0x000000, 0.10), offset: point(px(0.), px(2.)), blur_radius: px(8.), spread_radius: px(0.), inset: false },
                ])
                .occlude()
                .on_mouse_down(MouseButton::Left, cx_stop())
                .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                    if ev.keystroke.key == "escape" {
                        this.close_new_lib_dialog(window, cx);
                    }
                }))
                .child(div().absolute().left(px(20.)).top(px(18.)).ui(13.0, 700.0).text_color(c(INK)).child("新建文档库"))
                .child(div().absolute().left(px(20.)).top(px(58.)).ui(13.0, 400.0).text_color(c(INK)).child("名称："))
                .child(
                    div()
                        .absolute()
                        .left(px(62.))
                        .top(px(53.))
                        .w(px(321.))
                        .h(px(30.))
                        .rounded(px(10.))
                        .bg(rgb(0xffffff))
                        .when(focused, |d| d.border_4().border_color(c(0xF3C670)))
                        .when(!focused, |d| d.border_1().border_color(c(0xE4E4E6)))
                        .flex()
                        .items_center()
                        .child(
                            div().flex_1().min_w(px(0.)).ml(px(4.)).child(
                                Input::new(&dlg.input)
                                    .id("new-lib-name")
                                    .appearance(false)
                                    .bordered(false)
                                    .font(ui_font(600.0))
                                    .h(px(24.))
                                    .w_full()
                                    .px(px(0.))
                                    .text_size(px(13.5))
                                    .text_color(c(INK)),
                            ),
                        ),
                )
                .child(div().absolute().left(px(20.)).right(px(20.)).top(px(145.)).h(px(1.)).bg(c(0xDFDFDF)))
                .child(dlg_button("new-lib-cancel", 212., 163., "取消", false, true, cx.listener(|this, _: &ClickEvent, window, cx| this.close_new_lib_dialog(window, cx))))
                .child(dlg_button("new-lib-ok", 300., 163., "好", can, can, cx.listener(|this, _: &ClickEvent, window, cx| {
                    if !this.new_lib.as_ref().is_some_and(|d| d.input.read(cx).value().trim().is_empty()) {
                        this.confirm_new_library(window, cx);
                    }
                }))),
        )
        .into_any_element()
}

/// 删除文档库 confirmation: a centred card in the 新建文件夹 dialog's style — title, the
/// consequence spelt out, and 取消 / 删除 (red) buttons at the lower right.
fn delete_lib_dialog(this: &NotesApp, idx: usize, window: &mut Window, cx: &mut Context<NotesApp>) -> AnyElement {
    let Some(lib) = this.libraries.get(idx) else { return div().into_any_element() };
    let n = this.count_lib(lib);
    let (vw, vh) = (f32::from(window.viewport_size().width), f32::from(window.viewport_size().height));
    let (dw, dh) = (400.0_f32, 207.0_f32);
    let (left, top) = (((vw - dw) / 2.0).max(0.0), ((vh - dh) / 2.0).max(0.0));
    let message = if n > 0 {
        format!("确定要删除文档库「{}」吗？其中的 {n} 篇备忘录会移到回收站，文档库文件夹会被删除，删除后无法从侧边栏恢复。", lib.name)
    } else {
        format!("确定要删除文档库「{}」吗？文档库文件夹会被删除，删除后无法从侧边栏恢复。", lib.name)
    };
    div()
        .id("delete-lib-layer")
        .absolute()
        .left(px(0.))
        .top(px(0.))
        .size_full()
        .child(
            div()
                .id("delete-lib-scrim")
                .absolute()
                .left(px(0.))
                .top(px(0.))
                .size_full()
                .bg(ca(0x000000, 0.30))
                .occlude()
                .on_click(cx.listener(|this, _: &ClickEvent, _w, cx| this.cancel_delete_library(cx))),
        )
        .child(
            div()
                .id("delete-lib-dialog")
                .absolute()
                .left(px(left))
                .top(px(top))
                .w(px(dw))
                .h(px(dh))
                .rounded(px(12.))
                .bg(rgb(0xffffff))
                .shadow(vec![
                    BoxShadow { color: ca(0x000000, 0.20), offset: point(px(0.), px(14.)), blur_radius: px(44.), spread_radius: px(0.), inset: false },
                    BoxShadow { color: ca(0x000000, 0.10), offset: point(px(0.), px(2.)), blur_radius: px(8.), spread_radius: px(0.), inset: false },
                ])
                .occlude()
                .on_mouse_down(MouseButton::Left, cx_stop())
                .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _w, cx| {
                    if ev.keystroke.key == "escape" {
                        this.cancel_delete_library(cx);
                    }
                }))
                .child(div().absolute().left(px(20.)).top(px(18.)).ui(13.0, 700.0).text_color(c(INK)).child("删除文档库"))
                .child(
                    div()
                        .absolute()
                        .left(px(20.))
                        .top(px(53.))
                        .w(px(360.))
                        .ui(13.0, 400.0)
                        .line_height(px(20.0))
                        .text_color(c(INK))
                        .child(message),
                )
                .child(div().absolute().left(px(20.)).right(px(20.)).top(px(145.)).h(px(1.)).bg(c(0xDFDFDF)))
                .child(dlg_button("delete-lib-cancel", 212., 163., "取消", false, true, cx.listener(|this, _: &ClickEvent, _w, cx| this.cancel_delete_library(cx))))
                .child(
                    div()
                        .id("delete-lib-ok")
                        .absolute()
                        .left(px(300.))
                        .top(px(163.))
                        .w(px(80.))
                        .h(px(24.))
                        .rounded(px(7.))
                        .bg(c(0xFF3B30))
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .hover(|h| h.opacity(0.88))
                        .child(div().ui(13.0, 700.0).text_color(rgb(0xffffff)).mt(px(1.8)).child("删除"))
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.confirm_delete_library(window, cx))),
                ),
        )
        .into_any_element()
}

fn folder_dialog(this: &NotesApp, dlg: &NewFolderDlg, window: &mut Window, cx: &mut Context<NotesApp>) -> AnyElement {
    let vp = window.viewport_size();
    let (vw, vh) = (f32::from(vp.width), f32::from(vp.height));
    let n_rows = if dlg.smart { dlg.rows.len() } else { 0 };
    let (dw, dh) = if dlg.smart { (686.0_f32, 187.0 + 42.0 * n_rows as f32 + 66.0) } else { (400.0_f32, 207.0_f32) };
    let (left, top) = (((vw - dw) / 2.0).max(0.0), ((vh - dh) / 2.0).max(0.0));

    let mut card = div()
        .id("folder-dialog")
        .absolute()
        .left(px(left))
        .top(px(top))
        .w(px(dw))
        .h(px(dh))
        .rounded(px(12.))
        .bg(rgb(0xffffff))
        .shadow(vec![
            BoxShadow { color: ca(0x000000, 0.20), offset: point(px(0.), px(14.)), blur_radius: px(44.), spread_radius: px(0.), inset: false },
            BoxShadow { color: ca(0x000000, 0.10), offset: point(px(0.), px(2.)), blur_radius: px(8.), spread_radius: px(0.), inset: false },
        ])
        .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _w, cx| {
            if ev.keystroke.key == "escape" {
                this.close_new_folder_dialog(cx);
            }
        }));

    // Title
    card = card.child(
        div()
            .absolute()
            .left(px(20.))
            .top(px(if dlg.smart { 19. } else { 18. }))
            .ui(13.0, 700.0)
            .text_color(c(INK))
            .child(if dlg.smart { "新建智能文件夹" } else { "新建文件夹" }),
    );
    // 名称：
    card = card.child(div().absolute().left(px(20.)).top(px(58.)).ui(13.0, 400.0).text_color(c(INK)).child("名称："));
    // Name field with its amber focus ring (wider in the smart sheet)
    let (fx, fy, fw) = if dlg.smart { (63.0, 54.0, 605.0) } else { (62.0, 53.0, 321.0) };
    let name_focused = input_focused(&dlg.input, window, cx);
    card = card.child(
        div()
            .absolute()
            .left(px(fx))
            .top(px(fy))
            .w(px(fw))
            .h(px(30.))
            .rounded(px(10.))
            .bg(rgb(0xffffff))
            .when(name_focused, |d| d.border_4().border_color(c(0xF3C670)))
            .when(!name_focused, |d| d.border_1().border_color(c(0xE4E4E6)))
            .flex()
            .items_center()
            .child(
                div().flex_1().min_w(px(0.)).ml(px(4.)).child(
                    Input::new(&dlg.input)
                        .id("folder-name")
                        .appearance(false)
                        .bordered(false)
                        .font(ui_font(600.0))
                        .h(px(24.))
                        .w_full()
                        .px(px(0.))
                        .text_size(px(13.5))
                        .text_color(c(INK)),
                ),
            ),
    );
    // 制作智能文件夹 checkbox
    card = card.child(
        div()
            .id("folder-smart")
            .absolute()
            .left(px(20.))
            .top(px(97.))
            .size(px(18.))
            .rounded(px(5.))
            .bg(c(if dlg.smart { 0xF2A61E } else { 0xE0E0E0 }))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.toggle_new_folder_smart(window, cx)))
            .when(dlg.smart, |d| d.child(icon_svg(icons::CHECK_MARK, 12., 12.))),
    );
    card = card.child(div().absolute().left(px(42.)).top(px(94.)).ui(13.0, 500.0).text_color(c(INK)).child("制作智能文件夹"));
    card = card.child(div().absolute().left(px(41.)).top(px(112.)).ui(12.0, 400.0).text_color(c(0x6E6E73)).child("使用标签和其他过滤方式整理。"));

    if dlg.smart {
        // 包含匹配下列 [全部 ⇕] 过滤条件的备忘录：
        card = card.child(div().absolute().left(px(21.)).top(px(148.)).ui(13.0, 400.0).text_color(c(INK)).child("包含匹配下列"));
        card = card.child(dlg_pill(
            "dlg-match",
            107.,
            147.,
            74.,
            if dlg.match_all { "全部" } else { "任意" },
            cx.listener(|this, _: &ClickEvent, _w, cx| this.dlg_toggle_menu(DlgMenu::MatchAll, cx)),
        ));
        card = card.child(div().absolute().left(px(190.)).top(px(148.)).ui(13.0, 400.0).text_color(c(INK)).child("过滤条件的备忘录："));

        // Condition rows — one reusable component per row, whatever the property type.
        for (i, row) in dlg.rows.iter().enumerate() {
            card = card.child(dlg_filter_row(i, row, window, cx));
        }
        let last_y = 187.0 + 42.0 * n_rows as f32;
        card = card.child(div().absolute().left(px(21.)).right(px(21.)).top(px(last_y)).h(px(1.)).bg(c(0xDFDFDF)));

        // Buttons: both light grey in the smart sheet; 好 turns amber once a 标签 condition has
        // something to match.
        let by = last_y + 21.0;
        let can = this.dlg_can_confirm();
        let ok_left = dw - 21.0 - 80.0;
        let cancel_left = ok_left - 8.0 - 80.0;
        card = card.child(dlg_button("folder-cancel", cancel_left, by, "取消", false, true, cx.listener(|this, _: &ClickEvent, _w, cx| this.close_new_folder_dialog(cx))));
        card = card.child(dlg_button(
            "folder-ok",
            ok_left,
            by,
            "好",
            can,
            can,
            cx.listener(|this, _: &ClickEvent, window, cx| {
                if this.dlg_can_confirm() {
                    this.confirm_new_folder(window, cx);
                }
            }),
        ));

        // An open drop-down: a click-away layer, then the menu under its pill.
        if let Some(menu) = dlg.menu {
            card = card.child(
                div()
                    .id("dlg-menu-backdrop")
                    .absolute()
                    .left(px(0.))
                    .top(px(0.))
                    .size_full()
                    .occlude()
                    .on_click(cx.listener(|this, _: &ClickEvent, _w, cx| this.dlg_close_menu(cx))),
            );
            let (mx, my, mw, items): (f32, f32, f32, Vec<(String, bool, Box<dyn Fn(&ClickEvent, &mut Window, &mut App)>)>) = match menu {
                DlgMenu::MatchAll => (
                    107.,
                    175.,
                    74.,
                    vec![
                        ("全部".to_string(), dlg.match_all, Box::new(cx.listener(|this, _: &ClickEvent, _w, cx| this.dlg_set_match_all(true, cx))) as Box<dyn Fn(&ClickEvent, &mut Window, &mut App)>),
                        ("任意".to_string(), !dlg.match_all, Box::new(cx.listener(|this, _: &ClickEvent, _w, cx| this.dlg_set_match_all(false, cx)))),
                    ],
                ),
                DlgMenu::RowField(i) => {
                    let hy = 187.0 + 42.0 * i as f32;
                    let cur = dlg.rows.get(i).map(|r| r.key.clone()).unwrap_or_default();
                    let items = this
                        .library_props()
                        .into_iter()
                        .map(|(key, kind)| {
                            let checked = cur == key;
                            let k = key.clone();
                            let handler: Box<dyn Fn(&ClickEvent, &mut Window, &mut App)> =
                                Box::new(cx.listener(move |this, _: &ClickEvent, window, cx| this.dlg_set_field(i, k.clone(), kind, window, cx)));
                            (key, checked, handler)
                        })
                        .collect();
                    (21., hy + 39., 113., items)
                }
                DlgMenu::RowOp(i) => {
                    let hy = 187.0 + 42.0 * i as f32;
                    let (kind, cur_op) = match dlg.rows.get(i) {
                        Some(r) => (r.kind, r.op.clone()),
                        None => (crate::data::PropKind::Text, String::new()),
                    };
                    let items = op_options(kind)
                        .iter()
                        .map(|(id, label)| {
                            let checked = cur_op == *id;
                            let handler: Box<dyn Fn(&ClickEvent, &mut Window, &mut App)> =
                                Box::new(cx.listener(move |this, _: &ClickEvent, _w, cx| this.dlg_set_op(i, id, cx)));
                            (label.to_string(), checked, handler)
                        })
                        .collect();
                    (142., hy + 39., op_pill_w(kind), items)
                }
            };
            let mut popup = div()
                .id("dlg-menu")
                .absolute()
                .left(px(mx))
                .top(px(my))
                .min_w(px(mw))
                .p(px(5.))
                .rounded(px(10.))
                .bg(ca(0xFAFAFA, 0.985))
                .shadow(vec![BoxShadow { color: ca(0x000000, 0.2), offset: point(px(0.), px(10.)), blur_radius: px(34.), spread_radius: px(0.), inset: false }])
                .flex()
                .flex_col();
            for (idx, (label, checked, handler)) in items.into_iter().enumerate() {
                popup = popup.child(
                    div()
                        .id(("dlg-menu-item", idx))
                        .px(px(10.))
                        .py(px(6.))
                        .rounded(px(6.))
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(12.))
                        .ui(13.0, 400.0)
                        .text_color(c(0x1D1D1D))
                        .cursor_pointer()
                        .hover(|s| s.bg(c(0x0A7AFF)).text_color(rgb(0xffffff)))
                        .on_click(handler)
                        .child(label)
                        .when(checked, |d| d.child(icon_svg(icons::CHECK_MARK, 11., 11.))),
                );
            }
            card = card.child(popup);
        }
    } else {
        // Plain folder: hairline at y=145 and the two buttons (取消 grey, 好 amber) at y=163.
        card = card.child(div().absolute().left(px(20.)).right(px(20.)).top(px(145.)).h(px(1.)).bg(c(0xDFDFDF)));
        card = card.child(dlg_button("folder-cancel", 212., 163., "取消", false, true, cx.listener(|this, _: &ClickEvent, _w, cx| this.close_new_folder_dialog(cx))));
        card = card.child(dlg_button("folder-ok", 300., 163., "好", true, true, cx.listener(|this, _: &ClickEvent, window, cx| this.confirm_new_folder(window, cx))));
    }

    div()
        .absolute()
        .left(px(0.))
        .top(px(0.))
        .size_full()
        .child(
            div()
                .id("folder-dialog-dim")
                .absolute()
                .left(px(0.))
                .top(px(0.))
                .size_full()
                .bg(ca(0x000000, 0.30))
                .occlude()
                .on_mouse_down(MouseButton::Left, cx.listener(|_, _, _, cx| cx.stop_propagation())),
        )
        .child(card)
        .into_any_element()
}

/// One condition row of the smart-folder builder — the same component for every property
/// type: hairline on top, [property ⇕] [operator ⇕] [value input] [⊖] [⊕], 42px tall. The
/// value input is drawn for every type that takes one (列表 / 文本 / 数字 typed text, 日期(和时间)
/// a date); 复选框 rows are just the two pills.
fn dlg_filter_row(i: usize, row: &FilterRow, window: &mut Window, cx: &mut Context<NotesApp>) -> AnyElement {
    let op_w = op_pill_w(row.kind);
    let mut r = div()
        .id(("dlg-row", i))
        .absolute()
        .left(px(0.))
        .top(px(187.0 + 42.0 * i as f32))
        .w(px(686.))
        .h(px(42.))
        .child(div().absolute().left(px(21.)).right(px(21.)).top(px(0.)).h(px(1.)).bg(c(0xDFDFDF)))
        .child(dlg_pill(
            format!("dlg-field-{i}"),
            21.,
            11.,
            113.,
            &row.key,
            cx.listener(move |this, _: &ClickEvent, _w, cx| this.dlg_toggle_menu(DlgMenu::RowField(i), cx)),
        ))
        .child(dlg_pill(
            format!("dlg-op-{i}"),
            142.,
            11.,
            op_w,
            op_label(row.kind, &row.op),
            cx.listener(move |this, _: &ClickEvent, _w, cx| this.dlg_toggle_menu(DlgMenu::RowOp(i), cx)),
        ));
    if row.needs_value() {
        if let Some(input) = &row.input {
            let ix = 142.0 + op_w + 6.0;
            let focused = input_focused(input, window, cx);
            r = r.child(
                div()
                    .absolute()
                    .left(px(ix))
                    .top(px(8.))
                    .w(px(614.0 - ix))
                    .h(px(28.))
                    .rounded(px(10.))
                    .bg(rgb(0xffffff))
                    .when(focused, |d| d.border_4().border_color(c(0xF3C670)))
                    .when(!focused, |d| d.border_1().border_color(c(0xE6E6E6)))
                    .flex()
                    .items_center()
                    .child(
                        div().flex_1().min_w(px(0.)).ml(px(6.)).mr(px(4.)).child(
                            Input::new(input)
                                .id(("dlg-value", i))
                                .appearance(false)
                                .bordered(false)
                                .h(px(22.))
                                .w_full()
                                .px(px(0.))
                                .text_size(px(13.0))
                                .text_color(c(INK)),
                        ),
                    ),
            );
        }
    }
    r.child(dlg_circle(
        format!("dlg-minus-{i}"),
        619.,
        14.,
        false,
        cx.listener(move |this, _: &ClickEvent, window, cx| this.dlg_remove_row(i, window, cx)),
    ))
    .child(dlg_circle(
        format!("dlg-plus-{i}"),
        644.,
        14.,
        true,
        cx.listener(move |this, _: &ClickEvent, window, cx| this.dlg_add_row(i, window, cx)),
    ))
    .into_any_element()
}

/// A dropdown pill of the smart-folder builder: 24px tall #E7E7E7 chip, label at left 12,
/// up/down chevrons at right 9.
fn dlg_pill<F>(id: impl Into<ElementId>, left: f32, top: f32, w: f32, label: &str, f: F) -> AnyElement
where
    F: Fn(&ClickEvent, &mut Window, &mut App) + 'static,
{
    div()
        .id(id)
        .absolute()
        .left(px(left))
        .top(px(top))
        .w(px(w))
        .h(px(24.))
        .rounded(px(6.))
        .bg(c(0xE7E7E7))
        .cursor_pointer()
        .hover(|h| h.bg(c(0xDDDDDD)))
        .on_click(f)
        .child(
            div()
                .absolute()
                .left(px(12.))
                .top(px(0.))
                .h(px(23.))
                .flex()
                .items_center()
                .child(div().ui(13.0, 400.0).text_color(c(0x1B1B1B)).mt(px(2.0)).child(label.to_string())),
        )
        .child(
            div()
                .absolute()
                .right(px(9.))
                .top(px(6.))
                .child(icon_svg_t(icons::CHEVRONS_UP_DOWN, 9., 12., c(0x1B1B1B))),
        )
        .into_any_element()
}

/// ⊖ / ⊕ of a filter row: an 18px #E7E7E7 circle vertically centred on the row (same centre
/// as the 24px pills: top 14 in the 42px row), with a crisp 2px dark minus / plus centred in
/// it to the pixel (gaps 8/8) — the row's ⊖ ⊕ line up with the pills and the value field.
fn dlg_circle<F>(id: impl Into<ElementId>, left: f32, top: f32, plus: bool, f: F) -> AnyElement
where
    F: Fn(&ClickEvent, &mut Window, &mut App) + 'static,
{
    let ink = c(0x1B1B1B);
    let mut c0 = div()
        .id(id)
        .absolute()
        .left(px(left))
        .top(px(top))
        .size(px(18.))
        .rounded_full()
        .bg(c(0xE7E7E7))
        .cursor_pointer()
        .hover(|h| h.bg(c(0xDDDDDD)))
        .on_click(f);
    if plus {
        c0 = c0
            .child(div().absolute().left(px(4.)).top(px(8.)).w(px(10.)).h(px(2.)).bg(ink))
            .child(div().absolute().left(px(8.)).top(px(4.)).w(px(2.)).h(px(10.)).bg(ink));
    } else {
        c0 = c0.child(div().absolute().left(px(4.)).top(px(8.)).w(px(10.)).h(px(2.)).bg(ink));
    }
    c0.into_any_element()
}

/// A dialog button: 80×24, radius 7 — amber (primary) or light grey; grey without `hoverable`
/// is the unavailable 好.
fn dlg_button<F>(id: &'static str, left: f32, top: f32, label: &str, amber: bool, hoverable: bool, f: F) -> AnyElement
where
    F: Fn(&ClickEvent, &mut Window, &mut App) + 'static,
{
    let bg = if amber { c(0xFAAB1F) } else { c(0xE7E7E7) };
    let hover_bg = if amber { c(0xF59E0B) } else { c(0xDDDDDD) };
    div()
        .id(id)
        .absolute()
        .left(px(left))
        .top(px(top))
        .w(px(80.))
        .h(px(24.))
        .rounded(px(7.))
        .bg(bg)
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .when(hoverable, |d| d.hover(move |h| h.bg(hover_bg)))
        .on_click(f)
        .child(div().ui(13.0, if amber { 700.0 } else { 600.0 }).text_color(c(INK)).mt(px(1.8)).child(label.to_string()))
        .into_any_element()
}

/// Transparent backdrop under a popup menu: the menu's own items sit on top of it; a click
/// anywhere else closes the menu (and never reaches the pill / row underneath).
fn menu_backdrop(cx: &mut Context<NotesApp>) -> Stateful<Div> {
    div()
        .id("menu-backdrop")
        .absolute()
        .left(px(0.))
        .top(px(0.))
        .size_full()
        // block the mouse for what is underneath (pills, rows), and close on click — not on
        // mouse-down, or the menu item under the pointer would vanish before the button is up
        .occlude()
        .on_click(cx.listener(|this, _: &ClickEvent, _w, cx| {
            this.menu = None;
            cx.notify();
        }))
}

#[derive(Clone, Copy)]
enum MenuAction {
    Copy,
    RunCode,
    Delete,
    DeleteSelected,
    New,
}

/* ═══════════════════════════ small pieces ═══════════════════════════ */

fn icon_svg(data: &'static str, w: f32, h: f32) -> Svg {
    icon_svg_t(data, w, h, c(0x000000))
}

/// gpui paints an Svg as an alpha mask tinted with the text colour; the shape comes from the
/// SVG's bytes, the colour from here.
fn icon_svg_t(data: &'static str, w: f32, h: f32, color: Hsla) -> Svg {
    svg().data(data.as_bytes()).flex_none().w(px(w)).h(px(h)).text_color(color)
}

fn pill_bg() -> Background {
    // The glass capsule of the reference crop: #F0F0F1 at the top easing to #FCFCFC at the bottom.
    linear_gradient(180., linear_color_stop(c(0xF0F0F1), 0.0), linear_color_stop(c(0xFCFCFC), 1.0))
}

fn side_btn_bg() -> Background {
    linear_gradient(180., linear_color_stop(c(0xF5F5F6), 0.0), linear_color_stop(c(0xEFEFF1), 0.55))
}

fn dots() -> Div {
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(3.))
        .child(div().size(px(3.)).rounded_full().bg(rgb(0x000000)))
        .child(div().size(px(3.)).rounded_full().bg(rgb(0x000000)))
        .child(div().size(px(3.)).rounded_full().bg(rgb(0x000000)))
}

/// Whether `input` currently holds keyboard focus (drives the amber ring every field shows).
fn input_focused(input: &Entity<InputState>, window: &Window, cx: &App) -> bool {
    input.read(cx).focus_handle(cx).is_focused(window)
}

/* ═══════════════════════════ sidebar ═══════════════════════════ */

fn sidebar(this: &NotesApp, window: &mut Window, cx: &mut Context<NotesApp>) -> Div {
    if this.settings_open {
        return settings_sidebar(this, window, cx);
    }
    let mut s = div()
        .relative()
        .flex_none()
        .w(px(214.))
        .h_full()
        .bg(c(SIDEBAR_BG))
        .overflow_hidden();

    // Top-right circular buttons: 新建文件夹 / 显示边栏 (added after the scroll column so they
    // stay on top of the rows).
    let new_folder_btn = 
        div()
            .id("new-folder")
            .absolute()
            .left(px(123.5))
            .top(px(6.5))
            .size(px(38.))
            .rounded_full()
            .bg(side_btn_bg())
            .border_1()
            .border_color(c(0xA6A6A8))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .occlude()
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.open_new_folder_dialog(window, cx)))
            .child(icon_svg(icons::NEW_FOLDER, 20., 20.));
    let toggle_btn = 
        div()
            .id("toggle-sidebar")
            .absolute()
            .left(px(167.5))
            .top(px(6.5))
            .size(px(38.))
            .rounded_full()
            .bg(side_btn_bg())
            .border_1()
            .border_color(c(0xA6A6A8))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .occlude()
            .on_click(cx.listener(|this, _: &ClickEvent, _w, cx| this.toggle_sidebar(cx)))
            .child(icon_svg(icons::TOGGLE, 19., 19.));

    // Everything below the top buttons lives in a scrollable column (many libraries/folders
    // can overflow the window height).
    let mut content = div().relative().w_full();

    // The sidebar is one vertical flow: 快速备忘录, then each 文档库 (libraries: iCloud with its
    // 全部 / 备忘录 / smart folders / user folders, and every non-iCloud library — QQ and the
    // user's own — as a heading plus its 备忘录 row), then 标签. Hidden smart folders and hidden
    // libraries take no space; with nothing hidden the tops are the prototype's measured ones
    // (51.5, 115.65, 147.65, 179.65, 211.65, 243.65, 307.65).
    let icloud_idx = this.libraries.iter().position(|l| l.is_icloud());
    let icloud_shown = icloud_idx.is_some_and(|i| !this.libraries[i].hidden);
    let mut rows: Vec<(FolderId, f32, &'static str, f32)> = Vec::new();
    let mut section_headers: Vec<(String, f32, usize)> = Vec::new();
    // Every real folder of every library lives in `extra_folders`; each gets its y here:
    // iCloud's under its built-in rows, each other library's under its heading.
    let mut extra_tops: Vec<Option<f32>> = vec![None; this.extra_folders.len()];
    let icloud_key = icloud_idx.map(|i| this.libraries[i].dir.clone()).unwrap_or_default();
    let mut y = 51.5_f32;
    if !this.is_hidden_builtin(FolderId::Quick) {
        rows.push((FolderId::Quick, y, "快速备忘录", 30.8));
        y += 32.0;
    }
    if icloud_shown {
        let idx = icloud_idx.unwrap();
        let icloud_hdr = y + 12.5;
        section_headers.push((this.libraries[idx].name.clone(), icloud_hdr, idx));
        let mut ry = icloud_hdr + 19.65;
        rows.push((FolderId::All, ry, "iCloud全部", 30.3));
        ry += 32.0;
        if !this.is_hidden_builtin(FolderId::Memo) {
            rows.push((FolderId::Memo, ry, "备忘录", 30.8));
            ry += 32.0;
        }
        for (f, label, label_left) in [
            (FolderId::Python, "Python", 50.0),
            (FolderId::Rust, "Rust", 50.0),
            (FolderId::Linux, "Linux", 50.0),
        ] {
            if this.is_hidden_builtin(f) {
                continue;
            }
            rows.push((f, ry, label, label_left));
            ry += 32.0;
        }
        // iCloud's user-made folders (real directories and smart folders) after the smart folders.
        for (i, e) in this.extra_folders.iter().enumerate() {
            let in_icloud = match e.dir.as_deref() {
                Some(d) => d.starts_with(&format!("{icloud_key}/")),
                None => true, // smart folders are iCloud-level
            };
            if in_icloud {
                extra_tops[i] = Some(ry);
                ry += 32.0;
            }
        }
        y = ry;
    } else {
        // iCloud 文档库被移出/删除时，它的智能文件夹（只是保存的查询）仍然显示在侧边栏。
        for (i, e) in this.extra_folders.iter().enumerate() {
            if e.is_smart() {
                extra_tops[i] = Some(y);
                y += 32.0;
            }
        }
    }
    for (i, lib) in this.libraries.iter().enumerate() {
        if lib.is_icloud() || lib.hidden {
            continue;
        }
        let hdr = y + 12.35;
        section_headers.push((lib.name.clone(), hdr, i));
        let mut ry = hdr + 19.65;
        let prefix = format!("{}/", lib.dir);
        for (xi, e) in this.extra_folders.iter().enumerate() {
            if e.dir.as_deref().is_some_and(|d| d.starts_with(&prefix)) {
                extra_tops[xi] = Some(ry);
                ry += 32.0;
            }
        }
        y = ry;
    }
    let tag_hdr = y + 11.85;
    for (folder, top, label, label_left) in rows {
        if this.is_hidden_builtin(folder) {
            continue;
        }
        let label = if folder.smart_id().is_some() { this.folder_label(folder) } else { label.to_string() };
        let selected = this.tag.is_empty() && this.query.is_empty() && this.selected_extra.is_none() && this.lib_folder.is_none() && this.folder == folder;
        // Right-click opens the folder's context menu (regular vs smart folder menu).
        let mut row = div()
            .id(("srow", folder as usize))
            .absolute()
            .left(px(9.8))
            .top(px(top))
            .w(px(192.4))
            .h(px(32.))
            .rounded(px(9.))
            .flex()
            .items_center()
            .cursor_pointer()
            .when(selected, |r| r.bg(c(SIDEBAR_SEL)))
            .when(!selected, |r| r.hover(|h| h.bg(ca(0x000000, 0.05))))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, ev: &MouseDownEvent, _w, cx| {
                    let p = ev.position;
                    this.open_ctx_menu(SidebarTarget::Builtin(folder), f32::from(p.x), f32::from(p.y), cx);
                }),
            )
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.set_folder(folder, window, cx)));

        // leading icon
        let slot = div()
            .absolute()
            .left(px(6.5))
            .top(px(0.))
            .w(px(20.))
            .h(px(32.))
            .flex()
            .items_center()
            .justify_center();
        let slot = match folder {
            FolderId::Quick => slot.child(img(this.qnote_img.clone()).size(px(20.))),
            FolderId::Python | FolderId::Rust | FolderId::Linux => {
                slot.child(icon_svg_t(icons::GEAR, 18., 18., c(0xF0A31C)))
            }
            _ => slot.child(icon_svg_t(icons::FOLDER, 18., 15., c(0xF0A31C))),
        };
        row = row.child(slot);
        if let Some(emoji) = folder.emoji() {
            row = row.child(
                div()
                    .absolute()
                    .left(px(32.5))
                    .top(px(0.))
                    .h(px(32.))
                    .flex()
                    .items_center()
                    .child(div().emoji(13.0).mt(px(2.0)).child(emoji)),
            );
        }
        row = row.child(
            div()
                .absolute()
                .left(px(label_left))
                .top(px(0.))
                .h(px(32.))
                .flex()
                .items_center()
                .child(div().ui(13.0, 600.0).text_color(rgb(0x000000)).child(label)),
        );
        let count = this.count(folder);
        row = row.child(
            div()
                .absolute()
                .right(px(6.))
                .top(px(0.))
                .h(px(32.))
                .flex()
                .items_center()
                .child(
                    div()
                        .ui(13.0, 400.0)
                        .text_color(c(if selected { 0x7B7B7D } else { SIDE_COUNT }))
                        .child(count.to_string()),
                ),
        );
        content = content.child(row);
    }
    for (i, e) in this.extra_folders.iter().enumerate() {
        let Some(top) = extra_tops.get(i).copied().flatten() else { continue };
        let selected = this.tag.is_empty() && this.query.is_empty() && this.lib_folder.is_none() && this.selected_extra == Some(i);
        let count = this.count_extra(e);
        let icon: AnyElement = if e.is_smart() {
            icon_svg_t(icons::GEAR, 18., 18., c(0xF0A31C)).into_any_element()
        } else {
            icon_svg_t(icons::FOLDER, 18., 15., c(0xF0A31C)).into_any_element()
        };
        content = content.child(
            div()
                .id(("xrow", i))
                .absolute()
                .left(px(9.8))
                .top(px(top))
                .w(px(192.4))
                .h(px(32.))
                .rounded(px(9.))
                .flex()
                .items_center()
                .cursor_pointer()
                .when(selected, |r| r.bg(c(SIDEBAR_SEL)))
                .when(!selected, |r| r.hover(|h| h.bg(ca(0x000000, 0.05))))
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, ev: &MouseDownEvent, _w, cx| {
                        let p = ev.position;
                        this.open_ctx_menu(SidebarTarget::Extra(i), f32::from(p.x), f32::from(p.y), cx);
                    }),
                )
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.set_extra_folder(i, window, cx)))
                .child(
                    div()
                        .absolute()
                        .left(px(6.5))
                        .top(px(0.))
                        .w(px(20.))
                        .h(px(32.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(icon),
                )
                .child(
                    div()
                        .absolute()
                        .left(px(30.8))
                        .top(px(0.))
                        .right(px(34.))
                        .h(px(32.))
                        .flex()
                        .items_center()
                        .overflow_hidden()
                        .child(div().ui(13.0, 600.0).text_color(rgb(0x000000)).whitespace_nowrap().overflow_hidden().text_ellipsis().child(e.name.clone())),
                )
                .child(
                    div()
                        .absolute()
                        .right(px(6.))
                        .top(px(0.))
                        .h(px(32.))
                        .flex()
                        .items_center()
                        .child(div().ui(13.0, 400.0).text_color(c(if selected { 0x7B7B7D } else { SIDE_COUNT })).child(count.to_string())),
                ),
        );
    }

    // Section headers: each library's (right-click opens its menu), then 标签.
    for (label, top, idx) in section_headers {
        content = content.child(
            div()
                .id(("libhdr", idx))
                .absolute()
                .left(px(9.8))
                .top(px(top - 4.0))
                .w(px(192.4))
                .h(px(24.))
                .rounded(px(6.))
                .flex()
                .items_center()
                .pl(px(5.7))
                .cursor_pointer()
                .hover(|h| h.bg(ca(0x000000, 0.04)))
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, ev: &MouseDownEvent, _w, cx| {
                        let p = ev.position;
                        this.open_lib_menu(idx, f32::from(p.x), f32::from(p.y), cx);
                    }),
                )
                .child(div().ui(11.5, 600.0).text_color(c(SIDE_HDR)).mt(px(2.5)).child(label)),
        );
    }
    content = content.child(
        div()
            .absolute()
            .left(px(15.5))
            .top(px(tag_hdr))
            .h(px(20.))
            .flex()
            .items_center()
            .child(div().ui(11.5, 600.0).text_color(c(SIDE_HDR)).mt(px(2.5)).child("标签")),
    );
    // With tags chosen, 标签 gains the amber 「所有已选 ⇕」 match-mode control (all / any).
    if this.tag.count() > 0 {
        let mode_label = if this.tag.any { "任一已选" } else { "所有已选" };
        content = content.child(
            div()
                .id("tag-mode-btn")
                .absolute()
                .left(px(44.))
                .top(px(tag_hdr - 1.))
                .h(px(22.))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(2.5))
                .cursor_pointer()
                .on_click(cx.listener(|this, _: &ClickEvent, _w, cx| this.toggle_tag_mode_menu(cx)))
                .child(div().ui(11.5, 600.0).text_color(c(0xD58D13)).mt(px(2.4)).child(mode_label))
                .child(icon_svg_t(icons::CHEVRONS_UP_DOWN, 10., 13., c(0xD58D13))),
        );
    }

    // Tag pills — derived from the `tags` property in the notes' front matter on disk.
    // 所有标签 comes first; two columns, 7px gaps, wrapping every row (34px pitch).
    let mut pills: Vec<(String, String, f32)> = Vec::new();
    let tags = this.all_tags();
    if !tags.is_empty() {
        pills.push(("所有标签".into(), "*".into(), 68.0));
        for t in &tags {
            pills.push((t.clone(), t.clone(), tag_pill_width(t)));
        }
    }
    let (mut px_x, mut px_y) = (16.0_f32, tag_hdr + 27.5);
    let mut content_bottom = tag_hdr + 40.0_f32;
    for (label, key, width) in pills {
        if px_x + width > 203.0 {
            px_x = 16.0;
            px_y += 34.0;
        }
        content_bottom = content_bottom.max(px_y + 26.0);
        let left = px_x;
        px_x += width + 7.0;
        // amber fill = selected (include), white with amber outline + strikethrough = excluded
        let state = if !this.query.is_empty() {
            PillState::Normal
        } else if key == "*" {
            if this.tag.all_tags && this.tag.count() == 0 { PillState::Selected } else { PillState::Normal }
        } else {
            this.tag.state_of(&key)
        };
        let click_key = key.clone();
        let mut pill = div()
            .id(format!("tag-{key}"))
            .absolute()
            .left(px(left))
            .top(px(px_y))
            .w(px(width))
            .h(px(26.))
            .rounded(px(8.))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
                this.tag_click(&click_key, ev.click_count(), window, cx)
            }));
        pill = pill
            .when(state == PillState::Normal, |d| d.bg(c(SIDEBAR_SEL)).hover(|h| h.bg(c(0xC7C7C9))))
            .when(state == PillState::Selected, |d| d.bg(c(0xFAAB1F)))
            .when(state == PillState::Excluded, |d| d.bg(c(0xFBFBFB)).border_2().border_color(c(0xF7B538)));
        let ink = match state {
            PillState::Selected => c(0xFFFFFF),
            PillState::Excluded => c(0xD58D13),
            PillState::Normal => c(0x1C1C1C),
        };
        let weight = match state {
            PillState::Normal => 500.0,
            _ => 600.0,
        };
        content = content.child(
            pill.child(
                div()
                    .ui(13.0, weight)
                    .text_color(ink)
                    .mt(px(3.2))
                    .when(state == PillState::Excluded, |d| d.line_through())
                    .child(label),
            ),
        );
    }

    // The scrollable column: absolute rows need an explicit height; bottom padding lets the
    // last tag row clear the floating 回收站 / 设置 buttons.
    let content_h = content_bottom + 72.0;
    content = content.h(px(content_h));
    s = s.child(
        div()
            .id("sidebar-scroll")
            .absolute()
            .left(px(0.))
            .top(px(0.))
            .w(px(214.))
            .h_full()
            .overflow_y_scroll()
            .track_scroll(&this.sidebar_scroll)
            .child(content),
    );
    s = s.child(new_folder_btn).child(toggle_btn);

// Bottom round glass buttons at both ends of the sidebar, the style of the two beside the
    // traffic lights (38px, side_btn_bg, #A6A6A8 hairline): 回收站 at the left end, 设置 at the
    // right end.
    s = s.child(
        div()
            .id("open-trash")
            .absolute()
            .left(px(10.))
            .bottom(px(10.))
            .size(px(38.))
            .rounded_full()
            .bg(side_btn_bg())
            .border_1()
            .border_color(c(if this.trash_open { 0xF3C670 } else { 0xA6A6A8 }))
            .when(this.trash_open, |d| d.border_2())
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .occlude()
            .hover(|s| s.opacity(0.85))
            .on_click(cx.listener(|this, _: &ClickEvent, _w, cx| this.open_trash(cx)))
            .child(icon_svg_t(icons::TRASH, 18., 18., c(0x000000))),
    );
    s = s.child(
        div()
            .id("open-settings")
            .absolute()
            .right(px(10.))
            .bottom(px(10.))
            .size(px(38.))
            .rounded_full()
            .bg(side_btn_bg())
            .border_1()
            .border_color(c(0xA6A6A8))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .occlude()
            .hover(|s| s.opacity(0.85))
            .on_click(cx.listener(|this, _: &ClickEvent, _w, cx| this.open_settings(SettingsPage::Appearance, cx)))
            .child(icon_svg_t(icons::SET_GEAR, 19., 19., c(0x000000))),
    );

    s
}

/// 设置's sidebar: the document sidebar's frame with 返回 where 新建文件夹 sits, 「设置」 where
/// the first folder heading is, and Quiet.md's settings pages as 32px rows below it.
fn settings_sidebar(this: &NotesApp, _window: &mut Window, cx: &mut Context<NotesApp>) -> Div {
    let mut s = div()
        .relative()
        .flex_none()
        .w(px(214.))
        .h_full()
        .bg(c(SIDEBAR_BG))
        .overflow_hidden();
    // 返回 (back to the notes) where 新建文件夹 normally sits; the sidebar toggle stays put.
    s = s.child(
        div()
            .id("settings-back")
            .absolute()
            .left(px(123.5))
            .top(px(6.5))
            .size(px(38.))
            .rounded_full()
            .bg(side_btn_bg())
            .border_1()
            .border_color(c(0xA6A6A8))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .on_click(cx.listener(|this, _: &ClickEvent, _w, cx| this.close_settings(cx)))
            .child(icon_svg_t(icons::SET_BACK, 18., 18., c(0x1D1D1D))),
    );
    s = s.child(
        div()
            .id("toggle-sidebar")
            .absolute()
            .left(px(167.5))
            .top(px(6.5))
            .size(px(38.))
            .rounded_full()
            .bg(side_btn_bg())
            .border_1()
            .border_color(c(0xA6A6A8))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .on_click(cx.listener(|this, _: &ClickEvent, _w, cx| this.toggle_sidebar(cx)))
            .child(icon_svg(icons::TOGGLE, 19., 19.)),
    );
    // 「设置」 caption sits where the first folder row of the document sidebar is.
    s = s.child(
        div()
            .absolute()
            .left(px(20.))
            .top(px(51.5))
            .h(px(32.))
            .flex()
            .items_center()
            .child(div().ui(13.0, 600.0).text_color(c(SIDE_HDR)).mt(px(2.5)).child("设置")),
    );
    let mut y = 51.5 + 32.0 + 8.0;
    for page in SettingsPage::ALL {
        let selected = this.settings_page == page;
        s = s.child(
            div()
                .id(("set-nav", page as usize))
                .absolute()
                .left(px(9.8))
                .top(px(y))
                .w(px(192.4))
                .h(px(32.))
                .rounded(px(9.))
                .flex()
                .items_center()
                .cursor_pointer()
                .when(selected, |r| r.bg(c(SIDEBAR_SEL)))
                .when(!selected, |r| r.hover(|h| h.bg(ca(0x000000, 0.05))))
                .on_click(cx.listener(move |this, _: &ClickEvent, _w, cx| this.set_settings_page(page, cx)))
                .child(
                    div()
                        .absolute()
                        .left(px(6.5))
                        .top(px(0.))
                        .w(px(20.))
                        .h(px(32.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(icon_svg_t(page.icon(), 18., 18., if selected { c(0x1D1D1D) } else { c(0x4A4A4C) })),
                )
                .child(
                    div()
                        .absolute()
                        .left(px(30.8))
                        .top(px(0.))
                        .h(px(32.))
                        .flex()
                        .items_center()
                        .child(div().ui(13.0, if selected { 600.0 } else { 500.0 }).text_color(c(INK)).child(page.title())),
                ),
        );
        y += 32.0;
    }
    s
}

/// Pill width from the label: 16px padding + ~13px per CJK char / ~7.1px per other char.
/// (The four prototype pills keep their measured widths so the default view stays pixel-exact.)
fn tag_pill_width(label: &str) -> f32 {
    match label {
        "#Linux" => 58.0,
        "#python" => 67.0,
        "#rust" => 48.0,
        _ => {
            let text: f32 = label.chars().map(|ch| if ch.is_ascii() { 7.1 } else { 13.0 }).sum();
            16.0 + text
        }
    }
}


/* ═══════════════════════════ settings (设置) ═══════════════════════════ */

// Quiet.md's settings palette (shadcn neutral on the light look), with the prototype's amber as
// the accent for switches.
const SET_TEXT: u32 = 0x0A0A0A;
const SET_MUTED: u32 = 0x737373;
const SET_CAPS: u32 = 0x333739;
const SET_BORDER: u32 = 0xE5E5E5;
const SET_MUTED_BG: u32 = 0xF5F5F5;
const SET_AMBER: u32 = 0xF3C670;

fn set_card_shadow() -> Vec<BoxShadow> {
    // Quiet's `shadow::frame` on the light look: a 0.5pt 10% ring and a 1–2pt drop.
    vec![
        BoxShadow { color: ca(0x000000, 0.10), offset: point(px(0.), px(0.)), blur_radius: px(0.), spread_radius: px(0.5), inset: false },
        BoxShadow { color: ca(0x000000, 0.10), offset: point(px(0.), px(1.)), blur_radius: px(1.), spread_radius: px(-1.), inset: false },
        BoxShadow { color: ca(0x000000, 0.05), offset: point(px(0.), px(1.)), blur_radius: px(2.), spread_radius: px(0.), inset: false },
    ]
}

/// A titled group: the caption above, then the rows in one white card split by hairlines.
fn set_group(id: &'static str, caption: Option<&'static str>, rows: Vec<AnyElement>) -> Div {
    let n = rows.len();
    let mut card = div().id(id).w_full().flex().flex_col().rounded(px(16.)).bg(rgb(0xffffff)).shadow(set_card_shadow()).overflow_hidden();
    for (i, r) in rows.into_iter().enumerate() {
        card = card.child(div().w_full().flex().flex_col().child(r));
        if i + 1 < n {
            card = card.child(div().w_full().h(px(1.)).bg(c(SET_BORDER)));
        }
    }
    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(12.))
        .when_some(caption, |d, t| d.child(div().px(px(4.)).ui(13.0, 600.0).line_height(px(18.0)).text_color(c(SET_CAPS)).child(t.to_string())))
        .child(card)
}

/// One setting: the words on the left (title 14, description 14 muted), the control on the right.
fn set_row(title: impl Into<SharedString>, desc: Option<String>, control: impl IntoElement) -> AnyElement {
    div()
        .w_full()
        .px(px(16.))
        .py(px(14.))
        .flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(px(14.))
        .child(
            div()
                .flex_grow(1.)
                .flex_shrink(1.)
                .flex_basis(px(200.))
                .min_w(px(0.))
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(div().ui(14.0, 400.0).line_height(px(19.25)).text_color(c(SET_TEXT)).child(title.into()))
                .when_some(desc, |d, s| d.child(div().ui(14.0, 400.0).line_height(px(21.0)).text_color(c(SET_MUTED)).child(s))),
        )
        .child(div().flex_none().max_w_full().flex().items_center().gap(px(8.)).child(control))
        .into_any_element()
}

/// Quiet's Switch (32 × 18.4, 16pt thumb) with the prototype's amber track when on.
fn set_switch(id: &'static str, on: bool) -> Stateful<Div> {
    div()
        .id(SharedString::from(format!("set-sw-{id}")))
        .flex_none()
        .w(px(32.))
        .h(px(18.4))
        .px(px(1.))
        .rounded_full()
        .flex()
        .items_center()
        .cursor_pointer()
        .bg(if on { c(SET_AMBER) } else { c(SET_BORDER) })
        .shadow(vec![BoxShadow { color: ca(0x000000, 0.05), offset: point(px(0.), px(1.)), blur_radius: px(2.), spread_radius: px(0.), inset: false }])
        .child(
            div()
                .ml(px(if on { 14. } else { 0. }))
                .size(px(16.))
                .rounded_full()
                .bg(rgb(0xffffff))
                .shadow(vec![
                    BoxShadow { color: ca(0x000000, 0.10), offset: point(px(0.), px(1.)), blur_radius: px(3.), spread_radius: px(0.), inset: false },
                    BoxShadow { color: ca(0x000000, 0.10), offset: point(px(0.), px(1.)), blur_radius: px(2.), spread_radius: px(-1.), inset: false },
                ]),
        )
}

/// Quiet's Segmented: a muted track (h 36, radius 12, p 3) with the picked segment raised white.
fn set_segmented(
    id: &'static str,
    labels: &[&'static str],
    selected: usize,
    on: impl Fn(&mut NotesApp, usize, &mut Context<NotesApp>) + Copy + 'static,
    cx: &mut Context<NotesApp>,
) -> Stateful<Div> {
    let mut track = div().id(id).flex_none().h(px(36.)).p(px(3.)).rounded(px(12.)).bg(c(SET_MUTED_BG)).flex().items_center();
    for (i, label) in labels.iter().enumerate() {
        let is = i == selected;
        let seg = div()
            .id(SharedString::from(format!("{id}-{i}")))
            .h(px(29.))
            .px(px(8.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(10.))
            .cursor_pointer()
            .ui(14.0, if is { 500.0 } else { 400.0 })
            .text_color(if is { c(SET_TEXT) } else { ca(SET_TEXT, 0.6) })
            .when(!is, |d| d.hover(|s| s.text_color(c(SET_TEXT))))
            .when(is, |d| {
                d.bg(rgb(0xffffff)).shadow(vec![
                    BoxShadow { color: ca(0x000000, 0.10), offset: point(px(0.), px(1.)), blur_radius: px(3.), spread_radius: px(0.), inset: false },
                    BoxShadow { color: ca(0x000000, 0.10), offset: point(px(0.), px(1.)), blur_radius: px(2.), spread_radius: px(-1.), inset: false },
                ])
            })
            .on_click(cx.listener(move |this, _: &ClickEvent, _w, cx| on(this, i, cx)))
            .child((*label).to_string());
        track = track.child(seg);
    }
    track
}

/// The settings view to the right of the sidebar: a 54px drag bar, then a centred 640px column
/// with the page title (22 semibold) and the page's groups (32 apart), as Quiet.md lays it out.
fn settings_panel(this: &NotesApp, window: &mut Window, cx: &mut Context<NotesApp>) -> Div {
    let page = this.settings_page;
    let mut panel = div().relative().flex_1().min_w(px(0.)).h_full().flex().flex_col().bg(rgb(0xffffff)).text_color(c(SET_TEXT));

    let mut bar = div().h(px(54.)).flex_none().flex().items_center();
    if !this.sidebar {
        bar = bar.child(
            div()
                .id("settings-toggle-sidebar")
                .absolute()
                .left(px(96.))
                .top(px(8.))
                .size(px(38.))
                .rounded_full()
                .bg(side_btn_bg())
                .border_1()
                .border_color(c(0xA6A6A8))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .on_click(cx.listener(|this, _: &ClickEvent, _w, cx| this.toggle_sidebar(cx)))
                .child(icon_svg(icons::PANEL_OPEN, 19., 19.)),
        );
    }
    panel = panel.child(bar);

    let mut title_row = div().flex().items_center().gap(px(16.)).child(
        div().flex_1().min_w(px(0.)).px(px(4.)).ui(22.0, 600.0).line_height(px(28.0)).child(page.title()),
    );
    if page == SettingsPage::Shortcuts {
        let focused = input_focused(&this.settings_filter, window, cx);
        title_row = title_row.child(
            div()
                .flex_none()
                .w(px(240.))
                .h(px(36.))
                .rounded(px(10.))
                .bg(rgb(0xffffff))
                .when(focused, |d| d.border_2().border_color(c(SET_AMBER)))
                .when(!focused, |d| d.border_1().border_color(c(SET_BORDER)))
                .flex()
                .items_center()
                .gap(px(8.))
                .px(px(10.))
                .child(icon_svg_t(icons::SEARCH_SOLO, 16., 16., c(SET_MUTED)))
                .child(
                    div().flex_1().min_w(px(0.)).child(
                        Input::new(&this.settings_filter)
                            .id("settings-shortcut-filter")
                            .appearance(false)
                            .bordered(false)
                            .h(px(28.))
                            .w_full()
                            .px(px(0.))
                            .text_size(px(13.5))
                            .text_color(c(SET_TEXT)),
                    ),
                ),
        );
    }

    let body: AnyElement = match page {
        SettingsPage::Appearance => set_page_appearance(this, window, cx),
        SettingsPage::Editing => set_page_editing(cx),
        SettingsPage::Library => set_page_library(this, window, cx),
        SettingsPage::Ai => set_page_ai(this, window, cx),
        SettingsPage::Runner => set_page_runner(this, window, cx),
        SettingsPage::Sync => set_page_sync(this, window, cx),
        SettingsPage::Shortcuts => set_page_shortcuts(this, cx),
        SettingsPage::About => set_page_about(this),
    };

    let col = div().w_full().max_w(px(640.)).flex().flex_col().gap(px(28.)).child(title_row).child(body);
    panel.child(
        div()
            .id("settings-scroll")
            .flex_1()
            .min_h(px(0.))
            .overflow_y_scroll()
            .track_scroll(&this.settings_scroll)
            .child(div().w_full().flex().flex_col().items_center().px(px(32.)).pt(px(4.)).pb(px(64.)).child(col)),
    )
}

/// 回收站 (最近删除): the main-area page the bottom-left trash button opens — a centred 640
/// column (like 设置) listing the notes in `.apple-notes/trash/` with 恢复 / 删除, and 清空回收站.
fn trash_panel(this: &NotesApp, window: &mut Window, cx: &mut Context<NotesApp>) -> Div {
    let mut panel = div().relative().flex_1().min_w(px(0.)).h_full().flex().flex_col().bg(rgb(0xffffff)).text_color(c(SET_TEXT));
    let mut bar = div().h(px(54.)).flex_none().flex().items_center();
    if !this.sidebar {
        bar = bar.child(
            div()
                .id("trash-toggle-sidebar")
                .absolute()
                .left(px(96.))
                .top(px(8.))
                .size(px(38.))
                .rounded_full()
                .bg(side_btn_bg())
                .border_1()
                .border_color(c(0xA6A6A8))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .on_click(cx.listener(|this, _: &ClickEvent, _w, cx| this.toggle_sidebar(cx)))
                .child(icon_svg(icons::PANEL_OPEN, 19., 19.)),
        );
    }
    panel = panel.child(bar);

    let clear = div()
        .id("trash-empty")
        .flex_none()
        .h(px(28.))
        .px(px(12.))
        .rounded(px(8.))
        .bg(c(0xE7E7E7))
        .flex()
        .items_center()
        .justify_center()
        .ui(13.0, 500.0)
        .text_color(c(0x1D1D1D))
        .cursor_pointer()
        .hover(|s| s.opacity(0.85))
        .child("清空回收站")
        .on_click(cx.listener(|this, _: &ClickEvent, _w, cx| this.trash_empty(cx)));
    let mut title_row = div().flex().items_center().gap(px(16.)).child(div().flex_1().min_w(px(0.)).px(px(4.)).ui(22.0, 600.0).line_height(px(28.0)).child("最近删除"));
    if !this.trash_items.is_empty() {
        title_row = title_row.child(clear);
    }

    let body: AnyElement = if this.trash_items.is_empty() {
        set_group(
            "trash-group",
            None,
            vec![set_row("回收站是空的", Some("删除的文件和文件夹会先放在这里，可以恢复或永久删除。".to_string()), div())],
        )
        .into_any_element()
    } else {
        let mut rows: Vec<AnyElement> = Vec::new();
        for (i, t) in this.trash_items.iter().enumerate() {
            let kind = if t.folder { format!("文件夹 · {} 个文件", t.count) } else { "文件".to_string() };
            let desc = if t.deleted.is_empty() { kind } else { format!("{kind} · 删除于 {}", t.deleted) };
            let file_r = t.file.clone();
            let file_d = t.file.clone();
            let restore = div()
                .id(SharedString::from(format!("trash-restore-{i}")))
                .flex_none()
                .h(px(28.))
                .px(px(12.))
                .rounded(px(8.))
                .bg(c(0xFAAB1F))
                .flex()
                .items_center()
                .justify_center()
                .ui(13.0, 500.0)
                .text_color(rgb(0xffffff))
                .cursor_pointer()
                .hover(|s| s.opacity(0.85))
                .child("恢复")
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.trash_restore(&file_r, window, cx)));
            let del = div()
                .id(SharedString::from(format!("trash-delete-{i}")))
                .flex_none()
                .h(px(28.))
                .px(px(12.))
                .rounded(px(8.))
                .bg(c(0xE7E7E7))
                .flex()
                .items_center()
                .justify_center()
                .ui(13.0, 500.0)
                .text_color(c(0xFF3B30))
                .cursor_pointer()
                .hover(|s| s.opacity(0.85))
                .child("删除")
                .on_click(cx.listener(move |this, _: &ClickEvent, _w, cx| this.trash_purge(&file_d, cx)));
            rows.push(set_row(t.title.clone(), Some(desc), div().flex().items_center().gap(px(8.)).child(restore).child(del)));
        }
        set_group("trash-group", None, rows).into_any_element()
    };

    let col = div().w_full().max_w(px(640.)).flex().flex_col().gap(px(24.)).child(title_row).child(body);
    panel.child(
        div()
            .id("trash-scroll")
            .flex_1()
            .min_h(px(0.))
            .overflow_y_scroll()
            .track_scroll(&this.settings_scroll)
            .child(div().w_full().flex().flex_col().items_center().px(px(32.)).pt(px(4.)).pb(px(64.)).child(col)),
    )
}

fn set_page_appearance(this: &NotesApp, window: &mut Window, cx: &mut Context<NotesApp>) -> AnyElement {
    let p = leaf_editor::prefs::prefs();
    let idx = |v: &str, opts: &[&str]| opts.iter().position(|o| *o == v).unwrap_or(1);
    let doc_rows = vec![
        set_row(
            "正文字号",
            Some("正文文字的大小；标题、表格和代码按比例一起变化。".to_string()),
            set_segmented("set-doc-size", &["小", "标准", "大", "特大"], idx(&p.doc_size, &["small", "", "large", "xlarge"]), |this, i, cx| {
                this.set_pref(|p| p.doc_size = ["small", "", "large", "xlarge"][i].to_string(), cx)
            }, cx),
        ),
        set_row(
            "行高",
            Some("正文行与行之间的距离。".to_string()),
            set_segmented("set-line-height", &["紧凑", "标准", "宽松"], idx(&p.line_height, &["compact", "", "loose"]), |this, i, cx| {
                this.set_pref(|p| p.line_height = ["compact", "", "loose"][i].to_string(), cx)
            }, cx),
        ),
        set_row(
            "段间距",
            Some("段落与段落之间的距离。".to_string()),
            set_segmented("set-para-gap", &["紧凑", "标准", "宽松"], idx(&p.para_gap, &["compact", "", "loose"]), |this, i, cx| {
                this.set_pref(|p| p.para_gap = ["compact", "", "loose"][i].to_string(), cx)
            }, cx),
        ),
        set_row(
            "首行缩进",
            Some("每段第一行缩进两个汉字。".to_string()),
            set_switch("first-line-indent", p.first_line_indent).on_click(cx.listener(|this, _: &ClickEvent, _w, cx| this.set_pref(|p| p.first_line_indent = !p.first_line_indent, cx))),
        ),
        set_row(
            "标题",
            Some("文档顶部标题的大小；隐藏时只有光标在标题里或标题为空才显示。".to_string()),
            set_segmented("set-title-size", &["标准", "小号", "隐藏"], idx(&p.title_size, &["", "small", "hidden"]), |this, i, cx| {
                this.set_pref(|p| p.title_size = ["", "small", "hidden"][i].to_string(), cx)
            }, cx),
        ),
        set_row(
            "表情样式",
            Some("Fluent：常用表情在 macOS / Windows / Linux 画得一样，其余仍用系统表情；系统：全部使用系统 emoji。".to_string()),
            set_segmented("set-emoji-style", &["Fluent", "系统"], usize::from(p.emoji_style == "system"), |this, i, cx| {
                this.set_pref(|p| p.emoji_style = ["", "system"][i].to_string(), cx);
            }, cx),
        ),
        font_row_button(cx, "set-font-doc", "文档字体", "正文使用的字体族；留空为默认。", &p.doc_family, crate::app::FontTarget::Doc),
        font_row_button(cx, "set-font-ui", "界面字体", "设置、侧边栏、工具栏等界面文字的字体族；留空为默认。", &p.ui_family, crate::app::FontTarget::Ui),
        font_row_button(cx, "set-font-code", "代码字体", "代码块与等宽文字使用的字体族；留空为默认。", &p.code_family, crate::app::FontTarget::Code),
        font_row_button(cx, "set-font-fallback", "第二字体", "正文缺字时的回退字体族；留空为默认。", &p.fallback_family, crate::app::FontTarget::Fallback),
    ];
    let outline_rows = vec![
        set_row(
            "显示文档大纲",
            Some("在页面旁显示标题大纲和展开目录按钮。".to_string()),
            set_switch("show-outline", !p.hide_outline).on_click(cx.listener(|this, _: &ClickEvent, _w, cx| this.set_pref(|p| p.hide_outline = !p.hide_outline, cx))),
        ),
        set_row(
            "大纲位置",
            Some("文档大纲显示在页面的左侧还是右侧。".to_string()),
            set_segmented("set-outline-side", &["左侧", "右侧"], usize::from(p.outline_right), |this, i, cx| this.set_pref(|p| p.outline_right = i == 1, cx), cx),
        ),
    ];
    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(32.))
        .child(set_group("set-group-doc-look", Some("文档"), doc_rows))
        .child(set_group("set-group-outline", Some("大纲"), outline_rows))
        .into_any_element()
}

fn set_page_editing(cx: &mut Context<NotesApp>) -> AnyElement {
    let p = leaf_editor::prefs::prefs();
    let typing = vec![
        set_row("退格键回到标题", Some("在正文开头按退格键时回到标题，第一段文字并入标题。关闭后光标留在正文。".to_string()),
            set_switch("backspace-title", p.backspace_to_title).on_click(cx.listener(|this, _: &ClickEvent, _w, cx| this.set_pref(|p| p.backspace_to_title = !p.backspace_to_title, cx)))),
        set_row("中英文之间自动加空格", Some("输入时在汉字和英文字母、数字之间自动加一个空格，代码、链接和公式里不加。".to_string()),
            set_switch("cjk-spacing", p.cjk_spacing).on_click(cx.listener(|this, _: &ClickEvent, _w, cx| this.set_pref(|p| p.cjk_spacing = !p.cjk_spacing, cx)))),
        set_row("Markdown 快捷输入", Some("输入 #、-、>、``` 加空格变成标题、列表、引用、代码块，**粗体**、`代码` 等变成对应样式。".to_string()),
            set_switch("md-shortcuts", p.md_shortcuts).on_click(cx.listener(|this, _: &ClickEvent, _w, cx| this.set_pref(|p| p.md_shortcuts = !p.md_shortcuts, cx)))),
        set_row("自动配对括号和引号", Some("输入左括号或引号时补上右边的；选中文字时输入，会把它括起来。".to_string()),
            set_switch("auto-pair", p.auto_pair).on_click(cx.listener(|this, _: &ClickEvent, _w, cx| this.set_pref(|p| p.auto_pair = !p.auto_pair, cx)))),
        set_row("智能标点", Some("直引号变成弯引号，-- 变成破折号 —，... 变成省略号 …，代码里保持原样。".to_string()),
            set_switch("smart-punct", p.smart_punct).on_click(cx.listener(|this, _: &ClickEvent, _w, cx| this.set_pref(|p| p.smart_punct = !p.smart_punct, cx)))),
        set_row("输入算式得出结果", Some("在算式后面输入 = 时补上结果，如 3.14*2.5+144^0.5=。支持加减乘除、乘方（开方写 ^0.5 或 √）和括号，代码里不算。".to_string()),
            set_switch("calc", p.calc).on_click(cx.listener(|this, _: &ClickEvent, _w, cx| this.set_pref(|p| p.calc = !p.calc, cx)))),
        set_row("插入菜单样式", Some("输入「/」或点块左侧的「+」时，可插入的块按列表显示，或按类别分列平铺、一屏看全。".to_string()),
            set_segmented("set-insert-menu", &["列表", "平铺"], usize::from(p.insert_menu == "tiles"), |this, i, cx| {
                this.set_pref(|p| p.insert_menu = ["", "tiles"][i].to_string(), cx)
            }, cx)),
        set_row("Vim 编辑模式", Some("在正文里使用 Vim 的按键：普通、插入和可视模式，按 Esc 回到普通模式。".to_string()),
            set_switch("vim", p.vim).on_click(cx.listener(|this, _: &ClickEvent, _w, cx| this.set_pref(|p| p.vim = !p.vim, cx)))),
    ];
    let code = vec![
        set_row("代码块自动换行", Some("新建和粘贴的代码块把长行折到下一行显示。单个代码块仍可在它的菜单里改。".to_string()),
            set_switch("code-wrap", p.code_wrap).on_click(cx.listener(|this, _: &ClickEvent, _w, cx| this.set_pref(|p| p.code_wrap = !p.code_wrap, cx)))),
        set_row("代码缩进", Some("在代码块里按 Tab 插入的内容。".to_string()),
            set_segmented("set-code-indent", &["4 个空格", "2 个空格", "制表符"], match p.code_indent.as_str() { "2" => 1, "tab" => 2, _ => 0 }, |this, i, cx| {
                this.set_pref(|p| p.code_indent = ["", "2", "tab"][i].to_string(), cx)
            }, cx)),
    ];
    let paste = vec![
        set_row("粘贴其他应用的内容", Some("从网页和其他应用复制的内容，保留标题、列表、粗体等格式，或只粘贴文字。从本应用复制的和图片照原样粘贴。".to_string()),
            set_segmented("set-paste-plain", &["保留格式", "只粘贴文字"], usize::from(p.paste_plain), |this, i, cx| this.set_pref(|p| p.paste_plain = i == 1, cx), cx)),
    ];
    let focus = vec![
        set_row("平滑光标", Some("光标移动时滑到新位置，不直接跳过去。".to_string()),
            set_switch("smooth-caret", p.smooth_caret).on_click(cx.listener(|this, _: &ClickEvent, _w, cx| this.set_pref(|p| p.smooth_caret = !p.smooth_caret, cx)))),
        set_row("打字机模式", Some("正在输入的一行始终停在页面中间。".to_string()),
            set_switch("typewriter", p.typewriter).on_click(cx.listener(|this, _: &ClickEvent, _w, cx| this.set_pref(|p| p.typewriter = !p.typewriter, cx)))),
        set_row("段落聚焦", Some("正在写的段落保持清晰，其余变淡。".to_string()),
            set_switch("paragraph-focus", p.paragraph_focus).on_click(cx.listener(|this, _: &ClickEvent, _w, cx| this.set_pref(|p| p.paragraph_focus = !p.paragraph_focus, cx)))),
    ];
    let images = vec![
        set_row("插入图片的默认宽度", Some("拖入、粘贴或选取的图片插入时的宽度。之后仍可拖动图片边缘调整。".to_string()),
            set_segmented("set-image-width", &["原始", "25%", "50%", "75%", "100%"], match p.image_width.as_str() { "25" => 1, "half" | "50" => 2, "75" => 3, "fit" | "100" => 4, _ => 0 }, |this, i, cx| {
                this.set_pref(|p| p.image_width = ["", "25", "half", "75", "fit"][i].to_string(), cx)
            }, cx)),
        set_row("插入图片的对齐方式", Some("拖入、粘贴或选取的图片插入时的位置。之后仍可在图片工具条上改。".to_string()),
            set_segmented("set-image-align", &["居中", "靠左"], usize::from(p.image_align == "left"), |this, i, cx| {
                this.set_pref(|p| p.image_align = if i == 1 { "left".to_string() } else { String::new() }, cx)
            }, cx)),
    ];
    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(32.))
        .child(set_group("set-group-typing", None, typing))
        .child(set_group("set-group-code", Some("代码块"), code))
        .child(set_group("set-group-paste", Some("粘贴"), paste))
        .child(set_group("set-group-focus", Some("专注写作"), focus))
        .child(set_group("set-group-images", Some("图片"), images))
        .into_any_element()
}

/// A settings-page button (the find box's: 28px, radius 8, amber primary / grey secondary).
fn set_button(id: &'static str, label: &str, enabled: bool, primary: bool) -> Stateful<Div> {
    div()
        .id(id)
        .flex_none()
        .h(px(28.))
        .px(px(12.))
        .rounded(px(8.))
        .flex()
        .items_center()
        .justify_center()
        .ui(13.0, 500.0)
        .when(primary, |d| d.bg(c(0xFAAB1F)).text_color(rgb(0xFFFFFF)))
        .when(!primary, |d| d.bg(c(0xE7E7E7)).text_color(c(0x1D1D1D)))
        .when(enabled, |d| d.cursor_pointer().hover(|s| s.opacity(0.85)))
        .when(!enabled, |d| d.opacity(0.4))
        .child(label.to_string())
}

/// 设置 › 文档库: where the library folder lives and one button to move it into iCloud 云盘 (or
/// back to 文稿). The notes are plain Markdown files, so iCloud Drive itself does the syncing.
fn set_page_library(this: &NotesApp, window: &mut Window, cx: &mut Context<NotesApp>) -> AnyElement {
    let _ = &window;
    let in_cloud = Store::in_icloud_drive(&this.store.root);
    let drive = Store::icloud_drive();
    let pending = this.store.pending_downloads();
    let badge = div()
        .flex_none()
        .h(px(24.))
        .px(px(8.))
        .rounded(px(6.))
        .flex()
        .items_center()
        .ui(12.0, 500.0)
        .when(in_cloud, |d| d.bg(c(0xFEDF6E)).text_color(c(INK)))
        .when(!in_cloud, |d| d.bg(c(0xEFEFF1)).text_color(c(SET_MUTED)))
        .child(if in_cloud { "iCloud 云盘" } else { "仅本机" });
    let mut rows = vec![set_row("存储位置", Some(Store::short_location(&this.store.root)), badge)];
    let (desc, action_label, action_primary, enabled, to_cloud) = if in_cloud {
        (
            "文档库在 iCloud 云盘里：每篇备忘录是一个纯文本 .md 文件，macOS 会把改动自动同步到你的其他设备，其他设备带来的改动也会自动载入。",
            "移到本机文稿",
            false,
            true,
            false,
        )
    } else if drive.is_some() {
        (
            "把文档库移到 iCloud 云盘：每篇备忘录是一个纯文本 .md 文件，由 macOS 自动同步到你的其他设备。",
            "移到 iCloud 云盘",
            true,
            true,
            true,
        )
    } else {
        ("未检测到 iCloud 云盘。请先在系统设置中登录 iCloud 并打开 iCloud 云盘。", "移到 iCloud 云盘", true, false, true)
    };
    let btn = set_button("set-library-move", action_label, enabled, action_primary)
        .when(enabled, |d| d.on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.move_library(to_cloud, window, cx))));
    rows.push(set_row("iCloud 云盘同步", Some(desc.to_string()), btn));
    if let Some(msg) = &this.library_msg {
        rows.push(set_row("提示", Some(msg.clone()), div()));
    }
    if pending > 0 {
        rows.push(set_row(
            "正在从 iCloud 下载",
            Some("有些文件还只在 iCloud 里，已请求下载；下载完成后会自动出现在列表中。".to_string()),
            div().flex_none().ui(13.0, 500.0).text_color(c(SET_MUTED)).child(format!("{pending} 个文件")),
        ));
    }
    // Sharing: the whole library folder through the system share sheet (a shared iCloud Drive
    // folder, when the library is in iCloud 云盘: everyone edits the plain .md files), and on
    // macOS revealing it in Finder to share from there.
    let mut share_ctrl = div().flex().items_center().gap(px(8.)).child(
        set_button("set-library-share", "共享文件夹", true, false)
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.share_library_folder(window, cx))),
    );
    #[cfg(target_os = "macos")]
    {
        share_ctrl = share_ctrl.child(
            set_button("set-library-reveal", "在访达中显示", true, false)
                .on_click(cx.listener(|this, _: &ClickEvent, _w, cx| this.reveal_library_in_finder(cx))),
        );
    }
    let mut lib_rows: Vec<AnyElement> = self_libraries_rows(this);
    lib_rows.push(set_row(
        "添加文件夹为文档库…",
        Some("选择任意文件夹（iCloud 云盘、文稿、桌面、移动硬盘…）作为一个文档库；该文件夹里的 备忘录/ 会被读取，自带 .conf/ 与 assets/。".to_string()),
        set_button("set-library-add-folder", "选择文件夹…", true, true)
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.add_library_from_folder(window, cx))),
    ));
    let libs_group = set_group("set-group-libraries", Some("文档库位置"), lib_rows);
    let share_row = set_row(
        "共享文档库",
        Some("通过系统分享面板共享整个文档库文件夹（在 iCloud 云盘时可生成共享链接，对方加入后一起编辑其中的 .md 文件）；共享备忘录可在工具栏的分享按钮或笔记右键菜单里操作。".to_string()),
        share_ctrl,
    );
    let _ = &window;
    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(32.))
        .child(set_group("set-group-library", Some("存储位置"), rows))
        .child(libs_group)
        .child(set_group("set-group-share", Some("共享"), vec![share_row]))
        .into_any_element()
}

fn set_page_shortcuts(this: &NotesApp, cx: &mut Context<NotesApp>) -> AnyElement {
    let q = this.settings_filter.read(cx).value().trim().to_lowercase();
    let rows: Vec<AnyElement> = leaf_editor::shortcuts::rows(cx)
        .into_iter()
        // The system-wide Quick.md hotkeys (`global*`) are Quiet's own, not this app's.
        .filter(|(id, ..)| !id.starts_with("global"))
        .filter(|(_, label, key)| q.is_empty() || label.to_lowercase().contains(&q) || key.to_lowercase().contains(&q))
        .map(|(_, label, key)| {
            let shown = if key.is_empty() { "未设置".to_string() } else { leaf_editor::shortcuts::pretty(&key) };
            set_row(label, None, div().flex_none().ui(13.0, 500.0).text_color(c(SET_MUTED)).child(shown))
        })
        .collect();
    let body = if rows.is_empty() {
        set_group("set-group-shortcuts", None, vec![set_row("没有匹配的快捷键", None, div())])
    } else {
        set_group("set-group-shortcuts", None, rows)
    };
    div().w_full().flex().flex_col().gap(px(32.)).child(body).into_any_element()
}

fn set_page_about(this: &NotesApp) -> AnyElement {
    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(32.))
        .child(
            div()
                .w_full()
                .pt(px(24.))
                .flex()
                .flex_col()
                .items_center()
                .gap(px(10.))
                .child(img(this.qnote_img.clone()).size(px(88.)))
                .child(div().ui(20.0, 600.0).line_height(px(26.0)).child("备忘录"))
                .child(div().ui(13.0, 400.0).line_height(px(18.0)).text_color(c(SET_MUTED)).child(format!("版本 {}", env!("CARGO_PKG_VERSION"))))
                .child(
                    div()
                        .ui(13.0, 400.0)
                        .line_height(px(20.0))
                        .text_color(c(SET_MUTED))
                        .text_center()
                        .child("基于 leaf-editor 的 Apple Notes 原型；一个普通文件夹就是文档库，每篇备忘录是一个 Markdown 文件。"),
                ),
        )
        .child(set_group(
            "set-group-about",
            None,
            vec![set_row("文档库位置", Some(this.store.root.display().to_string()), div())],
        ))
        .into_any_element()
}


/* ═══════════════════════════ note list ═══════════════════════════ */

fn list_panel(this: &NotesApp, window: &mut Window, cx: &mut Context<NotesApp>) -> Div {
    let list = this.view_notes();
    // The list column's width: dragged (default 235 with the sidebar open, 284 folded away so
    // the traffic lights, the sidebar toggle and the title fit), clamped to leave the editor room.
    let win_w = f32::from(window.viewport_size().width);
    let list_w = this.list_w_for(win_w);

    // header text
    // The active user folder (when no search / tag filter overrides the view).
    let extra_sel = if this.query.is_empty() && this.tag.is_empty() {
        this.selected_extra.and_then(|i| this.extra_folders.get(i))
    } else {
        None
    };
    let lib_sel = if this.query.is_empty() && this.tag.is_empty() {
        this.lib_folder.as_ref().and_then(|d| this.libraries.iter().find(|l| !l.is_icloud() && l.memo_dir() == *d))
    } else {
        None
    };
    let (title, sub): (String, String) = if !this.query.is_empty() {
        ("搜索".to_string(), format!("{} 个结果", list.len()))
    } else if !this.tag.is_empty() {
        let name = if this.tag.count() == 0 { "所有标签".to_string() } else { format!("{} 个标签", this.tag.count()) };
        (name, format!("{}个备忘录", list.len()))
    } else if let Some(e) = extra_sel {
        (e.name.clone(), format!("{}个备忘录", list.len()))
    } else if lib_sel.is_some() {
        ("备忘录".to_string(), format!("{}个备忘录", list.len()))
    } else {
        let f = this.folder;
        (this.folder_label(f), format!("{}个备忘录", list.len()))
    };

    // leading glyph: emoji for smart folders, a folder / quick icon otherwise
    // Header strip: 53px with the collapsed state's full-width hairline at y=53 (54px box,
    // border inside). Expanded keeps its borderless list header (the line lives in the toolbar).
    let head_h = if this.sidebar { 53.0 } else { 54.0 };
    let mut head = div()
        .relative()
        .flex_none()
        .w_full()
        .h(px(head_h))
        .flex()
        .items_start()
        .when(!this.sidebar, |d| d.border_b_1().border_color(c(LINE)));

    if !this.sidebar {
        // Collapsed sidebar: the sidebar toggle moves into the list header, right of the
        // traffic lights; no folder glyph in front of the title.
        head = head.child(
            div()
                .id("toggle-sidebar-open")
                .absolute()
                .left(px(96.))
                .top(px(8.))
                .size(px(38.))
                .rounded_full()
                .bg(side_btn_bg())
                .border_1()
                .border_color(c(0xA6A6A8))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .on_click(cx.listener(|this, _: &ClickEvent, _w, cx| this.toggle_sidebar(cx)))
                .child(icon_svg(icons::PANEL_OPEN, 19., 19.)),
        );
    }
    if this.sidebar && this.query.is_empty() && this.tag.is_empty() {
        if lib_sel.is_some() {
            head = head.child(
                div()
                    .absolute()
                    .left(px(21.))
                    .top(px(11.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(icon_svg_t(icons::FOLDER, 17., 14., c(0xF0A31C))),
            );
        } else if let Some(e) = extra_sel {
            // A user folder: amber folder glyph, or the gear for a smart (tag) folder.
            let icon: AnyElement = if e.is_smart() {
                icon_svg_t(icons::GEAR, 18., 18., c(0xF0A31C)).into_any_element()
            } else {
                icon_svg_t(icons::FOLDER, 17., 14., c(0xF0A31C)).into_any_element()
            };
            head = head.child(
                div()
                    .absolute()
                    .left(px(21.))
                    .top(px(11.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(icon),
            );
        } else if let Some(e) = this.folder.emoji() {
            head = head.child(
                div()
                    .absolute()
                    .left(px(21.))
                    .top(px(12.5))
                    .child(div().emoji(12.5).child(e)),
            );
        } else {
            let icon: AnyElement = if this.folder == FolderId::Quick {
                img(this.qnote_img.clone()).size(px(16.)).into_any_element()
            } else {
                icon_svg_t(icons::FOLDER, 17., 14., c(0xF0A31C)).into_any_element()
            };
            head = head.child(
                div()
                    .absolute()
                    .left(px(21.))
                    .top(px(11.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(icon),
            );
        }
    }
    let title_left = if !this.sidebar {
        154.0
    } else if lib_sel.is_some() {
        41.0
    } else if !this.query.is_empty() || !this.tag.is_empty() {
        19.0
    } else if extra_sel.is_some() {
        41.0
    } else if this.folder.emoji().is_some() {
        40.0
    } else if this.folder == FolderId::Quick {
        41.0
    } else {
        41.0
    };
    head = head.child(
        div()
            .absolute()
            .left(px(title_left))
            .right(px(if this.sidebar { 52. } else { 10. }))
            .top(px(7.))
            .h(px(20.))
            .flex()
            .items_center()
            .overflow_hidden()
            .child(div().min_w(px(0.)).overflow_hidden().whitespace_nowrap().text_ellipsis().ui(13.0, 700.0).text_color(c(0x3A3A3C)).mt(px(2.3)).child(title)),
    );
    head = head.child(
        div()
            .absolute()
            .left(px(title_left))
            .top(px(27.))
            .h(px(18.))
            .flex()
            .items_center()
            .child(div().ui(11.3, 400.0).text_color(c(SECOND)).mt(px(0.5)).child(sub)),
    );
    if this.sidebar {
        // Expanded: the list's ⋯ is the last button in the list header. Collapsed: it moves
        // into the top bar ahead of the editor's compose button (see `toolbar`).
        head = head.child(
            div()
                .id("list-more")
                .absolute()
                .right(px(8.))
                .top(px(7.))
                .size(px(38.))
                .rounded_full()
                .bg(radial_glow())
                .border_1()
                .border_color(c(0xCFCFD0))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .on_click(cx.listener(|this, ev: &ClickEvent, _w, cx| {
                    let p = ev.position();
                    this.open_menu(MenuKind::ListMore, f32::from(p.x), f32::from(p.y), cx);
                }))
                .child(dots()),
        );
    }

    // groups by the chosen 按日期分组 mode — each note with its list thumbnail (the document's
    // first image). 关闭 gives one headerless group.
    let mut groups: Vec<(String, Vec<(&Note, Option<PathBuf>)>)> = Vec::new();
    let mut last_key: Option<u64> = None;
    for n in &list {
        let (key, label) = note_group(n, this.group_mode);
        let th = note_thumb(this, n);
        match (groups.last_mut(), last_key) {
            (Some((_, v)), Some(k)) if k == key => v.push((*n, th)),
            _ => {
                groups.push((label, vec![(*n, th)]));
                last_key = Some(key);
            }
        }
    }
    let n_groups = groups.len();
    let hint_h = if this.query.is_empty() && this.tag.count() > 0 { 66.0 } else { 0.0 };

    // Where every month group starts inside the scrolled content (the same numbers as laid out
    // below; the 22px bottom padding only matters for the scroll extent): drives the pinned
    // month header.
    let mut geos: Vec<(String, f32)> = Vec::new();
    let mut cursor = hint_h;
    for (gi, (label, notes)) in groups.iter().enumerate() {
        let first = gi == 0;
        let last = gi + 1 == n_groups;
        let has_head = !label.is_empty();
        geos.push((label.clone(), cursor));
        cursor += if !has_head { 0.0 } else if first { 40.0 } else { 69.0 };
        for (ni, (n, th)) in notes.iter().enumerate() {
            let mt = row_mt(first, last, ni);
            let selected = this.selected.as_deref() == Some(n.id.as_str());
            let _ = (&selected, th);
            cursor += mt + 68.0;
        }
    }

    // The month header pinned to the top of the list while scrolling: the month at the top of
    // the viewport. It stays put — when the next month's header reaches the top the pinned one
    // simply swaps its text (no slide-out; the arriving header passes underneath it).
    // Prefer the positions measured during layout; the arithmetic above is the first-frame guess.
    let tops: Vec<(String, f32)> = {
        let measured = this.list_tops.borrow();
        if measured.len() == geos.len() && measured.iter().zip(&geos).all(|(m, g)| m.0 == g.0) {
            measured.clone()
        } else {
            geos.clone()
        }
    };
    let scroll_y = (-f32::from(this.list_scroll.offset().y)).max(0.0);
    let sticky: Option<String> = if tops.is_empty() || tops[0].0.is_empty() || scroll_y + 0.5 < hint_h {
        None
    } else {
        Some(tops.iter().rposition(|(_, top)| *top <= scroll_y + 0.5).map(|i| tops[i].0.clone()).unwrap_or_else(|| tops[0].0.clone()))
    };
    let mut scroll_body = div().flex().flex_col().w_full();
    // Tag filter hint: 「显示符合全部/任一所选标签的备忘录：#Linux, #rust。」
    // included tags underlined, excluded ones struck through, then a hairline and the list.
    if this.query.is_empty() && this.tag.count() > 0 {
        let f = &this.tag;
        let lead = if f.included.is_empty() {
            "显示不符合所选标签的备忘录："
        } else if f.any {
            "显示符合任一已选标签的备忘录："
        } else {
            "显示符合全部所选标签的备忘录："
        };
        let mut spans: Vec<(String, bool)> = Vec::new();
        for t in &f.included {
            spans.push((t.clone(), false));
        }
        for t in &f.excluded {
            spans.push((t.clone(), true));
        }
        let mut line2 = div().flex().flex_row().items_center().flex_wrap();
        for (i, (t, ex)) in spans.iter().enumerate() {
            line2 = line2.child(
                div()
                    .ui(11.8, 600.0)
                    .text_color(c(0x3A3A3C))
                    .when(*ex, |d| d.line_through())
                    .when(!*ex, |d| d.underline())
                    .child(t.clone()),
            );
            let sep = if i + 1 < spans.len() { ", " } else { "。" };
            line2 = line2.child(div().ui(11.8, 600.0).text_color(c(0x3A3A3C)).child(sep));
        }
        scroll_body = scroll_body.child(
            div()
                .flex()
                .flex_col()
                .w_full()
                .pl(px(15.5))
                .pr(px(14.))
                .child(div().pt(px(8.5)).ui(11.5, 400.0).text_color(c(0x6E6E73)).child(lead))
                .child(div().mt(px(-4.0)).child(line2))
                .child(div().h(px(1.)).mt(px(3.5)).bg(c(0xDFDFDF)))
                .child(div().h(px(20.))),
        );
    }
    if groups.is_empty() {
        scroll_body = scroll_body.child(
            div()
                .pl(px(16.))
                .pt(px(20.))
                .pb(px(10.))
                .ui(13.0, 500.0)
                .text_color(c(SIDE_COUNT))
                .child("没有备忘录"),
        );
    }
    for (gi, (label, notes)) in groups.into_iter().enumerate() {
        scroll_body = scroll_body.child(group_section(this, gi, n_groups, label, notes, list_w, cx));
    }

    let scroll = div()
        .id("lscroll")
        .absolute()
        .left(px(0.))
        .right(px(0.))
        .top(px(0.))
        .bottom(px(LIST_BOTTOM_INSET))
        .overflow_y_scroll()
        .track_scroll(&this.list_scroll)
        .on_scroll(cx.listener(|_this, _ev: &ScrollEvent, window, cx| {
            // the pinned month header follows the scroll position
            cx.on_next_frame(window, |_this, _w, cx| cx.notify());
        }))
        .child(scroll_body);

    let mut viewport = div()
        .relative()
        .flex_1()
        .min_h(px(0.))
        .w_full()
        .overflow_hidden()
        .child(scroll);
    if let Some(label) = sticky {
        viewport = viewport.child(sticky_month_header(&label));
    }
    viewport = viewport.child(
        list_scrollbar(cx.entity().downgrade(), this.list_scroll.clone(), this.list_bar.clone(), if this.sidebar { 3.0 } else { 2.0 })
            .absolute()
            .right(px(0.))
            .top(px(0.))
            .bottom(px(0.))
            .w(px(16.)),
    );

    div()
        .relative()
        .flex_none()
        .w(px(list_w))
        .h_full()
        .bg(rgb(0xffffff))
        // The list/editor hairline is the gpui-kit resize handle's own line, and the column's
        // edge drag: full height when the sidebar is open (through the top bar, as in the
        // reference), under the full-width header rule when it is folded away.
        .flex()
        .flex_col()
        .overflow_hidden()
        .child(head)
        .child(viewport)
        // The column's right edge: gpui-kit's resize handle — the resting hairline (full height
        // with the sidebar, under the header rule when folded) and an amber pill on hover/drag.
        .child(
            div()
                .absolute()
                .right(px(0.))
                .top(px(if this.sidebar { 0. } else { 54. }))
                .bottom(px(0.))
                .w(px(0.))
                .child(
                    gpui_kit::component::resize_handle("list-resize", Axis::Horizontal)
                        .inside(gpui_kit::base::HandleEdge::Trailing)
                        .with_appearance(list_resize_appearance())
                        .on_drag(ListResize, |_, _, _, cx| cx.new(|_| ListResizeGhost))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, ev: &MouseDownEvent, _w, cx| {
                                this.list_drag = Some((f32::from(ev.position.x), list_w));
                                cx.notify();
                            }),
                        ),
                ),
        )
}

fn radial_glow() -> Background {
    linear_gradient(180., linear_color_stop(c(0xFCFCFC), 0.0), linear_color_stop(c(0xF7F7F7), 1.0))
}

/// The bottom margin of the second column: the list's scroll viewport stops this far above
/// the window's bottom edge, so rows are clipped there and a white strip stays below — at the
/// end of the scroll the last card sits 22px above the window bottom (as in Apple Notes).
const LIST_BOTTOM_INSET: f32 = 22.;

/// The group key and header label of a note under a 按日期分组 mode. `Off` is the single
/// headerless group (key 0, empty label).
fn note_group(n: &Note, mode: GroupMode) -> (u64, String) {
    use chrono::Datelike;
    let today = chrono::Local::now().date_naive();
    let dkey = |d: chrono::NaiveDate| d.format("%Y%m%d").to_string().parse::<i64>().unwrap_or(0);
    let (mut it, _) = (n.date.split('/').filter_map(|p| p.parse::<u32>().ok()), ());
    let (y, m, d) = (it.next().unwrap_or(2026), it.next().unwrap_or(1), it.next().unwrap_or(1));
    let date = chrono::NaiveDate::from_ymd_opt(y as i32, m, d).unwrap_or(today);
    match mode {
        GroupMode::Off => (0, String::new()),
        GroupMode::Day => {
            let label = if date == today {
                "今天".to_string()
            } else if date == today - chrono::Duration::days(1) {
                "昨天".to_string()
            } else if date.year() == today.year() {
                format!("{}月{}日", date.month(), date.day())
            } else {
                format!("{}年{}月{}日", date.year(), date.month(), date.day())
            };
            (dkey(date) as u64, label)
        }
        GroupMode::Week => {
            let start = date - chrono::Duration::days(date.weekday().num_days_from_monday() as i64);
            let this_start = today - chrono::Duration::days(today.weekday().num_days_from_monday() as i64);
            let label = if start == this_start {
                "本周".to_string()
            } else if start == this_start - chrono::Duration::days(7) {
                "上周".to_string()
            } else if start.year() == today.year() {
                format!("{}月{}日", start.month(), start.day())
            } else {
                format!("{}年{}月{}日", start.year(), start.month(), start.day())
            };
            (dkey(start) as u64, label)
        }
        GroupMode::Month => ((y as u64) * 100 + m as u64, MONTHS[(m as usize).clamp(1, 12) - 1].to_string()),
        GroupMode::Year => (y as u64, format!("{y}年")),
    }
}

/// One group of the note list, as a unit: the group header — closed by its hairline — and the
/// notes under it. The first group sits 8px under the list header, the others 38px below the
/// previous group's notes; every group renders through this one component. 关闭 (empty label)
/// draws the rows with no header at all.
fn group_section(
    this: &NotesApp,
    gi: usize,
    n_groups: usize,
    label: String,
    notes: Vec<(&Note, Option<PathBuf>)>,
    list_w: f32,
    cx: &mut Context<NotesApp>,
) -> Div {
    let first = gi == 0;
    let last = gi + 1 == n_groups;
    let has_head = !label.is_empty();
    let mut g = div().flex().flex_col().w_full();
    if has_head {
        let mut mh = div()
            .relative()
            .w_full()
            .pl(px(16.))
            .flex()
            .items_center()
            .ui(15.0, 700.0)
            .text_color(c(INK))
            .line_height(px(22.))
            .child(month_probe(gi, n_groups, label.clone(), if this.sidebar { 53.0 } else { 54.0 }, this.list_scroll.clone(), this.list_tops.clone(), cx.entity().downgrade()))
            .child(label);
        mh = if first { mh.pt(px(8.)).pb(px(9.)) } else { mh.pt(px(38.)).pb(px(8.)) };
        g = g.child(mh.border_b_1().border_color(c(LINE)));
    }
    for (ni, (n, th)) in notes.into_iter().enumerate() {
        let is_selected = this.note_is_selected(&n.id);
        let mt = row_mt(first, last, ni);
        let row = if is_selected {
            selected_card(n, mt, th, (list_w - 21.0).max(0.), cx)
        } else {
            note_row(n, mt, th, cx)
        };
        g = g.child(row);
    }
    g
}

/// Measures, while laying out, the content-space top of a group's header:
/// `window y − list header (53/54) + scroll offset`. The pinned header reads these, so it
/// switches exactly where the real headers are (fractional margins snap in the layout engine).
fn month_probe(ix: usize, n: usize, label: String, head_h: f32, handle: ScrollHandle, tops: Rc<std::cell::RefCell<Vec<(String, f32)>>>, view: WeakEntity<NotesApp>) -> impl IntoElement {
    canvas(
        move |bounds, window, _cx| {
            let scroll = (-f32::from(handle.offset().y)).max(0.0);
            let top = f32::from(bounds.top()) - head_h + scroll;
            let mut v = tops.borrow_mut();
            let stale = v.len() != n || ix >= v.len() || v[ix].0 != label || (v[ix].1 - top).abs() > 0.5;
            if stale {
                if v.len() != n {
                    v.clear();
                    v.resize(n, (label.clone(), 0.0));
                }
                v[ix] = (label, top);
                drop(v);
                // the pinned header is computed in render: draw one more frame with the new numbers
                let view = view.clone();
                window.on_next_frame(move |_, cx| {
                    let _ = view.update(cx, |_, cx| cx.notify());
                });
            }
        },
        |_bounds, _state: (), _window, _cx| {},
    )
    .absolute()
    .left(px(0.))
    .top(px(0.))
    .w(px(1.))
    .h(px(1.))
}

/// Top margin of a row inside its month group: 15 after the first month header, 11 after a
/// (last-group) month header, 6.5 between rows.
fn row_mt(first: bool, last: bool, ni: usize) -> f32 {
    if first && ni == 0 {
        15.0
    } else if last && !first && ni == 0 {
        11.0
    } else {
        6.5
    }
}

/// The 「📁 备忘录」 line of a list card: the folder glyph and its label in one flex row,
/// vertically centred by `items_center` — no hand-tuned offsets.
fn folder_line(pad_left: f32, label: &str) -> Div {
    // The glyph and the label are centred on each other by `items_center`; the `top(3)` is not
    // an alignment tweak but the whole line's place in the card: it sits 17px under the date's
    // glyph top like the prototype (the date/title line boxes stack 3px earlier than it did
    // with the old margin on the label).
    div()
        .relative()
        .top(px(3.))
        .h(px(16.))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(5.))
        .pl(px(pad_left))
        .child(icon_svg_t(icons::FOLDER_SMALL, 14., 13., ca(0x000000, 0.57)))
        .child(div().ui(12.0, 400.0).text_color(ca(0x000000, 0.57)).child(label.to_string()))
}

/// The list thumbnail of a note: the document's first image, if that file exists.
fn note_thumb(this: &NotesApp, n: &Note) -> Option<PathBuf> {
    let src = n.first_image()?;
    let src = src.strip_prefix("file://").unwrap_or(&src);
    // Markdown links percent-encode spaces (`Apple%20Notes%20原型库`)
    let decoded = crate::data::decode_url_path(src);
    let p = PathBuf::from(&decoded);
    let abs = if p.is_absolute() { p } else { this.store.root.join(p) };
    abs.exists().then_some(abs)
}

/// Height of a list row: every card is 68 tall — the same outer frame as the selected yellow
/// card, so the hover ring matches its size.
fn row_h(_selected: bool, _thumb: bool) -> f32 {
    68.0
}

/// The group header pinned to the top of the list while scrolling (same look as the first
/// in-flow header: 40 tall, white, hairline under it). Fixed at the top; only its text changes.
fn sticky_month_header(label: &str) -> impl IntoElement {
    div()
        .absolute()
        .left(px(0.))
        .right(px(0.))
        .top(px(0.))
        .h(px(40.))
        .bg(rgb(0xffffff))
        .border_b_1()
        .border_color(c(LINE))
        .pl(px(16.))
        .pt(px(8.))
        .pb(px(9.))
        .flex()
        .items_center()
        .ui(15.0, 700.0)
        .text_color(c(INK))
        .line_height(px(22.))
        .child(label.to_string())
}

/// The list column's scrollbar state: auto-hide fade (as the editor's) and the thumb while held.
#[derive(Default)]
pub struct ListBar {
    fade: leaf_editor::design::scroll::Fade,
    hot: Cell<bool>,
    /// While the thumb is dragged: pointer offset into the thumb, thumb height.
    grab: Cell<Option<(Pixels, Pixels)>>,
}

fn list_bar_thumb(offset: Pixels, max: Pixels, track: Pixels, view: Pixels, held: Option<(Pixels, Pixels)>) -> (Pixels, Pixels, f32) {
    let content = view + max;
    let (h, f) = match held {
        Some((_, gh)) => (gh, (f32::from(offset) / f32::from(max)).clamp(0., 1.)),
        None => ((track * (view / content)).max(px(32.)).min(track), (f32::from(offset) / f32::from(max)).clamp(0., 1.)),
    };
    ((track - h) * f, h, f)
}

/// Apple Notes' list scrollbar: an 11px #F0F0F0 track with an 11px #676767 capsule thumb, 3px in
/// from the panel's right edge, 3px under the list header and 5px above the window's bottom.
/// Auto-hides (`Fade`) after scrolling; drag the thumb to scroll. Spread over the list viewport.
fn list_scrollbar(view: WeakEntity<NotesApp>, handle: ScrollHandle, bar: Rc<ListBar>, top_inset: f32) -> Canvas<Option<(Pixels, Pixels, Pixels, Pixels, Hitbox)>> {
    const W: f32 = 11.;
    const INSET: f32 = 3.;
    const BOTTOM: f32 = 5.;
    const HIT_W: f32 = 16.;
    let bar_prep = bar.clone();
    let list_prep = handle.clone();
    let bar_paint = bar.clone();
    let list_drag = handle.clone();
    canvas(
        move |bounds, window, _cx| {
            let max = list_prep.max_offset().y;
            if max <= px(1.) {
                return None;
            }
            let track_top = bounds.top() + px(top_inset);
            let track_h = (bounds.size.height - px(top_inset + BOTTOM)).max(px(1.));
            // the list scrolls in the box above the column's bottom margin
            let view = (bounds.size.height - px(LIST_BOTTOM_INSET)).max(px(1.));
            let (y, h, _f) = list_bar_thumb(-list_prep.offset().y, max, track_h, view, bar_prep.grab.get());
            let thumb_top = track_top + y;
            let zone = Bounds::new(point(bounds.right() - px(HIT_W), track_top), size(px(HIT_W), track_h));
            Some((track_top, track_h, thumb_top, h, window.insert_hitbox(zone, HitboxBehavior::BlockMouseExceptScroll)))
        },
        move |bounds, state, window, cx| {
            let bar = bar_paint.clone();
            let Some((track_top, track_h, thumb_top, h, hitbox)) = state else {
                bar.grab.set(None);
                return;
            };
            window.set_cursor_style(CursorStyle::Arrow, &hitbox);
            let hovered = hitbox.is_hovered(window);
            bar.hot.set(hovered);
            let dragging = bar.grab.get().is_some();
            let offset = (-f32::from(list_drag.offset().y)).max(0.0);
            let a = bar.fade.step(hovered || dragging, offset, window, cx);
            if a > 0. {
                let x = bounds.right() - px(INSET + W);
                let track = Bounds::new(point(x, track_top), size(px(W), track_h));
                window.paint_quad(fill(track, leaf_editor::design::alpha(Hsla::from(rgb(0xF0F0F0u32)), a)).corner_radii(px(W / 2.)));
                let thumb = Bounds::new(point(x, thumb_top), size(px(W), h));
                window.paint_quad(fill(thumb, leaf_editor::design::alpha(Hsla::from(rgb(0x676767u32)), a)).corner_radii(px(W / 2.)));
            }
            // press on the bar: grab the thumb
            window.on_mouse_event({
                let (bar, hitbox) = (bar.clone(), hitbox.clone());
                move |ev: &MouseDownEvent, phase, window, cx| {
                    if phase == DispatchPhase::Bubble && ev.button == MouseButton::Left && hitbox.is_hovered(window) {
                        let dy = if ev.position.y < thumb_top { px(0.) } else { (ev.position.y - thumb_top).min(h) };
                        bar.grab.set(Some((dy, h)));
                        cx.stop_propagation();
                        window.refresh();
                    }
                }
            });
            // drag: thumb follows the pointer, the list follows the thumb
            window.on_mouse_event({
                let (bar, hitbox, list, view) = (bar.clone(), hitbox.clone(), list_drag.clone(), view.clone());
                move |ev: &MouseMoveEvent, phase, window, cx| {
                    if phase != DispatchPhase::Bubble {
                        return;
                    }
                    match bar.grab.get() {
                        Some((dy, gh)) if ev.pressed_button == Some(MouseButton::Left) => {
                            let travel = (track_h - gh).max(px(1.));
                            let f = ((ev.position.y - dy - track_top) / travel).clamp(0., 1.);
                            list.set_offset(point(px(0.), -list.max_offset().y * f));
                            // the pinned month header follows the offset
                            let _ = view.update(cx, |_, cx| cx.notify());
                            window.refresh();
                        }
                        Some(_) => {
                            bar.grab.set(None);
                            window.refresh();
                        }
                        None if hitbox.is_hovered(window) != bar.hot.get() => window.refresh(),
                        None => {}
                    }
                }
            });
            window.on_mouse_event({
                let bar = bar.clone();
                move |ev: &MouseUpEvent, phase, window, _| {
                    if phase == DispatchPhase::Bubble && ev.button == MouseButton::Left && bar.grab.take().is_some() {
                        window.refresh();
                    }
                }
            });
        },
    )
}

fn note_row(n: &Note, mt: f32, thumb: Option<PathBuf>, cx: &mut Context<NotesApp>) -> AnyElement {
    let id = n.id.clone();
    let tags = n.tags.join(" ");
    let date = n.date.clone();
    let title = n.card_title();
    let folder_label = n.dir.rsplit('/').next().unwrap_or("备忘录").to_string();
    let has_img = thumb.is_some();
    // Hovering a card draws the same amber ring as the inputs: a 2px border (transparent when
    // idle so nothing shifts). Its frame is the selected card's: 10 / 11 side margins (214 wide),
    // radius 8; the padding keeps the text at the same x as before.
    let mut row = div()
        .id(format!("note-{}", n.id))
        .relative()
        .flex_none()
        .ml(px(10.))
        .mr(px(11.))
        .rounded(px(8.))
        .border_2()
        .border_color(ca(0xF3C670, 0.0))
        .h(px(row_h(false, has_img)))
        .mt(px(mt))
        .pl(px(23.))
        .flex()
        .flex_col()
        .cursor_pointer()
        .hover(|h| h.bg(c(0xF5F5F6)).border_color(c(0xF3C670)))
        .on_mouse_down(
            MouseButton::Right,
            cx.listener({
                let rid = n.id.clone();
                move |this, ev: &MouseDownEvent, _w, cx| {
                    let p = ev.position;
                    this.open_note_menu(&rid, f32::from(p.x), f32::from(p.y), cx);
                }
            }),
        )
        .on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
            let m = ev.modifiers();
            this.select_note_mod(&id, m.shift, m.control || m.platform, window, cx);
        }));
    // every row has the selected card's 68px box: content starts 7px down (same rhythm as the
    // card with its thumbnail)
    row = row.pt(px(7.));
    row = row
        .child(
            div()
                .h(px(19.))
                .flex()
                .items_center()
                .pr(px(if has_img { 69. } else { 10. }))
                .overflow_hidden()
                .child(
                    div()
                        .ui(13.0, 700.0)
                        .mt(px(4.8))
                        .text_color(c(INK))
                        .line_height(px(19.))
                        .whitespace_nowrap()
                        .overflow_hidden()
                        .text_ellipsis()
                        .child(title),
                ),
        )
        .child(
            div()
                .h(px(19.))
                .flex()
                .flex_row()
                .items_center()
                .pr(px(if has_img { 69. } else { 0. }))
                .overflow_hidden()
                .child(
                    div()
                        .flex_none()
                        .ui(12.5, 400.0)
                        .text_color(c(INK))
                        .line_height(px(19.))
                        .whitespace_nowrap()
                        .child(date),
                )
                .when(!tags.is_empty(), |r| {
                    r.child(
                        div()
                            .ml(px(9.))
                            .min_w(px(0.))
                            .flex_1()
                            .overflow_hidden()
                            .ui(12.5, 400.0)
                            .text_color(ca(0x000000, 0.57))
                            .line_height(px(19.))
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .child(tags),
                    )
                }),
        )
        .child(folder_line(0., &folder_label));
    if let Some(p) = thumb {
        row = row.child(
            div()
                .absolute()
                .right(px(9.))
                .top(px(7.))
                .size(px(53.))
                .rounded(px(4.))
                .overflow_hidden()
                .child(img(p).size(px(53.)).object_fit(ObjectFit::Cover)),
        );
    }
    row.into_any_element()
}

fn selected_card(n: &Note, mt: f32, thumb: Option<PathBuf>, w: f32, cx: &mut Context<NotesApp>) -> AnyElement {
    let id = n.id.clone();
    let tags = n.tags.join(" ");
    let date = n.date.clone();
    let title = n.card_title();
    let folder_label = n.dir.rsplit('/').next().unwrap_or("备忘录").to_string();
    let has_img = thumb.is_some();
    let mut card = div()
        .id(format!("note-{}", n.id))
        .relative()
        .flex_none()
        .mt(px(mt))
        .ml(px(10.))
        .mr(px(11.))
        .w(px(w))
        .h(px(68.))
        .rounded(px(8.))
        .bg(c(CARD))
        .overflow_hidden()
        .pt(px(6.))
        .pl(px(25.))
        .flex()
        .flex_col()
        .cursor_pointer()
        .on_mouse_down(
            MouseButton::Right,
            cx.listener({
                let rid = n.id.clone();
                move |this, ev: &MouseDownEvent, _w, cx| {
                    let p = ev.position;
                    this.open_note_menu(&rid, f32::from(p.x), f32::from(p.y), cx);
                }
            }),
        )
        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.select_note(&id, window, cx)))
        .child(
            div().h(px(19.)).flex().items_center().child(
                div()
                    .ml(px(0.5))
                    .max_w(px(if has_img { 97. } else { 170. }))
                    .ui(13.0, 700.0)
                    .mt(px(0.0))
                    .text_color(c(INK))
                    .line_height(px(19.))
                    .whitespace_nowrap()
                    .overflow_hidden()
                    .text_ellipsis()
                    .child(title),
            ),
        )
        .child(
            div()
                .h(px(18.))
                .flex()
                .flex_row()
                .items_center()
                .child(
                    div()
                        .flex_none()
                        .ui(12.5, 400.0)
                        .mt(px(-1.0))
                        .text_color(c(INK))
                        .line_height(px(18.))
                        .whitespace_nowrap()
                        .child(date),
                )
                .when(!tags.is_empty(), |r| {
                    r.child(
                        div()
                            .ml(px(8.5))
                            .when(has_img, |d| d.w(px(44.)))
                            .when(!has_img, |d| d.max_w(px(120.)))
                            .flex_none()
                            .overflow_hidden()
                            .ui(12.5, 400.0)
                            .mt(px(-1.0))
                            .text_color(ca(0x000000, 0.57))
                            .line_height(px(18.))
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .child(tags),
                    )
                }),
        )
        .child(folder_line(0.5, &folder_label));
    if let Some(p) = thumb {
        card = card.child(
            div()
                .absolute()
                .right(px(9.))
                .top(px(7.))
                .size(px(53.))
                .rounded(px(4.))
                .overflow_hidden()
                .child(img(p).size(px(53.)).object_fit(ObjectFit::Cover)),
        );
    }
    card.into_any_element()
}

/* ═══════════════════════════ editor pane ═══════════════════════════ */

fn editor_panel(this: &NotesApp, window: &mut Window, cx: &mut Context<NotesApp>) -> Div {
    let mut e = div()
        .relative()
        .flex_1()
        .min_w(px(0.))
        .h_full()
        .bg(rgb(0xffffff))
        .flex()
        .flex_col()
        .overflow_hidden();

    e = e.child(toolbar(this, window, cx));

    // Document area: leaf-editor owns the header — its page title and the 属性 panel that
    // carries the note's time (front matter) — followed by the note body.
    let note = this.selected.as_ref().and_then(|id| this.notes.iter().find(|n| &n.id == id));
    let mut doc = div().relative().flex_1().min_h(px(0.)).w_full().overflow_hidden();
    let _ = note;

    if let Some(editor) = &this.editor {
        doc = doc.child(
            div()
                .absolute()
                .left(px(0.))
                .right(px(0.))
                .top(px(0.))
                .bottom(px(0.))
                .overflow_hidden()
                .child(
                    div()
                        .size_full()
                        .child(
                            leaf_editor::Editor::new(editor)
                                .title(true)
                                .outline(true)
                                // Markdown has no syntax for a page icon or cover: no 添加图标 / 添加封面.
                                .doc_face(false)
                                .handles(true)
                                .refs(false)
                                .scrollbars(true)
                                .toolbar(true)
                                .slash_menu(true)
                                .context_menu(true)
                                .lightbox(true),
                        ),
                ),
        );
    } else {
        doc = doc.child(
            div()
                .absolute()
                .left(px(0.))
                .right(px(0.))
                .top(px(250.))
                .flex()
                .justify_center()
                .child(div().ui(14.0, 400.0).text_color(c(0xA8A8A8)).child("没有选中的备忘录")),
        );
    }

    if let Some(run) = &this.run_panel {
        doc = doc.child(run_panel(this, run, cx));
    }

    e.child(doc)
}

/// 代码运行 output panel: floats at the bottom-left of the document area.
fn run_panel(this: &NotesApp, run: &RunPanel, cx: &mut Context<NotesApp>) -> AnyElement {
    let (dot, status) = match run.status {
        RunStatus::Running => (0xFAAB1F, "运行中…"),
        RunStatus::Done => (0x34C759, "完成"),
        RunStatus::Failed => (0xFF3B30, if run.service_error { "服务错误" } else { "运行失败" }),
        RunStatus::TimedOut => (0xFF3B30, "运行超时"),
        RunStatus::Cancelled => (0x8E8E93, "已停止"),
    };
    let mono = Font { family: "Menlo".into(), ..ui_font(400.0) };
    let mut head = div()
        .w_full()
        .flex()
        .items_center()
        .gap(px(7.))
        .child(div().flex_none().size(px(6.)).rounded_full().bg(c(dot)))
        .child(div().flex_none().ui(13.0, 600.0).text_color(c(INK)).child(format!("运行 {}", if run.lang.is_empty() { "代码" } else { run.lang.as_str() })))
        .child(div().flex_none().ui(12.0, 400.0).text_color(c(0x6E6E73)).child(status))
        .child(div().flex_1().min_w(px(0.)).ui(11.5, 400.0).text_color(c(0x8E8E93)).overflow_hidden().text_ellipsis().whitespace_nowrap().child(if run.failed() { String::new() } else { run.message.clone() }));
    if run.status == RunStatus::Running {
        head = head.child(
            div()
                .id("run-stop")
                .flex_none()
                .h(px(24.))
                .px(px(10.))
                .rounded(px(7.))
                .bg(c(0xE7E7E7))
                .flex()
                .items_center()
                .cursor_pointer()
                .hover(|s| s.bg(c(0xDDDDDD)))
                .on_click(cx.listener(|this, _: &ClickEvent, _w, cx| this.stop_run(cx)))
                .child(div().ui(12.0, 500.0).text_color(c(INK)).child("停止")),
        );
    } else {
        if run.failed() || run.has_output() {
            let (label, text) = if run.service_error { ("复制错误", run.message.clone()) } else if run.failed() { ("复制失败原因", run.failure_text()) } else { ("复制", run.output_text()) };
            head = head.child(
                div()
                    .id(if run.failed() { "run-copy-error" } else { "run-copy" })
                    .flex_none()
                    .h(px(24.))
                    .px(px(10.))
                    .rounded(px(7.))
                    .bg(c(0xE7E7E7))
                    .flex()
                    .items_center()
                    .cursor_pointer()
                    .hover(|s| s.bg(c(0xDDDDDD)))
                    .on_click(cx.listener(move |_this, _: &ClickEvent, _w, cx| {
                        cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(text.clone()));
                        cx.notify();
                    }))
                    .child(div().ui(12.0, 500.0).text_color(c(INK)).child(label)),
            );
        }
        if run.has_output() && !run.failed() {
            head = head.child(
                div()
                    .id("run-insert")
                    .flex_none()
                    .h(px(24.))
                    .px(px(10.))
                    .rounded(px(7.))
                    .bg(c(0xFAAB1F))
                    .flex()
                    .items_center()
                    .cursor_pointer()
                    .hover(|s| s.opacity(0.85))
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.insert_run_result(window, cx)))
                    .child(div().ui(12.0, 600.0).text_color(rgb(0xffffff)).child("插入结果")),
            );
        }
        head = head.child(
            div()
                .id("run-close")
                .flex_none()
                .size(px(26.))
                .rounded_full()
                .bg(pill_bg())
                .border_1()
                .border_color(c(0xB4B4B4))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .hover(|s| s.opacity(0.85))
                .on_click(cx.listener(|this, _: &ClickEvent, _w, cx| this.close_run(cx)))
                .child(icon_svg_t(icons::X, 13., 13., c(0x1D1D1D))),
        );
    }
    let mut body = div()
        .id("run-body")
        .flex()
        .flex_col()
        .gap(px(2.))
        .px(px(12.))
        .pb(px(10.))
        .flex_1()
        .min_h(px(0.))
        .overflow_y_scroll()
        .track_scroll(&this.run_scroll)
        .pr(px(14.))
        .on_scroll(cx.listener(|_this, _: &ScrollEvent, window, cx| {
            cx.on_next_frame(window, |_, _, cx| cx.notify());
        }));
    let mut lines = 0usize;
    if run.service_error {
        // Service / connection / client errors live above (a notice between header and body).
    } else if run.status == RunStatus::Cancelled {
        // stopped: no output
    } else if run.code_failed() && !run.has_output() {
        // Timed out (or failed) with nothing printed: say so in the output area.
        body = body.child(
            div()
                .py(px(6.))
                .ui(12.5, 400.0)
                .text_color(c(0xB3261E))
                .child(if run.message.is_empty() { "运行失败".to_string() } else { run.message.clone() }),
        );
    } else {
        // Success or code failure (compile / runtime diagnostics): output scrolls below.
        'output: for (text, color) in [(&run.stdout, 0x1D1D1D_u32), (&run.stderr, 0xB3261E)] {
            for line in text.split('\n') {
                if lines >= 300 {
                    body = body.child(div().font(mono.clone()).text_size(px(12.)).line_height(px(18.)).text_color(c(0x8E8E93)).child("…"));
                    break 'output;
                }
                body = body.child(div().font(mono.clone()).text_size(px(12.)).line_height(px(18.)).text_color(c(color)).child(line.to_string()));
                lines += 1;
            }
        }
    }
    div()
        .id("run-panel")
        .absolute()
        .left(px(16.))
        .bottom(px(16.))
        .w(px(540.))
        .max_h(px(300.))
        .rounded(px(14.))
        .bg(rgb(0xffffff))
        .border_1()
        .border_color(c(0xDADADC))
        .shadow(vec![BoxShadow { color: ca(0x000000, 0.18), offset: point(px(0.), px(8.)), blur_radius: px(28.), spread_radius: px(0.), inset: false }])
        .occlude()
        .flex()
        .flex_col()
        .overflow_hidden()
        .child(div().flex_none().px(px(12.)).py(px(9.)).flex().items_center().child(head))
        .child(div().flex_none().h(px(1.)).bg(c(0xE6E6E8)))
        .when_some(if run.service_error { Some(run.message.clone()) } else { None }, |d, msg| {
            d.child(
                div()
                    .flex_none()
                    .px(px(12.))
                    .py(px(8.))
                    .bg(ca(0xFF3B30, 0.06))
                    .border_b_1()
                    .border_color(ca(0xFF3B30, 0.15))
                    .ui(12.5, 400.0)
                    .line_height(px(18.0))
                    .text_color(c(0xB3261E))
                    .child(msg),
            )
        })
        .when(!run.service_error, |d| {
            d.child(
                div()
                    .relative()
                    .flex_1()
                    .min_h(px(0.))
                    .flex()
                    .flex_col()
                    .child(body)
                    .child(
                        run_scrollbar(this.run_scroll.clone())
                            .absolute()
                            .right(px(0.))
                            .top(px(0.))
                            .bottom(px(0.))
                            .w(px(16.)),
                    ),
            )
        })
        .into_any_element()
}

/// A slim, always-visible scrollbar for the run output (track #F0F0F0, capsule thumb #B0B0B4).
fn run_scrollbar(handle: ScrollHandle) -> Canvas<Option<(f32, f32)>> {
    let prep = handle.clone();
    canvas(
        move |bounds, _window, _cx| {
            let max = f32::from(prep.max_offset().y).max(0.0);
            if max <= 1.0 {
                return None;
            }
            let view = f32::from(bounds.size.height).max(1.0);
            let thumb = (view * (view / (view + max))).max(24.0).min(view);
            let f = ((-f32::from(prep.offset().y)).max(0.0) / max).clamp(0.0, 1.0);
            Some((thumb, (view - thumb) * f))
        },
        move |bounds, state, window, _cx| {
            let Some((thumb, y)) = state else { return };
            let x = bounds.right() - px(4. + 6.);
            let track = Bounds::new(point(x, bounds.top() + px(4.)), size(px(6.), px(f32::from(bounds.size.height) - 8.)));
            window.paint_quad(fill(track, c(0xF0F0F0)).corner_radii(px(3.)));
            let thumb = Bounds::new(point(x, bounds.top() + px(4. + y)), size(px(6.), px(thumb)));
            window.paint_quad(fill(thumb, c(0xB0B0B4)).corner_radii(px(3.)));
        },
    )
}

/// Toolbar icon button with a click handler.
fn tb_cmd_btn<F>(id: &'static str, left: f32, width: f32, data: &'static str, w: f32, h: f32, dy: f32, f: F) -> AnyElement
where
    F: Fn(&ClickEvent, &mut Window, &mut App) + 'static,
{
    let mut svg = icon_svg(data, w, h);
    if dy != 0. {
        svg = svg.mt(px(dy));
    }
    div()
        .id(id)
        .absolute()
        .left(px(left))
        .top(px(0.))
        .w(px(width))
        .h(px(38.))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .hover(|s| s.opacity(0.68))
        .child(svg)
        .on_click(f)
        .into_any_element()
}

fn tb_icon_btn(id: &'static str, left: f32, width: f32, data: &'static str, w: f32, h: f32, dy: f32) -> AnyElement {
    let mut svg = icon_svg(data, w, h);
    if dy != 0. {
        svg = svg.mt(px(dy));
    }
    div()
        .id(id)
        .absolute()
        .left(px(left))
        .top(px(0.))
        .w(px(width))
        .h(px(38.))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .hover(|s| s.opacity(0.68))
        .child(svg)
        .into_any_element()
}

fn toolbar(this: &NotesApp, window: &mut Window, cx: &mut Context<NotesApp>) -> Div {
    let win_w = f32::from(window.viewport_size().width);
    let list_w = this.list_w_for(win_w);
    let editor_w = win_w - if this.sidebar { 214.0 } else { 0.0 } - list_w;

    // ── 随窗口宽度变化的工具栏（对照 macOS 备忘录拖动窗口宽度时的表现）──
    // 搜索：编辑器宽度 < 580 时收成放大镜圆钮（点开再展开输入框，展开时格式胶囊暂时让位）
    let search_circle = editor_w < 580.0 && !this.search_open;
    let compact_search_open = this.search_open && editor_w < 580.0;
    // 分享 + 更多胶囊：< 430 时折成一个 » 圆钮（操作进菜单）
    let overflow = editor_w < 430.0;
    // 格式胶囊里的图标：宽度不足从右往左依次隐藏（标记 → 回形针 → 表格 → 清单），
    // 最后只剩「格式」二字。宽度表 = 可见图标数 0..=4 时的胶囊宽度。
    const PILL_W: [f32; 5] = [48.0, 89.0, 127.0, 166.0, 200.0];
    let budget = editor_w - 139.0;
    let n_icons = (1..=4).filter(|k| budget >= PILL_W[*k]).count();

    // Collapsed: 54px box so the hairline sits at y=53 and joins the list header's rule into
    // one continuous line across the window (#DFDFDF).
    let bar = div()
        .relative()
        .flex_none()
        .w_full()
        .h(px(if this.sidebar { 53. } else { 54. }))
        .pl(px(if this.sidebar { 7. } else { 16. }))
        .pr(px(if cfg!(any(target_os = "windows", target_os = "linux")) { 176. } else { 6. }))
        .pb(px(if this.sidebar { 1. } else { 0. }))
        .flex()
        .flex_row()
        .items_center()
        .border_b_1()
        .border_color(c(if this.sidebar { TB_LINE } else { LINE }));

    // 新建备忘录
    let compose = div()
        .id("tb-new")
        .flex_none()
        .size(px(38.))
        .rounded_full()
        .bg(pill_bg())
        .border_1()
        .border_color(c(0xBEBEC0))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .hover(|s| s.opacity(0.85))
        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.new_note(window, cx)))
        .child(icon_svg(icons::COMPOSE, 19., 19.));

    // 格式 / 清单 / 表格 / 附件 / AI（intelegence）— 200 wide（窄时按可见图标数收窄）
    let mut pill1 = div()
        .relative()
        .flex_none()
        .w(px(PILL_W[n_icons]))
        .h(px(38.))
        .rounded(px(19.))
        .bg(pill_bg())
        .border_1()
        .border_color(c(0xAFAFAF))
        // 上下两条边线比两侧浅（#E6E6E6 / #E1E1E1，同参考图）
        .child(div().absolute().left(px(19.)).right(px(19.)).top(px(0.)).h(px(1.)).bg(c(0xE6E6E6)))
        .child(div().absolute().left(px(19.)).right(px(19.)).bottom(px(0.)).h(px(1.)).bg(c(0xE1E1E1)))
        .child(
            div()
                .id("tb-format")
                .absolute()
                .left(px(11.))
                .top(px(0.))
                .w(px(36.))
                .h(px(37.))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .hover(|s| s.opacity(0.68))
                .child(icon_svg(icons::FORMAT, 20., 20.))
                .on_click(cx.listener(|this, ev: &ClickEvent, window, cx| {
                    let p = ev.position();
                    this.open_popover(PopoverKind::Format, f32::from(p.x), window, cx);
                })),
        );
    // (id, left, box width, svg, w, h, dy) — 位置与参考图的胶囊对齐，隐藏后其余图标不移动
    let icons: [(&'static str, f32, f32, &'static str, f32, f32, f32); 4] = [
        ("tb-checklist", 49., 33., icons::CHECKLIST, 20., 20., 0.),
        ("tb-table", 87., 33., icons::TABLE, 19., 19., 0.),
        ("tb-attach", 125., 36., icons::PAPERCLIP, 19., 19., 0.),
        ("tb-ai", 163., 33., icons::PEN, 20., 20., 0.),
    ];
    for (i, (id, left, bw, data, w, h, dy)) in icons.into_iter().enumerate() {
        if i < n_icons {
            let btn: AnyElement = match id {
                // 回形针：打开附件浮层
                "tb-attach" => tb_cmd_btn(id, left, bw, data, w, h, dy, cx.listener(|this, ev: &ClickEvent, window, cx| {
                    let p = ev.position();
                    this.open_popover(PopoverKind::Attach, f32::from(p.x), window, cx);
                })),
                "tb-checklist" => tb_cmd_btn(id, left, bw, data, w, h, dy, cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.toolbar_cmd(ToolbarCmd::Checklist, window, cx)
                })),
                // 表格：插入 Markdown 简单表格
                "tb-table" => tb_cmd_btn(id, left, bw, data, w, h, dy, cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.toolbar_cmd(ToolbarCmd::Table, window, cx)
                })),
                // intelegence 图标：AI 快捷菜单（校对/改写/友好/正式/简洁/摘要/要点/列表/表格/创作…）
                "tb-ai" => tb_cmd_btn(id, left, bw, data, w, h, dy, cx.listener(|this, ev: &ClickEvent, window, cx| {
                    this.open_popover(PopoverKind::Ai, f32::from(ev.position().x), window, cx)
                })),
                _ => tb_icon_btn(id, left, bw, data, w, h, dy),
            };
            pill1 = pill1.child(btn);
        }
    }

    // 分享 / 更多 — 83 wide, 7px right margin；窄时折成 38px 的 » 圆钮
    let tail: AnyElement = if overflow {
        div()
            .id("tb-overflow")
            .flex_none()
            .size(px(38.))
            .mr(px(TOOLBAR_GAP))
            .rounded_full()
            .bg(pill_bg())
            .border_1()
            .border_color(c(0xB4B4B4))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .hover(|s| s.opacity(0.85))
            .on_click(cx.listener(|this, ev: &ClickEvent, _w, cx| {
                let p = ev.position();
                this.open_menu(MenuKind::EditorMore, f32::from(p.x), f32::from(p.y) + 14.0, cx);
            }))
            .child(icon_svg(icons::CHEVRONS_RIGHT, 20., 20.))
            .into_any_element()
    } else {
        div()
            .relative()
            .flex_none()
            .w(px(83.))
            .h(px(38.))
            .mr(px(TOOLBAR_GAP))
            .rounded(px(19.))
            .bg(pill_bg())
            .border_1()
            .border_color(c(0xB4B4B4))
            .child(
                div()
                    .id("tb-share")
                    .absolute()
                    .left(px(6.))
                    .top(px(0.))
                    .w(px(38.))
                    .h(px(38.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .hover(|s| s.opacity(0.68))
                    .on_click(cx.listener(|this, ev: &ClickEvent, window, cx| {
                        let p = ev.position();
                        this.share_current_note(Some((f32::from(p.x), f32::from(p.y))), window, cx);
                    }))
                    .child(icon_svg(icons::SHARE, 19., 19.)),
            )
            .child(
                div()
                    .id("tb-more")
                    .absolute()
                    .left(px(52.))
                    .top(px(0.))
                    .w(px(26.))
                    .h(px(38.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .hover(|s| s.opacity(0.68))
                    .on_click(cx.listener(|this, ev: &ClickEvent, _w, cx| {
                        let p = ev.position();
                        this.open_menu(MenuKind::EditorMore, f32::from(p.x), f32::from(p.y) + 14.0, cx);
                    }))
                    .child(icon_svg(icons::MORE, 20., 20.)),
            )
            .into_any_element()
    };

    // 搜索：宽时是定宽 322 的胶囊（min 130）；窄时收成 38px 的放大镜圆钮
    let search_focused = input_focused(&this.search, window, cx);
    let search: AnyElement = if search_circle {
        div()
            .id("tb-search-open")
            .flex_none()
            .size(px(38.))
            .rounded_full()
            .bg(pill_bg())
            .border_1()
            .border_color(c(0xB4B4B4))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .hover(|s| s.opacity(0.85))
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.open_search(window, cx)))
            .child(icon_svg_t(icons::SEARCH_SOLO, 18., 18., c(0xA6A6A6)))
            .into_any_element()
    } else {
        div()
            .relative()
            .flex_grow(1.)
            .flex_shrink(1.)
            .flex_basis(px(322.))
            .min_w(px(130.))
            .max_w(px(322.))
            .h(px(38.))
            .rounded(px(19.))
            .bg(pill_bg())
            .when(search_focused, |d| d.border_4().border_color(c(0xF3C670)))
            .when(!search_focused, |d| d.border_1().border_color(c(0xB4B4B4)))
            // A flex row, centred vertically: the 1px → 4px focus ring changes the border inside the
            // fixed 38px box, and absolutely positioned children (top 0) would shift down with it.
            .flex()
            .items_center()
            .gap(px(7.))
            .pl(px(9.))
            .pr(px(10.))
            .child(icon_svg_t(icons::SEARCH, 26., 20., c(0xA6A6A6)))
            .child(
                div().flex_1().min_w(px(0.)).child(
                    Input::new(&this.search)
                        .id("search")
                        .appearance(false)
                        .bordered(false)
                        .h(px(24.))
                        .w_full()
                        .px(px(0.))
                        .text_size(px(13.5))
                        .text_color(c(0x1D1D1D)),
                ),
            )
            .into_any_element()
    };

    // 两组可伸缩留白：宽屏时书写按钮靠左、格式胶囊居中、分享+搜索靠右；窗口窄到不能再
    // 缩时每组之间保留同一个最小空隙（TOOLBAR_GAP），三处间距一致。
    const TOOLBAR_GAP: f32 = 6.0;
    let spacer = || div().flex_1().min_w(px(TOOLBAR_GAP)).h(px(1.));
    let mut bar = bar;
    if !this.sidebar {
        // Sidebar folded away: the list's ⋯ button and the hairline separating the list from
        // the editor sit ahead of compose in the same top bar (positions from the reference:
        // ⋯ at x 300, hairline at 345, compose at 353 in the window).
        bar = bar
            .child(
                div()
                    .id("list-more")
                    .flex_none()
                    .size(px(38.))
                    .rounded_full()
                    .bg(radial_glow())
                    .border_1()
                    .border_color(c(0xCFCFD0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .on_click(cx.listener(|this, ev: &ClickEvent, _w, cx| {
                        let p = ev.position();
                        this.open_menu(MenuKind::ListMore, f32::from(p.x), f32::from(p.y), cx);
                    }))
                    .child(dots()),
            )
            .child(div().flex_none().w(px(1.)).h(px(30.)).ml(px(7.)).mr(px(7.)).bg(c(0xDFDFDF)));
    }
    let mut bar = bar.child(compose);
    if !compact_search_open {
        bar = bar.child(spacer()).child(pill1).child(spacer());
    } else {
        bar = bar.child(spacer());
    }
    bar.child(tail).child(search)
}


/* ═══════════════════════════ 格式 / 附件 浮层 ═══════════════════════════ */

fn pop_pointer(left: f32) -> Div {
    div()
        .absolute()
        .left(px(left))
        .top(px(-7.))
        .w(px(22.))
        .h(px(9.))
        .child(div().absolute().left(px(0.)).top(px(0.)).child(icon_svg_t(icons::POP_POINTER_OUT, 22., 9., c(0xC9C9CC))))
        .child(div().absolute().left(px(1.)).top(px(0.7)).child(icon_svg_t(icons::POP_POINTER_IN, 20., 8., c(0xFCFCFC))))
}

fn pop_card(id: &'static str, pop: PopoverState, w: f32, bg: u32, arrow: f32) -> Stateful<Div> {
    div()
        .id(id)
        .absolute()
        .left(px(pop.x))
        .top(px(pop.y))
        .w(px(w))
        .rounded(px(16.))
        .bg(c(bg))
        .border_1()
        .border_color(c(0xDADADC))
        .shadow(vec![BoxShadow {
            color: ca(0x000000, 0.16),
            offset: point(px(0.), px(10.)),
            blur_radius: px(30.),
            spread_radius: px(0.),
            inset: false,
        }])
        .flex()
        .flex_col()
        .child(pop_pointer(arrow))
        .on_mouse_down(
            MouseButton::Left,
            cx_stop(),
        )
}

// gpui listener that only stops propagation needs a Context; this helper keeps pop_card callable
// without threading `cx` through its signature.
fn cx_stop() -> impl Fn(&MouseDownEvent, &mut Window, &mut App) {
    |_, _, cx| cx.stop_propagation()
}

fn pop_divider() -> Div {
    div().h(px(1.)).mx(px(12.)).my(px(6.)).bg(c(0xE3E3E5))
}

fn fmt_row_base(id: &'static str, ctx: &mut Context<NotesApp>, cmd: FormatCmd) -> Stateful<Div> {
    div()
        .id(id)
        .relative()
        .h(px(31.))
        .mx(px(6.))
        .rounded(px(7.))
        .flex()
        .flex_row()
        .items_center()
        .cursor_pointer()
        .hover(|s| s.bg(ca(0x000000, 0.055)))
        .on_click(ctx.listener(move |this, _: &ClickEvent, window, cx| this.format_cmd(cmd, window, cx)))
}

fn format_popover(this: &NotesApp, pop: PopoverState, cx: &mut Context<NotesApp>) -> AnyElement {
    use leaf_editor::BlockKind;
    // Which paragraph style the caret is in (0 = 正文) and the inline marks, for the check mark
    // and the lit buttons.
    let (active, bold, italic, underline, strike, hy, hp) = match &this.editor {
        Some(ed) => {
            let s = ed.read(cx);
            let id = s.core.sel.head.block;
            let active = match s.core.kind_of(id) {
                Some(BlockKind::Heading { level: 1, .. }) => 1,
                Some(BlockKind::Heading { level: 2, .. }) => 2,
                Some(BlockKind::Heading { .. }) => 3,
                Some(BlockKind::Bullet) => 4,
                Some(BlockKind::Ordered { .. }) => 6,
                Some(BlockKind::Quote) => 7,
                Some(BlockKind::Code { .. }) => 5,
                _ => 0,
            };
            (
                active,
                s.mark_active(|m| m.bold),
                s.mark_active(|m| m.italic),
                s.mark_active(|m| m.underline),
                s.mark_active(|m| m.strike),
                s.mark_active(|m| m.bg_color.as_ref().is_some_and(|c| c.0 == "light-yellow")),
                s.mark_active(|m| m.bg_color.as_ref().is_some_and(|c| c.0 == "light-purple")),
            )
        }
        None => (0, false, false, false, false, false, false),
    };

    // ── 第一行：B I U S │ 荧光笔 ● ──
    let mark_btn = |cx: &mut Context<NotesApp>, id: &'static str, cmd: FormatCmd, on: bool, el: AnyElement| -> AnyElement {
        div()
            .id(id)
            .size(px(30.))
            .rounded(px(7.))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .when(on, |d| d.bg(c(0xE2E2E4)))
            .hover(|s| s.bg(ca(0x000000, 0.055)))
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.format_cmd(cmd, window, cx)))
            .child(el)
            .into_any_element()
    };
    let bold_el = div().ui(17.0, 700.0).text_color(c(0x1D1D1D)).child("B").into_any_element();
    let italic_el = div()
        .font(Font {
            family: "Georgia".into(),
            features: FontFeatures::default(),
            fallbacks: None,
            weight: FontWeight(400.0),
            style: FontStyle::Italic,
        })
        .text_size(px(18.))
        .text_color(c(0x1D1D1D))
        .child("I")
        .into_any_element();
    let under_el = div().ui(17.0, 400.0).text_color(c(0x1D1D1D)).underline().child("U").into_any_element();
    let strike_el = div().ui(17.0, 400.0).text_color(c(0x1D1D1D)).line_through().child("S").into_any_element();
    let pen_el = icon_svg_t(icons::HILITE_PEN, 24., 21., if hy { c(0x1D1D1D) } else { c(0x1D1D1D) }).into_any_element();
    let dot = div()
        .id("fmt-purple")
        .size(px(9.5))
        .rounded_full()
        .bg(c(if hp { 0x8E3FE0 } else { 0xBF5AF2 }))
        .cursor_pointer()
        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
            this.format_cmd(FormatCmd::HilitePurple, window, cx)
        }))
        .into_any_element();

    let marks_row = div()
        .flex()
        .flex_row()
        .items_center()
        .h(px(40.))
        .pl(px(9.))
        .pr(px(6.))
        .gap(px(1.))
        .child(mark_btn(cx, "fmt-bold", FormatCmd::Bold, bold, bold_el))
        .child(mark_btn(cx, "fmt-italic", FormatCmd::Italic, italic, italic_el))
        .child(mark_btn(cx, "fmt-underline", FormatCmd::Underline, underline, under_el))
        .child(mark_btn(cx, "fmt-strike", FormatCmd::Strike, strike, strike_el))
        .child(div().w(px(1.)).h(px(22.)).mx(px(5.)).bg(c(0xD9D9DC)))
        .child(mark_btn(cx, "fmt-hilite", FormatCmd::HiliteYellow, hy, pen_el))
        .child(div().ml(px(2.)).child(dot));

    // ── 段落样式 + 行内样式 + 列表 + 引用 ──
    let check = |on: bool| -> AnyElement {
        if on {
            div()
                .absolute()
                .left(px(7.))
                .top(px(0.))
                .h(px(31.))
                .flex()
                .items_center()
                .child(icon_svg(icons::CHECK_MARK, 12., 12.))
                .into_any_element()
        } else {
            div().into_any_element()
        }
    };
    let style_item = |cx: &mut Context<NotesApp>, id: &'static str, cmd: FormatCmd, on: bool, label: &'static str, size: f32, weight: f32, dy: f32| -> AnyElement {
        fmt_row_base(id, cx, cmd)
            .child(check(on))
            .child(
                div()
                    .pl(px(31.))
                    .mt(px(dy))
                    .child(div().ui(size, weight).text_color(c(0x1D1D1D)).child(label)),
            )
            .into_any_element()
    };
    let list_item = |cx: &mut Context<NotesApp>, id: &'static str, cmd: FormatCmd, on: bool, glyph: &'static str, gl_size: f32, gl_w: f32, label: &'static str| -> AnyElement {
        fmt_row_base(id, cx, cmd)
            .child(check(on))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .pl(px(31.))
                    .child(
                        div()
                            .w(px(gl_w))
                            .flex()
                            .justify_center()
                            .child(div().ui(gl_size, 400.0).text_color(c(0x1D1D1D)).mt(px(1.5)).child(glyph)),
                    )
                    .child(div().ui(14.0, 400.0).text_color(c(0x1D1D1D)).child(label)),
            )
            .into_any_element()
    };

    let card = pop_card("pop-format", pop, 190., 0xFCFCFC, 84.)
        .child(marks_row)
        .child(div().h(px(1.)).mx(px(12.)).mb(px(5.)).bg(c(0xE3E3E5)))
        .child(style_item(cx, "fmt-h1", FormatCmd::H1, active == 1, "标题", 17.5, 700., 0.5))
        .child(style_item(cx, "fmt-h2", FormatCmd::H2, active == 2, "小标题", 15.5, 700., 0.5))
        .child(style_item(cx, "fmt-h3", FormatCmd::H3, active == 3, "副标题", 13.5, 700., 0.5))
        .child(style_item(cx, "fmt-body", FormatCmd::Body, active == 0, "正文", 14.0, 400., 0.5))
        .child(style_item(cx, "fmt-mono", FormatCmd::Mono, active == 5, "等宽样式", 13.5, 400., 0.5))
        .child(div().h(px(8.)))
        .child(list_item(cx, "fmt-bullet", FormatCmd::Bullet, active == 4, "•", 15.0, 12., "项目符号列表"))
        .child(list_item(cx, "fmt-dash", FormatCmd::Dash, false, "–", 14.0, 12., "短划线列表"))
        .child(list_item(cx, "fmt-numbered", FormatCmd::Numbered, active == 6, "1.", 14.0, 14., "编号列表"))
        .child(pop_divider())
        .child(
            fmt_row_base("fmt-quote", cx, FormatCmd::Quote)
                .child(check(active == 7))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .pl(px(31.))
                        .gap(px(7.))
                        .child(div().w(px(2.5)).h(px(13.)).rounded(px(1.)).bg(c(0x3A3A3C)))
                        .child(div().ui(14.0, 400.0).text_color(c(0x1D1D1D)).child("块引用")),
                ),
        )
        .child(div().h(px(9.)));

    card.into_any_element()
}

fn attach_popover(_this: &NotesApp, pop: PopoverState, cx: &mut Context<NotesApp>) -> AnyElement {
    let item = |id: &'static str, cmd: AttachCmd, label: &'static str| -> AnyElement {
        div()
            .id(id)
            .h(px(29.))
            .mx(px(6.))
            .rounded(px(7.))
            .flex()
            .items_center()
            .pl(px(9.))
            .cursor_pointer()
            .hover(|s| s.bg(ca(0x000000, 0.055)))
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.attach_cmd(cmd, window, cx)))
            .child(div().ui(14.0, 400.0).text_color(c(0x1D1D1D)).mt(px(1.)).child(label))
            .into_any_element()
    };
    let disabled = |id: &'static str, data: &'static str, w: f32, h: f32, label: &'static str| -> AnyElement {
        div()
            .id(id)
            .h(px(28.))
            .mx(px(6.))
            .flex()
            .items_center()
            .pl(px(8.))
            .gap(px(7.))
            .child(icon_svg_t(data, w, h, c(0xA9A9AC)))
            .child(div().ui(13.5, 400.0).text_color(c(0xA3A3A6)).mt(px(1.)).child(label))
            .into_any_element()
    };
    pop_card("pop-attach", pop, 156., 0xFBFBF8, 66.)
        .pt(px(5.))
        .pb(px(6.))
        .child(item("att-image", AttachCmd::Image, "选取照片或视频"))
        .child(item("att-audio", AttachCmd::Audio, "录音"))
        .child(item("att-file", AttachCmd::File, "附加文件"))
        .child(div().h(px(1.)).mx(px(12.)).my(px(5.)).bg(c(0xE3E3E5)))
        .child(disabled("att-camera", icons::CAMERA, 17., 15., "拍照"))
        .child(disabled("att-scan", icons::SCAN_DOC, 16., 16., "扫描文稿"))
        .child(disabled("att-draw", icons::SQUIGGLE, 16., 16., "添加速绘"))
        .into_any_element()
}


/// Rows for 设置 › 文档库: each library's folder on disk (relative to the app root or a custom
/// path chosen with 添加文件夹, Quiet.md's folders.json model).
fn self_libraries_rows(this: &NotesApp) -> Vec<AnyElement> {
    this.libraries
        .iter()
        .map(|l| {
            let root = l.disk_root(&this.store.root);
            let where_ = if l.path.is_some() { root.display().to_string() } else { format!("{}（相对应用目录）", l.dir) };
            set_row(l.name.clone(), Some(where_), div())
        })
        .collect()
}

/// 设置 › 代码运行: the self-hosted runner service used by code blocks' ▶ 运行 / 更多 › 运行代码块.
fn set_page_runner(this: &NotesApp, window: &mut Window, cx: &mut Context<NotesApp>) -> AnyElement {
    let enabled = this.runner_cfg.enabled;
    let t = this.runner_cfg.timeout_ms;
    let t_idx = if t <= 5000 { 0 } else if t <= 10000 { 1 } else { 2 };
    let url_focused = input_focused(&this.runner_url_input, window, cx);
    let token_focused = input_focused(&this.runner_token_input, window, cx);
    let rows = vec![
        set_row(
            "启用代码运行",
            Some("关闭后代码块上的「▶ 运行」和 更多 › 运行代码块 都不可用。".to_string()),
            set_switch("runner-enabled", enabled).on_click(cx.listener(|this, _: &ClickEvent, _w, cx| {
                this.runner_cfg.enabled = !this.runner_cfg.enabled;
                this.runner_cfg.save(&this.store.root);
                cx.notify();
            })),
        ),
        set_row(
            "Runner URL",
            Some("自建 apple-notes-runner 的地址，例如 http://47.92.217.191:50002；环境变量 APPLE_NOTES_RUNNER_URL 可覆盖。".to_string()),
            ai_set_field("runner-url", &this.runner_url_input, url_focused, 260.),
        ),
        set_row(
            "Runner Token",
            Some("与服务器 RUNNER_TOKEN 一致的 Bearer Token；环境变量 APPLE_NOTES_RUNNER_TOKEN 可覆盖。".to_string()),
            ai_secret_field("runner-token", &this.runner_token_input, token_focused, 260.),
        ),
        set_row(
            "超时",
            Some("单次运行的最长时间（服务器端上限 30 秒）。".to_string()),
            set_segmented(
                "runner-timeout",
                &["5 秒", "10 秒", "30 秒"],
                t_idx,
                |this, i, cx| {
                    this.runner_cfg.timeout_ms = [5000u64, 10000, 30000][i];
                    this.runner_cfg.save(&this.store.root);
                    cx.notify();
                },
                cx,
            ),
        ),
    ];
    let _ = window;
    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(32.))
        .child(set_group("set-group-runner", Some("远程代码运行"), rows))
        .child(set_group(
            "set-group-runner-about",
            None,
            vec![set_row(
                "使用方式",
                Some("把光标放进代码块（python / bash / node / rust），点代码块标题栏的「▶ 运行」或工具栏 更多 › 运行代码块；结果流式显示在文档左下角，可停止、关闭或「插入结果」。只发送代码块文本给 Runner；AI 生成的代码不会自动运行。".to_string()),
                div(),
            )],
        ))
        .into_any_element()
}

fn set_page_sync(this: &NotesApp, window: &mut Window, cx: &mut Context<NotesApp>) -> AnyElement {
    let cfg = this.sync.config();
    let enabled = cfg.enabled;
    let missing = cfg.missing();
    let status = this.sync.status.clone();
    let status_text = status.label();
    let status_color = match &status {
        crate::sync::SyncStatus::Error(_) => 0xC0392B,
        crate::sync::SyncStatus::Syncing => 0xFAAB1F,
        _ => 0x6E6E73,
    };
    let f_ep = input_focused(&this.sync_endpoint_input, window, cx);
    let f_rg = input_focused(&this.sync_region_input, window, cx);
    let f_bk = input_focused(&this.sync_bucket_input, window, cx);
    let f_pf = input_focused(&this.sync_prefix_input, window, cx);
    let f_ak = input_focused(&this.sync_access_input, window, cx);
    let f_sk = input_focused(&this.sync_secret_input, window, cx);
    let f_pp = input_focused(&this.sync_pass_input, window, cx);
    let f_rcv = input_focused(&this.sync_recovery_input, window, cx);

    let status_ctrl = div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(8.))
        .child(div().ui(13.0, 500.0).text_color(c(status_color)).child(status_text))
        .child(
            set_button("sync-now", "立即同步", enabled, true)
                .when(enabled, |d| d.on_click(cx.listener(|this, _: &ClickEvent, _w, cx| {
                    this.sync_now();
                    cx.notify();
                }))),
        )
        .child(
            set_button("sync-probe", "测试连接", enabled, false)
                .when(enabled, |d| d.on_click(cx.listener(|this, _: &ClickEvent, _w, cx| {
                    this.sync_probe();
                    cx.notify();
                }))),
        )
        .child(
            set_button("sync-recovery", "显示恢复码", enabled, false)
                .when(enabled, |d| d.on_click(cx.listener(|this, _: &ClickEvent, _w, cx| {
                    this.sync.show_recovery();
                    cx.notify();
                }))),
        );

    let mut synced_names: Vec<String> = vec![crate::store::QUICK_DIR.to_string()];
    synced_names.extend(this.libraries.iter().map(|l| {
        if l.hidden {
            format!("{}（已隐藏）", l.name)
        } else {
            l.name.clone()
        }
    }));
    let hint = if missing.is_empty() {
        format!(
            "总空间：{}v1/ —— 将同步 {} 个子空间：{}（另一台设备填同一组 endpoint / bucket / prefix / 口令 即可，不需要其它 ID）",
            if cfg.prefix.is_empty() { String::new() } else { format!("{}/", cfg.prefix.trim_matches('/')) },
            synced_names.len(),
            if synced_names.is_empty() { "（无子空间）".to_string() } else { synced_names.join("、") }
        )
    } else {
        format!("缺少配置：{}", missing.join("、"))
    };

    let rows = vec![
        set_row(
            "启用 S3 同步",
            Some("把所有可见文档库的 .md 与 assets 端到端加密后同步到 S3 兼容存储（AWS S3 / R2 / 缤纷云 / B2 / MinIO），无需选择库。与 iCloud 云盘二选一，不要同时开启。".to_string()),
            set_switch("sync-enabled", enabled).on_click(cx.listener(|this, _: &ClickEvent, _w, cx| {
                let on = !this.sync.config().enabled;
                this.sync.update(|c| c.enabled = on);
                if on {
                    this.sync_now();
                }
                cx.notify();
            })),
        ),
        set_row("Endpoint", Some("例如 https://s3.bitiful.net 或 https://<account>.r2.cloudflarestorage.com".to_string()), ai_set_field("sync-endpoint", &this.sync_endpoint_input, f_ep, 260.)),
        set_row("Region", Some("例如 cn-east-1、auto（R2）、us-east-1".to_string()), ai_set_field("sync-region", &this.sync_region_input, f_rg, 260.)),
        set_row("Bucket", Some("存储桶名称".to_string()), ai_set_field("sync-bucket", &this.sync_bucket_input, f_bk, 260.)),
        set_row("前缀", Some("可选：桶内路径前缀，留空为桶根".to_string()), ai_set_field("sync-prefix", &this.sync_prefix_input, f_pf, 260.)),
        set_row("Access Key", Some("建议只授予该前缀 Get/Put 权限的子账号密钥".to_string()), ai_set_field("sync-access", &this.sync_access_input, f_ak, 260.)),
        set_row("Secret Key", Some("保存在系统钥匙串（Keychain / Credential Manager），不写入 .conf/sync.json".to_string()), ai_secret_field("sync-secret", &this.sync_secret_input, f_sk, 260.)),
        set_row("口令", Some("端到端加密口令，保存在系统钥匙串、不会上传；请牢记并保存恢复码（丢失无法找回）".to_string()), ai_secret_field("sync-pass", &this.sync_pass_input, f_pp, 260.)),
        set_row("恢复码（可选）", Some("忘记口令或换设备时填恢复码代替口令；只在本次运行内存中使用，不落盘".to_string()), ai_secret_field("sync-recovery", &this.sync_recovery_input, f_rcv, 260.)),
        set_row("状态", Some(hint), status_ctrl),
    ];
    let mut rows = rows;
    if let Some(code) = &this.sync.recovery_code {
        rows.push(set_row(
            "恢复码",
            Some("离线保存：忘记口令或换设备时用它解锁同一份 vault（等同密钥，切勿外泄）".to_string()),
            div().flex_none().ui(12.0, 500.0).text_color(c(0x1D1D1D)).child(code.clone()),
        ));
    }
    let logs: Vec<AnyElement> = this
        .sync
        .last_log
        .iter()
        .rev()
        .take(10)
        .map(|l| set_row("日志", None, div().ui(12.0, 400.0).text_color(c(SET_MUTED)).child(l.clone())))
        .collect();
    let mut col = div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(32.))
        .child(set_group("set-group-sync", Some("S3 同步（端到端加密）"), rows));
    if !logs.is_empty() {
        col = col.child(set_group("set-group-sync-log", Some("最近同步记录"), logs));
    }
    col.child(set_group(
        "set-group-sync-about",
        None,
        vec![set_row(
            "说明",
            Some("同步是端到端加密的：远端只有密文、没有文件名。多设备编辑同一篇笔记会自动三路合并，冲突按确定性规则取舍并把落败版本存入历史；不会弹出冲突对话框。首次启用会生成 vault.json；换设备时填写同一组 S3 配置与口令（或恢复码）即可，所有子空间（含隐藏的与快速备忘录）会自动出现。".to_string()),
            set_button("sync-reset", "重新初始化远端", true, false)
                .on_click(cx.listener(|this, _: &ClickEvent, _w, cx| {
                    this.sync_reset_remote();
                    cx.notify();
                })),
        )],
    ))
    .into_any_element()
}

/* ═══════════════════════════ AI 助手 panel ═══════════════════════════ */

fn ai_panel(this: &NotesApp, window: &mut Window, cx: &mut Context<NotesApp>) -> AnyElement {
    let Some(sess) = this.ai_session.as_ref() else { return div().into_any_element() };
    let vw = f32::from(window.viewport_size().width);
    let w = if vw < 620.0 { (vw - 20.0).max(280.0) } else { 380.0 };
    let running = matches!(sess.status, AiStatus::Thinking | AiStatus::Streaming | AiStatus::WaitingApproval);

    // header
    let mut header = div()
        .flex_none()
        .px(px(14.))
        .py(px(10.))
        .flex()
        .items_center()
        .gap(px(8.))
        .border_b_1()
        .border_color(c(0xE6E6E8))
        .child(div().flex_none().ui(14.0, 600.0).text_color(c(INK)).child("AI 助手"))
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .ui(12.0, 400.0)
                .text_color(c(0x6E6E73))
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .child(sess.note_title.clone()),
        )
        .child(
            div()
                .id("ai-clear")
                .flex_none()
                .px(px(6.))
                .py(px(3.))
                .rounded(px(6.))
                .ui(12.0, 500.0)
                .text_color(c(0x4A4A4C))
                .cursor_pointer()
                .hover(|s| s.bg(c(0xF0F0F2)))
                .on_click(cx.listener(|this, _: &ClickEvent, _w, cx| this.ai_clear(cx)))
                .child("新会话"),
        )
        .child(
            div()
                .id("ai-close")
                .flex_none()
                .size(px(26.))
                .rounded_full()
                .bg(pill_bg())
                .border_1()
                .border_color(c(0xB4B4B4))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .hover(|s| s.opacity(0.85))
                .on_click(cx.listener(|this, _: &ClickEvent, _w, cx| this.close_ai(cx)))
                .child(icon_svg_t(icons::X, 13., 13., c(0x1D1D1D))),
        );

    // conversation
    let mut items: Vec<AnyElement> = Vec::new();
    for (i, it) in sess.ui.iter().enumerate() {
        match it {
            UiItem::User(text) => {
                items.push(
                    div()
                        .w_full()
                        .flex()
                        .justify_end()
                        .child(
                            div()
                                .max_w(px(w - 56.))
                                .rounded(px(12.))
                                .bg(ca(0xFAAB1F, 0.16))
                                .px(px(10.))
                                .py(px(7.))
                                .ui(13.0, 400.0)
                                .line_height(px(19.0))
                                .text_color(c(INK))
                                .child(text.clone()),
                        )
                        .into_any_element(),
                );
            }
            UiItem::Assistant(text) => {
                let mut col = div().w_full().flex().flex_col().gap(px(1.)).px(px(2.)).ui(13.0, 400.0).line_height(px(20.0)).text_color(c(INK));
                if text.is_empty() {
                    col = col.child(div().ui(12.0, 400.0).text_color(c(0x8E8E93)).child("…"));
                } else {
                    for line in text.split('\n') {
                        if line.trim().is_empty() {
                            col = col.child(div().h(px(6.)));
                        } else {
                            col = col.child(div().child(line.to_string()));
                        }
                    }
                }
                items.push(col.into_any_element());
            }
            UiItem::Thinking(text) => {
                let preview: String = text.chars().rev().take(400).collect::<String>().chars().rev().collect();
                items.push(
                    div()
                        .w_full()
                        .px(px(2.))
                        .ui(11.5, 400.0)
                        .line_height(px(17.0))
                        .text_color(c(0x8E8E93))
                        .child(preview)
                        .into_any_element(),
                );
            }
            UiItem::Notice(msg) => {
                items.push(
                    div()
                        .w_full()
                        .rounded(px(10.))
                        .bg(c(0xF2F2F4))
                        .border_1()
                        .border_color(c(0xE2E2E4))
                        .px(px(10.))
                        .py(px(7.))
                        .ui(12.0, 400.0)
                        .line_height(px(17.0))
                        .text_color(c(0x6E6E73))
                        .child(msg.clone())
                        .into_any_element(),
                );
            }
            UiItem::Error(msg) => {
                items.push(
                    div()
                        .w_full()
                        .rounded(px(10.))
                        .bg(ca(0xFF3B30, 0.08))
                        .border_1()
                        .border_color(ca(0xFF3B30, 0.22))
                        .px(px(10.))
                        .py(px(7.))
                        .ui(12.5, 400.0)
                        .line_height(px(18.0))
                        .text_color(c(0xB3261E))
                        .child(msg.clone())
                        .into_any_element(),
                );
            }
            UiItem::Tool { call_id, summary, status, result, .. } => {
                let (dot, status_text) = match status {
                    ToolStatus::Running => (0xFAAB1F, "运行中…"),
                    ToolStatus::WaitingApproval => (0xFAAB1F, "等待确认"),
                    ToolStatus::Done => (0x34C759, "已完成"),
                    ToolStatus::Rejected => (0x8E8E93, "已拒绝"),
                    ToolStatus::Failed => (0xFF3B30, "失败"),
                };
                let mut card = div()
                    .w_full()
                    .rounded(px(10.))
                    .bg(c(0xF7F7F9))
                    .border_1()
                    .border_color(c(0xE7E7EA))
                    .px(px(10.))
                    .py(px(8.))
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(div().flex_none().size(px(6.)).rounded_full().bg(c(dot)))
                            .child(div().flex_1().min_w(px(0.)).ui(12.5, 500.0).text_color(c(INK)).child(summary.clone()))
                            .child(div().flex_none().ui(11.0, 400.0).text_color(c(0x8E8E93)).child(status_text)),
                    );
                if !result.is_empty() {
                    card = card.child(div().ui(11.5, 400.0).text_color(c(0x6E6E73)).child(result.clone()));
                }
                if *status == ToolStatus::WaitingApproval {
                    if let Some(p) = sess.pending.as_ref().filter(|p| &p.call_id == call_id) {
                        let mut pv = div()
                            .w_full()
                            .rounded(px(8.))
                            .bg(rgb(0xffffff))
                            .border_1()
                            .border_color(c(0xE4E4E6))
                            .px(px(8.))
                            .py(px(6.))
                            .flex()
                            .flex_col()
                            .gap(px(2.));
                        let mut lines = 0;
                        for line in p.preview.lines() {
                            if lines >= 14 {
                                pv = pv.child(div().ui(11.0, 400.0).text_color(c(0x8E8E93)).child("…"));
                                break;
                            }
                            pv = pv.child(div().ui(12.0, 400.0).line_height(px(17.0)).text_color(c(INK)).child(if line.is_empty() { " ".to_string() } else { line.to_string() }));
                            lines += 1;
                        }
                        card = card.child(pv);
                        let idx = i;
                        card = card.child(
                            div()
                                .flex()
                                .items_center()
                                .justify_end()
                                .gap(px(6.))
                                .pt(px(2.))
                                .child(
                                    div()
                                        .id(SharedString::from(format!("ai-reject-{idx}")))
                                        .h(px(26.))
                                        .px(px(10.))
                                        .rounded(px(7.))
                                        .bg(c(0xE7E7E7))
                                        .flex()
                                        .items_center()
                                        .cursor_pointer()
                                        .hover(|s| s.bg(c(0xDDDDDD)))
                                        .on_click(cx.listener(|this, _: &ClickEvent, _w, cx| this.ai_reject(cx)))
                                        .child(div().ui(12.5, 500.0).text_color(c(INK)).child("拒绝")),
                                )
                                .child(
                                    div()
                                        .id(SharedString::from(format!("ai-approve-{idx}")))
                                        .h(px(26.))
                                        .px(px(12.))
                                        .rounded(px(7.))
                                        .bg(c(0xFAAB1F))
                                        .flex()
                                        .items_center()
                                        .cursor_pointer()
                                        .hover(|s| s.opacity(0.85))
                                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.ai_approve(window, cx)))
                                        .child(div().ui(12.5, 600.0).text_color(rgb(0xffffff)).child("应用")),
                                ),
                        );
                    }
                }
                items.push(card.into_any_element());
            }
        }
    }

    let mut body = div()
        .id("ai-scroll")
        .flex_1()
        .min_h(px(0.))
        .overflow_y_scroll()
        .track_scroll(&this.ai_scroll)
        .flex()
        .flex_col();
    if items.is_empty() {
        // Empty conversation: the hint sits in the middle of the chat area.
        body = body.child(
            div().flex_1().w_full().flex().items_center().justify_center().px(px(28.)).child(
                div()
                    .text_center()
                    .ui(12.5, 400.0)
                    .line_height(px(19.0))
                    .text_color(c(0x6E6E73))
                    .child("让 AI 改写、整理或新建笔记；写入前会请你确认。"),
            ),
        );
    } else {
        let mut list = div().w_full().flex().flex_col().gap(px(10.)).px(px(12.)).py(px(10.));
        for it in items {
            list = list.child(it);
        }
        let status_line = match sess.status {
            AiStatus::Thinking => Some("正在思考…"),
            AiStatus::Streaming => Some("正在生成…"),
            AiStatus::WaitingApproval => Some("等待你确认写入操作"),
            AiStatus::Paused => Some("已暂停（点击「继续」恢复）"),
            AiStatus::Cancelled => Some("已停止"),
            _ => None,
        };
        if let Some(t) = status_line {
            list = list.child(div().px(px(2.)).ui(11.5, 400.0).text_color(c(0x8E8E93)).child(t));
        }
        body = body.child(list);
    }

    // composer
    let val = this.ai_input.read(cx).value().trim().to_string();
    let focused = input_focused(&this.ai_input, window, cx);
    let mut footer = div().flex_none().border_t_1().border_color(c(0xE6E6E8)).p(px(10.)).flex().items_center().gap(px(8.));
    footer = footer.child(
        div()
            .flex_1()
            .min_w(px(0.))
            .h(px(34.))
            .rounded(px(10.))
            .bg(rgb(0xffffff))
            .when(focused, |d| d.border_2().border_color(c(0xF3C670)))
            .when(!focused, |d| d.border_1().border_color(c(0xE4E4E6)))
            .flex()
            .items_center()
            .px(px(8.))
            .child(
                div().flex_1().min_w(px(0.)).child(
                    Input::new(&this.ai_input)
                        .id("ai-input")
                        .appearance(false)
                        .bordered(false)
                        .h(px(26.))
                        .w_full()
                        .px(px(0.))
                        .text_size(px(13.0))
                        .text_color(c(INK)),
                ),
            ),
    );
    if sess.status == AiStatus::Paused {
        footer = footer.child(
            div()
                .id("ai-continue")
                .flex_none()
                .h(px(34.))
                .px(px(12.))
                .rounded(px(10.))
                .bg(c(0xFAAB1F))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .hover(|s| s.opacity(0.85))
                .on_click(cx.listener(|this, _: &ClickEvent, _w, cx| this.ai_continue(cx)))
                .child(div().ui(13.0, 600.0).text_color(rgb(0xffffff)).child("继续")),
        );
    }
    if sess.status == AiStatus::Error && this.ai_retryable {
        footer = footer.child(
            div()
                .id("ai-retry")
                .flex_none()
                .h(px(34.))
                .px(px(12.))
                .rounded(px(10.))
                .bg(c(0xE7E7E7))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .hover(|s| s.bg(c(0xDDDDDD)))
                .on_click(cx.listener(|this, _: &ClickEvent, _w, cx| this.ai_retry(cx)))
                .child(div().ui(13.0, 500.0).text_color(c(INK)).child("重试")),
        );
    }
    if running {
        footer = footer.child(
            div()
                .id("ai-stop")
                .flex_none()
                .h(px(34.))
                .px(px(12.))
                .rounded(px(10.))
                .bg(c(0xE7E7E7))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .hover(|s| s.bg(c(0xDDDDDD)))
                .on_click(cx.listener(|this, _: &ClickEvent, _w, cx| this.ai_stop(cx)))
                .child(div().ui(13.0, 500.0).text_color(c(INK)).child("停止")),
        );
    } else {
        let can = !val.is_empty();
        footer = footer.child(
            div()
                .id("ai-send")
                .flex_none()
                .h(px(34.))
                .px(px(14.))
                .rounded(px(10.))
                .bg(c(if can { 0xFAAB1F } else { 0xE7E7E7 }))
                .flex()
                .items_center()
                .justify_center()
                .when(can, |d| d.cursor_pointer().hover(|s| s.opacity(0.85)))
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.ai_send(window, cx)))
                .child(div().ui(13.0, 600.0).text_color(if can { rgb(0xffffff) } else { rgb(0x8E8E93) }).child("发送")),
        );
    }

    div()
        .id("ai-panel")
        .absolute()
        .right(px(10.))
        .top(px(58.))
        .bottom(px(10.))
        .w(px(w))
        .rounded(px(16.))
        .bg(rgb(0xffffff))
        .border_1()
        .border_color(c(0xE2E2E4))
        .shadow(vec![BoxShadow { color: ca(0x000000, 0.18), offset: point(px(0.), px(10.)), blur_radius: px(34.), spread_radius: px(0.), inset: false }])
        .occlude()
        .flex()
        .flex_col()
        .overflow_hidden()
        .child(header)
        .child(body)
        .child(footer)
        .into_any_element()
}

/// A text field inside 设置 › AI 助手 (the settings filter's look).
fn ai_set_field(id: &'static str, input: &Entity<InputState>, focused: bool, placeholder_w: f32) -> Div {
    div()
        .flex_none()
        .w(px(placeholder_w))
        .h(px(32.))
        .rounded(px(10.))
        .bg(rgb(0xffffff))
        .when(focused, |d| d.border_2().border_color(c(0xF3C670)))
        .when(!focused, |d| d.border_1().border_color(c(SET_BORDER)))
        .flex()
        .items_center()
        .px(px(8.))
        .child(
            div().flex_1().min_w(px(0.)).child(
                Input::new(input)
                    .id(id)
                    .appearance(false)
                    .bordered(false)
                    .h(px(24.))
                    .w_full()
                    .px(px(0.))
                    .text_size(px(12.5))
                    .text_color(c(SET_TEXT)),
            ),
        )
}

/// The same field as `ai_set_field` for secrets: the value is masked by the input state and the
/// gpui-component mask toggle (eye) shows / hides it.
fn ai_secret_field(id: &'static str, input: &Entity<InputState>, focused: bool, placeholder_w: f32) -> Div {
    div()
        .flex_none()
        .w(px(placeholder_w))
        .h(px(32.))
        .rounded(px(10.))
        .bg(rgb(0xffffff))
        .when(focused, |d| d.border_2().border_color(c(0xF3C670)))
        .when(!focused, |d| d.border_1().border_color(c(SET_BORDER)))
        .flex()
        .items_center()
        .px(px(8.))
        .child(
            div().flex_1().min_w(px(0.)).child(
                Input::new(input)
                    .id(id)
                    .appearance(false)
                    .bordered(false)
                    .mask_toggle()
                    .h(px(24.))
                    .w_full()
                    .px(px(0.))
                    .text_size(px(12.5))
                    .text_color(c(SET_TEXT)),
            ),
        )
}

fn set_page_ai(this: &NotesApp, window: &mut Window, cx: &mut Context<NotesApp>) -> AnyElement {
    let provider = match this.ai_cfg.provider_kind() {
        crate::ai::ProviderKind::Anthropic => 0,
        crate::ai::ProviderKind::OpenAi => 1,
        crate::ai::ProviderKind::OpenAiResponses => 2,
    };
    let enabled = this.ai_cfg.enabled;
    let max_calls = this.ai_cfg.max_tool_calls;
    let calls_idx = if max_calls <= 10 { 0 } else if max_calls <= 25 { 1 } else { 2 };
    let mode = this.ai_cfg.mode_enum();
    let mode_idx = match mode {
        crate::ai::policy::Mode::Ask => 0,
        crate::ai::policy::Mode::Review => 1,
        crate::ai::policy::Mode::Full => 2,
    };
    let base_focused = input_focused(&this.ai_base_input, window, cx);
    let model_focused = input_focused(&this.ai_model_input, window, cx);
    let key_focused = input_focused(&this.ai_key_input, window, cx);

    let rows = vec![
        set_row(
            "启用 AI 助手",
            Some("关闭后工具栏的 AI 按钮不可用，不发送任何请求。".to_string()),
            set_switch("ai-enabled", enabled).on_click(cx.listener(|this, _: &ClickEvent, _w, cx| {
                this.ai_cfg.enabled = !this.ai_cfg.enabled;
                this.ai_cfg.save(&this.store.root);
                cx.notify();
            })),
        ),
        set_row(
            "模型服务",
            Some("Anthropic Messages、OpenAI 兼容 chat/completions，或 OpenAI Responses（/responses）。".to_string()),
            set_segmented(
                "ai-provider",
                &["Anthropic", "OpenAI 兼容", "Responses"],
                provider,
                |this, i, cx| {
                    this.ai_cfg.provider = ["anthropic", "openai", "openai-responses"][i.min(2)].into();
                    this.ai_cfg.save(&this.store.root);
                    cx.notify();
                },
                cx,
            ),
        ),
        set_row(
            "Base URL",
            Some("留空使用默认地址；OpenAI 兼容请包含 /v1，例如 http://127.0.0.1:11434/v1。".to_string()),
            ai_set_field("ai-base", &this.ai_base_input, base_focused, 240.),
        ),
        set_row(
            "模型",
            Some("例如 claude-sonnet-5-6、gpt-4o-mini 或本地模型名。".to_string()),
            ai_set_field("ai-model", &this.ai_model_input, model_focused, 240.),
        ),
        set_row(
            "API Key",
            Some("保存在本机应用目录的 ai.json（请勿分享该文件）；也可用环境变量 APPLE_NOTES_AI_API_KEY 覆盖（不会写入文件）。".to_string()),
            ai_secret_field("ai-key", &this.ai_key_input, key_focused, 240.),
        ),
        set_row(
            "权限模式",
            Some("询问：读写笔记外都先问你「应用/拒绝」；自动审核：写入先交审查模型判断（不允许或不确定再问你）；完全允许：写入直接执行（仍记录审计日志，可 ⌘Z 撤销当前笔记）。".to_string()),
            set_segmented(
                "ai-mode",
                &["询问", "自动审核", "完全允许"],
                mode_idx,
                |this, i, cx| {
                    this.ai_cfg.mode = ["ask", "review", "full"][i.min(2)].into();
                    this.ai_cfg.save(&this.store.root);
                    cx.notify();
                },
                cx,
            ),
        ),
        set_row(
            "单轮工具上限",
            Some("一轮里最多执行多少次工具调用，达到上限会暂停并可点「继续」（0 表示不限）。".to_string()),
            set_segmented(
                "ai-tool-calls",
                &["10", "25", "50"],
                calls_idx,
                |this, i, cx| {
                    this.ai_cfg.max_tool_calls = [10, 25, 50][i.min(2)];
                    this.ai_cfg.save(&this.store.root);
                    cx.notify();
                },
                cx,
            ),
        ),
    ];
    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(32.))
        .child(set_group("set-group-ai", None, rows))
        .child(set_group(
            "set-group-ai-about",
            None,
            vec![set_row(
                "工作方式",
                Some("AI 助手用工具读取当前笔记与选区、搜索/列出/读取整个笔记库；写操作（替换选区、插入、改写整篇、新建笔记）按权限模式先显示 diff 预览并等你点「应用」或交审查模型判断；每次工具调用的分类、风险与裁决记入 .conf/ai-audit/ 审计日志（默认保留 90 天）。修改当前笔记可一步 ⌘Z 撤销。".to_string()),
                div(),
            )],
        ))
        .into_any_element()
}


/// AI 快捷菜单 under the toolbar's intelegence icon: 校对 / 改写 tiles, style presets
/// (友好 / 正式 / 简洁), transforms (摘要 / 要点 / 列表 / 表格) and 创作… (free-form prompt).
fn ai_popover(_this: &NotesApp, pop: PopoverState, cx: &mut Context<NotesApp>) -> AnyElement {
    let w = 258.0;
    let arrow = (pop.click_x - pop.x - 11.0).clamp(14.0, w - 36.0);
    let top_btn = |cx: &mut Context<NotesApp>, id: &'static str, action: &'static str, icon: &'static str, label: &'static str| -> AnyElement {
        div()
            .id(id)
            .flex_1()
            .h(px(48.))
            .rounded(px(12.))
            .bg(c(0xE9E9EB))
            .hover(|s| s.bg(c(0xDFDFE2)))
            .flex()
            .items_center()
            .justify_center()
            .gap(px(7.))
            .cursor_pointer()
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.ai_quick_action(action, window, cx)))
            .child(icon_svg_t(icon, 18., 18., c(0x1D1D1D)))
            .child(div().ui(14.0, 500.0).line_height(px(18.0)).text_color(c(0x1D1D1D)).child(label))
            .into_any_element()
    };
    let row = |cx: &mut Context<NotesApp>, id: &'static str, action: &'static str, icon: &'static str, label: &'static str| -> AnyElement {
        div()
            .id(id)
            .h(px(30.))
            .mx(px(6.))
            .rounded(px(7.))
            .flex()
            .items_center()
            .gap(px(9.))
            .pl(px(10.))
            .cursor_pointer()
            .hover(|s| s.bg(ca(0x000000, 0.055)))
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.ai_quick_action(action, window, cx)))
            .child(icon_svg_t(icon, 17., 17., c(0x1D1D1D)))
            .child(div().ui(14.0, 400.0).line_height(px(17.0)).text_color(c(0x1D1D1D)).child(label))
            .into_any_element()
    };
    let card = pop_card("pop-ai", pop, w, 0xFBFBF9, arrow)
        .pt(px(8.))
        .pb(px(7.))
        .child(
            div()
                .px(px(8.))
                .flex()
                .gap(px(6.))
                .child(top_btn(cx, "ai-act-proof", "proof", icons::AI_PROOF, "校对"))
                .child(top_btn(cx, "ai-act-rewrite", "rewrite", icons::AI_REWRITE, "改写")),
        )
        .child(div().h(px(1.)).mx(px(12.)).my(px(6.)).bg(c(0xE3E3E5)))
        .child(row(cx, "ai-act-friendly", "friendly", icons::AI_SMILE, "友好"))
        .child(row(cx, "ai-act-formal", "formal", icons::AI_BRIEFCASE, "正式"))
        .child(row(cx, "ai-act-concise", "concise", icons::AI_EQUALS, "简洁"))
        .child(pop_divider())
        .child(row(cx, "ai-act-summary", "summary", icons::AI_SUMMARY, "摘要"))
        .child(row(cx, "ai-act-points", "points", icons::AI_POINTS, "要点"))
        .child(row(cx, "ai-act-list", "list", icons::AI_ROWS, "列表"))
        .child(row(cx, "ai-act-table", "table", icons::TABLE, "表格"))
        .child(pop_divider())
        .child(row(cx, "ai-act-create", "create", icons::AI_PEN, "创作…"));
    card.into_any_element()
}


/// 速记 (⌥Space): a small leaf-editor window over a scrim — title + Markdown body with the
/// editor's slash menu, like Quiet.md's quick capture. 保存 (⌘↩) writes it into 快速备忘录.
fn quick_capture_layer(this: &NotesApp, dlg: &crate::app::QuickCaptureDlg, window: &mut Window, cx: &mut Context<NotesApp>) -> AnyElement {
    let (vw, vh) = (f32::from(window.viewport_size().width), f32::from(window.viewport_size().height));
    let (dw, dh) = ((vw - 80.0).min(660.0).max(360.0), (vh - 80.0).min(520.0).max(280.0));
    let left = ((vw - dw) / 2.0).max(0.0);
    let top = ((vh - dh) / 2.0).max(0.0);
    div()
        .id("quick-capture-layer")
        .absolute()
        .left(px(0.))
        .top(px(0.))
        .size_full()
        .child(
            div()
                .id("quick-capture-scrim")
                .absolute()
                .left(px(0.))
                .top(px(0.))
                .size_full()
                .bg(ca(0x000000, 0.24))
                .occlude()
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.close_quick_capture(window, cx))),
        )
        .child(
            div()
                .id("quick-capture")
                .absolute()
                .left(px(left))
                .top(px(top))
                .w(px(dw))
                .h(px(dh))
                .rounded(px(16.))
                .bg(rgb(0xffffff))
                .border_1()
                .border_color(c(0xE2E2E4))
                .shadow(vec![
                    BoxShadow { color: ca(0x000000, 0.22), offset: point(px(0.), px(16.)), blur_radius: px(48.), spread_radius: px(0.), inset: false },
                    BoxShadow { color: ca(0x000000, 0.10), offset: point(px(0.), px(4.)), blur_radius: px(12.), spread_radius: px(0.), inset: false },
                ])
                .occlude()
                .overflow_hidden()
                .flex()
                .flex_col()
                .on_mouse_down(MouseButton::Left, cx_stop())
                .child(
                    div()
                        .flex_none()
                        .h(px(40.))
                        .px(px(12.))
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .border_b_1()
                        .border_color(c(0xECECEE))
                        .child(div().flex_1().min_w(px(0.)).ui(12.5, 600.0).text_color(c(0x6E6E73)).child("速记 · 保存到快速备忘录"))
                        .child(
                            div()
                                .id("quick-capture-cancel")
                                .flex_none()
                                .h(px(26.))
                                .px(px(10.))
                                .rounded(px(7.))
                                .bg(c(0xE7E7E7))
                                .flex()
                                .items_center()
                                .cursor_pointer()
                                .hover(|s| s.bg(c(0xDDDDDD)))
                                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.close_quick_capture(window, cx)))
                                .child(div().ui(12.5, 500.0).text_color(c(INK)).child("取消")),
                        )
                        .child(
                            div()
                                .id("quick-capture-save")
                                .flex_none()
                                .h(px(26.))
                                .px(px(12.))
                                .rounded(px(7.))
                                .bg(c(0xFAAB1F))
                                .flex()
                                .items_center()
                                .cursor_pointer()
                                .hover(|s| s.opacity(0.85))
                                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.save_quick_capture(window, cx)))
                                .child(div().ui(12.5, 600.0).text_color(rgb(0xffffff)).child("保存")),
                        ),
                )
                .child(
                    div()
                        .relative()
                        .flex_1()
                        .min_h(px(0.))
                        .overflow_hidden()
                        .child(
                            div()
                                .absolute()
                                .left(px(0.))
                                .right(px(0.))
                                .top(px(0.))
                                .bottom(px(0.))
                                .overflow_hidden()
                                .child(
                                    leaf_editor::Editor::new(&dlg.editor)
                                        .title(true)
                                        .outline(false)
                                        .doc_face(false)
                                        .handles(true)
                                        .refs(false)
                                        .scrollbars(true)
                                        .toolbar(false)
                                        .slash_menu(true)
                                        .context_menu(true)
                                        .lightbox(true),
                                ),
                        ),
                ),
        )
        .into_any_element()
}


/// A settings row whose control is a font-family dropdown button (current family or 默认).
fn font_row_button(cx: &mut Context<NotesApp>, id: &'static str, label: &'static str, desc: &'static str, current: &str, target: crate::app::FontTarget) -> AnyElement {
    let shown = if current.trim().is_empty() { "默认".to_string() } else { current.to_string() };
    let btn = div()
        .id(id)
        .flex_none()
        .min_w(px(160.))
        .max_w(px(240.))
        .h(px(32.))
        .px(px(10.))
        .rounded(px(10.))
        .bg(rgb(0xffffff))
        .border_1()
        .border_color(c(SET_BORDER))
        .flex()
        .items_center()
        .gap(px(8.))
        .cursor_pointer()
        .hover(|s| s.bg(c(0xF5F5F6)))
        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.open_font_picker(target, window, cx)))
        .child(div().flex_1().min_w(px(0.)).overflow_hidden().whitespace_nowrap().text_ellipsis().ui(13.0, 500.0).text_color(c(SET_TEXT)).child(shown))
        .child(div().flex_none().ui(12.0, 400.0).text_color(c(SET_MUTED)).child("⌄"));
    set_row(label, Some(desc.to_string()), btn)
}

/// Font picker panel: scrim + centered card with a search field and the installed families
/// (`leaf_editor::fonts::families`), a 默认 row at the top. Click picks, Esc / scrim closes.
fn font_picker_layer(this: &NotesApp, target: crate::app::FontTarget, window: &mut Window, cx: &mut Context<NotesApp>) -> AnyElement {
    let (vw, vh) = (f32::from(window.viewport_size().width), f32::from(window.viewport_size().height));
    let (dw, dh) = (420.0_f32, (vh - 120.0).min(520.0).max(280.0));
    let left = ((vw - dw) / 2.0).max(0.0);
    let top = ((vh - dh) / 2.0).max(0.0);
    let q = this.font_search.read(cx).value().trim().to_lowercase();
    let all = leaf_editor::fonts::families(cx);
    let mut list: Vec<String> = all.iter().filter(|f| q.is_empty() || f.to_lowercase().contains(&q)).cloned().collect();
    if !q.is_empty() { list.truncate(120); }
    let focused = input_focused(&this.font_search, window, cx);
    let mut rows = div().id("font-picker-list").flex().flex_col().flex_1().min_h(px(0.)).overflow_y_scroll().px(px(6.)).pb(px(8.));
    // 默认
    rows = rows.child(
        div()
            .id("font-pick-default")
            .h(px(32.))
            .px(px(10.))
            .rounded(px(7.))
            .flex()
            .items_center()
            .cursor_pointer()
            .hover(|s| s.bg(c(0x0A7AFF)).text_color(rgb(0xffffff)))
            .ui(13.0, 500.0)
            .text_color(c(SET_TEXT))
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.pick_font(None, window, cx)))
            .child("默认"),
    );
    for (i, name) in list.iter().enumerate() {
        let n = name.clone();
        let sample_font = Font { family: name.clone().into(), ..ui_font(400.0) };
        rows = rows.child(
            div()
                .id(("font-pick", i))
                .h(px(34.))
                .px(px(10.))
                .rounded(px(7.))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(10.))
                .cursor_pointer()
                .hover(|s| s.bg(c(0x0A7AFF)).text_color(rgb(0xffffff)))
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.pick_font(Some(n.clone()), window, cx)))
                .child(div().min_w(px(0.)).overflow_hidden().whitespace_nowrap().text_ellipsis().ui(13.0, 400.0).text_color(c(SET_TEXT)).child(name.clone()))
                .child(div().flex_none().font(sample_font).text_size(px(13.0)).text_color(c(0x8E8E93)).child("Aa 123")),
        );
    }
    if list.is_empty() {
        rows = rows.child(div().px(px(10.)).py(px(10.)).ui(12.5, 400.0).text_color(c(SET_MUTED)).child("没有匹配的字体"));
    }
    let title = match target {
        crate::app::FontTarget::Doc => "文档字体",
        crate::app::FontTarget::Ui => "界面字体",
        crate::app::FontTarget::Code => "代码字体",
        crate::app::FontTarget::Fallback => "第二字体",
    };
    div()
        .id("font-picker-layer")
        .absolute()
        .left(px(0.))
        .top(px(0.))
        .size_full()
        .child(
            div()
                .id("font-picker-scrim")
                .absolute()
                .left(px(0.))
                .top(px(0.))
                .size_full()
                .bg(ca(0x000000, 0.20))
                .occlude()
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.close_font_picker(window, cx))),
        )
        .child(
            div()
                .id("font-picker")
                .absolute()
                .left(px(left))
                .top(px(top))
                .w(px(dw))
                .h(px(dh))
                .rounded(px(14.))
                .bg(rgb(0xffffff))
                .border_1()
                .border_color(c(0xE2E2E4))
                .shadow(vec![BoxShadow { color: ca(0x000000, 0.20), offset: point(px(0.), px(14.)), blur_radius: px(44.), spread_radius: px(0.), inset: false }])
                .occlude()
                .on_mouse_down(MouseButton::Left, cx_stop())
                .flex()
                .flex_col()
                .overflow_hidden()
                .child(div().flex_none().px(px(14.)).py(px(10.)).flex().items_center().gap(px(8.))
                    .child(div().flex_1().ui(14.0, 600.0).text_color(c(INK)).child(format!("选择{title}")))
                    .child(div().id("font-picker-close").size(px(24.)).rounded_full().flex().items_center().justify_center().cursor_pointer().hover(|s| s.bg(c(0xF0F0F2))).on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.close_font_picker(window, cx))).child(icon_svg_t(icons::X, 12., 12., c(0x1D1D1D)))))
                .child(
                    div()
                        .flex_none()
                        .mx(px(12.))
                        .mb(px(8.))
                        .h(px(32.))
                        .rounded(px(10.))
                        .bg(rgb(0xffffff))
                        .when(focused, |d| d.border_2().border_color(c(0xF3C670)))
                        .when(!focused, |d| d.border_1().border_color(c(0xE4E4E6)))
                        .flex()
                        .items_center()
                        .px(px(8.))
                        .child(div().flex_1().min_w(px(0.)).child(Input::new(&this.font_search).id("font-search").appearance(false).bordered(false).h(px(24.)).w_full().px(px(0.)).text_size(px(13.0)).text_color(c(INK)))),
                )
                .child(rows),
        )
        .into_any_element()
}
