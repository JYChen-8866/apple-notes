# apple-notes S3 同步实现方案（Detailed Implementation Spec）

> 状态：设计稿，尚未写代码。范围：macOS / Windows 桌面端的库级 S3 同步（笔记 + assets），
> 端到端加密，三路自动合并，无冲突弹窗。服务器组件：无（仅 S3 兼容对象存储）。
> 阅读顺序：2 → 3 → 4 → 5 → 6 → 7 → 8 是实现主体；9–12 是接入、UI、测试与任务拆解。

**实现状态（2026-12-31）**：`crates/notes-sync` 已实现 crypto/format/merge(tokens/diff3/mod)/
remote(memory+s3)/vault/probe/state/scan/engine（含 §8.6 journal 事务、§8.7 commit-intent、
rollback/RemoteReset、首同步 path 配对、per-uuid 超限跳过）；`cargo test -p notes-sync`：
40 单元 + 17 模拟场景（含 4 个崩溃点恢复）。应用侧已接：`src/sync.rs` worker + 设置 › 同步
（iCloud 库、改名通知、恢复码显示/用恢复码解锁、Sync ID 换设备恢复、Secret/口令存系统钥匙串）。
**真实 S3 实测（Spike A，2026-12-31）**：缤纷云 `s3.bitiful.net` / `cn-east-1` / bucket `apple-note` 通过——
条件写（`If-None-Match: *` 重复写返回 412、旧 `If-Match` 返回 412 且内容未被覆盖）、304/200 条件 GET、
两设备真实端到端 smoke（上传/新设备恢复、不同句自动合并、同句冲突收敛+history、删 vs 改复活、改名、
远端为密文）全部通过（`examples/s3_smoke.rs`）。**并发输入保护（已实现简化版 §9.4）**：worker 跑同步期间持有 `SyncGate`（`SyncController.busy`），
UI 的 `flush_save`/`poll_disk` 暂停写盘；worker 写完盘后发 `Reload{overrides_used, focus_before, ack}` 并等待
UI 确认——UI 线程在 `apply_sync_reload` 里对「同步期间新输入」做 `merge_note(base=本轮 local 侧, current, 盘上合并结果)`
rebase 后写盘、`reload_from_disk`、ack，再触发下一轮推送 rebase 结果。**残余**：同步期间切换/新建笔记的
极端场景仍按 reload 处理；未做字面意义的 ApplyRequest ops 传递。**多库**：设置 › 同步 可选任意侧栏文档库
（`SyncConfig.library_id`，worker 每次按 `libraries.json` 解析库根；本地 state 目录按 `sync_id` 隔离在
`.conf/sync/<sync_id>/`，切换库时 UI 自动换新 `sync_id`）。剩余：`cargo run` 真机冒烟、GC/清理测试对象。
注意：§7.4 的 property test 已证明文本合并**不幂等**（反例见 §7.4），收敛依赖 §8.7 commit-intent。

目录
1. 工程结构与依赖
2. 核心不变量（先读）
3. 字节格式规范
4. crypto 模块
5. remote 模块（Remote trait + S3 + SigV4 + 条件写探测）
6. 本地状态与扫描（身份追踪）
7. 合并引擎（tokenizer / diff3 / 裁决规则）
8. 同步轮（决策表 / 伪代码 / 提交顺序 / 崩溃恢复）
9. 与现有应用集成（app.rs / store.rs / 线程模型 / dirty buffer）
10. 设置 UI 与用户流程
11. 测试清单
12. 任务拆解与里程碑（M0–M3，含验收标准）
13. 明确不做与待确认项

---

## 1. 工程结构与依赖

新增 workspace member：`crates/notes-sync`，**零 GPUI 依赖**（可用 `cargo test -p notes-sync` 独立跑）。

```
crates/notes-sync/
  Cargo.toml
  src/
    lib.rs          // re-export + SyncEngine 门面
    error.rs        // SyncError / RemoteError
    crypto.rs       // KDF / wrap / seal-open / recovery code
    format.rs       // vault.json / manifest / state.json 的类型 + 编解码
    remote/
      mod.rs        // trait Remote + 结果枚举
      s3.rs         // ureq + SigV4 最小 S3 客户端
      memory.rs     // 测试用
    state.rs        // LocalState 读写（state.json + base/）
    scan.rs         // 库目录快照 + 变更分类
    merge/
      mod.rs        // merge_note() 入口 + MergeResult
      tokens.rs     // frontmatter / block / sentence tokenizer
      diff3.rs      // 三路区间合并 + hunk 裁决
    engine.rs       // 一轮同步
    schedule.rs     // 触发与轮询（在 app 侧驱动，这里只放纯计算/建议间隔）
  tests/
    merge_props.rs
    sim_multi_device.rs
  examples/
    probe.rs        // 条件写探测（Spike A）
    merge_demo.rs   // 真实笔记合并演示（Spike B）
```

`crates/notes-sync/Cargo.toml` 依赖（版本仅写主版本，实现时以 `cargo add` 实际解析为准）：

```toml
[dependencies]
serde = { workspace = true }
serde_json = "1"
sha2 = "0.10"
hmac = "0.12"
hex = "0.4"
chacha20poly1305 = { version = "0.10", features = ["std"] }
argon2 = "0.5"
rand = "0.8"
flate2 = "1"
uuid = { version = "1", features = ["v7"] }
similar = "2"            # 通用序列 diff（Myers）
ureq = { workspace = true }   # 已是 =3.5.2 + rustls
chrono = { workspace = true }
```

`AppleNotes` 根 `Cargo.toml`：`workspace.members` 加 `"crates/notes-sync"`；根包 `[dependencies]` 加
`notes-sync = { path = "crates/notes-sync" }`、`keyring = "3"`（凭据存 OS keychain）。

不新增 HTTP 框架、不引入 tokio/object_store——S3 只用 4 个操作（GET/PUT 对象、条件 PUT、可选 LIST），
用现有 ureq + 手写 SigV4（约 250 行，见 §5.2）。

---

## 2. 核心不变量（先读）

这些是后面所有规则必须保持的性质，代码评审与 property test 以它们为准：

| # | 不变量 |
|---|---|
| I1 | **文档库内只出现原本就有的文件**：同步不在库目录里写任何 sidecar/状态文件。状态全在 `<app_root>/.conf/sync/<library.id>/`。 |
| I2 | **blob 不可变**：`blobs/<2hex>/<sha256(ciphertext)>` 内容寻址，写后永不改；覆盖写入同内容无害。 |
| I3 | **manifest 是唯一可变对象、唯一提交点**：`PUT manifest.bin` 必须带 `If-Match`（或首次 `If-None-Match:*`）；412 表示别的设备已提交，必须重新合并而不是覆盖。 |
| I4 | **合并函数确定、对称**：任何设备给定同一 (base, local, remote) 计算出同一结果，裁决只依赖内容哈希，不依赖时钟、设备 ID、随机数。散文的并发输入两边都保留（§7.4 并集规则，按内容哈希定序）；只有结构化内容（front matter / 代码 / 表格）冲突才二选一。**不要求幂等**：文本合并经 re-diff 对齐后 `merge(b,l,merge(b,l,r))` 未必等于 `merge(b,l,r)`（Myers 在重复 token 上的对齐歧义 + 并集保留；LWW/快速路径幂等）。协议因此**不把自己提交的合并结果再次喂回 merge**——靠 §8.7 的 commit-intent 保证设备的 base 永不落后于自己提交过的 manifest。 |
| I5 | **永不询问用户，且散文输入不丢**：散文里同位置的并发输入（A 打 "111"、B 打 "222"）两边都保留在正文中（按内容哈希定序）；结构性内容/兜底的二选一由 I4 的确定性规则自动解决，被放弃的版本写入 history（§8.5）。 |
| I6 | **先提交 manifest，再改本地盘**：manifest 提交成功之前，本地文件与 state 一律不动；提交前先落 `commit-intent.json`（§8.7），崩溃后由 intent 完成收尾，而不是重算 merge。 |
| I7 | **本地写入原子**：所有落盘用临时文件 + rename；应用前校验快照哈希，发现用户在同步期间又改了文件则放弃本轮、立刻重跑。 |
| I8 | **热路径不依赖 LIST**：正常同步只有 GET manifest（条件）/ GET blob / PUT blob / PUT manifest。 |

---

## 3. 字节格式规范

### 3.1 对象键布局

```
<bucket>/<prefix>/
  vault.json                       # 明文 JSON：KDF 参数 + 包裹后的 vault key
  v1/<sync_id>/
    manifest.bin                   # 密文：gzip(JSON) 再 XChaCha20-Poly1305
    blobs/<2hex>/<sha256_hex>      # 密文 blob，key = sha256(ciphertext) 的小写 hex
    probe-<uuid>                   # 1 字节，条件写探测用（§5.3；可忽略/可清理，不在 sync_id 下）
```

- `prefix` 允许为空或带尾 `/`（代码统一规范化为无前导 `/`、无尾 `/`，拼 key 时再补 `/`）。
- `sync_id`：启用同步时生成的 UUIDv7（与 `library.id` 无关，库删了重建可复用同一远端）。
- `<2hex>` = blob hash 前 2 个十六进制字符，避免单前缀对象过多。

### 3.2 `vault.json`（明文）

```json
{
  "format": 1,
  "vault_id": "0193f2a1-…",
  "kdf": { "alg": "argon2id", "salt_hex": "…16B…", "m_kib": 65536, "t": 3, "p": 1 },
  "wrapped_key_hex": "…24B nonce ‖ 32B ct+tag…",
  "key_check_hex": "…24B nonce ‖ ct+tag…",
  "created_at": 1767225600
}
```

- 一个 `<bucket>/<prefix>` 下**只有一份 `vault.json`**，该 prefix 下所有 `sync_id` 共用同一 vault key 与口令。
- Rust 类型：`VaultHeader`（serde），字段与上面一一对应。

### 3.3 blob 密文格式

```
byte 0        0x01（格式版本）
byte 1..25    24B 随机 nonce
byte 25..     XChaCha20-Poly1305(VEK, nonce, plaintext, aad) 的 ciphertext + 16B tag
```

- `aad = b"blob-v1:" + vault_id + b":" + sync_id + b":" + plain_sha_hex`（`plain_sha_hex` = 明文 SHA-256 小写 hex）。
  绑定 `sync_id`：同一 vault 下不同库之间不能互换 blob / manifest 重放。
- blob 对象 key = `sha256(整个密文文件)` 的小写 hex。因为 nonce 随机，同明文两次加密得到不同 key（不跨次去重；同一次内靠 manifest 的 `plain_sha` 复用已有 blob，见 §8.3）。
- 历史/归档 blob 使用**同一格式**（AAD 相同定义），只是不被 manifest.note 引用，而记录在 `Entry.history`。

### 3.4 `manifest.bin` 明文结构

加密前：`gzip( JSON UTF-8, level 6 )`。加密 AAD：`b"manifest-v1:" + vault_id + b":" + sync_id`（绑定 sync_id，防止同 vault 跨库重放）。

```json
{
  "v": 1,
  "seq": 57,
  "entries": {
    "0193f2a1-6f0c-7a5e-9d1a-2b3c4d5e6f70": {
      "kind": "note",
      "path": "备忘录/周会.md",
      "blob": "9f2c…",          // sha256(ciphertext) hex，指向 blobs/<2hex>/blob
      "plain_sha": "1a7e…",      // sha256(明文) hex
      "size": 1843,              // 明文字节数
      "deleted": false,
      "history": [
        { "blob": "a3b1…", "plain_sha": "e5f0…" }   // 可选；被自动合并放弃的完整版本（最多 8 条，旧的前出）
      ]
    }
  }
}
```

`format.rs` 类型：

```rust
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct HistoryRef { pub blob: String, pub plain_sha: String }

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Manifest { pub v: u8, pub seq: u64, pub entries: BTreeMap<String, Entry> }
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Entry {
    pub kind: Kind,           // #[serde(rename_all="lowercase")] Note | Asset
    pub path: String,         // 相对库根，'/' 分隔，无前导 '/'；资产在 assets/ 下
    pub blob: String,
    pub plain_sha: String,
    pub size: u64,
    #[serde(default)] pub deleted: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")] pub history: Vec<HistoryRef>,
}
```

- `history` 里每条必须同时带 `blob` 与 `plain_sha`：history blob 与普通 blob 同格式，解密时 AAD 需要 `plain_sha`（只存 blob key 会解不开）。

- `v` 必须等于 1，否则报 `SyncError::UnsupportedFormat`。
- `seq` 每次提交 +1（仅诊断/日志用，不用于冲突裁决）。
- 反序列化后校验（Engine 入口）：每个 entry 的 `blob`/`plain_sha` 是 64 位小写 hex；每个 `history[i].blob`/`plain_sha` 同样校验；`path` 不以 `/` 开头、不含 `..`、不含 `\`、不含空段/结尾 `/`；同一 path 仅属于一个未删除 entry；`size` 合理上限（< 2^40）。校验失败 → `SyncError::CorruptManifest`，不推不回滚本地。
- 没有 manifest 的 404 视为**空库**（首次启用）；存在但解不开/校验失败视为损坏，停在错误态等用户重试。

### 3.5 本地状态目录（明文，位于 `<app_root>/.conf/sync/<library.id>/`）

```
.conf/sync/<library.id>/
  state.json                  # 见下
  manifest.cached.json        # 最近一次成功同步时的远端 manifest 明文 JSON（条件 GET 304 时直接用）
  base/<uuid>/<plain_sha_hex> # 明文 base 快照，内容寻址（保留 1–2 份）
  # 以下仅 apply 事务进行中存在（§8.6）：
  apply-prepare.json / apply-journal.json
  manifest.pending.json / state.pending.json      # 事务成功后提升为 cached/state
  staging/<seq>/<idx>.bin                          # 事务 Write 的字节
