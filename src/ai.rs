//! AI 助手 (V2): a small in-process agent harness.
//!
//! * `AiConfig` — app-level `.conf/ai.json` (provider, base URL, model, key, step budget).
//! * `ChatMsg` / `ToolCall` / `ToolSpec` — the conversation and tool schema shared by the loop.
//! * Streaming HTTP clients for Anthropic Messages API and OpenAI-compatible chat completions,
//!   plus a tiny SSE reader. Every call runs on a worker thread and reports via `StreamEvent`.
//!
//! The loop itself (model → tool calls → main-thread execution → tool results → model) lives in
//! `app.rs`, because tools touch the live editor and note store on the UI thread.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::io::BufRead;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::time::Duration;

pub const AI_FILE: &str = "ai.json";

fn d_true() -> bool { true }
fn d_provider() -> String { "anthropic".into() }
fn d_model() -> String { "claude-sonnet-5-6".into() }
fn d_temp() -> f32 { 0.3 }
fn d_steps() -> u32 { 8 }

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AiConfig {
    #[serde(default = "d_true")]
    pub enabled: bool,
    /// `anthropic` or `openai` (OpenAI-compatible chat completions).
    #[serde(default = "d_provider")]
    pub provider: String,
    /// Empty: the provider's default. For `openai` include `/v1` (e.g. `http://127.0.0.1:8080/v1`).
    #[serde(default)]
    pub base_url: String,
    #[serde(default = "d_model")]
    pub model: String,
    #[serde(default = "d_temp")]
    pub temperature: f32,
    #[serde(default)]
    pub api_key: String,
    #[serde(default = "d_steps")]
    pub max_steps: u32,
}

impl Default for AiConfig {
    fn default() -> Self {
        AiConfig {
            enabled: true,
            provider: d_provider(),
            base_url: String::new(),
            model: d_model(),
            temperature: d_temp(),
            api_key: String::new(),
            max_steps: d_steps(),
        }
    }
}

impl AiConfig {
    pub fn load(root: &std::path::Path) -> Self {
        std::fs::read_to_string(crate::store::app_conf_dir(root).join(AI_FILE))
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, root: &std::path::Path) {
        let dir = crate::store::app_conf_dir(root);
        let _ = std::fs::create_dir_all(&dir);
        if let Ok(t) = serde_json::to_string_pretty(self) {
            let _ = std::fs::write(dir.join(AI_FILE), t);
        }
    }

    pub fn env_override(&mut self) {
        if let Ok(v) = std::env::var("APPLE_NOTES_AI_BASE_URL") {
            if !v.trim().is_empty() { self.base_url = v; }
        }
        if let Ok(v) = std::env::var("APPLE_NOTES_AI_API_KEY") {
            if !v.trim().is_empty() { self.api_key = v; }
        }
        if let Ok(v) = std::env::var("APPLE_NOTES_AI_MODEL") {
            if !v.trim().is_empty() { self.model = v; }
        }
        if let Ok(v) = std::env::var("APPLE_NOTES_AI_PROVIDER") {
            if !v.trim().is_empty() { self.provider = v; }
        }
    }

    pub fn provider_kind(&self) -> ProviderKind {
        if self.provider.eq_ignore_ascii_case("openai") { ProviderKind::OpenAi } else { ProviderKind::Anthropic }
    }

