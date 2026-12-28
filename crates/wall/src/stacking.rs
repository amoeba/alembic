//! Keeps the clients' own windows from covering us, on Linux.
//!
//! They come to the front when they open and when they change size, which is each time a
//! character enters or leaves the world. The game asks for that when it opens, and some
//! versions of Wine do it whenever a window's size or position changes, whatever the game
//! asks for. Wine doesn't lower windows when asked to either, so we do it from outside.
//!
//! On Wayland we can't tell where our own window is among them, so they go behind all others.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use x11rb::connection::Connection as _;
use x11rb::errors::ReplyError;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::{
    Atom, AtomEnum, ChangeWindowAttributesAux, ClientMessageEvent, ConfigureWindowAux,
    ConnectionExt as _, EventMask, StackMode,
};
use x11rb::rust_connection::RustConnection;

use crate::CLIENT_START;
use crate::focus::client_of;

/// How often to look for the window of a client that's starting. It's in front until then.
const INTERVAL: Duration = Duration::from_millis(50);
/// How long to wait if we can't watch.
const RETRY: Duration = Duration::from_secs(5);
/// When to lower a window after a change to it. Wine can raise it a few times, and only after
/// the change that we hear of. Not right away: if someone is switching to the window, we may
/// only hear that it has the keyboard a moment later.
const LOWER_AFTER: [Duration; 4] = [
    Duration::from_millis(20),
    Duration::from_millis(60),
    Duration::from_millis(150),
    Duration::from_millis(300),
];

/// How long after that to ignore news of the window, which is most likely about lowering it.
const SETTLE_TIME: Duration = Duration::from_millis(200);

/// From now on, put a client's window behind all others when Wine could have raised it, unless
/// it has the keyboard. It doesn't matter who started the client.
pub fn watch() {
    std::thread::spawn(|| {
        loop {
            if let Err(error) = Display::connect().and_then(|display| display.watch()) {
                eprintln!("Can't keep clients' windows in the back: {error:#}");
            }
            std::thread::sleep(RETRY);
        }
    });
}

/// Put the window of a client that we've just launched behind all others, once it opens.
pub fn lower_when_open(pid: u32) {
    std::thread::spawn(move || {
        if let Err(error) = Display::connect().and_then(|display| display.lower_when_open(pid)) {
            eprintln!("Can't put client {pid}'s window in the back: {error:#}");
        }
    });
}

struct Display {
    conn: RustConnection,
    root: u32,
    windows: Atom,
    active: Atom,
    name: Atom,
    utf8: Atom,
    /// What asks the window manager to restack a window, if it knows that.
    restack: Option<Atom>,
}

impl Display {
    fn connect() -> Result<Self> {
        let (conn, screen) = x11rb::connect(None).context("connect to X")?;
        let root = conn.setup().roots[screen].root;
        let atom =
            |name: &[u8]| -> Result<Atom> { Ok(conn.intern_atom(false, name)?.reply()?.atom) };
        let (windows, active) = (atom(b"_NET_CLIENT_LIST")?, atom(b"_NET_ACTIVE_WINDOW")?);
        let (name, utf8) = (atom(b"_NET_WM_NAME")?, atom(b"UTF8_STRING")?);
        let restack = atom(b"_NET_RESTACK_WINDOW")?;
        let supported = conn
            .get_property(
                false,
                root,
                atom(b"_NET_SUPPORTED")?,
                AtomEnum::ATOM,
                0,
                4096,
            )?
            .reply()?;
        let knows = supported
            .value32()
            .is_some_and(|mut atoms| atoms.any(|atom| atom == restack));
        Ok(Self {
            conn,
            root,
            windows,
            active,
            name,
            utf8,
            restack: knows.then_some(restack),
        })
    }

    /// The windows that a property of the root window lists.
    fn list(&self, property: Atom) -> Result<Vec<u32>> {
        let kind = AtomEnum::WINDOW;
        let list = self
            .conn
            .get_property(false, self.root, property, kind, 0, 4096)?
            .reply()?;
        Ok(list.value32().into_iter().flatten().collect())
    }

    fn client(&self, window: u32) -> Option<u32> {
        client_of(&self.conn, window, self.name, self.utf8)
    }

    /// Put a window behind all others, unless it has the keyboard: then someone is using it.
    fn lower(&self, window: u32) -> Result<()> {
        if self.list(self.active)?.contains(&window) {
            return Ok(());
        }
        // Wait until the X server has it, as it can be lost if we disconnect right after.
        if let Some(restack) = self.restack {
            // What taskbars use. GNOME can ignore the other way, as the client was used less
            // recently than we were.
            const FROM_USER: u32 = 2;
            let data = [FROM_USER, x11rb::NONE, StackMode::BELOW.into(), 0, 0];
            let message = ClientMessageEvent::new(32, window, restack, data);
            let to = EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY;
            self.conn
                .send_event(false, self.root, to, message)?
                .check()?;
        } else {
            let below = ConfigureWindowAux::new().stack_mode(StackMode::BELOW);
            match self.conn.configure_window(window, &below)?.check() {
                // It can have closed, which isn't our problem.
                Ok(()) | Err(ReplyError::X11Error(_)) => {}
                Err(error) => return Err(error.into()),
            }
        }
        Ok(())
    }

