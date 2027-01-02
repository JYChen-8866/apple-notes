//! Port of SSHYard `internal/ai/audit/log.go` + `prune.go`: the local JSONL log of AI actions.
//! Files live in `<dataDir>/ai-audit/YYYY-MM.jsonl`, one JSON object per line. A line never
//! contains file contents, command output or secrets. A month file is deleted only when that
//! whole month is older than the retention window (default 90 days).

use crate::ai::policy::{AuditRecord, Auditor};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// The retention window when the caller passes zero or a negative number.
pub const DEFAULT_RETENTION_DAYS: i64 = 90;

pub fn normalize_retention(days: i64) -> i64 {
    if days <= 0 {
        DEFAULT_RETENTION_DAYS
    } else {
        days
    }
}

/// Appends audit records. Safe for concurrent `record` calls.
pub struct Log {
    dir: PathBuf,
    mu: Mutex<()>,
}

impl Log {
    /// Writes under `data_dir/ai-audit`.
    pub fn new(data_dir: &Path) -> Self {
        Log { dir: data_dir.join("ai-audit"), mu: Mutex::new(()) }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn month_path(&self, time: &str) -> PathBuf {
        let month = month_of_time(time);
        self.dir.join(format!("{month}.jsonl"))
    }

    fn ready(&self) -> Result<(), String> {
        fs::create_dir_all(&self.dir).map_err(|e| err_string(&e))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&self.dir, fs::Permissions::from_mode(0o700));
        }
        Ok(())
    }

    fn open(&self, time: &str) -> Result<fs::File, String> {
        self.ready()?;
        let path = self.month_path(time);
        let f = OpenOptions::new().append(true).create(true).open(&path).map_err(|e| err_string(&e))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = f.set_permissions(fs::Permissions::from_mode(0o600));
        }
        Ok(f)
    }

    /// Open for appending, creating when needed, the month file of a record made at `at`.
    pub fn prepare_at(&self, at: &str) -> Result<(), String> {
        let _g = self.mu.lock().unwrap();
        let f = self.open(at)?;
        f.sync_all().map_err(|e| err_string(&e))?;
        Ok(())
    }

    /// Append one line to the month file of `r.time`.
    pub fn record(&self, r: AuditRecord) -> Result<(), String> {
        let _g = self.mu.lock().unwrap();
        let mut f = self.open(&r.time)?;
        let mut line = serde_json::to_string(&r).map_err(|e| e.to_string())?;
        line.push('\n');
        f.write_all(line.as_bytes()).map_err(|e| err_string(&e))?;
        f.sync_all().map_err(|e| err_string(&e))?;
        Ok(())
    }

    /// Read every well-formed record from the log, oldest month first. A malformed line is
    /// skipped.
    pub fn read_all(&self) -> Vec<AuditRecord> {
        let _g = self.mu.lock().unwrap();
        let mut out = Vec::new();
        for name in month_files(&self.dir) {
            let Ok(text) = fs::read_to_string(self.dir.join(&name)) else { continue };
            for raw in text.lines() {
                let raw = raw.trim();
                if raw.is_empty() {
                    continue;
                }
                if let Ok(rec) = serde_json::from_str::<AuditRecord>(raw) {
                    if !rec.time.is_empty() {
                        out.push(rec);
                    }
                }
            }
        }
        out
    }

    /// Delete month files whose next month starts at or before `now - days`. Other files are
    /// left in place. `now_ym` is the current year-month as `(year, month)`.
    pub fn prune(&self, now_ym: (i32, u32), days: i64) -> Result<(), String> {
        let days = normalize_retention(days);
        let _g = self.mu.lock().unwrap();
        let Ok(entries) = fs::read_dir(&self.dir) else { return Ok(()) };
        let mut cutoff = chrono::NaiveDate::from_ymd_opt(now_ym.0, now_ym.1, 1)
            .unwrap_or_else(|| chrono::Local::now().date_naive())
            - chrono::Duration::days(days);
        // The next month of a candidate file starts at (year, month+1, 1).
        let _ = &mut cutoff;
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            let Some((year, month)) = month_of_name(&name) else { continue };
            if !e.path().is_file() {
                continue;
            }
            let next = if month == 12 {
                chrono::NaiveDate::from_ymd_opt(year + 1, 1, 1)
            } else {
                chrono::NaiveDate::from_ymd_opt(year, month + 1, 1)
            };
            let Some(next) = next else { continue };
            if next > cutoff {
                continue;
            }
            let _ = fs::remove_file(e.path());
        }
        Ok(())
    }
}

impl Auditor for Log {
    fn record(&self, rec: AuditRecord) -> Result<(), String> {
        Log::record(self, rec)
    }

    fn prepare(&self, at: &str) -> Result<(), String> {
        self.prepare_at(at)
    }
}

fn err_string(e: &std::io::Error) -> String {
    match e.kind() {
        std::io::ErrorKind::PermissionDenied => "permission denied".into(),
        _ => e.to_string(),
    }
}

/// The audit month of an RFC3339 timestamp: `YYYY-MM` (falls back to the current month).
fn month_of_time(time: &str) -> String {
    if time.len() >= 7 {
        let head = &time[..7];
        let bytes = head.as_bytes();
        if bytes[4] == b'-' && bytes[..4].iter().all(|b| b.is_ascii_digit()) && bytes[5..7].iter().all(|b| b.is_ascii_digit()) {
            return head.to_string();
        }
    }
    chrono::Local::now().format("%Y-%m").to_string()
}

fn month_of_name(name: &str) -> Option<(i32, u32)> {
    let stem = name.strip_suffix(".jsonl")?;
    if stem.len() != 7 || stem.as_bytes()[4] != b'-' {
        return None;
    }
    let year: i32 = stem[..4].parse().ok()?;
    let month: u32 = stem[5..7].parse().ok()?;
    if !(1..=12).contains(&month) {
        return None;
    }
    Some((year, month))
}

fn month_files(dir: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(dir) else { return Vec::new() };
    let mut names: Vec<String> = entries
        .flatten()
        .filter(|e| e.path().is_file())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|n| month_of_name(n).is_some())
        .collect();
    names.sort();
    names
}
