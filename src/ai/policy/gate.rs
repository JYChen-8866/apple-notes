//! Port of SSHYard `internal/ai/policy/gate.go`: grades, decides, asks the reviewer and the
//! user as needed, records "allow similar" grants for its session, and writes the audit record.

use super::engine::{Engine, Mode};
use super::record::{diff_stats, diff_summary, verdict_of, AuditError, AuditRecord, Auditor};
use super::review::{last_lines, trunc_runes, ReviewInput, Reviewer};
use super::{is_cancelled, Action, Answer, Decider, Decision, GateApi, Outcome, Prompt, Prompter, Risk, Scope, Verdict};
use super::Redact;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How long the user has to answer. Silence is a reject.
pub const DEFAULT_PROMPT_TIMEOUT: Duration = Duration::from_secs(5 * 60);
/// How long the review model has. Failure asks the user.
pub const DEFAULT_REVIEW_TIMEOUT: Duration = Duration::from_secs(10);

const REFUSAL_REJECT: &str = "rejected by the user";
const REFUSAL_TIMEOUT: &str = "confirmation timed out; treated as rejected";
const REFUSAL_CANCEL: &str = "cancelled";
const REFUSAL_NO_ASK: &str = "confirmation is unavailable; treated as rejected";

const MAX_REVIEW_TASK: usize = 2000;
const MAX_REVIEW_EARLIER: usize = 4;
const MAX_REVIEW_EARLIER_RUNES: usize = 500;

pub struct GateConfig {
    pub engine: Arc<Engine>,
    /// Current permission mode (read at each decision so a mid-turn change applies).
    pub mode: Arc<dyn Fn() -> Mode + Send + Sync>,
    pub scope: Scope,
    pub prompter: Option<Arc<dyn Prompter>>,
    pub reviewer: Option<Arc<dyn Reviewer>>,
    pub auditor: Option<Arc<dyn Auditor>>,
    pub session_id: String,
    pub pane_id: String,
    pub agent: String,
    pub host: String,
    pub host_meta: String,
    /// Recent untrusted note/editor text the reviewer may see (the gate keeps the last 20 lines).
    pub output: Option<Arc<dyn Fn() -> String + Send + Sync>>,
    /// What the user asked for in the current turn.
    pub task: Option<Arc<dyn Fn() -> String + Send + Sync>>,
    /// The user's previous messages, oldest first.
    pub earlier: Option<Arc<dyn Fn() -> Vec<String> + Send + Sync>>,
    /// Current local time in RFC3339 (used for the audit record and month file).
    pub now: Option<Arc<dyn Fn() -> String + Send + Sync>>,
    pub prompt_timeout: Duration,
    pub review_timeout: Duration,
}

impl Default for GateConfig {
    fn default() -> Self {
        GateConfig {
            engine: Arc::new(Engine),
            mode: Arc::new(|| Mode::Ask),
            scope: Scope::default(),
            prompter: None,
            reviewer: None,
            auditor: None,
            session_id: String::new(),
            pane_id: String::new(),
            agent: "builtin".into(),
            host: String::new(),
            host_meta: String::new(),
            output: None,
            task: None,
            earlier: None,
            now: None,
            prompt_timeout: DEFAULT_PROMPT_TIMEOUT,
            review_timeout: DEFAULT_REVIEW_TIMEOUT,
        }
    }
}

struct Grant {
    cat: String,
    prefix: String,
}

struct PendingRec {
    key: String,
    rec: AuditRecord,
}

pub struct Gate {
    cfg: GateConfig,
    grants: Mutex<Vec<Grant>>,
    pending: Mutex<Vec<PendingRec>>,
}

impl Gate {
    pub fn new(mut cfg: GateConfig) -> Self {
        if cfg.prompt_timeout.is_zero() {
            cfg.prompt_timeout = DEFAULT_PROMPT_TIMEOUT;
        }
        if cfg.review_timeout.is_zero() {
            cfg.review_timeout = DEFAULT_REVIEW_TIMEOUT;
        }
        if cfg.host_meta.is_empty() {
            cfg.host_meta = cfg.host.clone();
        }
        if cfg.now.is_none() {
            cfg.now = Some(Arc::new(|| chrono::Local::now().format("%Y-%m-%dT%H:%M:%S%:z").to_string()));
        }
        Gate { cfg, grants: Mutex::new(Vec::new()), pending: Mutex::new(Vec::new()) }
    }

