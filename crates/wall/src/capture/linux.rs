//! Linux capture backend.
//!
//! Captures each redirected X11/Xwayland client window zero-copy: XComposite
//! keeps a backing pixmap, DRI3 `BuffersFromPixmap` hands it to us as a dma-buf,
//! we import that into a shared wgpu/Vulkan device (handling AMD's multi-plane
//! tiled+DCC modifiers in raw `ash`, which wgpu-hal's single-plane helper can't),
//! and a per-client compute pass copies it into an `xgpui-gpu-interop` slot that
//! gpui composites as the tile. No CPU readback in the hot path.
//!
//! Xwayland changes a window's backing pixmap whenever it attaches a frame, so on
//! damage we name the window's pixmap again and follow it if it changed (`follow`).
//!
//! Known limitation: Xwayland slows windows that are covered to about 1 frame a second, if
//! they wait for the display's refresh. The game doesn't unless `SyncToRefresh` is on in its
//! `UserPreferences.ini`, and then keeps its full rate behind others.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};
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
use xgpui_gpu_interop::{AcquireError, SurfaceDesc, SurfaceFormat, WgpuSurfaceTarget};

use super::shared::{CantCapture, CopyPipeline, Crop, Pace, Tile};

/// How long to keep copying a window after it was last drawn to, if we can't tell when the
/// GPU is done with it. The last frame has to be a finished one.
const SETTLE_TIME: Duration = Duration::from_millis(30);
/// The longest to wait for the GPU to finish a frame, before copying it anyway.
const FENCE_TIME: Duration = Duration::from_millis(100);
/// How often to look for anything but drawing, such as a client starting to be played.
const IDLE: Duration = Duration::from_millis(16);
/// How long we can fail to get at a window's buffer before giving up on it. It can happen
/// for a moment, such as when the window is resized.
const PATIENCE: Duration = Duration::from_secs(3);
/// How many buffers imported for a window to keep around, so one that comes back around
/// doesn't have to be imported again.
const REMEMBERED: usize = 8;
/// AMD's PCI vendor ID.
const AMD: u32 = 0x1002;

/// How we know that a frame we copied was finished.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Finished {
    /// The window's buffer says when the GPU is done with it, so one copy is enough.
    Fence,
    /// Keep copying for `SETTLE_TIME`.
    Settle,
    /// Don't, to see whether `probe::Check` notices.
    #[cfg(feature = "bench")]
    Unchecked,
}

impl Finished {
    /// Only where it was tested. Some drivers, like NVIDIA's own, don't put fences on
    /// buffers, which looks the same as being done.
    fn on(vendor: u32) -> Self {
        #[cfg(feature = "bench")]
        match std::env::var("WALL_BENCH_FINISHED").as_deref() {
            Ok("settle") => return Self::Settle,
            Ok("unchecked") => return Self::Unchecked,
            _ => {}
        }
        if vendor == AMD { Self::Fence } else { Self::Settle }
    }

    /// Whether the last copy was started late enough to have all of what was last drawn. It
    /// isn't enough that it was drawn a while ago: copying can be held up for longer.
    fn settled(self, drawn: Instant, copied: Option<Instant>) -> bool {
        let time = if self == Self::Settle { SETTLE_TIME } else { Duration::ZERO };
        copied.is_some_and(|copied| copied >= drawn + time)
    }
}

/// Wait until something can be read from `fd`. For a dma-buf, that's once nothing that was
/// submitted to the GPU still has to write to it. Returns whether it can.
fn readable(fd: &impl std::os::fd::AsRawFd, timeout: Duration) -> bool {
    let mut poll = libc::pollfd { fd: fd.as_raw_fd(), events: libc::POLLIN, revents: 0 };
    // SAFETY: it's one valid `pollfd`, and its descriptor is open while it's borrowed.
    let ready = unsafe { libc::poll(&mut poll, 1, timeout.as_millis() as i32) };
    ready == 1 && poll.revents & libc::POLLIN != 0
}

/// How a client's window is identified.
pub(super) type Window = XWindow;

/// The shared GPU engine: one Vulkan device for every client's surfaces. Created
/// with both external-memory features so interop's opaque-fd slot sharing and our
/// dma-buf import both work.
#[derive(Clone)]
pub(super) struct Engine {
    pub(super) device: wgpu::Device,
    pub(super) queue: wgpu::Queue,
    finished: Finished,
}

