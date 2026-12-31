//! Remote code-block runner client (self-hosted `apple-notes-runner`, see `runner/`).
//!
//! Config lives in `<root>/.conf/runner.json`; `APPLE_NOTES_RUNNER_URL` / `_TOKEN` override it
//! for development and tests. One run streams Server-Sent Events on a worker thread.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::io::BufRead;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::time::Duration;

pub const RUNNER_FILE: &str = "runner.json";

fn d_true() -> bool { true }
fn d_url() -> String { "http://127.0.0.1:8790".into() }
fn d_timeout() -> u64 { 10_000 }

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RunnerConfig {
    #[serde(default = "d_true")]
    pub enabled: bool,
    /// Base URL of the runner service, e.g. `https://runner.example.com`.
    #[serde(default = "d_url")]
    pub url: String,
    #[serde(default)]
    pub token: String,
    #[serde(default = "d_timeout")]
    pub timeout_ms: u64,
}

impl Default for RunnerConfig {
    fn default() -> Self {
        RunnerConfig { enabled: true, url: d_url(), token: String::new(), timeout_ms: d_timeout() }
    }
}

impl RunnerConfig {
    pub fn load(root: &std::path::Path) -> Self {
        std::fs::read_to_string(crate::store::app_conf_dir(root).join(RUNNER_FILE))
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, root: &std::path::Path) {
        let dir = crate::store::app_conf_dir(root);
        let _ = std::fs::create_dir_all(&dir);
        if let Ok(t) = serde_json::to_string_pretty(self) {
            let _ = std::fs::write(dir.join(RUNNER_FILE), t);
        }
    }

    /// A copy with the `APPLE_NOTES_RUNNER_*` environment overrides applied (not saved).
    pub fn effective(&self) -> Self {
        let mut c = self.clone();
        if let Ok(v) = std::env::var("APPLE_NOTES_RUNNER_URL") {
            if !v.trim().is_empty() { c.url = v.trim().to_string(); }
        }
        if let Ok(v) = std::env::var("APPLE_NOTES_RUNNER_TOKEN") {
            if !v.trim().is_empty() { c.token = v.trim().to_string(); }
        }
        c
    }

    pub fn endpoint(&self) -> String {
        format!("{}/v1/run", self.url.trim().trim_end_matches('/'))
    }
}

#[derive(Clone, Debug)]
pub enum RunEvent {
    Stdout(String),
    Stderr(String),
    Exit { code: Option<i32>, duration_ms: u64, timed_out: bool },
    Error(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunStatus {
    Running,
    Done,
    Failed,
    TimedOut,
    Cancelled,
}

#[derive(Clone, Debug)]
pub struct RunPanel {
    /// Block the run started from (the result can be inserted after it).
    pub block_id: u64,
    pub lang: String,
    pub status: RunStatus,
    pub stdout: String,
    pub stderr: String,
    /// Exit summary or error message.
    pub message: String,
    /// Failure is about the runner/service (connection, auth, busy, client error), not the
    /// user's code: shown as a notice above the output area instead of in the output below.
    pub service_error: bool,
}

impl RunPanel {
    pub fn error(block_id: u64, lang: String, msg: impl Into<String>) -> Self {
        RunPanel { block_id, lang, status: RunStatus::Failed, stdout: String::new(), stderr: String::new(), message: msg.into(), service_error: true }
    }
    pub fn has_output(&self) -> bool {
        !self.stdout.trim().is_empty() || !self.stderr.trim().is_empty()
    }
    /// The run's stdout + stderr (trimmed), for 复制 / 插入结果.
    pub fn output_text(&self) -> String {
        let mut out = String::new();
        if !self.stdout.trim().is_empty() {
            out.push_str(self.stdout.trim_end());
        }
        if !self.stderr.trim().is_empty() {
            if !out.is_empty() { out.push('\n'); }
            out.push_str(self.stderr.trim_end());
        }
        out
    }
    /// What a failed run copies: stderr (compiler diagnostics / crash), else stdout, else the message.
    pub fn failure_text(&self) -> String {
        if !self.stderr.trim().is_empty() {
            self.stderr.trim_end().to_string()
        } else if !self.stdout.trim().is_empty() {
            self.stdout.trim_end().to_string()
        } else {
            self.message.clone()
        }
    }
    pub fn failed(&self) -> bool {
        matches!(self.status, RunStatus::Failed | RunStatus::TimedOut)
    }
    /// The code itself failed (compile error / non-zero exit / timeout): shown below in the
    /// output area. Runner/service errors (`service_error`) are shown above instead.
    pub fn code_failed(&self) -> bool {
        self.failed() && !self.service_error
    }
}

const MAX_SHOWN_OUT: usize = 20_000;

/// Blocking run on a worker thread; events go to `tx`.
pub fn run_blocking(cfg: &RunnerConfig, lang: &str, code: &str, cancel: &AtomicBool, tx: &Sender<RunEvent>) {
    if let Err(e) = run_inner(cfg, lang, code, cancel, tx) {
        let _ = tx.send(RunEvent::Error(e));
    }
}

fn run_inner(cfg: &RunnerConfig, lang: &str, code: &str, cancel: &AtomicBool, tx: &Sender<RunEvent>) -> Result<(), String> {
    let body = json!({ "language": lang, "code": code, "timeout_ms": cfg.timeout_ms }).to_string();
    let mut b = ureq::http::Request::builder()
        .method("POST")
        .uri(cfg.endpoint())
        .header("content-type", "application/json")
        .header("accept", "text/event-stream");
    if !cfg.token.trim().is_empty() {
        b = b.header("authorization", format!("Bearer {}", cfg.token.trim()));
    }
    let request = b.body(body).map_err(|e| e.to_string())?;
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_millis(cfg.timeout_ms + 30_000).max(Duration::from_secs(20))))
        .build()
        .into();
    let mut r = agent.run(request).map_err(|e| match e {
        ureq::Error::Timeout(_) => "请求超时".to_string(),
        other => format!("无法连接 Runner：{other}"),
    })?;
    let status = r.status().as_u16();
    if !(200..300).contains(&status) {
        let mut text = String::new();
        let _ = std::io::Read::read_to_string(&mut r.body_mut().with_config().limit(256 * 1024).reader(), &mut text);
        let msg = serde_json::from_str::<Value>(&text).ok().and_then(|v| v.get("error").and_then(|e| e.as_str()).map(|s| s.to_string())).unwrap_or_else(|| text.trim().chars().take(200).collect());
        return Err(match status {
            401 => "Runner 鉴权失败（检查 Token）".to_string(),
            429 => "Runner 忙，请稍后再试".to_string(),
            _ => format!("Runner HTTP {status}：{msg}"),
        });
    }
    let mut reader = std::io::BufReader::new(r.body_mut().with_config().limit(8 * 1024 * 1024).reader());
    let mut line = String::new();
    let mut data = String::new();
    let mut terminal = false;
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
                dispatch(&data, tx, &mut terminal);
                data.clear();
                if terminal {
                    return Ok(());
                }
            }
            continue;
        }
        if let Some(rest) = l.strip_prefix("data:") {
            if !data.is_empty() { data.push('\n'); }
            data.push_str(rest.trim_start());
        }
    }
    if !data.is_empty() {
        dispatch(&data, tx, &mut terminal);
    }
    if terminal {
        Ok(())
    } else {
        Err("Runner 连接中断".into())
    }
}