    fn now(&self) -> String {
        match &self.cfg.now {
            Some(f) => f(),
            None => chrono::Local::now().format("%Y-%m-%dT%H:%M:%S%:z").to_string(),
        }
    }

    fn current_mode(&self) -> Mode {
        let m = (self.cfg.mode)();
        if m.valid() { m } else { Mode::Ask }
    }

    fn authorize_loop(&self, cancel: &super::Cancel, a: &Action, diff: &str) -> Result<Verdict, AuditError> {
        loop {
            match self.authorize_once(cancel, a, diff)? {
                (v, false) => return Ok(v),
                (_, true) => continue,
            }
        }
    }

    /// Decide under the mode it starts with. `again` is set, with nothing recorded, when the
    /// mode changed before the decision was made.
    fn authorize_once(&self, cancel: &super::Cancel, a: &Action, diff: &str) -> Result<(Verdict, bool), AuditError> {
        let mode = self.current_mode();
        let grade = self.cfg.engine.classify(a, &self.cfg.scope);
        let d = self.cfg.engine.decide(mode, grade, self.cfg.reviewer.is_some());
        let mut v = Verdict { decision: Some(d.clone()), ..Default::default() };

        if is_cancelled(cancel) {
            return Ok((self.stop(v, a, diff, Answer::Cancelled, REFUSAL_CANCEL)?, false));
        }

        if d.outcome == Outcome::Review {
            if let Some(reviewer) = &self.cfg.reviewer {
                let input = self.review_input(a, &d, diff);
                let res = self.call_review(cancel, reviewer.clone(), input);
                if is_cancelled(cancel) {
                    return Ok((self.stop(v, a, diff, Answer::Cancelled, REFUSAL_CANCEL)?, false));
                }
                if self.current_mode() != mode {
                    return Ok((Verdict::default(), true));
                }
                match res {
                    Ok((true, reason)) => {
                        if let Some(dec) = v.decision.as_mut() {
                            dec.by = Decider::Reviewer;
                            dec.outcome = Outcome::Allow;
                        }
                        v.run = true;
                        v.review_reason = reason;
                        return Ok((self.commit(v, a, diff)?, false));
                    }
                    Ok((false, reason)) => {
                        v.review_reason = reason;
                        if let Some(dec) = v.decision.as_mut() {
                            dec.outcome = Outcome::Ask;
                        }
                    }
                    Err(reason) => {
                        let reason = if reason.is_empty() { "review failed".to_string() } else { reason };
                        v.review_reason = reason;
                        if let Some(dec) = v.decision.as_mut() {
                            dec.outcome = Outcome::Ask;
                        }
                    }
                }
            }
        }

        if v.decision.as_ref().map(|d| d.outcome == Outcome::Allow).unwrap_or(false) {
            v.run = true;
            return Ok((self.commit(v, a, diff)?, false));
        }

        if self.has_grant(&v, a) {
            v.run = true;
            if let Some(dec) = v.decision.as_mut() {
                dec.by = Decider::User;
                dec.outcome = Outcome::Allow;
            }
            v.answer = Answer::AllowSimilar;
            return Ok((self.commit(v, a, diff)?, false));
        }
        let Some(prompter) = self.cfg.prompter.clone() else {
            return Ok((self.stop(v, a, diff, Answer::Reject, REFUSAL_NO_ASK)?, false));
        };
        let prompt = Prompt {
            action: a.clone(),
            decision: v.decision.clone().unwrap_or_else(|| d.clone()),
            diff: diff.to_string(),
            review_note: v.review_reason.clone(),
        };
        match self.call_prompt(cancel, prompter, prompt) {
            Answer::AllowOnce => {
                v.run = true;
                v.answer = Answer::AllowOnce;
                if let Some(dec) = v.decision.as_mut() {
                    dec.by = Decider::User;
                    dec.outcome = Outcome::Allow;
                }
            }
            Answer::AllowSimilar => {
                v.run = true;
                if let Some(dec) = v.decision.as_mut() {
                    dec.by = Decider::User;
                    dec.outcome = Outcome::Allow;
                }
                let similar = v.similar();
                let risk = v.risk();
                if similar && matches!(risk, Risk::Low | Risk::Medium) {
                    v.answer = Answer::AllowSimilar;
                    self.add_grant(&v);
                } else {
                    v.answer = Answer::AllowOnce;
                }
            }
            Answer::ModeChanged => return Ok((Verdict::default(), true)),
            Answer::TimedOut => return Ok((self.stop(v, a, diff, Answer::TimedOut, REFUSAL_TIMEOUT)?, false)),
            Answer::Cancelled => return Ok((self.stop(v, a, diff, Answer::Cancelled, REFUSAL_CANCEL)?, false)),
            Answer::Reject => return Ok((self.stop(v, a, diff, Answer::Reject, REFUSAL_REJECT)?, false)),
        }
        Ok((self.commit(v, a, diff)?, false))
    }

