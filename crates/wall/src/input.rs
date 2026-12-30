//! Turns this app's mouse and keyboard events into window messages for the client
//! being played.
//!
//! On macOS, this watches AppKit's events rather than gpui's, to get raw key codes and to
//! handle input before gpui does any work. Linux has its own way, in `input/linux.rs`,
//! and Windows in `input/windows.rs`.

use std::cell::RefCell;
use std::collections::HashMap;
#[cfg(target_os = "macos")]
use std::ptr::{NonNull, null_mut};
use std::rc::Rc;

#[cfg(target_os = "macos")]
use block2::RcBlock;
#[cfg(target_os = "macos")]
use objc2::MainThreadMarker;
#[cfg(target_os = "macos")]
use objc2::rc::Retained;
#[cfg(target_os = "macos")]
use objc2::runtime::AnyObject;
#[cfg(target_os = "macos")]
use objc2_app_kit::{NSEvent, NSEventMask, NSEventModifierFlags, NSEventType, NSView};

use libalembic::input_log;
use libalembic::link::MOUSE_MOVED;
#[cfg(target_os = "macos")]
use objc2_core_graphics::{
    CGAssociateMouseAndMouseCursorPosition, CGDisplayHideCursor, CGDisplayShowCursor,
};

use crate::backend::Send;
use crate::message::*;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "windows")]
mod windows;

#[cfg(any(not(target_os = "windows"), test))]
const KEYPAD_ENTER: u16 = 76;

/// One notch of a mouse wheel.
const WHEEL_DELTA: f64 = 120.0;
/// How far to scroll a trackpad for one notch, in points.
#[cfg(not(target_os = "windows"))]
const POINTS_PER_NOTCH: f64 = 30.0;

/// Where the client is shown, in points from the top left of the window's content.
#[derive(Clone, Copy, Default)]
pub struct Viewport {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    /// Size of the client area, in the client's own pixels.
    pub client: (f64, f64),
}

impl Viewport {
    /// Client coordinates of a point, or None if it's outside.
    fn locate(&self, x: f64, y: f64) -> Option<(f64, f64)> {
        let (x, y) = ((x - self.x) / self.width, (y - self.y) / self.height);
        ((0.0..1.0).contains(&x) && (0.0..1.0).contains(&y))
            .then_some((x * self.client.0, y * self.client.1))
    }

    fn clamp(&self, x: f64, y: f64) -> (f64, f64) {
        let along = |v: f64, start: f64, length: f64, client: f64| {
            if length <= 0.0 || client < 1.0 {
                return 0.0;
            }
            ((v - start) / length * client).clamp(0.0, client - 1.0)
        };
        (
            along(x, self.x, self.width, self.client.0),
            along(y, self.y, self.height, self.client.1),
        )
    }
}

#[derive(Default)]
struct State {
    playing: Option<u32>,
    /// Whether input is ours for now, even though a client is being played.
    paused: bool,
    /// Whether a click that ended a pause could go on as a double click.
    answered: bool,
    viewport: Viewport,
    /// Keys held down in the client, with how to release them.
    held: HashMap<u16, Key>,
    /// Flags of the `BUTTONS` held in the client.
    buttons: u32,
    /// Where the client last heard that the mouse is, if that's still what it thinks.
    position: Option<u32>,
    scroll: f64,
    /// Set in mouse look, with movement that's too small to send yet.
    look: Option<Look>,
}

#[derive(Default)]
struct Look {
    x: f64,
    y: f64,
}

/// Hide the pointer and keep it where it is, or let it go. Hiding is counted, so this
/// has to be called alternately.
#[cfg(target_os = "macos")]
fn hold_pointer(hold: bool) {
    CGAssociateMouseAndMouseCursorPosition(!hold);
    // The display is ignored.
    if hold {
        CGDisplayHideCursor(0);
    } else {
        CGDisplayShowCursor(0);
    }
}

impl State {
    /// The client that gets input.
    fn target(&self) -> Option<u32> {
        self.playing.filter(|_| !self.paused)
    }

    /// A button was pressed. Returns whether that's the rest of a double click that ended a
    /// pause, which isn't meant for what's there now.
    fn goes_on(&mut self, click_count: usize) -> bool {
        self.answered &= click_count > 1;
        self.answered
    }

