//! Windows input. The client takes the same window messages that we get, so this steps in
//! front of gpui's window procedure and passes them on. gpui has already run the
//! launcher's shortcuts by then: it looks at key presses before Windows sends them.

use std::ffi::c_void;

use ::windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use ::windows::Win32::Graphics::Gdi::ScreenToClient;
use ::windows::Win32::UI::HiDpi::GetDpiForWindow;
use ::windows::Win32::UI::Input::KeyboardAndMouse::{
    GetDoubleClickTime, GetKeyState, ReleaseCapture, SetCapture, VK_CONTROL, VK_LWIN, VK_MENU,
    VK_RMENU, VK_RWIN,
};
use ::windows::Win32::UI::Input::{
    GetRawInputData, HRAWINPUT, MOUSE_MOVE_ABSOLUTE, MOUSE_VIRTUAL_DESKTOP, RAWINPUT,
    RAWINPUTDEVICE, RAWINPUTHEADER, RID_INPUT, RIDEV_REMOVE, RIM_TYPEMOUSE,
    RegisterRawInputDevices,
};
use ::windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use ::windows::Win32::UI::WindowsAndMessaging::{
    ClipCursor, GetCursorPos, GetMessageTime, GetSystemMetrics, SM_CXSCREEN, SM_CXVIRTUALSCREEN,
    SM_CYSCREEN, SM_CYVIRTUALSCREEN, SetCursor, SetCursorPos, WM_INPUT, WM_KILLFOCUS,
    WM_LBUTTONDBLCLK, WM_MBUTTONDBLCLK, WM_NCDESTROY, WM_RBUTTONDBLCLK, WM_SETCURSOR, WM_SYSCHAR,
    WM_SYSKEYDOWN, WM_SYSKEYUP, WM_XBUTTONDBLCLK,
};
use gpui::{App, Keystroke, Subscription, Window};
use raw_window_handle::RawWindowHandle;

use super::*;

/// Tells our window procedure from any others in front of gpui's.
const ID: usize = 0xa1eb;
const VK_F4: u32 = 0x73;
/// The lowest and highest virtual keys for Shift, Ctrl and Alt.
const MODIFIERS: std::ops::RangeInclusive<u32> = 0x10..=0x12;
/// Set in a key message's LPARAM if the key was already down.
const REPEAT: u32 = 1 << 30;

#[derive(Default)]
pub(super) struct Native {
    window: Option<HWND>,
    /// The last shortcut, until any key is let go of.
    shortcut: Option<Keystroke>,
    /// The mouse button last pressed, by its flag, and when, in milliseconds.
    pressed: Option<(u32, u32)>,
    /// Whether what's being typed is from a key that isn't the client's.
    mute: bool,
    /// Whether gpui is handling a key press that types something with AltGr.
    alt_gr: bool,
    /// Where the pointer was when mouse look started.
    held_at: Option<POINT>,
    /// Where a mouse that only says where it is last was, in pixels. Tablets do that, and
    /// so do virtual machines.
    absolute: Option<(f64, f64)>,
}

fn is_down(key: ::windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY) -> bool {
    unsafe { GetKeyState(key.0.into()) < 0 }
}

/// Whether the keys held make another one the launcher's or the desktop's.
fn is_shortcut() -> bool {
    is_down(VK_CONTROL) && is_down(VK_MENU) || is_down(VK_LWIN) || is_down(VK_RWIN)
}

/// Whether this types something with AltGr, like @ on many keyboards. Windows says that's
/// Ctrl+Alt, but with the right Alt key.
fn is_alt_gr(keystroke: &Keystroke) -> bool {
    keystroke.key_char.is_some() && is_down(VK_CONTROL) && is_down(VK_RMENU)
}

/// The two signed halves of a position in an LPARAM.
fn position(lparam: LPARAM) -> POINT {
    POINT {
        x: (lparam.0 as i16).into(),
        y: ((lparam.0 >> 16) as i16).into(),
    }
}

