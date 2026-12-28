//! A question over a window, on Linux. gpui's own cuts off all but a few words of detail,
//! and can't be answered from the keyboard.

use gpui::{
    App, EventEmitter, FocusHandle, Focusable, KeyDownEvent, PromptButton, PromptResponse, Render,
    SharedString, Window, div, prelude::*, px, rgb, rgba,
};

use crate::titlebar::Frame;
use crate::ui::{BORDER, MUTED, RAISED, TEXT, button};

struct Prompt {
    message: SharedString,
    detail: Option<SharedString>,
    answers: Vec<PromptButton>,
    focus: FocusHandle,
}

impl EventEmitter<PromptResponse> for Prompt {}

impl Focusable for Prompt {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

/// Ask with these from now on.
pub fn init(cx: &mut App) {
    cx.set_prompt_builder(|_, message, detail, answers, handle, window, cx| {
        let prompt = cx.new(|cx| Prompt {
            message: message.to_string().into(),
            detail: detail.map(|detail| detail.to_string().into()),
            answers: answers.to_vec(),
            focus: cx.focus_handle(),
        });
        handle.with_view(prompt, window, cx)
    });
}

impl Render for Prompt {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let answers = self.answers.iter().enumerate().map(|(i, answer)| {
            let label = answer.label().clone();
            button(format!("answer-{label}"), label)
                .on_click(cx.listener(move |_, _, _, cx| cx.emit(PromptResponse(i))))
        });
        let content = div()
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
            .text_color(rgb(TEXT))
            .child(div().child(self.message.clone()))
            .children(self.detail.clone().map(|detail| {
                div().text_sm().text_color(rgb(MUTED)).child(detail)
            }))
            .child(div().pt_2().flex().justify_end().gap_2().children(answers));
        div()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|prompt, event: &KeyDownEvent, _, cx| {
                let cancel = prompt.answers.iter().position(PromptButton::is_cancel);
                if event.keystroke.key == "escape"
                    && let Some(cancel) = cancel
                {
                    cx.emit(PromptResponse(cancel));
                }
            }))
            .size_full()
            // Nothing under it can be clicked.
            .occlude()
            .child(
                // Leave the shadow around the window alone.
                Frame::new(window)
                    .cover()
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(rgba(0x000000a0))
                    .child(content),
            )
    }
}
