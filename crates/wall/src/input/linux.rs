//! Linux input. gpui says what was typed and what the mouse did in the window. What it
//! leaves out comes from the desktop: which physical key was pressed, from `wayland.rs` or
//! `x11.rs`, and on Wayland, how far the mouse moves while it's held in place for mouse
//! look. On X11, that stops at the edge of the screen.

use std::collections::VecDeque;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{
    App, CursorHideMode, DispatchPhase, KeyDownEvent, Keystroke, Modifiers, MouseButton,
    MouseDownEvent, MouseExitEvent, MouseMoveEvent, MouseUpEvent, NavigationDirection, Pixels,
    Point, ScrollDelta, ScrollEvent, Subscription, Window,
};

use super::*;
use wayland::Wayland;
use x11::X11;

mod keymap;
mod wayland;
mod x11;

/// How many lines gpui says one notch of a wheel is.
const LINES_PER_NOTCH: f64 = 3.0;
/// How long gpui could take to pass on a key that we've heard about. Any it's silent about
/// for this long, it never will.
const STALE: Duration = Duration::from_millis(100);
const DEAF: &str = "Can't tell which keys are pressed, so the game won't get them";

#[derive(Default)]
pub(super) struct Native {
    wayland: Option<Wayland>,
    x11: Option<X11>,
    /// What we've heard, but gpui hasn't mentioned yet.
    waiting: VecDeque<(Instant, Raw)>,
    /// The last key pressed.
    press: Press,
    /// Where the mouse last was in our window, for mouse look without Wayland.
    last: Option<(f64, f64)>,
    /// gpui may have shown the pointer since we hid it.
    hide: bool,
    /// Why keys don't reach the client, if they don't.
    problem: Option<&'static str>,
    /// Whether the problem has been noticed.
    noticed: bool,
}

impl Native {
    /// Whether gpui is all we hear about keys from.
    fn is_deaf(&self) -> bool {
        self.wayland.is_none() && self.x11.is_none()
    }
}

#[derive(Debug, PartialEq)]
enum Raw {
    Key {
        /// From Linux's input-event-codes.h.
        code: u32,
        down: bool,
        /// Whether it was already down. Wayland leaves repeating to gpui.
        repeat: bool,
        /// Whether the modifiers held make it the launcher's.
        shortcut: bool,
        /// See `keymap::types`.
        types: Option<String>,
        /// See `keymap::acts_as`.
        acts_as: Option<u32>,
    },
    /// A mouse button. gpui says which, so this is just for keeping in step with it.
    Button,
    /// How far the mouse has moved, in points, even while it's held in place.
    Moved(f64, f64),
}