```

`manifest.cached.json`：与 `state.json` 一样是本地缓存，用于 304 响应时还原 `remote` manifest；
它总是先于 `state.json` 写入（见 §8.1 第 9 步），因此 `state.last_etag` 与缓存内容永远配套；
文件缺失而状态声称有 `last_etag` → 本轮改发无条件 GET 重新取回。

`state.json`：

```json
{
  "v": 1,
  "device_id": "0193…-uuidv7",
  "last_etag": "\"9c1f…\"",
  "last_seq": 57,
  "last_manifest_sha": "…sha256(manifest.bin 密文字节)…",
  "notes": {
    "<uuid>": {
      "path": "备忘录/周会.md",       // 当前本地路径（应用内改名时先更新这里）
      "base_path": "备忘录/周会.md",  // 上次成功同步时远端/本地一致的路径（三路 path 合并的 base）；None 允许（无 base）
      "base_sha": "1a7e…",           // 上次同步内容 sha；null = 尚无 base（新笔记 / 刚删除 / gone）
      "gone": false                  // true = 本地已删且已推 tombstone，保留用于复活匹配
    }
  }
}
```

- `base_sha` 非空时，`base/<uuid>/<base_sha>` 文件必须存在且内容 SHA-256 == `base_sha`（明文完整快照，内容寻址保留最近 1–2 份）。
  缺失/损坏 → 该条按 `base = None` 处理（§7.5 无 base 回退）。
- `path`、`base_path`、`base_sha` 三者一起构成「本地 vs 远端」的 base 三件套：is_local_same = `path==base_path && 盘上 sha==base_sha`；is_remote_same = `R.path==base_path && R.plain_sha==base_sha`。缺 `base_path` 无法区分「本地改名」与「远端改名」。

```rust
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct LocalState { pub v: u8, pub device_id: String, pub last_etag: Option<String>,
                        pub last_seq: u64, pub last_manifest_sha: Option<String>,
                        pub notes: BTreeMap<String /*uuid*/, NoteState> }
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct NoteState { pub path: String, pub base_path: Option<String>,
                       pub base_sha: Option<String>, #[serde(default)] pub gone: bool }
```

- **读取规则**：文件不存在 → 空 state（新设备首同步）。文件存在但 JSON 解析失败 / IO 错误（非 NotFound）→ **`Fatal(CorruptState)`，绝不回退为空 state**（否则会把每篇笔记当新文件走无 base 二选一）。`v != 1` → `Fatal(UnsupportedFormat)`（不迁移）。
- **回滚检测**：每轮拿到远端 manifest 后校验：`manifest.seq < state.last_seq`，或 `seq == last_seq && sha256(manifest.bin 密文) != last_manifest_sha` → `Fatal(RollbackSuspected)`（见 §4.2）。`seq > last_seq` 接受。`last_seq / last_manifest_sha` 在本轮成功提交（或采用远端 manifest）后更新。
- `base_path` 为 `Option<String>`：`None` 表示无路径 base（新笔记/来自 gone 复活/新设备配对无 base）。三路 path 合并按 §8.3 处理 `None`。
- 写文件一律临时文件 + `fs::rename`；`state.json` 是每轮完成标志，总在 base 文件与 apply 之后写。

### 3.6 恢复码

- 编码对象：VEK（32 字节）。
- 编码：Crockford Base32（大写，去掉 I L O U，用 0-9 A-H J K M N P-T V-Z），32B → 52 字符（尾部补 4 个 0 bit，解析时必须验证补位为 0）。
- 校验：`verify = sha256(b"apple-notes-recovery-check-v1" || VEK)` 的前 20 bit，按 5 bit 一组编码为 **4 个 Crockford 字符**（高位在前，补位 0）。
- 解析：去空格/连字符、转大写；必须 56 字符（52+4）；先验校验串再返回 VEK；长度/校验/字符集错 → `RecoveryCodeError`。

---

## 4. crypto 模块

```rust
pub struct KdfParams;                      // 与 vault.json.kdf 对应
pub struct VaultKey([u8; 32]);             // VEK，实现 Zeroize/Drop

pub fn derive_kek(pass: &str, kdf: &KdfParams) -> Result<[u8; 32], SyncError>;
pub fn create_vault(pass: &str) -> Result<(VaultHeader, VaultKey), SyncError>;     // 随机 salt/VEK
pub fn unwrap_vault_key(pass: &str, hdr: &VaultHeader) -> Result<VaultKey, SyncError>; // 先验 key_check
pub fn rewrap_vault(pass_old: &str, pass_new: &str, hdr: &VaultHeader) -> Result<VaultHeader, SyncError>;

pub fn seal(key: &VaultKey, aad: &[u8], plain: &[u8]) -> Vec<u8>;                  // [0x01][nonce24][ct]
pub fn open(key: &VaultKey, aad: &[u8], sealed: &[u8]) -> Result<Vec<u8>, SyncError>;

pub fn manifest_aad(vault_id: &str, sync_id: &str) -> Vec<u8>;                     // "manifest-v1:<vault_id>:<sync_id>"
pub fn blob_aad(vault_id: &str, sync_id: &str, plain_sha_hex: &str) -> Vec<u8>;    // "blob-v1:<vault_id>:<sync_id>:<plain_sha_hex>"

/// 加密一个 blob：返回 (blob_key_hex, ciphertext_bytes, plain_sha_hex)
pub fn encrypt_blob(vk: &VaultKey, vault_id: &str, sync_id: &str, plain: &[u8])
    -> (String, Vec<u8>, String);

/// 解密并校验 plain_sha == sha256(plain)
pub fn decrypt_blob(vk: &VaultKey, vault_id: &str, sync_id: &str, plain_sha_hex: &str, sealed: &[u8])
    -> Result<Vec<u8>, SyncError>;

pub fn recovery_code(vk: &VaultKey) -> String;
pub fn vek_from_recovery(code: &str) -> Result<VaultKey, SyncError>;
pub fn sha256_hex(bytes: &[u8]) -> String;
```

- KDF：`argon2::Argon2::new(Algorithm::Argon2id, Version::V0x13, Params::new(65536, 3, 1, Some(32)))`，输出 32B。
- `key_check` = seal(VEK, aad = `b"key-check-v1:" + vault_id`, plain = `b"apple-notes-sync"`)；解密失败即口令错。
- `wrapped_key` = seal(KEK, aad = `b"vault-key-v1:" + vault_id`, plain = VEK)。
- 随机数来源 `rand::rngs::OsRng`（nonce、salt、VEK、UUID）。
- 单测：wrap/unwrap 往返；错口令报 `WrongPassphrase`；密文改 1 字节报 `DecryptFailed`；AAD 换对象失败；恢复码往返+校验错拒绝。
- 注意：`VaultKey` 不实现 Debug/Serialize，避免被日志带出。

### 4.1 vault 引导 / 口令修改（engine 之上的流程，UI 与 worker 共用）

```rust
/// 读取或创建远端 vault.json，并解锁出 VaultKey。
/// 返回 (VaultHeader, VaultKey, header_etag)
pub fn open_or_create_vault(remote: &dyn Remote, s3_prefix: &str, pass: &str) -> Result<(VaultHeader, VaultKey, String), SyncError>;

/// 用旧口令解锁，生成新 salt 与新包裹；CAS 更新 vault.json
pub fn change_passphrase(remote: &dyn Remote, s3_prefix: &str, old: &str, new: &str) -> Result<(), SyncError>;

/// 用恢复码解锁（不依赖口令/KEK）
pub fn unlock_with_recovery(remote: &dyn Remote, s3_prefix: &str, code: &str) -> Result<(VaultHeader, VaultKey, String), SyncError>;
```

`open_or_create_vault` 步骤：
1. `key = "{prefix}/vault.json"`；`get(key)` → `Some(o)` 走 a，`None` 走 b。
2. a) `hdr = parse(o.body)`；`vk = unwrap_vault_key(pass, &hdr)?`；`etag = o.etag`。
3. b) `(hdr, vk) = create_vault(pass)?`；`put_create(key, json(hdr))`：
   - `Written{etag}` → 返回；
   - `PreconditionFailed` → 别的设备刚创建：重新 `get` 并走 a（用同一口令解锁，失败即 `WrongPassphrase`）。
4. `change_passphrase`：`open` 得到 `(hdr, vk, etag)` → `hdr2 = rewrap_vault(old, new, &hdr)` → `put_update(key, json(hdr2), etag)` → `PreconditionFailed` 时重读重试最多 3 次。
5. 所有这些失败映射为 UI 可读错误（`WrongPassphrase` / `RecoveryCodeError` / `Auth` / …）。

### 4.2 安全模型（威胁模型与限制）

| 项 | 设计 |
|---|---|
| 威胁模型 | S3 提供商 / 网络 / 对象存储管理员不可信；设备被入侵、口令泄露不在保护范围 |
| 内容与路径 | 全量客户端加密：manifest 加密（路径/标题不可见）；blob 密文；桶里只有 `vault.json`（KDF 参数公开）、对象数量/大小/时间 |
| 完整性 | AEAD tag；AAD 绑定 vault_id + 对象类型 + 明文 sha（blob）+ **sync_id**（manifest、blob）/ 固定前缀（key wrap、key check 用 vault_id） |
| 口令 | Argon2id（64 MiB, t=3, p=1）；本地 3 次失败等待 5s 限速；`key_check` 判断错口令 |
| 密钥恢复 | 恢复码 = VEK 的 Crockford Base32 + 校验；丢失口令+恢复码 = 不可恢复（无后门） |
| 凭据 | AccessKey 只授予该 prefix 的 Get/Put（不给 Delete）；存 OS keychain；`S3Config`/`SyncLibConfig` 手写 Debug 隐藏 `secret_key`（日志/panic 不泄漏） |
| 回滚 | 已缓解：AAD 绑定 vault_id+sync_id（防跨库重放）；state 持久化 `last_seq`/`last_manifest_sha`，拒绝 seq 回退或同 seq 不同密文（`RollbackSuspected`）。**残余**：全新设备（无 state）首次同步无法分辨「远端就是旧版本」；恶意服务商也可不断重放最新已合法提交的旧状态——不读明文、不能伪造内容。v1 接受此残余 |
| 本地缓存 | `base/`、`manifest.cached.json`、`state.json` 为明文，与笔记本身同级信任（同一用户目录） |
| 日志 | 不打印口令、VEK、恢复码、secret；日志只含 `plain_sha` / blob 前 8 位 |

---

## 5. remote 模块

### 5.1 trait 与结果类型

```rust
pub struct RemoteObject { pub body: Vec<u8>, pub etag: String }

pub enum PutOutcome {
    Written { etag: String },
    PreconditionFailed,     // 412（部分实现为 409）
}

pub enum FetchResult {
    Modified(RemoteObject),
    NotModified,            // 304
    Missing,                // 404
}

pub trait Remote: Send + Sync {
    /// 带 If-None-Match: <etag> 条件 GET（etag 为 None 时不带条件头）
    fn get_if_changed(&self, key: &str, if_none_match: Option<&str>) -> Result<FetchResult, RemoteError>;
    /// 无条件 GET；404 返回 Ok(None)
    fn get(&self, key: &str) -> Result<Option<RemoteObject>, RemoteError>;
    /// PUT + If-None-Match: *；已存在（412/409）返回 PreconditionFailed
    fn put_create(&self, key: &str, body: &[u8]) -> Result<PutOutcome, RemoteError>;
    /// PUT + If-Match: <etag>；不匹配（412/409）返回 PreconditionFailed
    fn put_update(&self, key: &str, body: &[u8], etag: &str) -> Result<PutOutcome, RemoteError>;
    /// 可选：列出前缀下 key（M3 的 GC/诊断用）
    fn list(&self, prefix: &str) -> Result<Vec<(String, u64)>, RemoteError>;
}

#[derive(Debug)]
pub enum RemoteError {
    Network(String),          // 可重试
    RateLimited(String),      // 429/503，可重试
    Server(String),           // 5xx，可重试
    Auth(String),             // 401/403，不重试
    NotFound,                 // 404
    Config(String),           // 400/301/重定向/签名错误
    Protocol(String),         // 其它
}
```

重试放在 `s3.rs` 内部：只对 `Network/RateLimited/Server` 重试 5 次，退避 `300ms * 2^n + rand(0..200ms)`；`Auth/Config/Precondition` 立即返回。GET/PUT 都幂等（manifest PUT 的 412 不重试）。

### 5.2 `s3.rs`：最小 SigV4 客户端（ureq）

```rust
pub struct S3Config {
    pub endpoint: String,     // 如 "https://s3.bitiful.net"、"https://<acct>.r2.cloudflarestorage.com"、可含端口
    pub region: String,       // 如 "cn-east-1"、"auto"（R2）、"us-east-1"
    pub bucket: String,
    pub prefix: String,       // 规范化后可为 ""
    pub access_key: String,
    pub secret_key: String,
    pub path_style: bool,     // v1 恒 true：{endpoint}/{bucket}/{key}
}
pub struct S3Remote { cfg: S3Config, agent: ureq::Agent }
```

请求构造（每次）：

1. `url = endpoint + "/" + pct_encode(bucket) + "/" + key.split('/').map(pct_encode).join("/")`；
   `pct_encode` 仅保留 RFC3986 unreserved `A-Za-z0-9-_.~`，其余 `%XX` 大写。
2. `payload_hash = hex(sha256(body))`；GET 的 body 为空 → `e3b0c442…`。
3. 必签头：`host`（endpoint 的 authority，含端口）、`x-amz-content-sha256: payload_hash`、
   `x-amz-date: %Y%m%dT%H%M%SZ`（UTC）；条件头 `if-match` / `if-none-match` 若存在也加入签名。
4. CanonicalRequest：`METHOD\n canonical_uri\n \n canonical_headers \n signed_headers \n payload_hash`
   - `canonical_headers` = 按名字小写字典序排列的 `name:value\n`（值 trim + 连续空白折叠为一个空格）；
   - `signed_headers` = `;` 连接的同一顺序名字列表；canonical_uri 即第 1 步的路径。
5. StringToSign：`AWS4-HMAC-SHA256\n{amzdate}\n{datestamp}/{region}/s3/aws4_request\n{hex(sha256(CanonicalRequest))}`。
6. SigningKey：`HMAC(HMAC(HMAC(HMAC("AWS4"+secret, datestamp), region), "s3"), "aws4_request")`；
   Authorization：`AWS4-HMAC-SHA256 Credential={ak}/{scope}, SignedHeaders={…}, Signature={hex}`。
7. 用 `ureq` 发送，Agent 必须：`max_redirects(0)`（重定向不跟随，3xx 原样返回交状态码映射为 `Config`）、连接超时 10s、读超时 60s（上传大 blob 用长超时或单独 Agent）。参考 `src/ai.rs` 的 Agent 构造并设 `http_status_as_error(false)`，读取状态码与 `etag` 响应头（原样保留引号）。发送的 Host 头必须与签名用的 authority 一致（ureq 自动生成的 Host 若无法覆盖，就以 ureq 实际发送值为准来签）。若 `Written` 响应缺 `etag` 头，补一次 `get` 取 etag。
8. 状态码映射：
   - `get_if_changed`：200 → `Modified{body, etag}`；304 → `NotModified`；404 → `Missing`；
   - `get`：200 → `Some`；404 → `None`；
   - 两种 PUT：200/204 → `Written{etag}`；409/412 → `PreconditionFailed`；
   - 401/403 → `Auth`；429 → `RateLimited`；5xx → `Server`；301/307 → `Config`（提示 region/endpoint 错）；其它 4xx → `Protocol`/`Config`。

已知约束（写进设置页提示 + 探测时验证）：
- 仅 path-style；MinIO/缤纷云/R2 都支持。AWS 需 region 正确。
- `put_create` 对已存在对象要求返回 409 或 412 才算通过探测；若某厂商返回 200 覆盖（不支持条件写）→ 探测失败，拒绝启用同步（§5.3）。
- 单对象 PUT 上限 v1 限制 64 MiB（超过报 `SyncError::TooLarge`；multipart 留 M3）。
- `list` 用 ListObjectsV2（`GET /{bucket}?list-type=2&prefix=…&continuation-token=…`，query 按 SigV4 canonical query 排序编码）；只在「从列表选择 sync_id」和 M3 GC 用，失败（IAM 未给 ListBucket）不影响同步，UI 回退为手填 sync_id。
- **ETag 条件头兼容（参考 SiYuan dejavu 的 `cloud/s3_conditional.go` 实测）**：部分厂商（DigitalOcean Spaces、ZOS 等）拒绝带引号的 `If-Match`，需要用无引号 ETag 重试一次；`probe()` 第 4 步应同时覆盖「引号失败 → 去引号重试成功」的路径，避免把兼容性问题误判为不支持条件写。
- **无条件写厂商的备选（v2，不阻塞 v1）**：SiYuan dejavu 在 S3 上同时用「条件写 + 云锁 lease」：云上一个 `lock-sync` 对象，写入 `{Time, LeaseID}`，TTL 65s，同步期间每 30s 续租，提交前校验 lease 仍属于自己，否则失败重来。若目标厂商确实不支持 `If-Match/If-None-Match`，可把 manifest 提交改为该 lease-lock 协议；v1 仍按 §5.3 判定不支持即拒绝启用。

### 5.3 条件写探测 `probe()`

```rust
pub fn probe(remote: &dyn Remote, prefix: &str) -> Result<ProbeReport, RemoteError>
```

步骤（写在 `examples/probe.rs`，设置页「测试连接」也调用它）：
1. `k = "{prefix}/v1/probe-{uuid}"`；`put_create(k, b"a")` → 期望 `Written`。
2. `put_create(k, b"b")` → 期望 `PreconditionFailed`（若 `Written` → `supports_conditional_put = false`）。
3. `let o = get(k).unwrap().unwrap()`；`let new_etag = put_update(k, b"c", &o.etag)`（`Written{etag}`）→ 期望成功并记下 `new_etag`。
4. `put_update(k, b"d", &o.etag)`（旧 etag）→ 期望 `PreconditionFailed`。
5. `get(k)` 再读一次，内容必须仍是 `b"c"`（确认厂商不是「返回 412 但已覆盖」）。
6. `get_if_changed(k, Some(&new_etag))` → 期望 `NotModified`（304）；`get_if_changed(k, None)` → `Modified`。
7. 汇总 `ProbeReport { ok, steps, supports_conditional_put, notes }`；不删除探测对象（无 Delete 权限也能跑；UI 说明可忽略该 key）。
8. `ok == false` 时设置页禁止启用同步并显示具体失败步骤。

### 5.4 最小 IAM 权限

```
s3:GetObject, s3:PutObject   资源: arn:aws:s3:::<bucket>/<prefix>/*
s3:ListBucket                资源: arn:aws:s3:::<bucket>   （可选；仅「从列表选择」/GC 需要）
```

不需要 DeleteObject。启用前 `probe()` 同时验证上述 Put/Get 权限。

### 5.5 `SyncError` 变体（error.rs）

```rust
pub enum SyncError {
    Io(std::io::Error),
    UnsupportedFormat(String), CorruptManifest(String), CorruptBlob(String),
    CorruptState(String),           // state.json JSON 解析/IO 失败（不是 NotFound）
    WrongPassphrase, RecoveryCodeError, DecryptFailed,
    Auth(String), Config(String), Remote(RemoteError),
    RollbackSuspected(String),      // manifest seq/sha 回退
    RemoteReset,                    // 曾同步过但远端 manifest 404，需用户确认重新初始化
    TooLarge { path: String, size: u64 },
    UnsupportedProvider,            // probe 未通过条件写
    InvalidPath(String), OsPath(String),   // 目标平台无法落盘
    Vault(String),
}
```

---

## 6. 本地状态与扫描（身份追踪）

### 6.1 库根与排除

库根 = `Library::disk_root(app_root)`（= `root/<dir>` 或 `Library.path`）。扫描规则：

| 路径 | 处理 |
|---|---|
| 根下（递归）任意 `*.md`，不在 `.conf/`、以 `.` 开头的目录、`assets/` 下 | `Kind::Note` |
| `assets/**` 下任意文件 | `Kind::Asset` |
| `.conf/**`、隐藏文件、`*.tmp`、`*.icloud`（iCloud 占位） | 忽略（占位文件若同类名存在则跳过；不触发下载请求） |
| 其它文件（非 md 非 assets） | 忽略（v1） |

- `path` 统一用 `/` 分隔，从库根算起（例：`备忘录/周会.md`、`assets/a.png`）。
- 跳过软链接（不跟随）。
- 读文件：先 `fs::metadata`（文件、大小）再读内容算 `sha256_hex(bytes)`。

```rust
pub struct LocalFile { pub path: String, pub kind: Kind, pub sha: String, pub size: u64,
                       pub disk_sha: Option<String> /* 物理磁盘上的 sha；有 override 时与 sha 不同 */ }