    /// Add to how far the mouse has moved, in points. Returns the LPARAM for the whole
    /// pixels of it.
    fn turn(&mut self, x: f64, y: f64) -> Option<u32> {
        let scale = self.viewport.client.0 / self.viewport.width.max(1.0);
        let look = self.look.as_mut()?;
        let take = |rest: &mut f64, by: f64| {
            *rest += by * scale;
            let whole = rest.trunc();
            *rest -= whole;
            whole as i16
        };
        let (x, y) = (take(&mut look.x, x), take(&mut look.y, y));
        (x != 0 || y != 0).then_some(u32::from(y as u16) << 16 | u32::from(x as u16))
    }
}

#[derive(Clone)]
pub struct Input {
    send: Rc<Send>,
    state: Rc<RefCell<State>>,
    /// Whether to log what's sent, with `WALL_LOG=input`. Not with any other value, since
    /// that includes everything typed.
    log: bool,
    #[cfg(target_os = "linux")]
    native: Rc<RefCell<linux::Native>>,
    #[cfg(target_os = "windows")]
    native: Rc<RefCell<windows::Native>>,
}

impl Input {
    pub fn new(send: Send) -> Self {
        Self {
            send: Rc::new(send),
            state: Default::default(),
            log: std::env::var_os("WALL_LOG").is_some_and(|log| log == "input"),
            #[cfg(any(target_os = "linux", target_os = "windows"))]
            native: Default::default(),
        }
    }

    pub fn send(&self, pid: u32, id: u32, wparam: u32, lparam: u32) {
        if self.log
            && let Some(line) = input_log::line(pid, id, wparam, lparam)
        {
            eprintln!("{line}");
        }
        (self.send)(Message {
            pid,
            id,
            wparam,
            lparam,
        });
    }

    /// Switch which client gets input. The game limits itself to 10 frames a second
    /// while it's inactive, so this is also what keeps a wall of clients affordable.
    pub fn play(&self, pid: Option<u32>) {
        if self.state.borrow().playing == pid {
            return;
        }
        self.release();
        self.look(false);
        let mut state = self.state.borrow_mut();
        if let Some(old) = state.playing {
            self.idle(old);
        }
        *state = State {
            playing: pid,
            viewport: state.viewport,
            ..Default::default()
        };
        if let Some(new) = pid {
            self.wake(new);
        }
    }

    /// Start or stop turning the camera with the mouse, once the client played does.
    pub fn look(&self, on: bool) {
        #[cfg(target_os = "linux")]
        self.catch_up();
        let mut state = self.state.borrow_mut();
        if state.look.is_some() == on {
            return;
        }
        state.look = on.then(Look::default);
        // The client leaves its pointer in the middle.
        state.position = None;
        #[cfg(target_os = "macos")]
        hold_pointer(on);
        #[cfg(any(target_os = "linux", target_os = "windows"))]
        self.hold_pointer(on);
    }

    /// Let go of everything held down in the client. We aren't told when it's really let
    /// go of once another window or app is in front.
    pub fn release(&self) {
        #[cfg(target_os = "linux")]
        self.catch_up();
        let mut state = self.state.borrow_mut();
        let Some(pid) = state.playing else {
            return;
        };
        for (_, key) in state.held.drain() {
            self.send(pid, WM_KEYUP, key.vk, key.lparam(true));
        }
        let position = state.position.unwrap_or_default();
        let buttons = std::mem::take(&mut state.buttons);
        for button in BUTTONS.iter().filter(|button| buttons & button.flag != 0) {
            self.send(pid, button.up, button.wparam(0), position);
        }
    }

    /// Keep input from the client played, or give it back. It lets go of everything held
    /// down, but stays active.
    pub fn pause(&self, on: bool) {
        if on {
            self.release();
            self.look(false);
        }
        // What has come in until now is ours.
        #[cfg(target_os = "linux")]
        if !on {
            self.catch_up();
            self.leave_out_repeats();
        }
        let mut state = self.state.borrow_mut();
        (state.paused, state.answered) = (on, !on);
        state.position = None;
        state.scroll = 0.0;
    }

    /// Tell a client that it's active, so that it runs at full speed.
    pub fn wake(&self, pid: u32) {
        self.send(pid, WM_ACTIVATE, 1, 0);
        self.send(pid, WM_SETFOCUS, 0, 0);
    }

    pub fn idle(&self, pid: u32) {
        self.send(pid, WM_KILLFOCUS, 0, 0);
        self.send(pid, WM_ACTIVATE, 0, 0);
    }

