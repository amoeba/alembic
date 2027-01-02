//! The Settings window, which has the same panes as the setup wizard.

use gpui::{
    App, Bounds, Context, Entity, FocusHandle, Render, TitlebarOptions, Window, WindowBounds,
    WindowDecorations, WindowOptions, actions, div, prelude::*, px, rgb, size,
};

use crate::platform::APP_ID;
use crate::setup::{Pane, Panes};
use crate::titlebar::{Frame, Framed};
use crate::ui::{BACKGROUND, CHOSEN, HOVER, RAISED, TEXT};

actions!(alembic, [OpenSettings, CloseWindow]);

/// The key context of the window, for its shortcuts.
pub const CONTEXT: &str = "Settings";

pub struct SettingsWindow {
    panes: Entity<Panes>,
    focus: FocusHandle,
    /// Whether the title bar is pressed, but hasn't been dragged yet.
    grabbed: bool,
}

impl Framed for SettingsWindow {
    const TITLE: &'static str = "Settings";

    fn grabbed(&mut self) -> &mut bool {
        &mut self.grabbed
    }
}

/// Open the window, or bring it to the front.
pub fn open(cx: &mut App) {
    open_at(None, cx);
}

/// Open it with this pane, or whichever it had.
pub fn open_at(pane: Option<Pane>, cx: &mut App) {
    let existing = cx
        .windows()
        .into_iter()
        .find_map(|window| window.downcast::<SettingsWindow>());
    if let Some(window) = existing {
        let _ = window.update(cx, |settings, window, cx| {
            if let Some(pane) = pane {
                settings.panes.update(cx, |panes, cx| panes.show(pane, cx));
                cx.notify();
            }
            window.activate_window();
        });
        return;
    }

    // Linux has room for our title bar and shadow, and the choice of graphics.
    let size = match cfg!(target_os = "linux") {
        true => size(px(780.0), px(680.0)),
        false => size(px(760.0), px(560.0)),
    };
    let bounds = Bounds::centered(None, size, cx);
    cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions {
                title: Some("Settings".into()),
                ..Default::default()
            }),
            // The same as the wall's.
            window_decorations: Some(WindowDecorations::Client),
            app_id: Some(APP_ID.into()),
            icon: crate::platform::window_icon(),
            ..Default::default()
        },
        |window, cx| {
            cx.new(|cx| {
                let focus = cx.focus_handle();
                focus.focus(window, cx);
                let panes = cx.new(|cx| Panes::new(pane.unwrap_or(Pane::all()[0]), false, window, cx));
                SettingsWindow {
                    panes,
                    focus,
                    grabbed: false,
                }
            })
        },
    )
    .ok();
}

impl Render for SettingsWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let frame = Frame::new(window);
        let shown = self.panes.read(cx).pane();
        let tabs = Pane::all().iter().enumerate().map(|(i, &pane)| {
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
        let content = div()
            .track_focus(&self.focus)
            .key_context(CONTEXT)
            .on_action(|_: &CloseWindow, window, _| window.remove_window())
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
            .into_any_element();
        self.framed(frame, content, window, cx)
    }
}

#[cfg(test)]
mod tests {
    use gpui::{Decorations, Modifiers, TestAppContext, Tiling, VisualTestContext, WindowHandle};

    use super::*;
    use crate::config::Config;
    use crate::{demo, platform};

    const CLOSE: &str = match cfg!(target_os = "macos") {
        true => "cmd-w",
        false => "ctrl-alt-w",
    };

    /// The app's shortcuts, with nothing open.
    fn init(configured: bool, cx: &mut TestAppContext) -> Entity<Config> {
        cx.update(|cx| {
            platform::init_menu(cx);
            crate::bind_shortcuts(cx);
            demo::config(configured).share(cx)
        })
    }

    fn open(cx: &mut TestAppContext) -> WindowHandle<SettingsWindow> {
        cx.update(super::open);
        cx.run_until_parked();
        let windows = cx.windows();
        assert_eq!(windows.len(), 1);
        windows[0].downcast().unwrap()
    }

    fn click(cx: &mut VisualTestContext, selector: &'static str) {
        let bounds = cx.debug_bounds(selector);
        let bounds = bounds.unwrap_or_else(|| panic!("{selector} isn't shown"));
        cx.simulate_click(bounds.center(), Modifiers::default());
        cx.run_until_parked();
    }

    #[gpui::test]
    fn opens_once_and_closes(cx: &mut TestAppContext) {
        init(true, cx);
        cx.update(|cx| cx.dispatch_action(&OpenSettings));
        cx.run_until_parked();
        assert_eq!(cx.windows().len(), 1);
        for _ in 0..2 {
            assert_eq!(open(cx), open(cx));
            let window = cx.windows()[0];
            cx.simulate_keystrokes(window, CLOSE);
            cx.run_until_parked();
            assert!(cx.windows().is_empty());
        }
    }

    #[gpui::test]
    fn types_and_saves(cx: &mut TestAppContext) {
        let config = init(false, cx);
        let window = open(cx);
        let cx = &mut VisualTestContext::from_window(window.into(), cx);
        // macOS has one more pane before this one.
        click(cx, if cfg!(target_os = "macos") { "pane-3" } else { "pane-2" });
        click(cx, "server-name");
        cx.simulate_input("Mine");
        cx.simulate_keystrokes("tab");
        cx.simulate_input("mine.fake");
        cx.simulate_keystrokes("enter");
        config.read_with(cx, |config, _| {
            let server = &config.settings.servers[0];
            assert_eq!((&*server.name, &*server.hostname), ("Mine", "mine.fake"));
        });

        // A field that's being typed in doesn't keep the shortcut from working.
        cx.simulate_keystrokes(CLOSE);
        cx.run_until_parked();
        assert!(cx.cx.windows().is_empty());
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn asks_before_removing_an_account(cx: &mut TestAppContext) {
        let config = init(true, cx);
        let count = |cx: &mut VisualTestContext| {
            config.read_with(cx, |config, _| config.settings.accounts.len())
        };
        let window = open(cx);
        let cx = &mut VisualTestContext::from_window(window.into(), cx);
        click(cx, "pane-3");
        let before = count(cx);
        click(cx, "remove-0");
        assert!(cx.debug_bounds("answer-Remove").is_some());
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(cx.debug_bounds("answer-Remove").is_none());
        assert_eq!(count(cx), before);

        click(cx, "remove-0");
        click(cx, "answer-Cancel");
        assert_eq!(count(cx), before);
        click(cx, "remove-0");
        click(cx, "answer-Remove");
        assert_eq!(count(cx), before - 1);
    }

    /// GNOME draws nothing around a Wayland window, so it couldn't be closed otherwise.
    #[gpui::test]
    fn has_a_title_bar_if_the_desktop_has_none(cx: &mut TestAppContext) {
        init(true, cx);
        let window = open(cx);
        let cx = &mut VisualTestContext::from_window(window.into(), cx);
        assert!(cx.debug_bounds("title-bar").is_none());
        let decorations = Decorations::Client {
            tiling: Tiling::default(),
        };
        cx.simulate_window_decorations_change(window.into(), decorations);
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        assert!(cx.debug_bounds("title-bar").is_some());
        click(cx, "close");
        assert!(cx.cx.windows().is_empty());
    }
}
