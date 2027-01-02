//! Port of SSHYard `internal/ai/llm/models.go`: model listing and chat-model filter.

use super::{Client, LlmError};
use serde_json::Value;

pub const MAX_MODELS: usize = 1000;
const MAX_MODEL_PAGES: usize = 10;

/// Models that do not chat: embeddings, speech, images, video, moderation, legacy completions.
const NOT_CHAT: &[&str] = &[
    "embed", "tts", "whisper", "transcribe", "speech", "audio", "realtime", "dall-e", "gpt-image", "imagen", "image-gen",
    "stable-diffusion", "sdxl", "flux", "moderation", "rerank", "sora", "veo", "davinci", "babbage",
];

/// Whether `id` names a model that can chat, judged by the words providers use in the other IDs.
pub fn is_chat_model(id: &str) -> bool {
    let id = id.to_lowercase();
    !NOT_CHAT.iter().any(|w| id.contains(w))
}

impl Client {
    /// Models the endpoint offers (GET {base}/models, following Anthropic's pages), sorted and
    /// deduplicated.
    pub fn list_models(&self) -> Result<Vec<String>, LlmError> {
        let mut ids: Vec<String> = Vec::new();
        let mut after = String::new();
        for _page in 0..MAX_MODEL_PAGES {
            let mut q: Vec<(&str, String)> = Vec::new();
            if self.format() == super::FORMAT_ANTHROPIC {
                q.push(("limit", "1000".into()));
                if !after.is_empty() {
                    q.push(("after_id", after.clone()));
                }
            }
            let resp = self.do_request("GET", "/models", &q, None)?;
            let mut br = self.body(resp)?;
            let b = br.all()?;
            let parsed: Value = match serde_json::from_slice::<Value>(&b) {
                Ok(v) => v,
                Err(e) => return Err(LlmError::Other(format!("llm: models: {e}"))),
            };
            let mut entries: Vec<Value> = Vec::new();
            match &parsed {
                Value::Array(a) => entries.extend(a.clone()),
                _ => {
                    if let Some(a) = parsed.get("data").and_then(|v| v.as_array()) {
                        entries.extend(a.clone());
                    }
                    if let Some(a) = parsed.get("models").and_then(|v| v.as_array()) {
                        entries.extend(a.clone());
                    }
                }
            }
            for m in entries {
                let id = match &m {
                    Value::String(s) => s.trim().to_string(),
                    Value::Object(o) => {
                        let id = o.get("id").and_then(|v| v.as_str()).unwrap_or("");
                        let name = o.get("name").and_then(|v| v.as_str()).unwrap_or("");
                        if !id.is_empty() { id.to_string() } else { name.to_string() }
                    }
                    _ => continue,
                };
                if !id.is_empty() && is_chat_model(&id) {
                    ids.push(id);
                }
            }
            let has_more = parsed.get("has_more").and_then(|v| v.as_bool()).unwrap_or(false);
            let last_id = parsed.get("last_id").and_then(|v| v.as_str()).unwrap_or("").to_string();
            if self.format() != super::FORMAT_ANTHROPIC || !has_more || last_id.is_empty() || last_id == after {
                break;
            }
            after = last_id;
        }
        ids.sort();
        ids.dedup();
        ids.truncate(MAX_MODELS);
        Ok(ids)
    }
}
