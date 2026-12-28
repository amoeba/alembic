//! Linux capture backend.
//!
//! Captures each redirected X11/Xwayland client window zero-copy: XComposite
//! keeps a backing pixmap, DRI3 `BuffersFromPixmap` hands it to us as a dma-buf,
//! we import that into a shared wgpu/Vulkan device (handling AMD's multi-plane
//! tiled+DCC modifiers in raw `ash`, which wgpu-hal's single-plane helper can't),
//! and a per-client compute pass copies it into an `xgpui-gpu-interop` slot that
//! gpui composites as the tile. No CPU readback in the hot path.
//!
//! Known limitation (see docs/linux-port-research.md): Xwayland throttles
//! occluded source windows to ~1 Hz, so live-rate tiles for hidden clients need
//! the gamescope-headless fallback — not yet wired in here.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};
use futures::channel::mpsc::UnboundedSender;
use gpui::prelude::*;
use wgpu::hal::api::Vulkan;
use x11rb::connection::Connection;
use x11rb::protocol::Event as XEvent;
use x11rb::protocol::composite::{ConnectionExt as _, Redirect};
use x11rb::protocol::damage::{ConnectionExt as _, ReportLevel};
use x11rb::protocol::dri3::{self, ConnectionExt as _};
use x11rb::protocol::xfixes::ConnectionExt as _;
use x11rb::protocol::xproto::{
    AtomEnum, ChangeWindowAttributesAux, ConnectionExt as _, EventMask, MapState,
    Window as XWindow,
};
use x11rb::rust_connection::RustConnection;
use xgpui_gpu_interop::wgpu;
use xgpui_gpu_interop::{AcquireError, EngineSurface, SurfaceDesc, SurfaceFormat, WgpuSurfaceTarget};

use crate::Event;

/// How often to rescan for new, closed and resized client windows.
const SCAN_INTERVAL: Duration = Duration::from_secs(1);

/// How long to keep copying a window after it was last drawn to. We can hear about that
/// before the GPU is done, and the last frame has to be a finished one.
const SETTLE_TIME: Duration = Duration::from_millis(30);

/// Whether the last copy was started late enough to have all of what was last drawn. It
/// isn't enough that it was drawn a while ago: copying can be held up for longer.
fn settled(drawn: Instant, copied: Option<Instant>) -> bool {
    copied.is_some_and(|copied| copied >= drawn + SETTLE_TIME)
}

/// A captured client tile: its client-area size (for layout) and, once capture
/// is running, the interop surface the UI paints plus when it last presented.
pub struct Captured {
    /// Size of the client area, in the client's own pixels.
    pub size: (f64, f64),
    /// The interop surface to composite, replaced when the window resizes.
    surface: Option<EngineSurface>,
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

/// The shared GPU engine: one Vulkan device for every client's surfaces. Created
/// with both external-memory features so interop's opaque-fd slot sharing and our
/// dma-buf import both work.
#[derive(Clone)]
struct Engine {
    device: wgpu::Device,
    queue: wgpu::Queue,
}

impl Engine {
    fn new() -> Result<Self> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: wgpu::Backends::VULKAN,
            flags: wgpu::InstanceFlags::default(),
            memory_budget_thresholds: Default::default(),
            backend_options: Default::default(),
            display: None,
        });
        let adapter = gpui::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            ..Default::default()
        }))
        .context("no Vulkan adapter")?;
        let needed = wgpu::Features::VULKAN_EXTERNAL_MEMORY_FD
            | wgpu::Features::VULKAN_EXTERNAL_MEMORY_DMA_BUF;
        if !adapter.features().contains(needed) {
            bail!("GPU lacks external-memory import features needed for zero-copy capture");
        }
        let (device, queue) = gpui::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("wall-capture-engine"),
            required_features: needed,
            required_limits: wgpu::Limits::default(),
            ..Default::default()
        }))
        .context("request GPU device")?;
        Ok(Self { device, queue })
    }
}

