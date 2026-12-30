//! Linux platform glue. Phase 1 has no native window chrome to reach for: the
//! native view is nothing, the title bar is zero, recording is always allowed,
//! and there's no menu bar, only the shortcuts that it would have.

use gpui::{App, KeyBinding, Window};

use crate::settings::{self, CloseWindow, OpenSettings};
use crate::text_field::{Copy, Cut, Paste, SelectAll};

/// The shortcuts to show in the status bar.
pub const PLAYING_HINT: &str = "Ctrl+Alt+E wall   Ctrl+Alt+[ ] switch";
pub const WALL_HINT: &str = "Ctrl+Alt+1–9 play";
pub const SETTINGS_KEYS: &str = "Ctrl+Alt+,";

/// What the desktop knows our windows by. Wayland only brings one to the front if it has
/// this.
pub const APP_ID: &str = "alembic-wall";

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

/// The window icon that X11 shows for our windows.
pub fn window_icon() -> Option<std::sync::Arc<image::RgbaImage>> {
    static ICON: std::sync::OnceLock<Option<std::sync::Arc<image::RgbaImage>>> =
        std::sync::OnceLock::new();
    ICON.get_or_init(|| {
        Some(std::sync::Arc::new(
            image::load_from_memory(include_bytes!("../../assets/appicon.png"))
                .ok()?
                .into_rgba8(),
        ))
    })
    .clone()
}

/// Screen capture needs no special permission on Linux.
pub fn can_record() -> bool {
    true
}

pub fn ask_to_record() {}

pub fn init_menu(cx: &mut App) {
    crate::prompt::init(cx);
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