    pub fn close(&self, pid: u32) {
        self.send(pid, WM_CLOSE, 0, 0);
    }

    pub fn set_viewport(&self, viewport: Viewport) {
        self.state.borrow_mut().viewport = viewport;
    }

    /// Start handling events in this view's window. Must be called on the main thread.
    #[cfg(target_os = "macos")]
    pub fn watch(&self, view: Retained<NSView>) -> Option<Retained<AnyObject>> {
        let input = self.clone();
        let handler = RcBlock::new(move |event: NonNull<NSEvent>| {
            let event_ref = unsafe { event.as_ref() };
            // We're also told about other windows, such as Settings.
            let ours = MainThreadMarker::new()
                .is_some_and(|mtm| event_ref.window(mtm).as_deref() == view.window().as_deref());
            let consumed = ours && input.handle(event_ref);
            if consumed { null_mut() } else { event.as_ptr() }
        });
        let mask = NSEventMask::KeyDown
            | NSEventMask::KeyUp
            | NSEventMask::FlagsChanged
            | NSEventMask::MouseMoved
            | NSEventMask::LeftMouseDown
            | NSEventMask::LeftMouseUp
            | NSEventMask::LeftMouseDragged
            | NSEventMask::RightMouseDown
            | NSEventMask::RightMouseUp
            | NSEventMask::RightMouseDragged
            | NSEventMask::OtherMouseDown
            | NSEventMask::OtherMouseUp
            | NSEventMask::OtherMouseDragged
            | NSEventMask::ScrollWheel;
        unsafe { NSEvent::addLocalMonitorForEventsMatchingMask_handler(mask, &handler) }
    }

