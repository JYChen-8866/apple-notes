//! AI 助手：SSHYard 自研 harness 的 Rust 移植版（`internal/ai/agent` + `internal/ai/llm` +
//! `internal/ai/policy` + `internal/ai/audit`），功能适配到本笔记软件（纯 Markdown 笔记库）。
//!
//! 结构（与 SSHYard 源文件对应）：
//! * `llm/`    — `llm.go` / `http.go` / `chat.go` / `anthropic.go` / `responses.go` /
//!               `protocol.go` / `usage.go` / `models.go`：三种 wire format 的流式客户端。
//! * `agent/`  — `agent.go` / `prompt.go` / `tools.go` / `arguments.go` / `diff.go` /
//!               `read.go`：自研 agent loop（Turn/Continue/Retry/Pause/Interrupt/History）、
//!               工具参数校验、写前 diff、笔记工具定义与提示词。
//! * `policy/` — `policy` 包（contract/engine/gate/record/redact/review/rules）：风险分级 +
//!               权限模式（询问 / 自动审核 / 完全允许）+ 审批门 + 审计记录 + 密钥脱敏。
//! * `audit.rs`— `audit/log.go` + `prune.go`：`.conf/ai-audit/YYYY-MM.jsonl` 审计日志。
//! * `bridge.rs`— 把 agent loop 放到后台线程（对应 SSHYard 的 goroutine），UI 线程处理时间线
//!               事件、工具执行与审批弹窗。
//!
//! 与 SSHYard 的适配差异：SSH 远程命令 / 终端打字 / SFTP / ACP 外部智能体不在本移植范围；
//! 工具集换成笔记读写（get_context/read_note/replace_selection/…），策略规则按笔记工具分级，
//! 审查模型复用当前会话的模型服务商。
//!
//! 为保证与上游文件一一对应，部分移植过来的公开接口（configure/turn_with/restore/
//! describe_call 等）当前 UI 尚未全部接上，允许 dead_code 警告。

#![allow(dead_code)]

pub mod agent;
pub mod audit;
pub mod bridge;
pub mod llm;
pub mod policy;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub const AI_FILE: &str = "ai.json";

