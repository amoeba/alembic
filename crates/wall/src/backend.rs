//! What the window needs from the outside world, so that it can be faked.

use std::cell::{OnceCell, RefCell};
use std::rc::Rc;

use futures::channel::mpsc::UnboundedSender;
use libalembic::characters::AccountKey;
use libalembic::link::{Command, Part};
use libalembic::settings::{Account, ClientConfigType, ServerInfo};
use serde::{Deserialize, Serialize};

use crate::Event;
use crate::capture::{self, Frames};
use crate::graphics::Graphics;
use crate::link::{self, Links};
use crate::message::Message;
use crate::wine::{self, Relay, RelayStatus};

/// How to launch clients.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LaunchOptions {
    /// Leave out Alembic's DLL, to see what they do without it.
    pub without_relay: bool,
    /// Only used on Linux.
    pub graphics: Graphics,
}

/// What identifies an account. `ticket` is as in `Start`. If there is one, the server's address
/// doesn't count, since that can change at any time.
pub fn key(server: &ServerInfo, account: &Account, ticket: Option<&str>) -> AccountKey {
    match ticket {
        None => AccountKey::new(server, account),
        Some(site_server) => AccountKey {
            hostname: site_server.into(),
            port: "ticket".into(),
            username: account.username.clone(),
        },
    }
}

/// An account to launch a client for.
#[derive(Clone, Debug)]
pub struct Start {
    pub server: ServerInfo,
    pub account: Account,
    /// What the website where the player signed in calls the server, if this account needs a
    /// login ticket from there instead of a password.
    pub ticket: Option<String>,
}

impl Start {
    pub fn key(&self) -> AccountKey {
        key(&self.server, &self.account, self.ticket.as_deref())
    }
}

pub type Send = Box<dyn Fn(Message)>;
pub type Watch = Box<dyn Fn(Option<u32>)>;
pub type Launch = Box<dyn Fn(Vec<Start>, LaunchOptions)>;
pub type Configure = Box<dyn Fn(Option<&ClientConfigType>)>;
pub type Reconnect = Box<dyn Fn()>;
pub type Inject = Box<dyn Fn(u32, bool)>;
pub type TypeLine = Box<dyn Fn(u32, String) -> anyhow::Result<()>>;
pub type ShowPart = Box<dyn Fn(u32, Part, bool) -> anyhow::Result<()>>;

/// Besides these, a backend fills in `Frames` and reports `Event`s.
pub struct Backend {
    /// Send a window message to a client.
    pub send: Send,
    /// Show this client at full size and speed, and the rest as tiles. Capturing starts
    /// when this is first called, since that's when macOS asks for permission.
    pub watch: Watch,
    pub launch: Launch,
    /// Use this game client from now on. Called again whenever the config changes.
    pub configure: Configure,
    /// Get back in touch with the clients after `Event::Disconnected`, with a new relay.
    pub reconnect: Reconnect,
    /// Put Alembic's DLL into a running client, or take it out if false. It reports once
    /// it's in, and stops before it's out.
    pub inject: Inject,
    /// Do what typing this command into a client's chat window does. Needs Alembic's DLL.
    pub type_line: TypeLine,
    /// Have a client draw a part of the game, or leave it out. Needs Alembic's DLL, which
    /// reports what's drawn after that.
    pub show_part: ShowPart,
}

/// The game client in use, and what connects us to the ones where it
/// runs: its Wine prefix, or this Windows computer.
struct Current {
    links: Links,
    client: Option<ClientConfigType>,
    relay: Option<Relay>,
}

impl Current {
    /// Replace the relay, if there is one.
    fn connect(&mut self, events: &UnboundedSender<Event>) {
        self.relay = None;
        let tell = |status| {
            let _ = events.unbounded_send(Event::Relay(status));
        };
        let Some(client) = &self.client else {
            return tell(RelayStatus::Unused);
        };
        // Before it starts, since it reports the rest itself.
        tell(RelayStatus::Starting);
        match Relay::start(client, self.links.address, events.clone()) {
            Ok(relay) => self.relay = Some(relay),
            Err(error) => {
                tell(RelayStatus::Stopped);
                let _ = events.unbounded_send(Event::Failed(format!("{error:#}")));
            }
        }
    }
}

