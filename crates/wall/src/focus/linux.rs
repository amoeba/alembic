//! Asks X, which has the windows of Wine on Wayland too.

use std::time::Duration;

use anyhow::{Context as _, Result};
use futures::channel::mpsc::UnboundedSender;
use x11rb::connection::Connection as _;
use x11rb::protocol::Event as XEvent;
use x11rb::protocol::xproto::{
    Atom, AtomEnum, ChangeWindowAttributesAux, ConnectionExt as _, EventMask,
};
use x11rb::rust_connection::RustConnection;

use super::{Focused, INTERVAL, client};
use crate::Event;

/// How long to wait if we can't.
const RETRY: Duration = Duration::from_secs(5);

/// Send `Event::Focused` after focus moves, even if it's soon back where it was, for as
/// long as anyone listens.
pub fn watch(events: UnboundedSender<Event>) {
    std::thread::spawn(move || {
        let mut focused = Focused::default();
        while !events.is_closed() {
            if let Err(error) = watch_display(&events, &mut focused) {
                eprintln!("Can't tell which window has focus: {error:#}");
            }
            std::thread::sleep(RETRY);
        }
    });
}

fn watch_display(events: &UnboundedSender<Event>, focused: &mut Focused) -> Result<()> {
    let (conn, screen) = x11rb::connect(None).context("connect to X")?;
    let root = conn.setup().roots[screen].root;
    let atom = |name: &[u8]| -> Result<Atom> { Ok(conn.intern_atom(false, name)?.reply()?.atom) };
    let active = atom(b"_NET_ACTIVE_WINDOW")?;
    let (name, utf8) = (atom(b"_NET_WM_NAME")?, atom(b"UTF8_STRING")?);
    let news = ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE);
    conn.change_window_attributes(root, &news)?.check()?;
    loop {
        let mut moved = false;
        while let Some(event) = conn.poll_for_event()? {
            moved |= matches!(event, XEvent::PropertyNotify(e) if e.atom == active);
        }
        // A client only gets its PID in its title a moment after it opens, so look at that
        // again too.
        let window = conn
            .get_property(false, root, active, AtomEnum::WINDOW, 0, 1)?
            .reply()?
            .value32()
            .and_then(|mut windows| windows.next())
            .filter(|window| *window != x11rb::NONE);
        let now = window.and_then(|window| client_of(&conn, window, name, utf8));
        if focused.look(now, moved) && events.unbounded_send(Event::Focused(now)).is_err() {
            return Ok(());
        }
        if events.is_closed() {
            return Ok(());
        }
        std::thread::sleep(INTERVAL);
    }
}

/// The PID of the client that a window belongs to, if any. `name` and `utf8` are the atoms
/// `_NET_WM_NAME` and `UTF8_STRING`.
pub fn client_of(conn: &RustConnection, window: u32, name: Atom, utf8: Atom) -> Option<u32> {
    let (old_name, string) = (AtomEnum::WM_NAME.into(), AtomEnum::STRING.into());
    let title = title(conn, window, name, utf8).or_else(|| title(conn, window, old_name, string));
    client(&title?)
}

/// None if it has none, or has closed since.
fn title(conn: &RustConnection, window: u32, name: Atom, kind: Atom) -> Option<String> {
    let title = conn
        .get_property(false, window, name, kind, 0, 1024)
        .ok()?
        .reply()
        .ok()?;
    (!title.value.is_empty()).then(|| String::from_utf8_lossy(&title.value).into_owned())
}
