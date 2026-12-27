//! Runs on the game's main thread, once a frame. The client's own functions are only
//! safe to call from here, so this is also the place to act on the game from.

use std::cell::RefCell;
use std::ffi::c_void;
use std::time::{Duration, Instant};

use libalembic::link::{Report, Status};
use once_cell::sync::Lazy;
use retour::GenericDetour;

use crate::{game, link};

const INTERVAL: Duration = Duration::from_millis(250);

/// `bool Client::UseTime()`
type fn_UseTime = extern "thiscall" fn(This: *mut c_void) -> bool;

pub static Hook_UseTime: Lazy<GenericDetour<fn_UseTime>> = Lazy::new(|| {
    let ori: fn_UseTime = unsafe { std::mem::transmute(0x0041_1FA0_usize) };
    unsafe { GenericDetour::new(ori, Hook_UseTime_Impl).unwrap() }
});

struct Last {
    checked: Instant,
    status: Option<Status>,
}

thread_local! {
    static LAST: RefCell<Option<Last>> = const { RefCell::new(None) };
}

extern "thiscall" fn Hook_UseTime_Impl(This: *mut c_void) -> bool {
    let result = Hook_UseTime.call(This);
    LAST.with(|last| {
        // The game can run its loop from within itself, such as while showing a dialog.
        if let Ok(mut last) = last.try_borrow_mut() {
            report_status(&mut last);
        }
    });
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
    if last.as_ref().and_then(|last| last.status.as_ref()) != status.as_ref() {
        link::report(Report::Status(status.clone()));
    }
    *last = Some(Last {
        checked: Instant::now(),
        status,
    });
}
