//! Port of SSHYard `internal/ai/llm/anthropic.go`: the Anthropic Messages wire format,
//! POST {base}/messages. System messages become the top-level system prompt, tool results go
//! back in a user message, and signed thinking blocks are replayed with the assistant message
//! they belong to.

use super::http::{consume_sse, BodyReader};
use super::protocol::{self, protocol_err_diag, top_json_keys, ProtocolDiag, StreamOpts};
use super::usage::WireUsage;
use super::{Client, Event, LlmError, Message, ToolCall};
use serde_json::{json, Value};
use std::collections::BTreeMap;

impl Client {
    pub fn anthropic_payload(&self, req: &super::Request) -> Result<Vec<u8>, String> {
        let (system, msgs) = self.anthropic_messages(&req.messages, &req.model);
        let mut n = self.max_tokens(req);
        if n <= 0 {
            n = super::ANTHROPIC_MAX_TOKENS;
        }
        let mut body = serde_json::Map::new();
        body.insert("model".into(), json!(req.model));
        body.insert("messages".into(), Value::Array(msgs));
        body.insert("max_tokens".into(), json!(n));
        body.insert("stream".into(), json!(true));
        if !system.is_empty() {
            body.insert("system".into(), json!(system));
        }
        if let Some(t) = self.temperature {
            body.insert("temperature".into(), json!(t));
        }
        if let Some(p) = self.top_p {
            body.insert("top_p".into(), json!(p));
        }
        if !req.effort.is_empty() && req.effort != super::EFFORT_NONE {
            body.insert("thinking".into(), json!({"type": "adaptive", "display": "summarized"}));
            body.insert("output_config".into(), json!({"effort": req.effort}));
        }
        if !req.tools.is_empty() {
            let tools: Vec<Value> = req
                .tools
                .iter()
                .map(|t| {
                    let schema = if t.parameters.trim().is_empty() {
                        json!({"type": "object"})
                    } else {
                        serde_json::from_str(&t.parameters).unwrap_or_else(|_| json!({"type": "object"}))
                    };
                    let mut w = serde_json::Map::new();
                    w.insert("name".into(), json!(t.name));
                    w.insert("input_schema".into(), schema);
                    if !t.description.is_empty() {
                        w.insert("description".into(), json!(t.description));
                    }
                    Value::Object(w)
                })
                .collect();
            body.insert("tools".into(), Value::Array(tools));
        }
        serde_json::to_vec(&Value::Object(body)).map_err(|e| e.to_string())
    }

    /// Join the system messages into one prompt and merge consecutive messages of one role,
    /// as tool results and the next question must share the user turn.
    fn anthropic_messages(&self, in_msgs: &[Message], model: &str) -> (String, Vec<Value>) {
        let mut system: Vec<String> = Vec::new();
        let mut out: Vec<(String, Vec<Value>)> = Vec::new();
        let mut add = |role: &str, blocks: Vec<Value>, out: &mut Vec<(String, Vec<Value>)>| {
            if blocks.is_empty() {
                return;
            }
            if let Some((r, b)) = out.last_mut() {
                if r == role {
                    b.extend(blocks);
                    return;
                }
            }
            out.push((role.to_string(), blocks));
        };
        for m in in_msgs {
            match m.role.as_str() {
                "system" => {
                    if !m.content.is_empty() {
                        system.push(m.content.clone());
                    }
                }
                "tool" => {
                    let mut b = serde_json::Map::new();
                    b.insert("type".into(), json!("tool_result"));
                    b.insert("tool_use_id".into(), json!(m.tool_call_id));
                    if !m.content.is_empty() {
                        b.insert("content".into(), json!(m.content));
                    }
                    add("user", vec![Value::Object(b)], &mut out);
                }
                "assistant" => {
                    let mut blocks: Vec<Value> = Vec::new();
                    if let Some(Value::Array(think)) = self.opaque(m, model) {
                        blocks.extend(think);
                    }
                    if !m.content.is_empty() {
                        blocks.push(json!({"type": "text", "text": m.content}));
                    }
                    for tc in &m.tool_calls {
                        let input = serde_json::from_str::<Value>(&tc.arguments).unwrap_or_else(|_| json!({}));
                        blocks.push(json!({"type": "tool_use", "id": tc.id, "name": tc.name, "input": input}));
                    }
                    add("assistant", blocks, &mut out);
                }
                _ => {
                    let mut blocks: Vec<Value> = Vec::new();
                    for p in &m.parts {
                        let kind = if p.is_image() { "image" } else { "document" };
                        blocks.push(json!({
                            "type": kind,
                            "source": {"type": "base64", "media_type": p.mime, "data": super::data_url(p).split(',').nth(1).unwrap_or("")}
                        }));
                    }
                    if !m.content.is_empty() {
                        blocks.push(json!({"type": "text", "text": m.content}));
                    }
                    add("user", blocks, &mut out);
                }
            }
        }
        let msgs = out.into_iter().map(|(role, content)| json!({"role": role, "content": content})).collect();
        (system.join("\n\n"), msgs)
    }

