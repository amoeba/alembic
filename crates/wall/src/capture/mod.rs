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
//! `surface()` element. Linux captures redirected X11/Xwayland windows, Windows uses
//! Windows.Graphics.Capture, and both composite them zero-copy through
//! `xgpui-gpu-interop`.

/// The widest a client that isn't being played is captured. Tiles are at most about
/// 320 logical pixels wide, so this covers them pixel for pixel on a 2x display.
///
/// More would not be sharper: the UI scales frames with a single bilinear sample and
/// no mipmaps, which skips pixels (and shimmers) below half size. On a 1x display this
/// is exactly half. If tiles get larger, raise this to twice their logical width.
const TILE_WIDTH: f64 = 640.0;

/// The most frames a second to capture from a client, even on faster displays.
const MAX_FPS: i32 = 60;

/// The size of the frames to show a client with, in pixels. Shared by all
/// backends so the wall looks the same everywhere.
///
/// Never larger than the client, except that neither side is ever zero.
pub fn output_size(size: (f64, f64), playing: bool) -> (usize, usize) {
    let width = if playing {
        size.0
    } else {
        size.0.min(TILE_WIDTH)
    };
    let height = size.1 * width / size.0;
    // Chroma is half size, so both need to be even. The nearest even length keeps the
    // shape best, but an odd client has to round down to not be scaled up.
    let even = |length: f64, native: f64| {
        let halves = (length / 2.0).round().min((native / 2.0).floor());
        halves.max(1.0) as usize * 2
    };
    (even(width, size.0), even(height, size.1))
}

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::{Captured, Frame, Frames, frame_time, now, start, tile_child};

// These two capture in their own way, and share the rest.
#[cfg(target_os = "linux")]
#[path = "linux.rs"]
mod native;
#[cfg(target_os = "windows")]
#[path = "windows.rs"]
mod native;
#[cfg(any(target_os = "linux", target_os = "windows"))]
mod shared;
#[cfg(all(feature = "bench", target_os = "linux"))]
pub mod probe;
#[cfg(all(feature = "bench", target_os = "linux"))]
pub use shared::surface_stats;
#[cfg(any(target_os = "linux", target_os = "windows"))]
pub use shared::{Captured, Frames, frame_time, now, start, tile_child};

#[cfg(test)]
mod tests {
    use super::output_size;

    #[test]
    fn played_clients_are_native() {
        for size in [(800, 600), (1024, 768), (2560, 1440)] {
            assert_eq!(output_size((size.0 as f64, size.1 as f64), true), size);
        }
    }

    #[test]
    fn tiles_cover_320_logical_pixels_at_2x() {
        assert_eq!(output_size((800.0, 600.0), false), (640, 480));
        assert_eq!(output_size((1024.0, 768.0), false), (640, 480));
        assert_eq!(output_size((1920.0, 1080.0), false), (640, 360));
    }

    #[test]
    fn small_clients_are_not_scaled_up() {
        assert_eq!(output_size((640.0, 480.0), false), (640, 480));
        assert_eq!(output_size((320.0, 240.0), false), (320, 240));
    }

    #[test]
    fn any_size_is_even_in_shape_and_no_larger_than_the_client() {
        for w in (101..2600).step_by(7) {
            for h in (101..1500).step_by(6) {
                for playing in [false, true] {
                    let (width, height) = output_size((w as f64, h as f64), playing);
                    let case = format!("{w}x{h} -> {width}x{height}");
                    assert!(width % 2 == 0 && height % 2 == 0, "{case}");
                    assert!(width > 0 && width <= w, "{case}");
                    assert!(height > 0 && height <= h, "{case}");
                    // Rounding to even moves each side by less than two pixels.
                    let ideal = width as f64 * h as f64 / w as f64;
                    let slack = 2.0 + 2.0 * h as f64 / w as f64;
                    assert!((height as f64 - ideal).abs() < slack, "{case}");
                }
            }
        }
    }

    #[test]
    fn degenerate_sizes_are_never_zero() {
        assert_eq!(output_size((1.0, 1.0), false), (2, 2));
        assert_eq!(output_size((4000.0, 1.0), false), (640, 2));
    }
}
