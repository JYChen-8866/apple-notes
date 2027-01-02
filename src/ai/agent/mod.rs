//! Port of SSHYard `internal/ai/agent/agent.go`: the built-in assistant — one target, one tool
//! loop, every call checked by a `policy::Gate`. A `Session` is not safe for concurrent
//! `turn`/`continue_turn`; cancel with the `Cancel` flag instead.
//!
//! Notes adaptation: the tool set is the notes app's (`tools.rs`), the session context is the
//! open note / locked selection / folders (`prompt.rs`), and write tools build their diff
//! preview from the current note body instead of a remote `read_file`.

pub mod arguments;
pub mod diff;
pub mod prompt;
pub mod tools;

pub use prompt::{selection_json, HostMeta, Target};

use crate::ai::llm::{self, LlmError};
use crate::ai::policy::{self, AuditError, Cancel, GateApi};
use serde_json::Value;
use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Instant;

/// How many tool calls one turn runs before it pauses, for a `Config` that names none.
pub const MAX_TOOL_CALLS: i32 = 25;
/// The most of one tool result kept for the timeline and the model.
const MAX_OUTPUT: usize = 1 << 20;
/// The context budget. Oldest tool outputs are summarised past it.
const DEFAULT_MAX_CHARS: usize = 120_000;
/// The most the files attached to a conversation weigh together in one request.
pub const MAX_PART_BYTES: usize = 30 << 20;

/// Streamer is the model client: one streamed completion in any of its formats.
pub trait Streamer: Send + Sync {
    fn stream(&self, req: &llm::Request, emit: &mut dyn FnMut(llm::Event)) -> Result<llm::Message, LlmError>;
}

/// Config builds a Session.
pub struct Config {
    pub model: Option<Arc<dyn Streamer>>,
    pub gate: Option<Arc<dyn GateApi>>,
    pub tools: Arc<dyn tools::Tools>,
    pub redact: bool,
    pub max_chars: usize,
    pub target: Target,
    /// Caps the tool calls one turn runs before it pauses. `None` keeps `MAX_TOOL_CALLS`;
    /// `Some(0)` runs without a limit.
    pub max_tool_calls: Option<i32>,
}

impl Config {
    pub fn new(model: Arc<dyn Streamer>, gate: Arc<dyn GateApi>, tools: Arc<dyn tools::Tools>) -> Self {
        Config { model: Some(model), gate: Some(gate), tools, redact: false, max_chars: 0, target: Target::Note, max_tool_calls: None }
    }
}

/// Kind is one timeline event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Text,
    Thinking,
    Tool,
    Pause,
    Done,
    Usage,
    Notice,
}

/// One thing the UI timeline shows.
#[derive(Debug, Clone)]
pub enum Event {
    Text(String),
    Thinking(String),
    Tool(ToolCard),
    /// The turn paused at the tool-call limit; the payload is the calls run so far.
    Pause(usize),
    Done(String),
    Usage(llm::Usage),
    /// A failure the user must see while the turn goes on. Text is a code, such as
    /// `audit-unavailable:…`.
    Notice(String),
}

impl Event {
    pub fn kind(&self) -> Kind {
        match self {
            Event::Text(_) => Kind::Text,
            Event::Thinking(_) => Kind::Thinking,
            Event::Tool(_) => Kind::Tool,
            Event::Pause(_) => Kind::Pause,
            Event::Done(_) => Kind::Done,
            Event::Usage(_) => Kind::Usage,
            Event::Notice(_) => Kind::Notice,
        }
    }
}

