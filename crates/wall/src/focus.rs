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

/// How often to look. A change has to last from one look to the next, so that Wine has
/// heard of it by then, and what we tell the client comes last.
const INTERVAL: Duration = Duration::from_millis(100);
/// How long to wait if we can't.
const RETRY: Duration = Duration::from_secs(5);

/// Send `Event::Focused` when it changes, for as long as anyone listens.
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
        if focused.changed(now) && events.unbounded_send(Event::Focused(now)).is_err() {
            return Ok(());
        }
        if events.is_closed() {
            return Ok(());
        }
        std::thread::sleep(INTERVAL);
    }
}

#[derive(Default)]
struct Focused {
    /// The client that had focus when we last looked.
    seen: Option<u32>,
    /// The one we last told the launcher about.
    told: Option<u32>,
}

impl Focused {
    /// Whether this is news, and was already so the last time.
    fn changed(&mut self, now: Option<u32>) -> bool {
        let lasted = std::mem::replace(&mut self.seen, now) == now;
        lasted && std::mem::replace(&mut self.told, now) != now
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
    use super::{Focused, client};

    #[test]
    fn finds_clients_by_title() {
        assert_eq!(client("Asheron's Call #236"), Some(236));
        assert_eq!(client("Asheron's Call"), None);
        assert_eq!(client("Alembic"), None);
    }

    #[test]
    fn changes_have_to_last() {
        let mut focused = Focused::default();
        let mut changes = |looks: &[Option<u32>]| -> Vec<bool> {
            looks.iter().map(|now| focused.changed(*now)).collect()
        };
        assert_eq!(changes(&[None, None]), [false, false]);
        assert_eq!(changes(&[Some(1); 3]), [false, true, false]);
        assert_eq!(changes(&[Some(2), Some(1), Some(1)]), [false; 3]);
        assert_eq!(changes(&[None, None, None]), [false, true, false]);
    }
}