#[derive(Default)]
struct Press {
    keystroke: Keystroke,
    /// The physical key, unless it's from an input method.
    code: Option<u32>,
    /// What the client gets for it, if anything.
    key: Option<Key>,
    types: Option<String>,
    /// Whether it's still down.
    down: bool,
    /// Whether what gpui last said was the key being pressed, not repeating.
    fresh: bool,
    /// Whether it was pressed while input was paused, so its repeats aren't for the client.
    ours: bool,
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
            Raw::Key {
                down: true,
                types: Some(_),
                ..
            } => Some(Mark::Press),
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
    /// Listen for what gpui leaves out.
    pub fn watch(&self, window: &Window, cx: &mut App) {
        // Walking would hide the pointer.
        cx.set_cursor_hide_mode(CursorHideMode::Never);
        {
            let mut native = self.native.borrow_mut();
            native.wayland = Wayland::new(window);
            if native.wayland.is_none() {
                native.x11 = X11::new(window);
            }
            if native.is_deaf() {
                native.problem = Some(DEAF);
            }
        }
        // While the mouse is held in place, gpui hears nothing when it moves.
        let (state, native) = (Rc::downgrade(&self.state), Rc::downgrade(&self.native));
        let (send, log) = (Rc::downgrade(&self.send), self.log);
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
                        log,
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

    /// Stop listening. On Wayland, it has to be before gpui closes the connection.
    pub fn unwatch(&self) {
        let mut native = self.native.borrow_mut();
        (native.wayland, native.x11) = (None, None);
    }

    /// See every key before the launcher's shortcuts do, and keep one that's held from
    /// running them again. gpui's repeats are like any other press to them. We only hear
    /// about keys in this window, so others are left alone.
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
                        native.borrow_mut().press = Press {
                            keystroke,
                            ..Press::default()
                        };
                    }
                });
                return;
            }
            if !input.pressed(&event.keystroke) && is_shortcut(&event.keystroke.modifiers) {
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
        self.fetch(true);
        let (fresh, waiting) = {
            let native = self.native.borrow();
            let last = &native.press;
            let same = last.keystroke == *keystroke;
            let next = native.waiting.iter().find_map(|(_, raw)| match raw {
                Raw::Key { repeat, types, .. } if raw.mark() == Some(Mark::Press) => {
                    Some((*repeat, types))
                }
                _ => None,
            });
            match next {
                Some((true, _)) => (false, true),
                // After a delay, one of gpui's repeats can come while the next press is
                // already waiting. If that types the same, it doesn't matter which is which.
                Some((false, types)) => {
                    let late = same && last.down && last.types != *types;
                    (!late, !late)
                }
                // gpui is repeating it, or it's from an input method.
                None => (!same, false),
            }
        };
        {
            let press = &mut self.native.borrow_mut().press;
            press.fresh = fresh;
            if fresh {
                press.keystroke = keystroke.clone();
                (press.code, press.key, press.types) = (None, None, None);
                (press.down, press.ours) = (false, false);
            }
        }
        if waiting {
            self.catch_up_to(Some(Mark::Press));
        }
        fresh
    }

    /// Whether the last key that gpui mentioned was repeating.
    pub fn is_repeating(&self) -> bool {
        !self.native.borrow().press.fresh
    }

    /// Keep what the last key pressed still types from the client.
    pub(super) fn leave_out_repeats(&self) {
        self.native.borrow_mut().press.ours = true;
    }

    /// Get what has come in. With `all`, that's everything gpui could have heard by now.
    fn fetch(&self, all: bool) {
        let mut native = self.native.borrow_mut();
        let raw = if let Some(wayland) = &mut native.wayland {
            wayland.take()
        } else if let Some(x11) = &mut native.x11 {
            x11.take(all)
        } else {
            return;
        };
        match raw {
            Ok(raw) => {
                let now = Instant::now();
                native.waiting.extend(raw.into_iter().map(|raw| (now, raw)));
            }
            Err(error) => {
                eprintln!("Keyboard input: {error:#}");
                drop(native);
                self.go_deaf();
            }
        }
    }

    /// Carry on without hearing about keys.
    fn go_deaf(&self) {
        {
            let mut native = self.native.borrow_mut();
            (native.wayland, native.x11) = (None, None);
            native.waiting.clear();
            native.problem = Some(DEAF);
        }
        // We won't hear when these are let go of.
        self.release();
    }

    /// Why keys don't reach the client, if they don't.
    pub fn problem(&self) -> Option<&'static str> {
        self.native.borrow().problem
    }

    /// Whether there's a problem that this hasn't said before.
    pub fn has_new_problem(&self) -> bool {
        let mut native = self.native.borrow_mut();
        native.problem.is_some() && !std::mem::replace(&mut native.noticed, true)
    }

    /// Handle what has come in, up to the next thing that gpui will also
    /// tell us about.
    pub(super) fn catch_up(&self) {
        self.catch_up_to(None);
    }

    /// Handle what has come in, up to and including what gpui is telling us
    /// about now. This keeps the two in order.
    fn catch_up_to(&self, mark: Option<Mark>) {
        self.fetch(true);
        self.drain(mark);
    }

    fn drain(&self, mark: Option<Mark>) {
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
                repeat,
                shortcut,
                types,
                acts_as,
            } => {
                let key = acts_as.and_then(Key::from_evdev);
                let press = &mut self.native.borrow_mut().press;
                if down && types.is_some() {
                    (press.code, press.key, press.types) = (Some(code), key, types);
                    press.down = true;
                } else if !down && press.code == Some(code) {
                    press.down = false;
                }
                if !down {
                    self.let_go(code);
                } else if !repeat
                    && !shortcut
                    && let Some(key) = key
                {
                    self.press(code, key);
                }
            }
            Raw::Button => {}
            Raw::Moved(x, y) => self.turned(x, y),
        }
    }

    /// Catch up when gpui has nothing to say.
    fn tick(&self) {
        self.fetch(false);
        // Pressing these late could leave them held.
        self.native
            .borrow_mut()
            .waiting
            .retain(|(at, raw)| raw.mark().is_none() || at.elapsed() < STALE);
        self.drain(None);
        let mut native = self.native.borrow_mut();
        if std::mem::take(&mut native.hide)
            && let Some(wayland) = &native.wayland
        {
            wayland.hide_pointer();
        }
    }

    /// Press this key in the client, for the one with this code.
    fn press(&self, code: u32, key: Key) {
        let mut state = self.state.borrow_mut();
        let Some(pid) = state.target() else {
            return;
        };
        // Two keys can act as the same one.
        let is_down = state.held.values().any(|held| *held == key);
        state.held.insert(code as u16, key);
        if !is_down {
            self.send(pid, WM_KEYDOWN, key.vk, key.lparam(false));
        }
    }

    /// Let go of whatever pressing the key with this code pressed in the client. That's
    /// nothing if it was before playing, or as part of a shortcut.
    fn let_go(&self, code: u32) {
        let mut state = self.state.borrow_mut();
        if let Some(pid) = state.target()
            && let Some(key) = state.held.remove(&(code as u16))
            && !state.held.values().any(|held| *held == key)
        {
            self.send(pid, WM_KEYUP, key.vk, key.lparam(true));
        }
    }

    fn turned(&self, x: f64, y: f64) {
        let mut state = self.state.borrow_mut();
        if let Some(pid) = state.target()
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

    fn has_movement(&self) -> bool {
        let native = self.native.borrow();
        native.wayland.as_ref().is_some_and(Wayland::has_movement)
    }

    /// Returns whether the event went to a client, so nothing else should get it. This
    /// comes after `pressed`, and after gpui has taken out the launcher's shortcuts.
    pub fn key_down(&self, event: &KeyDownEvent) -> bool {
        let Some(pid) = self.state.borrow().target() else {
            return false;
        };
        if is_shortcut(&event.keystroke.modifiers) {
            return false;
        }
        // It could have been held since before playing this client.
        let left_out = {
            let press = &self.native.borrow().press;
            let held = &self.state.borrow().held;
            let is_held = |code: u32| held.contains_key(&(code as u16));
            let elsewhere = press.key.is_some() && !press.code.is_some_and(is_held);
            !press.fresh && (press.ours || elsewhere)
        };
        if !left_out {
            for unit in typed(&event.keystroke).encode_utf16() {
                self.send(pid, WM_CHAR, unit.into(), 1);
            }
        }
        true
    }

    /// Something about the keyboard has changed, which we've heard more about.
    pub fn keys_changed(&self) {
        self.catch_up();
    }

    /// gpui says that a key was let go of.
    pub fn key_up(&self) {
        self.catch_up();
        let mut native = self.native.borrow_mut();
        if native.is_deaf() {
            // Nothing else says so, and the next press would look like a repeat.
            native.press = Press::default();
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
                && (input.goes_on(event.click_count)
                    || input.mouse_button(event.button, true, event.position))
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
        let pid = state.target()?;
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

    /// See `State::goes_on`.
    fn goes_on(&self, click_count: usize) -> bool {
        let goes_on = self.state.borrow_mut().goes_on(click_count);
        if goes_on {
            self.catch_up_to(Some(Mark::Button));
        }
        goes_on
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
}

#[cfg(test)]
impl Raw {
    fn key(code: u32, down: bool) -> Self {
        let is_modifier = matches!(code, 29 | 42 | 54 | 56 | 97 | 100);
        Raw::Key {
            code,
            down,
            repeat: false,
            shortcut: false,
            types: (!is_modifier).then(|| code.to_string()),
            acts_as: Some(code),
        }
    }

    fn repeat(code: u32) -> Self {
        let mut raw = Self::key(code, true);
        if let Raw::Key { repeat, .. } = &mut raw {
            *repeat = true;
        }
        raw
    }

    /// A key that has been moved elsewhere, or has another's role.
    fn acting_as(mut self, code: Option<u32>) -> Self {
        if let Raw::Key { acts_as, types, .. } = &mut self {
            *acts_as = code;
            *types = types.take().filter(|_| code == Some(1));
        }
        self
    }

    fn typing(mut self, text: &str) -> Self {
        if let Raw::Key { types, .. } = &mut self {
            *types = Some(text.into());
        }
        self
    }
}

#[cfg(test)]
impl Input {
    fn hear(&self, raw: impl IntoIterator<Item = Raw>) {
        let raw = raw.into_iter().map(|raw| (Instant::now(), raw));
        self.native.borrow_mut().waiting.extend(raw);
    }

    /// Hear that a key has been pressed or let go of, before gpui says so.
    pub fn hear_key(&self, code: u32, down: bool) {
        self.hear([Raw::key(code, down)]);
    }

    /// Lose what tells us about keys.
    pub fn stop_hearing(&self) {
        self.go_deaf();
    }

    /// Hear that a key is repeating, as on X11.
    pub fn hear_repeat(&self, code: u32) {
        self.hear([Raw::repeat(code)]);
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
    }

    /// What gpui does with a key, other than running shortcuts.
    fn press(input: &Input, keystroke: &'static str) -> bool {
        let event = down(keystroke);
        input.pressed(&event.keystroke);
        input.key_down(&event)
    }

    #[test]
    fn repeats_type_but_do_not_press_again() {
        // From gpui on Wayland, and from the server on X11.
        for repeat in [None, Some(Raw::repeat(17))] {
            let (input, sent) = playing();
            input.hear([Raw::key(17, true)]);
            assert!(press(&input, "w"));
            input.hear(repeat);
            assert!(press(&input, "w"));
            input.hear([Raw::key(17, false)]);
            input.keys_changed();
            input.keys_changed();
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
    }

    #[test]
    fn keys_held_since_before_playing_are_left_out() {
        for repeat in [None, Some(Raw::repeat(17))] {
            let (input, sent) = playing();
            input.play(None);
            input.hear([Raw::key(17, true)]);
            press(&input, "w");
            input.play(Some(2));
            sent.borrow_mut().clear();
            input.hear(repeat);
            press(&input, "w");
            input.hear([Raw::key(17, false)]);
            input.keys_changed();
            assert!(sent.borrow().is_empty());
        }
    }

    #[test]
    fn a_key_typing_the_same_as_one_held_is_pressed_too() {
        let (input, sent) = playing();
        input.hear([Raw::key(2, true).typing("1")]);
        press(&input, "1");
        press(&input, "1");
        // The keypad's.
        input.hear([Raw::key(79, true).typing("1")]);
        press(&input, "1");
        press(&input, "1");
        input.hear([Raw::key(2, false), Raw::key(79, false)]);
        input.keys_changed();
        let sent = sent.borrow();
        let of = |id| sent.iter().filter(move |m| m.0 == id).map(|m| m.1);
        assert_eq!(of(WM_KEYDOWN).collect::<Vec<_>>(), [0x31, 0x61]);
        assert_eq!(of(WM_KEYUP).collect::<Vec<_>>(), [0x31, 0x61]);
        assert_eq!(of(WM_CHAR).count(), 4);
    }

    #[test]
    fn keys_let_go_of_by_another_name_do_not_stick() {
        let (input, sent) = playing();
        // Shift and 1, letting go of Shift first, which makes gpui call it something else.
        input.hear([Raw::key(42, true), Raw::key(2, true).typing("exclam")]);
        press(&input, "!");
        input.hear([Raw::key(42, false), Raw::key(2, false).typing("1")]);
        input.keys_changed();
        assert!(input.state.borrow().held.is_empty());
        assert_eq!(sent.borrow().last().unwrap().0, WM_KEYUP);
    }

    #[test]
    fn modifiers_made_of_other_keys_do_not_hold_up_the_next_key() {
        // Control where Caps Lock is, which gpui doesn't say was pressed.
        let caps = |down| Raw::key(58, down).acting_as(Some(29));
        let (input, sent) = playing();
        input.hear([caps(true), caps(false), Raw::key(17, true)]);
        press(&input, "w");
        let sent: Vec<_> = sent.borrow().iter().map(|m| (m.0, m.1)).collect();
        assert_eq!(
            sent,
            [
                (WM_KEYDOWN, 0x11),
                (WM_KEYUP, 0x11),
                (WM_KEYDOWN, 0x57),
                (WM_CHAR, 'w'.into()),
            ]
        );
    }

    #[test]
    fn escape_works_from_where_it_was_moved_to() {
        let (input, sent) = playing();
        // Where it was does nothing. It's Caps Lock now, which the game can't use.
        input.hear([
            Raw::key(1, true).acting_as(None),
            Raw::key(1, false).acting_as(None),
        ]);
        input.keys_changed();
        assert!(sent.borrow().is_empty());
        input.hear([Raw::key(58, true).acting_as(Some(1))]);
        press(&input, "escape");
        press(&input, "escape");
        // The keymap can change before it's let go of.
        input.hear([Raw::key(58, false)]);
        input.key_up();
        assert_eq!(
            *sent.borrow(),
            [
                (WM_KEYDOWN, 0x1b, 0x0001_0001),
                (WM_CHAR, 0x1b, 1),
                (WM_CHAR, 0x1b, 1),
                (WM_KEYUP, 0x1b, 0xc001_0001),
            ]
        );
    }

    #[test]
    fn two_keys_acting_as_one_are_let_go_of_together() {
        let (input, sent) = playing();
        let caps = |down| Raw::key(58, down).acting_as(Some(29));
        input.hear([caps(true), Raw::key(29, true), caps(false)]);
        input.keys_changed();
        let ids = || sent.borrow().iter().map(|m| m.0).collect::<Vec<_>>();
        assert_eq!(ids(), [WM_KEYDOWN]);
        input.hear([Raw::key(29, false)]);
        input.keys_changed();
        assert_eq!(ids(), [WM_KEYDOWN, WM_KEYUP]);
    }

    #[test]
    fn keys_are_let_go_of_when_we_stop_hearing_about_them() {
        let (input, sent) = playing();
        input.hear([Raw::key(17, true)]);
        press(&input, "w");
        assert_eq!(input.problem(), None);
        input.stop_hearing();
        assert_eq!(sent.borrow().last().unwrap().0, WM_KEYUP);
        assert_eq!(input.problem(), Some(DEAF));
        assert!(input.has_new_problem());
        assert!(!input.has_new_problem());
    }

    #[test]
    fn a_backlog_stays_in_order() {
        // Enter, then A with Shift, then a click, all before we could handle any of it.
        let (input, sent) = playing();
        input.hear([
            Raw::key(28, true),
            Raw::key(28, false),
            Raw::key(42, true),
            Raw::key(30, true),
            Raw::key(30, false),
            Raw::Button,
            Raw::key(42, false),
        ]);
        input.tick();
        assert!(sent.borrow().is_empty());
        press(&input, "enter");
        input.keys_changed();
        press(&input, "shift-a");
        input.keys_changed();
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
        let mut two = Raw::key(3, true);
        if let Raw::Key { shortcut, .. } = &mut two {
            *shortcut = true;
        }
        let (input, sent) = playing();
        input.hear([two, Raw::key(3, false), Raw::key(17, true)]);
        assert!(input.pressed(&down("ctrl-alt-2").keystroke));
        input.play(Some(2));
        let switched = sent.borrow().len();
        assert!(sent.borrow().iter().all(|(id, ..)| *id != WM_KEYDOWN));
        press(&input, "w");
        assert_eq!(sent.borrow()[switched].0, WM_KEYDOWN);
    }

    #[test]
    fn a_late_repeat_does_not_use_up_the_next_press() {
        let (input, sent) = playing();
        input.hear([Raw::key(17, true)]);
        press(&input, "w");
        input.hear([Raw::key(18, true), Raw::key(18, false)]);
        assert!(!input.pressed(&down("w").keystroke));
        assert!(input.pressed(&down("e").keystroke));
        assert_eq!(sent.borrow().last().unwrap().1, 0x45);
        // The same key pressed again isn't a repeat.
        input.hear([Raw::key(18, true)]);
        input.keys_changed();
        assert!(input.pressed(&down("e").keystroke));
        assert!(!input.pressed(&down("e").keystroke));
    }

    #[test]
    fn keys_gpui_never_mentions_are_dropped() {
        let (input, sent) = playing();
        input.hear([Raw::key(17, true), Raw::key(17, false)]);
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
