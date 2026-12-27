//! A single line of text to type in, which gpui doesn't come with.
//!
//! It has a cursor, and can select all of its text but not part of it. It doesn't
//! support input methods, so it's for things like names and addresses.

use gpui::{
    ClipboardItem, Context, EventEmitter, FocusHandle, KeyDownEvent, Render, ScrollHandle,
    SharedString, Window, actions, div, prelude::*, px, rgb,
};

use crate::ui::{ACCENT, BORDER, CHOSEN, MUTED};

// The text-editing actions, shared with the macOS menu bar (which binds them to
// its Edit menu). Defined here because text fields need them on every platform.
actions!(alembic, [Copy, Cut, Paste, SelectAll]);

/// Return was pressed.
pub struct Submitted;

pub struct TextField {
    focus: FocusHandle,
    text: String,
    /// A byte offset.
    cursor: usize,
    all_selected: bool,
    placeholder: SharedString,
    secret: bool,
    /// Keeps the cursor in sight when the text doesn't fit.
    scroll: ScrollHandle,
}

impl EventEmitter<Submitted> for TextField {}

impl TextField {
    pub fn new(placeholder: &'static str, cx: &mut Context<Self>) -> Self {
        Self {
            focus: cx.focus_handle().tab_stop(true),
            text: String::new(),
            cursor: 0,
            all_selected: false,
            placeholder: placeholder.into(),
            secret: false,
            scroll: ScrollHandle::new(),
        }
    }

    /// Show dots instead of the text, and don't let it be copied.
    pub fn secret(mut self) -> Self {
        self.secret = true;
        self
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn set_text(&mut self, text: &str, cx: &mut Context<Self>) {
        self.text = text.into();
        self.cursor = self.text.len();
        self.all_selected = false;
        cx.notify();
    }

    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
    }

    pub fn is_focused(&self, window: &Window) -> bool {
        self.focus.is_focused(window)
    }

    fn insert(&mut self, text: &str) {
        self.clear_selection();
        // Pasted text can have line breaks.
        let text: String = text.chars().filter(|c| !c.is_control()).collect();
        self.text.insert_str(self.cursor, &text);
        self.cursor += text.len();
    }

    /// Delete the text if it's selected. Returns whether it was.
    fn clear_selection(&mut self) -> bool {
        let selected = std::mem::take(&mut self.all_selected);
        if selected {
            self.text.clear();
            self.cursor = 0;
        }
        selected
    }

    fn before(&self) -> usize {
        let previous = self.text[..self.cursor].char_indices().next_back();
        previous.map_or(0, |(i, _)| i)
    }