/// One tool call on the timeline. Output is truncated to 1 MB. Exit is -1 when no exit code is
/// available.
#[derive(Debug, Clone, Default)]
pub struct ToolCard {
    /// "open" while it runs, "done" when it has a result.
    pub phase: String,
    /// "cancel" or "timeout" overrides execution status; `verdict` retains the approval source.
    pub status: String,
    pub id: String,
    pub name: String,
    pub category: String,
    pub risk: String,
    pub where_: String,
    pub command: String,
    pub path: String,
    pub dir: String,
    /// full, auto, reviewer, user, reject, timeout, cancel.
    pub verdict: String,
    /// The review model's note, when one was asked.
    pub review: String,
    pub refusal: String,
    pub output: String,
    pub diff: String,
    pub exit: i32,
    pub dur_ms: i64,
    pub run: bool,
}

#[derive(Debug, Clone)]
pub enum AgentError {
    /// A turn stopped after its tool-call limit (`continue_turn` resumes it).
    Paused,
    Cancelled,
    Timeout,
    Audit(AuditError),
    Llm(LlmError),
    Other(String),
}

impl std::fmt::Display for AgentError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AgentError::Paused => write!(f, "agent: paused at the tool call limit"),
            AgentError::Cancelled => write!(f, "cancelled"),
            AgentError::Timeout => write!(f, "timeout"),
            AgentError::Audit(e) => write!(f, "{e}"),
            AgentError::Llm(e) => write!(f, "{e}"),
            AgentError::Other(m) => write!(f, "{m}"),
        }
    }
}

impl std::error::Error for AgentError {}

impl From<LlmError> for AgentError {
    fn from(e: LlmError) -> Self {
        match e {
            LlmError::Cancelled => AgentError::Cancelled,
            LlmError::Timeout => AgentError::Timeout,
            other => AgentError::Llm(other),
        }
    }
}

/// Session is one built-in agent conversation. History lives in memory.
pub struct Session {
    model: Option<Arc<dyn Streamer>>,
    gate: Option<Arc<dyn GateApi>>,
    tools: Arc<dyn tools::Tools>,
    redact: bool,
    max_chars: usize,
    target: Target,
    msgs: Vec<llm::Message>,
    host_sent: bool,
    /// Tool calls of the turn so far; `limit` is how many it may run in all, raised by
    /// `max_calls` on each Continue; `max_calls` is the calls one stretch grants, 0 = no limit.
    used: i32,
    limit: i32,
    max_calls: i32,
    paused: bool,
    pending: VecDeque<llm::ToolCall>,
}

impl Session {
    /// Starts a session with the system prompt. The session context is added on the first
    /// `turn`.
    pub fn new(cfg: Config) -> Self {
        let max_chars = if cfg.max_chars == 0 { DEFAULT_MAX_CHARS } else { cfg.max_chars };
        let max_calls = cfg.max_tool_calls.map(|n| n.max(0)).unwrap_or(MAX_TOOL_CALLS);
        Session {
            model: cfg.model,
            gate: cfg.gate,
            tools: cfg.tools,
            redact: cfg.redact,
            max_chars,
            target: cfg.target,
            msgs: vec![llm::Message::system(prompt::system_prompt(cfg.target))],
            host_sent: false,
            used: 0,
            limit: max_calls,
            max_calls,
            paused: false,
            pending: VecDeque::new(),
        }
    }

    /// Updates an idle session after its previous turn stopped: the gate it asks, whether it
    /// redacts, and the tool calls its next turn runs before pausing.
    pub fn configure(&mut self, gate: Option<Arc<dyn GateApi>>, redact: bool, max_tool_calls: Option<i32>) {
        self.gate = gate;
        self.redact = redact;
        let max_calls = max_tool_calls.map(|n| n.max(0)).unwrap_or(MAX_TOOL_CALLS);
        self.max_calls = max_calls;
        self.limit = max_calls;
    }

    /// Whether the session is waiting for `continue_turn`.
    pub fn paused(&self) -> bool {
        self.paused
    }

    /// Ends an idle paused turn without running its remaining calls.
    pub fn abandon_pause(&mut self) {
        if self.paused {
            self.cancel_rest("cancelled");
            self.paused = false;
        }
    }

