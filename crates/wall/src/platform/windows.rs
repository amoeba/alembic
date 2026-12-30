//! Windows platform glue. Windows draws the title bar, recording other windows needs no
//! permission, and there's no menu bar, only the shortcuts that it would have.

use ::windows::Win32::Storage::FileSystem::{FILE_TYPE_DISK, FILE_TYPE_PIPE, GetFileType};
use ::windows::Win32::System::Console::{
    ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_ERROR_HANDLE,
};
use gpui::{App, Bounds, KeyBinding, Pixels, Window, px};

use crate::settings::{self, CloseWindow, OpenSettings};
use crate::text_field::{Copy, Cut, Paste, SelectAll};

/// The shortcuts to show in the status bar.
pub const PLAYING_HINT: &str = "Ctrl+Alt+E wall   Ctrl+Alt+[ ] switch";
pub const WALL_HINT: &str = "Ctrl+Alt+1–9 play";
pub const SETTINGS_KEYS: &str = "Ctrl+Alt+,";

/// What the desktop knows our windows by, which Windows doesn't need.
pub const APP_ID: &str = "alembic-wall";

/// Input is watched through the window itself.
pub type NativeView = ();

pub fn native_view(_window: &Window) -> Option<NativeView> {
    None
}

/// Capturing measures the client area by itself.
pub fn title_bar_height() -> f64 {
    0.0
}

/// The executable's embedded icon is used by Windows.
pub fn window_icon() -> Option<std::sync::Arc<image::RgbaImage>> {
    None
}

/// Room for a window's title bar.
const TITLE_BAR: Pixels = px(32.0);
/// How much lower than asked gpui opens windows.
const TOO_LOW: Pixels = px(12.0);

/// Move and shrink a window's bounds so that its title bar is on the screen, and its bottom
/// above the taskbar. To gpui, they're only what's inside.
pub fn below_title_bar(mut bounds: Bounds<Pixels>, cx: &App) -> Bounds<Pixels> {
    if let Some(display) = cx.primary_display() {
        let screen = display.visible_bounds();
        bounds.origin.y = bounds.origin.y.max(screen.top() + TITLE_BAR - TOO_LOW);
        let room = screen.bottom() - bounds.origin.y - TOO_LOW;
        bounds.size.height = bounds.size.height.min(room);
    }
    bounds
}

/// Print to the terminal we were started from, if any. Release builds don't by themselves.
pub fn use_console() {
    unsafe {
        // It would take the place of a file or pipe that our output goes to.
        let output = GetStdHandle(STD_ERROR_HANDLE).unwrap_or_default();
        if !matches!(GetFileType(output), FILE_TYPE_DISK | FILE_TYPE_PIPE) {
            // Fails if we have a console already, or there's none.
            let _ = AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
}

pub fn can_record() -> bool {
    true
}

pub fn ask_to_record() {}

pub fn init_menu(cx: &mut App) {
    cx.on_action(|_: &OpenSettings, cx| cx.defer(settings::open));
    // The game gets these while it's played, as they only work where they're of use.
    let (window, field) = (Some(settings::CONTEXT), Some("TextField"));
    cx.bind_keys([
        // On the wall, this closes the client being played.
        KeyBinding::new("ctrl-alt-w", CloseWindow, window),
        KeyBinding::new("ctrl-x", Cut, field),
        KeyBinding::new("ctrl-c", Copy, field),
        KeyBinding::new("ctrl-v", Paste, field),
        KeyBinding::new("ctrl-a", SelectAll, field),
    ]);
}

pub fn show_menu(_cx: &App) {}
