//! Passes input to clients on behalf of a program outside Wine, which can't send
//! window messages itself.
//!
//! The client takes all of its mouse and keyboard input from window messages, so
//! this works on clients that aren't focused.
//!
//! Reads one message per line from stdin, until it closes:
//!
//!     <pid> <message> <wparam> <lparam>
//!     inject <pid>
//!     eject <pid>
//!
//! and writes to stdout once it's running, as client windows come and go, and as what
//! they're doing changes, with a `ClientState` as JSON:
//!
//!     ready
//!     scanned
//!     client <pid>
//!     enlarged <pid> <factor>
//!     gone <pid>
//!     state <pid> <json>
//!     done <pid>
//!     failed <pid> <why it couldn't be injected or ejected>
//!
//! Each `inject` and `eject` gets a `done` or `failed`.
//!
//! `enlarged` follows `client` if Wine draws its window larger than the client knows, as
//! newer versions do when the prefix has a high DPI. Mouse messages still have to use the
//! client's own pixels.
//!
//! `scanned` comes once, after every client that was running already.
//!
//! If `ALEMBIC_LINK` has the address of a launcher, Alembic's DLL in every client that
//! isn't reporting to another is told to report to it. Injecting needs that too. See `libalembic::link`.
//!
//! PIDs are Windows ones. Each client window is retitled to end in `#<pid>`, so
//! that the program can tell which window on the host belongs to which client.

use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::net::SocketAddr;
use std::sync::{LazyLock, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use anyhow::{Context, Result};
use libalembic::characters::ClientState;
use libalembic::link::ADDRESS_VARIABLE;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_SYSTEM_AWARE, GetDpiForSystem, GetDpiForWindow,
    SetThreadDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowTextW, GetWindowThreadProcessId, SendNotifyMessageW, SetWindowTextW,
};
use windows::core::{BOOL, HSTRING};

use crate::dll;

const TITLE: &str = "Asheron's Call";

/// Client windows by PID. Handles are kept as integers so they can cross threads.
static CLIENTS: LazyLock<Mutex<HashMap<u32, isize>>> = LazyLock::new(Default::default);

#[derive(Debug, PartialEq)]
enum Command {
    Send(u32, u32, usize, isize),
    Inject(u32),
    Eject(u32),
}