    /// Removes the interrupted reply from an idle session, keeping tool calls and results
    /// paired along with any required provider state.
    pub fn interrupt_turn(&mut self) {
        self.abandon_pause();
        for i in (0..self.msgs.len()).rev() {
            if self.msgs[i].role != "user" {
                continue;
            }
            let mut keep = self.msgs[..=i].to_vec();
            for m in &self.msgs[i + 1..] {
                let mut m = m.clone();
                if m.role == "assistant" {
                    if m.tool_calls.is_empty() {
                        continue;
                    }
                    m.content.clear();
                }
                keep.push(m);
            }
            self.msgs = keep;
            return;
        }
    }

    /// Sends one user message. A paused session refuses until `continue_turn` or
    /// `abandon_pause`.
    pub fn turn(&mut self, cancel: &Cancel, user: &str, meta: &HostMeta, emit: &mut dyn FnMut(Event)) -> Result<(), AgentError> {
        if self.paused {
            return Err(AgentError::Other("agent: turn is paused".into()));
        }
        if self.model.is_none() {
            return Err(AgentError::Other("agent: model is nil".into()));
        }
        if self.gate.is_none() {
            return Err(AgentError::Other("agent: gate is nil".into()));
        }
        if !self.host_sent {
            let host = self.mask(&prompt::host_message_for(self.target, meta));
            self.msgs.push(llm::Message::system(host));
            self.host_sent = true;
        }
        let text = self.mask(user);
        self.msgs.push(llm::Message::user(text));
        self.used = 0;
        self.limit = self.max_calls;
        self.pending.clear();
        self.loop_impl(cancel, emit)
    }

    /// Same as `turn` with attached files (kept for parity; notes attachments are not used).
    pub fn turn_with(&mut self, cancel: &Cancel, user: &str, parts: Vec<llm::Part>, meta: &HostMeta, emit: &mut dyn FnMut(Event)) -> Result<(), AgentError> {
        if parts.is_empty() {
            return self.turn(cancel, user, meta, emit);
        }
        if self.paused {
            return Err(AgentError::Other("agent: turn is paused".into()));
        }
        if self.model.is_none() {
            return Err(AgentError::Other("agent: model is nil".into()));
        }
        if self.gate.is_none() {
            return Err(AgentError::Other("agent: gate is nil".into()));
        }
        if !self.host_sent {
            let host = self.mask(&prompt::host_message_for(self.target, meta));
            self.msgs.push(llm::Message::system(host));
            self.host_sent = true;
        }
        let mut m = llm::Message::user(self.mask(user));
        m.parts = parts;
        self.msgs.push(m);
        self.used = 0;
        self.limit = self.max_calls;
        self.pending.clear();
        self.loop_impl(cancel, emit)
    }

    /// Runs the tool calls held at the pause, then keeps going. Grants another stretch of tool
    /// calls. Does nothing when the session is not paused.
    pub fn continue_turn(&mut self, cancel: &Cancel, emit: &mut dyn FnMut(Event)) -> Result<(), AgentError> {
        if !self.paused {
            return Ok(());
        }
        if self.model.is_none() || self.gate.is_none() {
            return Err(AgentError::Other("agent: not configured".into()));
        }
        self.paused = false;
        if self.max_calls <= 0 {
            self.limit = 0;
        } else {
            self.limit = self.used + self.max_calls;
        }
        self.drain(cancel, emit)?;
        self.loop_impl(cancel, emit)
    }

    /// Whether the last turn stopped short of the model's reply, as when the provider failed
    /// or could not be reached: the conversation ends with the question or a tool's result.
    pub fn can_retry(&self) -> bool {
        if self.paused {
            return false;
        }
        if !self.pending.is_empty() {
            return true;
        }
        for m in self.msgs.iter().rev() {
            match m.role.as_str() {
                "system" => continue,
                "user" | "tool" => return true,
                _ => return false,
            }
        }
        false
    }