    fn lower_when_open(&self, pid: u32) -> Result<()> {
        let deadline = Instant::now() + CLIENT_START;
        while Instant::now() < deadline {
            let windows = self.list(self.windows)?;
            if let Some(window) = windows.into_iter().find(|w| self.client(*w) == Some(pid)) {
                return self.lower(window);
            }
            std::thread::sleep(INTERVAL);
        }
        // It never opened.
        Ok(())
    }

    fn watch(&self) -> Result<()> {
        let news = ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE);
        self.conn
            .change_window_attributes(self.root, &news)?
            .check()?;
        let mut followed = HashSet::new();
        self.follow(&mut followed)?;
        let mut raised = Raised::default();
        loop {
            let event = if raised.windows.is_empty() {
                Some(self.conn.wait_for_event()?)
            } else {
                self.conn.poll_for_event()?
            };
            match event {
                Some(Event::PropertyNotify(event)) if event.atom == self.windows => {
                    self.follow(&mut followed)?;
                }
                // Even if nothing about the window is different, as Wine raises it then too.
                Some(Event::ConfigureNotify(event)) if self.client(event.window).is_some() => {
                    let size = (event.width, event.height);
                    raised.changed(event.window, size, Instant::now());
                }
                Some(_) => {}
                None => {
                    for window in raised.due(Instant::now()) {
                        self.lower(window)?;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        }
    }

    /// Get told about changes to every window. We only find out later which are clients, as
    /// cork's relay puts that in their titles.
    fn follow(&self, followed: &mut HashSet<u32>) -> Result<()> {
        let windows = self.list(self.windows)?;
        followed.retain(|window| windows.contains(window));
        for window in windows {
            if followed.insert(window) {
                let news = ChangeWindowAttributesAux::new().event_mask(EventMask::STRUCTURE_NOTIFY);
                // It can have closed since.
                self.conn
                    .change_window_attributes(window, &news)?
                    .ignore_error();
            }
        }
        self.conn.flush()?;
        Ok(())
    }
}

/// Windows that Wine could have raised, and when to lower them.
#[derive(Default)]
struct Raised {
    windows: HashMap<u32, Change>,
}

struct Change {
    at: Instant,
    size: (u16, u16),
    /// How many times it has been lowered since.
    lowered: usize,
}

impl Raised {
    /// A window has changed, or a window manager says so without a difference. It can do that
    /// because we lowered the window too, so while we do, only another size counts.
    fn changed(&mut self, window: u32, size: (u16, u16), now: Instant) {
        let before = self.windows.get(&window);
        if before.is_none_or(|before| before.size != size) {
            let change = Change {
                at: now,
                size,
                lowered: 0,
            };
            self.windows.insert(window, change);
        }
    }

    /// The windows to lower now. Forgets those that are done, once we'll have heard about
    /// lowering them.
    fn due(&mut self, now: Instant) -> Vec<u32> {
        let last = LOWER_AFTER[LOWER_AFTER.len() - 1];
        self.windows
            .retain(|_, change| now - change.at < last + SETTLE_TIME);
        let mut due = Vec::new();
        for (window, change) in &mut self.windows {
            let next = LOWER_AFTER.get(change.lowered);
            if next.is_some_and(|after| now - change.at >= *after) {
                change.lowered += 1;
                due.push(*window);
            }
        }
        due
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// How often each window is lowered in this many milliseconds, looking every 5.
    fn run(raised: &mut Raised, start: Instant, ms: std::ops::Range<u64>) -> Vec<u32> {
        let times = ms.step_by(5).map(Duration::from_millis);
        let mut lowered: Vec<u32> = times.flat_map(|at| raised.due(start + at)).collect();
        lowered.sort();
        lowered
    }

    #[test]
    fn lowers_a_few_times_and_stops() {
        let (mut raised, start) = (Raised::default(), Instant::now());
        let at = |ms| start + Duration::from_millis(ms);
        raised.changed(1, (800, 600), start);
        raised.changed(2, (800, 600), start);
        assert!(raised.due(start).is_empty());
        let mut lowered = run(&mut raised, start, 5..305);
        // What we hear about lowering them, also after the last time.
        raised.changed(1, (800, 600), at(200));
        raised.changed(1, (800, 600), at(310));
        raised.changed(2, (800, 600), at(320));
        lowered.extend(run(&mut raised, start, 305..1000));
        lowered.sort();
        assert_eq!(lowered, [1, 1, 1, 1, 2, 2, 2, 2]);
        assert!(raised.windows.is_empty());
        // The same news later is another change.
        raised.changed(1, (800, 600), at(1000));
        assert_eq!(run(&mut raised, start, 1000..2000), [1; 4]);
    }

    #[test]
    fn starts_over_when_the_size_changes_again() {
        let (mut raised, start) = (Raised::default(), Instant::now());
        raised.changed(1, (1024, 768), start);
        assert_eq!(run(&mut raised, start, 0..250), [1; 3]);
        raised.changed(1, (800, 600), start + Duration::from_millis(250));
        assert_eq!(run(&mut raised, start, 250..2000), [1; 4]);
        assert!(raised.windows.is_empty());
    }
}
