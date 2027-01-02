//! Port of SSHYard `internal/ai/llm/chat.go`: the OpenAI Chat Completions wire format,
//! POST {base}/chat/completions.

use super::http::{consume_sse, BodyReader};
use super::protocol::{self, msg_diag, protocol_err_diag, top_json_keys, ProtocolDiag, StreamOpts};
use super::usage::WireUsage;
use super::{Client, Event, LlmError, Message, ToolCall};
use serde_json::{json, Value};
use std::collections::BTreeMap;

impl Client {
    pub fn chat_payload(&self, req: &super::Request) -> Result<Vec<u8>, String> {
        let mut body = serde_json::Map::new();
        body.insert("model".into(), json!(req.model));
        body.insert("messages".into(), Value::Array(chat_messages(&req.messages)));
        body.insert("stream".into(), json!(true));
        if req.include_usage {
            body.insert("stream_options".into(), json!({"include_usage": true}));
        }
        if let Some(t) = self.temperature {
            body.insert("temperature".into(), json!(t));
        }
        if let Some(p) = self.top_p {
            body.insert("top_p".into(), json!(p));
        }
        let n = self.max_tokens(req);
        if n > 0 {
            if self.legacy_max_tokens {
                body.insert("max_tokens".into(), json!(n));
            } else {
                body.insert("max_completion_tokens".into(), json!(n));
            }
        }
        if !req.effort.is_empty() {
            body.insert("reasoning_effort".into(), json!(req.effort));
        }
        if !req.tools.is_empty() {
            body.insert("tools".into(), Value::Array(chat_tools(&req.tools)));
        }
        serde_json::to_vec(&Value::Object(body)).map_err(|e| e.to_string())
    }

    /// `readChat` without options.
    #[allow(dead_code)]
    pub fn read_chat(&self, br: &mut BodyReader, emit: &mut dyn FnMut(Event), opts: &mut StreamOpts) -> Result<Message, LlmError> {
        self.read_chat_with(br, emit, opts)
    }

