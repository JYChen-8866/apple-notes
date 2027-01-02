//! Port of SSHYard `internal/ai/policy/redact.go`: best-effort secret masking for text that may
//! be written to the audit log or sent to a model (PEM keys, bearer tokens, AWS keys, GitHub
//! tokens, `sk-` keys, secret assignments, `--password` flags, mysql `-p`, URL userinfo).

use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

struct Res {
    pem: Regex,
    url: Regex,
    bearer: Regex,
    aws: Regex,
    gh_token: Regex,
    gh_pat: Regex,
    sk_token: Regex,
    assign: Regex,
    long_flag: Regex,
    mysql: Regex,
    mysql_sp: Regex,
    sql_word: Regex,
}

fn res() -> &'static Res {
    static RES: OnceLock<Res> = OnceLock::new();
    RES.get_or_init(|| Res {
        pem: Regex::new(r"(?s)-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----.*?-----END [A-Z0-9 ]*PRIVATE KEY-----").unwrap(),
        url: Regex::new(r"(?i)([a-z][a-z0-9+.-]*://)([^/\s:@]+):([^@\s/]+)@").unwrap(),
        bearer: Regex::new(r"(?i)Bearer[ \t]+[A-Za-z0-9._~+/=-]+").unwrap(),
        aws: Regex::new(r"AKIA[A-Z0-9]{16}").unwrap(),
        gh_token: Regex::new(r"\bgh[pousr]_[A-Za-z0-9]{20,}\b").unwrap(),
        gh_pat: Regex::new(r"\bgithub_pat_[A-Za-z0-9_]{20,}\b").unwrap(),
        sk_token: Regex::new(r"\bsk-[A-Za-z0-9]{20,}\b").unwrap(),
        assign: Regex::new(r#"(?i)(["']?)\b((?:[a-z0-9]+[_-])*(?:api[_-]?key|access[_-]?token|secret[_-]?access[_-]?key|private[_-]?key|client[_-]?secret|password|passwd|token|secret))(["']?[ \t]*[:=][ \t]*)("(?:\\.|[^"\\])*"|'[^']*'|[^\s,;}]+)"#).unwrap(),
        long_flag: Regex::new(r"(?i)(--(?:password|passwd|token|secret))[ \t]+\S+").unwrap(),
        mysql: Regex::new(r"(?i)(^|[\s])(-p)(\S+)").unwrap(),
        mysql_sp: Regex::new(r"(?i)(^|[\s])(-p)[ \t]+(\S+)").unwrap(),
        sql_word: Regex::new(r"(?i)\b(?:mysql|mariadb)\b").unwrap(),
    })
}

fn preserve_redacted_lines(raw: &str, replacement: String, keep: bool) -> String {
    if !keep {
        return replacement;
    }
    let extra = raw.matches('\n').count().saturating_sub(replacement.matches('\n').count());
    let mut s = replacement;
    for _ in 0..extra {
        s.push('\n');
    }
    s
}

fn redact_mysql_password(s: &str) -> String {
    let r = res();
    let sql = r.sql_word.is_match(s);
    let s = if sql { r.mysql_sp.replace_all(s, "${1}${2} [REDACTED]").into_owned() } else { s.to_string() };
    r.mysql
        .replace_all(&s, |caps: &regex::Captures| {
            let lead = caps.get(1).map(|m| m.as_str()).unwrap_or("");
            let flag = caps.get(2).map(|m| m.as_str()).unwrap_or("");
            let val = caps.get(3).map(|m| m.as_str()).unwrap_or("");
            if val.is_empty() {
                return format!("{lead}{flag}{val}");
            }
            let letters = val.chars().all(|c| c.is_ascii_alphabetic());
            if letters && !sql {
                return format!("{lead}{flag}{val}");
            }
            format!("{lead}{flag}[REDACTED]")
        })
        .into_owned()
}

fn redact_impl(s: &str, keep_lines: bool) -> String {
    if s.is_empty() {
        return s.to_string();
    }
    let r = res();
    let mut out = r
        .pem
        .replace_all(s, |caps: &regex::Captures| preserve_redacted_lines(caps.get(0).map(|m| m.as_str()).unwrap_or(""), "[REDACTED-PRIVATE-KEY]".into(), keep_lines))
        .into_owned();
    out = r.url.replace_all(&out, "${1}${2}:[REDACTED]@").into_owned();
    out = r.bearer.replace_all(&out, "Bearer [REDACTED]").into_owned();
    out = r.aws.replace_all(&out, "[REDACTED-AWS-KEY]").into_owned();
    out = r.gh_token.replace_all(&out, "[REDACTED]").into_owned();
    out = r.gh_pat.replace_all(&out, "[REDACTED]").into_owned();
    out = r.sk_token.replace_all(&out, "[REDACTED]").into_owned();
    out = r
        .assign
        .replace_all(&out, |caps: &regex::Captures| {
            let quote = caps.get(1).map(|m| m.as_str()).unwrap_or("");
            let key = caps.get(2).map(|m| m.as_str()).unwrap_or("");
            let sep = caps.get(3).map(|m| m.as_str()).unwrap_or("");
            let raw_val = caps.get(4).map(|m| m.as_str()).unwrap_or("");
            let q = raw_val.chars().next().filter(|c| *c == '"' || *c == '\'').map(|c| c.to_string()).unwrap_or_default();
            let replacement = format!("{quote}{key}{sep}{q}[REDACTED]{q}");
            preserve_redacted_lines(caps.get(0).map(|m| m.as_str()).unwrap_or(""), replacement, keep_lines)
        })
        .into_owned();
    out = r.long_flag.replace_all(&out, "${1} [REDACTED]").into_owned();
    redact_mysql_password(&out)
}

/// Masks secrets in text that may be written to the audit log or sent to a model.
pub fn Redact(s: &str) -> String {
    redact_impl(s, false)
}

/// Masks the same secrets while preserving line offsets for file slices.
pub fn RedactLines(s: &str) -> String {
    redact_impl(s, true)
}

fn redact_value(v: &mut Value) -> bool {
    let mut changed = false;
    match v {
        Value::String(s) => {
            let r = Redact(s);
            if r != *s {
                *s = r;
                changed = true;
            }
        }
        Value::Array(a) => {
            for item in a.iter_mut() {
                changed |= redact_value(item);
            }
        }
        Value::Object(map) => {
            let assignment = res().assign.clone();
            for (_k, val) in map.iter_mut() {
                if !val.is_null() {
                    let key = _k.clone();
                    if assignment.is_match(&format!("{key}=x")) {
                        *val = Value::String("[REDACTED]".into());
                        changed = true;
                        continue;
                    }
                }
                changed |= redact_value(val);
            }
        }
        _ => {}
    }
    changed
}

/// Masks the same secrets in the string values of a JSON document and keeps it valid JSON.
/// Any value named like a secret is masked whole. A document with nothing to mask comes back
/// as it was; text that is not JSON is masked as plain text.
pub fn RedactJSON(s: &str) -> String {
    let Ok(mut v) = serde_json::from_str::<Value>(s) else {
        return Redact(s);
    };
    if !redact_value(&mut v) {
        return s.to_string();
    }
    serde_json::to_string(&v).unwrap_or_else(|_| Redact(s))
}
