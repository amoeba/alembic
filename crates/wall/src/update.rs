//! Tells you when there's a newer wall. Its releases on GitHub are tagged `wall-v` and
//! the version, such as `wall-v0.2.0`.

use std::time::Duration;

use anyhow::Result;
use futures::channel::mpsc::UnboundedSender;
use gpui::{Context, FontWeight, div, prelude::*, px, rgb};
use semver::Version;
use serde::Deserialize;

use crate::ui::{BORDER, MUTED, RAISED, button, main_button};
use crate::{Event, STATUS_BAR, Wall, http};

const RELEASES: &str = "https://api.github.com/repos/amoeba/alembic/releases?per_page=100";
const TAG: &str = "wall-v";
/// How often to look, as wall can be left running for days.
const EVERY: Duration = Duration::from_secs(6 * 60 * 60);

/// A release newer than us.
#[derive(Clone, Debug, PartialEq)]
pub struct Update {
    pub version: Version,
}

impl Update {
    /// Made from the version, so we never open an address that we were sent.
    fn page(&self) -> String {
        format!(
            "https://github.com/amoeba/alembic/releases/tag/{TAG}{}",
            self.version
        )
    }
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
}

/// The newest release after `current` in GitHub's list of them.
fn newer(releases: &str, current: &Version) -> Result<Option<Update>> {
    let releases: Vec<Release> = serde_json::from_str(releases)?;
    let versions = releases
        .iter()
        .filter(|release| !release.draft && !release.prerelease)
        .filter_map(|release| Version::parse(release.tag_name.strip_prefix(TAG)?).ok());
    let newest = versions.filter(|version| version > current).max();
    Ok(newest.map(|version| Update { version }))
}

/// Look now and then, for as long as anyone is listening.
pub fn watch(events: UnboundedSender<Event>) {
    std::thread::spawn(move || {
        while !events.is_closed() {
            let found = Version::parse(env!("CARGO_PKG_VERSION"))
                .map_err(anyhow::Error::from)
                .and_then(|current| newer(&http::get(RELEASES)?, &current));
            match found {
                Ok(Some(update)) => {
                    let _ = events.unbounded_send(Event::Update(update));
                }
                Ok(None) => {}
                // Not worth bothering anyone with.
                Err(error) => eprintln!("Couldn't check for a newer version: {error:#}"),
            }
            std::thread::sleep(EVERY);
        }
    });
}

impl Wall {
    /// A note in the bottom right corner that stays until it's dismissed.
    pub fn update_toast(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let update = self.update.as_ref()?;
        if self.dismissed.as_ref() == Some(&update.version) {
            return None;
        }
        let page = update.page();
        let version = update.version.clone();
        Some(
            div()
                .debug_selector(|| "update-toast".into())
                .occlude()
                .absolute()
                .right(px(12.0))
                .bottom(px(STATUS_BAR + 12.0))
                .w(px(280.0))
                .p_3()
                .flex()
                .flex_col()
                .gap_2()
                .rounded_lg()
                .border_1()
                .border_color(rgb(BORDER))
                .bg(rgb(RAISED))
                .shadow_lg()
                .text_sm()
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("A new version is available"),
                )
                .child(div().text_xs().text_color(rgb(MUTED)).child(format!(
                    "Alembic {version} is out. You have {}.",
                    env!("CARGO_PKG_VERSION")
                )))
                .child(
                    div()
                        .flex()
                        .justify_end()
                        .gap_2()
                        .child(button("dismiss-update", "Dismiss").on_click(cx.listener(
                            move |wall, _, _, cx| {
                                wall.dismissed = Some(version.clone());
                                cx.notify();
                            },
                        )))
                        .child(
                            main_button("view-update", "View Release")
                                .on_click(move |_, _, cx| cx.open_url(&page)),
                        ),
                ),
        )
    }
}

#[cfg(test)]
mod tests {
    use gpui::{Modifiers, TestAppContext};

    use super::*;
    use crate::backend::Backend;
    use crate::capture::Frames;
    use crate::fake;
    use crate::sidebar::View;

    #[test]
    fn finds_the_newest_release_of_wall() {
        let releases = r#"[
            {"tag_name": "v9.0.0"},
            {"tag_name": "wall-v0.3.0", "draft": true},
            {"tag_name": "wall-v0.4.0", "prerelease": true},
            {"tag_name": "wall-vnext"},
            {"tag_name": "wall-v0.2.0"},
            {"tag_name": "wall-v0.10.0"}
        ]"#;
        let newest = |current| newer(releases, &Version::parse(current).unwrap()).unwrap();
        let version = Version::new(0, 10, 0);
        assert_eq!(newest("0.1.0"), Some(Update { version }));
        assert_eq!(newest("0.10.0"), None);
        assert!(newer("rate limited", &Version::new(0, 1, 0)).is_err());
    }

    #[gpui::test]
    fn the_notice_stays_until_dismissed(cx: &mut TestAppContext) {
        cx.update(|cx| fake::config(true).share(cx));
        let (wall, cx) = cx.add_window_view(|window, cx| {
            let events = futures::channel::mpsc::unbounded().1;
            Wall::new(
                View::default(),
                Backend::inert(),
                Frames::default(),
                events,
                None,
                window,
                cx,
            )
        });
        let mut tell = |event: Event| {
            wall.update(cx, |wall, cx| {
                wall.handle(event);
                cx.notify();
            });
            cx.run_until_parked();
            cx.debug_bounds("update-toast").is_some()
        };
        let update = |minor| {
            let version = Version::new(99, minor, 0);
            Event::Update(Update { version })
        };
        assert!(tell(update(0)));
        let button = cx.debug_bounds("dismiss-update").unwrap();
        cx.simulate_click(button.center(), Modifiers::default());
        cx.run_until_parked();
        assert!(cx.debug_bounds("update-toast").is_none());

        // Hearing of it again doesn't bring it back, but a newer one does.
        let mut tell = |event: Event| {
            wall.update(cx, |wall, cx| {
                wall.handle(event);
                cx.notify();
            });
            cx.run_until_parked();
            cx.debug_bounds("update-toast").is_some()
        };
        assert!(!tell(update(0)));
        assert!(tell(update(1)));
        // It would be in the way of a client being played.
        assert!(tell(Event::Appeared(1)));
        wall.update(cx, |wall, cx| {
            wall.play(Some(1));
            wall.zoom = None;
            cx.notify();
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("update-toast").is_none());
    }
}
