//! Phase-2 spike for the Linux port of `wall`: the real zero-copy capture join.
//!
//! Proves the path end to end on this machine (AMD, Xwayland):
//!   XComposite redirect → NameWindowPixmap → DRI3 `BuffersFromPixmap` (dma-buf
//!   fd + DRM modifier) → Vulkan import via wgpu-hal `texture_from_dmabuf_fd`
//!   → compute-copy into an `xgpui-gpu-interop` slot → gpui composites it.
//! No CPU readback of pixel data. XDamage paces recapture and lets us measure
//! the Xwayland occlusion throttle.
//!
//! Usage: `wall-dri3-spike <0xWINDOWID | name-substring>`
//! Honors $DISPLAY / $XAUTHORITY.

use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};
use gpui::{
    App, Bounds, Context, Corners, Render, Window, WindowBounds, WindowOptions, canvas, div,
    prelude::*, px, rgb, size,
};
use gpui_platform::application;
use xgpui_gpu_interop::wgpu;
use xgpui_gpu_interop::{AcquireError, EngineSurface, SurfaceDesc, SurfaceFormat, WgpuSurfaceTarget};

use wgpu::hal::api::Vulkan;
use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::protocol::composite::{ConnectionExt as _, Redirect};
use x11rb::protocol::damage::{ConnectionExt as _, ReportLevel};
use x11rb::protocol::dri3::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _, Window as XWindow};
use x11rb::rust_connection::RustConnection;

/// The DRM buffer backing an X11 window, as dma-buf plane(s). On AMD/Xwayland
/// this is typically 2 planes (color + DCC metadata) under one tiled modifier,
/// all referencing a single underlying allocation (the fds are dups).
struct Dmabuf {
    fds: Vec<std::os::unix::io::OwnedFd>,
    width: u32,
    height: u32,
    modifier: u64,
    strides: Vec<u32>,
    offsets: Vec<u32>,
    #[allow(dead_code)]
    depth: u8,
    #[allow(dead_code)]
    bpp: u8,
}

/// Connect to X, find the target window, redirect it, and pull its backing
/// pixmap out as a dma-buf. Returns the connection (owning the damage object)
/// alongside the buffer so the caller can pace on XDamage.
fn open_capture(target: &str) -> Result<(RustConnection, XWindow, Dmabuf, u32)> {
    let (conn, screen_num) = x11rb::connect(None).context("connect to X (check $DISPLAY/$XAUTHORITY)")?;
    let root = conn.setup().roots[screen_num].root;

    // Extensions.
    let dri3_ver = conn
        .dri3_query_version(1, 2)
        .context("dri3 query")?
        .reply()
        .context("dri3 not available")?;
    eprintln!("DRI3 version {}.{}", dri3_ver.major_version, dri3_ver.minor_version);
    if (dri3_ver.major_version, dri3_ver.minor_version) < (1, 2) {
        bail!("need DRI3 >= 1.2 for BuffersFromPixmap (got {}.{})", dri3_ver.major_version, dri3_ver.minor_version);
    }
    conn.composite_query_version(0, 4).context("composite query")?.reply().context("composite ext")?;
    let dmg = conn.damage_query_version(1, 1).context("damage query")?.reply().context("damage ext")?;
    eprintln!("XDamage version {}.{}", dmg.major_version, dmg.minor_version);

    let win = resolve_window(&conn, root, target)?;
    let geo = conn.get_geometry(win)?.reply().context("window geometry")?;
    eprintln!(
        "target window 0x{win:08x}  {}x{}  (name: {:?})",
        geo.width,
        geo.height,
        window_name(&conn, win).unwrap_or_default()
    );

    // Redirect the window so the compositor keeps an off-screen backing pixmap
    // even when it is occluded, then name that pixmap.
    conn.composite_redirect_window(win, Redirect::AUTOMATIC)
        .context("redirect")?
        .check()
        .context("redirect window (is another compositor already redirecting manually? Automatic should coexist)")?;
    let pixmap = conn.generate_id()?;
    conn.composite_name_window_pixmap(win, pixmap)?
        .check()
        .context("name window pixmap")?;

    let reply = dri3::buffers_from_pixmap(&conn, pixmap)?
        .reply()
        .context("BuffersFromPixmap")?;
    let nfd = reply.buffers.len();
    eprintln!(
        "BuffersFromPixmap: {nfd} plane(s)  {}x{}  depth={} bpp={}  modifier=0x{:016x}  strides={:?} offsets={:?}",
        reply.width, reply.height, reply.depth, reply.bpp, reply.modifier, reply.strides, reply.offsets
    );
    if nfd == 0 {
        bail!("BuffersFromPixmap returned no planes");
    }

    // Damage on the window to pace recapture / measure update rate.
    let damage = conn.generate_id()?;
    conn.damage_create(damage, win, ReportLevel::NON_EMPTY)?
        .check()
        .context("damage create")?;
    conn.flush()?;

    let buf = Dmabuf {
        fds: reply.buffers,
        width: reply.width as u32,
        height: reply.height as u32,
        modifier: reply.modifier,
        strides: reply.strides,
        offsets: reply.offsets,
        depth: reply.depth,
        bpp: reply.bpp,
    };
    Ok((conn, win, buf, damage))
}