    /// Carries on a turn that failed (`can_retry`): the tool calls left over run, then the
    /// model is asked again. Does nothing otherwise.
    pub fn retry(&mut self, cancel: &Cancel, emit: &mut dyn FnMut(Event)) -> Result<(), AgentError> {
        if !self.can_retry() {
            return Ok(());
        }
        if self.model.is_none() || self.gate.is_none() {
            return Err(AgentError::Other("agent: not configured".into()));
        }
        self.drain(cancel, emit)?;
        self.loop_impl(cancel, emit)
    }

    fn loop_impl(&mut self, cancel: &Cancel, emit: &mut dyn FnMut(Event)) -> Result<(), AgentError> {
        loop {
            if policy::is_cancelled(cancel) {
                return Err(AgentError::Cancelled);
            }
            let trimmed = trim_parts(std::mem::take(&mut self.msgs), MAX_PART_BYTES);
            self.msgs = trim_context(trimmed, self.max_chars);
            let req = self.request();
            let model = self.model.clone().ok_or_else(|| AgentError::Other("agent: model is nil".into()))?;
            let msg = {
                let mut on_ev = |ev: llm::Event| {
                    if !ev.content.is_empty() {
                        emit(Event::Text(ev.content));
                    }
                    if !ev.thinking.is_empty() {
                        emit(Event::Thinking(ev.thinking));
                    }
                    if let Some(u) = ev.usage {
                        emit(Event::Usage(u));
                    }
                };
                model.stream(&req, &mut on_ev)?
            };
            let mut msg = msg;
            if msg.role.is_empty() {
                msg.role = "assistant".into();
            }
            let done_text = msg.content.clone();
            let calls = msg.tool_calls.clone();
            self.msgs.push(msg);
            if calls.is_empty() {
                emit(Event::Done(done_text));
                return Ok(());
            }
            self.pending = VecDeque::from(calls);
            self.drain(cancel, emit)?;
        }
    }

    fn drain(&mut self, cancel: &Cancel, emit: &mut dyn FnMut(Event)) -> Result<(), AgentError> {
        while let Some(call) = self.pending.pop_front() {
            if policy::is_cancelled(cancel) {
                self.cancel_rest("cancelled");
                return Err(AgentError::Cancelled);
            }
            // A limit of 0 is no limit: the turn runs every call it is given.
            if self.limit > 0 && self.used >= self.limit {
                self.pending.push_front(call);
                self.paused = true;
                emit(Event::Pause(self.used as usize));
                return Err(AgentError::Paused);
            }
            self.exec_one(cancel, &call, emit)?;
            self.used += 1;
        }
        Ok(())
    }