    fn stop(&self, mut v: Verdict, a: &Action, diff: &str, ans: Answer, refusal: &str) -> Result<Verdict, AuditError> {
        v.run = false;
        v.answer = ans;
        v.refusal = refusal.to_string();
        self.commit(v, a, diff)
    }

    fn call_review(&self, cancel: &super::Cancel, reviewer: Arc<dyn Reviewer>, input: ReviewInput) -> Result<(bool, String), String> {
        let deadline = Instant::now() + self.cfg.review_timeout;
        let (tx, rx) = std::sync::mpsc::channel();
        let c2 = cancel.clone();
        std::thread::spawn(move || {
            let res = reviewer.review(&c2, &input);
            let _ = tx.send(res);
        });
        loop {
            if is_cancelled(cancel) {
                return Err(String::new());
            }
            let now = Instant::now();
            if now >= deadline {
                return Err("review timed out".into());
            }
            let wait = (deadline - now).min(Duration::from_millis(50));
            match rx.recv_timeout(wait) {
                Ok(res) => return res,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return Err("review failed".into()),
            }
        }
    }

    fn call_prompt(&self, cancel: &super::Cancel, prompter: Arc<dyn Prompter>, prompt: Prompt) -> Answer {
        let deadline = Instant::now() + self.cfg.prompt_timeout;
        let (tx, rx) = std::sync::mpsc::channel();
        let c2 = cancel.clone();
        std::thread::spawn(move || {
            let ans = prompter.ask(&c2, &prompt);
            let _ = tx.send(ans);
        });
        loop {
            if is_cancelled(cancel) {
                return Answer::Cancelled;
            }
            let now = Instant::now();
            if now >= deadline {
                return Answer::TimedOut;
            }
            let wait = (deadline - now).min(Duration::from_millis(50));
            match rx.recv_timeout(wait) {
                Ok(ans) => return ans,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return Answer::Reject,
            }
        }
    }

    fn review_input(&self, a: &Action, d: &Decision, diff: &str) -> ReviewInput {
        let out = self.cfg.output.as_ref().map(|f| last_lines(&f(), 20)).unwrap_or_default();
        let task = self.cfg.task.as_ref().map(|f| f()).unwrap_or_default();
        let mut earlier = Vec::new();
        if let Some(f) = &self.cfg.earlier {
            let mut all = f();
            if all.len() > MAX_REVIEW_EARLIER {
                all = all[all.len() - MAX_REVIEW_EARLIER..].to_vec();
            }
            for m in all {
                earlier.push(Redact(&trunc_runes(&m, MAX_REVIEW_EARLIER_RUNES)));
            }
        }
        ReviewInput {
            task: Redact(&trunc_runes(&task, MAX_REVIEW_TASK)),
            earlier,
            category: d.grade.category.clone(),
            risk: d.grade.risk,
            why: Redact(&d.grade.why),
            where_: a.where_,
            dir: String::new(),
            command: String::new(),
            path: Redact(&a.path),
            diff_sum: diff_summary(diff),
            host_meta: Redact(&self.cfg.host_meta),
            reason: Redact(&a.reason),
            output: Redact(&out),
        }
    }

    fn commit(&self, mut v: Verdict, a: &Action, diff: &str) -> Result<Verdict, AuditError> {
        let rec = self.build(&v, a, diff);
        if v.run {
            // Open the very file Done appends to, so an unusable log refuses the run instead
            // of losing its record afterwards.
            if let Some(p) = self.prepare(&rec.time) {
                let ae = AuditError::new_before(p);
                v.run = false;
                v.refusal = ae.to_string();
                return Err(ae);
            }
            self.push(a, rec);
            return Ok(v);
        }
        if let Some(w) = self.write(rec) {
            let ae = AuditError::new_before(w);
            v.refusal = ae.to_string();
            return Err(ae);
        }
        Ok(v)
    }