pub struct LocalSnapshot { pub files: BTreeMap<String /*path*/, LocalFile> }  // 只含哈希，不含内容
pub fn scan(root: &Path, overrides: &BTreeMap<String, Vec<u8>>) -> io::Result<LocalSnapshot>;
```

`overrides`：应用传入的「当前打开且 dirty 的笔记」（`path → 完整文件文本`，与磁盘同格式 `compose_file(yaml, body)`），扫描时用 override 的内容替代磁盘内容算 sha。最多 1 条（现有 app 同时只有一篇在编辑），设计成 map 以防将来多标签。

读取正文的时机：规划阶段需要某文件内容时调用
`read_local(path, expected_sha, overrides) -> Result<Vec<u8>, LocalChangedRace>`；读到的 sha 与快照不一致 → 返回 `LocalChangedRace`，abort 本轮（主线程 fail 分支发 fresh Wake 驱动重跑，§9.2），避免用过期内容做合并。

### 6.2 变更分类（纯函数，易测）

输入：`state: &LocalState`、`snap: &LocalSnapshot`、`pending_renames: &[(String, String)]`（应用内改名事件：old_path → new_path，由 bridge 在 `flush_save`/`move_note` 成功时立即上报，engine 收到时直接改 `state.notes[uuid].path` 并在扫描前清空）。

```rust
pub enum LocalChange {
    Unchanged { uuid: String },
    Modified { uuid: String, path: String, sha: String },
    Deleted { uuid: String },
    Renamed { uuid: String, old_path: String, new_path: String, sha: String }, // 可能同时有内容修改
    New { uuid: String, path: String, sha: String },        // 含「复活 gone uuid」：uuid 沿用旧值
    Gone { uuid: String, path: String },                    // state.gone 且本地无文件（让 planner 能按 uuid 处理远端复活/清理）
}
pub fn classify(state: &LocalState, snap: &LocalSnapshot) -> Vec<LocalChange>;
```

算法：

1. 建 `by_path: path → uuid`（来自 state.notes，含 gone 条目）。
2. 建 `unclaimed: 本地路径集合`（snap 中所有尚未被 uuid 认领的路径）。
3. 对每个 `uuid, rec`（`!rec.gone`）：
   - `rec.path` 在 snap 中：
     - `file.sha == rec.base_sha && rec.path == rec.base_path` → `Unchanged`；
     - 否则 → `Modified`（内容变了，或仅路径变了（含 pending_renames 已把 `rec.path` 改成新路径、而 `base_path` 仍是旧路径））。
   - `rec.path` 不在 snap：
     - 在 `unclaimed` 里找 `file.sha == rec.base_sha` 的条目（且 `rec.base_sha` 非空）：找到 → `Renamed`（`old_path = rec.base_path`，`new_path` 为该候选；若多个同 sha 候选按 path 字典序取第一个，其余留作 New）；从 unclaimed 移除。
     - 否则 → `Deleted`。
4. 对每个 `rec.gone`：若 `rec.path` 在 snap 中（用户把该路径的文件又建回来了）→ 复活：产出 `New { uuid: rec.uuid, path }`、从 `unclaimed` 移除该路径，并**清空该记录的 `base_sha = None`、`base_path = None`、`gone = false`**（新记 base 在同步成功后写）。若无 → 产出 `Gone { uuid: rec.uuid, path: rec.path }`（planner 据此走 `gone, R_*` 行）。
5. 剩余 `unclaimed` 路径 → `New { uuid: 新 UUIDv7, path, sha }`。
6. 归类为 `Modified` 但实际是「外部改名+同时修改」且 bridge 没上报：无法仅凭 hash 识别，按 `Deleted + New` 处理（不丢数据，历史连续性断）。应用内改名由 pending_renames 覆盖。
7. `Renamed` 是 `Modified` 的特例（`path` 变）；classify 输出里统一 `Modified{path, sha}` 即足够，`Renamed` 仅供日志。

`LocalChange` 是 planning 的「L」侧输入；规划时再按需读字节。
plan 遍历的 uuid 全集 = `state.notes`（含 gone）∪ `changes` 的 uuid ∪ `remote.entries` 的 uuid（三类来源取并集，避免「本地无变化且不在 changes 里的 gone/远端条目」被漏掉）。

---

## 7. 合并引擎

### 7.1 入口与不变量

```rust
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Winner { Local, Remote, None }   // None = 无冲突
pub struct MergeResult {
    pub text: Vec<u8>,          // 合并后的完整文件字节
    pub conflicts: usize,       // 自动裁决的 hunk 数（写日志）
    /// conflicts>0 时：至少输过一个 hunk 的**完整原文**（通常只有一方；若不同 hunk 各赢一边则两边都在）。
    /// 顺序固定为 [local, remote]（去重，等于 text 的不收）。写入 Entry.history。
    pub losers: Vec<Vec<u8>>,
}
/// base = None 表示无 base（新笔记/新设备/新合并历史缺失，见 §7.5）
pub fn merge_note(base: Option<&[u8]>, local: &[u8], remote: &[u8]) -> MergeResult;
```

> 为什么是 `Vec` 而不是单个 `loser`：多个 hunk 可能各输一边（hunk1 本地赢、hunk2 远端赢），此时两边的原文都要能找回。两端设备的 `losers` 计算一致（对称性）。

快速路径（顺序严格按下列编号，字节比较优先于编码判断）：
1. `local == remote` → 返回 local，conflicts=0，losers=[]。
2. `base == Some(local)` → 返回 remote（conflicts=0，losers=[]）。
3. `base == Some(remote)` → 返回 local（conflicts=0，losers=[]）。
4. 三者任一不是合法 UTF-8（含 base 不是）→ 字节级 LWW：`if sha256_hex(local) >= sha256_hex(remote) { local } else { remote }`（字典序比较 hex 串），conflicts=1，losers=[败者]。
5. `base == None` → 两路确定性裁决：`sha256_hex(local) >= sha256_hex(remote)` 取 local 否则 remote，conflicts=1，losers=[败者]（仅当 local != remote）。**不做两路 diff**（没有共同祖先的文本 diff 无意义）。
6. 其余（base/local/remote 都是 UTF-8）→ §7.2 规范化后重新检查 1–3（规范化可能让 EOL 不同的两侧相等），再进 §7.3–7.4。

> 顺序理由：步骤 2/3 是字节级相等，对二进制同样成立；若放到二进制 LWW 之后，会出现「本地未动、远端是二进制」时被哈希比较随机选边而丢掉远端的修改。

### 7.2 规范化（必须对称、可逆）

```rust
struct Norm { text: String, eol: Eol, bom: bool }
fn normalize(bytes: &[u8]) -> Norm;      // 去掉 UTF-8 BOM 记录 bom；CRLF→LF；单独 CR→LF
```
- 合并前对 base/local/remote 都 `normalize`；规范化后若 `bom` 不同不参与比较（只记录），只比较 `text`。
- 输出：`bom = local.bom || remote.bom`，`eol = if local.eol==Crlf || remote.eol==Crlf { Crlf } else { Lf }`（对称，两边算出来一样）；把 `text` 的 `\n` 换回目标 eol、需要时前插 BOM。
- 规范化后用 norm 的 `text` 重新跑 §7.1 步骤 1–3（相等判断）；若走快速路径返回的是另一侧规范化后的 `text`，同样按上述输出规则还原 eol/BOM。

### 7.3 tokenizer（`tokens.rs`）

**唯一硬性不变量：`toks.iter().map(|t| t.text).collect::<String>() == input`**（token 是原文本的连续切片，包括所有空白/换行）。

```rust
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TokKind { FmKey, CodeLine, TableRow, ListItem, Blank, Sentence, Other }
#[derive(Clone, Copy, Debug)]
pub struct Tok<'a> { pub text: &'a str, pub kind: TokKind }
pub fn tokenize(text: &str) -> Vec<Tok<'_>>;
```

- 拼接不变量按 `text` 字段验证：`toks.iter().map(|t| t.text).collect::<String>() == input`。
- `kind` 给合并阶段做策略判断用（§7.4）：`Sentence / ListItem / Blank / Other` 视为**散文**（并发编辑并集保留）；`FmKey / CodeLine / TableRow` 为**结构化**内容（同位置冲突仍走确定性 LWW + 历史）。diff 只比较 `text`。

步骤：
1. **frontmatter**：若 `text` 以 `---\n` 开头且找到下一行恰为 `---`（或 `...`）的结束行（含其换行），则前半为 fm（含两个分隔行），后半为 body。
2. **fm token**：按「顶层 key 组」切：行首非空白且不是 `#` 且含 `:` 的行开启新组；首个 key 之前的注释/空行归入第一组；每组包含该行及其后直到下一 key 行之前的续行（缩进列表项等）。每组为一个 token。
3. **body token**：按行扫描成块：
   - **fenced code**（行首 ```` ``` ```` 或 `~~~`，含缩进最多 3 空格）→ 到配对结束行（含）整块；块内再按**行**切 token（每行含换行）。
   - **表格**：连续的以 `|` 开头的行 → 每行一个 token。
   - **列表项**：行首匹配 `- ` / `* ` / `+ ` / `N. ` → 每个列表项（该行 + 后续缩进续行）为一个 token。
   - **空行** → 单独的 `\n` token（保持段落间隔）。
   - **普通段落**：连续的普通行合并成段，按句子边界切成 token：扫描字符，遇到 `。！？；!?;` 后吞掉紧随的 `”’」』）】"')]` 收尾符即切；遇到 `.` 且后随空白/换行也切；段末必切。若切出的 token 长度 > 120 字符（长无标点段），再按空白切分（中文无空白则按每 40 个 char 切，不拆 UTF-8）。
4. 返回 `Vec<Tok>`（借用切片，零拷贝）；每个 token 的 `kind` 按上面所属类别标注。

单测：随机/真实语料断言拼接相等；覆盖 CRLF 已在 §7.2 规范化；空文件、只有 fm、只有 code fence、未闭合 fence（到文末）、表格紧邻段落、中英混排。

### 7.4 三路合并（`diff3.rs`）

```rust
#[derive(Debug, Clone)]
pub struct Edit { pub start: usize, pub end: usize, pub replacement: Vec<String> } // base token 区间 [start,end) 被替换
pub fn diff_edits(base: &[&str], side: &[&str]) -> Vec<Edit>;
pub fn merge_tokens(base: &[&str], local: &[&str], remote: &[&str],
                    base_kinds: Option<&[TokKind]>) -> MergeTokens;   // base_kinds 用于句内细化 + 散文并集/结构 LWW 判定
// MergeTokens { tokens: Vec<String>, conflicts: usize, lost_local: bool, lost_remote: bool }
pub fn merge_note(...) // 对 [fm tokens][body tokens] 分两段各跑 merge_tokens，再拼接
```

`diff_edits`：用 `similar::capture_diff_slices(Algorithm::Myers, base, side)`；`Equal` 忽略；`Delete(old [s,e))` → Edit{s,e,[]}；`Insert(pos, items)` → Edit{pos,pos,items}；`Replace{old,new}` → Edit{old.start,old.end,new}。

`merge_tokens(base, local, remote)`：

1. `le = diff_edits(base, local)`、`re = diff_edits(base, remote)`，按 `(start, end)` 排序（同 start 的 insert 在前）。
2. 游标 `i=0`（base token 下标），两列表游标 `li, ri`，输出 `out: Vec<String>`；位置推进规则见第 4 条。
3. **重叠定义**（`L=[ls,le)`, `R=[rs,re)`，允许零宽插入）：
   - 两者都非空区间：`ls < re && rs < le`；
   - 一个非空、一个零宽（插入点 `p`）：`s < p && p < e`（严格在内部才算冲突；`p == s` 或 `p == e` 不算）；
   - 两个零宽：`p == q` 且 `L.replacement != R.replacement`（相同内容的两条插入视为同一条，只输出一次）。
4. **按位置的确定性扫描算法**（两面结果必须一致；零宽 insert 与非空 edit 的处理相互独立、不会死循环）：
   ```
   i = 0; li = 0; ri = 0; out = []
   while 还有未消费的 edit:
       p = min(未消费 edit 的 start)                       // 必有 p >= i
       out += base[i..p]; i = p
       ── A. 零宽阶段（start == end == p 的 edit）──
       Lins = le 中位置 p 的零宽 edits（同侧多个按列表顺序拼接 replacement）
       Rins = re 中位置 p 的零宽 edits
       if 仅一侧: out += 该侧 replacement; 消费该侧这些 edit
       if 两侧都有:
           if Lins == Rins: out += Lins; 消费两侧这些 edit          // 相同插入只输出一次
           else: 零宽冲突（base 区间为空）：proposals = (Lins, Rins)，走第 5 条的 `resolve_hunk("", Lins, Rins, allow_union)`：
                 allow_union = 该插入点不在结构化 token 连续段（FmKey/CodeLine/TableRow）内部；散文两边都保留，
                 结构化走 sha LWW（conflicts += 1; 记 lost_*）；消费两侧这些 edit
       // i 不变（零宽）
       ── B. 非空阶段（start == p && end > p 的 edit）──
       取两侧在 p 处的非空 edit（各取首个）。若无 → continue 下一轮 while
       若只有一侧有（另一侧在 p 处无非空 edit）:
           // 仍需检查该 edit 是否与另一侧后续（start > p）的 edit 重叠
           if 另一侧某未消费 edit 与本 edit 重叠（按第 3 条） → 进入第 5 条冲突 hunk（hs=p）
           else: out += 本 edit 的 replacement; 消费它; i = 它的 end
       若两侧在 p 处都有非空 edit → 必然重叠 → 进入第 5 条冲突 hunk（hs=p）
   out += base[i..]
   ```