    fn exec_one(&mut self, cancel: &Cancel, call: &llm::ToolCall, emit: &mut dyn FnMut(Event)) -> Result<(), AgentError> {
        let raw_trim = call.arguments.trim().to_string();
        let fields = match arguments::tool_arguments_in(&tools::tool_defs_for(self.target), &call.name, &raw_trim) {
            Ok(f) => f,
            Err(e) => {
                let mut card = ToolCard { id: call.id.clone(), name: call.name.clone(), phase: "done".into(), exit: 1, output: e.clone(), ..Default::default() };
                card.status = String::new();
                self.emit_tool(emit, card);
                self.append_tool(&call.id, &e);
                return Ok(());
            }
        };
        let act = action_for(&call.name, &fields);
        let raw = Value::Object(fields.clone()).to_string();

        let mut diff = String::new();
        if tools::is_write_tool(&call.name) {
            if policy::is_cancelled(cancel) {
                self.drop_call(&call.id);
                return Err(AgentError::Cancelled);
            }
            let content = fields.get("markdown").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let old = match self.read_for_diff(cancel, &act, &fields, emit) {
                Ok(old) => old,
                Err(ReadDiffErr::Cancelled) => {
                    self.drop_call(&call.id);
                    return Err(AgentError::Cancelled);
                }
                Err(ReadDiffErr::Failed { denied, message }) => {
                    // A failed read must not become a new-file write: that would overwrite
                    // whatever is there.
                    let mut card = ToolCard {
                        id: call.id.clone(),
                        name: call.name.clone(),
                        where_: act.where_.as_str().into(),
                        path: act.path.clone(),
                        phase: "done".into(),
                        exit: 1,
                        output: message.clone(),
                        ..Default::default()
                    };
                    if self.audit_refused(emit, card.clone(), &message) {
                        return Ok(());
                    }
                    if denied {
                        card.verdict = "reject".into();
                        card.refusal = message.clone();
                    }
                    self.emit_tool(emit, card);
                    self.append_tool(&call.id, &message);
                    return Ok(());
                }
            };
            diff = match old {
                Some(old) => diff::unified(&act.path, &old, &content),
                None => content,
            };
        }

        let gate = self.gate.clone().ok_or_else(|| AgentError::Other("agent: gate is nil".into()))?;
        let verdict = match gate.authorize(cancel, &act, &diff) {
            Ok(v) => v,
            Err(ae) => {
                if !policy::is_cancelled(cancel) {
                    let card = ToolCard {
                        id: call.id.clone(),
                        name: call.name.clone(),
                        where_: act.where_.as_str().into(),
                        command: act.path.clone(),
                        path: act.path.clone(),
                        diff: diff.clone(),
                        ..Default::default()
                    };
                    if self.audit_refused(emit, card, &ae.to_string()) {
                        return Ok(());
                    }
                }
                self.drop_call(&call.id);
                if policy::is_cancelled(cancel) {
                    return Err(AgentError::Cancelled);
                }
                return Err(AgentError::Audit(ae));
            }
        };
        let mut card = ToolCard {
            id: call.id.clone(),
            name: call.name.clone(),
            category: verdict.category(),
            risk: risk_name(verdict.risk()).into(),
            where_: act.where_.as_str().into(),
            command: act.path.clone(),
            path: act.path.clone(),
            verdict: verdict_code(&verdict).into(),
            review: verdict.review_reason.clone(),
            diff: diff.clone(),
            run: verdict.run,
            exit: -1,
            ..Default::default()
        };
        if !verdict.run {
            let reason = if verdict.refusal.is_empty() { "rejected".to_string() } else { verdict.refusal.clone() };
            card.phase = "done".into();
            card.refusal = reason.clone();
            card.output = reason.clone();
            self.emit_tool(emit, card);
            self.append_tool(&call.id, &reason);
            if verdict.answer == policy::Answer::Cancelled || policy::is_cancelled(cancel) {
                self.cancel_rest("cancelled");
                return Err(AgentError::Cancelled);
            }
            return Ok(());
        }
        if policy::is_cancelled(cancel) {
            self.drop_call(&call.id);
            return Err(AgentError::Cancelled);
        }
        card.phase = "open".into();
        self.emit_tool(emit, card.clone());

        let start = Instant::now();
        let output = self.tools.call(&call.name, &raw);
        let dur = start.elapsed().as_millis() as i64;
        let cancelled = policy::is_cancelled(cancel);
        if output.error.is_some() && (cancelled || output.cancelled || output.timeout) {
            // Stop and timeout share this path; the tool already started.
            let audit_err = gate.done(&act, &verdict, -1, dur, counted_bytes(&*self.tools, &output.output));
            card.phase = "done".into();
            card.status = if output.timeout { "timeout".into() } else { "cancel".into() };
            if cancelled && output.timeout {
                card.status = "timeout".into();
            }
            card.output = trunc_out(&output.output);
            card.dur_ms = dur;
            self.emit_tool(emit, card);
            let _ = self.audit_lost(emit, audit_err);
            self.drop_call(&call.id);
            if cancelled {
                return Err(AgentError::Cancelled);
            }
            return Err(if output.timeout { AgentError::Timeout } else { AgentError::Cancelled });
        }
        let mut out = output.output.clone();
        let mut exit_code = output.exit;
        if output.error.is_some() && out.is_empty() {
            out = output.error.clone().unwrap_or_default();
            if exit_code == 0 {
                exit_code = 1;
            }
        }
        let audit_err = gate.done(&act, &verdict, exit_code, dur, counted_bytes(&*self.tools, &out));
        let mut shown = trunc_out(&out);
        card.phase = "done".into();
        card.output = shown.clone();
        card.exit = exit_code;
        card.dur_ms = dur;
        self.emit_tool(emit, card);
        if let Some(note) = self.audit_lost(emit, audit_err) {
            shown.push_str("\n\n");
            shown.push_str(&note);
        }
        self.append_tool(&call.id, &shown);
        Ok(())
    }