/// One client's capture, owned by the scan thread. The worker thread does the
/// X/GPU work; these let the scan thread retarget and stop it.
struct Capture {
    window: XWindow,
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
                    .unbounded_send(Event::Failed(format!("GPU capture unavailable: {error:#}")));
                // Keep draining so the UI's sends don't error.
                while playing_changes.recv().is_ok() {}
                return;
            }
        };

        let mut captures: HashMap<u32, Capture> = HashMap::new();
        let mut playing: Option<u32> = None;
        let mut failed: Option<String> = None;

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
                                let capture = open(&engine, pid, window, wanted, &frames, &events);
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
    window: XWindow,
    wanted: ((f64, f64), bool),
    frames: &Frames,
    events: &UnboundedSender<Event>,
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
        let (engine, frames, events) = (engine.clone(), frames.clone(), events.clone());
        let (stop, wanted) = (stop.clone(), wanted.clone());
        move || {
            if let Err(error) =
                capture_loop(&engine, window, &frames, &events, pid, &stop, &wanted, &last_frame)
            {
                // Windows close all the time; don't alarm the user, just log. The
                // scan thread drops this capture once the window is gone.
                eprintln!("capture for pid {pid} ended: {error:#}");
            }
            if let Some(captured) = frames.lock().unwrap().get_mut(&pid) {
                captured.surface = None;
            }
        }
    });

    Capture { window, stop, wanted, join: Some(join) }
}

/// The per-client capture loop: redirect, import, then copy→present each frame,
/// re-importing when the window resizes or the slot size changes.
#[allow(clippy::too_many_arguments)]
fn capture_loop(
    engine: &Engine,
    window: XWindow,
    frames: &Frames,
    events: &UnboundedSender<Event>,
    pid: u32,
    stop: &AtomicBool,
    wanted: &Mutex<((f64, f64), bool)>,
    last_frame: &AtomicU64,
) -> Result<()> {
    let (conn, _screen) = x11rb::connect(None).context("connect to X")?;
    conn.dri3_query_version(1, 2)?.reply().context("DRI3 >= 1.2 required")?;
    // Each extension must be version-negotiated before its requests work; without
    // this the server rejects DamageCreate with BadRequest. XFixes underpins Damage.
    conn.composite_query_version(0, 4)?.reply().context("Composite required")?;
    conn.xfixes_query_version(5, 0)?.reply().context("XFixes required")?;
    conn.damage_query_version(1, 1)?.reply().context("Damage required")?;
    conn.composite_redirect_window(window, Redirect::AUTOMATIC)?
        .check()
        .context("redirect window")?;
    let damage = conn.generate_id()?;
    conn.damage_create(damage, window, ReportLevel::NON_EMPTY)?.check()?;
    conn.flush()?;

    let copy = CopyPipeline::new(&engine.device);
    // The imported source + slot target, rebuilt when the window or tile resizes.
    let mut bound: Option<Bound> = None;
    // What was bound before, whose last frame stays up until there's a new one.
    let mut replaced: Option<Bound> = None;
    let mut wanted_before = None;
    // Sticky: stays set across transient bind failures so a resize whose
    // ConfigureNotify we already consumed isn't lost (we'd otherwise freeze on
    // the stale pixmap until the next event).
    let mut pending_rebind = true;
    let mut pace = Pace::new(Instant::now());
    let mut drawn = Instant::now();
    // When the last copy was started.
    let mut copied = None;

    while !stop.load(Ordering::Relaxed) {
        let mut reconfigured = false;
        while let Ok(Some(event)) = conn.poll_for_event() {
            match event {
                XEvent::ConfigureNotify(e) => {
                    reconfigured = true;
                    // Every resize allocates a new pixmap, even if by now the window
                    // is back to the size we know.
                    let size = (e.width as u32, e.height as u32);
                    if bound.as_ref().is_some_and(|b| resized(&b.enclosing, e.window, size)) {
                        pending_rebind = true;
                    }
                }
                XEvent::ReparentNotify(_) => reconfigured = true,
                // Mapping allocates a new pixmap even at an unchanged size.
                XEvent::MapNotify(_) => pending_rebind = true,
                XEvent::DamageNotify(_) => drawn = Instant::now(),
                _ => {}
            }
        }
        // Dragging a window also sends ConfigureNotify, but keeps its pixmap.
        if reconfigured
            && let Some(b) = &bound
            && watch_enclosing(&conn, window).ok().as_ref() != Some(&b.enclosing)
        {
            pending_rebind = true;
        }
        // So that we hear about the next damage.
        let _ = conn.damage_subtract(damage, 0u32, 0u32);
        let _ = conn.flush();

        let want = *wanted.lock().unwrap();
        // The size here is from the last scan. We've often noticed a resize ourselves
        // before that, so it only matters if it's news to us.
        if wanted_before != Some(want) {
            wanted_before = Some(want);
            pending_rebind |= bound.as_ref().is_none_or(|b| b.showing() != want);
        }
        if pending_rebind {
            match bind(engine, &conn, window, want.1) {
                Ok(new) => {
                    let old = bound.replace(new);
                    if old.as_ref().is_some_and(|b| b.shown) {
                        replaced = old;
                    }
                    pending_rebind = false;
                }
                Err(error) => {
                    // A window mid-resize or just-unmapped can fail transiently;
                    // keep pending_rebind set and try again next iteration.
                    eprintln!("capture bind for pid {pid} failed: {error:#}");
                    std::thread::sleep(Duration::from_millis(100));
                    continue;
                }
            }
        }
        let b = bound.as_mut().unwrap();
        if b.shown && settled(drawn, copied) {
            std::thread::sleep(pace.wait(Instant::now()));
            continue;
        }

        let slot = match b.target.surface().acquire() {
            Ok(slot) => slot,
            Err(AcquireError::WouldBlock) => {
                std::thread::sleep(Duration::from_millis(2));
                continue;
            }
            Err(error) => bail!("acquire slot: {error}"),
        };
        let started = Instant::now();
        let dst = b.target.texture(&slot).context("slot texture")?;
        let cmd = copy.encode(&engine.device, &b.src_view, &b.crop, &dst, b.slot_size);
        b.target.present(slot, [cmd]).context("present")?;
        copied = Some(started);
        last_frame.store(now().to_bits(), Ordering::Relaxed);
        if !b.shown {
            // Not before now: without a frame, the tile would flash black.
            if let Some(captured) = frames.lock().unwrap().get_mut(&pid) {
                captured.size = b.showing().0;
                captured.surface = Some(b.target.surface().clone());
            }
            b.shown = true;
            drop(replaced.take());
        }
        // Nothing else has the window drawn again, so without this it would keep showing
        // the last frame that it happened to be drawn with.
        let _ = events.unbounded_send(Event::Frame);

        if let Some(reason) = b.target.surface().unsupported() {
            bail!("compositor cannot import slots: {}", reason.reason());
        }
        // Pace to the display; also throttles us when the tile is hidden.
        b.target.surface().wait_composited(Duration::from_millis(100));
        // Which can be faster than we want.
        std::thread::sleep(pace.wait(Instant::now()));
    }
    Ok(())
}

