//! First-time setup, a step at a time. It can be skipped at any step, and opened again
//! from the Alembic menu.

use gpui::{
    Context, Entity, EventEmitter, FocusHandle, Render, SharedString, Window, div, prelude::*, px, rgb,
};

use crate::config::Config;
use crate::platform::SETTINGS_KEYS;
use crate::setup::{Pane, Panes};
use crate::ui::{ACCENT, BACKGROUND, BORDER, GOOD, MUTED, button, main_button};

#[derive(Clone, Copy, PartialEq)]
enum Step {
    Welcome,
    Pane(usize),
    Done,
}

/// The wizard was finished or skipped.
pub struct Closed;

pub struct Wizard {
    config: Entity<Config>,
    panes: Entity<Panes>,
    step: Step,
    focus: FocusHandle,
}

impl EventEmitter<Closed> for Wizard {}

impl Wizard {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        Self {
            config: Config::shared(cx),
            // This starts looking for the client during the welcome.
            panes: cx.new(|cx| Panes::new(Pane::all()[0], true, window, cx)),
            step: Step::Welcome,
            focus,
        }
    }

    fn go(&mut self, step: Step, window: &mut Window, cx: &mut Context<Self>) {
        self.step = step;
        if let Step::Pane(i) = step {
            self.panes
                .update(cx, |panes, cx| panes.show(Pane::all()[i], cx));
        }
        self.focus.focus(window, cx);
        cx.notify();
    }

    fn next(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let next = match self.step {
            Step::Welcome => Step::Pane(0),
            Step::Pane(i) => {
                if !self.panes.update(cx, |panes, cx| panes.leave(window, cx)) {
                    return;
                }
                if i + 1 < Pane::all().len() {
                    Step::Pane(i + 1)
                } else {
                    Step::Done
                }
            }
            Step::Done => return self.close(cx),
        };
        self.go(next, window, cx);
    }

    fn back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let previous = match self.step {
            Step::Welcome | Step::Pane(0) => Step::Welcome,
            Step::Pane(i) => Step::Pane(i - 1),
            Step::Done => Step::Pane(Pane::all().len() - 1),
        };
        self.go(previous, window, cx);
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        self.config.update(cx, |config, cx| config.finish_setup(cx));
        cx.emit(Closed);
    }

    /// What's set up, and what's still missing.
    fn summary(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let config = self.config.read(cx);
        let count = |n: usize, one: &str| match n {
            0 => (false, format!("No {one}s yet")),
            1 => (true, format!("1 {one}")),
            n => (true, format!("{n} {one}s")),
        };
        let client = match config.client() {
            Some(_) => (true, "Game client".into()),
            None => (false, "No game client yet".into()),
        };
        let recording = match (config.sources.can_record)() {
            true => (true, "Screen recording allowed".into()),
            false => (false, "Screen recording isn't allowed yet".into()),
        };
        let mut lines = vec![client];
        lines.extend(config.report.as_ref().map(|report| match report.is_good() {
            true => (true, "Game settings checked".to_string()),
            false => (false, "Some game settings need fixing".into()),
        }));
        if Pane::all().contains(&Pane::Recording) {
            lines.push(recording);
        }
        let listed = config.listed();
        lines.extend([
            count(listed.servers.len(), "server"),
            count(listed.accounts.len(), "account"),
        ]);
        div()
            .flex()
            .flex_col()
            .gap_2()
            .children(lines.into_iter().map(|(done, line)| {
                div()
                    .flex()
                    .gap_2()
                    .text_sm()
                    .child(
                        div()
                            .w(px(16.0))
                            .text_color(rgb(if done { GOOD } else { MUTED }))
                            .child(if done { "✓" } else { "–" }),
                    )
                    .child(line)
            }))
    }
}

