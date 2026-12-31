//! Data model for the three-column Apple Notes prototype.
//!
//! Nothing here touches the network or a database: a note is a real Markdown file on disk
//! (`<title>.md` inside a real folder), see `store.rs`. This module holds the in-memory `Note`,
//! the prototype's seed dataset (`assets/notes.json`, written to disk on first run) and the
//! front-matter helpers for the two properties: 时间 and tags.

use serde::Deserialize;

pub const MONTHS: [&str; 12] = [
    "一月", "二月", "三月", "四月", "五月", "六月", "七月", "八月", "九月", "十月", "十一月", "十二月",
];

/* ─────────────────────────── seed data ─────────────────────────── */

#[derive(Clone, Debug, Deserialize)]
pub struct SeedBlock {
    pub t: String,
    #[serde(default)]
    pub text: String,
}

#[derive(Clone, Debug, Deserialize)]
#[allow(dead_code)]
pub struct SeedNote {
    pub id: String,
    pub folder: String,
    #[serde(default)]
    pub tags: Vec<String>,
    pub date: String,
    pub time: String,
    pub title: String,
    pub blocks: Vec<SeedBlock>,
}

pub fn seed_notes() -> Vec<SeedNote> {
    serde_json::from_str(include_str!("../seed/notes.json")).expect("notes.json")
}

/// The seed note's body as Markdown (prototype blocks → Markdown; the image block becomes an
/// `<img align="left" width="127">` line pointing at the library's `.assets/` copy).
pub fn seed_body(n: &SeedNote, img_abs: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    for b in &n.blocks {
        match b.t.as_str() {
            "p" | "li" => {
                for line in b.text.split('\n') {
                    out.push(escape_line(line));
                }
            }
            "h" => out.push(format!("## {}", b.text)),
            "code" => out.push(format!("```\n{}\n```", b.text)),
            "img" => out.push(format!("<img src=\"{img_abs}\" width=\"127\" align=\"left\">")),
            _ => {}
        }
    }
    out.join("\n\n")
}

/// `1. …` would parse as an ordered list; escape the dot so it stays literal text.
fn escape_line(line: &str) -> String {
    if let Some(pos) = line.find(". ") {
        if (1..=2).contains(&pos) && line[..pos].chars().all(|c| c.is_ascii_digit()) {
            return format!("{}\\.{}", &line[..pos], &line[pos..]);
        }
    }
    line.to_string()
}

/* ─────────────────────────── note ─────────────────────────── */

/// A note = one `<title>.md` file inside a real folder of the library.
#[derive(Clone, Debug)]
pub struct Note {
    /// Path relative to the library root, e.g. `备忘录/离线安装python包.md`; follows the file
    /// when the title renames it.
    pub id: String,
    /// The folder the file lives in, relative to the library root: `快速备忘录`, `备忘录`,
    /// `QQ/备忘录`, or a user-made folder's directory name.
    pub dir: String,
    pub title: String,
    pub tags: Vec<String>,
    /// `2026/2/28` — shown in the list, parsed from the 时间 property.
    pub date: String,
    /// `17:06` — parsed from the 时间 property.
    pub time: String,
    /// Markdown body, without the front matter.
    pub body: String,
    /// The front matter YAML as the editor's 属性 panel holds it (时间 + tags live here).
    pub yaml: String,
    pub dirty: bool,
    /// File modification time (seconds since the epoch): what 按编辑日期 sorts by.
    pub mtime: u64,
}

fn parse_date(date: &str) -> (u32, u32, u32) {
    let mut it = date.split('/').map(|p| p.parse::<u32>().unwrap_or(0));
    (it.next().unwrap_or(0), it.next().unwrap_or(0), it.next().unwrap_or(0))
}

impl Note {
    pub fn sort_key(&self) -> u32 {
        let (y, m, d) = parse_date(&self.date);
        y * 10000 + m * 100 + d
    }

    /// The note's date and time as local unix seconds (0 when unreadable).
    pub fn timestamp(&self) -> u64 {
        let (y, m, d) = parse_date(&self.date);
        let mut hm = self.time.split(':').map(|p| p.parse::<u32>().unwrap_or(0));
        let (hh, mm) = (hm.next().unwrap_or(0), hm.next().unwrap_or(0));
        chrono::NaiveDate::from_ymd_opt(y as i32, m, d)
            .and_then(|date| date.and_hms_opt(hh, mm, 0))
            .and_then(|dt| dt.and_local_timezone(chrono::Local).single())
            .map(|dt| dt.timestamp().max(0) as u64)
            .unwrap_or(0)
    }