    pub fn endpoint(&self) -> String {
        let base = self.base_url.trim().trim_end_matches('/');
        match self.provider_kind() {
            ProviderKind::Anthropic => {
                let base = if base.is_empty() { "https://api.anthropic.com" } else { base };
                if base.ends_with("/v1/messages") { base.to_string() } else { format!("{base}/v1/messages") }
            }
            ProviderKind::OpenAi => {
                let base = if base.is_empty() { "https://api.openai.com/v1" } else { base };
                if base.ends_with("/chat/completions") { base.to_string() } else { format!("{base}/chat/completions") }
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProviderKind {
    Anthropic,
    OpenAi,
}

#[derive(Clone, Debug)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub args: Value,
}

#[derive(Clone, Debug)]
pub enum ChatMsg {
    User(String),
    Assistant { text: String, tool_calls: Vec<ToolCall> },
    ToolResult { call_id: String, content: String, is_error: bool },
}

#[derive(Clone, Debug)]
pub struct ToolSpec {
    pub name: &'static str,
    pub description: &'static str,
    pub schema: Value,
}

#[derive(Clone, Debug)]
pub struct AssistantOutput {
    pub text: String,
    pub tool_calls: Vec<ToolCall>,
    pub stop: String,
}

#[derive(Clone, Debug)]
pub enum StreamEvent {
    TextDelta(String),
    Done(AssistantOutput),
    Error(String),
}

/// Run one streaming model request on the calling (worker) thread, reporting events on `tx`.
pub fn stream_chat(cfg: &AiConfig, system: &str, messages: &[ChatMsg], tools: &[ToolSpec], cancel: &AtomicBool, tx: &Sender<StreamEvent>) {
    let res = match cfg.provider_kind() {
        ProviderKind::Anthropic => anthropic_stream(cfg, system, messages, tools, cancel, tx),
        ProviderKind::OpenAi => openai_stream(cfg, system, messages, tools, cancel, tx),
    };
    match res {
        Ok(out) => { let _ = tx.send(StreamEvent::Done(out)); }
        Err(e) => { let _ = tx.send(StreamEvent::Error(e)); }
    }
}

fn emit_text(tx: &Sender<StreamEvent>, s: &str) -> Result<(), String> {
    tx.send(StreamEvent::TextDelta(s.to_string())).map_err(|_| "界面已关闭".to_string())
}

fn post_sse(url: &str, headers: &[(&str, String)], body: &Value, cancel: &AtomicBool, mut on_event: impl FnMut(&str, &str) -> Result<(), String>) -> Result<(), String> {
    let body = serde_json::to_string(body).map_err(|e| e.to_string())?;
    let mut b = ureq::http::Request::builder()
        .method("POST")
        .uri(url)
        .header("content-type", "application/json")
        .header("accept", "text/event-stream");
    for (k, v) in headers {
        b = b.header(*k, v.as_str());
    }
    let request = b.body(body).map_err(|e| e.to_string())?;
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(180)))
        .build()
        .into();
    let mut r = agent.run(request).map_err(|e| match e {
        ureq::Error::Timeout(_) => "请求超时（180 秒）".to_string(),
        other => format!("网络请求失败：{other}"),
    })?;
    let status = r.status().as_u16();
    if !(200..300).contains(&status) {
        let mut text = String::new();
        let _ = std::io::Read::read_to_string(&mut r.body_mut().with_config().limit(1024 * 1024).reader(), &mut text);
        let msg = serde_json::from_str::<Value>(&text).ok()
            .and_then(|v| v.pointer("/error/message").or_else(|| v.get("message")).and_then(|m| m.as_str()).map(|s| s.to_string()))
            .unwrap_or_else(|| text.trim().chars().take(300).collect());
        let hint = match status {
            401 | 403 => "（API Key 无效或无权限）",
            429 => "（请求过于频繁）",
            _ => "",
        };
        return Err(format!("HTTP {status}：{msg}{hint}"));
    }
    let mut reader = std::io::BufReader::new(r.body_mut().with_config().limit(16 * 1024 * 1024).reader());
    read_sse(&mut reader, cancel, &mut on_event)
}

/// Read a Server-Sent Events stream: blank line dispatches `(event, data)`.
fn read_sse<R: BufRead>(reader: &mut R, cancel: &AtomicBool, on_event: &mut impl FnMut(&str, &str) -> Result<(), String>) -> Result<(), String> {
    let mut line = String::new();
    let mut event = String::new();
    let mut data = String::new();
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err("已取消".into());
        }
        line.clear();
        let n = reader.read_line(&mut line).map_err(|e| format!("读取响应失败：{e}"))?;
        if n == 0 {
            break;
        }
        let l = line.trim_end_matches(['\r', '\n']);
        if l.is_empty() {
            if !data.is_empty() {
                on_event(&event, data.trim_end())?;
                event.clear();
                data.clear();
            }
            continue;
        }
        if let Some(rest) = l.strip_prefix("event:") {
            event = rest.trim().to_string();
        } else if let Some(rest) = l.strip_prefix("data:") {
            if !data.is_empty() { data.push('\n'); }
            data.push_str(rest.trim_start());
        }
    }
    if !data.is_empty() {
        on_event(&event, data.trim_end())?;
    }
    Ok(())
}

