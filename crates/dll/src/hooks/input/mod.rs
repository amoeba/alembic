//! Lets the launcher do mouse look.
//!
//! In mouse look, the client takes how far the mouse is from the middle of its window,
//! and moves the mouse back there, once a frame. The launcher can't join in with that:
//! its mouse is over its own window, and moving it back would pull it out from under
//! the player. So the launcher sends how far the mouse has moved instead, and while the
//! client's input comes from the launcher, it doesn't get to see or move the real mouse.

use std::ffi::c_void;
use std::mem::transmute;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};

use libalembic::link::{LINK, LINKED, MOUSE_MOVED, Report, UNLOAD};
use once_cell::sync::Lazy;
use retour::GenericDetour;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::System::Memory::{PAGE_PROTECTION_FLAGS, PAGE_READWRITE, VirtualProtect};
use windows::Win32::UI::WindowsAndMessaging::{
    ISMEX_NOSEND, InSendMessageEx, WM_KEYFIRST, WM_KEYLAST, WM_MOUSEFIRST, WM_MOUSELAST,
};
use windows::core::BOOL;

use super::{Hook, Running, original};
use crate::link;
use crate::logging::log_message;

/// Part of `CInputManager_WIN32`.
#[repr(C)]
pub struct InputManager {
    methods: *const c_void,
    /// Where the mouse is, in the window's client area.
    x: i32,
    y: i32,
    _unused: [u8; 0x19 - 0x0c],
    mouse_look: u8,
    _unused2: [u8; 0x10c - 0x1a],
    window: HWND,
}

pub const USE_TIME: usize = 0x0068_ABB0;
pub const WINDOW_PROC: usize = 0x0043_9860;

/// `void CInputManager_WIN32::UseTime()`
type fn_UseTime = extern "thiscall" fn(This: *mut InputManager);
/// The client's window procedure. It only passes messages it knows on to the input
/// manager, so ours has to be handled here.
type fn_WindowProc = extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT;

pub static Hook_UseTime: Hook<fn_UseTime> = Lazy::new(|| {
    let ori: fn_UseTime = unsafe { transmute(USE_TIME) };
    unsafe { GenericDetour::new(ori, Hook_UseTime_Impl) }
});

pub static Hook_WindowProc: Hook<fn_WindowProc> = Lazy::new(|| {
    let ori: fn_WindowProc = unsafe { transmute(WINDOW_PROC) };
    unsafe { GenericDetour::new(ori, Hook_WindowProc_Impl) }
});

/// The client only has one, for as long as it runs.
static MANAGER: AtomicPtr<InputManager> = AtomicPtr::new(std::ptr::null_mut());
static MOUSE_LOOK: AtomicBool = AtomicBool::new(false);
static REPEAT: AtomicBool = AtomicBool::new(false);
/// Whether the last input came from the launcher. Which window is in front doesn't tell:
/// under Wine, the client's can still seem to be when another Mac app is.
static REMOTE: AtomicBool = AtomicBool::new(false);
/// Whether `take_cursor` worked. Otherwise, the client keeps the real mouse, and the
/// launcher doesn't hear about mouse look.
static TAKEN: AtomicBool = AtomicBool::new(false);

/// Report mouse look again, as there's a new launcher to tell.
pub fn repeat() {
    REPEAT.store(true, Ordering::Relaxed);
}

extern "thiscall" fn Hook_UseTime_Impl(This: *mut InputManager) {
    let _running = Running::new();
    if MANAGER.swap(This, Ordering::Relaxed).is_null() {
        match unsafe { take_cursor() } {
            Ok(()) => TAKEN.store(true, Ordering::Relaxed),
            Err(error) => unsafe { log_message(&format!("Failed to hook the mouse: {error}")) },
        }
    }
    original(&Hook_UseTime).call(This);
    let mouse_look = unsafe { (*This).mouse_look } != 0 && TAKEN.load(Ordering::Relaxed);
    let changed = MOUSE_LOOK.swap(mouse_look, Ordering::Relaxed) != mouse_look;
    if REPEAT.swap(false, Ordering::Relaxed) || changed {
        link::report(Report::MouseLook(mouse_look));
    }
}

