//! Windows capture backend.
//!
//! Windows.Graphics.Capture hands us each frame of a client's window as a Direct3D 11
//! texture, even while it's behind other windows. We copy the client area of that into a
//! texture shared with a wgpu/Direct3D 12 device, and a compute pass scales it into an
//! `xgpui-gpu-interop` slot that gpui composites as the tile. No CPU readback.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, mpsc};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};
use wgpu::hal::api::Dx12;
use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::{
    Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::{
    CloseHandle, GENERIC_ALL, HANDLE, HMODULE, HWND, LPARAM, LUID, POINT, RECT,
};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BOX, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC,
    D3D11CreateDevice, ID3D11Device, ID3D11Device1, ID3D11Device5, ID3D11DeviceContext,
    ID3D11DeviceContext4, ID3D11Fence, ID3D11Multithread, ID3D11Texture2D,
};
use windows::Win32::Graphics::Direct3D12::{
    D3D12_FENCE_FLAG_SHARED, D3D12_HEAP_FLAG_SHARED, D3D12_HEAP_PROPERTIES,
    D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_TEXTURE2D,
    D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, D3D12_RESOURCE_FLAG_ALLOW_SIMULTANEOUS_ACCESS,
    D3D12_RESOURCE_STATE_COMMON, ID3D12DeviceChild, ID3D12Fence, ID3D12Resource,
};
use windows::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM_SRGB, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter1, IDXGIDevice, IDXGIFactory1,
};
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetWindowDpiAwarenessContext,
    SetThreadDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClientRect, GetForegroundWindow, GetWindowTextW, GetWindowThreadProcessId,
    IsIconic, IsWindow, IsWindowVisible, SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOSIZE, SetWindowPos,
};
use windows::core::{BOOL, Interface, PCWSTR, factory};
use xgpui_gpu_interop::wgpu;
use xgpui_gpu_interop::{AcquireError, SurfaceDesc, SurfaceFormat, WgpuSurfaceTarget};

use super::shared::{CopyPipeline, Crop, Pace, Tile};

/// How many frames Windows can have ready before we take them.
const POOL: i32 = 2;
/// How often to check whether we should stop, while the client draws nothing.
const IDLE: Duration = Duration::from_millis(50);
/// What cork's relay puts before the PID in a client's title.
const TITLE: &str = "Asheron's Call #";

/// A client's window handle, as a number so it can cross threads.
pub(super) type Window = isize;

fn hwnd(window: Window) -> HWND {
    HWND(window as *mut _)
}

/// The GPU, through both versions of Direct3D: capturing needs 11, and wgpu uses 12.
#[derive(Clone)]
pub(super) struct Engine {
    device: wgpu::Device,
    queue: wgpu::Queue,
    d3d11: ID3D11Device,
    context: ID3D11DeviceContext4,
    /// `d3d11`, as Windows.Graphics.Capture wants it.
    capture: IDirect3DDevice,
}

// SAFETY: Direct3D 11 devices can be used from any thread, and so can the context once
// it's multithread protected, which `new` sees to. The last one is just the device again.
unsafe impl Send for Engine {}

impl Engine {
    pub(super) fn new() -> Result<Self> {
        unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.context("start the Windows Runtime")?;
        if !GraphicsCaptureSession::IsSupported()? {
            bail!("this version of Windows can't capture windows");
        }
        let (d3d11, context, device, queue) = first_gpu()?;
        // Every client's thread uses it, and so does Windows.
        let _ = unsafe {
            d3d11
                .cast::<ID3D11Multithread>()?
                .SetMultithreadProtected(true)
        };
        let dxgi: IDXGIDevice = d3d11.cast()?;
        let capture = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi) }?.cast()?;
        Ok(Self {
            device,
            queue,
            d3d11,
            context: context.cast().context("Direct3D 11.4 is required")?,
            capture,
        })
    }

    /// Have the GPU's Direct3D 12 queue do this after what's been submitted to it.
    fn with_queue<T>(
        &self,
        run: impl FnOnce(
            &windows::Win32::Graphics::Direct3D12::ID3D12CommandQueue,
        ) -> windows::core::Result<T>,
    ) -> Result<T> {
        let queue = unsafe { self.queue.as_hal::<Dx12>() }.context("wgpu isn't on Direct3D 12")?;
        Ok(run(queue.as_raw())?)
    }
}

