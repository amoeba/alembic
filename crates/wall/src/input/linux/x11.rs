//! Which physical keys are pressed on X11, which gpui leaves out.
//!
//! X sends a window's key events to everyone who asks for them, so a connection of our own
//! gets the same ones as gpui, in the same order.

use std::collections::HashSet;

use anyhow::{Context as _, Result, ensure};
use gpui::Window;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use x11rb::connection::Connection as _;
use x11rb::protocol::Event;
use x11rb::protocol::xkb::{self as server, ConnectionExt as _};
use x11rb::protocol::xproto::{
    ChangeWindowAttributesAux, ConnectionExt as _, EventMask, KeyButMask, KeyPressEvent,
};
use x11rb::xcb_ffi::XCBConnection;
use xkbcommon::xkb;

use super::Raw;
use super::keymap::{X11_OFFSET, acts_as, types};

pub struct X11 {
    connection: XCBConnection,
    keymap: xkb::Keymap,
    /// Keys that are down, by X's codes, whether or not they were pressed in our window.
    down: HashSet<u8>,
}

impl X11 {
    /// None if the window isn't on X11.
    pub fn new(window: &Window) -> Option<Self> {
        let window = match HasWindowHandle::window_handle(window).ok()?.as_raw() {
            RawWindowHandle::Xcb(window) => window.window.get(),
            _ => return None,
        };
        Self::listen(None, window)
            .inspect_err(|error| eprintln!("X11 input: {error:#}"))
            .ok()
    }

    fn listen(display: Option<&std::ffi::CStr>, window: u32) -> Result<Self> {
        let (connection, _) = XCBConnection::connect(display).context("connect to X")?;
        let keyboard = server::ID::USE_CORE_KBD.into();
        let xkb = connection.xkb_use_extension(1, 0)?.reply()?;
        ensure!(xkb.supported, "XKB required");
        // Without this, every repeat looks like letting go and pressing again.
        let repeats = server::PerClientFlag::DETECTABLE_AUTO_REPEAT;
        let none = server::BoolCtrl::default();
        let flags = connection
            .xkb_per_client_flags(keyboard, repeats, repeats, none, none, none)?
            .reply()?;
        ensure!(
            flags.value.contains(repeats),
            "can't tell when keys are repeating"
        );
        let parts = server::MapPart::KEY_TYPES
            | server::MapPart::KEY_SYMS
            | server::MapPart::MODIFIER_MAP
            | server::MapPart::VIRTUAL_MODS
            | server::MapPart::VIRTUAL_MOD_MAP;
        let events = server::EventType::NEW_KEYBOARD_NOTIFY | server::EventType::MAP_NOTIFY;
        let extra = server::SelectEventsAux::new();
        connection
            .xkb_select_events(keyboard, 0u8.into(), events, parts, parts, &extra)?
            .check()?;
        // These are per connection, so gpui still gets what it asked for.
        let events = EventMask::KEY_PRESS
            | EventMask::KEY_RELEASE
            | EventMask::FOCUS_CHANGE
            | EventMask::KEYMAP_STATE;
        connection
            .change_window_attributes(window, &ChangeWindowAttributesAux::new().event_mask(events))?
            .check()?;
        let keymap = keymap(&connection).context("no keymap")?;
        let keys = connection.query_keymap()?.reply()?.keys;
        Ok(Self {
            connection,
            keymap,
            down: down(&keys, 0),
        })
    }

    /// Whatever has come in since last time. With `all`, that's everything that gpui could
    /// have heard of by now, which takes asking the server.
    pub fn take(&mut self, all: bool) -> Result<Vec<Raw>> {
        if all {
            // It answers after sending any events from before.
            self.connection.get_input_focus()?.reply()?;
        }
        let mut raw = Vec::new();
        while let Some(event) = self.connection.poll_for_event()? {
            match event {
                Event::KeyPress(event) => {
                    let repeat = !self.down.insert(event.detail);
                    raw.push(self.key(&event, true, repeat));
                }
                Event::KeyRelease(event) => {
                    self.down.remove(&event.detail);
                    raw.push(self.key(&event, false, false));
                }
                // This follows our window getting the keyboard, as keys could have been
                // pressed or let go of elsewhere. It leaves out the first eight codes,
                // which no key has.
                Event::KeymapNotify(event) => self.down = down(&event.keys, 8),
                Event::XkbNewKeyboardNotify(_) | Event::XkbMapNotify(_) => {
                    if let Some(keymap) = keymap(&self.connection) {
                        self.keymap = keymap;
                    }
                }
                _ => {}
            }
        }
        Ok(raw)
    }

    fn key(&self, event: &KeyPressEvent, down: bool, repeat: bool) -> Raw {
        // The modifiers are the first eight bits, and the layout is above the buttons.
        let held = u32::from(u16::from(event.state));
        let mut state = xkb::State::new(&self.keymap);
        state.update_mask(held & 0xff, 0, 0, 0, 0, held >> 13 & 3);
        let code = u32::from(event.detail).saturating_sub(X11_OFFSET);
        let has = |modifiers| event.state.contains(modifiers);
        Raw::Key {
            code,
            down,
            repeat,
            shortcut: has(KeyButMask::CONTROL | KeyButMask::MOD1) || has(KeyButMask::MOD4),
            types: types(&state, code),
            acts_as: acts_as(&state, code),
        }
    }
}

/// The keys in one of X's bitmaps, which starts from this code.
fn down(keys: &[u8], first: usize) -> HashSet<u8> {
    let is_down = |i: &usize| keys[i / 8] & 1 << (i % 8) != 0;
    let all = 0..keys.len() * 8;
    all.filter(is_down).map(|i| (first + i) as u8).collect()
}

fn keymap(connection: &XCBConnection) -> Option<xkb::Keymap> {
    let context = xkb::Context::new(xkb::CONTEXT_NO_DEFAULT_INCLUDES);
    let device = xkb::x11::get_core_keyboard_device_id(connection);
    let flags = xkb::KEYMAP_COMPILE_NO_FLAGS;
    let keymap = xkb::x11::keymap_new_from_device(&context, connection, device, flags);
    (!keymap.get_raw_ptr().is_null()).then_some(keymap)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_which_keys_are_down() {
        let mut keys = [0; 31];
        keys[2] = 1 << 1; // W, whose code is 25.
        assert_eq!(down(&keys, 8), HashSet::from([25]));
        assert_eq!(down(&[0, 0, 0, 1 << 1], 0), HashSet::from([25]));
    }
}