impl Engine {
    pub(super) fn new() -> Result<Self> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: wgpu::Backends::VULKAN,
            flags: wgpu::InstanceFlags::default(),
            memory_budget_thresholds: Default::default(),
            backend_options: Default::default(),
            display: None,
        });
        // The clients' windows and gpui's are on the GPU that the desktop uses. With several,
        // that isn't always the fastest.
        let desktops = match desktop_gpu() {
            Ok(gpu) => gpui::block_on(instance.enumerate_adapters(wgpu::Backends::VULKAN))
                .into_iter()
                .find(|adapter| {
                    let info = adapter.get_info();
                    (info.vendor, info.device) == gpu
                }),
            Err(error) => {
                eprintln!("can't tell which GPU the desktop uses: {error:#}");
                None
            }
        };
        let adapter = match desktops {
            Some(adapter) => adapter,
            None => gpui::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                ..Default::default()
            }))
            .context("no Vulkan adapter")?,
        };
        eprintln!("capturing with {}", adapter.get_info().name);
        let needed = wgpu::Features::VULKAN_EXTERNAL_MEMORY_FD
            | wgpu::Features::VULKAN_EXTERNAL_MEMORY_DMA_BUF;
        if !adapter.features().contains(needed) {
            bail!("GPU lacks external-memory import features needed for zero-copy capture");
        }
        let descriptor = wgpu::DeviceDescriptor {
            label: Some("wall-capture-engine"),
            required_features: needed,
            required_limits: wgpu::Limits::default(),
            ..Default::default()
        };
        #[cfg(feature = "bench")]
        let plain = std::env::var_os("WALL_BENCH_PLAIN_DEVICE").is_some();
        #[cfg(not(feature = "bench"))]
        let plain = false;
        let handoff = if plain { None } else { handoff_device(&adapter, &descriptor) };
        #[cfg(feature = "bench")]
        eprintln!("GPU-side handoff: {}", handoff.is_some());
        let (device, queue) = match handoff {
            Some(pair) => pair,
            None => gpui::block_on(adapter.request_device(&descriptor))
                .context("request GPU device")?,
        };
        let finished = Finished::on(adapter.get_info().vendor);
        Ok(Self { device, queue, finished })
    }
}

/// The PCI vendor and device of the GPU that the X server uses. This is how gpui picks its
/// own, so two of the same model can't be told apart there either.
fn desktop_gpu() -> Result<(u32, u32)> {
    let (conn, screen) = x11rb::connect(None).context("connect to X")?;
    let root = conn.setup().roots[screen].root;
    let device = dri3::open(&conn, root, 0)?.reply().context("DRI3Open")?.device_fd;
    let device = std::os::unix::fs::MetadataExt::rdev(&std::fs::File::from(device).metadata()?);
    let id = |name| -> Result<u32> {
        let (major, minor) = (libc::major(device), libc::minor(device));
        let path = format!("/sys/dev/char/{major}:{minor}/device/{name}");
        let text = std::fs::read_to_string(&path).with_context(|| path.clone())?;
        pci_id(&text).with_context(|| format!("{path} has {text:?}"))
    };
    Ok((id("vendor")?, id("device")?))
}

/// An ID as Linux writes them, like `0x1002`.
fn pci_id(text: &str) -> Option<u32> {
    u32::from_str_radix(text.trim().strip_prefix("0x")?, 16).ok()
}