/// The first GPU that can do Direct3D 11, which is how gpui picks its own, and 12. Ours has
/// to be the same to share textures with it, and the interop crate says if it isn't.
///
/// That can happen without a real GPU. Windows then has two software ones, and wgpu leaves
/// out the one that gpui takes.
fn first_gpu() -> Result<(ID3D11Device, ID3D11DeviceContext, wgpu::Device, wgpu::Queue)> {
    let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1() }?;
    let adapters = (0..).map_while(|i| unsafe { factory.EnumAdapters1(i) }.ok());
    for adapter in adapters {
        let adapter: IDXGIAdapter1 = adapter;
        let (mut device, mut context) = (None, None);
        let created = unsafe {
            D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
        };
        if let (Ok(()), Some(device), Some(context)) = (created, device, context) {
            let luid = unsafe { adapter.GetDesc1() }?.AdapterLuid;
            if let Some((wgpu_device, queue)) = same_gpu(luid)? {
                return Ok((device, context, wgpu_device, queue));
            }
        }
    }
    bail!("no GPU can do both Direct3D 11 and 12")
}

/// A wgpu device on the GPU with this ID, if it can do Direct3D 12.
fn same_gpu(luid: LUID) -> Result<Option<(wgpu::Device, wgpu::Queue)>> {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends: wgpu::Backends::DX12,
        flags: wgpu::InstanceFlags::default(),
        memory_budget_thresholds: Default::default(),
        backend_options: Default::default(),
        display: None,
    });
    for adapter in gpui::block_on(instance.enumerate_adapters(wgpu::Backends::DX12)) {
        let matches = unsafe { adapter.as_hal::<Dx12>() }
            .and_then(|adapter| unsafe { adapter.as_raw().GetDesc1() }.ok())
            .is_some_and(|desc| desc.AdapterLuid == luid);
        if matches {
            return WgpuSurfaceTarget::request_device(&adapter).map(Some);
        }
    }
    Ok(None)
}

