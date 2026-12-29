//! What the capture threads did, for `--bench`. Added up over all clients.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

use xgpui_gpu_interop::wgpu;

use super::native::Engine;
use super::shared::CopyPipeline;

/// Times that a client was reported to have drawn. Several draws can be one report.
pub static DAMAGED: AtomicU64 = AtomicU64::new(0);
pub static COPIES: AtomicU64 = AtomicU64::new(0);
/// How long threads were held up by `present`, in nanoseconds.
pub static PRESENTING: AtomicU64 = AtomicU64::new(0);

pub fn copied(presenting: Duration) {
    COPIES.fetch_add(1, Relaxed);
    PRESENTING.fetch_add(presenting.as_nanos() as u64, Relaxed);
}

pub fn read() -> [u64; 6] {
    [&DAMAGED, &COPIES, &PRESENTING, &CHECKED, &WRONG, &PENDING].map(|counter| counter.load(Relaxed))
}

/// Copies for which the GPU still had to finish drawing when we wanted to start.
pub static PENDING: AtomicU64 = AtomicU64::new(0);
/// Copies that were looked at again later, and those that had been wrong by then.
pub static CHECKED: AtomicU64 = AtomicU64::new(0);
pub static WRONG: AtomicU64 = AtomicU64::new(0);

/// How long after a copy to look again. Clients at 10 frames a second leave enough time.
const LATER: Duration = Duration::from_millis(50);

/// If WALL_BENCH_CHECK is set, reads back what's copied, and compares it to the window once
/// that has long been finished. That slows everything down, so don't also measure.
pub struct Check {
    enabled: bool,
    copied: Option<(wgpu::Buffer, Instant)>,
}

impl Check {
    pub fn from_env() -> Self {
        Self { enabled: std::env::var_os("WALL_BENCH_CHECK").is_some(), copied: None }
    }

    /// The window has changed since, so there's nothing to compare to.
    pub fn drawn(&mut self) {
        self.copied = None;
    }

    /// Copy the same as a tile gets, to keep.
    pub(super) fn copy(
        &mut self,
        engine: &Engine,
        pipeline: &CopyPipeline,
        source: &wgpu::TextureView,
        crop: &wgpu::Buffer,
        size: (u32, u32),
    ) -> Option<wgpu::CommandBuffer> {
        if !self.enabled {
            return None;
        }
        let device = &engine.device;
        let extent = wgpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 };
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("wall-check"),
            size: extent,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba16Float,
            usage: wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let row = (size.0 * 8).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("wall-check"),
            size: u64::from(row) * u64::from(size.1),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let copy = pipeline.encode(device, source, crop, &texture, size);
        // One command buffer has to do, so the copy is submitted here, ahead of the tile's.
        engine.queue.submit([copy]);
        let mut encoder = device.create_command_encoder(&Default::default());
        encoder.copy_texture_to_buffer(
            texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(row),
                    rows_per_image: None,
                },
            },
            extent,
        );
        self.copied = Some((buffer, Instant::now()));
        Some(encoder.finish())
    }

    /// Compare the last copy to the window, if it hasn't changed for a while.
    pub(super) fn settled(
        &mut self,
        engine: &Engine,
        pipeline: &CopyPipeline,
        source: &wgpu::TextureView,
        crop: &wgpu::Buffer,
        size: (u32, u32),
    ) {
        let Some((then, _)) = self.copied.take_if(|(_, at)| at.elapsed() >= LATER) else {
            return;
        };
        let Some(command) = self.copy(engine, pipeline, source, crop, size) else {
            return;
        };
        engine.queue.submit([command]);
        let Some((now, _)) = self.copied.take() else {
            return;
        };
        for buffer in [&then, &now] {
            buffer.slice(..).map_async(wgpu::MapMode::Read, |_| {});
        }
        let _ = engine.device.poll(wgpu::PollType::wait_indefinitely());
        let read = |buffer: &wgpu::Buffer| buffer.slice(..).get_mapped_range().unwrap().to_vec();
        let same = then.size() == now.size() && read(&then) == read(&now);
        CHECKED.fetch_add(1, Relaxed);
        WRONG.fetch_add(u64::from(!same), Relaxed);
    }
}