extern "system" fn Hook_WindowProc_Impl(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let _running = Running::new();
    match message {
        LINK => {
            link::connect_to_port(wparam.0 as u16, lparam.0 != 0);
            return LRESULT(LINKED);
        }
        UNLOAD => {
            link::unload();
            return LRESULT(0);
        }
        _ => {}
    }
    if matches!(message, WM_KEYFIRST..=WM_KEYLAST | WM_MOUSEFIRST..=WM_MOUSELAST | MOUSE_MOVED) {
        // The relay sends its messages, while real input goes through the queue.
        let sent = unsafe { InSendMessageEx(None) } != ISMEX_NOSEND;
        REMOTE.store(sent, Ordering::Relaxed);
    }
    if message != MOUSE_MOVED {
        return original(&Hook_WindowProc).call(window, message, wparam, lparam);
    }
    let manager = MANAGER.load(Ordering::Relaxed);
    // There can be several of these between frames, so they have to add up. The
    // launcher can send a few more before it hears that mouse look is over.
    unsafe {
        if !manager.is_null() && (*manager).mouse_look != 0 {
            let by = lparam.0 as u32;
            (*manager).x += i32::from(by as i16);
            (*manager).y += i32::from((by >> 16) as i16);
        }
    }
    LRESULT(0)
}

type fn_SetCursorPos = extern "system" fn(x: i32, y: i32) -> BOOL;
type fn_GetCursorPos = extern "system" fn(point: *mut POINT) -> BOOL;

/// Where the client keeps the addresses of the functions it imports.
const SET_CURSOR_POS: usize = 0x0079_345C;
const GET_CURSOR_POS: usize = 0x0079_349C;

static REAL: OnceLock<(fn_SetCursorPos, fn_GetCursorPos)> = OnceLock::new();

/// Put ourselves between the client, but not other DLLs, and the real mouse.
unsafe fn take_cursor() -> windows::core::Result<()> {
    unsafe {
        let real = (
            *(SET_CURSOR_POS as *const fn_SetCursorPos),
            *(GET_CURSOR_POS as *const fn_GetCursorPos),
        );
        if REAL.set(real).is_err() {
            return Ok(());
        }
        retake_cursor()
    }
}

/// Undo `return_cursor`. Does nothing before `take_cursor`.
pub unsafe fn retake_cursor() -> windows::core::Result<()> {
    if REAL.get().is_none() {
        return Ok(());
    }
    unsafe {
        replace(SET_CURSOR_POS, set_cursor_pos as *const () as usize)?;
        replace(GET_CURSOR_POS, get_cursor_pos as *const () as usize)
    }
}

/// Whether nobody else has put themselves there since. The real functions can be there if
/// `take_cursor` failed.
pub unsafe fn has_cursor() -> bool {
    let Some((set, get)) = REAL.get() else {
        return true;
    };
    let ours = [
        set_cursor_pos as *const () as usize,
        get_cursor_pos as *const () as usize,
    ];
    let real = [*set as *const () as usize, *get as *const () as usize];
    let now = unsafe {
        [
            *(SET_CURSOR_POS as *const usize),
            *(GET_CURSOR_POS as *const usize),
        ]
    };
    (0..2).all(|i| now[i] == ours[i] || now[i] == real[i])
}

/// Undo `take_cursor`.
pub unsafe fn return_cursor() -> windows::core::Result<()> {
    let Some((set, get)) = REAL.get() else {
        return Ok(());
    };
    unsafe {
        replace(SET_CURSOR_POS, *set as *const () as usize)?;
        replace(GET_CURSOR_POS, *get as *const () as usize)
    }
}

/// The imports can be read-only. `WriteProcessMemory` only writes to those under Wine.
unsafe fn replace(import: usize, function: usize) -> windows::core::Result<()> {
    let import = import as *mut usize;
    let mut protection = PAGE_PROTECTION_FLAGS::default();
    unsafe {
        VirtualProtect(
            import.cast(),
            size_of::<usize>(),
            PAGE_READWRITE,
            &mut protection,
        )?;
        import.write_volatile(function);
        VirtualProtect(
            import.cast(),
            size_of::<usize>(),
            protection,
            &mut protection,
        )
    }
}

/// The input manager, if the launcher is where the client's input comes from.
fn remote() -> Option<*mut InputManager> {
    let manager = MANAGER.load(Ordering::Relaxed);
    let remote = REMOTE.load(Ordering::Relaxed) && TAKEN.load(Ordering::Relaxed);
    (remote && !manager.is_null()).then_some(manager)
}

extern "system" fn set_cursor_pos(x: i32, y: i32) -> BOOL {
    let _running = Running::new();
    match (remote(), REAL.get()) {
        (None, Some((set, _))) => set(x, y),
        // The client keeps track of where it has put it.
        _ => true.into(),
    }
}

extern "system" fn get_cursor_pos(point: *mut POINT) -> BOOL {
    let _running = Running::new();
    match (remote(), REAL.get()) {
        (Some(manager), _) if !point.is_null() => unsafe {
            (*point) = POINT {
                x: (*manager).x,
                y: (*manager).y,
            };
            ClientToScreen((*manager).window, point)
        },
        (_, Some((_, get))) => get(point),
        _ => false.into(),
    }
}

const _: () = {
    assert!(std::mem::offset_of!(InputManager, mouse_look) == 0x19);
    assert!(std::mem::offset_of!(InputManager, window) == 0x10c);
};
