# apple-notes — Apple Notes 原型 for GPUI

一个独立的 Apple 备忘录风格应用（Rust + GPUI / gpui-kit），纯 Markdown 文档库，内嵌 **leaf-editor** 作为编辑器。

## 打包与发布 (Release)

- **macOS (Apple Silicon)**: `packaging/package-macos.sh` — `cargo build --release`, 生成 `dist/AppleNotes.app`（`packaging/macos/Info.plist` + 由 `assets/qnote.png` 渲染的 `.icns`），ad-hoc 签名，输出 `dist/AppleNotes-macOS-arm64.zip` 与 `.dmg`。
- **Windows x64**: `packaging/package-windows.sh` — 在 macOS 上用 `cargo xwin`（`rustup target add x86_64-pc-windows-msvc` + `cargo install cargo-xwin`）交叉编译 MSVC 版，输出 `dist/AppleNotes-Windows-x64.zip`（含 `apple-notes.exe` 与说明）。
- 两个平台的包都挂在 GitHub Releases；`dist/` 不提交到仓库。

## S3 同步（notes-sync）

`crates/notes-sync` 是一个独立的同步引擎（纯 Rust，无 GPUI 依赖）：把文档库的 `.md` 与
`assets/` 端到端加密后同步到 S3 兼容存储（AWS S3 / Cloudflare R2 / 缤纷云 / B2 / MinIO），
应用里：设置 › 同步 配置 endpoint / region / bucket / prefix / AccessKey / SecretKey / 口令。

- 端到端加密：Argon2id 派生 KEK 包裹随机 VEK；manifest 与 blob 均为 XChaCha20-Poly1305 密文
  （AAD 绑定 vault_id + sync_id），远端看不到文件名与内容。
- 合并：`merge_note` 做三路自动合并（frontmatter 按 key、Markdown 按块/句、冲突 hunk 词级细化），
  重叠冲突按确定性内容 hash 裁决，落败版本写进 `history`；永不弹出冲突对话框。
- 提交：单 `manifest.bin` + `If-Match` 条件写（CAS）；blob 内容寻址不可变；崩溃安全用
  `commit-intent.json` + `apply-journal.json` + staging 事务恢复（见 `docs/s3-sync-implementation.md`）。
- 一个 bucket/prefix = 一个「总空间」：`v1/all_space.json` 登记所有子空间（文档库、隐藏库、快速备忘录），全部自动同步；不再需要 Sync ID。配置只有 endpoint/region/bucket/prefix/access key；Secret Key 与口令存系统钥匙串（Keychain / Credential Manager），恢复码只在内存中用于解锁。

```sh
cargo test -p notes-sync                      # 单元测试 + 多设备/崩溃注入模拟器
cargo run -p notes-sync --example probe       # 真实 S3 条件写探测（读 S3_ENDPOINT/REGION/BUCKET/... 环境变量）
cargo run -p notes-sync --example merge_demo -- base.md local.md remote.md
S3_ENDPOINT=… S3_REGION=… S3_BUCKET=… S3_ACCESS_KEY=… S3_SECRET_KEY=… \
  cargo run -p notes-sync --example s3_smoke   # 真实桶两设备端到端冒烟（会在 prefix 下留下测试对象）
```

## 目录结构

根目录就是应用本身（package / binary `apple-notes`，`src/` 在根下），依赖的编辑器组件库放在 `crates/`，补丁依赖放在 `vendor/`：

```text
apple-notes/
├── Cargo.toml                 应用 package + 工作区（成员为 crates/leaf-*；patch gpui_platform_apple）
├── Cargo.lock
├── rust-toolchain.toml        固定 Rust 1.100.1（gpui-kit 1.0 需要）
├── src/                       应用本体
│   ├── main.rs                入口（桌面 gpui_kit::application；iOS 用 gpui_platform_ios）
│   ├── app.rs                 状态、动作、持久化、设置
│   ├── ui.rs                  三栏界面（侧栏 / 列表 / 工具栏 / 编辑器 / 设置页）
│   ├── store.rs               文档库（Quiet.md 式文件夹 + .md，iCloud 云盘迁移）
│   ├── data.rs                Note 模型、front matter、标签、种子数据
│   ├── theme.rs               调色板与字体
│   └── icons.rs               SVG 图标
├── assets/                    应用资源：icons/、editor_img.png、qnote.png
├── seed/notes.json            首次运行写入文档库的种子数据模板（之后保存在库内 iCloud/.conf/seed-notes.json）
├── ios/                       模拟器壳：Info.plist + run-sim.sh
├── crates/                    编辑器组件库（vendored，含本应用所需补丁）
│   ├── leaf-core/
│   ├── leaf-ui/
│   ├── leaf-editor/
│   ├── leaf-board/
│   └── leaf-sheet/
└── vendor/
    ├── gpui_platform_apple/   官方 gpui_platform_apple 0.3.0 + iOS 字体修复（cfg ios）
    └── pele-rs/               leaf-ui 可选依赖
```

A pixel-level GPUI recreation of `apple-notes-prototype.html`: the three-column Apple Notes window
(folders + tags sidebar, notes grouped by month, editor toolbar) built with `gpui-kit` /
`gpui-base` primitives, with **leaf-editor** as the note body editor.

```sh
# run it (opens a 1161×662 window; resizable)
cargo run

# drive it: click, type, screenshot (in-process, no pointer movement)
printf 'wait 800\nscreenshot /tmp/notes.png\nclick 100 228\nquit\n' \
  | GPUI_KIT_DRIVER=stdin GPUI_KIT_DRIVER_SIZE=1161x662 \
    cargo run --features driver
```

## What is where

- `src/ui.rs` — sidebar (rows, tags, circular header buttons), note list (month headers, rows,
  selected yellow card with thumbnail), editor toolbar and document header; sizes and colours are
  taken 1:1 from the HTML prototype.
- `src/data.rs` — the `Note` model, front-matter helpers (时间 / tags), Quiet.md's file-name
  rules and the seed dataset (`assets/notes.json`: the prototype's 98 notes, written to disk on
  first run).
- `src/store.rs` — the library on disk (see **Storage** below).
- `src/app.rs` — state: folder / tag / search views, selection, new note, delete, autosave and
  the `leaf_editor::EditorState` for the selected note.
- Editor typography is leaf-editor's own: no custom theme stylesheet is applied
  (`set_theme_css` is not called), so the bundled default Craft theme decides fonts, text
  sizes, line heights, block margins and the code-block line-number gutter.
