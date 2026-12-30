//! Asks before closing a client.

use gpui::{Context, KeyDownEvent, div, prelude::*, px, rgb, rgba};
use libalembic::characters::Screen;

use crate::Wall;
use crate::ui::{ACCENT, BAD, BORDER, HOVER, MUTED, RAISED};

/// The question, while it's open.
pub struct Closing {
    pid: u32,
    /// Whether Return closes it, rather than cancelling.
    chosen: bool,
}

impl Wall {
    /// Ask whether to close a client. Until that's answered, it gets no input.
    pub fn ask_to_close(&mut self, pid: u32, cx: &mut Context<Self>) {
        if self.closing.is_some() || self.quitting.is_some() || !self.is_open(pid) {
            return;
        }
        self.view_open = false;
        self.menu = None;
        self.closing = Some(Closing { pid, chosen: false });
        self.input.pause(true);
        cx.notify();
    }

    fn is_open(&self, pid: u32) -> bool {
        self.clients.get(&pid).is_some_and(|client| client.open)
    }

    /// Stop asking, and give input back to the client played.
    pub fn stop_asking(&mut self) {
        if self.closing.take().is_some() && self.quitting.is_none() {
            self.input.pause(false);
            self.look();
        }
    }

    /// Stop asking about a client that has gone.
    pub fn check_closing(&mut self) {
        let pid = self.closing.as_ref().map(|closing| closing.pid);
        if pid.is_some_and(|pid| !self.is_open(pid)) {
            self.stop_asking();
        }
    }

    fn answer(&mut self, close: bool, cx: &mut Context<Self>) {
        let pid = self.closing.as_ref().map(|closing| closing.pid);
        self.stop_asking();
        if close && let Some(pid) = pid {
            self.input.close(pid);
        }
        cx.notify();
    }

    /// Take every key while asking.
    pub fn closing_key_down(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        cx.stop_propagation();
        let held = event.is_held;
        // On X11, gpui doesn't say.
        #[cfg(target_os = "linux")]
        let held = held || self.input.is_repeating();
        let modifiers = event.keystroke.modifiers;
        if held || modifiers.control || modifiers.alt || modifiers.platform {
            return;
        }
        let Some(closing) = &mut self.closing else {
            return;
        };
        match event.keystroke.key.as_str() {
            "escape" => self.answer(false, cx),
            "enter" | "space" => {
                let close = closing.chosen;
                self.answer(close, cx);
            }
            "tab" | "left" | "right" => {
                closing.chosen = !closing.chosen;
                cx.notify();
            }
            _ => {}
        }
    }

    /// Whose client it is, and what would be interrupted.
    pub fn closing_text(&self, pid: u32) -> (String, String) {
        let client = self.clients.get(&pid);
        let account = client.and_then(|client| client.account.as_ref());
        let name = account.map_or_else(|| format!("Client {pid}"), |key| key.username.clone());
        let state = client.and_then(|client| client.state.as_ref());
        let screen = state.map(|state| state.screen);
        // Either can know before the other. Neither may ever, without Alembic's DLL in a
        // version of the game that the relay can't read.
        let in_world = if screen == Some(Screen::World)
            || client.is_some_and(|client| client.status.is_some())
        {
            Some(true)
        } else {
            (screen == Some(Screen::Login)).then_some(false)
        };
        let character = state.and_then(|state| state.selected());
        let character = character.map(|character| character.name.as_str());
        let detail = match (character, in_world) {
            (Some(character), Some(true)) => format!("{character} is in the world."),
            (None, Some(true)) => "Its character is in the world.".into(),
            (Some(character), Some(false)) => format!("{character} isn't in the world."),
            (None, Some(false)) => "No character is in the world.".into(),
            (Some(character), None) => format!("{character} may be in the world."),
            (None, None) => "A character may be in the world.".into(),
        };
        (format!("Close {name}?"), detail)
    }

    /// The question, over everything but the title bar.
    pub fn close_prompt(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let Closing { pid, chosen } = *self.closing.as_ref()?;
        let (question, detail) = self.closing_text(pid);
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
            .debug_selector(|| "close-prompt".into())
            .w(px(380.0))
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
            .child(
                div()
                    .truncate()
                    .text_sm()
                    .text_color(rgb(MUTED))
                    .child(detail),
            )
            .child(
                div()
                    .pt_2()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .text_sm()
                    .child(
                        button("cancel-close", "Cancel", !chosen)
                            .on_click(cx.listener(|wall, _, _, cx| wall.answer(false, cx))),
                    )
                    .child(
                        button("confirm-close", "Close Client", chosen)
                            .text_color(rgb(BAD))
                            .on_click(cx.listener(|wall, event: &gpui::ClickEvent, _, cx| {
                                // The rest of a double click could be meant for what was here
                                // before.
                                if event.click_count() < 2 {
                                    wall.answer(true, cx);
                                }
                            })),
                    ),
            );
        Some(
            div()
                .id("close-backdrop")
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