/// Keeps captures to `MAX_FPS`.
struct Pace {
    /// When the next frame is due.
    due: Instant,
}

impl Pace {
    const INTERVAL: Duration = Duration::from_nanos(1_000_000_000 / super::MAX_FPS as u64);

    fn new(now: Instant) -> Self {
        Self { due: now }
    }

    /// How long to wait after a frame, before the next.
    ///
    /// Frames are due at even times, however late the last one was. If we counted from
    /// the last one instead, we'd keep just missing the refreshes of a 60 Hz display.
    fn wait(&mut self, now: Instant) -> Duration {
        self.due += Self::INTERVAL;
        // Don't rush to make up for a long pause.
        if self.due + Self::INTERVAL < now {
            self.due = now;
        }
        self.due.saturating_duration_since(now)
    }
}

/// A bound capture: the imported window texture and the interop target it copies
/// into, for one size of the client and whether it's being played.
struct Bound {
    target: WgpuSurfaceTarget,
    _imported: wgpu::Texture,
    src_view: wgpu::TextureView,
    /// The `Crop` uniform: which part of the source is the window's content.
    crop: wgpu::Buffer,
    /// The window and its ancestors as of this bind, to notice when they change.
    enclosing: Vec<Enclosing>,
    slot_size: (u32, u32),
    playing: bool,
    /// Whether the UI has this one's surface, with a frame in it.
    shown: bool,
}

