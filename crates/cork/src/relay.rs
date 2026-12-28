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
//!     size <pid> <width> <height>
//!     gone <pid>
//!     state <pid> <json>
//!     done <pid>
//!     failed <pid> <why it couldn't be injected or ejected>
//!
//! Each `inject` and `eject` gets a `done` or `failed`.
//!
//! `size` follows `client`, and comes again whenever it changes. It's the client area in the
//! client's own pixels, which mouse messages use. The window can be larger on the host:
//! newer versions of Wine enlarge it, without telling the client, if the prefix has a high
//! DPI.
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
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, RECT, WPARAM};
use windows::Win32::System::Threading::{
    GetCurrentProcess, IsWow64Process, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::HiDpi::{GetWindowDpiAwarenessContext, SetThreadDpiAwarenessContext};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClientRect, GetWindowTextW, GetWindowThreadProcessId, SendNotifyMessageW,
    SetWindowTextW,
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
        let (mut sizes, mut states) = (HashMap::new(), HashMap::new());
        let mut scanned = false;
        loop {
            // Stdout closing means the program has gone, and stdin will follow.
            if watch_clients(&mut sizes, &mut states, port).is_err() {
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

/// Update `CLIENTS`, `sizes` and `states`, report what changed, tag new clients' titles, and have
/// their DLL report to this port.
fn watch_clients(
    sizes: &mut HashMap<u32, (i32, i32)>,
    states: &mut HashMap<u32, ClientState>,
    port: Option<u16>,
) -> std::io::Result<()> {
    let found = client_windows();
    let old = std::mem::replace(&mut *CLIENTS.lock().unwrap(), found.clone());
    let mut out = std::io::stdout().lock();
    for pid in old.keys().filter(|pid| !found.contains_key(pid)) {
        writeln!(out, "gone {pid}")?;
    }
    for (pid, window) in found.iter().filter(|(pid, _)| !old.contains_key(pid)) {
        let title = HSTRING::from(format!("{TITLE} #{pid}"));
        let _ = unsafe { SetWindowTextW(HWND(*window as *mut _), &title) };
        writeln!(out, "client {pid}")?;
    }

    sizes.retain(|pid, _| found.contains_key(pid));
    for (pid, window) in &found {
        let Some(size) = client_size(HWND(*window as *mut _)) else {
            continue;
        };
        if sizes.insert(*pid, size) != Some(size) {
            writeln!(out, "size {pid} {} {}", size.0, size.1)?;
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

/// The windows of all running clients, by PID.
pub fn client_windows() -> HashMap<u32, isize> {
    let mut found: HashMap<u32, isize> = HashMap::new();
    let _ = unsafe { EnumWindows(Some(collect), LPARAM(&mut found as *mut _ as isize)) };
    found
}

/// Size of the client area in the client's own pixels. `None` if it has closed or is
/// minimized.
fn client_size(window: HWND) -> Option<(i32, i32)> {
    let mut rect = RECT::default();
    unsafe {
        // We're told sizes in the pixels of our own thread, so handle DPI as the client does.
        let before = SetThreadDpiAwarenessContext(GetWindowDpiAwarenessContext(window));
        let result = GetClientRect(window, &mut rect);
        SetThreadDpiAwarenessContext(before);
        result.ok()?;
    }
    (rect.right > 0 && rect.bottom > 0).then_some((rect.right, rect.bottom))
}

unsafe extern "system" fn collect(window: HWND, found: LPARAM) -> BOOL {
    let mut title = [0u16; 64];
    let length = unsafe { GetWindowTextW(window, &mut title) } as usize;
    let title = String::from_utf16_lossy(&title[..length]);
    if title == TITLE || title.starts_with(&format!("{TITLE} #")) {
        let mut pid = 0;
        unsafe { GetWindowThreadProcessId(window, Some(&mut pid)) };
        if can_be_client(pid) {
            let found = unsafe { &mut *(found.0 as *mut HashMap<u32, isize>) };
            found.insert(pid, window.0 as isize);
        }
    }
    true.into()
}

/// Whether a process is 32-bit, like us and every client. On Windows, File Explorer isn't,
/// and it names its windows after folders, such as the one that the game is in.
fn can_be_client(pid: u32) -> bool {
    let ours = is_wow64(unsafe { GetCurrentProcess() });
    let Ok(process) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) })
    else {
        // We can't tell.
        return true;
    };
    let its = is_wow64(process);
    let _ = unsafe { CloseHandle(process) };
    its.is_none() || its == ours
}

/// Whether a process is 32-bit on 64-bit Windows, if we can tell.
fn is_wow64(process: HANDLE) -> Option<bool> {
    let mut wow64 = BOOL::default();
    unsafe { IsWow64Process(process, &mut wow64) }.ok()?;
    Some(wow64.as_bool())
}

#[cfg(test)]
mod tests {
    use super::{Command, can_be_client, parse};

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

    #[test]
    fn programs_like_us_can_be_clients() {
        assert!(can_be_client(std::process::id()));
    }
}