    pub fn read_anthropic(&self, br: &mut BodyReader, emit: &mut dyn FnMut(Event), opts: &mut StreamOpts) -> Result<Message, LlmError> {
        if br.json {
            let b = br.all()?;
            let parsed: Value = serde_json::from_slice(&b).map_err(|e| LlmError::Other(format!("llm: response: {e}")))?;
            if let Some(m) = parsed.pointer("/error/message").and_then(|v| v.as_str()) {
                if !m.is_empty() {
                    return Err(self.stream_error(m));
                }
            }
            let content = parsed.get("content").and_then(|v| v.as_array()).cloned().unwrap_or_default();
            let stop = parsed.get("stop_reason").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let mut diag = ProtocolDiag { json_body: true, ..Default::default() };
            diag.finish = stop.clone();
            let msg = self.ant_message(&content, &stop, diag, opts)?;
            if let Some(u) = parsed.get("usage").filter(|v| !v.is_null()) {
                if let Ok(part) = serde_json::from_value::<WireUsage>(u.clone()) {
                    opts.usage.merge(&part);
                }
            }
            if !msg.content.is_empty() {
                emit(Event { content: msg.content.clone(), thinking: String::new(), usage: None });
            }
            return Ok(msg);
        }
        let mut blocks: BTreeMap<i64, AntAcc> = BTreeMap::new();
        let mut stop = String::new();
        let mut stopped = false;
        let mut chunks = 0usize;
        let mut stream_err: Option<LlmError> = None;
        {
            let cancel = self.cancel.clone();
            let res = consume_sse(&mut br.reader, &cancel, |data| {
                chunks += 1;
                let ev: Value = serde_json::from_str(data).map_err(|e| LlmError::Other(format!("llm: stream: {e}")))?;
                let ty = ev.get("type").and_then(|v| v.as_str()).unwrap_or("");
                if stopped {
                    if ty == "ping" {
                        return Ok(());
                    }
                    return Err(protocol_err_diag(
                        protocol::PROTO_DATA_AFTER_COMPLETION,
                        "data after completion",
                        ProtocolDiag { chunks, finish: stop.clone(), event_type: ty.to_string(), top_keys: top_json_keys(data), ..Default::default() },
                    ));
                }
                match ty {
                    "error" => {
                        let msg = ev.pointer("/error/message").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).unwrap_or("stream error");
                        return Err(self.stream_error(msg));
                    }
                    "content_block_start" => {
                        let idx = ev.get("index").and_then(|v| v.as_i64()).unwrap_or(-1);
                        let cb = ev.get("content_block");
                        let Some(cb) = cb.filter(|v| v.is_object()) else {
                            return Err(protocol_err_diag(
                                protocol::PROTO_BAD_CONTENT_BLOCK,
                                "bad content block",
                                ProtocolDiag { chunks, event_type: ty.to_string(), top_keys: top_json_keys(data), ..Default::default() },
                            ));
                        };
                        if idx < 0 || blocks.contains_key(&idx) {
                            return Err(protocol_err_diag(
                                protocol::PROTO_BAD_CONTENT_BLOCK,
                                "bad content block",
                                ProtocolDiag { chunks, event_type: ty.to_string(), top_keys: top_json_keys(data), ..Default::default() },
                            ));
                        }
                        let block = AntBlock::from_value(cb);
                        let mut acc = AntAcc::default();
                        acc.block = block.clone();
                        acc.text = format!("{}{}", block.text, block.thinking);
                        acc.sig = block.signature.clone();
                        blocks.insert(idx, acc);
                        match block.kind.as_str() {
                            "text" if !block.text.is_empty() => emit(Event { content: block.text.clone(), thinking: String::new(), usage: None }),
                            "thinking" if !block.thinking.is_empty() => emit(Event { content: String::new(), thinking: block.thinking.clone(), usage: None }),
                            _ => {}
                        }
                    }
                    "content_block_delta" => {
                        let idx = ev.get("index").and_then(|v| v.as_i64()).unwrap_or(-1);
                        let Some(delta) = ev.get("delta").filter(|v| v.is_object()) else {
                            return Err(protocol_err_diag(
                                protocol::PROTO_DELTA_WITHOUT_BLOCK,
                                "delta without block",
                                ProtocolDiag { chunks, event_type: ty.to_string(), top_keys: top_json_keys(data), ..Default::default() },
                            ));
                        };
                        let Some(acc) = blocks.get_mut(&idx) else {
                            return Err(protocol_err_diag(
                                protocol::PROTO_DELTA_WITHOUT_BLOCK,
                                "delta without block",
                                ProtocolDiag { chunks, event_type: ty.to_string(), top_keys: top_json_keys(data), ..Default::default() },
                            ));
                        };
                        match delta.get("type").and_then(|v| v.as_str()).unwrap_or("") {
                            "text_delta" => {
                                let t = delta.get("text").and_then(|v| v.as_str()).unwrap_or("");
                                acc.text.push_str(t);
                                if !t.is_empty() {
                                    emit(Event { content: t.to_string(), thinking: String::new(), usage: None });
                                }
                            }
                            "thinking_delta" => {
                                let t = delta.get("thinking").and_then(|v| v.as_str()).unwrap_or("");
                                acc.text.push_str(t);
                                if !t.is_empty() {
                                    emit(Event { content: String::new(), thinking: t.to_string(), usage: None });
                                }
                            }
                            "signature_delta" => {
                                acc.sig.push_str(delta.get("signature").and_then(|v| v.as_str()).unwrap_or(""));
                            }
                            "input_json_delta" => {
                                acc.input.push_str(delta.get("partial_json").and_then(|v| v.as_str()).unwrap_or(""));
                            }
                            _ => {}
                        }
                    }
                    "message_start" => {
                        if let Some(u) = ev.pointer("/message/usage").filter(|v| !v.is_null()) {
                            if let Ok(part) = serde_json::from_value::<WireUsage>(u.clone()) {
                                opts.usage.merge(&part);
                            }
                        }
                    }
                    "message_delta" => {
                        if let Some(s) = ev.pointer("/delta/stop_reason").and_then(|v| v.as_str()) {
                            if !s.is_empty() {
                                stop = s.to_string();
                            }
                        }
                        if let Some(u) = ev.get("usage").filter(|v| !v.is_null()) {
                            if let Ok(part) = serde_json::from_value::<WireUsage>(u.clone()) {
                                opts.usage.merge(&part);
                            }
                        }
                    }
                    "message_stop" => {
                        stopped = true;
                    }
                    _ => {}
                }
                Ok(())
            });
            if let Err(e) = res {
                stream_err = Some(e);
            }
        }
        if let Some(e) = stream_err {
            return Err(e);
        }
        if !stopped {
            return Err(LlmError::Incomplete("llm: incomplete response: missing or unsuccessful completion".into()));
        }
        let mut content: Vec<Value> = Vec::new();
        for (_i, acc) in blocks {
            let mut b = acc.block.clone();
            match b.kind.as_str() {
                "text" => b.text = acc.text,
                "thinking" => {
                    b.thinking = acc.text;
                    b.signature = acc.sig;
                }
                "tool_use" => {
                    let s = acc.input.trim().to_string();
                    if !s.is_empty() {
                        b.input_raw = Some(s);
                    }
                }
                _ => {}
            }
            content.push(b.to_value());
        }
        let mut diag = ProtocolDiag { chunks, ..Default::default() };
        diag.finish = stop.clone();
        self.ant_message(&content, &stop, diag, opts)
    }

    /// Build the assistant message from its content blocks.
    fn ant_message(&self, content: &[Value], stop: &str, diag: ProtocolDiag, opts: &StreamOpts) -> Result<Message, LlmError> {
        let mut msg = Message::default();
        let mut think: Vec<Value> = Vec::new();
        for raw in content {
            let b = AntBlock::from_value(raw);
            match b.kind.as_str() {
                "text" => msg.content.push_str(&b.text),
                "thinking" => think.push(json!({"type": "thinking", "thinking": b.thinking, "signature": b.signature})),
                "redacted_thinking" => think.push(json!({"type": "redacted_thinking", "data": b.data})),
                "tool_use" => {
                    let raw = match &b.input_raw {
                        Some(s) => s.clone(),
                        None if b.input_value.is_null() => String::new(),
                        None => b.input_value.to_string(),
                    };
                    let args = raw.trim();
                    let args = if args.is_empty() || args == "null" { "{}" } else { args };
                    msg.tool_calls.push(ToolCall { id: b.id, name: b.name, arguments: args.to_string() });
                }
                _ => {}
            }
        }
        msg.finish = match stop {
            "end_turn" | "stop_sequence" | "refusal" => "stop",
            "tool_use" => "tool_calls",
            "max_tokens" => "length",
            _ => "",
        }
        .to_string();
        super::validate_message(self, &mut msg, diag, opts)?;
        if !think.is_empty() {
            msg.opaque = Some(Value::Array(think));
        }
        Ok(msg)
    }
}

