//! What macOS needs for a program without a window.

use objc2::ffi::class_addMethod;
use objc2::runtime::{AnyClass, AnyObject, Bool, Imp, Sel};
use objc2::{MainThreadMarker, sel};
use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};
use std::sync::OnceLock;

static REOPENED: OnceLock<Box<dyn Fn() + Send + Sync>> = OnceLock::new();

/// Whether QuickFS is in the Dock, and has a menu.
pub fn show_in_dock(show: bool) {
    let Some(main) = MainThreadMarker::new() else { return };
    let app = NSApplication::sharedApplication(main);
    app.setActivationPolicy(if show {
        NSApplicationActivationPolicy::Regular
    } else {
        NSApplicationActivationPolicy::Accessory
    });
    if show {
        #[allow(deprecated, reason = "the new way needs macOS 14")]
        app.activateIgnoringOtherApps(true);
    }
}

/// Calls `action` when the app is opened while it already runs. macOS doesn't
/// start it again then, but tells the running one, which FLTK ignores.
pub fn on_reopen(action: impl Fn() + Send + Sync + 'static) {
    let Some(main) = MainThreadMarker::new() else { return };
    let app = NSApplication::sharedApplication(main);
    let Some(delegate) = app.delegate() else { return };
    if REOPENED.set(Box::new(action)).is_err() {
        return;
    }
    let object: &AnyObject = (*delegate).as_ref();
    let class: *const AnyClass = object.class();
    type Method = extern "C-unwind" fn(&AnyObject, Sel, &AnyObject, Bool) -> Bool;
    // SAFETY: the types match the method's: it returns a BOOL, and takes the
    // app and a BOOL. The class was registered long ago, which is fine for this.
    unsafe {
        let method = std::mem::transmute::<Method, Imp>(reopen);
        let name = sel!(applicationShouldHandleReopen:hasVisibleWindows:);
        class_addMethod(class.cast_mut(), name, method, c"B@:@B".as_ptr());
    }
    // The app may have looked up what its delegate can do already.
    app.setDelegate(None);
    app.setDelegate(Some(&delegate));
}

extern "C-unwind" fn reopen(_: &AnyObject, _: Sel, _: &AnyObject, _: Bool) -> Bool {
    if let Some(action) = REOPENED.get() {
        action();
    }
    Bool::NO
}
