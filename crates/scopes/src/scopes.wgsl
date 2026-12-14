// The scopes' count grids on the GPU (`gpu.rs`): one invocation per sample of the signal adds to
// atomic counters, with the CPU reference's arithmetic in the same order (`lib.rs`: `build`,
// `row_of`, `bin_of`, `cell_of`, `rgb_to_ycbcr`, `rgb_to_hsl`). Halves round away from zero, as
// `f32::round` does. Samples are finite (NaN and infinities stay on the CPU).

struct Params {
    // samples, signal width (columns), waveform rows, trace mode (`waveform`)
    n: u32,
    w: u32,
    rows: u32,
    mode: u32,
    // Clamp Signal (0 / 1), vectorscope grid size
    clamp: u32,
    vsize: u32,
    pad0: u32,
    pad1: u32,
    // waveform range, matrix: Kr, Kg = 1 − Kr − Kb, Kb, the chroma divisors 2(1 − Kb) and 2(1 − Kr)
    lo: f32,
    hi: f32,
    kr: f32,
    kg: f32,
    kb: f32,
    cbd: f32,
    crd: f32,
    // the vectorscope's half-width, the histogram's top (1 + 1e-6 in f32)
    extent: f32,
    hist_hi: f32,
    pad2: f32,
    pad3: f32,
    pad4: f32,
}

@group(0) @binding(0) var<uniform> P: Params;
// R'G'B' samples, three floats each, row-major
@group(0) @binding(1) var<storage, read> sig: array<f32>;
// the count grids (see `gpu.rs` for each scope's layout)
@group(0) @binding(2) var<storage, read_write> counts: array<atomic<u32>>;
// per workgroup: the sum of the plotted (Cb, Cr) of a vectorscope
@group(0) @binding(3) var<storage, read_write> partials: array<vec4<f32>>;
// hue → unit direction of the HLS vectorscope, 3601 entries at 0.1°
@group(0) @binding(4) var<storage, read> dirs: array<vec2<f32>>;

var<workgroup> wsum: array<vec2<f32>, 256>;

fn rgb_at(i: u32) -> vec3<f32> {
    return vec3<f32>(sig[3u * i], sig[3u * i + 1u], sig[3u * i + 2u]);
}

fn ycbcr(c: vec3<f32>) -> vec3<f32> {
    let y = P.kr * c.x + P.kg * c.y + P.kb * c.z;
    return vec3<f32>(y, (c.z - y) / P.cbd, (c.x - y) / P.crd);
}

// `f32::round` for x >= 0: halves away from zero (WGSL's `round` takes them to even)
fn round_away(x: f32) -> f32 {
    let f = floor(x);
    if (x - f >= 0.5) {
        return f + 1.0;
    }
    return f;
}

// `row_of`: the row of `v` in [lo, hi], or -1 outside
fn row_of(v: f32) -> i32 {
    let t = (v - P.lo) / (P.hi - P.lo);
    if (!(t >= 0.0 && t <= 1.0)) {
        return -1;
    }
    let top = f32(P.rows - 1u);
    return i32(min(round_away(t * top), top));
}

fn plot(trace: u32, v0: f32, x: u32) {
    var v = v0;
    if (P.clamp != 0u) {
        v = clamp(v, 0.0, 1.0);
    }
    let r = row_of(v);
    if (r < 0) {
        return;
    }
    atomicAdd(&counts[(trace * P.rows + u32(r)) * P.w + x], 1u);
}

// Waveform and parade traces: mode 0 R, G, B; 1 Y; 2 Y and C (Y ± |CbCr|); 3 R, G, B, Y;
// 4 Y, Cb + ½, Cr + ½. Grid `t` at `t · rows · w`, `data[row · w + column]` as `Grid`.
@compute @workgroup_size(256)
fn waveform(@builtin(global_invocation_id) gid: vec3<u32>) {
    let i = gid.x;
    if (i >= P.n) {
        return;
    }
    var c = rgb_at(i);
    if (P.clamp != 0u) {
        c = clamp(c, vec3<f32>(0.0), vec3<f32>(1.0));
    }
    let x = i % P.w;
    switch P.mode {
        case 0u: {
            plot(0u, c.x, x);
            plot(1u, c.y, x);
            plot(2u, c.z, x);
        }
        case 1u: {
            plot(0u, ycbcr(c).x, x);
        }
        case 2u: {
            let q = ycbcr(c);
            let ch = sqrt(q.y * q.y + q.z * q.z);
            plot(0u, q.x, x);
            plot(1u, q.x + ch, x);
            if (ch > 1e-6) {
                plot(1u, q.x - ch, x);
            }
        }
        case 3u: {
            plot(0u, c.x, x);
            plot(1u, c.y, x);
            plot(2u, c.z, x);
            plot(3u, ycbcr(c).x, x);
        }
        case 4u: {
            let q = ycbcr(c);
            plot(0u, q.x, x);
            plot(1u, q.y + 0.5, x);
            plot(2u, q.z + 0.5, x);
        }
        default: {}
    }
}

