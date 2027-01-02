//! Port of SSHYard `internal/ai/policy` adapted to a Markdown notes app: the policy package
//! grades what an AI agent wants to do by risk and decides, under the session's permission
//! mode, whether the app runs it, asks the user, or asks the review model. The app is the final
//! judge; nothing the agent says (its reason, its own approval settings) changes a decision.
//!
//! Adaptation notes: SSHYard grades SSH shell commands, remote file tools and terminal typing
//! (its `shell.go` / `rules.go` / `paths.go` / `readonly.go` / `awk.go`). The notes assistant
//! has no shell; its tools are note reading and note writing, so `rules.rs` classifies those
//! tools instead. Everything else — modes, risk ranking, the gate (review, prompt, grants,
//! audit), redaction and the review-model protocol — follows SSHYard.

pub mod engine;
pub mod gate;
pub mod record;
pub mod redact;
pub mod review;
pub mod rules;

pub use engine::{rank, Engine, Mode};
pub use gate::{Gate, GateConfig};
pub use record::{audit_notice, AuditError, AuditRecord, Auditor};
pub use redact::{Redact, RedactJSON};
pub use review::{BuildReviewPrompt, ParseReview, ReviewInput, ReviewInstructions, Reviewer};

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// Cooperative cancellation flag (Go's context in SSHYard).
pub type Cancel = Arc<AtomicBool>;

pub fn is_cancelled(cancel: &Cancel) -> bool {
    cancel.load(Ordering::Relaxed)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Where {
    /// A note / the notes library (the notes app's only target).
    #[default]
    Note,
}

impl Where {
    pub fn as_str(&self) -> &'static str {
        match self {
            Where::Note => "note",
        }
    }
}

/// Risk is an action's risk grade, ordered from least to most dangerous; `Unknown` (cannot be
/// graded) is treated at least like `High`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub enum Risk {
    #[default]
    ReadOnly,
    Low,
    Medium,
    High,
    Critical,
    Unknown,
}

impl Risk {
    pub fn as_str(&self) -> &'static str {
        match self {
            Risk::ReadOnly => "readonly",
            Risk::Low => "low",
            Risk::Medium => "medium",
            Risk::High => "high",
            Risk::Critical => "critical",
            Risk::Unknown => "unknown",
        }
    }
}

/// Action is one thing the agent asked to do. All of it is untrusted input.
#[derive(Debug, Clone, Default)]
pub struct Action {
    pub where_: Where,
    /// The tool name (notes-adapted: get_context, read_note, replace_selection, create_note…).
    pub tool: String,
    /// Extra detail, e.g. the target note id or folder (mirrors Go's Command/Path fields).
    pub path: String,
    pub reason: String,
}

/// What the grading needs to know about the session's notes library.
#[derive(Debug, Clone, Default)]
pub struct Scope {
    /// Notes library root, for path checks.
    pub root: String,
    /// Notes that the session is allowed to write in (locked session note id; empty = any).
    pub locked_note: String,
}

/// Grade is the result of classifying an action.
#[derive(Debug, Clone, Default)]
pub struct Grade {
    pub category: String,
    pub risk: Risk,
    /// The tool/prefix that "allow similar this session" matches on.
    pub prefix: String,
    /// Short machine reason, e.g. "notes write", for the timeline and audit.
    pub why: String,
}

/// Outcome is what happens next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Run without asking.
    Allow,
    /// Ask the user.
    Ask,
    /// Ask the review model; anything but a clean "allow" becomes Ask.
    Review,
}

/// Decider is who made the final call (audit field 裁决人).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decider {
    Rule,
    Reviewer,
    User,
    Full,
}

impl Decider {
    pub fn as_str(&self) -> &'static str {
        match self {
            Decider::Rule => "rule",
            Decider::Reviewer => "reviewer",
            Decider::User => "user",
            Decider::Full => "full",
        }
    }
}

/// Decision is a grade plus what the mode says to do with it.
#[derive(Debug, Clone)]
pub struct Decision {
    pub grade: Grade,
    pub mode: Mode,
    pub outcome: Outcome,
    pub by: Decider,
    /// The confirmation may offer "allow similar this session" (never for High/Critical/Unknown).
    pub similar: bool,
    /// A write: show the diff (new file: full text) before asking.
    pub diff: bool,
    /// `RiskCritical`: red warning in the dialog / timeline.
    pub red: bool,
}

/// Answer is the user's (or the system's) reply to a confirmation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Answer {
    /// Also the default focus.
    #[default]
    Reject,
    AllowOnce,
    AllowSimilar,
    TimedOut,
    Cancelled,
    ModeChanged,
}

/// Prompt is what the confirmation dialog shows.
#[derive(Debug, Clone)]
pub struct Prompt {
    pub action: Action,
    pub decision: Decision,
    pub diff: String,
    pub review_note: String,
}

/// Prompter asks the user. It must return when cancelled, and may return `ModeChanged` once
/// the session's mode is not `Prompt.decision.mode`.
pub trait Prompter: Send + Sync {
    fn ask(&self, cancel: &Cancel, prompt: &Prompt) -> Answer;
}

/// Verdict is the gate's final answer for one action.
#[derive(Debug, Clone, Default)]
pub struct Verdict {
    pub decision: Option<Decision>,
    /// Execute the action.
    pub run: bool,
    pub answer: Answer,
    pub review_reason: String,
    /// When `!run`: the reason sent back to the agent as the tool result.
    pub refusal: String,
}

impl Verdict {
    pub fn mode(&self) -> Mode {
        self.decision.as_ref().map(|d| d.mode).unwrap_or(Mode::Ask)
    }
    pub fn category(&self) -> String {
        self.decision.as_ref().map(|d| d.grade.category.clone()).unwrap_or_default()
    }
    pub fn risk(&self) -> Risk {
        self.decision.as_ref().map(|d| d.grade.risk).unwrap_or(Risk::Unknown)
    }
    pub fn prefix(&self) -> String {
        self.decision.as_ref().map(|d| d.grade.prefix.clone()).unwrap_or_default()
    }
    pub fn similar(&self) -> bool {
        self.decision.as_ref().map(|d| d.similar).unwrap_or(false)
    }
    pub fn by(&self) -> Decider {
        self.decision.as_ref().map(|d| d.by).unwrap_or(Decider::Rule)
    }
}

/// Gate grades, decides, asks the reviewer and the user as needed, records "allow similar"
/// grants for its session, and writes the audit record. One Gate per AI session.
pub trait GateApi: Send + Sync {
    fn authorize(&self, cancel: &Cancel, action: &Action, diff: &str) -> Result<Verdict, AuditError>;
    /// Records the result of an action that ran (audit: exit code, duration, output bytes).
    fn done(&self, action: &Action, verdict: &Verdict, exit: i32, dur_ms: i64, out_bytes: i64) -> Result<(), AuditError>;
}