    /// Returns whether the event went to a client, so gpui shouldn't see it.
    #[cfg(target_os = "macos")]
    fn handle(&self, event: &NSEvent) -> bool {
        // To gpui, a repeat is like any other press. So holding ⌘E would go to the wall and
        // then straight back into a client. And pressing ⌘ while walking makes W's repeats
        // look like ⌘W, which would close the client.
        if event.r#type() == NSEventType::KeyDown
            && event
                .modifierFlags()
                .contains(NSEventModifierFlags::Command)
            && event.isARepeat()
        {
            return true;
        }
        let mut state = self.state.borrow_mut();
        if state.paused {
            // A held key isn't an answer.
            return event.r#type() == NSEventType::KeyDown && event.isARepeat();
        }
        let pressed = matches!(
            event.r#type(),
            NSEventType::LeftMouseDown | NSEventType::RightMouseDown | NSEventType::OtherMouseDown
        );
        // Only mouse events have a click count.
        if pressed && state.goes_on(event.clickCount() as usize) {
            return true;
        }
        let Some(pid) = state.target() else {
            return false;
        };
        let send = |message, wparam, lparam| self.send(pid, message, wparam, lparam);

        let kind = event.r#type();
        match kind {
            NSEventType::KeyDown => {
                // Leave shortcuts to the launcher.
                if event
                    .modifierFlags()
                    .contains(NSEventModifierFlags::Command)
                {
                    return false;
                }
                let code = event.keyCode();
                if let Some(key) = Key::from_mac(code) {
                    if !event.isARepeat() {
                        state.held.insert(code, key);
                        send(WM_KEYDOWN, key.vk, key.lparam(false));
                    } else if !state.held.contains_key(&code) {
                        // It was pressed for something else, like answering a question.
                        return true;
                    }
                }
                let text = event.characters().map(|t| t.to_string());
                for c in text.unwrap_or_default().encode_utf16() {
                    let c = match c {
                        // AppKit's delete key sends DEL. Windows sends backspace.
                        0x7f => 0x08,
                        // Keypad Enter sends ETX, but so does Control-C.
                        0x03 if code == KEYPAD_ENTER => 0x0d,
                        // Private characters that AppKit uses for function keys.
                        0xf700..=0xf8ff => continue,
                        c => c,
                    };
                    send(WM_CHAR, c.into(), 1);
                }
                true
            }
            NSEventType::KeyUp => match state.held.remove(&event.keyCode()) {
                Some(key) => {
                    send(WM_KEYUP, key.vk, key.lparam(true));
                    true
                }
                None => false,
            },
            NSEventType::FlagsChanged => {
                let code = event.keyCode();
                let Some((key, flag)) = Key::from_mac_modifier(code) else {
                    return false;
                };
                if state.held.remove(&code).is_some() {
                    send(WM_KEYUP, key.vk, key.lparam(true));
                } else if event.modifierFlags().contains(flag) {
                    state.held.insert(code, key);
                    send(WM_KEYDOWN, key.vk, key.lparam(false));
                }
                true
            }
            _ => {
                let moved = matches!(
                    kind,
                    NSEventType::MouseMoved
                        | NSEventType::LeftMouseDragged
                        | NSEventType::RightMouseDragged
                        | NSEventType::OtherMouseDragged
                );
                if moved && state.look.is_some() {
                    if let Some(by) = state.turn(event.deltaX(), event.deltaY()) {
                        send(MOUSE_MOVED, 0, by);
                    }
                    return true;
                }
                let Some((x, y)) = locate(event) else {
                    return false;
                };
                let position = match state.viewport.locate(x, y) {
                    Some(position) => position,
                    // Keep following a drag that leaves the client.
                    None if state.buttons != 0 || state.look.is_some() => {
                        state.viewport.clamp(x, y)
                    }
                    None => return false,
                };
                let lparam = (position.1 as u32) << 16 | (position.0 as u32 & 0xffff);

                if kind == NSEventType::ScrollWheel {
                    state.scroll += if event.hasPreciseScrollingDeltas() {
                        event.scrollingDeltaY() / POINTS_PER_NOTCH
                    } else {
                        event.scrollingDeltaY().signum()
                    };
                    let notches = state.scroll.trunc();
                    if notches != 0.0 {
                        state.scroll -= notches;
                        let delta = (notches * WHEEL_DELTA) as i32 as u32;
                        send(WM_MOUSEWHEEL, delta << 16 | state.buttons, lparam);
                    }
                    return true;
                }

                // The client acts on wherever the mouse last moved to.
                if state.look.is_none() && state.position != Some(lparam) {
                    state.position = Some(lparam);
                    send(WM_MOUSEMOVE, state.buttons, lparam);
                }
                let down = match kind {
                    NSEventType::LeftMouseDown
                    | NSEventType::RightMouseDown
                    | NSEventType::OtherMouseDown => true,
                    NSEventType::LeftMouseUp
                    | NSEventType::RightMouseUp
                    | NSEventType::OtherMouseUp => false,
                    // Let gpui see movement too, so hovering its controls works.
                    _ => return state.buttons != 0,
                };
                let Some(button) = BUTTONS.get(event.buttonNumber() as usize) else {
                    return false;
                };
                if down {
                    state.buttons |= button.flag;
                } else if state.buttons & button.flag != 0 {
                    state.buttons &= !button.flag;
                } else {
                    // Already released, or it was pressed on something else.
                    return false;
                }
                let message = if down { button.down } else { button.up };
                send(message, button.wparam(state.buttons), lparam);
                true
            }
        }
    }
}

struct Button {
    /// Its MK_* flag.
    flag: u32,
    down: u32,
    up: u32,
    /// Which side button it is, or 0 for the main ones.
    side: u32,
}

/// Mouse buttons, in AppKit's order: left, right, middle, back and forward.
const BUTTONS: [Button; 5] = [
    Button::new(0x01, WM_LBUTTONDOWN, WM_LBUTTONUP, 0),
    Button::new(0x02, WM_RBUTTONDOWN, WM_RBUTTONUP, 0),
    Button::new(0x10, WM_MBUTTONDOWN, WM_MBUTTONUP, 0),
    Button::new(0x20, WM_XBUTTONDOWN, WM_XBUTTONUP, 1),
    Button::new(0x40, WM_XBUTTONDOWN, WM_XBUTTONUP, 2),
];

impl Button {
    const fn new(flag: u32, down: u32, up: u32, side: u32) -> Self {
        Self {
            flag,
            down,
            up,
            side,
        }
    }

    fn wparam(&self, held: u32) -> u32 {
        self.side << 16 | held
    }
}

/// Where a mouse event happened, from the top left of its window's content.
#[cfg(target_os = "macos")]
fn locate(event: &NSEvent) -> Option<(f64, f64)> {
    let mtm = MainThreadMarker::new()?;
    let view = event.window(mtm)?.contentView()?;
    let point = event.locationInWindow();
    Some((point.x, view.frame().size.height - point.y))
}

/// A Windows virtual key and the scan code of its position on a US keyboard, with
/// 0x100 for an extended key. The client goes by the scan code.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Key {
    vk: u32,
    scan: u32,
}

