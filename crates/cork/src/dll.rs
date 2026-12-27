//! Puts Alembic's DLL into running clients, and takes it out again.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use libalembic::injector::{LoadTimeout, inject_into_process, is_known_client};
use libalembic::link::{LINK, LINKED, UNLOAD, injecting_event};
use windows::Win32::Foundation::{
    CloseHandle, HANDLE, HMODULE, HWND, LPARAM, WAIT_OBJECT_0, WPARAM,
};
use windows::Win32::System::ProcessStatus::{EnumProcessModules, GetModuleBaseNameW};
use windows::Win32::System::Threading::{
    CreateEventW, INFINITE, OpenProcess, PROCESS_CREATE_THREAD, PROCESS_QUERY_INFORMATION,
    PROCESS_SYNCHRONIZE, PROCESS_VM_OPERATION, PROCESS_VM_READ, PROCESS_VM_WRITE,
    WaitForSingleObject,
};
use windows::Win32::UI::WindowsAndMessaging::{
    SMTO_NORMAL, SendMessageTimeoutW, SendNotifyMessageW,
};
use windows::core::HSTRING;

const NAME: &str = "alembic.dll";
/// How long the DLL gets to leave. It waits for the client to be done with it, which
/// takes longer while the client shows a dialog.
const UNLOAD_TIME: Duration = Duration::from_secs(10);

/// How long the DLL gets to answer.
const LINK_TIME: Duration = Duration::from_secs(5);

/// Held while a client, by PID, is being changed.
static TURNS: LazyLock<Mutex<HashMap<u32, Arc<Mutex<()>>>>> = LazyLock::new(Default::default);

struct Handle(HANDLE);

// Handles are only numbers, and any thread can use them.
unsafe impl Send for Handle {}

impl Drop for Handle {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// Tell the DLL, if it's in this client and has no launcher, which port to report to.
pub fn link(window: HWND, port: u16) {
    let _ = unsafe { SendNotifyMessageW(window, LINK, WPARAM(port.into()), LPARAM(0)) };
}

/// Wait for our turn to change a client, so that nothing is injected while it's still
/// leaving. Others don't have to wait for one that's stuck.
fn turn(pid: u32) -> Arc<Mutex<()>> {
    let mut turns = TURNS.lock().unwrap_or_else(PoisonError::into_inner);
    turns.entry(pid).or_default().clone()
}

/// Put the DLL into a client, and have it report to this port.
pub fn inject(pid: u32, window: HWND, port: u16) -> Result<()> {
    let turn = turn(pid);
    let _turn = turn.lock().unwrap_or_else(PoisonError::into_inner);
    ensure!(!is_loading(pid), "The client is still loading alembic.dll");
    let process = open(pid)?;
    let load = !is_loaded(&process)?;
    if load {
        let path = std::env::current_exe()?.with_file_name(NAME);
        ensure!(path.exists(), "{} doesn't exist", path.display());
        let path = path.to_str().context("Path to alembic.dll isn't Unicode")?;
        // Tells the DLL why it's there.
        let name = HSTRING::from(injecting_event(pid));
        let injecting = Handle(unsafe { CreateEventW(None, true, false, &name) }?);
        if let Err(error) = inject_into_process(process.0, path, None) {
            if let Some(LoadTimeout { thread }) = error.downcast_ref() {
                wait_for_load(pid, Handle(HANDLE(*thread as *mut _)), injecting);
            }
            return Err(error);
        }
    }
    let mut answer = 0;
    let answered = unsafe {
        SendMessageTimeoutW(
            window,
            LINK,
            WPARAM(port.into()),
            LPARAM(1),
            SMTO_NORMAL,
            LINK_TIME.as_millis() as u32,
            Some(&mut answer),
        )
    };
    if answered.0 == 0 {
        // The relay keeps telling it our port, so it can still link later.
        bail!("The client is busy or has closed. If it's busy, it reports once it isn't");
    }
    if answer as isize == LINKED {
        return Ok(());
    }
    if load {
        // It leaves by itself if it can't hook the client. Either way, the next try needs
        // it gone.
        remove(&process, window)?;
        bail!("alembic.dll couldn't hook the client. Another DLL may be in its way");
    }
    // The DLL can be here for something else, like the desktop app.
    bail!(
        "alembic.dll is in it, but isn't answering. It may be too old, or there for the desktop app"
    )
}

/// Until this thread of a slow client has loaded the DLL, or failed to, keep the event that
/// tells the DLL why it's there, and don't load another.
fn wait_for_load(pid: u32, thread: Handle, injecting: Handle) {
    let wait = std::thread::spawn(move || {
        // All of it, and not only what's in it.
        let (thread, _injecting) = (&thread, &injecting);
        // It also ends if the client closes.
        unsafe { WaitForSingleObject(thread.0, INFINITE) };
    });
    loading().insert(pid, wait);
}

fn is_loading(pid: u32) -> bool {
    let mut loading = loading();
    loading.retain(|_, wait| !wait.is_finished());
    loading.contains_key(&pid)
}

/// Wait for every client that's still loading the DLL.
pub fn finish_loading() {
    let waits = std::mem::take(&mut *loading());
    for wait in waits.into_values() {
        let _ = wait.join();
    }
}

fn loading() -> MutexGuard<'static, HashMap<u32, JoinHandle<()>>> {
    static LOADING: LazyLock<Mutex<HashMap<u32, JoinHandle<()>>>> = LazyLock::new(Default::default);
    LOADING.lock().unwrap_or_else(PoisonError::into_inner)
}

