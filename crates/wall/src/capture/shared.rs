//! What the Linux and Windows capture backends share: finding clients and running a
//! worker for each, and the GPU pass that turns a window's picture into a tile.
//!
//! Each backend gets a client's window onto the GPU in its own way. It provides:
//! - `Engine::new() -> Result<Engine>`: a GPU device for every client's surfaces.
//! - `Window`: identifies a client's window.
//! - `find_windows() -> Result<Vec<(u32, Window)>, String>`: the clients' windows by PID.
//! - `client_size(window, title_bar) -> Option<(f64, f64)>`: the client area's size.
//! - `capture_loop(..)`: captures one client until it's told to stop.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::time::{Duration, Instant};

use futures::channel::mpsc::UnboundedSender;
use gpui::prelude::*;
use xgpui_gpu_interop::{EngineSurface, Unsupported, wgpu};

use super::native::{Engine, Window, capture_loop, client_size, find_windows};
use crate::Event;

/// How often to rescan for new, closed and resized client windows.
const SCAN_INTERVAL: Duration = Duration::from_secs(1);

/// A captured client tile: its client-area size (for layout) and, once capture
/// is running, the interop surface the UI paints plus when it last presented.
pub struct Captured {
    /// Size of the client area, in the client's own pixels.
    pub size: (f64, f64),
    /// The interop surface to composite, replaced when the window resizes.
    pub(super) surface: Option<EngineSurface>,
    /// `now()` seconds of the most recent present, shared with the capture thread.
    last_frame: Arc<AtomicU64>,
}

impl Captured {
    /// A blank tile of a given size, with no capture surface yet.
    pub(crate) fn blank(size: (f64, f64)) -> Self {
        Self { size, surface: None, last_frame: Arc::new(AtomicU64::new(0)) }
    }
}

/// The latest tile of each client, by Windows PID.
pub type Frames = Arc<Mutex<HashMap<u32, Captured>>>;

/// Seconds on a monotonic clock, matching the shape of the macOS host clock.
pub fn now() -> f64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_secs_f64()
}

/// When a client's latest frame was presented, in `now()` seconds, if any.
pub fn frame_time(frames: &Frames, pid: u32) -> Option<f64> {
    let frames = frames.lock().unwrap();
    let bits = frames.get(&pid)?.last_frame.load(Ordering::Relaxed);
    (bits != 0).then(|| f64::from_bits(bits))
}

/// What the interop crate counted for each client's current surface.
#[cfg(all(feature = "bench", target_os = "linux"))]
pub fn surface_stats(frames: &Frames) -> HashMap<u32, xgpui_gpu_interop::SurfaceStats> {
    let frames = frames.lock().unwrap();
    let shown = frames.iter().filter_map(|(pid, c)| Some((*pid, c.surface.as_ref()?.stats())));
    shown.collect()
}

/// The element that paints a client's latest frame via the interop surface, or
/// `None` for a blank tile.
pub fn tile_child(frames: &Frames, pid: u32) -> Option<gpui::AnyElement> {
    let surface = frames.lock().unwrap().get(&pid)?.surface.clone()?;
    Some(
        gpui::canvas(
            move |_bounds, _window, _cx| {},
            move |bounds, _prepaint, window, cx| {
                surface.paint(window, cx, bounds, gpui::Corners::default());
            },
        )
        .size_full()
        .into_any_element(),
    )
}