    /// The document's first image — the one its list card shows as the thumbnail: an
    /// `<img src="…">` line or a Markdown `![alt](path)`.
    pub fn first_image(&self) -> Option<String> {
        for line in self.body.lines() {
            if let Some(at) = line.find("<img") {
                let tag = &line[at..];
                if let Some(i) = tag.find("src=") {
                    let rest = tag[i + 4..].trim_start();
                    let quote = rest.chars().next().filter(|c| *c == '"' || *c == '\'');
                    if let Some(q) = quote {
                        let rest = &rest[1..];
                        if let Some(end) = rest.find(q) {
                            let src = rest[..end].trim();
                            if !src.is_empty() {
                                return Some(src.to_string());
                            }
                        }
                    } else if let Some(end) = rest.find(|c: char| c.is_whitespace() || c == '>') {
                        return Some(rest[..end].to_string());
                    }
                }
            }
            if let Some(at) = line.find("![") {
                let rest = &line[at + 2..];
                if let Some(close) = rest.find("](") {
                    let after = &rest[close + 2..];
                    if let Some(end) = after.find(')') {
                        let src = after[..end].trim().trim_matches(['<', '>']);
                        if !src.is_empty() {
                            return Some(src.to_string());
                        }
                    }
                }
            }
        }
        None
    }

    pub fn all_text(&self) -> String {
        format!("{} {} {}", self.title, self.tags.join(" "), self.body)
    }

    /// The whole file text handed to leaf-editor: front matter + body.
    /// The title the note list card shows: the body's first H1 (`# …`, outside code fences),
    /// falling back to the note title (file name / editor title).
    pub fn card_title(&self) -> String {
        let mut fence = false;
        for line in self.body.lines() {
            let t = line.trim_start();
            if t.starts_with("```") || t.starts_with("~~~") {
                fence = !fence;
                continue;
            }
            if fence {
                continue;
            }
            if let Some(rest) = t.strip_prefix("# ") {
                let h = rest.trim();
                if !h.is_empty() {
                    return h.to_string();
                }
            }
        }
        self.title.clone()
    }

    pub fn markdown(&self) -> String {
        let yaml = self.yaml.trim();
        if yaml.is_empty() {
            self.body.clone()
        } else if self.body.trim().is_empty() {
            format!("---\n{yaml}\n---")
        } else {
            format!("---\n{yaml}\n---\n\n{}", self.body)
        }
    }

    /// Take the front matter / body back from the editor: the 属性 panel may have changed 时间 or
    /// tags, so re-read them from the YAML.
    pub fn apply_props(&mut self, yaml: &str) {
        self.yaml = yaml.trim().to_string();
        if let Some((date, time)) = parse_time_prop(&self.yaml) {
            self.date = date;
            self.time = time;
        }
        self.refresh_tags();
    }

    /// A note's tags = the front matter `tags` property first, then the inline `#标签` written
    /// in the body (same rules as leaf-core's `Document::tags` / `props::body_tags`), each once.
    pub fn refresh_tags(&mut self) {
        let mut tags = parse_tags_prop(&self.yaml);
        for t in inline_tags(&self.body) {
            if !tags.iter().any(|x| x.eq_ignore_ascii_case(&t)) {
                tags.push(t);
            }
        }
        self.tags = tags;
    }
}

/* ─────────────────────────── front matter: 时间 / tags ─────────────────────────── */

/// `---\n时间: 2026-02-28 17:06\ntags:\n  - "#Linux"\n---`
pub fn compose_yaml(date: &str, time: &str, tags: &[String]) -> String {
    let (y, m, d) = parse_date(date);
    let mut s = format!("时间: {y:04}-{m:02}-{d:02} {time}");
    if !tags.is_empty() {
        s.push_str("\ntags:");
        for t in tags {
            s.push_str(&format!("\n  - \"{}\"", t.replace('"', "\\\"")));
        }
    }
    s
}

/// `时间: 2026-02-28 17:06` (or `2026-02-28T17:06`) → (`2026/2/28`, `17:06`).
pub fn parse_time_prop(yaml: &str) -> Option<(String, String)> {
    for line in yaml.lines() {
        let l = line.trim();
        let Some(rest) = l.strip_prefix("时间:").or_else(|| l.strip_prefix("time:")) else { continue };
        let v = rest.trim().trim_matches(['"', '\'']);
        let (d, t) = v.split_once([' ', 'T']).unwrap_or((v, "00:00"));
        let mut dp = d.split('-').filter_map(|p| p.parse::<u32>().ok());
        if let (Some(y), Some(m), Some(dd)) = (dp.next(), dp.next(), dp.next()) {
            let time = t.trim().get(0..5).unwrap_or("00:00").to_string();
            return Some((format!("{y}/{m}/{dd}"), time));
        }
    }
    None
}

/// The `tags` property: block list (`tags:\n  - "#Linux"`) or flow list (`tags: ["#Linux"]`).
pub fn parse_tags_prop(yaml: &str) -> Vec<String> {
    let lines: Vec<&str> = yaml.lines().collect();
    let mut tags: Vec<String> = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let l = lines[i].trim_end();
        if let Some(rest) = l.strip_prefix("tags:").or_else(|| l.strip_prefix("标签:")) {
            let rest = rest.trim();
            if let Some(inner) = rest.strip_prefix('[') {
                for it in inner.trim_end_matches(']').split(',') {
                    push_tag(&mut tags, it);
                }
            } else if !rest.is_empty() {
                push_tag(&mut tags, rest);
            } else {
                i += 1;
                while i < lines.len() {
                    let n = lines[i].trim();
                    if let Some(item) = n.strip_prefix("- ") {
                        push_tag(&mut tags, item);
                        i += 1;
                    } else {
                        break;
                    }
                }
                continue;
            }
        }
        i += 1;
    }
    tags.sort();
    tags.dedup();
    tags
}

