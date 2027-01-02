//! Port of SSHYard `internal/ai/agent/arguments.go`: validates the declared tool contract
//! before diff reads or authorization; omitted content must never turn into an empty write.

use crate::ai::llm::Tool;
use serde_json::{Map, Value};

/// Validate tool arguments against the function set `defs`.
pub fn tool_arguments_in(defs: &[Tool], name: &str, raw: &str) -> Result<Map<String, Value>, String> {
    let parsed: Value = serde_json::from_str(raw).map_err(|_| "tool arguments must be a JSON object".to_string())?;
    let Value::Object(fields) = parsed else {
        return Err("tool arguments must be a JSON object".into());
    };
    let Some(def) = defs.iter().find(|d| d.name == name) else {
        return Err("unknown tool".into());
    };
    let schema: Value = serde_json::from_str(&def.parameters).map_err(|e| e.to_string())?;
    let props = schema.get("properties").and_then(|v| v.as_object()).cloned().unwrap_or_default();
    let required: Vec<String> = schema
        .get("required")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect())
        .unwrap_or_default();
    for key in &required {
        if !fields.contains_key(key) {
            return Err(format!("missing tool argument: {key}"));
        }
    }
    let mut result = Map::new();
    for (key, value) in fields {
        let Some(prop) = props.get(&key) else {
            return Err(format!("unknown tool argument: {key}"));
        };
        if value.is_null() {
            return Err(format!("invalid tool argument type: {key}"));
        }
        let ty = prop.get("type").and_then(|v| v.as_str()).unwrap_or("");
        match ty {
            "string" => {
                let Some(text) = value.as_str() else {
                    return Err(format!("invalid tool argument type: {key}"));
                };
                let must_be_non_empty = matches!(key.as_str(), "path" | "command" | "query" | "key" | "note_id" | "title");
                if must_be_non_empty && text.trim().is_empty() {
                    return Err(format!("empty tool argument: {key}"));
                }
                result.insert(key, Value::String(text.to_string()));
            }
            "integer" => {
                let Some(number) = value.as_i64() else {
                    return Err(format!("invalid positive integer tool argument: {key}"));
                };
                if number <= 0 {
                    return Err(format!("invalid positive integer tool argument: {key}"));
                }
                result.insert(key, Value::Number(number.into()));
            }
            "boolean" => {
                let Some(b) = value.as_bool() else {
                    return Err(format!("invalid tool argument type: {key}"));
                };
                result.insert(key, Value::Bool(b));
            }
            _ => return Err("unsupported tool argument schema".into()),
        }
    }
    Ok(result)
}
