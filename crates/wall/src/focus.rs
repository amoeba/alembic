//! Which client's own window has the keyboard, on Linux.
//!
//! The launcher tells clients that they're inactive, and then only it can tell them
//! otherwise: Windows, or Wine, never thought they were. So without this, a client would
//! stay at 10 frames a second when you click its own window.

use std::time::Duration;

use anyhow::{Context as _, Result};
use futures::channel::mpsc::UnboundedSender;
use x11rb::connection::Connection as _;
use x11rb::protocol::xproto::{Atom, AtomEnum, ConnectionExt as _};
use x11rb::rust_connection::RustConnection;

use crate::Event;

/// How often to look. Wine hears of the change itself in the meantime, so that what we
/// tell the client comes last.
const INTERVAL: Duration = Duration::from_millis(100);
/// How long to wait if we can't.
const RETRY: Duration = Duration::from_secs(5);

/// Send `Event::Focused` when it changes, for as long as anyone listens.
pub fn watch(events: UnboundedSender<Event>) {
    std::thread::spawn(move || {
        let mut focused = None;
        while !events.is_closed() {
            if let Err(error) = watch_display(&events, &mut focused) {
                eprintln!("Can't tell which window has focus: {error:#}");
            }
            std::thread::sleep(RETRY);
        }
    });
}

fn watch_display(events: &UnboundedSender<Event>, focused: &mut Option<u32>) -> Result<()> {
    let (conn, screen) = x11rb::connect(None).context("connect to X")?;
    let root = conn.setup().roots[screen].root;
    let atom = |name: &[u8]| -> Result<Atom> { Ok(conn.intern_atom(false, name)?.reply()?.atom) };
    let active = atom(b"_NET_ACTIVE_WINDOW")?;
    let (name, utf8) = (atom(b"_NET_WM_NAME")?, atom(b"UTF8_STRING")?);
    loop {
        // A client only gets its PID in its title a moment after it opens, so look at that
        // again too.
        let window = conn
            .get_property(false, root, active, AtomEnum::WINDOW, 0, 1)?
            .reply()?
            .value32()
            .and_then(|mut windows| windows.next())
            .filter(|window| *window != x11rb::NONE);
        let now = window.and_then(|window| {
            let title = title(&conn, window, name, utf8).or_else(|| {
                title(
                    &conn,
                    window,
                    AtomEnum::WM_NAME.into(),
                    AtomEnum::STRING.into(),
                )
            });
            client(&title?)
        });
        if now != *focused {
            *focused = now;
            if events.unbounded_send(Event::Focused(now)).is_err() {
                return Ok(());
            }
        }
        if events.is_closed() {
            return Ok(());
        }
        std::thread::sleep(INTERVAL);
    }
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

/// The PID that cork's relay puts in a client's title.
fn client(title: &str) -> Option<u32> {
    title.strip_prefix("Asheron's Call #")?.trim().parse().ok()
}

#[cfg(test)]
mod tests {
    use super::client;

    #[test]
    fn finds_clients_by_title() {
        assert_eq!(client("Asheron's Call #236"), Some(236));
        assert_eq!(client("Asheron's Call"), None);
        assert_eq!(client("Alembic"), None);
    }
}
