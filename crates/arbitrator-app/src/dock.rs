//! The macOS Dock icon. macOS has no window icons, and the app runs as a plain
//! binary without a bundle to carry one, so it is set at startup. Windows and
//! Linux take the `icon` of the window in ui/app.slint instead.

use objc2::{AnyThread, MainThreadMarker};
use objc2_app_kit::{NSApplication, NSImage};
use objc2_foundation::NSData;

/// Call on the main thread, after the window exists.
pub fn set_icon() {
    let Some(mtm) = MainThreadMarker::new() else { return };
    let data = NSData::with_bytes(include_bytes!("../assets/icon-512.png"));
    if let Some(image) = NSImage::initWithData(NSImage::alloc(), &data) {
        // SAFETY: the image is valid and this is the main thread.
        unsafe { NSApplication::sharedApplication(mtm).setApplicationIconImage(Some(&image)) };
    }
}
