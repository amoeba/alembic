//! Logs a character in by clicking through the login screen.
//!
//! The client says which character is selected, so this only ever presses Enter once
//! the right one is.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use libalembic::characters::{Character, ClientState, Screen};

use crate::message::{WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE};

/// How often to call `Login::step`. The client only notices where the mouse is once
/// a frame, and idle clients draw every 100 ms, so each part of a click needs its own.
pub const STEP: Duration = Duration::from_millis(250);

/// The login screen, in client coordinates. It's always 800x600.
const LIST_X: f64 = 122.0;
const LIST_TOP: f64 = 212.0;
const LIST_HEIGHT: f64 = 322.0;
pub const ENTER: (f64, f64) = (343.0, 392.0);

/// The client shows at most this many rows without scrolling.
const MAX_ROWS: u32 = 20;

/// Time for a click to have an effect before trying again.
const SELECT_WAIT: Duration = Duration::from_secs(2);
const ENTER_WAIT: Duration = Duration::from_secs(20);
const ATTEMPTS: u32 = 4;
/// Time for the client to start and connect.
const GIVE_UP: Duration = Duration::from_secs(180);

/// The characters from top to bottom: by name, then those being deleted.
pub fn rows(state: &ClientState) -> Vec<&Character> {
    let mut rows: Vec<&Character> = state.characters.iter().collect();
    rows.sort_by(|a, b| (a.deleting, &a.name).cmp(&(b.deleting, &b.name)));
    rows
}

pub fn row_height(state: &ClientState) -> f64 {
    let rows = state.slots.max(state.characters.len() as u32);
    LIST_HEIGHT / f64::from(rows.clamp(1, MAX_ROWS))
}

/// The middle of a row.
pub fn row_center(state: &ClientState, row: usize) -> (f64, f64) {
    let height = row_height(state);
    (LIST_X, LIST_TOP + (row as f64 + 0.5) * height)
}

#[derive(Debug, PartialEq)]
pub enum Step {
    /// Send this message, with its WPARAM and LPARAM.
    Send(u32, u32, u32),
    Wait,
    /// The client is in the world.
    Done,
    Failed(String),
}

pub struct Login {
    character: Character,
    give_up: Instant,
    clicks: VecDeque<Step>,
    wait_until: Option<Instant>,
    selects: u32,
    enters: u32,
}

impl Login {
    pub fn new(character: Character, now: Instant) -> Self {
        Self {
            character,
            give_up: now + GIVE_UP,
            clicks: VecDeque::new(),
            wait_until: None,
            selects: 0,
            enters: 0,
        }
    }

    pub fn step(&mut self, state: &ClientState, now: Instant) -> Step {
        let name = &self.character.name;
        match state.screen {
            Screen::World => return Step::Done,
            Screen::Other if now >= self.give_up => {
                return Step::Failed(format!("Couldn't log in {name}: the client isn't ready"));
            }
            Screen::Other => return Step::Wait,
            Screen::Login => {}
        }
        if let Some(step) = self.clicks.pop_front() {
            return step;
        }

        let selected = state.selected == Some(self.character.id);
        // Selecting has worked as soon as the client says so.
        let waiting = self.wait_until.is_some_and(|until| now < until);
        if waiting && !(selected && self.enters == 0) {
            return Step::Wait;
        }

        let row = rows(state)
            .iter()
            .position(|character| character.id == self.character.id);
        let Some(row) = row else {
            return Step::Failed(format!("{name} isn't on this account any more"));
        };
        if state
            .characters
            .iter()
            .any(|c| c.id == self.character.id && c.deleting)
        {
            return Step::Failed(format!("{name} is being deleted"));
        }
        let (at, wait) = if selected {
            self.enters += 1;
            (ENTER, ENTER_WAIT)
        } else {
            self.selects += 1;
            (row_center(state, row), SELECT_WAIT)
        };
        if self.enters > ATTEMPTS || self.selects > ATTEMPTS {
            return Step::Failed(format!("Couldn't log in {name}"));
        }

        self.wait_until = Some(now + wait);
        let lparam = (at.1 as u32) << 16 | at.0 as u32;
        self.clicks.extend([
            Step::Send(WM_LBUTTONDOWN, 1, lparam),
            Step::Send(WM_LBUTTONUP, 0, lparam),
        ]);
        Step::Send(WM_MOUSEMOVE, 0, lparam)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn character(id: u32, name: &str, deleting: bool) -> Character {
        Character {
            id,
            name: name.into(),
            deleting,
        }
    }

    fn state() -> ClientState {
        ClientState {
            screen: Screen::Login,
            characters: vec![
                character(1, "Zed", false),
                character(2, "Abe", true),
                character(3, "Moe", false),
            ],
            slots: 5,
            selected: Some(3),
        }
    }

    /// Step until something other than a click happens, returning where it clicked.
    fn click(login: &mut Login, state: &ClientState, now: Instant) -> (u32, u32) {
        let Step::Send(WM_MOUSEMOVE, 0, at) = login.step(state, now) else {
            panic!("didn't move");
        };
        assert_eq!(login.step(state, now), Step::Send(WM_LBUTTONDOWN, 1, at));
        assert_eq!(login.step(state, now), Step::Send(WM_LBUTTONUP, 0, at));
        (at & 0xffff, at >> 16)
    }

    #[test]
    fn rows_are_by_name_with_deleted_last() {
        let state = state();
        let names: Vec<&str> = rows(&state).iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["Moe", "Zed", "Abe"]);
    }

    #[test]
    fn only_enters_once_the_right_character_is_selected() {
        let mut state = state();
        let now = Instant::now();
        let mut login = Login::new(character(1, "Zed", false), now);

        let enter = (ENTER.0 as u32, ENTER.1 as u32);
        let (x, y) = row_center(&state, 1);
        assert_eq!(click(&mut login, &state, now), (x as u32, y as u32));
        assert_eq!(login.step(&state, now), Step::Wait);

        state.selected = Some(1);
        assert_eq!(click(&mut login, &state, now), enter);
        assert_eq!(login.step(&state, now), Step::Wait);

        state.screen = Screen::World;
        assert_eq!(login.step(&state, now), Step::Done);
    }

    #[test]
    fn gives_up() {
        let state = state();
        let mut now = Instant::now();
        let mut login = Login::new(character(1, "Zed", false), now);
        for _ in 0..ATTEMPTS {
            click(&mut login, &state, now);
            now += SELECT_WAIT;
        }
        assert!(matches!(login.step(&state, now), Step::Failed(_)));

        for (id, name) in [(2, "Abe"), (9, "Gone")] {
            let mut login = Login::new(character(id, name, false), now);
            assert!(matches!(login.step(&state, now), Step::Failed(_)));
        }

        // A client that never gets anywhere.
        let mut login = Login::new(character(1, "Zed", false), now);
        let starting = ClientState::default();
        assert_eq!(login.step(&starting, now), Step::Wait);
        let step = login.step(&starting, now + GIVE_UP);
        assert!(matches!(step, Step::Failed(_)));
    }
}
