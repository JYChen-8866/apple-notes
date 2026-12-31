//! Logging seam: upstream's `logging.rs` writes to a log file; here to stderr.
use std::io::Write as _;
pub const NO_SUCH_FAMILY: &str = "Quiet: no such family";
pub fn write(line: &str) { let _ = writeln!(std::io::stderr(), "{line}"); }
