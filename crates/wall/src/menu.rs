//! The macOS menu bar, and the actions in it that aren't about a client.
//!
//! macOS greys out an item while nothing on screen handles its action, so items for
//! clients are only enabled when they'd do something.

use anyhow::Result;
use gpui::{
    AnyWindowHandle, App, KeyBinding, Menu, MenuItem, OsAction, PromptLevel, SystemMenuType,
    Window, actions,
};
use objc2::MainThreadMarker;
use objc2::runtime::AnyObject;
use objc2_app_kit::{
    NSAboutPanelOptionApplicationName, NSAboutPanelOptionApplicationVersion,
    NSAboutPanelOptionVersion, NSApplication,
};
use objc2_foundation::{NSDictionary, NSString};

use crate::settings::{self, CloseWindow, OpenSettings};
use crate::text_field::{Copy, Cut, Paste, SelectAll};
use crate::update::{Release, fetch_releases, newest};
use crate::{
    CloseClient, LaunchPicked, NextClient, OpenSetup, PreviousClient, ShowWall, ToggleUi,
    ToggleWorld, Wall,
};

const VERSION: &str = env!("CARGO_PKG_VERSION");
const DOCUMENTATION: &str = "https://amoeba.github.io/alembic/";
const REPOSITORY: &str = "https://github.com/amoeba/alembic";

actions!(
    alembic,
    [
        About,
        CheckForUpdates,
        Hide,
        HideOthers,
        ShowAll,
        Quit,
        Undo,
        Redo,
        FullScreen,
        Minimize,
        Zoom,
        Documentation,
        ReportIssue,
    ]
);

pub fn init(cx: &mut App) {
    cx.on_action(|_: &About, _| about());
    cx.on_action(|_: &CheckForUpdates, cx| check_for_updates(cx));
    cx.on_action(|_: &OpenSettings, cx| cx.defer(settings::open));
    cx.on_action(|_: &Hide, cx| cx.hide());
    cx.on_action(|_: &HideOthers, cx| cx.hide_other_apps());
    cx.on_action(|_: &ShowAll, cx| cx.unhide_other_apps());
    cx.on_action(|_: &Quit, cx| quit(cx));
    cx.on_action(|_: &CloseWindow, cx| with_window(cx, |window| window.remove_window()));
    cx.on_action(|_: &FullScreen, cx| with_window(cx, |window| window.toggle_fullscreen()));
    cx.on_action(|_: &Minimize, cx| with_window(cx, |window| window.minimize_window()));
    cx.on_action(|_: &Zoom, cx| with_window(cx, |window| window.zoom_window()));
    cx.on_action(|_: &Documentation, cx| cx.open_url(DOCUMENTATION));
    cx.on_action(|_: &ReportIssue, cx| cx.open_url(&format!("{REPOSITORY}/issues/new")));

    // Menus show the first shortcut for each action.
    cx.bind_keys([
        KeyBinding::new("cmd-h", Hide, None),
        KeyBinding::new("alt-cmd-h", HideOthers, None),
        KeyBinding::new("cmd-q", Quit, None),
        KeyBinding::new("shift-cmd-w", CloseWindow, None),
        // On the wall, this closes the client being played.
        KeyBinding::new("cmd-w", CloseWindow, Some(settings::CONTEXT)),
        KeyBinding::new("cmd-z", Undo, None),
        KeyBinding::new("shift-cmd-z", Redo, None),
        KeyBinding::new("cmd-x", Cut, None),
        KeyBinding::new("cmd-c", Copy, None),
        KeyBinding::new("cmd-v", Paste, None),
        KeyBinding::new("cmd-a", SelectAll, None),
        KeyBinding::new("ctrl-cmd-f", FullScreen, None),
        KeyBinding::new("cmd-m", Minimize, None),
    ]);
}

