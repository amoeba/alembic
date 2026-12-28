//! The macOS menu bar, and the actions in it that aren't about a client.
//!
//! macOS greys out an item while nothing on screen handles its action, so items for
//! clients are only enabled when they'd do something.

use anyhow::{Context as _, Result};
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
use serde::Deserialize;

use crate::settings::{self, CloseWindow, OpenSettings};
use crate::text_field::{Copy, Cut, Paste, SelectAll};
use crate::{
    CloseClient, LaunchPicked, NextClient, OpenSetup, PreviousClient, ShowWall, ToggleUi,
    ToggleWorld,
};

const VERSION: &str = env!("CARGO_PKG_VERSION");
const DOCUMENTATION: &str = "https://amoeba.github.io/alembic/";
const REPOSITORY: &str = "https://github.com/amoeba/alembic";
const RELEASES: &str = "https://api.github.com/repos/amoeba/alembic/releases";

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
    cx.on_action(|_: &Quit, cx| cx.quit());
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

#[derive(Clone, Debug, Deserialize)]
struct Release {
    tag_name: String,
    html_url: String,
    draft: bool,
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

fn fetch_releases() -> Result<Vec<Release>> {
    let body = crate::http::get(RELEASES)?;
    serde_json::from_str(&body).context("GitHub sent something unexpected")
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

/// The newest release that's newer than this version.
fn newest(releases: Vec<Release>, current: &str) -> Option<Release> {
    let current = parse_version(current);
    releases
        .into_iter()
        .filter(|release| !release.draft)
        .filter(|release| parse_version(&release.tag_name) > current)
        .max_by_key(|release| parse_version(&release.tag_name))
}

/// What comes after a version's numbers. In the order that these sort in.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Stage {
    /// Such as `beta.2`, in its parts.
    Before(Vec<Part>),
    Release,
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Part {
    Number(u32),
    Text(String),
}

/// None if it isn't a version, which sorts before those that are.
fn parse_version(version: &str) -> Option<([u32; 3], Stage)> {
    let version = version.strip_prefix('v').unwrap_or(version);
    let (numbers, stage) = match version.split_once('-') {
        Some((numbers, stage)) => {
            let parts = stage.split('.').map(|part| match part.parse() {
                Ok(number) => Part::Number(number),
                Err(_) => Part::Text(part.into()),
            });
            (numbers, Stage::Before(parts.collect()))
        }
        None => (version, Stage::Release),
    };
    let mut parsed = [0; 3];
    for (i, number) in numbers.split('.').enumerate() {
        *parsed.get_mut(i)? = number.parse().ok()?;
    }
    Some((parsed, stage))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_newest_release() {
        let newest = |tags: &[&str], current| {
            let releases = tags.iter().map(|tag| Release {
                tag_name: tag.to_string(),
                html_url: String::new(),
                draft: *tag == "v9.0.0",
            });
            super::newest(releases.collect(), current).map(|release| release.tag_name)
        };
        assert_eq!(newest(&["v0.1-beta"], "0.1.0"), None);
        assert_eq!(newest(&["v0.1.0", "nightly"], "0.1.0"), None);
        assert_eq!(newest(&[], "0.1.0"), None);
        let tags = ["v9.0.0", "v0.2.0-beta", "v0.10.0", "v0.9.1"];
        assert_eq!(newest(&tags, "0.1.0").as_deref(), Some("v0.10.0"));
        assert_eq!(newest(&["v0.1.0"], "0.1.0-beta").as_deref(), Some("v0.1.0"));
        let betas = ["v0.2.0-beta.10", "v0.2.0-beta.2", "v0.2.0-beta"];
        let beta = newest(&betas, "0.2.0-beta.2");
        assert_eq!(beta.as_deref(), Some("v0.2.0-beta.10"));
    }
}
