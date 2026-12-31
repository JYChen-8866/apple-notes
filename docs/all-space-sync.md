# all_space 同步模型（v3 设计）

**v0.3 定稿（2026-12-31）——彻底去掉 Sync ID**：一个 `<prefix>` 下只有一个总空间：
`v1/all_space.json` + `v1/spaces/<space_id>/{manifest.bin,blobs/…}`（engine sync_id = `spaces/<space_id>`，
all_space AAD base = `v1`）；配置只剩 endpoint/region/bucket/prefix/AK/SK/口令。任何填了同一组 S3 配置 +
口令的设备天然共享同一个总空间，不再有 per-device sync_id 错配问题。本地 state：`.conf/sync/all_space.local.json`
与 `.conf/sync/spaces/<space_id>/`。首次同步若 `v1/all_space.json` 不存在，自动扫描 v1 下所有旧布局
（v0.2 的多个 `v1/<sid>/all_space.json`+`spaces/`、v0.1 的 `libs/<key>/` 与单库 `manifest.bin`）合并迁移：
manifest/blobs 用旧 AAD 解密、用新 `spaces/<space_id>` AAD 重加密；同 space_id（如 quick）跨旧布局按 path 并集合并；
旧迁移产生的「快速备忘录」library 副本跳过。已用真实桶隔离 prefix 验证：两台设备仅填同一组 S3 配置 + 口令
（无任何 ID）互相同步；两个旧 sync_id 的 registry + legacy libs 合并后，`note`/`文档B`/`旧库`/quick(A+B 速记并集)
全部出现在两台机器，`manifest decrypt failed` 已消除。

**实现状态（2026-12-31）**：`notes-sync::allspace`（AllSpace/SpaceMeta/加密/3-way 合并 + 5 个单测）已实现；
`src/sync.rs` worker 已改为 v2：all_space 拉取/合并/CAS 提交、按 space_id 对齐本地库（自动建库 /
更新 name/hide / 删除远端已删库并删本地目录）、逐 space 调 engine（`<base>/spaces/<space_id>`）、
`touched` 递增回写、v0.1.x 两种旧布局迁移（`libs/<key>/…` 与单库 `manifest.bin+blobs/`）、
升级时按库名认领远端已有 space_id；`Library.space_id` 已加；库增删/隐藏/恢复触发 sync_now。
**真实桶验证（2026-12-31，隔离 prefix `notes-sync-v2-test`）**：从缤纷云真实桶复制 v0.1.7 legacy
`libs/lib-e4c25045853d` 对象到测试 prefix 后运行新版 app（隔离 APPLE_NOTES_HOME、环境变量口令）：
成功生成 `all_space.json`、把 legacy manifest/blob 复制到 `spaces/<uuid>/`、`快速备忘录`（space_id quick）
作为内置 space 上传、本地 `Library.space_id` 写回、`legacy_map` 记录、libraries 自动包含全部库。

> 取代 v0.1.x 的「按本地库各自映射远端 `libs/<key>`」模型。核心：远端有一个加密的
> **all_space** 目录，登记所有 space（文档库）；同步的是 **all_space 里的所有 space**——
> 隐藏只是 UI 属性，与同步无关；`locate` 是设备本地信息，不进远端。

## 0. 已定方案（2026-12-31 确认）

1. **`hide` 跨设备同步**，但隐藏只影响侧边栏显示；内容永远同步。
2. **删除语义参照主流同步软件**（Dropbox / iCloud Drive / Syncthing / Joplin / Notion）：
   - 删除是**同步的 tombstone**（`deleted=true`），不是「仅本机解绑」；`hide` 与 `deleted` 是两个操作；
   - **删 vs 改 → 改赢**：一侧删库、另一侧仍在该 space 里改过内容（`touched` 计数增长）或改过元数据 → 保留未删除；
   - 远端 space 内容**不立即删除**（留作恢复；以后做 30 天保留期 GC）；
   - 其他设备收到 `deleted=true`：把库从侧边栏 / `libraries.json` 移除，并**删除本地库文件夹**（真删除；若文件夹在 app 根之外的外部路径，同样直接删除该目录）；
   - 本机删除库时：立即从 `libraries.json` 移除、删除本地库文件夹，并在 `all_space.json` 里置 `deleted=true`（不再保留回收站副本）；
   - 远端：`all_space` 里保留 tombstone；该 space 的 `spaces/<id>/` 内容停止同步（不立即删对象，孤儿对象留给以后 GC；同 space_id 重新出现时 `deleted=false` 可复活）。
3. **`快速备忘录` 作为内置 space**：`space_id = "quick"`、`kind = "quick"`、`locate` 固定 `<app_root>/快速备忘录`，参与 all_space 与内容同步。

