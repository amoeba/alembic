//! Linux input. gpui says what was typed and what the mouse did in the window. Two things
//! it can't say come from Wayland itself, in `wayland.rs`: which physical key was
//! pressed, and how far the mouse moves while it's held in place for mouse look.
//!
//! On X11 there's only gpui. Keys are then found by the character they type on a US
//! keyboard, so the keypad's numbers can't be told from the others, and mouse look stops
//! at the edge of the screen.

use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{
    App, CursorHideMode, DispatchPhase, KeyDownEvent, KeyUpEvent, Keystroke, Modifiers,
    MouseButton, MouseDownEvent, MouseExitEvent, MouseMoveEvent, MouseUpEvent, NavigationDirection,
    Pixels, Point, ScrollDelta, ScrollEvent, Subscription, Window,
};

use super::*;
use wayland::{Raw, Wayland};

mod wayland;

/// How many lines gpui says one notch of a wheel is.
const LINES_PER_NOTCH: f64 = 3.0;
/// How long gpui could take to pass on a key that Wayland has told us about. It reads both
/// at once, so any it's silent about for this long, it never will.
const STALE: Duration = Duration::from_millis(100);

#[derive(Default)]
pub(super) struct Native {
    wayland: Option<Wayland>,
    /// What Wayland has told us, but gpui hasn't yet.
    waiting: VecDeque<(Instant, Raw)>,
    /// Whether keys come from Wayland, rather than gpui.
    has_keys: bool,
    /// The last key pressed.
    press: Press,
    /// Without Wayland, keys that are down, by gpui's names and with their scan codes.
    down: HashMap<String, Option<u16>>,
    /// Where the mouse last was in our window, for mouse look without Wayland.
    last: Option<(f64, f64)>,
    /// The modifiers held, without Wayland.
    modifiers: Modifiers,
    /// gpui may have shown the pointer since we hid it.
    hide: bool,
}

#[derive(Default)]
struct Press {
    keystroke: Keystroke,
    /// Wayland's code for the key.
    code: Option<u32>,
    scan: Option<u16>,
    /// Whether it's still down, if Wayland tells us.
    down: bool,
    /// Whether what gpui last said was the key being pressed, not repeating.
    fresh: bool,
}

/// What's in both gpui's events and ours, to keep the two in step.
#[derive(Clone, Copy, PartialEq)]
enum Mark {
    Press,
    Button,
}

impl Raw {
    fn mark(&self) -> Option<Mark> {
        match self {
            // gpui only says that modifiers and locks have changed.
            Raw::Key {
                code: 29 | 42 | 54 | 56 | 58 | 69 | 97 | 100 | 125 | 126,
                ..
            } => None,
            Raw::Key { down: true, .. } => Some(Mark::Press),
            Raw::Button => Some(Mark::Button),
            _ => None,
        }
    }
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
                    input.tick();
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

    /// See every key before the launcher's shortcuts do, and keep one that's held from
    /// running them again. gpui's repeats are like any other press to them.
    pub fn guard_shortcuts(&self, cx: &mut App) -> Subscription {
        let input = self.clone();
        cx.intercept_keystrokes(move |event, _, cx| {
            // In setup, we don't hear when keys are let go of.
            let ours = event.context_stack.iter().any(|on| on.contains("Wall"));
            if ours && !input.pressed(&event.keystroke) && is_shortcut(&event.keystroke.modifiers) {
                cx.stop_propagation();
            }
        })
    }

    /// gpui says that this was pressed, or that it's repeating. Returns whether it was
    /// pressed.
    fn pressed(&self, keystroke: &Keystroke) -> bool {
        // gpui's way of saying that a modifier was pressed and let go of.
        if let "shift" | "control" | "alt" | "platform" | "function" = keystroke.key.as_str() {
            return false;
        }
        self.fetch();
        if !self.native.borrow().has_keys {
            let mut native = self.native.borrow_mut();
            let scan = Key::from_name(&keystroke.key).map(|key| key.scan as u16);
            // Shift can change the name of a key while it's held.
            let held = native.down.contains_key(&keystroke.key)
                || scan.is_some() && native.down.values().any(|down| *down == scan);
            if !held {
                native.down.insert(keystroke.key.clone(), scan);
            }
            native.press.scan = scan;
            native.press.fresh = !held;
            return !held;
        }

        let fresh = {
            let native = self.native.borrow();
            let next = native.waiting.iter().find_map(|(_, raw)| match raw {
                Raw::Key { code, .. } if raw.mark() == Some(Mark::Press) => Some(*code),
                _ => None,
            });
            let last = &native.press;
            // After a delay, a repeat can come while the next press is already waiting.
            let repeats = last.keystroke == *keystroke && (next.is_none() || last.down);
            !repeats || next.is_some() && next == last.code
        };
        self.native.borrow_mut().press.fresh = fresh;
        if fresh {
            {
                let press = &mut self.native.borrow_mut().press;
                press.keystroke = keystroke.clone();
                // Unless Wayland says otherwise, it's from an input method.
                (press.code, press.scan, press.down) = (None, None, false);
            }
            self.catch_up_to(Some(Mark::Press));
        }
        fresh
    }