fn push_tag(tags: &mut Vec<String>, raw: &str) {
    let s = raw.trim().trim_matches(['"', '\'']).trim();
    if s.is_empty() {
        return;
    }
    let norm = if s.starts_with('#') { s.to_string() } else { format!("#{s}") };
    tags.push(norm);
}

/// The `#标签` written inline in the note body — Obsidian / leaf-core rules: `#` at the start of
/// the text, after whitespace or after a full-width mark (`，` `。` …); then letters (incl. CJK),
/// digits, `_`, `-`, `/`; at least one letter (so `#2024`, `#552-1` are not tags) and not a hex
/// colour (`#fff`). Code blocks, inline code and HTML tags are skipped. Returned with the `#`.
pub fn inline_tags(body: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut fence: Option<&str> = None;
    for line in body.lines() {
        let t = line.trim_start();
        if let Some(f) = fence {
            if t.starts_with(f) {
                fence = None;
            }
            continue;
        }
        if t.starts_with("```") {
            fence = Some("```");
            continue;
        }
        if t.starts_with("~~~") {
            fence = Some("~~~");
            continue;
        }
        let cleaned = strip_code_and_html(line);
        for tag in scan_hash_tags(&cleaned) {
            let norm = format!("#{tag}");
            if !out.iter().any(|o| o.eq_ignore_ascii_case(&norm)) {
                out.push(norm);
            }
        }
    }
    out
}

/// Drop inline code spans (`` `…` ``) and HTML tags (`<img …>`) from a line, leaving spaces.
fn strip_code_and_html(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '`' {
            let mut ticks = 1;
            while chars.peek() == Some(&'`') {
                chars.next();
                ticks += 1;
            }
            let mut run = 0;
            while let Some(n) = chars.next() {
                if n == '`' {
                    run += 1;
                    if run == ticks {
                        break;
                    }
                } else {
                    run = 0;
                }
            }
            out.push(' ');
        } else if c == '<' {
            if chars.clone().take_while(|&n| n != '>').all(|n| !n.is_ascii_whitespace() && n != '<') && chars.clone().any(|n| n == '>') {
                for n in chars.by_ref() {
                    if n == '>' {
                        break;
                    }
                }
                out.push(' ');
            } else {
                out.push(c);
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// `#tag` occurrences in one line of text (same scan as leaf-core's `props::tag_spans`).
fn scan_hash_tags(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    if !text.contains('#') {
        return out;
    }
    let mut prev: Option<char> = None;
    for (i, c) in text.char_indices() {
        if c == '#' && prev.is_none_or(|p| p.is_whitespace() || (!p.is_ascii() && !p.is_alphanumeric())) {
            let rest = &text[i + 1..];
            let end = rest.find(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '-' | '/'))).unwrap_or(rest.len());
            let t = rest[..end].trim_end_matches('/');
            if t.chars().any(char::is_alphabetic) && !is_colour(t) {
                out.push(t.to_string());
            }
        }
        prev = Some(c);
    }
    out
}

/// A hex colour after `#` (3, 6 or 8 hex digits with a digit among them, or one letter repeated).
fn is_colour(t: &str) -> bool {
    matches!(t.len(), 3 | 6 | 8)
        && t.chars().all(|c| c.is_ascii_hexdigit())
        && (t.chars().any(|c| c.is_ascii_digit()) || t.chars().all(|c| c.eq_ignore_ascii_case(&t.chars().next().unwrap_or(' '))))
}

/// Rewrite a note's front matter with the given `tags` property (all other lines kept; an
/// empty list drops the property). Used by the note context menu's 标签 submenu.
pub fn yaml_with_tags(yaml: &str, tags: &[String]) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut skipping = false;
    for line in yaml.lines() {
        let t = line.trim_end();
        if skipping {
            if line.starts_with([' ', '\t']) && line.trim_start().starts_with("- ") {
                continue;
            }
            skipping = false;
        }
        if t.starts_with("tags:") || t.starts_with("标签:") {
            skipping = true;
            continue;
        }
        out.push(t.to_string());
    }
    if !tags.is_empty() {
        out.push("tags:".to_string());
        for t in tags {
            out.push(format!("  - \"{}\"", t.replace('"', "\\\"")));
        }
    }
    out.join("\n")
}

/// Notes matching a 文档库内搜索 query: whitespace-separated terms; `tag:名称` (any case, `#`
/// optional) matches a tag, every other term is a substring of title / tags / body; newest
/// first.
pub fn search_notes<'a>(notes: &'a [Note], q: &str) -> Vec<&'a Note> {
    let mut tags: Vec<String> = Vec::new();
    let mut words: Vec<String> = Vec::new();
    for tok in q.split_whitespace() {
        if let Some(t) = tok.strip_prefix("tag:") {
            let t = t.trim_start_matches('#').trim();
            if !t.is_empty() {
                tags.push(format!("#{t}"));
            }
        } else {
            words.push(tok.to_lowercase());
        }
    }
    let mut v: Vec<&Note> = notes
        .iter()
        .filter(|n| {
            if !tags.iter().all(|t| n.tags.iter().any(|x| x.eq_ignore_ascii_case(t))) {
                return false;
            }
            if words.is_empty() {
                return true;
            }
            let hay = format!("{} {} {}", n.title, n.tags.join(" "), n.body).to_lowercase();
            words.iter().all(|w| hay.contains(w))
        })
        .collect();
    v.sort_by(|a, b| b.sort_key().cmp(&a.sort_key()));
    v
}

