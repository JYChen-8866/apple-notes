//! Markdown-aware tokenizer (spec §7.3).
//!
//! Hard invariant: concatenating every token's `text` reproduces the input exactly.

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TokKind {
    FmKey,
    CodeLine,
    TableRow,
    ListItem,
    Blank,
    Sentence,
    Other,
}

#[derive(Clone, Copy, Debug)]
pub struct Tok<'a> {
    pub text: &'a str,
    pub kind: TokKind,
}

/// Every token is a contiguous byte slice of `text`; `concat` equals `text`.
pub fn tokenize(text: &str) -> Vec<Tok<'_>> {
    let mut out = Vec::new();
    if let Some(fm_end) = frontmatter_end(text) {
        tokenize_frontmatter(&text[..fm_end], &mut out);
        tokenize_body(&text[fm_end..], &mut out);
    } else {
        tokenize_body(text, &mut out);
    }
    debug_assert_eq!(out.iter().map(|t| t.text).collect::<String>(), text);
    out
}

/// If `text` starts with a YAML front-matter fence and has a closing fence line, return the
/// byte offset just past the closing fence (including its newline if present).
fn frontmatter_end(text: &str) -> Option<usize> {
    let first_end = text.find('\n')?;
    let first = text[..first_end].trim_end_matches('\r');
    if first.trim_end() != "---" || !first.starts_with("---") {
        return None;
    }
    let mut pos = first_end + 1;
    while pos < text.len() {
        let end = line_end(text, pos);
        let line = text[pos..end].trim_end_matches('\n').trim_end_matches('\r');
        if line.trim_end() == "---" || line.trim_end() == "..." {
            return Some(end);
        }
        pos = end;
    }
    None
}

fn line_end(text: &str, start: usize) -> usize {
    match text[start..].find('\n') {
        Some(i) => start + i + 1,
        None => text.len(),
    }
}

fn line_body(line: &str) -> &str {
    line.trim_end_matches('\n').trim_end_matches('\r')
}

fn is_fm_key_line(line_body: &str) -> bool {
    if line_body.is_empty() {
        return false;
    }
    let first = line_body.chars().next().unwrap();
    if first.is_whitespace() || first == '#' {
        return false;
    }
    if line_body.trim_end() == "---" || line_body.trim_end() == "..." {
        return false;
    }
    line_body.contains(':')
}

fn tokenize_frontmatter<'a>(fm: &'a str, out: &mut Vec<Tok<'a>>) {
    // Collect line spans.
    let mut lines = Vec::new();
    let mut pos = 0;
    while pos < fm.len() {
        let end = line_end(fm, pos);
        lines.push((pos, end));
        pos = end;
    }
    if lines.len() < 2 {
        if !fm.is_empty() {
            out.push(Tok { text: fm, kind: TokKind::FmKey });
        }
        return;
    }
    let closing = lines[lines.len() - 1];
    let middle = &lines[1..lines.len() - 1];

    let first_key = middle
        .iter()
        .position(|&(s, e)| is_fm_key_line(line_body(&fm[s..e])));

    match first_key {
        None => {
            out.push(Tok { text: fm, kind: TokKind::FmKey });
        }
        Some(fk) => {
            // Group 1 = opening line + leading comments + the first key group.
            let mut idx = fk;
            let mut first = true;
            while idx < middle.len() {
                let start = if first { 0 } else { middle[idx].0 };
                let mut next = idx + 1;
                while next < middle.len() && !is_fm_key_line(line_body(&fm[middle[next].0..middle[next].1])) {
                    next += 1;
                }
                let end = if next < middle.len() { middle[next].0 } else { closing.0 };
                out.push(Tok { text: &fm[start..end], kind: TokKind::FmKey });
                first = false;
                idx = next;
            }
            out.push(Tok { text: &fm[closing.0..closing.1], kind: TokKind::FmKey });
        }
    }
}

fn is_fence_open(line_body: &str) -> Option<(char, usize)> {
    let trimmed = line_body.trim_start_matches(' ');
    if line_body.len() - trimmed.len() > 3 {
        return None;
    }
    let ch = trimmed.chars().next()?;
    if ch != '`' && ch != '~' {
        return None;
    }
    let n = trimmed.chars().take_while(|c| *c == ch).count();
    if n >= 3 {
        Some((ch, n))
    } else {
        None
    }
}

fn is_fence_close(line_body: &str, ch: char, open_len: usize) -> bool {
    let trimmed = line_body.trim_start_matches(' ');
    if line_body.len() - trimmed.len() > 3 {
        return false;
    }
    let n = trimmed.chars().take_while(|c| *c == ch).count();
    if n < open_len {
        return false;
    }
    trimmed[n..].chars().all(|c| c.is_whitespace())
}

fn list_marker(line_body: &str) -> bool {
    let t = line_body.trim_start();
    if t.starts_with("- ") || t.starts_with("* ") || t.starts_with("+ ") {
        return true;
    }
    let digits = t.chars().take_while(|c| c.is_ascii_digit()).count();
    digits > 0 && t[digits..].starts_with(". ")
}