    /// Forget which keys are down, once we stop hearing about them.
    pub fn forget_keys(&self) {
        self.native.borrow_mut().down.clear();
    }

    fn fetch(&self) {
        let mut native = self.native.borrow_mut();
        let native = &mut *native;
        if let Some(wayland) = &mut native.wayland {
            let now = Instant::now();
            native
                .waiting
                .extend(wayland.take().into_iter().map(|raw| (now, raw)));
            native.has_keys = wayland.has_keys();
        }
    }

    /// Handle what has come in from Wayland, up to the next thing that gpui will also
    /// tell us about.
    pub(super) fn catch_up(&self) {
        self.catch_up_to(None);
    }

    /// Handle what has come in from Wayland, up to and including what gpui is telling us
    /// about now. This keeps the two in order.
    fn catch_up_to(&self, mark: Option<Mark>) {
        self.fetch();
        // If it isn't there, don't take what's for later.
        let mark = mark.filter(|mark| {
            let native = self.native.borrow();
            let mut marks = native.waiting.iter().filter_map(|(_, raw)| raw.mark());
            marks.any(|waiting| waiting == *mark)
        });
        loop {
            let raw = {
                let mut native = self.native.borrow_mut();
                let next = native.waiting.front().and_then(|(_, raw)| raw.mark());
                if mark.is_none() && next.is_some() {
                    return;
                }
                native.waiting.pop_front()
            };
            let Some((_, raw)) = raw else {
                return;
            };
            let reached = mark.is_some() && raw.mark() == mark;
            self.take(raw);
            if reached {
                return;
            }
        }
    }

    fn take(&self, raw: Raw) {
        match raw {
            Raw::Key {
                code,
                down,
                shortcut,
            } => {
                let is_press = raw.mark() == Some(Mark::Press);
                let key = Key::from_evdev(code);
                let press = &mut self.native.borrow_mut().press;
                if is_press {
                    press.code = Some(code);
                    press.scan = key.map(|key| key.scan as u16);
                    press.down = true;
                } else if !down && press.code == Some(code) {
                    press.down = false;
                }
                if let Some(key) = key {
                    self.key(key, down && !shortcut);
                }
            }
            Raw::Button => {}
            Raw::Moved(x, y) => self.turned(x, y),
        }
    }