impl Input {
    /// Start handling messages to our window. Must be on the thread that it's on.
    pub fn watch(&self, window: &Window, cx: &mut App) {
        // Walking would hide the pointer.
        cx.set_cursor_hide_mode(gpui::CursorHideMode::Never);
        let handle =
            raw_window_handle::HasWindowHandle::window_handle(window).map(|handle| handle.as_raw());
        let Ok(RawWindowHandle::Win32(handle)) = handle else {
            return;
        };
        let window = HWND(handle.hwnd.get() as *mut c_void);
        // `unwatch` gets it back.
        let input = Rc::into_raw(Rc::new(self.clone()));
        if unsafe { SetWindowSubclass(window, Some(procedure), ID, input as usize) }.as_bool() {
            self.native.borrow_mut().window = Some(window);
        } else {
            eprintln!("Can't watch the window's input");
            drop(unsafe { Rc::from_raw(input) });
        }
    }

    /// Stop handling messages.
    pub fn unwatch(&self) {
        let Some(window) = self.native.borrow_mut().window.take() else {
            return;
        };
        let mut input = 0;
        unsafe {
            let ours = ::windows::Win32::UI::Shell::GetWindowSubclass(
                window,
                Some(procedure),
                ID,
                Some(&mut input),
            );
            if ours.as_bool() && RemoveWindowSubclass(window, Some(procedure), ID).as_bool() {
                drop(Rc::from_raw(input as *const Input));
            }
        }
    }

    /// Keep a shortcut that's held from running again, or from running at all if it types
    /// something in the client. We only hear about keys in this window, so others are left
    /// alone.
    pub fn guard_shortcuts(&self, window: &Window, cx: &mut App) -> Subscription {
        let input = self.clone();
        let guarded = window.window_handle();
        cx.intercept_keystrokes(move |event, window, cx| {
            if window.window_handle() != guarded {
                // If it closes that window, it can go on repeating in this one.
                let (closed, native) = (window.window_handle(), input.native.clone());
                let keystroke = event.keystroke.clone();
                cx.defer(move |cx| {
                    if !cx.windows().contains(&closed) {
                        native.borrow_mut().shortcut = Some(keystroke);
                    }
                });
                return;
            }
            if !is_shortcut() {
                return;
            }
            let mut native = input.native.borrow_mut();
            if native.shortcut.as_ref() == Some(&event.keystroke) {
                cx.stop_propagation();
            } else if input.state.borrow().target().is_some() && is_alt_gr(&event.keystroke) {
                native.alt_gr = true;
                cx.stop_propagation();
            } else {
                native.shortcut = Some(event.keystroke.clone());
            }
        })
    }

    /// Whether the key press that gpui is handling types something with AltGr. If so, it
    /// has to go on to Windows, which works out what, even though it ran no shortcut.
    pub fn take_alt_gr(&self) -> bool {
        std::mem::take(&mut self.native.borrow_mut().alt_gr)
    }

    /// Hold the pointer in place and hide it, or let it go.
    pub(super) fn hold_pointer(&self, hold: bool) {
        let mut native = self.native.borrow_mut();
        native.absolute = None;
        let mut mouse = RAWINPUTDEVICE {
            // Any mouse.
            usUsagePage: 1,
            usUsage: 2,
            ..Default::default()
        };
        unsafe {
            if hold {
                let mut at = POINT::default();
                if GetCursorPos(&mut at).is_err() {
                    return;
                }
                native.held_at = Some(at);
                let _ = ClipCursor(Some(&RECT {
                    left: at.x,
                    top: at.y,
                    right: at.x + 1,
                    bottom: at.y + 1,
                }));
                SetCursor(None);
                mouse.hwndTarget = native.window.unwrap_or_default();
            } else if let Some(at) = native.held_at.take() {
                let _ = ClipCursor(None);
                let _ = SetCursorPos(at.x, at.y);
                mouse.dwFlags = RIDEV_REMOVE;
            } else {
                return;
            }
            if let Err(error) =
                RegisterRawInputDevices(&[mouse], size_of::<RAWINPUTDEVICE>() as u32)
            {
                eprintln!("Mouse look: {error}");
            }
        }
    }

