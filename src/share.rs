//! Sharing: the system share sheet for the current note (its Markdown file — when the library
//! lives in iCloud 云盘 macOS shows 共享链接 / 拷贝链接 for it) or for the library folder, and
//! revealing the library in Finder on macOS.

use std::path::Path;

/// Click position in window coordinates (top-left origin), used to anchor the macOS popover.
#[derive(Clone, Copy, Debug)]
pub struct Anchor {
    pub x: f32,
    pub y: f32,
}

impl From<(f32, f32)> for Anchor {
    fn from((x, y): (f32, f32)) -> Self {
        Anchor { x, y }
    }
}

/// Share one or more files (or a folder) through the system share sheet.
pub fn share(window: &gpui_kit::Window, paths: &[&Path], anchor: Option<(f32, f32)>) -> Result<(), String> {
    platform::share(window, paths, anchor.map(Anchor::from))
}

/// macOS: reveal `path` in Finder. Elsewhere: unsupported.
pub fn reveal(path: &Path) -> Result<(), String> {
    platform::reveal(path)
}

#[cfg(target_os = "macos")]
mod platform {
    use super::Anchor;
    use core_graphics::geometry::{CGPoint, CGRect, CGSize};
    use objc::rc::StrongPtr;
    use objc::runtime::{Object, NO};
    use objc::{class, msg_send, sel, sel_impl};
    use std::path::Path;

    fn ns_string(s: &str) -> *mut Object {
        unsafe {
            let ns: *mut Object = msg_send![class!(NSString), alloc];
            msg_send![ns, initWithBytes: s.as_ptr() length: s.len() encoding: 4usize]
        }
    }

    pub fn share(window: &gpui_kit::Window, paths: &[&Path], anchor: Option<Anchor>) -> Result<(), String> {
        let view = leaf_editor::platform::handle_of(window) as *mut Object;
        if view.is_null() {
            return Err("没有可用的窗口".into());
        }
        unsafe {
            let items: *mut Object = msg_send![class!(NSMutableArray), array];
            for p in paths {
                if !p.exists() {
                    return Err(format!("找不到文件：{}", p.display()));
                }
                let s = ns_string(&p.to_string_lossy());
                let url: *mut Object = msg_send![class!(NSURL), fileURLWithPath: s];
                let _: () = msg_send![s, release];
                if url.is_null() {
                    return Err(format!("无法读取：{}", p.display()));
                }
                let _: () = msg_send![items, addObject: url];
            }
            let picker: *mut Object = msg_send![class!(NSSharingServicePicker), alloc];
            let picker = StrongPtr::new(msg_send![picker, initWithItems: items]);
            if picker.is_null() {
                return Err("无法创建分享菜单".into());
            }
            let bounds: CGRect = msg_send![view, bounds];
            let flipped: objc::runtime::BOOL = msg_send![view, isFlipped];
            let (x, y) = match anchor {
                Some(a) => (a.x as f64, a.y as f64),
                None => (bounds.size.width - 96.0, 22.0),
            };
            let py = if flipped == NO { bounds.size.height - y } else { y };
            let rect = CGRect::new(&CGPoint::new(x, py), &CGSize::new(1.0, 1.0));
            // NSMinYEdge: the popover opens below the anchor point (the toolbar share button).
            let _: () = msg_send![*picker, showRelativeToRect: rect ofView: view preferredEdge: 1usize];
        }
        Ok(())
    }

    pub fn reveal(path: &Path) -> Result<(), String> {
        if !path.exists() {
            return Err(format!("找不到文件：{}", path.display()));
        }
        unsafe {
            let s = ns_string(&path.to_string_lossy());
            let url: *mut Object = msg_send![class!(NSURL), fileURLWithPath: s];
            let _: () = msg_send![s, release];
            let arr: *mut Object = msg_send![class!(NSArray), arrayWithObject: url];
            let ws: *mut Object = msg_send![class!(NSWorkspace), sharedWorkspace];
            let _: () = msg_send![ws, activateFileViewerSelectingURLs: arr];
        }
        Ok(())
    }
}

#[cfg(target_os = "ios")]
mod platform {
    use super::Anchor;
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};
    use objc2_foundation::{CGRect, NSURL, NSString};
    use std::path::Path;

    pub fn share(_window: &gpui_kit::Window, paths: &[&Path], _anchor: Option<Anchor>) -> Result<(), String> {
        let Some(first) = paths.first() else { return Err("没有可分享的文件".into()) };
        if !first.exists() {
            return Err(format!("找不到文件：{}", first.display()));
        }
        unsafe {
            let app: *mut AnyObject = msg_send![class!(UIApplication), sharedApplication];
            if app.is_null() {
                return Err("没有可用的界面".into());
            }
            let mut window: *mut AnyObject = msg_send![app, keyWindow];
            if window.is_null() {
                let windows: *mut AnyObject = msg_send![app, windows];
                if !windows.is_null() {
                    window = msg_send![windows, firstObject];
                }
            }
            if window.is_null() {
                return Err("没有可用的窗口".into());
            }
            let root: *mut AnyObject = msg_send![window, rootViewController];
            if root.is_null() {
                return Err("没有可用的视图控制器".into());
            }
            let url = NSURL::fileURLWithPath(&NSString::from_str(&first.to_string_lossy()));
            let url_ptr: *mut AnyObject = (&*url as *const NSURL).cast_mut().cast();
            let items: *mut AnyObject = msg_send![class!(NSMutableArray), array];
            let _: () = msg_send![items, addObject: url_ptr];
            let vc: *mut AnyObject = msg_send![class!(UIActivityViewController), alloc];
            let vc: *mut AnyObject = msg_send![vc, initWithActivityItems: items applicationActivities: std::ptr::null_mut::<AnyObject>()];
            if vc.is_null() {
                return Err("无法创建分享面板".into());
            }
            // iPad: the activity controller is a popover; anchor it on the root view.
            let popover: *mut AnyObject = msg_send![vc, popoverPresentationController];
            if !popover.is_null() {
                let view: *mut AnyObject = msg_send![root, view];
                let bounds: CGRect = msg_send![view, bounds];
                let _: () = msg_send![popover, setSourceView: view];
                let _: () = msg_send![popover, setSourceRect: bounds];
            }
            let _: () = msg_send![root, presentViewController: vc animated: true completion: std::ptr::null_mut::<AnyObject>()];
        }
        Ok(())
    }

    pub fn reveal(_path: &Path) -> Result<(), String> {
        Err("iOS 上没有访达".into())
    }
}

#[cfg(not(any(target_os = "macos", target_os = "ios")))]
mod platform {
    use super::Anchor;
    use std::path::Path;
    pub fn share(_window: &gpui_kit::Window, _paths: &[&Path], _anchor: Option<Anchor>) -> Result<(), String> {
        Err("当前平台暂不支持分享".into())
    }
    pub fn reveal(_path: &Path) -> Result<(), String> {
        Err("当前平台暂不支持在访达中显示".into())
    }
}
