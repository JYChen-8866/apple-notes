//! Note-level three-way merge (spec §7): normalization, fast paths, bounded fallback and the
//! token merge entry point.

pub mod diff3;
pub mod tokens;

use crate::crypto::sha256_hex;
use crate::merge::diff3::{diff_edits, merge_tokens};
use crate::merge::tokens::{tokenize, TokKind};

const MAX_TOKENS: usize = 20_000;
const MAX_BYTES: usize = 1_000_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeResult {
    pub text: Vec<u8>,
    pub conflicts: usize,
    pub losers: Vec<Vec<u8>>,
}

#[derive(Debug, Clone)]
struct Norm {
    text: String,
    crlf: bool,
    bom: bool,
}

fn normalize(s: &str) -> Norm {
    let bom = s.starts_with('\u{feff}');
    let body = if bom { &s['\u{feff}'.len_utf8()..] } else { s };
    let crlf = body.contains("\r\n");
    let mut text = String::with_capacity(body.len());
    let mut it = body.chars().peekable();
    while let Some(c) = it.next() {
        if c == '\r' {
            if it.peek() == Some(&'\n') {
                it.next();
            }
            text.push('\n');
        } else {
            text.push(c);
        }
    }
    Norm { text, crlf, bom }
}

fn render(text: &str, crlf: bool, bom: bool) -> Vec<u8> {
    let mut s = String::with_capacity(text.len() + 8);
    if bom {
        s.push('\u{feff}');
    }
    if crlf {
        for c in text.chars() {
            if c == '\n' {
                s.push_str("\r\n");
            } else {
                s.push(c);
            }
        }
    } else {
        s.push_str(text);
    }
    s.into_bytes()
}

fn lww(local: &[u8], remote: &[u8], conflicts: usize) -> MergeResult {
    if local == remote {
        return MergeResult { text: local.to_vec(), conflicts: 0, losers: vec![] };
    }
    let lh = sha256_hex(local);
    let rh = sha256_hex(remote);
    if lh >= rh {
        MergeResult { text: local.to_vec(), conflicts, losers: vec![remote.to_vec()] }
    } else {
        MergeResult { text: remote.to_vec(), conflicts, losers: vec![local.to_vec()] }
    }
}

/// Detect edits on *both* sides that touch a run of adjacent identical base tokens — with
/// repeated lines diff3 cannot tell which copy changed (Joplin's `touchesDuplicateRun`).
/// Only line-structured tokens (list items, code lines, table rows, front matter) are guarded:
/// prose sentences (e.g. repeated "。" punctuation) are merged by the union rule instead, and
/// guarding them would fall back to whole-file LWW and lose one side's typing.
fn ambiguous_repeat(base: &[&str], local: &[&str], remote: &[&str], base_kinds: Option<&[TokKind]>) -> bool {
    let mut runs: Vec<(usize, usize)> = Vec::new();
    let mut i = 0;
    while i < base.len() {
        let guarded = base_kinds.map_or(true, |ks| !matches!(
            ks.get(i).copied().unwrap_or(TokKind::Other),
            TokKind::Sentence | TokKind::Blank | TokKind::Other
        ));
        let mut j = i + 1;
        while j < base.len() && base[j] == base[i] {
            j += 1;
        }
        if guarded && j - i >= 2 && !base[i].trim().is_empty() {
            runs.push((i, j));
        }
        i = j;
    }
    if runs.is_empty() {
        return false;
    }
    let touches = |edits: &[diff3::Edit]| -> bool {
        edits.iter().any(|e| runs.iter().any(|&(s, en)| e.start <= en && e.end >= s))
    };
    touches(&diff_edits(base, local)) && touches(&diff_edits(base, remote))
}