    /// Handle a message to our window. Returns the answer if it was for the client, so
    /// gpui shouldn't see it.
    fn handle(&self, window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> Option<isize> {
        // Even on the wall, or the same shortcut wouldn't run again. Once another window has
        // the keyboard, we don't hear about its keys.
        if matches!(message, WM_KEYUP | WM_SYSKEYUP | WM_KILLFOCUS) {
            self.native.borrow_mut().shortcut = None;
        }
        let press = button(message, (wparam.0 >> 16) as u32).filter(|(_, down)| *down);
        if let Some((button, _)) = press {
            let count = self.count_clicks(button.flag);
            if self.state.borrow_mut().goes_on(count) {
                return Some((button.side != 0).into());
            }
        }
        let pid = self.state.borrow().target()?;
        let key = Key {
            vk: wparam.0 as u32,
            scan: (lparam.0 as u32 >> 16) & 0x1ff,
        };
        match message {
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                let repeat = lparam.0 as u32 & REPEAT != 0;
                self.key_down(pid, message == WM_SYSKEYDOWN, key, repeat)
            }
            WM_KEYUP | WM_SYSKEYUP => {
                let mut state = self.state.borrow_mut();
                let key = state.held.remove(&(key.scan as u16))?;
                self.send(pid, WM_KEYUP, key.vk, key.lparam(true));
                Some(0)
            }
            WM_CHAR => {
                if !self.native.borrow().mute {
                    self.send(pid, WM_CHAR, wparam.0 as u32, 1);
                }
                Some(0)
            }
            // Windows would beep, as we have no menu with this letter.
            WM_SYSCHAR => Some(0),
            WM_SETCURSOR if self.native.borrow().held_at.is_some() => {
                unsafe { SetCursor(None) };
                Some(1)
            }
            WM_INPUT => {
                self.raw_input(pid, lparam);
                // Windows has to clean up after it.
                None
            }
            WM_MOUSEMOVE => {
                if self.state.borrow().look.is_some() {
                    return Some(0);
                }
                self.point(window, position(lparam))?;
                // Let gpui see movement too, so hovering its controls works.
                (self.state.borrow().buttons != 0).then_some(0)
            }
            WM_MOUSEWHEEL => {
                let mut at = position(lparam);
                // Unlike the others, this is on the screen.
                let _ = unsafe { ScreenToClient(window, &mut at) };
                let to = self.point(window, at)?;
                let mut state = self.state.borrow_mut();
                state.scroll += f64::from((wparam.0 >> 16) as i16) / WHEEL_DELTA;
                let notches = state.scroll.trunc();
                if notches != 0.0 {
                    state.scroll -= notches;
                    let delta = (notches * WHEEL_DELTA) as i32 as u32;
                    self.send(pid, WM_MOUSEWHEEL, delta << 16 | state.buttons, to);
                }
                Some(0)
            }
            _ => {
                let side = wparam.0 >> 16;
                let (button, down) = button(message, side as u32)?;
                self.mouse_button(pid, window, button, down, position(lparam))
                    // Side buttons are the only ones that Windows wants to hear 1 for.
                    .then_some((button.side != 0).into())
            }
        }
    }

    /// How many times this button has been pressed in quick succession, up to 2.
    fn count_clicks(&self, flag: u32) -> usize {
        // Both wrap around, but not the time between them.
        let now = unsafe { GetMessageTime() } as u32;
        let before = self.native.borrow_mut().pressed.replace((flag, now));
        let again = before.is_some_and(|(button, then)| {
            button == flag && now.wrapping_sub(then) <= unsafe { GetDoubleClickTime() }
        });
        1 + usize::from(again)
    }

    fn key_down(&self, pid: u32, system: bool, key: Key, repeat: bool) -> Option<isize> {
        // Closes the launcher, like any other window.
        if system && key.vk == VK_F4 {
            return None;
        }
        let mut state = self.state.borrow_mut();
        let code = key.scan as u16;
        let held = state.held.contains_key(&code);
        // Ctrl+Alt is also AltGr, so what it types still goes to the client.
        let shortcut = !MODIFIERS.contains(&key.vk) && is_shortcut();
        // It could have been held since before playing this client.
        self.native.borrow_mut().mute = repeat && !held && !shortcut;
        if !repeat && !shortcut && !held {
            state.held.insert(code, key);
            self.send(pid, WM_KEYDOWN, key.vk, key.lparam(false));
        }
        Some(0)
    }

