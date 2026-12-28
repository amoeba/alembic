//! Runs on the game's main thread, once a frame. The client's own functions are only
//! safe to call from here, so this is also the place to act on the game from.

use std::ffi::c_void;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use libalembic::link::{Command, Report, Status};
use once_cell::sync::Lazy;
use retour::GenericDetour;

use super::{Hook, Running, original};
use crate::{game, link};

const INTERVAL: Duration = Duration::from_millis(250);

pub const USE_TIME: usize = 0x0041_1FA0;

/// `bool Client::UseTime()`
type fn_UseTime = extern "thiscall" fn(This: *mut c_void) -> bool;

pub static Hook_UseTime: Hook<fn_UseTime> = Lazy::new(|| {
    let ori: fn_UseTime = unsafe { std::mem::transmute(USE_TIME) };
    unsafe { GenericDetour::new(ori, Hook_UseTime_Impl) }
});

struct Last {
    checked: Instant,
    status: Option<Status>,
}

static LAST: Mutex<Option<Last>> = Mutex::new(None);

/// Report the status again, as there's a new launcher to tell.
pub fn repeat() {
    if let Ok(mut last) = LAST.try_lock() {
        *last = None;
    }
}

extern "thiscall" fn Hook_UseTime_Impl(This: *mut c_void) -> bool {
    let _running = Running::new();
    let result = original(&Hook_UseTime).call(This);
    // The game can run its loop from within itself, such as while showing a dialog.
    if let Ok(mut last) = LAST.try_lock() {
        report_status(&mut last);
    }
    // One a frame. It's off the queue by now, in case the game runs its loop within this.
    match link::next_command() {
        Some(Command::Type(line)) => unsafe { game::type_line(&line) },
        Some(Command::Show { part, on }) => {
            game::show(part, on);
            link::report(Report::Shown(game::shown()));
            // Not only once it's time to look again.
            repeat();
        }
        None => {}
    }
    result
}

fn report_status(last: &mut Option<Last>) {
    if last
        .as_ref()
        .is_some_and(|last| last.checked.elapsed() < INTERVAL)
    {
        return;
    }
    let status = unsafe { game::status() };
    unsafe { game::update_ui() };
    if last.as_ref().map(|last| &last.status) != Some(&status) {
        link::report(Report::Status(status.clone()));
    }
    *last = Some(Last {
        checked: Instant::now(),
        status,
    });
}