    /// Catch up when gpui has nothing to say.
    fn tick(&self) {
        self.fetch();
        // Pressing these late could leave them held.
        self.native
            .borrow_mut()
            .waiting
            .retain(|(at, raw)| raw.mark().is_none() || at.elapsed() < STALE);
        self.catch_up();
        let mut native = self.native.borrow_mut();
        if std::mem::take(&mut native.hide)
            && let Some(wayland) = &native.wayland
        {
            wayland.hide_pointer();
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
        let mut native = self.native.borrow_mut();
        // The mouse can have been elsewhere since.
        native.last = None;
        if let Some(wayland) = &mut native.wayland {
            wayland.hold_pointer(hold);
        }
    }

    fn has_keys(&self) -> bool {
        self.native.borrow().has_keys
    }

    fn has_movement(&self) -> bool {
        let native = self.native.borrow();
        native.wayland.as_ref().is_some_and(Wayland::has_movement)
    }

    /// Returns whether the event went to a client, so nothing else should get it. This
    /// comes after `pressed`, and after gpui has taken out the launcher's shortcuts.
    pub fn key_down(&self, event: &KeyDownEvent) -> bool {
        let Some(pid) = self.state.borrow().playing else {
            return false;
        };
        if is_shortcut(&event.keystroke.modifiers) {
            return false;
        }
        let (fresh, scan) = {
            let press = &self.native.borrow().press;
            (press.fresh, press.scan)
        };
        if fresh
            && !self.has_keys()
            && let Some(key) = Key::from_name(&event.keystroke.key)
        {
            self.key(key, true);
        }
        // It could have been held since before playing this client.
        let held = |scan| self.state.borrow().held.contains_key(&scan);
        if fresh || scan.is_none_or(held) {
            for unit in typed(&event.keystroke).encode_utf16() {
                self.send(pid, WM_CHAR, unit.into(), 1);
            }
        }
        true
    }

    pub fn key_up(&self, event: &KeyUpEvent) {
        self.catch_up();
        if self.has_keys() {
            return;
        }
        let name = &event.keystroke.key;
        let down = &mut self.native.borrow_mut().down;
        let up: Vec<Option<u16>> = if let Some(scan) = down.remove(name) {
            vec![scan]
        } else {
            // Its name changed while it was down, because Shift did. On a US keyboard,
            // both names are for the same key.
            let scan = Key::from_name(name).map(|key| key.scan as u16);
            let same = |down: &Option<u16>| scan.is_some() && *down == scan;
            let any = down.values().any(same);
            // On others, all we know is that it isn't a letter, which keep theirs. One let
            // go of too early is better than one that's stuck.
            let is_symbol = |name: &str| {
                let mut chars = name.chars();
                chars.next().is_some_and(|c| !c.is_alphabetic()) && chars.next().is_none()
            };
            let up = down.extract_if(|name, down| if any { same(down) } else { is_symbol(name) });
            up.map(|(_, scan)| scan).collect()
        };
        for key in up.into_iter().flatten() {
            if let Some(key) = Key::from_scan(key.into()) {
                self.key(key, false);
            }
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
        window.on_mouse_event(move |_: &MouseExitEvent, phase, _, _| {
            if phase == DispatchPhase::Capture {
                input.native.borrow_mut().last = None;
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
            self.native.borrow_mut().hide = true;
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
        self.catch_up_to(Some(Mark::Button));
        self.native.borrow_mut().hide = self.state.borrow().look.is_some();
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
            // Only the keypad's are named, rather than being the character.
            "decimal" | "separator" => 0x53,
            "multiply" => 0x37,
            "add" => 0x4e,
            "subtract" => 0x4a,
            "divide" => 0x135,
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
            ("add", 0x4e),
        ] {
            assert_eq!(Key::from_name(name).unwrap().scan, scan, "{name}");
        }
        assert_eq!(Key::from_name("f13"), None);
        assert_eq!(Key::from_name("é"), None);
    }

    /// What gpui does with a key, other than running shortcuts.
    fn press(input: &Input, keystroke: &'static str) -> bool {
        let event = down(keystroke);
        input.pressed(&event.keystroke);
        input.key_down(&event)
    }

    #[test]
    fn repeats_type_but_do_not_press_again() {
        let (input, sent) = playing();
        assert!(press(&input, "w"));
        assert!(press(&input, "w"));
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
    fn keys_held_since_before_playing_are_left_out() {
        let (input, sent) = playing();
        input.play(None);
        press(&input, "w");
        input.play(Some(2));
        sent.borrow_mut().clear();
        press(&input, "w");
        input.key_up(&up("w"));
        assert!(sent.borrow().is_empty());
    }

    #[test]
    fn keys_do_not_stick_when_shift_renames_them() {
        let let_go = |pressed, released| {
            let (input, sent) = playing();
            press(&input, "w");
            press(&input, pressed);
            input.key_up(&up(released));
            let ups: Vec<_> = sent
                .borrow()
                .iter()
                .filter(|m| m.0 == WM_KEYUP)
                .copied()
                .collect();
            assert_eq!(input.state.borrow().held.len(), 1, "{pressed}");
            assert!(input.state.borrow().held.contains_key(&0x11));
            ups.iter().map(|up| up.2 >> 16 & 0xff).collect::<Vec<_>>()
        };
        // 1 on a US keyboard, and 7 on a German one.
        assert_eq!(let_go("!", "1"), [0x02]);
        assert_eq!(let_go("/", "7"), [0x35]);
    }

    fn raw(code: u32, down: bool) -> Raw {
        Raw::Key {
            code,
            down,
            shortcut: false,
        }
    }

    /// An `Input` that gets keys from Wayland.
    fn on_wayland(waiting: impl IntoIterator<Item = Raw>) -> (Input, Log) {
        let (input, sent) = playing();
        {
            let mut native = input.native.borrow_mut();
            native.has_keys = true;
            let waiting = waiting.into_iter().map(|raw| (Instant::now(), raw));
            native.waiting.extend(waiting);
        }
        (input, sent)
    }

    #[test]
    fn a_backlog_stays_in_order() {
        // Enter, then A with Shift, then a click, all before we could handle any of it.
        let (input, sent) = on_wayland([
            raw(28, true),
            raw(28, false),
            raw(42, true),
            raw(30, true),
            raw(30, false),
            Raw::Button,
            raw(42, false),
        ]);
        input.tick();
        assert!(sent.borrow().is_empty());
        press(&input, "enter");
        input.key_up(&up("enter"));
        press(&input, "shift-a");
        input.key_up(&up("a"));
        input.mouse_button(MouseButton::Left, true, at(356.0, 242.0));
        input.tick();
        let sent: Vec<_> = sent.borrow().iter().map(|m| (m.0, m.1)).collect();
        assert_eq!(
            sent,
            [
                (WM_KEYDOWN, 0x0d),
                (WM_CHAR, 0x0d),
                (WM_KEYUP, 0x0d),
                (WM_KEYDOWN, 0x10),
                (WM_KEYDOWN, 0x41),
                (WM_CHAR, 'A'.into()),
                (WM_KEYUP, 0x41),
                (WM_MOUSEMOVE, 0),
                (WM_LBUTTONDOWN, 1),
                (WM_KEYUP, 0x10),
            ]
        );
    }

    #[test]
    fn the_next_client_gets_what_was_pressed_after_switching() {
        let two = Raw::Key {
            code: 3,
            down: true,
            shortcut: true,
        };
        let (input, sent) = on_wayland([two, raw(3, false), raw(17, true)]);
        assert!(input.pressed(&down("ctrl-alt-2").keystroke));
        input.play(Some(2));
        let switched = sent.borrow().len();
        assert!(sent.borrow().iter().all(|(id, ..)| *id != WM_KEYDOWN));
        press(&input, "w");
        assert_eq!(sent.borrow()[switched].0, WM_KEYDOWN);
    }

    #[test]
    fn a_late_repeat_does_not_use_up_the_next_press() {
        let (input, sent) = on_wayland([raw(17, true)]);
        press(&input, "w");
        let now = Instant::now();
        let e = [raw(18, true), raw(18, false)].map(|raw| (now, raw));
        input.native.borrow_mut().waiting.extend(e);
        assert!(!input.pressed(&down("w").keystroke));
        assert!(input.pressed(&down("e").keystroke));
        assert_eq!(sent.borrow().last().unwrap().1, 0x45);
        // The same key pressed again isn't a repeat.
        input
            .native
            .borrow_mut()
            .waiting
            .push_back((now, raw(18, true)));
        input.key_up(&up("e"));
        assert!(input.pressed(&down("e").keystroke));
        assert!(!input.pressed(&down("e").keystroke));
    }

    #[test]
    fn keys_gpui_never_mentions_are_dropped() {
        let (input, sent) = on_wayland([raw(17, true), raw(17, false)]);
        for (at, _) in &mut input.native.borrow_mut().waiting {
            *at -= STALE;
        }
        input.tick();
        assert!(input.native.borrow().waiting.is_empty());
        assert!(sent.borrow().is_empty());
    }

    #[test]
    fn shortcuts_stay_in_the_launcher() {
        let (input, sent) = playing();
        for keystroke in ["ctrl-alt-e", "super-r"] {
            assert!(!press(&input, keystroke));
        }
        assert!(sent.borrow().is_empty());
        input.play(None);
        sent.borrow_mut().clear();
        assert!(!press(&input, "w"));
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
        // It could have been anywhere before this.
        input.mouse_moved(at(300.0, 200.0));
        assert!(sent.borrow().is_empty());
        // Each point is two of the client's pixels.
        input.mouse_moved(at(310.0, 195.0));
        assert_eq!(*sent.borrow(), [(MOUSE_MOVED, 0, 0xfff6_0014)]);
        input.look(false);
        input.mouse_moved(at(311.0, 195.0));
        assert_eq!(sent.borrow().last().unwrap().0, WM_MOUSEMOVE);
    }
}