impl Bound {
    /// The client's size and whether it's being played, to compare with what's wanted.
    fn showing(&self) -> ((f64, f64), bool) {
        let (width, height) = self.enclosing[0].inner;
        ((width as f64, height as f64), self.playing)
    }
}

/// Name the window's current backing pixmap, import it, and build an interop
/// target sized for the wanted tile/play output.
fn bind(
    engine: &Engine,
    conn: &RustConnection,
    window: XWindow,
    playing: bool,
) -> Result<Bound> {
    // Measured before naming the pixmap: if a resize lands in between, its
    // ConfigureNotify finds a different geometry and we bind again.
    let enclosing = watch_enclosing(conn, window)?;
    let pixmap = conn.generate_id()?;
    conn.composite_name_window_pixmap(window, pixmap)?
        .check()
        .context("name window pixmap")?;
    let buf = buffers_from_pixmap(conn, pixmap)?;
    // The dma-buf fds keep the backing bo alive, so release the X pixmap XID now;
    // otherwise every rebind (resize / play toggle) would leak a pixmap and bo.
    let _ = conn.free_pixmap(pixmap);
    let imported = import_dmabuf(&engine.device, &buf).context("import dma-buf")?;
    let src_view = imported.create_view(&Default::default());

    // The pixmap can belong to a larger window around the client, like mutter's frame
    // with its shadow and title bar. So find whose it is by size, and crop to the
    // client in it.
    // (`title_bar_height()` is 0 on Linux, so the client area is the whole window.)
    let content = enclosing[0].inner;
    let owner = pixmap_owner(&enclosing, (buf.width, buf.height));
    // If it's nobody's, show all of it: squeezed, but with nothing cut off.
    let (origin, cropped) = match owner {
        Some(owner) => (owner.content, content),
        None => ((0, 0), (buf.width, buf.height)),
    };
    let (w, h) = super::output_size((content.0 as f64, content.1 as f64), playing);
    let (w, h) = (w.max(2) as u32, h.max(2) as u32);
    let target = WgpuSurfaceTarget::new(
        SurfaceDesc { width: w, height: h, format: SurfaceFormat::Rgba16FloatLinearP3, slots: 3 },
        &engine.device,
        &engine.queue,
    )?;
    let crop = Crop::new((buf.width, buf.height), origin, cropped, (w, h));
    eprintln!(
        "capture bind for window 0x{window:x}: pixmap {}x{}, content {}x{} at {origin:?}, {}; \
         window and ancestors: {}",
        buf.width,
        buf.height,
        content.0,
        content.1,
        match owner {
            Some(owner) => format!("pixmap matches window 0x{:x}", owner.window),
            None => "NO WINDOW MATCHES the pixmap size, so showing all of it".into(),
        },
        enclosing
            .iter()
            .map(|e| format!("0x{:x} {}x{}", e.window, e.outer.0, e.outer.1))
            .collect::<Vec<_>>()
            .join(", "),
    );
    let crop = crop.upload(engine);
    Ok(Bound {
        target,
        _imported: imported,
        src_view,
        crop,
        enclosing,
        slot_size: (w, h),
        playing,
        shown: false,
    })
}

// ---- X helpers -------------------------------------------------------------

/// Client windows by Windows PID, which cork's relay puts in their titles
/// (`Asheron's Call #<pid>`), same as the macOS backend.
fn find_windows() -> Result<Vec<(u32, XWindow)>, String> {
    find_windows_inner().map_err(|e| format!("listing client windows: {e:#}"))
}