5. **冲突 hunk**：`hs = min(参与的 edits 的 start)`（B 阶段恒为 p）、`he = max(end)`；反复把**任何一侧**未消费且满足以下条件的 edit 并入并扩展 `he`，直到稳定：
   - 非空 edit 与 `[hs,he)` 重叠（第 3 条区间重叠）；
   - 零宽 edit 位置严格满足 `hs < pos < he`（严格在内部）；
   - 位于 `hs` 的零宽 edit 已在 A 阶段处理完毕、不在此并入；位于 `he` 边界的零宽 edit 不并入（留给下一轮 A 阶段）。
   - `proposal_local` = 把 base[hs..he] 应用所有属于本 hunk 的 `le` edits（hunk 内未被 local 编辑的 base token 保留原文）；`proposal_remote` 同理用 `re`。
   - **裁决**（两步）：
     - `hunk_union`：`base[hs..he)` 的 base token 全是散文 kind（`Sentence / ListItem / Blank / Other`；空区间视为散文）→ true；含 `FmKey / CodeLine / TableRow` → false（结构 LWW）。
     1) **句内细化**（有界）：若 `hs < he` 且深度 0（所有冲突 hunk 都细化，不限于单句），把 `base[hs..he]`、`proposal_local`、`proposal_remote` 按词边界重新 tokenize（`tokenize_words`）并再调一次深度 1 的合并：**token 边界必须是内容类别边界，不能是位置分组**——空白 run / 拉丁字母数字 run / 标点单字符 / **CJK 单字**；继承 `hunk_union`（深度 1 不再做二次细化/分词，直接 `resolve_hunk`）。
     2) **`resolve_hunk(base_text, l, r, allow_union)`**（深度 ≥ 1 的 hunk 与零宽冲突直接用）：
        - `allow_union == false`（结构内容）：`winner = if sha256_hex(l) >= sha256_hex(r) { l } else { r }`；`conflicts += 1`；local 赢则 `lost_remote=true`，remote 赢则 `lost_local=true`。
        - `allow_union == true`（散文，**绝不丢输入**）：先以字符为单位去掉 `base_text / l / r` 三者公共的前缀与后缀，得 `bm, lm, rm`：
          - `lm == rm` → 该值；
          - `lm` 为空 → 取 `rm`（删除让位于修改）；`rm` 为空 → 取 `lm`；
          - `lm == bm`（本侧没改中间）→ 取 `rm`；`rm == bm` → 取 `lm`；
          - 包含关系：若一方是另一方的前/后缀扩展，多出的部分若恰是 `bm` 的前/后缀（即该侧保留了另一侧改掉的 base 片段）→ 取**不带 extra** 的一侧；否则（多出的是另一侧已合并进来的新输入）→ 取**较长**的一侧；
          - 否则两边都保留：若一侧以 `\n` 开头（在新的一行输入）而另一侧不是（行内续写），**行内的在前、换行的在后**（保持行结构连贯，避免哈希顺序把 `\n` 插到中间、把先打的字挤到下一行）；其余情况 `if sha256_hex(lm) <= sha256_hex(rm) { lm + rm } else { rm + lm }`。
          以上均 `conflicts += 0`、不记 lost（两边输入都在正文里，不进 history）。
   - `out += 结果`；结构 LWW 才 `conflicts += 1` 并记 `lost_*`。
   - **消费**：属于本 hunk 的所有 edit（`start < he` 的，以及被并入的零宽 edit）**全部消费**并推进 `li`/`ri`；`i = he`（零宽 hunk 时 `he == hs == p`，`i` 不变，但游标已前进，循环继续处理 p 处后续 edit）。
6. 循环结束（无未消费 edit）→ 输出 `base[i..]`；返回拼接 + conflicts + lost_local/lost_remote 标记（`merge_note` 据此填 `losers`：`lost_local && local != out` 收 local，`lost_remote && remote != out` 收 remote，顺序 [local, remote]，去重）。

**性质（property test 必测）**：
- 对称：`merge(b,l,r) == merge(b,r,l)`（对任何输入；裁决用 sha256 比较与参数顺序无关，并集拼接顺序只由 `sha256(lm)` vs `sha256(rm)` 决定）。
- 确定性：同输入重复调用结果相同；对称性见上。
- **散文并发输入不丢**：两侧在同一位置并发插入（如 base `第一段。`，local `第一段。111`，remote `第一段。222`；空正文 `111` vs `222`；英文 `hello world` vs `hello there`）→ 结果同时包含两边输入（`111`/`222` 等），`conflicts == 0`、无 losers；重复喂回其中任一侧保持稳定（`merge(base, 侧, m) == m`，由包含关系规则保证）。
- **结构性内容仍 LWW + history**：front matter 时间/tags、代码行、表格行的同位置冲突 → `conflicts == 1`、败者进 history；且 front matter 时间戳不会被拼成非法值。
- **不保证严格幂等/吸收**：Myers 在连续重复 token（如 `。。。`、重复短句）上可能有多种等价对齐，re-diff 合并结果后并集保留可能多保留一小段 base 文本；`merge(b,l,merge(b,l,r)) == merge(b,l,r)` 不是对所有输入成立的不变量。协议收敛依赖 §8.7（不重喂自己的提交结果）+ 各设备提交后 state.base 前移；`tests/sim_multi_device.rs` 的 3 设备并发打字压力测试验证实际收敛且不丢任何输入。
- 非重叠保真：任取只被一侧修改的 base token，在输出中原样保留（单边 hunk 直接应用）。
- 无 base 二路 / 二进制路径满足对称、确定、幂等（LWW）。
- 实现备注（已落地）：所有 `hs < he` 的冲突 hunk（不限于单句）都做深度 1 的词级细化（`tokenize_words`：空白 run / 拉丁字母数字 run / 标点单字符 / CJK 单字）；零宽插入落在另一侧非空编辑的 s/e 边界时并入该 hunk（独立合并会在重合并时重复文本）。

**合并预算与重复行歧义保护（借鉴 Joplin 的 boundedDiff3，§7.4 之外的兜底）**
- 预算：若任一侧 token 数 > 20,000，或单次合并的编辑长度 > 5,000 token，或 `merge_tokens` 耗时 > 1,000ms（与 Joplin `maxEditLength=5000` / `timeout=1000ms` 同量级）→ 放弃文本合并，退化为**整文件确定性 LWW**（`sha256_hex(local) >= sha256_hex(remote)` 取大者，conflicts=1，losers=[败者]），并写日志 `merge-budget-exceeded`。不弹窗、不阻塞 worker。
- 重复行歧义（Joplin `touchesDuplicateRun` 的思想）：若 base 中存在重复的**行级结构** token 连续段（`ListItem / CodeLine / TableRow / FmKey`，同一 token 相邻 ≥2 次且非空）且两侧都改在该段内，diff 可能无法判断改的是哪一份；此时整文件走确定性 LWW + losers 进 history，日志 `merge-ambiguous-repeat`。**散文 token（`Sentence`）不设此兜底**：重复标点（`。。。`）或重复短句很常见，整文件 LWW 会丢掉另一侧刚打的字；散文靠 §7.4 并集规则保输入。

### 7.5 无 base 回退 & 非文本

- `base` 文件缺失（state 有 `base_sha` 但 `base/<uuid>/<base_sha>` 不在或 hash 不匹配）→ `merge_note(None, local, remote)`：整文件确定性二选一，losers 进 history。日志标注 `base-missing`。
- `Kind::Asset` 永远不做文本合并：`local == remote` 收敛；否则 `sha256_hex(local) >= sha256_hex(remote)` 取 local 否则 remote，losers=[败者] 进 history。
- 路径本身冲突（两边对同一 uuid 选了不同 path）：
  - 仅一侧改 path → 采用改的那侧（与内容合并独立）。
  - 两侧改成不同 path → `if sha256_hex(local_path) >= sha256_hex(remote_path) { local_path } else { remote_path }`，败者路径不保留（内容仍合并）。
- 删除与其他操作见 §8.2 决策表。

### 7.6 合并示例（验收用例）

- base `第一段。第二段。`；local 改第一段；remote 改第二段 → 两处都在（句 token 边界）。
- base `甲乙丙。`；local 把 `甲` 改成 `A`；remote 把 `丙` 改成 `C` → 整句一个 token 会在句级被判定「两侧同改一句」→ **句内二次切分规则**：凡句级 diff 显示该句两侧都被 Replace，就把这一句按「词/字符边界」再切成子 token 重跑一次三路合并（子串边界上的共同前后缀先剥离：`甲乙丙。` → 公共前缀空、后缀 `。`，剩下 `甲乙丙` 两侧编辑分别为改首字、改尾字 → 词级可分）→ 两处都保留。
- 在上例基础上两侧都改 `乙` → 子 token 提案 hash 裁决，一方胜、loser 进 history；两端结果一致。

---

## 8. 同步轮（engine.rs）

```rust
pub struct SyncConfig { pub s3: S3Config, pub sync_id: String }
pub struct RoundInput<'a> {
    pub overrides: &'a BTreeMap<String, Vec<u8>>,   // dirty 编辑缓冲（path → compose_file(yaml,body)）
    pub allow_remote_reset: bool,                   // 仅用户明确点「重新初始化远端」时为 true（见步骤 1）
}
pub struct RoundStats {
    pub uploaded_blobs: usize, pub downloaded_blobs: usize,
    pub merged_notes: usize, pub conflicts: usize,
    pub skipped: Vec<SkippedItem>,                  // 本轮因单条错误跳过的 uuid/path（§8.1 步骤 7）
}
#[derive(Debug, Clone, PartialEq)]
pub struct SkippedItem { pub uuid: String, pub path: String, pub reason: String }
pub struct RoundOutput {
    pub applied: Vec<ApplyOp>,   // 本轮已交给主线程执行的操作（副本，供日志/测试断言）
    pub stats: RoundStats,
    pub manifest_seq: u64,
    pub new_etag: String,
}
#[derive(Debug, Clone, PartialEq)]
pub enum ApplyOp {
    Write  { path: String, bytes: Vec<u8> },     // 新建/覆盖（内容变化）
    Delete { path: String },
    Rename { from: String, to: String },          // 仅路径变化、内容不变
}
/// 发给主线程执行磁盘 apply 的完整上下文（一次 round 一份；overrides 随 round 走，不共享可变槽）
pub struct ApplyRequestData {
    pub seq: u64,                                          // round 序号，同时也是 apply 事务/journal 的 seq
    pub ops: Vec<ApplyOp>,
    /// 本轮 scan 时「物理磁盘」上每个受影响路径（所有 op 的 path / from / to）的状态：None=不存在
    pub disk_snapshot: BTreeMap<String, Option<String>>,
    /// worker 本轮对该笔记使用的「local 侧原文」：有 override 用 override，否则用磁盘快照内容。
    /// 主线程 rebase 时作为公共祖先（只含本轮的笔记路径）。
    pub local_base: BTreeMap<String, Vec<u8>>,
    pub prepare_path: PathBuf,                             // state_dir/apply-prepare.json（§8.6；主线程校验后提升为 apply-journal.json）
    pub journal_path: PathBuf,                             // state_dir/apply-journal.json
    pub staging_dir: PathBuf,                              // state_dir/staging/<seq>/
    pub pending_manifest_path: PathBuf,                    // state_dir/manifest.pending.json（主线程在事务成功后提升）
    pub pending_state_path: PathBuf,                       // state_dir/state.pending.json（同上）
}
pub enum RoundError {
    RetryConflict,            // manifest CAS 412：立刻重跑
    LocalChangedRace,         // 本轮快照后本地又变了：重跑
    Fatal(SyncError),         // 认证/损坏/格式/远端重置/回滚等，报给 UI
}
pub enum RoundResult { Synced(RoundOutput), Unchanged }   // 304 且无本地变化
```

Engine 持有：`vault_key: VaultKey`、`vault_id: String`、`remote: Arc<dyn Remote>`、`cfg: SyncConfig`、`state: LocalState`、`state_dir: PathBuf`、`library_root: PathBuf`、`pending_renames: Vec<(String, String)>`、`round_seq: u64`。

`engine.sync_round(input) -> Result<RoundResult, RoundError>` 由 worker 线程调用；步骤 9 中 a/b2/c/d 在 worker 线程执行，**b（磁盘 apply）通过 ApplyRequest 交由主线程执行并等 ack**（见 §9.4、§9.2 ack 通道）。

类型派生：`Manifest` / `Entry` / `HistoryRef` / `Kind` 实现 `PartialEq + Eq`（用于「new_manifest.entries 与 remote.entries 是否有差异」与测试断言）。

### 8.1 一轮流程

```
sync_round(input) -> Result<RoundResult, RoundError>:
 0. 若 pending_renames 非空：对每个 (old_path,new_path)：找到 state.notes 中 `path == old_path && !gone` 的记录 → 把 `path` 改为 new_path（**不动 base_path**）；找不到（新笔记尚未入库 / 连续改名已处理）忽略。清空列表。
    （`WorkerCmd::Renamed` 到达 worker 时就地更新 state.notes[..].path 并立即落盘 state.json，见 §9.2。）
 0a. commit-intent 恢复见 §8.7（若存在则优先处理；不调用 merge）。
 0b. 若 state_dir/apply-journal.json 存在（上轮 apply 崩溃）→ 先向主线程发 `SyncEvent::RecoveryRequest{journal, ack}` 等 ack（主线程按 §8.6 把磁盘收敛到 journal 的目标状态），然后继续正常流程（下一轮靠幂等收敛 state）。
     若只有 apply-prepare.json（尚未动库目录）→ 删除 prepare、manifest.pending.json、state.pending.json 与该 seq 的 staging 目录，继续。
     若三者都没有但残留 manifest.pending.json / state.pending.json（上次失败未清理）→ 删除这两个 pending 文件，继续（它们从未生效）。
 1. 远端拉 manifest:
      got = remote.get_if_changed("v1/{sync_id}/manifest.bin", state.last_etag.as_deref())?
      304（NotModified）→ 从本地 manifest.cached.json 读回 remote，remote_etag = state.last_etag，remote_unchanged = true
                          （缓存缺失则改发无条件 get()）
      Missing（404）   → 若 state.last_etag.is_some() || state.last_seq > 0（曾同步过）：
                            除非 input.allow_remote_reset → 返回 Fatal(SyncError::RemoteReset)（要求用户明确「重新初始化远端」）
                            否则 remote = 空 Manifest{seq:0}, remote_etag=None, remote_unchanged=false
                          否则（全新 state）→ remote = 空 Manifest, remote_etag=None
      Modified(obj)   → 回滚检查（§3.5）：seq < state.last_seq 或 (seq == last_seq && sha256(obj.body) != state.last_manifest_sha)
                            → Fatal(SyncError::RollbackSuspected)
                        remote = decrypt/verify(obj.body)?；remote_etag = obj.etag；remote_body_sha = sha256(obj.body)
                        remote_unchanged = false
 2. 本地快照: snap = scan(library_root, input.overrides)?（含物理 disk_sha 与逻辑 sha）
 3. 分类: changes = classify(&state, &snap)
 4. 若 changes 全为 Unchanged 且 remote_unchanged → 返回 RoundResult::Unchanged
 5. 读取 base（按 state.notes[uuid].base_sha 读 base/<uuid>/<sha>，缺失/校验失败 → None）
    规划 plan(&state, &changes, &remote, &base_texts)   // §8.2/8.3
      plan 产出: blob_uploads, blob_downloads, new_manifest（seq 先填 remote.seq，不预先 +1；提交时才 +1）, new_state, stats, skipped,
                 apply 由「最终 manifest vs 物理磁盘」对账生成（见下）
 6. 下载所需 blob（去重）→ 解密得明文；执行合并与决策（§8.2/§8.3），补全 blob_uploads/new_manifest/new_state/apply
    —— 单条失败（TooLarge / InvalidPath / OsPath 等）→ 记入 stats.skipped，该 uuid 从本轮修改中剔除（保持其旧 manifest entry 与旧 state 不变），继续其它条目（见下）
 7. 逐个上传 blob: put_create("v1/{sid}/blobs/{h[0..2]}/{h}", ct)
        结果 Written 或 PreconditionFailed 都算成功；网络/认证/服务端错误中止本轮（不动本地）
 8. 提交 manifest:
        entries_changed = (new_manifest.entries != remote.entries)
        if entries_changed:
            new_manifest.seq = remote.seq + 1（v = 1）
            body = seal(VEK, manifest_aad(vault_id, sync_id), gzip(json(new_manifest)))
            remote.put_update("v1/{sid}/manifest.bin", body, remote_etag)   // remote_etag 为 None → put_create
            PreconditionFailed → 返回 RoundError::RetryConflict（worker 立刻重跑，最多 5 次退避）
            Written{etag} → new_etag = etag; new_seq = new_manifest.seq; new_body_sha = sha256(body)
        else:
            new_etag = remote_etag.or(state.last_etag)          // 未写：沿用远端 etag
            new_seq = remote.seq; new_body_sha = remote_body_sha.or(state.last_manifest_sha)
 9. 本地收尾（engine 按固定顺序执行；b 交给主线程）：
      a. 对 base 发生变化的每个 uuid（来自 new_state 且未被 skip）：写 `base/<uuid>/<new_base_sha>`（临时+rename；旧文件暂留）
      b1. 若 apply 非空：worker 先把本轮的收尾文件全部**准备好（pending，不生效）**：
            - staging_dir/<idx>.bin（每个 Write 的 bytes）
            - apply-prepare.json（§8.6）
            - manifest.pending.json（new_manifest 明文 JSON）
            - state.pending.json（新 state：new_etag、last_seq=new_seq、last_manifest_sha=new_body_sha、notes）
          然后发 `SyncEvent::ApplyRequest(ApplyRequestData{ seq, ops, disk_snapshot, local_base, prepare_path, journal_path, staging_dir,
          pending_manifest_path, pending_state_path }, ack)` 并在本轮新建的 ack 通道（§9.2）上等待，超时 30s。
          `ok == false`（校验失败 / 写盘错误 / 超时 / 被 Stop 取消）→ 不生效任何 pending 文件（主线程删 prepare/staging 或保留 journal 待恢复），
             返回 LocalChangedRace（或中止）；**真正的 state 仍是旧的**。
          `ok == true` → 主线程已：校验 → 改写 op → 提升 prepare 为 journal → 执行事务 → **提升 pending 文件**
             （rename manifest.pending.json → manifest.cached.json；rename state.pending.json → state.json）→ 删 journal/staging。
             worker 收到 ok=true 后把内存 `self.state = new_state`（与已提升的 state.json 一致），再执行步骤 d 并返回。
      b2. 若 apply 为空：worker 自己写 `manifest.cached.json`（临时+rename）与 `state.json`（临时+rename）← 本轮完成标志。
      c. （仅 b1 路径）state.json 已由主线程在事务完成后提升，即为完成标志。
      d. 清理该 uuid 下非 new_base_sha 的旧 base 文件；清理 staging_dir
 10. 返回 RoundResult::Synced(RoundOutput)
```