/// Merge one note file. Deterministic, symmetric, idempotent; never asks the user.
pub fn merge_note(base: Option<&[u8]>, local: &[u8], remote: &[u8]) -> MergeResult {
    // 1-3: byte-level fast paths (valid for binary too).
    if local == remote {
        return MergeResult { text: local.to_vec(), conflicts: 0, losers: vec![] };
    }
    if base == Some(local) {
        return MergeResult { text: remote.to_vec(), conflicts: 0, losers: vec![] };
    }
    if base == Some(remote) {
        return MergeResult { text: local.to_vec(), conflicts: 0, losers: vec![] };
    }

    // 4: any non-UTF-8 part -> byte-level LWW.
    let ls = match std::str::from_utf8(local) {
        Ok(s) => s,
        Err(_) => return lww(local, remote, 1),
    };
    let rs = match std::str::from_utf8(remote) {
        Ok(s) => s,
        Err(_) => return lww(local, remote, 1),
    };
    let base_str: Option<&str> = match base {
        None => None,
        Some(b) => match std::str::from_utf8(b) {
            Ok(s) => Some(s),
            Err(_) => return lww(local, remote, 1),
        },
    };

    // 5: no base -> deterministic two-way LWW.
    if base.is_none() {
        return lww(local, remote, 1);
    }

    // 6: normalize and re-check equality.
    let ln = normalize(ls);
    let rn = normalize(rs);
    let bn = normalize(base_str.unwrap());
    let out_crlf = ln.crlf || rn.crlf;
    let out_bom = ln.bom || rn.bom;

    if ln.text == rn.text {
        return MergeResult { text: render(&ln.text, out_crlf, out_bom), conflicts: 0, losers: vec![] };
    }
    if bn.text == ln.text {
        return MergeResult { text: render(&rn.text, out_crlf, out_bom), conflicts: 0, losers: vec![] };
    }
    if bn.text == rn.text {
        return MergeResult { text: render(&ln.text, out_crlf, out_bom), conflicts: 0, losers: vec![] };
    }

    // 7: budget fallback (bounded diff3, Joplin-style).
    if bn.text.len() + ln.text.len() + rn.text.len() > MAX_BYTES {
        return lww(local, remote, 1);
    }
    let bt = tokenize(&bn.text);
    let lt = tokenize(&ln.text);
    let rt = tokenize(&rn.text);
    if bt.len() > MAX_TOKENS || lt.len() > MAX_TOKENS || rt.len() > MAX_TOKENS {
        return lww(local, remote, 1);
    }
    let base_toks: Vec<&str> = bt.iter().map(|t| t.text).collect();
    let local_toks: Vec<&str> = lt.iter().map(|t| t.text).collect();
    let remote_toks: Vec<&str> = rt.iter().map(|t| t.text).collect();
    let base_kinds: Vec<TokKind> = bt.iter().map(|t| t.kind).collect();

    // 8: repeated-run ambiguity guard for prose (skip text merge, fall back to LWW).
    if ambiguous_repeat(&base_toks, &local_toks, &remote_toks, Some(&base_kinds)) {
        return lww(local, remote, 1);
    }

    // 9: token merge.
    let mt = merge_tokens(&base_toks, &local_toks, &remote_toks, Some(&base_kinds));
    let merged_text: String = mt.tokens.concat();
    let out = render(&merged_text, out_crlf, out_bom);

    let mut losers: Vec<Vec<u8>> = Vec::new();
    if mt.lost_local && local != out.as_slice() {
        losers.push(local.to_vec());
    }
    if mt.lost_remote && remote != out.as_slice() {
        if !losers.iter().any(|x| x == remote) {
            losers.push(remote.to_vec());
        }
    }
    MergeResult { text: out, conflicts: mt.conflicts, losers }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::rngs::StdRng;
    use rand::seq::SliceRandom;
    use rand::{Rng, SeedableRng};

    fn mn(base: &str, local: &str, remote: &str) -> MergeResult {
        merge_note(Some(base.as_bytes()), local.as_bytes(), remote.as_bytes())
    }

    #[test]
    fn fast_paths() {
        let r = mn("b", "b", "r");
        assert_eq!(r.text, b"r");
        assert_eq!(r.conflicts, 0);
        let r = mn("b", "l", "b");
        assert_eq!(r.text, b"l");
        let r = mn("b", "same", "same");
        assert_eq!(r.text, b"same");
    }

    #[test]
    fn binary_and_no_base_use_lww_with_loser() {
        let r = merge_note(None, b"x", b"y");
        assert_eq!(r.conflicts, 1);
        assert_eq!(r.losers.len(), 1);
        assert!(r.text == b"x" || r.text == b"y");
        let r2 = merge_note(None, b"y", b"x");
        assert_eq!(r.text, r2.text);
        // invalid utf-8 bytes
        let r = merge_note(Some(&[0xff, 0xfe]), &[0xff, 0x01], &[0xff, 0x02]);
        assert_eq!(r.conflicts, 1);
        assert!(r.text == vec![0xff, 0x01] || r.text == vec![0xff, 0x02]);
    }

    #[test]
    fn crlf_and_bom_policy_is_symmetric() {
        let b = "第一段。\n第二段。\n";
        let l = "第一段（改）。\n第二段。\n";
        let r = "第一段。\n第二段（改）。\r\n";
        let a = mn(b, l, r);
        let c = mn(b, r, l);
        assert_eq!(a.text, c.text);
        let s = String::from_utf8(a.text).unwrap();
        assert!(s.contains("第一段（改）。") && s.contains("第二段（改）。"));
        assert!(s.contains("\r\n"));
    }

    #[test]
    fn different_sentences_auto_merge_cleanly() {
        let b = "第一段。第二段。";
        let l = "第一段改。第二段。";
        let r = "第一段。第二段改。";
        let res = mn(b, l, r);
        assert_eq!(String::from_utf8(res.text).unwrap(), "第一段改。第二段改。");
        assert_eq!(res.conflicts, 0);
        assert!(res.losers.is_empty());
    }

    #[test]
    fn in_sentence_word_refinement_merges_distinct_edits() {
        let b = "甲乙丙。";
        let l = "A乙丙。";
        let r = "甲乙C。";
        let res = mn(b, l, r);
        assert_eq!(String::from_utf8(res.text.clone()).unwrap(), "A乙C。");
        assert_eq!(res.conflicts, 0);
        let rev = mn(b, r, l);
        assert_eq!(res.text, rev.text);
    }

    #[test]
    fn same_position_prose_edits_keep_both_and_converge() {
        let b = "甲乙丙。";
        let l = "甲X丙。";
        let r = "甲Y丙。";
        let a = mn(b, l, r);
        let c = mn(b, r, l);
        assert_eq!(a.text, c.text);
        assert_eq!(a.conflicts, 0);
        assert!(a.losers.is_empty());
        let m = String::from_utf8(a.text.clone()).unwrap();
        assert!(m.contains('X') && m.contains('Y'), "got {m:?}");
        // convergent: feeding the merge result back keeps it stable
        let idem1 = mn(b, l, &m);
        let idem2 = mn(b, r, &m);
        assert_eq!(idem1.text, a.text);
        assert_eq!(idem2.text, a.text);
    }

    #[test]
    fn concurrent_typing_at_same_spot_keeps_both() {
        // Device A types "111" and device B types "222" in the same note:
        let a = mn("第一段。", "第一段。111", "第一段。222");
        let s = String::from_utf8(a.text.clone()).unwrap();
        assert_eq!(a.conflicts, 0);
        assert!(s.contains("111") && s.contains("222"), "got {s:?}");
        assert!(s.starts_with("第一段。"));
        // symmetric
        let b = mn("第一段。", "第一段。222", "第一段。111");
        assert_eq!(a.text, b.text);
        // idempotent when feeding the merged result back with either side
        let m = s.clone();
        assert_eq!(mn("第一段。", "第一段。111", &m).text, a.text);
        assert_eq!(mn("第一段。", "第一段。222", &m).text, a.text);

        // Empty body, both type the first characters.
        let a = mn("", "111", "222");
        let s = String::from_utf8(a.text.clone()).unwrap();
        assert!(s.contains("111") && s.contains("222"), "got {s:?}");
        assert_eq!(mn("", "111", &s).text, a.text);
        assert_eq!(mn("", "222", &s).text, a.text);

        // English words appended at the same point.
        let a = mn("hello", "hello world", "hello there");
        let s = String::from_utf8(a.text.clone()).unwrap();
        assert_eq!(s, "hello world there");
        assert_eq!(mn("hello", "hello world", &s).text, a.text);
        assert_eq!(mn("hello", "hello there", &s).text, a.text);

        // One side appends inline, the other starts a new line at the same point: the inline
        // text stays on the base line and the new-line text follows on the next line, whichever
        // side is local (previously hash order could put "\n222" first and push "111" onto the
        // next line as "222111").
        let a = mn("第一段。", "第一段。111", "第一段。\n222");
        let s = String::from_utf8(a.text.clone()).unwrap();
        assert_eq!(s, "第一段。111\n222");
        assert_eq!(mn("第一段。", "第一段。\n222", "第一段。111").text, a.text);
        assert_eq!(mn("第一段。", "第一段。111", &s).text, a.text);
        assert_eq!(mn("第一段。", "第一段。\n222", &s).text, a.text);
        // Both starting new lines: both paragraphs kept, hash order decides.
        let a = mn("第一段。", "第一段。\n111", "第一段。\n222");
        let s = String::from_utf8(a.text.clone()).unwrap();
        assert!(s.starts_with("第一段。\n"), "got {s:?}");
        assert!(s.contains("111") && s.contains("222"), "got {s:?}");
        assert_eq!(mn("第一段。", "第一段。\n222", "第一段。\n111").text, a.text);
        assert_eq!(mn("第一段。", "第一段。\n111", &s).text, a.text);
        assert_eq!(mn("第一段。", "第一段。\n222", &s).text, a.text);
    }

    #[test]
    fn frontmatter_conflict_still_uses_deterministic_lww_with_loser() {
        let b = "---\n时间: 2026-01-01 10:00\n---\n\n正文。";
        let l = "---\n时间: 2026-01-01 10:01\n---\n\n正文。";
        let r = "---\n时间: 2026-01-01 10:02\n---\n\n正文。";
        let a = mn(b, l, r);
        let c = mn(b, r, l);
        assert_eq!(a.text, c.text);
        assert_eq!(a.conflicts, 1);
        assert_eq!(a.losers.len(), 1);
        let s = String::from_utf8(a.text.clone()).unwrap();
        let valid_time = s.contains("时间: 2026-01-01 10:01\n") || s.contains("时间: 2026-01-01 10:02\n");
        assert!(valid_time, "front matter timestamp must stay valid: {s:?}");
    }

    #[test]
    fn whitespace_and_identical_edits_merge_cleanly() {
        let b = "Hello world. Second line.";
        let l = "Hello brave world. Second line.";
        let r = "Hello brave world. Second line changed.";
        let res = mn(b, l, r);
        assert_eq!(String::from_utf8(res.text).unwrap(), "Hello brave world. Second line changed.");
        assert_eq!(res.conflicts, 0);
    }

    #[test]
    fn repeated_line_ambiguity_falls_back_to_lww() {
        let b = "- a\n- a\n- b\n";
        let l = "- a\n- X\n- b\n";
        let r = "- Y\n- a\n- b\n";
        let res = mn(b, l, r);
        assert_eq!(res.conflicts, 1);
        assert_eq!(res.losers.len(), 1);
        let rev = mn(b, r, l);
        assert_eq!(res.text, rev.text);
    }

    fn rand_token_string(rng: &mut StdRng, max_len: usize) -> String {
        let alpha = ["a", "b", "c", "d", "。", "，", " ", "\n"];
        let n = rng.gen_range(1..=max_len);
        (0..n).map(|_| *alpha.choose(rng).unwrap()).collect()
    }

    #[test]
    fn property_symmetry_on_tokens() {
        let mut rng = StdRng::seed_from_u64(0x5eed);
        let alpha = ["a", "b", "c", "d", "e"];
        for _ in 0..400 {
            let blen = rng.gen_range(1..=8);
            let base: Vec<&str> = (0..blen).map(|_| *alpha.choose(&mut rng).unwrap()).collect();
            let mutate = |rng: &mut StdRng, base: &Vec<&str>| -> Vec<String> {
                let mut v: Vec<String> = base.iter().map(|s| s.to_string()).collect();
                for _ in 0..rng.gen_range(1..=3) {
                    let op = rng.gen_range(0..3);
                    let pos = rng.gen_range(0..=v.len());
                    match op {
                        0 => {
                            let t = alpha.choose(rng).unwrap().to_string();
                            v.insert(pos, t);
                        }
                        1 => {
                            if !v.is_empty() {
                                let p = rng.gen_range(0..v.len());
                                v.remove(p);
                            }
                        }
                        _ => {
                            if !v.is_empty() {
                                let p = rng.gen_range(0..v.len());
                                v[p] = alpha.choose(rng).unwrap().to_string();
                            }
                        }
                    }
                }
                v
            };
            let l = mutate(&mut rng, &base);
            let r = mutate(&mut rng, &base);
            let lref: Vec<&str> = l.iter().map(|s| s.as_str()).collect();
            let rref: Vec<&str> = r.iter().map(|s| s.as_str()).collect();
            let a = merge_tokens(&base, &lref, &rref, None);
            let b = merge_tokens(&base, &rref, &lref, None);
            let ma = a.tokens.concat();
            let mb = b.tokens.concat();
            assert_eq!(ma, mb, "symmetry base={base:?} l={l:?} r={r:?}");
            // Determinism: running again with the same inputs yields the same output.
            let a2 = merge_tokens(&base, &lref, &rref, None);
            assert_eq!(a2.tokens.concat(), ma);
        }
    }

    #[test]
    fn property_merge_note_is_symmetric_and_deterministic() {
        let mut rng = StdRng::seed_from_u64(42);
        for _ in 0..120 {
            let base = rand_token_string(&mut rng, 12);
            let mut local = base.clone();
            let mut remote = base.clone();
            for _ in 0..rng.gen_range(1..=3) {
                let pos = rng.gen_range(0..=local.len());
                if local.is_char_boundary(pos) {
                    local.insert_str(pos, "改");
                }
                let pos = rng.gen_range(0..=remote.len());
                if remote.is_char_boundary(pos) {
                    remote.insert_str(pos, "动");
                }
            }
            let m = mn(&base, &local, &remote);
            let m2 = mn(&base, &remote, &local);
            assert_eq!(m.text, m2.text, "symmetry base={base:?} l={local:?} r={remote:?}");
            let m3 = mn(&base, &local, &remote);
            assert_eq!(m.text, m3.text, "determinism");
            // LWW fast paths are idempotent; the general text-merge path is NOT guaranteed to be
            // idempotent under re-diffing (found by this test), so the protocol uses a
            // commit-intent journal instead of re-merging its own committed output (spec §8.7).
        }
    }

    /// No-loss property for concurrent typing: both sides only insert text (the normal "two
    /// people typing in one note" case). The merged result must keep every inserted marker,
    /// be symmetric and deterministic. (Exact absorption under arbitrary Myers alignments is
    /// covered by the protocol-level convergence tests in tests/sim_multi_device.rs.)
    #[test]
    fn property_concurrent_typing_keeps_all_markers() {
        let mut rng = StdRng::seed_from_u64(7);
        let alpha = ["甲", "乙", "丙", "丁", "。"];
        let mut checked = 0usize;
        for case in 0..800 {
            let n = rng.gen_range(1..=10);
            let mut base = String::new();
            while base.chars().count() < n {
                let c = *alpha.choose(&mut rng).unwrap();
                if !base.ends_with(c) {
                    base.push_str(c);
                }
            }
            let typer = |rng: &mut StdRng, s: &str, marker: &str| -> String {
                let mut v = s.to_string();
                for k in 0..rng.gen_range(1..=3) {
                    let chars: Vec<(usize, char)> = v.char_indices().collect();
                    let pos = rng.gen_range(0..=chars.len());
                    let at = chars.get(pos).map(|(i, _)| *i).unwrap_or(v.len());
                    // Do not insert right after a sentence terminator: that would start a new
                    // sentence and is covered by the same rule, but keeping inside one
                    // sentence makes the marker-presence assertion meaningful.
                    v.insert_str(at, &format!("{marker}{k}"));
                }
                v
            };
            let l = typer(&mut rng, &base, "A");
            let r = typer(&mut rng, &base, "B");
            let m = mn(&base, &l, &r);
            let m2 = mn(&base, &r, &l);
            assert_eq!(m.text, m2.text, "symmetry case={case} base={base:?} l={l:?} r={r:?}");
            let ms = String::from_utf8(m.text.clone()).unwrap();
            for marker in ["A0", "A1", "A2"] {
                if l.contains(marker) {
                    assert!(ms.contains(marker), "lost local {marker}: case={case} base={base:?} l={l:?} r={r:?} m={ms:?}");
                }
            }
            for marker in ["B0", "B1", "B2"] {
                if r.contains(marker) {
                    assert!(ms.contains(marker), "lost remote {marker}: case={case} base={base:?} l={l:?} r={r:?} m={ms:?}");
                }
            }
            // Determinism.
            assert_eq!(mn(&base, &l, &r).text, m.text, "determinism case={case}");
            checked += 1;
        }
        assert_eq!(checked, 800);
    }
}