fn resolve_window(conn: &RustConnection, root: XWindow, target: &str) -> Result<XWindow> {
    if let Some(hex) = target.strip_prefix("0x") {
        let id = u32::from_str_radix(hex, 16).context("parse window id")?;
        return Ok(id);
    }
    // Search the tree for a mapped window whose name contains `target`.
    let mut stack = vec![root];
    let mut best: Option<(XWindow, u32)> = None; // prefer the largest match
    while let Some(w) = stack.pop() {
        if let Ok(tree) = conn.query_tree(w)?.reply() {
            for &child in &tree.children {
                stack.push(child);
            }
        }
        if let Some(name) = window_name(conn, w) {
            if name.to_lowercase().contains(&target.to_lowercase()) {
                if let Ok(attrs) = conn.get_window_attributes(w)?.reply() {
                    if attrs.map_state == x11rb::protocol::xproto::MapState::VIEWABLE {
                        if let Ok(geo) = conn.get_geometry(w)?.reply() {
                            let area = geo.width as u32 * geo.height as u32;
                            if best.map_or(true, |(_, a)| area > a) {
                                best = Some((w, area));
                            }
                        }
                    }
                }
            }
        }
    }
    best.map(|(w, _)| w).context(format!("no viewable window matching {target:?}"))
}

fn window_name(conn: &RustConnection, w: XWindow) -> Option<String> {
    // Try _NET_WM_NAME (UTF-8) then WM_NAME.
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
    if r.value.is_empty() {
        None
    } else {
        Some(String::from_utf8_lossy(&r.value).into_owned())
    }
}