> 为什么把 `state.pending.json` 交给主线程在事务末尾提升：若 state 晚于事务（旧设计：worker 等 ack 后才写 state），崩溃在「事务已把 P 改名为 Q 并写新内容」与「state 仍记 U@P、old base」之间时，下一轮 classify 会把 Q 当新文件（因为旧路径 P 消失、内容 sha 也不等于 base）→ 与远端 U@Q 冲突 → 产生重复笔记。把 state 提升纳入事务（journal 恢复时也一并提升）后，**任何事务中途的崩溃都会由 Recovery 收敛到「磁盘 = manifest = state」**，分类不再面对半重命名状态。

**apply 的统一生成规则（对账）**：规划完成后，不再在各决策表行里各自拼 apply，而是统一做一次「最终 manifest 对 物理磁盘快照」对账——对每个受影响或存在的 uuid：
- `final = new_manifest.entries[uuid]`（若 `!deleted`，记 `(final_path, final_plain_sha)` 与对应 bytes：本地已有则读本地/override，远端则有则下载解密）；`disk = snap.files` 中该 uuid 当前映射的本地路径（以 state.path 与 disk_sha 为准，**注意不是 override 逻辑 sha**）。
- 生成 ApplyOp：
  - 磁盘上该 uuid 无文件、final 存在 → `Write(final_path, bytes)`
  - 磁盘有、final 不存在（deleted 或无 entry）→ `Delete(disk_path)`
  - 两者都存在：path 与 sha 都相同 → 无；仅 path 不同 → `Rename(disk_path → final_path)`；仅内容不同 → `Write(disk_path, bytes)`（= final_path）；**都不同 → `Write(final_path, bytes)` + `Delete(disk_path)`**（不要在同一个 path 上同时发 Rename 与 Write——事务的 finals 每个 path 只能有一条）。
- 路径唯一性重命名（§8.2）产生的最终 path 变化同样经此对账自动产生 Rename/Delete+Write，不会遗漏；**对账必须在路径唯一性处理之后**执行（此时 new_manifest 与 new_state 已是最终路径）。
- 对账需要字节的 uuid（final 存在且与磁盘状态不一致/磁盘缺失），planner 必须把所需远端 blob 加入 `blob_downloads`，或从本地磁盘/override 读取；对账时磁盘路径映射：已有 uuid 用 state.path（及 snap 中对应文件），新 uuid 用 classify 给出的 path。
- 这样覆盖了「override 已进 manifest 但磁盘还没落」的情形（磁盘 sha 落后 → 自动生成 Write，保证 state 提交前磁盘追平，修复了此前会丢 override 编辑的漏洞）。
- 另外对 `Write`/`Delete`/`Rename` 涉及的所有路径（含 Rename.to），在 `disk_snapshot` 中记录 scan 时物理磁盘状态（`LocalFile.disk_sha`）。

**单条错误与整轮错误的界分**：`TooLarge`（>64MiB）、`InvalidPath`、`OsPath`（目标平台落盘失败）→ **per-uuid 跳过**：该 uuid 不进 new_manifest（保留 remote 原 entry；本地 state 该 uuid 保持旧 base，下轮重试），记入 `stats.skipped` 并让 UI 状态/日志显示「跳过：<path>（原因）」；其它条目照常提交。只有网络 / 认证 / 服务端 / 解密失败 / manifest 校验失败 / `RemoteReset` / `RollbackSuspected` 才 `Fatal` 中止整轮（不动本地）。

**apply 事务见 §8.6**（staging + journal）；崩溃收敛表见 §8.6 末尾。

### 8.2 单 uuid 合并决策表

对每个 uuid 取（uuid 全集 = state.notes（含 gone）∪ changes ∪ remote.entries）：
- `B`：state 记录（`base_sha: Option`、`base_path: Option`、`path`、`gone`），可能为 None（新）。
- `L`（来自 classify + snap）：
  - `L_same`：记录存在（`!gone`）、本地存在且 `sha == base_sha && path == base_path`（`base_sha` 非空）；
  - `L_edit{path, sha}`：记录存在（`!gone`）、本地存在，但内容或 path 至少一项变了；
  - `L_del`：记录存在（`!gone`）、本地文件不存在；
  - `L_none`：state 无记录且本地没有（= 新设备首同步 / 远端新增）；
  - `L_gone`：state 记录 `gone == true` 且本地没有（`Gone` 变更）；planner 按表中 `gone, R_*` 行处理。
- `R`：远端 manifest entry：`Present{path, plain_sha, blob, deleted}` / `Absent`。相对 `B` 归约为：
  - `R_same`：`R` 存在 `!deleted` 且 `B` 存在且 `plain_sha == base_sha && path == base_path`（`B` 无 base 时不成立）；
  - `R_edit`：`R` 存在且非 tombstone，但内容或 path 变了，或 `B` 无 base（新设备/新条目见到即为 `R_edit`）；
  - `R_del`：`R.deleted == true`；
  - `R_none`：远端 manifest 无此 uuid。

「新 state」列中的 base 均含三件套：`base_sha = 同步后内容 sha`、`base_path = 同步后最终 path`（Option）、`path = 本地路径`；`gone` 同上。表中 `R.sha` 即 `R.plain_sha`。**「本地 apply」列是语义提示；最终 ApplyOp 一律由 §8.1 的「最终 manifest vs 物理磁盘」对账统一生成**（含 path 唯一性重命名产生的效果、override 未落盘的补写）。

| 情形 | 处理 | 新 manifest entry | 本地 apply（语义） | 新 state |
|---|---|---|---|---|
| L_none, R_none | 两端都没有 | 无 | 无 | 删记录 |
| L_none, R_edit | 远端新增（新设备首同步 / 本设备未见过的远端条目） | 保持 R | 下载写文件 | 建记录 base=R（含 path） |
| L_none, R_del | 远端 tombstone 且本地无 | 保持 tombstone | 无 | 建 gone 记录（path=R.path，base_sha=null，便于同一路径重新创建时复活） |
| L_same, R_same | 无变化 | 保持 | 无 | 不变 |
| L_same, R_edit | 仅远端改 | 采用 R | 下载写文件（path 变则 rename/删旧） | base=R |
| L_same, R_del | 远端删 | 保持 tombstone | 删本地文件 | gone |
| L_same, R_none | 远端丢了该条（只有 `allow_remote_reset` 的显式重置流程才会遇到，否则 404 已 Fatal） | 重新建立 entry（path=L.path；`find_reusable_blob` 命中则复用，否则上传 L blob） | 无 | base 重置为 (L.sha, L.path) |
| L_edit, R_same | 仅本地改。**内容未变、仅 path 变**（`sha == base_sha`）：entry.path = L.path，复用原 blob、不上传；**内容变了**：新 entry path=L.path，blob 用 `find_reusable_blob(manifest, L.sha)`，无则上传新 blob | 无（本地已是 L） | base_sha=同步后内容，base_path=L.path |
| L_edit, R_none | 本地改/新笔记且远端无此条（首次上传、或远端被重置后重建） | 新 entry path=L.path，blob 用 `find_reusable_blob`，无则上传 | 无（对账按磁盘） | base=(L.sha, L.path) |
| L_edit, R_edit | 两边都改（内容、path 各自三路；见 §8.3） | 合并结果 entry（含 history） | 见 §8.1 对账 | base=合并结果（sha+path） |
| L_edit, R_del | 删 vs 改 → 保留修改（复活） | 新 entry deleted=false，采用 L 内容/path；history=R.history | 无 | base=(L.sha, L.path) |
| L_del, R_same | 仅本地删 | 置 deleted=true（tombstone，保留 blob/plain_sha/size/history） | 无 | gone |
| L_del, R_edit | 本地删 vs 远端改 → 保留修改（复活） | 保持 R（deleted=false） | 下载写文件 | base=R |
| L_del, R_del | 都删 | 保持 tombstone | 无 | gone |
| L_del, R_none | 新建又删了，远端从没见过 | 无 | 无 | 删记录 |
| L_gone, R_none | 本地已删、远端已无此条（远端重置场景） | 无 | 无 | 删记录 |
| L_gone, R_edit | 本地已删、远端被别的设备复活/修改 | 保持 R | 下载写文件 | 活跃记录 base=R |
| L_gone, R_del / L_gone, R_same | 两边都已删 | 保持 tombstone | 无 | 保持 gone |

**history 保留通则**：由 R 派生（保持 R / 复活 R / 仅改 path）→ `history = R.history`；由 L 派生且 R 存在（含 tombstone）→ `R.history`，否则 `[]`；内容合并（L_edit,R_edit）→ §8.3 规则（R.history + 本轮 losers，按 plain_sha 去重）。

**确定性复用 blob 规则** `find_reusable_blob(manifest, plain_sha) -> Option<blob>`：遍历 `manifest.entries` 全部条目（**包括 tombstone 与每条 `history[]`**），收集所有 `plain_sha` 相同者的 `blob`，取**字典序最小**的一个；无则 None。两端遍历同一份 remote manifest 得同一结果（不依赖 HashMap 顺序）。§8.2/§8.3 共用此函数。

补充：
- **新设备按 path 配对（严格限定）**：仅当本设备对该 `sync_id` 是**首次同步**（`state.last_etag.is_none() && state.last_seq == 0 && state.notes.is_empty()`）且本地已有文件时，才把「远端同 path 的 entry」与本地 New 按 path 配对（本地文件视为该 uuid 的 `L_edit`，无 base 与 `R_edit` 合并 → §7.5 无 base 二选一 + losers 进 history）。**非首次同步**时新出现的本地文件一律分配新 uuid：与远端已有同 path 条目冲突时走下面的路径唯一性重命名（不再按 path 吞并）。
- **路径全局唯一性**：构造 new_manifest 后检查所有 `!deleted` entry 的 path 重复：
  1. 分组，按 **uuid 字符串字典序**排序：第一个保留原 path；其余依次从 `n = 2` 开始尝试 `add_suffix(path, n)` 直到该候选不在**所有现存 live path 集合（含其它未冲突条目与已被分配的候选）**中；`add_suffix`：无扩展名（最后一个 `/` 后不含 `.` 或只有首字符为 `.`）→ 直接追加 ` (n)`；否则在最后一个 `.` 前插入 ` (n)`（`a.md` → `a (2).md`，`dir/a.tar.gz` → `dir/a.tar (2).gz`）。
  2. 把被改名的 entry.path 改为候选；**同时**把 new_state 中对应 uuid 的 `path`（及 base_path，若它是本地已有条目的同步后路径）改为候选。磁盘上的效果由 §8.1 对账自动生成（本地文件 Rename / 远端内容 Write 到新 path + 删旧 path），不会遗漏。
  3. 规则只依赖 uuid 与当前 manifest 路径集合 → 两端算出一致结果。
- 单条错误（`TooLarge`/`InvalidPath`/`OsPath`）→ **per-uuid 跳过**（§8.1 步骤 6/7）：该 uuid 保留 remote 原 entry、state 旧 base 不动，`skipped` 上报 UI；其余照常提交。

### 8.3 两边都改（L_edit + R_edit）细节

```
// 1) 内容
base_bytes  = base 若存在且校验通过 else None
local_bytes = read_local(L.path, L.sha, overrides)                 // 读到的 sha 与快照不一致 → LocalChangedRace
remote_bytes = if R.plain_sha == L.sha { local_bytes.clone() } else { decrypt_blob(download(R.blob)) }   // 签名含 sync_id

if L.sha == R.plain_sha:
    merged = local_bytes; conflicts = 0; losers = []
else if Kind == Asset:
    merged = if sha256_hex(local_bytes) >= sha256_hex(remote_bytes) { local_bytes } else { remote_bytes }
    conflicts = 1; losers = [输家 bytes]
else:
    m = merge_note(base_bytes, &local_bytes, &remote_bytes)
    merged = m.text; conflicts = m.conflicts; losers = m.losers

merged_sha = sha256_hex(merged)

// 2) path（与内容独立的三路；base_path: Option<String>）
path_l_changed = match base_path { Some(bp) => L.path != bp, None => true }
path_r_changed = match base_path { Some(bp) => R.path != bp, None => true }
chosen_path =
    if path_l_changed && !path_r_changed { L.path }
    else if path_r_changed && !path_l_changed { R.path }
    else if path_l_changed && path_r_changed {
        if L.path == R.path { L.path }
        else if sha256_hex(L.path) >= sha256_hex(R.path) { L.path } else { R.path }   // 确定性裁决
    } else { base_path.unwrap() }   // 仅当 base_path 为 Some 且两边都没改时才走到这里

// 3) blob：不复用就上传（find_reusable_blob 见 §8.2：遍历全部 entries 含 tombstone/history，取 blob 字典序最小）
if merged_sha == R.plain_sha { blob = R.blob; 无需上传 }
else if merged_sha == L.sha {
    match find_reusable_blob(&manifest, L.sha) { Some(b) => blob = b,
        None => { ct = encrypt_blob(VEK, vault_id, sync_id, local_bytes); blob = ct.hash; 加入 blob_uploads } }
} else { ct = encrypt_blob(VEK, vault_id, sync_id, merged); blob = ct.hash; 加入 blob_uploads }

// 4) history
entry = Entry { kind, path: chosen_path, blob, plain_sha: merged_sha, size: merged.len(), deleted: false,
                history: push_history(R.history /*与 L 侧无 history*/, losers) }
// push_history：每个 loser 先 encrypt_blob 上传到 blob_uploads，append HistoryRef{blob, plain_sha=sha256(loser)}；
// 若该 sha 已在 history 中则跳过；超 8 条 remove(0)。

// 5) state：base_sha = merged_sha, base_path = Some(chosen_path), path = chosen_path（同步成功后）
//    （本地磁盘 ApplyOp 不在这里生成：统一由 §8.1「最终 manifest vs 物理磁盘」对账产生）
```

