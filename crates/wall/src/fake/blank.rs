//! The fake clients on Linux and Windows. It announces a handful of clients so
//! the wall shows populated-but-blank tiles (name, characters and vitals, no
//! live picture yet). Set WALL_LOG to see the messages they get. The only one they
//! act on is the right button, for mouse look.

use std::sync::mpsc;

use futures::channel::mpsc::UnboundedSender;
use libalembic::characters::{AccountKey, Character, ClientState, Screen};
use libalembic::link::{Report, Status, Vital};
use libalembic::settings::{Account, ServerInfo};

use super::{places, settings};
use crate::Event;
use crate::backend::Backend;
use crate::capture::{Captured, Frames};
use crate::message::{Message, WM_RBUTTONDOWN, WM_RBUTTONUP};

/// The size a client's tile pretends to be, in its own pixels.
const WORLD_SIZE: (f64, f64) = (1024.0, 768.0);

enum Command {
    Watch(Option<u32>),
    Launch(Vec<(ServerInfo, Account)>),
    Message(Message),
}

/// Start with `count` clients already "running".
pub fn start(count: u32, frames: Frames, events: UnboundedSender<Event>) -> Backend {
    let (sender, commands) = mpsc::channel();
    let inject = super::inject(events.clone());
    let type_line = super::type_line(events.clone());
    std::thread::spawn(move || {
        let (servers, _) = settings();
        let mut next_pid = 100u32;
        for i in 1..=count {
            // Put a few on the other server, as the macOS fake does.
            let (server, username) = match i {
                5 | 10 | 15 => (&servers[1], format!("Other {}", i / 5)),
                _ => (&servers[0], format!("Fake {i}")),
            };
            next_pid += 40;
            announce(&frames, &events, next_pid, server, username);
        }
        run(commands, frames, events, next_pid);
    });

    let (send, watch, launch) = (sender.clone(), sender.clone(), sender);
    Backend {
        send: Box::new(move |message| {
            let _ = send.send(Command::Message(message));
        }),
        watch: Box::new(move |pid| {
            let _ = watch.send(Command::Watch(pid));
        }),
        configure: Box::new(|_| {}),
        reconnect: Box::new(|| {}),
        inject,
        type_line,
        show_part: super::show_part(),
        launch: Box::new(move |accounts, _| {
            let _ = launch.send(Command::Launch(accounts));
        }),
    }
}

/// Announce one client: it appeared, it's in the world with some characters, and
/// it has vitals to show. A blank tile is reserved for it in `frames`.
fn announce(
    frames: &Frames,
    events: &UnboundedSender<Event>,
    pid: u32,
    server: &ServerInfo,
    username: String,
) {
    let key = AccountKey {
        hostname: server.hostname.clone(),
        port: server.port.clone(),
        username: username.clone(),
    };
    frames.lock().unwrap().insert(pid, Captured::blank(WORLD_SIZE));
    let _ = events.unbounded_send(Event::Launched(pid, key));
    let _ = events.unbounded_send(Event::Appeared(pid));
    super::connect(events, pid);
    let characters = ["Archer", "Mage", "Mule", "Old mule"]
        .iter()
        .zip(1..)
        .map(|(role, id)| Character {
            id,
            name: format!("{username} {role}"),
            deleting: id == 4,
        })
        .collect();
    let state = ClientState {
        screen: Screen::World,
        characters,
        slots: 5,
        selected: Some(1),
    };
    let _ = events.unbounded_send(Event::State(pid, state));
    let vital = |now, max| Vital { now, max };
    let mut status = Status {
        health: vital(200, 250),
        stamina: vital(240, 300),
        mana: vital(140, 200),
        ..Status::default()
    };
    places::put(&mut status, pid, (0.0, 0.0), f64::from(pid));
    let _ = events.unbounded_send(Event::Report(pid, Report::Status(Some(status))));
    for text in [
        "Welcome to Asheron's Call!\n".to_string(),
        format!(r#"<Tell:IIDString:{pid}:{username} Mage>{username} Mage<\Tell> says, "Hello""#),
    ] {
        let _ = events.unbounded_send(Event::Report(pid, Report::Chat { kind: 0, text }));
    }
}

/// Drain commands so the UI's sends never error, and add clients when accounts
/// are launched.
fn run(
    commands: mpsc::Receiver<Command>,
    frames: Frames,
    events: UnboundedSender<Event>,
    mut next_pid: u32,
) {
    let (servers, _) = settings();
    let log = std::env::var_os("WALL_LOG").is_some();
    while let Ok(command) = commands.recv() {
        match command {
            Command::Watch(_) => {}
            Command::Message(message) => {
                if log {
                    let Message {
                        pid,
                        id,
                        wparam,
                        lparam,
                    } = message;
                    eprintln!("{pid} got {id:#x} {wparam:#x} {lparam:#x}");
                }
                // Turn by dragging with the right button, as in the game.
                if let WM_RBUTTONDOWN | WM_RBUTTONUP = message.id {
                    let look = Report::MouseLook(message.id == WM_RBUTTONDOWN);
                    let _ = events.unbounded_send(Event::Report(message.pid, look));
                }
            }
            Command::Launch(accounts) => {
                for (server, account) in accounts {
                    next_pid += 40;
                    let server = servers
                        .iter()
                        .find(|s| s.hostname == server.hostname && s.port == server.port)
                        .unwrap_or(&server);
                    announce(&frames, &events, next_pid, server, account.username);
                }
            }
        }
    }
}