/// A handle that's closed when dropped.
struct Handle(HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// Keeps the two versions of Direct3D from using a shared texture at once. Each step on
/// one side waits for the last on the other.
struct Turns {
    ours: ID3D12Fence,
    theirs: ID3D11Fence,
    last: u64,
}

impl Turns {
    fn new(engine: &Engine) -> Result<Self> {
        let hal = unsafe { engine.device.as_hal::<Dx12>() }.context("no Direct3D 12 device")?;
        let device = hal.raw_device();
        let ours: ID3D12Fence = unsafe { device.CreateFence(0, D3D12_FENCE_FLAG_SHARED) }?;
        let shared: ID3D12DeviceChild = ours.cast()?;
        let handle =
            unsafe { device.CreateSharedHandle(&shared, None, GENERIC_ALL.0, PCWSTR::null()) }?;
        let handle = Handle(handle);
        let mut theirs: Option<ID3D11Fence> = None;
        unsafe {
            engine
                .d3d11
                .cast::<ID3D11Device5>()?
                .OpenSharedFence(handle.0, &mut theirs)
        }?;
        Ok(Self {
            ours,
            theirs: theirs.context("no shared fence")?,
            last: 0,
        })
    }
}

/// A copy of the client area in the window's last frame that both versions of Direct3D can use.
struct Shared {
    d3d11: ID3D11Texture2D,
    view: wgpu::TextureView,
    _d3d12: wgpu::Texture,
    size: (u32, u32),
}

impl Shared {
    fn new(engine: &Engine, (width, height): (u32, u32)) -> Result<Self> {
        let hal = unsafe { engine.device.as_hal::<Dx12>() }.context("no Direct3D 12 device")?;
        let device = hal.raw_device();
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: width.into(),
            Height: height,
            DepthOrArraySize: 1,
            MipLevels: 1,
            // The window's pixels as they are, but read as linear light for scaling.
            Format: DXGI_FORMAT_B8G8R8A8_UNORM_SRGB,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET
                | D3D12_RESOURCE_FLAG_ALLOW_SIMULTANEOUS_ACCESS,
            ..Default::default()
        };
        let mut resource: Option<ID3D12Resource> = None;
        unsafe {
            device.CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_SHARED,
                &desc,
                D3D12_RESOURCE_STATE_COMMON,
                None,
                &mut resource,
            )
        }
        .context("create a shared texture")?;
        let resource = resource.context("no shared texture")?;
        let child: ID3D12DeviceChild = resource.cast()?;
        let handle =
            unsafe { device.CreateSharedHandle(&child, None, GENERIC_ALL.0, PCWSTR::null()) }?;
        let handle = Handle(handle);
        let d3d11: ID3D11Texture2D = unsafe {
            engine
                .d3d11
                .cast::<ID3D11Device1>()?
                .OpenSharedResource1(handle.0)
        }
        .context("open the shared texture")?;

        let format = wgpu::TextureFormat::Bgra8UnormSrgb;
        let extent = wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        };
        // SAFETY: the texture was just made on this device, with this description, and
        // `Turns` keeps Direct3D 11 off it while wgpu reads it.
        let texture = unsafe {
            let raw = wgpu::hal::dx12::Device::texture_from_raw(
                resource,
                format,
                wgpu::TextureDimension::D2,
                extent,
                1,
                1,
            );
            engine.device.create_texture_from_hal::<Dx12>(
                raw,
                &wgpu::TextureDescriptor {
                    label: Some("wall-import"),
                    size: extent,
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format,
                    usage: wgpu::TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                },
                wgpu::TextureUses::UNINITIALIZED,
            )
        };
        Ok(Self {
            d3d11,
            view: texture.create_view(&Default::default()),
            _d3d12: texture,
            size: (width, height),
        })
    }
}

/// The frames of one window. Ends the capture when dropped.
struct Session {
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    /// Hears about each frame, and stops being sent to when the window closes.
    arrived: mpsc::Receiver<()>,
    size: SizeInt32,
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

impl Session {
    fn new(engine: &Engine, window: Window) -> Result<Self> {
        let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
        let item: GraphicsCaptureItem = unsafe { interop.CreateForWindow(hwnd(window)) }?;
        let size = item.Size()?;
        // Unlike the plain one, this doesn't need a message loop on our thread.
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &engine.capture,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            POOL,
            size,
        )?;
        let (sender, arrived) = mpsc::channel();
        pool.FrameArrived(&TypedEventHandler::new(move |_, _| {
            let _ = sender.send(());
            Ok(())
        }))?;
        let session = pool.CreateCaptureSession(&item)?;
        // The game draws its own pointer. Older versions of Windows can't leave out the
        // border, which is only a yellow line around the real window.
        let _ = session.SetIsCursorCaptureEnabled(false);
        let _ = session.SetIsBorderRequired(false);
        session.StartCapture().context("start capturing")?;
        Ok(Self {
            pool,
            session,
            arrived,
            size,
        })
    }

    /// The latest frame, once there's a new one.
    fn next(&mut self, engine: &Engine) -> Result<Option<Direct3D11CaptureFrame>> {
        let _ = self.arrived.recv_timeout(IDLE);
        while self.arrived.try_recv().is_ok() {}
        let mut latest = None;
        while let Ok(frame) = self.pool.TryGetNextFrame() {
            latest = Some(frame);
        }
        let Some(frame) = latest else {
            return Ok(None);
        };
        let size = frame.ContentSize()?;
        if size != self.size && size.Width > 0 && size.Height > 0 {
            // This one is cut off, or has garbage around it. The next one won't.
            drop(frame);
            self.size = size;
            self.pool.Recreate(
                &engine.capture,
                DirectXPixelFormat::B8G8R8A8UIntNormalized,
                POOL,
                size,
            )?;
            return Ok(None);
        }
        Ok(Some(frame))
    }
}

