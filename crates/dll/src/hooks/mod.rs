pub mod chat;
pub mod frame;
pub mod input;
pub mod net;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};

/// How many calls into our code there are, now that the client runs it.
static RUNNING: AtomicUsize = AtomicUsize::new(0);

/// Held by everything of ours that the client calls, so that we aren't unloaded under it.
/// The client can run its message loop within one, such as while showing a dialog.
pub struct Running(());

impl Running {
    pub fn new() -> Self {
        RUNNING.fetch_add(1, Ordering::SeqCst);
        Self(())
    }

    pub fn anything() -> bool {
        RUNNING.load(Ordering::SeqCst) != 0
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        RUNNING.fetch_sub(1, Ordering::SeqCst);
    }
}

/// The functions that `enable` hooks.
const TARGETS: [usize; 4] = [
    chat::ADD_TEXT_TO_SCROLL,
    frame::USE_TIME,
    input::USE_TIME,
    input::WINDOW_PROC,
];

/// How the hooked functions begin while our hooks are in place.
static HOOKED: Mutex<Option<[[u8; 5]; 4]>> = Mutex::new(None);

unsafe fn code() -> [[u8; 5]; 4] {
    TARGETS.map(|target| unsafe { (target as *const [u8; 5]).read_volatile() })
}

/// Hook what a launcher wants to hear about, again if `disable` undid it. Does nothing if
/// that's done. The client's main thread can't be running, unless this is it.
pub unsafe fn enable() -> Result<(), String> {
    let mut hooked = HOOKED.lock().unwrap_or_else(PoisonError::into_inner);
    if hooked.is_some() {
        return Ok(());
    }
    let result = unsafe {
        chat::Hook_AddTextToScroll_ushort_ptr_ptr
            .enable()
            .and_then(|()| frame::Hook_UseTime.enable())
            .and_then(|()| input::Hook_UseTime.enable())
            .and_then(|()| input::Hook_WindowProc.enable())
            .map_err(|error| error.to_string())
            .and_then(|()| input::retake_cursor().map_err(|error| error.to_string()))
    };
    *hooked = Some(unsafe { code() });
    result
}

/// Leave the client as it was before `enable`, or fail and change nothing. Only on the
/// client's main thread.
pub unsafe fn disable() -> Result<(), String> {
    let mut hooked = HOOKED.lock().unwrap_or_else(PoisonError::into_inner);
    let Some(ours) = *hooked else {
        return Ok(());
    };
    // Taking our hooks out from under someone else's would take theirs out too, and
    // theirs would still call ours.
    if unsafe { code() } != ours || !unsafe { input::has_cursor() } {
        return Err("another DLL has hooked the same functions".into());
    }
    let result = unsafe {
        input::return_cursor()
            .map_err(|error| error.to_string())
            .and_then(|()| {
                chat::Hook_AddTextToScroll_ushort_ptr_ptr
                    .disable()
                    .and_then(|()| frame::Hook_UseTime.disable())
                    .and_then(|()| input::Hook_UseTime.disable())
                    .and_then(|()| input::Hook_WindowProc.disable())
                    .map_err(|error| error.to_string())
            })
    };
    *hooked = None;
    drop(hooked);
    if result.is_err() {
        // Some of them may be out.
        let _ = unsafe { enable() };
    }
    result
}