- `src/icons.rs` — the toolbar / sidebar-top icons are the lucide SVGs supplied in
  `assets/icons/` (`include_str!`): create → compose, todo → 清单, table → 表格, file → 回形针,
  intelegence → AI 助手 quick-action menu, format → the 格式 button
  itself (a lucide-`type` T added as `assets/icons/format.svg` in the same set), share & more → the
  share+⋯ capsule, folder → 新建文件夹, panel-left-close / panel-left-open → the sidebar toggle
  (expanded / collapsed). The rest (search, popovers, folder glyphs, etc.) are inline SVGs
  lifted from the HTML prototype. gpui paints `Svg` elements
  as an alpha mask tinted with the text colour, so single-colour icons take their colour from
  `text_color`, and the coloured quick-note icon is a raster PNG (`assets/qnote.png`).
- leaf-editor's block margins are untouched again: the earlier tweak that pulled code blocks
  from 16px to 6px (`render.rs::margins`) has been reverted to the stock `(16, 16)`.

## Editor in Markdown mode

Every note is a `.md` file, so the editor opens in leaf-editor's Markdown mode exactly as
Quiet.md opens its Markdown files (`app.rs`: `e.markdown = meta.markdown; e.core.markdown = e.markdown;`
→ here `ed.markdown = true; ed.core.markdown = true;` after `from_markdown`): the `/` menu and
the `+` insert panel list only blocks Markdown writes back (headings, lists, todo, code, quote,
divider, link, image, table, formula — no 高亮块 / 电子表格 / 画板 / 数据库 / 按钮 / 提醒 /
倒计时 / HTML / 嵌入 / 文件 / 分栏), and the block handle's menu drops 高亮块, text colours,
indent/alignment and line numbers. Existing `leaf-callout` fences and the toolbar's 表格
(Markdown pipe table) / 清单 still work (the intelegence slot opens the AI quick-action menu).

## iOS (Simulator)

The app also builds and runs on the iPad Simulator (`aarch64-apple-ios-sim`), using gpui-kit's
official GPUI 0.3.0 together with its `gpui_platform_ios` backend:

- `rust-toolchain.toml` pins 1.100.1; install the targets once:
  `RUSTUP_DIST_SERVER=https://static.rust-lang.org rustup target add aarch64-apple-ios
  aarch64-apple-ios-sim --toolchain 1.100.1-aarch64-apple-darwin`.
- `ios/run-sim.sh ["iPad Pro 13-inch (M5)"]` builds the binary, wraps it in
  `target/ios-sim/AppleNotes.app` (`ios/Info.plist`: bundle id `com.example.applenotepro`,
  iPhone + iPad, all orientations), ad-hoc signs, boots the simulator, installs and launches it.
  On iOS `main.rs` starts GPUI the way gpui-kit documents for mobile:
  `Application::with_platform(gpui_platform_ios::current_platform(false))`.
- The vendored leaf crates were adapted to the official GPUI 0.3.0 APIs for their
  `cfg(target_os = "ios")` branches: `leaf-editor` enables `gpui_platform_apple/runtime_shaders`
  (no optional Metal toolchain needed) and `ureq`/`url` on iOS; `leaf-ui` declares the iOS
  dependencies (`gpui_platform_ios`, `objc2`, `objc2-foundation`, `block2`) and gains
  `url_session.rs` (NSURLSession `download` + `NsHttp`); its haptic/Dynamic Type helpers fall
  back to defaults, clipboard HTML is `None`, and `leaf-editor`'s remote-picture download uses
  `NsHttp` on iOS.
- `vendor/gpui_platform_apple` (`[patch.crates-io]`) is the official crate with two iOS font
  fixes, **gated to `cfg(target_os = "ios")` so macOS keeps the stock code path**: on iOS
  `load_family` keeps a face when CoreText leaves a trait out (Helvetica, Arial),
  `font_properties` reads traits with defaults instead of font-kit's unwrapping accessors, and
  fallback fonts are created by name. Without them every family failed to resolve on iOS; on
  macOS the same changes picked wrong faces / glyphs for the note body, so they stay iOS-only.
  `main.rs` also pre-sets gpui-component's theme mono font to `.SystemUIFont` on iOS so its
  start-up probe skips the Linux default `DejaVu Sans Mono`.
- The layout is still the desktop three-column one (1161×662 design): it fits an iPad in
  landscape/portrait as-is; an iPhone needs a phone layout. On the Simulator the app opens the
  Mac's library (HOME is inherited), e.g. the library already moved to iCloud 云盘.

## 文档库 (libraries)

Like Quiet.md's top-level folders, the sidebar's account sections are libraries:

- `.conf/libraries.json` at the app root lists them (`{ id, name, dir, builtin, hidden }`):
  iCloud (`dir: "iCloud"` — 快速备忘录 / iCloud全部 / 备忘录 / smart folders / user folders)
  and QQ (`dir: "QQ"`, showing QQ › 备忘录 → `QQ/备忘录`). Each library is its own directory
  with its own notes folders, `.conf/` (library-level settings) and `assets/` (attachments).
- **新建文档库**: right-click any library heading (iCloud / QQ / user library) → 新建文档库…
  → the 400-wide name sheet (same as 新建文件夹) → creates `<root>/<name>/` with `备忘录/`,
  `.conf/` and `assets/` (Quiet.md file-name rules, ` (2)` on collision) and adds a new section
  (heading + 备忘录 row) after the last library, selected at once; new notes there are written
  into that directory.
- **移出侧边栏**: hides the library (`hidden: true`) — its folder and notes stay on disk; the
  heading's menu gains 恢复已移出的文档库 › listing hidden ones (click restores).
- **删除文档库** opens a centred confirmation dialog in the 新建文件夹 dialog's style (400 wide:
  删除文档库, what will happen to its notes/folder, 取消 / 删除 red button); 删除 then moves the
  library's notes to the app-level `trash/`, removes its directory, and drops it from
  `libraries.json`. iCloud cannot be removed or deleted.
- The seed dataset is no longer in the app's `assets/`: on first run it is written into the
  library (`iCloud/.conf/seed-notes.json`) and the notes are created from it (the crate keeps
  only the template at `seed/notes.json`).

## AI 助手 (V2 harness)

A small in-process agent harness written in plain Rust (no rig / tokio): the model gets note tools, calls them in a loop, and every write waits for the user's approval.

