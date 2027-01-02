//! Port of SSHYard `internal/ai/llm/protocol.go`: fixed, local protocol error codes and safe
//! structural diagnostics (never provider payloads or credentials).

use serde::Serialize;
use serde_json::Value;
use std::fmt;

pub const PROTO_MISSING_DELTA: &str = "missing_delta";
pub const PROTO_MISSING_MESSAGE: &str = "missing_message";
pub const PROTO_DATA_AFTER_COMPLETION: &str = "data_after_completion";
pub const PROTO_TOOLS_WITH_STOP: &str = "tools_with_stop";
pub const PROTO_NO_COMPLETED_TOOLS: &str = "no_completed_tools";
pub const PROTO_NEGATIVE_TOOL_INDEX: &str = "negative_tool_index";
pub const PROTO_CONFLICTING_TOOL_ID: &str = "conflicting_tool_id";
pub const PROTO_CONFLICTING_TOOL_NAME: &str = "conflicting_tool_name";
pub const PROTO_TOOL_CALL_MISSING_ID: &str = "tool_call_missing_id";
pub const PROTO_TOOL_CALL_MISSING_NAME: &str = "tool_call_missing_name";
pub const PROTO_TOOL_CALL_DUPLICATE_ID: &str = "tool_call_duplicate_id";
pub const PROTO_TOOL_CALL_EMPTY_ARGS: &str = "tool_call_empty_args";
pub const PROTO_TOOL_CALL_INVALID_ARGS: &str = "tool_call_invalid_args";
pub const PROTO_BAD_CONTENT_BLOCK: &str = "bad_content_block";
pub const PROTO_DELTA_WITHOUT_BLOCK: &str = "delta_without_block";
pub const PROTO_COMPLETION_WITHOUT_RESP: &str = "completion_without_response";

#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct ToolCallDiag {
    pub index: usize,
    pub has_id: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub name: String,
    pub args_bytes: usize,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub args_shape: String,
    pub args_valid_json: bool,
    #[serde(skip_serializing_if = "is_zero_i64")]
    pub json_err_offset: i64,
}

fn is_zero_i64(v: &i64) -> bool {
    *v == 0
}

#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct ProtocolDiag {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub format: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub model: String,
    #[serde(skip_serializing_if = "is_zero_i32")]
    pub http_status: i32,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub content_type: String,
    #[serde(skip_serializing_if = "is_false")]
    pub json_body: bool,
    #[serde(skip_serializing_if = "is_zero")]
    pub chunks: usize,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub finish: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub event_type: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub top_keys: Vec<String>,
    #[serde(skip_serializing_if = "is_zero")]
    pub content_bytes: usize,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<ToolCallDiag>,
}

fn is_zero(v: &usize) -> bool {
    *v == 0
}
fn is_zero_i32(v: &i32) -> bool {
    *v == 0
}
fn is_false(v: &bool) -> bool {
    !*v
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtocolError {
    pub code: String,
    pub reason: String,
    pub diag: ProtocolDiag,
}

impl ProtocolError {
    pub fn new(code: &str, reason: &str, diag: ProtocolDiag) -> Self {
        ProtocolError { code: code.to_string(), reason: reason.to_string(), diag }
    }
}

impl fmt::Display for ProtocolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if !self.reason.is_empty() {
            write!(f, "llm: invalid response protocol: {}", self.reason)
        } else if !self.code.is_empty() {
            write!(f, "llm: invalid response protocol: {}", self.code)
        } else {
            write!(f, "llm: invalid response protocol")
        }
    }
}

impl std::error::Error for ProtocolError {}

pub fn protocol_err(code: &str, reason: &str, diag: ProtocolDiag) -> ProtocolError {
    ProtocolError::new(code, reason, diag)
}

/// A `ProtocolError` wrapped as `LlmError::Protocol`, for the format readers.
pub fn protocol_err_diag(code: &str, reason: &str, diag: ProtocolDiag) -> crate::ai::llm::LlmError {
    crate::ai::llm::LlmError::Protocol(ProtocolError::new(code, reason, diag))
}