/// Where a tile's picture goes, for one size of the client and whether it's being played.
struct Bound {
    target: WgpuSurfaceTarget,
    crop: wgpu::Buffer,
    slot_size: (u32, u32),
    /// What this was made for: the client area's size, and whether the client is being
    /// played.
    made_for: ((u32, u32), bool),
    /// Whether the UI has this one's surface, with a frame in it.
    shown: bool,
}

impl Bound {
    fn new(engine: &Engine, size: (u32, u32), playing: bool) -> Result<Self> {
        let (width, height) = size;
        let slot = super::output_size((width.into(), height.into()), playing);
        let slot = (slot.0 as u32, slot.1 as u32);
        let target = WgpuSurfaceTarget::new(
            SurfaceDesc {
                width: slot.0,
                height: slot.1,
                format: SurfaceFormat::Rgba16FloatLinearP3,
                slots: 3,
            },
            &engine.device,
            &engine.queue,
        )?;
        // All of it, as only the client area was copied.
        let crop = Crop::new(size, (0, 0), size, slot);
        Ok(Self {
            target,
            crop: crop.upload(&engine.device, &engine.queue),
            slot_size: slot,
            made_for: (size, playing),
            shown: false,
        })
    }
}

/// Capture `window` until told to stop, or it closes.
pub(super) fn capture_loop(
    engine: &Engine,
    window: Window,
    tile: &Tile,
    stop: &AtomicBool,
    wanted: &Mutex<((f64, f64), bool)>,
) -> Result<()> {
    unsafe {
        RoInitialize(RO_INIT_MULTITHREADED)?;
        SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    put_behind_us(window);
    let mut session = Session::new(engine, window)?;
    let mut turns = Turns::new(engine)?;
    let copy = CopyPipeline::new(&engine.device);
    let mut shared: Option<Shared> = None;
    // The client area that's in `shared`.
    let mut copied: Option<Area> = None;
    let mut bound: Option<Bound> = None;
    // What was bound before, whose last frame stays up until there's a new one.
    let mut replaced: Option<Bound> = None;
    let mut pace = Pace::new(Instant::now());

    while !stop.load(Ordering::Relaxed) {
        if !unsafe { IsWindow(Some(hwnd(window))) }.as_bool() {
            return Ok(());
        }
        let playing = wanted.lock().unwrap().1;
        let frame = session.next(engine)?;
        if let Some(frame) = &frame {
            let access: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
            let texture: ID3D11Texture2D = unsafe { access.GetInterface() }?;
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            unsafe { texture.GetDesc(&mut desc) };
            let whole = (desc.Width, desc.Height);
            // Without an area inside this frame, the last picture is kept.
            if let Some(area) = Area::inside(client_area(window), copied, whole) {
                if shared
                    .as_ref()
                    .is_none_or(|shared| shared.size != area.size)
                {
                    shared = Some(Shared::new(engine, area.size)?);
                    // The game may bring its window to the front when it resizes it.
                    put_behind_us(window);
                }
                let shared = shared.as_ref().unwrap();
                unsafe {
                    // Not while the last frame is still being read.
                    engine.context.Wait(&turns.theirs, turns.last)?;
                    engine.context.CopySubresourceRegion(
                        &shared.d3d11,
                        0,
                        0,
                        0,
                        0,
                        &texture,
                        0,
                        Some(&area.region()),
                    );
                    turns.last += 1;
                    engine.context.Signal(&turns.theirs, turns.last)?;
                    engine.context.Flush();
                }
                copied = Some(area);
            }
        }
        let Some(shared) = &shared else {
            continue;
        };
        // Going to or from being played changes the size we show even an old frame at.
        let make_for = (shared.size, playing);
        let current = bound.as_ref().map(|bound| bound.made_for);
        if current != Some(make_for) {
            let old = bound.replace(Bound::new(engine, shared.size, playing)?);
            if old.as_ref().is_some_and(|old| old.shown) {
                replaced = old;
            }
        } else if frame.is_none() && bound.as_ref().is_some_and(|bound| bound.shown) {
            continue;
        }
        // It goes back to Windows, which has only a few.
        drop(frame);
        let b = bound.as_mut().unwrap();

        let slot = loop {
            match b.target.surface().acquire() {
                Ok(slot) => break slot,
                Err(AcquireError::WouldBlock) if stop.load(Ordering::Relaxed) => return Ok(()),
                Err(AcquireError::WouldBlock) => std::thread::sleep(Duration::from_millis(2)),
                Err(error) => bail!("acquire slot: {error}"),
            }
        };
        let texture = b.target.texture(&slot).context("slot texture")?;
        let commands = copy.encode(&engine.device, &shared.view, &b.crop, &texture, b.slot_size);
        engine.with_queue(|queue| unsafe { queue.Wait(&turns.ours, turns.last) })?;
        b.target.present(slot, [commands]).context("present")?;
        turns.last += 1;
        engine.with_queue(|queue| unsafe { queue.Signal(&turns.ours, turns.last) })?;
        tile.presented();
        if !b.shown {
            // Not before now: without a frame, the tile would flash black.
            tile.show(b.target.surface(), None);
            b.shown = true;
            drop(replaced.take());
        }
        if let Some(reason) = b.target.surface().unsupported() {
            return Err(reason.into());
        }
        // Pace to the display; also throttles us when the tile is hidden.
        b.target
            .surface()
            .wait_composited(Duration::from_millis(100));
        // Which can be faster than we want.
        std::thread::sleep(pace.wait(Instant::now()));
    }
    Ok(())
}

/// Put a client's window right behind ours, if ours is in front. Cork opens clients without
/// activating them, but Windows still puts them on top. As we stay the active window,
/// clicking on us wouldn't bring us back.
fn put_behind_us(window: Window) {
    unsafe {
        let front = GetForegroundWindow();
        let mut pid = 0;
        GetWindowThreadProcessId(front, Some(&mut pid));
        if pid == std::process::id() {
            let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS;
            let _ = SetWindowPos(hwnd(window), Some(front), 0, 0, 0, 0, flags);
        }
    }
}

/// The client area in a frame of its window, in the frame's pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Area {
    origin: (i32, i32),
    size: (u32, u32),
}