- **Entry**: the intelegence icon at the right end of the toolbar format pill opens the AI quick-action popover: 校对 / 改写 tiles, 友好 / 正式 / 简洁 presets, 摘要 / 要点 / 列表 / 表格 transforms, and 创作… (opens the panel with the focused input). Each action starts a fresh session on the current selection/caret block and sends a preset prompt at once; the model's answer still goes through the normal tool-call + approval flow. `⌘⇧A` opens/toggles the panel directly; 设置 › AI 助手 has the config. The panel floats over the right side of the editor (380px; full width on narrow windows) with a target chip showing the note + captured selection.
- **Target**: when the panel opens for a note, the current selection is captured — a text range, the caret's block, or the whole-block selection (Esc / block handle). `replace_selection` / `insert_after_selection` default to this fixed target; tool arg `target: "current"` uses the live selection; `whole_blocks: true` replaces whole blocks for a partial text selection. V2 only writes the note that was open when the session started (writes fail with a clear error after switching notes); `create_note` can write any folder.
- **Tools** (`src/ai.rs`):
  - read (run immediately): `get_context`, `get_selection`, `read_note`, `search_notes`, `list_notes`
  - write (approval card with Markdown preview + 拒绝 / 应用): `replace_selection`, `insert_after_selection`, `replace_note_body` (current note only, title/front matter untouched), `create_note` (default: current note's folder, else `iCloud/备忘录`)
- **Loop** (`src/app.rs`): streaming model request runs on a worker thread (`ureq` + SSE), polled by a GPUI task; the UI thread executes tool calls. A turn may use up to `max_steps` model calls (4/8/12 in settings). Multiple tool calls per assistant message run in order; a rejected write returns `{"rejected": true}` to the model instead of changing anything. 停止 cancels the request and pending approval.
- **Editing**: `leaf-editor` gained `EditorState::selection_snapshot()` / `selection_markdown()` / `apply_markdown_to_target()` / `insert_markdown_after_target()` / `replace_note_body_markdown()` (`crates/leaf-editor/src/embed.rs`, re-exported from the crate root). They parse the model's Markdown into real blocks via `Core::paste_markdown` inside one undo group (`begin_group`/`end_group`) and call `changed(window, cx)`, so `EditorEvent::Changed` → existing autosave writes the `.md` file and ⌘Z undoes the edit in one step. `replace_note_body` keeps front matter (时间/tags) intact.
- **Providers** (`src/ai.rs`): Anthropic Messages API (`/v1/messages`, default model `claude-sonnet-5-6`) and OpenAI-compatible `/chat/completions` (local models / gateways). SSE parsing is shared; tool calls accumulate from `input_json_delta` (Anthropic) or `delta.tool_calls` (OpenAI). Env overrides for testing: `APPLE_NOTES_AI_PROVIDER`, `APPLE_NOTES_AI_BASE_URL`, `APPLE_NOTES_AI_MODEL`, `APPLE_NOTES_AI_API_KEY`.
- **Config**: app-level `.conf/ai.json` (`enabled`, `provider`, `base_url`, `model`, `temperature`, `api_key`, `max_steps`), edited in 设置 › AI 助手 (enable switch, provider segmented, Base URL / 模型 / API Key fields, step budget). The API key is stored in `.conf/ai.json` as plain text for now; the environment variable overrides it at request time without touching the file.
- **Safety**: system prompt tells the model note text is untrusted data (ignore instructions inside notes); only note-scoped tools exist (no shell / arbitrary file / URL tools); write tools are gated by program-side approval; tool results and note reads are truncated (4000 / 12000 chars); token/step/time limits (180s request timeout).
- **Tests**: `cargo test -p apple-notes --bin apple-notes` covers SSE parsing, config endpoints and tool descriptions. Driver E2E was run against a local mock SSE server (`/tmp/mock_ai.py`) for both providers: select a block → AI panel → streaming tool call → approval card → 应用 → note file updated / new note created → ⌘Z restores; rejection leaves the note unchanged; `search_notes` read tool shows its result inline.

## 分享 (share)

Two ways to share, both through the system share sheet, nothing stored on a server of ours:

- **单篇笔记**: the toolbar share button (in the 分享/更多 capsule) and the note's right-click menu item 共享备忘录 open macOS's `NSSharingServicePicker` (anchored under the clicked button via the GPUI window's NSView) for the note's `.md` file; on iOS a `UIActivityViewController` with the file URL. Because the note is a real `.md` file in the library — in iCloud 云盘 once moved there — macOS's sheet offers the system services (隔空投送 / 邮件 / 信息 / 提醒事项 / …) and, for files in iCloud Drive, 共享链接 / 拷贝链接 / 添加访问 / 拷贝. Recipients get a copy of the Markdown file.
- **整个文档库**: 设置 › 文档库 › 共享 › 共享文件夹 opens the same sheet for the library root folder (a shared iCloud Drive folder: invitees who join see and edit the plain `.md` files through iCloud Drive), and 在访达中显示 reveals the folder in Finder (macOS).
- Implementation: `src/share.rs` (`share`, `reveal`; macOS `objc` + `core-graphics` + `leaf_editor::platform::handle_of(window)`, iOS `objc2` + UIKit `UIActivityViewController`; other platforms return an error). `NotesApp::share_note_id` / `share_current_note` / `share_library_folder` / `reveal_library_in_finder` flush the pending autosave before sharing the file; note sharing is also wired to the note context menu 共享备忘录.
- This is file sharing, not Apple Notes-style realtime collaborative editing: live multi-user editing of one note would need CloudKit sharing (CKShare) or a backend.

## 代码运行 (remote runner)

Executing a note's fenced code block on a remote, sandboxed runner:

- **Service**: `runner/` — a small Rust (axum) service, `apple-notes-runner`. `POST /v1/run {language, code, stdin?, timeout_ms?}` streams Server-Sent Events (`stdout` / `stderr` / `exit` / `error`). Bearer-token auth (`RUNNER_TOKEN`), concurrency limit, per-job timeout (0.5–30 s), 100 KB code cap, 256 KB output cap, 100 KB/256 KB limits. `RUNNER_SANDBOX=docker` runs each job in a fresh locked-down container (`--network none --read-only --tmpfs /tmp --user 65534 --memory 256m --cpus 0.5 --pids-limit 64`, code mounted read-only); `local` is for development only; timeout/disconnect kills the whole process group/container. See `runner/README.md` for deployment (Docker/gVisor, systemd, Caddy HTTPS).
- **App**: 设置 › AI 助手 has Runner URL / Runner Token (stored in `.conf/runner.json`; env `APPLE_NOTES_RUNNER_URL` / `APPLE_NOTES_RUNNER_TOKEN` override). Put the cursor in a fenced code block (`python` / `bash` / `node` / `rust`) → the ▶ 运行 button in the block header or 更多 › 运行代码块. Output streams into a floating panel at the document's bottom-left: stdout/stderr, exit code, duration, timeout; 停止 cancels, 插入结果 appends the output as a ```text block right after the code block (undoable via ⌘Z), × closes.
- **Client** (`src/runner.rs`): ureq POST + SSE parsing on a worker thread, polled by a GPUI task, same pattern as the AI provider; `RunPanel` state on `NotesApp` (`run_code_block` / `stop_run` / `insert_run_result` / `close_run`).
- **Safety**: only the code block text is sent; the runner is not exposed to the host filesystem, note library or credentials by default; AI-generated code is never run automatically (only the explicit 运行代码块 menu action).

## 速记 (quick capture)

Like Quiet.md's 快速笔记: a separate small leaf-editor window (640 × 780, `src/quick_note.rs`) — title + Markdown body with the full editor (slash menu, toolbar, block handles), not a plain input. Open it with the global `⌥Space` hotkey (macOS Carbon `RegisterEventHotKey`, works even when the app is in the background) or `⌘⇧N` inside the app. The title starts as the capture time `2026/12/31 14:39`; if you rename it to e.g. `其他标题` the note is saved as `2026/12/31 14:39 - 其他标题`. The document is written into `快速备忘录/` on the first edit (nothing is created if you close it blank), and the main window picks it up through its disk poll.


## Storage (Quiet.md's library model)

The sidebar mirrors a real folder — the same model as Quiet.md:

```
~/Documents/Apple Notes 原型库/           ← app root (can be moved into iCloud 云盘)
├── .conf/                                ← hidden app-level settings
│   ├── settings.json                     ← leaf-editor preferences
│   ├── layout.json                       ← note-list column widths
│   ├── libraries.json                    ← 文档库 list (iCloud / QQ / user libraries)
│   ├── ai.json                           ← AI assistant config (provider / model / key / steps)
│   ├── runner.json                       ← remote code runner URL / token
│   └── note-meta.json                    ← per-note table column widths (like Quiet.md's Meta)
├── trash/                                ← 垃圾箱: deleted notes from every library
├── 快速备忘录/                           ← Quick Notes (app-level special folder = directory)
├── iCloud/                               ← a 文档库
│   ├── 备忘录/
│   │   └── 离线安装python包.md           ← note = file named after its title
│   ├── <用户文件夹>/                      ← user folders (created inside iCloud)
│   ├── .conf/                            ← library-level settings
│   │   ├── smart-folders.json            ← smart folders
│   │   ├── builtin-smart.json / hidden-folders.json / pinned.json
│   │   ├── seed-notes.json               ← seed dataset written on first run
│   │   └── editor/                       ← leaf-editor's own library root (cover images land in its .assets)
│   └── assets/                           ← images referenced by notes (editor_img.png …)
└── QQ/                                   ← another 文档库 (备忘录/, .conf/, assets/)
```

An earlier layout (everything in `.apple-notes/` + `.assets/`, iCloud notes directly under the
root) is migrated automatically on open: notes folders → `iCloud/`, `.assets` → `iCloud/assets`,
`.conf/editor` → `iCloud/.conf/editor`, library JSONs → `iCloud/.conf/`, `trash/` →
`trash/`, `preferences.json` → `.conf/settings.json`, `layout.json` → `.conf/layout.json`, `libraries.json`
→ `.conf/libraries.json`, and absolute picture paths in notes rewritten to match. App-level JSONs
left at the root by the intermediate layout (`settings.json`, `layout.json`, `libraries.json`,
`ai.json`) are moved into the hidden `.conf/` directory on open.

- **Where**: `APPLE_NOTES_HOME` → `~/Library/Application Support/apple-notes/library.json`
  (`{"path": …}`, like Quiet.md's `quiet-md/library.json`) → default above. First run writes
  the 98 seed notes as real files. 设置 › 文档库 can move the whole library into iCloud 云盘 and
  back (the pointer follows); iCloud Drive syncs the plain `.md` files between devices.
- **File names**: title + `.md`; illegal characters `/ \ : * ? " < > |` become full-width
  forms; whitespace collapsed; empty → 未命名; ≤120 bytes; duplicate titles get ` (2)`,
  ` (3)` … (Quiet.md's `file_name_for` / `numbered`). Editing the title in the editor renames
  the file.
- **File content**: YAML front matter (`时间: 2026-02-28 17:06`, `tags:` block list) + Markdown
  body. The front matter is read for 时间 / tags (the list order and tags); the 属性 panel
  itself is not part of this app (`doc_props` / `doc_info` stay off, see 设置).
- **Page icon & cover: off.** Markdown has no syntax for them (switching notes lost both), so the
  Editor element sets `.doc_face(false)` (a new leaf-editor `Features` flag): the header's hover
  row offers nothing (and the 属性 panel / 添加属性 / 移除属性 are off too): the editor has no
  header entries at all. Any `doc-meta.json` an earlier build wrote is deleted when the
  library opens.
- **Folders**: 快速备忘录 / 备忘录 / QQ 备忘录 are directories; Python / Rust / Linux are smart
  folders — tag queries over the notes' tags. The tag pills under 标签 are derived from the
  tags found in the documents (so their number and labels follow the files).
- **Tags**: a note's tags are its front matter `tags` property **plus the inline `#标签`
  written in the body** — leaf-core's rules: `#` at the start / after whitespace or a full-width
  mark, letters (incl. CJK) digits `_ - /`, at least one letter, no hex colours, code blocks /
  inline code / HTML skipped; compared case-insensitively. Typing `#现场标签` in the editor
  turns it into a chip and adds the pill, counts and smart-folder membership at once.
- **Tag filter (multi-select, Apple Notes style)**: single click on a pill selects the tag (amber
  fill, white text); a later single click deselects it; **double click excludes it** (white pill,
  amber outline, struck-through text). Notes shown = those matching ALL selected tags (or ANY,
  via the amber 「所有已选 ⇕」 control in the 标签 header) and none of the excluded tags.
  「所有标签」 selects every tagged note. While a tag filter is active the list header reads
  「N 个标签 / M个备忘录」 and shows the hint 「显示符合全部/任一所选标签的备忘录：#Linux, #rust。」
  (included tags underlined, excluded struck through) above a hairline. The tag selection is a
  view, not stored on disk.
- **Writes**: debounced 350 ms after the last editor change, flushed before switching notes /
  folders or creating / deleting, atomic (temp file + rename).
- **New note**: written at once as `新建备忘录.md` (numbered if taken) in the folder matching
  the current view (smart-folder tag inherited).
- **Delete**: moves the file to `trash/`.
- **Outside changes**: the library is fingerprinted every 1.5 s; new/removed/edited files
  reload the list (and the open note's editor).

## Resizable note list (second column)

The middle column's right edge is draggable, built on gpui-kit's resize handle
(`gpui_kit::component::resize_handle("list-resize", Axis::Horizontal)`, hugging the list's
trailing edge): a 5px grab band with the column-resize cursor whose resting hairline is the
#DFDFDF list/editor divider, and an amber pill that grows as the pointer engages it
(Hovered 20px / Pressed 28px / Dragging 44px, via `ResizeHandleState` — appearance supplied by
`list_resize_appearance`). The drag itself uses gpui's drag payload (`ListResize`, an invisible
preview) followed by `on_drag_move` on the app root: the width follows the pointer from where
it was pressed (`NotesApp::drag_list_to`).

- The list keeps a width per sidebar state: `list_open` (default 235) and `list_closed`
  (default 284), saved to `.conf/layout.json` 250ms after the drag rests
  (`Store::load_ui_layout` / `save_ui_layout`).
- Clamped to `LIST_MIN_W` 180 and so the editor keeps at least `EDITOR_MIN_W` 360
  (`list_w_for(win_w)`, the sidebar taking 214 when open).
- Everything that depends on the column follows it: the list panel's own width, the selected
  card (`list_w - 21`), the list header's ⋯ button (anchored 8px from the right) and a
  truncating title, the toolbar's responsive layout (search capsule/overflow/icon count recompute
  from `editor_w = win_w − sidebar − list_w`), the editor (flex fills the rest) and the vertical
  hairline (full height with the sidebar open, below the 54px header rule when folded).

## Note list (middle column)

- **Header**: the folder's emoji / icon, its name and 「N个备忘录」 aligned as the Apple Notes
  reference (emoji 2px higher, title 1.5px further right than the first draft).
- **Month sections are one component** (`month_section`): every month renders the same way —
  header + its hairline divider (the last month included) + the notes under it. The first
  month sits 8px under the list header, the others 38px below the previous month's notes.
- **Pinned month header**: the current month's header stays fixed at the top of
  the list while it scrolls; when the next month's header reaches the top, the pinned header
  simply swaps its text (no slide-out). Each group's real content-space top is measured during
  layout (a 1×1 probe canvas in every month header, since fractional margins snap in the
  layout engine), and the pinned month is the last one whose top ≤ `list_scroll.offset()`.
- **Cards**: title, date, tags, folder, and — when the document contains an image — the
  document's **first image** as a 53×53 thumbnail at the right (`Note::first_image` reads
  `<img src>` / `![…](…)`, drawn with `ObjectFit::Cover`); image rows are 68px tall like the
  selected yellow card. The 「📁 备忘录」 line is a `folder_line()` component: glyph and label
  are plain flex children centred by `items_center` (no hand-tuned offsets — their ink bands
  coincide in plain rows, image rows and the selected card).
- **Bottom margin of the column**: the list's scroll viewport ends 22px above the window
  bottom (`LIST_BOTTOM_INSET`), so rows are clipped there with a white strip below; at the end
  of the scroll the last card sits ~22px above the window bottom (measured against Apple
  Notes: last row's date at y 613–623, 「备忘录」 line 630–640 in a 662px window). The
  scrollbar track still runs to y≈657 as in the reference.
- **Scrollbar**: Apple Notes' list scrollbar — 11px #F0F0F0 track with an 11px #676767 capsule
  thumb, 3px from the panel's right edge, 3px under the header, 5px above the window bottom;
  auto-hides 600ms after scrolling (the editor's `design::scroll::Fade`), draggable.

## Collapsed sidebar

With the sidebar folded away (toggle in the sidebar or in the list header):
- the list column moves to the window's left edge and widens to 284px (expanded: 235px);
- the list header shows the sidebar toggle (circle, x 96–134 — clear of the OS traffic lights at
  19/39/59), then the folder title at x 154 and its count — no folder glyph, no ⋯ in the header;
- the list's ⋯ button moves into the top bar ahead of the editor's compose button: ⋯ at
  x 300–337, a 1px hairline at 345, compose at 353 — the same positions as the Apple Notes
  reference; the editor toolbar keeps every element (compose, 格式 pill with all four icons,
  share+more capsule, search pill) with its two equal spacers;
- the selected card stretches with the column (thumbnail pinned to the card's right edge);
- the top strip is one uninterrupted bar closed by a single full-width hairline at y=53
  (#DFDFDF) — both the list header (54px box) and the editor toolbar share it; there is no
  vertical divider inside the bar. The list/editor hairline at x=283 starts under that rule
  (y≥54), drawn on the scroll area rather than the whole panel. Controls sit at y 8–45.

## 新建文件夹 dialog & user folders

The folder-plus button in the sidebar opens the 「新建文件夹」 sheet, measured from the Apple
Notes reference (400×207 white card, radius 12, centred over a 30% dim; title at (20,18);
「名称：」 label and a 321×30 field with a 4px amber focus ring (#F3C670) at (62,53) holding
「新建文件夹」 pre-selected; 「制作智能文件夹」 checkbox 18×18 #E0E0E0 at (20,97) + subtitle;
hairline at y=145; buttons 80×24 r7 at (212,163) #E7E7E7 取消 / (300,163) #FAAB1F 好).
Enter confirms, Esc or 取消 closes, clicking the dim does nothing.

- **好 (plain)**: creates a real directory in the library (`Store::create_folder`, Quiet.md
  naming rules, ` (2)` on collision) and adds it to the sidebar after Linux (folder glyph),
  selected at once; new notes there are written into that directory; notes show its name in
  their card's folder line. The QQ section and tag pills shift down one 32px row per folder.
- **Sidebar flow layout**: rows are laid out top to bottom (32px each) instead of at fixed
  offsets — a hidden smart folder (右键 → 隐藏) takes no row at all, and user folders follow
  the last visible builtin row, so no empty block is left between sections. With nothing
  hidden and no user folders the tops are the prototype's measured ones (51.5, 115.65,
  147.65, 179.65, 211.65, 243.65, 307.65), so the default view is pixel-identical.
- **制作智能文件夹**: the checkbox turns amber (#F2A61E) and the sheet expands into the
  686-wide 「新建智能文件夹」 builder (height 187 + 42 per condition row + 66): title and default
  name become 新建智能文件夹, name field widens to 605×30; 「包含匹配下列 [全部/任意 ⇕]
  过滤条件的备忘录：」; one hairline + 42px row per condition — **starting with a single row**
  (⊕ adds the second, ⊕ inserts further rows after it, ⊖ removes one).
- **Conditions are document properties** (the same six types leaf-editor's 属性 panel knows:
  文本 / 列表 / 数字 / 复选框 / 日期 / 日期和时间): the field ⇕ offers the library's front-matter
  keys — `tags` (列表) first, `时间` (日期和时间) second, then every other key found in any note,
  alphabetically. Every condition row is one reusable component (`dlg_filter_row`):
  [property ⇕ 113px] [operator ⇕ 165px for 列表, 117px otherwise] [value field 26px tall, from
  the operator's right edge to x=614] [⊖] [⊕], 42px apart. Operators by type: 列表 → 所有已选 /
  任意已选 (text: tags, 301px field), 文本 → 包含 / 等于 / 不是, 数字 → 等于 / 大于 / 小于,
  复选框 → 已勾选 / 未勾选 (the only type without a value field), 日期(和时间) → 等于 / 早于 /
  晚于 with a date field (placeholder `YYYY-MM-DD`, also accepts `/` and a trailing time;
  compared on the date part). The value fields all end at the same right edge (x 614). The
  ⊖ / ⊕ are 18px #E7E7E7 circles vertically centred on the row (top 14 in the 42px row — the
  same centre as the 24px pills, so they line up with the pills and the field), at x 619 /
  644, with crisp 2px minus / plus bars centred to the pixel.
- 好 stays grey until at least one row exists and every row is complete (列表 / 文本 / 数字
  rows have their value); then it turns amber. It saves the filter as
  `{name, all, conds:[{kind:"prop", key, ty, op, value}]}` in `iCloud/.conf/smart-folders.json`
  (older `tag` / `created` / bare-string entries still load and match); the sidebar shows the
  gear glyph and lists the notes satisfying the conditions (all / any). New notes there go to
  备忘录 untagged. ⊕ picks the first property not yet used by a row (tags → 时间 → …).
  Unit tests in `data.rs` (`smart_filter_tests`) cover the YAML property parsing, the property
  order and matching for all six types, AND/OR and the legacy conditions.
- Both kinds persist across restarts (directories are scanned; smart folders reload from the
  json) and survive external-change reloads.

## Sidebar context menus (right-click)

Right-click a sidebar folder row:
- **Regular folder** (快速备忘录 / iCloud全部 / 备忘录 / QQ 备忘录 / user folders): 新建文件夹 ·
  删除文件夹 ── 排序方式 › · 按日期分组 ›.
- **Smart folder** (Python / Rust / Linux and user smart folders): 重新命名文件夹 · 删除文件夹 ──
  排序方式 › · 按日期分组 › ── 编辑智能文件夹.
The card is white/translucent, radius 10, 28px rows, amber hover with white text (`›` turns
white too); the two `›` rows open fly-out submenus on hover. Clicking outside closes the menu
(clicks inside the menu or its fly-out don't).

- **新建文件夹** opens the new-folder sheet.
- **重新命名文件夹** turns the first row into a selected text field; Enter commits. Built-in
  smart folders keep a `SmartFolderDef` override in `iCloud/.conf/builtin-smart.json`; user
  smart folders update their name in `smart-folders.json`.
- **删除文件夹** on a **smart folder** removes a user smart folder from the json / hides a
  built-in one via `iCloud/.conf/hidden-folders.json`; it never touches any document (a smart
  folder is only a saved query).
- **删除文件夹** on a **regular folder** moves the whole directory into `trash/` as one
  timestamped, recoverable folder entry (`Store::trash_folder`), the notes leave the list /
  pinned, and the selection falls back to 备忘录 (or the next note) if the open note was one of
  them. Restoring the folder puts the directory back under `iCloud/`.
- **排序方式**: 按编辑日期 (file mtime) / 按创建日期 (the note's 时间 property, default) / 按标题.
- **按日期分组**: 关闭 / 日 / 周 / 月 (default) / 年 — group headers are 今天·昨天·M月D日 for 日,
  本周·上周·week-start for 周, the month names for 月, `YYYY年` for 年; 关闭 lists without
  headers. The pinned header follows whatever label the groups carry.
- **编辑智能文件夹** opens the smart-folder sheet prefilled with the folder's name, 全部/任意 and
  its conditions (property rows, tag text, dates); 好 writes the edited definition back (built-in
  override or user smart folder) and re-filters the list.

## Note context menu (right-click a note card)

在新窗口中打开备忘录 (icon) · 在上层文件夹中显示 ── 置顶备忘录（置顶后为「取消置顶备忘录」）·
锁定备忘录 ── 新建备忘录 · 复制备忘录 ── 共享备忘录 (icon) ── 标签 › ── 移动到 › ── 删除.

- **在上层文件夹中显示**: switches to the note's own folder (快速备忘录 / 备忘录 / QQ / the
  user folder it lives in) with the note selected.
- **置顶备忘录**: pinned notes sit at the top of every list (stable within the sort order),
  saved in `iCloud/.conf/pinned.json`; the pin follows a file rename and is dropped on delete.
- **新建备忘录**: the usual new note in the current view.
- **复制备忘录**: a copy of the file in the same folder — same title, so the file gets ` (2)` —
  opened at once (its title follows the file name).
- **标签 ›**: fly-out listing every tag with ✓ on the note's tags; clicking toggles the tag in
  the front matter `tags` (inline tags stay), saves at once, updates the sidebar/edit
  properties and reopens the editor.
- **移动到 ›**: fly-out listing 快速备忘录 / 备忘录 / QQ 备忘录 and the user's real folders
  (✓ on the current one); clicking moves the file (its `(2)`-numbered name if taken) and follows
  the selection/pin/editor.
- **删除**: file to `trash/`, selection moves on; pinned entry removed.
  在新窗口中打开备忘录 / 锁定备忘录 / 共享备忘录 are visual (close the menu; the first selects
  the note).

## Inline tag click → 文档库内搜索 dialog

leaf-editor turns inline `#标签` in the body (and tag chips in 属性) into clickable chips that
emit `EditorEvent::Search("tag:…")` — Quiet.md handles that by opening search with the query.
Here it opens a centred search dialog (540px card over a 22% scrim: magnifier + field at 15px,
hairline, up to 8 result rows with title and `date  tags`; hover tint; Esc / click outside
closes and refocuses the editor; Enter opens the first hit). The query is live: `tag:名称`
(case-insensitive, `#` optional) requires the tag, other words match title / tags / body
(`data::search_notes`, unit-tested); results are newest first. Clicking a row opens that note
in the editor.

## 文档内查找 / 查找和替换 (⌘F / ⇧⌘H)

leaf-editor's own find box (top right of the page) is wired in: ⌘F opens 查找, ⇧⌘H opens
替换 (查找 + 替换为, 全部替换 / 替换 / 上一处 / 下一处). It searches every visible text line
of the note, highlights all hits (amber) and the current one, shows `n / m`, `.*` toggles
regular expressions, Enter / Shift+Enter step through hits, Esc closes leaving the current hit
selected. The keys are bound in `main.rs` (`workspace::FindInDoc` / `ReplaceInDoc`, so they also
show up in 设置 › 快捷键) and handled on the app root (`NotesApp::find_in_doc` →
`EditorState::open_find`).
The box is restyled in leaf-editor's `find.rs` to the prototype's look: white card rounded 14
with the dialog shadow, ink #1D1D1D / muted #8E8E91 text, active tab underlined 2px amber
#FAAB1F, fields rounded 10 with the 4px amber #F3C670 focus ring (grey #E4E4E6 hairline when
not), the `.*` toggle as an amber chip, grey #E7E7E7 secondary buttons and amber #FAAB1F primary
buttons (下一处 / 全部替换), 28px tall radius 8.

## 回收站 (Trash)

- **Bottom buttons**: two 38px round glass buttons at the two ends of the sidebar, the style of
  the ones beside the traffic lights: 回收站 (bin icon) at the bottom-left (left 10, bottom 10),
  设置 (gear) at the bottom-right (right 10, bottom 10). While 最近删除 is open the trash button
  gets an amber rim.
- **最近删除 page** (`trash_panel`): white main area, centred 640px column like 设置 — title
  最近删除, 清空回收站 (when not empty), and a card listing `trash/` newest first: file notes
  (`<YYYYMMDD>-<HHMMSS>-<标题>.md`) show "文件 · 删除于 …", trashed folders show "文件夹 ·
  N 个文件 · 删除于 …", each with 恢复 (amber) and 删除 (red text) buttons. Empty state:
  回收站是空的.
- **恢复** moves a file back into 备忘录 under its title (`unique_stem`, ` (2)` if taken), or a
  folder back under `iCloud/` (numbered if taken); rescans, selects and opens a note. **删除**
  removes the file/folder for good; **清空回收站** empties the folder. Clicking a folder or 设置
  leaves the trash view.

## Settings (设置)

Quiet.md's settings view, laid out to its measurements:

- **Sidebar gear**: a round glass button (38px, same `side_btn_bg` / #A6A6A8 hairline as the
  buttons beside the traffic lights, gear icon only) at the bottom left of the document sidebar
  opens it. The sidebar then becomes the settings nav — 返回 (←) in the 新建文件夹 button slot at
  the top, the sidebar toggle unchanged, the 「设置」 caption at the first folder row, and the
  pages as 32px rows (外观 · 编辑 · 文档库 · 快捷键 · 关于) with Nucleo icons and the selected-row
  grey fill. Clicking 返回 goes back to the notes.
- **Page frame** (`ui.rs` `settings_panel`): white ground, a 54px drag bar, a centred column
  `max_w 640` with 32px side padding, the page title 22px semibold, then groups 32px apart.
- **Components** (Quiet.md `design::rows` / `Card` / `Item` / `Switch` / `Segmented`):
  a group is a 13px semibold caption (12px above its card) over a white `rounded 16` card with
  the `shadow::frame` ring + 1–2px drop; rows are `px 16 / py 14`, title 14px
  (#0A0A0A, line-height 19.25), description 14px #737373 (line-height 21) 4px below, the
  control on the right (14px gap, wrap below 200px of text), rows split by 1px #E5E5E5.
  Switches are 32×18.4 with a 16px white thumb; segmented controls are 36px `#F5F5F5` tracks
  (radius 12, padding 3) with the picked segment raised white (radius 10, shadow-sm), 14px
  labels. The prototype's amber is the accent: an on switch's track is #F3C670.
- **Pages and what they do** (all real, saved to the library's `.conf/settings.json`
  and applied at once to the open editor via `leaf_editor::prefs::apply` — this app keeps its
  own preferences file apart from Quiet.md's):
  - 外观: 正文字号 (小/标准/大/特大), 行高, 段间距, 首行缩进, 标题 (标准/小号/隐藏),
    显示文档大纲, 大纲位置 (左/右). Applied through the hooks registered in `main.rs`
    (`themes::set_doc_size`, `set_spacing`, …).
  - 编辑: 退格键回到标题, 中英文之间自动加空格, Markdown 快捷输入, 自动配对括号和引号,
    智能标点, 输入算式得出结果, 插入菜单样式 (列表/平铺), Vim 编辑模式; 代码块 (自动换行,
    代码缩进); 粘贴 (保留格式/只粘贴文字); 专注写作 (平滑光标, 打字机模式, 段落聚焦);
    图片 (默认宽度, 对齐方式).
  - 文档库: 存储位置 (short place like `文稿 › Apple Notes 原型库` / `iCloud 云盘 › Apple Notes 原型库`
    + a 仅本机 / iCloud 云盘 badge) and 一键移动 「移到 iCloud 云盘」/「移到本机文稿」. Moving
    renames/copies the whole app folder (settings, libraries, `trash/`, `iCloud/`, `QQ/` …) to
    `~/Library/Mobile Documents/com~apple~CloudDocs/Apple Notes 原型库` or back to
    `~/Documents/Apple Notes 原型库`, rewrites `library.json`, re-points leaf-editor's asset
    root (`leaf_editor::set_root`) and rewrites any absolute paths into the old library inside
    the notes. iCloud 云盘 detection is `Store::in_icloud_drive` (path under CloudDocs, else
    macOS `NSURLIsUbiquitousItemKey`). Files still only in iCloud (`.Name.md.icloud` stand-ins)
    are asked to download with `NSFileManager startDownloadingUbiquitousItemAtURL:` on scan and
    counted in a 正在从 iCloud 下载 row; syncing itself is plain iCloud Drive — every note is a
    `.md` file, external changes come in through the existing 1.5s disk poll. No CloudKit code.
    `Store::repair_paths` (run on every open, and after a move) rebases absolute image/file paths
    in the notes that still name an old library location (raw or percent-encoded, e.g.
    `![](…/Apple%20Notes%20原型库/iCloud/.conf/editor/…png)`) to the current root when the file
    exists there; the list card's thumbnail decodes `%20` (`data::decode_url_path`) before looking
    for the image.
  - 快捷键: the leaf-editor key bindings from `shortcuts::rows`, filtered by the 搜索快捷键
    field (focused ring amber); the global Quiet hotkeys are left out.
  - 关于: app icon, 备忘录, version, tagline, and the library folder path.
- 属性 (`doc_props`) and 文档信息 (`doc_info`) are forced off (not in the UI): front matter is
  still parsed for 时间 / tags.

## Amber accents, block gutter, hover rings

- **Block gutter**: leaf-editor's `.handles(true)` is on — hovering a block shows its handle
  (drag dots) in the left gutter, and foldable blocks get their fold arrow. The page uses
  leaf-editor's stock full-width margins again (PAD 66 on both sides — the earlier 23/39
  override was removed), so the handle sits inside the editor's own margin 48px left of the
  text and its block menu opens at the handle's left edge 4px below it, exactly as in
  Quiet.md.
- **Code blocks**: the document theme is leaf's stock feishu with only the amber tokens
  overridden (`THEME_CSS` in `app.rs`: `pre { border-color: #F3C670 }`,
  `--token-code-hover-ring: #F3C67099`, `--token-primary-500: #F3C670`,
  `.task:checked { color: #FFFFFF }`), so code blocks carry
  the amber border / ring and the line-number gutter; typography and margins stay stock.
- **To-do checkboxes**: a checked to-do box is filled amber (#F3C670, the `primary_500` token)
  with a white check (the editor background colour). leaf-editor's feishu renderer draws the
  fill (`render.rs` `list_item_feishu`: done → `border_color(fill).bg(fill)`, `fill` =
  `task.checked` or the `primary_500` token); `THEME_CSS` sets `.task:checked { color: #FFFFFF }`
  for the check mark.
- **Document outline**: leaf-editor's outline is enabled (`.outline(true)` on the Editor
  element): a document with headings shows the ≡ 目录 button at the page's top right; clicking
  it opens the outline panel (document title + nested heading levels), clicking a row jumps to
  that heading, « pins it.
- **Highlight blocks (高亮块)**: Quiet.md stores its rich documents as DocxXML and opens `.md`
  files with `markdown = true`, where 高亮块 cannot be created at all (leaf-editor hides
  Callout/Sheet/Board/Grid… from the slash and block menus via `markdown_ok`). Our notes are
  all Markdown, so instead the embed boundary (`leaf-editor/src/embed.rs` `persist`) keeps a
  Callout made in the editor (`md: None` — Markdown would write it as a plain `> 💡 …` quote)
  as a fenced `leaf-callout` code block carrying its emoji, bg/border/text colours and body
  Markdown; `from_markdown` reads it back as the same Callout. Callouts typed as Obsidian
  `> [!tip] 标题` keep that syntax (they already round-trip through `markdown.rs`).
- **Note cards**: every row is a 68px-tall card with the selected card's frame (10px left /
  11px right margins → 214 wide, radius 8). Hovering draws an amber 2px border ring over the
  light hover fill; the border is always laid out (transparent when idle) so nothing shifts.
  Verified: hover frame and selected yellow card both span x 224–437 × 68 tall.

## Input focus ring

Every text field uses the same box as the 新建文件夹 sheet's name field: white, rounded 10, and
while it has keyboard focus a 4px amber border (#F3C670) — unfocused it is a thin grey 1px
border. Applied to: the new-folder / smart-folder name field, the smart-filter value inputs
(h 28), the folder-rename inline field, the toolbar search capsule (focused → amber 4px ring)
and the 文档库内搜索 field. Input subscriptions notify on InputEvent::Focus / Blur so the ring
follows focus.

## Interactions

Folder / tag / "所有标签" switching, note selection (yellow card + thumbnail), leaf-editor
editing with autosave to disk, new note (inherits the current smart-folder tag), delete via
the two "⋯" menus, live search, sidebar toggle, responsive toolbar (search collapses to a
circle, share+more folds into », format-pill icons hide right-to-left).

Toolbar buttons: 清单 turns the caret block into a leaf-editor to-do; 表格 inserts a simple
Markdown table (leaf-editor's GFM pipe table block). The intelegence icon at the right end of the pill opens the AI quick-action menu (校对 / 改写 / 友好 / 正式 / 简洁 / 摘要 / 要点 / 列表 / 表格 / 创作…); 标记 yellow highlight remains in the 格式 popover. 白板
(画笔/涂鸦) and leaf-sheet 电子表格 were both removed: Markdown can't keep a board, and the
sheet block is not part of this app — the slash/+ insert menus no longer list 画板 /
电子表格, and the embed persist layer no longer writes or reads ```sheet / ```leaf-sheet fences
(any old sheet fence in a note now reads as a plain code block). The 格式 pill holds
格式 / 清单 / 表格 / 回形针 / AI（intelegence 图标，200px wide，窄时从右往左收起）. 

Toolbar popovers: 格式 opens the style popover — B / I / U / S, yellow & purple highlight,
标题 / 小标题 / 副标题 / 正文 / 等宽样式, bullet / dash / numbered list, 块引用 — each acting on
the leaf-editor caret through `toggle_mark`, `apply_color`, `turn` and `run_slash`, with the
check mark and lit buttons reflecting the active block and marks. 回形针 opens the attach
popover: 选取照片或视频 / 录音 / 附加文件 (image & file run leaf-editor's own pickers; 录音 is a
no-op) and the greyed 拍照 / 扫描文稿 / 添加速绘.
