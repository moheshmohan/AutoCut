//! A coarse copy of a picture on the GPU, for the video scopes: the first pixel of every block of
//! `step` pixels, unfiltered, so every value is one of the picture's own.
//!
//! [`PixelPicker::start`] only records and submits work: the thread that draws never waits.
//! [`PendingPixels::wait`] brings the pixels back on another thread. It asks the device again and
//! again instead of blocking in one long poll, because a blocking poll keeps hold of a lock of the
//! device that the drawing thread may need. Every GPU error is `None`, and the caller renders the picture
//! itself; none reaches the device's uncaptured-error handler, which would end GPU compositing.

use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::Duration;

use wgpu::util::DeviceExt;

use crate::{OUTPUT_FORMAT, capture_errors, tex_entry};

/// How often [`PendingPixels::wait`] looks, a millisecond apart: about four seconds, far longer
/// than a healthy copy takes.
const LOOKS: u32 = 4000;

const PICK_WGSL: &str = "
@group(0) @binding(0) var picture: texture_2d<f32>;
@group(0) @binding(1) var<uniform> every: vec4<i32>;

@vertex
fn vs(@builtin(vertex_index) vi: u32) -> @builtin(position) vec4<f32> {
    let x = f32((vi << 1u) & 2u) * 2.0 - 1.0;
    let y = f32(vi & 2u) * 2.0 - 1.0;
    return vec4(x, y, 0.0, 1.0);
}

@fragment
fn fs(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    return textureLoad(picture, vec2<i32>(pos.xy) * every.xy, 0);
}
";

/// The pipeline that picks pixels of an 8-bit picture ([`OUTPUT_FORMAT`]) on a device.
pub struct PixelPicker {
    device: wgpu::Device,
    queue: wgpu::Queue,
    bgl: wgpu::BindGroupLayout,
    pipeline: wgpu::RenderPipeline,
}

/// Pixels on their way back from the GPU.
pub struct PendingPixels {
    device: wgpu::Device,
    buffer: wgpu::Buffer,
    mapped: Receiver<bool>,
    size: (u32, u32),
    /// Bytes from one row of the buffer to the next.
    row: u32,
}

impl PixelPicker {
    /// `None` when the device refuses the pipeline.
    pub fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Option<Self> {
        match capture_errors(device, || Self::build(device, queue)) {
            (picker, Some(None)) => Some(picker),
            (_, Some(Some(e))) => {
                log::warn!("the scopes cannot read the Program picture on this GPU, they render their own: {e}");
                None
            }
            (_, None) => None,
        }
    }

    fn build(device: &wgpu::Device, queue: &wgpu::Queue) -> Self {
        let shader =
            device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("filmcraft-pick"), source: wgpu::ShaderSource::Wgsl(PICK_WGSL.into()) });
        let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("pick"),
            entries: &[
                tex_entry(0),
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
                    count: None,
                },
            ],
        });
        let layout =
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("pick"), bind_group_layouts: &[Some(&bgl)], immediate_size: 0 });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("pick"),
            layout: Some(&layout),
            vertex: wgpu::VertexState { module: &shader, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState { format: OUTPUT_FORMAT, blend: None, write_mask: wgpu::ColorWrites::ALL })],
            }),
            multiview_mask: None,
            cache: None,
        });
        Self { device: device.clone(), queue: queue.clone(), bgl, pipeline }
    }

    /// Start copying the first pixel of every `step` block of `picture`, which is `size` pixels
    /// large. What the picture holds now is what comes back, whatever is drawn into it later.
    pub fn start(&self, picture: &wgpu::TextureView, size: (u32, u32), step: (u32, u32)) -> Option<PendingPixels> {
        let step = (step.0.max(1), step.1.max(1));
        let (w, h) = (size.0.div_ceil(step.0), size.1.div_ceil(step.1));
        let limits = self.device.limits();
        let row = w.checked_mul(4)?.checked_next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT)?;
        let bytes = u64::from(row).checked_mul(u64::from(h))?;
        if w == 0 || h == 0 || w.max(h) > limits.max_texture_dimension_2d || bytes > limits.max_buffer_size {
            return None;
        }
        let mut every = Vec::with_capacity(16);
        for v in [i32::try_from(step.0).ok()?, i32::try_from(step.1).ok()?, 0, 0] {
            every.extend_from_slice(&v.to_le_bytes());
        }
        let d = &self.device;
        let (buffer, caught) = capture_errors(d, || {
            let every =
                d.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("pick-step"), contents: &every, usage: wgpu::BufferUsages::UNIFORM });
            let extent = wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 };
            let target = d.create_texture(&wgpu::TextureDescriptor {
                label: Some("pick"),
                size: extent,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: OUTPUT_FORMAT,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            });
            let view = target.create_view(&Default::default());
            let buffer = d.create_buffer(&wgpu::BufferDescriptor {
                label: Some("pick-read"),
                size: bytes,
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            });
            let group = d.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("pick"),
                layout: &self.bgl,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(picture) },
                    wgpu::BindGroupEntry { binding: 1, resource: every.as_entire_binding() },
                ],
            });
            let mut enc = d.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("pick") });
            {
                let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("pick"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
                    })],
                    ..Default::default()
                });
                pass.set_pipeline(&self.pipeline);
                pass.set_bind_group(0, &group, &[]);
                pass.draw(0..3, 0..1);
            }
            enc.copy_texture_to_buffer(
                wgpu::TexelCopyTextureInfo { texture: &target, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
                wgpu::TexelCopyBufferInfo {
                    buffer: &buffer,
                    layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: Some(h) },
                },
                extent,
            );
            self.queue.submit([enc.finish()]);
            buffer
        });
        match caught {
            Some(None) => {}
            Some(Some(e)) => {
                log::warn!("the scopes could not read the Program picture, they render their own: {e}");
                return None;
            }
            None => return None,
        }
        let (tx, mapped) = channel();
        buffer.slice(..).map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r.is_ok());
        });
        Some(PendingPixels { device: self.device.clone(), buffer, mapped, size: (w, h), row })
    }
}