impl Backend {
    /// Does nothing. Tests replace only the parts they look at, so that a change to the
    /// rest is made here and not in each of them.
    #[cfg(test)]
    pub fn inert() -> Self {
        Self {
            send: Box::new(|_| {}),
            watch: Box::new(|_| {}),
            launch: Box::new(|_, _| {}),
            configure: Box::new(|_| {}),
            reconnect: Box::new(|| {}),
            inject: Box::new(|_, _| {}),
            type_line: Box::new(|_, _| Ok(())),
            show_part: Box::new(|_, _, _| Ok(())),
        }
    }

    /// Real clients, run by cork and captured by `capture`.
    pub fn real(
        title_bar: f64,
        frames: Frames,
        events: UnboundedSender<Event>,
    ) -> anyhow::Result<Self> {
        let current = Rc::new(RefCell::new(Current {
            links: link::listen(events.clone())?,
            client: None,
            relay: None,
        }));
        #[cfg(not(target_os = "macos"))]
        crate::focus::watch(events.clone());
        #[cfg(target_os = "linux")]
        crate::stacking::watch();
        let capture = OnceCell::new();
        Ok(Self {
            send: Box::new({
                let current = current.clone();
                move |message| {
                    if let Some(relay) = &current.borrow().relay {
                        relay.send(message);
                    }
                }
            }),
            watch: Box::new({
                let events = events.clone();
                move |pid| {
                    let capture = capture
                        .get_or_init(|| capture::start(title_bar, frames.clone(), events.clone()));
                    let _ = capture.send(pid);
                }
            }),
            launch: Box::new({
                let (current, events) = (current.clone(), events.clone());
                move |accounts, options| {
                    let mut current = current.borrow_mut();
                    let Some(client) = current.client.clone() else {
                        for start in &accounts {
                            let error = "choose a game client in Settings first".into();
                            let key = start.key();
                            let _ = events.unbounded_send(Event::LaunchFailed(key, error));
                        }
                        return;
                    };
                    // We may have given up on it, but we wouldn't see the clients.
                    if !current.relay.as_ref().is_some_and(Relay::is_running) {
                        current.connect(&events);
                    }
                    let (address, live) = (current.links.address, current.links.live.clone());
                    // Without an address, it has nothing to report to.
                    let address = (!options.without_relay).then_some(address);
                    let graphics = options.graphics;
                    wine::launch(client, address, graphics, live, accounts, events.clone());
                }
            }),
            inject: Box::new({
                let current = current.clone();
                move |pid, inject| {
                    if let Some(relay) = &current.borrow().relay {
                        relay.inject(pid, inject);
                    }
                }
            }),
            type_line: Box::new({
                let current = current.clone();
                move |pid, line| current.borrow().links.send(pid, &Command::Type(line))
            }),
            show_part: Box::new({
                let current = current.clone();
                move |pid, part, on| current.borrow().links.send(pid, &Command::Show { part, on })
            }),
            reconnect: Box::new({
                let (current, events) = (current.clone(), events.clone());
                move || {
                    let mut current = current.borrow_mut();
                    if let Some(relay) = &current.relay {
                        relay.end_if_stuck();
                    }
                    current.connect(&events);
                }
            }),
            configure: Box::new(move |client| {
                let mut current = current.borrow_mut();
                let command = |client: &ClientConfigType| client.launch_command().cloned();
                let changed = current.client.as_ref().map(command) != client.map(command);
                current.client = client.cloned();
                if changed {
                    // The old relay's clients are out of reach now. PIDs are only unique
                    // within a prefix, so nothing more may come from them.
                    current.relay = None;
                    current.links.close();
                    let _ = events.unbounded_send(Event::Disconnected { retrying: false });
                    match link::listen(events.clone()) {
                        Ok(links) => current.links = links,
                        Err(error) => {
                            let _ = events.unbounded_send(Event::Failed(format!("{error:#}")));
                        }
                    }
                    let _ = events.unbounded_send(Event::ClientChanged);
                    current.connect(&events);
                }
            }),
        })
    }
}