/// Owns the X connection, the GPU engine, and the imported texture. Runs the
/// capture→copy→present loop forever on its own thread.
fn start_engine(target: String, report: mpsc::Sender<String>) -> Result<(EngineSurface, u32, u32)> {
    let (conn, _win, buf, damage) = open_capture(&target)?;
    let (w, h) = (buf.width, buf.height);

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
    eprintln!("engine adapter: {:?}", adapter.get_info());

    let needed = wgpu::Features::VULKAN_EXTERNAL_MEMORY_FD | wgpu::Features::VULKAN_EXTERNAL_MEMORY_DMA_BUF;
    if !adapter.features().contains(needed) {
        bail!(
            "adapter lacks required features; has FD={} DMA_BUF={}",
            adapter.features().contains(wgpu::Features::VULKAN_EXTERNAL_MEMORY_FD),
            adapter.features().contains(wgpu::Features::VULKAN_EXTERNAL_MEMORY_DMA_BUF),
        );
    }
    // Create the engine device ourselves with BOTH external-memory features, so
    // the interop slot sharing (opaque-fd) and our dma-buf import both work.
    let (device, queue) = gpui::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("dri3-engine"),
        required_features: needed,
        required_limits: wgpu::Limits::default(),
        ..Default::default()
    }))
    .context("request_device with external-memory features")?;

    let mut tgt = WgpuSurfaceTarget::new(
        SurfaceDesc { width: w, height: h, format: SurfaceFormat::Rgba16FloatLinearP3, slots: 3 },
        &device,
        &queue,
    )?;
    let surface = tgt.surface().clone();

    // Import the window's dma-buf as a sampled texture (zero-copy; aliases the
    // compositor's backing memory, which updates in place).
    let imported = import_dmabuf(&device, &buf).context("import dma-buf")?;
    drop(buf); // fds dup'd into Vulkan; originals closed here

    let copy = make_copy_pipeline(&device);

    std::thread::spawn(move || {
        let src_view = imported.create_view(&Default::default());
        let start = Instant::now();
        let mut frame: u64 = 0;
        let mut probed = false;
        let mut damage_events: u64 = 0;
        let mut last_report = Instant::now();
        loop {
            frame += 1;

            // Prove the import carries real pixels, independent of whether the
            // gpui window is visible.
            if !probed && frame >= 5 {
                probed = true;
                match readback_nonblack(&device, &queue, &imported, w, h) {
                    Ok((pct, luma)) => {
                        let _ = report.send(format!("READBACK of imported dma-buf: {pct:.1}% non-black, mean luma {luma:.1}/255"));
                    }
                    Err(e) => {
                        let _ = report.send(format!("READBACK failed: {e:#}"));
                    }
                }
            }

            // Drain + acknowledge damage; count update notifications.
            while let Ok(Some(ev)) = conn.poll_for_event() {
                if let Event::DamageNotify(_) = ev {
                    damage_events += 1;
                }
            }
            let _ = conn.damage_subtract(damage, 0u32, 0u32);
            let _ = conn.flush();

            if last_report.elapsed() >= Duration::from_secs(1) {
                let s = tgt.surface().stats();
                let dps = damage_events as f64 / last_report.elapsed().as_secs_f64();
                let _ = report.send(format!(
                    "t={:5.1}s  frames={frame}  damage/s={dps:6.1}  presents={} composited={} unshown={} would_block={}",
                    start.elapsed().as_secs_f32(), s.presents, s.composited, s.unshown, s.would_block
                ));
                damage_events = 0;
                last_report = Instant::now();
            }

            let slot = match tgt.surface().acquire() {
                Ok(s) => s,
                Err(AcquireError::WouldBlock) => {
                    std::thread::sleep(Duration::from_millis(2));
                    continue;
                }
                Err(e) => {
                    let _ = report.send(format!("acquire failed: {e}"));
                    break;
                }
            };
            let dst = match tgt.texture(&slot) {
                Ok(t) => t,
                Err(e) => {
                    let _ = report.send(format!("texture failed: {e}"));
                    break;
                }
            };
            let cmd = encode_copy(&device, &copy, &src_view, &dst, w, h);
            if let Err(e) = tgt.present(slot, [cmd]) {
                let _ = report.send(format!("present failed: {e}"));
                break;
            }
            if let Some(reason) = tgt.surface().unsupported() {
                let _ = report.send(format!("compositor cannot import slots: {}", reason.reason()));
                break;
            }
            tgt.surface().wait_composited(Duration::from_millis(100));
        }
    });

    Ok((surface, w, h))
}

/// Find the first memory type allowed by `bits`.
unsafe fn find_memory_type(
    instance: &ash::Instance,
    phys: ash::vk::PhysicalDevice,
    bits: u32,
) -> Option<u32> {
    let props = unsafe { instance.get_physical_device_memory_properties(phys) };
    (0..props.memory_type_count).find(|&i| bits & (1 << i) != 0)
}