    /// Building a write diff discloses the previous content, and needs its own read
    /// authorization before any bytes are fetched.
    fn read_for_diff(&mut self, cancel: &Cancel, write: &policy::Action, fields: &serde_json::Map<String, Value>, emit: &mut dyn FnMut(Event)) -> Result<Option<String>, ReadDiffErr> {
        let read = policy::Action {
            where_: write.where_,
            tool: "read_note".into(),
            path: write.path.clone(),
            reason: write.reason.clone(),
        };
        let Some(gate) = self.gate.clone() else {
            return self
                .tools
                .read_for_diff(&write.tool, &Value::Object(fields.clone()))
                .map_err(|e| ReadDiffErr::Failed { denied: false, message: e });
        };
        let v = gate
            .authorize(cancel, &read, "")
            .map_err(|ae| ReadDiffErr::Failed { denied: false, message: ae.to_string() })?;
        if !v.run {
            if v.answer == policy::Answer::Cancelled {
                return Err(ReadDiffErr::Cancelled);
            }
            if policy::is_cancelled(cancel) {
                return Err(ReadDiffErr::Cancelled);
            }
            let reason = if v.refusal.is_empty() { "read permission denied".to_string() } else { v.refusal };
            return Err(ReadDiffErr::Failed { denied: true, message: reason });
        }
        let start = Instant::now();
        let res = self.tools.read_for_diff(&write.tool, &Value::Object(fields.clone()));
        let cancelled = policy::is_cancelled(cancel);
        let exit = if cancelled { -1 } else if res.is_err() { 1 } else { 0 };
        let len = res.as_ref().ok().and_then(|o| o.as_ref()).map(|s| s.len() as i64).unwrap_or(0);
        let _ = self.audit_lost(emit, gate.done(&read, &v, exit, start.elapsed().as_millis() as i64, len));
        if cancelled {
            return Err(ReadDiffErr::Cancelled);
        }
        res.map_err(|e| ReadDiffErr::Failed { denied: false, message: e })
    }

    /// Handles an action the audit log stopped before it ran: the card and a notice show why,
    /// and the model gets the reason as the result.
    fn audit_refused(&mut self, emit: &mut dyn FnMut(Event), mut card: ToolCard, err: &str) -> bool {
        if !policy::record::audit_notice_opt(err) {
            return false;
        }
        let code = err.split(';').next().unwrap_or(err).trim().to_string();
        let code = if code.starts_with("audit-") { code } else { err.to_string() };
        card.phase = "done".into();
        card.verdict = "reject".into();
        card.refusal = code.clone();
        card.output.clear();
        card.run = false;
        card.exit = -1;
        let id = card.id.clone();
        self.emit_tool(emit, card);
        self.emit_notice(emit, &code);
        self.append_tool(&id, err);
        true
    }

    /// Shows a notice that an action ran but its audit record was not saved, and returns the
    /// note for the model ("" when Ok). The action is never run again and the turn goes on.
    fn audit_lost(&self, emit: &mut dyn FnMut(Event), err: Result<(), AuditError>) -> Option<String> {
        let ae = err.err()?;
        let code = policy::audit_notice(&ae);
        self.emit_notice(emit, &code);
        Some(ae.to_string())
    }

