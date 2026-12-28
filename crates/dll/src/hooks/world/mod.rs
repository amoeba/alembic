//! Leaves out the 3D world when the launcher wants that. The game clears the screen before
//! every frame, so it's black then, with the UI on top as usual.

use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use once_cell::sync::Lazy;
use retour::GenericDetour;

use super::{Hook, Running, original};

pub const DRAW: usize = 0x0045_5610;

/// `void SmartBox::Draw()`. It does nothing itself while the game hides the world, so it's
/// fine to skip.
type fn_Draw = extern "thiscall" fn(This: *mut c_void);

pub static Hook_Draw: Hook<fn_Draw> = Lazy::new(|| {
    let ori: fn_Draw = unsafe { std::mem::transmute(DRAW) };
    unsafe { GenericDetour::new(ori, Hook_Draw_Impl) }
});

/// The least time between frames without the world. The game has no limit of its own while
/// it's active, so it would only draw the rest more often instead of doing less.
const FRAME: Duration = Duration::from_micros(16_667);

/// When the last frame without the world was due.
static LAST: Mutex<Option<Instant>> = Mutex::new(None);

/// Whether to draw it.
pub static SHOWN: AtomicBool = AtomicBool::new(true);

extern "thiscall" fn Hook_Draw_Impl(This: *mut c_void) {
    let _running = Running::new();
    if SHOWN.load(Ordering::Relaxed) {
        original(&Hook_Draw).call(This);
    } else if let Ok(mut last) = LAST.try_lock() {
        let now = Instant::now();
        let due = last.map_or(now, |last| last + FRAME);
        std::thread::sleep(due.saturating_duration_since(now));
        // Being late doesn't make the next ones come sooner.
        *last = Some(due.max(now));
    }
}
