//! The Mosaic transition's Tile Count grid (upstream #6272): square or hexagonal tiles counted
//! across the frame, revealed by a dissolve, a linear or a radial wipe, each tile styled (relief,
//! tint, outline, rounding). All distances on the grid are in units of one tile pitch. The Pixels
//! grid, the default and every saved Mosaic's, is the original renderer in `dissolve.rs`.

use super::{Tx, bell, ease_in, ease_in_out, ease_out, hash, mix, paint, smoothstep};
use crate::image::Image;

const ROW: f32 = 0.866_025_4; // sin(60°)

/// The nearest tile centre, and the distance to its boundary along the nearest face's normal.
fn cell(x: f32, y: f32, hex: bool) -> (f32, f32, f32) {
    if !hex {
        let (u, v) = (x.floor() + 0.5, y.floor() + 0.5);
        return (u, v, 0.5 - (x - u).abs().max((y - v).abs()));
    }
    // The Voronoi cells of staggered rows are regular hexagons. Only the rows just above and
    // below the point can hold the closest centre.
    let candidate = |row: f32| {
        let offset = if row as i32 & 1 == 0 { 0.5 } else { 0.0 };
        let u = (x - offset).round() + offset;
        let v = (row + 0.5) * ROW;
        (u, v, (x - u).powi(2) + (y - v).powi(2))
    };
    let row = (y / ROW - 0.5).floor();
    let (a, b) = (candidate(row), candidate(row + 1.0));
    let (u, v, _) = if a.2 <= b.2 { a } else { b };
    let dx = (x - u).abs();
    (u, v, 0.5 - dx.max(0.5 * dx + ROW * (y - v).abs()))
}

/// When each tile turns over: the same sample and reveal time apply to every pixel of a tile.
fn reveal(t: &Tx) -> impl Fn(f32, f32, f32) -> f32 {
    let p = match t.choice("easing") {
        1 => ease_in(t.p),
        2 => ease_out(t.p),
        3 => ease_in_out(t.p),
        _ => t.p,
    };
    let wipe = t.choice("wipe");
    let dissolve = t.flag("dissolve");
    let (cx, cy) = t.center();
    let radius = cx.abs().max((t.wf - cx).abs()).hypot(cy.abs().max((t.hf - cy).abs())).max(1.0);
    let (dx, dy) = t.dir();
    let (w, h) = (t.wf, t.hf);
    let width = pct(t, "overlap").max(0.001);
    let variation = pct(t, "variation");
    move |x, y, random| {
        let rank = match wipe {
            1 => 0.5 + dx * (x / w - 0.5) + dy * (y / h - 0.5),
            // At this distance every tile is as far as the farthest corner to f32 precision:
            // don't divide two overflowing lengths (upstream ad73d580f)
            2 if radius.is_infinite() => 1.0,
            2 => (x - cx).hypot(y - cy) / radius,
            _ if dissolve => return smoothstep(random, random + 0.3, 1.3 * p),
            _ => return p,
        };
        let start = (rank.clamp(0.0, 1.0) * (1.0 - variation) + random * variation) * (1.0 - width);
        smoothstep(start, start + width, p)
    }
}

/// A percentage setting as 0..1. The controls stop at 100 % (Outline Width at 50 %), but a project
/// file can hold any number, and a huge one would mix colours to infinity (AutoCut hardening).
fn pct(t: &Tx, id: &str) -> f32 {
    t.frac(id).clamp(0.0, 1.0)
}

fn colour(pixel: [f32; 4], rgb: [f32; 4], amount: f32) -> [f32; 4] {
    let a = pixel[3];
    mix(pixel, [rgb[0] * a, rgb[1] * a, rgb[2] * a, a], amount)
}

pub(super) fn apply(t: &Tx) -> Image {
    let pitch = t.wf / t.num("tile_count").round().clamp(1.0, 100.0);
    let hex = t.choice("tile_shape") == 1;
    // two finite angles can overflow when subtracted before wrapping (upstream 9e687afa1)
    let rotation = t.num("tile_rotation") % 360.0;
    let light_angle = t.num("light_angle") % 360.0;
    let (sin, cos) = rotation.to_radians().sin_cos();
    let (cx, cy) = (t.wf * 0.5, t.hf * 0.5);
    let distortion = pct(t, "distortion") * 0.5;
    let rounding = pct(t, "rounding");
    let (ly, lx) = (light_angle - rotation).to_radians().sin_cos();
    let relief = pct(t, "relief") * pct(t, "light_strength");
    let tint = t.color("tint_color");
    let amount = pct(t, "tint_amount");
    let variation = pct(t, "tint_variation");
    let outline = t.color("outline_color");
    let width = pct(t, "outline_width");
    let opacity = pct(t, "outline_opacity");
    let weight = reveal(t);
    let strength = bell(t.p);
    paint(t.w, t.h, |x, y| {
        let mut gx = (cos * (x - cx) + sin * (y - cy) + cx) / pitch;
        let mut gy = (cos * (y - cy) - sin * (x - cx) + cy) / pitch;
        if distortion > 0.0 {
            (gx, gy) = (gx + distortion * gy.sin(), gy + distortion * gx.sin());
        }
        let (u, v, mut edge) = cell(gx, gy, hex);
        let (dx, dy) = (gx - u, gy - v);
        if rounding > 0.0 {
            edge += rounding * (0.5 - dx.hypot(dy) - edge);
        }
        let sx = cos * (u * pitch - cx) - sin * (v * pitch - cy) + cx;
        let sy = cos * (v * pitch - cy) + sin * (u * pitch - cx) + cy;
        let (i, j) = ((2.0 * u).round() as i32, (2.0 * v).round() as i32);
        let k = weight(sx.clamp(0.0, t.wf), sy.clamp(0.0, t.hf), hash(i, j, 7));
        let base = mix(t.pa(x, y), t.pb(x, y), k);
        let mut tile = mix(t.sac(sx, sy), t.sbc(sx, sy), k);
        if amount > 0.0 {
            tile = colour(tile, tint, amount * (1.0 - variation * hash(i, j, 23)));
        }
        if relief > 0.0 {
            let light = relief * (dx * lx + dy * ly);
            tile = colour(tile, [if light > 0.0 { 1.0 } else { 0.0 }; 4], light.abs());
        }
        if width > 0.0 {
            tile = colour(tile, outline, opacity * ((width - edge) * pitch + 0.5).clamp(0.0, 1.0));
        }
        let coverage = if rounding > 0.0 { (edge * pitch + 0.5).clamp(0.0, 1.0) } else { 1.0 };
        mix(tile, base, 1.0 - strength * coverage)
    })
}
