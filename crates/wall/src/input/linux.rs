//! Linux input. gpui says what was typed and what the mouse did in the window. Two things
//! it can't say come from Wayland itself, in `wayland.rs`: which physical key was
//! pressed, and how far the mouse moves while it's held in place for mouse look.
//!
//! On X11 there's only gpui. Keys are then found by the character they type on a US
//! keyboard, so the keypad's numbers can't be told from the others, and mouse look stops
//! at the edge of the screen.

use std::rc::Rc;
use std::time::Duration;

use gpui::{
    App, CursorHideMode, DispatchPhase, KeyDownEvent, KeyUpEvent, Keystroke, Modifiers,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, NavigationDirection, Pixels, Point,
    ScrollDelta, ScrollEvent, Window,
};

use super::*;
use wayland::{Raw, Wayland};

mod wayland;

/// How many lines gpui says one notch of a wheel is.
const LINES_PER_NOTCH: f64 = 3.0;

#[derive(Default)]
pub(super) struct Native {
    wayland: Option<Wayland>,
    /// Where the mouse last was in our window, for mouse look without Wayland.
    last: Option<(f64, f64)>,
    /// The modifiers held, without Wayland.
    modifiers: Modifiers,
}

/// Keys with these held are the launcher's shortcuts. The desktop takes most of Super's.
fn is_shortcut(modifiers: &Modifiers) -> bool {
    modifiers.control && modifiers.alt || modifiers.platform
}

impl Input {
    /// Get what gpui leaves out from Wayland, if that's what the window is on.
    pub fn watch(&self, window: &Window, cx: &mut App) {
        // Walking would hide the pointer.
        cx.set_cursor_hide_mode(CursorHideMode::Never);
        let Some(wayland) = Wayland::new(window) else {
            return;
        };
        self.native.borrow_mut().wayland = Some(wayland);
        // While the mouse is held in place, gpui hears nothing when it moves.
        let (state, native) = (Rc::downgrade(&self.state), Rc::downgrade(&self.native));
        let send = Rc::downgrade(&self.send);
        cx.spawn(async move |cx| {
            loop {
                let wait = {
                    let (Some(state), Some(native), Some(send)) =
                        (state.upgrade(), native.upgrade(), send.upgrade())
                    else {
                        return;
                    };
                    let input = Input {
                        send,
                        state,
                        native,
                    };
                    input.catch_up();
                    let state = input.state.borrow();
                    match (state.playing, &state.look) {
                        (None, _) => 100,
                        (Some(_), None) => 16,
                        (Some(_), Some(_)) => 4,
                    }
                };
                let timer = cx.background_executor().timer(Duration::from_millis(wait));
                timer.await;
            }
        })
        .detach();
    }

    /// Stop using Wayland. It has to be before gpui closes the connection.
    pub fn unwatch(&self) {
        self.native.borrow_mut().wayland = None;
    }

    /// Handle whatever has come in from Wayland. Doing this first, before anything from
    /// gpui, keeps the two in order.
    pub(super) fn catch_up(&self) {
        let events = match &mut self.native.borrow_mut().wayland {
            Some(wayland) => wayland.take(),
            None => return,
        };
        for event in events {
            match event {
                Raw::Key {
                    code,
                    down,
                    shortcut,
                } => {
                    if let Some(key) = Key::from_evdev(code) {
                        self.key(key, down && !shortcut);
                    }
                }
                Raw::Moved(x, y) => self.turned(x, y),
            }
        }
    }

    fn key(&self, key: Key, down: bool) {
        let mut state = self.state.borrow_mut();
        let Some(pid) = state.playing else {
            return;
        };
        let id = key.scan as u16;
        if !down {
            // Otherwise it was pressed before playing, or as part of a shortcut.
            if state.held.remove(&id).is_some() {
                self.send(pid, WM_KEYUP, key.vk, key.lparam(true));
            }
        } else if state.held.insert(id, key).is_none() {
            self.send(pid, WM_KEYDOWN, key.vk, key.lparam(false));
        }
    }

