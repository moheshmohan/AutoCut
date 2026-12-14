//! The scopes on the GPU (feature `gpu`): the count grids of [`crate::waveform_cpu`],
//! [`crate::parade_cpu`], [`crate::histogram_cpu`], [`crate::vectorscope_yuv_cpu`] and
//! [`crate::vectorscope_hls_cpu`] as WGSL compute (`scopes.wgsl`), one invocation per sample adding
//! to atomic counters, on the off-screen device the export renderers share
//! ([`filmcraft_gpu::shared_device`]). [`install`] makes it the [`Accelerator`] every scope asks
//! first; the app calls it at start, so the scopes run on the GPU by default.
//!
//! # Parity with the CPU
//!
//! The shader does the CPU's arithmetic in the same order with the same f32 constants (the
//! matrix's Kr, Kg, Kb and the chroma divisors are computed here as the CPU computes them, the HLS
//! direction table is the CPU's [`hls_directions`]) and rounds halves away from zero like
//! `f32::round`. A GPU may still fuse a multiply and an add or divide within 2.5 ULP (WGSL), so a
//! sample within a rounding error of the boundary between two cells can land in the other one.
//! The tolerance, tested against the CPU on noise, ramps, colour bars and out-of-range values
//! for every matrix and both Clamp Signal settings (`tests::gpu_and_cpu_scopes_agree`):
//!
//! - every count grid (each trace, histogram channel and vectorscope): at most 0.5 % of the
//!   samples (and at least 2) in another cell: `Σ|gpu − cpu| / 2 ≤ max(2, samples / 200)`;
//! - the histogram's samples below 0 and above 1, and the vectorscope's plotted samples: within
//!   the same 0.5 %;
//! - the vectorscope's mean (Cb, Cr): within 1e-3 (the sums are added per workgroup in f32, then
//!   in f64 here).
//!
//! # What stays on the CPU
//!
//! No adapter or a build without a wgpu backend, a device that failed (an export's uncaptured
//! error or a lost device retires it), a pipeline the device rejects (no compute shaders), NaN or
//! infinite samples (the shader's NaN handling is not specified), a signal whose length is not its
//! width × height, more samples than one dispatch holds, and grids larger than the device's
//! storage buffers or [`MAX_CELLS`]. Every GPU error is captured in error scopes here, so a scope
//! never retires the export's device; a frame that fails is computed on the CPU.

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use wgpu::util::DeviceExt;

use crate::{Accelerator, BINS, Grid, Histogram, ParadeType, Params, Signal, Vectorscope, Waveform, WaveformType, hls_directions};

/// Invocations per workgroup (`@workgroup_size` in `scopes.wgsl`).
const WORKGROUP: u32 = 256;
/// The largest grid taken (cells of all its traces).
pub const MAX_CELLS: u64 = 64 << 20;
/// The longest wait for a result.
const WAIT: Duration = Duration::from_secs(4);
/// Histogram counters: four channels of [`BINS`], then below 0 and above 1 per channel.
const HISTOGRAM_COUNTERS: usize = 4 * BINS + 8;

/// The entry points of `scopes.wgsl`, in [`GpuScopes::pipelines`] order.
#[derive(Clone, Copy)]
enum Entry {
    Waveform = 0,
    Histogram = 1,
    VectorYuv = 2,
    VectorHls = 3,
}

const ENTRIES: [&str; 4] = ["waveform", "histogram", "vector_yuv", "vector_hls"];

/// The scopes' compute pipelines on a device.
pub struct GpuScopes {
    device: wgpu::Device,
    queue: wgpu::Queue,
    bgl: wgpu::BindGroupLayout,
    pipelines: Vec<wgpu::ComputePipeline>,
}

/// What a dispatch brings back: the counters, and per workgroup the (Cb, Cr) sums.
struct Counted {
    counts: Vec<u32>,
    sums: [f64; 2],
}

fn entry(binding: u32, ty: wgpu::BufferBindingType) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::COMPUTE,
        ty: wgpu::BindingType::Buffer { ty, has_dynamic_offset: false, min_binding_size: None },
        count: None,
    }
}