    /// How far the mouse has moved, even while it's held in place.
    fn raw_input(&self, pid: u32, lparam: LPARAM) {
        if self.state.borrow().look.is_none() {
            return;
        }
        let mut raw = RAWINPUT::default();
        let mut size = size_of::<RAWINPUT>() as u32;
        let read = unsafe {
            GetRawInputData(
                HRAWINPUT(lparam.0 as *mut c_void),
                RID_INPUT,
                Some((&raw mut raw).cast()),
                &mut size,
                size_of::<RAWINPUTHEADER>() as u32,
            )
        };
        if read == u32::MAX || raw.header.dwType != RIM_TYPEMOUSE.0 {
            return;
        }
        // SAFETY: that's what it is for a mouse.
        let mouse = unsafe { raw.data.mouse };
        let (x, y) = (f64::from(mouse.lLastX), f64::from(mouse.lLastY));
        let (x, y) = if mouse.usFlags.0 & MOUSE_MOVE_ABSOLUTE.0 != 0 {
            let whole = mouse.usFlags.0 & MOUSE_VIRTUAL_DESKTOP.0 != 0;
            let (width, height) = if whole {
                (SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN)
            } else {
                (SM_CXSCREEN, SM_CYSCREEN)
            };
            let along = |at: f64, side| at / 65535.0 * f64::from(unsafe { GetSystemMetrics(side) });
            let to = (along(x, width), along(y, height));
            let Some(from) = self.native.borrow_mut().absolute.replace(to) else {
                return;
            };
            (to.0 - from.0, to.1 - from.1)
        } else {
            (x, y)
        };
        let scale = self.scale();
        if let Some(by) = self.state.borrow_mut().turn(x / scale, y / scale) {
            self.send(pid, MOUSE_MOVED, 0, by);
        }
    }

    /// Pixels per point in our window.
    fn scale(&self) -> f64 {
        let dpi = self
            .native
            .borrow()
            .window
            .map(|window| unsafe { GetDpiForWindow(window) });
        f64::from(dpi.filter(|dpi| *dpi > 0).unwrap_or(96)) / 96.0
    }

    /// Tell the client that the mouse is here, unless it's outside. Returns the LPARAM for
    /// the position.
    fn point(&self, _window: HWND, at: POINT) -> Option<u32> {
        let scale = self.scale();
        let (x, y) = (f64::from(at.x) / scale, f64::from(at.y) / scale);
        let mut state = self.state.borrow_mut();
        let pid = state.target()?;
        let position = match state.viewport.locate(x, y) {
            Some(position) => position,
            // Keep following a drag that leaves the client.
            None if state.buttons != 0 || state.look.is_some() => state.viewport.clamp(x, y),
            None => return None,
        };
        let lparam = (position.1 as u32) << 16 | (position.0 as u32 & 0xffff);
        // The client acts on wherever the mouse last moved to.
        if state.look.is_none() && state.position != Some(lparam) {
            state.position = Some(lparam);
            self.send(pid, WM_MOUSEMOVE, state.buttons, lparam);
        }
        Some(lparam)
    }

    /// Returns whether it was for the client.
    fn mouse_button(&self, pid: u32, window: HWND, button: &Button, down: bool, at: POINT) -> bool {
        let Some(lparam) = self.point(window, at) else {
            return false;
        };
        let held = {
            let mut state = self.state.borrow_mut();
            if down {
                state.buttons |= button.flag;
            } else if state.buttons & button.flag != 0 {
                state.buttons &= !button.flag;
            } else {
                // Already released, or it was pressed on something else.
                return false;
            }
            state.buttons
        };
        let message = if down { button.down } else { button.up };
        self.send(pid, message, button.wparam(held), lparam);
        // Keep hearing about a drag that leaves the window. These can send us messages, so
        // nothing may be borrowed here.
        unsafe {
            if down {
                SetCapture(window);
            } else if held == 0 {
                let _ = ReleaseCapture();
            }
        }
        true
    }
}

