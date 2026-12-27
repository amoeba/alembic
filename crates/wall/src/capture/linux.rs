//! Linux capture backend.
//!
//! Phase 1 (this file): a structural stub so the whole crate builds and runs on
//! Linux with the full UI and blank tiles. The real work — redirecting each
//! X11/Xwayland client window with XComposite, importing its pixmap as a GPU
//! texture (DRI3 -> dma-buf -> Vulkan), and compositing it zero-copy through
//! `xgpui-gpu-interop` — lands in phase 2 (the capture->interop join).

use std::collections::HashMap;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};

use futures::channel::mpsc::UnboundedSender;

use crate::Event;

/// A captured client tile. Phase 1 has no live content yet (blank tiles); the
/// zero-copy capture path will add an `xgpui_gpu_interop::EngineSurface` here.
#[derive(Default)]
pub struct Captured {
    /// Size of the client area, in the client's own pixels.
    pub size: (f64, f64),
}

/// The latest tile of each client, by Windows PID.
pub type Frames = Arc<Mutex<HashMap<u32, Captured>>>;

/// Start capturing every client window. Phase 1 stub: it accepts the
/// played-client channel (so the UI wiring is identical to macOS) and drains it;
/// no windows are captured yet.
pub fn start(
    _title_bar: f64,
    _frames: Frames,
    _events: UnboundedSender<Event>,
) -> mpsc::Sender<Option<u32>> {
    let (sender, receiver) = mpsc::channel::<Option<u32>>();
    std::thread::spawn(move || {
        // Keep the channel alive so the UI's sends don't error.
        while receiver.recv().is_ok() {}
    });
    sender
}

/// The element that paints a client's latest frame. Phase 1: always a blank
/// tile; phase 2 paints the client's `EngineSurface` via `surface.paint(...)`.
pub fn tile_child(_frames: &Frames, _pid: u32) -> Option<gpui::AnyElement> {
    None
}

/// Seconds on a monotonic clock, matching the shape of the macOS host clock.
pub fn now() -> f64 {
    use std::sync::OnceLock;
    use std::time::Instant;
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_secs_f64()
}

/// When a client's latest frame was drawn. Phase 1 has no frames, so never.
pub fn frame_time(_frames: &Frames, _pid: u32) -> Option<f64> {
    None
}