    fn emit_notice(&self, emit: &mut dyn FnMut(Event), code: &str) {
        emit(Event::Notice(code.to_string()));
    }

    fn emit_tool(&self, emit: &mut dyn FnMut(Event), card: ToolCard) {
        emit(Event::Tool(card));
    }

    fn append_tool(&mut self, id: &str, content: &str) {
        let masked = self.mask(content);
        self.msgs.push(llm::Message { role: "tool".into(), tool_call_id: id.to_string(), content: masked, ..Default::default() });
    }

    fn drop_call(&mut self, id: &str) {
        self.append_tool(id, "cancelled");
        self.cancel_rest("cancelled");
    }

    fn cancel_rest(&mut self, reason: &str) {
        let pending: Vec<llm::ToolCall> = self.pending.drain(..).collect();
        for c in pending {
            self.append_tool(&c.id, reason);
        }
    }

    fn mask(&self, text: &str) -> String {
        if self.redact {
            policy::Redact(text)
        } else {
            text.to_string()
        }
    }

    fn request(&self) -> llm::Request {
        let mut msgs = self.msgs.clone();
        if self.redact {
            for (i, m) in msgs.iter_mut().enumerate() {
                let _ = i;
                m.content = policy::Redact(&m.content);
                for tc in m.tool_calls.iter_mut() {
                    tc.arguments = policy::RedactJSON(&tc.arguments);
                }
            }
        }
        llm::Request {
            messages: msgs,
            tools: tools::tool_defs_for(self.target),
            ..Default::default()
        }
    }

    /// The conversation so far without its system messages, to be kept and given back to
    /// `restore`. Attached files keep only their names.
    pub fn history(&self) -> Vec<llm::Message> {
        let mut out = Vec::new();
        for m in &self.msgs {
            if m.role == "system" {
                continue;
            }
            out.push(omit_parts(m));
        }
        out
    }

    /// A session that carries on `msgs`, as `history` gave them. A tool call left without its
    /// result, as at a pause, is answered "cancelled"; a result without its call is dropped.
    /// The session context is sent again with the next `turn`.
    pub fn restore(cfg: Config, msgs: &[llm::Message]) -> Session {
        let mut s = Session::new(cfg);
        let mut i = 0usize;
        while i < msgs.len() {
            let m = &msgs[i];
            if m.role == "system" || m.role == "tool" {
                i += 1;
                continue;
            }
            s.msgs.push(omit_parts(m));
            if m.tool_calls.is_empty() {
                i += 1;
                continue;
            }
            let mut called = std::collections::HashSet::new();
            let mut answered = std::collections::HashSet::new();
            for c in &m.tool_calls {
                called.insert(c.id.clone());
            }
            while i + 1 < msgs.len() && msgs[i + 1].role == "tool" {
                i += 1;
                let r = &msgs[i];
                if called.contains(&r.tool_call_id) && !answered.contains(&r.tool_call_id) {
                    answered.insert(r.tool_call_id.clone());
                    s.msgs.push(r.clone());
                }
            }
            for c in &m.tool_calls {
                if !answered.contains(&c.id) {
                    s.append_tool(&c.id, "cancelled");
                }
            }
            i += 1;
        }
        s
    }
}

enum ReadDiffErr {
    Cancelled,
    Failed { denied: bool, message: String },
}

fn action_for(name: &str, m: &serde_json::Map<String, Value>) -> policy::Action {
    let s = |k: &str| m.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
    let path = match name {
        "replace_note_body" | "read_note" => s("note_id"),
        "create_note" | "list_notes" => s("folder"),
        "search_notes" => s("query"),
        _ => s("note_id"),
    };
    policy::Action { where_: policy::Where::Note, tool: name.to_string(), path, reason: s("reason") }
}

