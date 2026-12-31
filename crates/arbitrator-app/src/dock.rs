//! The macOS Dock icon under `cargo run`. macOS has no window icons, and a plain
//! binary has no bundle to carry one, so it is set at startup. The bundled app
//! brings its own (`package.metadata.bundle` in Cargo.toml). Windows and Linux
//! take the `icon` of the window in ui/app.slint instead.

use objc2::{AnyThread, MainThreadMarker};
use objc2_app_kit::{NSApplication, NSImage};
use objc2_foundation::NSData;

/// Sets the icon once the event loop runs. A plain binary only gets its Dock tile
/// when the app has finished launching, and an icon set before that is replaced
/// by the generic one.
pub fn set_icon_after_launch() {
    if let Err(e) = slint::invoke_from_event_loop(set_icon) {
        log::warn!("Dock icon not set: {e}");
    }
}

fn set_icon() {
    let Some(mtm) = MainThreadMarker::new() else { return };
    let data = NSData::with_bytes(include_bytes!("../assets/icon-512.png"));
    if let Some(image) = NSImage::initWithData(NSImage::alloc(), &data) {
        // SAFETY: the image is valid and this is the main thread.
        unsafe { NSApplication::sharedApplication(mtm).setApplicationIconImage(Some(&image)) };
    }
}