    fn prepare(&self, at: &str) -> Option<String> {
        let auditor = self.cfg.auditor.as_ref()?;
        auditor.prepare(at).err()
    }

    fn write(&self, rec: AuditRecord) -> Option<String> {
        let auditor = self.cfg.auditor.as_ref()?;
        auditor.record(rec).err()
    }

    fn build(&self, v: &Verdict, a: &Action, diff: &str) -> AuditRecord {
        let (verdict, decider) = verdict_of(v);
        let (hash, lines) = diff_stats(diff);
        let cmd = if a.path.trim().is_empty() {
            Redact(&a.tool)
        } else {
            Redact(&a.path)
        };
        AuditRecord {
            time: self.now(),
            session_id: self.cfg.session_id.clone(),
            pane_id: self.cfg.pane_id.clone(),
            agent: self.cfg.agent.clone(),
            host: self.cfg.host.clone(),
            mode: v.mode().as_str().to_string(),
            r#where: a.where_.as_str().to_string(),
            category: v.category(),
            risk: v.risk().as_str().to_string(),
            command: cmd,
            diff_hash: hash,
            diff_lines: lines,
            verdict,
            decider,
            review_reason: Redact(&v.review_reason),
            exit_code: None,
            duration_ms: 0,
            output_bytes: 0,
        }
    }

    fn has_grant(&self, v: &Verdict, a: &Action) -> bool {
        let risk = v.risk();
        if !v.similar() || matches!(risk, Risk::High | Risk::Critical | Risk::Unknown) {
            return false;
        }
        if !matches!(risk, Risk::Low | Risk::Medium) {
            return false;
        }
        let cat = v.category();
        let prefix = v.prefix();
        let grants = self.grants.lock().unwrap();
        grants.iter().any(|g| g.cat == cat && grant_covers(&g.prefix, &prefix, &a.path))
    }

    fn add_grant(&self, v: &Verdict) {
        let prefix = v.prefix();
        if prefix.is_empty() {
            return;
        }
        self.grants.lock().unwrap().push(Grant { cat: v.category(), prefix });
    }

    fn push(&self, a: &Action, rec: AuditRecord) {
        self.pending.lock().unwrap().push(PendingRec { key: action_key(a), rec });
    }

    fn pop(&self, a: &Action) -> Option<AuditRecord> {
        let key = action_key(a);
        let mut pending = self.pending.lock().unwrap();
        let pos = pending.iter().position(|p| p.key == key)?;
        Some(pending.remove(pos).rec)
    }
}

fn grant_covers(grant_prefix: &str, grade_prefix: &str, path: &str) -> bool {
    if grant_prefix.is_empty() {
        return false;
    }
    if grant_prefix == grade_prefix {
        return true;
    }
    under_dir(grant_prefix, path) || under_dir(grant_prefix, grade_prefix)
}

fn under_dir(root: &str, target: &str) -> bool {
    let root = root.replace('\\', "/");
    let root = root.trim_end_matches('/');
    let target = target.replace('\\', "/");
    if root.is_empty() || target.is_empty() || root == target {
        return false;
    }
    target.starts_with(&format!("{root}/"))
}

fn action_key(a: &Action) -> String {
    format!("{}\0{}\0{}", a.where_.as_str(), a.tool, a.path)
}

impl GateApi for Gate {
    fn authorize(&self, cancel: &super::Cancel, action: &Action, diff: &str) -> Result<Verdict, AuditError> {
        self.authorize_loop(cancel, action, diff)
    }

    fn done(&self, action: &Action, v: &Verdict, exit: i32, dur_ms: i64, out_bytes: i64) -> Result<(), AuditError> {
        let mut rec = match self.pop(action) {
            Some(r) => r,
            None => self.build(v, action, ""),
        };
        rec.exit_code = Some(exit);
        rec.duration_ms = dur_ms;
        rec.output_bytes = out_bytes;
        // exit < 0 is the cancel/timeout sentinel; the allow-time verdict would hide it.
        if exit < 0 {
            rec.verdict = "cancelled".into();
        }
        if let Some(w) = self.write(rec) {
            return Err(AuditError::new_after(w));
        }
        Ok(())
    }
}
