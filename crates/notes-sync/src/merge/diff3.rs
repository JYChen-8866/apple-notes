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

pub fn merge_tokens(
    base: &[&str],
    local: &[&str],
    remote: &[&str],
    base_kinds: Option<&[TokKind]>,
) -> MergeTokens {
    merge_tokens_depth(base, local, remote, base_kinds, 0)
}

fn merge_tokens_depth(
    base: &[&str],
    local: &[&str],
    remote: &[&str],
    _base_kinds: Option<&[TokKind]>,
    depth: u8,
) -> MergeTokens {
    let le = diff_edits(base, local);
    let re = diff_edits(base, remote);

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
                    if l_ins == r_ins {
                        if !l_ins.is_empty() {
                            out.push(l_ins);
                        }
                    } else {
                        conflicts += 1;
                        if sha256_hex(l_ins.as_bytes()) >= sha256_hex(r_ins.as_bytes()) {
                            lost_remote = true;
                            out.push(l_ins);
                        } else {
                            lost_local = true;
                            out.push(r_ins);
                        }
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
            // pass is symmetric and idempotent, and if it still has overlapping edits it
            // resolves them with the same deterministic content-hash rule.
            let b_text = base[hs..he].concat();
            let bw = tokenize_words(&b_text);
            let lw = tokenize_words(&l_text);
            let rw = tokenize_words(&r_text);
            let inner = merge_tokens_depth(&bw, &lw, &rw, None, depth + 1);
            out.extend(inner.tokens);
            conflicts += inner.conflicts;
            lost_local |= inner.lost_local;
            lost_remote |= inner.lost_remote;
        } else {
            conflicts += 1;
            if sha256_hex(l_text.as_bytes()) >= sha256_hex(r_text.as_bytes()) {
                lost_remote = true;
                out.extend(p_local);
            } else {
                lost_local = true;
                out.extend(p_remote);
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
    fn overlapping_edits_pick_one_side_deterministically() {
        let b = ["a", "b", "c"];
        let l = ["a", "L", "c"];
        let r = ["a", "R", "c"];
        let a = merge_tokens(&b, &l, &r, None);
        let c = merge_tokens(&b, &r, &l, None);
        assert_eq!(a.tokens, c.tokens);
        assert_eq!(a.conflicts, 1);
        assert!(a.lost_local ^ a.lost_remote);
        assert!(c.lost_local ^ c.lost_remote);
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
    fn zero_width_conflicting_inserts_converge() {
        let b = ["a", "b"];
        let l = ["a", "X", "b"];
        let r = ["a", "Y", "b"];
        let a = merge_tokens(&b, &l, &r, None);
        let c = merge_tokens(&b, &r, &l, None);
        assert_eq!(a.tokens, c.tokens);
        assert_eq!(a.conflicts, 1);
        assert_eq!(a.tokens.len(), 3);
    }

    #[test]
    fn zero_width_insert_at_edit_boundary_is_a_deterministic_conflict() {
        // An insert at the start/end boundary of the other side's replaced token conflicts with
        // it (merging independently would duplicate text on the next re-merge).
        let b = ["a", "b", "c"];
        let l = ["a", "INS", "b", "c"]; // insert at 1
        let r = ["a", "B", "c"]; // replace b ([1,2))
        let a = merge_tokens(&b, &l, &r, None);
        let c = merge_tokens(&b, &r, &l, None);
        assert_eq!(a.tokens, c.tokens);
        assert_eq!(a.conflicts, 1);
        let mref: Vec<&str> = a.tokens.iter().map(|s| s.as_str()).collect();
        assert_eq!(merge_tokens(&b, &l, &mref, None).tokens, a.tokens);

        let p = ["a", "b", "c"];
        let q = ["a", "B", "c"];
        let s = ["a", "b", "INS", "c"]; // insert at 2 == end of [1,2)
        let a = merge_tokens(&p, &q, &s, None);
        let c = merge_tokens(&p, &s, &q, None);
        assert_eq!(a.tokens, c.tokens);
        assert_eq!(a.conflicts, 1);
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