    fn after(&self) -> usize {
        let next = self.text[self.cursor..].chars().next();
        self.cursor + next.map_or(0, char::len_utf8)
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        let modifiers = keystroke.modifiers;
        if modifiers.control || modifiers.function && keystroke.key_char.is_some() {
            return;
        }
        let to_end = modifiers.platform;
        match keystroke.key.as_str() {
            "enter" => cx.emit(Submitted),
            "tab" if modifiers.shift => window.focus_prev(cx),
            "tab" => window.focus_next(cx),
            "backspace" => {
                if !self.clear_selection() {
                    let start = if to_end { 0 } else { self.before() };
                    self.text.drain(start..self.cursor);
                    self.cursor = start;
                }
            }
            "delete" => {
                if !self.clear_selection() {
                    self.text.drain(self.cursor..self.after());
                }
            }
            key @ ("left" | "right" | "home" | "end" | "up" | "down") => {
                let selected = std::mem::take(&mut self.all_selected);
                self.cursor = match key {
                    "left" if !to_end && !selected => self.before(),
                    "right" if !to_end && !selected => self.after(),
                    "left" | "home" | "up" => 0,
                    _ => self.text.len(),
                };
            }
            _ => match &keystroke.key_char {
                Some(text) if !modifiers.platform => self.insert(text),
                // Leave shortcuts to the app.
                _ => return,
            },
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn copy(&self, cx: &mut Context<Self>) -> bool {
        let copied = self.all_selected && !self.secret;
        if copied {
            cx.write_to_clipboard(ClipboardItem::new_string(self.text.clone()));
        }
        copied
    }
}

impl Render for TextField {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let focused = self.focus.is_focused(window);
        let shown = |text: &str| -> SharedString {
            if self.secret {
                "•".repeat(text.chars().count()).into()
            } else {
                text.to_string().into()
            }
        };
        let (before, after) = self.text.split_at(self.cursor);
        let part = |text| {
            div()
                .flex_none()
                .when(self.all_selected, |part| part.bg(rgb(CHOSEN)))
                .child(shown(text))
        };
        // It takes no room, so that text doesn't move around it.
        let cursor = div()
            .debug_selector(|| "cursor".into())
            .flex_none()
            .w(px(1.0))
            .mr(px(-1.0))
            .h(px(16.0))
            .when(focused && !self.all_selected, |cursor| cursor.bg(rgb(ACCENT)));
        // The cursor is the second child.
        self.scroll.scroll_to_item(1);
        div()
            .id("field")
            .track_focus(&self.focus)
            .key_context("TextField")
            .on_key_down(cx.listener(Self::key_down))
            .on_action(cx.listener(|field, _: &SelectAll, _, cx| {
                field.all_selected = !field.text.is_empty();
                cx.notify();
            }))
            .on_action(cx.listener(|field, _: &Copy, _, cx| {
                field.copy(cx);
            }))
            .on_action(cx.listener(|field, _: &Cut, _, cx| {
                if field.copy(cx) {
                    field.clear_selection();
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|field, _: &Paste, _, cx| {
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    field.insert(&text);
                    cx.notify();
                }
            }))
            .on_click(cx.listener(|field, _, window, cx| {
                field.focus.focus(window, cx);
                field.all_selected = false;
                field.cursor = field.text.len();
                cx.notify();
            }))
            .w_full()
            .h(px(30.0))
            .px_2()
            .flex()
            .items_center()
            .overflow_hidden()
            .whitespace_nowrap()
            .rounded_md()
            .border_1()
            .border_color(rgb(if focused { ACCENT } else { BORDER }))
            .bg(rgb(0x0e0f12))
            .text_sm()
            .cursor_text()
            .child(
                div()
                    .id("text")
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .overflow_x_scroll()
                    .track_scroll(&self.scroll)
                    .child(part(before))
                    .child(cursor)
                    .child(part(after))
                    .when(self.text.is_empty(), |text| {
                        text.child(
                            div()
                                .flex_none()
                                .pl(px(2.0))
                                .text_color(rgb(MUTED))
                                .child(self.placeholder.clone()),
                        )
                    }),
            )
    }
}

#[cfg(test)]
mod tests {
    use gpui::{TestAppContext, size};

    use super::*;
    #[cfg(target_os = "macos")]
    use crate::menu;

    #[gpui::test]
    fn keeps_the_cursor_in_sight(cx: &mut TestAppContext) {
        let (_, cx) = cx.add_window_view(|window, cx| {
            let field = TextField::new("", cx);
            field.focus(window, cx);
            field
        });
        cx.simulate_resize(size(px(200.0), px(100.0)));
        let cursor = |cx: &mut gpui::VisualTestContext| {
            cx.run_until_parked();
            let bounds = cx.debug_bounds("cursor").unwrap();
            assert!(bounds.left() >= px(0.0) && bounds.right() <= px(200.0), "{bounds:?}");
            bounds.left()
        };
        let start = cursor(cx);
        cx.simulate_input(&"long ".repeat(40));
        assert!(cursor(cx) > px(150.0));
        cx.simulate_keystrokes("home");
        assert_eq!(cursor(cx), start);
        cx.simulate_keystrokes("end");
        assert!(cursor(cx) > px(150.0));
    }

    // These edits are driven by the macOS menu bar's key bindings (menu::init), which
    // don't exist on Linux yet.
    #[cfg(target_os = "macos")]
    #[gpui::test]
    fn edits_text(cx: &mut TestAppContext) {
        cx.update(menu::init);
        let (field, cx) = cx.add_window_view(|window, cx| {
            let field = TextField::new("", cx);
            field.focus(window, cx);
            field
        });
        let text = |cx: &mut gpui::VisualTestContext| field.read_with(cx, |f, _| f.text.clone());

        cx.simulate_input("aéc");
        cx.simulate_keystrokes("left backspace");
        assert_eq!(text(cx), "ac");
        cx.simulate_input("b");
        cx.simulate_keystrokes("home delete end");
        cx.simulate_input("!");
        assert_eq!(text(cx), "bc!");

        cx.simulate_keystrokes("cmd-a cmd-c cmd-x");
        assert_eq!(text(cx), "");
        cx.simulate_keystrokes("cmd-v cmd-v");
        assert_eq!(text(cx), "bc!bc!");
        cx.simulate_keystrokes("cmd-a");
        cx.simulate_input("z");
        assert_eq!(text(cx), "z");

        // A secret can be replaced, but not copied.
        field.update(cx, |field, _| field.secret = true);
        cx.simulate_keystrokes("cmd-a cmd-c cmd-x");
        assert_eq!(text(cx), "z");
        cx.simulate_keystrokes("cmd-v");
        assert_eq!(text(cx), "bc!");
    }
}
