pub mod chat;
pub mod frame;
pub mod input;
pub mod message;
pub mod net;
pub mod world;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};

use libalembic::link::Part;
use once_cell::sync::Lazy;
use retour::{Function, GenericDetour};

use crate::game;

/// A hook, or why there can't be one, such as when another DLL's is in the way.
pub type Hook<T> = Lazy<Result<GenericDetour<T>, retour::Error>>;

/// The function behind a hook. Only for hooks that are in place.
pub fn original<T: Function>(hook: &'static Hook<T>) -> &'static GenericDetour<T> {
    match &**hook {
        Ok(hook) => hook,
        Err(error) => panic!("Not hooked: {error}"),
    }
}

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
const TARGETS: [usize; 6] = [
    chat::ADD_TEXT_TO_SCROLL,
    frame::USE_TIME,
    input::USE_TIME,
    input::WINDOW_PROC,
    message::PROCESS_MESSAGE,
    world::DRAW,
];

/// How the hooked functions begin while our hooks are in place.
static HOOKED: Mutex<Option<[[u8; 5]; TARGETS.len()]>> = Mutex::new(None);

unsafe fn code() -> [[u8; 5]; TARGETS.len()] {
    TARGETS.map(|target| unsafe { (target as *const [u8; 5]).read_volatile() })
}

/// Hook what a launcher wants to hear about, or fail and change nothing. Does nothing if
/// that's done. The client's main thread can't be running, unless this is it.
pub unsafe fn enable() -> Result<(), String> {
    let mut hooked = HOOKED.lock().unwrap_or_else(PoisonError::into_inner);
    if hooked.is_some() {
        return Ok(());
    }
    let result = unsafe { switch(true).and_then(|()| input::retake_cursor().map_err(text)) };
    if result.is_ok() {
        *hooked = Some(unsafe { code() });
    } else {
        let _ = unsafe { input::return_cursor() };
        let _ = unsafe { switch(false) };
    }
    result
}

/// Put each hook in or take it out. Does nothing to those that are already.
unsafe fn switch(on: bool) -> Result<(), String> {
    unsafe fn one<T: Function>(hook: &'static Hook<T>, on: bool) -> Result<(), String> {
        match (&**hook, on) {
            (Ok(hook), true) => unsafe { hook.enable() }.map_err(text),
            (Ok(hook), false) => unsafe { hook.disable() }.map_err(text),
            // It never went in.
            (Err(_), false) => Ok(()),
            (Err(error), true) => Err(text(error)),
        }
    }
    let results = unsafe {
        [
            one(&chat::Hook_AddTextToScroll_ushort_ptr_ptr, on),
            one(&frame::Hook_UseTime, on),
            one(&input::Hook_UseTime, on),
            one(&input::Hook_WindowProc, on),
            one(&message::Hook_ProcessMessage, on),
            one(&world::Hook_Draw, on),
        ]
    };
    results.into_iter().collect()
}

fn text(error: impl std::fmt::Display) -> String {
    error.to_string()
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
            .map_err(text)
            .and_then(|()| switch(false))
    };
    *hooked = None;
    drop(hooked);
    if result.is_err() {
        // Some of them may be out.
        let _ = unsafe { enable() };
    } else {
        // Nothing else would bring it back. The world comes back without our hook.
        game::show(Part::Ui, true);
        unsafe { game::update_ui() };
    }
    result
}
