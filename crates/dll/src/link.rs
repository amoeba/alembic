//! Reports to a launcher. See `libalembic::link`.
//!
//! The hooks run on the game's main thread, so they only queue reports. A thread of
//! our own sends them, and queues the launcher's commands for the main thread. Nothing
//! here may panic, as that would take the game down.
//!
//! We're either in the client from the start, before its main thread runs, or injected
//! into one that's running. Then only its main thread can safely change its code, so we
//! first step in front of its window procedure, and wait there for the launcher's `LINK`.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::io::ErrorKind::{TimedOut, WouldBlock};
use std::io::{BufWriter, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicPtr, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use anyhow::Context;
use libalembic::injector::is_known_client;
use libalembic::link::{ADDRESS_VARIABLE, Command, LINK, LINKED, Report, UNLOAD, injecting_event};
use windows::Win32::Foundation::{CloseHandle, HMODULE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::FreeLibraryAndExitThread;
use windows::Win32::System::Threading::{
    CreateThread, GetCurrentProcess, OpenEventW, SYNCHRONIZATION_SYNCHRONIZE,
    THREAD_CREATION_FLAGS, TLS_OUT_OF_INDEXES, TlsAlloc, TlsFree,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallWindowProcA, GWLP_WNDPROC, GetWindowLongA, IsWindow, SMTO_NORMAL, SendMessageTimeoutA,
    SetWindowLongA, WM_NULL, WNDPROC,
};
use windows::core::HSTRING;

use crate::game;
use crate::hooks::{self, Running, frame, input};
use crate::logging::log_message;

/// Where the client keeps its window, in the final (2016) acclient.exe.
const WINDOW: usize = 0x0083_81A4;
/// How long the launcher can take no reports before we give up on it.
const SEND_TIMEOUT: Duration = Duration::from_secs(2);
/// How often to check for commands, and whether the launcher has gone, when there's
/// nothing to report.
const CHECK_INTERVAL: Duration = Duration::from_millis(100);
/// How much of a command to wait for the end of, and how many commands. A launcher that
/// sends more has gone wrong.
const LONGEST_COMMAND: usize = 0x10000;
const MOST_COMMANDS: usize = 100;
/// How often to check whether it's safe to unload.
const UNLOAD_INTERVAL: Duration = Duration::from_millis(50);

/// How many TLS slots have to be free for us to load: ours, with plenty left for others.
const TLS_ROOM: usize = 128;

/// Ourselves.
pub static MODULE: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
/// Whether we're here for a launcher, and not the desktop app.
static ATTACHED: AtomicBool = AtomicBool::new(false);
static CONNECTION: Mutex<Connection> = Mutex::new(Connection {
    reports: None,
    threads: Vec::new(),
});
/// From the launcher, for the main thread.
static COMMANDS: Mutex<VecDeque<Command>> = Mutex::new(VecDeque::new());
/// The client's window procedure, while `waiting` is in front of it. Otherwise 0.
static BEHIND: AtomicI32 = AtomicI32::new(0);

#[derive(Default)]
struct Connection {
    /// To the thread that sends them. Dropping this ends it, though not at once.
    reports: Option<Sender<Report>>,
    /// That thread is the last. Any before it may still be ending.
    threads: Vec<JoinHandle<()>>,
}

impl Connection {
    fn is_alive(&self) -> bool {
        self.reports.is_some() && self.threads.last().is_some_and(|last| !last.is_finished())
    }
}

fn connection() -> MutexGuard<'static, Connection> {
    CONNECTION.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether there's enough thread-local storage for us. Rust ends the process when there
/// isn't, and doesn't give back the few slots it takes each time we're loaded.
pub fn has_room() -> bool {
    let slots: [u32; TLS_ROOM] = std::array::from_fn(|_| unsafe { TlsAlloc() });
    let room = !slots.contains(&TLS_OUT_OF_INDEXES);
    for slot in slots {
        if slot != TLS_OUT_OF_INDEXES {
            let _ = unsafe { TlsFree(slot) };
        }
    }
    if !room {
        // There's nothing to clean up.
        ATTACHED.store(true, Ordering::Relaxed);
    }
    room
}

/// Start reporting, if a launcher asked for it. Returns whether one did. If this fails,
/// nothing of ours is in the client.
pub fn attach() -> anyhow::Result<bool> {
    let address = std::env::var(ADDRESS_VARIABLE).ok();
    let injected = is_being_injected();
    if address.is_none() && !injected {
        return Ok(false);
    }
    ATTACHED.store(true, Ordering::Relaxed);

    // The hooks and what they call are at fixed addresses.
    let known = is_known_client(unsafe { GetCurrentProcess() });
    if injected {
        // The address is from when the client started, so it may be out of date.
        anyhow::ensure!(known, "unknown acclient.exe build");
        let window = window().context("the client has no window yet")?;
        unsafe { wait(window) };
        return Ok(true);
    }
    // The client works without us, so stay even if we can't do anything.
    if !known {
        unsafe { log_message("Unknown acclient.exe build: reporting nothing") };
    } else if enable()
        && let Some(address) = address.and_then(|address| address.parse().ok())
    {
        connect(address);
    }
    Ok(true)
}

pub fn attached() -> bool {
    ATTACHED.load(Ordering::Relaxed)
}

fn is_being_injected() -> bool {
    let name = HSTRING::from(injecting_event(std::process::id()));
    match unsafe { OpenEventW(SYNCHRONIZATION_SYNCHRONIZE, false, &name) } {
        Ok(event) => {
            let _ = unsafe { CloseHandle(event) };
            true
        }
        Err(_) => false,
    }
}

/// Returns whether it worked.
fn enable() -> bool {
    let result = unsafe { hooks::enable() };
    if let Err(error) = &result {
        unsafe { log_message(&format!("Failed to hook the client: {error}")) };
    }
    result.is_ok()
}

/// The client's window. Only for the build we know.
fn window() -> Option<HWND> {
    let window = unsafe { *(WINDOW as *const HWND) };
    unsafe { IsWindow(Some(window)) }
        .as_bool()
        .then_some(window)
}

/// Step in front of the window procedure. Unlike changing code, that's safe from any
/// thread.
unsafe fn wait(window: HWND) {
    unsafe {
        BEHIND.store(GetWindowLongA(window, GWLP_WNDPROC), Ordering::SeqCst);
        SetWindowLongA(window, GWLP_WNDPROC, waiting as *const () as i32);
    }
}

/// Undo `wait`, if we still can.
unsafe fn stop_waiting(window: HWND) -> bool {
    let behind = BEHIND.load(Ordering::SeqCst);
    if behind == 0 {
        return true;
    }
    unsafe {
        if GetWindowLongA(window, GWLP_WNDPROC) != waiting as *const () as i32 {
            return false;
        }
        SetWindowLongA(window, GWLP_WNDPROC, behind);
    }
    BEHIND.store(0, Ordering::SeqCst);
    true
}

unsafe extern "system" fn waiting(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let _running = Running::new();
    // First, since we may be about to forget it.
    let behind = BEHIND.load(Ordering::SeqCst);
    match message {
        LINK => {
            if !enable() {
                // Another try needs a new copy of us.
                unload();
                return LRESULT(0);
            }
            // If someone is in front of us, we stay. It only means we can't unload.
            unsafe { stop_waiting(window) };
            connect_to_port(wparam.0 as u16, lparam.0 != 0);
            LRESULT(LINKED)
        }
        UNLOAD => {
            unload();
            LRESULT(0)
        }
        _ => unsafe {
            CallWindowProcA(
                std::mem::transmute::<i32, WNDPROC>(behind),
                window,
                message,
                wparam,
                lparam,
            )
        },
    }
}

/// Report to the launcher at this port, if we have none or it has `replace`.
pub fn connect_to_port(port: u16, replace: bool) {
    if replace || !connection().is_alive() {
        connect((Ipv4Addr::LOCALHOST, port).into());
    }
}

fn connect(address: SocketAddr) {
    let mut connection = connection();
    let (reports, queue) = channel();
    let _ = reports.send(Report::Hello {
        pid: std::process::id(),
        commands: true,
        shown: Some(game::shown()),
    });
    // If we're being loaded, it won't run until DllMain returns.
    let thread = std::thread::Builder::new().spawn(move || {
        if let Err(error) = send(address, queue) {
            unsafe { log_message(&format!("Lost the launcher at {address}: {error}")) };
        }
    });
    match thread {
        Ok(thread) => {
            connection.reports = Some(reports);
            connection.threads.retain(|thread| !thread.is_finished());
            connection.threads.push(thread);
        }
        Err(error) => unsafe { log_message(&format!("Failed to start reporting: {error}")) },
    }
    frame::repeat();
    input::repeat();
}

/// Queue a report. Does nothing if there's no launcher, or it has gone.
pub fn report(report: Report) {
    if let Some(reports) = &connection().reports {
        let _ = reports.send(report);
    }
}

/// What the launcher wants done next, if anything.
pub fn next_command() -> Option<Command> {
    commands().pop_front()
}

fn commands() -> MutexGuard<'static, VecDeque<Command>> {
    COMMANDS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Queue the commands that have come, and keep the start of one that hasn't all come yet
/// in `unread`. Returns whether the launcher is still there.
fn receive(stream: &mut TcpStream, unread: &mut Vec<u8>) -> std::io::Result<bool> {
    let mut bytes = [0; 1024];
    match stream.read(&mut bytes) {
        Ok(0) => return Ok(false),
        Ok(count) => unread.extend(&bytes[..count]),
        Err(error) if matches!(error.kind(), TimedOut | WouldBlock) => return Ok(true),
        Err(error) => return Err(error),
    }
    while let Some(end) = unread.iter().position(|byte| *byte == b'\n') {
        let line: Vec<u8> = unread.drain(..=end).collect();
        match serde_json::from_slice(&line) {
            Ok(command) => {
                let mut commands = commands();
                if commands.len() < MOST_COMMANDS {
                    commands.push_back(command);
                }
            }
            // It can be from a newer launcher. What it says can be private.
            Err(_) => unsafe { log_message("Ignoring a command we don't know") },
        }
    }
    if unread.len() > LONGEST_COMMAND {
        return Err(std::io::Error::other("a command is too long"));
    }
    Ok(true)
}

fn send(address: SocketAddr, reports: Receiver<Report>) -> std::io::Result<()> {
    let stream = TcpStream::connect(address)?;
    stream.set_write_timeout(Some(SEND_TIMEOUT))?;
    // Reading only looks for what's there.
    stream.set_read_timeout(Some(Duration::from_millis(1)))?;
    let mut stream = BufWriter::new(stream);
    let mut unread = Vec::new();
    loop {
        match reports.recv_timeout(CHECK_INTERVAL) {
            Ok(report) => {
                for report in std::iter::once(report).chain(reports.try_iter()) {
                    serde_json::to_writer(&mut stream, &report)?;
                    stream.write_all(b"\n")?;
                }
                stream.flush()?;
            }
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
            Err(RecvTimeoutError::Timeout) => {}
        }
        if !receive(stream.get_mut(), &mut unread)? {
            return Ok(());
        }
    }
}

/// Leave the client as if we'd never been in it. Only on its main thread. Does nothing if
/// we can't.
pub fn unload() {
    let undone = match window() {
        Some(window) if unsafe { stop_waiting(window) } => unsafe { hooks::disable() },
        Some(_) => Err("another DLL has replaced the window procedure".into()),
        None => Err("the client has no window".into()),
    };
    if let Err(error) = undone {
        unsafe { log_message(&format!("Can't unload: {error}")) };
        return;
    }
    // Not one of Rust's, which would have to return to our code to end.
    match unsafe { CreateThread(None, 0, Some(finish), None, THREAD_CREATION_FLAGS(0), None) } {
        Ok(thread) => {
            let _ = unsafe { CloseHandle(thread) };
        }
        Err(error) => {
            unsafe { log_message(&format!("Can't unload: {error}")) };
            enable();
        }
    }
}

/// Unload once nothing can be running our code.
unsafe extern "system" fn finish(_: *mut c_void) -> u32 {
    // Taken first, so that the main thread doesn't have to wait for it.
    let Connection { reports, threads } = std::mem::take(&mut *connection());
    drop(reports);
    for thread in threads {
        let _ = thread.join();
    }
    // Even with nothing of ours running, the main thread can be about to return from it.
    // It has once it takes another message, and nothing can make it call us again.
    while Running::anything() || !takes_messages() {
        std::thread::sleep(UNLOAD_INTERVAL);
    }
    unsafe {
        log_message("Unloading");
        FreeLibraryAndExitThread(HMODULE(MODULE.load(Ordering::Relaxed)), 0)
    }
}

/// Wait for the client's main thread to take a message.
fn takes_messages() -> bool {
    window().is_some_and(|window| {
        let (wparam, lparam) = (WPARAM(0), LPARAM(0));
        let answer = unsafe {
            SendMessageTimeoutA(window, WM_NULL, wparam, lparam, SMTO_NORMAL, 1000, None)
        };
        answer.0 != 0
    })
}