fn find_windows_inner() -> Result<Vec<(u32, XWindow)>> {
    let (conn, screen_num) = x11rb::connect(None).context("connect to X")?;
    let root = conn.setup().roots[screen_num].root;
    // Mutter says which window each of its frames is for.
    let frame_for = conn.intern_atom(false, b"_MUTTER_FRAME_FOR")?.reply()?.atom;
    let mut titled: Vec<Titled> = Vec::new();
    // Each window with the nearest titled window around it.
    let mut stack = vec![(root, None)];
    while let Some((w, around)) = stack.pop() {
        let pid = window_name(&conn, w)
            .and_then(|name| name.strip_prefix("Asheron's Call #")?.trim().parse().ok());
        let mut nearest = around;
        if let Some(pid) = pid {
            let viewable = conn
                .get_window_attributes(w)?
                .reply()
                .is_ok_and(|attrs| attrs.map_state == MapState::VIEWABLE);
            let frame = conn
                .get_property(false, w, frame_for, AtomEnum::ANY, 0, 1)?
                .reply()
                .is_ok_and(|property| property.value_len > 0);
            nearest = Some(titled.len());
            titled.push(Titled { pid, window: w, viewable, frame, around });
        }
        if let Ok(tree) = conn.query_tree(w)?.reply() {
            stack.extend(tree.children.iter().map(|child| (*child, nearest)));
        }
    }
    Ok(clients(&titled))
}

/// A window with a client's title.
struct Titled {
    pid: u32,
    window: XWindow,
    viewable: bool,
    /// Whether the window manager says it's a frame, even if there's nothing in it.
    frame: bool,
    /// Index of the nearest titled window that it's in.
    around: Option<usize>,
}

/// The visible windows that are clients themselves. Mutter's frame windows copy the title
/// of the client they're around, even before the client can be seen.
fn clients(titled: &[Titled]) -> Vec<(u32, XWindow)> {
    let is_frame = |i: usize| {
        titled.iter().any(|inner| inner.around == Some(i) && inner.pid == titled[i].pid)
    };
    titled
        .iter()
        .enumerate()
        .filter(|(i, w)| w.viewable && !w.frame && !is_frame(*i))
        .map(|(_, w)| (w.pid, w.window))
        .collect()
}

/// The client-area size: window geometry minus the title bar. `None` if degenerate.
fn client_size(window: XWindow, title_bar: f64) -> Option<(f64, f64)> {
    let (conn, _) = x11rb::connect(None).ok()?;
    let geo = conn.get_geometry(window).ok()?.reply().ok()?;
    let size = (geo.width as f64, (geo.height as f64 - title_bar).max(0.0));
    (size.0 >= 1.0 && size.1 >= 1.0).then_some(size)
}

fn window_name(conn: &RustConnection, w: XWindow) -> Option<String> {
    let net = conn.intern_atom(false, b"_NET_WM_NAME").ok()?.reply().ok()?.atom;
    let utf8 = conn.intern_atom(false, b"UTF8_STRING").ok()?.reply().ok()?.atom;
    if let Ok(r) = conn.get_property(false, w, net, utf8, 0, 1024).ok()?.reply() {
        if !r.value.is_empty() {
            return Some(String::from_utf8_lossy(&r.value).into_owned());
        }
    }
    let r = conn
        .get_property(false, w, AtomEnum::WM_NAME, AtomEnum::STRING, 0, 1024)
        .ok()?
        .reply()
        .ok()?;
    (!r.value.is_empty()).then(|| String::from_utf8_lossy(&r.value).into_owned())
}

/// A window whose pixmap might hold the client: the client itself or an ancestor.
#[derive(Clone, Debug, PartialEq)]
struct Enclosing {
    window: XWindow,
    /// Size without borders.
    inner: (u32, u32),
    /// Size with borders, which is what its pixmap covers.
    outer: (u32, u32),
    /// Where the client's content starts, from the outer top-left corner.
    content: (i32, i32),
}