/// Import the window's (possibly multi-plane, DCC-compressed) dma-buf as a
/// sampled wgpu texture. wgpu-hal's `texture_from_dmabuf_fd` is single-plane
/// only, so for AMD's 2-plane tiled modifiers we build the VkImage ourselves
/// in raw ash with explicit plane layouts, then wrap it via `texture_from_raw`.
/// Zero-copy: the image aliases the compositor's backing allocation.
fn import_dmabuf(device: &wgpu::Device, buf: &Dmabuf) -> Result<wgpu::Texture> {
    use ash::vk;
    use std::os::unix::io::IntoRawFd;

    // X backing pixmaps for 24/32-bit visuals are BGRA (little-endian ARGB).
    let format = wgpu::TextureFormat::Bgra8UnormSrgb;
    let vk_format = vk::Format::B8G8R8A8_SRGB;
    let size = wgpu::Extent3d { width: buf.width, height: buf.height, depth_or_array_layers: 1 };

    let hal_tex = unsafe {
        let hal_device = device
            .as_hal::<Vulkan>()
            .context("vulkan hal device (is this a Vulkan adapter?)")?;
        let raw: &ash::Device = hal_device.raw_device();
        let instance: &ash::Instance = hal_device.shared_instance().raw_instance();
        let phys = hal_device.raw_physical_device();

        // One plane layout per plane the X server reported.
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
        let image = raw
            .create_image(&image_info, None)
            .map_err(|e| anyhow::anyhow!("create_image (modifier 0x{:016x}): {e:?}", buf.modifier))?;

        let req = raw.get_image_memory_requirements(image);

        // All planes share one allocation on AMD; import from plane 0's fd.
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
                bail!("no memory type for imported dma-buf (bits {bits:#x})");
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
            Ok(m) => m, // vkAllocateMemory consumed fd0 on success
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
            label: Some("dri3-import"),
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

    let tex = unsafe {
        device.create_texture_from_hal::<Vulkan>(
            hal_tex,
            &wgpu::TextureDescriptor {
                label: Some("dri3-import"),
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
    };
    Ok(tex)
}

/// One-shot CPU readback of the imported (BGRA8) texture: proves the dma-buf
/// import carries real, non-black content regardless of whether the gpui
/// window is visible. Returns (non-black %, mean luma 0..255).
fn readback_nonblack(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    tex: &wgpu::Texture,
    w: u32,
    h: u32,
) -> Result<(f32, f32)> {
    let bpr = (w * 4).div_ceil(256) * 256; // 256-byte row alignment
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("readback"),
        size: (bpr * h) as u64,
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let mut enc = device.create_command_encoder(&Default::default());
    enc.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture: tex,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(bpr),
                rows_per_image: Some(h),
            },
        },
        wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
    );
    queue.submit([enc.finish()]);
    let (tx, rx) = std::sync::mpsc::channel();
    buffer.slice(..).map_async(wgpu::MapMode::Read, move |r| {
        let _ = tx.send(r);
    });
    device
        .poll(wgpu::PollType::Wait { submission_index: None, timeout: None })
        .ok();
    rx.recv().context("map channel")?.context("map_async")?;
    let data = buffer.slice(..).get_mapped_range().context("get_mapped_range")?;
    let (mut nonblack, mut sum, mut count) = (0u64, 0u64, 0u64);
    for y in 0..h {
        let row = &data[(y * bpr) as usize..];
        for x in 0..w {
            let p = &row[(x * 4) as usize..];
            let (b, g, r) = (p[0] as u64, p[1] as u64, p[2] as u64);
            if b > 8 || g > 8 || r > 8 {
                nonblack += 1;
            }
            sum += (b + g + r) / 3;
            count += 1;
        }
    }
    let pct = 100.0 * nonblack as f32 / count as f32;
    let luma = sum as f32 / count as f32;
    Ok((pct, luma))
}