    fn turned(&self, x: f64, y: f64) {
        let mut state = self.state.borrow_mut();
        if let Some(pid) = state.playing
            && let Some(by) = state.turn(x, y)
        {
            self.send(pid, MOUSE_MOVED, 0, by);
        }
    }

    /// Hold the pointer in place, or let it go.
    pub(super) fn hold_pointer(&self, hold: bool) {
        if let Some(wayland) = &mut self.native.borrow_mut().wayland {
            wayland.hold_pointer(hold);
        }
    }

    /// Whether keys come from Wayland, rather than gpui.
    fn has_keys(&self) -> bool {
        let native = self.native.borrow();
        native.wayland.as_ref().is_some_and(Wayland::has_keys)
    }

    fn has_movement(&self) -> bool {
        let native = self.native.borrow();
        native.wayland.as_ref().is_some_and(Wayland::has_movement)
    }

    /// Returns whether the event went to a client, so nothing else should get it. gpui
    /// has already taken out the launcher's shortcuts, except for repeats.
    pub fn key_down(&self, event: &KeyDownEvent) -> bool {
        self.catch_up();
        let Some(pid) = self.state.borrow().playing else {
            return false;
        };
        if is_shortcut(&event.keystroke.modifiers) {
            return false;
        }
        if !self.has_keys()
            && !event.is_held
            && let Some(key) = Key::from_name(&event.keystroke.key)
        {
            self.key(key, true);
        }
        for unit in typed(&event.keystroke).encode_utf16() {
            self.send(pid, WM_CHAR, unit.into(), 1);
        }
        true
    }

    pub fn key_up(&self, event: &KeyUpEvent) {
        self.catch_up();
        if !self.has_keys()
            && let Some(key) = Key::from_name(&event.keystroke.key)
        {
            self.key(key, false);
        }
    }

    pub fn modifiers_changed(&self, new: Modifiers) {
        self.catch_up();
        let old = std::mem::replace(&mut self.native.borrow_mut().modifiers, new);
        if self.has_keys() {
            return;
        }
        for (was, is, scan) in [
            (old.shift, new.shift, 0x2a),
            (old.control, new.control, 0x1d),
            (old.alt, new.alt, 0x38),
        ] {
            if was != is
                && let Some(key) = Key::from_scan(scan)
            {
                self.key(key, is);
            }
        }
    }

