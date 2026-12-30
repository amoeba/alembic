//! Pretend clients, for working on the launcher without Wine, a server, or
//! permission to record the screen.
//!
//! The servers, accounts and settings are shared; how the clients are simulated
//! and drawn is per-platform. macOS runs the full demo world and paints each
//! client into a `CVPixelBuffer`. Linux and Windows just announce a handful of
//! clients so the wall shows blank tiles.

use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::Arc;
use std::time::Duration;

use futures::channel::mpsc::UnboundedSender;
use libalembic::client_config::{LaunchCommand, WindowsClientConfig, WineClientConfig};
use libalembic::community::CommunityServer;
use libalembic::link::{Report, Shown};
use libalembic::scanner::{Discovery, Found};
use libalembic::settings::{Account, AlembicSettings, ClientConfigType, ServerInfo};

use crate::{Event, profile};
use crate::backend::{Inject, ShowPart, TypeLine};
use crate::checks::{self, Check, Finding};
use crate::config::{Config, Sources};

/// The account that never launches.
pub(crate) const BROKEN: &str = "Broken account";

pub mod places;

static CAN_RECORD: AtomicBool = AtomicBool::new(false);

/// Which checks of the game's settings pass, as bits. They all do in tests.
static FIXED: AtomicU8 = AtomicU8::new(if cfg!(test) { u8::MAX } else { 0 });

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::start;

#[cfg(not(target_os = "macos"))]
mod blank;
#[cfg(not(target_os = "macos"))]
pub use blank::start;

/// Pretend to put Alembic's DLL into a client or take it out, which always works.
fn inject(events: UnboundedSender<Event>) -> Inject {
    Box::new(move |pid, inject| {
        if inject {
            connect(&events, pid);
        } else {
            let _ = events.unbounded_send(Event::ReportsEnded(pid, 0));
        }
    })
}

/// Pretend that the DLL in a client has connected.
fn connect(events: &UnboundedSender<Event>, pid: u32) {
    let shown = Shown { ui: true, world: true };
    let _ = events.unbounded_send(Event::ReportsStarted(pid, 0));
    let _ = events.unbounded_send(Event::Report(pid, Report::Shown(shown)));
}

/// Pretend that a client draws a part of the game or leaves it out, which changes nothing in
/// its picture.
fn show_part() -> ShowPart {
    Box::new(|_, _, _| Ok(()))
}

/// Pretend to type into a client, which only says so.
fn type_line(events: UnboundedSender<Event>) -> TypeLine {
    Box::new(move |pid, line| {
        let text = format!("You typed: {line}");
        let _ = events.unbounded_send(Event::Report(pid, Report::Chat { kind: 0, text }));
        Ok(())
    })
}

/// Servers and accounts to show in the sidebar.
pub(crate) fn settings() -> (Vec<ServerInfo>, Vec<Account>) {
    let servers =
        [("Fake server", "9000"), ("Another fake server", "9001")].map(|(name, port)| ServerInfo {
            name: name.into(),
            hostname: "fake".into(),
            port: port.into(),
        });
    let account = |server_index, username: String| Account {
        server_index,
        username,
        password: String::new(),
    };
    let mut accounts: Vec<Account> = (1..=12).map(|i| account(0, format!("Fake {i}"))).collect();
    accounts.push(account(0, BROKEN.into()));
    accounts.extend((1..=3).map(|i| account(1, format!("Other {i}"))));
    (servers.into(), accounts)
}

/// Alembic's settings, either with those servers and accounts, or never set up.
pub fn config(configured: bool) -> Config {
    config_with(configured, None)
}

/// The demo settings, with the Wine and prefix of a real client when one is given so
/// that the relay can find demo clients, while the client shown in Settings stays fake.
pub fn config_with(configured: bool, real: Option<&ClientConfigType>) -> Config {
    let mut settings = AlembicSettings::new();
    if configured {
        (settings.servers, settings.accounts) = self::settings();
        settings.is_configured = true;
        let mut client = found("/fake/ac", true).config;
        if let (ClientConfigType::Wine(fake), Some(ClientConfigType::Wine(real))) =
            (&mut client, real)
        {
            fake.launch_command = real.launch_command.clone();
        }
        settings.use_client(client);
    }
    let sources = Sources {
        discover: || {
            std::thread::sleep(Duration::from_secs(1));
            Discovery {
                clients: vec![
                    found("/fake/ac", true),
                    found("/fake/another", true),
                    found("/fake/old", false),
                ],
                ..Discovery::default()
            }
        },
        locate: |path| Ok(found(&path.display().to_string(), true)),
        community: || {
            std::thread::sleep(Duration::from_secs(1));
            let servers = (1..=8).map(|i| CommunityServer {
                name: format!("Community {i}"),
                description: "A pretend server, for looking at.".into(),
                server_host: format!("community{i}.fake"),
                server_port: "9000".into(),
                r#type: if i % 3 == 0 { "PvP" } else { "PvE" }.into(),
                emu: "ACE".into(),
                status: "Stable".into(),
                website_url: None,
                discord_url: None,
            });
            Ok(servers.collect())
        },
        can_record: || CAN_RECORD.load(Ordering::Relaxed),
        ask_to_record: || CAN_RECORD.store(true, Ordering::Relaxed),
        look: |_| {
            let fixed = FIXED.load(Ordering::Relaxed);
            let checks = [Check::Folder, Check::File, Check::FullScreen, Check::Ports];
            let bad = |check| fixed & 1 << check as u8 == 0;
            let findings = checks.map(|check| Finding {
                check,
                problem: bad(check).then(|| "A pretend problem, which Fix pretends to fix.".into()),
                fixable: bad(check),
            });
            checks::Report { findings: findings.into(), ..checks::Report::default() }
        },
        fix: |_, check| {
            std::thread::sleep(Duration::from_secs(1));
            FIXED.fetch_or(1 << check as u8, Ordering::Relaxed);
            Ok(())
        },
        map: places::open,
    };
    Config::unsaved(settings, sources, Arc::new(profile::Fake::default()))
}

pub(crate) fn found(prefix: &str, final_build: bool) -> Found {
    if cfg!(target_os = "windows") {
        return Found {
            config: ClientConfigType::Windows(WindowsClientConfig {
                name: format!("Asheron's Call - {prefix}"),
                client_path: format!("{prefix}/acclient.exe").into(),
                dlls: vec![],
                selected_dll: None,
            }),
            final_build,
            has_data: true,
        };
    }
    Found {
        config: ClientConfigType::Wine(WineClientConfig {
            name: format!("Wine: {prefix}"),
            client_path: r"C:\Turbine\Asheron's Call\acclient.exe".into(),
            launch_command: LaunchCommand::new("wine64").env("WINEPREFIX", prefix),
            dlls: vec![],
            selected_dll: None,
        }),
        final_build,
        has_data: true,
    }
}
