//! Which client's own window has the keyboard.
//!
//! The launcher tells clients that they're inactive, and then only it can tell them
//! otherwise: Windows, or Wine, never thought they were. So without this, a client would
//! stay at 10 frames a second when you click its own window.

use std::time::Duration;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod windows;

#[cfg(target_os = "linux")]
pub use linux::{client_of, watch};
#[cfg(target_os = "macos")]
pub use macos::watch;
#[cfg(target_os = "windows")]
pub use windows::watch;

/// How often to look. We only tell of a change at a later look than the one that found it,
/// so that the client has heard of it from Windows or Wine by then, and what we tell it comes
/// last.
const INTERVAL: Duration = Duration::from_millis(100);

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
