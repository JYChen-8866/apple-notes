//! Port of SSHYard `internal/ai/llm/llm.go`: one streaming completion against the configured
//! base URL, with function tools, in one of three wire formats (OpenAI Chat Completions,
//! OpenAI Responses and Anthropic Messages). The API key is a header only; it is never written
//! to a log, and errors that would quote it are scrubbed.

pub mod anthropic;
pub mod chat;
pub mod http;
pub mod models;
pub mod protocol;
pub mod responses;
pub mod usage;

use base64::Engine as _;
use serde_json::Value;
use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

pub use protocol::{ProtocolDiag, ProtocolError};
pub use usage::{Usage, WireUsage};

pub const FORMAT_CHAT: &str = "chat";
pub const FORMAT_RESPONSES: &str = "responses";
pub const FORMAT_ANTHROPIC: &str = "anthropic";

/// Formats in the order the settings show them.
pub const FORMATS: [&str; 3] = [FORMAT_CHAT, FORMAT_RESPONSES, FORMAT_ANTHROPIC];

pub const EFFORT_NONE: &str = "none";
pub const EFFORT_LOW: &str = "low";
pub const EFFORT_MEDIUM: &str = "medium";
pub const EFFORT_HIGH: &str = "high";
pub const EFFORT_XHIGH: &str = "xhigh";

/// The max_tokens an Anthropic request sends when none is configured.
pub const ANTHROPIC_MAX_TOKENS: i64 = 32000;

/// The most of one response body a turn will read.
pub const DEFAULT_MAX_BYTES: usize = 8 << 20;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct APIError {
    pub status: i32,
    pub message: String,
    pub truncated: bool,
    pub key: String,
}

const DETAIL_MAX: usize = 300;

impl APIError {
    /// The provider's message, without the API key, on one line of at most 300 runes.
    pub fn detail(&self) -> String {
        let scrubbed = self.scrubbed();
        let joined = scrubbed.split_whitespace().collect::<Vec<_>>().join(" ");
        let chars: Vec<char> = joined.chars().collect();
        if chars.len() > DETAIL_MAX {
            let mut s: String = chars[..DETAIL_MAX].iter().collect();
            s.push('…');
            s
        } else {
            joined
        }
    }

    pub fn scrubbed(&self) -> String {
        if self.key.is_empty() {
            self.message.clone()
        } else {
            self.message.replace(&self.key, "[redacted]")
        }
    }
}

impl fmt::Display for APIError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let msg = self.scrubbed();
        if self.truncated {
            write!(f, "llm: {}: {} (truncated)", self.status, msg)
        } else {
            write!(f, "llm: {}: {}", self.status, msg)
        }
    }
}

impl std::error::Error for APIError {}

#[derive(Debug, Clone)]
pub enum LlmError {
    Api(APIError),
    Protocol(ProtocolError),
    /// Incomplete response (missing/unsuccessful completion or interrupted tool calls).
    Incomplete(String),
    /// Explicit, structurally complete length response with no tool calls.
    TokenLimit(String),
    TooBig,
    BaseUrl,
    Cancelled,
    Timeout,
    Other(String),
}

impl LlmError {
    pub fn is_cancelled(&self) -> bool {
        matches!(self, LlmError::Cancelled)
    }
    pub fn is_timeout(&self) -> bool {
        matches!(self, LlmError::Timeout)
    }
    pub fn protocol_code(&self) -> Option<&str> {
        match self {
            LlmError::Protocol(p) => Some(&p.code),
            _ => None,
        }
    }
}

impl fmt::Display for LlmError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LlmError::Api(e) => write!(f, "{e}"),
            LlmError::Protocol(e) => write!(f, "{e}"),
            LlmError::Incomplete(m) => write!(f, "{m}"),
            LlmError::TokenLimit(m) => write!(f, "{m}"),
            LlmError::TooBig => write!(f, "llm: response exceeds the size cap"),
            LlmError::BaseUrl => write!(f, "llm: base URL must be http or https with a host"),
            LlmError::Cancelled => write!(f, "已取消"),
            LlmError::Timeout => write!(f, "llm: no response in time"),
            LlmError::Other(m) => write!(f, "{m}"),
        }
    }
}

