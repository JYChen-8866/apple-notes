//! Port of SSHYard `internal/ai/llm/responses.go`: the OpenAI Responses wire format,
//! POST {base}/responses, with store off so every request carries the whole conversation.

use super::http::{consume_sse, BodyReader};
use super::protocol::{self, protocol_err_diag, top_json_keys, ProtocolDiag, StreamOpts};
use super::usage::WireUsage;
use super::{Client, Event, LlmError, Message, ToolCall};
use serde_json::{json, Value};
use std::collections::BTreeMap;

impl Client {
    pub fn responses_payload(&self, req: &super::Request) -> Result<Vec<u8>, String> {
        let mut body = serde_json::Map::new();
        body.insert("model".into(), json!(req.model));
        body.insert("input".into(), Value::Array(self.responses_input(&req.messages, &req.model)));
        body.insert("stream".into(), json!(true));
        body.insert("store".into(), json!(false));
        if let Some(t) = self.temperature {
            body.insert("temperature".into(), json!(t));
        }
        if let Some(p) = self.top_p {
            body.insert("top_p".into(), json!(p));
        }
        let n = self.max_tokens(req);
        if n > 0 {
            body.insert("max_output_tokens".into(), json!(n));
        }
        if !req.effort.is_empty() {
            let mut r = serde_json::Map::new();
            r.insert("effort".into(), json!(req.effort));
            if req.effort != super::EFFORT_NONE {
                r.insert("summary".into(), json!("auto"));
                body.insert("include".into(), json!(["reasoning.encrypted_content"]));
            }
            body.insert("reasoning".into(), Value::Object(r));
        }
        if !req.tools.is_empty() {
            let tools: Vec<Value> = req
                .tools
                .iter()
                .map(|t| {
                    let mut w = serde_json::Map::new();
                    w.insert("type".into(), json!("function"));
                    w.insert("name".into(), json!(t.name));
                    if !t.description.is_empty() {
                        w.insert("description".into(), json!(t.description));
                    }
                    if !t.parameters.trim().is_empty() {
                        if let Ok(v) = serde_json::from_str::<Value>(&t.parameters) {
                            w.insert("parameters".into(), v);
                        }
                    }
                    Value::Object(w)
                })
                .collect();
            body.insert("tools".into(), Value::Array(tools));
        }
        serde_json::to_vec(&Value::Object(body)).map_err(|e| e.to_string())
    }

    fn responses_input(&self, in_msgs: &[Message], model: &str) -> Vec<Value> {
        let mut out = Vec::new();
        for m in lead_system(in_msgs) {
            match m.role.as_str() {
                "tool" => out.push(json!({"type": "function_call_output", "call_id": m.tool_call_id, "output": m.content})),
                "assistant" => {
                    if let Some(Value::Array(items)) = self.opaque(&m, model) {
                        out.extend(items);
                    }
                    if !m.content.is_empty() {
                        out.push(json!({"role": "assistant", "content": m.content}));
                    }
                    for tc in &m.tool_calls {
                        out.push(json!({"type": "function_call", "call_id": tc.id, "name": tc.name, "arguments": tc.arguments}));
                    }
                }
                _ => {
                    if m.parts.is_empty() {
                        out.push(json!({"role": m.role, "content": m.content}));
                        continue;
                    }
                    let mut parts: Vec<Value> = Vec::new();
                    if !m.content.is_empty() {
                        parts.push(json!({"type": "input_text", "text": m.content}));
                    }
                    for p in &m.parts {
                        if p.is_image() {
                            parts.push(json!({"type": "input_image", "image_url": super::data_url(p)}));
                        } else {
                            parts.push(json!({"type": "input_file", "filename": p.name, "file_data": super::data_url(p)}));
                        }
                    }
                    out.push(json!({"role": m.role, "content": parts}));
                }
            }
        }
        out
    }

