//! Worker-thread bridge for the ported agent harness (SSHYard runs the agent loop on a
//! goroutine and keeps the SSH tools on channels; here the loop runs on a std thread and asks
//! the GPUI main thread to execute note tools and show approval prompts).

use super::agent::tools::{ToolOutput, Tools};
use super::agent::{self, AgentError, Event as AgentEvent, HostMeta, Session, Streamer};
use super::audit::Log;
use super::llm;
use super::policy::{self, Answer, Cancel, Gate, GateConfig, Prompt, Prompter, ReviewInput, Reviewer, Scope};
use super::AiConfig;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// A finished turn (or pause/cancel/error) reported back to the UI.
#[derive(Debug, Clone, Default)]
pub struct TurnEnd {
    pub paused: bool,
    pub cancelled: bool,
    pub can_retry: bool,
    pub error: Option<String>,
}

/// Messages from the worker to the UI thread.
pub enum UiMsg {
    Event(AgentEvent),
    TurnEnd(TurnEnd),
    /// The gate asks the user to confirm a write (or any non-auto action).
    Ask { reply: Sender<Answer>, prompt: Prompt },
    /// The agent wants to execute a tool on the UI thread (notes/editor access).
    ToolCall { reply: Sender<ToolOutput>, name: String, raw: String },
    /// The agent wants the old text a write tool will replace (for the diff preview).
    Preview { reply: Sender<Result<Option<String>, String>>, name: String, fields: serde_json::Value },
}

enum WorkerCmd {
    Turn { user: String, meta: HostMeta },
    Continue,
    Retry,
    Interrupt,
    Stop,
}

struct Shared {
    cfg: AiConfig,
    cancel: Cancel,
    task: String,
    earlier: Vec<String>,
    output: String,
}

type SharedRef = Arc<Mutex<Shared>>;

struct ClientStreamer {
    shared: SharedRef,
}

impl Streamer for ClientStreamer {
    fn stream(&self, req: &llm::Request, emit: &mut dyn FnMut(llm::Event)) -> Result<llm::Message, llm::LlmError> {
        let (cfg, cancel) = {
            let s = self.shared.lock().unwrap();
            (s.cfg.clone(), s.cancel.clone())
        };
        let mut client = cfg.llm_client();
        client.cancel = Some(cancel);
        let mut r = req.clone();
        if r.model.is_empty() {
            r.model = cfg.model.clone();
        }
        r.effort = cfg.effort.clone();
        client.stream(r, emit)
    }
}

struct UiTools {
    tx: Sender<UiMsg>,
    shared: SharedRef,
}

impl UiTools {
    fn cancel(&self) -> Cancel {
        self.shared.lock().unwrap().cancel.clone()
    }
}

impl Tools for UiTools {
    fn call(&self, name: &str, raw_args: &str) -> ToolOutput {
        let (reply_tx, reply_rx) = mpsc::channel();
        if self.tx.send(UiMsg::ToolCall { reply: reply_tx, name: name.to_string(), raw: raw_args.to_string() }).is_err() {
            return ToolOutput { output: "界面已关闭".into(), exit: 1, error: Some("界面已关闭".into()), ..Default::default() };
        }
        let cancel = self.cancel();
        loop {
            if cancel.load(Ordering::Relaxed) {
                return ToolOutput { output: String::new(), exit: -1, cancelled: true, error: Some("cancelled".into()), ..Default::default() };
            }
            match reply_rx.recv_timeout(Duration::from_millis(50)) {
                Ok(r) => return r,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return ToolOutput { output: String::new(), exit: -1, cancelled: true, error: Some("cancelled".into()), ..Default::default() };
                }
            }
        }
    }

    fn read_for_diff(&self, name: &str, fields: &serde_json::Value) -> Result<Option<String>, String> {
        let (reply_tx, reply_rx) = mpsc::channel();
        if self
            .tx
            .send(UiMsg::Preview { reply: reply_tx, name: name.to_string(), fields: fields.clone() })
            .is_err()
        {
            return Err("界面已关闭".into());
        }
        let cancel = self.cancel();
        loop {
            if cancel.load(Ordering::Relaxed) {
                return Err("cancelled".into());
            }
            match reply_rx.recv_timeout(Duration::from_millis(50)) {
                Ok(r) => return r,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => return Err("cancelled".into()),
            }
        }
    }
}

struct UiPrompter {
    tx: Sender<UiMsg>,
    shared: SharedRef,
}

impl Prompter for UiPrompter {
    fn ask(&self, cancel: &Cancel, prompt: &Prompt) -> Answer {
        let (reply_tx, reply_rx) = mpsc::channel();
        if self.tx.send(UiMsg::Ask { reply: reply_tx, prompt: prompt.clone() }).is_err() {
            return Answer::Reject;
        }
        let _ = &self.shared;
        loop {
            if cancel.load(Ordering::Relaxed) {
                return Answer::Cancelled;
            }
            match reply_rx.recv_timeout(Duration::from_millis(50)) {
                Ok(a) => return a,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => return Answer::Reject,
            }
        }
    }
}