/// Poll a future once: wgpu's native error scopes resolve at once. `None` while it is pending
/// (the caller then assumes the worst).
fn poll_now<F: std::future::Future>(f: F) -> Option<F::Output> {
    let mut f = std::pin::pin!(f);
    match f.as_mut().poll(&mut std::task::Context::from_waker(std::task::Waker::noop())) {
        std::task::Poll::Ready(v) => Some(v),
        std::task::Poll::Pending => None,
    }
}

/// The first error two popped error scopes caught, or `Some(None)` when both resolved clean;
/// `None` when one is still pending (then the work is not trusted).
fn caught(scopes: [Option<Option<wgpu::Error>>; 2]) -> Option<Option<wgpu::Error>> {
    if scopes.iter().any(Option::is_none) {
        return None;
    }
    Some(scopes.into_iter().flatten().flatten().next())
}

/// The scope grids' cells, or `None` past [`MAX_CELLS`].
fn cells(a: usize, b: usize, c: usize) -> Option<usize> {
    let n = a.checked_mul(b)?.checked_mul(c)?;
    (u64::try_from(n).ok()? <= MAX_CELLS).then_some(n)
}

/// The waveform traces of a mode of the `waveform` entry point (`P.mode`).
fn traces_of(mode: u32) -> &'static [&'static str] {
    match mode {
        0 => &["R", "G", "B"],
        1 => &["Y"],
        2 => &["Y", "C"],
        3 => &["R", "G", "B", "Y"],
        _ => &["Y", "Cb", "Cr"],
    }
}