impl std::error::Error for LlmError {}

/// Client talks to one endpoint. A nil temperature/top_p or a zero output limit is omitted so
/// the provider's default applies; an Anthropic request, which needs max_tokens, then sends
/// `ANTHROPIC_MAX_TOKENS`.
#[derive(Clone)]
pub struct Client {
    pub format: String,
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    pub headers: HashMap<String, String>,
    pub temperature: Option<f64>,
    pub top_p: Option<f64>,
    pub max_tokens: i64,
    /// Opt-in limits by wire ID (the request model can differ from `model`).
    pub model_max_tokens: HashMap<String, i64>,
    /// Sends a Chat Completions limit as `max_tokens` rather than `max_completion_tokens`.
    pub legacy_max_tokens: bool,
    /// Caps the response body of one call. Zero means `DEFAULT_MAX_BYTES`.
    pub max_bytes: usize,
    /// How long a completion waits for the reply to start (and between pieces).
    pub timeout: Option<Duration>,
    /// Cooperative cancellation flag checked while streaming.
    pub cancel: Option<Arc<AtomicBool>>,
    /// Safe structural diagnostics when a recoverable provider protocol quirk is normalized.
    pub on_warning: Option<Arc<dyn Fn(&str, &ProtocolDiag) + Send + Sync>>,
}

impl Default for Client {
    fn default() -> Self {
        Client {
            format: FORMAT_CHAT.to_string(),
            base_url: String::new(),
            api_key: String::new(),
            model: String::new(),
            headers: HashMap::new(),
            temperature: None,
            top_p: None,
            max_tokens: 0,
            model_max_tokens: HashMap::new(),
            legacy_max_tokens: false,
            max_bytes: 0,
            timeout: None,
            cancel: None,
            on_warning: None,
        }
    }
}

impl Client {
    pub fn new(base_url: &str, api_key: &str, model: &str, format: &str) -> Self {
        Client {
            format: format.to_string(),
            base_url: base_url.to_string(),
            api_key: api_key.to_string(),
            model: model.to_string(),
            ..Default::default()
        }
    }

    pub fn format(&self) -> &str {
        match self.format.as_str() {
            FORMAT_RESPONSES | FORMAT_ANTHROPIC => &self.format,
            _ => FORMAT_CHAT,
        }
    }

    pub fn canceled(&self) -> bool {
        self.cancel.as_ref().is_some_and(|c| c.load(Ordering::Relaxed))
    }

    pub fn max_bytes(&self) -> usize {
        if self.max_bytes > 0 {
            self.max_bytes
        } else {
            DEFAULT_MAX_BYTES
        }
    }

    pub fn max_tokens(&self, req: &Request) -> i64 {
        if req.max_tokens > 0 {
            req.max_tokens
        } else if self.max_tokens > 0 {
            self.max_tokens
        } else {
            self.model_max_tokens.get(&req.model).copied().unwrap_or(0)
        }
    }