impl Render for Wizard {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let page = |title: &'static str, text: SharedString| {
            div()
                .size_full()
                .flex()
                .flex_col()
                .justify_center()
                .gap_4()
                .child(div().text_2xl().child(title))
                .child(div().text_sm().text_color(rgb(MUTED)).child(text))
        };
        let content = match self.step {
            Step::Welcome => page(
                "Welcome to Alembic",
                "Run several Asheron's Call clients, watch them all at once, and jump into any of them. Setting up takes a minute or two: finding the game, then adding your servers and accounts.".into(),
            )
            .into_any_element(),
            Step::Pane(_) => self.panes.clone().into_any_element(),
            Step::Done => page(
                "You're all set",
                format!("You can change any of this in Settings ({SETTINGS_KEYS}). To play, pick accounts in the sidebar, then click Launch.").into(),
            )
            .child(self.summary(cx))
            .into_any_element(),
        };
        let position = match self.step {
            Step::Welcome => 0,
            Step::Pane(i) => i + 1,
            Step::Done => Pane::all().len() + 1,
        };
        let dots = (0..Pane::all().len() + 2).map(|i| {
            let color = if i == position { ACCENT } else { BORDER };
            div().size(px(6.0)).rounded_full().bg(rgb(color))
        });

        div()
            .track_focus(&self.focus)
            .size_full()
            .py_8()
            .flex()
            .justify_center()
            .bg(rgb(BACKGROUND))
            .child(
                div()
                    .w(px(620.0))
                    .h_full()
                    .flex()
                    .flex_col()
                    .gap_6()
                    .child(div().flex_1().min_h_0().child(content))
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(div().w(px(180.0)).flex().when(
                                self.step != Step::Done,
                                |left| {
                                    left.child(
                                        button("skip", "Skip Setup").on_click(
                                            cx.listener(|wizard, _, _, cx| wizard.close(cx)),
                                        ),
                                    )
                                },
                            ))
                            .child(div().flex().gap_2().children(dots))
                            .child(
                                div()
                                    .w(px(180.0))
                                    .flex()
                                    .justify_end()
                                    .gap_2()
                                    .when(self.step != Step::Welcome, |right| {
                                        right.child(button("back", "Back").on_click(cx.listener(
                                            |wizard, _, window, cx| wizard.back(window, cx),
                                        )))
                                    })
                                    .child(
                                        main_button(
                                            "next",
                                            match self.step {
                                                Step::Welcome => "Get Started",
                                                Step::Pane(_) => "Continue",
                                                Step::Done => "Done",
                                            },
                                        )
                                        .on_click(
                                            cx.listener(|wizard, _, window, cx| {
                                                wizard.next(window, cx)
                                            }),
                                        ),
                                    ),
                            ),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use futures::channel::mpsc::unbounded;
    use gpui::{Modifiers, TestAppContext, VisualTestContext};

    use super::*;
    use crate::backend::Backend;
    use crate::capture::Frames;
    use crate::sidebar::View;
    use crate::{Wall, demo, platform};

    fn click(cx: &mut VisualTestContext, selector: &'static str) {
        let bounds = cx.debug_bounds(selector);
        let bounds = bounds.unwrap_or_else(|| panic!("{selector} isn't shown"));
        cx.simulate_click(bounds.center(), Modifiers::default());
        cx.run_until_parked();
    }

    /// The app, as if for the first time.
    fn open(cx: &mut TestAppContext) -> (Entity<Wall>, Entity<Config>, &mut VisualTestContext) {
        let config = cx.update(|cx| {
            platform::init_menu(cx);
            demo::config(false).share(cx)
        });
        let (wall, cx) = cx.add_window_view(|window, cx| {
            let events = unbounded().1;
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
        cx.run_until_parked();
        (wall, config, cx)
    }

    #[gpui::test]
    fn sets_everything_up(cx: &mut TestAppContext) {
        let (wall, config, cx) = open(cx);
        wall.read_with(cx, |wall, _| assert!(wall.setup.is_some()));
        click(cx, "next");
        assert!(cx.debug_bounds("client-row-2").is_some());
        // Nothing is chosen until you continue, and then it's the best one.
        config.read_with(cx, |config, _| assert!(config.client().is_none()));
        click(cx, "next");
        config.read_with(cx, |config, _| {
            let best = match cfg!(target_os = "windows") {
                true => "Asheron's Call - /fake/ac",
                false => "Wine: /fake/ac",
            };
            assert_eq!(config.client().unwrap().name(), best);
        });

        // The game's settings.
        assert!(cx.debug_bounds("check-0").is_some());
        click(cx, "next");
        if cfg!(target_os = "macos") {
            // Past the permission to record the screen.
            click(cx, "next");
        }
        click(cx, "add-community-1");
        // Continuing adds what's been typed, but not if there's something wrong with it.
        click(cx, "server-name");
        cx.simulate_input("Mine");
        click(cx, "next");
        assert!(cx.debug_bounds("server-name").is_some());
        click(cx, "server-host");
        cx.simulate_input("mine.fake");
        click(cx, "next");
        config.read_with(cx, |config, _| {
            let servers = &config.settings.servers;
            let names: Vec<_> = servers.iter().map(|s| (&*s.name, &*s.port)).collect();
            assert_eq!(names, [("Community 2", "9000"), ("Mine", "9000")]);
        });

        // Tab and Return work too.
        click(cx, "account-server-1");
        click(cx, "username");
        cx.simulate_input("me");
        cx.simulate_keystrokes("tab");
        cx.simulate_input("pass");
        cx.simulate_keystrokes("enter");
        config.read_with(cx, |config, _| {
            let account = &config.settings.accounts[0];
            assert_eq!(account.server_index, 1);
            assert_eq!((&*account.username, &*account.password), ("me", "pass"));
            assert!(!config.settings.is_configured);
        });
        click(cx, "next");
        click(cx, "next");
        config.read_with(cx, |config, _| assert!(config.settings.is_configured));
        wall.read_with(cx, |wall, _| {
            assert!(wall.setup.is_none());
            assert_eq!(wall.accounts.len(), 1);
        });
    }

    #[gpui::test]
    fn remembers_being_skipped(cx: &mut TestAppContext) {
        let (wall, config, cx) = open(cx);
        click(cx, "skip");
        config.read_with(cx, |config, _| {
            assert!(config.settings.is_configured);
            assert!(config.client().is_none());
        });
        // It can be opened again.
        click(cx, "set-up");
        wall.read_with(cx, |wall, _| assert!(wall.setup.is_some()));
    }
}