fn anthropic_stream(cfg: &AiConfig, system: &str, messages: &[ChatMsg], tools: &[ToolSpec], cancel: &AtomicBool, tx: &Sender<StreamEvent>) -> Result<AssistantOutput, String> {
    let mut out: Vec<(String, Vec<Value>)> = Vec::new();
    let mut push = |role: &str, blocks: Vec<Value>, out: &mut Vec<(String, Vec<Value>)>| {
        if let Some((r, b)) = out.last_mut() {
            if r == role {
                b.extend(blocks);
                return;
            }
        }
        out.push((role.to_string(), blocks));
    };
    for m in messages {
        match m {
            ChatMsg::User(text) => push("user", vec![json!({"type": "text", "text": text})], &mut out),
            ChatMsg::Assistant { text, tool_calls } => {
                let mut blocks = Vec::new();
                if !text.is_empty() {
                    blocks.push(json!({"type": "text", "text": text}));
                }
                for c in tool_calls {
                    blocks.push(json!({"type": "tool_use", "id": c.id, "name": c.name, "input": c.args}));
                }
                if blocks.is_empty() {
                    blocks.push(json!({"type": "text", "text": " "}));
                }
                push("assistant", blocks, &mut out);
            }
            ChatMsg::ToolResult { call_id, content, is_error } => {
                push("user", vec![json!({"type": "tool_result", "tool_use_id": call_id, "content": content, "is_error": is_error})], &mut out);
            }
        }
    }
    let msgs: Vec<Value> = out.into_iter().map(|(role, content)| json!({"role": role, "content": content})).collect();
    let tool_json: Vec<Value> = tools.iter().map(|t| json!({"name": t.name, "description": t.description, "input_schema": t.schema})).collect();
    let body = json!({
        "model": cfg.model,
        "max_tokens": 4096,
        "temperature": cfg.temperature,
        "system": system,
        "tools": tool_json,
        "messages": msgs,
        "stream": true,
    });
    let headers = vec![
        ("x-api-key", cfg.api_key.clone()),
        ("anthropic-version", "2023-06-01".to_string()),
    ];
    let mut text = String::new();
    let mut blocks: Vec<(String, String, String)> = Vec::new(); // (id, name, args json)
    let mut stop = String::new();
    let url = cfg.endpoint();
    post_sse(&url, &headers, &body, cancel, |_ev, data| {
        let Ok(v) = serde_json::from_str::<Value>(data) else { return Ok(()) };
        match v.get("type").and_then(|t| t.as_str()).unwrap_or("") {
            "content_block_start" => {
                let index = v.get("index").and_then(|i| i.as_u64()).unwrap_or(0) as usize;
                let cb = &v["content_block"];
                if cb.get("type").and_then(|t| t.as_str()) == Some("tool_use") {
                    let id = cb.get("id").and_then(|s| s.as_str()).unwrap_or("").to_string();
                    let name = cb.get("name").and_then(|s| s.as_str()).unwrap_or("").to_string();
                    if blocks.len() <= index { blocks.resize(index + 1, (String::new(), String::new(), String::new())); }
                    blocks[index] = (id, name, String::new());
                }
            }
            "content_block_delta" => {
                let index = v.get("index").and_then(|i| i.as_u64()).unwrap_or(0) as usize;
                let d = &v["delta"];
                match d.get("type").and_then(|t| t.as_str()).unwrap_or("") {
                    "text_delta" => {
                        if let Some(t) = d.get("text").and_then(|t| t.as_str()) {
                            text.push_str(t);
                            emit_text(tx, t)?;
                        }
                    }
                    "input_json_delta" => {
                        if let Some(p) = d.get("partial_json").and_then(|t| t.as_str()) {
                            while blocks.len() <= index { blocks.push((String::new(), String::new(), String::new())); }
                            blocks[index].2.push_str(p);
                        }
                    }
                    _ => {}
                }
            }
            "message_delta" => {
                if let Some(s) = v.pointer("/delta/stop_reason").and_then(|s| s.as_str()) {
                    stop = s.to_string();
                }
            }
            "error" => {
                let msg = v.pointer("/error/message").and_then(|s| s.as_str()).unwrap_or("模型返回错误");
                return Err(msg.to_string());
            }
            _ => {}
        }
        Ok(())
    })?;
    let mut tool_calls = Vec::new();
    for (i, (id, name, args)) in blocks.into_iter().enumerate() {
        if name.is_empty() { continue; }
        let args: Value = if args.trim().is_empty() { json!({}) } else { serde_json::from_str(&args).map_err(|e| format!("工具参数不是合法 JSON：{e}"))? };
        tool_calls.push(ToolCall { id: if id.is_empty() { format!("call_{i}") } else { id }, name, args });
    }
    Ok(AssistantOutput { text, tool_calls, stop })
}