/// Sidebar tag order: every distinct tag (case-insensitive, as leaf-core treats them) across
/// the notes, the prototype's three first with their canonical spelling, the rest alphabetical.
pub fn ordered_tags<'a>(notes: impl Iterator<Item = &'a Note>) -> Vec<String> {
    let mut all: Vec<String> = Vec::new();
    for n in notes {
        for t in &n.tags {
            if !all.iter().any(|x| x.eq_ignore_ascii_case(t)) {
                all.push(t.clone());
            }
        }
    }
    let proto = ["#Linux", "#python", "#rust"];
    let mut out: Vec<String> = proto
        .iter()
        .filter(|p| all.iter().any(|t| t.eq_ignore_ascii_case(p)))
        .map(|p| p.to_string())
        .collect();
    let mut rest: Vec<String> = all.into_iter().filter(|t| !proto.iter().any(|p| t.eq_ignore_ascii_case(p))).collect();
    rest.sort();
    out.extend(rest);
    out
}

/* ─────────────────────────── file names (Quiet.md rules) ─────────────────────────── */

/// Quiet.md's `layout::file_name_for`: illegal characters become their full-width forms, control
/// characters spaces, whitespace collapsed, no leading `.`/trailing dot or space, ≤120 bytes,
/// empty → 未命名.
pub fn file_name(title: &str) -> String {
    const ILLEGAL: [(char, char); 9] = [
        ('/', '／'), ('\\', '＼'), (':', '：'), ('*', '＊'), ('?', '？'), ('"', '＂'), ('<', '＜'), ('>', '＞'), ('|', '｜'),
    ];
    let mapped: String = title
        .chars()
        .map(|c| ILLEGAL.iter().find(|(a, _)| *a == c).map(|(_, b)| *b).unwrap_or(if c.is_control() { ' ' } else { c }))
        .collect();
    let s = mapped.split_whitespace().collect::<Vec<_>>().join(" ");
    let s = s.trim_matches(['.', ' ']);
    let mut s = if s.is_empty() { "未命名".to_string() } else { s.to_string() };
    if s.len() > 120 {
        let mut end = 120;
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        s.truncate(end);
        s = s.trim_end_matches(['.', ' ']).to_string();
    }
    s
}

/// Display title for a note file stem: 快速备忘录's auto timestamps are saved as file names with
/// full-width separators (`2026／12／31 14：49`, because `/` and `:` cannot appear in a file
/// name); show them with the plain ASCII symbols the timestamp was written with.
pub fn display_title(dir: &str, stem: &str) -> String {
    if dir == "快速备忘录" {
        stem.replace('／', "/").replace('：', ":")
    } else {
        stem.to_string()
    }
}

/// `base (2)`, `base (3)` … — a duplicate's numbered file name.
pub fn numbered(base: &str, n: u32) -> String {
    format!("{base} ({n})")
}

/* ─────────────────────────── document properties (front matter) ─────────────────────────── */

/// The kinds of property a document's front matter can hold — the same six types leaf-editor's
/// 属性 panel offers：文本 / 列表 / 数字 / 复选框 / 日期 / 日期和时间.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PropKind {
    Text,
    List,
    Number,
    Check,
    Date,
    DateTime,
}

impl PropKind {
    pub fn type_id(self) -> &'static str {
        match self {
            PropKind::Text => "text",
            PropKind::List => "list",
            PropKind::Number => "number",
            PropKind::Check => "check",
            PropKind::Date => "date",
            PropKind::DateTime => "datetime",
        }
    }
    pub fn from_type_id(s: &str) -> PropKind {
        match s {
            "list" => PropKind::List,
            "number" => PropKind::Number,
            "check" => PropKind::Check,
            "date" => PropKind::Date,
            "datetime" => PropKind::DateTime,
            _ => PropKind::Text,
        }
    }
}

/// A property's value in a note.
#[derive(Clone, Debug, PartialEq)]
pub enum PropVal {
    Text(String),
    List(Vec<String>),
    Number(f64),
    Check(bool),
    /// `YYYY-MM-DD`
    Date(String),
    /// `YYYY-MM-DD HH:MM` (or with `T`)
    DateTime(String),
}

/// Whether `s` looks like `YYYY-MM-DD`.
fn is_date(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && b.iter().enumerate().all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit())
}

/// `YYYY-MM-DD HH:MM` or `YYYY-MM-DDTHH:MM`.
fn is_datetime(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() < 16 || !is_date(&s[..10]) || !matches!(b[10], b' ' | b'T') {
        return false;
    }
    let t = &s[11..16];
    let tb = t.as_bytes();
    tb.len() == 5 && tb[2] == b':' && tb[0].is_ascii_digit() && tb[1].is_ascii_digit() && tb[3].is_ascii_digit() && tb[4].is_ascii_digit()
}

