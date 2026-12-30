//! Asks macOS which app is in front. Under Wine, each client is an app of its own.

use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use block2::RcBlock;
use futures::channel::mpsc::UnboundedSender;
use objc2::rc::autoreleasepool;
use objc2_app_kit::{NSWorkspace, NSWorkspaceDidActivateApplicationNotification};
use objc2_core_foundation::{CFDictionary, CFNumber, CFString, CFType};
use objc2_core_graphics::{
    CGWindowListCopyWindowInfo, CGWindowListOption, kCGNullWindowID, kCGWindowName,
    kCGWindowOwnerPID,
};
use objc2_foundation::NSNotification;

use super::{Focused, INTERVAL, client};
use crate::Event;

/// Send `Event::Focused` after focus moves, even if it's soon back where it was, for as
/// long as anyone listens. Must be called on the main thread, which is where macOS tells us.
pub fn watch(events: UnboundedSender<Event>) {
    let moved = Arc::new(AtomicBool::new(false));
    let activated = RcBlock::new({
        let moved = moved.clone();
        move |_: NonNull<NSNotification>| moved.store(true, Ordering::Relaxed)
    });
    let center = NSWorkspace::sharedWorkspace().notificationCenter();
    // For as long as we run.
    let observer = unsafe {
        center.addObserverForName_object_queue_usingBlock(
            Some(NSWorkspaceDidActivateApplicationNotification),
            None,
            None,
            &activated,
        )
    };
    std::mem::forget(observer);

    std::thread::spawn(move || {
        let mut focused = Focused::default();
        while !events.is_closed() {
            let moved = moved.swap(false, Ordering::Relaxed);
            // This thread has no pool of its own, so anything autoreleased would pile up.
            let now = autoreleasepool(|_| client_in_front());
            if focused.look(now, moved) && events.unbounded_send(Event::Focused(now)).is_err() {
                return;
            }
            std::thread::sleep(INTERVAL);
        }
    });
}

/// The PID in Wine of the client that's in front, if any. A client only gets that in its
/// title a moment after it opens.
fn client_in_front() -> Option<u32> {
    let app = NSWorkspace::sharedWorkspace().frontmostApplication()?;
    let app = app.processIdentifier();
    if app == std::process::id() as i32 {
        return None;
    }
    // Including windows that aren't on the screen, such as in another space.
    let windows = CGWindowListCopyWindowInfo(CGWindowListOption::OptionAll, kCGNullWindowID)?;
    let windows = unsafe { windows.cast_unchecked::<CFDictionary<CFString, CFType>>() };
    windows.iter().find_map(|window| {
        let owner = window.get(unsafe { kCGWindowOwnerPID })?;
        if owner.downcast_ref::<CFNumber>()?.as_i32() != Some(app) {
            return None;
        }
        let title = window.get(unsafe { kCGWindowName })?;
        client(&title.downcast_ref::<CFString>()?.to_string())
    })
}