fn openai_stream(cfg: &AiConfig, system: &str, messages: &[ChatMsg], tools: &[ToolSpec], cancel: &AtomicBool, tx: &Sender<StreamEvent>) -> Result<AssistantOutput, String> {
    let mut msgs: Vec<Value> = vec![json!({"role": "system", "content": system})];
    for m in messages {
        match m {
            ChatMsg::User(text) => msgs.push(json!({"role": "user", "content": text})),
            ChatMsg::Assistant { text, tool_calls } => {
                let calls: Vec<Value> = tool_calls.iter().map(|c| json!({
                    "id": c.id,
                    "type": "function",
                    "function": {"name": c.name, "arguments": serde_json::to_string(&c.args).unwrap_or_else(|_| "{}".into())}
                })).collect();
                let mut o = json!({"role": "assistant", "content": if text.is_empty() { Value::Null } else { json!(text) }});
                if !calls.is_empty() { o["tool_calls"] = json!(calls); }
                msgs.push(o);
            }
            ChatMsg::ToolResult { call_id, content, .. } => msgs.push(json!({"role": "tool", "tool_call_id": call_id, "content": content})),
        }
    }
    let tool_json: Vec<Value> = tools.iter().map(|t| json!({"type": "function", "function": {"name": t.name, "description": t.description, "parameters": t.schema}})).collect();
    let mut body = json!({
        "model": cfg.model,
        "temperature": cfg.temperature,
        "messages": msgs,
        "stream": true,
    });
    if !tool_json.is_empty() {
        body["tools"] = json!(tool_json);
    }
    let headers = vec![("authorization", format!("Bearer {}", cfg.api_key))];
    let mut text = String::new();
    let mut stop = String::new();
    let mut calls: std::collections::BTreeMap<i64, (String, String, String)> = std::collections::BTreeMap::new();
    let mut done_sentinel = false;
    let url = cfg.endpoint();
    post_sse(&url, &headers, &body, cancel, |_ev, data| {
        if data.trim() == "[DONE]" {
            done_sentinel = true;
            return Ok(());
        }
        let Ok(v) = serde_json::from_str::<Value>(data) else { return Ok(()) };
        if let Some(err) = v.get("error") {
            let msg = err.get("message").and_then(|s| s.as_str()).unwrap_or("模型返回错误");
            return Err(msg.to_string());
        }
        if let Some(choice) = v.pointer("/choices/0") {
            if let Some(fr) = choice.get("finish_reason").and_then(|s| s.as_str()) {
                stop = fr.to_string();
            }
            if let Some(delta) = choice.get("delta") {
                if let Some(t) = delta.get("content").and_then(|t| t.as_str()) {
                    if !t.is_empty() {
                        text.push_str(t);
                        emit_text(tx, t)?;
                    }
                }
                if let Some(tcs) = delta.get("tool_calls").and_then(|t| t.as_array()) {
                    for tc in tcs {
                        let index = tc.get("index").and_then(|i| i.as_i64()).unwrap_or(0);
                        let entry = calls.entry(index).or_insert_with(|| (String::new(), String::new(), String::new()));
                        if let Some(id) = tc.get("id").and_then(|s| s.as_str()) {
                            if !id.is_empty() { entry.0 = id.to_string(); }
                        }
                        if let Some(f) = tc.get("function") {
                            if let Some(n) = f.get("name").and_then(|s| s.as_str()) {
                                if !n.is_empty() { entry.1.push_str(n); }
                            }
                            if let Some(a) = f.get("arguments").and_then(|s| s.as_str()) {
                                entry.2.push_str(a);
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    })?;
    let _ = done_sentinel;
    let mut tool_calls = Vec::new();
    for (i, (id, name, args)) in calls {
        if name.is_empty() { continue; }
        let args: Value = if args.trim().is_empty() { json!({}) } else { serde_json::from_str(&args).map_err(|e| format!("工具参数不是合法 JSON：{e}"))? };
        tool_calls.push(ToolCall { id: if id.is_empty() { format!("call_{i}") } else { id }, name, args });
    }
    Ok(AssistantOutput { text, tool_calls, stop })
}

/* ─────────────────────────── tools ─────────────────────────── */

pub fn is_write_tool(name: &str) -> bool {
    matches!(name, "replace_selection" | "insert_after_selection" | "replace_note_body" | "create_note")
}

pub fn tool_label(name: &str) -> &'static str {
    match name {
        "get_context" => "读取上下文",
        "get_selection" => "查看当前选区",
        "read_note" => "读取笔记",
        "search_notes" => "搜索笔记",
        "list_notes" => "列出笔记",
        "replace_selection" => "替换选区",
        "insert_after_selection" => "在选区后插入",
        "replace_note_body" => "改写整篇笔记",
        "create_note" => "新建笔记",
        _ => "工具",
    }
}

pub fn tool_specs() -> Vec<ToolSpec> {
    let target = json!({
        "type": "object",
        "properties": {
            "markdown": {"type": "string", "description": "要写入的 Markdown 内容（不要整体包在代码围栏里）"},
            "target": {"type": "string", "enum": ["session", "current"], "description": "session=本次会话开始时固定的选区（默认）；current=页面当前实时选区"},
            "whole_blocks": {"type": "boolean", "description": "仅对文本部分选区有效：true 替换整块而不是选中的文字"}
        },
        "required": ["markdown"],
        "additionalProperties": false
    });
    vec![
        ToolSpec {
            name: "get_context",
            description: "查看当前打开的笔记（标题、文件夹、全文摘要）、当前选区（块 id、类型、Markdown）和文档库/文件夹列表（含笔记数）。",
            schema: json!({"type": "object", "properties": {}, "additionalProperties": false}),
        },
        ToolSpec {
            name: "get_selection",
            description: "读取页面此刻的选区（文本/整块选择或光标所在块）的块 id、类型与 Markdown。",
            schema: json!({"type": "object", "properties": {}, "additionalProperties": false}),
        },
        ToolSpec {
            name: "read_note",
            description: "读取一篇笔记的 Markdown 正文、标题、所在文件夹、日期与标签。",
            schema: json!({"type": "object", "properties": {"note_id": {"type": "string", "description": "get_context / search_notes / list_notes 返回的笔记 id"}}, "required": ["note_id"], "additionalProperties": false}),
        },
        ToolSpec {
            name: "search_notes",
            description: "在整个笔记库里按关键词全文搜索备忘录，返回匹配的笔记 id、标题、文件夹和片段。",
            schema: json!({"type": "object", "properties": {"query": {"type": "string"}, "limit": {"type": "integer", "description": "默认 8"}}, "required": ["query"], "additionalProperties": false}),
        },
        ToolSpec {
            name: "list_notes",
            description: "列出笔记库（或某个文件夹）里的笔记标题、id、文件夹、日期。",
            schema: json!({"type": "object", "properties": {"folder": {"type": "string", "description": "文件夹路径如 iCloud/备忘录、QQ/备忘录、iCloud/工作、快速备忘录；省略则列全部"}, "limit": {"type": "integer", "description": "默认 50"}}, "additionalProperties": false}),
        },
        ToolSpec {
            name: "replace_selection",
            description: "把本次会话固定的选区（或当前选区）替换为新的 Markdown；写入需要用户确认。",
            schema: target.clone(),
        },
        ToolSpec {
            name: "insert_after_selection",
            description: "在目标选区所在块之后插入新的 Markdown 块（生成大纲、追加待办等）；写入需要用户确认。",
            schema: json!({
                "type": "object",
                "properties": {
                    "markdown": {"type": "string", "description": "要插入的 Markdown 内容"},
                    "target": {"type": "string", "enum": ["session", "current"], "description": "session=会话固定选区（默认）；current=当前实时选区"}
                },
                "required": ["markdown"],
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "replace_note_body",
            description: "用新的 Markdown 替换整篇笔记的正文（标题和 front matter 不变）；V2 只允许改写当前打开的笔记；需要用户确认。",
            schema: json!({"type": "object", "properties": {"note_id": {"type": "string"}, "markdown": {"type": "string"}}, "required": ["note_id", "markdown"], "additionalProperties": false}),
        },
        ToolSpec {
            name: "create_note",
            description: "新建一篇备忘录（Markdown 文件）。folder 省略时写到 iCloud/备忘录。",
            schema: json!({
                "type": "object",
                "properties": {
                    "title": {"type": "string"},
                    "markdown": {"type": "string", "description": "笔记正文 Markdown"},
                    "folder": {"type": "string", "description": "目标文件夹路径，如 iCloud/备忘录、快速备忘录、QQ/备忘录、iCloud/工作"}
                },
                "required": ["title", "markdown"],
                "additionalProperties": false
            }),
        },
    ]
}

/* ─────────────────────────── session state ─────────────────────────── */

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AiStatus {
    Idle,
    Thinking,
    Streaming,
    WaitingApproval,
    Done,
    Error,
    Cancelled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolStatus {
    Running,
    WaitingApproval,
    Done,
    Rejected,
    Failed,
}

#[derive(Clone, Debug)]
pub enum UiItem {
    User(String),
    Assistant(String),
    Tool { call_id: String, name: String, summary: String, status: ToolStatus, result: String },
    Error(String),
}

#[derive(Clone, Debug)]
pub struct PendingApproval {
    pub call_id: String,
    pub name: String,
    pub summary: String,
    pub preview: String,
    pub args: Value,
    /// Index in `AiSession::ui` of the tool card.
    pub item_idx: usize,
}

pub struct AiSession {
    /// The note that was open when the session started (writes are limited to it in V2).
    pub note_id: String,
    pub note_title: String,
    pub target: Option<leaf_editor::SelectionSnapshot>,
    pub messages: Vec<ChatMsg>,
    pub ui: Vec<UiItem>,
    pub status: AiStatus,
    /// Model calls made in this user turn.
    pub step: u32,
    /// Tool calls of the latest assistant message, and how many have been handled.
    pub tool_calls: Vec<ToolCall>,
    pub next_tool: usize,
    pub pending: Option<PendingApproval>,
}

impl AiSession {
    pub fn new(note_id: String, note_title: String, target: Option<leaf_editor::SelectionSnapshot>) -> Self {
        AiSession {
            note_id,
            note_title,
            target,
            messages: Vec::new(),
            ui: Vec::new(),
            status: AiStatus::Idle,
            step: 0,
            tool_calls: Vec::new(),
            next_tool: 0,
            pending: None,
        }
    }

    pub fn target_summary(&self) -> String {
        match &self.target {
            Some(t) if !t.block_ids.is_empty() => match t.mode {
                leaf_editor::SelectionMode::TextRange => {
                    let n: usize = t.range_text.as_ref().map(|s| s.chars().count()).unwrap_or(0);
                    format!("选中文字 · {n} 字 · {}", kind_summary(t))
                }
                leaf_editor::SelectionMode::WholeBlocks => format!("选中 {} 个块 · {}", t.block_ids.len(), kind_summary(t)),
                leaf_editor::SelectionMode::CaretBlock => format!("光标所在块 · {}", kind_summary(t)),
            },
            _ => "未选中内容（可读全库 / 改写整篇）".to_string(),
        }
    }
}

fn kind_summary(t: &leaf_editor::SelectionSnapshot) -> String {
    t.blocks.first().map(|b| b.kind.clone()).unwrap_or_else(|| "块".into())
}

/// One-line description of a tool call for the conversation card.
pub fn describe_call(name: &str, args: &Value) -> String {
    let s = |k: &str| args.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
    match name {
        "get_context" => "读取当前笔记与选区上下文".into(),
        "get_selection" => "查看当前选区".into(),
        "read_note" => format!("读取笔记 {}", s("note_id")),
        "search_notes" => format!("搜索笔记「{}」", s("query")),
        "list_notes" => {
            let f = s("folder");
            if f.is_empty() { "列出笔记".into() } else { format!("列出文件夹 {f} 的笔记") }
        }
        "replace_selection" => {
            let md = s("markdown");
            format!("替换选区（{} 字）", md.chars().count())
        }
        "insert_after_selection" => {
            let md = s("markdown");
            format!("在选区后插入（{} 字）", md.chars().count())
        }
        "replace_note_body" => "改写整篇笔记正文".into(),
        "create_note" => format!("新建笔记《{}》", s("title")),
        _ => name.to_string(),
    }
}

/// Result preview for a tool card (first line / short text).
pub fn short_result(text: &str) -> String {
    let line = text.lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim();
    let mut out: String = line.chars().take(80).collect();
    if line.chars().count() > 80 { out.push('…'); }
    out
}

/// Parse a JSON tool result for the model.
pub fn ok_json(v: Value) -> String { v.to_string() }
pub fn err_json(msg: &str) -> String { json!({"error": msg}).to_string() }

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sse_splits_events_and_multiline_data() {
        let raw = "event: message_start\ndata: {\"a\":1}\n\n: comment\ndata: line1\ndata: line2\n\nevent: ping\ndata: {}\n\n";
        let mut reader = std::io::BufReader::new(raw.as_bytes());
        let cancel = AtomicBool::new(false);
        let mut got: Vec<(String, String)> = Vec::new();
        read_sse(&mut reader, &cancel, &mut |ev, data| {
            got.push((ev.to_string(), data.to_string()));
            Ok(())
        }).unwrap();
        assert_eq!(got[0], ("message_start".into(), "{\"a\":1}".into()));
        assert_eq!(got[1], ("".into(), "line1\nline2".into()));
        assert_eq!(got[2], ("ping".into(), "{}".into()));
    }

    #[test]
    fn config_endpoints() {
        let mut c = AiConfig::default();
        assert_eq!(c.endpoint(), "https://api.anthropic.com/v1/messages");
        c.provider = "openai".into();
        assert_eq!(c.endpoint(), "https://api.openai.com/v1/chat/completions");
        c.base_url = "http://127.0.0.1:9/v1/".into();
        assert_eq!(c.endpoint(), "http://127.0.0.1:9/v1/chat/completions");
        c.base_url = "http://127.0.0.1:9/v1/chat/completions".into();
        assert_eq!(c.endpoint(), "http://127.0.0.1:9/v1/chat/completions");
    }

    #[test]
    fn tool_descriptions() {
        let args = json!({"markdown": "abc"});
        assert_eq!(describe_call("replace_selection", &args), "替换选区（3 字）");
        assert!(is_write_tool("create_note"));
        assert!(!is_write_tool("search_notes"));
    }
}
