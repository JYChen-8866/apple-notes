//! Live patching: outside the Quiet shell this is a plain call (upstream `hotpatch.rs`).
pub fn call<R>(mut f: impl FnMut() -> R) -> R { f() }
