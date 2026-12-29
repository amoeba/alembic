//! Looks for newer releases on GitHub, for the menu on macOS and for the notice that
//! appears by itself.

use std::time::Duration;

use anyhow::{Context as _, Result};
use futures::channel::mpsc::UnboundedSender;
use gpui::{Context, FontWeight, div, prelude::*, px, rgb};
use serde::Deserialize;

use crate::ui::{BORDER, MUTED, RAISED, button, main_button};
use crate::{Event, STATUS_BAR, Wall, http};

/// Where releases are. We never open an address anywhere else that we're sent.
const PAGES: &str = "https://github.com/amoeba/alembic/releases/";
const RELEASES: &str = "https://api.github.com/repos/amoeba/alembic/releases";
/// How often to look, as wall can be left running for days.
const EVERY: Duration = Duration::from_secs(6 * 60 * 60);

#[derive(Clone, Debug, Deserialize)]
pub struct Release {
    pub tag_name: String,
    pub html_url: String,
    draft: bool,
}

impl Release {
    /// One to show or test with.
    pub fn example(tag: &str) -> Self {
        Self {
            tag_name: tag.into(),
            html_url: format!("https://github.com/amoeba/alembic/releases/tag/{tag}"),
            draft: false,
        }
    }
}

pub fn fetch_releases() -> Result<Vec<Release>> {
    let body = http::get(RELEASES)?;
    let mut releases: Vec<Release> =
        serde_json::from_str(&body).context("GitHub sent something unexpected")?;
    releases.retain(|release| release.html_url.starts_with(PAGES));
    Ok(releases)
}

/// The newest release that's newer than this version.
pub fn newest(releases: Vec<Release>, current: &str) -> Option<Release> {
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

/// Look now and then, for as long as anyone is listening.
pub fn watch(events: UnboundedSender<Event>) {
    std::thread::spawn(move || {
        while !events.is_closed() {
            match fetch_releases().map(|releases| newest(releases, env!("CARGO_PKG_VERSION"))) {
                Ok(Some(release)) => {
                    let _ = events.unbounded_send(Event::Update(release));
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
        if self.dismissed.as_ref() == Some(&update.tag_name) {
            return None;
        }
        let page = update.html_url.clone();
        let tag = update.tag_name.clone();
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
                    "{tag} is out. You have {}.",
                    env!("CARGO_PKG_VERSION")
                )))
                .child(
                    div()
                        .flex()
                        .justify_end()
                        .gap_2()
                        .child(button("dismiss-update", "Dismiss").on_click(cx.listener(
                            move |wall, _, _, cx| {
                                wall.dismissed = Some(tag.clone());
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
        let update = |minor| Event::Update(Release::example(&format!("v99.{minor}.0")));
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
