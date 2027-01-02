//! Port of SSHYard `internal/ai/agent/diff.go`: unified diff for a write preview.

const DIFF_CONTEXT: usize = 3;

/// Unified diff of `old_text` and `new_text` for `path`. A new file (empty old text) is the
/// full new text. Identical text is empty. Unchanged runs are collapsed to `DIFF_CONTEXT` lines
/// around each change.
pub fn unified(path: &str, old_text: &str, new_text: &str) -> String {
    if old_text.is_empty() {
        return new_text.to_string();
    }
    if old_text == new_text {
        return String::new();
    }
    let (a, a_nl) = diff_lines(old_text);
    let (b, b_nl) = diff_lines(new_text);
    let edits = line_diff(&a, &b);
    format_diff(path, &edits, !a_nl, !b_nl)
}

/// Drops the unchanged context lines of a unified diff.
pub fn only_changes(diff: &str) -> String {
    let mut out = String::new();
    for line in diff.split('\n') {
        if line.starts_with(' ') {
            continue;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(line);
    }
    if diff.ends_with('\n') && !out.is_empty() {
        out.push('\n');
    }
    out
}

fn diff_lines(s: &str) -> (Vec<String>, bool) {
    if s.is_empty() {
        return (Vec::new(), true);
    }
    let nl = s.ends_with('\n');
    let body = s.strip_suffix('\n').unwrap_or(s);
    (body.split('\n').map(|x| x.to_string()).collect(), nl)
}

#[derive(Debug, Clone)]
struct DiffEdit {
    op: char, // ' ', '-', '+'
    s: String,
}

/// LCS diff. A file pair whose product of lengths exceeds the bound is one deletion hunk plus
/// one insertion hunk.
fn line_diff(a: &[String], b: &[String]) -> Vec<DiffEdit> {
    const BOUND: usize = 250_000;
    let n = a.len();
    let m = b.len();
    if n.saturating_mul(m) > BOUND {
        let mut out: Vec<DiffEdit> = Vec::new();
        for s in a {
            out.push(DiffEdit { op: '-', s: s.clone() });
        }
        for s in b {
            out.push(DiffEdit { op: '+', s: s.clone() });
        }
        return out;
    }
    let mut dp = vec![vec![0usize; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            dp[i][j] = if a[i] == b[j] {
                dp[i + 1][j + 1] + 1
            } else if dp[i + 1][j] >= dp[i][j + 1] {
                dp[i + 1][j]
            } else {
                dp[i][j + 1]
            };
        }
    }
    let mut out: Vec<DiffEdit> = Vec::new();
    let (mut i, mut j) = (0usize, 0usize);
    while i < n && j < m {
        if a[i] == b[j] {
            out.push(DiffEdit { op: ' ', s: a[i].clone() });
            i += 1;
            j += 1;
            continue;
        }
        if dp[i + 1][j] >= dp[i][j + 1] {
            out.push(DiffEdit { op: '-', s: a[i].clone() });
            i += 1;
            continue;
        }
        out.push(DiffEdit { op: '+', s: b[j].clone() });
        j += 1;
    }
    for s in &a[i..] {
        out.push(DiffEdit { op: '-', s: s.clone() });
    }
    for s in &b[j..] {
        out.push(DiffEdit { op: '+', s: s.clone() });
    }
    out
}

fn format_diff(path: &str, edits: &[DiffEdit], old_missing: bool, new_missing: bool) -> String {
    let mut show = vec![false; edits.len()];
    for (i, e) in edits.iter().enumerate() {
        if e.op == ' ' {
            continue;
        }
        let from = i.saturating_sub(DIFF_CONTEXT);
        let to = (i + DIFF_CONTEXT).min(edits.len().saturating_sub(1));
        for s in show.iter_mut().take(to + 1).skip(from) {
            *s = true;
        }
    }
    let mut out = format!("--- a/{path}\n+++ b/{path}\n");
    let (mut oi, mut ni) = (1usize, 1usize);
    let mut i = 0usize;
    while i < edits.len() {
        if !show[i] {
            if edits[i].op != '+' {
                oi += 1;
            }
            if edits[i].op != '-' {
                ni += 1;
            }
            i += 1;
            continue;
        }
        let start = i;
        let (so, sn) = (oi, ni);
        let (mut oc, mut nc) = (0usize, 0usize);
        while i < edits.len() && show[i] {
            if edits[i].op != '+' {
                oc += 1;
                oi += 1;
            }
            if edits[i].op != '-' {
                nc += 1;
                ni += 1;
            }
            i += 1;
        }
        out.push_str(&format!("@@ -{so},{oc} +{sn},{nc} @@\n"));
        for e in &edits[start..i] {
            out.push(e.op);
            out.push_str(&e.s);
            out.push('\n');
        }
    }
    if old_missing {
        out.push_str("\\ No newline at end of old file\n");
    }
    if new_missing {
        out.push_str("\\ No newline at end of new file\n");
    }
    out
}
