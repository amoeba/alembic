//! What gpui doesn't pass on from Wayland, heard by listening on its connection too.
//!
//! gpui reads the connection. Events for the objects made here go into a queue of our own
//! as it does, so looking in the queue is enough, and nothing here waits.

use std::ffi::c_void;

use anyhow::{Result, ensure};
use gpui::Window;
use raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
use wayland_client::backend::{Backend, ObjectId};
use wayland_client::globals::{GlobalList, GlobalListContents, registry_queue_init};
use wayland_client::protocol::{wl_keyboard, wl_pointer, wl_registry, wl_seat, wl_surface};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum, delegate_noop};
use wayland_protocols::wp::cursor_shape::v1::client::{
    wp_cursor_shape_device_v1::{Shape, WpCursorShapeDeviceV1},
    wp_cursor_shape_manager_v1::WpCursorShapeManagerV1,
};
use wayland_protocols::wp::pointer_constraints::zv1::client::{
    zwp_locked_pointer_v1::ZwpLockedPointerV1,
    zwp_pointer_constraints_v1::{Lifetime, ZwpPointerConstraintsV1},
};
use wayland_protocols::wp::relative_pointer::zv1::client::{
    zwp_relative_pointer_manager_v1::ZwpRelativePointerManagerV1,
    zwp_relative_pointer_v1::{self, ZwpRelativePointerV1},
};
use xkbcommon::xkb;

use super::Raw;
use super::keymap::{acts_as, types};

/// The mouse buttons that gpui passes on.
const BUTTONS: std::ops::RangeInclusive<u32> = 0x110..=0x116;

pub struct Wayland {
    queue: EventQueue<Heard>,
    heard: Heard,
}

struct Heard {
    surface: wl_surface::WlSurface,
    constraints: Option<ZwpPointerConstraintsV1>,
    movement: Option<ZwpRelativePointerManagerV1>,
    shapes: Option<WpCursorShapeManagerV1>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    pointer: Option<Pointer>,
    /// Whether the pointer should be held in place, including any that comes later.
    holding: bool,
    /// Whether the keyboard is on our window.
    focused: bool,
    /// The keymap and modifiers.
    keys: Option<xkb::State>,
    /// We were sent a keymap that we can't use, so don't know what keys are.
    unreadable: bool,
    events: Vec<Raw>,
}

struct Pointer {
    pointer: wl_pointer::WlPointer,
    movement: Option<ZwpRelativePointerV1>,
    shape: Option<WpCursorShapeDeviceV1>,
    lock: Option<ZwpLockedPointerV1>,
    /// From when it came into our window, to show that we may change how it looks.
    entered: u32,
}

impl Wayland {
    /// None if the window isn't on Wayland, or something about it is unexpected.
    pub fn new(window: &Window) -> Option<Self> {
        let RawDisplayHandle::Wayland(display) =
            HasDisplayHandle::display_handle(window).ok()?.as_raw()
        else {
            return None;
        };
        let RawWindowHandle::Wayland(surface) =
            HasWindowHandle::window_handle(window).ok()?.as_raw()
        else {
            return None;
        };
        // gpui keeps the connection until it quits, and `Input::unwatch` comes before that.
        let backend = unsafe { Backend::from_foreign_display(display.display.as_ptr().cast()) };
        let connection = Connection::from_backend(backend);
        // The surface is the window's, which is open.
        let id = unsafe {
            ObjectId::from_ptr(
                wl_surface::WlSurface::interface(),
                surface.surface.as_ptr().cast::<c_void>().cast(),
            )
        };
        let surface = wl_surface::WlSurface::from_id(&connection, id.ok()?).ok()?;
        let (globals, mut queue) = registry_queue_init::<Heard>(&connection).ok()?;
        let handle = queue.handle();
        // The keyboard and pointer follow, once we hear that it has them.
        let _seat: wl_seat::WlSeat = globals.bind(&handle, 1..=5, ()).ok()?;
        let mut heard = Heard {
            surface,
            constraints: optional(&globals, &handle),
            movement: optional(&globals, &handle),
            shapes: optional(&globals, &handle),
            keyboard: None,
            pointer: None,
            holding: false,
            focused: false,
            keys: None,
            unreadable: false,
            events: Vec::new(),
        };
        queue.roundtrip(&mut heard).ok()?;
        Some(Self { queue, heard })
    }

