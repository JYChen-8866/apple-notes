//! Printing seam: the editor only needs `native::ns_string` for WebKit previews and spelling.
#[cfg(target_os = "macos")]
pub mod native {
    use objc::runtime::Object;
    use objc::{class, msg_send, sel, sel_impl};

    pub unsafe fn ns_string(s: &str) -> *mut Object {
        unsafe {
            let o: *mut Object = msg_send![class!(NSString), alloc];
            let o: *mut Object = msg_send![o, initWithBytes: s.as_ptr() length: s.len() encoding: 4usize];
            msg_send![o, autorelease]
        }
    }
}
