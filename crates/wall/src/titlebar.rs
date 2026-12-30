//! A window's frame: a title bar, a shadow, and edges to resize it by.
//!
//! Only drawn when the desktop leaves it to us, as GNOME does for every Wayland window.
//! macOS and some Linux desktops draw their own, and then the only things here that show
//! are the wall's tabs and Settings button, in the status bar.

use gpui::{
    AnyElement, Bounds, BoxShadow, Context, CursorStyle, Decorations, Div, MouseButton,
    PathBuilder, Pixels, ResizeEdge, Stateful, Tiling, Window, WindowButton, WindowButtonLayout,
    canvas, div, point, prelude::*, px, rgb, rgba,
};

use crate::pages::Page;
use crate::ui::{BORDER, CHOSEN, HOVER, RAISED, TEXT};
use crate::{Rect, Wall, settings};

const HEIGHT: f32 = 38.0;
/// The transparent margin around the window, with its shadow and the edges to drag.
const MARGIN: f32 = 10.0;
/// How far from a corner still resizes both ways.
const CORNER: f32 = 20.0;
const ROUNDING: f32 = 10.0;

/// The buttons if the desktop doesn't say which it wants.
const BUTTONS: WindowButtonLayout = WindowButtonLayout {
    left: [None; 3],
    right: [
        Some(WindowButton::Minimize),
        Some(WindowButton::Maximize),
        Some(WindowButton::Close),
    ],
};

/// What we have to draw around the window's content, and so where that goes. Everything
/// is in points from the top left of the surface, like mouse events.
#[derive(Clone, Copy)]
pub struct Frame {
    surface: (f32, f32),
    /// The edges that are against something else, or nothing if we don't draw the frame.
    tiling: Option<Tiling>,
}

impl Frame {
    pub fn new(window: &mut Window) -> Self {
        let surface = window.viewport_size();
        let tiling = match window.window_decorations() {
            Decorations::Server => None,
            Decorations::Client { tiling } => {
                // Leaves the margin out of what the desktop thinks is the window. In
                // fullscreen, gpui has to be asked again to know that there's none.
                window.set_client_inset(px(MARGIN));
                // Leave the screen to the client.
                (!window.is_fullscreen()).then_some(tiling)
            }
        };
        Self {
            surface: (surface.width.into(), surface.height.into()),
            tiling,
        }
    }

    /// Whether there's a title bar of ours.
    pub fn is_drawn(self) -> bool {
        self.tiling.is_some()
    }

    /// The visible window: the title bar and the content.
    fn window(self) -> Rect {
        let (w, h) = self.surface;
        let margin = |tiled| if tiled { 0.0 } else { MARGIN };
        let (left, top, right, bottom) = match self.tiling {
            None => (0.0, 0.0, 0.0, 0.0),
            Some(tiling) => (
                margin(tiling.left),
                margin(tiling.top),
                margin(tiling.right),
                margin(tiling.bottom),
            ),
        };
        Rect {
            x: left,
            y: top,
            w: w - left - right,
            h: h - top - bottom,
        }
    }

    /// A box over the whole visible window.
    #[cfg(target_os = "linux")]
    pub fn cover(self) -> Div {
        let corner = |tiled| if tiled { 0.0 } else { ROUNDING };
        let (left, right) = self.tiling.map_or((0.0, 0.0), |tiling| {
            (
                corner(tiling.top || tiling.left),
                corner(tiling.top || tiling.right),
            )
        });
        place(self.window())
            .rounded_tl(px(left))
            .rounded_tr(px(right))
    }

    /// Everything below the title bar.
    pub fn content(self) -> Rect {
        let window = self.window();
        let bar = if self.is_drawn() { HEIGHT } else { 0.0 };
        Rect {
            y: window.y + bar,
            h: window.h - bar,
            ..window
        }
    }