impl Area {
    /// The one to copy from a frame of this size: `now`, or else `last`, if it's inside.
    /// Direct3D 11 mustn't be asked for anything outside.
    fn inside(now: Option<Self>, last: Option<Self>, frame: (u32, u32)) -> Option<Self> {
        let fits = |area: &Self| area.fits(frame);
        now.filter(fits).or(last.filter(fits))
    }

    /// Where to copy from. Only for an area that fits its frame.
    fn region(&self) -> D3D11_BOX {
        let (left, top) = (self.origin.0 as u32, self.origin.1 as u32);
        D3D11_BOX {
            left,
            top,
            front: 0,
            right: left + self.size.0,
            bottom: top + self.size.1,
            back: 1,
        }
    }

    /// Whether it's inside a frame of this size. It isn't for a moment when resizing.
    fn fits(&self, frame: (u32, u32)) -> bool {
        let fits = |start: i32, length: u32, whole: u32| {
            start >= 0 && i64::from(start) + i64::from(length) <= i64::from(whole)
        };
        fits(self.origin.0, self.size.0, frame.0) && fits(self.origin.1, self.size.1, frame.1)
    }
}

/// Leaves out the title bar and borders, which are in the frames.
fn client_area(window: Window) -> Option<Area> {
    let window = hwnd(window);
    let (mut client, mut frame, mut corner) = (RECT::default(), RECT::default(), POINT::default());
    unsafe {
        // A minimized window has none.
        if IsIconic(window).as_bool() {
            return None;
        }
        GetClientRect(window, &mut client).ok()?;
        ClientToScreen(window, &mut corner).ok().ok()?;
        DwmGetWindowAttribute(
            window,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&raw mut frame).cast(),
            size_of::<RECT>() as u32,
        )
        .ok()?;
    }
    // When Windows scales up the client, up to 2 pixels of the border end up in it.
    let itself = client_size(window.0 as Window, 0.0)?;
    let scaled = itself != (client.right.into(), client.bottom.into());
    let edge = if scaled { 2 } else { 0 };
    let size = (client.right - 2 * edge, client.bottom - 2 * edge);
    (size.0 > 0 && size.1 > 0).then_some(Area {
        origin: (corner.x - frame.left + edge, corner.y - frame.top + edge),
        size: (size.0 as u32, size.1 as u32),
    })
}