/// A device that can hand frames to gpui without waiting for the GPU, and whose work gives
/// way to gpui's if the driver allows that. None if it can't.
///
/// The same as `WgpuSurfaceTarget::request_device`, which can't also import dma-bufs.
fn handoff_device(
    adapter: &wgpu::Adapter,
    descriptor: &wgpu::DeviceDescriptor,
) -> Option<(wgpu::Device, wgpu::Queue)> {
    use ash::{ext, khr, vk};

    let mut low = vk::DeviceQueueGlobalPriorityCreateInfoKHR::default()
        .global_priority(vk::QueueGlobalPriorityKHR::LOW);
    let open = {
        let hal = unsafe { adapter.as_hal::<Vulkan>() }?;
        let instance = hal.shared_instance().raw_instance();
        let available = unsafe {
            instance.enumerate_device_extension_properties(hal.raw_physical_device())
        }
        .ok()?;
        let has = |name: &std::ffi::CStr| {
            available.iter().any(|e| e.extension_name_as_c_str() == Ok(name))
        };
        let semaphore = khr::external_semaphore_fd::NAME;
        if !has(semaphore) {
            return None;
        }
        let priority = [khr::global_priority::NAME, ext::global_priority::NAME]
            .into_iter()
            .find(|name| has(name));
        let low = &mut low;
        let callback: Box<wgpu::hal::vulkan::CreateDeviceCallback<'_>> = Box::new(move |args| {
            if !args.extensions.contains(&semaphore) {
                args.extensions.push(semaphore);
            }
            if let Some(priority) = priority
                && let Some(queue) = args.queue_create_infos.first_mut()
            {
                if !args.extensions.contains(&priority) {
                    args.extensions.push(priority);
                }
                *queue = queue.push_next(low);
            }
        });
        // SAFETY: this only adds extensions that the GPU has, and a priority that one of
        // them defines.
        unsafe {
            hal.open_with_callback(
                descriptor.required_features,
                &descriptor.required_limits,
                &descriptor.memory_hints,
                Some(callback),
            )
        }
        .ok()?
    };
    // SAFETY: it was just opened on this adapter, with the same features and limits.
    unsafe { adapter.create_device_from_hal(open, descriptor) }.ok()
}

/// The per-client capture loop: redirect, import, then copy→present each frame,
/// re-importing when the window resizes or the slot size changes.
pub(super) fn capture_loop(
    engine: &Engine,
    window: XWindow,
    tile: &Tile,
    stop: &AtomicBool,
    wanted: &Mutex<((f64, f64), bool)>,
) -> Result<()> {
    let (conn, _screen) = x11rb::connect(None).context("connect to X")?;
    // Servers answer with what they have, even if that's older.
    let dri3 = conn.dri3_query_version(1, 2).ok().and_then(|cookie| cookie.reply().ok());
    if dri3.is_none_or(|dri3| (dri3.major_version, dri3.minor_version) < (1, 2)) {
        return Err(CantCapture("the X server doesn't share windows with DRI3 1.2").into());
    }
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
    // Since when binding has failed every time.
    let mut failing: Option<Instant> = None;
    let mut pace = Pace::new(Instant::now());
    let mut drawn = Instant::now();
    // When the last copy that had a finished frame was started.
    let mut copied = None;
    #[cfg(feature = "bench")]
    let mut check = super::probe::Check::from_env();

    while !stop.load(Ordering::Relaxed) {
        let mut reconfigured = false;
        let mut damaged = false;
        // Fails once the server is gone, which also looks like there's something to read.
        while let Some(event) = conn.poll_for_event().context("lost the X server")? {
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
                XEvent::DamageNotify(_) => {
                    damaged = true;
                    #[cfg(feature = "bench")]
                    super::probe::DAMAGED.fetch_add(1, Ordering::Relaxed);
                }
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
        if damaged {
            // So that we hear about the next damage. Wait until the server has done it, or
            // we'd miss what's drawn between copying and then. By the time it answers, it
            // has also given the GPU everything that was drawn before.
            conn.damage_subtract(damage, 0u32, 0u32)?;
            conn.get_input_focus()?.reply().context("X server didn't answer")?;
            drawn = Instant::now();
            #[cfg(feature = "bench")]
            check.drawn();
        }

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
                    failing = None;
                }
                Err(error) => {
                    // A window mid-resize or just-unmapped can fail transiently;
                    // keep pending_rebind set and try again next iteration.
                    if failing.is_none() {
                        eprintln!("capture bind for pid {} failed: {error:#}", tile.pid);
                    }
                    let since = *failing.get_or_insert_with(Instant::now);
                    // Windows that can't be seen don't have a buffer, however long we wait.
                    if error.is::<CantCapture>() && since.elapsed() > PATIENCE {
                        return Err(error);
                    }
                    std::thread::sleep(Duration::from_millis(100));
                    continue;
                }
            }
        }
        // A window can move to a different backing pixmap without resizing or being
        // remapped: Xwayland gives it another buffer whenever it attaches a frame,
        // and only gets the old one back once the compositor releases it. A covered
        // window on KDE can be left unpresented, so it keeps moving on; following it
        // keeps us from copying a buffer it no longer draws to (black on KDE).
        if damaged && let Some(b) = bound.as_mut() {
            match follow(&engine.device, &conn, window, b) {
                Ok(true) => {}
                Ok(false) => {
                    // A different size needs everything new, not just the source.
                    pending_rebind = true;
                    continue;
                }
                Err(error) => {
                    eprintln!("capture follow for pid {} failed: {error:#}", tile.pid);
                    pending_rebind = true;
                    continue;
                }
            }
        }
        let b = bound.as_mut().unwrap();
        if b.shown && engine.finished.settled(drawn, copied) {
            #[cfg(feature = "bench")]
            check.settled(engine, &copy, &b.src_view, &b.crop, b.slot_size);
            if engine.finished == Finished::Settle {
                // Starting sooner would only mean more copies before it has settled.
                std::thread::sleep(pace.wait(Instant::now()));
            } else if !damaged {
                // We've read all that the server sent, except for anything that came with
                // its last answer. That's for the next time around.
                readable(conn.stream(), IDLE);
            }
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
        #[cfg(feature = "bench")]
        if !readable(&b.fence, Duration::ZERO) {
            super::probe::PENDING.fetch_add(1, Ordering::Relaxed);
        }
        let finished = engine.finished != Finished::Fence || readable(&b.fence, FENCE_TIME);
        let started = Instant::now();
        let dst = b.target.texture(&slot).context("slot texture")?;
        let cmd = copy.encode(&engine.device, &b.src_view, &b.crop, &dst, b.slot_size);
        #[cfg(feature = "bench")]
        let presenting = Instant::now();
        #[cfg(feature = "bench")]
        let checked = check.copy(engine, &copy, &b.src_view, &b.crop, b.slot_size);
        #[cfg(not(feature = "bench"))]
        let checked = None;
        b.target.present(slot, checked.into_iter().chain([cmd])).context("present")?;
        #[cfg(feature = "bench")]
        super::probe::copied(presenting.elapsed());
        copied = finished.then_some(started);
        tile.presented();
        if !b.shown {
            // Not before now: without a frame, the tile would flash black.
            tile.show(b.target.surface(), Some(b.showing().0));
            b.shown = true;
            drop(replaced.take());
        }

        if let Some(reason) = b.target.surface().unsupported() {
            return Err(reason.into());
        }
        // Pace to the display; also throttles us when the tile is hidden.
        b.target.surface().wait_composited(Duration::from_millis(100));
        // Which can be faster than we want.
        std::thread::sleep(pace.wait(Instant::now()));
    }
    Ok(())
}