/// Which button a message is about, and whether it's down.
fn button(message: u32, side: u32) -> Option<(&'static Button, bool)> {
    // The second press of a double click. The client works those out itself.
    let message = match message {
        WM_LBUTTONDBLCLK => WM_LBUTTONDOWN,
        WM_RBUTTONDBLCLK => WM_RBUTTONDOWN,
        WM_MBUTTONDBLCLK => WM_MBUTTONDOWN,
        WM_XBUTTONDBLCLK => WM_XBUTTONDOWN,
        message => message,
    };
    BUTTONS.iter().find_map(|button| {
        let down = message == button.down;
        let ours = (down || message == button.up) && (button.side == 0 || button.side == side);
        ours.then_some((button, down))
    })
}

unsafe extern "system" fn procedure(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    input: usize,
) -> LRESULT {
    // Handling it can close the window, which drops the other one.
    let input = unsafe {
        let input = input as *const Input;
        Rc::increment_strong_count(input);
        Rc::from_raw(input)
    };
    if message == WM_NCDESTROY {
        input.unwatch();
    } else if let Some(answer) = input.handle(window, message, wparam, lparam) {
        return LRESULT(answer);
    }
    unsafe { DefSubclassProc(window, message, wparam, lparam) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_the_buttons() {
        let flag = |message, side| button(message, side).map(|(button, down)| (button.flag, down));
        assert_eq!(flag(WM_LBUTTONDOWN, 0), Some((0x01, true)));
        assert_eq!(flag(WM_RBUTTONUP, 0), Some((0x02, false)));
        assert_eq!(flag(WM_LBUTTONDBLCLK, 0), Some((0x01, true)));
        assert_eq!(flag(WM_XBUTTONDOWN, 1), Some((0x20, true)));
        assert_eq!(flag(WM_XBUTTONUP, 2), Some((0x40, false)));
        assert_eq!(flag(WM_MOUSEMOVE, 0), None);
    }

    #[test]
    fn shortcuts_run_again_after_letting_go_on_the_wall() {
        let input = Input::new(Box::new(|_| {}));
        for message in [WM_KEYUP, WM_SYSKEYUP, WM_KILLFOCUS] {
            input.native.borrow_mut().shortcut = Keystroke::parse("ctrl-alt-e").ok();
            let answer = input.handle(HWND::default(), message, WPARAM(0x45), LPARAM(0));
            assert_eq!(answer, None);
            assert!(input.native.borrow().shortcut.is_none());
        }
    }

    #[test]
    fn pausing_keeps_input_until_it_ends() {
        let sent = Rc::new(RefCell::new(Vec::new()));
        let log = sent.clone();
        let input = Input::new(Box::new(move |message| log.borrow_mut().push(message.id)));
        input.play(Some(1));
        let handle = |message, repeat: u32| {
            let lparam = LPARAM((0x11 << 16 | repeat) as isize);
            input.handle(HWND::default(), message, WPARAM(0x57), lparam)
        };
        handle(WM_KEYDOWN, 0);
        sent.borrow_mut().clear();
        input.pause(true);
        assert_eq!(*sent.borrow(), [WM_KEYUP]);
        // gpui gets everything now.
        assert_eq!(handle(WM_KEYDOWN, 0), None);
        input.pause(false);
        // What answered can still be held.
        handle(WM_KEYDOWN, REPEAT);
        handle(WM_CHAR, REPEAT);
        assert_eq!(sent.borrow().len(), 1);
        handle(WM_KEYUP, 0);
        handle(WM_KEYDOWN, 0);
        handle(WM_CHAR, 0);
        assert_eq!(*sent.borrow(), [WM_KEYUP, WM_KEYDOWN, WM_CHAR]);
    }

    #[test]
    fn positions_can_be_negative() {
        let at = position(LPARAM(0xfffe_ffff));
        assert_eq!((at.x, at.y), (-1, -2));
    }
}