/// Measure `window` and its ancestors below the root, nearest first, and ask for
/// events when any of them changes.
fn watch_enclosing(conn: &RustConnection, window: XWindow) -> Result<Vec<Enclosing>> {
    let mut out = Vec::new();
    let mut current = window;
    loop {
        // Select before measuring, so that no change goes unnoticed. Event masks
        // are per connection: this doesn't affect the client or window manager.
        let events = ChangeWindowAttributesAux::new().event_mask(EventMask::STRUCTURE_NOTIFY);
        conn.change_window_attributes(current, &events)?.check().context("select events")?;
        let geo = conn.get_geometry(current)?.reply().context("window geometry")?;
        let at = conn
            .translate_coordinates(window, current, 0, 0)?
            .reply()
            .context("translate coordinates")?;
        let (width, height) = (geo.width as u32, geo.height as u32);
        let border = geo.border_width as u32;
        out.push(Enclosing {
            window: current,
            inner: (width, height),
            outer: (width + 2 * border, height + 2 * border),
            // Coordinates are relative to the inside of the border.
            content: (at.dst_x as i32 + border as i32, at.dst_y as i32 + border as i32),
        });
        let tree = conn.query_tree(current)?.reply().context("query tree")?;
        if tree.parent == tree.root || tree.parent == x11rb::NONE {
            return Ok(out);
        }
        current = tree.parent;
    }
}

/// The nearest window that a pixmap of this size could belong to.
fn pixmap_owner(enclosing: &[Enclosing], pixmap: (u32, u32)) -> Option<&Enclosing> {
    enclosing.iter().find(|e| e.outer == pixmap)
}

/// Whether an event gives one of these windows a different size than we measured.
fn resized(enclosing: &[Enclosing], window: XWindow, size: (u32, u32)) -> bool {
    enclosing.iter().any(|e| e.window == window && e.inner != size)
}

/// The dma-buf plane(s) backing a pixmap (DRI3 1.2).
struct Dmabuf {
    fds: Vec<std::os::unix::io::OwnedFd>,
    width: u32,
    height: u32,
    modifier: u64,
    strides: Vec<u32>,
    offsets: Vec<u32>,
}

fn buffers_from_pixmap(conn: &RustConnection, pixmap: u32) -> Result<Dmabuf> {
    let reply = dri3::buffers_from_pixmap(conn, pixmap)?.reply().context("BuffersFromPixmap")?;
    if reply.buffers.is_empty() {
        bail!("BuffersFromPixmap returned no planes");
    }
    Ok(Dmabuf {
        fds: reply.buffers,
        width: reply.width as u32,
        height: reply.height as u32,
        modifier: reply.modifier,
        strides: reply.strides,
        offsets: reply.offsets,
    })
}

// ---- GPU import + copy ------------------------------------------------------

unsafe fn find_memory_type(
    instance: &ash::Instance,
    phys: ash::vk::PhysicalDevice,
    bits: u32,
) -> Option<u32> {
    let props = unsafe { instance.get_physical_device_memory_properties(phys) };
    (0..props.memory_type_count).find(|&i| bits & (1 << i) != 0)
}

