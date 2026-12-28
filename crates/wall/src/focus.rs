//! Which client's own window has the keyboard, on Linux.
//!
//! The launcher tells clients that they're inactive, and then only it can tell them
//! otherwise: Windows, or Wine, never thought they were. So without this, a client would
//! stay at 10 frames a second when you click its own window.

use std::time::Duration;

use anyhow::{Context as _, Result};
use futures::channel::mpsc::UnboundedSender;
use x11rb::connection::Connection as _;
use x11rb::protocol::Event as XEvent;
use x11rb::protocol::xproto::{
    Atom, AtomEnum, ChangeWindowAttributesAux, ConnectionExt as _, EventMask,
};
use x11rb::rust_connection::RustConnection;

use crate::Event;

/// How often to look. We only tell of a change at a later look than the one that found it,
/// so that Wine has heard of it by then, and what we tell the client comes last.
const INTERVAL: Duration = Duration::from_millis(100);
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

#[derive(Default)]
struct Focused {
    /// The client that had focus when we last looked.
    seen: Option<u32>,
    /// Whether the launcher has yet to hear of a change.
    pending: bool,
}

impl Focused {
    /// Whether to tell the launcher: once nothing has changed since the last look. `moved`
    /// is whether focus has changed since then, even if it's back by now.
    fn look(&mut self, now: Option<u32>, moved: bool) -> bool {
        let changed = std::mem::replace(&mut self.seen, now) != now || moved;
        std::mem::replace(&mut self.pending, changed) && !changed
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
    fn tells_once_changes_are_over() {
        let mut focused = Focused::default();
        assert!(!focused.look(None, false));
        // It's told once.
        assert!(!focused.look(Some(1), true));
        assert!(focused.look(Some(1), false));
        assert!(!focused.look(Some(1), false));
        // Not while it's still changing.
        assert!(!focused.look(Some(2), true));
        assert!(!focused.look(None, true));
        assert!(focused.look(None, false));
        // A client had focus so briefly that we didn't see it.
        assert!(!focused.look(None, true));
        assert!(focused.look(None, false));
        // The window with focus only now says which client it is.
        assert!(!focused.look(Some(3), false));
        assert!(focused.look(Some(3), false));
    }
}