impl Key {
    fn lparam(self, up: bool) -> u32 {
        let flags = if up { 0xc000_0000 } else { 0 };
        flags | self.scan << 16 | 1
    }

    #[cfg(target_os = "macos")]
    fn from_mac_modifier(code: u16) -> Option<(Self, NSEventModifierFlags)> {
        let (vk, scan, flag) = match code {
            56 => (0x10, 0x2a, NSEventModifierFlags::Shift),
            60 => (0x10, 0x36, NSEventModifierFlags::Shift),
            59 => (0x11, 0x1d, NSEventModifierFlags::Control),
            62 => (0x11, 0x11d, NSEventModifierFlags::Control),
            58 => (0x12, 0x38, NSEventModifierFlags::Option),
            61 => (0x12, 0x138, NSEventModifierFlags::Option),
            _ => return None,
        };
        Some((Self { vk, scan }, flag))
    }

    #[cfg(any(not(target_os = "windows"), test))]
    fn from_mac(code: u16) -> Option<Self> {
        let (vk, scan) = match code {
            0 => (0x41, 0x1e),   // A
            1 => (0x53, 0x1f),   // S
            2 => (0x44, 0x20),   // D
            3 => (0x46, 0x21),   // F
            4 => (0x48, 0x23),   // H
            5 => (0x47, 0x22),   // G
            6 => (0x5a, 0x2c),   // Z
            7 => (0x58, 0x2d),   // X
            8 => (0x43, 0x2e),   // C
            9 => (0x56, 0x2f),   // V
            10 => (0xe2, 0x56),  // The extra key on ISO keyboards
            11 => (0x42, 0x30),  // B
            12 => (0x51, 0x10),  // Q
            13 => (0x57, 0x11),  // W
            14 => (0x45, 0x12),  // E
            15 => (0x52, 0x13),  // R
            16 => (0x59, 0x15),  // Y
            17 => (0x54, 0x14),  // T
            18 => (0x31, 0x02),  // 1
            19 => (0x32, 0x03),  // 2
            20 => (0x33, 0x04),  // 3
            21 => (0x34, 0x05),  // 4
            22 => (0x36, 0x07),  // 6
            23 => (0x35, 0x06),  // 5
            24 => (0xbb, 0x0d),  // =
            25 => (0x39, 0x0a),  // 9
            26 => (0x37, 0x08),  // 7
            27 => (0xbd, 0x0c),  // -
            28 => (0x38, 0x09),  // 8
            29 => (0x30, 0x0b),  // 0
            30 => (0xdd, 0x1b),  // ]
            31 => (0x4f, 0x18),  // O
            32 => (0x55, 0x16),  // U
            33 => (0xdb, 0x1a),  // [
            34 => (0x49, 0x17),  // I
            35 => (0x50, 0x19),  // P
            36 => (0x0d, 0x1c),  // Return
            37 => (0x4c, 0x26),  // L
            38 => (0x4a, 0x24),  // J
            39 => (0xde, 0x28),  // '
            40 => (0x4b, 0x25),  // K
            41 => (0xba, 0x27),  // ;
            42 => (0xdc, 0x2b),  // Backslash
            43 => (0xbc, 0x33),  // ,
            44 => (0xbf, 0x35),  // /
            45 => (0x4e, 0x31),  // N
            46 => (0x4d, 0x32),  // M
            47 => (0xbe, 0x34),  // .
            48 => (0x09, 0x0f),  // Tab
            49 => (0x20, 0x39),  // Space
            50 => (0xc0, 0x29),  // `
            51 => (0x08, 0x0e),  // Backspace
            53 => (0x1b, 0x01),  // Escape
            65 => (0x6e, 0x53),  // Keypad .
            67 => (0x6a, 0x37),  // Keypad *
            69 => (0x6b, 0x4e),  // Keypad +
            71 => (0x90, 0x145), // Clear, where Num Lock is
            75 => (0x6f, 0x135), // Keypad /
            KEYPAD_ENTER => (0x0d, 0x11c),
            78 => (0x6d, 0x4a),   // Keypad -
            82 => (0x60, 0x52),   // Keypad 0
            83 => (0x61, 0x4f),   // Keypad 1
            84 => (0x62, 0x50),   // Keypad 2
            85 => (0x63, 0x51),   // Keypad 3
            86 => (0x64, 0x4b),   // Keypad 4
            87 => (0x65, 0x4c),   // Keypad 5
            88 => (0x66, 0x4d),   // Keypad 6
            89 => (0x67, 0x47),   // Keypad 7
            91 => (0x68, 0x48),   // Keypad 8
            92 => (0x69, 0x49),   // Keypad 9
            96 => (0x74, 0x3f),   // F5
            97 => (0x75, 0x40),   // F6
            98 => (0x76, 0x41),   // F7
            99 => (0x72, 0x3d),   // F3
            100 => (0x77, 0x42),  // F8
            101 => (0x78, 0x43),  // F9
            103 => (0x7a, 0x57),  // F11
            109 => (0x79, 0x44),  // F10
            111 => (0x7b, 0x58),  // F12
            114 => (0x2d, 0x152), // Help, where Insert is
            115 => (0x24, 0x147), // Home
            116 => (0x21, 0x149), // Page Up
            117 => (0x2e, 0x153), // Forward Delete
            118 => (0x73, 0x3e),  // F4
            119 => (0x23, 0x14f), // End
            120 => (0x71, 0x3c),  // F2
            121 => (0x22, 0x151), // Page Down
            122 => (0x70, 0x3b),  // F1
            123 => (0x25, 0x14b), // Left
            124 => (0x27, 0x14d), // Right
            125 => (0x28, 0x150), // Down
            126 => (0x26, 0x148), // Up
            _ => return None,
        };
        Some(Self { vk, scan })
    }
}