**最终命名**：

| 名称 | 位置 |
|---|---|
| `AllSpace` / `all_space.json` | 远端 `v1/<base>/all_space.json`（密文；`{v:2, seq, spaces: [SpaceMeta]}`） |
| `SpaceMeta` | `{ space_id, name, hide, deleted, kind, order, hint_path, touched }`（`touched` = 内容改动计数，用于删 vs 改裁决） |
| `spaces/<space_id>/` | 远端内容：`manifest.bin` + `blobs/…`（engine 的 `sync_id = "<base>/spaces/<space_id>"`） |
| `Library.space_id` | 本地 `libraries.json` 每个库一个稳定 UUID（quick 用 `"quick"`） |
| `all_space.base.json` | 本地 `.conf/sync/<base>/`：上次同步的 AllSpace 快照（3-way base） |
| `spaces-map.json` | 本地 `.conf/sync/<base>/`：`{ dismissed:[space_id], legacy_map:{key→space_id} }`（dismissed 防止已删除的远端 space 被当成"新发现"再建回来） |
| `.conf/sync/<base>/spaces/<space_id>/` | 每个 space 的 engine 本地 state（base 快照、manifest cache、journal） |

## 1. 概念模型

```
all_space                         # 远端唯一权威目录（加密 all_space.json）
├── space1                        # 一个空间 = 一个文档库
│   ├── space_id: 0193…（UUID）    # 稳定身份，永不随名字/路径/系统改变
│   ├── name: "iCloud文档"        # 显示名（同步）
│   ├── hide: false               # 只影响侧边栏显示（同步）；不影响同步
│   ├── deleted: false            # 墓碑（删库才置 true；hide 不置）
│   ├── kind: "library"           # "library" | "quick"（快速备忘录）
│   ├── order: 0                  # 侧边栏顺序（同步，可选）
│   └── created_path_hint: "…"    # 仅作提示（同步，不用于写盘）
│   └── spaces/<space_id>/        # 内容（沿用 notes-sync 引擎）
│       ├── manifest.bin
│       └── blobs/<aa>/<hash>
└── space2
    ├── space_id: 0193…（UUID）
    ├── name: "note"
    ├── hide: true
    └── spaces/<space_id>/{manifest.bin, blobs/…}
```

### 字段归属（关键）

| 字段 | 存放位置 | 是否同步 | 说明 |
|---|---|---|---|
| `space_id` | 本地 libros + `all_space.json` | 是 | 首次接入生成 UUID（内置 `quick` 固定为 `"quick"`）；之后不变 |
| `name` / `hide` / `deleted` / `order` / `kind` | 本地 library 记录 + 远端 `all_space.json` | 是 | `hide` 只是 UI；`deleted` 才是删库 |
| `locate`（本地绝对路径：`/Users/…` 或 `C:\…`） | 仅本机 library 记录的 `path` | **否** | 每台设备独立映射 space_id → 本地目录 |
| `dir`（app 内部虚拟前缀，如 `iCloud文档/备忘录/x.md` 的前缀） | 仅本机 | 否 | 本地 id 体系 |
| 笔记/附件内容 | `spaces/<space_id>/manifest.bin + blobs` | 是 | 路径相对该 space 的 locate 根 |

- 本地库记录在现有 `libraries.json` 的 `Library` 上**加一个 `space_id`**（serde default，旧数据为空→首次同步时分配）。
- 新增本地 sidecar `.conf/sync/<base>/spaces-map.json`（每设备一份）：`{ space_id → { local_lib_id, locate, dismissed? } }`，用于记住「这个 space 在我这台机器上是这个 folder」。
- 快速备忘录：不是 `libraries.json` 条目，但作为内置 space：`space_id: "quick"`、`kind:"quick"`、`name:"快速备忘录"`、`locate` 固定 `<app_root>/快速备忘录`；同样参与 all_space 同步。

## 2. 远端布局与加密

```
<prefix>/
  vault.json                           # KDF + wrapped VEK（不变）
  v1/<sync_id>/
    all_space.json                     # 密文；明文 = { v:2, seq, spaces: [SpaceMeta] }
    spaces/<space_id>/
      manifest.bin                     # 复用现有 Engine（传给它的 sync_id = "<base>/spaces/<space_id>"）
      blobs/<2hex>/<sha256>
```

- `all_space.json`：gzip+AEAD，AAD = `all-space-v1:<vault_id>:<sync_id>`，VEK 加密。
- `SpaceMeta`：
  ```json
  { "space_id":"uuid", "name":"note", "hide":false, "deleted":false,
    "kind":"library", "order":0, "hint_path":"/Users/jychen/xxx", "touched":0 }
  ```