fn dispatch(data: &str, tx: &Sender<RunEvent>, terminal: &mut bool) {
    let Ok(v) = serde_json::from_str::<Value>(data) else { return };
    match v.get("type").and_then(|t| t.as_str()).unwrap_or("") {
        "stdout" => {
            if let Some(t) = v.get("text").and_then(|t| t.as_str()) {
                let _ = tx.send(RunEvent::Stdout(t.to_string()));
            }
        }
        "stderr" => {
            if let Some(t) = v.get("text").and_then(|t| t.as_str()) {
                let _ = tx.send(RunEvent::Stderr(t.to_string()));
            }
        }
        "exit" => {
            *terminal = true;
            let _ = tx.send(RunEvent::Exit {
                code: v.get("code").and_then(|c| c.as_i64()).map(|c| c as i32),
                duration_ms: v.get("duration_ms").and_then(|d| d.as_u64()).unwrap_or(0),
                timed_out: v.get("timed_out").and_then(|t| t.as_bool()).unwrap_or(false),
            });
        }
        "error" => {
            *terminal = true;
            let _ = tx.send(RunEvent::Error(v.get("message").and_then(|m| m.as_str()).unwrap_or("Runner 错误").to_string()));
        }
        _ => {}
    }
}

/// Append a chunk to a run's output, capped at `MAX_SHOWN_OUT` bytes.
pub fn push_capped(buf: &mut String, chunk: &str) {
    if buf.len() >= MAX_SHOWN_OUT {
        return;
    }
    let mut end = (MAX_SHOWN_OUT - buf.len()).min(chunk.len());
    while end > 0 && !chunk.is_char_boundary(end) {
        end -= 1;
    }
    buf.push_str(&chunk[..end]);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoints_and_env_defaults() {
        let c = RunnerConfig::default();
        assert_eq!(c.endpoint(), "http://127.0.0.1:8790/v1/run");
        let mut c2 = c.clone();
        c2.url = "https://runner.example.com/".into();
        assert_eq!(c2.endpoint(), "https://runner.example.com/v1/run");
        let mut buf = String::new();
        push_capped(&mut buf, "hello");
        assert_eq!(buf, "hello");
    }

    #[test]
    fn dispatch_events() {
        let (tx, rx) = std::sync::mpsc::channel();
        let mut term = false;
        dispatch(r#"{"type":"stdout","text":"hi"}"#, &tx, &mut term);
        assert!(!term);
        dispatch(r#"{"type":"exit","code":0,"duration_ms":5,"timed_out":false}"#, &tx, &mut term);
        assert!(term);
        assert!(matches!(rx.try_recv(), Ok(RunEvent::Stdout(s)) if s == "hi"));
        assert!(matches!(rx.try_recv(), Ok(RunEvent::Exit { code: Some(0), .. })));
    }
}