/// Import a window's (possibly multi-plane, DCC-compressed) dma-buf as a sampled
/// wgpu texture. wgpu-hal's `texture_from_dmabuf_fd` is single-plane only, so for
/// AMD's tiled modifiers we build the VkImage in raw ash with explicit plane
/// layouts and wrap it via `texture_from_raw`. Zero-copy: aliases the backing bo.
fn import_dmabuf(device: &wgpu::Device, buf: &Dmabuf) -> Result<wgpu::Texture> {
    use ash::vk;
    use std::os::unix::io::IntoRawFd;

    let format = wgpu::TextureFormat::Bgra8UnormSrgb;
    let vk_format = vk::Format::B8G8R8A8_SRGB;
    let size = wgpu::Extent3d { width: buf.width, height: buf.height, depth_or_array_layers: 1 };

    // We bind one VkDeviceMemory (from plane 0's fd) for all planes, which is
    // correct only when every plane lives in the same bo. AMD returns dup fds of
    // a single bo (color + DCC metadata at offsets); a truly disjoint layout
    // (distinct bos) would import as garbage, so detect and reject it.
    if buf.fds.len() > 1 {
        use std::os::unix::io::AsRawFd;
        let inode = |fd: &std::os::unix::io::OwnedFd| -> Option<(u64, u64)> {
            // SAFETY: `fd` is a live descriptor; `stat` is fully written by fstat.
            let mut st: libc::stat = unsafe { std::mem::zeroed() };
            (unsafe { libc::fstat(fd.as_raw_fd(), &mut st) } == 0)
                .then_some((st.st_dev as u64, st.st_ino as u64))
        };
        let first = inode(&buf.fds[0]);
        if first.is_none() || buf.fds.iter().any(|fd| inode(fd) != first) {
            bail!(
                "disjoint multi-plane dma-buf (modifier 0x{:016x}, {} planes) not supported",
                buf.modifier,
                buf.fds.len()
            );
        }
    }

    let hal_tex = unsafe {
        let hal_device = device.as_hal::<Vulkan>().context("vulkan hal device")?;
        let raw: &ash::Device = hal_device.raw_device();
        let instance: &ash::Instance = hal_device.shared_instance().raw_instance();
        let phys = hal_device.raw_physical_device();

        let plane_layouts: Vec<vk::SubresourceLayout> = (0..buf.fds.len())
            .map(|i| vk::SubresourceLayout {
                offset: buf.offsets[i] as u64,
                size: 0,
                row_pitch: buf.strides[i] as u64,
                array_pitch: 0,
                depth_pitch: 0,
            })
            .collect();
        let mut ext_mem = vk::ExternalMemoryImageCreateInfo::default()
            .handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
        let mut drm_info = vk::ImageDrmFormatModifierExplicitCreateInfoEXT::default()
            .drm_format_modifier(buf.modifier)
            .plane_layouts(&plane_layouts);
        let image_info = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(vk_format)
            .extent(vk::Extent3D { width: buf.width, height: buf.height, depth: 1 })
            .mip_levels(1)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
            .usage(vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_SRC)
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .initial_layout(vk::ImageLayout::UNDEFINED)
            .push_next(&mut ext_mem)
            .push_next(&mut drm_info);
        let image = raw.create_image(&image_info, None).map_err(|e| {
            anyhow::anyhow!("create_image (modifier 0x{:016x}): {e:?}", buf.modifier)
        })?;

        let req = raw.get_image_memory_requirements(image);
        let emfd = ash::khr::external_memory_fd::Device::new(instance, raw);
        let fd0 = buf.fds[0].try_clone().context("dup dma-buf fd")?.into_raw_fd();
        let mut fd_props = vk::MemoryFdPropertiesKHR::default();
        if let Err(e) = emfd.get_memory_fd_properties(
            vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT,
            fd0,
            &mut fd_props,
        ) {
            libc::close(fd0);
            raw.destroy_image(image, None);
            bail!("get_memory_fd_properties: {e:?}");
        }
        let bits = req.memory_type_bits & fd_props.memory_type_bits;
        let mem_type = match find_memory_type(instance, phys, bits) {
            Some(t) => t,
            None => {
                libc::close(fd0);
                raw.destroy_image(image, None);
                bail!("no memory type for imported dma-buf");
            }
        };
        let mut import = vk::ImportMemoryFdInfoKHR::default()
            .handle_type(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT)
            .fd(fd0);
        let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().image(image);
        let alloc_info = vk::MemoryAllocateInfo::default()
            .allocation_size(req.size)
            .memory_type_index(mem_type)
            .push_next(&mut import)
            .push_next(&mut dedicated);
        let memory = match raw.allocate_memory(&alloc_info, None) {
            Ok(m) => m,
            Err(e) => {
                libc::close(fd0);
                raw.destroy_image(image, None);
                bail!("allocate_memory (import dma-buf): {e:?}");
            }
        };
        if let Err(e) = raw.bind_image_memory(image, memory, 0) {
            raw.free_memory(memory, None);
            raw.destroy_image(image, None);
            bail!("bind_image_memory: {e:?}");
        }

        let hal_desc = wgpu::hal::TextureDescriptor {
            label: Some("wall-import"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUses::RESOURCE | wgpu::TextureUses::COPY_SRC,
            memory_flags: wgpu::hal::MemoryFlags::empty(),
            view_formats: vec![],
        };
        hal_device.texture_from_raw(
            image,
            &hal_desc,
            None,
            wgpu::hal::vulkan::TextureMemory::Dedicated(memory),
        )
    };

    Ok(unsafe {
        device.create_texture_from_hal::<Vulkan>(
            hal_tex,
            &wgpu::TextureDescriptor {
                label: Some("wall-import"),
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            },
            wgpu::TextureUses::UNINITIALIZED,
        )
    })
}

/// The most samples to average per output pixel, along each axis.
const MAX_TAPS: u32 = 8;

/// The part of the source to copy, laid out like the shader's `Crop`.
#[derive(Debug, PartialEq)]
struct Crop {
    /// Top-left corner and size, as fractions of the source.
    origin: [f32; 2],
    size: [f32; 2],
    /// Samples to average per output pixel; 1 unless scaling down.
    taps: [u32; 2],
}

impl Crop {
    /// Crop to the `size` at `origin` in the pixmap, clamped to the pixmap, for
    /// output to a `slot`. All in pixels.
    fn new(pixmap: (u32, u32), origin: (i32, i32), size: (u32, u32), slot: (u32, u32)) -> Self {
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

    fn upload(&self, engine: &Engine) -> wgpu::Buffer {
        let floats = self.origin.iter().chain(&self.size).flat_map(|f| f.to_ne_bytes());
        let bytes: Vec<u8> = floats.chain(self.taps.iter().flat_map(|n| n.to_ne_bytes())).collect();
        let buffer = engine.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("wall-crop"),
            size: bytes.len() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        engine.queue.write_buffer(&buffer, 0, &bytes);
        buffer
    }
}

/// A compute pipeline that samples the window's content in the imported texture
/// into the interop slot, averaging when scaling native size down to the tile (or
/// 1:1 when played).
struct CopyPipeline {
    pipeline: wgpu::ComputePipeline,
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
}

impl CopyPipeline {
    fn new(device: &wgpu::Device) -> Self {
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
                    textureStore(dst, vec2<i32>(id.xy), c);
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

    fn encode(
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

    #[test]
    fn captures_the_client_and_not_its_frame() {
        let window = |pid, window, viewable, around| Titled {
            pid,
            window,
            viewable,
            frame: false,
            around,
        };
        let framed = [window(7, 0xf1, true, None), window(7, 0xc1, true, Some(0))];
        assert_eq!(clients(&framed), [(7, 0xc1)]);
        // The frame can show up first. It isn't the client even then.
        let opening = [window(7, 0xf1, true, None), window(7, 0xc1, false, Some(0))];
        assert_eq!(clients(&opening), []);
        // Or be empty, when the client isn't in it yet.
        let empty = [Titled { frame: true, ..window(7, 0xf1, true, None) }];
        assert_eq!(clients(&empty), []);
        // Without a frame, or from another Wine prefix with the same PID.
        let separate = [window(7, 0xc1, true, None), window(7, 0xc2, true, None)];
        assert_eq!(clients(&separate), [(7, 0xc1), (7, 0xc2)]);
    }

    #[test]
    fn finds_the_nearest_window_the_pixmap_fits() {
        let window = |window, inner: (u32, u32), border: u32, content| Enclosing {
            window,
            inner,
            outer: (inner.0 + 2 * border, inner.1 + 2 * border),
            content,
        };
        let enclosing = [
            window(1, (1024, 768), 0, (0, 0)),
            window(2, (1122, 940), 1, (50, 87)),
            window(3, (1124, 942), 0, (51, 88)),
        ];
        let owner = |pixmap| pixmap_owner(&enclosing, pixmap).map(|e| e.window);
        assert_eq!(owner((1024, 768)), Some(1));
        assert_eq!(owner((1124, 942)), Some(2));
        assert_eq!(owner((900, 774)), None);

        // Moving a window isn't a resize, and neither is anything about other windows.
        assert!(resized(&enclosing, 1, (800, 600)));
        assert!(!resized(&enclosing, 1, (1024, 768)));
        assert!(!resized(&enclosing, 9, (800, 600)));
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
    fn the_last_frame_is_copied_once_finished() {
        let drawn = Instant::now();
        let after = |ms| Some(drawn + Duration::from_millis(ms));
        assert!(!settled(drawn, None));
        // However long ago these were.
        assert!(!settled(drawn, Some(drawn)));
        assert!(!settled(drawn, after(29)));
        assert!(settled(drawn, after(30)));
        // Drawn to again since.
        assert!(!settled(drawn + Duration::from_millis(50), after(60)));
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
