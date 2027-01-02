//! Notes-adapted port of SSHYard `internal/ai/agent/tools.go` + the tool table of `prompt.go`:
//! the built-in assistant's function set is the notes app's read/write tools instead of SSH
//! host tools. Tool names match the app's previous harness so the UI labels and prompts stay.

use crate::ai::llm::Tool;
use serde_json::{json, Value};

/// Tools that change notes and need a diff preview before the gate asks.
pub const WRITE_TOOLS: &[&str] = &["replace_selection", "insert_after_selection", "replace_note_body", "create_note"];

pub fn is_write_tool(name: &str) -> bool {
    WRITE_TOOLS.contains(&name)
}

/// One tool call's outcome, mirroring `Tools.Call(ctx, name, raw) (output, exit, err)`.
#[derive(Debug, Clone, Default)]
pub struct ToolOutput {
    pub output: String,
    pub exit: i32,
    /// The call was stopped (user cancel / session stop).
    pub cancelled: bool,
    /// The call hit its own timeout.
    pub timeout: bool,
    /// A transport/tool error (None when the tool ran, even with a non-zero exit).
    pub error: Option<String>,
}

/// The tool layer. `call` runs the tool; `read_for_diff` reads the old text a write tool will
/// replace so the gate can show a unified diff (and needs its own read authorization before any
/// bytes are read).
pub trait Tools: Send + Sync {
    fn call(&self, name: &str, raw_args: &str) -> ToolOutput;
    /// `Ok(Some(old))` when the target exists, `Ok(None)` for a new target, `Err(reason)` when
    /// the read could not be done. Default: no diff (returns `Ok(None)`).
    fn read_for_diff(&self, _name: &str, _fields: &Value) -> Result<Option<String>, String> {
        Ok(None)
    }
    /// Audit output size for tools that measured it (negative = use the model-visible text).
    fn output_bytes(&self) -> i64 {
        -1
    }
}

/// The tool layer before it is connected.
pub struct Unavailable;

impl Tools for Unavailable {
    fn call(&self, _name: &str, _raw_args: &str) -> ToolOutput {
        ToolOutput { output: "tools are not connected yet".into(), exit: 1, ..Default::default() }
    }
}

fn schema(props: Value, required: &[&str]) -> String {
    json!({
        "type": "object",
        "properties": props,
        "required": required,
        "additionalProperties": false
    })
    .to_string()
}

fn target_schema() -> String {
    schema(
        json!({
            "markdown": {"type": "string", "description": "要写入的 Markdown 内容（不要整体包在代码围栏里）"},
            "target": {"type": "string", "enum": ["session", "current"], "description": "session=本次会话开始时固定的选区（默认）；current=页面当前实时选区"},
            "whole_blocks": {"type": "boolean", "description": "仅对文本部分选区有效：true 替换整块而不是选中的文字"}
        }),
        &["markdown"],
    )
}

/// The built-in assistant's function set for the notes target.
pub fn tool_defs() -> Vec<Tool> {
    vec![
        Tool {
            name: "get_context".into(),
            description: "查看当前打开的笔记（标题、文件夹、全文摘要）、当前选区（块 id、类型、Markdown）和文档库/文件夹列表（含笔记数）。".into(),
            parameters: schema(json!({}), &[]),
        },
        Tool {
            name: "get_selection".into(),
            description: "读取页面此刻的选区（文本/整块选择或光标所在块）的块 id、类型与 Markdown。".into(),
            parameters: schema(json!({}), &[]),
        },
        Tool {
            name: "read_note".into(),
            description: "读取一篇笔记的 Markdown 正文、标题、所在文件夹、日期与标签。".into(),
            parameters: schema(
                json!({"note_id": {"type": "string", "description": "get_context / search_notes / list_notes 返回的笔记 id"}}),
                &["note_id"],
            ),
        },
        Tool {
            name: "search_notes".into(),
            description: "在整个笔记库里按关键词全文搜索备忘录，返回匹配的笔记 id、标题、文件夹和片段。".into(),
            parameters: schema(
                json!({"query": {"type": "string"}, "limit": {"type": "integer", "description": "默认 8"}}),
                &["query"],
            ),
        },
        Tool {
            name: "list_notes".into(),
            description: "列出笔记库（或某个文件夹）里的笔记标题、id、文件夹、日期。".into(),
            parameters: schema(
                json!({
                    "folder": {"type": "string", "description": "文件夹路径如 iCloud/备忘录、QQ/备忘录、iCloud/工作、快速备忘录；省略则列全部"},
                    "limit": {"type": "integer", "description": "默认 50"}
                }),
                &[],
            ),
        },
        Tool {
            name: "replace_selection".into(),
            description: "把本次会话固定的选区（或当前选区）替换为新的 Markdown；写入需要用户确认。".into(),
            parameters: target_schema(),
        },
        Tool {
            name: "insert_after_selection".into(),
            description: "在目标选区所在块之后插入新的 Markdown 块（生成大纲、追加待办等）；写入需要用户确认。".into(),
            parameters: schema(
                json!({
                    "markdown": {"type": "string", "description": "要插入的 Markdown 内容"},
                    "target": {"type": "string", "enum": ["session", "current"], "description": "session=会话固定选区（默认）；current=当前实时选区"}
                }),
                &["markdown"],
            ),
        },
        Tool {
            name: "replace_note_body".into(),
            description: "用新的 Markdown 替换整篇笔记的正文（标题和 front matter 不变）；只允许改写会话锁定的当前笔记；需要用户确认。".into(),
            parameters: schema(
                json!({"note_id": {"type": "string"}, "markdown": {"type": "string"}}),
                &["note_id", "markdown"],
            ),
        },
        Tool {
            name: "create_note".into(),
            description: "新建一篇备忘录（Markdown 文件）。folder 省略时写到当前笔记所在文件夹（默认 iCloud/备忘录）。".into(),
            parameters: schema(
                json!({
                    "title": {"type": "string"},
                    "markdown": {"type": "string", "description": "笔记正文 Markdown"},
                    "folder": {"type": "string", "description": "目标文件夹路径，如 iCloud/备忘录、快速备忘录、QQ/备忘录、iCloud/工作"}
                }),
                &["title", "markdown"],
            ),
        },
    ]
}

/// The function set of a target (the notes app has a single target, kept for parity with
/// SSHYard's `ToolDefsFor`).
pub fn tool_defs_for(_target: super::prompt::Target) -> Vec<Tool> {
    tool_defs()
}
