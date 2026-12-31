//! The author name and avatar shown in comments: the host supplies them.
//! (Upstream reads them from preferences under Settings › Profile.)
pub fn name() -> String { crate::fdl_core::comments::system_author() }
pub fn picture_of(_author: &str) -> Option<String> { None }
