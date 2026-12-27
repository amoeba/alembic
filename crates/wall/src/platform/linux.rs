//! Linux platform glue. Phase 1 has no native window chrome to reach for: the
//! native view is nothing, the title bar is zero, recording is always allowed,
//! and there's no menu bar.

use gpui::{App, Window};

/// The shortcuts to show in the status bar.
pub const PLAYING_HINT: &str = "Ctrl+Alt+E wall   Ctrl+Alt+[ ] switch";
pub const WALL_HINT: &str = "Ctrl+Alt+1–9 play";

/// Input is watched through the window itself.
pub type NativeView = ();

pub fn native_view(_window: &Window) -> Option<NativeView> {
    None
}

/// X11/Xwayland client windows are captured without their own chrome, so there's
/// nothing to leave out.
pub fn title_bar_height() -> f64 {
    0.0
}

/// Screen capture needs no special permission on Linux.
pub fn can_record() -> bool {
    true
}

pub fn ask_to_record() {}

pub fn init_menu(_cx: &mut App) {}

pub fn show_menu(_cx: &App) {}
