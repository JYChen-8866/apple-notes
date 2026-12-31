//! Application state for the Apple Notes prototype: the same behaviour as
//! apple-notes-prototype.html, drawn with gpui-base / gpui-kit primitives and leaf-editor,
//! backed by a Quiet.md-style real-folder library on disk (see `store.rs`).

use std::sync::Arc;
use std::time::Duration;

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::*;

use crate::data::{self, FolderId, Note};
use crate::store::{Fingerprint, Library, Store, TrashEntry};
use crate::ui;

/// Autosave debounce after the last editor change.
const SAVE_DEBOUNCE: Duration = Duration::from_millis(350);
/// How often the library on disk is checked for changes made outside the app.
const POLL_EVERY: Duration = Duration::from_millis(1500);

/// Minimal theme override on top of leaf's stock feishu theme (everything else stays feishu):
/// code blocks get the amber border and hover ring, and the primary accent matches.
pub const THEME_CSS: &str = ":root {\n  --theme-base: feishu;\n  --token-code-hover-ring: #F3C67099;\n  --token-primary-500: #F3C670;\n}\npre {\n  border-color: #F3C670;\n}\n.task:checked {\n  color: #FFFFFF;\n}\n";

/// A simple popup menu opened from the two "⋯" buttons.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuKind {
    EditorMore,
    ListMore,
    /// The 「所有已选 ⇕」 popup above the tag pills: match all or any selected tag.
    TagMode,
}

/// How a tag pill in the sidebar looks / behaves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PillState {
    /// not chosen
    Normal,
    /// chosen — the notes must have this tag (amber fill)
    Selected,
    /// double-clicked — the notes must not have this tag (amber outline, struck through)
    Excluded,
}

/// Apple Notes' tag filter: tags can be multi-selected, single click = include, double click
/// = exclude; the notes shown match ALL (or ANY, via the 「所有已选 ⇕」 menu) included tags and
/// none of the excluded ones. 「所有标签」 is its own mode: every note with at least one tag.
#[derive(Clone, Debug, Default)]
pub struct TagFilter {
    pub all_tags: bool,
    pub included: Vec<String>,
    pub excluded: Vec<String>,
    /// false = 所有已选 (AND), true = 任一已选 (OR)
    pub any: bool,
}

impl TagFilter {
    pub fn is_empty(&self) -> bool {
        !self.all_tags && self.included.is_empty() && self.excluded.is_empty()
    }

    /// Number of chosen tags (included + excluded).
    pub fn count(&self) -> usize {
        self.included.len() + self.excluded.len()
    }

    pub fn state_of(&self, tag: &str) -> PillState {
        let has = |v: &Vec<String>| v.iter().any(|x| x.eq_ignore_ascii_case(tag));
        if has(&self.excluded) {
            PillState::Excluded
        } else if has(&self.included) {
            PillState::Selected
        } else {
            PillState::Normal
        }
    }

    pub fn matches(&self, n: &Note) -> bool {
        let has = |t: &String| n.tags.iter().any(|x| x.eq_ignore_ascii_case(t));
        // an excluded tag rules the note out
        if self.excluded.iter().any(has) {
            return false;
        }
        if self.all_tags {
            return !n.tags.is_empty();
        }
        if self.included.is_empty() {
            return true;
        }
        if self.any {
            self.included.iter().any(has)
        } else {
            self.included.iter().all(has)
        }
    }
}

/// The two toolbar popovers: 格式 (paragraph styles + inline marks) and 附件 (photo / audio / file).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PopoverKind {
    Format,
    Attach,
}

#[derive(Clone, Copy, Debug)]
pub struct PopoverState {
    pub kind: PopoverKind,
    pub x: f32,
    pub y: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FormatCmd {
    Bold,
    Italic,
    Underline,
    Strike,
    HiliteYellow,
    HilitePurple,
    H1,
    H2,
    H3,
    Body,
    Mono,
    Bullet,
    Dash,
    Numbered,
    Quote,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AttachCmd {
    Image,
    Audio,
    File,
}

/// The plain toolbar buttons: 清单 / 表格 (a Markdown pipe table) / 标记 (yellow highlight).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolbarCmd {
    Checklist,
    Table,
    Markup,
}

pub struct MenuState {
    pub kind: MenuKind,
    pub x: f32,
    pub y: f32,
}

/// A sidebar folder the user made: either a real directory in the library (`filter == None`)
/// or a smart folder — a saved filter (`iCloud/.conf/smart-folders.json`) whose conditions the
/// note must match.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FolderEntry {
    pub name: String,
    pub filter: Option<data::SmartFolderDef>,
    /// Real directory path relative to the app root (e.g. `iCloud/工作`); `None` for smart
    /// folders and legacy name-only entries.
    pub dir: Option<String>,
}

impl FolderEntry {
    pub fn is_smart(&self) -> bool {
        self.filter.is_some()
    }

    pub fn dir_path(&self) -> &str {
        self.dir.as_deref().unwrap_or(&self.name)
    }

    pub fn matches(&self, n: &Note) -> bool {
        match &self.filter {
            Some(f) => f.matches(n),
            None => n.dir == self.dir_path(),
        }
    }
}

/// One row of the smart-folder builder: a document property (front-matter key + type), an
/// operator for that type and — for 列表 / 文本 / 数字 — a typed value in its text field.
#[derive(Clone)]
pub struct FilterRow {
    pub key: String,
    pub kind: data::PropKind,
    pub op: String,
    pub text: String,
    pub input: Option<Entity<InputState>>,
}

impl FilterRow {
    /// Every row except 复选框 takes a value (列表 / 文本 / 数字 typed text, 日期(和时间) a date).
    pub fn needs_value(&self) -> bool {
        self.kind != data::PropKind::Check
    }
    pub fn complete(&self) -> bool {
        !self.needs_value() || !self.text.trim().is_empty()
    }
    pub fn new(key: String, kind: data::PropKind) -> Self {
        FilterRow { key, kind, op: default_op(kind).to_string(), text: String::new(), input: None }
    }
}

/// The default operator of a property type.
pub fn default_op(kind: data::PropKind) -> &'static str {
    match kind {
        data::PropKind::List => "all",
        data::PropKind::Date | data::PropKind::DateTime => "is",
        data::PropKind::Number => "eq",
        data::PropKind::Check => "on",
        data::PropKind::Text => "contains",
    }
}

/// The operators offered for a property type, as `(id, label)`.
pub fn op_options(kind: data::PropKind) -> &'static [(&'static str, &'static str)] {
    match kind {
        data::PropKind::List => &[("all", "所有已选"), ("any", "任意已选")],
        data::PropKind::Text => &[("contains", "包含"), ("is", "等于"), ("not", "不是")],
        data::PropKind::Number => &[("eq", "等于"), ("gt", "大于"), ("lt", "小于")],
        data::PropKind::Check => &[("on", "已勾选"), ("off", "未勾选")],
        data::PropKind::Date | data::PropKind::DateTime => &[("is", "等于"), ("before", "早于"), ("after", "晚于")],
    }
}

pub fn op_label(kind: data::PropKind, op: &str) -> &'static str {
    op_options(kind).iter().find(|(id, _)| *id == op).map(|(_, l)| *l).unwrap_or("")
}

/// Width of the operator pill: 所有已选/任意已选 is the wider one.
pub fn op_pill_w(kind: data::PropKind) -> f32 {
    if kind == data::PropKind::List { 165.0 } else { 117.0 }
}

/// Sidebar row a context menu was opened on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SidebarTarget {
    Builtin(FolderId),
    Extra(usize),
}

/// The fly-out submenu of a sidebar context menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CtxSub {
    Sort,
    Group,
}

/// The sidebar context menu: 新建文件夹 / 重新命名文件夹 / 删除文件夹 / 排序方式 › /
/// 按日期分组 › / 编辑智能文件夹.
pub struct CtxMenu {
    pub target: SidebarTarget,
    pub x: f32,
    pub y: f32,
    pub sub: Option<CtxSub>,
    /// Inline rename field while 重新命名文件夹 is being edited.
    pub renaming: Option<Entity<InputState>>,
    _sub: Option<Subscription>,
}

/// The fly-out submenu of a note's context menu (标签 / 移动到).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoteSub {
    Tags,
    Move,
}

/// A note card's right-click menu: 在新窗口中打开备忘录 / 在上层文件夹中显示 / 置顶备忘录 /
/// 锁定备忘录 / 新建备忘录 / 复制备忘录 / 共享备忘录 / 标签 › / 移动到 › / 删除.
pub struct NoteMenu {
    pub note_id: String,
    pub x: f32,
    pub y: f32,
    pub sub: Option<NoteSub>,
    _sub: Option<Subscription>,
}

/// 排序方式: 按编辑日期 (file mtime) / 按创建日期 (the note's 时间 property) / 按标题.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SortMode {
    Edited,
    Created,
    Title,
}

impl SortMode {
    pub const ALL: [SortMode; 3] = [SortMode::Edited, SortMode::Created, SortMode::Title];
    pub fn label(self) -> &'static str {
        match self {
            SortMode::Edited => "按编辑日期",
            SortMode::Created => "按创建日期",
            SortMode::Title => "按标题",
        }
    }
}

/// 按日期分组: 关闭 / 日 / 周 / 月 / 年.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GroupMode {
    Off,
    Day,
    Week,
    Month,
    Year,
}

impl GroupMode {
    pub const ALL: [GroupMode; 5] = [GroupMode::Off, GroupMode::Day, GroupMode::Week, GroupMode::Month, GroupMode::Year];
    pub fn label(self) -> &'static str {
        match self {
            GroupMode::Off => "关闭",
            GroupMode::Day => "日",
            GroupMode::Week => "周",
            GroupMode::Month => "月",
            GroupMode::Year => "年",
        }
    }
}

/// Settings (设置): the pages in the sidebar's settings list, in order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingsPage {
    Appearance,
    Editing,
    Library,
    Shortcuts,
    About,
}

impl SettingsPage {
    pub const ALL: [SettingsPage; 5] = [SettingsPage::Appearance, SettingsPage::Editing, SettingsPage::Library, SettingsPage::Shortcuts, SettingsPage::About];
    pub fn title(self) -> &'static str {
        match self {
            SettingsPage::Appearance => "外观",
            SettingsPage::Editing => "编辑",
            SettingsPage::Library => "文档库",
            SettingsPage::Shortcuts => "快捷键",
            SettingsPage::About => "关于",
        }
    }
    pub fn icon(self) -> &'static str {
        match self {
            SettingsPage::Appearance => crate::icons::SET_APPEARANCE,
            SettingsPage::Editing => crate::icons::SET_EDITING,
            SettingsPage::Library => crate::icons::FOLDER,
            SettingsPage::Shortcuts => crate::icons::SET_SHORTCUTS,
            SettingsPage::About => crate::icons::SET_ABOUT,
        }
    }
}

/// What 编辑智能文件夹 is editing: an entry in `extra_folders` or a built-in smart folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditSmart {
    Extra(usize),
    Builtin(FolderId),
}

/// The drop-down open inside the dialog.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DlgMenu {
    MatchAll,
    RowField(usize),
    RowOp(usize),
}