- `base_path == None` 的情形（无 base 的三路：新设备首次同步按 path 配对、gone 复活后 base 被清空等）：两边 path 都视为“改过” → 若 `L.path == R.path`（按 path 配对的情形必相同，或者复活时同路径）取它；否则按 `sha256_hex(path)` 确定性裁决。
- **比较字节时机**：`merged` 是 `merge_note` 按 §7.2 规范化后输出的字节（含 EOL/BOM 恢复），直接作为新内容上传/落盘；不再与规范化前的 local 做多余比较。
- **双端对称性检查**：设备 A 上 local=l1、remote=r1；设备 B 上 local=r1、remote=l1。`merged`、`chosen_path`、`merged_sha`、`losers` 必须算出相同值（`merge_note` 对称；path 用 sha 比较顺序无关）。
- **history 一致性规则**：`entry.history` 只能由「当前远端 entry 的 history」+ 本轮 losers 组成（本地未提交的修改从不携带 history）；`push_history` 按 `plain_sha` 去重且顺序固定为「先原 history，再按 [local, remote] 顺序的 losers」。于是：A 以 remote=r1 合并提交后 history = R.history(r1)+losers；B 下一轮拉到该新 entry，`merge(r1, m1) == m1`（幂等），losers 与已写入者按 sha 去重 → history 与 A 一致。✔

### 8.4 首次启用（远端无 manifest）

- `get_if_changed(..., None)` → 404 且 `state.last_etag == None && state.last_seq == 0` → remote = 空 Manifest。（曾同步过的 state 遇到 404 是 `RemoteReset`，见 §8.1 步骤 1，**不**走本节流程。）
- 用 `open_or_create_vault`（§4.1）：首次 `put_create vault.json`，`PreconditionFailed` 说明他人已创建 → 重新 GET 校验口令。
- 规划：全部本地文件作为 `L_edit, R_none` → 上传全部 blob（`encrypt_blob` 带 sync_id AAD）→ `put_create manifest`（etag 空，body 用 `manifest_aad(vault_id, sync_id)`）；412 → 说明有别的设备同时初始化：重新 fetch 再走正常合并。
- 成功后写入 last_etag、last_seq=1、last_manifest_sha 与 manifest.cached.json。

### 8.5 history 的使用

- 合并放弃一侧的完整版本时写 blob 记录 hash（§8.3）。M2 可在 UI 提供「这篇笔记的自动合并记录」列出 history blob 解密后的只读预览；M1 只存不展示（保证不丢）。

### 8.6 本地 apply 事务（staging + journal）与崩溃恢复

主线程执行 ApplyRequest 时，**不允许逐条裸操作**（Write 与 Rename 同路径、互换/链式 rename、写到一半崩溃都会留孤儿/重复文件）。统一按下面的幂等事务执行：

**staging 命名（确定性，恢复时无需额外记录）**
- 暂存路径：同目录下隐藏文件 `.<basename>.syncstage-<seq>`（以 `.` 开头 → `scan`/`is_note_file` 都会忽略；同一目录内 rename 原子、不跨卷）。
- 事务/日志位置（都在 state_dir，不在库目录）：
  - `staging/<seq>/<idx>.bin`：本次事务所有 `Write` 的字节（worker 在发 ApplyRequest 前写；主线程 rebase/改写 bytes 时**改写对应 staging 文件并更新日志的 sha**，然后再动库目录）。
  - `apply-prepare.json`（worker 写，主线程校验通过并完成 op 改写后**原子 rename 提升为** `apply-journal.json`，然后才开始动库目录）：
    `{ v:1, seq, finals: [ {path, source: Bytes{idx, sha} | RenamedFrom{from, sha} }, ... ], deletes: [path...], affected: [path...] }`。
    `affected` = 所有 finals 的 path、所有 RenamedFrom 的 from、所有 deletes；`sha` = 目标内容 sha256。
  - 语义：`apply-prepare.json` 存在但无 `apply-journal.json` = **还没动过库目录**（校验失败/崩溃在提升之前）→ 下轮直接删除 prepare、pending 文件与 staging，正常重算；`apply-journal.json` 存在 = **已开始/可能已完成部分落盘** → 下轮必须先 Recovery。
  - `manifest.pending.json` / `state.pending.json`：worker 在发 ApplyRequest 前写好但**不生效**；主线程在事务成功（含 Recovery）末尾原子 rename 覆盖真正的 `manifest.cached.json` / `state.json` —— 这样 state 与磁盘的最终态同属一个事务，不存在「磁盘已改名重排、state 还记旧路径」的窗口（否则下一轮 classify 会把改名后的新文件当新笔记，造成重复）。

**事务执行（主线程，`apply_remote_ops` 内）**
1. 校验：对 `affected` 中每个 path，磁盘现状（不存在 / sha）必须属于 `{ disk_snapshot[path], sha256(local_base[path]) }`；任一不符 → 不改盘、不提升日志，回 `ok=false`（worker 删 prepare/staging，重跑）。
2. 主线程按 §9.4 改写与当前打开笔记相关的 op（rebase / 撤销 Delete / Rename 改 Write+Delete），改写对应 staging 文件与 prepare 的 sha；然后 `rename(apply-prepare.json → apply-journal.json)`（提升点：此后动库目录）。
3. **先统一把受影响路径挪进暂存（幂等）**：对 `affected` 中每个在物理磁盘上存在的 path：
   - 若该 path 是某条 final 且磁盘当前内容 sha 已等于该 final 的目标 sha → **保持不动**（崩溃恢复时它已装好）；
   - 否则若 `stage(path)` 尚不存在 → `fs::rename(path, stage(path))`（原位置已不存在则跳过）。
   （Write/Rename/Delete 的源与目标一视同仁先挪走，避免 Write 与 Rename 同路径互相覆盖。）
4. 安装 finals（按 path 字典序遍历，幂等）：
   - `Bytes{idx, sha}`：若 `path` 已存在且 sha 等于目标 → 跳过；否则把 `staging/<seq>/<idx>.bin` 复制到目标同目录临时文件 → `fs::rename(tmp, path)`（目录不存在则 `create_dir_all`）。
   - `RenamedFrom{from, sha}`：若 `path` 已存在且 sha 等于目标 → 跳过；否则 `stage(from)` 存在 → `fs::rename(stage(from), path)`；`stage(from)` 与 `path` 都不存在 → 记日志（该 uuid 下轮按分类/合并收敛）。
5. 删除 `deletes` 对应暂存文件（若有）以及 `affected` 中残余暂存文件。
6. **提升 pending 状态**：`rename(manifest.pending.json → manifest.cached.json)`、`rename(state.pending.json → state.json)`（均在 state_dir；原子）。此后 磁盘 == 新 manifest == 新 state。
7. 删除 journal/prepare、清空 `staging/<seq>/`。随后 `reload_from_disk`（§9.4）。回 `ok=true`。

**恢复（worker 在 round 开始检查 state_dir）**：
- 有 `apply-journal.json` → 发 `SyncEvent::RecoveryRequest{journal, ack}`；主线程执行：
  - 按同一算法从第 3 步重放到第 7 步：对 journal 的 `finals`/`deletes`/`affected` 直接构造事务（不再校验 `disk_snapshot`——崩溃后现状本就可能是中间态）；已经装好的目标（sha 相符）跳过；暂存文件缺失且原位置也缺失的条目记日志（该 uuid 下轮按分类/合并收敛）；末尾同样提升 pending 文件并删除 journal。
  - 完成后 worker **重新从磁盘加载 state.json / manifest.cached.json**，再继续正常 round（此时若 state 已提升，通常直接 Unchanged）。
- 只有 `apply-prepare.json`（无 journal）→ 直接删除 prepare、pending 文件与 `staging/<seq>/`，继续正常 round（库目录未被触碰）。
- **恢复时机**：解锁后、worker 开始正常同步前的第一件事就是检查并执行 Recovery（应早于用户编辑该库；若启动时库处于 `Locked`，UI 提示解锁后先恢复再放行编辑/同步）。

**崩溃点收敛分析**（I4/I6；`base/` 内容寻址 `base/<uuid>/<base_sha>`，轮开始按 state 的 `base_sha` 读，所以 a 写了新 base 不影响下一轮拿到旧 base `b`）：

| 崩溃点 | 磁盘 / state 状态 | 下一轮行为 |
|---|---|---|
| manifest 已提交，a/b1 未执行（无 journal、无 pending，但 commit-intent 在） | 本地旧态、state 旧 base `b`、remote = m1 | 步骤 0a：intent 匹配远端 → 不重算 merge，直接以 m1 为目标走对账事务 + 提升 state → 收敛（§8.7） |
| a 已执行、b1 未执行 | 同上（多一个新 base 文件，无害） | 同上 |
| b1 已写 pending/prepare，主线程校验失败 → 被删除 | 本地旧态、state 旧 base | `LocalChangedRace` 重跑 → 同上 |
| prepare 已提升为 journal，事务中途崩溃（含 Write/Rename/Delete 任意混合、pending 未提升） | 磁盘可能混合；state 仍旧 | 步骤 0b：Recovery 按 journal 幂等完成事务并提升 pending → 磁盘 = manifest = **state** = m1；随后 round：本地=远端=state → Unchanged |
| 事务完成、pending 已提升但 journal 未删 | 磁盘=state=manifest=m1，journal 残留 | 0b：Recovery 重放（全部幂等跳过）→ 删 journal → Unchanged |
| 事务完成后、提升 pending 前崩溃 | 磁盘=m1，state 旧、journal 在 | 0b：Recovery 提升 pending → 收敛 |
| apply 为空（b2 路径）时崩溃在 state 写入前后 | 磁盘按旧 base；state 可能旧或新 | 旧：幂等重算；新：本地=远端=state；都不会出现半重命名（因为无文件变动） |

**事务与 override 的关系**：apply 的对账基准是物理磁盘（§8.1）；凡 override 内容进入 manifest 但磁盘尚未落定的笔记，都会因磁盘 sha ≠ final sha 而生成 `Write` 进入本事务 → 保证 `state.json`（步骤 c）写下时磁盘已等于新 base（除非主线程 rebase 发现用户期间又输入，此时磁盘为 rebased，下轮作为本地修改推上去）。

### 8.7 commit-intent：崩溃后不重算 merge（替代对幂等性的依赖）

**问题**：原崩溃表假设「manifest 已提交但 state/apply 未完成」时，下一轮 `merge(b, l1, m1)` 会幂等得到 m1。§7.4 的 property test 已证明文本合并不幂等——该窗口可能算出 m' ≠ m1 并再次提交，导致内容漂移/丢失另一侧改动。

**方案（本地 intent 日志，落在 state_dir）**：
1. 第 8 步 PUT manifest **之前**，写 `commit-intent.json`（原子 rename）：
   `{ v:1, seq, body_sha256, manifest: <new_manifest 明文 JSON>, new_state: <new_state JSON>, new_etag_hint: None }`
   （manifest 明文可能较大；与 pending 一样属于本地明文缓存，与笔记同级信任。）
2. PUT 结果：
   - `Written{etag}` → 更新 intent 的 `new_etag_hint = etag`（或直接进入步骤 9；保留 intent 直到 state 提升完成）；
   - `PreconditionFailed`（412）→ **删除 intent**，返回 RetryConflict（这次提交没成功，重算合法）；
   - 其它可重试错误经 s3 重试后仍失败 → 删除 intent（PUT 未成功；若实际已写入但响应丢失，下一轮按下方恢复规则会识别为已提交）。
3. 步骤 9 成功提升 pending state 后删除 intent。步骤 9 全部走 ApplyRequest 的事务路径时，intent 的删除放在主线程事务末尾（与删除 journal 同处）。
4. **轮开始恢复（步骤 0a，在 0b 之前）**：若 `commit-intent.json` 存在：
   - `GET manifest.bin`（无条件）；
   - 若远端 manifest 解密后的 `entries` 与 `seq` **等于** intent.manifest（逐字段相等）：说明上次 PUT 已生效 → **不重算 merge**：
     a. 用 intent.manifest/new_state 构造对账 ops（最终 manifest vs 物理磁盘），写 prepare/pending 或直接走 ApplyRequest 事务（主线程按 §9.4 rebase 规则处理当前打开笔记）；完成事务 + 提升 pending state/cached（last_seq/last_manifest_sha 用 intent 的 body_sha256 与 seq）→ 删 intent → 本轮返回/继续（后续通常 Unchanged）。
     b. 若磁盘已与 intent.manifest 一致（崩溃在提升之后）→ 只提升 state/cached、删 intent。
   - 若远端 manifest 存在但 `seq > intent.seq`：别人基于我们的提交又提交了 → 先按 a 把本地推进到 intent 状态（base = intent.manifest），再正常 round 采用远端（base==local 快速路径）。
   - 若远端 manifest 缺失或 seq <= intent.seq 但内容不等：PUT 未生效 → 删除 intent，正常走步骤 1。
5. 这样「自己提交的结果」永远不会作为 remote 喂回 `merge(b, local, remote)`；设备只在 local≠base 且 remote 不含自己的未提交改动时 merge。并发双方各自提交被 CAS 串行化后，另一方下一轮 base==local（它自己已提交的那份）→ 快速路径直接采用对方合并结果，不触发 re-merge。

**测试要求**：模拟器新增场景——在「写 intent 后 PUT 成功」与「PUT 成功但未写 state」各点崩溃，重启后断言**不再调用 merge 且内容等于提交的 m1**；412 后断言 intent 被删且能正常重算。

---

## 9. 与现有应用集成

### 9.1 现有代码上下文（已核对）

- `NotesApp`（`src/app.rs:439`）；自动保存：`schedule_save` + `flush_save`（debounce 350ms，`store.save(&note)` 返回 `new_id` 表示改名）；外部改动轮询 `poll_disk`（`POLL_EVERY = 1.5s`，比较 `store.fingerprint()`）；后台任务模式：`std::thread::spawn` + `cx.spawn` 每 25–100ms `try_recv`（见 `ai_request`，`src/app.rs:3544`）。
- 设置持久化模式：`AiConfig`/`RunnerConfig` 各自 `save(root)` 到 `.conf/`；凭据目前明文存配置（同步的 S3 密钥要用 keychain）。
- `Library { id, name, dir, path, builtin, hidden }`（`store.rs:86`）；库根 `Library::disk_root(app_root)`。
- `Store::save` 内部：按标题生成文件名、临时文件 + rename；`move_note`、`trash`、`restore_trash`、`purge_trash`、`delete_folder` 都在 store.rs。

### 9.2 新增：`SyncController`（放在 `src/sync.rs`，应用侧薄桥）

