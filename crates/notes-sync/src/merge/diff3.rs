//! Three-way token merge with deterministic, content-hash conflict resolution (spec §7.4).

use crate::crypto::sha256_hex;
use crate::merge::tokens::{tokenize_words, TokKind};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Edit {
    pub start: usize,
    pub end: usize,
    pub replacement: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MergeTokens {
    pub tokens: Vec<String>,
    pub conflicts: usize,
    pub lost_local: bool,
    pub lost_remote: bool,
}

pub fn diff_edits(base: &[&str], side: &[&str]) -> Vec<Edit> {
    let mut edits = Vec::new();
    for op in similar::capture_diff_slices(similar::Algorithm::Myers, base, side) {
        match op {
            similar::DiffOp::Equal { .. } => {}
            similar::DiffOp::Delete { old_index, old_len, .. } => edits.push(Edit {
                start: old_index,
                end: old_index + old_len,
                replacement: Vec::new(),
            }),
            similar::DiffOp::Insert { old_index, new_index, new_len } => edits.push(Edit {
                start: old_index,
                end: old_index,
                replacement: side[new_index..new_index + new_len].iter().map(|s| s.to_string()).collect(),
            }),
            similar::DiffOp::Replace { old_index, old_len, new_index, new_len } => edits.push(Edit {
                start: old_index,
                end: old_index + old_len,
                replacement: side[new_index..new_index + new_len].iter().map(|s| s.to_string()).collect(),
            }),
        }
    }
    // Inserts (end == start) sort before non-empty edits at the same start.
    edits.sort_by(|a, b| (a.start, a.end).cmp(&(b.start, b.end)));
    edits
}

fn zero(e: &Edit) -> bool {
    e.start == e.end
}

/// Does a zero-width insert (if `e`) or non-empty edit belong to the hunk [hs, he)?
/// Zero-width inserts interact with both boundaries of hunk edits (a `p == s` or `p == e`
/// insert conflicts with the edit: merging them independently is not idempotent under
/// re-diffing). Non-empty edits interact only when they strictly overlap.
fn in_hunk(e: &Edit, hs: usize, he: usize) -> bool {
    if zero(e) {
        e.start >= hs && e.start <= he
    } else {
        e.start < he && e.end > hs
    }
}

fn apply_hunk(base: &[&str], hs: usize, he: usize, edits: &[Edit], idxs: &[usize]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut pos = hs;
    for &k in idxs {
        let e = &edits[k];
        if e.start > pos {
            let upto = e.start.min(he);
            for t in &base[pos..upto] {
                out.push(t.to_string());
            }
            pos = pos.max(upto);
        }
        out.extend(e.replacement.iter().cloned());
        if e.end > pos {
            pos = e.end;
        }
    }
    if pos < he {
        for t in &base[pos..he] {
            out.push(t.to_string());
        }
    }
    out
}

/// True for token kinds that hold free prose where two concurrent edits at the same spot can
/// both be kept (concatenated in a deterministic order) without corrupting a machine-read
/// structure. Front matter, code and table rows stay strict LWW.
fn kind_allows_union(k: TokKind) -> bool {
    matches!(k, TokKind::Sentence | TokKind::ListItem | TokKind::Blank | TokKind::Other)
}

/// Gaps (insert positions `0..=base.len()`) that lie strictly inside a structural token run
/// (front matter, a fenced code block, or a table): an insertion there must not be unioned.
fn structural_gaps(base_kinds: Option<&[TokKind]>, base_len: usize) -> Vec<bool> {
    let mut gaps = vec![false; base_len + 1];
    let Some(kinds) = base_kinds else { return gaps };
    let mut i = 0;
    while i < kinds.len() {
        let k = kinds[i];
        if matches!(k, TokKind::FmKey | TokKind::CodeLine | TokKind::TableRow) {
            let start = i;
            while i < kinds.len() && kinds[i] == k {
                i += 1;
            }
            for gap in gaps.iter_mut().take(i).skip(start + 1) {
                *gap = true;
            }
        } else {
            i += 1;
        }
    }
    gaps
}

/// Longest common prefix (in chars) of three strings.
fn common_prefix3(a: &[char], b: &[char], c: &[char]) -> usize {
    let n = a.len().min(b.len()).min(c.len());
    let mut i = 0;
    while i < n && a[i] == b[i] && b[i] == c[i] {
        i += 1;
    }
    i
}

/// Longest common suffix (in chars) of three strings, at most `max`.
fn common_suffix3(a: &[char], b: &[char], c: &[char], max: usize) -> usize {
    let n = a.len().min(b.len()).min(c.len()).min(max);
    let mut i = 0;
    while i < n && a[a.len() - 1 - i] == b[b.len() - 1 - i] && b[b.len() - 1 - i] == c[c.len() - 1 - i] {
        i += 1;
    }
    i
}

fn chars(s: &str) -> Vec<char> {
    s.chars().collect()
}

fn slice_str(c: &[char]) -> String {
    c.iter().collect()
}

/// Resolve two different proposals (`local`, `remote`) for the same base range `base`
/// (the base text of the hunk; empty for a pure insertion point).
///
/// - Prose (`allow_union`): concurrent typing is never thrown away. Prefix/suffix shared by
///   base and both proposals are factored out first; then an unchanged side yields to the
///   edited one, a proposal that already contains the other is recognized as the same edit
///   seen again through a merged remote (which keeps the merge convergent), and two distinct
///   edits are both kept, ordered by content hash so every replica agrees.
/// - Structural content (front matter / code / tables) and LWW fallbacks: exactly one
///   proposal wins deterministically and is reported as a loser (kept in the note's history).
///
/// Returns `(text, lost_local, lost_remote)`.
fn resolve_hunk(base: &str, local: &str, remote: &str, allow_union: bool) -> (String, bool, bool) {
    if local == remote {
        return (local.to_string(), false, false);
    }
    if !allow_union {
        if sha256_hex(local.as_bytes()) >= sha256_hex(remote.as_bytes()) {
            return (local.to_string(), false, true);
        }
        return (remote.to_string(), true, false);
    }
    let bc = chars(base);
    let lc = chars(local);
    let rc = chars(remote);
    let plen = common_prefix3(&bc, &lc, &rc);
    let slen = common_suffix3(&bc, &lc, &rc, bc.len().min(lc.len()).min(rc.len()) - plen);
    let prefix = slice_str(&lc[..plen]);
    let suffix = slice_str(&lc[lc.len() - slen..]);
    let bm = slice_str(&bc[plen..bc.len() - slen]);
    let lm = slice_str(&lc[plen..lc.len() - slen]);
    let rm = slice_str(&rc[plen..rc.len() - slen]);

    let mid = if lm == rm {
        lm
    } else if lm.is_empty() {
        // Local deleted the middle / removed nothing; an edit on the other side wins.
        rm
    } else if rm.is_empty() {
        lm
    } else if lm == bm {
        // Local left the middle untouched: take the remote edit.
        rm
    } else if rm == bm {
        lm
    } else {
        // Both changed the middle. `base_extra` containment: one proposal carries an
        // unchanged piece of the base (prefix or suffix) that the other one removed/folded
        // into its edit — the side without the extra has the newer intent.
        let lmc = chars(&lm);
        let rmc = chars(&rm);
        let bmc = chars(&bm);
        let starts = |a: &[char], b: &[char]| a.len() >= b.len() && a[..b.len()] == *b;
        let ends = |a: &[char], b: &[char]| a.len() >= b.len() && a[a.len() - b.len()..] == *b;
        let mut picked: Option<String> = None;
        if lmc.len() > rmc.len() {
            if starts(&lmc, &rmc) {
                let extra = &lmc[rmc.len()..];
                if ends(&bmc, extra) {
                    picked = Some(rm.clone());
                } else {
                    picked = Some(lm.clone());
                }
            } else if ends(&lmc, &rmc) {
                let extra = &lmc[..lmc.len() - rmc.len()];
                if starts(&bmc, extra) {
                    picked = Some(rm.clone());
                } else {
                    picked = Some(lm.clone());
                }
            }
        } else if rmc.len() > lmc.len() {
            if starts(&rmc, &lmc) {
                let extra = &rmc[lmc.len()..];
                if ends(&bmc, extra) {
                    picked = Some(lm.clone());
                } else {
                    picked = Some(rm.clone());
                }
            } else if ends(&rmc, &lmc) {
                let extra = &rmc[..rmc.len() - lmc.len()];
                if starts(&bmc, extra) {
                    picked = Some(lm.clone());
                } else {
                    picked = Some(rm.clone());
                }
            }
        }
        match picked {
            Some(p) => p,
            None => {
                // Keep line structure coherent: if one side starts a new line (its insert begins
                // with "\n") and the other stays inline at this point, the inline text belongs to
                // the current line and comes first; otherwise hash order would drop the newline
                // in the middle and push the inline text onto the following line.
                let l_nl = lm.starts_with('\n');
                let r_nl = rm.starts_with('\n');
                if l_nl != r_nl {
                    if r_nl { format!("{lm}{rm}") } else { format!("{rm}{lm}") }
                } else if sha256_hex(lm.as_bytes()) <= sha256_hex(rm.as_bytes()) {
                    format!("{lm}{rm}")
                } else {
                    format!("{rm}{lm}")
                }
            }
        }
    };
    (format!("{prefix}{mid}{suffix}"), false, false)
}

pub fn merge_tokens(
    base: &[&str],
    local: &[&str],
    remote: &[&str],
    base_kinds: Option<&[TokKind]>,
) -> MergeTokens {
    merge_tokens_depth(base, local, remote, base_kinds, 0, true)
}

fn merge_tokens_depth(
    base: &[&str],
    local: &[&str],
    remote: &[&str],
    base_kinds: Option<&[TokKind]>,
    depth: u8,
    allow_union: bool,
) -> MergeTokens {
    let le = diff_edits(base, local);
    let re = diff_edits(base, remote);
    let struct_gaps = if depth == 0 { structural_gaps(base_kinds, base.len()) } else { Vec::new() };

    let mut out: Vec<String> = Vec::new();
    let mut li = 0usize;
    let mut ri = 0usize;
    let mut i = 0usize;
    let mut conflicts = 0usize;
    let mut lost_local = false;
    let mut lost_remote = false;

    while li < le.len() || ri < re.len() {
        let p = match (
            le.get(li).map(|e| e.start),
            re.get(ri).map(|e| e.start),
        ) {
            (Some(a), Some(b)) => a.min(b),
            (Some(a), None) => a,
            (None, Some(b)) => b,
            (None, None) => break,
        };
        debug_assert!(p >= i, "edit start {p} behind cursor {i}");
        if p > i {
            for t in &base[i..p] {
                out.push(t.to_string());
            }
            i = p;
        }

        let l_nonempty = li < le.len() && le[li].start == p && le[li].end > p;
        let r_nonempty = ri < re.len() && re[ri].start == p && re[ri].end > p;

        if !l_nonempty && !r_nonempty {
            // Standalone zero-width edits at p: no non-empty edit starts here on either side.
            let mut l_ins = String::new();
            let mut has_l = false;
            while li < le.len() && le[li].start == p && le[li].end == p {
                has_l = true;
                for t in &le[li].replacement {
                    l_ins.push_str(t);
                }
                li += 1;
            }
            let mut r_ins = String::new();
            let mut has_r = false;
            while ri < re.len() && re[ri].start == p && re[ri].end == p {
                has_r = true;
                for t in &re[ri].replacement {
                    r_ins.push_str(t);
                }
                ri += 1;
            }
            match (has_l, has_r) {
                (true, false) => {
                    if !l_ins.is_empty() {
                        out.push(l_ins);
                    }
                }
                (false, true) => {
                    if !r_ins.is_empty() {
                        out.push(r_ins);
                    }
                }
                (true, true) => {
                    let gap_union = if depth == 0 {
                        allow_union && !struct_gaps.get(p).copied().unwrap_or(false)
                    } else {
                        allow_union
                    };
                    let (text, l_lost, r_lost) = resolve_hunk("", &l_ins, &r_ins, gap_union);
                    if !text.is_empty() {
                        out.push(text);
                    }
                    if l_lost {
                        lost_local = true;
                        conflicts += 1;
                    }
                    if r_lost {
                        lost_remote = true;
                        conflicts += 1;
                    }
                }
                _ => {}
            }
            continue;
        }

        // Conflict-capable hunk starting at hs = p.
        let hs = p;
        let mut he = p;
        {
            let mut k = li;
            while k < le.len() && le[k].start == p {
                he = he.max(le[k].end);
                k += 1;
            }
            let mut k = ri;
            while k < re.len() && re[k].start == p {
                he = he.max(re[k].end);
                k += 1;
            }
        }
        loop {
            let old_he = he;
            for e in &le[li..] {
                if e.start > he {
                    break;
                }
                if !zero(e) && in_hunk(e, hs, he) {
                    he = he.max(e.end);
                }
            }
            for e in &re[ri..] {
                if e.start > he {
                    break;
                }
                if !zero(e) && in_hunk(e, hs, he) {
                    he = he.max(e.end);
                }
            }
            if he == old_he {
                break;
            }
        }
        let mut l_idx = Vec::new();
        {
            let mut k = li;
            while k < le.len() && le[k].start <= he {
                if in_hunk(&le[k], hs, he) {
                    l_idx.push(k);
                }
                k += 1;
            }
        }
        let mut r_idx = Vec::new();
        {
            let mut k = ri;
            while k < re.len() && re[k].start <= he {
                if in_hunk(&re[k], hs, he) {
                    r_idx.push(k);
                }
                k += 1;
            }
        }
        let p_local = apply_hunk(base, hs, he, &le, &l_idx);
        let p_remote = apply_hunk(base, hs, he, &re, &r_idx);
        let l_text = p_local.concat();
        let r_text = p_remote.concat();

        if l_idx.is_empty() || r_idx.is_empty() {
            // Only one side changed this range: apply it cleanly.
            out.extend(if l_idx.is_empty() { p_remote } else { p_local });
        } else if l_text == r_text {
            // Both sides proposed the same replacement: not a conflict.
            out.extend(p_local);
        } else if hs < he && depth == 0 {
            // Hunk-level word refinement (depth 1): re-run the three-way merge on word tokens
            // of the hunk's base text and both proposals. This makes conflict resolution
            // independent of the coarse (sentence/line) alignment chosen by Myers: the inner
            // pass is symmetric and idempotent. Prose hunks keep both sides' concurrent edits
            // (union); structural hunks (front matter / code / tables) resolve by content hash.
            let hunk_union = allow_union
                && base_kinds.map_or(true, |ks| ks[hs..he].iter().all(|k| kind_allows_union(*k)));
            let b_text = base[hs..he].concat();
            let bw = tokenize_words(&b_text);
            let lw = tokenize_words(&l_text);
            let rw = tokenize_words(&r_text);
            let inner = merge_tokens_depth(&bw, &lw, &rw, None, depth + 1, hunk_union);
            out.extend(inner.tokens);
            conflicts += inner.conflicts;
            lost_local |= inner.lost_local;
            lost_remote |= inner.lost_remote;
        } else {
            let b_text = base[hs..he].concat();
            let (text, l_lost, r_lost) = resolve_hunk(&b_text, &l_text, &r_text, allow_union);
            if !text.is_empty() {
                out.push(text);
            }
            if l_lost {
                lost_local = true;
                conflicts += 1;
            }
            if r_lost {
                lost_remote = true;
                conflicts += 1;
            }
        }

        while li < le.len() && in_hunk(&le[li], hs, he) && le[li].start <= he {
            li += 1;
        }
        while ri < re.len() && in_hunk(&re[ri], hs, he) && re[ri].start <= he {
            ri += 1;
        }
        i = he;
    }
    if i < base.len() {
        for t in &base[i..] {
            out.push(t.to_string());
        }
    }
    MergeTokens { tokens: out, conflicts, lost_local, lost_remote }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(base: &[&str], local: &[&str], remote: &[&str]) -> Vec<String> {
        merge_tokens(base, local, remote, None).tokens
    }

    #[test]
    fn non_overlapping_edits_merge() {
        let b = ["a", "b", "c", "d"];
        let l = ["X", "b", "c", "d"];
        let r = ["a", "b", "c", "Y"];
        assert_eq!(m(&b, &l, &r), vec!["X", "b", "c", "Y"]);
        assert_eq!(m(&b, &r, &l), vec!["X", "b", "c", "Y"]);
    }

    #[test]
    fn same_edit_on_both_sides_is_not_a_conflict() {
        let b = ["a", "b", "c"];
        let l = ["a", "X", "c"];
        let r = ["a", "X", "c"];
        let res = merge_tokens(&b, &l, &r, None);
        assert_eq!(res.tokens, vec!["a", "X", "c"]);
        assert_eq!(res.conflicts, 0);
        assert!(!res.lost_local && !res.lost_remote);
    }

    #[test]
    fn overlapping_prose_replacements_keep_both_sides() {
        let b = ["a", "b", "c"];
        let l = ["a", "L", "c"];
        let r = ["a", "R", "c"];
        let a = merge_tokens(&b, &l, &r, None);
        let c = merge_tokens(&b, &r, &l, None);
        assert_eq!(a.tokens, c.tokens);
        assert_eq!(a.conflicts, 0);
        assert!(!a.lost_local && !a.lost_remote);
        assert_eq!(a.tokens.len(), 3);
        assert!(a.tokens[1].contains('L') && a.tokens[1].contains('R'), "got {:?}", a.tokens);
        // Convergent: feeding the merged result back with either side is stable.
        let mref: Vec<&str> = a.tokens.iter().map(|s| s.as_str()).collect();
        assert_eq!(merge_tokens(&b, &l, &mref, None).tokens, a.tokens);
        assert_eq!(merge_tokens(&b, &r, &mref, None).tokens, a.tokens);
    }

    #[test]
    fn structural_conflicts_stay_lww_with_loser() {
        // Front matter / code / table tokens are machine-read: keep exactly one proposal.
        let b = ["---\n时间: 10:00\n---\n", "正文。"];
        let l = ["---\n时间: 10:01\n---\n", "正文。"];
        let r = ["---\n时间: 10:02\n---\n", "正文。"];
        let kinds = [TokKind::FmKey, TokKind::Sentence];
        let a = merge_tokens(&b, &l, &r, Some(&kinds));
        let c = merge_tokens(&b, &r, &l, Some(&kinds));
        assert_eq!(a.tokens, c.tokens);
        assert_eq!(a.conflicts, 1);
        assert!(a.lost_local ^ a.lost_remote);
        let joined = a.tokens.concat();
        assert!(joined.contains("时间: 10:01\n") || joined.contains("时间: 10:02\n"), "got {joined:?}");
        // Same tokens but prose kinds -> both edits kept (shared base digit factored out).
        let prose = [TokKind::Sentence, TokKind::Sentence];
        let a = merge_tokens(&b, &l, &r, Some(&prose));
        assert_eq!(a.conflicts, 0);
        assert!(!a.lost_local && !a.lost_remote);
        let joined = a.tokens.concat();
        assert!(joined.contains("10:012") || joined.contains("10:021"), "got {joined:?}");
    }

    #[test]
    fn zero_width_identical_inserts_emit_once() {
        let b = ["a", "b"];
        let l = ["a", "INS", "b"];
        let r = ["a", "INS", "b"];
        let res = merge_tokens(&b, &l, &r, None);
        assert_eq!(res.tokens, vec!["a", "INS", "b"]);
        assert_eq!(res.conflicts, 0);
    }

    #[test]
    fn zero_width_conflicting_inserts_keep_both_and_converge() {
        let b = ["a", "b"];
        let l = ["a", "X", "b"];
        let r = ["a", "Y", "b"];
        let a = merge_tokens(&b, &l, &r, None);
        let c = merge_tokens(&b, &r, &l, None);
        assert_eq!(a.tokens, c.tokens);
        assert_eq!(a.conflicts, 0);
        assert!(!a.lost_local && !a.lost_remote);
        assert_eq!(a.tokens.len(), 3);
        assert!(a.tokens[1] == "XY" || a.tokens[1] == "YX", "got {:?}", a.tokens);
        let mref: Vec<&str> = a.tokens.iter().map(|s| s.as_str()).collect();
        assert_eq!(merge_tokens(&b, &l, &mref, None).tokens, a.tokens);
        assert_eq!(merge_tokens(&b, &r, &mref, None).tokens, a.tokens);
    }

    #[test]
    fn structural_insert_points_stay_lww() {
        // Both sides add a line inside the front matter: one wins, the other is recorded.
        let b = ["---\n时间: x\n---\n", "正文。"];
        let l = ["---\n时间: x\ntags: a\n---\n", "正文。"];
        let r = ["---\n时间: x\ntags: b\n---\n", "正文。"];
        let kinds = [TokKind::FmKey, TokKind::Sentence];
        let a = merge_tokens(&b, &l, &r, Some(&kinds));
        let c = merge_tokens(&b, &r, &l, Some(&kinds));
        assert_eq!(a.tokens, c.tokens);
        assert_eq!(a.conflicts, 1);
        assert!(a.lost_local ^ a.lost_remote);
    }

    #[test]
    fn zero_width_insert_at_edit_boundary_keeps_both_and_converges() {
        // An insert at the boundary of the other side's replaced token is merged together with
        // the replacement (both edits kept), and re-merging the result is stable.
        let b = ["a", "b", "c"];
        let l = ["a", "INS", "b", "c"]; // insert at 1
        let r = ["a", "B", "c"]; // replace b ([1,2))
        let a = merge_tokens(&b, &l, &r, None);
        let c = merge_tokens(&b, &r, &l, None);
        assert_eq!(a.tokens, c.tokens);
        assert_eq!(a.conflicts, 0);
        assert!(!a.lost_local && !a.lost_remote);
        let joined = a.tokens.concat();
        assert!(joined.contains("INS") && joined.contains('B'), "got {joined:?}");
        let mref: Vec<&str> = a.tokens.iter().map(|s| s.as_str()).collect();
        assert_eq!(merge_tokens(&b, &l, &mref, None).tokens, a.tokens);
        assert_eq!(merge_tokens(&b, &r, &mref, None).tokens, a.tokens);

        let p = ["a", "b", "c"];
        let q = ["a", "B", "c"];
        let s = ["a", "b", "INS", "c"]; // insert at 2 == end of [1,2)
        let a = merge_tokens(&p, &q, &s, None);
        let c = merge_tokens(&p, &s, &q, None);
        assert_eq!(a.tokens, c.tokens);
        assert_eq!(a.conflicts, 0);
        let joined = a.tokens.concat();
        assert!(joined.contains("INS") && joined.contains('B'), "got {joined:?}");
        let mref: Vec<&str> = a.tokens.iter().map(|s| s.as_str()).collect();
        assert_eq!(merge_tokens(&p, &q, &mref, None).tokens, a.tokens);
        assert_eq!(merge_tokens(&p, &s, &mref, None).tokens, a.tokens);
    }

    #[test]
    fn deletion_yields_to_edit() {
        let b = ["a", "b", "c"];
        let del = ["a", "c"];
        let edit = ["a", "B", "c"];
        let a = merge_tokens(&b, &del, &edit, None);
        let c = merge_tokens(&b, &edit, &del, None);
        assert_eq!(a.tokens, vec!["a", "B", "c"]);
        assert_eq!(a.tokens, c.tokens);
        assert_eq!(a.conflicts, 0);
    }

    #[test]
    fn equal_proposals_in_overlap_are_not_conflict() {
        let b = ["a", "b", "c"];
        let l = ["a", "X", "Y", "c"]; // replace b with X Y
        let r = ["a", "X", "Y", "c"]; // identical proposal
        let res = merge_tokens(&b, &l, &r, None);
        assert_eq!(res.conflicts, 0);
        assert_eq!(res.tokens, vec!["a", "X", "Y", "c"]);
    }
}