    /// Whether there's a mouse that says how far it moves.
    pub fn has_movement(&self) -> bool {
        let pointer = self.heard.pointer.as_ref();
        pointer.is_some_and(|pointer| pointer.movement.is_some())
    }

    /// Whatever has come in since last time.
    pub fn take(&mut self) -> Result<Vec<Raw>> {
        self.queue.dispatch_pending(&mut self.heard)?;
        ensure!(!self.heard.unreadable, "can't read the keymap");
        // For any requests made in response.
        let _ = self.queue.flush();
        Ok(std::mem::take(&mut self.heard.events))
    }

    /// Hide the pointer and keep it where it is, or let it go.
    pub fn hold_pointer(&mut self, hold: bool) {
        self.heard.holding = hold;
        if hold {
            self.heard.lock(&self.queue.handle());
            self.hide_pointer();
        } else if let Some(pointer) = &mut self.heard.pointer {
            if let Some(lock) = pointer.lock.take() {
                lock.destroy();
            }
            if let Some(shape) = &pointer.shape {
                // gpui doesn't know that it was hidden. This is what it has over a client.
                shape.set_shape(pointer.entered, Shape::Default);
            }
        }
        let _ = self.queue.flush();
    }

    /// Hide the pointer if it's held. gpui shows it again whenever it comes into the
    /// window, so this has to be repeated.
    pub fn hide_pointer(&self) {
        if let Some(pointer) = &self.heard.pointer
            && self.heard.holding
            // Without this, nothing would show it again afterwards.
            && pointer.shape.is_some()
        {
            pointer.pointer.set_cursor(pointer.entered, None, 0, 0);
            let _ = self.queue.flush();
        }
    }
}

impl Drop for Wayland {
    fn drop(&mut self) {
        self.heard.drop_pointer();
        self.heard.drop_keyboard();
        let _ = self.queue.flush();
    }
}

/// A part of Wayland that not every desktop has.
fn optional<T>(globals: &GlobalList, handle: &QueueHandle<Heard>) -> Option<T>
where
    T: Proxy + 'static,
    Heard: Dispatch<T, ()>,
{
    globals.bind(handle, 1..=1, ()).ok()
}

impl Heard {
    /// Keep the pointer where it is.
    fn lock(&mut self, handle: &QueueHandle<Self>) {
        if let Some(pointer) = &mut self.pointer
            && let Some(constraints) = &self.constraints
            && pointer.lock.is_none()
        {
            let lifetime = Lifetime::Persistent;
            let lock = constraints.lock_pointer(
                &self.surface,
                &pointer.pointer,
                None,
                lifetime,
                handle,
                (),
            );
            pointer.lock = Some(lock);
        }
    }

    fn drop_pointer(&mut self) {
        if let Some(pointer) = self.pointer.take() {
            if let Some(lock) = pointer.lock {
                lock.destroy();
            }
            if let Some(movement) = pointer.movement {
                movement.destroy();
            }
            if let Some(shape) = pointer.shape {
                shape.destroy();
            }
            if pointer.pointer.version() >= 3 {
                pointer.pointer.release();
            }
        }
    }