fn d_true() -> bool {
    true
}
fn d_provider() -> String {
    "anthropic".into()
}
fn d_model() -> String {
    "claude-sonnet-5-6".into()
}
fn d_temp() -> f32 {
    0.3
}
fn d_steps() -> u32 {
    8
}
fn d_mode() -> String {
    "ask".into()
}
fn d_tool_calls() -> i32 {
    agent::MAX_TOOL_CALLS
}
fn d_audit_days() -> i64 {
    audit::DEFAULT_RETENTION_DAYS
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AiConfig {
    #[serde(default = "d_true")]
    pub enabled: bool,
    /// `anthropic`, `openai` (OpenAI-compatible chat completions) or `openai-responses`
    /// (OpenAI Responses API).
    #[serde(default = "d_provider")]
    pub provider: String,
    /// Empty: the provider's default. For OpenAI formats include `/v1`
    /// (e.g. `http://127.0.0.1:8080/v1`).
    #[serde(default)]
    pub base_url: String,
    #[serde(default = "d_model")]
    pub model: String,
    #[serde(default = "d_temp")]
    pub temperature: f32,
    #[serde(default)]
    pub api_key: String,
    /// Maximum model steps per user turn (kept from the previous UI; also caps Continue bursts
    /// through `max_tool_calls`).
    #[serde(default = "d_steps")]
    pub max_steps: u32,
    /// Permission mode: `ask` (询问，默认) / `review` (自动审核) / `full` (完全允许).
    #[serde(default = "d_mode")]
    pub mode: String,
    /// Thinking effort: "" (provider default), none/low/medium/high/xhigh.
    #[serde(default)]
    pub effort: String,
    /// Tool calls one turn runs before pausing (0 = no limit); Continue grants another stretch.
    #[serde(default = "d_tool_calls")]
    pub max_tool_calls: i32,
    /// Mask secrets in model requests and audit records.
    #[serde(default = "d_true")]
    pub redact: bool,
    /// Audit log retention in days (whole months older than this are deleted).
    #[serde(default = "d_audit_days")]
    pub audit_days: i64,
    /// Context budget in characters for old tool outputs (0 = default 120 000).
    #[serde(default)]
    pub max_chars: usize,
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
            mode: d_mode(),
            effort: String::new(),
            max_tool_calls: d_tool_calls(),
            redact: true,
            audit_days: d_audit_days(),
            max_chars: 0,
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
            if !v.trim().is_empty() {
                self.base_url = v;
            }
        }
        if let Ok(v) = std::env::var("APPLE_NOTES_AI_API_KEY") {
            if !v.trim().is_empty() {
                self.api_key = v;
            }
        }
        if let Ok(v) = std::env::var("APPLE_NOTES_AI_MODEL") {
            if !v.trim().is_empty() {
                self.model = v;
            }
        }
        if let Ok(v) = std::env::var("APPLE_NOTES_AI_PROVIDER") {
            if !v.trim().is_empty() {
                self.provider = v;
            }
        }
    }

    pub fn provider_kind(&self) -> ProviderKind {
        match self.provider.trim().to_ascii_lowercase().as_str() {
            "openai" => ProviderKind::OpenAi,
            "openai-responses" | "responses" => ProviderKind::OpenAiResponses,
            _ => ProviderKind::Anthropic,
        }
    }

    pub fn format(&self) -> &'static str {
        match self.provider_kind() {
            ProviderKind::Anthropic => llm::FORMAT_ANTHROPIC,
            ProviderKind::OpenAi => llm::FORMAT_CHAT,
            ProviderKind::OpenAiResponses => llm::FORMAT_RESPONSES,
        }
    }

    /// The full request endpoint (kept for diagnostics / tests).
    pub fn endpoint(&self) -> String {
        let base = self.base_url.trim().trim_end_matches('/');
        match self.provider_kind() {
            ProviderKind::Anthropic => {
                let base = if base.is_empty() { "https://api.anthropic.com" } else { base };
                if base.ends_with("/v1/messages") {
                    base.to_string()
                } else if base.ends_with("/v1") {
                    format!("{base}/messages")
                } else {
                    format!("{base}/v1/messages")
                }
            }
            ProviderKind::OpenAi => {
                let base = if base.is_empty() { "https://api.openai.com/v1" } else { base };
                if base.ends_with("/chat/completions") { base.to_string() } else { format!("{base}/chat/completions") }
            }
            ProviderKind::OpenAiResponses => {
                let base = if base.is_empty() { "https://api.openai.com/v1" } else { base };
                if base.ends_with("/responses") {
                    base.to_string()
                } else if base.ends_with("/v1") {
                    format!("{base}/responses")
                } else {
                    format!("{base}/v1/responses")
                }
            }
        }
    }

    /// The client base URL (the endpoint minus the format's path suffix; the Anthropic base
    /// keeps `/v1` because the client appends `/messages`).
    pub fn client_base_url(&self) -> String {
        let ep = self.endpoint();
        let suffix = match self.provider_kind() {
            ProviderKind::Anthropic => "/messages",
            ProviderKind::OpenAi => "/chat/completions",
            ProviderKind::OpenAiResponses => "/responses",
        };
        ep.strip_suffix(suffix).unwrap_or(&ep).to_string()
    }

    /// Build the SSHYard-style LLM client for this configuration.
    pub fn llm_client(&self) -> llm::Client {
        let mut c = llm::Client::new(&self.client_base_url(), &self.api_key, &self.model, self.format());
        c.temperature = Some(self.temperature as f64);
        c.timeout = Some(std::time::Duration::from_secs(180));
        c
    }

    pub fn mode_enum(&self) -> policy::Mode {
        policy::Mode::parse(&self.mode).unwrap_or(policy::Mode::Ask)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProviderKind {
    Anthropic,
    OpenAi,
    OpenAiResponses,
}

/* ─────────────────────────── UI-facing session state ─────────────────────────── */

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AiStatus {
    Idle,
    Thinking,
    Streaming,
    WaitingApproval,
    Done,
    Error,
    Cancelled,
    /// Paused at the tool-call limit; the user can continue.
    Paused,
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
    /// The model's streamed reasoning (thinking deltas).
    Thinking(String),
    Tool { call_id: String, name: String, summary: String, status: ToolStatus, result: String },
    /// A notice the user must see while the turn goes on (e.g. audit log unavailable).
    Notice(String),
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

/// The UI-side mirror of one agent session (the agent loop itself lives in the worker thread,
/// see `bridge.rs`).
pub struct AiSession {
    /// The note that was open when the session started (writes are limited to it).
    pub note_id: String,
    pub note_title: String,
    pub target: Option<leaf_editor::SelectionSnapshot>,
    /// User messages of the session (kept for the "same session" check and transcript).
    pub messages: Vec<String>,
    pub ui: Vec<UiItem>,
    pub status: AiStatus,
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

    pub fn busy(&self) -> bool {
        matches!(self.status, AiStatus::Thinking | AiStatus::Streaming | AiStatus::WaitingApproval)
    }
}

fn kind_summary(t: &leaf_editor::SelectionSnapshot) -> String {
    t.blocks.first().map(|b| b.kind.clone()).unwrap_or_else(|| "块".into())
}

pub fn is_write_tool(name: &str) -> bool {
    agent::tools::is_write_tool(name)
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
        "replace_selection" => format!("替换选区（{} 字）", s("markdown").chars().count()),
        "insert_after_selection" => format!("在选区后插入（{} 字）", s("markdown").chars().count()),
        "replace_note_body" => "改写整篇笔记正文".into(),
        "create_note" => format!("新建笔记《{}》", s("title")),
        _ => name.to_string(),
    }
}

/// Result preview for a tool card (first line / short text).
pub fn short_result(text: &str) -> String {
    let line = text.lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim();
    let mut out: String = line.chars().take(80).collect();
    if line.chars().count() > 80 {
        out.push('…');
    }
    out
}

pub fn ok_json(v: Value) -> String {
    v.to_string()
}
pub fn err_json(msg: &str) -> String {
    json!({"error": msg}).to_string()
}

/// Human summary + content preview for a pending write approval (from the prompt's action and
/// diff).
pub fn approval_summary(tool: &str, decision: &policy::Decision, diff: &str) -> (String, String) {
    let preview = if !diff.is_empty() { diff.to_string() } else { String::new() };
    let risk = decision.grade.risk.as_str();
    let why = decision.grade.why.clone();
    let summary = if why.is_empty() { format!("{tool} · {risk}") } else { format!("{why} · {risk}") };
    (summary, preview)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    #[test]
    fn sse_splits_events_and_multiline_data() {
        let raw = "event: message_start\ndata: {\"a\":1}\n\n: comment\ndata: line1\ndata: line2\n\nevent: ping\ndata: {}\n\n";
        let mut reader = std::io::BufReader::new(raw.as_bytes());
        let cancel: Option<std::sync::Arc<AtomicBool>> = None;
        let mut got: Vec<String> = Vec::new();
        llm::http::consume_sse(&mut reader, &cancel, |data| {
            got.push(data.to_string());
            Ok(())
        })
        .unwrap();
        assert_eq!(got.len(), 3);
        assert_eq!(got[0], "{\"a\":1}");
        assert_eq!(got[1], "line1\nline2");
        assert_eq!(got[2], "{}");
    }

    #[test]
    fn config_endpoints() {
        let mut c = AiConfig::default();
        assert_eq!(c.endpoint(), "https://api.anthropic.com/v1/messages");
        assert_eq!(c.client_base_url(), "https://api.anthropic.com/v1");
        c.provider = "openai".into();
        assert_eq!(c.endpoint(), "https://api.openai.com/v1/chat/completions");
        assert_eq!(c.client_base_url(), "https://api.openai.com/v1");
        c.base_url = "http://127.0.0.1:9/v1/".into();
        assert_eq!(c.endpoint(), "http://127.0.0.1:9/v1/chat/completions");
        c.base_url = "http://127.0.0.1:9/v1/chat/completions".into();
        assert_eq!(c.endpoint(), "http://127.0.0.1:9/v1/chat/completions");
        c.provider = "openai-responses".into();
        c.base_url = "http://127.0.0.1:9/v1".into();
        assert_eq!(c.endpoint(), "http://127.0.0.1:9/v1/responses");
        assert_eq!(c.client_base_url(), "http://127.0.0.1:9/v1");
    }

    #[test]
    fn tool_descriptions() {
        let args = json!({"markdown": "abc"});
        assert_eq!(describe_call("replace_selection", &args), "替换选区（3 字）");
        assert!(is_write_tool("create_note"));
        assert!(!is_write_tool("search_notes"));
    }

    #[test]
    fn policy_redact_and_review_parse() {
        let s = policy::Redact("api_key=sk-abcdefghijklmnopqrstuvwxyz Bearer abc.def");
        assert!(!s.contains("sk-abcdefghijklmnopqrstuvwxyz"));
        assert!(!s.contains("abc.def"));
        let (allow, reason, ok) = policy::ParseReview("```json\n{\"decision\":\"allow\",\"reason\":\"ok\"}\n```");
        assert!(ok && allow && reason == "ok");
        assert!(!policy::ParseReview("{\"decision\":\"maybe\"}").2);
    }

    #[test]
    fn diff_unified_basic() {
        let d = agent::diff::unified("a.md", "one\ntwo\n", "one\nthree\n");
        assert!(d.contains("-two"));
        assert!(d.contains("+three"));
        assert_eq!(agent::diff::unified("a.md", "", "new"), "new");
        assert_eq!(agent::diff::unified("a.md", "x", "x"), "");
    }

    use crate::ai::agent::tools::{ToolOutput, Tools};
    use crate::ai::agent::{self, AgentError, Config as AgentConfig, Event as AgentEvent, HostMeta, Streamer};
    use crate::ai::policy::{Answer, Cancel, Gate, GateConfig, Mode, Prompt, Prompter, ReviewInput, Reviewer, Scope};
    use std::collections::VecDeque;
    use std::io::{Read as _, Write as _};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    struct FakeStreamer {
        replies: Mutex<VecDeque<Result<llm::Message, llm::LlmError>>>,
        requests: Mutex<Vec<llm::Request>>,
    }

    impl FakeStreamer {
        fn new(replies: Vec<Result<llm::Message, llm::LlmError>>) -> Arc<Self> {
            Arc::new(FakeStreamer { replies: Mutex::new(replies.into()), requests: Mutex::new(Vec::new()) })
        }
    }

    impl Streamer for FakeStreamer {
        fn stream(&self, req: &llm::Request, _emit: &mut dyn FnMut(llm::Event)) -> Result<llm::Message, llm::LlmError> {
            self.requests.lock().unwrap().push(req.clone());
            self.replies.lock().unwrap().pop_front().unwrap_or_else(|| Ok(llm::Message { role: "assistant".into(), content: "ok".into(), finish: "stop".into(), ..Default::default() }))
        }
    }

    struct FakeTools {
        calls: Mutex<Vec<String>>,
        diff_old: Option<String>,
    }

    impl FakeTools {
        fn new(diff_old: Option<&str>) -> Arc<Self> {
            Arc::new(FakeTools { calls: Mutex::new(Vec::new()), diff_old: diff_old.map(|s| s.to_string()) })
        }
    }

    impl Tools for FakeTools {
        fn call(&self, name: &str, raw_args: &str) -> ToolOutput {
            self.calls.lock().unwrap().push(format!("{name} {raw_args}"));
            ToolOutput { output: "{\"ok\":true}".into(), exit: 0, ..Default::default() }
        }
        fn read_for_diff(&self, _name: &str, _fields: &serde_json::Value) -> Result<Option<String>, String> {
            Ok(self.diff_old.clone())
        }
    }

    struct TestPrompter {
        answer: Answer,
        prompts: Mutex<Vec<Prompt>>,
    }

    impl Prompter for TestPrompter {
        fn ask(&self, _cancel: &Cancel, prompt: &Prompt) -> Answer {
            self.prompts.lock().unwrap().push(prompt.clone());
            self.answer
        }
    }

    fn test_dir(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("apple-notes-ai-test-{tag}-{}", uuid::Uuid::now_v7()));
        let _ = std::fs::create_dir_all(&d);
        d
    }

    fn make_gate(dir: &std::path::Path, prompter: Option<Arc<TestPrompter>>, reviewer: Option<Arc<dyn Reviewer>>, mode: Mode) -> Arc<Gate> {
        let log = Arc::new(audit::Log::new(dir));
        Arc::new(Gate::new(GateConfig {
            engine: Arc::new(policy::Engine),
            mode: Arc::new(move || mode),
            scope: Scope::default(),
            prompter: prompter.map(|p| p as Arc<dyn Prompter>),
            reviewer,
            auditor: Some(log),
            session_id: "s1".into(),
            pane_id: "ai".into(),
            agent: "builtin".into(),
            host: "notes".into(),
            host_meta: "notes".into(),
            output: None,
            task: None,
            earlier: None,
            now: None,
            prompt_timeout: Duration::from_secs(5),
            review_timeout: Duration::from_secs(5),
        }))
    }

    fn tool_msg(calls: Vec<llm::ToolCall>) -> Result<llm::Message, llm::LlmError> {
        Ok(llm::Message { role: "assistant".into(), tool_calls: calls, finish: "tool_calls".into(), ..Default::default() })
    }

    fn final_msg(text: &str) -> Result<llm::Message, llm::LlmError> {
        Ok(llm::Message { role: "assistant".into(), content: text.into(), finish: "stop".into(), ..Default::default() })
    }

    fn call(id: &str, name: &str, args: &str) -> llm::ToolCall {
        llm::ToolCall { id: id.into(), name: name.into(), arguments: args.into() }
    }

    fn make_session(streamer: Arc<FakeStreamer>, gate: Arc<Gate>, tools: Arc<FakeTools>, max_calls: Option<i32>) -> agent::Session {
        agent::Session::new(AgentConfig {
            model: Some(streamer),
            gate: Some(gate),
            tools,
            redact: false,
            max_chars: 0,
            target: agent::Target::Note,
            max_tool_calls: max_calls,
        })
    }

    #[test]
    fn agent_write_tool_requires_approval_runs_and_is_audited() {
        let dir = test_dir("approve");
        let prompter = Arc::new(TestPrompter { answer: Answer::AllowOnce, prompts: Mutex::new(Vec::new()) });
        let gate = make_gate(&dir, Some(prompter.clone()), None, Mode::Ask);
        let streamer = FakeStreamer::new(vec![
            tool_msg(vec![call("c1", "replace_note_body", r#"{"note_id":"n1","markdown":"new body"}"#)]),
            final_msg("完成"),
        ]);
        let tools = FakeTools::new(Some("old body"));
        let mut sess = make_session(streamer.clone(), gate, tools.clone(), Some(25));
        let cancel: Cancel = Arc::new(AtomicBool::new(false));
        let mut events: Vec<AgentEvent> = Vec::new();
        let res = sess.turn(&cancel, "改一下", &HostMeta::default(), &mut |ev| events.push(ev));
        assert!(res.is_ok(), "{res:?}");
        // The approval prompt carried a unified diff of the old body.
        let prompts = prompter.prompts.lock().unwrap();
        assert_eq!(prompts.len(), 1);
        assert_eq!(prompts[0].action.tool, "replace_note_body");
        assert!(prompts[0].diff.contains("-old body"), "{}", prompts[0].diff);
        assert!(prompts[0].diff.contains("+new body"), "{}", prompts[0].diff);
        assert_eq!(prompts[0].decision.grade.category, "write");
        // The tool ran once with the validated arguments.
        let calls = tools.calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert!(calls[0].starts_with("replace_note_body "));
        // The model saw a second request with the tool result.
        let reqs = streamer.requests.lock().unwrap();
        assert_eq!(reqs.len(), 2);
        let last = reqs[1].messages.last().unwrap();
        assert_eq!(last.role, "tool");
        assert_eq!(last.tool_call_id, "c1");
        // Audit log has the read (diff) record and the write record.
        let recs = audit::Log::new(&dir).read_all();
        let write_rec = recs.iter().find(|r| r.category == "write").expect("write audit record");
        assert_eq!(write_rec.risk, "medium");
        assert_eq!(write_rec.verdict, "user-allow");
        assert_eq!(write_rec.decider, "user");
        assert_eq!(write_rec.exit_code, Some(0));
        assert!(!write_rec.diff_hash.is_empty());
        assert!(recs.iter().any(|r| r.category == "read" && r.verdict == "auto"));
        assert!(events.iter().any(|e| matches!(e, AgentEvent::Done(t) if t == "完成")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn agent_rejection_blocks_the_write() {
        let dir = test_dir("reject");
        let prompter = Arc::new(TestPrompter { answer: Answer::Reject, prompts: Mutex::new(Vec::new()) });
        let gate = make_gate(&dir, Some(prompter.clone()), None, Mode::Ask);
        let streamer = FakeStreamer::new(vec![
            tool_msg(vec![call("c1", "replace_note_body", r#"{"note_id":"n1","markdown":"new body"}"#)]),
            final_msg("好的"),
        ]);
        let tools = FakeTools::new(Some("old body"));
        let mut sess = make_session(streamer.clone(), gate, tools.clone(), Some(25));
        let cancel: Cancel = Arc::new(AtomicBool::new(false));
        let res = sess.turn(&cancel, "改一下", &HostMeta::default(), &mut |_| {});
        assert!(res.is_ok(), "{res:?}");
        assert!(tools.calls.lock().unwrap().is_empty(), "rejected write must not run");
        let reqs = streamer.requests.lock().unwrap();
        let last = reqs[1].messages.last().unwrap();
        assert!(last.content.contains("rejected by the user"), "{}", last.content);
        let recs = audit::Log::new(&dir).read_all();
        assert!(recs.iter().any(|r| r.category == "write" && r.verdict == "reject"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn agent_pauses_at_tool_limit_and_continues() {
        let dir = test_dir("pause");
        let gate = make_gate(&dir, None, None, Mode::Ask);
        let streamer = FakeStreamer::new(vec![
            tool_msg(vec![
                call("c1", "read_note", r#"{"note_id":"n1"}"#),
                call("c2", "read_note", r#"{"note_id":"n2"}"#),
            ]),
            final_msg("都读完了"),
        ]);
        let tools = FakeTools::new(None);
        let mut sess = make_session(streamer.clone(), gate, tools.clone(), Some(1));
        let cancel: Cancel = Arc::new(AtomicBool::new(false));
        let mut events: Vec<AgentEvent> = Vec::new();
        let res = sess.turn(&cancel, "读两篇", &HostMeta::default(), &mut |ev| events.push(ev));
        assert!(matches!(res, Err(AgentError::Paused)), "{res:?}");
        assert!(sess.paused());
        assert_eq!(tools.calls.lock().unwrap().len(), 1);
        assert!(events.iter().any(|e| matches!(e, AgentEvent::Pause(1))));
        // A new Turn refuses while paused; Continue grants another stretch.
        assert!(sess.turn(&cancel, "x", &HostMeta::default(), &mut |_| {}).is_err());
        let res = sess.continue_turn(&cancel, &mut |ev| events.push(ev));
        assert!(res.is_ok(), "{res:?}");
        assert!(!sess.paused());
        assert_eq!(tools.calls.lock().unwrap().len(), 2);
        assert!(events.iter().any(|e| matches!(e, AgentEvent::Done(t) if t == "都读完了")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn agent_bad_arguments_are_reported_without_running_the_tool() {
        let dir = test_dir("args");
        let gate = make_gate(&dir, None, None, Mode::Ask);
        let streamer = FakeStreamer::new(vec![
            tool_msg(vec![
                call("c1", "read_note", r#"{}"#),
                call("c2", "get_context", r#"{}"#),
                call("c3", "no_such_tool", r#"{}"#),
            ]),
            final_msg("ok"),
        ]);
        let tools = FakeTools::new(None);
        let mut sess = make_session(streamer.clone(), gate, tools.clone(), Some(25));
        let cancel: Cancel = Arc::new(AtomicBool::new(false));
        let mut cards: Vec<agent::ToolCard> = Vec::new();
        let res = sess.turn(&cancel, "hi", &HostMeta::default(), &mut |ev| {
            if let AgentEvent::Tool(c) = ev {
                cards.push(c);
            }
        });
        assert!(res.is_ok(), "{res:?}");
        // Only the valid zero-arg get_context call reached the tool layer.
        let calls = tools.calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert!(calls[0].starts_with("get_context"));
        assert!(cards.iter().any(|c| c.output.contains("missing tool argument: note_id")), "{cards:?}");
        assert!(cards.iter().any(|c| c.output.contains("unknown tool")), "{cards:?}");
        let reqs = streamer.requests.lock().unwrap();
        let tool_msgs: Vec<&llm::Message> = reqs[1].messages.iter().filter(|m| m.role == "tool").collect();
        assert_eq!(tool_msgs.len(), 3);
        assert!(tool_msgs[0].content.contains("missing tool argument"));
        assert!(tool_msgs[1].content.contains("ok"));
        assert!(tool_msgs[2].content.contains("unknown tool"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn agent_retry_after_model_error_and_review_mode() {
        let dir = test_dir("retry");
        let gate = make_gate(&dir, None, None, Mode::Ask);
        let streamer = FakeStreamer::new(vec![
            Err(llm::LlmError::Other("boom".into())),
            final_msg("回来了"),
        ]);
        let tools = FakeTools::new(None);
        let mut sess = make_session(streamer, gate, tools, Some(25));
        let cancel: Cancel = Arc::new(AtomicBool::new(false));
        let res = sess.turn(&cancel, "hi", &HostMeta::default(), &mut |_| {});
        assert!(matches!(res, Err(AgentError::Llm(_))), "{res:?}");
        assert!(sess.can_retry());
        let res = sess.retry(&cancel, &mut |_| {});
        assert!(res.is_ok(), "{res:?}");
        assert!(!sess.can_retry());

        // Review mode: a write goes to the review model; allow runs it without a prompter.
        struct YesReviewer;
        impl Reviewer for YesReviewer {
            fn review(&self, _cancel: &Cancel, input: &ReviewInput) -> Result<(bool, String), String> {
                assert_eq!(input.category, "write");
                Ok((true, "fits the request".into()))
            }
        }
        let dir2 = test_dir("review");
        let gate = make_gate(&dir2, None, Some(Arc::new(YesReviewer)), Mode::Review);
        let streamer = FakeStreamer::new(vec![
            tool_msg(vec![call("c1", "create_note", r#"{"title":"T","markdown":"body"}"#)]),
            final_msg("建好了"),
        ]);
        let tools = FakeTools::new(None);
        let mut sess = make_session(streamer, gate, tools.clone(), Some(25));
        let mut cards = Vec::new();
        let res = sess.turn(&cancel, "新建一篇", &HostMeta::default(), &mut |ev| {
            if let AgentEvent::Tool(c) = ev {
                cards.push(c);
            }
        });
        assert!(res.is_ok(), "{res:?}");
        assert_eq!(tools.calls.lock().unwrap().len(), 1);
        assert!(cards.iter().any(|c| c.verdict == "reviewer"));
        let recs = audit::Log::new(&dir2).read_all();
        assert!(recs.iter().any(|r| r.category == "write" && r.verdict == "reviewer-allow" && r.decider == "reviewer" && r.review_reason == "fits the request"));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&dir2);
    }

    /* ── mock HTTP server for the LLM wire formats ── */

    fn mock_http(status: &str, content_type: &str, body: &str) -> (String, std::thread::JoinHandle<String>) {
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let status = status.to_string();
        let content_type = content_type.to_string();
        let body = body.to_string();
        let handle = std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            sock.set_read_timeout(Some(Duration::from_secs(5))).ok();
            let mut buf = Vec::new();
            let mut tmp = [0u8; 4096];
            let mut header_end = None;
            let mut content_len = 0usize;
            loop {
                let n = sock.read(&mut tmp).unwrap_or(0);
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&tmp[..n]);
                if header_end.is_none() {
                    if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        header_end = Some(i + 4);
                        let head = String::from_utf8_lossy(&buf[..i]).to_lowercase();
                        for line in head.lines() {
                            if let Some(v) = line.strip_prefix("content-length:") {
                                content_len = v.trim().parse().unwrap_or(0);
                            }
                        }
                    }
                }
                if let Some(h) = header_end {
                    if buf.len() >= h + content_len {
                        break;
                    }
                }
            }
            let h = header_end.unwrap_or(buf.len());
            let request_head = String::from_utf8_lossy(&buf[..h]).to_string();
            let request_body = String::from_utf8_lossy(&buf[h..]).to_string();
            let resp = format!(
                "HTTP/1.1 {status}\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = sock.write_all(resp.as_bytes());
            let _ = sock.flush();
            format!("{request_head}\n{request_body}")
        });
        (format!("http://127.0.0.1:{port}/v1"), handle)
    }

    #[test]
    fn llm_chat_streams_text_tool_calls_usage_and_scrubs_key() {
        let sse = "data: {\"choices\":[{\"delta\":{\"content\":\"你好\"}}]}\n\n\
data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"function\":{\"name\":\"read_note\",\"arguments\":\"{\\\"note_id\\\":\"}}]}}]}\n\n\
data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"\\\"n1\\\"}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n\
data: {\"choices\":[],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":5,\"total_tokens\":15}}\n\n\
data: [DONE]\n\n";
        let (base, handle) = mock_http("200 OK", "text/event-stream", sse);
        let mut client = llm::Client::new(&base, "sk-test-key", "gpt-x", llm::FORMAT_CHAT);
        client.temperature = Some(0.3);
        client.timeout = Some(Duration::from_secs(5));
        let req = llm::Request {
            messages: vec![llm::Message::system("sys"), llm::Message::user("hi")],
            tools: agent::tools::tool_defs(),
            ..Default::default()
        };
        let mut text = String::new();
        let mut usage = None;
        let msg = client
            .stream(req, &mut |ev| {
                text.push_str(&ev.content);
                if ev.usage.is_some() {
                    usage = ev.usage;
                }
            })
            .expect("stream ok");
        let sent = handle.join().unwrap();
        assert!(sent.contains("/v1/chat/completions"), "{sent}");
        assert!(sent.contains("\"stream\":true"));
        assert!(sent.contains("read_note"));
        assert!(sent.contains("Bearer sk-test-key"));
        assert_eq!(text, "你好");
        assert_eq!(msg.content, "你好");
        assert_eq!(msg.finish, "tool_calls");
        assert_eq!(msg.tool_calls.len(), 1);
        assert_eq!(msg.tool_calls[0].id, "call_1");
        assert_eq!(msg.tool_calls[0].name, "read_note");
        assert_eq!(msg.tool_calls[0].arguments, "{\"note_id\":\"n1\"}");
        let u = usage.expect("usage event");
        assert_eq!((u.input, u.output, u.total), (10, 5, 15));

        // HTTP error: the API key is scrubbed from the message.
        let (base2, handle2) = mock_http("401 Unauthorized", "application/json", r#"{"error":{"message":"bad key sk-leak-me"}}"#);
        let client2 = llm::Client::new(&base2, "sk-leak-me", "gpt-x", llm::FORMAT_CHAT);
        let err = client2.stream(llm::Request { messages: vec![llm::Message::user("hi")], ..Default::default() }, &mut |_| {}).unwrap_err();
        let _ = handle2.join().unwrap();
        let shown = err.to_string();
        assert!(shown.contains("401"), "{shown}");
        assert!(!shown.contains("sk-leak-me"), "key leaked: {shown}");
    }

    #[test]
    fn llm_anthropic_streams_thinking_text_and_tool_use() {
        let sse = "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":20}}}\n\n\
event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"thinking\",\"thinking\":\"\"}}\n\n\
event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"想一想\"}}\n\n\
event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n\
event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"text_delta\",\"text\":\"好的\"}}\n\n\
event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":2,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_1\",\"name\":\"list_notes\",\"input\":{}}}\n\n\
event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":2,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"limit\\\":5}\"}}\n\n\
event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"},\"usage\":{\"output_tokens\":7}}\n\n\
event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";
        let (base, handle) = mock_http("200 OK", "text/event-stream", sse);
        let client = llm::Client::new(&base, "sk-ant", "claude-x", llm::FORMAT_ANTHROPIC);
        let req = llm::Request {
            messages: vec![llm::Message::system("sys"), llm::Message::user("列一下")],
            tools: agent::tools::tool_defs(),
            ..Default::default()
        };
        let mut text = String::new();
        let mut thinking = String::new();
        let msg = client
            .stream(req, &mut |ev| {
                text.push_str(&ev.content);
                thinking.push_str(&ev.thinking);
            })
            .expect("anthropic stream ok");
        let sent = handle.join().unwrap();
        assert!(sent.contains("/v1/messages"), "{sent}");
        assert!(sent.contains("x-api-key: sk-ant") || sent.to_lowercase().contains("x-api-key: sk-ant"), "{sent}");
        assert!(sent.contains("\"max_tokens\":32000"), "{sent}");
        assert_eq!(text, "好的");
        assert_eq!(thinking, "想一想");
        assert_eq!(msg.content, "好的");
        assert_eq!(msg.finish, "tool_calls");
        assert_eq!(msg.tool_calls.len(), 1);
        assert_eq!(msg.tool_calls[0].id, "toolu_1");
        assert_eq!(msg.tool_calls[0].name, "list_notes");
        assert_eq!(msg.tool_calls[0].arguments, "{\"limit\":5}");
        // thinking blocks are replayed as opaque data on the next request
        assert!(msg.opaque.is_some());
    }

    #[test]
    fn llm_responses_streams_text_and_function_call() {
        let sse = "data: {\"type\":\"response.output_text.delta\",\"delta\":\"嗨\"}\n\n\
data: {\"type\":\"response.output_item.done\",\"output_index\":0,\"item\":{\"type\":\"function_call\",\"call_id\":\"fc_1\",\"name\":\"get_context\",\"arguments\":\"{}\"}}\n\n\
data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\",\"output\":[{\"type\":\"message\",\"content\":[{\"type\":\"output_text\",\"text\":\"嗨\"}]},{\"type\":\"function_call\",\"call_id\":\"fc_1\",\"name\":\"get_context\",\"arguments\":\"{}\"}],\"usage\":{\"input_tokens\":9,\"output_tokens\":3,\"total_tokens\":12}}}\n\n";
        let (base, handle) = mock_http("200 OK", "text/event-stream", sse);
        let client = llm::Client::new(&base, "sk-oa", "gpt-resp", llm::FORMAT_RESPONSES);
        let req = llm::Request {
            messages: vec![llm::Message::system("sys"), llm::Message::user("hi")],
            tools: agent::tools::tool_defs(),
            effort: "low".into(),
            ..Default::default()
        };
        let mut text = String::new();
        let msg = client
            .stream(req, &mut |ev| text.push_str(&ev.content))
            .expect("responses stream ok");
        let sent = handle.join().unwrap();
        assert!(sent.contains("/v1/responses"), "{sent}");
        assert!(sent.contains("\"store\":false"), "{sent}");
        assert!(sent.contains("reasoning"), "{sent}");
        assert_eq!(text, "嗨");
        assert_eq!(msg.content, "嗨");
        assert_eq!(msg.finish, "tool_calls");
        assert_eq!(msg.tool_calls.len(), 1);
        assert_eq!(msg.tool_calls[0].id, "fc_1");
        assert_eq!(msg.tool_calls[0].arguments, "{}");
    }
}