impl GpuScopes {
    /// The pipelines on `device`, or `None` when it cannot build them (no compute shaders).
    pub fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Option<Self> {
        let memory = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        let validation = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("filmcraft-scopes"),
            source: wgpu::ShaderSource::Wgsl(include_str!("scopes.wgsl").into()),
        });
        let storage = |read_only| wgpu::BufferBindingType::Storage { read_only };
        let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("scopes"),
            entries: &[
                entry(0, wgpu::BufferBindingType::Uniform),
                entry(1, storage(true)),
                entry(2, storage(false)),
                entry(3, storage(false)),
                entry(4, storage(true)),
            ],
        });
        let layout =
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("scopes"), bind_group_layouts: &[Some(&bgl)], immediate_size: 0 });
        let pipelines = ENTRIES
            .iter()
            .map(|&e| {
                device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                    label: Some(e),
                    layout: Some(&layout),
                    module: &shader,
                    entry_point: Some(e),
                    compilation_options: Default::default(),
                    cache: None,
                })
            })
            .collect();
        match caught([poll_now(validation.pop()), poll_now(memory.pop())]) {
            Some(None) => Some(GpuScopes { device: device.clone(), queue: queue.clone(), bgl, pipelines }),
            Some(Some(e)) => {
                log::warn!("GPU scopes unavailable on this device, they run on the CPU: {e}");
                None
            }
            None => None,
        }
    }

    /// Run `entry` over the samples of `s` with `counters` zeroed counters; `None` for what the
    /// device does not take or when it fails (see the module docs).
    fn run(&self, entry: Entry, s: &Signal, p: &Params, mode: u32, counters: usize, dirs: Option<&[[f32; 2]]>) -> Option<Counted> {
        if filmcraft_gpu::shared_device_failed() {
            return None;
        }
        let n = s.rgb.len();
        if n == 0 || s.w == 0 || s.w.checked_mul(s.h) != Some(n) || counters == 0 || !s.rgb.iter().flatten().all(|v| v.is_finite()) {
            return None;
        }
        let limits = self.device.limits();
        let groups = u32::try_from(n.div_ceil(WORKGROUP as usize)).ok()?;
        let signal_bytes = u64::try_from(n).ok()?.checked_mul(12)?;
        let count_bytes = u64::try_from(counters).ok()?.checked_mul(4)?;
        let partial_bytes = u64::from(groups).checked_mul(16)?;
        let room = limits.max_storage_buffer_binding_size.min(limits.max_buffer_size);
        if groups > limits.max_compute_workgroups_per_dimension || signal_bytes > room || count_bytes > room || partial_bytes > room {
            return None;
        }
        let (lo, hi) = p.range();
        let (kr, kb) = p.matrix.kr_kb();
        // the CPU's own f32 expressions (`rgb_to_ycbcr`, `bin_of`), so the constants are the same
        let kg = 1.0 - kr - kb;
        let (cbd, crd) = (2.0 * (1.0 - kb), 2.0 * (1.0 - kr));
        let hist_hi: f32 = 1.0 + 1e-6;
        let rows = u32::try_from(p.rows.max(2)).ok()?;
        let vsize = u32::try_from(p.vector_size.max(2)).ok()?;
        let mut uniform = Vec::with_capacity(80);
        for v in [u32::try_from(n).ok()?, u32::try_from(s.w).ok()?, rows, mode, u32::from(p.clamp), vsize, 0, 0] {
            uniform.extend_from_slice(&v.to_le_bytes());
        }
        for v in [lo, hi, kr, kg, kb, cbd, crd, crate::VECTOR_EXTENT, hist_hi, 0.0, 0.0, 0.0] {
            uniform.extend_from_slice(&v.to_le_bytes());
        }
        let signal: Vec<u8> = s.rgb.iter().flatten().flat_map(|v| v.to_le_bytes()).collect();
        let dirs: Vec<u8> = match dirs {
            Some(d) => d.iter().flatten().flat_map(|v| v.to_le_bytes()).collect(),
            None => vec![0; 8],
        };
        let d = &self.device;
        let memory = d.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        let validation = d.push_error_scope(wgpu::ErrorFilter::Validation);
        let init = |label: &str, contents: &[u8], usage| d.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some(label), contents, usage });
        let buffer = |label: &str, size: u64, usage| d.create_buffer(&wgpu::BufferDescriptor { label: Some(label), size, usage, mapped_at_creation: false });
        let out = wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC;
        let read = wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ;
        let ub = init("scopes-params", &uniform, wgpu::BufferUsages::UNIFORM);
        let sb = init("scopes-signal", &signal, wgpu::BufferUsages::STORAGE);
        let db = init("scopes-hue-directions", &dirs, wgpu::BufferUsages::STORAGE);
        // (buffers are created zeroed)
        let cb = buffer("scopes-counts", count_bytes, out);
        let pb = buffer("scopes-sums", partial_bytes, out);
        let crb = buffer("scopes-counts-read", count_bytes, read);
        let prb = buffer("scopes-sums-read", partial_bytes, read);
        let bg = d.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("scopes"),
            layout: &self.bgl,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: ub.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: sb.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 2, resource: cb.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 3, resource: pb.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 4, resource: db.as_entire_binding() },
            ],
        });
        let pipeline = self.pipelines.get(entry as usize)?;
        let mut enc = d.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("scopes") });
        {
            let mut pass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor { label: Some("scopes"), timestamp_writes: None });
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, &bg, &[]);
            pass.dispatch_workgroups(groups, 1, 1);
        }
        enc.copy_buffer_to_buffer(&cb, 0, &crb, 0, count_bytes);
        enc.copy_buffer_to_buffer(&pb, 0, &prb, 0, partial_bytes);
        let submitted = self.queue.submit([enc.finish()]);
        match caught([poll_now(validation.pop()), poll_now(memory.pop())]) {
            Some(None) => {}
            Some(Some(e)) => {
                log::warn!("GPU scopes failed on a frame, computing it on the CPU: {e}");
                return None;
            }
            None => return None,
        }
        let (tx, rx) = std::sync::mpsc::channel();
        for (k, b) in [&crb, &prb].into_iter().enumerate() {
            let tx = tx.clone();
            b.slice(..).map_async(wgpu::MapMode::Read, move |r| {
                let _ = tx.send((k, r.is_ok()));
            });
        }
        d.poll(wgpu::PollType::Wait { submission_index: Some(submitted), timeout: Some(WAIT) }).ok()?;
        for _ in 0..2 {
            if !rx.recv_timeout(WAIT).ok()?.1 {
                return None;
            }
        }
        let counts: Vec<u32> = {
            let data = crb.slice(..).get_mapped_range().ok()?;
            data.as_chunks::<4>().0.iter().map(|b| u32::from_le_bytes(*b)).collect()
        };
        let sums = {
            let data = prb.slice(..).get_mapped_range().ok()?;
            let mut sums = [0f64; 2];
            for g in data.as_chunks::<16>().0 {
                let f = |at: usize| g.get(at..at + 4).and_then(|b| b.try_into().ok()).map_or(0.0, |b: [u8; 4]| f64::from(f32::from_le_bytes(b)));
                sums[0] += f(0);
                sums[1] += f(4);
            }
            sums
        };
        crb.unmap();
        prb.unmap();
        (counts.len() == counters && !filmcraft_gpu::shared_device_failed()).then_some(Counted { counts, sums })
    }

    /// The `waveform` entry point in trace `mode` (see `scopes.wgsl`).
    fn traces(&self, s: &Signal, p: &Params, mode: u32) -> Option<Waveform> {
        let names = traces_of(mode);
        let rows = p.rows.max(2);
        let per = cells(1, rows, s.w)?;
        let c = self.run(Entry::Waveform, s, p, mode, cells(names.len(), rows, s.w)?, None)?;
        let traces = names
            .iter()
            .enumerate()
            .map(|(t, &name)| Some(Grid { name, cols: s.w, rows, data: c.counts.get(t * per..(t + 1) * per)?.to_vec() }))
            .collect::<Option<Vec<_>>>()?;
        let (lo, hi) = p.range();
        Some(Waveform { lo, hi, per_column: s.h, traces })
    }

    pub fn waveform(&self, s: &Signal, kind: WaveformType, p: &Params) -> Option<Waveform> {
        let mode = match kind {
            WaveformType::Rgb => 0,
            WaveformType::Luma | WaveformType::YcNoChroma => 1,
            WaveformType::Yc => 2,
        };
        self.traces(s, p, mode)
    }

    pub fn parade(&self, s: &Signal, kind: ParadeType, p: &Params) -> Option<Waveform> {
        let mode = match kind {
            ParadeType::Rgb => 0,
            ParadeType::RgbWhite => 3,
            ParadeType::Yuv => 4,
        };
        self.traces(s, p, mode)
    }

    pub fn histogram(&self, s: &Signal, p: &Params) -> Option<Histogram> {
        let c = self.run(Entry::Histogram, s, p, 0, HISTOGRAM_COUNTERS, None)?.counts;
        let channel = |k: usize| c.get(k * BINS..(k + 1) * BINS).map(<[u32]>::to_vec);
        let four = |at: usize| -> Option<[u32; 4]> { c.get(at..at + 4)?.try_into().ok() };
        Some(Histogram {
            r: channel(0)?,
            g: channel(1)?,
            b: channel(2)?,
            y: channel(3)?,
            samples: u32::try_from(s.len()).unwrap_or(u32::MAX),
            below: four(4 * BINS)?,
            above: four(4 * BINS + 4)?,
        })
    }

    fn vectorscope(&self, entry: Entry, s: &Signal, p: &Params, dirs: Option<&[[f32; 2]]>) -> Option<Vectorscope> {
        let size = p.vector_size.max(2);
        let c = self.run(entry, s, p, 0, cells(1, size, size)?, dirs)?;
        // every plotted sample is one count; the mean is of the plotted points, as on the CPU
        let plotted: u64 = c.counts.iter().map(|&k| u64::from(k)).sum();
        let mean = if plotted > 0 { [(c.sums[0] / plotted as f64) as f32, (c.sums[1] / plotted as f64) as f32] } else { [0.0; 2] };
        Some(Vectorscope { size, extent: crate::VECTOR_EXTENT, data: c.counts, samples: u32::try_from(plotted).unwrap_or(u32::MAX), mean })
    }

    pub fn vectorscope_yuv(&self, s: &Signal, p: &Params) -> Option<Vectorscope> {
        self.vectorscope(Entry::VectorYuv, s, p, None)
    }

    pub fn vectorscope_hls(&self, s: &Signal, p: &Params) -> Option<Vectorscope> {
        let dirs = hls_directions(p.matrix);
        self.vectorscope(Entry::VectorHls, s, p, Some(&dirs))
    }
}