fn unquote(s: &str) -> String {
    let t = s.trim();
    if t.len() >= 2 && ((t.starts_with('"') && t.ends_with('"')) || (t.starts_with('\'') && t.ends_with('\''))) {
        t[1..t.len() - 1].to_string()
    } else {
        t.to_string()
    }
}

/// Parse a note's YAML-lite front matter into `(key, value, kind)`s — the subset leaf-core
/// writes: `key: value` scalars and block (`- item`) or flow (`[a, b]`) lists.
pub fn parse_yaml_props(yaml: &str) -> Vec<(String, PropVal, PropKind)> {
    let lines: Vec<&str> = yaml.lines().collect();
    let mut out: Vec<(String, PropVal, PropKind)> = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim_end();
        if trimmed.is_empty() || trimmed.starts_with('#') || line.starts_with([' ', '\t', '-']) {
            i += 1;
            continue;
        }
        let Some(colon) = trimmed.find(':') else {
            i += 1;
            continue;
        };
        let key = trimmed[..colon].trim().to_string();
        if key.is_empty() {
            i += 1;
            continue;
        }
        let raw = trimmed[colon + 1..].trim();
        let mut items: Vec<String> = Vec::new();
        if raw.is_empty() {
            // Block list under the key?
            let mut j = i + 1;
            while j < lines.len() {
                let l = lines[j];
                if l.starts_with([' ', '\t']) && l.trim_start().starts_with("- ") {
                    items.push(unquote(l.trim_start()[2..].trim()));
                    j += 1;
                } else if l.trim().is_empty() {
                    j += 1;
                } else {
                    break;
                }
            }
            if !items.is_empty() {
                out.push((key, PropVal::List(items.clone()), PropKind::List));
                i = j;
                continue;
            }
            out.push((key.clone(), PropVal::Text(String::new()), PropKind::Text));
            i += 1;
            continue;
        }
        if let Some(inner) = raw.strip_prefix('[').and_then(|r| r.strip_suffix(']')) {
            let list: Vec<String> = inner.split(',').map(|x| unquote(x.trim())).filter(|x| !x.is_empty()).collect();
            out.push((key, PropVal::List(list), PropKind::List));
        } else if raw.eq_ignore_ascii_case("true") || raw.eq_ignore_ascii_case("false") {
            out.push((key, PropVal::Check(raw.eq_ignore_ascii_case("true")), PropKind::Check));
        } else if is_datetime(raw) {
            out.push((key, PropVal::DateTime(raw.to_string()), PropKind::DateTime));
        } else if is_date(raw) {
            out.push((key, PropVal::Date(raw.to_string()), PropKind::Date));
        } else if let Ok(n) = raw.parse::<f64>() {
            out.push((key, PropVal::Number(n), PropKind::Number));
        } else {
            out.push((key, PropVal::Text(unquote(raw)), PropKind::Text));
        }
        i += 1;
    }
    out
}

/// One property of a note by its front-matter key. `tags` is the note's tags (front matter +
/// inline `#标签`, as everywhere else in the app).
pub fn note_prop(n: &Note, key: &str) -> Option<PropVal> {
    if key == "tags" || key == "tag" {
        return Some(PropVal::List(n.tags.clone()));
    }
    parse_yaml_props(&n.yaml).into_iter().find(|(k, _, _)| k == key).map(|(_, v, _)| v)
}

/// The library's properties, for the smart-folder field menu: `tags` (list) first, then `时间`
/// (日期和时间), then every other front-matter key found in the notes, alphabetically.
pub fn library_props<'a>(notes: impl Iterator<Item = &'a Note>) -> Vec<(String, PropKind)> {
    let mut out: Vec<(String, PropKind)> = vec![("tags".to_string(), PropKind::List), ("时间".to_string(), PropKind::DateTime)];
    let mut extra: Vec<(String, PropKind)> = Vec::new();
    for n in notes {
        for (k, _, kind) in parse_yaml_props(&n.yaml) {
            if out.iter().any(|(x, _)| *x == k) || extra.iter().any(|(x, _)| *x == k) {
                continue;
            }
            extra.push((k, kind));
        }
    }
    extra.sort_by(|a, b| a.0.cmp(&b.0));
    out.extend(extra);
    out
}

/// Split a filter's typed value: whitespace / commas / semicolons separate items; for the
/// `tags` property each gets a leading `#`.
pub fn parse_list_query(text: &str, tags: bool) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for part in text.split(|c: char| c.is_whitespace() || matches!(c, ',' | '，' | ';' | '；')) {
        let t = part.trim();
        if t.is_empty() {
            continue;
        }
        let norm = if tags {
            let bare = t.trim_start_matches('#').trim();
            if bare.is_empty() {
                continue;
            }
            format!("#{bare}")
        } else {
            t.to_string()
        };
        if !out.iter().any(|x| x.eq_ignore_ascii_case(&norm)) {
            out.push(norm);
        }
    }
    out
}