fn has_closed(process: &Handle) -> bool {
    unsafe { WaitForSingleObject(process.0, 0) == WAIT_OBJECT_0 }
}

/// Take the DLL out of a client.
pub fn eject(pid: u32, window: HWND) -> Result<()> {
    let turn = turn(pid);
    let _turn = turn.lock().unwrap_or_else(PoisonError::into_inner);
    remove(&open(pid)?, window)
}

fn remove(process: &Handle, window: HWND) -> Result<()> {
    let started = Instant::now();
    // Listing them can fail while the list changes.
    while is_loaded(process).unwrap_or(true) {
        if has_closed(process) {
            break;
        }
        ensure!(
            started.elapsed() < UNLOAD_TIME,
            "alembic.dll didn't unload. It may be too old to, or in use by another DLL"
        );
        // Each time, as there can be more than one, from different folders. The last to
        // come has to leave first.
        let _ = unsafe { SendNotifyMessageW(window, UNLOAD, WPARAM(0), LPARAM(0)) };
        std::thread::sleep(Duration::from_millis(200));
    }
    Ok(())
}

fn open(pid: u32) -> Result<Handle> {
    let access = PROCESS_CREATE_THREAD
        | PROCESS_QUERY_INFORMATION
        | PROCESS_SYNCHRONIZE
        | PROCESS_VM_OPERATION
        | PROCESS_VM_READ
        | PROCESS_VM_WRITE;
    let process = Handle(unsafe { OpenProcess(access, false, pid) }.context("Can't open it")?);
    ensure!(
        is_known_client(process.0),
        "Unknown acclient.exe build: alembic.dll only works in the final (2016) one"
    );
    Ok(process)
}

fn is_loaded(process: &Handle) -> Result<bool> {
    let mut modules = vec![HMODULE::default(); 1024];
    let size = size_of::<HMODULE>();
    let mut needed = 0;
    unsafe {
        EnumProcessModules(
            process.0,
            modules.as_mut_ptr(),
            (modules.len() * size) as u32,
            &mut needed,
        )
    }
    .context("Can't list its DLLs")?;
    modules.truncate(needed as usize / size);
    Ok(modules.into_iter().any(|module| {
        let mut name = [0; 64];
        let length = unsafe { GetModuleBaseNameW(process.0, Some(module), &mut name) };
        String::from_utf16_lossy(&name[..length as usize]).eq_ignore_ascii_case(NAME)
    }))
}