/// Fill in the format/model/status/type fields of a ProtocolError's diagnostics in place.
pub fn enrich_protocol_err(err: &mut ProtocolError, format: &str, model: &str, status: i32, content_type: &str, json_body: bool) {
    if err.diag.format.is_empty() {
        err.diag.format = format.to_string();
    }
    if err.diag.model.is_empty() {
        err.diag.model = model.to_string();
    }
    if err.diag.http_status == 0 {
        err.diag.http_status = status;
    }
    if err.diag.content_type.is_empty() {
        err.diag.content_type = sanitize_content_type(content_type);
    }
    err.diag.json_body = err.diag.json_body || json_body;
}

pub fn sanitize_content_type(ct: &str) -> String {
    let mut ct = ct.trim();
    if let Some(i) = ct.find(';') {
        ct = ct[..i].trim();
    }
    if ct.len() > 64 {
        ct = &ct[..64];
    }
    ct.to_string()
}

/// Sorted top-level field names of one JSON object, for safe structural diagnostics.
pub fn top_json_keys(raw: &str) -> Vec<String> {
    let Ok(Value::Object(map)) = serde_json::from_str::<Value>(raw) else { return Vec::new() };
    if map.is_empty() {
        return Vec::new();
    }
    let mut keys: Vec<String> = map.keys().map(|k| if k.len() > 32 { k[..32].to_string() } else { k.clone() }).collect();
    keys.sort();
    keys.truncate(16);
    keys
}

fn args_shape(trimmed: &[u8]) -> String {
    match trimmed.first() {
        None => "empty".into(),
        Some(b'{') => "object".into(),
        Some(b'[') => "array".into(),
        Some(b'"') => "string".into(),
        Some(_) => {
            if trimmed == b"null" {
                "null".into()
            } else {
                "other".into()
            }
        }
    }
}

pub fn tool_call_diags(calls: &[crate::ai::llm::ToolCall]) -> Vec<ToolCallDiag> {
    if calls.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(calls.len());
    for (i, tc) in calls.iter().enumerate() {
        let raw = tc.arguments.trim().as_bytes();
        let parsed = serde_json::from_slice::<Value>(raw);
        let valid = !raw.is_empty() && parsed.is_ok();
        let offset = if !raw.is_empty() && !valid {
            match serde_json::from_slice::<Value>(raw) {
                Err(e) => e.column() as i64,
                _ => 0,
            }
        } else {
            0
        };
        let mut name = tc.name.trim().to_string();
        if name.len() > 64 {
            name = name.chars().take(64).collect();
        }
        out.push(ToolCallDiag {
            index: i,
            has_id: !tc.id.trim().is_empty(),
            name,
            args_bytes: tc.arguments.len(),
            args_shape: args_shape(raw),
            args_valid_json: valid,
            json_err_offset: offset,
        });
    }
    out
}

pub fn msg_diag(chunks: usize, msg: &crate::ai::llm::Message, top_keys: Vec<String>) -> ProtocolDiag {
    ProtocolDiag {
        chunks,
        finish: msg.finish.clone(),
        top_keys,
        content_bytes: msg.content.len(),
        tool_calls: tool_call_diags(&msg.tool_calls),
        ..Default::default()
    }
}

/// Declared tools whose JSON schema has no required properties (such as get_context).
pub fn no_required_tools(tools: &[crate::ai::llm::Tool]) -> std::collections::HashMap<String, bool> {
    let mut out = std::collections::HashMap::new();
    for t in tools {
        let name = t.name.trim();
        if name.is_empty() {
            continue;
        }
        let params = t.parameters.trim();
        if params.is_empty() {
            out.insert(name.to_string(), true);
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(params) else { continue };
        let no_req = v.get("required").and_then(|r| r.as_array()).map(|a| a.is_empty()).unwrap_or(true);
        if no_req {
            out.insert(name.to_string(), true);
        }
    }
    out
}

#[derive(Debug, Clone)]
pub struct StreamOpts {
    pub usage: crate::ai::llm::usage::WireUsage,
    pub has_tools: bool,
    pub no_req_tools: std::collections::HashMap<String, bool>,
    pub model: String,
    pub status: i32,
    pub ctype: String,
}