/// A bound capture: the imported window texture and the interop target it copies
/// into, for one size of the client and whether it's being played.
struct Bound {
    target: WgpuSurfaceTarget,
    _imported: wgpu::Texture,
    /// The window's buffer, to wait for the GPU to finish drawing to it.
    fence: std::os::fd::OwnedFd,
    src_view: wgpu::TextureView,
    /// The dma-buf `src_view` came from, to notice the window moving to another.
    inode: (u64, u64),
    /// The size of the pixmap it came from, to tell a buffer swap from a resize.
    pixmap: (u32, u32),
    /// Other buffers imported for this window, newest last.
    remembered: Vec<Imported>,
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

/// A window buffer imported to a texture, remembered by the dma-buf it came from.
struct Imported {
    inode: (u64, u64),
    texture: wgpu::Texture,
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
    let mut buf = current_pixmap(conn, window)?;
    let inode = dma_inode(&buf.fds[0]).context("stat dma-buf")?;
    let imported = import_dmabuf(&engine.device, &buf)
        .context(CantCapture("the GPU can't read the X server's windows"))?;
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
    let crop = crop.upload(&engine.device, &engine.queue);
    Ok(Bound {
        target,
        _imported: imported,
        // They're all the same buffer, which importing it made sure of.
        fence: buf.fds.swap_remove(0),
        src_view,
        inode,
        pixmap: (buf.width, buf.height),
        remembered: Vec::new(),
        crop,
        enclosing,
        slot_size: (w, h),
        playing,
        shown: false,
    })
}

/// Follow the window to the buffer it's drawing to now, if it has moved off the
/// one `src_view` was imported from. Returns `false` if the new one is a different
/// size, which needs a full rebind and not just another source.
fn follow(
    device: &wgpu::Device,
    conn: &RustConnection,
    window: XWindow,
    bound: &mut Bound,
) -> Result<bool> {
    let mut buf = current_pixmap(conn, window)?;
    let inode = dma_inode(&buf.fds[0]).context("stat dma-buf")?;
    if inode != bound.inode {
        if (buf.width, buf.height) != bound.pixmap {
            return Ok(false);
        }
        let known = bound.remembered.iter().position(|i| i.inode == inode);
        let texture = match known {
            Some(at) => bound.remembered.swap_remove(at).texture,
            None => import_dmabuf(device, &buf)
                .context(CantCapture("the GPU can't read the X server's windows"))?,
        };
        let src_view = texture.create_view(&Default::default());
        // Keep the one we're leaving, in case the compositor goes back to it.
        let left = Imported { inode: bound.inode, texture: bound._imported.clone() };
        bound.remembered.push(left);
        if bound.remembered.len() > REMEMBERED {
            bound.remembered.remove(0);
        }
        bound.inode = inode;
        bound._imported = texture;
        bound.src_view = src_view;
    }
    // They're all the same buffer, which importing it made sure of.
    bound.fence = buf.fds.swap_remove(0);
    Ok(true)
}

/// Name the window's current backing pixmap and hand it over as dma-bufs.
fn current_pixmap(conn: &RustConnection, window: XWindow) -> Result<Dmabuf> {
    let pixmap = conn.generate_id()?;
    conn.composite_name_window_pixmap(window, pixmap)?
        .check()
        .context("name window pixmap")?;
    let shared = buffers_from_pixmap(conn, pixmap);
    // The dma-buf fds keep the backing bo alive, so release the X pixmap XID now;
    // otherwise every name (resize / play toggle / buffer swap) would leak a pixmap
    // and bo.
    let _ = conn.free_pixmap(pixmap);
    shared.context(CantCapture("the X server doesn't share this window"))
}

/// What identifies a dma-buf: the device and inode of its file. Exporting a buffer
/// again gives the same pair; another buffer gives another.
fn dma_inode(fd: &std::os::fd::OwnedFd) -> Option<(u64, u64)> {
    use std::os::unix::io::AsRawFd;
    // SAFETY: `fd` is open while borrowed, and `stat` is fully written by fstat.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    (unsafe { libc::fstat(fd.as_raw_fd(), &mut st) } == 0)
        .then_some((st.st_dev as u64, st.st_ino as u64))
}

// ---- X helpers -------------------------------------------------------------

/// Client windows by Windows PID, which cork's relay puts in their titles
/// (`Asheron's Call #<pid>`), same as the macOS backend.
pub(super) fn find_windows() -> Result<Vec<(u32, XWindow)>, String> {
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
pub(super) fn client_size(window: XWindow, title_bar: f64) -> Option<(f64, f64)> {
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
        let first = dma_inode(&buf.fds[0]);
        if first.is_none() || buf.fds.iter().any(|fd| dma_inode(fd) != first) {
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

#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn the_last_frame_is_copied_once_finished() {
        let drawn = Instant::now();
        let after = |ms| Some(drawn + Duration::from_millis(ms));
        let settled = |drawn, copied| Finished::Settle.settled(drawn, copied);
        assert!(!settled(drawn, None));
        // However long ago these were.
        assert!(!settled(drawn, Some(drawn)));
        assert!(!settled(drawn, after(29)));
        assert!(settled(drawn, after(30)));
        // Drawn to again since.
        assert!(!settled(drawn + Duration::from_millis(50), after(60)));
    }

    #[test]
    fn one_copy_is_enough_with_a_fence() {
        let drawn = Instant::now();
        let settled = |copied| Finished::Fence.settled(drawn, copied);
        assert!(!settled(None));
        assert!(!settled(Some(drawn - Duration::from_millis(1))));
        assert!(settled(Some(drawn)));
    }

    #[test]
    fn reads_pci_ids() {
        assert_eq!(pci_id("0x1002\n"), Some(0x1002));
        assert_eq!(pci_id("0x73ff\n"), Some(0x73ff));
        assert_eq!(pci_id(""), None);
    }

    #[test]
    fn failures_to_share_are_recognized_with_their_cause() {
        let error = Err::<(), _>(anyhow::anyhow!("no planes"))
            .context(CantCapture("not shared"))
            .unwrap_err();
        assert!(error.is::<CantCapture>());
        assert_eq!(format!("{error:#}"), "not shared: no planes");
        assert!(!anyhow::anyhow!("not visible").is::<CantCapture>());
    }

    #[test]
    fn waits_for_something_to_read() {
        use std::io::Write;
        let (mut near, far) = std::os::unix::net::UnixStream::pair().unwrap();
        assert!(!readable(&far, Duration::from_millis(1)));
        near.write_all(b"x").unwrap();
        assert!(readable(&far, Duration::from_millis(1)));
    }
}