- `spaces/<space_id>/...` 的对象格式/加密/AAD 完全沿用 `docs/s3-sync-implementation.md`（engine 的 `sync_id` 传 `<base>/spaces/<space_id>` 即可，无需改 engine）。
- 并发提交：`all_space.json` 用 `If-Match` CAS（首次 `If-None-Match:*`）；412 → 重取+重合并。每个 space 的 manifest 仍各自 CAS，互不阻塞。

## 3. `all_space.json` 的合并规则（3-way，无弹窗）

本地保存 `all_space.base.json`（上次成功同步的快照，等同 manifest base 思路）。一轮里的合并：
输入 = `base`（本地保存）、`local`（本机改动后的 registry）、`remote`（远端最新）；对每个 `space_id`：

| 情况 | 结果 |
|---|---|
| 仅一侧新增 | 采用新增 |
| 一侧 `deleted=true`，另一侧该 space 有 `touched` 增长（内容改过）或改了元数据 | **保留未删除**（删 vs 改→改赢） |
| 一侧 `deleted=true`，另一侧与 base 完全一致 | `deleted=true`（删除生效） |
| 两侧都 `deleted=false`：`name/hide/order/kind` 各自三路 | 只有一侧改的字段取该侧；两侧改同一字段 → 确定性裁决：`sha256(local_json_value) >= sha256(remote_json_value)` 取大者（与内容合并同哲学，不依赖时钟/设备） |
| 两侧都删 | `deleted=true` |
| `space_id` 仅一侧存在（另一侧没见过） | 合入并集 |

合并后 `seq = remote.seq + 1`，PUT `all_space.json`（CAS）。合并函数必须是确定、对称的纯函数，测试覆盖。
`hint_path` 不参与冲突（随便保留一侧）。`touched` 取两侧最大值；每次该 space 内容同步有上传/合并/冲突时由同步方 +1（在 all_space 的同一轮 CAS 里提交）。

## 4. 一轮同步流程

每次 Wake（或 20s 轮询）：

1. 解锁 vault（口令或恢复码）→ `Remote`。
2. **拉/合并/提交 all_space**：
   - GET `all_space.json`（没有 → 视为空 registry；首次时用本机 spaces 初始化）；
   - 用本机 `libraries.json`(+quick) 当前状态构造 local registry（新增库→新 space_id；改名/隐藏变化→更新对应 SpaceMeta；删库→deleted=true，并在本地 spaces-map 记 dismissed）；
   - 3-way 合并（§3）→ PUT CAS（412 重取重合并，重试上限 5）；
   - 写本地 `all_space.base.json`。
3. **按 registry 对齐本机**（**所有 `deleted != true` 的 space，不管 `hide`**）：
   - 已知 space_id 且本地库存在 → 使用本地 locate；
   - 远端有、本机没有 → 自动创建本地库：默认目录 `<app_root>/<sanitize(name)>`（冲突加 ` (2)`），或 quick 固定目录；`hidden = SpaceMeta.hide`；写进 `libraries.json` 与 spaces-map；
   - 本地有 `space_id` 但 registry 里删除了（`deleted=true`）→ 不自动删文件：从侧边栏移除并记入 spaces-map 的 dismissed（用户本机文件保留；避免跨设备误删）；
   - 名称/隐藏/顺序从 registry 回写本地（隐藏状态跨设备一致；但同步照常）。
4. **逐 space 同步内容**：对每个步骤 3 得到的 space（含 hidden）：
   - `engine_sync_id = "<base>/spaces/<space_id>"`；
   - `library_root = locate`；`state_dir = .conf/sync/<base>/spaces/<space_id>/`；
   - overrides/focus 从 app 相对 note.id 去掉对应本地 `dir/` 前缀映射进 engine；结果反变换回 app 路径，汇总进 Reload 事件。
5. 汇总状态：`N 个 space（含隐藏）：上传/下载/合并/冲突…`；新创建/重命名的 space（`registry_changed`）或本轮 worker 真的写了磁盘（`RoundStats.applied_ops > 0`，含远端改动/合并落盘、删除、改名、journal 恢复）才触发 `Reload`（带 `written_paths`）→ UI 更新 `self.libraries` + 侧栏 + 笔记列表；只上传本机新输入（`applied_ops == 0`）**不触发 Reload**（避免重建编辑器丢焦点/打断输入法）。`reload_from_disk` 对内容未变的打开笔记保留编辑器 entity，必须重建时恢复焦点。

`hide` 的任何变化只影响第 3 步的 UI 字段，**不会跳过第 4 步**。

