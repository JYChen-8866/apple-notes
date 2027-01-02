//! Port of SSHYard `internal/ai/policy/engine.go` (mode table, risk ranking) adapted to the
//! notes tool set (`rules.rs`).

use super::{Action, Decider, Decision, Grade, Outcome, Risk, Scope};

/// Mode is a permission mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    /// 询问 (default).
    #[default]
    Ask,
    /// 自动审核.
    Review,
    /// 完全允许.
    Full,
}

impl Mode {
    pub fn valid(&self) -> bool {
        true
    }
    pub fn as_str(&self) -> &'static str {
        match self {
            Mode::Ask => "ask",
            Mode::Review => "review",
            Mode::Full => "full",
        }
    }
    pub fn parse(s: &str) -> Option<Mode> {
        match s.trim().to_ascii_lowercase().as_str() {
            "ask" => Some(Mode::Ask),
            "review" => Some(Mode::Review),
            "full" => Some(Mode::Full),
            _ => None,
        }
    }
}

/// Resolve picks the effective mode: pane (this session only) over host over global. Invalid or
/// empty levels are skipped; with nothing valid the answer is `Mode::Ask`.
pub fn resolve(global: Option<Mode>, host: Option<Mode>, pane: Option<Mode>) -> Mode {
    for m in [pane, host, global].into_iter().flatten() {
        return m;
    }
    Mode::Ask
}

/// Rank orders risks for "highest wins": Critical > Unknown > High > Medium > Low > ReadOnly.
/// The `Risk` iota is not this order (Unknown is declared last so a zero `Grade` is read-only).
pub fn rank(r: Risk) -> i32 {
    match r {
        Risk::ReadOnly => 0,
        Risk::Low => 1,
        Risk::Medium => 2,
        Risk::High => 3,
        Risk::Unknown => 4,
        Risk::Critical => 5,
    }
}

pub struct Engine;

impl Default for Engine {
    fn default() -> Self {
        Engine
    }
}

impl Engine {
    pub fn classify(&self, a: &Action, scope: &Scope) -> Grade {
        super::rules::classify(a, scope)
    }

    /// Applies the mode table.
    ///
    /// - `ModeAsk` auto-runs only ReadOnly. Every other risk asks. File writes (Diff) do not
    ///   offer "allow similar" in `ModeAsk`, so the diff is shown every time.
    /// - `ModeReview` auto-runs ReadOnly and sends every other grade except Critical to a
    ///   configured reviewer; Critical always asks the user. Without a reviewer, ReadOnly and
    ///   Low auto-run and all other grades ask the user.
    /// - `ModeFull` auto-runs every grade, Unknown included; Critical and Unknown still set Red
    ///   and never offer Similar.
    pub fn decide(&self, mode: Mode, g: Grade, reviewer_configured: bool) -> Decision {
        let mut d = Decision {
            red: g.risk == Risk::Critical,
            diff: g.category == "write" || g.category == "low-write",
            by: Decider::Rule,
            outcome: Outcome::Ask,
            similar: false,
            mode,
            grade: g,
        };
        match mode {
            Mode::Full => {
                d.outcome = Outcome::Allow;
                d.by = Decider::Full;
                if d.grade.risk == Risk::Unknown {
                    d.red = true;
                }
            }
            Mode::Review => {
                if d.grade.risk == Risk::ReadOnly || (!reviewer_configured && d.grade.risk == Risk::Low) {
                    d.outcome = Outcome::Allow;
                } else if reviewer_configured && d.grade.risk != Risk::Critical {
                    d.outcome = Outcome::Review;
                }
            }
            Mode::Ask => {
                if d.grade.risk == Risk::ReadOnly {
                    d.outcome = Outcome::Allow;
                }
            }
        }
        if matches!(d.outcome, Outcome::Ask | Outcome::Review) && matches!(d.grade.risk, Risk::Low | Risk::Medium) {
            d.similar = true;
        }
        if mode == Mode::Ask && d.diff {
            d.similar = false;
        }
        d
    }
}