pub fn run() -> Result<()> {
    let link = std::env::var(ADDRESS_VARIABLE).ok();
    let link = link.and_then(|address| address.parse::<SocketAddr>().ok());
    let port = link.map(|address| address.port());

    let mut out = std::io::stdout();
    writeln!(out, "ready")?;
    out.flush()?;

    std::thread::spawn(move || {
        let mut states = HashMap::new();
        let mut scanned = false;
        loop {
            // Stdout closing means the program has gone, and stdin will follow.
            if watch_clients(&mut states, port).is_err() {
                return;
            }
            if !scanned {
                scanned = true;
                let mut out = std::io::stdout().lock();
                if writeln!(out, "scanned").and_then(|()| out.flush()).is_err() {
                    return;
                }
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    });

    let mut changes: Vec<JoinHandle<()>> = Vec::new();
    for line in std::io::stdin().lock().lines() {
        let line = line?;
        match parse(&line) {
            Some(Command::Send(pid, message, wparam, lparam)) => {
                if let Some(window) = window(pid) {
                    // Not PostMessage: the client's message loop would translate a
                    // posted key into a character using the real keyboard's shift
                    // state. Sent messages skip that, and don't wait for the client.
                    let _ = unsafe {
                        SendNotifyMessageW(window, message, WPARAM(wparam), LPARAM(lparam))
                    };
                }
            }
            // These take a while, and input can't wait for them.
            Some(Command::Inject(pid)) => changes.push(change(pid, move |window| {
                let port = port.context("There's no launcher to report to")?;
                dll::inject(pid, window, port)
            })),
            Some(Command::Eject(pid)) => {
                changes.push(change(pid, move |window| dll::eject(pid, window)));
            }
            None => eprintln!("Relay: ignoring bad line: {line:?}"),
        }
        changes.retain(|change| !change.is_finished());
    }
    // While the DLL loads, it needs us to say what for.
    for change in changes {
        let _ = change.join();
    }
    dll::finish_loading();
    Ok(())
}

fn window(pid: u32) -> Option<HWND> {
    let window = CLIENTS.lock().unwrap().get(&pid).copied();
    window.map(|window| HWND(window as *mut _))
}

/// Do something to a client on a thread of its own, and say how that went.
fn change(pid: u32, change: impl FnOnce(HWND) -> Result<()> + Send + 'static) -> JoinHandle<()> {
    std::thread::spawn(move || {
        let result = window(pid).context("It has closed").and_then(change);
        let line = match result {
            Ok(()) => format!("done {pid}"),
            Err(error) => format!("failed {pid} {error:#}").replace('\n', " "),
        };
        let mut out = std::io::stdout().lock();
        let _ = writeln!(out, "{line}").and_then(|()| out.flush());
    })
}

fn parse(line: &str) -> Option<Command> {
    if let Some(pid) = line.strip_prefix("inject ") {
        return pid.trim().parse().ok().map(Command::Inject);
    }
    if let Some(pid) = line.strip_prefix("eject ") {
        return pid.trim().parse().ok().map(Command::Eject);
    }
    let mut parts = line.split_ascii_whitespace();
    let parsed = Command::Send(
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
    );
    parts.next().is_none().then_some(parsed)
}

/// Update `CLIENTS` and `states`, report what changed, tag new clients' titles, and have
/// their DLL report to this port.
fn watch_clients(states: &mut HashMap<u32, ClientState>, port: Option<u16>) -> std::io::Result<()> {
    let mut found: HashMap<u32, isize> = HashMap::new();
    let _ = unsafe { EnumWindows(Some(collect), LPARAM(&mut found as *mut _ as isize)) };

    let old = std::mem::replace(&mut *CLIENTS.lock().unwrap(), found.clone());
    let mut out = std::io::stdout().lock();
    for pid in old.keys().filter(|pid| !found.contains_key(pid)) {
        writeln!(out, "gone {pid}")?;
    }
    for (pid, window) in found.iter().filter(|(pid, _)| !old.contains_key(pid)) {
        let title = HSTRING::from(format!("{TITLE} #{pid}"));
        let _ = unsafe { SetWindowTextW(HWND(*window as *mut _), &title) };
        writeln!(out, "client {pid}")?;
        let factor = enlarged(HWND(*window as *mut _));
        if factor != 1.0 {
            writeln!(out, "enlarged {pid} {factor}")?;
        }
    }

    if let Some(port) = port {
        for window in found.values() {
            dll::link(HWND(*window as *mut _), port);
        }
    }

    states.retain(|pid, _| found.contains_key(pid));
    for pid in found.keys() {
        // This fails while the client starts and exits, and for builds we don't know.
        let Some(state) = crate::memory::client_state(*pid) else {
            continue;
        };
        if states.get(pid) != Some(&state) {
            writeln!(out, "state {pid} {}", serde_json::to_string(&state)?)?;
            states.insert(*pid, state);
        }
    }
    out.flush()
}

/// How many times larger than the client knows its window is on the screen. Older versions
/// of Wine never enlarge windows, and say that every window has the system's DPI.
fn enlarged(window: HWND) -> f64 {
    unsafe {
        // We'd be told 96 too, unless we say that we can handle more.
        let before = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_SYSTEM_AWARE);
        let (system, client) = (GetDpiForSystem(), GetDpiForWindow(window));
        SetThreadDpiAwarenessContext(before);
        if system == 0 || client == 0 {
            return 1.0;
        }
        f64::from(system) / f64::from(client)
    }
}

unsafe extern "system" fn collect(window: HWND, found: LPARAM) -> BOOL {
    let mut title = [0u16; 64];
    let length = unsafe { GetWindowTextW(window, &mut title) } as usize;
    let title = String::from_utf16_lossy(&title[..length]);
    if title == TITLE || title.starts_with(&format!("{TITLE} #")) {
        let mut pid = 0;
        unsafe { GetWindowThreadProcessId(window, Some(&mut pid)) };
        let found = unsafe { &mut *(found.0 as *mut HashMap<u32, isize>) };
        found.insert(pid, window.0 as isize);
    }
    true.into()
}

#[cfg(test)]
mod tests {
    use super::{Command, parse};

    #[test]
    fn parses_messages() {
        assert_eq!(
            parse("32 512 1 -65535"),
            Some(Command::Send(32, 512, 1, -65535))
        );
        assert_eq!(parse("32 512 1"), None);
        assert_eq!(parse("32 512 1 2 3"), None);
        assert_eq!(parse("x 512 1 2"), None);
        assert_eq!(parse("inject 32"), Some(Command::Inject(32)));
        assert_eq!(parse("eject 32"), Some(Command::Eject(32)));
        assert_eq!(parse("eject"), None);
    }
}