    /// Get mouse events before anything drawn in the window does. Only while painting, for
    /// the next frame.
    pub fn watch_mouse(&self, window: &mut Window) {
        let input = self.clone();
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
            if phase == DispatchPhase::Capture && input.mouse_moved(event.position) {
                cx.stop_propagation();
            }
        });
        let input = self.clone();
        window.on_mouse_event(move |event: &MouseDownEvent, phase, _, cx| {
            if phase == DispatchPhase::Capture
                && input.mouse_button(event.button, true, event.position)
            {
                cx.stop_propagation();
            }
        });
        let input = self.clone();
        window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
            if phase == DispatchPhase::Capture
                && input.mouse_button(event.button, false, event.position)
            {
                cx.stop_propagation();
            }
        });
        let input = self.clone();
        window.on_mouse_event(move |event: &ScrollEvent, phase, _, cx| {
            if phase == DispatchPhase::Capture && input.scrolled(event) {
                cx.stop_propagation();
            }
        });
    }

    fn mouse_moved(&self, at: Point<Pixels>) -> bool {
        self.catch_up();
        let to = (f64::from(at.x), f64::from(at.y));
        let last = self.native.borrow_mut().last.replace(to);
        if self.state.borrow().look.is_some() {
            if !self.has_movement()
                && let Some(last) = last
            {
                self.turned(to.0 - last.0, to.1 - last.1);
            }
            return true;
        }
        // Let gpui see movement too, so hovering its controls works.
        self.point(at).is_some() && self.state.borrow().buttons != 0
    }

    /// Tell the client that the mouse is here, unless it's outside. Returns the client's
    /// PID, and the LPARAM for the position.
    fn point(&self, at: Point<Pixels>) -> Option<(u32, u32)> {
        let mut state = self.state.borrow_mut();
        let pid = state.playing?;
        let (x, y) = (f64::from(at.x), f64::from(at.y));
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
        Some((pid, lparam))
    }

    fn mouse_button(&self, button: MouseButton, down: bool, at: Point<Pixels>) -> bool {
        self.catch_up();
        let Some((pid, lparam)) = self.point(at) else {
            return false;
        };
        let button = &BUTTONS[match button {
            MouseButton::Left => 0,
            MouseButton::Right => 1,
            MouseButton::Middle => 2,
            MouseButton::Navigate(NavigationDirection::Back) => 3,
            MouseButton::Navigate(NavigationDirection::Forward) => 4,
        }];
        let mut state = self.state.borrow_mut();
        if down {
            state.buttons |= button.flag;
        } else if state.buttons & button.flag != 0 {
            state.buttons &= !button.flag;
        } else {
            // Already released, or it was pressed on something else.
            return false;
        }
        let message = if down { button.down } else { button.up };
        self.send(pid, message, button.wparam(state.buttons), lparam);
        true
    }

    fn scrolled(&self, event: &ScrollEvent) -> bool {
        self.catch_up();
        let Some((pid, lparam)) = self.point(event.position) else {
            return false;
        };
        let (x, y, notch) = match event.delta {
            ScrollDelta::Lines(by) => (by.x.into(), by.y.into(), LINES_PER_NOTCH),
            ScrollDelta::Pixels(by) => (by.x.into(), by.y.into(), POINTS_PER_NOTCH),
        };
        // gpui makes Shift scroll sideways, but it's a key like any other to the game.
        let by: f64 = if event.modifiers.shift && y == 0.0 {
            x
        } else {
            y
        };
        let mut state = self.state.borrow_mut();
        state.scroll += by / notch;
        let notches = state.scroll.trunc();
        if notches != 0.0 {
            state.scroll -= notches;
            let delta = (notches * WHEEL_DELTA) as i32 as u32;
            self.send(pid, WM_MOUSEWHEEL, delta << 16 | state.buttons, lparam);
        }
        true
    }
}

/// What Windows would say this types, control characters included.
fn typed(keystroke: &Keystroke) -> String {
    let modifiers = &keystroke.modifiers;
    if modifiers.alt {
        return String::new();
    }
    match (keystroke.key.as_str(), &keystroke.key_char) {
        ("enter", _) => "\r".into(),
        ("tab", _) => "\t".into(),
        ("backspace", _) => "\u{8}".into(),
        ("escape", _) => "\u{1b}".into(),
        (key, None) if modifiers.control => match key.as_bytes() {
            [letter @ b'a'..=b'z'] => char::from(letter - b'a' + 1).into(),
            _ => String::new(),
        },
        (_, text) => text.clone().unwrap_or_default(),
    }
}

impl Key {
    /// The key with this scan code, if the client could want it.
    fn from_scan(scan: u32) -> Option<Self> {
        let vk = match scan {
            0x2a | 0x36 => 0x10,
            0x1d | 0x11d => 0x11,
            0x38 | 0x138 => 0x12,
            // The same keys as on a Mac, which has codes up to 126.
            _ => {
                return (0..=126)
                    .filter_map(Self::from_mac)
                    .find(|key| key.scan == scan);
            }
        };
        Some(Self { vk, scan })
    }

    /// The key with this code in Linux's input-event-codes.h, which numbers the keys of
    /// the first PCs by their scan codes, and the rest in its own way.
    fn from_evdev(code: u32) -> Option<Self> {
        Self::from_scan(match code {
            69 => 0x145, // Num Lock
            1..=88 => code,
            96 => 0x11c,  // Keypad Enter
            97 => 0x11d,  // Right Control
            98 => 0x135,  // Keypad /
            100 => 0x138, // Right Alt
            102 => 0x147, // Home
            103 => 0x148, // Up
            104 => 0x149, // Page Up
            105 => 0x14b, // Left
            106 => 0x14d, // Right
            107 => 0x14f, // End
            108 => 0x150, // Down
            109 => 0x151, // Page Down
            110 => 0x152, // Insert
            111 => 0x153, // Delete
            _ => return None,
        })
    }

