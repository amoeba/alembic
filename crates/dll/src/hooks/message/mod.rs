//! Whole messages from the server, once the client has put them together from packets, and
//! before it acts on them. Not all of them come this way: ones about objects in the world
//! don't.

use std::ffi::c_void;

use libalembic::link::{Report, TELL};
use once_cell::sync::Lazy;
use retour::GenericDetour;

use super::{Hook, Running, original};
use crate::link;

pub const PROCESS_MESSAGE: usize = 0x0055_BCD0;

/// `unsigned long UIQueueManager::ProcessNetBlobData(void *, unsigned int)`
type fn_ProcessMessage =
    extern "thiscall" fn(This: *mut c_void, message: *const u8, size: u32) -> u32;

pub static Hook_ProcessMessage: Hook<fn_ProcessMessage> = Lazy::new(|| {
    let ori: fn_ProcessMessage = unsafe { std::mem::transmute(PROCESS_MESSAGE) };
    unsafe { GenericDetour::new(ori, Hook_ProcessMessage_Impl) }
});

extern "thiscall" fn Hook_ProcessMessage_Impl(
    This: *mut c_void,
    message: *const u8,
    size: u32,
) -> u32 {
    let _running = Running::new();
    if !message.is_null() && size >= 4 {
        let bytes = unsafe { std::slice::from_raw_parts(message, size as usize) };
        // The launcher makes sense of the rest, where mistakes can't take the game down.
        if bytes.starts_with(&TELL.to_le_bytes()) {
            link::report(Report::Message(bytes.to_vec()));
        }
    }
    original(&Hook_ProcessMessage).call(This, message, size)
}