#[cfg(test)]
impl Input {
    pub fn viewport(&self) -> Viewport {
        self.state.borrow().viewport
    }

    pub fn looks(&self) -> bool {
        self.state.borrow().look.is_some()
    }

    /// Pretend that W is held down.
    pub fn hold_w(&self) {
        let w = Key::from_mac(13).unwrap();
        self.state.borrow_mut().held.insert(13, w);
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use objc2_core_foundation::CGPoint;
    use objc2_foundation::NSString;

    use super::*;

    #[test]
    fn key_lparams_match_windows() {
        let w = Key::from_mac(13).unwrap();
        assert_eq!(w.lparam(false), 0x0011_0001);
        assert_eq!(w.lparam(true), 0xc011_0001);
        // Bit 24 marks extended keys.
        assert_eq!(Key::from_mac(126).unwrap().lparam(false), 0x0148_0001);
    }

    #[test]
    fn turning_adds_up() {
        let mut state = State {
            viewport: Viewport {
                width: 2048.0,
                client: (1024.0, 768.0),
                ..Default::default()
            },
            look: Some(Look::default()),
            ..Default::default()
        };
        // Half a pixel of the client's at a time.
        assert_eq!(state.turn(1.0, 0.0), None);
        assert_eq!(state.turn(1.0, -6.0), Some(0xfffd_0001));
        assert_eq!(state.turn(0.0, 0.0), None);
    }

    #[test]
    fn viewport_maps_to_client_pixels() {
        let viewport = Viewport {
            x: 100.0,
            y: 50.0,
            width: 2048.0,
            height: 1536.0,
            client: (1024.0, 768.0),
        };
        assert_eq!(viewport.locate(100.0, 50.0), Some((0.0, 0.0)));
        assert_eq!(viewport.locate(1124.0, 818.0), Some((512.0, 384.0)));
        assert_eq!(viewport.locate(99.0, 818.0), None);
        assert_eq!(viewport.clamp(0.0, 9999.0), (0.0, 767.0));
        // Before anything has been drawn.
        assert_eq!(Viewport::default().clamp(5.0, 5.0), (0.0, 0.0));
    }

    /// The kinds of message sent, with their WPARAMs.
    type Log = Rc<RefCell<Vec<(u32, u32)>>>;

    /// An `Input` playing client 1, and what it has sent since.
    fn playing() -> (Input, Log) {
        let sent = Log::default();
        let log = sent.clone();
        let input = Input::new(Box::new(move |message: Message| {
            log.borrow_mut().push((message.id, message.wparam));
        }));
        input.play(Some(1));
        sent.borrow_mut().clear();
        (input, sent)
    }

    fn key(kind: NSEventType, flags: NSEventModifierFlags, repeat: bool) -> Retained<NSEvent> {
        press(kind, flags, repeat, "w", 13)
    }

    fn press(
        kind: NSEventType,
        flags: NSEventModifierFlags,
        repeat: bool,
        text: &str,
        code: u16,
    ) -> Retained<NSEvent> {
        let text = NSString::from_str(text);
        NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
            kind, CGPoint::new(0.0, 0.0), flags, 0.0, 0, None, &text, &text, repeat, code,
        )
        .unwrap()
    }