/// Review model adapter: uses the session's chat provider with the review instructions from
/// `policy::review` (SSHYard uses a separately configured decision model).
struct LlmReviewer {
    shared: SharedRef,
}

impl Reviewer for LlmReviewer {
    fn review(&self, cancel: &Cancel, input: &ReviewInput) -> Result<(bool, String), String> {
        let cfg = self.shared.lock().unwrap().cfg.clone();
        let mut client = cfg.llm_client();
        client.cancel = Some(cancel.clone());
        let req = llm::Request {
            messages: vec![
                llm::Message::system(policy::ReviewInstructions),
                llm::Message::user(policy::BuildReviewPrompt(input)),
            ],
            model: cfg.model.clone(),
            max_tokens: 1024,
            ..Default::default()
        };
        let mut text = String::new();
        client
            .stream(req, &mut |ev| {
                if !ev.content.is_empty() {
                    text.push_str(&ev.content);
                }
            })
            .map_err(|e| e.to_string())?;
        let (allow, reason, ok) = policy::ParseReview(&text);
        if !ok {
            return Err("review reply could not be parsed".into());
        }
        Ok((allow, reason))
    }
}

fn friendly_error(e: &AgentError) -> String {
    match e {
        AgentError::Llm(llm::LlmError::Api(ae)) => {
            let hint = match ae.status {
                401 | 403 => "（API Key 无效或无权限）",
                429 => "（请求过于频繁）",
                _ => "",
            };
            format!("HTTP {}：{}{}", ae.status, ae.detail(), hint)
        }
        AgentError::Llm(other) => other.to_string(),
        AgentError::Timeout => "请求超时".into(),
        AgentError::Other(m) => m.clone(),
        AgentError::Audit(a) => a.to_string(),
        AgentError::Paused => "已达到工具调用上限".into(),
        AgentError::Cancelled => "已取消".into(),
    }
}

/// Handle to one running agent session thread.
pub struct AiEngine {
    cmd_tx: Option<Sender<WorkerCmd>>,
    ui_rx: Receiver<UiMsg>,
    shared: SharedRef,
    cancel: Cancel,
    _join: Option<std::thread::JoinHandle<()>>,
}

impl AiEngine {
    pub fn start(app_root: &Path, conf_dir: &Path, session_id: String, locked_note: String, cfg: AiConfig) -> Self {
        let cancel: Cancel = Arc::new(AtomicBool::new(false));
        let shared: SharedRef = Arc::new(Mutex::new(Shared {
            cfg: cfg.clone(),
            cancel: cancel.clone(),
            task: String::new(),
            earlier: Vec::new(),
            output: String::new(),
        }));
        let (cmd_tx, cmd_rx) = mpsc::channel::<WorkerCmd>();
        let (ui_tx, ui_rx) = mpsc::channel::<UiMsg>();

        let root_str = app_root.to_string_lossy().to_string();
        let conf = conf_dir.to_path_buf();
        let shared2 = shared.clone();
        let ui_tx2 = ui_tx.clone();
        let join = std::thread::Builder::new().name("notes-ai-agent".into()).spawn(move || {
            let tools: Arc<dyn Tools> = Arc::new(UiTools { tx: ui_tx2.clone(), shared: shared2.clone() });
            let streamer: Arc<dyn Streamer> = Arc::new(ClientStreamer { shared: shared2.clone() });
            let log: Arc<dyn policy::Auditor> = Arc::new(Log::new(&conf));
            let mode_shared = shared2.clone();
            let out_shared = shared2.clone();
            let task_shared = shared2.clone();
            let earlier_shared = shared2.clone();
            let gate_cfg = GateConfig {
                engine: Arc::new(policy::Engine),
                mode: Arc::new(move || {
                    let c = mode_shared.lock().unwrap();
                    policy::Mode::parse(&c.cfg.mode).unwrap_or(policy::Mode::Ask)
                }),
                scope: Scope { root: root_str.clone(), locked_note: locked_note.clone() },
                prompter: Some(Arc::new(UiPrompter { tx: ui_tx2.clone(), shared: shared2.clone() })),
                reviewer: Some(Arc::new(LlmReviewer { shared: shared2.clone() })),
                auditor: Some(log),
                session_id: session_id.clone(),
                pane_id: "ai".into(),
                agent: "builtin".into(),
                host: "notes".into(),
                host_meta: format!("笔记库：{}；会话锁定笔记：{}", root_str, locked_note),
                output: Some(Arc::new(move || out_shared.lock().unwrap().output.clone())),
                task: Some(Arc::new(move || task_shared.lock().unwrap().task.clone())),
                earlier: Some(Arc::new(move || earlier_shared.lock().unwrap().earlier.clone())),
                now: None,
                prompt_timeout: policy::gate::DEFAULT_PROMPT_TIMEOUT,
                review_timeout: policy::gate::DEFAULT_REVIEW_TIMEOUT,
            };
            let gate = Arc::new(Gate::new(gate_cfg));
            let mut session = Session::new(agent::Config {
                model: Some(streamer),
                gate: Some(gate),
                tools,
                redact: cfg.redact,
                max_chars: cfg.max_chars,
                target: agent::Target::Note,
                max_tool_calls: Some(cfg.max_tool_calls),
            });
            while let Ok(cmd) = cmd_rx.recv() {
                match cmd {
                    WorkerCmd::Interrupt => {
                        session.interrupt_turn();
                    }
                    WorkerCmd::Stop => {
                        shared2.lock().unwrap().cancel.store(true, Ordering::SeqCst);
                        session.abandon_pause();
                        let _ = ui_tx2.send(UiMsg::TurnEnd(TurnEnd { cancelled: true, ..Default::default() }));
                    }
                    WorkerCmd::Turn { user, meta } => {
                        {
                            let mut s = shared2.lock().unwrap();
                            s.task = user.clone();
                            s.output = meta.markdown.clone();
                            let hist = session.history();
                            s.earlier = hist
                                .iter()
                                .filter(|m| m.role == "user")
                                .map(|m| m.content.clone())
                                .collect();
                        }
                        if session.paused() {
                            session.abandon_pause();
                        }
                        let cancel = shared2.lock().unwrap().cancel.clone();
                        let mut emit = |ev: AgentEvent| {
                            let _ = ui_tx2.send(UiMsg::Event(ev));
                        };
                        let res = session.turn(&cancel, &user, &meta, &mut emit);
                        let _ = ui_tx2.send(UiMsg::TurnEnd(turn_end(res, &session)));
                    }
                    WorkerCmd::Continue => {
                        let cancel = shared2.lock().unwrap().cancel.clone();
                        let mut emit = |ev: AgentEvent| {
                            let _ = ui_tx2.send(UiMsg::Event(ev));
                        };
                        let res = session.continue_turn(&cancel, &mut emit);
                        let _ = ui_tx2.send(UiMsg::TurnEnd(turn_end(res, &session)));
                    }
                    WorkerCmd::Retry => {
                        let cancel = shared2.lock().unwrap().cancel.clone();
                        let mut emit = |ev: AgentEvent| {
                            let _ = ui_tx2.send(UiMsg::Event(ev));
                        };
                        let res = session.retry(&cancel, &mut emit);
                        let _ = ui_tx2.send(UiMsg::TurnEnd(turn_end(res, &session)));
                    }
                }
            }
        }).ok();

        AiEngine { cmd_tx: Some(cmd_tx), ui_rx, shared, cancel, _join: join }
    }