/// Why no client can be captured on this system. Unlike other errors, it won't go away.
#[derive(Debug)]
#[cfg_attr(target_os = "windows", allow(dead_code))]
pub(super) struct CantCapture(pub(super) &'static str);

impl std::fmt::Display for CantCapture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for CantCapture {}

/// One client's capture, owned by the scan thread. The worker thread does the
/// X/GPU work; these let the scan thread retarget and stop it.
struct Capture {
    window: Window,
    stop: Arc<AtomicBool>,
    /// Desired `(size, playing)`; the worker recreates its surface when it changes.
    wanted: Arc<Mutex<((f64, f64), bool)>>,
    join: Option<std::thread::JoinHandle<()>>,
}

impl Capture {
    fn stop(mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

/// Where a worker puts its client's picture.
pub(super) struct Tile {
    frames: Frames,
    pub(super) pid: u32,
    last_frame: Arc<AtomicU64>,
    events: UnboundedSender<Event>,
}

impl Tile {
    /// Have the UI draw the surface's new frame, which it doesn't by itself.
    pub(super) fn presented(&self) {
        self.last_frame.store(now().to_bits(), Ordering::Relaxed);
        let _ = self.events.unbounded_send(Event::Frame);
    }

    /// Show this surface from now on, which already has a frame in it. The client's size
    /// changes with it if that's known.
    pub(super) fn show(&self, surface: &EngineSurface, size: Option<(f64, f64)>) {
        if let Some(captured) = self.frames.lock().unwrap().get_mut(&self.pid) {
            captured.surface = Some(surface.clone());
            captured.size = size.unwrap_or(captured.size);
        }
        let _ = self.events.unbounded_send(Event::Frame);
    }
}

/// Start capturing every client window. Send the PID being played, or None for
/// the wall, to the returned channel.
pub fn start(
    title_bar: f64,
    frames: Frames,
    events: UnboundedSender<Event>,
) -> mpsc::Sender<Option<u32>> {
    let (sender, playing_changes) = mpsc::channel::<Option<u32>>();
    std::thread::spawn(move || {
        let engine = match Engine::new() {
            Ok(engine) => engine,
            Err(error) => {
                let _ = events
                    .unbounded_send(Event::CantShow(format!("GPU capture unavailable: {error:#}")));
                // Keep draining so the UI's sends don't error.
                while playing_changes.recv().is_ok() {}
                return;
            }
        };

        let mut captures: HashMap<u32, Capture> = HashMap::new();
        let mut playing: Option<u32> = None;
        let mut failed: Option<String> = None;
        // Whether we've said that the UI can't show what we capture.
        let unsupported = Arc::new(AtomicBool::new(false));

        loop {
            match find_windows() {
                Ok(found) => {
                    if let Some(error) = failed.take() {
                        let _ = events.unbounded_send(Event::Recovered(error));
                    }
                    // Drop captures whose window closed or whose worker died.
                    let gone: Vec<u32> = captures
                        .iter()
                        .filter(|(pid, c)| {
                            let open = found.iter().any(|(p, w)| p == *pid && *w == c.window);
                            !open || c.join.as_ref().is_none_or(|j| j.is_finished())
                        })
                        .map(|(pid, _)| *pid)
                        .collect();
                    for pid in gone {
                        if let Some(capture) = captures.remove(&pid) {
                            capture.stop();
                        }
                        frames.lock().unwrap().remove(&pid);
                    }

                    for (pid, window) in found {
                        // Clients in different Wine prefixes can have the same PID.
                        // Stick to the first, as everything else goes by PID.
                        if captures.get(&pid).is_some_and(|c| c.window != window) {
                            continue;
                        }
                        let size = match client_size(window, title_bar) {
                            Some(size) => size,
                            None => continue,
                        };
                        {
                            let mut frames = frames.lock().unwrap();
                            match frames.get_mut(&pid) {
                                Some(captured) => captured.size = size,
                                None => {
                                    frames.insert(pid, Captured::blank(size));
                                }
                            }
                        }
                        let wanted = (size, playing == Some(pid));
                        match captures.get(&pid) {
                            Some(capture) => *capture.wanted.lock().unwrap() = wanted,
                            None => {
                                let capture = open(
                                    &engine,
                                    pid,
                                    window,
                                    wanted,
                                    &frames,
                                    &events,
                                    &unsupported,
                                );
                                captures.insert(pid, capture);
                            }
                        }
                    }
                }
                Err(error) => {
                    if failed.as_ref() != Some(&error) {
                        failed = Some(error.clone());
                        let _ = events.unbounded_send(Event::Failed(error));
                    }
                }
            }

            // Switch the played client straight away, without waiting for a scan.
            match playing_changes.recv_timeout(SCAN_INTERVAL) {
                Ok(new) => {
                    playing = playing_changes.try_iter().last().unwrap_or(new);
                    for (pid, capture) in &captures {
                        capture.wanted.lock().unwrap().1 = playing == Some(*pid);
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    for (_, capture) in captures.drain() {
                        capture.stop();
                    }
                    return;
                }
            }
        }
    });
    sender
}

/// Spawn a worker that captures `window` into an interop surface until stopped.
fn open(
    engine: &Engine,
    pid: u32,
    window: Window,
    wanted: ((f64, f64), bool),
    frames: &Frames,
    events: &UnboundedSender<Event>,
    unsupported: &Arc<AtomicBool>,
) -> Capture {
    let stop = Arc::new(AtomicBool::new(false));
    let wanted = Arc::new(Mutex::new(wanted));
    let last_frame = frames
        .lock()
        .unwrap()
        .get(&pid)
        .map(|c| c.last_frame.clone())
        .unwrap_or_else(|| Arc::new(AtomicU64::new(0)));

    let join = std::thread::spawn({
        let (engine, frames) = (engine.clone(), frames.clone());
        let (stop, wanted) = (stop.clone(), wanted.clone());
        let tile = Tile {
            frames: frames.clone(),
            pid,
            last_frame,
            events: events.clone(),
        };
        let (events, unsupported) = (events.clone(), unsupported.clone());
        move || {
            if let Err(error) =
                capture_loop(&engine, window, &tile, &stop, &wanted)
            {
                // Windows close all the time; don't alarm the user, just log. The
                // scan thread drops this capture once the window is gone.
                eprintln!("capture for pid {pid} ended: {error:#}");
                // This one won't go away, and is the same for every client.
                let permanent = error.is::<Unsupported>() || error.is::<CantCapture>();
                if permanent && !unsupported.swap(true, Ordering::Relaxed) {
                    let error = format!("Can't show clients: {error:#}");
                    let _ = events.unbounded_send(Event::CantShow(error));
                }
            }
            if let Some(captured) = frames.lock().unwrap().get_mut(&pid) {
                captured.surface = None;
            }
        }
    });

    Capture { window, stop, wanted, join: Some(join) }
}

/// Keeps captures to `MAX_FPS`.
pub(super) struct Pace {
    /// When the next frame is due.
    due: Instant,
}

impl Pace {
    const INTERVAL: Duration = Duration::from_nanos(1_000_000_000 / super::MAX_FPS as u64);

    pub(super) fn new(now: Instant) -> Self {
        Self { due: now }
    }

    /// How long to wait after a frame, before the next.
    ///
    /// Frames are due at even times, however late the last one was. If we counted from
    /// the last one instead, we'd keep just missing the refreshes of a 60 Hz display.
    pub(super) fn wait(&mut self, now: Instant) -> Duration {
        self.due += Self::INTERVAL;
        // Don't rush to make up for a long pause.
        if self.due + Self::INTERVAL < now {
            self.due = now;
        }
        self.due.saturating_duration_since(now)
    }
}

/// The most samples to average per output pixel, along each axis.
const MAX_TAPS: u32 = 8;

/// The part of the source to copy, laid out like the shader's `Crop`.
#[derive(Debug, PartialEq)]
pub(super) struct Crop {
    /// Top-left corner and size, as fractions of the source.
    origin: [f32; 2],
    size: [f32; 2],
    /// Samples to average per output pixel; 1 unless scaling down.
    taps: [u32; 2],
}

impl Crop {
    /// Crop to the `size` at `origin` in the pixmap, clamped to the pixmap, for
    /// output to a `slot`. All in pixels.
    pub(super) fn new(pixmap: (u32, u32), origin: (i32, i32), size: (u32, u32), slot: (u32, u32)) -> Self {
        // Start, length and taps along one axis, always at least a pixel long.
        let axis = |pixmap: u32, origin: i32, size: u32, slot: u32| {
            let start = (origin as i64).clamp(0, pixmap as i64 - 1);
            let end = (origin as i64 + size as i64).clamp(start + 1, pixmap as i64);
            let length = (end - start) as u32;
            // A linear sample already covers two pixels, so rounding is enough.
            let taps = ((length as f64 / slot as f64).round() as u32).clamp(1, MAX_TAPS);
            (start as f32 / pixmap as f32, length as f32 / pixmap as f32, taps)
        };
        let x = axis(pixmap.0, origin.0, size.0, slot.0);
        let y = axis(pixmap.1, origin.1, size.1, slot.1);
        Self { origin: [x.0, y.0], size: [x.1, y.1], taps: [x.2, y.2] }
    }

    pub(super) fn upload(&self, device: &wgpu::Device, queue: &wgpu::Queue) -> wgpu::Buffer {
        let floats = self.origin.iter().chain(&self.size).flat_map(|f| f.to_ne_bytes());
        let bytes: Vec<u8> = floats.chain(self.taps.iter().flat_map(|n| n.to_ne_bytes())).collect();
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("wall-crop"),
            size: bytes.len() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        queue.write_buffer(&buffer, 0, &bytes);
        buffer
    }
}

/// A compute pipeline that samples the window's content in the imported texture
/// into the interop slot, averaging when scaling native size down to the tile (or
/// 1:1 when played).
pub(super) struct CopyPipeline {
    pipeline: wgpu::ComputePipeline,
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
}

impl CopyPipeline {
    pub(super) fn new(device: &wgpu::Device) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("wall-copy"),
            source: wgpu::ShaderSource::Wgsl(
                r#"
                @group(0) @binding(0) var src: texture_2d<f32>;
                @group(0) @binding(1) var samp: sampler;
                @group(0) @binding(2) var dst: texture_storage_2d<rgba16float, write>;
                struct Crop { origin: vec2<f32>, size: vec2<f32>, taps: vec2<u32> }
                @group(0) @binding(3) var<uniform> crop: Crop;
                @compute @workgroup_size(8, 8)
                fn main(@builtin(global_invocation_id) id: vec3<u32>) {
                    let dim = textureDimensions(dst);
                    if (id.x >= dim.x || id.y >= dim.y) { return; }
                    // Stay half a texel inside, so filtering can't blend in the frame.
                    let inset = 0.5 / vec2<f32>(textureDimensions(src));
                    let lo = crop.origin + inset;
                    let hi = crop.origin + crop.size - inset;
                    // Spread the taps over the output pixel; one tap is its centre.
                    var sum = vec4<f32>(0.0);
                    for (var y = 0u; y < crop.taps.y; y++) {
                        for (var x = 0u; x < crop.taps.x; x++) {
                            let tap = (vec2<f32>(vec2<u32>(x, y)) + 0.5) / vec2<f32>(crop.taps);
                            let at = (vec2<f32>(id.xy) + tap) / vec2<f32>(dim);
                            let uv = clamp(crop.origin + at * crop.size, lo, hi);
                            sum += textureSampleLevel(src, samp, uv, 0.0);
                        }
                    }
                    let c = sum / f32(crop.taps.x * crop.taps.y);
                    // The slot is in Display P3, whose primaries are further out.
                    let p3 = vec3<f32>(
                        dot(c.rgb, vec3<f32>(0.8224621, 0.1775380, 0.0)),
                        dot(c.rgb, vec3<f32>(0.0331942, 0.9668058, 0.0)),
                        dot(c.rgb, vec3<f32>(0.0170826, 0.0723974, 0.9105199)),
                    );
                    textureStore(dst, vec2<i32>(id.xy), vec4<f32>(p3, c.a));
                }
                "#
                .into(),
            ),
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("wall-copy"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::StorageTexture {
                        access: wgpu::StorageTextureAccess::WriteOnly,
                        format: wgpu::TextureFormat::Rgba16Float,
                        view_dimension: wgpu::TextureViewDimension::D2,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("wall-copy"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("wall-copy"),
            layout: Some(&pipeline_layout),
            module: &shader,
            entry_point: Some("main"),
            compilation_options: Default::default(),
            cache: None,
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("wall-copy"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        Self { pipeline, layout, sampler }
    }

    pub(super) fn encode(
        &self,
        device: &wgpu::Device,
        src_view: &wgpu::TextureView,
        crop: &wgpu::Buffer,
        dst: &wgpu::Texture,
        (w, h): (u32, u32),
    ) -> wgpu::CommandBuffer {
        let dst_view = dst.create_view(&Default::default());
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("wall-copy"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(src_view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(&dst_view),
                },
                wgpu::BindGroupEntry { binding: 3, resource: crop.as_entire_binding() },
            ],
        });
        let mut encoder = device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_compute_pass(&Default::default());
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &bind, &[]);
            pass.dispatch_workgroups(w.div_ceil(8), h.div_ceil(8), 1);
        }
        encoder.finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crops_to_the_content_inside_a_frame() {
        let crop = Crop::new((1124, 942), (50, 87), (1024, 768), (1024, 768));
        assert_eq!(crop.origin, [50.0 / 1124.0, 87.0 / 942.0]);
        assert_eq!(crop.size, [1024.0 / 1124.0, 768.0 / 942.0]);
        assert_eq!(crop.taps, [1, 1]);
    }

    #[test]
    fn keeps_a_pixmap_that_is_all_content() {
        let crop = Crop::new((800, 600), (0, 0), (800, 600), (800, 600));
        assert_eq!(crop, Crop { origin: [0.0; 2], size: [1.0; 2], taps: [1; 2] });
    }

    #[test]
    fn clamps_the_crop_to_the_pixmap() {
        // The top-left is cut off on one axis, the bottom-right on the other.
        let crop = Crop::new((100, 100), (-10, 50), (60, 80), (50, 50));
        assert_eq!((crop.origin, crop.size), ([0.0, 0.5], [0.5, 0.5]));
        // Entirely outside still leaves a pixel to sample.
        let crop = Crop::new((100, 100), (200, -200), (10, 10), (10, 10));
        assert_eq!((crop.origin, crop.size), ([0.99, 0.0], [0.01, 0.01]));
    }

    #[test]
    fn averages_more_samples_the_smaller_the_tile() {
        let taps = |width, slot| Crop::new((width, 600), (0, 0), (width, 600), (slot, 600)).taps;
        assert_eq!(taps(640, 1280), [1, 1]);
        assert_eq!(taps(1024, 640), [2, 1]);
        assert_eq!(taps(2560, 640), [4, 1]);
        assert_eq!(taps(10000, 100), [MAX_TAPS, 1]);
    }

    /// How many frames we'd show in 10 seconds on a display with this refresh rate.
    fn frames_in_ten_seconds(hertz: f64) -> i32 {
        let start = Instant::now();
        let mut pace = Pace::new(start);
        let (mut now, mut frames) = (0.0, 0);
        while now < 10.0 {
            // Every frame waits for the next refresh, and notices it up to 1 ms late.
            let late = f64::from(frames % 3) * 0.0005;
            now = ((now * hertz).floor() + 1.0) / hertz + late;
            now += pace.wait(start + Duration::from_secs_f64(now)).as_secs_f64();
            frames += 1;
        }
        frames
    }

    #[test]
    fn fast_displays_get_60_frames_a_second() {
        for hertz in [75.0, 144.0, 165.0, 240.0] {
            let frames = frames_in_ten_seconds(hertz);
            assert!((570..=602).contains(&frames), "{hertz} Hz: {frames}");
        }
    }

    #[test]
    fn slower_displays_get_every_refresh() {
        for hertz in [30.0, 59.94, 60.0] {
            let frames = frames_in_ten_seconds(hertz);
            let refreshes = (hertz * 10.0) as i32;
            assert!((refreshes - 3..=refreshes + 2).contains(&frames), "{hertz} Hz: {frames}");
        }
    }

    #[test]
    fn pauses_are_not_made_up_for() {
        let start = Instant::now();
        let mut pace = Pace::new(start);
        let later = start + Duration::from_secs(5);
        assert_eq!(pace.wait(later), Duration::ZERO);
        assert_eq!(pace.wait(later), Pace::INTERVAL);
    }
}
