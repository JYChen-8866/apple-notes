//! Application state for the Apple Notes prototype: the same behaviour as
//! apple-notes-prototype.html, drawn with gpui-base / gpui-kit primitives and leaf-editor,
//! backed by a Quiet.md-style real-folder library on disk (see `store.rs`).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::*;

use crate::ai::{AiConfig, AiSession, AiStatus, PendingApproval, ToolStatus, UiItem};
use crate::runner::{RunEvent, RunPanel, RunStatus, RunnerConfig};
use crate::data::{self, FolderId, Note};
use crate::store::{Fingerprint, Library, Store, TrashEntry};
use crate::ui;

actions!(apple_notes, [ToggleAi, QuickCapture, QuickSaveCapture]);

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

/// The toolbar popovers: 格式 (paragraph styles + inline marks), 附件 (photo / audio / file) and
/// the AI quick-action menu under the intelegence icon.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PopoverKind {
    Format,
    Attach,
    Ai,
}

#[derive(Clone, Copy, Debug)]
pub struct PopoverState {
    pub kind: PopoverKind,
    pub x: f32,
    pub y: f32,
    /// The click's window x, for the popover pointer's position under the button.
    pub click_x: f32,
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
    Ai,
    Runner,
    Sync,
    Shortcuts,
    About,
}

impl SettingsPage {
    pub const ALL: [SettingsPage; 8] = [SettingsPage::Appearance, SettingsPage::Editing, SettingsPage::Library, SettingsPage::Ai, SettingsPage::Runner, SettingsPage::Sync, SettingsPage::Shortcuts, SettingsPage::About];
    pub fn title(self) -> &'static str {
        match self {
            SettingsPage::Appearance => "外观",
            SettingsPage::Editing => "编辑",
            SettingsPage::Library => "文档库",
            SettingsPage::Ai => "AI 助手",
            SettingsPage::Runner => "代码运行",
            SettingsPage::Sync => "同步",
            SettingsPage::Shortcuts => "快捷键",
            SettingsPage::About => "关于",
        }
    }
    pub fn icon(self) -> &'static str {
        match self {
            SettingsPage::Appearance => crate::icons::SET_APPEARANCE,
            SettingsPage::Editing => crate::icons::SET_EDITING,
            SettingsPage::Library => crate::icons::FOLDER,
            SettingsPage::Ai => crate::icons::PEN,
            SettingsPage::Runner => crate::icons::SET_CODE,
            SettingsPage::Sync => crate::icons::FOLDER,
            SettingsPage::Shortcuts => crate::icons::SET_SHORTCUTS,
            SettingsPage::About => crate::icons::SET_ABOUT,
        }
    }
}

/// Which font family a 设置 › 外观 font dropdown is picking for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FontTarget {
    Doc,
    Ui,
    Code,
    Fallback,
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
    /// The library the new folder is created in: a library's `dir` key (`iCloud`, `TT`, …).
    pub lib_key: String,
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

/// 速记: a small input-only popup (⌘⇧N); Enter saves the text as a note in 快速备忘录.
pub struct QuickCaptureDlg {
    pub editor: Entity<leaf_editor::EditorState>,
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
    /// Multi-selection in the note list (Shift+click range / ⌘/Ctrl+click toggle / Shift+↑↓);
    /// `selected` stays the anchor / opened note.
    pub multi_selected: Vec<String>,
    /// The moving end of a Shift range (⌘/Ctrl toggle or Shift+click/arrow); `selected` is the anchor.
    pub multi_focus: Option<String>,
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
    /// The sidebar's vertical scroll (libraries, folders, smart folders, tags).
    pub sidebar_scroll: ScrollHandle,
    /// Settings (设置) view: open or not, the page in front, its scroll, and 快捷键's filter field.
    pub settings_open: bool,
    pub settings_page: SettingsPage,
    pub settings_scroll: ScrollHandle,
    pub settings_filter: Entity<InputState>,
    /// This app's own copy of leaf-editor's preferences (`.conf/settings.json`), kept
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
    /// AI 助手 (V2): config (`ai.json`), panel state and the running harness session.
    pub ai_cfg: AiConfig,
    pub ai_open: bool,
    pub ai_input: Entity<InputState>,
    pub ai_session: Option<AiSession>,
    pub ai_scroll: ScrollHandle,
    /// The ported harness worker thread (SSHYard's builtin agent loop + policy gate).
    ai_engine: Option<crate::ai::bridge::AiEngine>,
    /// Reply channel of the approval prompt currently shown (if any).
    ai_answer: Option<std::sync::mpsc::Sender<crate::ai::policy::Answer>>,
    /// The tool card created for a pending approval: when its real ToolCard event arrives it
    /// is updated in place instead of adding a second card.
    ai_pending_slot: Option<(usize, String)>,
    /// Whether the last error can be retried with `ai_retry` (agent::Session::can_retry).
    pub ai_retryable: bool,
    _ai_poll_task: Option<Task<()>>,
    /// 设置 › 外观 字体选择面板 (open target) and its search field.
    pub font_picker: Option<FontTarget>,
    pub font_search: Entity<InputState>,
    /// 设置 › 外观 › 字体 text fields (document / interface / code / fallback family).
    pub font_doc_input: Entity<InputState>,
    pub font_ui_input: Entity<InputState>,
    pub font_code_input: Entity<InputState>,
    pub font_fallback_input: Entity<InputState>,
    /// 设置 › AI 助手 text fields.
    pub ai_base_input: Entity<InputState>,
    pub ai_model_input: Entity<InputState>,
    pub ai_key_input: Entity<InputState>,
    /// 速记 popup (⌘⇧N), while open.
    pub quick_capture: Option<QuickCaptureDlg>,
    /// Per-note metadata `.conf/note-meta.json` (table column widths, like Quiet.md's Meta).
    pub note_meta: std::collections::HashMap<String, crate::store::NoteMeta>,
    /// 代码运行 (remote runner): config (`.conf/runner.json`), the output panel and its task.
    pub runner_cfg: RunnerConfig,
    pub run_panel: Option<RunPanel>,
    pub run_scroll: ScrollHandle,
    pub runner_url_input: Entity<InputState>,
    pub runner_token_input: Entity<InputState>,
    run_rx: Option<Arc<std::sync::Mutex<std::sync::mpsc::Receiver<RunEvent>>>>,
    run_cancel: Arc<AtomicBool>,
    run_task: Option<Task<()>>,
    /// S3 同步 (notes-sync worker + config `sync.json`).
    pub sync: crate::sync::SyncController,
    pub sync_endpoint_input: Entity<InputState>,
    pub sync_region_input: Entity<InputState>,
    pub sync_bucket_input: Entity<InputState>,
    pub sync_prefix_input: Entity<InputState>,
    pub sync_access_input: Entity<InputState>,
    pub sync_secret_input: Entity<InputState>,
    pub sync_pass_input: Entity<InputState>,
    pub sync_recovery_input: Entity<InputState>,
    sync_task: Option<Task<()>>,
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

/// Map a byte offset in `old` (old plain text) to the equivalent offset in `new` (new plain
/// text) after a reload from disk: unchanged prefix/suffix shifts directly, an offset inside
/// a changed middle lands at the end of the common prefix.
fn map_plain_offset(old: &str, new: &str, off: usize) -> usize {
    let off = off.min(old.len());
    let ob = old.as_bytes();
    let nb = new.as_bytes();
    let mut p = 0;
    while p < ob.len() && p < nb.len() && ob[p] == nb[p] {
        p += 1;
    }
    if off <= p {
        return off.min(new.len());
    }
    let mut s = 0;
    while s < ob.len() - p && s < nb.len() - p && ob[ob.len() - 1 - s] == nb[nb.len() - 1 - s] {
        s += 1;
    }
    while s > 0 && (!old.is_char_boundary(old.len() - s) || !new.is_char_boundary(new.len() - s)) {
        s -= 1;
    }
    let old_tail = old.len() - s;
    if off >= old_tail {
        return new.len() - s + (off - old_tail);
    }
    p.min(new.len())
}

impl NotesApp {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let store = Store::open();
        let notes = store.scan();
        let fp = store.fingerprint();
        // 设置's preferences: app-level `settings.json`. The 属性 panel and 文档信息 row
        // are not part of this app (front matter is still read for 时间 / tags): both stay off.
        let prefs_file = store.app_file(crate::store::SETTINGS_FILE);
        let mut app_prefs: leaf_editor::prefs::Preferences = std::fs::read_to_string(&prefs_file)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default();
        let cleaned = app_prefs.doc_props || app_prefs.doc_info || !prefs_file.exists();
        app_prefs.doc_props = false;
        app_prefs.doc_info = false;
        leaf_editor::prefs::apply(app_prefs.clone());
        leaf_editor::emoji_style::apply(cx);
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