    /// Store the latest config (used by the streamer and the gate's mode closure).
    pub fn set_cfg(&self, cfg: AiConfig) {
        if let Ok(mut s) = self.shared.lock() {
            s.cfg = cfg;
        }
    }

    pub fn try_recv(&self) -> Option<UiMsg> {
        match self.ui_rx.try_recv() {
            Ok(m) => Some(m),
            Err(TryRecvError::Empty) | Err(TryRecvError::Disconnected) => None,
        }
    }

    pub fn turn(&self, cfg: AiConfig, user: &str, meta: HostMeta) {
        self.set_cfg(cfg);
        self.cancel.store(false, Ordering::SeqCst);
        if let Some(tx) = &self.cmd_tx {
            let _ = tx.send(WorkerCmd::Turn { user: user.to_string(), meta });
        }
    }

    pub fn continue_turn(&self, cfg: AiConfig) {
        self.set_cfg(cfg);
        self.cancel.store(false, Ordering::SeqCst);
        if let Some(tx) = &self.cmd_tx {
            let _ = tx.send(WorkerCmd::Continue);
        }
    }

    pub fn retry(&self, cfg: AiConfig) {
        self.set_cfg(cfg);
        self.cancel.store(false, Ordering::SeqCst);
        if let Some(tx) = &self.cmd_tx {
            let _ = tx.send(WorkerCmd::Retry);
        }
    }

    pub fn interrupt(&self) {
        if let Some(tx) = &self.cmd_tx {
            let _ = tx.send(WorkerCmd::Interrupt);
        }
    }

    pub fn stop(&self) {
        self.cancel.store(true, Ordering::SeqCst);
        if let Some(tx) = &self.cmd_tx {
            let _ = tx.send(WorkerCmd::Stop);
        }
    }
}

impl Drop for AiEngine {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::SeqCst);
        self.cmd_tx.take();
    }
}

fn turn_end(res: Result<(), AgentError>, session: &Session) -> TurnEnd {
    match res {
        Ok(()) => TurnEnd::default(),
        Err(AgentError::Paused) => TurnEnd { paused: true, ..Default::default() },
        Err(AgentError::Cancelled) => TurnEnd { cancelled: true, ..Default::default() },
        Err(e) => TurnEnd { can_retry: session.can_retry(), error: Some(friendly_error(&e)), ..Default::default() },
    }
}