struct CopyPipeline {
    pipeline: wgpu::ComputePipeline,
    layout: wgpu::BindGroupLayout,
}

fn make_copy_pipeline(device: &wgpu::Device) -> CopyPipeline {
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("copy"),
        source: wgpu::ShaderSource::Wgsl(
            r#"
            @group(0) @binding(0) var src: texture_2d<f32>;
            @group(0) @binding(1) var dst: texture_storage_2d<rgba16float, write>;
            @compute @workgroup_size(8, 8)
            fn main(@builtin(global_invocation_id) id: vec3<u32>) {
                let dim = textureDimensions(dst);
                if (id.x >= dim.x || id.y >= dim.y) { return; }
                // X pixmaps share wgpu's top-left origin: no Y-flip.
                let c = textureLoad(src, vec2<i32>(id.xy), 0);
                textureStore(dst, vec2<i32>(id.xy), c);
            }
            "#
            .into(),
        ),
    });
    let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("copy"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::COMPUTE,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: false },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::COMPUTE,
                ty: wgpu::BindingType::StorageTexture {
                    access: wgpu::StorageTextureAccess::WriteOnly,
                    format: wgpu::TextureFormat::Rgba16Float,
                    view_dimension: wgpu::TextureViewDimension::D2,
                },
                count: None,
            },
        ],
    });
    let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("copy"),
        bind_group_layouts: &[Some(&layout)],
        immediate_size: 0,
    });
    let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
        label: Some("copy"),
        layout: Some(&pipeline_layout),
        module: &shader,
        entry_point: Some("main"),
        compilation_options: Default::default(),
        cache: None,
    });
    CopyPipeline { pipeline, layout }
}

fn encode_copy(
    device: &wgpu::Device,
    cp: &CopyPipeline,
    src_view: &wgpu::TextureView,
    dst: &wgpu::Texture,
    w: u32,
    h: u32,
) -> wgpu::CommandBuffer {
    let dst_view = dst.create_view(&Default::default());
    let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("copy"),
        layout: &cp.layout,
        entries: &[
            wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(src_view) },
            wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&dst_view) },
        ],
    });
    let mut encoder = device.create_command_encoder(&Default::default());
    {
        let mut pass = encoder.begin_compute_pass(&Default::default());
        pass.set_pipeline(&cp.pipeline);
        pass.set_bind_group(0, &bind, &[]);
        pass.dispatch_workgroups(w.div_ceil(8), h.div_ceil(8), 1);
    }
    encoder.finish()
}

struct Root {
    surface: EngineSurface,
    w: f32,
    h: f32,
}

impl Render for Root {
    fn render(&mut self, window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        window.request_animation_frame();
        let surface = self.surface.clone();
        div().size_full().bg(rgb(0x101014)).child(
            canvas(
                move |_bounds, _window, _cx| {},
                move |bounds, _prepaint, window, cx| {
                    surface.paint(window, cx, bounds, Corners::default());
                },
            )
            .size_full(),
        )
    }
}

fn main() -> Result<()> {
    let target = std::env::args().nth(1).context("usage: wall-dri3-spike <0xWINDOWID | name-substring>")?;
    let (tx, rx) = mpsc::channel::<String>();
    std::thread::spawn(move || {
        for line in rx {
            eprintln!("{line}");
        }
    });

    // Build the engine on the main thread first so capture errors surface
    // before we open a window.
    let (surface, w, h) = start_engine(target, tx)?;
    let (w, h) = (w as f32, h as f32);

    application().run(move |cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(w), px(h)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            |_window, cx| cx.new(|_cx| Root { surface, w, h }),
        )
        .unwrap();
        cx.activate(true);
    });
    Ok(())
}