impl Accelerator for GpuScopes {
    fn waveform(&self, s: &Signal, kind: WaveformType, p: &Params) -> Option<Waveform> {
        GpuScopes::waveform(self, s, kind, p)
    }
    fn parade(&self, s: &Signal, kind: ParadeType, p: &Params) -> Option<Waveform> {
        GpuScopes::parade(self, s, kind, p)
    }
    fn histogram(&self, s: &Signal, p: &Params) -> Option<Histogram> {
        GpuScopes::histogram(self, s, p)
    }
    fn vectorscope_yuv(&self, s: &Signal, p: &Params) -> Option<Vectorscope> {
        GpuScopes::vectorscope_yuv(self, s, p)
    }
    fn vectorscope_hls(&self, s: &Signal, p: &Params) -> Option<Vectorscope> {
        GpuScopes::vectorscope_hls(self, s, p)
    }
}

/// The scopes on the shared off-screen device, made the first time a scope is computed (`None`
/// kept: a machine without a GPU does not look again).
struct Lazy;

fn shared() -> Option<&'static GpuScopes> {
    static SHARED: OnceLock<Option<GpuScopes>> = OnceLock::new();
    SHARED
        .get_or_init(|| {
            let (device, queue) = filmcraft_gpu::shared_device()?;
            GpuScopes::new(&device, &queue)
        })
        .as_ref()
}