    /// The key with gpui's name for it, if this is a US keyboard.
    fn from_name(name: &str) -> Option<Self> {
        /// Keys side by side, from the scan code of the first, without and with Shift.
        const ROWS: [(u32, &str, &str); 4] = [
            (0x02, "1234567890-=", "!@#$%^&*()_+"),
            (0x10, "qwertyuiop[]", "QWERTYUIOP{}"),
            (0x1e, "asdfghjkl;'`", "ASDFGHJKL:\"~"),
            (0x2b, "\\zxcvbnm,./", "|ZXCVBNM<>?"),
        ];
        let mut chars = name.chars();
        if let (Some(c), None) = (chars.next(), chars.next()) {
            return ROWS.iter().find_map(|(first, plain, shifted)| {
                let i = plain.find(c).or_else(|| shifted.find(c))?;
                Self::from_scan(first + i as u32)
            });
        }
        Self::from_scan(match name {
            "escape" => 0x01,
            "backspace" => 0x0e,
            "tab" => 0x0f,
            "enter" => 0x1c,
            "space" => 0x39,
            "f11" => 0x57,
            "f12" => 0x58,
            "home" => 0x147,
            "up" => 0x148,
            "pageup" => 0x149,
            "left" => 0x14b,
            "right" => 0x14d,
            "end" => 0x14f,
            "down" => 0x150,
            "pagedown" => 0x151,
            "insert" => 0x152,
            "delete" => 0x153,
            _ => match name.strip_prefix('f')?.parse() {
                Ok(n @ 1..=10) => 0x3a + n,
                _ => return None,
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use gpui::{point, px};

    use super::*;

    type Log = Rc<RefCell<Vec<(u32, u32, u32)>>>;

    /// An `Input` playing client 1 at half its size, and what it has sent since.
    fn playing() -> (Input, Log) {
        let sent = Log::default();
        let log = sent.clone();
        let input = Input::new(Box::new(move |message: Message| {
            let Message {
                id, wparam, lparam, ..
            } = message;
            log.borrow_mut().push((id, wparam, lparam));
        }));
        input.play(Some(1));
        input.set_viewport(Viewport {
            x: 100.0,
            y: 50.0,
            width: 512.0,
            height: 384.0,
            client: (1024.0, 768.0),
        });
        sent.borrow_mut().clear();
        (input, sent)
    }

    fn at(x: f32, y: f32) -> Point<Pixels> {
        point(px(x), px(y))
    }

    fn down(keystroke: &'static str) -> KeyDownEvent {
        KeyDownEvent {
            keystroke: Keystroke::parse(keystroke).unwrap().with_simulated_ime(),
            is_held: false,
            prefer_character_input: false,
        }
    }

    fn up(keystroke: &'static str) -> KeyUpEvent {
        KeyUpEvent {
            keystroke: Keystroke::parse(keystroke).unwrap(),
        }
    }

    #[test]
    fn keys_have_the_scan_codes_of_windows() {
        let key = |vk, scan| Some(Key { vk, scan });
        assert_eq!(Key::from_evdev(17), key(0x57, 0x11)); // W
        assert_eq!(Key::from_evdev(42), key(0x10, 0x2a)); // Left Shift
        assert_eq!(Key::from_evdev(97), key(0x11, 0x11d)); // Right Control
        assert_eq!(Key::from_evdev(103), key(0x26, 0x148)); // Up
        assert_eq!(Key::from_evdev(72), key(0x68, 0x48)); // Keypad 8
        assert_eq!(Key::from_evdev(88), key(0x7b, 0x58)); // F12
        assert_eq!(Key::from_evdev(125), None); // Super
        // By name, with or without Shift.
        for (name, scan) in [
            ("w", 0x11),
            ("!", 0x02),
            ("/", 0x35),
            ("~", 0x29),
            ("f10", 0x44),
        ] {
            assert_eq!(Key::from_name(name).unwrap().scan, scan, "{name}");
        }
        assert_eq!(Key::from_name("f13"), None);
        assert_eq!(Key::from_name("é"), None);
    }

    #[test]
    fn repeats_type_but_do_not_press_again() {
        let (input, sent) = playing();
        assert!(input.key_down(&down("w")));
        let repeat = KeyDownEvent {
            is_held: true,
            ..down("w")
        };
        assert!(input.key_down(&repeat));
        input.key_up(&up("w"));
        input.key_up(&up("w"));
        assert_eq!(
            *sent.borrow(),
            [
                (WM_KEYDOWN, 0x57, 0x0011_0001),
                (WM_CHAR, 'w'.into(), 1),
                (WM_CHAR, 'w'.into(), 1),
                (WM_KEYUP, 0x57, 0xc011_0001),
            ]
        );
    }

    #[test]
    fn shortcuts_stay_in_the_launcher() {
        let (input, sent) = playing();
        for keystroke in ["ctrl-alt-e", "super-e"] {
            assert!(!input.key_down(&down(keystroke)));
        }
        assert!(sent.borrow().is_empty());
        input.play(None);
        sent.borrow_mut().clear();
        assert!(!input.key_down(&down("w")));
        assert!(!input.mouse_button(MouseButton::Left, true, at(200.0, 100.0)));
        assert!(sent.borrow().is_empty());
    }

    #[test]
    fn types_control_characters() {
        let text = |key| typed(&down(key).keystroke);
        assert_eq!(text("enter"), "\r");
        assert_eq!(text("backspace"), "\u{8}");
        assert_eq!(text("ctrl-c"), "\u{3}");
        assert_eq!(text("alt-c"), "");
        assert_eq!(text("left"), "");
    }

    #[test]
    fn the_mouse_only_reaches_the_client_it_is_over() {
        let (input, sent) = playing();
        // The title bar.
        assert!(!input.mouse_button(MouseButton::Left, true, at(200.0, 20.0)));
        input.mouse_button(MouseButton::Left, false, at(200.0, 100.0));
        sent.borrow_mut().clear();

        assert!(input.mouse_button(MouseButton::Right, true, at(356.0, 242.0)));
        // Off the left side, while dragging.
        assert!(input.mouse_moved(at(50.0, 242.0)));
        assert!(input.mouse_button(MouseButton::Right, false, at(50.0, 242.0)));
        assert!(!input.mouse_moved(at(40.0, 242.0)));
        let (middle, edge) = (384 << 16 | 512, 384 << 16);
        assert_eq!(
            *sent.borrow(),
            [
                (WM_MOUSEMOVE, 0, middle),
                (WM_RBUTTONDOWN, 2, middle),
                (WM_MOUSEMOVE, 2, edge),
                (WM_RBUTTONUP, 0, edge),
            ]
        );
    }

    #[test]
    fn scrolls_whole_notches() {
        let (input, sent) = playing();
        let scroll = |delta, shift| ScrollEvent {
            position: at(356.0, 242.0),
            delta,
            modifiers: Modifiers {
                shift,
                ..Default::default()
            },
            ..Default::default()
        };
        input.scrolled(&scroll(ScrollDelta::Lines(point(0.0, -3.0)), false));
        input.scrolled(&scroll(ScrollDelta::Lines(point(3.0, 0.0)), true));
        input.scrolled(&scroll(ScrollDelta::Pixels(at(0.0, 20.0)), false));
        input.scrolled(&scroll(ScrollDelta::Pixels(at(0.0, 20.0)), false));
        let sent = sent.borrow();
        let wheel = sent.iter().filter(|(id, ..)| *id == WM_MOUSEWHEEL);
        let deltas: Vec<_> = wheel.map(|(_, wparam, _)| (wparam >> 16) as i16).collect();
        assert_eq!(deltas, [-120, 120, 120]);
    }

    #[test]
    fn looking_sends_movement_not_places() {
        let (input, sent) = playing();
        input.mouse_moved(at(200.0, 100.0));
        input.look(true);
        sent.borrow_mut().clear();
        // Each point is two of the client's pixels.
        input.mouse_moved(at(210.0, 95.0));
        assert_eq!(*sent.borrow(), [(MOUSE_MOVED, 0, 0xfff6_0014)]);
        input.look(false);
        input.mouse_moved(at(211.0, 95.0));
        assert_eq!(sent.borrow().last().unwrap().0, WM_MOUSEMOVE);
    }
}
