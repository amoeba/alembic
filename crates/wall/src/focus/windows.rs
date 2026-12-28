use std::cell::Cell;

use ::windows::Win32::Foundation::HWND;
use ::windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook};
use ::windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, EVENT_SYSTEM_FOREGROUND, GetForegroundWindow, GetWindowTextW, MSG, PM_REMOVE,
    PeekMessageW, WINEVENT_OUTOFCONTEXT,
};
use futures::channel::mpsc::UnboundedSender;

use super::{Focused, INTERVAL, client};
use crate::Event;

thread_local! {
    /// Whether another window became active since we last looked.
    static MOVED: Cell<bool> = const { Cell::new(false) };
}

/// Send `Event::Focused` after focus moves, even if it's soon back where it was, for as
/// long as anyone listens.
pub fn watch(events: UnboundedSender<Event>) {
    std::thread::spawn(move || {
        // It ends with this thread. If it fails, we only miss what changes between two looks.
        let event = EVENT_SYSTEM_FOREGROUND;
        let flags = WINEVENT_OUTOFCONTEXT;
        unsafe { SetWinEventHook(event, event, None, Some(on_change), 0, 0, flags) };
        let mut focused = Focused::default();
        while !events.is_closed() {
            // Windows only calls `on_change` from here.
            let mut message = MSG::default();
            while unsafe { PeekMessageW(&mut message, None, 0, 0, PM_REMOVE) }.as_bool() {
                unsafe { DispatchMessageW(&message) };
            }
            // A client only gets its PID in its title a moment after it opens, so look at that
            // again too.
            let now = client(&title(unsafe { GetForegroundWindow() }));
            if focused.look(now, MOVED.take()) {
                let _ = events.unbounded_send(Event::Focused(now));
            }
            std::thread::sleep(INTERVAL);
        }
    });
}

unsafe extern "system" fn on_change(
    _: HWINEVENTHOOK,
    _: u32,
    _: HWND,
    _: i32,
    _: i32,
    _: u32,
    _: u32,
) {
    MOVED.set(true);
}

fn title(window: HWND) -> String {
    let mut title = [0; 64];
    let length = unsafe { GetWindowTextW(window, &mut title) } as usize;
    String::from_utf16_lossy(&title[..length])
}
