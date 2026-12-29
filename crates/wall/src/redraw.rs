//! Grouping the redraws that new frames ask for.
//!
//! Each client draws at moments of its own, so on the wall, redrawing for every frame
//! redraws the whole window many times as often as any tile changes.

use std::time::Duration;

use gpui::{Context, Task};

/// The least time between redraws for new frames. Idle clients draw about 10 times a
/// second, so at 20 each of their frames is still shown, at most this late, and it's a
/// whole number of a 60 Hz display's refreshes.
const INTERVAL: Duration = Duration::from_millis(50);

/// The redraws of a view that only new frames ask for.
#[derive(Default)]
pub struct FrameRedraws {
    /// Runs for `INTERVAL` after such a redraw, and again while there are frames to show.
    cooling: Option<Task<()>>,
    /// Whether a frame has come that hasn't been drawn.
    waiting: bool,
}

impl FrameRedraws {
    /// There's a new frame: redraw now if it's been long enough, or as soon as it has.
    /// `of` finds these in the view.
    pub fn frame<V: 'static>(view: &mut V, of: fn(&mut V) -> &mut Self, cx: &mut Context<V>) {
        let redraws = of(view);
        if redraws.cooling.is_some() {
            redraws.waiting = true;
            return;
        }
        cx.notify();
        redraws.cooling = Some(cx.spawn(async move |view, cx| {
            loop {
                cx.background_executor().timer(INTERVAL).await;
                let again = view.update(cx, |view, cx| {
                    let redraws = of(view);
                    let again = std::mem::take(&mut redraws.waiting);
                    if again {
                        cx.notify();
                    } else {
                        redraws.cooling = None;
                    }
                    again
                });
                if !matches!(again, Ok(true)) {
                    return;
                }
            }
        }));
    }

    /// The view is being drawn, which shows any frame there is, whatever it's drawn for.
    pub fn drawn(&mut self) {
        self.waiting = false;
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use gpui::{AppContext as _, Entity, TestAppContext};

    use super::*;

    #[derive(Default)]
    struct View(FrameRedraws);

    /// A view, and how many redraws it has asked for.
    fn view(cx: &mut TestAppContext) -> (Entity<View>, Rc<Cell<u32>>) {
        let view = cx.new(|_| View::default());
        let redraws = Rc::new(Cell::new(0));
        cx.update(|cx| {
            let redraws = redraws.clone();
            cx.observe(&view, move |_, _| redraws.set(redraws.get() + 1))
                .detach();
        });
        (view, redraws)
    }

    fn frame(view: &Entity<View>, cx: &mut TestAppContext) {
        view.update(cx, |view, cx| {
            FrameRedraws::frame(view, |view| &mut view.0, cx)
        });
        cx.run_until_parked();
    }

    fn pass(time: Duration, cx: &mut TestAppContext) {
        cx.executor().advance_clock(time);
        cx.run_until_parked();
    }

    const MS: Duration = Duration::from_millis(1);

    #[gpui::test]
    fn a_first_frame_is_drawn_straight_away(cx: &mut TestAppContext) {
        let (view, redraws) = view(cx);
        frame(&view, cx);
        assert_eq!(redraws.get(), 1);
        pass(INTERVAL * 3, cx);
        assert_eq!(redraws.get(), 1);
        frame(&view, cx);
        assert_eq!(redraws.get(), 2);
    }

    #[gpui::test]
    fn frames_soon_after_are_drawn_together(cx: &mut TestAppContext) {
        let (view, redraws) = view(cx);
        for _ in 0..5 {
            frame(&view, cx);
            pass(MS, cx);
        }
        assert_eq!(redraws.get(), 1);
        pass(INTERVAL, cx);
        assert_eq!(redraws.get(), 2);
    }

    #[gpui::test]
    fn frames_that_keep_coming_are_drawn_once_an_interval(cx: &mut TestAppContext) {
        let (view, redraws) = view(cx);
        // A second of them, at 100 a second.
        for _ in 0..100 {
            frame(&view, cx);
            pass(10 * MS, cx);
        }
        assert_eq!(redraws.get(), 21);
    }

    #[gpui::test]
    fn the_last_frame_is_drawn(cx: &mut TestAppContext) {
        let (view, redraws) = view(cx);
        frame(&view, cx);
        pass(INTERVAL - MS, cx);
        frame(&view, cx);
        assert_eq!(redraws.get(), 1);
        pass(MS, cx);
        assert_eq!(redraws.get(), 2);
    }

    #[gpui::test]
    fn a_frame_drawn_for_something_else_needs_no_redraw(cx: &mut TestAppContext) {
        let (view, redraws) = view(cx);
        frame(&view, cx);
        frame(&view, cx);
        view.update(cx, |view, _| view.0.drawn());
        pass(INTERVAL, cx);
        assert_eq!(redraws.get(), 1);
    }
}