impl Accelerator for Lazy {
    fn waveform(&self, s: &Signal, kind: WaveformType, p: &Params) -> Option<Waveform> {
        shared()?.waveform(s, kind, p)
    }
    fn parade(&self, s: &Signal, kind: ParadeType, p: &Params) -> Option<Waveform> {
        shared()?.parade(s, kind, p)
    }
    fn histogram(&self, s: &Signal, p: &Params) -> Option<Histogram> {
        shared()?.histogram(s, p)
    }
    fn vectorscope_yuv(&self, s: &Signal, p: &Params) -> Option<Vectorscope> {
        shared()?.vectorscope_yuv(s, p)
    }
    fn vectorscope_hls(&self, s: &Signal, p: &Params) -> Option<Vectorscope> {
        shared()?.vectorscope_hls(s, p)
    }
}

/// Compute every scope on the GPU from now on ([`crate::set_accelerator`]); the device is the
/// export renderers' ([`filmcraft_gpu::shared_device`]), made on first use. Without one, or for
/// what it does not take, the CPU computes them.
pub fn install() {
    crate::set_accelerator(Some(Arc::new(Lazy)));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Matrix, histogram_cpu, parade_cpu, vectorscope_hls_cpu, vectorscope_yuv_cpu, waveform_cpu};

    /// A device of the test's own (the shared one is the export's).
    fn device() -> Option<(wgpu::Device, wgpu::Queue)> {
        if wgpu::Instance::enabled_backend_features().is_empty() {
            return None;
        }
        let instance = wgpu::Instance::default();
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())).ok()?;
        pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())).ok()
    }

    /// Samples in another cell: Σ|gpu − cpu| / 2.
    fn moved(a: &[u32], b: &[u32]) -> u64 {
        assert_eq!(a.len(), b.len());
        a.iter().zip(b).map(|(x, y)| u64::from(x.abs_diff(*y))).sum::<u64>().div_ceil(2)
    }

    /// The documented tolerance: 0.5 % of the samples, at least 2.
    fn tolerance(samples: usize) -> u64 {
        (samples as u64 / 200).max(2)
    }

    /// Noise in `lo..hi` per channel.
    fn noise(w: usize, h: usize, seed: u64, lo: f32, hi: f32) -> Signal {
        let mut st = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        let mut next = move || {
            st ^= st << 13;
            st ^= st >> 7;
            st ^= st << 17;
            lo + (hi - lo) * ((st >> 40) as f32 / (1u64 << 24) as f32)
        };
        let rgb = (0..w * h).map(|_| [next(), next(), next()]).collect();
        Signal { w, h, rgb }
    }

    /// 8-bit code values (as `Signal::from_rgba8` makes them).
    fn codes(w: usize, h: usize, f: impl Fn(usize, usize) -> [u8; 3]) -> Signal {
        Signal::from_fn(w, h, |x, y| f(x, y).map(|c| c as f32 / 255.0))
    }

    fn signals() -> Vec<(&'static str, Signal, bool)> {
        const BARS: [[u8; 3]; 8] = [[191, 191, 191], [191, 191, 0], [0, 191, 191], [0, 191, 0], [191, 0, 191], [191, 0, 0], [0, 0, 191], [0, 0, 0]];
        vec![
            ("noise", noise(300, 170, 1, 0.0, 1.0), false),
            ("noise out of range", noise(257, 33, 2, -0.25, 1.3), false),
            ("decimated frame", noise(480, 270, 3, 0.0, 1.0), false),
            ("ramp", codes(256, 8, |x, y| [x as u8, (255 - x) as u8, (y * 32) as u8]), true),
            ("bars", codes(256, 16, |x, _| BARS[x / 32]), true),
        ]
    }

    /// What the comparison measured, reported at the end (`--nocapture`).
    #[derive(Default)]
    struct Measured {
        grids: u64,
        differing: u64,
        moved: u64,
        /// The largest share of a signal's samples in another cell, and where.
        worst: (f64, String),
        mean_error: f32,
    }

    impl Measured {
        fn grid(&mut self, what: &str, m: u64, samples: usize) {
            self.grids += 1;
            self.moved += m;
            if m > 0 {
                self.differing += 1;
                let share = m as f64 / samples.max(1) as f64;
                if share > self.worst.0 {
                    self.worst = (share, what.to_string());
                }
            }
        }
    }

    fn same_traces(seen: &mut Measured, what: &str, gpu: &Waveform, cpu: &Waveform, tol: u64, exact_rgb: bool) {
        assert_eq!((gpu.lo, gpu.hi, gpu.per_column), (cpu.lo, cpu.hi, cpu.per_column), "{what}");
        assert_eq!(gpu.traces.len(), cpu.traces.len(), "{what}");
        for (a, b) in gpu.traces.iter().zip(&cpu.traces) {
            assert_eq!((a.name, a.cols, a.rows), (b.name, b.cols, b.rows), "{what}");
            let m = moved(&a.data, &b.data);
            seen.grid(&format!("{what} {}", a.name), m, a.cols * cpu.per_column);
            assert!(m <= tol, "{what} {}: {m} samples in another cell (tolerance {tol})", a.name);
            if exact_rgb && ["R", "G", "B"].contains(&a.name) {
                assert!(a.data == b.data, "{what} {}: exact codes land on the CPU's rows", a.name);
            }
        }
    }

    fn same_vectorscope(seen: &mut Measured, what: &str, gpu: &Vectorscope, cpu: &Vectorscope, tol: u64, samples: usize) {
        assert_eq!((gpu.size, gpu.extent), (cpu.size, cpu.extent), "{what}");
        let m = moved(&gpu.data, &cpu.data);
        seen.grid(what, m, samples);
        assert!(m <= tol, "{what}: {m} samples in another cell (tolerance {tol})");
        assert!(u64::from(gpu.samples.abs_diff(cpu.samples)) <= tol, "{what}: {} vs {} samples", gpu.samples, cpu.samples);
        for k in 0..2 {
            let e = (gpu.mean[k] - cpu.mean[k]).abs();
            seen.mean_error = seen.mean_error.max(e);
            assert!(e <= 1e-3, "{what}: mean {:?} vs {:?}", gpu.mean, cpu.mean);
        }
    }

    /// Every scope on the GPU is the CPU's within the documented tolerance (module docs), for
    /// every matrix, both Clamp Signal settings and every waveform and parade type; exact 8-bit
    /// codes land on exactly the CPU's R, G and B rows and bins.
    #[test]
    fn gpu_and_cpu_scopes_agree() {
        let Some((device, queue)) = device() else {
            eprintln!("no GPU adapter: skipped");
            return;
        };
        let Some(g) = GpuScopes::new(&device, &queue) else {
            eprintln!("no compute pipeline on this device: skipped");
            return;
        };
        let mut seen = Measured::default();
        for (name, s, exact) in signals() {
            let tol = tolerance(s.len());
            for matrix in [Matrix::Bt601, Matrix::Bt709, Matrix::Bt2020Ncl] {
                for clamp in [true, false] {
                    let p = Params { matrix, clamp, ..Params::default() };
                    let what = |scope: String| format!("{name}, {matrix:?}, clamp {clamp}: {scope}");
                    let exact_rgb = exact && clamp;
                    for kind in WaveformType::ALL {
                        let gpu = g.waveform(&s, kind, &p).expect("the GPU takes it");
                        same_traces(&mut seen, &what(format!("waveform {kind:?}")), &gpu, &waveform_cpu(&s, kind, &p), tol, exact_rgb);
                    }
                    for kind in ParadeType::ALL {
                        let gpu = g.parade(&s, kind, &p).expect("the GPU takes it");
                        same_traces(&mut seen, &what(format!("parade {kind:?}")), &gpu, &parade_cpu(&s, kind, &p), tol, exact_rgb);
                    }
                    let (gh, ch) = (g.histogram(&s, &p).expect("the GPU takes it"), histogram_cpu(&s, &p));
                    assert_eq!(gh.samples, ch.samples);
                    for (c, a, b) in [("R", &gh.r, &ch.r), ("G", &gh.g, &ch.g), ("B", &gh.b, &ch.b), ("Y", &gh.y, &ch.y)] {
                        let m = moved(a, b);
                        seen.grid(&what(format!("histogram {c}")), m, s.len());
                        assert!(m <= tol, "{}: {m} samples in another bin", what(format!("histogram {c}")));
                        if exact && c != "Y" {
                            assert!(a == b, "{}: exact codes land in the CPU's bins", what(format!("histogram {c}")));
                        }
                    }
                    for k in 0..4 {
                        assert!(u64::from(gh.below[k].abs_diff(ch.below[k])) <= tol, "{}", what(format!("below {k}")));
                        assert!(u64::from(gh.above[k].abs_diff(ch.above[k])) <= tol, "{}", what(format!("above {k}")));
                    }
                    let yuv = g.vectorscope_yuv(&s, &p).expect("the GPU takes it");
                    same_vectorscope(&mut seen, &what("vectorscope YUV".into()), &yuv, &vectorscope_yuv_cpu(&s, &p), tol, s.len());
                    let hls = g.vectorscope_hls(&s, &p).expect("the GPU takes it");
                    same_vectorscope(&mut seen, &what("vectorscope HLS".into()), &hls, &vectorscope_hls_cpu(&s, &p), tol, s.len());
                }
            }
        }
        eprintln!(
            "GPU vs CPU: {} grids, {} differ, {} samples in another cell in all; worst {:.4} % of a signal ({}); vectorscope mean within {:e}",
            seen.grids,
            seen.differing,
            seen.moved,
            seen.worst.0 * 100.0,
            if seen.worst.1.is_empty() { "none" } else { &seen.worst.1 },
            seen.mean_error
        );
    }

    /// What the GPU does not take comes back `None` (the CPU computes it): NaN or infinite
    /// samples, an empty signal, a signal whose length is not its width × height, grids past
    /// [`MAX_CELLS`].
    #[test]
    fn the_gpu_declines_what_the_cpu_must_compute() {
        let Some((device, queue)) = device() else {
            eprintln!("no GPU adapter: skipped");
            return;
        };
        let Some(g) = GpuScopes::new(&device, &queue) else {
            eprintln!("no compute pipeline on this device: skipped");
            return;
        };
        let p = Params::default();
        let nan = Signal::from_fn(4, 4, |x, _| if x == 1 { [f32::NAN, 0.5, 0.5] } else { [0.5; 3] });
        let inf = Signal::from_fn(4, 4, |x, _| if x == 2 { [0.5, f32::INFINITY, 0.5] } else { [0.5; 3] });
        let short = Signal { w: 4, h: 4, rgb: vec![[0.5; 3]; 15] };
        for s in [&nan, &inf, &short, &Signal::default()] {
            assert!(g.waveform(s, WaveformType::Rgb, &p).is_none());
            assert!(g.parade(s, ParadeType::Rgb, &p).is_none());
            assert!(g.histogram(s, &p).is_none());
            assert!(g.vectorscope_yuv(s, &p).is_none());
            assert!(g.vectorscope_hls(s, &p).is_none());
        }
        let fine = noise(16, 4, 9, 0.0, 1.0);
        let huge = Params { rows: usize::MAX / 2, vector_size: 1 << 20, ..p };
        assert!(g.waveform(&fine, WaveformType::Rgb, &huge).is_none());
        assert!(g.vectorscope_yuv(&fine, &huge).is_none());
        // and the CPU's own answer for a NaN signal is unchanged
        assert_eq!(crate::histogram(&nan, &p), histogram_cpu(&nan, &p));
    }
}