// `bin_of` and the histogram's out-of-range counts: bins of channel `ch` at `ch · 256`, below 0
// at 1024 + ch, above 1 at 1028 + ch.
fn bin(ch: u32, v: f32) {
    if (v >= 0.0 && v <= P.hist_hi) {
        let k = min(round_away(v * 255.0), 255.0);
        atomicAdd(&counts[ch * 256u + u32(k)], 1u);
        return;
    }
    let low = v < 0.0;
    if (low) {
        atomicAdd(&counts[1024u + ch], 1u);
    } else {
        atomicAdd(&counts[1028u + ch], 1u);
    }
    if (P.clamp != 0u) {
        atomicAdd(&counts[ch * 256u + select(255u, 0u, low)], 1u);
    }
}

@compute @workgroup_size(256)
fn histogram(@builtin(global_invocation_id) gid: vec3<u32>) {
    let i = gid.x;
    if (i >= P.n) {
        return;
    }
    let c = rgb_at(i);
    let y = ycbcr(c).x;
    bin(0u, c.x);
    bin(1u, c.y);
    bin(2u, c.z);
    bin(3u, y);
}

// `cell_of` + `Vectorscope::plot`: whether the point landed on the plane
fn plot_vector(cb: f32, cr: f32) -> bool {
    let n = f32(P.vsize - 1u);
    let fx = (cb / P.extent * 0.5 + 0.5) * n;
    let fy = (0.5 - cr / P.extent * 0.5) * n;
    if (!(fx >= 0.0 && fx <= n && fy >= 0.0 && fy <= n)) {
        return false;
    }
    let x = u32(round_away(fx));
    let y = u32(round_away(fy));
    atomicAdd(&counts[y * P.vsize + x], 1u);
    return true;
}

// The sum of the workgroup's plotted points, for the mean (added up in f64 on the CPU)
fn reduce(s: vec2<f32>, li: u32, wg: u32) {
    wsum[li] = s;
    workgroupBarrier();
    for (var stride = 128u; stride > 0u; stride = stride >> 1u) {
        if (li < stride) {
            wsum[li] = wsum[li] + wsum[li + stride];
        }
        workgroupBarrier();
    }
    if (li == 0u) {
        partials[wg] = vec4<f32>(wsum[0], 0.0, 0.0);
    }
}

@compute @workgroup_size(256)
fn vector_yuv(@builtin(global_invocation_id) gid: vec3<u32>, @builtin(local_invocation_index) li: u32, @builtin(workgroup_id) wg: vec3<u32>) {
    var s = vec2<f32>(0.0);
    let i = gid.x;
    if (i < P.n) {
        var c = rgb_at(i);
        if (P.clamp != 0u) {
            c = clamp(c, vec3<f32>(0.0), vec3<f32>(1.0));
        }
        let q = ycbcr(c);
        if (plot_vector(q.y, q.z)) {
            s = vec2<f32>(q.y, q.z);
        }
    }
    reduce(s, li, wg.x);
}

// `rgb_to_hsl`: (hue 0..1, saturation)
fn hsl(c: vec3<f32>) -> vec2<f32> {
    let mx = max(max(c.x, c.y), c.z);
    let mn = min(min(c.x, c.y), c.z);
    let l = (mx + mn) / 2.0;
    if (abs(mx - mn) < 1e-7) {
        return vec2<f32>(0.0, 0.0);
    }
    let d = mx - mn;
    var s: f32;
    if (l > 0.5) {
        s = d / (2.0 - mx - mn);
    } else {
        s = d / (mx + mn);
    }
    var h: f32;
    if (mx == c.x) {
        h = (c.y - c.z) / d + select(0.0, 6.0, c.y < c.z);
    } else if (mx == c.y) {
        h = (c.z - c.x) / d + 2.0;
    } else {
        h = (c.x - c.y) / d + 4.0;
    }
    return vec2<f32>(h / 6.0, s);
}

@compute @workgroup_size(256)
fn vector_hls(@builtin(global_invocation_id) gid: vec3<u32>, @builtin(local_invocation_index) li: u32, @builtin(workgroup_id) wg: vec3<u32>) {
    var s = vec2<f32>(0.0);
    let i = gid.x;
    if (i < P.n) {
        let c = clamp(rgb_at(i), vec3<f32>(0.0), vec3<f32>(1.0));
        let hs = hsl(c);
        let k = u32(clamp(round_away(max(hs.x * 3600.0, 0.0)), 0.0, 3600.0));
        let d = dirs[k];
        let rad = clamp(hs.y, 0.0, 1.0) * 0.5;
        let cb = rad * d.x;
        let cr = rad * d.y;
        if (plot_vector(cb, cr)) {
            s = vec2<f32>(cb, cr);
        }
    }
    reduce(s, li, wg.x);
}