    /// The parts of the margin to resize the window by. Corners come last, to be on top.
    fn edges(self) -> Vec<(ResizeEdge, Rect)> {
        let Some(tiling) = self.tiling else {
            return Vec::new();
        };
        let (w, h) = self.surface;
        let rect = |x, y, w, h| Rect { x, y, w, h };
        let (top, left) = (!tiling.top, !tiling.left);
        let (bottom, right) = (!tiling.bottom, !tiling.right);
        let (far_x, far_y) = (w - MARGIN, h - MARGIN);
        // Corners are L-shaped, so that they stay off the window itself.
        let (corner_x, corner_y) = (w - CORNER, h - CORNER);
        [
            (top, ResizeEdge::Top, rect(0.0, 0.0, w, MARGIN)),
            (bottom, ResizeEdge::Bottom, rect(0.0, far_y, w, MARGIN)),
            (left, ResizeEdge::Left, rect(0.0, 0.0, MARGIN, h)),
            (right, ResizeEdge::Right, rect(far_x, 0.0, MARGIN, h)),
            (
                top && left,
                ResizeEdge::TopLeft,
                rect(0.0, 0.0, CORNER, MARGIN),
            ),
            (
                top && left,
                ResizeEdge::TopLeft,
                rect(0.0, 0.0, MARGIN, CORNER),
            ),
            (
                top && right,
                ResizeEdge::TopRight,
                rect(corner_x, 0.0, CORNER, MARGIN),
            ),
            (
                top && right,
                ResizeEdge::TopRight,
                rect(far_x, 0.0, MARGIN, CORNER),
            ),
            (
                bottom && left,
                ResizeEdge::BottomLeft,
                rect(0.0, far_y, CORNER, MARGIN),
            ),
            (
                bottom && left,
                ResizeEdge::BottomLeft,
                rect(0.0, corner_y, MARGIN, CORNER),
            ),
            (
                bottom && right,
                ResizeEdge::BottomRight,
                rect(corner_x, far_y, CORNER, MARGIN),
            ),
            (
                bottom && right,
                ResizeEdge::BottomRight,
                rect(far_x, corner_y, MARGIN, CORNER),
            ),
        ]
        .into_iter()
        .filter_map(|(free, edge, at)| free.then_some((edge, at)))
        .collect()
    }
}

/// A box at this place in its parent.
fn place(at: Rect) -> Div {
    div()
        .absolute()
        .left(px(at.x))
        .top(px(at.y))
        .w(px(at.w))
        .h(px(at.h))
}

fn cursor(edge: ResizeEdge) -> CursorStyle {
    match edge {
        ResizeEdge::Top | ResizeEdge::Bottom => CursorStyle::ResizeUpDown,
        ResizeEdge::Left | ResizeEdge::Right => CursorStyle::ResizeLeftRight,
        ResizeEdge::TopLeft | ResizeEdge::BottomRight => CursorStyle::ResizeUpLeftDownRight,
        ResizeEdge::TopRight | ResizeEdge::BottomLeft => CursorStyle::ResizeUpRightDownLeft,
    }
}

#[derive(Clone, Copy)]
enum Icon {
    Expose,
    Minimize,
    Maximize,
    Restore,
    Close,
}

/// Drawn rather than typed, so it doesn't depend on the fonts installed.
fn icon(icon: Icon, color: u32) -> impl IntoElement {
    const SIZE: f32 = 10.0;
    let lines: &[&[(f32, f32)]] = match icon {
        Icon::Expose => &[
            &[(0.5, 0.5), (3.5, 0.5), (3.5, 3.5), (0.5, 3.5), (0.5, 0.5)],
            &[(6.5, 0.5), (9.5, 0.5), (9.5, 3.5), (6.5, 3.5), (6.5, 0.5)],
            &[(0.5, 6.5), (3.5, 6.5), (3.5, 9.5), (0.5, 9.5), (0.5, 6.5)],
            &[(6.5, 6.5), (9.5, 6.5), (9.5, 9.5), (6.5, 9.5), (6.5, 6.5)],
        ],
        Icon::Minimize => &[&[(0.5, 5.5), (9.5, 5.5)]],
        Icon::Maximize => &[&[(0.5, 0.5), (9.5, 0.5), (9.5, 9.5), (0.5, 9.5), (0.5, 0.5)]],
        Icon::Restore => &[
            &[(0.5, 2.5), (7.5, 2.5), (7.5, 9.5), (0.5, 9.5), (0.5, 2.5)],
            &[(2.5, 0.5), (9.5, 0.5), (9.5, 7.5)],
        ],
        Icon::Close => &[&[(0.5, 0.5), (9.5, 9.5)], &[(9.5, 0.5), (0.5, 9.5)]],
    };
    draw(SIZE, lines.iter().map(|line| line.to_vec()).collect(), color)
}

/// A gear, for Settings.
fn gear(color: u32) -> impl IntoElement {
    const SIZE: f32 = 14.0;
    const TEETH: usize = 8;
    let at = |radius: f32, turn: f32| {
        let (sin, cos) = (turn * std::f32::consts::TAU).sin_cos();
        (SIZE / 2.0 + radius * cos, SIZE / 2.0 + radius * sin)
    };
    // Each tooth is narrower at its tip.
    let tooth = |i: usize| {
        [(4.7, -0.3), (6.5, -0.18), (6.5, 0.18), (4.7, 0.3)]
            .map(|(radius, turn)| at(radius, (i as f32 + turn) / TEETH as f32))
    };
    let mut outline: Vec<_> = (0..TEETH).flat_map(tooth).collect();
    outline.push(outline[0]);
    let hole = (0..=16).map(|i| at(2.0, i as f32 / 16.0)).collect();
    draw(SIZE, vec![outline, hole], color)
}