```rust
pub struct SyncController {
    // 非敏感配置（每 library.id 一条）持久化在 .conf/sync-config.json
    pub configs: HashMap<String, SyncLibConfig>,
    // 运行态
    pub rx: std::sync::mpsc::Receiver<SyncEvent>,
    pub worker: Option<std::thread::JoinHandle<()>>,
    pub status: HashMap<String, SyncStatus>,   // UI 用
    pub last_log: Vec<String>,                 // 最近 50 条
}
#[derive(Serialize, Deserialize, Clone, Default)]
pub struct SyncLibConfig {
    pub enabled: bool,
    pub sync_id: String,        // 远端 prefix 下的子目录
    pub endpoint: String, pub region: String, pub bucket: String, pub prefix: String,
    pub access_key_ref: String, // keychain 账号名；secret 同样存 keychain
}
pub type ApplyAckSlot = Arc<(Mutex<Option<bool>>, Condvar)>;   // 本轮 apply 的 ack 通道（每轮新建）

pub enum SyncEvent {
    Status { library_id: String, status: SyncStatus },
    ApplyRequest { library_id: String, data: ApplyRequestData, ack: ApplyAckSlot },   // §8.1/§8.6
    RecoveryRequest { library_id: String, journal: PathBuf, ack: ApplyAckSlot },      // §8.6 崩溃恢复
    Log { library_id: String, line: String },
}
pub enum WorkerCmd { Wake { overrides: BTreeMap<String, Vec<u8>>, gen: u64 }, Renamed { old: String, new: String },
                     Probe, Stop, SetVault(VaultKey) }
pub enum SyncStatus {
    Disabled,
    Locked,                                     // 已启用但尚未输入口令解锁（启动时）
    Idle { last_ok: u64 },
    Syncing { done: usize, total: usize },      // 首次全量时的进度
    Retry { reason: String },                   // 临时失败/412 重试中
    Error(String),
    NeedsProbe,
}
```

线程模型（复用 `ai_request` 的模式）：
- **解锁**：应用启动时读到 enabled 的库但内存无 `VaultKey` → 状态 `Locked`，UI 弹口令框（或用户已在设置里选择「存 keychain 自动解锁」则启动时后台读取）；解锁成功（`open_or_create_vault`）后才 `spawn_worker`。解锁失败计数限速（3 次后等 5s）。
- 每个启用的库一个常驻 worker 线程：阻塞等待 `mpsc::Receiver<WorkerCmd>`（`Wake { overrides }` / `Renamed{old,new}` / `Stop` / `Probe` / `SetVault(VaultKey)`），`recv_timeout(20s)` 超时自动做一次远端轮询；处理完一轮后 `tx.send(SyncEvent::…)`。同一时刻只有一轮。
- **轮内重试**：`RetryConflict`（412，用户没在期间改内存）→ 立即重跑（间隔 100ms、指数退避，最多 5 次）；`LocalChangedRace`（含 ok=false）→ **不要用旧的 overrides 自行重试**：worker 结束本轮上报状态；主线程在 `apply_remote_ops` 返回 false 时递增 gen 并立即发一个 fresh `Wake{overrides: 当前内存, gen}` 驱动下一轮。5 次仍失败 → `Status::Retry`，等下一个触发/定时器。`Fatal` → `Status::Error`（Auth/Config 不自动重试，等用户改设置）。
- **Apply 的 ack 通道**：worker 发 `ApplyRequest{ack}`（或 `RecoveryRequest`）后，在**独立的 `ApplyAckSlot`（Condvar，超时 30s）上等待**，不再从 `WorkerCmd` 队列读 ack —— 这样等 ack 期间到达的 `Wake/Renamed` 仍留在队列里按序处理，不会错位。主线程处理完调 `ack.set(ok)`（`Some(true/false)` + `notify_all`）。
- 应用侧 `cx.spawn` 任务每 100ms drain `rx`（照抄 ai_task 的循环）：`Status` → 更新 `self.sync_status` + `cx.notify()`；`ApplyRequest` → 调用 `apply_remote_ops(...)` 后 `ack.set(ok)`；`RecoveryRequest` → 调 `recover_journal(journal)` 后 `ack.set(ok)`；`Log` → push。**注意**：`apply_remote_ops` 要调 `reload_from_disk(window, cx)`，drain 任务必须用带 window 的上下文启动（`cx.spawn_in(window, …)` / 持有 `AnyWindowHandle` 用 `update_in`），不能照抄 `ai_task` 的无 window `cx.spawn`（`ai_request` 只是不需要 window）。
- **同一时段只允许一个库执行 ApplyRequest**：worker 等 ack 期间主线程菜单操作仍可进行（单线程排队），其他库的 worker 各自等待自己的 ack（都在各自 100ms drain 里被服务）。
- **overrides 随轮传递，不设可变共享槽**：`Wake{overrides, gen}` 是命令参数；worker 在 `ApplyRequestData.local_base` 里回传它本轮实际用到的 local 侧原文。主线程**只**用 `local_base` 做 rebase，不再保存「最新 overrides」——避免 round 进行中新的 Wake 到来把它覆盖（曾导致误判「用户没输入」并丢失新输入）。`Wake2` 排队给下一轮。
- **过期 override 丢弃（gen 机制）**：`SyncController` 持有 `latest_gen: Arc<AtomicU64>`，每发一次 `Wake` 递增并随命令带上；`apply_remote_ops` **结束（成功或失败）后**都递增一次并补发一个 `Wake{overrides: 当前内存, gen}`（§9.4）。worker 取出队首 `Wake` 时，若 `gen != latest_gen.load()` → 视为「只是一个触发信号」，本轮 `overrides` 用空表（磁盘即真相）；否则用其 `overrides`。这防止「ApplyRequest 之后才被消费的旧 Wake 携带过期 buffer」把刚合并好的远端改动覆盖掉。
- worker 需要应用内存里的 dirty 文本：`Wake` 命令携带 `overrides: BTreeMap<String, Vec<u8>>`，由主线程在发送时用当前 `Note` 构造：
  - 遍历 `self.notes` 中 `dirty == true` 的（外加 `pending_save` 指向的）→ `path = note.id`（就是库相对路径，与 sync path 一致）→ bytes = `store::compose_file(&note.yaml, &note.body).into_bytes()`。
- 应用内改名即时上报：`flush_save` 里 `new_id != id` 以及 `move_note` 成功时，调用 `sync.notify_rename(old_path, new_path)`（发 `WorkerCmd::Renamed`）。worker 收到后**立即**在内存 state 中把 `path == old_path && !gone` 的记录改为 new_path（不动 base_path；找不到则忽略）并**立刻落盘 state.json**（临时+rename）——不等下一轮，防应用崩溃丢映射。`trash/restore/purge` 同理发 `Wake` 即可（扫描会看到）。
- **进度**：首次全量上传/下载期间 worker 每隔完成 N 个 blob（或每 200ms）发一次 `Status::Syncing{done,total}`；每轮开始发 `Syncing`，结束/失败发 `Idle`/`Retry`/`Error`。
- **停止（避免 join 死锁）**：设置页停用/删除库/应用退出 →
  1. 设置控制器 cancel 标志（`AtomicBool`）；若 `SyncController.inflight_ack` 有在途 apply，立刻 `ack.set(false)`；
  2. 发 `WorkerCmd::Stop`；
  3. `join()` 前循环 drain `rx`：对期间出现的任何 `ApplyRequest/RecoveryRequest` 一律 `ack.set(false)`（不再执行），直到线程退出（最多再等 30s）。worker 收到 ack=false 结束本轮、读出队列里的 `Stop` 退出。**绝不允许「UI 线程先 join，再等 ack 队列」的顺序**（会死锁，因为 ack 只能由 UI 线程发出）。

### 9.3 触发点（逐处列出改哪里）

| 现有函数（src/） | 改动 |
|---|---|
| `app.rs::flush_save`（保存成功、含改名） | `if new_id != old_id { sync.notify_rename(...) }`；`sync.wake(build_overrides(self))` |
| `app.rs::move_note`（约 1632 行）周围 | 成功后 `sync.notify_rename(note.id, new_id)` + `wake` |
| `app.rs::trash_restore` / `trash_purge` / `trash_empty`（2695–2740） | 成功后 `wake` |
| `app.rs::delete_folder_notes` / 删除库 / `move_to`（library 移动） | 成功后 `wake`；移动库目录时若启用同步需先停 worker（或按 state_dir 跟随 library.id，库根变了 worker 重新打开） |
| `app.rs::poll_disk`（`fingerprint` 变化分支） | `wake`（外部编辑） |
| `app.rs::new/init` 启动 | 对 `configs` 中 enabled 的库 `spawn_worker`，并 `wake` 一次 |
| 编辑器图片插入 / assets 写入处 | 写入后 `wake`（扫 assets 即可） |
| `app.rs` 结构体 | 新增 `sync: SyncController` 字段；初始化在 `NotesApp::new` |
| `store.rs` | **不需要改逻辑**（只读它、调用它的 compose_file）；sync 自己不调 store |

### 9.4 主线程应用远端操作 `apply_remote_ops`（含 dirty buffer rebase）

**为什么必须在主线程**：worker 写盘与 350ms 的自动保存 `flush_save` 会竞争同一文件——worker 刚写入合并结果 m1，
延迟的 flush 又把内存里的旧 buffer l1 盖回磁盘，下一轮就会把 l1 当作本地修改推上去、丢掉远端改动。所以
磁盘 apply + 内存/编辑器更新放在同一个 UI tick 里完成，worker 等 ack 后才写 state。

**直接复用现有代码（已核对 `src/app.rs`、`crates/leaf-editor/src/embed.rs`）**：
- `NotesApp::reload_from_disk(window, cx)`（`app.rs` 约 1039 行）：`store.scan()` 重建 `notes`、重建 `extra_folders`/`selected`、`editor_note = None` 后调 `open_editor` 用磁盘内容重建编辑器。**它已覆盖标题/front matter/正文/编辑器重建的全部逻辑**（`EditorEvent::Changed` 里的 `props/title` 同步也包含在 `open_editor` 的 `from_markdown` 里）。
- `leaf_editor::EditorState::replace_note_body_markdown(md, window, cx)`（`embed.rs:762`）存在，但它只换正文、不动 title/props，且内部 `changed()` 会触发 `EditorEvent::Changed` → 被订阅者当成用户编辑再次 `schedule_save`。**因此 v1 不用它，统一走 `reload_from_disk`**（代价：远端合并替换编辑器会重置撤销历史、滚动位置——可接受，并在测试中确认不触发保存）。

```rust
// 由 UI 线程处理 SyncEvent::ApplyRequest { data, ack }（返回前 ack.set(ok)）：
fn apply_remote_ops(&mut self, library_id: &str, data: ApplyRequestData,
                    window: &mut Window, cx: &mut Context<Self>) -> bool {
    // ── 0. 校验（写盘前一次性完成；任何不符 → 删除 prepare 文件、不改盘、返回 false） ──
    //    对 data.disk_snapshot 每个 (path, expected)：磁盘现状（不存在 / Some(sha256_hex)）
    //    必须 == expected。（override 笔记的物理磁盘仍是旧内容，expected 就是那个旧 sha，
    //    所以合法通过；逻辑 sha 不参与这里的校验。）
    //
    // ── 1. 识别当前打开的笔记及其 local_base（rebase 公共祖先 = worker 本轮用的 local 侧原文）──
    //    open_note = editor_note / pending_save 指向的 Note（同一时刻最多一篇有未落盘编辑）
    //    P = open_note.id; current = compose_file(&note.yaml, &note.body).into_bytes()
    //    base = data.local_base.get(P)       // 有 override 时是 override 快照；否则是磁盘快照原文
    //    // current 与 base 的关系：current == base → 用户自快照后没再输入；
    //    // current != base → 用户在 worker 同步期间又输入了（current 是在 base 之上继续编辑出来的）。
    //    仅当 ops 中有 op 涉及 P（Write.path==P / Delete.path==P / Rename.from==P 或 to==P）才进入 2；
    //    否则完全不动 pending_save/编辑器/该笔记的保存定时器（它自己的 350ms flush 正常进行）。
    //
    // ── 2. 按 open_note 改写涉及 P 的 op（写盘前；同步更新 staging/journal）──
    case Write{P, M}:
    //    base = data.local_base.get(P)（Option；理论上 touched 笔记必有，缺失时退化为 merge_note(None, current, M)）
    //    final = if current == M || current == base { M }
    //            else { notes_sync::merge_note(base, &current, &M).text }   // rebase：新输入 + 远端合并
    //    op.Write.bytes = final；覆写 staging/<seq>/<idx>.bin 与 prepare 中该 Write 的 sha
    //    case Delete{P}:
    //        if current != base（同步期间又输入了）→ 撤销删除：op 改为 Write{P, current}（写盘保留新输入）
    //           （下一轮 classify：本地 Modified vs 远端 tombstone → L_edit,R_del 复活，不丢输入）
    //        else → 保持 Delete（用户没新输入）
    //    case Rename{P → Q}:
    //        if current != base → 把该 Rename 改为「最终状态 Q = current」：op 改为 Write{Q, current} + Delete{P}
    //        else → 保持 Rename（内容未变，事务内 rename）
    //    被改写的 bytes 一律先写进 staging/<seq>/<idx>.bin 并更新 prepare 的 sha。
    //
    // ── 3. 校验通过且 op 改写完成 → 把 apply-prepare.json 提升为 apply-journal.json（原子 rename），
    //       按 §8.6 事务步骤 3–7 执行（staging 全部受影响旧文件 → 安装 finals → 清理 → **提升 pending
    //       manifest/state** → 删 journal）。任一步 IO 失败：留下 journal（崩溃恢复会完成它），返回 false。
    //
    // ── 4. 成功后的内存/编辑器刷新 ──
    //    清掉 self.pending_save / self.save_task（仅当它指向被本次事务涉及的笔记）；
    //    先把 selected / editor_note / pinned / note_meta 里 Rename 的旧 path 映射到新 path
    //    （以及被改写为 Write{Q,current}+Delete{P} 的 open note 路径变化），
    //    再调 self.reload_from_disk(window, cx)：重新 scan、重建 notes、按磁盘内容重建编辑器
    //    （pending_save 已清 → open_editor 开头的 flush_save 是 no-op，不会覆盖刚写入的内容）。
    //    被删的当前笔记由 reload_from_disk 的「selected 不存在 → 选第一篇」自然处理。
    //
    // ── 5. cx.notify(); 返回 true ──
}
```

- 不保存 `self.fp` 也行：`reload_from_disk` 自己刷新 `fp = fingerprint()`，后续 `poll_disk` 不重复重载。
- 若 `flush_save` 在 ApplyRequest 到达之前就跑了：它把 override 内容写进磁盘，磁盘 sha 从 `disk_snapshot[path]` 变成 `sha256(local_base[path])`。校验规则因此定义为：磁盘现状必须 ∈ `{ disk_snapshot[path], sha256(local_base[path]) }`；且若磁盘内容已等于该 path 的目标内容，事务内对应条目幂等跳过（不重写）。
- 若 ApplyRequest 后用户继续输入：事务已把 rebased/current 写盘并 reload 成干净笔记；下一次 `schedule_save` 写的是 rebased+新输入；下一轮同步以 base=m1、local=rebased+新输入 → `L_edit, R_same` 推上去，不丢任何一边。
- **返回前维护 gen**：无论 ok 是 true 还是 false，主线程都递增 `latest_gen` 并发一个 fresh `Wake{overrides: 当前内存, gen: new_gen}`（成功：reload 后 overrides 通常为空；失败：携带当前内存，驱动重跑且不丢未落盘编辑）。
- 校验失败（ok=false）时主线程删除 prepare、manifest.pending.json、state.pending.json 与 staging/<seq>/（未动库目录、未生效任何 pending）；保留 journal 的只可能是「已提升后事务中途失败」的情况（交给 Recovery）。
- `ack.set(false)` 后 worker 不写 state（manifest 已提交无害）；若尚未提升 journal，prepare 被删、磁盘未动；若事务中途失败留下了 journal，则下轮先走 RecoveryRequest 收尾再重算，幂等收敛。
- 并发限制：worker 等 ack 只阻塞自己；UI 线程上的其它操作在消息循环里排队，不会与 apply 并发写盘。

