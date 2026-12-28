//! macOS platform glue: AppKit window chrome, screen-recording permission, and
//! the native menu bar.

use gpui::{App, Window};
use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2_app_kit::{NSView, NSWindow, NSWindowStyleMask};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_core_graphics::{CGPreflightScreenCaptureAccess, CGRequestScreenCaptureAccess};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

use crate::menu;

/// The shortcuts to show in the status bar.
pub const PLAYING_HINT: &str = "⌘E wall   ⌘[ ⌘] switch";
pub const WALL_HINT: &str = "⌘1–9 play";
pub const SETTINGS_KEYS: &str = "⌘,";

/// What the desktop knows our windows by, which macOS doesn't need.
pub const APP_ID: &str = "alembic-wall";

/// The native window handle the input watcher needs.
pub type NativeView = Retained<NSView>;

pub fn native_view(window: &Window) -> Option<NativeView> {
    let handle = HasWindowHandle::window_handle(window).ok()?;
    match handle.as_raw() {
        // The pointer is to the view of this window, which is open.
        RawWindowHandle::AppKit(handle) => unsafe {
            Retained::retain(handle.ns_view.as_ptr().cast())
        },
        _ => None,
    }
}

/// How much taller a window is than its content, to leave the title bar out.
pub fn title_bar_height() -> f64 {
    let Some(mtm) = MainThreadMarker::new() else {
        return 28.0;
    };
    let content = CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(100.0, 100.0));
    NSWindow::frameRectForContentRect_styleMask(content, NSWindowStyleMask::Titled, mtm)
        .size
        .height
        - 100.0
}

/// Whether we're allowed to record the screen.
pub fn can_record() -> bool {
    CGPreflightScreenCaptureAccess()
}

/// Ask for permission to record the screen. This only prompts the first time;
/// after that, it's up to System Settings.
pub fn ask_to_record() {
    if !CGRequestScreenCaptureAccess() {
        let _ = std::process::Command::new("/usr/bin/open")
            .arg("x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture")
            .status();
    }
}

pub fn init_menu(cx: &mut App) {
    menu::init(cx);
}

pub fn show_menu(cx: &App) {
    menu::show(cx);
}
