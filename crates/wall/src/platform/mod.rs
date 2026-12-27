//! The small platform seam for native window chrome, screen-capture permission,
//! and the menu bar.
//!
//! macOS reaches into AppKit for the native view (so raw input can be watched),
//! the title-bar height (left out of captures), the screen-recording permission,
//! and a full menu bar. Linux has none of that yet: the native view is nothing,
//! the title bar is zero, recording is always allowed, and the menu is a no-op.
//!
//! Each backend provides:
//! - `NativeView` / `native_view(window) -> Option<NativeView>`: the platform
//!   window handle the input watcher needs, or nothing.
//! - `title_bar_height() -> f64`: how much taller a window is than its content.
//! - `can_record() -> bool` / `ask_to_record()`: screen-capture permission.
//! - `init_menu(cx)` / `show_menu(cx)`: build the app menu, in two steps so key
//!   bindings are in place before menus copy them.

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::{NativeView, ask_to_record, can_record, init_menu, native_view, show_menu, title_bar_height};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub use linux::{NativeView, ask_to_record, can_record, init_menu, native_view, show_menu, title_bar_height};
