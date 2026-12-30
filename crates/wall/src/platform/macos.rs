//! macOS platform glue: AppKit window chrome, screen-recording permission, and
//! the native menu bar.

use std::ffi::{CStr, CString};
use std::io;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::Path;

use gpui::{App, Window};
use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2_app_kit::{NSView, NSWindow, NSWindowStyleMask};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_core_graphics::{CGPreflightScreenCaptureAccess, CGRequestScreenCaptureAccess};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

use crate::menu;

/// The shortcuts to show in the status bar.
pub const PLAYING_HINT: &str = "⌘E wall   ⌘[ ⌘] switch";
pub const WALL_HINT: &str = "⌘1–9 play";
pub const SETTINGS_KEYS: &str = "⌘,";

/// What the desktop knows our windows by, which macOS doesn't need.
pub const APP_ID: &str = "alembic-wall";

/// The native window handle the input watcher needs.
pub type NativeView = Retained<NSView>;

pub fn native_view(window: &Window) -> Option<NativeView> {
    let handle = HasWindowHandle::window_handle(window).ok()?;
    match handle.as_raw() {
        // The pointer is to the view of this window, which is open.
        RawWindowHandle::AppKit(handle) => unsafe {
            Retained::retain(handle.ns_view.as_ptr().cast())
        },
        _ => None,
    }
}

/// The app bundle's icon is used by the Dock and Finder, not a window option.
pub fn window_icon() -> Option<std::sync::Arc<image::RgbaImage>> {
    None
}

/// How much taller a window is than its content, to leave the title bar out.
pub fn title_bar_height() -> f64 {
    let Some(mtm) = MainThreadMarker::new() else {
        return 28.0;
    };
    let content = CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(100.0, 100.0));
    NSWindow::frameRectForContentRect_styleMask(content, NSWindowStyleMask::Titled, mtm)
        .size
        .height
        - 100.0
}

/// Have macOS ask for permissions, and list them, as Alembic.
///
/// A program started from a terminal otherwise uses the terminal's. If that was ever refused
/// screen recording, macOS neither asks nor adds us to System Settings. So start again in
/// this same process, but responsible for ourselves, as if opened from Finder. Terminals
/// and debuggers use the same private functions for this.
///
/// Does nothing outside an app bundle, which macOS wouldn't list anyway.
pub fn own_permissions() {
    const TRIED: &str = "ALEMBIC_OWN_PERMISSIONS";
    let tried = std::env::var_os(TRIED).is_some();
    // Nothing else is running yet to read the environment. Clients shouldn't inherit this.
    unsafe { std::env::remove_var(TRIED) };
    let Ok(program) = std::env::current_exe() else {
        return;
    };
    if tried
        || !program
            .parent()
            .is_some_and(|dir| dir.ends_with("Contents/MacOS"))
    {
        return;
    }
    if let Err(error) = restart_responsible(&program, TRIED) {
        eprintln!("macOS will use the terminal's permissions: {error}");
    }
}

/// Replace this process with `program`, responsible for itself, with `marker` set in its
/// environment. Only returns if that fails, or if there's no need.
fn restart_responsible(program: &Path, marker: &str) -> io::Result<()> {
    type ResponsibleFor = unsafe extern "C" fn(libc::pid_t) -> libc::pid_t;
    type SetDisclaim =
        unsafe extern "C" fn(*mut libc::posix_spawnattr_t, libc::c_int) -> libc::c_int;

    let check = |code: libc::c_int| match code {
        0 => Ok(()),
        code => Err(io::Error::from_raw_os_error(code)),
    };
    let find = |name: &CStr| {
        let found = unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()) };
        (!found.is_null())
            .then_some(found)
            .ok_or_else(|| io::Error::other(format!("no {}", name.to_string_lossy())))
    };
    // These have had these signatures since macOS 10.14.
    let responsible_for: ResponsibleFor =
        unsafe { std::mem::transmute(find(c"responsibility_get_pid_responsible_for_pid")?) };
    let set_disclaim: SetDisclaim =
        unsafe { std::mem::transmute(find(c"responsibility_spawnattrs_setdisclaim")?) };

    let pid = unsafe { libc::getpid() };
    if unsafe { responsible_for(pid) } == pid {
        return Ok(());
    }

    let program = CString::new(program.as_os_str().as_bytes())?;
    let args = std::env::args_os()
        .map(|arg| CString::new(arg.into_vec()))
        .collect::<Result<Vec<_>, _>>()?;
    let vars = std::env::vars_os()
        .chain([(marker.into(), "1".into())])
        .map(|(name, value)| CString::new([name.as_bytes(), b"=", value.as_bytes()].concat()))
        .collect::<Result<Vec<_>, _>>()?;
    let pointers = |strings: &[CString]| -> Vec<*mut libc::c_char> {
        let strings = strings.iter().map(|string| string.as_ptr().cast_mut());
        strings.chain([std::ptr::null_mut()]).collect()
    };
    let (args, vars) = (pointers(&args), pointers(&vars));

    // Everything pointed to outlives the call. With SETEXEC it's an exec, so it doesn't
    // return if it works, and the terminal still has the same process.
    unsafe {
        let mut attributes: libc::posix_spawnattr_t = std::mem::zeroed();
        check(libc::posix_spawnattr_init(&mut attributes))?;
        let result = check(libc::posix_spawnattr_setflags(
            &mut attributes,
            libc::POSIX_SPAWN_SETEXEC as libc::c_short,
        ))
        .and_then(|()| check(set_disclaim(&mut attributes, 1)))
        .and_then(|()| {
            check(libc::posix_spawn(
                std::ptr::null_mut(),
                program.as_ptr(),
                std::ptr::null(),
                &attributes,
                args.as_ptr(),
                vars.as_ptr(),
            ))
        });
        libc::posix_spawnattr_destroy(&mut attributes);
        result
    }
}

/// Whether we're allowed to record the screen.
pub fn can_record() -> bool {
    CGPreflightScreenCaptureAccess()
}

/// Ask for permission to record the screen. This only prompts the first time;
/// after that, it's up to System Settings.
pub fn ask_to_record() {
    if !CGRequestScreenCaptureAccess() {
        let _ = std::process::Command::new("/usr/bin/open")
            .arg("x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture")
            .status();
    }
}

pub fn init_menu(cx: &mut App) {
    menu::init(cx);
}

pub fn show_menu(cx: &App) {
    menu::show(cx);
}
