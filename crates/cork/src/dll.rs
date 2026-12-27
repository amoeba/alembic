//! Puts Alembic's DLL into running clients, and takes it out again.

use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use libalembic::injector::{inject_into_process, is_known_client};
use libalembic::link::{LINK, LINKED, UNLOAD, injecting_event};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HMODULE, HWND, LPARAM, WPARAM};
use windows::Win32::System::ProcessStatus::{EnumProcessModules, GetModuleBaseNameW};
use windows::Win32::System::Threading::{
    CreateEventW, OpenProcess, PROCESS_CREATE_THREAD, PROCESS_QUERY_INFORMATION,
    PROCESS_VM_OPERATION, PROCESS_VM_READ, PROCESS_VM_WRITE,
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

/// One at a time, so that nothing is injected while it's still leaving.
static BUSY: Mutex<()> = Mutex::new(());

struct Handle(HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// Tell the DLL, if it's in this client and has no launcher, which port to report to.
pub fn link(window: HWND, port: u16) {
    let _ = unsafe { SendNotifyMessageW(window, LINK, WPARAM(port.into()), LPARAM(0)) };
}

/// Put the DLL into a client, and have it report to this port.
pub fn inject(pid: u32, window: HWND, port: u16) -> Result<()> {
    let _busy = BUSY.lock().unwrap_or_else(PoisonError::into_inner);
    let process = open(pid)?;
    if !is_loaded(&process)? {
        let path = std::env::current_exe()?.with_file_name(NAME);
        ensure!(path.exists(), "{} doesn't exist", path.display());
        let path = path.to_str().context("Path to alembic.dll isn't Unicode")?;
        // Tells the DLL why it's there. It looks before this returns.
        let name = HSTRING::from(injecting_event(pid));
        let _injecting = Handle(unsafe { CreateEventW(None, true, false, &name) }?);
        inject_into_process(process.0, path, None)?;
    }
    // The DLL can be here for something else, like the desktop app.
    let mut answer = 0;
    unsafe {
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
    ensure!(
        answer as isize == LINKED,
        "alembic.dll is in it, but isn't working. It may be too old, there for the desktop app, \
         or kept out by another DLL"
    );
    Ok(())
}

/// Take the DLL out of a client.
pub fn eject(pid: u32, window: HWND) -> Result<()> {
    let _busy = BUSY.lock().unwrap_or_else(PoisonError::into_inner);
    let process = open(pid)?;
    let started = Instant::now();
    while is_loaded(&process)? {
        // Each time, as there can be more than one, from different folders. The last to
        // come has to leave first.
        let _ = unsafe { SendNotifyMessageW(window, UNLOAD, WPARAM(0), LPARAM(0)) };
        ensure!(
            started.elapsed() < UNLOAD_TIME,
            "alembic.dll didn't unload. It may be too old to, or in use by another DLL"
        );
        std::thread::sleep(Duration::from_millis(200));
    }
    Ok(())
}

fn open(pid: u32) -> Result<Handle> {
    let access = PROCESS_CREATE_THREAD
        | PROCESS_QUERY_INFORMATION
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
