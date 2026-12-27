//! The Settings window, which has the same panes as the setup wizard.

use gpui::{
    App, Bounds, Context, Entity, FocusHandle, Render, TitlebarOptions, Window, WindowBounds,
    WindowOptions, div, prelude::*, px, rgb, size,
};

use crate::setup::{Pane, Panes};
use crate::ui::{BACKGROUND, CHOSEN, HOVER, RAISED, TEXT};

/// The key context of the window, for its shortcuts.
pub const CONTEXT: &str = "Settings";

pub struct SettingsWindow {
    panes: Entity<Panes>,
    focus: FocusHandle,
}

/// Open the window, or bring it to the front.
pub fn open(cx: &mut App) {
    let existing = cx
        .windows()
        .into_iter()
        .find_map(|window| window.downcast::<SettingsWindow>());
    if let Some(window) = existing {
        let _ = window.update(cx, |_, window, _| window.activate_window());
        return;
    }

    let bounds = Bounds::centered(None, size(px(760.0), px(560.0)), cx);
    cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions {
                title: Some("Settings".into()),
                ..Default::default()
            }),
            ..Default::default()
        },
        |window, cx| {
            cx.new(|cx| {
                let focus = cx.focus_handle();
                focus.focus(window, cx);
                let panes = cx.new(|cx| Panes::new(Pane::ALL[0], false, window, cx));
                SettingsWindow { panes, focus }
            })
        },
    )
    .ok();
}

impl Render for SettingsWindow {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let shown = self.panes.read(cx).pane();
        let tabs = Pane::ALL.into_iter().enumerate().map(|(i, pane)| {
            div()
                .id(("pane", i))
                .debug_selector(|| format!("pane-{i}"))
                .px_2()
                .py_1()
                .rounded_md()
                .cursor_pointer()
                .text_sm()
                .when(pane == shown, |tab| tab.bg(rgb(CHOSEN)))
                .when(pane != shown, |tab| tab.hover(|tab| tab.bg(rgb(HOVER))))
                .child(pane.title())
                .on_click(cx.listener(move |settings, _, _, cx| {
                    settings.panes.update(cx, |panes, cx| panes.show(pane, cx));
                    cx.notify();
                }))
        });
        div()
            .track_focus(&self.focus)
            .key_context(CONTEXT)
            .size_full()
            .flex()
            .bg(rgb(BACKGROUND))
            .text_color(rgb(TEXT))
            .child(
                div()
                    .flex_none()
                    .w(px(170.0))
                    .h_full()
                    .p_3()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .bg(rgb(RAISED))
                    .children(tabs),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .p_6()
                    .child(self.panes.clone()),
            )
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use gpui::TestAppContext;

    use crate::fake;
    use crate::menu::{self, OpenSettings};

    #[gpui::test]
    fn opens_once_and_closes(cx: &mut TestAppContext) {
        cx.update(menu::init);
        cx.update(|cx| fake::config(true).share(cx));
        for _ in 0..2 {
            cx.update(|cx| cx.dispatch_action(&OpenSettings));
            cx.run_until_parked();
            assert_eq!(cx.windows().len(), 1);
        }
        let window = cx.windows()[0];
        cx.simulate_keystrokes(window, "cmd-w");
        cx.run_until_parked();
        assert!(cx.windows().is_empty());
    }
}
