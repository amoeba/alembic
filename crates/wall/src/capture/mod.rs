//! Capturing each client window and turning it into a tile the UI can paint.
//!
//! This is the main platform seam. Each backend provides:
//! - `Frames` / `Captured`: the shared map of per-client tiles (keyed by the
//!   client's Windows PID), each with its pixel `size`.
//! - `start(title_bar, frames, events) -> Sender<Option<u32>>`: begins capturing
//!   and returns a channel to tell it which client is being played (`Some(pid)`)
//!   or that we're back on the wall (`None`).
//! - `tile_child(frames, pid) -> Option<AnyElement>`: the element that paints a
//!   client's latest frame, or `None` for a blank tile.
//!
//! macOS captures with ScreenCaptureKit and paints a `CVPixelBuffer` via gpui's
//! `surface()` element. Linux captures redirected X11/Xwayland windows and (in a
//! later step) composites them zero-copy through `xgpui-gpu-interop`.

/// Tiles are captured at this width when shown small; plenty for the wall.
const TILE_WIDTH: f64 = 640.0;

/// The size of the frames to show a client with, in pixels. Shared by both
/// backends so the wall looks the same everywhere.
pub fn output_size(size: (f64, f64), playing: bool) -> (usize, usize) {
    let scale = if playing {
        1.0
    } else {
        (TILE_WIDTH / size.0).min(1.0)
    };
    // Chroma is half size, so both need to be even.
    let even = |length: f64| (length * scale / 2.0).round() as usize * 2;
    (even(size.0), even(size.1))
}

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::{Captured, Frame, Frames, frame_time, now, start, tile_child};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub use linux::{Captured, Frames, frame_time, now, start, tile_child};
