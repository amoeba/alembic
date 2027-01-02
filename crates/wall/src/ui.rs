//! Colours and controls that more than one window uses.

use gpui::{
    AnyView, App, Context, Div, ElementId, Render, SharedString, Stateful, Window, div, prelude::*, px, rgb,
};

pub const TEXT: u32 = 0xe6e8ec;
pub const MUTED: u32 = 0x8b919c;
pub const BACKGROUND: u32 = 0x16181c;
pub const RAISED: u32 = 0x1f2228;
pub const BORDER: u32 = 0x363a44;
pub const HOVER: u32 = 0x2a2d35;
pub const CHOSEN: u32 = 0x2f4a7a;
pub const ACCENT: u32 = 0x3b6fd4;
pub const GOOD: u32 = 0x4fb477;
pub const WARNING: u32 = 0xd9a441;
pub const BAD: u32 = 0xff7b72;

/// One of a few choices, side by side.
pub fn pill(id: (&'static str, usize), chosen: bool) -> Stateful<Div> {
    div()
        .id(id)
        .debug_selector(|| format!("{}-{}", id.0, id.1))
        .flex_none()
        .px(px(6.0))
        .py(px(3.0))
        .rounded_md()
        .cursor_pointer()
        .text_xs()
        .when(chosen, |pill| pill.bg(rgb(CHOSEN)))
        .when(!chosen, |pill| {
            pill.text_color(rgb(MUTED))
                .hover(|pill| pill.bg(rgb(HOVER)))
        })
}

pub fn button(id: impl Into<SharedString>, label: impl Into<SharedString>) -> Stateful<Div> {
    colored_button(id.into(), label.into(), HOVER, BORDER)
}

/// The button for what you most likely want to do next.
pub fn main_button(id: impl Into<SharedString>, label: impl Into<SharedString>) -> Stateful<Div> {
    colored_button(id.into(), label.into(), ACCENT, 0x4a7ee3)
}

fn colored_button(id: SharedString, label: SharedString, color: u32, hover: u32) -> Stateful<Div> {
    div()
        .id(ElementId::Name(id.clone()))
        .debug_selector(move || id.to_string())
        .flex_none()
        .px_3()
        .py_1()
        .rounded_md()
        .cursor_pointer()
        .text_sm()
        .bg(rgb(color))
        // gpui panics if this is set again.
        .hover(move |button| button.bg(rgb(hover)))
        .child(label)
}

struct Tooltip(SharedString);

impl Render for Tooltip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            // Clear of the pointer.
            .ml_2()
            .px_2()
            .py_1()
            .rounded_md()
            .border_1()
            .border_color(rgb(BORDER))
            .bg(rgb(RAISED))
            .shadow_lg()
            // Long tips wrap instead of running off the window.
            .max_w(px(420.0))
            .text_xs()
            .text_color(rgb(TEXT))
            .child(self.0.clone())
    }
}

/// What to say when the pointer rests on something, for `tooltip`.
pub fn tooltip(text: impl Into<SharedString>) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let text = text.into();
    move |_, cx| cx.new(|_| Tooltip(text.clone())).into()
}