#[derive(Default, Clone)]
struct AntBlock {
    kind: String,
    text: String,
    thinking: String,
    signature: String,
    data: String,
    id: String,
    name: String,
    input_raw: Option<String>,
    input_value: Value,
}

impl AntBlock {
    fn from_value(v: &Value) -> Self {
        AntBlock {
            kind: v.get("type").and_then(|x| x.as_str()).unwrap_or("").to_string(),
            text: v.get("text").and_then(|x| x.as_str()).unwrap_or("").to_string(),
            thinking: v.get("thinking").and_then(|x| x.as_str()).unwrap_or("").to_string(),
            signature: v.get("signature").and_then(|x| x.as_str()).unwrap_or("").to_string(),
            data: v.get("data").and_then(|x| x.as_str()).unwrap_or("").to_string(),
            id: v.get("id").and_then(|x| x.as_str()).unwrap_or("").to_string(),
            name: v.get("name").and_then(|x| x.as_str()).unwrap_or("").to_string(),
            input_raw: v.get("input").and_then(|x| x.as_str()).map(|s| s.to_string()),
            input_value: v.get("input").cloned().unwrap_or(Value::Null),
        }
    }

    fn to_value(&self) -> Value {
        let mut o = serde_json::Map::new();
        o.insert("type".into(), json!(self.kind));
        match self.kind.as_str() {
            "text" => {
                o.insert("text".into(), json!(self.text));
            }
            "thinking" => {
                o.insert("thinking".into(), json!(self.thinking));
                o.insert("signature".into(), json!(self.signature));
            }
            "redacted_thinking" => {
                o.insert("data".into(), json!(self.data));
            }
            "tool_use" => {
                o.insert("id".into(), json!(self.id));
                o.insert("name".into(), json!(self.name));
                let input = match &self.input_raw {
                    Some(s) => serde_json::from_str::<Value>(s).unwrap_or(Value::Null),
                    None => self.input_value.clone(),
                };
                o.insert("input".into(), input);
            }
            _ => {}
        }
        Value::Object(o)
    }
}

#[derive(Default)]
struct AntAcc {
    block: AntBlock,
    text: String,
    sig: String,
    input: String,
}