fn is_continuation(line_body: &str) -> bool {
    line_body.starts_with(' ') || line_body.starts_with('\t')
}

fn tokenize_body<'a>(text: &'a str, out: &mut Vec<Tok<'a>>) {
    if text.is_empty() {
        return;
    }
    let mut pos = 0;
    while pos < text.len() {
        let end = line_end(text, pos);
        let line = &text[pos..end];
        let body = line_body(line);

        // Fenced code block.
        if let Some((ch, n)) = is_fence_open(body) {
            let block_start = pos;
            out.push(Tok { text: line, kind: TokKind::CodeLine });
            pos = end;
            let mut closed = false;
            while pos < text.len() {
                let e = line_end(text, pos);
                let l = &text[pos..e];
                let b = line_body(l);
                out.push(Tok { text: l, kind: TokKind::CodeLine });
                pos = e;
                if is_fence_close(b, ch, n) {
                    closed = true;
                    break;
                }
            }
            let _ = (block_start, closed);
            continue;
        }

        // Table: consecutive lines starting with '|'.
        if body.starts_with('|') {
            while pos < text.len() {
                let e = line_end(text, pos);
                let l = &text[pos..e];
                if !line_body(l).starts_with('|') {
                    break;
                }
                out.push(Tok { text: l, kind: TokKind::TableRow });
                pos = e;
            }
            continue;
        }

        // List item (with indented continuation lines).
        if list_marker(body) {
            let start = pos;
            pos = end;
            while pos < text.len() {
                let e = line_end(text, pos);
                let l = &text[pos..e];
                let b = line_body(l);
                if b.is_empty() || !is_continuation(b) {
                    break;
                }
                pos = e;
            }
            out.push(Tok { text: &text[start..pos], kind: TokKind::ListItem });
            continue;
        }

        // Blank line.
        if body.trim().is_empty() {
            out.push(Tok { text: line, kind: TokKind::Blank });
            pos = end;
            continue;
        }

        // Paragraph: collect normal lines.
        let start = pos;
        pos = end;
        while pos < text.len() {
            let e = line_end(text, pos);
            let l = &text[pos..e];
            let b = line_body(l);
            if b.trim().is_empty()
                || is_fence_open(b).is_some()
                || b.starts_with('|')
                || list_marker(b)
            {
                break;
            }
            pos = e;
        }
        emit_paragraph(&text[start..pos], out);
    }
}

fn is_sentence_punct(c: char) -> bool {
    matches!(c, '。' | '！' | '？' | '；' | '!' | '?' | ';')
}

fn is_closer(c: char) -> bool {
    matches!(c, '”' | '’' | '」' | '』' | '）' | '】' | '"' | '\'' | ')' | ']')
}

fn char_count(s: &str) -> usize {
    s.chars().count()
}

/// Partition a paragraph into sentence tokens; long sentences are further chunked.
fn emit_paragraph<'a>(para: &'a str, out: &mut Vec<Tok<'a>>) {
    if para.is_empty() {
        return;
    }
    let mut break_points: Vec<usize> = Vec::new();
    let mut iter = para.char_indices().peekable();
    while let Some((idx, c)) = iter.next() {
        let len = c.len_utf8();
        if is_sentence_punct(c) {
            let mut end = idx + len;
            while let Some(&(ni, nc)) = iter.peek() {
                if is_closer(nc) {
                    end = ni + nc.len_utf8();
                    iter.next();
                } else {
                    break;
                }
            }
            break_points.push(end);
        } else if c == '.' {
            let next = iter.peek().map(|(_, nc)| *nc);
            if next.is_none() || next.map(|n| n.is_whitespace()).unwrap_or(false) {
                break_points.push(idx + len);
            }
        }
    }
    break_points.push(para.len());
    break_points.dedup();

    let mut start = 0;
    for bp in break_points {
        if bp <= start {
            continue;
        }
        let seg = &para[start..bp];
        emit_long_split(seg, out);
        start = bp;
    }
}

/// Split overly long sentences (spec: > 120 chars) at whitespace, or every ~40 chars when the
/// text has no whitespace (CJK).
fn emit_long_split<'a>(seg: &'a str, out: &mut Vec<Tok<'a>>) {
    const MAX_SENT: usize = 120;
    const CHUNK: usize = 40;
    if char_count(seg) <= MAX_SENT {
        out.push(Tok { text: seg, kind: TokKind::Sentence });
        return;
    }
    let mut start = 0;
    let chars: Vec<(usize, char)> = seg.char_indices().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars.len() - i <= MAX_SENT {
            break;
        }
        // Candidate cut after CHUNK chars.
        let mut cut_i = (i + CHUNK).min(chars.len());
        // Extend to the next whitespace run if one occurs shortly (within 20 chars).
        let search_end = (cut_i + 20).min(chars.len());
        let mut found_ws = None;
        for j in cut_i..search_end {
            if chars[j].1.is_whitespace() {
                // cut after the whitespace run
                let mut k = j;
                while k < chars.len() && chars[k].1.is_whitespace() {
                    k += 1;
                }
                found_ws = Some(k);
                break;
            }
        }
        if let Some(k) = found_ws {
            cut_i = k;
        }
        let cut_byte = if cut_i < chars.len() { chars[cut_i].0 } else { seg.len() };
        if cut_byte > start {
            out.push(Tok { text: &seg[start..cut_byte], kind: TokKind::Sentence });
            start = cut_byte;
        }
        i = cut_i;
    }
    if start < seg.len() {
        out.push(Tok { text: &seg[start..], kind: TokKind::Sentence });
    }
}