/// Whether a date key (`YYYYMMDD` as a number) satisfies a relative-date operator.
fn relative_date_hit(key: i64, op: &str) -> bool {
    let today = chrono::Local::now().date_naive();
    let k = |d: chrono::NaiveDate| d.format("%Y%m%d").to_string().parse::<i64>().unwrap_or(0);
    let today_key = k(today);
    match op {
        "yesterday" => key == k(today - chrono::Duration::days(1)),
        "last7" => key >= k(today - chrono::Duration::days(6)) && key <= today_key,
        "last30" => key >= k(today - chrono::Duration::days(29)) && key <= today_key,
        "thisyear" => key / 10000 == today_key / 10000,
        _ => key == today_key,
    }
}

fn date_key(s: &str) -> Option<i64> {
    let d = s.split([' ', 'T']).next()?;
    if !is_date(d) {
        return None;
    }
    d.replace('-', "").parse::<i64>().ok()
}

/* ─────────────────────────── smart folders ─────────────────────────── */

/// One condition of a smart folder, as saved in `.apple-notes/smart-folders.json`.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum CondDef {
    /// Legacy: 标签 with a tag list (`op` all / any).
    Tag { op: String, tags: Vec<String> },
    /// Legacy: 创建日期 relative to today.
    Created { when: String },
    /// A condition on one of the document's properties (文本 / 列表 / 数字 / 复选框 / 日期 / 日期和时间).
    Prop { key: String, ty: String, op: String, value: String },
}

/// A saved smart folder: a name, whether the conditions all (or any) must match, and the
/// conditions themselves.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SmartFolderDef {
    pub name: String,
    pub all: bool,
    #[serde(default)]
    pub conds: Vec<CondDef>,
}

impl SmartFolderDef {
    pub fn matches(&self, n: &Note) -> bool {
        if self.conds.is_empty() {
            return false;
        }
        let hit = |c: &CondDef| match c {
            CondDef::Tag { op, tags } => {
                if tags.is_empty() {
                    return false;
                }
                let has = |t: &String| n.tags.iter().any(|x| x.eq_ignore_ascii_case(t));
                if op == "all" { tags.iter().all(has) } else { tags.iter().any(has) }
            }
            CondDef::Created { when } => relative_date_hit(n.sort_key() as i64, when),
            CondDef::Prop { key, ty, op, value } => {
                let Some(val) = note_prop(n, key) else { return false };
                match PropKind::from_type_id(ty) {
                    PropKind::List => {
                        let is_tags = key == "tags" || key == "tag";
                        let want = parse_list_query(value, is_tags);
                        if want.is_empty() {
                            return false;
                        }
                        let items: Vec<String> = match val {
                            PropVal::List(v) => v,
                            PropVal::Text(t) if !t.is_empty() => vec![t],
                            _ => Vec::new(),
                        };
                        let eq = |x: &str, w: &str| if is_tags {
                            x.trim_start_matches('#').eq_ignore_ascii_case(w.trim_start_matches('#'))
                        } else {
                            x.eq_ignore_ascii_case(w)
                        };
                        let has = |w: &String| items.iter().any(|x| eq(x, w));
                        if op == "any" { want.iter().any(has) } else { want.iter().all(has) }
                    }
                    PropKind::Text => {
                        let t = match val {
                            PropVal::Text(t) => t,
                            PropVal::Number(x) => format!("{x}"),
                            _ => String::new(),
                        };
                        let v = value.trim();
                        match op.as_str() {
                            "is" => t.trim().eq_ignore_ascii_case(v),
                            "not" => !t.trim().eq_ignore_ascii_case(v),
                            _ => t.to_lowercase().contains(&v.to_lowercase()),
                        }
                    }
                    PropKind::Number => {
                        let PropVal::Number(num) = val else { return false };
                        let Ok(v) = value.trim().parse::<f64>() else { return false };
                        match op.as_str() {
                            "gt" => num > v,
                            "lt" => num < v,
                            _ => (num - v).abs() < 1e-9,
                        }
                    }
                    PropKind::Check => {
                        let b = matches!(val, PropVal::Check(true));
                        if op == "off" { !b } else { b }
                    }
                    PropKind::Date | PropKind::DateTime => {
                        let s = match val {
                            PropVal::Date(s) | PropVal::DateTime(s) => s,
                            PropVal::Text(s) => s,
                            _ => return false,
                        };
                        let Some(k) = date_key(&s) else { return false };
                        match op.as_str() {
                            // relative operators (older saved filters)
                            "today" | "yesterday" | "last7" | "last30" | "thisyear" => relative_date_hit(k, op),
                            "before" | "after" => {
                                // the typed date: `YYYY-MM-DD`, also accepting `/` and a trailing time
                                let v = value.trim().replace('/', "-");
                                let Some(target) = date_key(&v) else { return false };
                                if op == "before" { k < target } else { k > target }
                            }
                            _ => {
                                let v = value.trim().replace('/', "-");
                                date_key(&v).is_some_and(|target| k == target)
                            }
                        }
                    }
                }
            }
        };
        if self.all { self.conds.iter().all(hit) } else { self.conds.iter().any(hit) }
    }
}

