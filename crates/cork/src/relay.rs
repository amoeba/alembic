//! Passes input to clients on behalf of a program outside Wine, which can't send
//! window messages itself.
//!
//! The client takes all of its mouse and keyboard input from window messages, so
//! this works on clients that aren't focused.
//!
//! Reads one message per line from stdin, until it closes:
//!
//!     <pid> <message> <wparam> <lparam>
//!
//! and writes to stdout once it's running, as client windows come and go, and as what
//! they're doing changes, with a `ClientState` as JSON:
//!
//!     ready
//!     client <pid>
//!     gone <pid>
//!     state <pid> <json>
//!
//! PIDs are Windows ones. Each client window is retitled to end in `#<pid>`, so
//! that the program can tell which window on the host belongs to which client.

use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use anyhow::Result;
use libalembic::characters::ClientState;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowTextW, GetWindowThreadProcessId, SendNotifyMessageW, SetWindowTextW,
};
use windows::core::{BOOL, HSTRING};

const TITLE: &str = "Asheron's Call";

/// Client windows by PID. Handles are kept as integers so they can cross threads.
static CLIENTS: LazyLock<Mutex<HashMap<u32, isize>>> = LazyLock::new(Default::default);

pub fn run() -> Result<()> {
    let mut out = std::io::stdout();
    writeln!(out, "ready")?;
    out.flush()?;

    std::thread::spawn(|| {
        let mut states = HashMap::new();
        loop {
            // Stdout closing means the program has gone, and stdin will follow.
            if watch_clients(&mut states).is_err() {
                return;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    });

    for line in std::io::stdin().lock().lines() {
        let line = line?;
        match parse(&line) {
            Some((pid, message, wparam, lparam)) => {
                let window = CLIENTS.lock().unwrap().get(&pid).copied();
                if let Some(window) = window {
                    // Not PostMessage: the client's message loop would translate a
                    // posted key into a character using the real keyboard's shift
                    // state. Sent messages skip that, and don't wait for the client.
                    let _ = unsafe {
                        SendNotifyMessageW(
                            HWND(window as *mut _),
                            message,
                            WPARAM(wparam),
                            LPARAM(lparam),
                        )
                    };
                }
            }
            None => eprintln!("Relay: ignoring bad line: {line:?}"),
        }
    }
    Ok(())
}

fn parse(line: &str) -> Option<(u32, u32, usize, isize)> {
    let mut parts = line.split_ascii_whitespace();
    let parsed = (
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
    );
    parts.next().is_none().then_some(parsed)
}

/// Update `CLIENTS` and `states`, report what changed, and tag new clients' titles.
fn watch_clients(states: &mut HashMap<u32, ClientState>) -> std::io::Result<()> {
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
    use super::parse;

    #[test]
    fn parses_messages() {
        assert_eq!(parse("32 512 1 -65535"), Some((32, 512, 1, -65535)));
        assert_eq!(parse("32 512 1"), None);
        assert_eq!(parse("32 512 1 2 3"), None);
        assert_eq!(parse("x 512 1 2"), None);
    }
}
