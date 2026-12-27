//! Spike #1 for the Linux port of `wall`.
//!
//! Goal: prove the make-or-break — that an *external* GPU texture, rendered on
//! our own wgpu device, can be composited zero-copy inside a gpui (xgpui)
//! window on Linux. If this works, the rest of the Linux port (capturing real
//! Wine client windows into these slots) becomes tractable. If it can't be made
//! to work, we reconsider the UI framework before anything else.
//!
//! What it does: an "engine" thread renders an animated gradient into a
//! `WgpuSurfaceTarget` ring and presents each frame; the gpui view composites
//! the latest slot via `EngineSurface::paint`. No CPU copy of pixel data.

use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use gpui::{
    App, Bounds, Context, Corners, Render, Window, WindowBounds, WindowOptions, canvas, div,
    prelude::*, px, rgb, size,
};
use gpui_platform::application;
use xgpui_gpu_interop::wgpu;
use xgpui_gpu_interop::{AcquireError, EngineSurface, SurfaceDesc, SurfaceFormat, WgpuSurfaceTarget};

const W: u32 = 640;
const H: u32 = 400;

/// Build an "engine" wgpu device on a Vulkan GPU and start a thread that renders
/// an animated gradient into the surface ring forever. Returns the
/// `EngineSurface` the UI composites.
fn start_engine() -> Result<EngineSurface> {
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

    let (device, queue) = WgpuSurfaceTarget::request_device(&adapter)?;

    let mut target = WgpuSurfaceTarget::new(
        SurfaceDesc {
            width: W,
            height: H,
            format: SurfaceFormat::Rgba16FloatLinearP3,
            slots: 3,
        },
        &device,
        &queue,
    )?;
    let surface = target.surface().clone();

    std::thread::spawn(move || {
        let gp = make_gradient_pipeline(&device);
        let start = Instant::now();
        let mut frame: u64 = 0;
        loop {
            frame += 1;
            if frame % 60 == 0 {
                let s = target.surface().stats();
                eprintln!(
                    "frame {frame}: presents={} composited={} unshown={} would_block={}",
                    s.presents, s.composited, s.unshown, s.would_block
                );
            }
            let slot = match target.surface().acquire() {
                Ok(slot) => slot,
                Err(AcquireError::WouldBlock) => {
                    std::thread::sleep(Duration::from_millis(2));
                    continue;
                }
                Err(e) => {
                    eprintln!("engine: acquire failed: {e}");
                    break;
                }
            };
            let texture = match target.texture(&slot) {
                Ok(t) => t,
                Err(e) => {
                    eprintln!("engine: texture failed: {e}");
                    break;
                }
            };
            let t = start.elapsed().as_secs_f32();
            let cmd = encode_gradient(&device, &gp, &texture, t);
            if let Err(e) = target.present(slot, [cmd]) {
                eprintln!("engine: present failed: {e}");
                break;
            }
            if let Some(reason) = target.surface().unsupported() {
                eprintln!("engine: compositor cannot import slots: {}", reason.reason());
                break;
            }
            // Pace to the display; returns false while the window is hidden.
            target.surface().wait_composited(Duration::from_millis(100));
        }
    });

    Ok(surface)
}

struct GradientPipeline {
    pipeline: wgpu::ComputePipeline,
    layout: wgpu::BindGroupLayout,
}

fn make_gradient_pipeline(device: &wgpu::Device) -> GradientPipeline {
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("gradient"),
        source: wgpu::ShaderSource::Wgsl(
            r#"
            struct U { t: f32, w: f32, h: f32, _pad: f32 };
            @group(0) @binding(0) var slot: texture_storage_2d<rgba16float, write>;
            @group(0) @binding(1) var<uniform> u: U;
            @compute @workgroup_size(8, 8)
            fn main(@builtin(global_invocation_id) id: vec3<u32>) {
                let dim = textureDimensions(slot);
                if (id.x >= dim.x || id.y >= dim.y) { return; }
                let uv = vec2<f32>(f32(id.x) / u.w, f32(id.y) / u.h);
                let r = 0.5 + 0.5 * sin(u.t + uv.x * 6.2831);
                let g = 0.5 + 0.5 * sin(u.t * 1.3 + uv.y * 6.2831);
                let b = 0.5 + 0.5 * sin(u.t * 0.7 + (uv.x + uv.y) * 3.1415);
                textureStore(slot, vec2<i32>(id.xy), vec4<f32>(r, g, b, 1.0));
            }
            "#
            .into(),
        ),
    });
    let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("gradient"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::COMPUTE,
                ty: wgpu::BindingType::StorageTexture {
                    access: wgpu::StorageTextureAccess::WriteOnly,
                    format: wgpu::TextureFormat::Rgba16Float,
                    view_dimension: wgpu::TextureViewDimension::D2,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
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
        label: Some("gradient"),
        bind_group_layouts: &[Some(&layout)],
        immediate_size: 0,
    });
    let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
        label: Some("gradient"),
        layout: Some(&pipeline_layout),
        module: &shader,
        entry_point: Some("main"),
        compilation_options: Default::default(),
        cache: None,
    });
    GradientPipeline { pipeline, layout }
}

fn encode_gradient(
    device: &wgpu::Device,
    gp: &GradientPipeline,
    texture: &wgpu::Texture,
    t: f32,
) -> wgpu::CommandBuffer {
    // A fresh, pre-mapped uniform per frame keeps the command buffer
    // self-contained (we don't hold the queue here).
    let u = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("gradient-u"),
        size: 16,
        usage: wgpu::BufferUsages::UNIFORM,
        mapped_at_creation: true,
    });
    {
        let data = [t, W as f32, H as f32, 0.0f32];
        let bytes = unsafe {
            std::slice::from_raw_parts(data.as_ptr() as *const u8, std::mem::size_of_val(&data))
        };
        u.slice(..).get_mapped_range_mut().unwrap().copy_from_slice(bytes);
    }
    u.unmap();
    let view = texture.create_view(&Default::default());
    let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("gradient"),
        layout: &gp.layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&view),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: u.as_entire_binding(),
            },
        ],
    });
    let mut encoder = device.create_command_encoder(&Default::default());
    {
        let mut pass = encoder.begin_compute_pass(&Default::default());
        pass.set_pipeline(&gp.pipeline);
        pass.set_bind_group(0, &bind, &[]);
        pass.dispatch_workgroups(W.div_ceil(8), H.div_ceil(8), 1);
    }
    encoder.finish()
}

struct Root {
    surface: EngineSurface,
}

impl Render for Root {
    fn render(&mut self, window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        // Keep compositing: ask for another frame after this one.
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
    let surface = start_engine()?;
    application().run(move |cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(W as f32), px(H as f32)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            |_window, cx| cx.new(|_cx| Root { surface }),
        )
        .unwrap();
        cx.activate(true);
    });
    Ok(())
}