/// Client windows by PID, which cork's relay puts in their titles.
pub(super) fn find_windows() -> Result<Vec<(u32, Window)>, String> {
    let mut found: Vec<(u32, Window)> = Vec::new();
    unsafe { EnumWindows(Some(collect), LPARAM(&raw mut found as isize)) }
        .map_err(|error| format!("listing client windows: {error}"))?;
    Ok(found)
}

unsafe extern "system" fn collect(window: HWND, found: LPARAM) -> BOOL {
    let mut title = [0u16; 64];
    let length = unsafe { GetWindowTextW(window, &mut title) } as usize;
    let title = String::from_utf16_lossy(&title[..length]);
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(window, Some(&mut pid)) };
    if title_pid(&title) == Some(pid) && unsafe { IsWindowVisible(window) }.as_bool() {
        // SAFETY: `find_windows` passes this, and waits for us.
        let found = unsafe { &mut *(found.0 as *mut Vec<(u32, Window)>) };
        found.push((pid, window.0 as Window));
    }
    true.into()
}

fn title_pid(title: &str) -> Option<u32> {
    title.strip_prefix(TITLE)?.trim().parse().ok()
}

/// The size of the client area as the client itself sees it, which is what it expects
/// mouse positions in. Windows scales up the game on displays with small pixels.
pub(super) fn client_size(window: Window, _title_bar: f64) -> Option<(f64, f64)> {
    let window = hwnd(window);
    let mut client = RECT::default();
    unsafe {
        if IsIconic(window).as_bool() {
            return None;
        }
        let before = SetThreadDpiAwarenessContext(GetWindowDpiAwarenessContext(window));
        let measured = GetClientRect(window, &mut client);
        SetThreadDpiAwarenessContext(before);
        measured.ok()?;
    }
    let size = (f64::from(client.right), f64::from(client.bottom));
    (size.0 >= 1.0 && size.1 >= 1.0).then_some(size)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_pid_in_a_title() {
        assert_eq!(title_pid("Asheron's Call #1234"), Some(1234));
        assert_eq!(title_pid("Asheron's Call"), None);
        assert_eq!(title_pid("Asheron's Call #1234 - Notepad"), None);
    }

    #[test]
    fn notices_a_client_area_outside_the_frame() {
        let area = Area {
            origin: (8, 31),
            size: (800, 600),
        };
        assert!(area.fits((816, 639)));
        assert!(!area.fits((816, 630)));
        assert!(
            !Area {
                origin: (-1, 0),
                ..area
            }
            .fits((816, 639))
        );
    }

    #[test]
    fn keeps_the_last_client_area_when_the_new_one_is_outside_the_frame() {
        let area = |size| Area {
            origin: (8, 31),
            size,
        };
        let (old, new) = (area((800, 600)), area((1024, 768)));
        let frame = (1040, 807);
        assert_eq!(Area::inside(Some(new), Some(old), frame), Some(new));
        assert_eq!(Area::inside(None, Some(old), frame), Some(old));
        assert_eq!(Area::inside(Some(new), Some(old), (816, 639)), Some(old));
        assert_eq!(Area::inside(Some(new), Some(old), (160, 28)), None);
        assert_eq!(Area::inside(None, None, frame), None);
    }

    #[test]
    fn copies_just_the_client_area() {
        let region = Area {
            origin: (8, 31),
            size: (800, 600),
        }
        .region();
        assert_eq!((region.left, region.right), (8, 808));
        assert_eq!((region.top, region.bottom), (31, 631));
        assert_eq!((region.front, region.back), (0, 1));
    }
}