/// Call this once every shortcut is bound, because menus copy them.
pub fn show(cx: &App) {
    cx.set_menus([
        Menu::new("Alembic").items([
            MenuItem::action("About Alembic", About),
            MenuItem::action("Check for Updates…", CheckForUpdates),
            MenuItem::separator(),
            MenuItem::action("Settings…", OpenSettings),
            MenuItem::action("Setup Assistant…", OpenSetup),
            MenuItem::separator(),
            MenuItem::os_submenu("Services", SystemMenuType::Services),
            MenuItem::separator(),
            MenuItem::action("Hide Alembic", Hide),
            MenuItem::action("Hide Others", HideOthers),
            MenuItem::action("Show All", ShowAll),
            MenuItem::separator(),
            MenuItem::action("Quit Alembic", Quit),
        ]),
        Menu::new("File").items([
            MenuItem::action("Launch Picked Accounts", LaunchPicked),
            MenuItem::separator(),
            MenuItem::action("Close Client…", CloseClient),
            MenuItem::action("Close Window", CloseWindow),
        ]),
        // For text fields.
        Menu::new("Edit").items([
            MenuItem::os_action("Undo", Undo, OsAction::Undo),
            MenuItem::os_action("Redo", Redo, OsAction::Redo),
            MenuItem::separator(),
            MenuItem::os_action("Cut", Cut, OsAction::Cut),
            MenuItem::os_action("Copy", Copy, OsAction::Copy),
            MenuItem::os_action("Paste", Paste, OsAction::Paste),
            MenuItem::os_action("Select All", SelectAll, OsAction::SelectAll),
        ]),
        Menu::new("View").items([
            MenuItem::action("Switch Between Wall and Client", ShowWall),
            MenuItem::action("Next Client", NextClient),
            MenuItem::action("Previous Client", PreviousClient),
            MenuItem::separator(),
            MenuItem::action("Show or Hide UI", ToggleUi),
            MenuItem::action("Show or Hide World", ToggleWorld),
            MenuItem::separator(),
            MenuItem::action("Toggle Full Screen", FullScreen),
        ]),
        // macOS lists the open windows in the menu with this name.
        Menu::new("Window").items([
            MenuItem::action("Minimize", Minimize),
            MenuItem::action("Zoom", Zoom),
        ]),
        Menu::new("Help").items([
            MenuItem::action("Alembic Documentation", Documentation),
            MenuItem::action("Report an Issue…", ReportIssue),
        ]),
    ]);
}

/// Quit through the wall, which asks first if any clients are connected.
fn quit(cx: &mut App) {
    // The window this came from is busy handling the shortcut until it's done.
    cx.defer(|cx| {
        let wall = cx
            .windows()
            .into_iter()
            .find_map(|window| window.downcast::<Wall>());
        if let Some(wall) = wall {
            let _ = wall.update(cx, |wall, window, cx| wall.request_quit(window, cx));
        } else {
            cx.quit();
        }
    });
}

/// Act on the frontmost window, once it's done handling the current event.
fn with_window(cx: &mut App, act: impl FnOnce(&mut Window) + 'static) {
    cx.defer(|cx| {
        if let Some(window) = cx.active_window() {
            let _ = window.update(cx, |_, window, _| act(window));
        }
    });
}

fn about() {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let name = NSString::from_str("Alembic");
    let version = NSString::from_str(VERSION);
    // The build number, which we don't have.
    let build = NSString::new();
    unsafe {
        let options = NSDictionary::<NSString, AnyObject>::from_slices(
            &[
                NSAboutPanelOptionApplicationName,
                NSAboutPanelOptionApplicationVersion,
                NSAboutPanelOptionVersion,
            ],
            &[name.as_ref(), version.as_ref(), build.as_ref()],
        );
        NSApplication::sharedApplication(mtm).orderFrontStandardAboutPanelWithOptions(&options);
    }
}

fn check_for_updates(cx: &mut App) {
    let window = cx.active_window().or(cx.windows().first().copied());
    let Some(window) = window else {
        return;
    };
    let releases = cx.background_executor().spawn(async { fetch_releases() });
    cx.spawn(async move |cx| {
        let update = releases.await.map(|releases| newest(releases, VERSION));
        cx.update(|cx| show_update(update, window, cx));
    })
    .detach();
}

fn show_update(update: Result<Option<Release>>, window: AnyWindowHandle, cx: &mut App) {
    let (level, message, detail, url) = match update {
        Ok(Some(release)) => (
            PromptLevel::Info,
            "An update is available",
            format!("{} is out. You have {VERSION}.", release.tag_name),
            Some(release.html_url),
        ),
        Ok(None) => (
            PromptLevel::Info,
            "Alembic is up to date",
            format!("You have {VERSION}, the latest version."),
            None,
        ),
        Err(error) => (
            PromptLevel::Warning,
            "Couldn't check for updates",
            format!("{error:#}"),
            None,
        ),
    };
    let answers: &[&str] = match url {
        Some(_) => &["View Release", "Later"],
        None => &["OK"],
    };
    let answer = window.update(cx, |_, window, cx| {
        window.prompt(level, message, Some(&detail), answers, cx)
    });
    if let (Ok(answer), Some(url)) = (answer, url) {
        cx.spawn(async move |cx| {
            if answer.await == Ok(0) {
                cx.update(|cx| cx.open_url(&url));
            }
        })
        .detach();
    }
}
