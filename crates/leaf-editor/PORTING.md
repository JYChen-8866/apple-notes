# leaf-editor（0.2.17 移植说明）

上游：[Quiet.md](https://github.com/s1dashu/quiet-md) `main`（tag `v0.2.17` 之后，
commit `cca4257`，MIT）。本目录（leaf-editor）按 [icai/quiet-md-editor](https://github.com/icai/quiet-md-editor)
（移植自上游 0.1.7）的同一套方法重新抽取：只保留编辑/渲染层，剪掉宿主外壳，
`fdl_core` 内联，补一层宿主接入（`embed.rs`）；并按 leaf-sheet 的 gpui-kit 风格包成
`EditorState`（Entity 状态）+ `Editor`（RenderOnce builder 元素）。现在本 crate 位于
leaf workspace 的 `crates/leaf-editor`，与 `leaf-sheet` 并列。

0.1.7 → 0.2.17 上游变化很大：`crates/core` 独立成 GPUI-free 引擎、顶层改为
`design` 设计系统 + `gpui-base 1.0.0` + 自己 vendor 并打了 101 个补丁的 GPUI 0.3.0；
新增画板（`board/`）、数据表（`table/`）、评论、Vim、嵌入块、子页面列表等。
这次抽取不是简单覆盖文件，而是按模块依赖重新剪枝、补接缝。

## 定位

只保留「文档编辑器」这一层，对齐原来 `quiet-md-editor` 的定位：

- 宿主拿到 `EditorState`（状态）+ `Editor`（元素 + builder 选项），不包含主窗口、侧栏、
  文档树、搜索、回收站、云同步、设置窗口、更新、打印、多标签、手机/Web 外壳。
- 页面标题/封面、大纲、引用列表、工具栏等由 `Editor` 的 builder 开关（默认全开）控制，
  宿主可以只要正文（`.title(false).outline(false).refs(false)`）。

## 保留的顶层模块（`src/`）

| 模块 | 作用 |
|---|---|
| `editor/`（47 个文件） | 编辑器视图、渲染、交互、块类型（表格/图片/公式/倒计时/画板/数据表/嵌入/评论…） |
| `fdl_core/`（内联） | 文档引擎：model、DocxXML、Markdown、编辑核心、库存储、云同步、白板模型等 |
| `design/` | Quiet 设计系统：`gpui-base` 组件 + Nova/Vega 风格 token（按钮、菜单、弹层、输入框…） |
| `rich_text/` | 富文本排版（shaping/wrapping/caret）、KaTeX 公式、行内对象 |
| `board/` | 画板（Excalidraw 移植） |
| `table/` | 数据库（数据表）视图与编辑 |
| `editor_theme` / `themes` / `theme` / `feishu_theme` | 排版与配色 token |
| `editor_ui` / `ui` | 编辑器内小部件、图标、tooltip、toast |
| `l10n`（+ `l10n/strings/`） | 上游当前 10 种语言的文案表（编译进二进制） |
| `prefs` | 偏好读写（`preferences.json`）与运行时开关 |
| `shortcuts` / `input` / `highlight` / `clipboard` / `assets` | 快捷键、输入法文本域、代码高亮、剪贴板、图标资源 |
| `fonts` / `font_classes` / `font_downloads` / `bidi` / `emoji_style` / `pictures` / `mermaid` / `spelling` / `typewriter` / `reduce_motion` | 字体、双向文本、表情、图片解码、Mermaid、拼写检查等底层支撑 |
| `shell` / `platform` / `local_files` / `external_link` / `reminders` / `urls` / `agent_context` / `curl` | 编辑器直接调用的小接口（动作枚举、平台交互、提醒查询等），上游本身是自包含的 |
| `shared_store` / `entries` / `page_order` / `disk_watch` | 编辑器在宿主库里打开文档、嵌入预览、附件入库时用到的共享存储层 |
| `embed`（新增） | 宿主初始化（`init` / `bind_keys` / 语言 / 明暗）与 `EditorState` 构造/Markdown 持久化 |

## 剪掉的壳（共删除约 200 个 `src/**/*.rs`）

`main`、`app/`（Workspace 壳）、`sidebar*`、`folder_page*`、`folder_card*`、`folder_tops`、
`folders`、`tree*`、`trash*`、`search*`、`docmenu*`、`quick_note`、`onboarding`、
`guides`、`settings*`（设置窗口）、`history*`、`cloud`（外壳部分，引擎里的 `fdl_core::remote`
仍在）、`update`、`releases`、`changelog`、`tray`、`printing/`（打印 UI）、
`native_header*`、`window_control`、`tabs`、`restore`、`zoom`、`modes`、`phone*`、
`web*`、`selftest`、`devtools.rs`、`big_alloc`、`masonry`、`gallery`、`profile_ui`、
`mirror_settings`、`single_instance`、`html`、`docinfo`、`transfer`、`export`、
`import_*`、`move_dialog`、`templates`、`usage`、`loading`、`focus`、`regions`、
`page_order` 等全部外壳/页面文件。

剪枝没有靠手工猜：从 `src/lib.rs` 出发扫描 `mod` 声明递归求可达集，删除不可达文件后
重新编译确认。

## 为编辑层补的接缝（`src/` 新增的小 stub）

上游编辑器直接引用了少量外壳函数，移植时补成同签名的空实现/最小实现：

| 上游模块 | 本 crate 的处理 |
|---|---|
| `crash::crumb` | `src/crash.rs` 空函数（崩溃面包屑只服务 app 的崩溃上报） |
| `hotpatch::call` | `src/hotpatch.rs` 直接调用闭包（上游 `hotpatch` feature 关闭时也是直通） |
| `logging::write` / `NO_SUCH_FAMILY` | `src/logging.rs` 写 stderr |
| `profile::name` / `picture_of` | `src/profile.rs` 回落 `fdl_core::comments::system_author()` / `None` |
| `printing::native::ns_string` | `src/printing.rs` 只保留 macOS 的 `ns_string`（WebKit 预览与拼写检查用） |
| `app::quick_note::set_*_hotkey` | `src/shortcuts.rs::change` 中全局热键注册改为 no-op（热键注册是宿主的事） |

`src/local_files.rs` 里一个测试（`links_asking_to_stay_behind_do_not_activate`）测的是
壳的 `Incoming::push_urls/push_args/behind`，这些方法原本在 `src/app/local_files.rs`，
已随壳删除，测试一并去掉。

## 修复：新增表格时崩溃（dev 构建）

- 现象：`cargo run`（dev profile，`debug_assertions` 打开）里新增表格立即 panic：
  `calling on_hover more than once on the same element is not supported`，栈在
  `R::table`（`editor/table.rs`）与表格工具栏（`editor/overlays.rs`）。
- 原因：`editor/table.rs` 的列/行插入热区写的是
  `zone.tip_above("插入列", None).on_hover(cx.listener(set_insert(..)))`，表格工具栏的
  删除按钮也写了 `Button::ghost(...).tip_above(label, None).on_hover(...)`；而
  `tip_above`（`design/tooltip.rs::tip_with`）内部已经给同一个元素挂了 `on_hover`。
  GPUI 补丁 0136 在 `debug_assertions` / `test-support` 下断言一个元素只能有一个
  hover listener，于是崩溃。上游原项目用 `release` / `quick` profile（`debug_assertions`
  关）构建，第二次 `on_hover` 会静默覆盖 tooltip 的 listener，所以不崩（代价是这些
  位置的 tooltip 其实不显示）。
- 修复：`design::tooltip::TipExt` 增加 `tip_above_with` / `tip_label_with`，把
  tooltip 的 hover 逻辑和额外的 hover 回调合并进同一个 `on_hover`（`tip_with_hover`），
  `design/base.rs` 的组件宏同步实现 `tip_label_with`；上述三处调用改用
  `tip_above_with`。debug 与 release 下都不再崩，tooltip 与插入热区 hover 也都保留。

## 内联 `fdl_core`

- 上游 `crates/core/src` 整棵拷到 `src/fdl_core/`（`lib.rs` → `mod.rs`）。
- 内联后模块自引用路径全部改写：`fdl_core` 内 `crate::` → `crate::fdl_core::`；
  根 crate 其余文件里 `fdl_core::` → `crate::fdl_core::`。
- `lib.rs` 里 `pub(crate) mod fdl_core;` + `pub(crate) use self::fdl_core::*;`：
  上游是 bin crate，子模块习惯写 `crate::model` / `crate::store`；glob 重导出让这些
  路径保持原样，同名模块（`editor`、`board`、`table`、`highlight` 等）由本地模块遮蔽。
- 上游 `crates/core/build.rs` 会把 `shared-mock/library` 的开始指南编译进去；抽取版不带
  指南内容，`src/fdl_core/guides.rs` 的两个表改为空数组（不再需要 core 的 build.rs）。
- 引擎里的云同步/加密/Git 等依赖（`gix`、`rusqlite`、`keyring`、`ureq` 等）一并并入
  根 `Cargo.toml`，因为 `fdl_core` 的这些模块仍被库存储与编辑器引用。
- `src/fdl_core/remote/cloud/deploy.rs` 的 `include_str!` 相对路径少了一层目录，已修正。
- 测试夹具：上游 `crates/core/tests` → `src/tests/`（内联后各 `include_str!` 的相对路径
  恰好都指向这里）；根 `tests/fixtures` 一并保留，`design` / `editor` 的 test-support
  单元测试可通过 `cargo test --lib` 编译。

## GPUI 与依赖

上游 `Cargo.toml` 对 GPUI 0.3.0 打了 101 个补丁（`vendor/gpui`，见上游 `vendor/PATCHES.md`），
抽取版原样拷入 `crates/leaf-editor/vendor/gpui`、`vendor/xim-ctext`、`vendor/pele-rs`，
并在 **leaf workspace 根** `Cargo.toml` 用 `[patch.crates-io]` 接管：这样 leaf 工作区里
`gpui-kit` / `gpui-base`（同样依赖 `gpui =0.3.0`）、`crates/leaf-sheet` 和本 crate 共用
同一份打过补丁的 GPUI。leaf-sheet 有一处按原版 GPUI 构造 `PathPromptOptions`，补丁 0008
加了 `extensions` 字段，已在 `crates/leaf-sheet/src/actions.rs` 补 `extensions: None`。

两个和原 0.1.7 移植不同的点：

1. **Metal 着色器运行时编译**：`gpui_platform_apple` 默认在 build.rs 里调 `xcrun metal`
   编译 `shaders.metal`，而 Metal 命令行编译器在较新的 Xcode 里是可下载组件，默认缺失
   （`cannot execute tool 'metal' due to missing Metal Toolchain`）。本 crate 对 macOS
   目标启用 `gpui_platform_apple` 的 `runtime_shaders` feature，改为运行时用 Metal
   framework 编译，不需要下载 Metal Toolchain。
2. **Rust 工具链 1.100.1**：`gpui_macros` 使用了 1.100 才稳定的
   `str::trim_prefix_suffix`，1.99.1 编不过。机器上已装 1.100.1，构建请用
   `cargo +1.100.1 …`。

`Cargo.toml` 的 `dev-dependencies` 加了带 `test-support` feature 的 `gpui` 与
`gpui_renderer_wgpu`，供上游自带的单元测试编译。

## 宿主接入（`src/embed.rs` + `src/editor/element.rs`）

按 gpui-kit / leaf-sheet 的风格把原来的 `Editor` 状态实体改造成一对组件
（`crates/leaf-sheet` 的 `SheetState` + `Sheet` 同款）：

- `EditorState`（原 `Editor` 改名而来，`src/editor/view.rs`）：只持有状态与方法，实现
  `EventEmitter<EditorEvent>`、`EntityInputHandler`（IME）、`Focusable`，**不再实现
  `Render`**。
  - 构造：`EditorState::new(window, cx)`（空文档）、`with_document(doc, modified,
    page_width, window, cx)`、`from_markdown(md, title, modified, page_width, window, cx)`、
    `from_document(doc, modified, page_width, window, cx)`（跟随窗口明暗）、
    `open(doc_id, page_width, window, cx)`（从 `init` 的库打开）。
  - 读取/操作：`document() -> &Document`、`markdown() -> String`、`track` 看
    `core`/`read_only` 等公开字段、`focus() -> &FocusHandle`、`set_read_only(on, cx)`、
    `alerts() -> Vec<NoteAlert>`。事件直接订阅 `EditorState`（`EditorEvent`：`Changed`、
    `Save`、`Duplicate`、`OpenDoc`、`OpenDocAt`、`OpenPath`、`Search`、`Mode`、`Info`…）。
- `Editor`（`src/editor/element.rs`，`#[derive(IntoElement)]` + `RenderOnce`）：
  `Editor::new(&state)` + builder 选项，默认全开：
  `.title(bool)`（页面标题/图标/封面/属性行）、`.outline(bool)`（大纲）、
  `.toolbar(bool)`（选区/表格/图片/文件浮动工具栏）、`.handles(bool)`（块手柄、折叠箭头、
  "+" 手柄）、`.slash_menu(bool)`（"/" 菜单与插入面板）、`.context_menu(bool)`（右键菜单）、
  `.scrollbars(bool)`（页面浮层滚动条）、`.refs(bool)`（文末反向引用）、
  `.lightbox(bool)`（图片/Mermaid 预览灯箱）。
  `RenderOnce::render` 里 `state.update(cx, |state, cx| { state.features = features; … })`
  再返回页面底色 + `state.render_view(window, cx)`，和 `Sheet` 的 `ui.rs` 一致。
- 底色/ gutter：页面底色 `Theme::bg_body()` 从原 `EditorView::render` 移到
  `Editor::render`；`host_embedded` 字段删除，改为 `Features::{title, outline, refs}`；
  版式仍走正常 `page_layout`（`PAD = 66`），不碰上游预览卡片的 `EMBED_PAD = 28`，
  gutter 位置与原项目一致。
- 初始化：`init(root, cx)` 设库根、设计系统、字体、预置主题/偏好并调用
  `bind_keys(cx)`；`bind_keys(cx)` 单独绑定输入/编辑器/图片/画板按键（类似
  `leaf_sheet::bind_keys`）；`library_root` / `lang_from` / `set_language` / `set_dark` 同前。
- 内部嵌套编辑器（`editor/embed.rs` 的页面预览、`html_preview.rs` 的源码视图、
  `table/notes.rs` 的笔记编辑器）在 State 不再 `impl Render` 后改为
  `child(Editor::new(&editor))`；测试用 `element::TestHost` 包一层 `Editor`。
- Markdown 边界仍做对称转换（`persist`）：倒计时块 ↔ 首行 `quiet-md-countdown` 的
  代码块，行内日期提醒 ↔ `<time …>…</time>` 文本（按 0.2.17 模型含 `countdown` /
  新 `Countdown` 字段）。
- 相对 0.1.0 去掉的 Reminder 专用扩展：`set_viewport_hint` / `content_height`、
  `set_reminder` / `clear_reminder_pick` / `PickTime` 事件、`set_accent`、
  `h1_style` / `h1_metrics`、`BackspaceAtStart` / `ScrollTo` 事件（0.2.17 上游没有）。
- 0.2.17 的 `l10n` 只带 10 种语言；`set_language` 只认这 10 种。
- 上游 `editor/table.rs` / `overlays.rs` 里 `.tip_above(..).on_hover(..)` 在 debug 构建会
  触发 GPUI 的 `on_hover` 单监听断言（新增表格时崩溃）；已用 `TipExt::tip_above_with`
  合并成一个 hover listener 修复（见 `design/tooltip.rs`），release 与 debug 都正常。

## 电子表格 block（内联 leaf-sheet）

- `BlockKind::Sheet(SheetBlock)`（`src/fdl_core/model.rs`）：文档里存的是 GPUI-free 的快照
  （`cols/rows/header/widths/cells`，每格 `input + style(JSON) + image`），不让 fdl_core 依赖 UI。
  - DocxXML：`<sheet type="leaf">JSON</sheet>`（`docxml.rs` 解析/写出；`sheet` 本来就在
    `is_block_tag` 里，用 `type="leaf"` 与飞书的 `<sheet>` 区分）。
  - Markdown（`src/embed.rs::persist`）：与倒计时/提醒同一套对称转换——写出成
    ```` ```leaf-sheet ```` + JSON，读回还原成 `BlockKind::Sheet`；fdl_core 自己的
    Markdown 导出把它当无语法块（`Loss::Unknown`）。
  - 飞书同步等路径：按“不支持块”处理（`Loss::Sheet` / 空行）。
- `Core::set_sheet(id, snapshot, join)`（`editor/core.rs`）：把块内容的改动记成一步撤销
  （仿 `set_board`）。
- `leaf-sheet/src/preview.rs`（新）：`SheetPreviewData::new(&SheetData)`（缓存算好的
  `Calc` 值）+ `SheetPreview::new(&data)`（`RenderOnce`，一个 `canvas` 画表头字母、行号、
  可见单元格的底纹/对齐/粗斜体/文本截断、网格线；无实体、无输入、无逐格元素）。
- `src/editor/sheet.rs`：仿画板 block——页面里只画 **静态缩略图**（`SheetUi.thumbs` 按块
  缓存 `Rc<SheetPreviewData>`，块快照变了才重建；没有 `SheetState`/输入处理器），块高
  260px、圆角描边；悬停显示“编辑”按钮，单击缩略图或按钮调 `open_sheet`；slash 插入
  “电子表格”后直接打开编辑视图。
  - 编辑态：`SheetUi.open: Option<OpenSheet{ id, state: Entity<SheetState>, synced, _sub }>`，
    `open_sheet` 用块快照建 `SheetState::with_sheet`，订阅 `SheetEvent::Changed` 写回
    `Core::set_sheet(id, snap, saved_once)`（首次 `join=false` 一步撤销，后续 `join=true`
    并入同一步）；`render_whole` 里 `if self.sheet_open() { return self.sheet_el(window, cx) }`
    整页换成可编辑 `leaf_sheet::Sheet`（toolbar/formula bar/scrollbars/context menu 开，
    images/lightbox 关），**没有额外的顶栏**；退出仿画板：leaf-sheet 新增
    `SheetEvent::Close`，Esc 时先取消编辑/弹层/多选，什么都没得取消才 emit `Close`，
    编辑器收到后 `close_sheet` 写回并还焦点给文档（`close_sheet` 也公开给宿主调用）。
    编辑态面包屑由应用层（`sheet_el`）构造——`document_crumb(文档标题)`（点击
    `close_sheet`）+ `chevron-right` + `电子表格`——通过 leaf-sheet 已有的
    `Sheet::header(impl IntoElement)` 插槽放进 sheet toolbar 左侧；组件只提供插槽，
    不感知宿主文档与导航（同原 Quiet.md 里 board 面包屑画在 `Workspace::top_bar`）。
  - `sync_sheet_open` 在文档变化（撤销/重载）时把块快照推回打开的 `SheetState`。
- 插入：slash 菜单新增 `SlashKind::Sheet`（“电子表格”，图标 table，颜色 teal，可从
  “表格与画板”平铺组找到），插入空 `SheetBlock` 并把焦点交给新表格。
- `embed::init` 现在先调用 `gpui_kit::init(cx)`（leaf-sheet 的组件主题/输入依赖它），
  `bind_keys` 里注册 `leaf_sheet::bind_keys(cx)`（`LeafSheet` 键上下文）。

## 行内标签 `#python` 的虚线 chip 样式

- 上游已有 `#标签` 语义：`fdl_core::props::tag_spans` 识别（`#` 在行首/空格/中文标点后，
  含字母，排除 `#fff` 等颜色），`Document::tags()` 收集，点击发 `Search("tag:…")`；
  文本颜色本来就设为 `Theme::link()`（`rich_text/text.rs::build_runs`）。
- 本次把 `#标签` 画成虚线边框的 chip（不加底色）：`rich_text/text.rs` 新增
  `tag_ranges` / `tag_edge`（与 inline code 的 `code_ranges` / `code_edge` 对称），
  排版时在标签两端补 `TAG_PAD(4) + TAG_GAP(2)` 的宽度并把 `#标签` 纳入自定义
  shaping（与行内代码同一套 `adjust_line` 边距机制），绘制时在代码 chip 之后用
  `quad(..., transparent_black(), px(1.), Theme::link().opacity(0.6), BorderStyle::Dashed)`
  画圆角 4 的虚线框；代码/链接里的 `#` 不画。

## 验证

- `cargo check -p leaf-editor`（leaf workspace，启用 patched GPUI）：通过。
- `cargo check -p leaf-editor --tests`：通过。
- `cargo check --workspace`：leaf 全部成员（tables / note / board / reminder / calendar /
  leaf-sheet / leaf-editor）在 patched GPUI 下通过。
- `cargo run -p leaf-editor --example host`：示例宿主窗口正常运行。

  （全量 1726 个单元测试可编译）。

## 升级上游

按同样步骤：用上游新版本 `src/` 覆盖保留模块 → 重新用 `mod` 可达集剪枝 →
更新 stub 接缝 → 同步 `src/fdl_core` 并重跑 `crate::` 路径改写 → 检查
`embed.rs` 与新 `Editor` / `EditorEvent` / `model` 字段 → 更新 workspace 的 `vendor/gpui` 与
`Cargo.toml` 的 patch。
