//! `Alembic --bench`: shows every client in a plain window with the real capture code, and
//! prints what that did as a line of JSON. `bench/bench.py` runs it, and measures the CPU and
//! GPU time from outside.
//!
//! WALL_BENCH_CLIENTS: how many clients to wait for. WALL_BENCH_PLAY: play the first one.
//! WALL_BENCH_SECONDS: how long to measure. WALL_BENCH_FULLSCREEN: cover the clients.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use anyhow::Result;
use futures::StreamExt;
use futures::channel::mpsc::unbounded;
use gpui::{
    App, Bounds, Context, Render, Window, WindowBounds, WindowOptions, div, prelude::*, px, rgb,
    size,
};

use crate::Event;
use crate::capture::{self, Frames, probe, surface_stats};
use crate::redraw::FrameRedraws;

/// Let shaders, clocks and clients settle before measuring.
const WARM_UP: Duration = Duration::from_secs(5);

struct Bench {
    frames: Frames,
    playing: Option<u32>,
    drawn: u64,
    redraws: FrameRedraws,
}

impl Render for Bench {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        self.drawn += 1;
        self.redraws.drawn();
        let mut pids: Vec<u32> = self.frames.lock().unwrap().keys().copied().collect();
        pids.sort();
        let view = window.viewport_size();
        // Like the launcher: one client large, or all of them in a grid.
        let tiles = pids.into_iter().filter(|pid| self.playing.is_none_or(|p| p == *pid));
        let columns = (f32::from(view.width) / 312.0).floor().max(1.0) as usize;
        let playing = self.playing.is_some();
        div().size_full().bg(rgb(0x101010)).children(tiles.enumerate().map(|(i, pid)| {
            let tile = div().absolute().bg(rgb(0));
            let tile = if playing {
                tile.left(px(0.0)).top(px(0.0)).w(px(1024.0)).h(px(768.0))
            } else {
                let (x, y) = ((i % columns) as f32 * 312.0, (i / columns) as f32 * 234.0);
                tile.left(px(x)).top(px(y)).w(px(304.0)).h(px(228.0))
            };
            tile.children(capture::tile_child(&self.frames, pid))
        }))
    }
}

fn setting(name: &str, default: u64) -> u64 {
    std::env::var(name).ok().and_then(|value| value.parse().ok()).unwrap_or(default)
}

pub fn run() -> Result<()> {
    let clients = setting("WALL_BENCH_CLIENTS", 1) as usize;
    let measured = Duration::from_secs(setting("WALL_BENCH_SECONDS", 15));
    let play = setting("WALL_BENCH_PLAY", 0) == 1;
    let fullscreen = setting("WALL_BENCH_FULLSCREEN", 0) == 1;

    let (sender, mut events) = unbounded();
    let frames = Frames::default();
    let watch = capture::start(0.0, frames.clone(), sender);

    gpui_platform::application().run(move |cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(1280.0), px(860.0)), cx);
        let options = WindowOptions {
            window_bounds: Some(if fullscreen {
                WindowBounds::Fullscreen(bounds)
            } else {
                WindowBounds::Windowed(bounds)
            }),
            inactive_frame_interval: None,
            low_power_frame_interval: None,
            thermal_frame_interval: None,
            ..Default::default()
        };
        let window = cx
            .open_window(options, |_, cx| {
                cx.new(|cx| {
                    cx.spawn(async move |this: gpui::WeakEntity<Bench>, cx| {
                        while let Some(event) = events.next().await {
                            if let Event::Failed(error) | Event::CantShow(error) = &event {
                                eprintln!("FAILED: {error}");
                                std::process::exit(1);
                            }
                            let mut only_frames = matches!(event, Event::Frame);
                            while let Ok(event) = events.try_recv() {
                                only_frames &= matches!(event, Event::Frame);
                            }
                            // Like the launcher.
                            let updated = this.update(cx, |bench, cx| {
                                if only_frames && bench.playing.is_none() {
                                    FrameRedraws::frame(bench, |bench| &mut bench.redraws, cx);
                                } else {
                                    cx.notify();
                                }
                            });
                            if updated.is_err() {
                                return;
                            }
                        }
                    })
                    .detach();
                    let redraws = FrameRedraws::default();
                    Bench { frames: frames.clone(), playing: None, drawn: 0, redraws }
                })
            })
            .expect("couldn't open a window");

        cx.spawn(async move |cx| {
            let timers = cx.background_executor().clone();
            let wait = |time| timers.timer(time);
            let deadline = Instant::now() + Duration::from_secs(30);
            while surface_stats(&frames).len() < clients {
                if Instant::now() > deadline {
                    eprintln!("FAILED: only {} clients", surface_stats(&frames).len());
                    std::process::exit(1);
                }
                wait(Duration::from_millis(100)).await;
            }
            if play {
                let first = surface_stats(&frames).into_keys().min();
                let _ = watch.send(first);
                let _ = window.update(cx, |bench, _, _| bench.playing = first);
            }
            wait(WARM_UP).await;

            let drawn = |cx: &mut gpui::AsyncApp| window.update(cx, |b, _, _| b.drawn).unwrap_or(0);
            println!("start");
            let (start, probed, drawn_before) = (Instant::now(), probe::read(), drawn(cx));
            let before: BTreeMap<_, _> = surface_stats(&frames).into_iter().collect();
            wait(measured).await;
            let seconds = start.elapsed().as_secs_f64();
            let after = probe::read();
            let [damaged, copies, presenting, checked, wrong, pending] = std::array::from_fn(|i| after[i] - probed[i]);
            let shown: Vec<_> = surface_stats(&frames)
                .into_iter()
                .map(|(pid, now)| {
                    let was = before.get(&pid).copied().unwrap_or_default();
                    serde_json::json!({
                        "pid": pid,
                        "composited_fps": (now.composited.saturating_sub(was.composited)) as f64 / seconds,
                        "unshown": now.unshown.saturating_sub(was.unshown),
                        "would_block": now.would_block.saturating_sub(was.would_block),
                        "composite_latency_ms": now.composite_latency_ms,
                    })
                })
                .collect();
            let result = serde_json::json!({
                "seconds": seconds,
                "damaged_per_s": damaged as f64 / seconds,
                "copies_per_s": copies as f64 / seconds,
                "present_ms": presenting as f64 / 1e6 / copies.max(1) as f64,
                "checked": checked,
                "wrong": wrong,
                "pending": pending,
                "ui_fps": (drawn(cx) - drawn_before) as f64 / seconds,
                "clients": shown,
            });
            println!("result {result}");
            // Once the CPU and GPU time have been read.
            let _ = std::io::stdin().read_line(&mut String::new());
            std::process::exit(0);
        })
        .detach();
    });
    Ok(())
}