## 5. 本地 schema 变更

- `Library` 增加：
  ```rust
  #[serde(default)] pub space_id: String,
  ```
  `hidden` 继续用现有字段（与 registry `hide` 对齐）。
- 新 sidecar `.conf/sync/<base>/spaces-map.json`：
  ```json
  { "v":1,
    "map": { "<space_id>": { "local_id":"lib-…", "locate":"/abs/path" | null, "dismissed": false } },
    "base": { … 上次 all_space 快照 … } }
  ```
  （`base` 也可以单独 `all_space.base.json`，二者都放本地 state 目录，不进远端。）
- 旧配置 `SyncConfig.library_id` 彻底废弃/忽略；`sync.json` 只保留 endpoint/region/bucket/prefix/access_key/sync_id/enabled。

## 6. 从 v0.1.x 迁移（一次性）

首次发现远端没有 `all_space.json` 时，先扫描旧布局并导入：

1. 旧 per-lib 布局 `v1/<base>/libs/<legacy_key>/manifest.bin`：
   - 库名：读旧 `libs/<legacy_key>/lib.json`（v0.1.7 写的密文）解开取 `name`；没有则用本机库按旧 `library_key(name)` 匹配；再没有用 `<legacy_key>`；
   - 新建 space_id（UUID）→ 把 `libs/<legacy_key>/` 下所有对象（manifest.bin、blobs/…）**逐字节 GET+PUT** 复制到 `spaces/<uuid>/`（密文无需解密改写）；
   - 匹配到本机库则把该库 `space_id = uuid`（避免重下）；匹配不到则作为远端新 space 等第 3 步自动建库；
   - 旧对象保留不删（备份）。
2. 旧单库布局 `v1/<base>/manifest.bin`（v0.1.6）：
   - 用旧 `sync.json.library_id` 找本机对应库（否则名字记为「恢复的文档库」）；新建 space_id，复制 `manifest.bin` + `blobs/**` 到 `spaces/<uuid>/`。
3. 迁移完成写入 `all_space.json`；此后只认 v2。迁移幂等：`all_space.json` 存在就直接跳过。
4. 注意旧 state（`.conf/sync/<base>/libs/...`）不复用：新 space 首次同步时按空 state 拉取，内容由 manifest 校验恢复；旧 state 目录可后续清理。

## 7. 测试清单（新增）

1. **registry 合并纯函数**：对称、确定；覆盖新增/删除/改名/hide 冲突；删 vs 改→保留；JSON 输出字节级一致（两端合并后 `all_space.json` 明文相同）。
2. **隐藏也同步**：A 侧 space hide=true（且本地隐藏）→ 编辑笔记并同步；B 同步后：space 仍 `hide=true`，但笔记内容已到达 B 的该 space 目录。
3. **跨设备 locate 不同**：模拟 A `locate=/a/xxx`、B `locate=/b/asda`：只按 space_id 对应；B 首次发现后创建自己的默认目录并拉全量。
4. **同名不同 space**：两台设备各自新建同名库（不同 space_id）→ 两个 space 并存，不再靠名字哈希去重。
5. **改名不换身份**：改 name 后 space_id 不变，两侧笔记不重复、不重新下载。
6. **迁移**：预置 v0.1.7 `libs/<key>/{lib.json,manifest.bin,blobs}` 与 v0.1.6 单库对象 → 新代码同步一次后 `all_space.json` 出现、内容完整、旧对象仍在。
7. **删库**：A 删除库 → registry `deleted=true` → B 侧从侧栏消失但本地文件保留（dismissed）；不参与后续同步。
8. UI：同步页列出全部 space（含隐藏标注），隐藏开关只改 `hide` 字段不再影响同步。

## 8. UI 调整

- 设置 › 同步：不再有「同步哪个文档库」；状态行 `将同步 N 个 space：note（隐藏）、iCloud文档、快速备忘录…`；每个 space 的 `hide` 由侧边栏「隐藏/移出」操作驱动并同步到 all_space。
- 换设备：只填 endpoint/region/bucket/prefix/AK/SK/口令(+sync_id) → 同步一次后所有 space（含隐藏的）自动出现为本地库（默认目录 `<app_root>/<name>`，可在 设置 › 文档库 里改 locate 指向任意盘路径）。
- 当前 v0.1.7 的 `lib.json`/`libs/<key>` 仅作为迁移输入，不再写。
- 侧边栏/库菜单：`移出侧边栏` → `hide=true`；`删除文档库` → `deleted=true`（真删除：本机文件夹删除；其他设备同步后同样移除库并删除本地文件夹；远端留 tombstone）。