/* ─────────────────────────── folders ─────────────────────────── */

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FolderId {
    Quick,
    All,
    Memo,
    Python,
    Rust,
    Linux,
    Qq,
}

impl FolderId {
    /// Name shown in the list header.
    pub fn name(self) -> &'static str {
        match self {
            FolderId::Quick => "快速备忘录",
            FolderId::All => "iCloud 全部",
            FolderId::Memo => "备忘录",
            FolderId::Python => "Python",
            FolderId::Rust => "Rust",
            FolderId::Linux => "Linux",
            FolderId::Qq => "备忘录",
        }
    }

    /// The stable id of a built-in smart folder (key of its rename/edit overrides).
    pub fn smart_id(self) -> Option<&'static str> {
        match self {
            FolderId::Python => Some("Python"),
            FolderId::Rust => Some("Rust"),
            FolderId::Linux => Some("Linux"),
            _ => None,
        }
    }

    /// The built-in smart folders' own definitions (a tag query on `#python` / `#rust` / `#Linux`).
    pub fn smart_def(self) -> Option<SmartFolderDef> {
        let (id, tag) = match self {
            FolderId::Python => ("Python", "python"),
            FolderId::Rust => ("Rust", "rust"),
            FolderId::Linux => ("Linux", "Linux"),
            _ => return None,
        };
        Some(SmartFolderDef {
            name: id.to_string(),
            all: true,
            conds: vec![CondDef::Prop { key: "tags".into(), ty: "list".into(), op: "all".into(), value: tag.to_string() }],
        })
    }

    pub fn emoji(self) -> Option<&'static str> {
        match self {
            FolderId::Python => Some("🐍"),
            FolderId::Rust => Some("🦀"),
            FolderId::Linux => Some("🐧"),
            _ => None,
        }
    }

    pub fn matches(self, n: &Note) -> bool {
        let has = |t: &str| n.tags.iter().any(|x| x.eq_ignore_ascii_case(t));
        match self {
            FolderId::Quick => n.dir == "快速备忘录",
            // iCloud全部: every folder of the iCloud library (备忘录 and user folders); 备忘录 is
            // only the default 备忘录 folder itself (the two used to match the same notes).
            FolderId::All => n.dir.starts_with("iCloud/"),
            FolderId::Memo => n.dir == "iCloud/备忘录",
            FolderId::Python => has("#python"),
            FolderId::Rust => has("#rust"),
            FolderId::Linux => has("#Linux"),
            FolderId::Qq => n.dir == "QQ/备忘录",
        }
    }
}

#[cfg(test)]
mod smart_filter_tests {
    use super::*;

    fn note(dir: &str, title: &str, yaml: &str, body: &str) -> Note {
        let mut n = Note {
            id: format!("{dir}/{title}.md"),
            dir: dir.into(),
            title: title.into(),
            tags: Vec::new(),
            date: "2026/1/1".into(),
            time: "00:00".into(),
            body: body.into(),
            yaml: yaml.into(),
            dirty: false,
            mtime: 0,
        };
        if let Some((d, t)) = parse_time_prop(yaml) {
            n.date = d;
            n.time = t;
        }
        n.refresh_tags();
        n
    }

    #[test]
    fn search_query_tag_and_words() {
        let a = note("备忘录", "Rust 笔记", "时间: 2026-12-30 10:00\ntags:\n  - \"#Linux\"\n  - \"#rust\"", "学习借用检查");
        let b = note("备忘录", "Python 笔记", "时间: 2026-12-01 10:00\ntags:\n  - \"#python\"", "学习 Linux 命令");
        let notes = vec![a, b];
        let ids = |q: &str| search_notes(&notes, q).into_iter().map(|n| n.title.clone()).collect::<Vec<_>>();
        assert_eq!(ids("tag:Linux"), vec!["Rust 笔记"]); // inline tags count? `b` has Linux in body not tag
        assert_eq!(ids("tag:linux"), vec!["Rust 笔记"]);
        assert_eq!(ids("tag:#rust"), vec!["Rust 笔记"]);
        assert_eq!(ids("tag:python"), vec!["Python 笔记"]);
        assert_eq!(ids("tag:Linux 学习"), vec!["Rust 笔记"]);
        // plain word: hits the Rust note's tag and the Python note's body; newest first
        assert_eq!(ids("Linux"), vec!["Rust 笔记", "Python 笔记"]);
        assert_eq!(ids("tag:Linux 借用"), vec!["Rust 笔记"]);
        assert!(ids("tag:不存在").is_empty());
    }

    #[test]
    fn parses_property_types() {
        let yaml = "时间: 2026-12-30 12:00\ntags:\n  - \"#测试\"\n作者: 张三\n评分: 5\n完成: true\n截止: 2026-12-30\n别名: [a, b]";
        let props = parse_yaml_props(yaml);
        let kinds: Vec<(&str, PropKind)> = props.iter().map(|(k, _, kind)| (k.as_str(), *kind)).collect();
        assert_eq!(
            kinds,
            vec![("时间", PropKind::DateTime), ("tags", PropKind::List), ("作者", PropKind::Text), ("评分", PropKind::Number), ("完成", PropKind::Check), ("截止", PropKind::Date), ("别名", PropKind::List)]
        );
        assert_eq!(props[0].1, PropVal::DateTime("2026-12-30 12:00".into()));
        assert_eq!(props[4].1, PropVal::Check(true));
        assert_eq!(props[3].1, PropVal::Number(5.0));
    }

