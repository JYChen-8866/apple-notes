//! Port of SSHYard `internal/ai/policy/record.go`: one JSONL audit record, diff statistics and
//! the audit error type carried by the gate.

use serde::{Deserialize, Serialize};
use std::fmt;

/// One JSONL audit line. File contents, command output and secrets are never fields here.
/// `exit_code` is None when the action did not run.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct AuditRecord {
    pub time: String,
    pub session_id: String,
    pub pane_id: String,
    pub agent: String,
    pub host: String,
    pub mode: String,
    pub r#where: String,
    pub category: String,
    pub risk: String,
    pub command: String,
    pub diff_hash: String,
    pub diff_lines: DiffLines,
    pub verdict: String,
    pub decider: String,
    pub review_reason: String,
    pub exit_code: Option<i32>,
    pub duration_ms: i64,
    pub output_bytes: i64,
}

/// Counts added and removed lines in a unified diff. The diff text itself is not stored.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct DiffLines {
    pub added: i64,
    pub removed: i64,
}

/// Appends one record. A missing auditor skips the log. Implementations must be safe for
/// concurrent use.
pub trait Auditor: Send + Sync {
    fn record(&self, rec: AuditRecord) -> Result<(), String>;
    /// Open the month file for `at` (RFC3339) for appending before an action runs. A log that
    /// cannot be written refuses the run rather than losing its record afterwards.
    fn prepare(&self, _at: &str) -> Result<(), String> {
        Ok(())
    }
}

/// Optional: the gate calls `prepare` with the record's time before it runs an action, and
/// refuses to run when the file that record goes to cannot be opened for writing.
pub trait AuditPreparer {
    fn prepare(&self, time: &str) -> Result<(), String>;
}

/// A failed audit write. `ran` is false when the log was not usable before the action (which
/// then did not run); true when the action already ran and only its record was lost.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditError {
    pub ran: bool,
    pub err: String,
}

const REFUSAL_AUDIT: &str = "audit log is unavailable";

impl AuditError {
    pub fn new_before(err: impl Into<String>) -> Self {
        AuditError { ran: false, err: err.into() }
    }
    pub fn new_after(err: impl Into<String>) -> Self {
        AuditError { ran: true, err: err.into() }
    }
    /// The cause without the local file path.
    pub fn reason(&self) -> String {
        self.err.clone()
    }
}

impl fmt::Display for AuditError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.ran {
            write!(f, "the action ran, but its audit record could not be saved: {}; do not run it again", self.reason())
        } else {
            write!(f, "{REFUSAL_AUDIT}; the action was not run: {}", self.reason())
        }
    }
}

impl std::error::Error for AuditError {}

/// The code the timeline shows for an audit failure: `audit-unavailable:<reason>` before a run,
/// `audit-failed:<reason>` after one.
pub fn audit_notice(err: &AuditError) -> String {
    if err.ran {
        format!("audit-failed:{}", err.reason())
    } else {
        format!("audit-unavailable:{}", err.reason())
    }
}

/// Extract an audit notice from a gate error, when it is one.
pub fn audit_notice_opt(err: &str) -> bool {
    err.starts_with("audit-")
}

pub fn diff_stats(diff: &str) -> (String, DiffLines) {
    if diff.is_empty() {
        return (String::new(), DiffLines::default());
    }
    let hash = notes_sync::crypto::sha256_hex(diff.as_bytes());
    let mut lines = DiffLines::default();
    for line in diff.split('\n') {
        if line.starts_with("+++") || line.starts_with("---") {
            continue;
        }
        if line.starts_with('+') {
            lines.added += 1;
        } else if line.starts_with('-') {
            lines.removed += 1;
        }
    }
    (hash, lines)
}

pub fn diff_summary(diff: &str) -> String {
    if diff.is_empty() {
        return String::new();
    }
    let (hash, lines) = diff_stats(diff);
    format!("added {}, removed {}, sha256 {}", lines.added, lines.removed, hash)
}

/// `(verdict, decider)` audit tokens for a verdict.
pub fn verdict_of(v: &super::Verdict) -> (String, String) {
    if v.run {
        match v.by() {
            super::Decider::Reviewer => ("reviewer-allow".into(), "reviewer".into()),
            super::Decider::User => ("user-allow".into(), "user".into()),
            super::Decider::Full => ("full".into(), "full".into()),
            super::Decider::Rule => ("auto".into(), "rule".into()),
        }
    } else {
        match v.answer {
            super::Answer::TimedOut => ("timeout".into(), "user".into()),
            super::Answer::Cancelled => ("cancelled".into(), "user".into()),
            _ => ("reject".into(), "user".into()),
        }
    }
}