/// Lines through points in a square of this size.
fn draw(size: f32, lines: Vec<Vec<(f32, f32)>>, color: u32) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds: Bounds<Pixels>, _, window, _| {
            let at = |(x, y): (f32, f32)| bounds.origin + point(px(x), px(y));
            let mut path = PathBuilder::stroke(px(1.0));
            for line in &lines {
                path.move_to(at(line[0]));
                for to in &line[1..] {
                    path.line_to(at(*to));
                }
            }
            if let Ok(path) = path.build() {
                window.paint_path(path, rgb(color));
            }
        },
    )
    .flex_none()
    .size(px(size))
}

/// Keep a press on a control from also dragging the window by the title bar.
fn control(id: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .debug_selector(move || id.into())
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
}

impl Wall {
    /// What to show: all the clients, which is also the way back from playing one, their
    /// vitals, their chat, or where they are.
    pub fn page_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let tab = |id, label, page| {
            let current = self.playing.is_none() && self.page == page;
            control(id)
                .gap(px(6.0))
                .px_2()
                .py(px(3.0))
                .rounded_md()
                .cursor_pointer()
                .text_xs()
                .text_color(rgb(TEXT))
                .when(page == Page::Clients, |tab| tab.child(icon(Icon::Expose, TEXT)))
                .child(label)
                .map(|tab| match current {
                    true => tab.bg(rgb(CHOSEN)),
                    false => tab.hover(|tab| tab.bg(rgb(BORDER))),
                })
                .on_click(cx.listener(move |wall, _, _, cx| {
                    wall.show(page);
                    cx.notify();
                }))
        };
        div()
            .flex()
            .flex_none()
            .gap_1()
            .child(tab("expose", "All Clients", Page::Clients))
            .child(tab("vitals-tab", "Vitals", Page::Vitals))
            .child(tab("chat-tab", "Chat", Page::Chat))
            .child(tab("map-tab", "Map", Page::Map))
    }

    /// Opens Settings, which macOS has in the menu bar instead.
    pub fn settings_button(&self) -> Option<impl IntoElement + use<>> {
        // The prompts don't cover the title bar.
        let asking = self.asking();
        cfg!(not(target_os = "macos")).then(|| {
            control("settings")
                .size(px(24.0))
                .rounded_md()
                .cursor_pointer()
                .hover(|button| button.bg(rgb(BORDER)))
                .child(gear(TEXT))
                .when(!asking, |button| {
                    button.on_click(|_, _, cx| cx.defer(settings::open))
                })
        })
    }
}

