//! The small platform seam for native window chrome, screen-capture permission,
//! and the menu bar.
//!
//! macOS reaches into AppKit for the native view (so raw input can be watched),
//! the title-bar height (left out of captures), the screen-recording permission,
//! and a full menu bar. Linux and Windows have none of that yet: the native view is nothing,
//! the title bar is zero, recording is always allowed, and instead of a menu there are
//! only its shortcuts.
//!
//! Each backend provides:
//! - `NativeView` / `native_view(window) -> Option<NativeView>`: the platform
//!   window handle the input watcher needs, or nothing.
//! - `title_bar_height() -> f64`: how much taller a window is than its content.
//! - `PLAYING_HINT`, `WALL_HINT`: the shortcuts to show in the status bar.
//! - `SETTINGS_KEYS`: the shortcut that opens Settings.
//! - `APP_ID`: what the desktop knows our windows by.
//! - `window_icon() -> Option<Arc<RgbaImage>>`: the window icon, where the desktop takes one.
//! - `can_record() -> bool` / `ask_to_record()`: screen-capture permission.
//! - `init_menu(cx)` / `show_menu(cx)`: build the app menu, in two steps so key
//!   bindings are in place before menus copy them.

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::*;

#[cfg(target_os = "windows")]
mod windows;
#[cfg(target_os = "windows")]
pub use windows::*;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub use linux::*;
