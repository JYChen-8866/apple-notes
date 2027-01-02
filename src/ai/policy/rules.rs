//! Notes-adapted replacement for SSHYard's shell / path rule tables (`rules.go`, `shell.go`,
//! `paths.go`, `readonly.go`, `awk.go`): grades the notes assistant's tools instead of SSH
//! commands. The tool name and arguments are untrusted input; the grade only decides how the
//! gate treats the call (allow, ask the user, or ask the review model).

use super::{rank, Action, Grade, Risk, Scope};

/// Read-only tools: they never change the library.
pub const READ_TOOLS: &[&str] = &["get_context", "get_selection", "read_note", "search_notes", "list_notes"];
/// Low-write tools: they edit the current editor selection (reversible with ⌘Z).
pub const LOW_WRITE_TOOLS: &[&str] = &["replace_selection", "insert_after_selection"];
/// Write tools: they replace a note body or create a new note.
pub const WRITE_TOOLS: &[&str] = &["replace_note_body", "create_note"];

pub fn is_read_tool(name: &str) -> bool {
    READ_TOOLS.contains(&name)
}
pub fn is_low_write_tool(name: &str) -> bool {
    LOW_WRITE_TOOLS.contains(&name)
}
pub fn is_write_tool(name: &str) -> bool {
    WRITE_TOOLS.contains(&name)
}
pub fn is_known_tool(name: &str) -> bool {
    is_read_tool(name) || is_low_write_tool(name) || is_write_tool(name)
}

fn unk(why: &str) -> Grade {
    Grade { category: "unknown".into(), risk: Risk::Unknown, prefix: String::new(), why: why.into() }
}

/// Keep the higher grade ("highest wins"); equal rank keeps the earlier grade unless the later
/// one has the more severe category.
fn better(a: Grade, b: Grade) -> Grade {
    if rank(b.risk) > rank(a.risk) {
        b
    } else {
        a
    }
}

/// A note id / folder path is untrusted: refuse traversal, absolute paths and control chars.
fn path_problem(p: &str) -> Option<&'static str> {
    if p.contains("..") || p.starts_with('/') || p.contains('\\') || p.contains('\0') || p.contains(['\r', '\n']) {
        return Some("unsafe path");
    }
    None
}

/// True when the path points into the app's hidden configuration directory or the editor's
/// internal state: the assistant must never read or write there.
fn sensitive_path(p: &str) -> bool {
    let pl = p.to_lowercase();
    pl.contains("/.conf") || pl.starts_with(".conf") || pl.contains("/.apple-notes") || pl.starts_with(".apple-notes")
}

pub fn classify(a: &Action, scope: &Scope) -> Grade {
    let tool = a.tool.trim().to_ascii_lowercase();
    let path = a.path.trim();
    let _ = scope;
    match tool.as_str() {
        "get_context" | "get_selection" => Grade {
            category: "read".into(),
            risk: Risk::ReadOnly,
            prefix: tool.clone(),
            why: tool,
        },
        "read_note" | "search_notes" | "list_notes" => {
            if !path.is_empty() {
                if let Some(why) = path_problem(path) {
                    return unk(why);
                }
                if sensitive_path(path) {
                    return Grade { category: "sensitive-read".into(), risk: Risk::Medium, prefix: tool, why: "internal path".into() };
                }
            }
            Grade { category: "read".into(), risk: Risk::ReadOnly, prefix: tool.clone(), why: tool }
        }
        "replace_selection" | "insert_after_selection" => {
            if !path.is_empty() {
                if let Some(why) = path_problem(path) {
                    return unk(why);
                }
            }
            Grade { category: "low-write".into(), risk: Risk::Low, prefix: tool.clone(), why: tool }
        }
        "replace_note_body" => {
            if path.is_empty() {
                return unk("missing note id");
            }
            if let Some(why) = path_problem(path) {
                return unk(why);
            }
            if sensitive_path(path) {
                return unk("internal path");
            }
            better(
                Grade { category: "write".into(), risk: Risk::Medium, prefix: tool.clone(), why: tool.clone() },
                Grade { category: "write".into(), risk: Risk::Medium, prefix: "notes".into(), why: "note body rewrite".into() },
            )
        }
        "create_note" => {
            if !path.is_empty() {
                if let Some(why) = path_problem(path) {
                    return unk(why);
                }
                if sensitive_path(path) {
                    return unk("internal path");
                }
            }
            Grade { category: "write".into(), risk: Risk::Medium, prefix: tool.clone(), why: "create note".into() }
        }
        "" => unk("empty action"),
        _ => {
            if let Some(why) = path_problem(path) {
                return unk(why);
            }
            unk("unrecognized tool")
        }
    }
}
