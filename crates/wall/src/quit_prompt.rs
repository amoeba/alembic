//! Asks before quitting while clients are still connected.

use gpui::{Context, KeyDownEvent, Window, div, prelude::*, px, rgb, rgba};

use crate::Wall;
use crate::ui::{ACCENT, BAD, BORDER, HOVER, MUTED, RAISED};

/// What the user can do while the question is open.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Choice {
    Cancel,
    Quit,
    CloseAll,
}

impl Choice {
    /// The next choice, wrapping around, in the order the buttons are shown.
    fn step(self, backwards: bool) -> Self {
        let choices = [Choice::Cancel, Choice::Quit, Choice::CloseAll];
        let at = choices.iter().position(|choice| *choice == self).unwrap();
        let next = match backwards {
            true => (at + choices.len() - 1) % choices.len(),
            false => (at + 1) % choices.len(),
        };
        choices[next]
    }
}

/// The question, while it's open.
#[derive(Clone, Copy, Debug)]
pub struct Quitting {
    choice: Choice,
}

impl Wall {
    /// Quit, or ask first if there are clients connected.
    pub fn request_quit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.quitting.is_some() {
            return;
        }
        if self.open_clients().next().is_none() {
            window.remove_window();
            return;
        }
        self.view_open = false;
        self.menu = None;
        // The quit prompt takes over from a close prompt, without letting go of input
        // in between.
        self.closing = None;
        self.quitting = Some(Quitting {
            choice: Choice::Cancel,
        });
        self.input.pause(true);
        window.activate_window();
        cx.notify();
    }

    /// Whether closing the window has to be stopped while we ask.
    pub fn window_should_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.quitting.is_some() {
            return false;
        }
        if self.open_clients().next().is_none() {
            return true;
        }
        self.request_quit(window, cx);
        false
    }

    /// Stop asking, and give input back to the client played.
    pub fn stop_quitting(&mut self) {
        if self.quitting.take().is_some() {
            self.input.pause(false);
            self.look();
        }
    }

    /// Stop asking when there are no clients left to close.
    pub fn check_quitting(&mut self) {
        if self.quitting.is_some() && self.open_clients().next().is_none() {
            self.stop_quitting();
        }
    }

    fn answer_quit(&mut self, choice: Choice, cx: &mut Context<Self>) {
        if self.quitting.take().is_none() {
            return;
        }
        self.input.pause(false);
        match choice {
            Choice::Cancel => self.look(),
            Choice::Quit => cx.quit(),
            Choice::CloseAll => {
                let pids: Vec<u32> = self.open_clients().collect();
                for pid in pids {
                    self.input.close(pid);
                }
                cx.quit();
            }
        }
        cx.notify();
    }

    /// Take every key while asking.
    pub fn quitting_key_down(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        cx.stop_propagation();
        let held = event.is_held;
        // On X11, gpui doesn't say.
        #[cfg(target_os = "linux")]
        let held = held || self.input.is_repeating();
        let modifiers = event.keystroke.modifiers;
        if held || modifiers.control || modifiers.alt || modifiers.platform {
            return;
        }
        let Some(quitting) = &mut self.quitting else {
            return;
        };
        match event.keystroke.key.as_str() {
            "escape" => self.answer_quit(Choice::Cancel, cx),
            "enter" | "space" => {
                let choice = quitting.choice;
                self.answer_quit(choice, cx);
            }
            "tab" => {
                quitting.choice = quitting.choice.step(modifiers.shift);
                cx.notify();
            }
            "left" => {
                quitting.choice = quitting.choice.step(true);
                cx.notify();
            }
            "right" => {
                quitting.choice = quitting.choice.step(false);
                cx.notify();
            }
            _ => {}
        }
    }

    /// How many clients there are, and what quitting means for them.
    pub fn quitting_text(&self) -> (String, String) {
        let count = self.open_clients().count();
        let detail = match count {
            1 => "1 client is still connected.".into(),
            count => format!("{count} clients are still connected."),
        };
        ("Quit Alembic?".into(), detail)
    }

    /// The question, over everything but the title bar.
    pub fn quit_prompt(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let Quitting { choice } = *self.quitting.as_ref()?;
        let (question, detail) = self.quitting_text();
        let button = |id: &'static str, label: &'static str, chosen: bool| {
            div()
                .id(id)
                .debug_selector(move || id.into())
                .px_3()
                .py_1()
                .rounded_md()
                .border_2()
                .border_color(rgb(if chosen { ACCENT } else { BORDER }))
                .cursor_pointer()
                .hover(|button| button.bg(rgb(HOVER)))
                .child(label)
        };
        let panel = div()
            .debug_selector(|| "quit-prompt".into())
            .w(px(460.0))
            .p_4()
            .flex()
            .flex_col()
            .gap_2()
            .rounded_lg()
            .border_1()
            .border_color(rgb(BORDER))
            .bg(rgb(RAISED))
            .shadow_lg()
            .child(div().truncate().child(question))
            .child(div().text_sm().text_color(rgb(MUTED)).child(detail))
            .child(
                div()
                    .pt_2()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .text_sm()
                    .child(
                        button("cancel-quit", "Cancel", choice == Choice::Cancel).on_click(
                            cx.listener(|wall, _, _, cx| wall.answer_quit(Choice::Cancel, cx)),
                        ),
                    )
                    .child(
                        button("quit-now", "Quit Now", choice == Choice::Quit).on_click(
                            cx.listener(|wall, event: &gpui::ClickEvent, _, cx| {
                                // The rest of a double click could be meant for what was here
                                // before.
                                if event.click_count() < 2 {
                                    wall.answer_quit(Choice::Quit, cx);
                                }
                            }),
                        ),
                    )
                    .child(
                        button(
                            "close-all-clients",
                            "Close All Clients",
                            choice == Choice::CloseAll,
                        )
                        .text_color(rgb(BAD))
                        .on_click(cx.listener(
                            |wall, event: &gpui::ClickEvent, _, cx| {
                                if event.click_count() < 2 {
                                    wall.answer_quit(Choice::CloseAll, cx);
                                }
                            },
                        )),
                    ),
            );
        Some(
            div()
                .id("quit-backdrop")
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .bg(rgba(0x00000099))
                .occlude()
                .on_any_mouse_down(|_, _, cx| cx.stop_propagation())
                .child(panel),
        )
    }
}