/// The 「新建文件夹 / 新建智能文件夹」 sheet: a name field (focused, pre-selected), the
/// 制作智能文件夹 checkbox and — once checked — the filter builder.
pub struct NewFolderDlg {
    pub input: Entity<InputState>,
    pub smart: bool,
    /// 包含匹配下列 [全部 | 任意] 过滤条件的备忘录
    pub match_all: bool,
    pub rows: Vec<FilterRow>,
    pub menu: Option<DlgMenu>,
    /// Set when opened by 编辑智能文件夹: the folder being re-defined.
    pub editing: Option<EditSmart>,
    _sub: Option<Subscription>,
    _row_subs: Vec<Subscription>,
}

/// The 文档库内搜索 dialog — opened by clicking an inline `#标签` (or a tag chip in 属性) in the
/// editor, which emits `EditorEvent::Search("tag:…")`, as in Quiet.md. Lists the notes matching
/// the query (title / tags / body, with `tag:名称` terms matching tags).
/// The context menu of a 文档库 section heading (iCloud / QQ / a user library): 新建文档库…,
/// 移出侧边栏, 删除文档库 (with its second-level confirmation) and 恢复已移出的文档库.
pub struct LibMenu {
    pub idx: usize,
    pub x: f32,
    pub y: f32,
    /// 删除文档库 clicked: the second-level confirmation fly-out is showing.
    pub confirm: bool,
    /// 恢复已移出的文档库 › clicked: the fly-out listing hidden libraries.
    pub restore: bool,
}

/// 「新建文档库」 dialog: a name field (focused) and 取消 / 好.
pub struct NewLibDlg {
    pub input: Entity<InputState>,
    _sub: Subscription,
}

pub struct SearchDlg {
    pub input: Entity<InputState>,
    _sub: Option<Subscription>,
}

pub struct NotesApp {
    pub notes: Vec<Note>,
    pub folder: FolderId,
    /// User-made sidebar folders (real directories + smart folders), after the built-ins.
    pub extra_folders: Vec<FolderEntry>,
    /// Index into `extra_folders` when a user folder is the active view.
    pub selected_extra: Option<usize>,
    /// The 「新建文件夹」 dialog while it is open.
    pub new_folder: Option<NewFolderDlg>,
    /// The sidebar context menu while it is open.
    pub ctx_menu: Option<CtxMenu>,
    /// A note card's context menu while it is open.
    pub note_menu: Option<NoteMenu>,
    /// The 文档库内搜索 dialog while it is open.
    pub search_dlg: Option<SearchDlg>,
    /// Pinned notes (ids), shown at the top of every list (`.apple-notes/pinned.json`).
    pub pinned: Vec<String>,
    /// 排序方式 / 按日期分组 (from the sidebar context menu).
    pub sort_mode: SortMode,
    pub group_mode: GroupMode,
    /// Renamed / edited definitions of the built-in smart folders, keyed by id
    /// (`.apple-notes/builtin-smart.json`).
    pub builtin_smart: std::collections::HashMap<String, data::SmartFolderDef>,
    /// Built-in smart folders removed from the sidebar (`.apple-notes/hidden-folders.json`).
    pub hidden_builtins: Vec<String>,
    /// Multi-select tag filter (single click includes, double click excludes).
    pub tag: TagFilter,
    pub query: String,
    pub selected: Option<String>,
    pub sidebar: bool,
    /// 窄窗口下搜索收成圆钮后，点开它临时展开输入框。
    pub search_open: bool,
    pub menu: Option<MenuState>,
    pub popover: Option<PopoverState>,
    pub search: Entity<InputState>,
    pub editor: Option<Entity<leaf_editor::EditorState>>,
    pub editor_note: Option<String>,
    _editor_sub: Option<Subscription>,
    pub list_scroll: ScrollHandle,
    /// Settings (设置) view: open or not, the page in front, its scroll, and 快捷键's filter field.
    pub settings_open: bool,
    pub settings_page: SettingsPage,
    pub settings_scroll: ScrollHandle,
    pub settings_filter: Entity<InputState>,
    /// This app's own copy of leaf-editor's preferences (`settings.json` at the app root), kept
    /// apart from Quiet.md's own settings file.
    pub prefs: leaf_editor::prefs::Preferences,
    /// Why the last 文档库 move failed (shown on 设置 › 文档库).
    pub library_msg: Option<String>,
    /// Note-list column widths the user dragged (`layout.json` at the app root): with the sidebar
    /// open and with it folded away. Clamped when used to what the window leaves the editor.
    pub list_open: f32,
    pub list_closed: f32,
    /// A drag of the list's right edge: (pointer x at the press, width then).
    pub list_drag: Option<(f32, f32)>,
    list_layout_task: Option<Task<()>>,
    /// 文档库 sections (`libraries.json`): iCloud, QQ, user libraries.
    pub libraries: Vec<Library>,
    /// When a non-iCloud library's 备忘录 row is the active view: its directory
    /// (`QQ/备忘录`, `<name>/备忘录`).
    pub lib_folder: Option<String>,
    pub lib_menu: Option<LibMenu>,
    pub new_lib: Option<NewLibDlg>,
    /// 删除文档库 confirmation dialog: index of the library in `libraries`.
    pub delete_lib_confirm: Option<usize>,
    /// 回收站 (最近删除) view open, with its trashed notes.
    pub trash_open: bool,
    pub trash_items: Vec<TrashEntry>,
    /// The list column's scrollbar: auto-hide fade + thumb grab while dragged.
    pub list_bar: std::rc::Rc<ui::ListBar>,
    /// Where each month group's header really sits in the scrolled list content (measured while
    /// laying out, in px): drives the pinned month header without relying on arithmetic.
    pub list_tops: std::rc::Rc<std::cell::RefCell<Vec<(String, f32)>>>,
    pub qnote_img: Arc<Image>,
    pub focus: FocusHandle,
    /// The library on disk: real folders, one `<标题>.md` per note.
    pub store: Store,
    /// Note with edits not yet written to disk; flushed by `flush_save`.
    pending_save: Option<String>,
    save_task: Option<Task<()>>,
    /// What the note files looked like after our last own write, to notice outside changes.
    fp: Fingerprint,
    _poll_task: Option<Task<()>>,
}

impl NotesApp {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let store = Store::open();
        let notes = store.scan();
        let fp = store.fingerprint();
        // 设置's preferences: app-level `settings.json`. The 属性 panel and 文档信息 row
        // are not part of this app (front matter is still read for 时间 / tags): both stay off.
        let prefs_file = store.root.join(crate::store::SETTINGS_FILE);
        let mut app_prefs: leaf_editor::prefs::Preferences = std::fs::read_to_string(&prefs_file)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default();
        let cleaned = app_prefs.doc_props || app_prefs.doc_info || !prefs_file.exists();
        app_prefs.doc_props = false;
        app_prefs.doc_info = false;
        leaf_editor::prefs::apply(app_prefs.clone());
        if cleaned {
            if let Some(dir) = prefs_file.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            if let Ok(t) = serde_json::to_string_pretty(&app_prefs) {
                let _ = std::fs::write(&prefs_file, t);
            }
        }

