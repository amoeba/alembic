//! What a client with Alembic's DLL in it tells the launcher that started it.
//!
//! The launcher listens on a local address and passes it to the client in
//! `ADDRESS_VARIABLE`. The DLL connects to it and sends one `Report` per line, as JSON.
//! The launcher sends `Command`s back the same way.
//!
//! Clients outlive launchers. So cork's relay, which every launcher starts anew, keeps
//! sending `LINK` to the clients it finds, and a DLL whose launcher has gone connects to
//! that one instead.

use serde::{Deserialize, Serialize};

pub const ADDRESS_VARIABLE: &str = "ALEMBIC_LINK";

/// A window message to the DLL, for mouse look: how far the mouse has moved, in the
/// client's pixels. LPARAM has x in its low half and y in its high half, both signed.
/// The game doesn't use this number, which is from the range for applications.
pub const MOUSE_MOVED: u32 = 0xa1eb;

/// A window message to the DLL: report to this local port, which is WPARAM. If LPARAM is
/// 0, only if it has no launcher now. The answer is `LINKED`. Also what a DLL that was injected into a running client waits for before it does
/// anything, as only the client's main thread can safely change the client.
pub const LINK: u32 = 0xa1ec;
pub const LINKED: isize = 0xa1ec;

/// A window message to the DLL: undo everything, and unload.
pub const UNLOAD: u32 = 0xa1ed;

/// The name of an event that exists while the relay injects the DLL into this process,
/// which tells it to wait for `LINK`.
pub fn injecting_event(pid: u32) -> String {
    format!("AlembicInjecting-{pid}")
}

/// The type of the server's message that has a tell in it.
pub const TELL: u32 = 0x2bd;

/// The longest line the launcher can have a client type. The game's own limit isn't known.
pub const LONGEST_LINE: usize = 250;

/// Whether the game takes this line of chat for a command. It would say others out loud.
pub fn is_command(line: &str) -> bool {
    line.starts_with(['@', '/'])
        && line.trim().len() > 1
        && line.chars().count() <= LONGEST_LINE
        && !line.contains(char::is_control)
}

/// What the launcher tells the DLL.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Command {
    /// Do what typing this into the chat window does. Only for lines that `is_command`
    /// allows, and only while a character is in the world. Otherwise nothing happens.
    /// There's no answer, as the game doesn't say whether it worked, except in chat.
    Type(String),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Report {
    /// Always first: the client's (Windows) process ID.
    Hello {
        pid: u32,
        /// Whether it takes `Command`s. Clients can still have a DLL from before it did.
        #[serde(default)]
        commands: bool,
    },
    /// A line of text in the chat window, with the client's number for what kind it is.
    Chat { kind: u32, text: String },
    /// None when no character is in the world, and until the first of these is sent.
    /// Sent when it changes.
    Status(Option<Status>),
    /// Whether moving the mouse turns the camera instead of moving the pointer. Sent
    /// when it changes, and false at first. Meanwhile, the client needs `MOUSE_MOVED`.
    MouseLook(bool),
    /// A whole message from the server, starting with its type. Only the types that the
    /// launcher has a use for, which is `TELL`.
    Message(Vec<u8>),
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Status {
    pub health: Vital,
    pub stamina: Vital,
    pub mana: Vital,
    /// None indoors, where there are no map coordinates.
    pub place: Option<Place>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct Vital {
    pub now: u32,
    pub max: u32,
}

impl Vital {
    /// From 0 to 1.
    pub fn fraction(self) -> f32 {
        if self.max == 0 {
            return 0.0;
        }
        (self.now as f32 / self.max as f32).min(1.0)
    }
}

/// Map coordinates, as the game shows them: north and east are positive.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Place {
    pub north: f64,
    pub east: f64,
}

impl std::fmt::Display for Place {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let side = |value: f64, positive, negative| if value < 0.0 { negative } else { positive };
        write!(
            f,
            "{:.1}{}, {:.1}{}",
            self.north.abs(),
            side(self.north, 'N', 'S'),
            self.east.abs(),
            side(self.east, 'E', 'W'),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places_read_like_the_game() {
        let place = |north, east| Place { north, east }.to_string();
        assert_eq!(place(42.13, -33.57), "42.1N, 33.6W");
        assert_eq!(place(-0.5, 7.0), "0.5S, 7.0E");
    }

    #[test]
    fn reports_are_lines_of_json() {
        let chat = Report::Chat {
            kind: 3,
            text: "a\nb".into(),
        };
        let json = r#"{"chat":{"kind":3,"text":"a\nb"}}"#;
        assert_eq!(serde_json::to_string(&chat).unwrap(), json);
        assert_eq!(serde_json::from_str::<Report>(json).unwrap(), chat);
        // From a DLL that doesn't take commands.
        let hello = Report::Hello {
            pid: 32,
            commands: false,
        };
        let old = r#"{"hello":{"pid":32}}"#;
        assert_eq!(serde_json::from_str::<Report>(old).unwrap(), hello);
        let status = Report::Status(None);
        assert_eq!(
            serde_json::to_string(&status).unwrap(),
            r#"{"status":null}"#
        );
    }

    #[test]
    fn only_commands_are_typed() {
        for line in ["@lifestone", "/tell Bob, hi"] {
            assert!(is_command(line), "{line}");
        }
        let long = format!("@tell Bob, {}", "a".repeat(LONGEST_LINE));
        for line in ["", "@", "/ ", "lifestone", " @lifestone", "@a\n@b", &long] {
            assert!(!is_command(line), "{line}");
        }
    }

    #[test]
    fn vitals_stay_in_range() {
        assert_eq!(Vital { now: 5, max: 0 }.fraction(), 0.0);
        assert_eq!(Vital { now: 5, max: 10 }.fraction(), 0.5);
        // Buffs can wear off before the current value follows.
        assert_eq!(Vital { now: 12, max: 10 }.fraction(), 1.0);
    }
}