        let font_search = cx.new(|cx| InputState::new(window, cx).placeholder("搜索字体").clean_on_escape());
        cx.subscribe_in(&font_search, window, |_this: &mut NotesApp, _, ev: &InputEvent, _w, cx| {
            if matches!(ev, InputEvent::Change | InputEvent::Focus | InputEvent::Blur) {
                cx.notify();
            }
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

        let ai_cfg = AiConfig::load(&store.root);
        let ai_input = cx.new(|cx| InputState::new(window, cx).placeholder("给 AI 下达指令…"));
        cx.subscribe_in(&ai_input, window, |this: &mut NotesApp, _input, ev: &InputEvent, window, cx| match ev {
            InputEvent::PressEnter { .. } => this.ai_send(window, cx),
            InputEvent::Change | InputEvent::Focus | InputEvent::Blur => cx.notify(),
            _ => {}
        })
        .detach();
        let ai_base_input = cx.new(|cx| InputState::new(window, cx).placeholder("默认：https://api.anthropic.com").clean_on_escape().default_value(ai_cfg.base_url.clone()));
        cx.subscribe_in(&ai_base_input, window, |this: &mut NotesApp, input, ev: &InputEvent, _w, cx| {
            if matches!(ev, InputEvent::Change | InputEvent::Blur) {
                let v = input.read(cx).value().trim().to_string();
                if v != this.ai_cfg.base_url { this.ai_cfg.base_url = v; this.ai_cfg.save(&this.store.root); }
            }
            cx.notify();
        })
        .detach();
        let ai_model_input = cx.new(|cx| InputState::new(window, cx).placeholder("模型名").clean_on_escape().default_value(ai_cfg.model.clone()));
        cx.subscribe_in(&ai_model_input, window, |this: &mut NotesApp, input, ev: &InputEvent, _w, cx| {
            if matches!(ev, InputEvent::Change | InputEvent::Blur) {
                let v = input.read(cx).value().trim().to_string();
                if v != this.ai_cfg.model { this.ai_cfg.model = v; this.ai_cfg.save(&this.store.root); }
            }
            cx.notify();
        })
        .detach();
        let ai_key_input = cx.new(|cx| InputState::new(window, cx).placeholder("API Key").clean_on_escape().masked(true).default_value(ai_cfg.api_key.clone()));
        cx.subscribe_in(&ai_key_input, window, |this: &mut NotesApp, input, ev: &InputEvent, _w, cx| {
            if matches!(ev, InputEvent::Change | InputEvent::Blur) {
                let v = input.read(cx).value().trim().to_string();
                if v != this.ai_cfg.api_key { this.ai_cfg.api_key = v; this.ai_cfg.save(&this.store.root); }
            }
            cx.notify();
        })
        .detach();

        let mk_font_input = |window: &mut Window, cx: &mut Context<NotesApp>, value: &str, ph: &'static str| cx.new(|cx| InputState::new(window, cx).placeholder(ph).default_value(value.to_string()));
        let font_doc_input = mk_font_input(window, cx, &app_prefs.doc_family, "默认（文档字体，如 PingFang SC）");
        let font_ui_input = mk_font_input(window, cx, &app_prefs.ui_family, "默认（界面字体）");
        let font_code_input = mk_font_input(window, cx, &app_prefs.code_family, "默认（代码字体，如 Menlo）");
        let font_fallback_input = mk_font_input(window, cx, &app_prefs.fallback_family, "默认（第二字体 / 回退字体）");
        macro_rules! font_sub {
            ($input:ident, $field:ident) => {{
                cx.subscribe_in(&$input, window, |this: &mut NotesApp, input, ev: &InputEvent, _w, cx| {
                    if matches!(ev, InputEvent::Change | InputEvent::Blur) {
                        let v = input.read(cx).value().trim().to_string();
                        if v != this.prefs.$field {
                            this.set_pref(|p| p.$field = v, cx);
                        }
                    }
                    cx.notify();
                })
                .detach();
            }};
        }
        font_sub!(font_doc_input, doc_family);
        font_sub!(font_ui_input, ui_family);
        font_sub!(font_code_input, code_family);
        font_sub!(font_fallback_input, fallback_family);
        let runner_cfg = RunnerConfig::load(&store.root);
        let runner_url_input = cx.new(|cx| InputState::new(window, cx).placeholder("http://127.0.0.1:8790").clean_on_escape().default_value(runner_cfg.url.clone()));
        cx.subscribe_in(&runner_url_input, window, |this: &mut NotesApp, input, ev: &InputEvent, _w, cx| {
            if matches!(ev, InputEvent::Change | InputEvent::Blur) {
                let v = input.read(cx).value().trim().to_string();
                if v != this.runner_cfg.url { this.runner_cfg.url = v; this.runner_cfg.save(&this.store.root); }
            }
            cx.notify();
        })
        .detach();
        let runner_token_input = cx.new(|cx| InputState::new(window, cx).placeholder("Bearer token").clean_on_escape().masked(true).default_value(runner_cfg.token.clone()));
        cx.subscribe_in(&runner_token_input, window, |this: &mut NotesApp, input, ev: &InputEvent, _w, cx| {
            if matches!(ev, InputEvent::Change | InputEvent::Blur) {
                let v = input.read(cx).value().trim().to_string();
                if v != this.runner_cfg.token { this.runner_cfg.token = v; this.runner_cfg.save(&this.store.root); }
            }
            cx.notify();
        })
        .detach();

        // ── S3 同步: worker + config inputs (iCloud 文档库) ──
        let sync_cfg = crate::sync::SyncConfig::load(&store.root);
        let sync = crate::sync::SyncController::new(sync_cfg.clone(), store.root.clone());
        let mk_sync_input = |window: &mut Window, cx: &mut Context<NotesApp>, value: &str, ph: &'static str| {
            cx.new(|cx| InputState::new(window, cx).placeholder(ph).clean_on_escape().default_value(value.to_string()))
        };
        // Secrets (S3 secret key, vault passphrase, recovery code) are password fields.
        let mk_sync_secret = |window: &mut Window, cx: &mut Context<NotesApp>, value: &str, ph: &'static str| {
            cx.new(|cx| InputState::new(window, cx).placeholder(ph).clean_on_escape().masked(true).default_value(value.to_string()))
        };
        let sync_endpoint_input = mk_sync_input(window, cx, &sync_cfg.endpoint, "例如 https://s3.bitiful.net");
        {
            let sync_ref = &sync;
            let _ = sync_ref;
        }
        let sync_region_input = mk_sync_input(window, cx, &sync_cfg.region, "例如 cn-east-1 / auto");
        let sync_bucket_input = mk_sync_input(window, cx, &sync_cfg.bucket, "Bucket 名称");
        let sync_prefix_input = mk_sync_input(window, cx, &sync_cfg.prefix, "前缀（可留空）");
        let sync_access_input = mk_sync_input(window, cx, &sync_cfg.access_key, "Access Key ID");
        let sync_secret_input = mk_sync_secret(window, cx, &sync_cfg.secret_key, "Secret Access Key");
        let sync_pass_input = mk_sync_secret(window, cx, &sync_cfg.passphrase, "端到端加密口令");
        let sync_recovery_input = mk_sync_secret(window, cx, "", "恢复码（忘记口令/新设备时填写，仅内存使用）");
        macro_rules! sync_sub {
            ($input:ident, $field:ident) => {{
                cx.subscribe_in(&$input, window, |this: &mut NotesApp, input, ev: &InputEvent, _w, cx| {
                    if matches!(ev, InputEvent::Change | InputEvent::Blur) {
                        let v = input.read(cx).value().trim().to_string();
                        if this.sync.config().$field != v {
                            this.sync.update(|c| c.$field = v.clone());
                        }
                    }
                    cx.notify();
                })
                .detach();
            }};
        }
        sync_sub!(sync_endpoint_input, endpoint);
        sync_sub!(sync_region_input, region);
        sync_sub!(sync_bucket_input, bucket);
        sync_sub!(sync_prefix_input, prefix);
        sync_sub!(sync_access_input, access_key);
        {
            // Secrets are persisted to the OS keychain on blur only (avoids a keychain write per keystroke).
            cx.subscribe_in(&sync_secret_input, window, |this: &mut NotesApp, input, ev: &InputEvent, _w, cx| {
                if matches!(ev, InputEvent::Blur) {
                    let v = input.read(cx).value().trim().to_string();
                    if this.sync.config().secret_key != v {
                        this.sync.update(|c| c.secret_key = v.clone());
                    }
                }
                cx.notify();
            })
            .detach();
        }
        {
            cx.subscribe_in(&sync_recovery_input, window, |this: &mut NotesApp, input, ev: &InputEvent, _w, cx| {
                if matches!(ev, InputEvent::Change | InputEvent::Blur) {
                    let v = input.read(cx).value().trim().to_string();
                    if this.sync.config().recovery_code != v {
                        this.sync.update(|c| c.recovery_code = v.clone());
                    }
                }
                cx.notify();
            })
            .detach();
        }
        {
            // passphrase is not trimmed (spaces are legal in a passphrase)
            cx.subscribe_in(&sync_pass_input, window, |this: &mut NotesApp, input, ev: &InputEvent, _w, cx| {
                if matches!(ev, InputEvent::Blur) {
                    let v = input.read(cx).value().to_string();
                    if this.sync.config().passphrase != v {
                        this.sync.update(|c| c.passphrase = v.clone());
                    }
                }
                cx.notify();
            })
            .detach();
        }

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
            selected: selected.clone(),
            multi_selected: selected.clone().into_iter().collect(),
            multi_focus: selected,
            sidebar: true,
            search_open: false,
            menu: None,
            popover: None,
            search,
            editor: None,
            editor_note: None,
            _editor_sub: None,
            list_scroll: ScrollHandle::new(),
            sidebar_scroll: ScrollHandle::new(),
            settings_open: false,
            settings_page: SettingsPage::Appearance,
            settings_scroll: ScrollHandle::new(),
            settings_filter,
            font_picker: None,
            font_search,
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
            ai_cfg,
            ai_open: false,
            ai_input,
            ai_session: None,
            ai_scroll: ScrollHandle::new(),
            ai_engine: None,
            ai_answer: None,
            ai_pending_slot: None,
            ai_retryable: false,
            _ai_poll_task: None,
            ai_base_input,
            ai_model_input,
            ai_key_input,
            font_doc_input,
            font_ui_input,
            font_code_input,
            font_fallback_input,
            quick_capture: None,
            note_meta: store.load_note_meta(),
            runner_cfg,
            run_panel: None,
            run_scroll: ScrollHandle::new(),
            runner_url_input,
            runner_token_input,
            run_rx: None,
            run_cancel: Arc::new(AtomicBool::new(false)),
            run_task: None,
            sync,
            sync_endpoint_input,
            sync_region_input,
            sync_bucket_input,
            sync_prefix_input,
            sync_access_input,
            sync_secret_input,
            sync_pass_input,
            sync_recovery_input,
            sync_task: None,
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
        // Give the editor keyboard focus at launch so shortcuts (⌘F, ⌘⇧N, ⌘⇧A, Esc) work at once.
        if let Some(ed) = &app.editor {
            let f = ed.read(cx).focus().clone();
            window.focus(&f, cx);
        }
        // Another program (or Finder) may change the library: look again every so often.
        app._poll_task = Some(cx.spawn_in(window, async move |this, cx| loop {
            cx.background_executor().timer(POLL_EVERY).await;
            if this.update_in(cx, |this, window, cx| this.poll_disk(window, cx)).is_err() {
                break;
            }
        }));
        // AI harness events (streamed text, tool cards, approval prompts, tool requests).
        app._ai_poll_task = Some(cx.spawn_in(window, async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_millis(25)).await;
            if this.update_in(cx, |this, window, cx| this.ai_pump(window, cx)).is_err() {
                break;
            }
        }));
        // S3 同步: drain worker events (status + reload) and run an initial round when enabled.
        app.sync_task = Some(cx.spawn_in(window, async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_millis(150)).await;
            if this.update_in(cx, |this, window, cx| this.poll_sync(window, cx)).is_err() {
                break;
            }
        }));
        if app.sync.config().enabled {
            app.sync_now();
        }
        app
    }

    /* ─────────────────────────── S3 sync ─────────────────────────── */

    fn sync_overrides(&self) -> std::collections::BTreeMap<String, Vec<u8>> {
        let mut m = std::collections::BTreeMap::new();
        for n in &self.notes {
            if n.dirty || self.pending_save.as_deref() == Some(n.id.as_str()) {
                m.insert(n.id.clone(), crate::store::compose_file(&n.yaml, &n.body).into_bytes());
            }
        }
        m
    }

    /// Trigger a sync round now (current dirty buffer included as overrides).
    pub fn sync_now(&self) {
        if self.sync.config().enabled {
            self.sync.wake(self.sync_overrides(), self.editor_note.clone());
        }
    }

    pub fn sync_probe(&self) {
        self.sync.probe();
    }

    pub fn sync_reset_remote(&self) {
        self.sync.reset_remote();
    }

    fn poll_sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(info) = self.sync.poll() {
            self.apply_sync_reload(info, window, cx);
        }
        cx.notify();
    }

    /// Handle a finished round: if the user typed while the worker was running, rebase that newer
    /// buffer over the merged disk content (spec §9.4) instead of throwing it away; then reload
    /// the library from disk and release the worker's gate.
    ///
    /// The worker only sends a reload when it actually wrote/renamed/deleted files on disk (or a
    /// library appeared/changed in the registry) — a round that merely uploaded our own edits
    /// never gets here, so typing does not disturb the editor. For notes the worker did not
    /// touch, the in-memory buffer is written back to disk before the reload so the latest typing
    /// survives; for notes it did touch, a 3-way rebase keeps newer keystrokes on top.
    fn apply_sync_reload(&mut self, info: crate::sync::ReloadInfo, window: &mut Window, cx: &mut Context<Self>) {
        let dirty_ids: Vec<String> = self
            .notes
            .iter()
            .filter(|n| n.dirty || self.pending_save.as_deref() == Some(n.id.as_str()))
            .map(|n| n.id.clone())
            .collect();
        let mut need_sync = false;
        for id in &dirty_ids {
            let Some(idx) = self.notes.iter().position(|n| &n.id == id) else { continue };
            let note = self.notes[idx].clone();
            let current = crate::store::compose_file(&note.yaml, &note.body).into_bytes();
            let base = info.overrides_used.get(id).cloned().or_else(|| {
                if self.editor_note.as_deref() == Some(id.as_str()) {
                    info.focus_before.clone()
                } else {
                    None
                }
            });
            let written = info.written_paths.contains(id);
            if written && base.is_some() {
                let base = base.unwrap();
                if current != base {
                    let disk_after = std::fs::read(self.store.disk(id)).ok();
                    match disk_after {
                        Some(m) if m != current => {
                            let res = notes_sync::merge_note(Some(&base), &current, &m);
                            let _ = notes_sync::state::atomic_write(&self.store.disk(id), &res.text);
                            need_sync = true;
                        }
                        None => {
                            // Remotely deleted (or renamed): keep the newer local typing as a
                            // local edit at this path so the next round can resurrect it.
                            let _ = notes_sync::state::atomic_write(&self.store.disk(id), &current);
                            need_sync = true;
                        }
                        _ => {}
                    }
                }
            } else {
                // The worker did not write this note's file (or we have no merge base): the
                // buffer in memory is at least as new as anything on disk, so materialize it
                // before reloading the library from disk.
                let disk_now = std::fs::read(self.store.disk(id)).ok();
                if disk_now.as_deref() != Some(current.as_slice()) && self.store.disk(id).exists() {
                    if notes_sync::state::atomic_write(&self.store.disk(id), &current).is_ok() {
                        if base.as_deref() != Some(current.as_slice()) {
                            need_sync = true;
                        }
                    }
                }
            }
        }
        self.pending_save = None;
        self.save_task = None;
        // The worker may have auto-created a library discovered on the remote.
        self.libraries = self.store.load_libraries();
        self.reload_from_disk(window, cx);
        info.acknowledge();
        if need_sync {
            // Push the preserved/rebased delta on top of the merged base.
            self.sync_now();
        }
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
        if let Some(id) = f.smart_id() {
            return self.hidden_builtins.iter().any(|x| x == id);
        }
        // 备忘录 and 快速备忘录 are real folders: deleting them hides their row like a smart folder.
        let dir = match f {
            FolderId::Memo => "iCloud/备忘录",
            FolderId::Quick => crate::store::QUICK_DIR,
            _ => return false,
        };
        self.hidden_builtins.iter().any(|x| x == dir)
    }

    /// Where the sidebar goes when the active folder is deleted: iCloud's 备忘录 (or iCloud全部
    /// when that is gone), else 快速备忘录, else whatever is still shown.
    fn fallback_folder(&self) -> FolderId {
        let icloud_shown = self.libraries.iter().any(|l| l.is_icloud() && !l.hidden);
        if icloud_shown {
            if !self.is_hidden_builtin(FolderId::Memo) { FolderId::Memo } else { FolderId::All }
        } else if !self.is_hidden_builtin(FolderId::Quick) {
            FolderId::Quick
        } else {
            FolderId::Memo
        }
    }

    /// A deleted (hidden) built-in folder comes back when a note is written into it again —
    /// a new 速记 in 快速备忘录, a note created while in a smart folder, a restored trashed note.
    fn unhide_note_dir(&mut self, dir: &str) {
        if dir != "iCloud/备忘录" && dir != crate::store::QUICK_DIR {
            return;
        }
        if self.hidden_builtins.iter().any(|x| x == dir) {
            self.hidden_builtins.retain(|x| x != dir);
            self.store.save_hidden_folders(&self.hidden_builtins);
        }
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
        // Every real folder of every library (iCloud user folders, each other library's folders
        // including its 备忘录) comes first, then iCloud's smart folders.
        let mut out: Vec<FolderEntry> = store
            .folders()
            .into_iter()
            .filter(|d| !matches!(d.as_str(), crate::store::QUICK_DIR | "iCloud/备忘录"))
            .map(|dir| {
                let name = dir.rsplit('/').next().unwrap_or(&dir).to_string();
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
        // Defer writes while the sync worker owns the library files; pending_save stays queued
        // and poll_disk / the next edit retries once the gate opens.
        if self.sync.is_busy() {
            return;
        }
        let Some(id) = self.pending_save.take() else { return };
        let Some(idx) = self.notes.iter().position(|n| n.id == id) else { return };
        let note = self.notes[idx].clone();
        if note.dirty {
            match self.store.save(&note) {
                Ok(new_id) => {
                    if new_id != self.notes[idx].id {
                        self.sync.notify_rename(&self.notes[idx].id, &new_id);
                        self.notes[idx].id = new_id.clone();
                        self.notes[idx].title = data::display_title(&self.notes[idx].dir, &file_stem(&new_id));
                        if self.selected.as_deref() == Some(id.as_str()) {
                            self.selected = Some(new_id.clone());
                        }
                        if self.editor_note.as_deref() == Some(id.as_str()) {
                            self.editor_note = Some(new_id.clone());
                        }
                        if let Some(pi) = self.pinned.iter().position(|p| p == &id) {
                            self.pinned[pi] = new_id.clone();
                            self.store.save_pinned(&self.pinned);
                        }
                        if let Some(m) = self.note_meta.remove(&id) {
                            self.note_meta.insert(new_id.clone(), m);
                            self.store.save_note_meta(&self.note_meta);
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
        self.sync_now();
        cx.notify();
    }

    /// Periodic look at the library: changes made outside the app reload the notes.
    fn poll_disk(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.sync.is_busy() {
            return;
        }
        if self.pending_save.is_some() {
            self.flush_save(cx);
        }
        let fp = self.store.fingerprint();
        if fp == self.fp {
            return;
        }
        self.reload_from_disk(window, cx);
        self.sync_now();
    }

    fn reload_from_disk(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // What the live editor currently shows (its buffer lives in self.notes), and whether it
        // owns keyboard focus right now — rebuilding the editor entity drops focus, so remember
        // it and put it back when a rebuild really is needed.
        let open_before: Option<(String, Vec<u8>)> = self.editor_note.as_ref().and_then(|id| {
            self.notes
                .iter()
                .find(|n| &n.id == id)
                .map(|n| (id.clone(), crate::store::compose_file(&n.yaml, &n.body).into_bytes()))
        });
        let focus_before = self.editor.as_ref().and_then(|ed| {
            let f = ed.read(cx).focus().clone();
            (window.focused(cx).as_ref() == Some(&f)).then_some(f)
        });
        // Remember where the caret is in the old document (plain text + byte offset), so an
        // editor rebuilt from merged disk content keeps typing at the same place instead of
        // jumping to the start of the note.
        let open_id_before = self.editor_note.clone();
        let caret_before: Option<(String, usize)> = self.editor.as_ref().and_then(|ed| {
            let e = ed.read(cx);
            e.caret_plain_offset().map(|off| (e.plain_text(), off))
        });
        self.notes = self.store.scan();
        self.fp = self.store.fingerprint();
        for dir in ["iCloud/备忘录", crate::store::QUICK_DIR] {
            if self.notes.iter().any(|n| n.dir == dir) {
                self.unhide_note_dir(dir);
            }
        }
        // user folders may have been created or removed on disk
        let prev = self.selected_extra.and_then(|i| self.extra_folders.get(i).cloned());
        self.extra_folders = Self::load_extras(&self.store);
        self.selected_extra = prev.and_then(|p| self.extra_folders.iter().position(|e| *e == p));
        let exists = self.selected.as_ref().is_some_and(|id| self.notes.iter().any(|n| &n.id == id));
        if !exists {
            self.selected = self.view_notes().first().map(|n| n.id.clone());
            self.list_scroll.set_offset(point(px(0.), px(0.)));
        }
        // If the open note still exists with exactly the content the editor already shows, keep
        // the live editor entity: rebuilding it would drop focus and abort any IME composition
        // even though nothing the user is looking at changed.
        let keep_editor = self.editor.is_some()
            && self.editor_note.is_some()
            && self.editor_note == self.selected
            && open_before.as_ref().is_some_and(|(id, bytes)| {
                self.editor_note.as_deref() == Some(id.as_str())
                    && self
                        .notes
                        .iter()
                        .any(|n| &n.id == id && crate::store::compose_file(&n.yaml, &n.body).into_bytes() == *bytes)
            });
        if keep_editor {
            cx.notify();
            return;
        }
        // the open file is one of those changed: rebuild the editor from disk
        self.editor_note = None;
        self.open_editor(window, cx);
        if open_id_before.is_some() && open_id_before == self.editor_note {
            if let (Some((old_plain, old_off)), Some(ed)) = (caret_before.as_ref(), self.editor.as_ref()) {
                let new_plain = ed.read(cx).plain_text();
                let new_off = map_plain_offset(old_plain, &new_plain, *old_off);
                ed.update(cx, |ed, _| ed.put_caret_plain_offset(new_off));
            }
        }
        if focus_before.is_some() {
            if let Some(ed) = &self.editor {
                let f = ed.read(cx).focus().clone();
                window.focus(&f, cx);
            }
        }
        cx.notify();
    }

    /* ─────────────────────────── actions ─────────────────────────── */

    pub fn set_folder(&mut self, folder: FolderId, window: &mut Window, cx: &mut Context<Self>) {
        self.trash_open = false;
        // a deleted built-in folder (备忘录 / 快速备忘录) is not selectable: go to the fallback view
        let folder = if self.is_hidden_builtin(folder) { self.fallback_folder() } else { folder };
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
        self.open_new_folder_dialog_in(crate::store::ICLOUD_DIR, window, cx);
    }

    /// 新建文件夹 for a given library: the folder is created inside `lib_key` (`iCloud`, `TT`, …).
    pub fn open_new_folder_dialog_in(&mut self, lib_key: &str, window: &mut Window, cx: &mut Context<Self>) {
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
            lib_key: lib_key.to_string(),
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
        if let Ok(dir) = self.store.create_folder_in(&dlg.lib_key, &name) {
            let label = dir.rsplit('/').next().unwrap_or(&dir).to_string();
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
    /// The notes an operation on `id` applies to: the whole multi-selection when `id` is part
    /// of a multi-selection (>1), else just `id`.
    pub fn batch_ids(&self, id: &str) -> Vec<String> {
        if self.multi_selected.len() > 1 && self.multi_selected.iter().any(|x| x == id) {
            self.multi_selected.clone()
        } else {
            vec![id.to_string()]
        }
    }

    pub fn note_menu_pin(&mut self, id: &str, cx: &mut Context<Self>) {
        let ids = self.batch_ids(id);
        let pin = !self.pinned.iter().any(|p| p == id);
        for nid in ids {
            if pin {
                if !self.pinned.iter().any(|p| p == &nid) {
                    self.pinned.push(nid);
                }
            } else {
                self.pinned.retain(|p| p != &nid);
            }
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

    /// 复制备忘录: a copy of each selected note's file in its folder — same title, so the file
    /// gets the ` (2)` suffix — the last copy opened at once.
    pub fn note_menu_duplicate(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.note_menu = None;
        self.flush_save(cx);
        let ids = self.batch_ids(id);
        let mut last_new: Option<String> = None;
        for sid in ids {
            let Some(src) = self.notes.iter().find(|n| n.id == sid).cloned() else { continue };
            let mut copy = src.clone();
            copy.id = String::new();
            copy.dirty = true;
            copy.mtime = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
            if let Ok(new_id) = self.store.save(&copy) {
                copy.id = new_id.clone();
                copy.title = new_id.rsplit('/').next().unwrap_or(&new_id).trim_end_matches(".md").to_string();
                copy.dirty = false;
                self.notes.push(copy);
                last_new = Some(new_id);
            }
        }
        if let Some(new_id) = last_new {
            self.fp = self.store.fingerprint();
            self.selected = Some(new_id.clone());
            self.multi_selected = vec![new_id];
            self.multi_focus = self.selected.clone();
            self.editor_note = None;
            self.list_scroll.set_offset(point(px(0.), px(0.)));
            self.open_editor(window, cx);
            cx.notify();
        }
    }

    /// 删除 (from the note menu): the file goes to `.apple-notes/trash/`; selection moves on.
    pub fn note_menu_delete(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        // With a multi-selection, 删除 on a selected note deletes every selected note.
        if self.multi_selected.len() > 1 && self.multi_selected.iter().any(|x| x == id) {
            self.delete_selected_notes(window, cx);
            return;
        }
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

    /// 标签 ›: toggle a tag on the selected notes (front matter `tags`; inline ones stay).
    /// Adding adds it to every selected note; removing removes it from every one that has it.
    pub fn note_menu_toggle_tag(&mut self, id: &str, tag: &str, window: &mut Window, cx: &mut Context<Self>) {
        let ids = self.batch_ids(id);
        let Some(first_idx) = self.notes.iter().position(|n| n.id == id) else { return };
        let removing = data::parse_tags_prop(&self.notes[first_idx].yaml).iter().any(|t| t.eq_ignore_ascii_case(tag));
        let mut touched_open = false;
        for sid in ids {
            let Some(idx) = self.notes.iter().position(|n| n.id == sid) else { continue };
            let mut front = data::parse_tags_prop(&self.notes[idx].yaml);
            if removing {
                front.retain(|t| !t.eq_ignore_ascii_case(tag));
            } else if !front.iter().any(|t| t.eq_ignore_ascii_case(tag)) {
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
            if self.selected.as_deref() == Some(sid.as_str()) {
                touched_open = true;
            }
        }
        if touched_open {
            self.editor_note = None;
            self.open_editor(window, cx);
        }
        self.note_menu = None;
        cx.notify();
    }

    /// 移动到 ›: move every selected note's file into a folder directory; the open note follows.
    pub fn note_menu_move(&mut self, id: &str, dir: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.note_menu = None;
        let ids = self.batch_ids(id);
        self.flush_save(cx);
        let mut touched_open = false;
        for sid in ids {
            let Some(idx) = self.notes.iter().position(|n| n.id == sid) else { continue };
            let note = self.notes[idx].clone();
            if let Ok(new_id) = self.store.move_note(&note, dir) {
                if new_id != self.notes[idx].id {
                    self.sync.notify_rename(&sid, &new_id);
                    self.notes[idx].id = new_id.clone();
                    self.notes[idx].dir = dir.to_string();
                    if let Some(pi) = self.pinned.iter().position(|p| p == &sid) {
                        self.pinned[pi] = new_id.clone();
                        self.store.save_pinned(&self.pinned);
                    }
                    if self.selected.as_deref() == Some(sid.as_str()) {
                        self.selected = Some(new_id.clone());
                        touched_open = true;
                    }
                    if let Some(pos) = self.multi_selected.iter().position(|x| x == &sid) {
                        self.multi_selected[pos] = new_id;
                    }
                }
            }
        }
        if touched_open {
            self.editor_note = None;
            self.open_editor(window, cx);
        }
        self.fp = self.store.fingerprint();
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
        // The folder is created inside the library the right-clicked folder belongs to.
        let key = match self.ctx_menu.as_ref().map(|m| m.target) {
            Some(SidebarTarget::Extra(i)) => self
                .extra_folders
                .get(i)
                .and_then(|e| e.dir.as_deref())
                .and_then(|d| d.split_once('/'))
                .map(|(k, _)| k.to_string())
                .unwrap_or_else(|| crate::store::ICLOUD_DIR.to_string()),
            _ => crate::store::ICLOUD_DIR.to_string(),
        };
        self.ctx_menu = None;
        self.open_new_folder_dialog_in(&key, window, cx);
    }

    /// 新建文件夹 from a library heading's menu (the new folder goes inside that library).
    pub fn new_folder_in_lib(&mut self, idx: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(lib) = self.libraries.get(idx) else { return };
        let key = lib.dir.clone();
        self.lib_menu = None;
        self.open_new_folder_dialog_in(&key, window, cx);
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
                // A real folder (a directory in any library) takes its notes with it: the whole
                // directory is moved to `trash/` (delete_folder_notes → trash_folder) and its
                // origin recorded, so 恢复 in 回收站 puts it back into the same library. A smart
                // folder is only a saved query — deleting it never touches any document.
                let entry = self.extra_folders[i].clone();
                let prev_sel = self.selected_extra.and_then(|s| self.extra_folders.get(s).cloned());
                if !entry.is_smart() {
                    let dir = entry.dir_path().to_string();
                    self.delete_folder_notes(&dir, cx);
                    self.fp = self.store.fingerprint();
                }
                self.extra_folders = Self::load_extras(&self.store);
                self.save_smart_folders();
                self.selected_extra = prev_sel.as_ref().and_then(|p| self.extra_folders.iter().position(|e| e == p));
                if prev_sel.as_ref() == Some(&entry) {
                    self.selected_extra = None;
                    let next = self.fallback_folder();
                    self.set_folder(next, window, cx);
                } else if self.selected.as_ref().is_some_and(|id| !self.notes.iter().any(|n| &n.id == id)) {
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
                } else if f == FolderId::Memo || f == FolderId::Quick {
                    // Real built-in folders under iCloud: move the folder (and its notes) into the
                    // trash as one folder entry (trash_folder moves the directory itself), and
                    // hide the row so the folder really leaves the sidebar.
                    let dir = if f == FolderId::Memo { "iCloud/备忘录" } else { "快速备忘录" };
                    self.delete_folder_notes(dir, cx);
                    if !self.hidden_builtins.iter().any(|x| x == dir) {
                        self.hidden_builtins.push(dir.to_string());
                        self.store.save_hidden_folders(&self.hidden_builtins);
                    }
                    self.fp = self.store.fingerprint();
                    let active = self.folder == f && self.selected_extra.is_none() && self.tag.is_empty() && self.query.is_empty() && self.lib_folder.is_none();
                    if active {
                        let next = self.fallback_folder();
                        self.set_folder(next, window, cx);
                    } else if self.selected.as_ref().is_some_and(|id| !self.notes.iter().any(|n| &n.id == id)) {
                        self.selected = self.view_notes().first().map(|n| n.id.clone());
                        self.editor_note = None;
                        self.open_editor(window, cx);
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
            lib_key: crate::store::ICLOUD_DIR.to_string(),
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
        self.select_note_mod(id, false, false, window, cx);
    }

    /// Whether a note card shows as selected (multi-selection includes the anchor `selected`).
    pub fn note_is_selected(&self, id: &str) -> bool {
        self.multi_selected.iter().any(|x| x == id) || self.selected.as_deref() == Some(id)
    }

    /// Click on a note card: plain = single select + open; ⌘/Ctrl = toggle in the selection;
    /// Shift = select the range from the anchor (`selected`) to this card.
    pub fn select_note_mod(&mut self, id: &str, shift: bool, toggle: bool, window: &mut Window, cx: &mut Context<Self>) {
        let ids: Vec<String> = self.view_notes().into_iter().map(|n| n.id.clone()).collect();
        if shift {
            if let (Some(anchor), Some(ai), Some(ci)) = (self.selected.clone(), ids.iter().position(|x| x == self.selected.as_ref().unwrap_or(&String::new())), ids.iter().position(|x| x == id)) {
                let (lo, hi) = if ai <= ci { (ai, ci) } else { (ci, ai) };
                self.multi_selected = ids[lo..=hi].to_vec();
                if !self.multi_selected.contains(&anchor) {
                    self.multi_selected.push(anchor);
                }
                self.multi_focus = Some(id.to_string());
                self.menu = None;
                window.focus(&self.focus, cx);
                cx.notify();
                return;
            }
        }
        if toggle {
            if let Some(pos) = self.multi_selected.iter().position(|x| x == id) {
                self.multi_selected.remove(pos);
                if self.selected.as_deref() == Some(id) {
                    self.selected = self.multi_selected.last().cloned();
                }
            } else {
                if self.multi_selected.is_empty() {
                    if let Some(s) = &self.selected {
                        self.multi_selected.push(s.clone());
                    }
                }
                self.multi_selected.push(id.to_string());
            }
            self.multi_focus = Some(id.to_string());
            self.menu = None;
            window.focus(&self.focus, cx);
            cx.notify();
            return;
        }
        let same = self.selected.as_deref() == Some(id);
        self.selected = Some(id.to_string());
        self.multi_selected = vec![id.to_string()];
        self.multi_focus = Some(id.to_string());
        self.menu = None;
        if !same {
            self.list_scroll.set_offset(point(px(0.), px(0.)));
            self.open_editor(window, cx);
        }
        // The list takes keyboard focus so ↑/↓ navigate it; clicking the editor returns focus there.
        window.focus(&self.focus, cx);
        cx.notify();
    }

    /// ↑/↓ in the note list (root focused): move the selection; Shift extends the range from the
    /// anchor (`selected`) using the moving end (`multi_focus`), so repeated Shift+↑/↓ grows/shrinks.
    pub fn move_note_selection(&mut self, delta: i32, extend: bool, window: &mut Window, cx: &mut Context<Self>) {
        let ids: Vec<String> = self.view_notes().into_iter().map(|n| n.id.clone()).collect();
        if ids.is_empty() {
            return;
        }
        if extend {
            let anchor_id = self.selected.clone().unwrap_or_else(|| ids[0].clone());
            let ai = ids.iter().position(|x| x == &anchor_id).unwrap_or(0);
            let focus = self.multi_focus.clone().unwrap_or_else(|| anchor_id.clone());
            let mut fi = ids.iter().position(|x| x == &focus).unwrap_or(ai);
            fi = (fi as i32 + delta).clamp(0, ids.len() as i32 - 1) as usize;
            let (lo, hi) = if ai <= fi { (ai, fi) } else { (fi, ai) };
            self.multi_selected = ids[lo..=hi].to_vec();
            self.multi_focus = Some(ids[fi].clone());
            cx.notify();
            return;
        }
        let cur = self.selected.as_deref().and_then(|s| ids.iter().position(|x| x == s)).unwrap_or(0);
        let next = (cur as i32 + delta).clamp(0, ids.len() as i32 - 1) as usize;
        let id = ids[next].clone();
        if self.selected.as_deref() == Some(id.as_str()) {
            return;
        }
        self.selected = Some(id.clone());
        self.multi_selected = vec![id.clone()];
        self.multi_focus = Some(id);
        self.menu = None;
        self.open_editor(window, cx);
        cx.notify();
    }

    /// Batch operation: 删除所选备忘录 — move every selected note (the multi-selection, or the
    /// anchor alone) to the trash, drop pins, clear the selection and open the next note.
    pub fn delete_selected_notes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.flush_save(cx);
        let mut ids = self.multi_selected.clone();
        if ids.is_empty() {
            if let Some(s) = &self.selected {
                ids.push(s.clone());
            }
        }
        if ids.is_empty() {
            return;
        }
        if self.pending_save.as_ref().is_some_and(|p| ids.contains(p)) {
            self.pending_save = None;
            self.save_task = None;
        }
        for n in self.notes.iter().filter(|n| ids.contains(&n.id)) {
            let _ = self.store.trash(n);
        }
        self.notes.retain(|n| !ids.contains(&n.id));
        if self.pinned.iter().any(|p| ids.contains(p)) {
            self.pinned.retain(|p| !ids.contains(p));
            self.store.save_pinned(&self.pinned);
        }
        self.multi_selected.clear();
        self.multi_focus = None;
        self.menu = None;
        self.note_menu = None;
        self.fp = self.store.fingerprint();
        let next = self.view_notes().first().map(|n| n.id.clone());
        self.selected = next;
        self.editor_note = None;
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
            PopoverKind::Ai => 258.0,
        };
        let x = (click_x - w / 2.0 + 12.0).clamp(8.0, (win_w - w - 8.0).max(8.0));
        self.popover = Some(PopoverState { kind, x, y: 58.0, click_x });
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

    /// 工具栏按钮：清单、表格（插入 Markdown 表格）。
    pub fn toolbar_cmd(&mut self, cmd: ToolbarCmd, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.editor.clone() else { return };
        let focus = editor.read(cx).focus().clone();
        window.focus(&focus, cx);
        self.popover = None;
        self.menu = None;
        editor.update(cx, |ed, cx| {
            use leaf_editor::{BlockKind, SlashKind};
            match cmd {
                ToolbarCmd::Checklist => ed.turn(BlockKind::Todo { done: false }, true, window, cx),
                // 表格：leaf-editor 的 Markdown 表格（GFM 管道表格，插入一个 3×3 的简单表格）
                ToolbarCmd::Table => ed.run_slash(SlashKind::Table, window, cx),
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

    /// Change leaf-editor's preferences (app-level `.conf/settings.json`): applied at once, saved to
    /// disk, and the open editor redrawn.
    pub fn set_pref(&mut self, f: impl FnOnce(&mut leaf_editor::prefs::Preferences), cx: &mut Context<Self>) {
        f(&mut self.prefs);
        self.prefs.doc_props = false;
        self.prefs.doc_info = false;
        let path = self.store.app_file(crate::store::SETTINGS_FILE);
        if let Ok(t) = serde_json::to_string_pretty(&self.prefs) {
            let _ = std::fs::write(&path, t);
        }
        leaf_editor::prefs::apply(self.prefs.clone());
        leaf_editor::emoji_style::apply(cx);
        cx.refresh_windows();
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

    /// Quiet.md's 添加文件夹: pick any folder on disk as a 文档库 (it keeps its own 备忘录/,
    /// .conf/, assets/; `libraries.json` records its absolute path).
    pub fn add_library_from_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(gpui_kit::PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("选择文档库文件夹".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                let _ = this.update_in(cx, |this, window, cx| {
                    if let Some(path) = paths.into_iter().next() {
                        this.add_library_at(path, window, cx);
                    }
                });
            }
        })
        .detach();
    }

    /// Add the folder at `path` as a library (external location). Existing .md files in its
    /// `备忘录/` (or the folder itself, if it has no 备忘录 yet) are picked up.
    pub fn add_library_at(&mut self, path: std::path::PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if !path.is_dir() {
            return;
        }
        if self.libraries.iter().any(|l| l.disk_root(&self.store.root) == path) {
            return;
        }
        let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "文档库".into());
        let base = data::file_name(&name);
        let mut dir = base.clone();
        let mut n = 2;
        while self.libraries.iter().any(|l| l.dir == dir) || self.store.root.join(&dir).exists() {
            dir = data::numbered(&base, n);
            n += 1;
        }
        // Existing plain folder of notes: adopt it as the library's 备忘录 when it has no 备忘录/.
        if !path.join("备忘录").exists() && !path.join(".conf").exists() {
            let _ = std::fs::create_dir_all(path.join("备忘录"));
        }
        let id = format!("lib-{}", chrono::Local::now().timestamp_millis());
        self.libraries.push(Library { id, name, dir: dir.clone(), path: Some(path.to_string_lossy().to_string()), builtin: false, hidden: false, space_id: String::new() });
        // Save first: ensure_library_dirs resolves the library's real location through libraries.json.
        self.store.save_libraries(&self.libraries);
        self.sync_now();
        self.store.ensure_library_dirs(&dir);
        self.notes = self.store.scan();
        self.fp = self.store.fingerprint();
        self.extra_folders = Self::load_extras(&self.store);
        let memo = format!("{dir}/备忘录");
        if let Some(i) = self.extra_folders.iter().position(|e| e.dir.as_deref() == Some(memo.as_str())) {
            self.set_extra_folder(i, window, cx);
        } else {
            cx.notify();
        }
    }

    /// 好 / Enter in 「新建文档库」: a brand-new EMPTY library — `<root>/<name>/` holding only
    /// `.conf/` and `assets/`, no default 备忘录 folder. Folders are added inside it with
    /// 新建文件夹 (right-click the library heading or one of its folders).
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
        if std::fs::create_dir_all(self.store.root.join(&dir)).is_err() {
            return;
        }
        let id = format!("lib-{}", chrono::Local::now().timestamp_millis());
        self.libraries.push(Library { id, name, dir: dir.clone(), path: None, builtin: false, hidden: false, space_id: String::new() });
        self.store.save_libraries(&self.libraries);
        self.sync_now();
        self.store.ensure_lib_conf_assets(&dir);
        self.new_lib = None;
        self.fp = self.store.fingerprint();
        self.notes = self.store.scan();
        self.extra_folders = Self::load_extras(&self.store);
        let _ = window;
        cx.notify();
    }

    /// 移出侧边栏: the library is kept on disk and in `libraries.json` as hidden.
    pub fn hide_library(&mut self, idx: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(lib) = self.libraries.get_mut(idx) else { return };
        lib.hidden = true;
        let prefix = format!("{}/", lib.dir);
        let memo = lib.memo_dir();
        self.store.save_libraries(&self.libraries);
        self.sync_now();
        self.lib_menu = None;
        let extra_here = self.selected_extra.and_then(|i| self.extra_folders.get(i)).and_then(|e| e.dir.as_deref()).is_some_and(|d| d.starts_with(&prefix));
        if extra_here || self.lib_folder.as_deref().is_some_and(|d| d == memo || d.starts_with(&prefix)) {
            self.lib_folder = None;
            self.selected_extra = None;
            self.set_folder(self.fallback_folder(), window, cx);
        }
        cx.notify();
    }

    /// Un-hides a library that was 移出侧边栏.
    pub fn restore_library(&mut self, idx: usize, cx: &mut Context<Self>) {
        if let Some(lib) = self.libraries.get_mut(idx) {
            lib.hidden = false;
            let dir = lib.dir.clone();
            let icloud = lib.is_icloud();
            self.store.save_libraries(&self.libraries);
        self.sync_now();
            // A deleted iCloud library had its folder removed: bring the empty library back.
            if icloud {
                if self.store.disk(&format!("{dir}/备忘录")).exists() {
                    self.store.ensure_library_dirs(&dir);
                } else {
                    self.store.ensure_lib_conf_assets(&dir);
                }
                self.extra_folders = Self::load_extras(&self.store);
                if !self.is_hidden_builtin(FolderId::Memo) {
                    self.folder = FolderId::Memo;
                } else {
                    self.folder = FolderId::All;
                }
            }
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
        if lib.is_icloud() {
            // iCloud is the root library: its notes are in the trash already, clear its folder and
            // keep the entry hidden (so it doesn't come back or re-seed); 恢复已移出的文档库 brings
            // back an empty iCloud folder.
            let _ = self.store.remove_library_dir_lib(&lib.dir);
            if let Some(l) = self.libraries.get_mut(idx) {
                l.hidden = true;
            }
            self.store.save_libraries(&self.libraries);
        self.sync_now();
            self.lib_menu = None;
            self.fp = self.store.fingerprint();
            self.selected_extra = None;
            self.lib_folder = None;
            self.extra_folders = Self::load_extras(&self.store);
            let next = self.fallback_folder();
            self.set_folder(next, window, cx);
            cx.notify();
            return;
        }
        let _ = self.store.remove_library_dir(&lib.dir);
        self.libraries.remove(idx);
        self.store.save_libraries(&self.libraries);
        self.sync_now();
        self.lib_menu = None;
        self.fp = self.store.fingerprint();
        let extra_here = self.selected_extra.and_then(|i| self.extra_folders.get(i)).and_then(|e| e.dir.as_deref()).is_some_and(|d| d.starts_with(&prefix));
        self.extra_folders = Self::load_extras(&self.store);
        if extra_here || self.lib_folder.as_deref().is_some_and(|d| d.starts_with(&prefix)) {
            self.lib_folder = None;
            self.selected_extra = None;
            self.set_folder(self.fallback_folder(), window, cx);
        } else if self.selected_extra.is_some_and(|i| i >= self.extra_folders.len()) {
            self.selected_extra = None;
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
        if let Ok(restored) = self.store.restore_trash(file) {
            let id = match restored {
                crate::store::Restored::Note(id) => {
                    if id.starts_with("iCloud/备忘录/") {
                        self.unhide_note_dir("iCloud/备忘录");
                    }
                    Some(id)
                }
                crate::store::Restored::Folder(dir) => {
                    // a deleted built-in folder that came back shows its row again
                    if dir == "iCloud/备忘录" || dir == crate::store::QUICK_DIR {
                        self.unhide_note_dir(&dir);
                    }
                    None
                }
            };
            self.notes = self.store.scan();
            self.extra_folders = Self::load_extras(&self.store);
            self.fp = self.store.fingerprint();
            self.trash_items = self.store.trash_entries();
            self.trash_open = false;
            let fallback = self.fallback_folder();
            self.folder = fallback;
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
        self.unhide_note_dir(&note.dir);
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
        // Table widths live outside the Markdown (Quiet.md's Meta → our .conf/note-meta.json):
        // without them a freshly inserted (unsized) table would come back at its text widths.
        let stored_tables = self.note_meta.get(&note.id).map(|m| m.tables.clone()).unwrap_or_default();
        // leaf-editor keeps its own data (settings, attachments) per library: point it at the
        // active note's library `.conf/editor` before opening the note.
        let lib_dir = self.store.library_dir_of(&note.dir);
        leaf_editor::set_root(leaf_editor::library_root(&self.store.editor_root_in(&lib_dir)));
        let editor = cx.new(|cx| {
            let mut ed = leaf_editor::EditorState::from_markdown(&md, &title, modified, leaf_editor::PageWidth::Full, window, cx);
            if !stored_tables.is_empty() {
                leaf_editor::markdown::apply_table_widths(&mut ed.core.doc.blocks, &stored_tables);
            }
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
                if let leaf_editor::EditorEvent::RunCode { block_id, lang, code } = ev {
                    this.run_code_block_with(*block_id, lang.clone(), code.clone(), cx);
                    return;
                }
                if matches!(ev, leaf_editor::EditorEvent::Changed) {
                    let (md, props, title, tables) = {
                        let ed = editor.read(cx);
                        let doc = ed.document();
                        (ed.markdown(), doc.props.clone().unwrap_or_default(), doc.title.text.trim().to_string(), leaf_editor::markdown::table_widths(&doc.blocks))
                    };
                    if let Some(id) = this.editor_note.clone().or_else(|| this.selected.clone()) {
                        // Table widths (like Quiet.md's Meta): keep them in .conf/note-meta.json so
                        // reopening a note restores unsized (full-width) and resized tables alike.
                        let meta_changed = match (tables.is_empty(), this.note_meta.get(&id)) {
                            (true, None) => false,
                            (true, Some(m)) if m.tables.is_empty() => false,
                            (false, Some(m)) if m.tables == tables => false,
                            _ => {
                                if tables.is_empty() {
                                    this.note_meta.remove(&id);
                                } else {
                                    this.note_meta.insert(id.clone(), crate::store::NoteMeta { tables: tables.clone() });
                                }
                                true
                            }
                        };
                        if meta_changed {
                            this.store.save_note_meta(&this.note_meta);
                        }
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

    /* ─────────────────────────── 字体选择面板 ─────────────────────────── */

    pub fn open_font_picker(&mut self, target: FontTarget, window: &mut Window, cx: &mut Context<Self>) {
        self.font_picker = Some(target);
        self.font_search.update(cx, |s, cx| s.set_value("", window, cx));
        self.font_search.update(cx, |s, cx| s.focus(window, cx));
        cx.notify();
    }

    pub fn close_font_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.font_picker = None;
        window.focus(&self.focus, cx);
        cx.notify();
    }

    /// Pick a family (None = 默认) for the open font dropdown target, like Quiet.md's 字体.
    pub fn pick_font(&mut self, family: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(target) = self.font_picker.take() else { return };
        let family = family.unwrap_or_default();
        self.set_pref(|p| {
            let recent = match target {
                FontTarget::Doc => &mut p.recent_doc_fonts,
                FontTarget::Code => &mut p.recent_code_fonts,
                FontTarget::Fallback => &mut p.recent_fallback_fonts,
                FontTarget::Ui => &mut p.recent_ui_fonts,
            };
            if !family.is_empty() {
                recent.retain(|f| f != &family);
                recent.insert(0, family.clone());
                recent.truncate(8);
            }
            match target {
                FontTarget::Doc => p.doc_family = family,
                FontTarget::Ui => p.ui_family = family,
                FontTarget::Code => p.code_family = family,
                FontTarget::Fallback => p.fallback_family = family,
            }
        }, cx);
        let _ = window;
        cx.notify();
    }

    /* ─────────────────────────── 速记 (quick capture) ─────────────────────────── */

    /// ⌥Space: 速记 — a small leaf-editor popup. 保存 (⌘↩) writes the document into 快速备忘录;
    /// 取消 / Esc closes without saving.
    pub fn open_quick_capture(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(qc) = &self.quick_capture {
            let f = qc.editor.read(cx).focus().clone();
            window.focus(&f, cx);
            cx.notify();
            return;
        }
        self.flush_save(cx);
        self.menu = None;
        self.ctx_menu = None;
        self.note_menu = None;
        self.lib_menu = None;
        self.popover = None;
        let now = chrono::Local::now();
        let modified = now.timestamp().max(0) as u64;
        let editor = cx.new(|cx| {
            let mut ed = leaf_editor::EditorState::from_markdown("", "未命名文档", modified, leaf_editor::PageWidth::Full, window, cx);
            ed.markdown = true;
            ed.core.markdown = true;
            ed
        });
        let sub = cx.subscribe_in(&editor, window, |_this: &mut NotesApp, _ed, _ev: &leaf_editor::EditorEvent, _w, cx| {
            cx.notify();
        });
        let f = editor.read(cx).focus().clone();
        window.focus(&f, cx);
        self.quick_capture = Some(QuickCaptureDlg { editor, _sub: sub });
        cx.notify();
    }

    pub fn close_quick_capture(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.quick_capture = None;
        window.focus(&self.focus, cx);
        cx.notify();
    }

    /// 保存 in 速记: write the leaf-editor document as a new note in 快速备忘录. The title is the
    /// capture time: `2026/12/31 14:39`, plus ` - <未命名文档改成的标题>` when the user renamed it.
    pub fn save_quick_capture(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(qc) = &self.quick_capture else { return };
        let (md, raw_title) = {
            let ed = qc.editor.read(cx);
            (ed.markdown(), ed.document().title.text.trim().to_string())
        };
        let body = md.trim_end().to_string();
        let custom_title = !raw_title.is_empty() && raw_title != "未命名文档";
        if body.trim().is_empty() && !custom_title {
            self.close_quick_capture(window, cx);
            return;
        }
        self.flush_save(cx);
        let now = chrono::Local::now();
        let date = format!("{}/{}/{}", now.format("%Y"), now.format("%-m"), now.format("%-d"));
        let time = now.format("%H:%M").to_string();
        let stamp = format!("{date} {time}");
        let title = if custom_title {
            format!("{stamp} - {}", raw_title.chars().take(40).collect::<String>())
        } else {
            stamp
        };
        let dir = "快速备忘录";
        let stem = self.store.unique_stem(dir, &title);
        let yaml = data::compose_yaml(&date, &time, &[]);
        let mut note = Note {
            id: String::new(),
            dir: dir.to_string(),
            title: stem.clone(),
            tags: Vec::new(),
            date,
            time,
            body,
            yaml,
            dirty: true,
            mtime: now.timestamp().max(0) as u64,
        };
        let Ok(id) = self.store.save(&note) else {
            self.close_quick_capture(window, cx);
            return;
        };
        note.id = id.clone();
        note.dirty = false;
        self.notes.push(note);
        self.fp = self.store.fingerprint();
        self.quick_capture = None;
        self.folder = FolderId::Quick;
        self.selected_extra = None;
        self.lib_folder = None;
        self.tag = TagFilter::default();
        self.query.clear();
        self.search.update(cx, |s, cx| s.set_value("", window, cx));
        self.selected = Some(id);
        self.multi_selected = self.selected.iter().cloned().collect();
        self.editor_note = None;
        self.list_scroll.set_offset(point(px(0.), px(0.)));
        self.open_editor(window, cx);
        cx.notify();
    }

    /// Esc: close the topmost overlay — dialogs, menus/popovers, AI panel, run panel.
    /// Returns true when something was closed.
    pub fn escape_top(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.font_picker.is_some() {
            self.close_font_picker(window, cx);
            return true;
        }
        if self.quick_capture.is_some() {
            self.close_quick_capture(window, cx);
            return true;
        }
        if self.new_lib.is_some() {
            self.close_new_lib_dialog(window, cx);
            return true;
        }
        if self.delete_lib_confirm.is_some() {
            self.cancel_delete_library(cx);
            return true;
        }
        if self.new_folder.is_some() {
            self.close_new_folder_dialog(cx);
            return true;
        }
        if self.search_dlg.is_some() {
            self.close_search_dialog(window, cx);
            return true;
        }
        if self.lib_menu.is_some() {
            self.lib_menu_close(cx);
            return true;
        }
        if self.ctx_menu.is_some() {
            self.ctx_menu = None;
            cx.notify();
            return true;
        }
        if self.note_menu.is_some() {
            self.note_menu_close(cx);
            return true;
        }
        if self.popover.is_some() {
            self.popover = None;
            cx.notify();
            return true;
        }
        if self.menu.is_some() {
            self.menu = None;
            cx.notify();
            return true;
        }
        if self.ai_open {
            self.close_ai(cx);
            return true;
        }
        if self.run_panel.is_some() {
            self.close_run(cx);
            return true;
        }
        if self.search_open {
            self.search_open = false;
            cx.notify();
            return true;
        }
        false
    }

    /* ─────────────────────────── 代码运行 (remote runner) ─────────────────────────── */

    /// 更多 › 运行代码块: run the code block containing the caret (or a selected code block)
    /// on the configured runner service; output streams into the panel below the editor.
    pub fn run_code_block(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        self.flush_save(cx);
        let cfg = self.runner_cfg.clone().effective();
        if !cfg.enabled {
            self.run_panel = Some(RunPanel::error(0, String::new(), "代码运行未启用（设置 › 代码运行）"));
            cx.notify();
            return;
        }
        let Some(ed) = self.editor.clone() else { return };
        let found = {
            let s = ed.read(cx);
            let core = &s.core;
            let mut id = core.sel.head.block;
            if core.block_sel.is_some() {
                if let Some(cid) = core.selected_blocks().into_iter().find(|id| matches!(core.kind_of(*id), Some(leaf_editor::BlockKind::Code { .. }))) {
                    id = cid;
                }
            }
            match core.kind_of(id) {
                Some(leaf_editor::BlockKind::Code { lang, .. }) => {
                    let code = core.text_of(id).map(|t| t.plain_text()).unwrap_or_default();
                    Some((id.0, lang.clone(), code))
                }
                _ => None,
            }
        };
        let Some((block_id, lang, code)) = found else {
            self.run_panel = Some(RunPanel::error(0, String::new(), "把光标放到代码块里再运行（支持 python / bash / node / rust）"));
            cx.notify();
            return;
        };
        if lang.trim().is_empty() {
            self.run_panel = Some(RunPanel::error(block_id, lang, "代码块没有标注语言（如 ```python）"));
            cx.notify();
            return;
        }
        self.start_run(block_id, lang, code, cfg, cx);
        let _ = window;
    }

    /// Run the code block's ▶ 运行 header button emitted `EditorEvent::RunCode`.
    pub fn run_code_block_with(&mut self, block_id: u64, lang: String, code: String, cx: &mut Context<Self>) {
        let cfg = self.runner_cfg.clone().effective();
        if !cfg.enabled {
            self.run_panel = Some(RunPanel::error(block_id, lang, "代码运行未启用（设置 › 代码运行）"));
            cx.notify();
            return;
        }
        if lang.trim().is_empty() {
            self.run_panel = Some(RunPanel::error(block_id, lang, "代码块没有标注语言（如 ```python）"));
            cx.notify();
            return;
        }
        self.start_run(block_id, lang, code, cfg, cx);
    }

    fn start_run(&mut self, block_id: u64, lang: String, code: String, cfg: RunnerConfig, cx: &mut Context<Self>) {
        self.run_cancel.store(true, Ordering::Relaxed);
        let cancel = Arc::new(AtomicBool::new(false));
        self.run_cancel = cancel.clone();
        let (tx, rx) = std::sync::mpsc::channel::<RunEvent>();
        let rx = Arc::new(std::sync::Mutex::new(rx));
        self.run_rx = Some(rx.clone());
        self.run_scroll.set_offset(point(px(0.), px(0.)));
        self.run_panel = Some(RunPanel { block_id, lang: lang.clone(), status: RunStatus::Running, stdout: String::new(), stderr: String::new(), message: "运行中…".into(), service_error: false });
        std::thread::spawn(move || {
            crate::runner::run_blocking(&cfg, &lang, &code, &cancel, &tx);
        });
        self.run_task = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(25)).await;
                let (batch, disconnected): (Vec<RunEvent>, bool) = {
                    let g = match rx.lock() {
                        Ok(g) => g,
                        Err(_) => return,
                    };
                    let mut v = Vec::new();
                    let mut dis = false;
                    loop {
                        match g.try_recv() {
                            Ok(ev) => {
                                let terminal = matches!(ev, RunEvent::Exit { .. } | RunEvent::Error(_));
                                v.push(ev);
                                if terminal { break; }
                            }
                            Err(std::sync::mpsc::TryRecvError::Empty) => break,
                            Err(std::sync::mpsc::TryRecvError::Disconnected) => { dis = true; break; }
                        }
                    }
                    (v, dis)
                };
                if batch.is_empty() {
                    if disconnected {
                        let _ = this.update(cx, |app, cx| app.run_event(RunEvent::Error("Runner 连接中断".into()), cx));
                        break;
                    }
                    continue;
                }
                let mut terminal = false;
                for ev in batch {
                    let term = matches!(ev, RunEvent::Exit { .. } | RunEvent::Error(_));
                    let _ = this.update(cx, |app, cx| app.run_event(ev, cx));
                    if term { terminal = true; }
                }
                if terminal { break; }
            }
        }));
        cx.notify();
    }

    fn run_event(&mut self, ev: RunEvent, cx: &mut Context<Self>) {
        let Some(p) = self.run_panel.as_mut() else { return };
        match ev {
            RunEvent::Stdout(t) => crate::runner::push_capped(&mut p.stdout, &t),
            RunEvent::Stderr(t) => crate::runner::push_capped(&mut p.stderr, &t),
            RunEvent::Exit { code, duration_ms, timed_out } => {
                if p.status == RunStatus::Running {
                    p.status = if timed_out { RunStatus::TimedOut } else if code == Some(0) { RunStatus::Done } else { RunStatus::Failed };
                    p.message = if timed_out {
                        format!("超时（{} ms）", duration_ms)
                    } else {
                        format!("退出码 {} · {} ms", code.map(|c| c.to_string()).unwrap_or_else(|| "?".into()), duration_ms)
                    };
                }
            }
            RunEvent::Error(e) => {
                p.service_error = !e.contains("取消");
                if p.status == RunStatus::Running {
                    p.status = if e.contains("取消") { RunStatus::Cancelled } else { RunStatus::Failed };
                }
                p.message = e;
            }
        }
        cx.notify();
    }

    pub fn stop_run(&mut self, cx: &mut Context<Self>) {
        self.run_cancel.store(true, Ordering::Relaxed);
        if let Some(p) = self.run_panel.as_mut() {
            if p.status == RunStatus::Running {
                p.status = RunStatus::Cancelled;
                p.message = "已停止".into();
            }
        }
        cx.notify();
    }

    pub fn close_run(&mut self, cx: &mut Context<Self>) {
        self.run_cancel.store(true, Ordering::Relaxed);
        self.run_panel = None;
        cx.notify();
    }

    /// 插入结果: append the run's output after the block it ran from as a ```text block.
    pub fn insert_run_result(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = self.run_panel.clone() else { return };
        if p.block_id == 0 || !p.has_output() {
            return;
        }
        let out = p.output_text().replace("```", "``\\`");
        let md = format!("```text\n{out}\n```");
        let snap = leaf_editor::SelectionSnapshot {
            blocks: Vec::new(),
            mode: leaf_editor::SelectionMode::CaretBlock,
            range_text: None,
            note_title: String::new(),
            block_ids: vec![p.block_id],
            text_range: None,
        };
        if let Some(ed) = self.editor.clone() {
            let _ = ed.update(cx, |e, cx| e.insert_markdown_after_target(&snap, &md, window, cx));
        }
        cx.notify();
    }

    /* ─────────────────────────── 分享 (share) ─────────────────────────── */

    /// Share a note's Markdown file through the system share sheet, anchored at `anchor`
    /// (window coordinates; the toolbar share button's click). The library lives in iCloud 云盘,
    /// so macOS offers 共享链接 / 拷贝链接 for the file.
    pub fn share_note_id(&mut self, id: &str, anchor: Option<(f32, f32)>, window: &mut Window, cx: &mut Context<Self>) {
        self.flush_save(cx);
        let Some(note) = self.notes.iter().find(|n| n.id == id).cloned() else { return };
        let path = self.store.root.join(&note.id);
        if let Err(e) = crate::share::share(window, &[path.as_path()], anchor) {
            eprintln!("分享失败：{e}");
            self.library_msg = Some(format!("分享失败：{e}"));
        }
        cx.notify();
    }

    /// Share several notes' files through the system share sheet (multi-selection 共享备忘录).
    pub fn share_notes(&mut self, ids: &[String], anchor: Option<(f32, f32)>, window: &mut Window, cx: &mut Context<Self>) {
        self.flush_save(cx);
        let paths: Vec<std::path::PathBuf> = self
            .notes
            .iter()
            .filter(|n| ids.contains(&n.id))
            .map(|n| self.store.root.join(&n.id))
            .filter(|p| p.is_file())
            .collect();
        let refs: Vec<&std::path::Path> = paths.iter().map(|p| p.as_path()).collect();
        if refs.is_empty() {
            return;
        }
        if let Err(e) = crate::share::share(window, &refs, anchor) {
            eprintln!("分享失败：{e}");
            self.library_msg = Some(format!("分享失败：{e}"));
        }
        cx.notify();
    }

    pub fn share_current_note(&mut self, anchor: Option<(f32, f32)>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.selected.clone() {
            self.share_note_id(&id, anchor, window, cx);
        }
    }

    /// 设置 › 文档库: share the whole library folder (iCloud Drive shared folder).
    pub fn share_library_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.flush_save(cx);
        let path = self.store.root.clone();
        if let Err(e) = crate::share::share(window, &[path.as_path()], None) {
            eprintln!("共享文档库失败：{e}");
            self.library_msg = Some(format!("共享文档库失败：{e}"));
        }
        cx.notify();
    }

    /// 设置 › 文档库: reveal the library folder in Finder (macOS).
    pub fn reveal_library_in_finder(&mut self, cx: &mut Context<Self>) {
        if let Err(e) = crate::share::reveal(&self.store.root) {
            self.library_msg = Some(e);
        }
        cx.notify();
    }

    /* ─────────────────────────── AI 助手 (SSHYard builtin harness port) ─────────────────────────── */

    /// Open the AI panel (creating a session for the current note + selection when needed).
    pub fn open_ai(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.ai_cfg.enabled {
            return;
        }
        self.ai_open = true;
        let current_note = self.selected.clone().unwrap_or_default();
        let need_new = match self.ai_session.as_ref() {
            None => true,
            Some(s) => !s.busy() && (s.messages.is_empty() || s.note_id != current_note),
        };
        if need_new {
            self.ai_new_session(cx);
        }
        self.ai_input.update(cx, |s, cx| s.focus(window, cx));
        cx.notify();
    }

    pub fn close_ai(&mut self, cx: &mut Context<Self>) {
        self.ai_open = false;
        cx.notify();
    }

    pub fn toggle_ai(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.ai_open {
            self.close_ai(cx);
        } else {
            self.open_ai(window, cx);
        }
    }

    fn ai_snapshot(&self, cx: &Context<Self>) -> Option<leaf_editor::SelectionSnapshot> {
        self.editor.as_ref().map(|e| e.read(cx).selection_snapshot())
    }

    /// Quick actions from the AI menu (校对 / 改写 / 友好 / 正式 / 简洁 / 摘要 / 要点 / 列表 /
    /// 表格 / 创作…): a fresh session targeting the current selection, with a preset prompt sent
    /// at once (or, for 创作…, the panel and focused input).
    pub fn ai_quick_action(&mut self, action: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.popover = None;
        self.menu = None;
        if !self.ai_cfg.enabled {
            self.open_settings(SettingsPage::Ai, cx);
            return;
        }
        let busy = self.ai_session.as_ref().is_some_and(|s| s.busy());
        if busy {
            self.open_ai(window, cx);
            return;
        }
        if action == "create" {
            self.open_ai(window, cx);
            self.ai_input.update(cx, |s, cx| s.set_value("", window, cx));
            self.ai_input.update(cx, |s, cx| s.focus(window, cx));
            cx.notify();
            return;
        }
        let prompt = match action {
            "proof" => "请校对选中的内容：修正错别字、标点和明显的语病，保持原意和原有 Markdown 格式，直接给出修改后的版本。",
            "rewrite" => "请改写选中的内容，让表达更清晰流畅，保持原意和原有 Markdown 格式。",
            "friendly" => "请把选中的内容改写得更友好、亲切，保留原意和原有 Markdown 格式。",
            "formal" => "请把选中的内容改写得更正式、专业，保留原意和原有 Markdown 格式。",
            "concise" => "请把选中的内容精简得更简洁，保留关键信息，不要遗漏要点。",
            "summary" => "请为选中的内容写一段简明摘要。",
            "points" => "请把选中的内容提炼为要点列表。",
            "list" => "请把选中的内容整理成清晰的列表。",
            "table" => "请把选中的内容整理成 Markdown 表格。",
            _ => return,
        };
        // fresh session: the target is the selection/block at this moment
        self.ai_session = None;
        self.ai_engine = None;
        self.ai_answer = None;
        self.open_ai(window, cx);
        self.ai_input.update(cx, |s, cx| s.set_value(prompt, window, cx));
        self.ai_send(window, cx);
        cx.notify();
    }

    /// Start a fresh session targeting the current note and selection.
    pub fn ai_new_session(&mut self, cx: &mut Context<Self>) {
        self.ai_engine = None;
        self.ai_answer = None;
        self.ai_pending_slot = None;
        self.ai_retryable = false;
        let (note_id, note_title) = self
            .selected
            .clone()
            .and_then(|id| self.notes.iter().find(|n| n.id == id).map(|n| (n.id.clone(), n.title.clone())))
            .unwrap_or_default();
        let target = self.ai_snapshot(cx);
        self.ai_session = Some(AiSession::new(note_id, note_title, target));
        cx.notify();
    }

    /// 清空会话 (also cancels a running request).
    pub fn ai_clear(&mut self, cx: &mut Context<Self>) {
        self.ai_new_session(cx);
    }

    /// Stop button: cancel the running turn (already-applied edits stay; ⌘Z undoes current note).
    pub fn ai_stop(&mut self, cx: &mut Context<Self>) {
        if let Some(eng) = &self.ai_engine {
            eng.stop();
        }
        if let Some(tx) = self.ai_answer.take() {
            let _ = tx.send(crate::ai::policy::Answer::Cancelled);
        }
        self.ai_pending_slot = None;
        if let Some(s) = self.ai_session.as_mut() {
            if s.busy() || s.status == AiStatus::Paused {
                s.status = AiStatus::Cancelled;
                s.pending = None;
                s.ui.push(UiItem::Notice("已停止".into()));
            }
        }
        cx.notify();
    }

    fn ai_cfg_now(&self) -> AiConfig {
        let mut c = self.ai_cfg.clone();
        c.env_override();
        c
    }

    fn ai_ensure_engine(&mut self, cfg: &AiConfig) {
        if let Some(eng) = &self.ai_engine {
            eng.set_cfg(cfg.clone());
            return;
        }
        let Some(sess) = self.ai_session.as_ref() else { return };
        let session_id = format!("notes-{}", chrono::Local::now().timestamp_millis());
        let conf = crate::store::app_conf_dir(&self.store.root);
        let engine = crate::ai::bridge::AiEngine::start(
            &self.store.root,
            &conf,
            session_id,
            sess.note_id.clone(),
            cfg.clone(),
        );
        self.ai_engine = Some(engine);
    }

    /// Send the input as a new user turn and start the harness loop.
    pub fn ai_send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.ai_input.read(cx).value().trim().to_string();
        if text.is_empty() {
            return;
        }
        if self.ai_session.as_ref().is_some_and(|s| s.busy()) {
            return;
        }
        if self.ai_session.is_none() {
            self.ai_new_session(cx);
        }
        self.ai_input.update(cx, |s, cx| s.set_value("", window, cx));
        let cfg = self.ai_cfg_now();
        let meta = self.ai_host_meta();
        self.ai_ensure_engine(&cfg);
        if let Some(s) = self.ai_session.as_mut() {
            s.messages.push(text.clone());
            s.ui.push(UiItem::User(text.clone()));
            s.status = AiStatus::Thinking;
            s.pending = None;
        }
        self.ai_pending_slot = None;
        self.ai_retryable = false;
        if let Some(eng) = &self.ai_engine {
            eng.turn(cfg, &text, meta);
        }
        cx.notify();
    }

    /// 继续: resume a turn paused at the tool-call limit (grants another stretch of calls).
    pub fn ai_continue(&mut self, cx: &mut Context<Self>) {
        let paused = self.ai_session.as_ref().is_some_and(|s| s.status == AiStatus::Paused);
        if !paused {
            return;
        }
        let cfg = self.ai_cfg_now();
        self.ai_ensure_engine(&cfg);
        if let Some(s) = self.ai_session.as_mut() {
            s.status = AiStatus::Thinking;
        }
        if let Some(eng) = &self.ai_engine {
            eng.continue_turn(cfg);
        }
        cx.notify();
    }

    /// 重试: carry on a turn that failed before the model's reply (agent::Session::retry).
    pub fn ai_retry(&mut self, cx: &mut Context<Self>) {
        if !self.ai_retryable {
            return;
        }
        let cfg = self.ai_cfg_now();
        self.ai_ensure_engine(&cfg);
        self.ai_retryable = false;
        if let Some(s) = self.ai_session.as_mut() {
            s.status = AiStatus::Thinking;
            s.pending = None;
        }
        if let Some(eng) = &self.ai_engine {
            eng.retry(cfg);
        }
        cx.notify();
    }

    /// 应用: answer the pending approval prompt with "allow once".
    pub fn ai_approve(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let _ = window;
        let Some(p) = self.ai_session.as_mut().and_then(|s| s.pending.take()) else { return };
        if let Some(tx) = self.ai_answer.take() {
            let _ = tx.send(crate::ai::policy::Answer::AllowOnce);
        }
        self.ai_pending_slot = Some((p.item_idx, p.name.clone()));
        if let Some(s) = self.ai_session.as_mut() {
            if let Some(UiItem::Tool { status, .. }) = s.ui.get_mut(p.item_idx) {
                *status = ToolStatus::Running;
            }
            s.status = AiStatus::Thinking;
        }
        cx.notify();
    }

    /// 拒绝: tell the model the user declined; nothing is changed.
    pub fn ai_reject(&mut self, cx: &mut Context<Self>) {
        let Some(p) = self.ai_session.as_mut().and_then(|s| s.pending.take()) else { return };
        if let Some(tx) = self.ai_answer.take() {
            let _ = tx.send(crate::ai::policy::Answer::Reject);
        }
        self.ai_pending_slot = Some((p.item_idx, p.name.clone()));
        if let Some(s) = self.ai_session.as_mut() {
            s.status = AiStatus::Thinking;
        }
        cx.notify();
    }

    /// Drain worker messages: timeline events, approval prompts and tool requests. Runs on the
    /// UI thread every 25 ms (note tools need the live notes/editor state and the window).
    fn ai_pump(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(eng) = &self.ai_engine {
            eng.set_cfg(self.ai_cfg_now());
        }
        let mut changed = false;
        loop {
            let msg = match self.ai_engine.as_ref().and_then(|e| e.try_recv()) {
                Some(m) => m,
                None => break,
            };
            changed = true;
            match msg {
                crate::ai::bridge::UiMsg::Event(ev) => self.ai_on_agent_event(ev, cx),
                crate::ai::bridge::UiMsg::TurnEnd(end) => self.ai_on_turn_end(end),
                crate::ai::bridge::UiMsg::Ask { reply, prompt } => self.ai_on_ask(reply, prompt),
                crate::ai::bridge::UiMsg::ToolCall { reply, name, raw } => {
                    let out = self.ai_run_tool(&name, &raw, window, cx);
                    let _ = reply.send(out);
                }
                crate::ai::bridge::UiMsg::Preview { reply, name, fields } => {
                    let res = self.ai_preview(&name, &fields);
                    let _ = reply.send(res);
                }
            }
        }
        if changed {
            cx.notify();
        }
    }

    fn ai_on_agent_event(&mut self, ev: crate::ai::agent::Event, cx: &mut Context<Self>) {
        use crate::ai::agent::Event as Ev;
        let Some(s) = self.ai_session.as_mut() else { return };
        match ev {
            Ev::Text(t) => {
                if s.status == AiStatus::Thinking {
                    s.status = AiStatus::Streaming;
                }
                if let Some(UiItem::Assistant(text)) = s.ui.last_mut() {
                    text.push_str(&t);
                } else {
                    s.ui.push(UiItem::Assistant(t));
                }
            }
            Ev::Thinking(t) => {
                if s.status == AiStatus::Thinking {
                    s.status = AiStatus::Streaming;
                }
                if let Some(UiItem::Thinking(text)) = s.ui.last_mut() {
                    text.push_str(&t);
                } else {
                    s.ui.push(UiItem::Thinking(t));
                }
            }
            Ev::Tool(card) => {
                let mut idx = s
                    .ui
                    .iter()
                    .position(|it| matches!(it, UiItem::Tool { call_id, .. } if !card.id.is_empty() && call_id == &card.id));
                if idx.is_none() {
                    if let Some((slot, name)) = self.ai_pending_slot.clone() {
                        if name == card.name && matches!(s.ui.get(slot), Some(UiItem::Tool { .. })) {
                            idx = Some(slot);
                            self.ai_pending_slot = None;
                        }
                    }
                }
                if idx.is_none() {
                    if let Some(p) = &s.pending {
                        if p.name == card.name {
                            idx = Some(p.item_idx);
                        }
                    }
                }
                let status = match card.phase.as_str() {
                    "open" => ToolStatus::Running,
                    _ => {
                        if card.verdict == "reject" {
                            ToolStatus::Rejected
                        } else if card.status == "cancel" || card.status == "timeout" || (card.exit != 0 && card.exit != -1) {
                            ToolStatus::Failed
                        } else {
                            ToolStatus::Done
                        }
                    }
                };
                let result = if !card.output.is_empty() {
                    crate::ai::short_result(&card.output)
                } else if !card.refusal.is_empty() {
                    card.refusal.clone()
                } else {
                    String::new()
                };
                match idx {
                    Some(i) => {
                        if let Some(UiItem::Tool { call_id, status: st, result: r, .. }) = s.ui.get_mut(i) {
                            if !card.id.is_empty() {
                                *call_id = card.id.clone();
                            }
                            *st = status;
                            if !result.is_empty() {
                                *r = result;
                            }
                        }
                    }
                    None => {
                        let detail = if !card.path.is_empty() {
                            format!("{} · {}", card.path, card.risk)
                        } else {
                            card.risk.clone()
                        };
                        let summary = format!("{} · {}", crate::ai::tool_label(&card.name), detail);
                        s.ui.push(UiItem::Tool {
                            call_id: card.id.clone(),
                            name: card.name.clone(),
                            summary,
                            status,
                            result,
                        });
                    }
                }
            }
            Ev::Pause(calls) => {
                s.status = AiStatus::Paused;
                s.pending = None;
                s.ui.push(UiItem::Notice(format!("已达到单轮工具调用上限（{calls} 次），点击「继续」接着执行。")));
            }
            Ev::Done(text) => {
                if let Some(UiItem::Assistant(t)) = s.ui.last_mut() {
                    if t.is_empty() && !text.is_empty() {
                        *t = text;
                    }
                } else if !text.is_empty() {
                    s.ui.push(UiItem::Assistant(text));
                }
                s.pending = None;
                if s.status != AiStatus::Error && s.status != AiStatus::Cancelled {
                    s.status = AiStatus::Done;
                }
            }
            Ev::Usage(_) => {}
            Ev::Notice(code) => {
                s.ui.push(UiItem::Notice(ai_notice_text(&code)));
            }
        }
        cx.notify();
    }

    fn ai_on_turn_end(&mut self, end: crate::ai::bridge::TurnEnd) {
        let Some(s) = self.ai_session.as_mut() else { return };
        s.pending = None;
        self.ai_answer = None;
        self.ai_pending_slot = None;
        if let Some(err) = end.error {
            s.status = AiStatus::Error;
            s.ui.push(UiItem::Error(err));
            self.ai_retryable = end.can_retry;
        } else if end.paused {
            s.status = AiStatus::Paused;
            self.ai_retryable = false;
        } else if end.cancelled {
            if s.status != AiStatus::Cancelled {
                s.status = AiStatus::Cancelled;
            }
            self.ai_retryable = false;
        } else {
            if s.status != AiStatus::Cancelled && s.status != AiStatus::Paused {
                s.status = AiStatus::Done;
            }
            self.ai_retryable = false;
        }
    }

    fn ai_on_ask(&mut self, reply: std::sync::mpsc::Sender<crate::ai::policy::Answer>, prompt: crate::ai::policy::Prompt) {
        let tool = prompt.action.tool.clone();
        let (summary, preview) = crate::ai::approval_summary(&tool, &prompt.decision, &prompt.diff);
        let label = format!("{} · {}", crate::ai::tool_label(&tool), summary);
        let Some(s) = self.ai_session.as_mut() else { return };
        let item_idx = s.ui.len();
        let call_id = format!("pending-{item_idx}");
        s.ui.push(UiItem::Tool {
            call_id: call_id.clone(),
            name: tool.clone(),
            summary: label,
            status: ToolStatus::WaitingApproval,
            result: String::new(),
        });
        s.pending = Some(PendingApproval {
            call_id,
            name: tool,
            summary,
            preview,
            args: serde_json::Value::Null,
            item_idx,
        });
        s.status = AiStatus::WaitingApproval;
        self.ai_answer = Some(reply);
    }

    /// Execute one tool call on the UI thread (notes/editor tools), returning the ported
    /// harness's `ToolOutput`.
    fn ai_run_tool(&mut self, name: &str, raw: &str, window: &mut Window, cx: &mut Context<Self>) -> crate::ai::agent::tools::ToolOutput {
        use crate::ai::agent::tools::ToolOutput;
        let args: serde_json::Value = serde_json::from_str(raw).unwrap_or_else(|_| serde_json::json!({}));
        match name {
            "get_context" | "get_selection" | "read_note" | "search_notes" | "list_notes" => match self.ai_exec_read(name, &args, cx) {
                Ok(v) => ToolOutput { output: v, exit: 0, ..Default::default() },
                Err(e) => ToolOutput { output: crate::ai::err_json(&e), exit: 1, error: Some(e), ..Default::default() },
            },
            "replace_selection" | "insert_after_selection" | "replace_note_body" | "create_note" => {
                match self.ai_exec_write(name, &args, window, cx) {
                    Ok(v) => ToolOutput { output: v, exit: 0, ..Default::default() },
                    Err(e) => ToolOutput { output: crate::ai::err_json(&e), exit: 1, error: Some(e), ..Default::default() },
                }
            }
            other => {
                let msg = format!("未知工具：{other}");
                ToolOutput { output: crate::ai::err_json(&msg), exit: 1, error: Some(msg), ..Default::default() }
            }
        }
    }

    /// Old text a write tool will replace (for the unified diff shown in the approval prompt).
    fn ai_preview(&self, name: &str, fields: &serde_json::Value) -> Result<Option<String>, String> {
        match name {
            "replace_note_body" => {
                let raw_id = fields.get("note_id").and_then(|v| v.as_str()).unwrap_or("");
                let id = if raw_id.is_empty() {
                    self.ai_session.as_ref().map(|s| s.note_id.clone()).unwrap_or_default()
                } else {
                    raw_id.to_string()
                };
                let Some(n) = self.notes.iter().find(|n| n.id == id) else {
                    return Err(format!("找不到笔记 {id}"));
                };
                Ok(Some(n.markdown()))
            }
            _ => Ok(None),
        }
    }

    /// The session context attached on the first turn of a session (notes-adapted `HostMeta`).
    fn ai_host_meta(&self) -> crate::ai::agent::HostMeta {
        let sess = self.ai_session.as_ref();
        let (id, title, dir, md) = self.ai_current_note_info().unwrap_or_default();
        let total = md.chars().count();
        let head: String = md.chars().take(6000).collect();
        crate::ai::agent::HostMeta {
            note_id: id,
            note_title: title,
            folder: dir,
            markdown: head,
            markdown_chars: total,
            selection_json: sess
                .and_then(|s| s.target.as_ref())
                .map(crate::ai::agent::selection_json)
                .map(|v| v.to_string())
                .unwrap_or_default(),
            target_summary: sess.map(|s| s.target_summary()).unwrap_or_default(),
            locked_note: sess.map(|s| s.note_id.clone()).unwrap_or_default(),
            folders_json: self.ai_folders_json().to_string(),
            host: self.store.root.to_string_lossy().to_string(),
        }
    }

    fn ai_current_note_info(&self) -> Option<(String, String, String, String)> {
        // (id, title, dir, markdown)
        let id = self.selected.clone()?;
        let n = self.notes.iter().find(|n| n.id == id)?;
        Some((n.id.clone(), n.title.clone(), n.dir.clone(), n.markdown()))
    }

    fn ai_folders_json(&self) -> serde_json::Value {
        let folders: Vec<serde_json::Value> = self.store.folders().into_iter().map(|d| {
            let count = self.notes.iter().filter(|n| n.dir == d).count();
            let label = d.rsplit('/').next().unwrap_or(&d).to_string();
            serde_json::json!({"folder": d, "label": label, "count": count})
        }).collect();
        let libs: Vec<serde_json::Value> = self.libraries.iter().map(|l| serde_json::json!({"name": l.name, "dir": l.dir, "memo_folder": l.memo_dir()})).collect();
        serde_json::json!({"folders": folders, "libraries": libs})
    }

    /// Read tools: run on the main thread against the live notes/editor state; return JSON text.
    fn ai_exec_read(&self, name: &str, args: &serde_json::Value, cx: &Context<Self>) -> Result<String, String> {
        match name {
            "get_context" => {
                let note = self.ai_current_note_info();
                let (id, title, dir, md) = note.clone().unwrap_or_default();
                let preview: String = md.chars().take(4000).collect();
                let live = self.ai_snapshot(cx).map(|s| crate::ai::agent::selection_json(&s));
                let target = self.ai_session.as_ref().and_then(|s| s.target.as_ref()).map(crate::ai::agent::selection_json);
                Ok(serde_json::json!({
                    "current_note": {"id": id, "title": title, "folder": dir, "markdown_preview": preview},
                    "current_selection": live,
                    "session_target": target,
                    "selection_locked_note_id": self.ai_session.as_ref().map(|s| s.note_id.clone()),
                    "folders": self.ai_folders_json(),
                }).to_string())
            }
            "get_selection" => {
                let live = self.ai_snapshot(cx);
                Ok(serde_json::json!({"current_selection": live.as_ref().map(crate::ai::agent::selection_json)}).to_string())
            }
            "read_note" => {
                let id = args.get("note_id").and_then(|v| v.as_str()).ok_or("缺少 note_id 参数")?;
                let n = self.notes.iter().find(|n| n.id == id).ok_or_else(|| format!("找不到笔记 {id}"))?;
                let md: String = n.markdown().chars().take(12000).collect();
                Ok(serde_json::json!({
                    "id": n.id, "title": n.title, "folder": n.dir, "date": n.date, "time": n.time, "tags": n.tags, "markdown": md,
                }).to_string())
            }
            "search_notes" => {
                let q = args.get("query").and_then(|v| v.as_str()).ok_or("缺少 query 参数")?;
                let limit = args.get("limit").and_then(|v| v.as_u64()).unwrap_or(8).clamp(1, 20) as usize;
                let hits: Vec<serde_json::Value> = data::search_notes(&self.notes, q).into_iter().take(limit).map(|n| {
                    let body = n.body.replace('\n', " ");
                    let snippet: String = body.chars().take(180).collect();
                    serde_json::json!({"id": n.id, "title": n.title, "folder": n.dir, "date": n.date, "tags": n.tags, "snippet": snippet})
                }).collect();
                Ok(serde_json::json!({"query": q, "results": hits}).to_string())
            }
            "list_notes" => {
                let folder = args.get("folder").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
                let limit = args.get("limit").and_then(|v| v.as_u64()).unwrap_or(50).clamp(1, 200) as usize;
                let mut list: Vec<&Note> = self.notes.iter().filter(|n| {
                    if folder.is_empty() { return true; }
                    n.dir == folder || n.dir.ends_with(&format!("/{folder}"))
                }).collect();
                list.sort_by(|a, b| b.sort_key().cmp(&a.sort_key()));
                let items: Vec<serde_json::Value> = list.into_iter().take(limit).map(|n| {
                    serde_json::json!({"id": n.id, "title": n.title, "folder": n.dir, "date": n.date})
                }).collect();
                Ok(serde_json::json!({"folder": folder, "notes": items}).to_string())
            }
            other => Err(format!("未知工具：{other}")),
        }
    }

    /// Resolve a folder argument (directory path or bare label) to a real folder dir.
    fn ai_resolve_folder(&self, folder: Option<&str>) -> Result<String, String> {
        let folders = self.store.folders();
        let fallback = self.ai_current_note_info().map(|(_, _, d, _)| d).filter(|d| folders.contains(d)).unwrap_or_else(|| "iCloud/备忘录".to_string());
        let Some(f) = folder.map(|s| s.trim()).filter(|s| !s.is_empty()) else { return Ok(fallback) };
        if folders.iter().any(|d| d == f || d.ends_with(&format!("/{f}"))) && folders.contains(&f.to_string()) {
            return Ok(f.to_string());
        }
        if let Some(d) = folders.iter().find(|d| *d == f || d.ends_with(&format!("/{f}"))) {
            return Ok(d.clone());
        }
        Err(format!("找不到文件夹「{f}」。可用的文件夹：{}", folders.join("、")))
    }

    /// Write tools: run on the main thread with a window (editor changes + autosave).
    fn ai_exec_write(&mut self, name: &str, args: &serde_json::Value, window: &mut Window, cx: &mut Context<Self>) -> Result<String, String> {
        let md = args.get("markdown").and_then(|v| v.as_str()).ok_or("缺少 markdown 参数")?.to_string();
        let (session_note, session_title, session_target) = match self.ai_session.as_ref() {
            Some(s) => (s.note_id.clone(), s.note_title.clone(), s.target.clone()),
            None => return Err("没有进行中的会话".into()),
        };
        match name {
            "replace_selection" | "insert_after_selection" => {
                let current = self.selected.clone().unwrap_or_default();
                if current != session_note || self.editor.is_none() {
                    return Err("当前打开的笔记已不是发起会话时的笔记（只允许修改会话锁定的笔记）。请切回原笔记或新建 AI 会话。".into());
                }
                let use_current = args.get("target").and_then(|v| v.as_str()) == Some("current") || session_target.is_none();
                let snap = if use_current {
                    self.ai_snapshot(cx).ok_or("当前没有选区")?
                } else {
                    session_target.clone().ok_or("本次会话没有选区目标")?
                };
                let ed = self.editor.clone().ok_or("编辑器未就绪")?;
                if name == "replace_selection" {
                    let whole = args.get("whole_blocks").and_then(|v| v.as_bool()).unwrap_or(false);
                    let res = ed.update(cx, |e, cx| e.apply_markdown_to_target(&snap, &md, whole, window, cx));
                    res.map_err(|e| e)?;
                } else {
                    let res = ed.update(cx, |e, cx| e.insert_markdown_after_target(&snap, &md, window, cx));
                    res.map_err(|e| e)?;
                }
                Ok(serde_json::json!({"ok": true, "applied": name}).to_string())
            }
            "replace_note_body" => {
                let note_id = args.get("note_id").and_then(|v| v.as_str()).unwrap_or("");
                if !note_id.is_empty() && note_id != session_note {
                    return Err(format!("只允许改写会话锁定的笔记（{session_note}），不能改写 {note_id}"));
                }
                let current = self.selected.clone().unwrap_or_default();
                if current != session_note || self.editor.is_none() {
                    return Err("当前打开的笔记已不是发起会话时的笔记，无法改写。请切回原笔记。".into());
                }
                let ed = self.editor.clone().ok_or("编辑器未就绪")?;
                let res = ed.update(cx, |e, cx| e.replace_note_body_markdown(&md, window, cx));
                res.map_err(|e| e)?;
                Ok(serde_json::json!({"ok": true, "note_id": session_note, "title": session_title}).to_string())
            }
            "create_note" => {
                let title = args.get("title").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
                if title.is_empty() {
                    return Err("缺少 title 参数".into());
                }
                let folder = args.get("folder").and_then(|v| v.as_str());
                let dir = self.ai_resolve_folder(folder)?;
                let now = chrono::Local::now();
                let date = format!("{}/{}/{}", now.format("%Y"), now.format("%-m"), now.format("%-d"));
                let time = now.format("%H:%M").to_string();
                let stem = self.store.unique_stem(&dir, &title);
                let yaml = data::compose_yaml(&date, &time, &[]);
                let mut note = Note {
                    id: String::new(),
                    dir: dir.clone(),
                    title: stem.clone(),
                    tags: Vec::new(),
                    date,
                    time,
                    body: md,
                    yaml,
                    dirty: true,
                    mtime: now.timestamp().max(0) as u64,
                };
                let id = self.store.save(&note).map_err(|e| format!("写入失败：{e}"))?;
                note.id = id.clone();
                note.dirty = false;
                self.notes.push(note);
                self.fp = self.store.fingerprint();
                cx.notify();
                Ok(serde_json::json!({"ok": true, "note_id": id, "title": stem, "folder": dir}).to_string())
            }
            other => Err(format!("未知工具：{other}")),
        }
    }
}

/// Human wording for an agent Notice code (audit failures carry `audit-…:<reason>`).
fn ai_notice_text(code: &str) -> String {
    if let Some(reason) = code.strip_prefix("audit-unavailable:") {
        format!("审计日志不可用，操作未执行：{reason}")
    } else if let Some(reason) = code.strip_prefix("audit-failed:") {
        format!("操作已执行，但审计记录写入失败：{reason}")
    } else {
        code.to_string()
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