        let focus = cx.focus_handle();
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("搜索").clean_on_escape());
        cx.subscribe_in(&search, window, |this: &mut NotesApp, input, ev: &InputEvent, window, cx| match ev {
            InputEvent::Change => {
                this.query = input.read(cx).value().trim().to_string();
                let list: Vec<String> = this.view_notes().into_iter().map(|n| n.id.clone()).collect();
                let in_list = this.selected.as_ref().is_some_and(|id| list.contains(id));
                if !list.is_empty() && !in_list {
                    this.selected = Some(list[0].clone());
                    this.open_editor(window, cx);
                }
                this.list_scroll.set_offset(point(px(0.), px(0.)));
                cx.notify();
            }
            InputEvent::Focus => cx.notify(),
            InputEvent::Blur => {
                if this.search_open {
                    this.search_open = false;
                }
                // the search field's focus ring follows focus
                cx.notify();
            }
            InputEvent::PressEnter { .. } => {}
        })
        .detach();

        let settings_filter = cx.new(|cx| InputState::new(window, cx).placeholder("搜索快捷键").clean_on_escape());
        cx.subscribe_in(&settings_filter, window, |this: &mut NotesApp, _, ev: &InputEvent, _, cx| {
            if matches!(ev, InputEvent::Change | InputEvent::Focus | InputEvent::Blur) {
                cx.notify();
            }
            let _ = this;
        })
        .detach();

        let qnote_img = Arc::new(Image::from_bytes(
            ImageFormat::Png,
            include_bytes!("../assets/qnote.png").to_vec(),
        ));

        // Start on Python with 离线安装python包 selected, like the prototype; if the library on
        // disk no longer has it, fall back to the first note of the view.
        let selected = notes
            .iter()
            .find(|n| n.title == "离线安装python包")
            .or_else(|| {
                notes
                    .iter()
                    .filter(|n| FolderId::Python.matches(n))
                    .max_by_key(|n| n.sort_key())
            })
            .map(|n| n.id.clone());

        let layout = store.load_ui_layout();
        let libraries = store.load_libraries();
        let extra_folders = Self::load_extras(&store);
        let builtin_smart = store.load_builtin_smart();
        let hidden_builtins = store.load_hidden_folders();
        let store_pinned = store.load_pinned();
        let mut app = Self {
            notes,
            folder: FolderId::Python,
            extra_folders,
            selected_extra: None,
            new_folder: None,
            ctx_menu: None,
            note_menu: None,
            search_dlg: None,
            pinned: store_pinned,
            sort_mode: SortMode::Created,
            group_mode: GroupMode::Month,
            builtin_smart,
            hidden_builtins,
            tag: TagFilter::default(),
            query: String::new(),
            selected,
            sidebar: true,
            search_open: false,
            menu: None,
            popover: None,
            search,
            editor: None,
            editor_note: None,
            _editor_sub: None,
            list_scroll: ScrollHandle::new(),
            settings_open: false,
            settings_page: SettingsPage::Appearance,
            settings_scroll: ScrollHandle::new(),
            settings_filter,
            prefs: app_prefs,
            library_msg: None,
            list_open: layout.list_open.max(Self::LIST_MIN_W),
            list_closed: layout.list_closed.max(Self::LIST_MIN_W),
            list_drag: None,
            list_layout_task: None,
            libraries,
            lib_folder: None,
            lib_menu: None,
            new_lib: None,
            delete_lib_confirm: None,
            trash_open: false,
            trash_items: Vec::new(),
            list_bar: std::rc::Rc::new(ui::ListBar::default()),
            list_tops: std::rc::Rc::new(std::cell::RefCell::new(Vec::new())),
            qnote_img,
            focus,
            store,
            pending_save: None,
            save_task: None,
            fp,
            _poll_task: None,
        };
        app.open_editor(window, cx);
        // Another program (or Finder) may change the library: look again every so often.
        app._poll_task = Some(cx.spawn_in(window, async move |this, cx| loop {
            cx.background_executor().timer(POLL_EVERY).await;
            if this.update_in(cx, |this, window, cx| this.poll_disk(window, cx)).is_err() {
                break;
            }
        }));
        app
    }

    /* ─────────────────────────── views ─────────────────────────── */

    pub fn view_notes(&self) -> Vec<&Note> {
        let q = self.query.to_lowercase();
        let mut v: Vec<&Note> = self
            .notes
            .iter()
            .filter(|n| {
                if !q.is_empty() {
                    return n.all_text().to_lowercase().contains(&q);
                }
                if self.tag.is_empty() {
                    if let Some(dir) = &self.lib_folder {
                        n.dir == *dir
                    } else if let Some(e) = self.selected_extra.and_then(|i| self.extra_folders.get(i)) {
                        e.matches(n)
                    } else {
                        self.folder_matches(self.folder, n)
                    }
                } else {
                    self.tag.matches(n)
                }
            })
            .collect();
        match self.sort_mode {
            SortMode::Created => v.sort_by(|a, b| b.sort_key().cmp(&a.sort_key())),
            SortMode::Edited => v.sort_by(|a, b| b.mtime.cmp(&a.mtime).then(b.sort_key().cmp(&a.sort_key()))),
            SortMode::Title => v.sort_by(|a, b| a.title.to_lowercase().cmp(&b.title.to_lowercase()).then(a.title.cmp(&b.title))),
        }
        // 置顶: pinned notes stay on top (stable, so the sort order holds within each part).
        if !self.pinned.is_empty() {
            v.sort_by_key(|n| !self.pinned.iter().any(|p| p == &n.id));
        }
        v
    }

    /// Does the built-in folder `f` hold this note? Smart folders go by their (possibly
    /// renamed / edited) definition — the built-in tag query, or the override saved from
    /// 编辑智能文件夹.
    pub fn folder_matches(&self, f: FolderId, n: &Note) -> bool {
        match f.smart_id().and_then(|id| self.builtin_smart.get(id)) {
            Some(def) => def.matches(n),
            None => f.matches(n),
        }
    }

    /// Display name of a built-in folder (smart ones may have been renamed).
    pub fn folder_label(&self, f: FolderId) -> String {
        match f.smart_id().and_then(|id| self.builtin_smart.get(id)) {
            Some(def) => def.name.clone(),
            None => f.name().to_string(),
        }
    }

    /// The current definition of a built-in smart folder (override or the shipped one).
    pub fn builtin_def(&self, f: FolderId) -> Option<data::SmartFolderDef> {
        match f.smart_id() {
            Some(id) => self.builtin_smart.get(id).cloned().or_else(|| f.smart_def()),
            None => None,
        }
    }

    pub fn is_hidden_builtin(&self, f: FolderId) -> bool {
        f.smart_id().is_some_and(|id| self.hidden_builtins.iter().any(|x| x == id))
    }

    pub fn count(&self, f: FolderId) -> usize {
        self.notes.iter().filter(|n| self.folder_matches(f, n)).count()
    }

    pub fn count_extra(&self, e: &FolderEntry) -> usize {
        self.notes.iter().filter(|n| e.matches(n)).count()
    }

    /// Notes in a library's 备忘录 folder.
    pub fn count_lib(&self, lib: &Library) -> usize {
        let dir = lib.memo_dir();
        self.notes.iter().filter(|n| n.dir == dir).count()
    }

    /// Real folders found in the library (beyond the built-in three) first, then the saved
    /// smart folders.
    fn load_extras(store: &Store) -> Vec<FolderEntry> {
        let lib_memos: Vec<String> = store.load_libraries().iter().filter(|l| !l.is_icloud()).map(|l| l.memo_dir()).collect();
        let mut out: Vec<FolderEntry> = store
            .folders()
            .into_iter()
            .filter(|d| !crate::store::BUILTIN_DIRS.contains(&d.as_str()) && !lib_memos.contains(d))
            .map(|dir| {
                let name = dir.strip_prefix("iCloud/").unwrap_or(&dir).to_string();
                FolderEntry { name, filter: None, dir: Some(dir) }
            })
            .collect();
        for def in store.load_smart_folders() {
            if !out.iter().any(|e| e.name == def.name) {
                out.push(FolderEntry { name: def.name.clone(), filter: Some(def), dir: None });
            }
        }
        out
    }

    /// Tags found in the notes' front matter, in sidebar order.
    pub fn all_tags(&self) -> Vec<String> {
        data::ordered_tags(self.notes.iter())
    }

    /* ─────────────────────────── persistence ─────────────────────────── */

    /// The note was edited in the editor: update memory and queue a disk write.
    fn schedule_save(&mut self, id: String, cx: &mut Context<Self>) {
        self.pending_save = Some(id);
        self.save_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAVE_DEBOUNCE).await;
            let _ = this.update(cx, |this, cx| this.flush_save(cx));
        }));
    }

    /// Write the pending edit now (if any) and follow a file rename caused by a title change.
    pub fn flush_save(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.pending_save.take() else { return };
        let Some(idx) = self.notes.iter().position(|n| n.id == id) else { return };
        let note = self.notes[idx].clone();
        if note.dirty {
            match self.store.save(&note) {
                Ok(new_id) => {
                    if new_id != self.notes[idx].id {
                        self.notes[idx].id = new_id.clone();
                        self.notes[idx].title = file_stem(&new_id);
                        if self.selected.as_deref() == Some(id.as_str()) {
                            self.selected = Some(new_id.clone());
                        }
                        if self.editor_note.as_deref() == Some(id.as_str()) {
                            self.editor_note = Some(new_id.clone());
                        }
                        if let Some(pi) = self.pinned.iter().position(|p| p == &id) {
                            self.pinned[pi] = new_id;
                            self.store.save_pinned(&self.pinned);
                        }
                    }
                    self.notes[idx].dirty = false;
                    self.notes[idx].mtime = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_secs())
                        .unwrap_or(0);
                }
                Err(_) => {
                    // keep the edit queued; the next change or switch retries
                    self.pending_save = Some(id);
                    return;
                }
            }
        }
        self.fp = self.store.fingerprint();
        cx.notify();
    }

    /// Periodic look at the library: changes made outside the app reload the notes.
    fn poll_disk(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.pending_save.is_some() {
            self.flush_save(cx);
        }
        let fp = self.store.fingerprint();
        if fp == self.fp {
            return;
        }
        self.reload_from_disk(window, cx);
    }

    fn reload_from_disk(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.notes = self.store.scan();
        self.fp = self.store.fingerprint();
        // user folders may have been created or removed on disk
        let prev = self.selected_extra.and_then(|i| self.extra_folders.get(i).cloned());
        self.extra_folders = Self::load_extras(&self.store);
        self.selected_extra = prev.and_then(|p| self.extra_folders.iter().position(|e| *e == p));
        let exists = self.selected.as_ref().is_some_and(|id| self.notes.iter().any(|n| &n.id == id));
        if !exists {
            self.selected = self.view_notes().first().map(|n| n.id.clone());
            self.list_scroll.set_offset(point(px(0.), px(0.)));
        }
        // the open file may be one of those changed: rebuild the editor from disk
        self.editor_note = None;
        self.open_editor(window, cx);
        cx.notify();
    }

    /* ─────────────────────────── actions ─────────────────────────── */

    pub fn set_folder(&mut self, folder: FolderId, window: &mut Window, cx: &mut Context<Self>) {
        self.trash_open = false;
        self.folder = folder;
        self.selected_extra = None;
        self.lib_folder = None;
        self.tag = TagFilter::default();
        self.query.clear();
        self.search.update(cx, |s, cx| s.set_value("", window, cx));
        let list: Vec<String> = self.view_notes().into_iter().map(|n| n.id.clone()).collect();
        self.selected = list.first().cloned();
        self.list_scroll.set_offset(point(px(0.), px(0.)));
        self.menu = None;
        self.open_editor(window, cx);
        cx.notify();
    }

    /// Pick a user-made folder (real directory or tag smart folder) from the sidebar.
    pub fn set_extra_folder(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        if i >= self.extra_folders.len() {
            return;
        }
        self.trash_open = false;
        self.selected_extra = Some(i);
        self.folder = FolderId::Memo;
        self.lib_folder = None;
        self.tag = TagFilter::default();
        self.query.clear();
        self.search.update(cx, |s, cx| s.set_value("", window, cx));
        let list: Vec<String> = self.view_notes().into_iter().map(|n| n.id.clone()).collect();
        self.selected = list.first().cloned();
        self.list_scroll.set_offset(point(px(0.), px(0.)));
        self.menu = None;
        self.editor_note = None;
        self.open_editor(window, cx);
        cx.notify();
    }

    /* ─────────────────────────── 新建文件夹 dialog ─────────────────────────── */

    pub fn open_new_folder_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.new_folder.is_some() {
            return;
        }
        let input = cx.new(|cx| InputState::new(window, cx).default_value("新建文件夹"));
        let sub = cx.subscribe_in(&input, window, |this: &mut NotesApp, _input, ev: &InputEvent, window, cx| {
            match ev {
                InputEvent::PressEnter { .. } => this.confirm_new_folder(window, cx),
                InputEvent::Focus | InputEvent::Blur => cx.notify(),
                _ => {}
            }
        });
        input.update(cx, |s, cx| {
            s.focus(window, cx);
            s.select_all(window, cx);
        });
        self.new_folder = Some(NewFolderDlg {
            input,
            smart: false,
            match_all: true,
            rows: Vec::new(),
            menu: None,
            editing: None,
            _sub: Some(sub),
            _row_subs: Vec::new(),
        });
        self.menu = None;
        cx.notify();
    }

    pub fn close_new_folder_dialog(&mut self, cx: &mut Context<Self>) {
        self.new_folder = None;
        cx.notify();
    }

    /// The library's document properties (tags, 时间, then other front-matter keys) for the
    /// field menu.
    pub fn library_props(&self) -> Vec<(String, data::PropKind)> {
        data::library_props(self.notes.iter())
    }

    /// 制作智能文件夹: checking it expands the sheet into the filter builder — title and default
    /// name become 新建智能文件夹, with ONE condition row to start with (tags · 所有已选); more
    /// rows come from ⊕. Unchecking folds it back.
    pub fn toggle_new_folder_smart(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(d) = self.new_folder.as_mut() else { return };
        d.smart = !d.smart;
        d.menu = None;
        let now_smart = d.smart;
        if now_smart && d.rows.is_empty() {
            let props = data::library_props(self.notes.iter());
            let (key, kind) = props.first().cloned().unwrap_or(("tags".into(), data::PropKind::List));
            d.rows.push(FilterRow::new(key, kind));
        }
        let value = d.input.read(cx).value().to_string();
        let rename = if now_smart { value.trim().is_empty() || value == "新建文件夹" } else { value == "新建智能文件夹" };
        if rename {
            let name = if now_smart { "新建智能文件夹" } else { "新建文件夹" };
            d.input.update(cx, |s, cx| s.set_value(name, window, cx));
            d.input.update(cx, |s, cx| {
                s.focus(window, cx);
                s.select_all(window, cx);
            });
        }
        self.ensure_row_inputs(window, cx);
        cx.notify();
    }

    /// Make sure every row that takes a value owns its text field.
    fn ensure_row_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(d) = self.new_folder.as_mut() else { return };
        for i in 0..d.rows.len() {
            if d.rows[i].needs_value() && d.rows[i].input.is_none() {
                let placeholder = if matches!(d.rows[i].kind, data::PropKind::Date | data::PropKind::DateTime) { "YYYY-MM-DD" } else { "" };
                let init_text = d.rows[i].text.clone();
                let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
                if !init_text.is_empty() {
                    input.update(cx, |s, cx| s.set_value(init_text.clone(), window, cx));
                }
                let sub = cx.subscribe_in(&input, window, move |this: &mut NotesApp, input, ev: &InputEvent, _w, cx| {
                    match ev {
                        InputEvent::Change => {
                            let text = input.read(cx).value().to_string();
                            if let Some(d) = this.new_folder.as_mut() {
                                if let Some(row) = d.rows.get_mut(i) {
                                    row.text = text;
                                }
                            }
                            cx.notify();
                        }
                        // the field's focus ring follows focus
                        InputEvent::Focus | InputEvent::Blur => cx.notify(),
                        _ => {}
                    }
                });
                d.rows[i].input = Some(input);
                d._row_subs.push(sub);
            }
        }
    }

    pub fn dlg_toggle_menu(&mut self, menu: DlgMenu, cx: &mut Context<Self>) {
        if let Some(d) = self.new_folder.as_mut() {
            d.menu = if d.menu == Some(menu) { None } else { Some(menu) };
        }
        cx.notify();
    }

    pub fn dlg_close_menu(&mut self, cx: &mut Context<Self>) {
        if let Some(d) = self.new_folder.as_mut() {
            d.menu = None;
        }
        cx.notify();
    }

    pub fn dlg_set_match_all(&mut self, all: bool, cx: &mut Context<Self>) {
        if let Some(d) = self.new_folder.as_mut() {
            d.match_all = all;
            d.menu = None;
        }
        cx.notify();
    }

    /// Pick another document property for row `i`: the operator resets to the type's default
    /// and the typed value clears.
    pub fn dlg_set_field(&mut self, i: usize, key: String, kind: data::PropKind, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(d) = self.new_folder.as_mut() {
            if let Some(row) = d.rows.get_mut(i) {
                row.key = key;
                row.kind = kind;
                row.op = default_op(kind).to_string();
                row.text.clear();
                if let Some(inp) = &row.input {
                    inp.update(cx, |s, cx| s.set_value("", window, cx));
                }
            }
            d.menu = None;
        }
        self.ensure_row_inputs(window, cx);
        cx.notify();
    }

    pub fn dlg_set_op(&mut self, i: usize, op: &str, cx: &mut Context<Self>) {
        if let Some(d) = self.new_folder.as_mut() {
            if let Some(row) = d.rows.get_mut(i) {
                row.op = op.to_string();
            }
            d.menu = None;
        }
        cx.notify();
    }

    pub fn dlg_remove_row(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(d) = self.new_folder.as_mut() {
            if i < d.rows.len() {
                d.rows.remove(i);
            }
            d.menu = None;
        }
        self.ensure_row_inputs(window, cx);
        cx.notify();
    }

    /// ⊕: a new row right below row `i`, on the first library property no row uses yet (标签
    /// then 时间 then the rest), else the first property.
    pub fn dlg_add_row(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        let props = data::library_props(self.notes.iter());
        if let Some(d) = self.new_folder.as_mut() {
            let pick = props
                .iter()
                .find(|(k, _)| !d.rows.iter().any(|r| r.key == *k))
                .cloned()
                .or_else(|| props.first().cloned())
                .unwrap_or(("tags".into(), data::PropKind::List));
            let at = (i + 1).min(d.rows.len());
            d.rows.insert(at, FilterRow::new(pick.0, pick.1));
            d.menu = None;
        }
        self.ensure_row_inputs(window, cx);
        cx.notify();
    }

    /// 好 is available once there is at least one condition and every condition is complete
    /// (a 列表 / 文本 / 数字 row has its value typed).
    pub fn dlg_can_confirm(&self) -> bool {
        let Some(d) = &self.new_folder else { return false };
        if !d.smart {
            return true;
        }
        !d.rows.is_empty() && d.rows.iter().all(|r| r.complete())
    }

    /// 「好」/ Enter: a plain folder becomes a real directory in the library (Quiet.md's model);
    /// a 智能文件夹 is saved as its filter definition (`.apple-notes/smart-folders.json`),
    /// existing under the same name is updated. Either way it joins the sidebar and is opened.
    pub fn confirm_new_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.dlg_can_confirm() {
            return;
        }
        let Some(dlg) = self.new_folder.take() else { return };
        let raw = dlg.input.read(cx).value().trim().to_string();
        if dlg.smart {
            let name = if raw.is_empty() { "新建智能文件夹".to_string() } else { raw };
            let conds: Vec<data::CondDef> = dlg
                .rows
                .iter()
                .map(|r| data::CondDef::Prop { key: r.key.clone(), ty: r.kind.type_id().into(), op: r.op.clone(), value: r.text.trim().to_string() })
                .collect();
            let def = data::SmartFolderDef { name: name.clone(), all: dlg.match_all, conds };
            match dlg.editing {
                Some(EditSmart::Extra(i)) if i < self.extra_folders.len() => {
                    self.extra_folders[i] = FolderEntry { name, filter: Some(def), dir: None };
                    self.save_smart_folders();
                    self.set_extra_folder(i, window, cx);
                    return;
                }
                Some(EditSmart::Builtin(f)) => {
                    if let Some(id) = f.smart_id() {
                        self.builtin_smart.insert(id.to_string(), def);
                        self.store.save_builtin_smart(&self.builtin_smart);
                    }
                    self.set_folder(f, window, cx);
                    return;
                }
                _ => {}
            }
            let entry = FolderEntry { name: name.clone(), filter: Some(def), dir: None };
            let i = match self.extra_folders.iter().position(|e| e.is_smart() && e.name == name) {
                Some(i) => {
                    self.extra_folders[i] = entry;
                    i
                }
                None => {
                    self.extra_folders.push(entry);
                    self.extra_folders.len() - 1
                }
            };
            self.save_smart_folders();
            self.set_extra_folder(i, window, cx);
            return;
        }
        let name = if raw.is_empty() { "新建文件夹".to_string() } else { raw };
        if let Ok(dir) = self.store.create_folder(&name) {
            let label = dir.strip_prefix("iCloud/").unwrap_or(&dir).to_string();
            self.extra_folders.push(FolderEntry { name: label, filter: None, dir: Some(dir) });
            let i = self.extra_folders.len() - 1;
            self.set_extra_folder(i, window, cx);
            return;
        }
        cx.notify();
    }

    /* ─────────────────────────── search dialog (文档库内搜索) ─────────────────────────── */

    /// Open the search dialog with `q` filled in (selected) and focused — `tag:Linux` when an
    /// inline tag was clicked, as Quiet.md does on `EditorEvent::Search`.
    pub fn open_search_dialog(&mut self, q: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        self.ctx_menu = None;
        self.note_menu = None;
        let input = cx.new(|cx| InputState::new(window, cx).default_value(q.to_string()));
        let sub = cx.subscribe_in(&input, window, |this: &mut NotesApp, input, ev: &InputEvent, window, cx| match ev {
            InputEvent::Change | InputEvent::Focus | InputEvent::Blur => cx.notify(),
            InputEvent::PressEnter { .. } => {
                let q = input.read(cx).value().to_string();
                if let Some(id) = this.search_query(&q).first().map(|n| n.id.clone()) {
                    this.search_dlg_open_note(&id, window, cx);
                }
            }
        });
        input.update(cx, |s, cx| {
            s.focus(window, cx);
            s.select_all(window, cx);
        });
        self.search_dlg = Some(SearchDlg { input, _sub: Some(sub) });
        cx.notify();
    }

    pub fn close_search_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search_dlg = None;
        if let Some(ed) = &self.editor {
            let f = ed.read(cx).focus().clone();
            window.focus(&f, cx);
        }
        cx.notify();
    }

    /// Pick a result: the dialog closes and the note opens in the editor.
    pub fn search_dlg_open_note(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.search_dlg = None;
        if self.notes.iter().any(|n| n.id == id) {
            self.selected = Some(id.to_string());
            self.menu = None;
            self.editor_note = None;
            self.open_editor(window, cx);
        }
        cx.notify();
    }

    /// Notes matching a 文档库内搜索 query (see `data::search_notes`): `tag:名称` terms match
    /// tags, other words match title / tags / body.
    pub fn search_query(&self, q: &str) -> Vec<&Note> {
        data::search_notes(&self.notes, q)
    }

    /* ─────────────────────────── note context menu ─────────────────────────── */

    pub fn is_pinned(&self, id: &str) -> bool {
        self.pinned.iter().any(|p| p == id)
    }

    pub fn open_note_menu(&mut self, note_id: &str, x: f32, y: f32, cx: &mut Context<Self>) {
        self.menu = None;
        self.ctx_menu = None;
        self.popover = None;
        self.note_menu = Some(NoteMenu { note_id: note_id.to_string(), x, y, sub: None, _sub: None });
        cx.notify();
    }

    pub fn note_menu_close(&mut self, cx: &mut Context<Self>) {
        self.note_menu = None;
        cx.notify();
    }

    pub fn note_menu_sub(&mut self, sub: NoteSub, cx: &mut Context<Self>) {
        if let Some(m) = self.note_menu.as_mut() {
            if m.sub != Some(sub) {
                m.sub = Some(sub);
                cx.notify();
            }
        }
    }

    pub fn note_menu_clear_sub(&mut self, cx: &mut Context<Self>) {
        if let Some(m) = self.note_menu.as_mut() {
            if m.sub.is_some() {
                m.sub = None;
                cx.notify();
            }
        }
    }

    /// 置顶备忘录 / 取消置顶备忘录.
    pub fn note_menu_pin(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(i) = self.pinned.iter().position(|p| p == id) {
            self.pinned.remove(i);
        } else {
            self.pinned.push(id.to_string());
        }
        self.store.save_pinned(&self.pinned);
        self.note_menu = None;
        cx.notify();
    }

    /// 在上层文件夹中显示: open the note's own folder view with the note selected.
    pub fn note_menu_reveal(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dir) = self.notes.iter().find(|n| n.id == id).map(|n| n.dir.clone()) else { return };
        self.tag = TagFilter::default();
        self.query.clear();
        self.search.update(cx, |s, cx| s.set_value("", window, cx));
        match dir.as_str() {
            "快速备忘录" => {
                self.selected_extra = None;
                self.folder = FolderId::Quick;
            }
            "QQ/备忘录" => {
                self.selected_extra = None;
                self.folder = FolderId::Qq;
            }
            "iCloud/备忘录" => {
                self.selected_extra = None;
                self.folder = FolderId::Memo;
            }
            other => {
                if let Some(i) = self.extra_folders.iter().position(|e| !e.is_smart() && e.dir_path() == other) {
                    self.selected_extra = Some(i);
                } else {
                    self.selected_extra = None;
                    self.folder = FolderId::Memo;
                }
            }
        }
        self.selected = Some(id.to_string());
        self.menu = None;
        self.note_menu = None;
        self.list_scroll.set_offset(point(px(0.), px(0.)));
        self.editor_note = None;
        self.open_editor(window, cx);
        cx.notify();
    }

    /// 新建备忘录 (from the note menu): closes the menu and makes a new note as usual.
    pub fn note_menu_new(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.note_menu = None;
        self.new_note(window, cx);
    }

    /// 复制备忘录: a copy of the file in the same folder — same title, so the file gets the
    /// ` (2)` suffix — opened at once.
    pub fn note_menu_duplicate(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.note_menu = None;
        self.flush_save(cx);
        let Some(src) = self.notes.iter().find(|n| n.id == id).cloned() else { return };
        let mut copy = src.clone();
        copy.id = String::new();
        copy.dirty = true;
        copy.mtime = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        if let Ok(new_id) = self.store.save(&copy) {
            copy.id = new_id.clone();
            // the title follows the file name (` (2)`)
            copy.title = new_id.rsplit('/').next().unwrap_or(&new_id).trim_end_matches(".md").to_string();
            copy.dirty = false;
            self.notes.push(copy);
            self.fp = self.store.fingerprint();
            self.selected = Some(new_id.clone());
            self.editor_note = None;
            self.list_scroll.set_offset(point(px(0.), px(0.)));
            self.open_editor(window, cx);
            cx.notify();
        }
    }

    /// 删除 (from the note menu): the file goes to `.apple-notes/trash/`; selection moves on.
    pub fn note_menu_delete(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.note_menu = None;
        let was_selected = self.selected.as_deref() == Some(id);
        if self.pending_save.as_deref() == Some(id) {
            self.pending_save = None;
            self.save_task = None;
        }
        if let Some(n) = self.notes.iter().find(|n| n.id == id) {
            let _ = self.store.trash(n);
        }
        self.notes.retain(|n| n.id != id);
        if self.pinned.iter().any(|p| p == id) {
            self.pinned.retain(|p| p != id);
            self.store.save_pinned(&self.pinned);
        }
        self.fp = self.store.fingerprint();
        if was_selected {
            let list: Vec<String> = self.view_notes().into_iter().map(|n| n.id.clone()).collect();
            self.selected = list.first().cloned();
            self.editor_note = None;
            self.open_editor(window, cx);
        }
        cx.notify();
    }

    /// 标签 ›: toggle a tag on the note (front matter `tags`; inline ones stay). Saves at once
    /// and reloads the editor if the note is open.
    pub fn note_menu_toggle_tag(&mut self, id: &str, tag: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(idx) = self.notes.iter().position(|n| n.id == id) else { return };
        let mut front = data::parse_tags_prop(&self.notes[idx].yaml);
        if let Some(i) = front.iter().position(|t| t.eq_ignore_ascii_case(tag)) {
            front.remove(i);
        } else {
            front.push(tag.to_string());
        }
        let yaml = data::yaml_with_tags(&self.notes[idx].yaml, &front);
        self.notes[idx].yaml = yaml;
        self.notes[idx].refresh_tags();
        let note = self.notes[idx].clone();
        if self.store.save(&note).is_ok() {
            self.notes[idx].dirty = false;
            self.fp = self.store.fingerprint();
        }
        if self.editor_note.as_deref() == Some(id) || self.selected.as_deref() == Some(id) {
            self.editor_note = None;
            self.open_editor(window, cx);
        }
        cx.notify();
    }

    /// 移动到 ›: move the note's file into a folder directory; follows when it is open.
    pub fn note_menu_move(&mut self, id: &str, dir: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.note_menu = None;
        if self.pending_save.as_deref() == Some(id) {
            self.flush_save(cx);
        }
        let Some(idx) = self.notes.iter().position(|n| n.id == id) else { return };
        let note = self.notes[idx].clone();
        if let Ok(new_id) = self.store.move_note(&note, dir) {
            if new_id != self.notes[idx].id {
                self.notes[idx].id = new_id.clone();
                self.notes[idx].dir = dir.to_string();
                if let Some(pi) = self.pinned.iter().position(|p| p == id) {
                    self.pinned[pi] = new_id.clone();
                    self.store.save_pinned(&self.pinned);
                }
                if self.selected.as_deref() == Some(id) {
                    self.selected = Some(new_id.clone());
                }
                self.editor_note = None;
                self.fp = self.store.fingerprint();
                self.open_editor(window, cx);
            }
        }
        cx.notify();
    }

    /* ─────────────────────────── sidebar context menu ─────────────────────────── */

    /// Right-click on a sidebar row: open the folder's context menu at the pointer.
    pub fn open_ctx_menu(&mut self, target: SidebarTarget, x: f32, y: f32, cx: &mut Context<Self>) {
        self.menu = None;
        self.popover = None;
        self.ctx_menu = Some(CtxMenu { target, x, y, sub: None, renaming: None, _sub: None });
        cx.notify();
    }

    pub fn ctx_close(&mut self, cx: &mut Context<Self>) {
        self.ctx_menu = None;
        cx.notify();
    }

    /// Hovering 排序方式 / 按日期分组 opens its fly-out.
    pub fn ctx_sub(&mut self, sub: CtxSub, cx: &mut Context<Self>) {
        if let Some(m) = self.ctx_menu.as_mut() {
            if m.sub != Some(sub) && m.renaming.is_none() {
                m.sub = Some(sub);
                cx.notify();
            }
        }
    }

    /// Hovering a plain item (or anything else) tucks the fly-out away.
    pub fn ctx_clear_sub(&mut self, cx: &mut Context<Self>) {
        if let Some(m) = self.ctx_menu.as_mut() {
            if m.sub.is_some() {
                m.sub = None;
                cx.notify();
            }
        }
    }

    pub fn ctx_set_sort(&mut self, mode: SortMode, cx: &mut Context<Self>) {
        self.sort_mode = mode;
        self.ctx_menu = None;
        cx.notify();
    }

    pub fn ctx_set_group(&mut self, mode: GroupMode, cx: &mut Context<Self>) {
        self.group_mode = mode;
        self.ctx_menu = None;
        cx.notify();
    }

    /// 新建文件夹: closes the menu and opens the new-folder sheet.
    pub fn ctx_new_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.ctx_menu = None;
        self.open_new_folder_dialog(window, cx);
    }

    /// 重新命名文件夹 (smart folders): the first item turns into a selected text field.
    pub fn ctx_begin_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(m) = self.ctx_menu.as_mut() else { return };
        let name = match m.target {
            SidebarTarget::Extra(i) => self.extra_folders.get(i).map(|e| e.name.clone()).unwrap_or_default(),
            SidebarTarget::Builtin(f) => match self.folder_label(f) {
                n => n,
            },
        };
        let input = cx.new(|cx| InputState::new(window, cx).default_value(name));
        let sub = cx.subscribe_in(&input, window, |this: &mut NotesApp, input, ev: &InputEvent, _w, cx| {
            match ev {
                InputEvent::PressEnter { .. } => {
                    let name = input.read(cx).value().trim().to_string();
                    this.ctx_commit_rename(name, cx);
                }
                InputEvent::Focus | InputEvent::Blur => cx.notify(),
                _ => {}
            }
        });
        input.update(cx, |s, cx| {
            s.focus(window, cx);
            s.select_all(window, cx);
        });
        if let Some(m) = self.ctx_menu.as_mut() {
            m.renaming = Some(input);
            m.sub = None;
            m._sub = Some(sub);
        }
        cx.notify();
    }

    fn ctx_commit_rename(&mut self, new_name: String, cx: &mut Context<Self>) {
        let Some(m) = self.ctx_menu.take() else { return };
        if new_name.trim().is_empty() {
            cx.notify();
            return;
        }
        let name = new_name.trim().to_string();
        match m.target {
            SidebarTarget::Extra(i) => {
                if let Some(e) = self.extra_folders.get_mut(i) {
                    e.name = name.clone();
                    if let Some(def) = e.filter.as_mut() {
                        def.name = name;
                    }
                }
                self.save_smart_folders();
            }
            SidebarTarget::Builtin(f) => {
                if let (Some(id), Some(mut def)) = (f.smart_id(), self.builtin_def(f)) {
                    def.name = name;
                    self.builtin_smart.insert(id.to_string(), def);
                    self.store.save_builtin_smart(&self.builtin_smart);
                }
            }
        }
        cx.notify();
    }

    /// 删除文件夹 (smart folders): a user smart folder leaves the sidebar; a built-in one is
    /// hidden (both persisted).
    pub fn ctx_delete_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(m) = self.ctx_menu.take() else { return };
        match m.target {
            SidebarTarget::Extra(i) if i < self.extra_folders.len() => {
                // A real folder (a directory in the library) takes its notes with it: each note is
                // moved to `.apple-notes/trash/`, then the directory is removed. A smart folder is
                // only a saved query — deleting it never touches any document.
                if !self.extra_folders[i].is_smart() {
                    let dir = self.extra_folders[i].dir_path().to_string();
                    self.delete_folder_notes(&dir, cx);
                    let _ = self.store.delete_folder(&dir);
                    self.fp = self.store.fingerprint();
                }
                self.extra_folders.remove(i);
                self.save_smart_folders();
                match self.selected_extra {
                    Some(s) if s == i => {
                        self.selected_extra = None;
                        self.set_folder(FolderId::Memo, window, cx);
                    }
                    Some(s) if s > i => self.selected_extra = Some(s - 1),
                    _ => {}
                }
                // The open note may have been one of the deleted folder's: pick the next one.
                if self.selected.as_ref().is_some_and(|id| !self.notes.iter().any(|n| &n.id == id)) {
                    let next = self.view_notes().first().map(|n| n.id.clone());
                    self.selected = next;
                    self.editor_note = None;
                    self.open_editor(window, cx);
                }
            }
            SidebarTarget::Builtin(f) => {
                if let Some(id) = f.smart_id() {
                    if !self.hidden_builtins.iter().any(|x| x == id) {
                        self.hidden_builtins.push(id.to_string());
                        self.store.save_hidden_folders(&self.hidden_builtins);
                    }
                    if self.folder == f && self.selected_extra.is_none() && self.tag.is_empty() && self.query.is_empty() {
                        self.set_folder(FolderId::Memo, window, cx);
                    }
                }
            }
            _ => {}
        }
        cx.notify();
    }

    /// Moves the user folder `dir` (directory with its notes) into the trash as one folder entry
    /// and drops its notes from memory.
    fn delete_folder_notes(&mut self, dir: &str, cx: &mut Context<Self>) {
        self.flush_save(cx);
        let prefix = format!("{dir}/");
        let ids: Vec<String> = self.notes.iter().filter(|n| n.dir == dir || n.id.starts_with(&prefix)).map(|n| n.id.clone()).collect();
        if self.pending_save.as_ref().is_some_and(|p| ids.contains(p)) {
            self.pending_save = None;
            self.save_task = None;
        }
        let _ = self.store.trash_folder(dir);
        self.notes.retain(|n| !ids.iter().any(|id| id == &n.id));
        if self.pinned.iter().any(|p| ids.contains(p)) {
            self.pinned.retain(|p| !ids.contains(p));
            self.store.save_pinned(&self.pinned);
        }
    }

    /// 编辑智能文件夹: opens the smart-folder sheet with the folder's name, match mode and
    /// conditions filled in; 好 writes the edited definition back.
    pub fn ctx_edit_smart(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(m) = self.ctx_menu.take() else { return };
        let (editing, def) = match m.target {
            SidebarTarget::Extra(i) => match self.extra_folders.get(i).and_then(|e| e.filter.clone()) {
                Some(def) => (EditSmart::Extra(i), def),
                None => return,
            },
            SidebarTarget::Builtin(f) => match self.builtin_def(f) {
                Some(def) => (EditSmart::Builtin(f), def),
                None => return,
            },
        };
        // Conditions → rows (legacy tag/created conditions are mapped onto properties too).
        let today = chrono::Local::now().format("%Y-%m-%d").to_string();
        let rows: Vec<FilterRow> = def
            .conds
            .iter()
            .map(|c| match c {
                data::CondDef::Prop { key, ty, op, value } => {
                    let kind = data::PropKind::from_type_id(ty);
                    let mut r = FilterRow::new(key.clone(), kind);
                    let valid = op_options(kind).iter().any(|(id, _)| id == op);
                    if valid {
                        r.op = op.clone();
                    }
                    r.text = value.clone();
                    r
                }
                data::CondDef::Tag { op, tags } => {
                    let mut r = FilterRow::new("tags".into(), data::PropKind::List);
                    r.op = if op == "any" { "any".into() } else { "all".into() };
                    r.text = tags.iter().map(|t| t.trim_start_matches('#')).collect::<Vec<_>>().join(" ");
                    r
                }
                data::CondDef::Created { .. } => {
                    let mut r = FilterRow::new("时间".into(), data::PropKind::DateTime);
                    r.op = "is".into();
                    r.text = today.clone();
                    r
                }
            })
            .collect();
        let input = cx.new(|cx| InputState::new(window, cx).default_value(def.name.clone()));
        let sub = cx.subscribe_in(&input, window, |this: &mut NotesApp, _input, ev: &InputEvent, window, cx| {
            if matches!(ev, InputEvent::PressEnter { .. }) {
                this.confirm_new_folder(window, cx);
            }
        });
        input.update(cx, |s, cx| {
            s.focus(window, cx);
            s.select_all(window, cx);
        });
        self.new_folder = Some(NewFolderDlg {
            input,
            smart: true,
            match_all: def.all,
            rows,
            menu: None,
            editing: Some(editing),
            _sub: Some(sub),
            _row_subs: Vec::new(),
        });
        self.ensure_row_inputs(window, cx);
        cx.notify();
    }

    fn save_smart_folders(&self) {
        let defs: Vec<data::SmartFolderDef> = self.extra_folders.iter().filter_map(|e| e.filter.clone()).collect();
        self.store.save_smart_folders(&defs);
    }

    /// Click on a tag pill. Single click: select (or deselect when already selected / excluded).
    /// Double click (`click_count >= 2`): exclude the tag (or lift the exclusion).
    pub fn tag_click(&mut self, key: &str, click_count: usize, window: &mut Window, cx: &mut Context<Self>) {
        if key == "*" {
            // 所有标签: every note with at least one tag; clicking it again clears the filter
            if self.tag.all_tags && self.tag.count() == 0 {
                self.tag = TagFilter::default();
            } else {
                self.tag = TagFilter { all_tags: true, ..Default::default() };
            }
        } else {
            let f = &mut self.tag;
            f.all_tags = false;
            let pos = |v: &Vec<String>| v.iter().position(|x| x.eq_ignore_ascii_case(key));
            if click_count >= 2 {
                // double click: exclude
                if let Some(i) = pos(&f.excluded) {
                    f.excluded.remove(i);
                } else {
                    if let Some(i) = pos(&f.included) {
                        f.included.remove(i);
                    }
                    f.excluded.push(key.to_string());
                }
            } else if let Some(i) = pos(&f.excluded) {
                f.excluded.remove(i);
            } else if let Some(i) = pos(&f.included) {
                f.included.remove(i);
            } else {
                f.included.push(key.to_string());
            }
        }
        self.after_tag_change(window, cx);
    }

    /// Open / close the 「所有已选 ⇕」 match-mode menu under the 标签 header.
    pub fn toggle_tag_mode_menu(&mut self, cx: &mut Context<Self>) {
        if self.menu.as_ref().is_some_and(|m| m.kind == MenuKind::TagMode) {
            self.menu = None;
        } else {
            self.menu = Some(MenuState { kind: MenuKind::TagMode, x: 44.0, y: 371.0 });
        }
        cx.notify();
    }

    /// 所有已选 (AND) or 任一已选 (OR).
    pub fn set_tag_mode(&mut self, any: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.tag.any = any;
        self.menu = None;
        self.after_tag_change(window, cx);
    }

    /// Re-filter after the tag selection changed: clear search, keep the selected note when it
    /// still matches, otherwise open the first of the new list.
    fn after_tag_change(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.query.clear();
        self.search.update(cx, |s, cx| s.set_value("", window, cx));
        let list: Vec<String> = self.view_notes().into_iter().map(|n| n.id.clone()).collect();
        if !self.selected.as_ref().is_some_and(|id| list.contains(id)) {
            self.selected = list.first().cloned();
        }
        self.list_scroll.set_offset(point(px(0.), px(0.)));
        self.menu = None;
        self.open_editor(window, cx);
        cx.notify();
    }

    pub fn select_note(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected.as_deref() == Some(id) {
            return;
        }
        self.selected = Some(id.to_string());
        self.menu = None;
        self.list_scroll.set_offset(point(px(0.), px(0.)));
        self.open_editor(window, cx);
        cx.notify();
    }

    /// 窄窗口：点搜索圆钮 → 展开搜索输入框并聚焦。
    pub fn open_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search_open = true;
        self.search.update(cx, |s, cx| s.focus(window, cx));
        cx.notify();
    }

    /// 打开（或再点关闭）格式 / 附件 浮层，箭头尖对准点击的按钮。
    pub fn open_popover(&mut self, kind: PopoverKind, click_x: f32, window: &mut Window, cx: &mut Context<Self>) {
        if self.popover.as_ref().is_some_and(|p| p.kind == kind) {
            self.popover = None;
            cx.notify();
            return;
        }
        let win_w = f32::from(window.viewport_size().width);
        let w = match kind {
            PopoverKind::Format => 190.0,
            PopoverKind::Attach => 156.0,
        };
        let x = (click_x - w / 2.0 + 12.0).clamp(8.0, (win_w - w - 8.0).max(8.0));
        self.popover = Some(PopoverState { kind, x, y: 58.0 });
        self.menu = None;
        cx.notify();
    }

    /// 格式浮层里的操作，全部作用在 leaf-editor 的当前块 / 选区上。
    pub fn format_cmd(&mut self, cmd: FormatCmd, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.editor.clone() else { return };
        let focus = editor.read(cx).focus().clone();
        window.focus(&focus, cx);
        let closes = matches!(
            cmd,
            FormatCmd::H1 | FormatCmd::H2 | FormatCmd::H3 | FormatCmd::Body | FormatCmd::Mono | FormatCmd::Bullet | FormatCmd::Dash | FormatCmd::Numbered | FormatCmd::Quote
        );
        editor.update(cx, |ed, cx| {
            use leaf_editor::{BlockKind, ColorName, Mark, SlashKind};
            match cmd {
                FormatCmd::Bold => ed.toggle_mark(Mark::Bold, window, cx),
                FormatCmd::Italic => ed.toggle_mark(Mark::Italic, window, cx),
                FormatCmd::Underline => ed.toggle_mark(Mark::Underline, window, cx),
                FormatCmd::Strike => ed.toggle_mark(Mark::Strike, window, cx),
                FormatCmd::HiliteYellow => {
                    let on = ed.mark_active(|m| m.bg_color.as_ref().is_some_and(|c| c.0 == "light-yellow"));
                    let bg = if on { None } else { Some(ColorName("light-yellow".into())) };
                    ed.apply_color(None, Some(bg), window, cx);
                }
                FormatCmd::HilitePurple => {
                    let on = ed.mark_active(|m| m.bg_color.as_ref().is_some_and(|c| c.0 == "light-purple"));
                    let bg = if on { None } else { Some(ColorName("light-purple".into())) };
                    ed.apply_color(None, Some(bg), window, cx);
                }
                FormatCmd::H1 => ed.turn(BlockKind::Heading { level: 1, seq_auto: false }, true, window, cx),
                FormatCmd::H2 => ed.turn(BlockKind::Heading { level: 2, seq_auto: false }, true, window, cx),
                FormatCmd::H3 => ed.turn(BlockKind::Heading { level: 3, seq_auto: false }, true, window, cx),
                FormatCmd::Body => ed.turn(BlockKind::Text, true, window, cx),
                FormatCmd::Mono => ed.run_slash(SlashKind::Code, window, cx),
                FormatCmd::Bullet | FormatCmd::Dash => ed.turn(BlockKind::Bullet, true, window, cx),
                FormatCmd::Numbered => ed.turn(BlockKind::Ordered { seq: None }, true, window, cx),
                FormatCmd::Quote => ed.turn(BlockKind::Quote, true, window, cx),
            }
        });
        if closes {
            self.popover = None;
        }
        cx.notify();
    }

    /// 附件浮层：选取照片或视频 / 录音 / 附加文件（沿用 leaf-editor 自己的斜杠命令插入）。
    pub fn attach_cmd(&mut self, cmd: AttachCmd, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.editor.clone() else { return };
        let focus = editor.read(cx).focus().clone();
        window.focus(&focus, cx);
        self.popover = None;
        match cmd {
            AttachCmd::Image => {
                editor.update(cx, |ed, cx| ed.run_slash(leaf_editor::SlashKind::Image, window, cx))
            }
            AttachCmd::File => {
                editor.update(cx, |ed, cx| ed.run_slash(leaf_editor::SlashKind::File, window, cx))
            }
            // 录音：原型未接麦克风采集，点了只收起浮层。
            AttachCmd::Audio => {}
        }
        cx.notify();
    }

    /// 工具栏三个按钮：清单、表格（插入 Markdown 表格）、标记（黄色高亮开关）。
    pub fn toolbar_cmd(&mut self, cmd: ToolbarCmd, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.editor.clone() else { return };
        let focus = editor.read(cx).focus().clone();
        window.focus(&focus, cx);
        self.popover = None;
        self.menu = None;
        editor.update(cx, |ed, cx| {
            use leaf_editor::{BlockKind, ColorName, SlashKind};
            match cmd {
                ToolbarCmd::Checklist => ed.turn(BlockKind::Todo { done: false }, true, window, cx),
                // 表格：leaf-editor 的 Markdown 表格（GFM 管道表格，插入一个 3×3 的简单表格）
                ToolbarCmd::Table => ed.run_slash(SlashKind::Table, window, cx),
                ToolbarCmd::Markup => {
                    let on = ed.mark_active(|m| m.bg_color.as_ref().is_some_and(|c| c.0 == "light-yellow"));
                    let bg = if on { None } else { Some(ColorName("light-yellow".into())) };
                    ed.apply_color(None, Some(bg), window, cx);
                }
            }
        });
        cx.notify();
    }

    pub fn toggle_sidebar(&mut self, cx: &mut Context<Self>) {
        self.sidebar = !self.sidebar;
        cx.notify();
    }

    /* ─────────────────────────── settings (设置) ─────────────────────────── */

    /// Open 设置 (from the sidebar's bottom-left gear): the sidebar shows its nav pages.
    pub fn open_settings(&mut self, page: SettingsPage, cx: &mut Context<Self>) {
        self.flush_save(cx);
        self.menu = None;
        self.popover = None;
        self.ctx_menu = None;
        self.note_menu = None;
        self.search_dlg = None;
        self.new_folder = None;
        self.settings_open = true;
        self.trash_open = false;
        self.sidebar = true;
        if self.settings_page != page {
            self.settings_scroll.set_offset(point(px(0.), px(0.)));
        }
        self.settings_page = page;
        cx.notify();
    }

    /// Back from 设置 to the notes.
    pub fn close_settings(&mut self, cx: &mut Context<Self>) {
        self.settings_open = false;
        cx.notify();
    }

    /// 设置 › 文档库: move the whole library folder into iCloud 云盘 (or back to 文稿). The library
    /// is plain Markdown files, so macOS's iCloud Drive does the syncing; the pointer in
    /// `library.json` follows, leaf-editor's asset root is re-pointed and absolute paths into the
    /// old library inside the notes are rewritten.
    pub fn move_library(&mut self, to_icloud: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.flush_save(cx);
        let dest = if to_icloud {
            match Store::icloud_drive() {
                Some(drive) => drive.join("Apple Notes 原型库"),
                None => {
                    self.library_msg = Some("未检测到 iCloud 云盘：请先在系统设置中登录 iCloud 并打开 iCloud 云盘。".into());
                    cx.notify();
                    return;
                }
            }
        } else {
            Store::local_default()
        };
        if Store::in_icloud_drive(&self.store.root) == to_icloud {
            return;
        }
        match self.store.move_to(&dest) {
            Ok(_) => {
                // Absolute picture paths in the notes still name the old folder: rebase them to
                // where the library is now (raw or percent-encoded), then read the notes again.
                self.store.repair_paths();
                self.notes = self.store.scan();
                leaf_editor::set_root(leaf_editor::library_root(&self.store.editor_root_in(crate::store::ICLOUD_DIR)));
                self.library_msg = None;
                self.fp = self.store.fingerprint();
                self.editor_note = None;
                self.open_editor(window, cx);
            }
            Err(e) => self.library_msg = Some(format!("移动文档库失败：{e}")),
        }
        cx.notify();
    }

    /// 文档内查找 / 查找和替换 (⌘F / ⇧⌘H): opens leaf-editor's find box over the note.
    pub fn find_in_doc(&mut self, replace: bool, window: &mut Window, cx: &mut Context<Self>) {
        let _ = window;
        if self.settings_open {
            return;
        }
        if let Some(ed) = &self.editor {
            ed.update(cx, |e, cx| e.open_find(replace, window, cx));
        }
    }

    pub fn set_settings_page(&mut self, page: SettingsPage, cx: &mut Context<Self>) {
        self.settings_page = page;
        self.settings_scroll.set_offset(point(px(0.), px(0.)));
        cx.notify();
    }

    /// Change leaf-editor's preferences (app-level `settings.json`): applied at once, saved to
    /// disk, and the open editor redrawn.
    pub fn set_pref(&mut self, f: impl FnOnce(&mut leaf_editor::prefs::Preferences), cx: &mut Context<Self>) {
        f(&mut self.prefs);
        self.prefs.doc_props = false;
        self.prefs.doc_info = false;
        let path = self.store.root.join(crate::store::SETTINGS_FILE);
        if let Ok(t) = serde_json::to_string_pretty(&self.prefs) {
            let _ = std::fs::write(&path, t);
        }
        leaf_editor::prefs::apply(self.prefs.clone());
        if let Some(ed) = &self.editor {
            ed.update(cx, |_, cx| cx.notify());
        }
        cx.notify();
    }

    /// The list column's least width, and the editor's least share of the window beside it.
    pub const LIST_MIN_W: f32 = 180.0;
    pub const EDITOR_MIN_W: f32 = 360.0;

    /// The note list's width for the current sidebar state (unclamped).
    pub fn list_w(&self) -> f32 {
        if self.sidebar { self.list_open } else { self.list_closed }
    }

    /// The list width as the window shows it: the dragged width, clamped so the editor keeps
    /// `EDITOR_MIN_W` (the sidebar is 214 when open, nothing when folded).
    pub fn list_w_for(&self, win_w: f32) -> f32 {
        let side = if self.sidebar { 214.0 } else { 0.0 };
        let hi = (win_w - side - Self::EDITOR_MIN_W).max(Self::LIST_MIN_W);
        self.list_w().clamp(Self::LIST_MIN_W, hi)
    }

    /// The list edge dragged to pointer `x`: the width follows the pointer from where it was
    /// pressed, kept between `LIST_MIN_W` and what leaves the editor `EDITOR_MIN_W`. Saved a
    /// quarter second after the drag rests.
    pub fn drag_list_to(&mut self, x: f32, win_w: f32, cx: &mut Context<Self>) {
        let Some((start_x, start_w)) = self.list_drag else { return };
        let side = if self.sidebar { 214.0 } else { 0.0 };
        let hi = (win_w - side - Self::EDITOR_MIN_W).max(Self::LIST_MIN_W);
        let w = (start_w + (x - start_x)).clamp(Self::LIST_MIN_W, hi);
        let cur = self.list_w();
        if (w - cur).abs() < 0.5 {
            return;
        }
        if self.sidebar {
            self.list_open = w;
        } else {
            self.list_closed = w;
        }
        self.list_layout_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(250)).await;
            let _ = this.update(cx, |this, _| this.save_layout());
        }));
        cx.notify();
    }

    /// Writes the dragged column widths to `.apple-notes/layout.json`.
    pub fn save_layout(&mut self) {
        let layout = crate::store::UiLayout { list_open: self.list_open, list_closed: self.list_closed };
        self.store.save_ui_layout(&layout);
    }

    /* ─────────────────────────── 文档库 (libraries) ─────────────────────────── */

    /// Pick a non-iCloud library's 备忘录 row.
    pub fn set_lib_folder(&mut self, dir: String, window: &mut Window, cx: &mut Context<Self>) {
        self.trash_open = false;
        self.lib_folder = Some(dir);
        self.selected_extra = None;
        self.tag = TagFilter::default();
        self.query.clear();
        self.search.update(cx, |s, cx| s.set_value("", window, cx));
        let list: Vec<String> = self.view_notes().into_iter().map(|n| n.id.clone()).collect();
        self.selected = list.first().cloned();
        self.list_scroll.set_offset(point(px(0.), px(0.)));
        self.menu = None;
        self.open_editor(window, cx);
        cx.notify();
    }

    /// Right-click on a library section heading: its menu at the pointer.
    pub fn open_lib_menu(&mut self, idx: usize, x: f32, y: f32, cx: &mut Context<Self>) {
        self.menu = None;
        self.ctx_menu = None;
        self.note_menu = None;
        self.lib_menu = Some(LibMenu { idx, x, y, confirm: false, restore: false });
        cx.notify();
    }

    pub fn lib_menu_close(&mut self, cx: &mut Context<Self>) {
        self.lib_menu = None;
        cx.notify();
    }

    /// 「新建文档库」: a name field in a small sheet (the new-folder dialog's 400-wide style).
    pub fn open_new_lib_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.lib_menu = None;
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("文档库名称").clean_on_escape());
        let sub = cx.subscribe_in(&input, window, |this: &mut NotesApp, input, ev: &InputEvent, window, cx| match ev {
            InputEvent::Change | InputEvent::Focus | InputEvent::Blur => cx.notify(),
            InputEvent::PressEnter { .. } => this.confirm_new_library(window, cx),
            _ => { let _ = input; }
        });
        input.update(cx, |s, cx| s.focus(window, cx));
        self.new_lib = Some(NewLibDlg { input, _sub: sub });
        cx.notify();
    }

    pub fn close_new_lib_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.new_lib = None;
        window.focus(&self.focus, cx);
        cx.notify();
    }

    /// 好 / Enter in 「新建文档库」: a directory `<root>/<name>/备忘录` (unique name, Quiet.md's
    /// file-name rules), added after the last library and picked at once.
    pub fn confirm_new_library(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dlg) = &self.new_lib else { return };
        let raw = dlg.input.read(cx).value().trim().to_string();
        let name = if raw.is_empty() { "新建文档库".to_string() } else { raw };
        let base = data::file_name(&name);
        let mut dir = base.clone();
        let mut n = 2;
        while self.store.root.join(&dir).exists() || self.libraries.iter().any(|l| l.dir == dir) {
            dir = data::numbered(&base, n);
            n += 1;
        }
        let memo = self.store.root.join(&dir).join("备忘录");
        if std::fs::create_dir_all(&memo).is_err() {
            return;
        }
        self.store.ensure_library_dirs(&dir);
        let id = format!("lib-{}", chrono::Local::now().timestamp_millis());
        self.libraries.push(Library { id, name, dir: dir.clone(), builtin: false, hidden: false });
        self.store.save_libraries(&self.libraries);
        self.new_lib = None;
        self.lib_folder = None;
        self.set_lib_folder(format!("{dir}/备忘录"), window, cx);
    }

    /// 移出侧边栏: the library is kept on disk and in `libraries.json` as hidden.
    pub fn hide_library(&mut self, idx: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(lib) = self.libraries.get_mut(idx) else { return };
        if lib.is_icloud() {
            return;
        }
        lib.hidden = true;
        let prefix = format!("{}/", lib.dir);
        let memo = lib.memo_dir();
        self.store.save_libraries(&self.libraries);
        self.lib_menu = None;
        if self.lib_folder.as_deref().is_some_and(|d| d == memo || d.starts_with(&prefix)) {
            self.lib_folder = None;
            self.set_folder(FolderId::Memo, window, cx);
        }
        cx.notify();
    }

    /// Un-hides a library that was 移出侧边栏.
    pub fn restore_library(&mut self, idx: usize, cx: &mut Context<Self>) {
        if let Some(lib) = self.libraries.get_mut(idx) {
            lib.hidden = false;
            self.store.save_libraries(&self.libraries);
        }
        self.lib_menu = None;
        cx.notify();
    }

    /// 删除文档库 from the heading menu: close the menu and ask in a centred dialog.
    pub fn ask_delete_library(&mut self, idx: usize, cx: &mut Context<Self>) {
        self.lib_menu = None;
        self.delete_lib_confirm = Some(idx);
        cx.notify();
    }

    pub fn cancel_delete_library(&mut self, cx: &mut Context<Self>) {
        self.delete_lib_confirm = None;
        cx.notify();
    }

    /// 删除 in the confirmation dialog.
    pub fn confirm_delete_library(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(idx) = self.delete_lib_confirm.take() else { return };
        self.delete_library(idx, window, cx);
    }

    /// 删除文档库 (after the confirmation dialog): the notes inside go to
    /// `.apple-notes/trash/` and the library's directory is removed; iCloud (the root) stays.
    pub fn delete_library(&mut self, idx: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(lib) = self.libraries.get(idx).cloned() else { return };
        if lib.is_icloud() {
            self.lib_menu = None;
            return;
        }
        self.flush_save(cx);
        let prefix = format!("{}/", lib.dir);
        let ids: Vec<String> = self.notes.iter().filter(|n| n.dir.starts_with(&prefix)).map(|n| n.id.clone()).collect();
        if self.pending_save.as_ref().is_some_and(|p| ids.contains(p)) {
            self.pending_save = None;
            self.save_task = None;
        }
        for n in self.notes.iter().filter(|n| ids.iter().any(|id| id == &n.id)) {
            let _ = self.store.trash(n);
        }
        self.notes.retain(|n| !ids.iter().any(|id| id == &n.id));
        if self.pinned.iter().any(|p| ids.contains(p)) {
            self.pinned.retain(|p| !ids.contains(p));
            self.store.save_pinned(&self.pinned);
        }
        let _ = self.store.remove_library_dir(&lib.dir);
        self.libraries.remove(idx);
        self.store.save_libraries(&self.libraries);
        self.lib_menu = None;
        self.fp = self.store.fingerprint();
        if self.lib_folder.as_deref().is_some_and(|d| d.starts_with(&prefix)) {
            self.lib_folder = None;
            self.set_folder(FolderId::Memo, window, cx);
        } else if self.selected.as_ref().is_some_and(|id| !self.notes.iter().any(|n| &n.id == id)) {
            let next = self.view_notes().first().map(|n| n.id.clone());
            self.selected = next;
            self.editor_note = None;
            self.open_editor(window, cx);
        }
        cx.notify();
    }

    /* ─────────────────────────── 回收站 (trash) ─────────────────────────── */

    /// Bottom-left 回收站 button: show 最近删除 in the main area.
    pub fn open_trash(&mut self, cx: &mut Context<Self>) {
        self.flush_save(cx);
        self.menu = None;
        self.popover = None;
        self.ctx_menu = None;
        self.note_menu = None;
        self.search_dlg = None;
        self.new_folder = None;
        self.lib_menu = None;
        self.settings_open = false;
        self.trash_open = true;
        self.trash_items = self.store.trash_entries();
        self.trash_scroll_set_top(cx);
        cx.notify();
    }

    fn trash_scroll_set_top(&self, _cx: &mut Context<Self>) {
        self.settings_scroll.set_offset(point(px(0.), px(0.)));
    }

    pub fn close_trash(&mut self, cx: &mut Context<Self>) {
        self.trash_open = false;
        cx.notify();
    }

    /// 恢复: moves a trashed note back into 备忘录 (or a trashed folder back into iCloud) and
    /// refreshes the list.
    pub fn trash_restore(&mut self, file: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Ok(id) = self.store.restore_trash(file) {
            self.notes = self.store.scan();
            self.extra_folders = Self::load_extras(&self.store);
            self.fp = self.store.fingerprint();
            self.trash_items = self.store.trash_entries();
            self.trash_open = false;
            self.folder = FolderId::Memo;
            self.selected_extra = None;
            self.lib_folder = None;
            self.selected = id.or_else(|| self.view_notes().first().map(|n| n.id.clone()));
            self.editor_note = None;
            self.open_editor(window, cx);
        }
        cx.notify();
    }

    pub fn trash_purge(&mut self, file: &str, cx: &mut Context<Self>) {
        let _ = self.store.purge_trash(file);
        self.trash_items = self.store.trash_entries();
        cx.notify();
    }

    pub fn trash_empty(&mut self, cx: &mut Context<Self>) {
        self.store.empty_trash();
        self.trash_items = self.store.trash_entries();
        cx.notify();
    }

    /// 新建备忘录：立刻在对应文件夹里写成 `新建备忘录.md`（同名则 `新建备忘录 (2).md` …）。
    pub fn new_note(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.flush_save(cx);
        let now = chrono::Local::now();
        let date = format!("{}/{}/{}", now.format("%Y"), now.format("%-m"), now.format("%-d"));
        let time = now.format("%H:%M").to_string();
        // The folder the new note is written into: the active user folder, else the active
        // built-in folder (smart ones save into 备忘录 with their tag).
        let (dir, mut tags): (String, Vec<String>) = if let Some(dir) = &self.lib_folder {
            (dir.clone(), Vec::new())
        } else if let Some(e) = self.selected_extra.and_then(|i| self.extra_folders.get(i)) {
            if e.is_smart() {
                ("iCloud/备忘录".to_string(), Vec::new())
            } else {
                (e.dir_path().to_string(), Vec::new())
            }
        } else {
            match self.folder {
                FolderId::Quick => ("快速备忘录".to_string(), Vec::new()),
                FolderId::Qq => ("QQ/备忘录".to_string(), Vec::new()),
                FolderId::Python => ("iCloud/备忘录".to_string(), vec!["#python".to_string()]),
                FolderId::Rust => ("iCloud/备忘录".to_string(), vec!["#rust".to_string()]),
                FolderId::Linux => ("iCloud/备忘录".to_string(), vec!["#Linux".to_string()]),
                _ => ("iCloud/备忘录".to_string(), Vec::new()),
            }
        };
        if !self.tag.included.is_empty() {
            tags = self.tag.included.clone();
        }
        let title = self.store.unique_stem(&dir, "新建备忘录");
        let yaml = data::compose_yaml(&date, &time, &tags);
        let mut note = Note {
            id: String::new(),
            dir,
            title,
            tags,
            date,
            time,
            body: String::new(),
            yaml,
            dirty: true,
            mtime: now.timestamp().max(0) as u64,
        };
        let Ok(id) = self.store.save(&note) else { return };
        note.id = id.clone();
        note.dirty = false;
        self.notes.push(note);
        self.fp = self.store.fingerprint();
        self.tag = TagFilter::default();
        self.query.clear();
        self.search.update(cx, |s, cx| s.set_value("", window, cx));
        self.selected = Some(id);
        self.menu = None;
        self.editor_note = None;
        self.list_scroll.set_offset(point(px(0.), px(0.)));
        self.open_editor(window, cx);
        if let Some(ed) = &self.editor {
            let f = ed.read(cx).focus().clone();
            window.focus(&f, cx);
        }
        cx.notify();
    }

    /// 删除：文件移到库里的 `.apple-notes/trash/`，笔记列表随之更新。
    pub fn delete_note(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.selected.clone() else { return };
        if self.pending_save.as_deref() == Some(id.as_str()) {
            self.pending_save = None;
            self.save_task = None;
        }
        if let Some(n) = self.notes.iter().find(|n| n.id == id) {
            let _ = self.store.trash(n);
        }
        self.notes.retain(|n| n.id != id);
        if self.pinned.iter().any(|p| p == &id) {
            self.pinned.retain(|p| p != &id);
            self.store.save_pinned(&self.pinned);
        }
        self.fp = self.store.fingerprint();
        let list: Vec<String> = self.view_notes().into_iter().map(|n| n.id.clone()).collect();
        self.selected = list.first().cloned();
        self.menu = None;
        self.editor_note = None;
        self.open_editor(window, cx);
        cx.notify();
    }

    pub fn open_menu(&mut self, kind: MenuKind, x: f32, y: f32, cx: &mut Context<Self>) {
        if self.menu.as_ref().is_some_and(|m| m.kind == kind) {
            self.menu = None;
        } else {
            self.menu = Some(MenuState { kind, x: x - 76.0, y });
        }
        cx.notify();
    }

    /* ─────────────────────────── editor ─────────────────────────── */

    pub fn open_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // switching notes (or rebuilding after an outside change) saves the pending edit first
        self.flush_save(cx);
        if self.editor_note == self.selected && self.editor.is_some() && self.selected.is_some() {
            return;
        }
        self.editor_note = self.selected.clone();
        let Some(note) = self
            .selected
            .as_ref()
            .and_then(|id| self.notes.iter().find(|n| &n.id == id))
            .cloned()
        else {
            self.editor = None;
            self._editor_sub = None;
            return;
        };
        let md = note.markdown();
        let title = note.title.clone();
        let modified = note.timestamp();
        // leaf-editor keeps its own data (settings, attachments) per library: point it at the
        // active note's library `.conf/editor` before opening the note.
        let lib_dir = self.store.library_dir_of(&note.dir);
        leaf_editor::set_root(leaf_editor::library_root(&self.store.editor_root_in(&lib_dir)));
        let editor = cx.new(|cx| {
            let mut ed = leaf_editor::EditorState::from_markdown(&md, &title, modified, leaf_editor::PageWidth::Full, window, cx);
            // Every note is a Markdown file: Quiet.md's Markdown mode (`e.markdown = meta.markdown;
            // e.core.markdown = e.markdown;` in its app.rs). The "/" menu, the "+" insert panel and
            // the block handle's turn-into menu then offer only blocks Markdown writes back, and
            // colour/indent/line-number items of rich documents are left out.
            ed.markdown = true;
            ed.core.markdown = true;
            ed
        });
        let sub = cx.subscribe_in(
            &editor,
            window,
            |this: &mut NotesApp, editor, ev: &leaf_editor::EditorEvent, window, cx| {
                if let leaf_editor::EditorEvent::Search(q) = ev {
                    // an inline `#tag` (or a tag chip in 属性) was clicked: the 文档库内搜索 dialog
                    // with `tag:…`, as Quiet.md does
                    this.open_search_dialog(q, window, cx);
                    return;
                }
                if matches!(ev, leaf_editor::EditorEvent::Changed) {
                    let (md, props, title) = {
                        let ed = editor.read(cx);
                        let doc = ed.document();
                        (ed.markdown(), doc.props.clone().unwrap_or_default(), doc.title.text.trim().to_string())
                    };
                    if let Some(id) = this.editor_note.clone().or_else(|| this.selected.clone()) {
                        let mut changed = false;
                        if let Some(n) = this.notes.iter_mut().find(|n| n.id == id) {
                            let title_changed = !title.is_empty() && n.title != title;
                            if n.body != md || n.yaml != props.trim() || title_changed {
                                n.body = md;
                                // 时间 / tags properties may have been edited in the 属性 panel
                                n.apply_props(&props);
                                if title_changed {
                                    n.title = title;
                                }
                                n.dirty = true;
                                changed = true;
                            }
                        }
                        // only edits that changed something reach the disk
                        if changed {
                            this.schedule_save(id, cx);
                        }
                    }
                }
                cx.notify();
            },
        );
        self.editor = Some(editor);
        self._editor_sub = Some(sub);
    }
}

/// `备忘录/离线安装python包.md` → `离线安装python包`
fn file_stem(rel: &str) -> String {
    rel.rsplit('/').next().unwrap_or(rel).trim_end_matches(".md").to_string()
}

impl Render for NotesApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        ui::root(self, window, cx)
    }
}
