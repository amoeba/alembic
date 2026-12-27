//! Reports to the launcher that started this client. See `libalembic::link`.
//!
//! The hooks run on the game's main thread, so they only queue reports. A thread of
//! our own sends them. Nothing here may panic, as that would take the game down.

use std::io::{BufWriter, Write};
use std::net::TcpStream;
use std::sync::OnceLock;
use std::sync::mpsc::{Receiver, Sender, channel};

use libalembic::injector::is_known_client;
use libalembic::link::{ADDRESS_VARIABLE, Report};
use windows::Win32::System::Threading::GetCurrentProcess;

use crate::hooks::{chat, frame, input};
use crate::logging::log_message;

static REPORTS: OnceLock<Sender<Report>> = OnceLock::new();

/// Start reporting, if a launcher asked for it. Returns whether one did.
pub fn attach() -> bool {
    let Ok(address) = std::env::var(ADDRESS_VARIABLE) else {
        return false;
    };
    let (sender, reports) = channel();
    if REPORTS.set(sender).is_err() {
        return true;
    }
    report(Report::Hello {
        pid: std::process::id(),
    });
    // It won't run until DllMain returns.
    std::thread::spawn(move || {
        if let Err(error) = send(&address, reports) {
            unsafe { log_message(&format!("Lost the launcher at {address}: {error}")) };
        }
    });

    // The hooks and what they call are at fixed addresses.
    if !is_known_client(unsafe { GetCurrentProcess() }) {
        unsafe { log_message("Unknown acclient.exe build: reporting nothing") };
        return true;
    }
    let hooked = unsafe {
        chat::Hook_AddTextToScroll_ushort_ptr_ptr
            .enable()
            .and_then(|()| frame::Hook_UseTime.enable())
            .and_then(|()| input::Hook_UseTime.enable())
            .and_then(|()| input::Hook_WindowProc.enable())
    };
    if let Err(error) = hooked {
        unsafe { log_message(&format!("Failed to hook the client: {error}")) };
    }
    true
}

pub fn attached() -> bool {
    REPORTS.get().is_some()
}

/// Queue a report. Does nothing if there's no launcher, or it has gone.
pub fn report(report: Report) {
    if let Some(reports) = REPORTS.get() {
        let _ = reports.send(report);
    }
}

fn send(address: &str, reports: Receiver<Report>) -> std::io::Result<()> {
    let mut stream = BufWriter::new(TcpStream::connect(address)?);
    for report in &reports {
        serde_json::to_writer(&mut stream, &report)?;
        stream.write_all(b"\n")?;
        for report in reports.try_iter() {
            serde_json::to_writer(&mut stream, &report)?;
            stream.write_all(b"\n")?;
        }
        stream.flush()?;
    }
    Ok(())
}