/// A window whose frame we draw, if that's up to us.
pub trait Framed: Sized + 'static {
    const TITLE: &'static str;

    /// Whether the title bar is pressed, but hasn't been dragged yet.
    fn grabbed(&mut self) -> &mut bool;

    /// What the title bar has on each side, besides the window's buttons.
    fn controls(&self, _: &mut Context<Self>) -> [Option<AnyElement>; 2] {
        [None, None]
    }

    /// Close the window, as its close button does.
    fn close(&mut self, window: &mut Window, _cx: &mut Context<Self>) {
        window.remove_window();
    }

    /// Put the window's frame around its content, if that's up to us.
    fn framed(
        &self,
        frame: Frame,
        content: AnyElement,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(tiling) = frame.tiling else {
            return content;
        };
        let shadow = |blur, spread, color| {
            BoxShadow::new(px(0.0), px(0.0), rgba(color).into())
                .blur_radius(px(blur))
                .spread_radius(px(spread))
        };
        div()
            .relative()
            .size_full()
            // Dragging can leave the title bar before we hear that it moved at all.
            .on_mouse_move(
                cx.listener(|view, event: &gpui::MouseMoveEvent, window, _| {
                    if std::mem::take(view.grabbed())
                        && event.pressed_button == Some(MouseButton::Left)
                    {
                        window.start_window_move();
                    }
                }),
            )
            .child(
                place(frame.window())
                    .when(!(tiling.top || tiling.left), |w| w.rounded_tl(px(ROUNDING)))
                    .when(!(tiling.top || tiling.right), |w| {
                        w.rounded_tr(px(ROUNDING))
                    })
                    .when(!tiling.is_tiled(), |w| {
                        // The second is an outline, which takes no room from the content.
                        w.shadow(vec![
                            shadow(MARGIN * 0.8, 0.0, 0x00000080),
                            shadow(0.0, 1.0, 0x363a44ff),
                        ])
                    })
                    .bg(rgb(RAISED))
                    .child(self.title_bar(window, cx)),
            )
            .child(place(frame.content()).child(content))
            .children(frame.edges().into_iter().map(|(edge, at)| {
                place(at).cursor(cursor(edge)).on_mouse_down(
                    MouseButton::Left,
                    move |_, window, cx| {
                        cx.stop_propagation();
                        window.start_window_resize(edge);
                    },
                )
            }))
            .into_any_element()
    }

    fn title_bar(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement + use<Self> {
        let [left, right] = self.controls(cx);
        let layout = cx.button_layout().unwrap_or(BUTTONS);
        let can = window.window_controls();
        let maximized = window.is_maximized();
        let buttons = |side: [Option<WindowButton>; 3], cx: &mut Context<Self>| {
            side.into_iter()
                .flatten()
                .filter(move |button| match button {
                    WindowButton::Minimize => can.minimize,
                    WindowButton::Maximize => can.maximize,
                    WindowButton::Close => true,
                })
                .map(|button| {
                    let shape = match button {
                        WindowButton::Minimize => Icon::Minimize,
                        WindowButton::Maximize if maximized => Icon::Restore,
                        WindowButton::Maximize => Icon::Maximize,
                        WindowButton::Close => Icon::Close,
                    };
                    control(button.id())
                        .size(px(24.0))
                        .rounded_full()
                        .bg(rgb(HOVER))
                        .hover(|button| button.bg(rgb(BORDER)))
                        .child(icon(shape, TEXT))
                        .on_click(cx.listener(move |view, _, window, cx| match button {
                            WindowButton::Minimize => window.minimize_window(),
                            WindowButton::Maximize => window.zoom_window(),
                            WindowButton::Close => view.close(window, cx),
                        }))
                })
                .collect::<Vec<_>>()
        };
        // Equal sides keep the title centred.
        let side = || div().flex().flex_1().items_center().gap_2();
        div()
            .id("title-bar")
            .debug_selector(|| "title-bar".into())
            .w_full()
            .h(px(HEIGHT))
            .px_2()
            .flex()
            .items_center()
            .text_sm()
            .text_color(rgb(TEXT))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|view, _, _, _| *view.grabbed() = true),
            )
            .on_mouse_down(MouseButton::Right, |event, window, _| {
                window.show_window_menu(event.position)
            })
            .on_click(|event, window, _| {
                if event.click_count() == 2 {
                    window.zoom_window();
                }
            })
            .child(
                side()
                    .children(buttons(layout.left, cx))
                    .children(left),
            )
            .child(div().flex_none().child(Self::TITLE))
            .child(
                side()
                    .justify_end()
                    .children(right)
                    .children(buttons(layout.right, cx)),
            )
    }
}

impl Framed for Wall {
    const TITLE: &'static str = "Alembic";

    fn grabbed(&mut self) -> &mut bool {
        &mut self.grabbed
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.request_quit(window, cx);
    }

    fn controls(&self, cx: &mut Context<Self>) -> [Option<AnyElement>; 2] {
        if self.setup.is_some() {
            return [None, None];
        }
        let settings = self.settings_button();
        [
            Some(self.page_tabs(cx).into_any_element()),
            settings.map(|button| button.into_any_element()),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(tiling: Option<Tiling>) -> Frame {
        Frame {
            surface: (1000.0, 800.0),
            tiling,
        }
    }

    fn sides(at: Rect) -> [f32; 4] {
        [at.x, at.y, at.w, at.h]
    }

    #[test]
    fn leaves_room_for_what_it_draws() {
        // Someone else's frame takes nothing from us.
        assert_eq!(sides(frame(None).content()), [0.0, 0.0, 1000.0, 800.0]);
        let floating = frame(Some(Tiling::default()));
        assert_eq!(sides(floating.content()), [10.0, 48.0, 980.0, 742.0]);
        let maximized = frame(Some(Tiling::tiled()));
        assert_eq!(sides(maximized.content()), [0.0, 38.0, 1000.0, 762.0]);
    }

    #[test]
    fn resizes_only_by_free_edges() {
        assert!(frame(None).edges().is_empty());
        assert!(frame(Some(Tiling::tiled())).edges().is_empty());
        let left_half = Tiling {
            right: false,
            ..Tiling::tiled()
        };
        let edges = frame(Some(left_half)).edges();
        assert!(edges.iter().all(|(edge, _)| *edge == ResizeEdge::Right));
        assert_eq!(edges.len(), 1);

        // None of them cover the window.
        let floating = frame(Some(Tiling::default()));
        let window = floating.window();
        for (edge, at) in floating.edges() {
            let apart = at.x + at.w <= window.x
                || at.y + at.h <= window.y
                || at.x >= window.x + window.w
                || at.y >= window.y + window.h;
            assert!(apart, "{edge:?}");
        }
    }
}