fn counted_bytes(tools: &dyn tools::Tools, out: &str) -> i64 {
    let n = tools.output_bytes();
    if n >= 0 { n } else { out.len() as i64 }
}

fn verdict_code(v: &policy::Verdict) -> &'static str {
    if !v.run {
        return match v.answer {
            policy::Answer::TimedOut => "timeout",
            policy::Answer::Cancelled => "cancel",
            _ => "reject",
        };
    }
    match v.by() {
        policy::Decider::Full => "full",
        policy::Decider::Reviewer => "reviewer",
        policy::Decider::User => "user",
        policy::Decider::Rule => "auto",
    }
}

fn risk_name(r: policy::Risk) -> &'static str {
    r.as_str()
}

fn trunc_out(s: &str) -> String {
    if s.len() <= MAX_OUTPUT {
        s.to_string()
    } else {
        let mut end = MAX_OUTPUT;
        while end > 0 && !s.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}\n…", &s[..end])
    }
}

/// Summarises the oldest tool outputs once the conversation exceeds `max` characters.
pub fn trim_context(msgs: Vec<llm::Message>, max: usize) -> Vec<llm::Message> {
    let max = if max == 0 { DEFAULT_MAX_CHARS } else { max };
    let mut msgs = msgs;
    while message_size(&msgs) > max {
        let mut idx: Option<usize> = None;
        for (i, m) in msgs.iter().enumerate() {
            if m.role == "tool" && !m.content.starts_with("omitted tool output") {
                idx = Some(i);
                break;
            }
        }
        let Some(i) = idx else { break };
        let body = msgs[i].content.clone();
        let mut line: String = body.lines().next().unwrap_or("").chars().take(80).collect();
        if body.lines().next().map(|l| l.len() > 80).unwrap_or(false) {
            line = body.chars().take(80).collect();
        }
        msgs[i].content = format!("omitted tool output ({} bytes): {}", body.len(), line);
    }
    msgs
}

fn message_size(msgs: &[llm::Message]) -> usize {
    let mut n = 0usize;
    for m in msgs {
        n += m.content.len();
        for c in &m.tool_calls {
            n += c.name.len() + c.arguments.len();
        }
    }
    n
}

/// Drops the files attached to the oldest messages, never to the last question, until the rest
/// weigh no more than `max`, and says in their place which were dropped.
pub fn trim_parts(msgs: Vec<llm::Message>, max: usize) -> Vec<llm::Message> {
    let mut msgs = msgs;
    let mut total = 0usize;
    let mut last: Option<usize> = None;
    for (i, m) in msgs.iter().enumerate() {
        for p in &m.parts {
            total += p.data.len();
        }
        if m.role == "user" {
            last = Some(i);
        }
    }
    let last = last.unwrap_or(0);
    for i in 0..last {
        if total <= max {
            break;
        }
        if msgs[i].parts.is_empty() {
            continue;
        }
        let names: Vec<String> = msgs[i].parts.iter().map(|p| p.name.clone()).collect();
        for p in &msgs[i].parts {
            total = total.saturating_sub(p.data.len());
        }
        let note = format!("[attachments omitted: {}]", names.join(", "));
        let content = if msgs[i].content.is_empty() { note } else { format!("{}\n\n{}", msgs[i].content, note) };
        msgs[i].content = content;
        msgs[i].parts.clear();
    }
    msgs
}

fn omit_parts(m: &llm::Message) -> llm::Message {
    if m.parts.is_empty() {
        return m.clone();
    }
    let names: Vec<String> = m.parts.iter().map(|p| p.name.clone()).collect();
    let note = format!("[attachments omitted: {}]", names.join(", "));
    let mut out = m.clone();
    out.content = if m.content.is_empty() { note } else { format!("{}\n\n{}", m.content, note) };
    out.parts.clear();
    out
}

#[allow(dead_code)]
fn _keep_llm(_: Option<LlmError>) {}