**实现状态（v0.3.x 实际代码，与上面完整 ApplyRequest 设计的差异）**：
- worker 线程自己执行 `sync_round`（含磁盘 reconcile/apply，见 §8.6 journal）；UI 侧靠 `SyncController.busy` 门闩在同步期间让 `flush_save`/`poll_disk` 暂缓写盘，并把脏 buffer 作为 `overrides` 随 `Wake` 交给 worker。
- `RoundStats` 记录 `applied_ops` / `applied_paths`（本轮真正写到磁盘的笔记路径，含 rename 的 from+to；journal 恢复的路径也计入）。worker 只在 `applied_ops > 0 || registry_changed` 时发 `SyncEvent::Reload{overrides_used, focus_before, written_paths, ack}` —— **只上传自己刚打的字（`applied_ops == 0`）绝不触发 Reload**，否则重建编辑器会打断输入/丢焦点/打断输入法组合（v0.3.0 的「打字时焦点突然消失」根因）。
- UI `apply_sync_reload`：对本轮被 worker 写过的脏笔记做 `merge_note(base=overrides_used[id] 或 focus_before, current, 盘上合并结果)` rebase；对**没被 worker 写过**的脏笔记保留内存 buffer，写回磁盘后再 reload（不丢同步期间新输入、也不触发多余重传）。
- `reload_from_disk`：若当前打开的笔记在磁盘上的内容与编辑器已显示内容逐字节相同（`compose_file(yaml, body)` 比较），**保留现有编辑器 entity**（不重建 → 不丢焦点、不打断输入法组合）；必须重建时先记下 `window.focused(cx)` 是否指向编辑器，重建后 `window.focus(&新 focus, cx)` 恢复焦点。
- 合并语义：§7.4 的散文并集规则（两设备同位置并发输入两边都保留；front matter/代码/表格仍 LWW+history；行内插入排在新行插入之前）。
- worker 缓存解锁后的 `(VaultHeader, VaultKey)`（按 endpoint/region/bucket/prefix/口令哈希作 key，配置变化或本轮出错即失效），Argon2id 每配置只算一次而非每个 space 每轮一次；空闲轮询间隔 5s（远端改动无需等本机编辑即可在数秒内拉到）。

### 9.5 凭据存储

- keychain：`keyring::Entry::new("apple-notes-sync", &format!("{library_id}:secret"))` / `":access_key"`；设置页输入后写入，读取失败（无 keychain 权限等）→ 状态 `Error("无法读取凭据")`。
- 非敏感 `SyncLibConfig` 存 `<app_root>/.conf/sync-config.json`（不复用 settings.json，避免与现有结构纠缠；读取时忽略未知字段）。
- 口令**不存**；每次启动由内存持有的 `VaultKey`（解锁时输入一次口令 → unwrap → 内存保存，进程退出即失效）。若用户勾选「在此设备记住口令」，存的是 **恢复码形式的 VEK**（同样放 keychain，不存口令原文）：启动时跳过 Argon2 直接解锁；改口令不影响它（VEK 不变）；在设置里取消勾选即删 keychain 条目。

---

## 10. 设置 UI 与用户流程

设置页新增「同步」区块（放在库设置/文档库相关位置；样式沿用现有设置控件）：

1. **启用同步**（每个库一条）：
   - 先检查该库是否位于 iCloud Drive（`store::icloud_drive` / `in_icloud_drive(path)`）：是 → 禁用并提示「一个库不能同时使用 iCloud 与 S3 同步」。
   - 表单：服务商预设（AWS S3 / Cloudflare R2 / 缤纷云 / Backblaze B2 / MinIO / 自定义）→ 自动填 endpoint/region 模板；bucket、prefix、AccessKey、Secret、region、endpoint；「测试连接」按钮 → `probe()`，成功才允许「启用」。
   - 口令设置：输入两次（强度提示）；若该 prefix 已有 `vault.json` → 改为「输入现有口令」；成功 → 显示**恢复码**（只显示这一次，要求勾选「已保存」）。可选勾选「在此设备记住口令（存 keychain）」。
   - 启用后生成 `sync_id`，首次全量上传（状态条显示 `上传 x/y 个文件`）。
2. **启动解锁**：已启用同步的库在应用启动时若尚未解锁 → 状态 `Locked`，设置页/启动时弹口令框（输入口令或恢复码）；解锁后 worker 启动并立刻同步一次。若用户选择了「记住口令（存 keychain）」→ 启动时自动读取解锁，跳过弹框。
3. **从远端恢复 / 新设备**：选库（或新建库）→ 填 S3 设置 + 口令/恢复码 + `sync_id`（或「从列表选择」：用 `list` 列 `v1/*/manifest.bin` 取 sync_id）→ 全量下载落盘。
4. **状态展示**：库列表/设置页显示小状态点：`已同步 12:30` / `同步中…` / `未解锁` / `离线` / `错误：…`；不出现任何冲突对话框。
5. **同步日志**（可选展开）：最近 50 条事件（`自动合并 1 处`、`恢复远端修改`、`上传 3`）。
6. **高级**：修改口令（rewrap）、重新显示恢复码（需口令）、停用同步（本地文件保留；不删远端）。
7. 文案约定：「自动合并」不解释、不打断；错误信息映射：`Auth` → 「AccessKey/Secret 错误或无权限」；`Config` → 「endpoint/region 不正确」；`CorruptManifest` → 「云端数据损坏，已停止同步，请检查」；`CorruptState` → 「本地同步状态损坏，已停止同步（笔记文件未受影响）」；`RollbackSuspected` → 「云端同步数据疑似被回退，已停止同步，请检查」；`RemoteReset` → 弹「云端同步数据已被清空/丢失。点『重新初始化远端』将把本机内容重新上传」（用户点确认后带 `allow_remote_reset=true` 重试）；`Probe failed` → 具体步骤；`skipped` 非空 → 状态点旁提示「N 个文件未同步（点击查看）」（如过大附件/非法文件名）。

---

## 11. 测试清单

`crates/notes-sync`：
1. **crypto**（§4 所列）：往返、错口令、篡改、AAD 混淆、恢复码。
2. **tokens**：
   - `concat(tokens) == input` 对：空串、纯 fm、未闭合 fence、表格、列表、CRLF（先 normalize）、中英混排、随机 ASCII/Unicode 生成文本（proptest 风格 1000 例）。
3. **diff3**（property，随机生成 base + 随机编辑 → l, r）：
   - 对称 `merge(b,l,r).text == merge(b,r,l).text`；
   - 确定性/对称；**不再断言幂等**（已发现反例，见 §7.4）；收敛由 §8.7 intent 恢复 + 模拟器场景覆盖；
   - 非重叠编辑保留；
   - 裁决只依赖内容 hash；conflicts 计数正确。
4. **merge_note 固定用例**（§7.6 + EOL/BOM/无 base/二进制/asset）。
5. **format**：manifest 加密/解密往返、篡改失败、字段校验（坏 path/hex 拒绝）。
6. **remote/memory.rs**：模拟 304、412/409、429/5xx 重试、Auth。
7. **scan/classify**：表驱动每个 `LocalChange` 分支；改名（path 变、base_path 不变）、删除、复活、外部改名+修改、iCloud 占位忽略、**仅 path 变（sha==base_sha）必须判 Modified 而非 Unchanged**。
7b. **vault 引导**：`open_or_create_vault` 首次创建/已存在/并发创建/错口令；`change_passphrase` CAS 重试；恢复码解锁。
7c. **history**：被放弃版本能按 `HistoryRef{blob, plain_sha}` 解密回来；>8 条淘汰最旧；重复 loser 按 plain_sha 去重；两端 history 一致。
8. **engine + MultiDeviceSim**（`tests/sim_multi_device.rs`）：
   - 结构：`Sim { remote: MemoryRemote, devices: Vec<Device { root: TempDir, state_dir: TempDir, engine }> }`；操作：`write(path, bytes)`、`delete`、`rename`、`sync(id)`（可注入失败：在 put 后/提交后/apply 中崩溃 → 手动重跑）。
   - 场景（≥24，覆盖每一条修过的缺陷）：首次上传/新设备恢复；两端改不同句；两端改同句（收敛+history>0）；删 vs 改；两端删；应用内改名（含同步后崩溃重跑）；外部改名（仅移动）；**两端同名新建**（非首次同步 → 新 uuid + 后缀裁决 + apply/state 一致；首次同步才 path 配对）；离线 10 轮随机编辑后同轮同步；412 竞争（两端基于同一 etag 提交，后者重试）；manifest 提交后 apply 前崩溃；apply 中途崩溃（**journal 恢复**：含 Write 与 Rename 混合、互换 rename）；state 丢失重装；**state.json 损坏 → Fatal(CorruptState) 而非空 state**；asset 冲突；CRLF；**同步期间用户继续输入**（Write rebase / Delete 期间输入 → 撤销删除保留输入 / Rename 期间输入 → 写新路径；含 Wake 在 round 进行中被新 Wake 覆盖的场景）；**快照时干净的笔记在 round 内被编辑**（base=磁盘快照，不是 None）；**override 已提交为 base 但磁盘未 flush 时崩溃**（下轮不得回退）；**远端 manifest 404：曾同步过 → Fatal(RemoteReset)；显式 allow_remote_reset 后 L_same,R_none 重建**；**回滚检测（seq 减小 / 同 seq 不同密文 → RollbackSuspected）**；**AAD 跨 sync_id 重放被拒**；pending rename 落盘后崩溃；**超限/非法路径条目 per-uuid skip 不阻塞其余**；**merge 零宽插入边界**（同位置相同插入只一次；不同插入零宽冲突收敛不死循环；zero-width insert + 同位置 replace 对称）；**Stop/退出不与 ApplyAck 死锁**（模拟：worker 等 ack 时 Stop）。
   - 「主线程 apply」逻辑用 `FakeUi { mem_notes /* 当前 buffer */ }` 包装 `apply_remote_ops` 的校验/rebase/事务/reload 纯逻辑测试（无需 GPUI），ApplyRequestData 自带 `local_base`（不再有共享 last_overrides）。
   - 不变式断言：全部同步完成后所有设备 manifest 字节语义一致（解密后 entries 相等）；任一无冲突编辑不丢失；`history` 记录可解密。
9. **examples/probe.rs**：对真实 S3 手动跑（读 env：ENDPOINT/REGION/BUCKET/PREFIX/AK/SK）打印 6 步结果。
10. **examples/merge_demo.rs**：`merge_demo <base.md> <local.md> <remote.md>` 打印合并结果与 conflicts，用于 Spike B 真实笔记语料（取库里 20–30 篇复制改两处验证）。

验收命令：`cargo test -p notes-sync`、`cargo run -p notes-sync --example probe`、`cargo run -p notes-sync --example merge_demo -- …`。

---

## 12. 任务拆解与里程碑（含验收）

### M0 — 地基（单设备推拉，无合并）
- [ ] 建 crate + 依赖 + workspace 注册（`crates/notes-sync/Cargo.toml`, 根 `Cargo.toml`）
- [ ] `crypto.rs` + 单测
- [ ] `format.rs`（VaultHeader / Manifest / encrypt-decrypt manifest）+ `open_or_create_vault` / `change_passphrase`（§4.1）
- [ ] `remote::mod` + `s3.rs`（SigV4 + 重试 + 状态码映射）+ `memory.rs`
- [ ] `examples/probe.rs` + 在目标 S3 实测通过（**Spike A 结论**）
- [ ] `state.rs` + `scan.rs`（仅 scan，不做 classify）
- [ ] `engine.rs` 最简：全量上传（首次）/ 条件 GET 无变化即返回
- **验收**：空库上传后 S3 上出现 `vault.json`、`manifest.bin`、blobs；`probe` 通过；`cargo test -p notes-sync` 绿。

### M1 — 自动合并（核心，两个模拟设备无弹窗收敛）
- [ ] `tokens.rs` + 性质测试（含 `examples/merge_demo.rs` 在真实笔记上手工验证 20 篇）
- [ ] `diff3.rs` + 性质测试（对称/确定/保真）+ commit-intent 恢复
- [ ] `merge_note` 快速路径 + 无 base + asset LWW + 规范化
- [ ] `classify`（全部 LocalChange 分支 + pending_renames + base_path）
- [ ] `engine.rs` 完整：决策表 §8.2 + 合并 §8.3 + history（HistoryRef 按 plain_sha 加密） + CAS 重试 + 步骤 9 顺序 + 失败重试上限
- [ ] `tests/sim_multi_device.rs` 全部场景绿（含 path 冲突、history 一致性、vault 并发创建）
- **验收**：模拟器 12 场景 + 随机 fuzz 100 轮收敛；两端改不同句合并后两句都在；同句冲突一端胜且 history 有 loser。

### M2 — 接入应用（可供普通用户用）
- [ ] `SyncController`（`src/sync.rs`）+ worker 线程（ApplyRequest/RecoveryRequest + ApplyAckSlot）+ `cx.spawn_in` drain + Stop 不死锁流程
- [ ] 触发点接入（§9.3 表）+ dirty overrides + `apply_remote_ops`（校验/rebase/事务 journal/`reload_from_disk`，§9.4/§8.6）+ 编辑器/列表刷新
- [ ] keychain 凭据 + `sync-config.json`
- [ ] 设置页：启用/测试连接/口令/恢复码/状态点/停用；新设备恢复流程
- [ ] 启动自动同步、20s 轮询、退避
- **验收**：两台机器（或本机 + 虚拟机/另一用户目录）同一 S3 bucket 真机互通：A 改第一段、B 改第二段，各自同步后两端文本一致且无弹窗；断网继续写，恢复后收敛；新机器输入口令全量恢复。

### M3 — 打磨
- [ ] history 预览 UI、同步日志面板
- [ ] manifest 增量/压缩优化（>2000 篇时）
- [ ] 大附件 multipart、并发上传（4 路）
- [ ] GC（清孤儿 blob，需 list）与仓库诊断
- [ ] 更多 S3 兼容性验证（R2/缤纷云/B2/MinIO）、错误文案打磨
- [ ] iOS 可行性评估（BGTask 限制）

### 预估（T-shirt，需 spike 校准）
M0 ≈ 3–4 天；M1 ≈ 5–7 天；M2 ≈ 4–6 天；M3 ≈ 3–5 天。M0 的 probe 与 M1 的 merge_demo 各 ≤ 半天即可先做。

---

## 13. 明确不做与待确认项

**v1 不做**：实时协作/多光标；文本级冲突对话框（永远不做）；外部改名+同时改内容（会拆成删+新）；`.conf` 应用数据同步（智能文件夹、列宽、pinned、AI 配置等）；**`快速备忘录`（app 根下的 `快速备忘录/`，不属于任何 `Library`）不同步**——只有 sidetab 里的库（`libraries.json` 的条目）可启用同步；`trash/` 同步（删= tombstone，恢复=复活）；>64MiB 附件（M3，v1 报 `TooLarge` 明确提示）；GC（blob 永不删，M3 再清）；移动端；共享库/多人；跨平台文件名差异（macOS/Windows 大小写不敏感、Unicode NFD/NFC：v1 按字节比较 path，冲突时由「路径唯一性」规则重命名，不保证等价文件名合并；文档中提示用户避免只差大小写/归一化形式的文件名）；换设备换区域/迁移 bucket（v1 只支持同一 bucket+prefix 配置）。

**已核对的现有代码接口**（M2 可直接用）：`NotesApp::reload_from_disk(window, cx)`（`app.rs` 约 1039 行）重建 notes + 编辑器；
`leaf_editor::EditorState::replace_note_body_markdown`（`embed.rs:762`）存在但只换正文且会触发 `EditorEvent::Changed`，v1 不用；
`Store::compose_file` / `flush_save` / `move_note` / `trash_*` / `fingerprint` / `poll_disk` 位置见 §9.1/§9.3。

**已知设计风险（已缓解但需实测）**：
- 合并质量依赖 tokenizer 在真实笔记语料上的表现（Spike B 先验证）。
- 条件写依赖 S3 兼容实现（Spike A 先验证；不支持则方案不可用）。
- manifest 全量提交在 >1 万篇时体积/带宽需观察（M3 优化）。
- 远端合并替换正在编辑的笔记时编辑器会重建（撤销栈/滚动位置重置）——可接受，但 M2 需要真机确认体验。

**待你确认的产品决策**：
1. **一个库只能选一种同步**（iCloud 或 S3，互斥）——接受？
2. **口令/恢复码丢失即不可恢复**（无后门）——接受？
3. 同一 bucket+prefix 下多库共用一个口令/vault（共用 `vault.json`）——接受，还是每库独立口令？
4. 自动合并冲突时静默取「内容 hash 大者胜」、败者进 history——这是产品语义，接受？
5. 启动时要求输入口令解锁同步（不落盘口令）——接受，还是提供「存 keychain 自动解锁」选项（安全性下降，OS 钥匙串级）？