    /// Check the endpoint with a tiny request and no tools. Only the Anthropic format, which
    /// requires a limit, sends one.
    pub fn test(&self) -> Result<(), LlmError> {
        let mut req = Request {
            messages: vec![Message { role: "user".into(), content: "ping".into(), ..Default::default() }],
            ..Default::default()
        };
        if self.format() == FORMAT_ANTHROPIC {
            req.max_tokens = 16;
        }
        let mut probe = self.clone();
        probe.model_max_tokens.clear();
        match probe.stream(req, &mut |_| {}) {
            Ok(_) => Ok(()),
            Err(LlmError::TokenLimit(_)) => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// Post one completion with streaming on and return the assembled assistant message.
    /// A redirect is refused (ureq is configured with `max_redirects(0)`), so the key is not
    /// sent to another service.
    pub fn stream(&self, mut req: Request, emit: &mut dyn FnMut(Event)) -> Result<Message, LlmError> {
        let model = if req.model.is_empty() { self.model.clone() } else { req.model.clone() };
        if model.is_empty() {
            return Err(LlmError::Other("llm: model is empty".into()));
        }
        req.model = model.clone();
        let (path, payload): (&str, Vec<u8>) = match self.format() {
            FORMAT_RESPONSES => ("/responses", self.responses_payload(&req).map_err(LlmError::Other)?),
            FORMAT_ANTHROPIC => ("/messages", self.anthropic_payload(&req).map_err(LlmError::Other)?),
            _ => {
                req.include_usage = true;
                ("/chat/completions", self.chat_payload(&req).map_err(LlmError::Other)?)
            }
        };
        let resp = self.do_request("POST", path, &[], Some(&payload))?;
        let status = resp.status().as_u16() as i32;
        let content_type = resp.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
        let mut br = self.body(resp)?;
        let mut opts = protocol::StreamOpts {
            usage: WireUsage::default(),
            has_tools: !req.tools.is_empty(),
            no_req_tools: protocol::no_required_tools(&req.tools),
            model: model.clone(),
            status,
            ctype: protocol::sanitize_content_type(&content_type),
        };
        let result = match self.format() {
            FORMAT_RESPONSES => self.read_responses(&mut br, emit, &mut opts),
            FORMAT_ANTHROPIC => self.read_anthropic(&mut br, emit, &mut opts),
            _ => self.read_chat_with(&mut br, emit, &mut opts),
        };
        let mut msg = match result {
            Ok(m) => m,
            Err(e) => {
                let e = self.read_err(e);
                let e = match e {
                    LlmError::Protocol(mut pe) => {
                        protocol::enrich_protocol_err(&mut pe, self.format(), &model, status, &content_type, br.json);
                        LlmError::Protocol(pe)
                    }
                    other => other,
                };
                return Err(e);
            }
        };
        if br.exceeded() {
            return Err(LlmError::TooBig);
        }
        if msg.opaque.is_some() {
            msg.opaque_format = self.format().to_string();
            msg.opaque_model = model;
        }
        if let Some(u) = opts.usage.result(self.format()) {
            emit(Event { content: String::new(), thinking: String::new(), usage: Some(u) });
        }
        Ok(msg)
    }

    /// `m`'s replay data when it was produced by this format and model.
    pub fn opaque(&self, m: &Message, model: &str) -> Option<Value> {
        match &m.opaque {
            Some(v) if m.opaque_format == self.format() && m.opaque_model == model => Some(v.clone()),
            _ => None,
        }
    }

    pub fn warn(&self, code: &str, mut diag: ProtocolDiag) {
        if let Some(cb) = &self.on_warning {
            if diag.format.is_empty() {
                diag.format = self.format().to_string();
            }
            cb(code, &diag);
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Message {
    pub role: String,
    pub content: String,
    pub parts: Vec<Part>,
    pub tool_calls: Vec<ToolCall>,
    pub tool_call_id: String,
    pub finish: String,
    /// Replay data the provider needs back with an assistant message (reasoning items or
    /// signed thinking blocks). Replayed only to the format and model that produced it.
    pub opaque: Option<Value>,
    pub opaque_format: String,
    pub opaque_model: String,
}

impl Message {
    pub fn system(content: impl Into<String>) -> Self {
        Message { role: "system".into(), content: content.into(), ..Default::default() }
    }
    pub fn user(content: impl Into<String>) -> Self {
        Message { role: "user".into(), content: content.into(), ..Default::default() }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Part {
    pub name: String,
    pub mime: String,
    pub data: Vec<u8>,
}

impl Part {
    pub fn is_image(&self) -> bool {
        self.mime.starts_with("image/")
    }
}

/// One function call, arguments accumulated from the stream.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: String,
}

/// A function the model may call. `parameters` is a JSON schema.
#[derive(Debug, Clone, Default)]
pub struct Tool {
    pub name: String,
    pub description: String,
    pub parameters: String,
}

/// One completion. `model` and `effort` override the client's model and the provider's default
/// thinking when set.
#[derive(Debug, Clone, Default)]
pub struct Request {
    pub messages: Vec<Message>,
    pub tools: Vec<Tool>,
    pub model: String,
    pub effort: String,
    pub max_tokens: i64,
    pub include_usage: bool,
}

/// One piece of streamed text.
#[derive(Debug, Clone, Default)]
pub struct Event {
    pub content: String,
    pub thinking: String,
    pub usage: Option<Usage>,
}

pub fn data_url(p: &Part) -> String {
    format!("data:{};base64,{}", p.mime, base64::engine::general_purpose::STANDARD.encode(&p.data))
}

/// Validate a decoded message whose `finish` each format maps to stop/length/tool_calls.
pub fn validate_message(c: &Client, msg: &mut Message, mut diag: ProtocolDiag, opts: &protocol::StreamOpts) -> Result<(), LlmError> {
    diag.finish = msg.finish.clone();
    diag.content_bytes = msg.content.len();
    diag.tool_calls = protocol::tool_call_diags(&msg.tool_calls);
    match msg.finish.as_str() {
        "stop" => {
            if !msg.tool_calls.is_empty() {
                if !opts.has_tools {
                    return Err(LlmError::Protocol(protocol::protocol_err(
                        protocol::PROTO_TOOLS_WITH_STOP,
                        "tools without tool_calls completion",
                        diag,
                    )));
                }
                check_tool_calls(&msg.tool_calls, &diag)?;
                let mut warn_diag = diag.clone();
                warn_diag.model = opts.model.clone();
                warn_diag.http_status = opts.status;
                warn_diag.content_type = opts.ctype.clone();
                c.warn(protocol::PROTO_TOOLS_WITH_STOP, warn_diag);
                msg.finish = "tool_calls".into();
                return Ok(());
            }
        }
        "length" => {
            if !msg.tool_calls.is_empty() {
                return Err(LlmError::Incomplete("llm: incomplete response: token limit interrupted tool calls".into()));
            }
            return Err(LlmError::TokenLimit("llm: incomplete response: output token limit reached".into()));
        }
        "tool_calls" => {
            if msg.tool_calls.is_empty() {
                return Err(LlmError::Protocol(protocol::protocol_err(
                    protocol::PROTO_NO_COMPLETED_TOOLS,
                    "no completed tools",
                    diag,
                )));
            }
        }
        _ => {
            return Err(LlmError::Incomplete("llm: incomplete response: missing or unsuccessful completion".into()));
        }
    }
    check_tool_calls(&msg.tool_calls, &diag)
}

pub fn check_tool_calls(calls: &[ToolCall], diag: &ProtocolDiag) -> Result<(), LlmError> {
    let mut ids = std::collections::HashSet::new();
    for tc in calls {
        if tc.id.trim().is_empty() {
            return Err(LlmError::Protocol(protocol::protocol_err(
                protocol::PROTO_TOOL_CALL_MISSING_ID,
                "missing tool call id",
                diag.clone(),
            )));
        }
        if tc.name.trim().is_empty() {
            return Err(LlmError::Protocol(protocol::protocol_err(
                protocol::PROTO_TOOL_CALL_MISSING_NAME,
                "missing tool call name",
                diag.clone(),
            )));
        }
        if !ids.insert(tc.id.clone()) {
            return Err(LlmError::Protocol(protocol::protocol_err(
                protocol::PROTO_TOOL_CALL_DUPLICATE_ID,
                "duplicate tool call id",
                diag.clone(),
            )));
        }
        let args = tc.arguments.trim();
        if args.is_empty() {
            return Err(LlmError::Protocol(protocol::protocol_err(
                protocol::PROTO_TOOL_CALL_EMPTY_ARGS,
                "empty tool call arguments",
                diag.clone(),
            )));
        }
        if !args.starts_with('{') || serde_json::from_str::<Value>(args).is_err() {
            return Err(LlmError::Protocol(protocol::protocol_err(
                protocol::PROTO_TOOL_CALL_INVALID_ARGS,
                "invalid tool call arguments JSON",
                diag.clone(),
            )));
        }
    }
    Ok(())
}