    pub fn read_chat_with(&self, br: &mut BodyReader, emit: &mut dyn FnMut(Event), opts: &mut StreamOpts) -> Result<Message, LlmError> {
        if br.json {
            let b = br.all()?;
            return self.decode_chat_json(&b, emit, opts);
        }
        let mut msg = Message::default();
        let mut calls: BTreeMap<i64, CallAcc> = BTreeMap::new();
        let mut chunks = 0usize;
        let mut saw_delta = false;
        let mut last_idx: Option<i64> = None;
        let mut next_auto_idx: i64 = 0;
        let mut stream_err: Option<LlmError> = None;
        {
            let cancel = self.cancel.clone();
            let res = consume_sse(&mut br.reader, &cancel, |data| {
                chunks += 1;
                let ch: Value = serde_json::from_str(data).map_err(|e| LlmError::Other(format!("llm: stream: {e}")))?;
                if let Some(m) = ch.pointer("/error/message").and_then(|v| v.as_str()) {
                    if !m.is_empty() {
                        return Err(self.stream_error(m));
                    }
                }
                if let Some(u) = ch.get("usage").filter(|v| !v.is_null()) {
                    if let Ok(part) = serde_json::from_value::<WireUsage>(u.clone()) {
                        opts.usage.merge(&part);
                    }
                }
                let Some(choices) = ch.get("choices").and_then(|v| v.as_array()) else { return Ok(()) };
                let Some(d) = choices.first() else { return Ok(()) };
                let delta = d.get("delta").filter(|v| !v.is_null());
                let delta_content = delta.and_then(|x| x.get("content")).and_then(|v| v.as_str()).unwrap_or("");
                let delta_reasoning = delta.and_then(|x| x.get("reasoning_content")).and_then(|v| v.as_str()).unwrap_or("");
                let delta_reason = delta.and_then(|x| x.get("reasoning")).and_then(|v| v.as_str()).unwrap_or("");
                let delta_calls = delta.and_then(|x| x.get("tool_calls")).and_then(|v| v.as_array()).map(|a| a.len()).unwrap_or(0);
                let finish_reason = d.get("finish_reason").and_then(|v| v.as_str()).unwrap_or("");
                let has_delta_content = delta.is_some() && (!delta_content.is_empty() || !delta_reasoning.is_empty() || !delta_reason.is_empty() || delta_calls > 0);
                if !msg.finish.is_empty() {
                    if !has_delta_content && (finish_reason.is_empty() || finish_reason == msg.finish) {
                        return Ok(());
                    }
                    return Err(protocol_err_diag(
                        protocol::PROTO_DATA_AFTER_COMPLETION,
                        "data after completion",
                        msg_diag(chunks, &msg, top_json_keys(data)),
                    ));
                }
                let Some(delta) = delta else {
                    if saw_delta && !finish_reason.is_empty() {
                        msg.finish = finish_reason.to_string();
                        return Ok(());
                    }
                    return Err(protocol_err_diag(
                        protocol::PROTO_MISSING_DELTA,
                        "choice has no delta",
                        msg_diag(chunks, &msg, top_json_keys(data)),
                    ));
                };
                saw_delta = true;
                if !finish_reason.is_empty() {
                    msg.finish = finish_reason.to_string();
                }
                let think = if !delta_reasoning.is_empty() { delta_reasoning } else { delta_reason };
                if !delta_content.is_empty() || !think.is_empty() {
                    msg.content.push_str(delta_content);
                    emit(Event { content: delta_content.to_string(), thinking: think.to_string(), usage: None });
                }
                if let Some(tcs) = delta.get("tool_calls").and_then(|v| v.as_array()) {
                    for tc in tcs {
                        let mut idx: i64;
                        let given_idx = tc.get("index").and_then(|v| v.as_i64());
                        if let Some(i) = given_idx {
                            if i < 0 {
                                return Err(protocol_err_diag(
                                    protocol::PROTO_NEGATIVE_TOOL_INDEX,
                                    "negative tool index",
                                    msg_diag(chunks, &msg, top_json_keys(data)),
                                ));
                            }
                            idx = i;
                            if idx >= next_auto_idx {
                                next_auto_idx = idx + 1;
                            }
                        } else if last_idx.is_none() {
                            idx = next_auto_idx;
                            next_auto_idx += 1;
                        } else {
                            let li = last_idx.unwrap();
                            let tc_id = tc.get("id").and_then(|v| v.as_str()).unwrap_or("");
                            let cur_id = calls.get(&li).map(|a| a.id.as_str()).unwrap_or("");
                            if !tc_id.is_empty() && !cur_id.is_empty() && cur_id != tc_id {
                                idx = next_auto_idx;
                                next_auto_idx += 1;
                            } else {
                                idx = li;
                            }
                        }
                        last_idx = Some(idx);
                        let acc = calls.entry(idx).or_default();
                        if let Some(id) = tc.get("id").and_then(|v| v.as_str()) {
                            if !id.is_empty() {
                                if !acc.id.is_empty() && acc.id != id {
                                    return Err(protocol_err_diag(
                                        protocol::PROTO_CONFLICTING_TOOL_ID,
                                        "conflicting tool id",
                                        msg_diag(chunks, &msg, top_json_keys(data)),
                                    ));
                                }
                                acc.id = id.to_string();
                            }
                        }
                        if let Some(name) = tc.pointer("/function/name").and_then(|v| v.as_str()) {
                            if !name.is_empty() {
                                if !acc.name.is_empty() && acc.name != name {
                                    return Err(protocol_err_diag(
                                        protocol::PROTO_CONFLICTING_TOOL_NAME,
                                        "conflicting tool name",
                                        msg_diag(chunks, &msg, top_json_keys(data)),
                                    ));
                                }
                                acc.name.push_str(name);
                            }
                        }
                        if let Some(a) = tc.pointer("/function/arguments").and_then(|v| v.as_str()) {
                            acc.args.push_str(a);
                        }
                    }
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
        for (_i, acc) in calls {
            msg.tool_calls.push(ToolCall { id: acc.id, name: acc.name, arguments: acc.args });
        }
        normalize_no_req_tool_args(&mut msg, opts);
        let diag = msg_diag(chunks, &msg, Vec::new());
        super::validate_message(self, &mut msg, diag, opts)?;
        Ok(msg)
    }

    fn decode_chat_json(&self, b: &[u8], emit: &mut dyn FnMut(Event), opts: &mut StreamOpts) -> Result<Message, LlmError> {
        let parsed: Value = serde_json::from_slice(b).map_err(|e| LlmError::Other(format!("llm: response: {e}")))?;
        if let Some(m) = parsed.pointer("/error/message").and_then(|v| v.as_str()) {
            if !m.is_empty() {
                return Err(self.stream_error(m));
            }
        }
        let Some(ch) = parsed.pointer("/choices/0") else {
            return Err(LlmError::Other("llm: response has no choices".into()));
        };
        let Some(message) = ch.get("message").filter(|v| !v.is_null()) else {
            return Err(protocol_err_diag(
                protocol::PROTO_MISSING_MESSAGE,
                "choice has no message",
                ProtocolDiag {
                    json_body: true,
                    finish: ch.get("finish_reason").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                    top_keys: top_json_keys(&String::from_utf8_lossy(b)),
                    ..Default::default()
                },
            ));
        };
        let mut msg = Message {
            content: message.get("content").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            finish: ch.get("finish_reason").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            ..Default::default()
        };
        if let Some(tcs) = message.get("tool_calls").and_then(|v| v.as_array()) {
            for tc in tcs {
                msg.tool_calls.push(ToolCall {
                    id: tc.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                    name: tc.pointer("/function/name").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                    arguments: tc.pointer("/function/arguments").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                });
            }
        }
        normalize_no_req_tool_args(&mut msg, opts);
        let mut diag = ProtocolDiag { json_body: true, ..Default::default() };
        diag.finish = msg.finish.clone();
        super::validate_message(self, &mut msg, diag, opts)?;
        if let Some(u) = parsed.get("usage").filter(|v| !v.is_null()) {
            if let Ok(part) = serde_json::from_value::<WireUsage>(u.clone()) {
                opts.usage.merge(&part);
            }
        }
        if !msg.content.is_empty() {
            emit(Event { content: msg.content.clone(), thinking: String::new(), usage: None });
        }
        Ok(msg)
    }
}

#[derive(Default)]
struct CallAcc {
    id: String,
    name: String,
    args: String,
}

fn lead_system(in_msgs: &[Message]) -> Vec<Message> {
    let mut system: Vec<String> = Vec::new();
    let mut out: Vec<Message> = Vec::new();
    for m in in_msgs {
        if m.role != "system" {
            out.push(m.clone());
            continue;
        }
        if !m.content.is_empty() {
            system.push(m.content.clone());
        }
    }
    if system.is_empty() {
        return out;
    }
    let mut res = vec![Message { role: "system".into(), content: system.join("\n\n"), ..Default::default() }];
    res.extend(out);
    res
}

fn chat_messages(in_msgs: &[Message]) -> Vec<Value> {
    let led = lead_system(in_msgs);
    led.iter()
        .map(|m| {
            let mut o = serde_json::Map::new();
            o.insert("role".into(), json!(m.role));
            if !m.tool_call_id.is_empty() {
                o.insert("tool_call_id".into(), json!(m.tool_call_id));
            }
            if !m.parts.is_empty() {
                o.insert("content".into(), Value::Array(chat_parts(m)));
            } else if !m.content.is_empty() {
                o.insert("content".into(), json!(m.content));
            }
            if !m.tool_calls.is_empty() {
                let calls: Vec<Value> = m
                    .tool_calls
                    .iter()
                    .map(|tc| json!({"id": tc.id, "type": "function", "function": {"name": tc.name, "arguments": tc.arguments}}))
                    .collect();
                o.insert("tool_calls".into(), Value::Array(calls));
            }
            Value::Object(o)
        })
        .collect()
}

fn chat_parts(m: &Message) -> Vec<Value> {
    let mut out = Vec::new();
    if !m.content.is_empty() {
        out.push(json!({"type": "text", "text": m.content}));
    }
    for p in &m.parts {
        if p.is_image() {
            out.push(json!({"type": "image_url", "image_url": {"url": super::data_url(p)}}));
        } else {
            out.push(json!({"type": "file", "file": {"filename": p.name, "file_data": super::data_url(p)}}));
        }
    }
    out
}

fn chat_tools(tools: &[super::Tool]) -> Vec<Value> {
    tools
        .iter()
        .map(|t| {
            let mut f = serde_json::Map::new();
            f.insert("name".into(), json!(t.name));
            if !t.description.is_empty() {
                f.insert("description".into(), json!(t.description));
            }
            if !t.parameters.is_empty() {
                if let Ok(v) = serde_json::from_str::<Value>(&t.parameters) {
                    f.insert("parameters".into(), v);
                }
            }
            json!({"type": "function", "function": Value::Object(f)})
        })
        .collect()
}

fn normalize_no_req_tool_args(msg: &mut Message, opts: &StreamOpts) {
    if opts.no_req_tools.is_empty() || msg.tool_calls.is_empty() {
        return;
    }
    if msg.finish != "tool_calls" && !(msg.finish == "stop" && opts.has_tools) {
        return;
    }
    for tc in msg.tool_calls.iter_mut() {
        if tc.arguments.trim().is_empty() && opts.no_req_tools.get(tc.name.trim()).copied().unwrap_or(false) {
            tc.arguments = "{}".into();
        }
    }
}