    pub fn read_responses(&self, br: &mut BodyReader, emit: &mut dyn FnMut(Event), opts: &mut StreamOpts) -> Result<Message, LlmError> {
        if br.json {
            let b = br.all()?;
            let parsed: Value = serde_json::from_slice(&b).map_err(|e| LlmError::Other(format!("llm: response: {e}")))?;
            if let Some(m) = parsed.pointer("/error/message").and_then(|v| v.as_str()) {
                if !m.is_empty() {
                    return Err(self.stream_error(m));
                }
            }
            let msg = self.resp_message(&parsed, emit, "", ProtocolDiag { json_body: true, ..Default::default() }, opts)?;
            return Ok(msg);
        }
        let mut final_resp: Option<Value> = None;
        let mut text = String::new();
        let mut done: BTreeMap<i64, Value> = BTreeMap::new();
        let mut chunks = 0usize;
        let mut thought = false;
        let mut stream_err: Option<LlmError> = None;
        {
            let cancel = self.cancel.clone();
            let res = consume_sse(&mut br.reader, &cancel, |data| {
                chunks += 1;
                let ev: Value = serde_json::from_str(data).map_err(|e| LlmError::Other(format!("llm: stream: {e}")))?;
                let ty = ev.get("type").and_then(|v| v.as_str()).unwrap_or("");
                if let Some(fin) = &final_resp {
                    let status = fin.get("status").and_then(|v| v.as_str()).unwrap_or("");
                    return Err(protocol_err_diag(
                        protocol::PROTO_DATA_AFTER_COMPLETION,
                        "data after completion",
                        ProtocolDiag { chunks, finish: status.to_string(), event_type: ty.to_string(), top_keys: top_json_keys(data), ..Default::default() },
                    ));
                }
                match ty {
                    "error" => {
                        let msg = ev
                            .pointer("/error/message")
                            .and_then(|v| v.as_str())
                            .or_else(|| ev.get("message").and_then(|v| v.as_str()))
                            .filter(|s| !s.is_empty())
                            .unwrap_or("stream error");
                        return Err(self.stream_error(msg));
                    }
                    "response.failed" => {
                        let msg = ev
                            .pointer("/response/error/message")
                            .and_then(|v| v.as_str())
                            .filter(|s| !s.is_empty())
                            .unwrap_or("response failed");
                        return Err(self.stream_error(msg));
                    }
                    "response.output_text.delta" => {
                        let d = ev.get("delta").and_then(|v| v.as_str()).unwrap_or("");
                        text.push_str(d);
                        if !d.is_empty() {
                            emit(Event { content: d.to_string(), thinking: String::new(), usage: None });
                        }
                    }
                    "response.reasoning_summary_text.delta" | "response.reasoning_text.delta" => {
                        let d = ev.get("delta").and_then(|v| v.as_str()).unwrap_or("");
                        if !d.is_empty() {
                            emit(Event { content: String::new(), thinking: d.to_string(), usage: None });
                            thought = true;
                        }
                    }
                    "response.reasoning_summary_part.done" => {
                        if thought {
                            emit(Event { content: String::new(), thinking: "\n\n".into(), usage: None });
                        }
                        thought = false;
                    }
                    "response.output_item.done" => {
                        if let Some(item) = ev.get("item").filter(|v| !v.is_null()) {
                            let idx = ev.get("output_index").and_then(|v| v.as_i64()).unwrap_or(0);
                            done.insert(idx, item.clone());
                        }
                    }
                    "response.completed" | "response.incomplete" => {
                        let Some(resp) = ev.get("response").filter(|v| v.is_object()) else {
                            return Err(protocol_err_diag(
                                protocol::PROTO_COMPLETION_WITHOUT_RESP,
                                "completion without response",
                                ProtocolDiag { chunks, event_type: ty.to_string(), top_keys: top_json_keys(data), ..Default::default() },
                            ));
                        };
                        final_resp = Some(resp.clone());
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
        let Some(mut fin) = final_resp else {
            return Err(LlmError::Incomplete("llm: incomplete response: missing or unsuccessful completion".into()));
        };
        let output_empty = fin.get("output").and_then(|v| v.as_array()).map(|a| a.is_empty()).unwrap_or(true);
        if output_empty && !done.is_empty() {
            let items: Vec<Value> = done.into_values().collect();
            if let Some(o) = fin.as_object_mut() {
                o.insert("output".into(), Value::Array(items));
            }
        }
        self.resp_message(&fin, emit, &text, ProtocolDiag { chunks, ..Default::default() }, opts)
    }

    /// Build the assistant message from a finished response. `streamed` is the text already
    /// emitted; text only in the items is emitted.
    fn resp_message(&self, r: &Value, emit: &mut dyn FnMut(Event), streamed: &str, diag: ProtocolDiag, opts: &mut StreamOpts) -> Result<Message, LlmError> {
        let mut msg = Message::default();
        let mut reasoning: Vec<Value> = Vec::new();
        let mut text = String::new();
        if let Some(output) = r.get("output").and_then(|v| v.as_array()) {
            for raw in output {
                let ty = raw.get("type").and_then(|v| v.as_str()).unwrap_or("");
                match ty {
                    "message" => {
                        if let Some(content) = raw.get("content").and_then(|v| v.as_array()) {
                            for p in content {
                                if p.get("type").and_then(|v| v.as_str()) == Some("output_text") {
                                    text.push_str(p.get("text").and_then(|v| v.as_str()).unwrap_or(""));
                                }
                            }
                        }
                    }
                    "function_call" => {
                        let args = raw.get("arguments").and_then(|v| v.as_str()).unwrap_or("");
                        let args = if args.trim().is_empty() { "{}" } else { args };
                        msg.tool_calls.push(ToolCall {
                            id: raw.get("call_id").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                            name: raw.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                            arguments: args.to_string(),
                        });
                    }
                    "reasoning" => {
                        if raw.get("encrypted_content").and_then(|v| v.as_str()).map(|s| !s.is_empty()).unwrap_or(false) {
                            reasoning.push(raw.clone());
                        }
                    }
                    _ => {}
                }
            }
        }
        msg.content = streamed.to_string();
        if msg.content.is_empty() && !text.is_empty() {
            msg.content = text;
            emit(Event { content: msg.content.clone(), thinking: String::new(), usage: None });
        }
        let status = r.get("status").and_then(|v| v.as_str()).unwrap_or("");
        msg.finish = match status {
            "completed" => {
                if !msg.tool_calls.is_empty() {
                    "tool_calls"
                } else {
                    "stop"
                }
            }
            "incomplete" => {
                if r.pointer("/incomplete_details/reason").and_then(|v| v.as_str()) == Some("max_output_tokens") {
                    "length"
                } else {
                    ""
                }
            }
            _ => "",
        }
        .to_string();
        super::validate_message(self, &mut msg, diag, opts)?;
        if !reasoning.is_empty() {
            msg.opaque = Some(Value::Array(reasoning));
        }
        if let Some(u) = r.get("usage").filter(|v| !v.is_null()) {
            if let Ok(part) = serde_json::from_value::<WireUsage>(u.clone()) {
                opts.usage.merge(&part);
            }
        }
        Ok(msg)
    }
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