fn is_cjk(c: char) -> bool {
    matches!(
        c as u32,
        0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xF900..=0xFAFF
            | 0x3040..=0x30FF
            | 0xAC00..=0xD7AF
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum WordClass {
    Space,
    Word,
    Cjk,
    Punct,
}

fn word_class(c: char) -> WordClass {
    if c.is_whitespace() {
        WordClass::Space
    } else if is_cjk(c) {
        WordClass::Cjk
    } else if c.is_alphanumeric() || c == '_' {
        WordClass::Word
    } else {
        WordClass::Punct
    }
}

/// Content-class word tokenizer for the in-sentence refinement pass (spec §7.4):
/// whitespace runs, alphanumeric runs, single CJK chars and single punctuation chars.
/// Its boundaries depend only on content classes, so re-tokenising a concatenation of tokens is
/// stable for the idempotence property.
pub fn tokenize_words(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut iter = s.char_indices().peekable();
    while let Some(&(start, c)) = iter.peek() {
        let cls = word_class(c);
        match cls {
            WordClass::Cjk | WordClass::Punct => {
                iter.next();
                let end = start + c.len_utf8();
                out.push(&s[start..end]);
            }
            WordClass::Space | WordClass::Word => {
                let mut end = start;
                while let Some(&(i, nc)) = iter.peek() {
                    if word_class(nc) != cls {
                        break;
                    }
                    iter.next();
                    end = i + nc.len_utf8();
                }
                if end == start {
                    // Should not happen, but keep the partition invariant.
                    iter.next();
                    out.push(&s[start..start + c.len_utf8()]);
                } else {
                    out.push(&s[start..end]);
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn concat_ok(s: &str) {
        let toks = tokenize(s);
        let joined: String = toks.iter().map(|t| t.text).collect();
        assert_eq!(joined, s, "tokens must concatenate back to input");
    }

    fn words_concat_ok(s: &str) {
        let toks = tokenize_words(s);
        let joined: String = toks.concat();
        assert_eq!(joined, s);
    }

    #[test]
    fn concat_invariant_on_samples() {
        let samples = [
            "",
            "hello world",
            "第一段。第二段！\n\n第三段？",
            "---\n时间: 2026-12-31\ntags:\n  - \"#rust\"\n---\n正文。\n",
            "---\ntitle: x\n---\n",
            "---\nno closing fence\nbody\n",
            "```rust\nfn main() {}\n```\n\nafter\n",
            "```\nunclosed fence\nmore\n",
            "| a | b |\n|---|---|\n| 1 | 2 |\n",
            "- item one\n  continuation\n- item two\n\npara\n",
            "1. first\n2. second\n",
            "hello. world!\r\nnext line\r\n",
            "a\n\n\nb",
            &"长".repeat(300),
            &format!("{}. {}", "word ".repeat(60), "句".repeat(200)),
        ];
        for s in samples {
            concat_ok(s);
        }
    }

    #[test]
    fn frontmatter_splits_into_key_groups() {
        let s = "---\n# comment\n时间: 2026-12-31\ntags:\n  - \"#rust\"\n---\nbody\n";
        let toks = tokenize(s);
        assert_eq!(toks[0].kind, TokKind::FmKey);
        assert!(toks[0].text.contains("时间:"));
        assert!(toks[1].text.starts_with("tags:"));
        assert_eq!(toks.last().unwrap().kind, TokKind::Sentence);
    }

    #[test]
    fn sentence_split_keeps_closers() {
        let toks = tokenize("他说：“好了。”然后走了。下一句！");
        let sents: Vec<&str> = toks.iter().filter(|t| t.kind == TokKind::Sentence).map(|t| t.text).collect();
        assert_eq!(sents, vec!["他说：“好了。”", "然后走了。", "下一句！"]);
    }

    #[test]
    fn crlf_and_blank_handling() {
        let toks = tokenize("a\r\n\r\nb\r\n");
        concat_ok("a\r\n\r\nb\r\n");
        assert!(toks.iter().any(|t| t.kind == TokKind::Blank));
    }

    #[test]
    fn word_tokenizer_is_content_class_based() {
        for s in ["Hello, world!", "中文排版，混合 English 和 123。", "a-b_c", "  \t\n"] {
            words_concat_ok(s);
        }
        let w = tokenize_words("中文ab，c");
        assert_eq!(w, vec!["中", "文", "ab", "，", "c"]);
    }

    #[test]
    fn long_sentence_is_chunked() {
        let s = "字".repeat(300);
        let toks = tokenize(&s);
        assert!(toks.len() > 1);
        assert!(toks.iter().all(|t| char_count(t.text) <= 120));
    }
}
