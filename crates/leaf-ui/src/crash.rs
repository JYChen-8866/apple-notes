//! Crash breadcrumbs: a no-op outside the Quiet shell (upstream `crash.rs`).
pub fn crumb(_what: &'static str, _which: &'static str) {}
