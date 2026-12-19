//! Files opened from Finder arrive as `application:openURLs:`, not as arguments. winit owns the
//! application delegate and panics if it is replaced, so methods are added to its class.

use std::cell::RefCell;
use std::ffi::CStr;
use std::os::raw::c_char;
use std::path::PathBuf;

use objc2::runtime::{AnyClass, AnyObject, Imp, Sel};
use objc2::{class, msg_send, sel};
use sharpcut_app::bind;

extern "C-unwind" fn open_urls(_: &AnyObject, _: Sel, _: &AnyObject, urls: &AnyObject) {
    let count: usize = unsafe { msg_send![urls, count] };
    let paths: Vec<PathBuf> = (0..count)
        .filter_map(|i| unsafe {
            let url: *const AnyObject = msg_send![urls, objectAtIndex: i];
            let path: *const AnyObject = msg_send![url, path];
            if path.is_null() {
                return None;
            }
            let bytes: *const c_char = msg_send![path, UTF8String];
            Some(PathBuf::from(CStr::from_ptr(bytes).to_str().ok()?))
        })
        .collect();
    let _ = slint::invoke_from_event_loop(move || bind::drop_files(paths));
}

type Hooks = (Box<dyn Fn() -> bool>, Box<dyn FnMut()>);

thread_local! {
    static QUIT: RefCell<Option<Hooks>> = const { RefCell::new(None) };
}

const CANCEL: usize = 0;
const NOW: usize = 1;

/// After `NOW` AppKit ends the process and the event loop never returns, so `flush` runs first.
fn reply(may_quit: &dyn Fn() -> bool, flush: &mut dyn FnMut()) -> usize {
    if may_quit() {
        flush();
        NOW
    } else {
        CANCEL
    }
}

// Quit from the Dock, a logout or a script: AppKit asks here and nowhere else.
extern "C-unwind" fn should_terminate(_: &AnyObject, _: Sel, _: &AnyObject) -> usize {
    QUIT.with_borrow_mut(|h| match h {
        Some((may_quit, flush)) => reply(may_quit, flush),
        None => NOW,
    })
}

/// Call after the window exists (winit has set its delegate) and before the event loop runs.
pub fn install(may_quit: impl Fn() -> bool + 'static, flush: impl FnMut() + 'static) {
    type Method = extern "C-unwind" fn(&AnyObject, Sel, &AnyObject, &AnyObject);
    type Reply = extern "C-unwind" fn(&AnyObject, Sel, &AnyObject) -> usize;
    QUIT.set(Some((Box::new(may_quit), Box::new(flush))));
    unsafe {
        let app: *const AnyObject = msg_send![class!(NSApplication), sharedApplication];
        let delegate: *const AnyObject = msg_send![app, delegate];
        let Some(delegate) = delegate.as_ref() else {
            return;
        };
        let class: &AnyClass = delegate.class();
        objc2::ffi::class_addMethod(
            std::ptr::from_ref(class).cast_mut(),
            sel!(application:openURLs:),
            std::mem::transmute::<Method, Imp>(open_urls),
            c"v@:@@".as_ptr(),
        );
        objc2::ffi::class_addMethod(
            std::ptr::from_ref(class).cast_mut(),
            sel!(applicationShouldTerminate:),
            std::mem::transmute::<Reply, Imp>(should_terminate),
            c"Q@:@".as_ptr(),
        );
        // AppKit notes what a delegate responds to when it is set.
        let _: () = msg_send![app, setDelegate: delegate];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_quit_from_outside_flushes_before_it_is_granted() {
        let mut flushed = 0;
        assert_eq!(reply(&|| false, &mut || flushed += 1), CANCEL);
        assert_eq!(flushed, 0);
        assert_eq!(reply(&|| true, &mut || flushed += 1), NOW);
        assert_eq!(flushed, 1);
    }
}