    const NONE: NSEventModifierFlags = NSEventModifierFlags::empty();
    const COMMAND: NSEventModifierFlags = NSEventModifierFlags::Command;

    impl Input {
        /// Press ⌘E, or let it repeat. Returns whether gpui doesn't hear about it.
        pub fn takes_command_e(&self, repeat: bool) -> bool {
            self.handle(&press(NSEventType::KeyDown, COMMAND, repeat, "e", 14))
        }
    }

    #[test]
    fn shortcuts_do_not_repeat() {
        let (input, sent) = playing();
        let command_w = |repeat| input.handle(&key(NSEventType::KeyDown, COMMAND, repeat));
        for pid in [Some(1), None] {
            input.play(pid);
            sent.borrow_mut().clear();
            assert!(!command_w(false));
            assert!(command_w(true));
            // Pressing it again isn't a repeat.
            assert!(!command_w(false));
            assert_eq!(*sent.borrow(), []);
        }
        // Other keys still repeat in text fields.
        assert!(!input.handle(&key(NSEventType::KeyDown, NONE, true)));
    }

    #[test]
    fn walking_into_command_does_not_close_the_client() {
        let (input, sent) = playing();
        assert!(input.handle(&key(NSEventType::KeyDown, NONE, false)));
        // Swallowed, so it can't be the shortcut.
        assert!(input.handle(&key(NSEventType::KeyDown, COMMAND, true)));
        assert!(input.handle(&key(NSEventType::KeyUp, COMMAND, false)));
        assert_eq!(
            *sent.borrow(),
            [(WM_KEYDOWN, 0x57), (WM_CHAR, 'w'.into()), (WM_KEYUP, 0x57)]
        );
        // A deliberate ⌘W still gets through.
        assert!(!input.handle(&key(NSEventType::KeyDown, COMMAND, false)));
    }

    #[test]
    fn pausing_keeps_input_until_it_ends() {
        let (input, sent) = playing();
        input.handle(&key(NSEventType::KeyDown, NONE, false));
        sent.borrow_mut().clear();
        input.pause(true);
        assert_eq!(*sent.borrow(), [(WM_KEYUP, 0x57)]);
        // gpui gets new presses, and nobody gets held keys.
        assert!(input.handle(&key(NSEventType::KeyDown, NONE, true)));
        assert!(!input.handle(&key(NSEventType::KeyUp, NONE, false)));
        assert!(!input.handle(&key(NSEventType::KeyDown, NONE, false)));
        input.pause(false);
        // What answered can still be held.
        assert!(input.handle(&key(NSEventType::KeyDown, NONE, true)));
        input.handle(&key(NSEventType::KeyUp, NONE, false));
        assert_eq!(sent.borrow().len(), 1);
        input.handle(&key(NSEventType::KeyDown, NONE, false));
        assert_eq!(sent.borrow().len(), 3);
    }

    #[test]
    fn releases_only_once() {
        let (input, sent) = playing();
        input.handle(&key(NSEventType::KeyDown, NONE, false));
        input.state.borrow_mut().buttons = 0x02 | 0x40;
        sent.borrow_mut().clear();
        input.release();
        assert_eq!(
            *sent.borrow(),
            [(WM_KEYUP, 0x57), (WM_RBUTTONUP, 0), (WM_XBUTTONUP, 2 << 16)]
        );
        input.release();
        input.handle(&key(NSEventType::KeyUp, NONE, false));
        assert_eq!(sent.borrow().len(), 3);
    }

    #[test]
    fn only_keypad_enter_becomes_return() {
        let (input, sent) = playing();
        input.handle(&press(
            NSEventType::KeyDown,
            NONE,
            false,
            "\u{3}",
            KEYPAD_ENTER,
        ));
        input.handle(&press(NSEventType::KeyDown, NONE, false, "\u{3}", 8));
        let sent = sent.borrow();
        let typed: Vec<_> = sent.iter().filter(|(id, _)| *id == WM_CHAR).collect();
        assert_eq!(typed, [&(WM_CHAR, 0x0d), &(WM_CHAR, 0x03)]);
    }
}