impl PendingPixels {
    /// The pixels as (width, height, RGBA8 rows without padding), or `None` when the device failed
    /// or took longer than about four seconds. Blocks: not for the thread that draws, nor for the
    /// web, where the browser answers only between tasks.
    pub fn wait(self) -> Option<(usize, usize, Vec<u8>)> {
        for _ in 0..LOOKS {
            self.device.poll(wgpu::PollType::Poll).ok()?;
            match self.mapped.try_recv() {
                Ok(true) => return self.read(),
                Ok(false) | Err(TryRecvError::Disconnected) => return None,
                Err(TryRecvError::Empty) => std::thread::sleep(Duration::from_millis(1)),
            }
        }
        None
    }

    fn read(&self) -> Option<(usize, usize, Vec<u8>)> {
        let (w, h) = (usize::try_from(self.size.0).ok()?, usize::try_from(self.size.1).ok()?);
        let (width, row) = (w.checked_mul(4)?, usize::try_from(self.row).ok()?);
        let bytes = width.checked_mul(h)?;
        let mut px = Vec::with_capacity(bytes);
        {
            let data = self.buffer.slice(..).get_mapped_range().ok()?;
            for line in data.chunks_exact(row.max(1)).take(h) {
                px.extend_from_slice(line.get(..width)?);
            }
        }
        self.buffer.unmap();
        (px.len() == bytes).then_some((w, h, px))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::GpuCompositor;
    use filmcraft_render::plan::FramePlan;

    fn device() -> Option<(wgpu::Device, wgpu::Queue)> {
        let instance = wgpu::Instance::default();
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())).ok()?;
        pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())).ok()
    }

    /// An opaque picture whose neighbouring pixels all differ.
    fn picture(w: usize, h: usize, seed: usize) -> FramePlan {
        let mut img = filmcraft_render::Image::new(w, h);
        for (i, p) in img.px.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let v = |k: usize| ((i * (31 + 2 * k) + 17 * k + seed) % 251) as f32 / 250.0;
            *p = [v(0), v(1), v(2), 1.0];
        }
        FramePlan::Image(img)
    }

    fn picked(w: u32, h: u32, px: &[u8], step: (u32, u32)) -> Vec<u8> {
        let mut out = Vec::new();
        for y in (0..h).step_by(step.1 as usize) {
            for x in (0..w).step_by(step.0 as usize) {
                let i = ((y * w + x) * 4) as usize;
                out.extend_from_slice(&px[i..i + 4]);
            }
        }
        out
    }

    /// Exactly the picture's own pixels come back, for sizes a step does not divide and rows that
    /// need padding, also when the next picture was drawn over it before anyone waited.
    #[test]
    fn the_picked_pixels_are_the_pictures_own() {
        let Some((dev, q)) = device() else {
            eprintln!("no GPU adapter; skipping");
            return;
        };
        let mut comp = GpuCompositor::new(&dev, &q);
        let picker = PixelPicker::new(&dev, &q).expect("the pipeline builds");
        for (w, h, step) in [(64u32, 36u32, (1u32, 1u32)), (101, 57, (3, 2)), (70, 5, (7, 9)), (1, 1, (4, 4))] {
            let (view, size) = comp.composite(&picture(w as usize, h as usize, 0));
            assert_eq!(size, (w, h));
            let full = comp.read_output().expect("read-back").2;
            let pending = picker.start(&view, size, step).expect("started");
            // the compositor draws the next picture into the same texture
            comp.composite(&picture(w as usize, h as usize, 90));
            assert_ne!(comp.read_output().expect("read-back").2, full);
            let (pw, ph, px) = pending.wait().expect("the pixels");
            assert_eq!((pw, ph), (w.div_ceil(step.0) as usize, h.div_ceil(step.1) as usize));
            assert_eq!(px, picked(w, h, &full, step), "{w}x{h} every {step:?}");
        }
    }

    /// Sizes no texture or buffer can have, and a step of nothing, are refused or put right here.
    #[test]
    fn impossible_sizes_are_refused() {
        let Some((dev, q)) = device() else {
            eprintln!("no GPU adapter; skipping");
            return;
        };
        let mut comp = GpuCompositor::new(&dev, &q);
        let picker = PixelPicker::new(&dev, &q).expect("the pipeline builds");
        let (view, size) = comp.composite(&picture(8, 8, 0));
        assert!(picker.start(&view, (0, 8), (1, 1)).is_none());
        assert!(picker.start(&view, (u32::MAX, u32::MAX), (1, 1)).is_none());
        assert!(picker.start(&view, (u32::MAX, 1), (2, 1)).is_none());
        let all = picker.start(&view, size, (0, 0)).and_then(PendingPixels::wait).expect("a step of nothing is a step of one");
        assert_eq!((all.0, all.1), (8, 8));
        let one = picker.start(&view, size, (u32::MAX / 2, 100)).and_then(PendingPixels::wait).expect("one pixel");
        assert_eq!((one.0, one.1, one.2.len()), (1, 1, 4));
    }
}