    #[test]
    fn library_props_order() {
        let n = note("备忘录", "a", "时间: 2026-12-30 12:00\ntags:\n  - \"#x\"\n作者: 张三\n评分: 5", "");
        let keys: Vec<String> = library_props(std::iter::once(&n)).into_iter().map(|(k, _)| k).collect();
        assert_eq!(keys[0], "tags");
        assert_eq!(keys[1], "时间");
        assert!(keys.contains(&"作者".to_string()) && keys.contains(&"评分".to_string()));
    }

    #[test]
    fn icloud_all_vs_memo() {
        let a = note("iCloud/备忘录", "a", "时间: 2026-12-30 10:00", "");
        let b = note("iCloud/工作", "b", "时间: 2026-12-30 10:00", "");
        assert!(FolderId::All.matches(&a) && FolderId::All.matches(&b));
        assert!(FolderId::Memo.matches(&a) && !FolderId::Memo.matches(&b));
    }

    #[test]
    fn matches_every_property_type() {
        let n = note(
            "备忘录",
            "a",
            "时间: 2026-11-18 10:43\ntags:\n  - \"#Linux\"\n  - \"#python\"\n作者: 张三丰\n评分: 5\n完成: true\n截止: 2026-12-30",
            "正文",
        );
        let none = note("备忘录", "b", "时间: 2026-03-04 14:20\ntags:\n  - \"#Linux\"\n作者: 李四\n评分: 3\n完成: false\n截止: 2026-12-01", "");
        let prop = |k: &str, ty: &str, op: &str, v: &str, all: bool| SmartFolderDef {
            name: "s".into(),
            all,
            conds: vec![CondDef::Prop { key: k.into(), ty: ty.into(), op: op.into(), value: v.into() }],
        };
        // 列表 / tags
        assert!(prop("tags", "list", "all", "Linux #python", true).matches(&n));
        assert!(!prop("tags", "list", "all", "Linux rust", true).matches(&n));
        assert!(prop("tags", "list", "any", "rust python", true).matches(&n));
        assert!(!prop("tags", "list", "any", "rust go", true).matches(&n));
        // 日期和时间 comparisons
        assert!(prop("时间", "datetime", "is", "2026-11-18", true).matches(&n));
        assert!(!prop("时间", "datetime", "is", "2026-11-19", true).matches(&n));
        assert!(prop("时间", "datetime", "after", "2026-11-01", true).matches(&n));
        assert!(!prop("时间", "datetime", "after", "2026-12-01", true).matches(&n));
        assert!(prop("时间", "datetime", "before", "2026/12/01", true).matches(&n)); // slash accepted
        assert!(prop("截止", "date", "is", "2026-12-30", true).matches(&n));
        // 文本
        assert!(prop("作者", "text", "contains", "三", true).matches(&n));
        assert!(prop("作者", "text", "is", "张三丰", true).matches(&n));
        assert!(prop("作者", "text", "not", "李四", true).matches(&n));
        // 数字
        assert!(prop("评分", "number", "eq", "5", true).matches(&n));
        assert!(prop("评分", "number", "gt", "4", true).matches(&n));
        assert!(!prop("评分", "number", "gt", "5", true).matches(&n));
        assert!(prop("评分", "number", "lt", "6", true).matches(&n));
        // 复选框
        assert!(prop("完成", "check", "on", "", true).matches(&n));
        assert!(!prop("完成", "check", "on", "", true).matches(&none));
        assert!(prop("完成", "check", "off", "", true).matches(&none));
        // AND / OR over two conditions (tags + 时间)
        let both = SmartFolderDef {
            name: "s".into(),
            all: true,
            conds: vec![
                CondDef::Prop { key: "tags".into(), ty: "list".into(), op: "all".into(), value: "Linux".into() },
                CondDef::Prop { key: "时间".into(), ty: "datetime".into(), op: "is".into(), value: "2026-11-18".into() },
            ],
        };
        assert!(both.matches(&n) && !both.matches(&none));
        let any = SmartFolderDef { all: false, ..both };
        assert!(any.matches(&n) && any.matches(&none));
        // legacy conditions still work
        let legacy = SmartFolderDef { name: "l".into(), all: true, conds: vec![CondDef::Tag { op: "all".into(), tags: vec!["#Linux".into()] }] };
        assert!(legacy.matches(&n) && legacy.matches(&none));
        // unparseable date value never matches
        assert!(!prop("时间", "datetime", "is", "abc", true).matches(&n));
    }
}


/// A link/picture path as written in Markdown (`%20` for spaces, …) back to a plain path.
pub fn decode_url_path(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = |b: u8| (b as char).to_digit(16);
            if let (Some(h), Some(l)) = (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| s.to_string())
}

/// Spaces percent-encoded, as Markdown links to local files write them.
pub fn encode_url_path(s: &str) -> String {
    s.replace('%', "%25").replace(' ', "%20")
}