    fn drop_keyboard(&mut self) {
        if let Some(keyboard) = self.keyboard.take()
            && keyboard.version() >= 3
        {
            keyboard.release();
        }
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for Heard {
    fn event(
        heard: &mut Self,
        seat: &wl_seat::WlSeat,
        event: wl_seat::Event,
        _: &(),
        _: &Connection,
        handle: &QueueHandle<Self>,
    ) {
        let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(has),
        } = event
        else {
            return;
        };
        if !has.contains(wl_seat::Capability::Keyboard) {
            heard.drop_keyboard();
        } else if heard.keyboard.is_none() {
            heard.keyboard = Some(seat.get_keyboard(handle, ()));
        }
        if !has.contains(wl_seat::Capability::Pointer) {
            heard.drop_pointer();
        } else if heard.pointer.is_none() {
            let pointer = seat.get_pointer(handle, ());
            let movement = heard.movement.as_ref();
            let shapes = heard.shapes.as_ref();
            heard.pointer = Some(Pointer {
                movement: movement.map(|all| all.get_relative_pointer(&pointer, handle, ())),
                shape: shapes.map(|all| all.get_pointer(&pointer, handle, ())),
                pointer,
                lock: None,
                entered: 0,
            });
            if heard.holding {
                heard.lock(handle);
            }
        }
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for Heard {
    fn event(
        heard: &mut Self,
        _: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_keyboard::Event::Enter { surface, .. } => heard.focused = surface == heard.surface,
            wl_keyboard::Event::Leave { .. } => heard.focused = false,
            wl_keyboard::Event::Keymap {
                format: WEnum::Value(wl_keyboard::KeymapFormat::XkbV1),
                fd,
                size,
            } => {
                let context = xkb::Context::new(xkb::CONTEXT_NO_DEFAULT_INCLUDES);
                let format = xkb::KEYMAP_FORMAT_TEXT_V1;
                let flags = xkb::KEYMAP_COMPILE_NO_FLAGS;
                // The desktop doesn't change it once it's sent.
                let keymap =
                    unsafe { xkb::Keymap::new_from_fd(&context, fd, size as usize, format, flags) };
                match keymap {
                    Ok(Some(keymap)) => heard.keys = Some(xkb::State::new(&keymap)),
                    _ => heard.unreadable = true,
                }
            }
            wl_keyboard::Event::Modifiers {
                mods_depressed,
                mods_latched,
                mods_locked,
                group,
                ..
            } => {
                if let Some(keys) = &mut heard.keys {
                    keys.update_mask(mods_depressed, mods_latched, mods_locked, 0, 0, group);
                }
            }
            wl_keyboard::Event::Key {
                key,
                state: WEnum::Value(state),
                ..
            } if heard.focused => {
                let Some(keys) = &heard.keys else {
                    return;
                };
                let held = |name| keys.mod_name_is_active(name, xkb::STATE_MODS_EFFECTIVE);
                let (control, alt) = (held(xkb::MOD_NAME_CTRL), held(xkb::MOD_NAME_ALT));
                heard.events.push(Raw::Key {
                    code: key,
                    down: state == wl_keyboard::KeyState::Pressed,
                    // gpui makes these itself.
                    repeat: false,
                    shortcut: control && alt || held(xkb::MOD_NAME_LOGO),
                    types: types(keys, key),
                    acts_as: acts_as(keys, key),
                });
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_pointer::WlPointer, ()> for Heard {
    fn event(
        heard: &mut Self,
        _: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_pointer::Event::Enter { serial, .. } => {
                if let Some(pointer) = &mut heard.pointer {
                    pointer.entered = serial;
                }
            }
            wl_pointer::Event::Button { button, .. } if BUTTONS.contains(&button) => {
                heard.events.push(Raw::Button);
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwpRelativePointerV1, ()> for Heard {
    fn event(
        heard: &mut Self,
        _: &ZwpRelativePointerV1,
        event: zwp_relative_pointer_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwp_relative_pointer_v1::Event::RelativeMotion { dx, dy, .. } = event {
            heard.events.push(Raw::Moved(dx, dy));
        }
    }
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Heard {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

delegate_noop!(Heard: ZwpPointerConstraintsV1);
delegate_noop!(Heard: ignore ZwpLockedPointerV1);
delegate_noop!(Heard: ZwpRelativePointerManagerV1);
delegate_noop!(Heard: WpCursorShapeManagerV1);
delegate_noop!(Heard: WpCursorShapeDeviceV1);
