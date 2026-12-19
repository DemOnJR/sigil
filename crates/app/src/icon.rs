// The Sigil mark: two gold chevrons that close into a diamond around a small solid diamond,
// split by a diagonal cut so the pair reads as an S, on a dark rounded square. Original
// artwork, drawn in code so the exe icon, the window icons and the tray icon are the same
// picture at every size. The website draws the same shapes as an SVG.
//
// Also included by `build.rs`, which writes the multi-size `.ico` embedded in the exe, so
// this file must stay free of crate imports.

/// The mark as `size × size` RGBA pixels (straight alpha), anti-aliased by 4×4 supersampling.
pub fn rgba(size: u32) -> Vec<u8> {
    // Gold runs from light at the top left to deep at the bottom right; the ground is lit from above.
    const GOLD_LIGHT: [f32; 3] = [255.0, 218.0, 120.0];
    const GOLD_DEEP: [f32; 3] = [222.0, 152.0, 44.0];
    const BG_TOP: [f32; 3] = [30.0, 29.0, 38.0];
    const BG_BOTTOM: [f32; 3] = [13.0, 13.0, 18.0];
    const EDGE: [f32; 3] = [66.0, 58.0, 42.0];
    const SS: u32 = 4;
    // Small sizes get a heavier mark and a wider cut, so both survive at 16 pixels.
    let small = size <= 24;
    let (ring_in, ring_out, core, cut) = if small { (0.46, 0.84, 0.22, 0.15) } else { (0.52, 0.80, 0.24, 0.11) };
    let mix = |a: [f32; 3], b: [f32; 3], t: f32| [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t];
    let n = size as f32;
    let mut out = Vec::with_capacity((size * size * 4) as usize);
    for py in 0..size {
        for px in 0..size {
            let (mut sum, mut hits) = ([0.0f32; 3], 0.0f32);
            for sy in 0..SS {
                for sx in 0..SS {
                    // -1..1 across the icon.
                    let x = ((px * SS + sx) as f32 + 0.5) / (n * SS as f32) * 2.0 - 1.0;
                    let y = ((py * SS + sy) as f32 + 0.5) / (n * SS as f32) * 2.0 - 1.0;
                    if !rounded_square(x, y, 0.96, 0.34) {
                        continue;
                    }
                    let d = x.abs() + y.abs();
                    let chevrons = (ring_in..=ring_out).contains(&d) && (x + y).abs() >= cut;
                    let colour = if chevrons || d <= core {
                        mix(GOLD_LIGHT, GOLD_DEEP, ((x + y) / 1.6 + 0.5).clamp(0.0, 1.0))
                    } else if rounded_square(x, y, 0.90, 0.30) {
                        mix(BG_TOP, BG_BOTTOM, (y + 1.0) / 2.0)
                    } else {
                        EDGE
                    };
                    for c in 0..3 {
                        sum[c] += colour[c];
                    }
                    hits += 1.0;
                }
            }
            let alpha = hits / (SS * SS) as f32;
            let rgb = if hits > 0.0 { [sum[0] / hits, sum[1] / hits, sum[2] / hits] } else { [0.0; 3] };
            out.extend_from_slice(&[rgb[0] as u8, rgb[1] as u8, rgb[2] as u8, (alpha * 255.0).round() as u8]);
        }
    }
    out
}

/// Inside a square of half-size `half` with corner radius `r` (all in -1..1 units)?
fn rounded_square(x: f32, y: f32, half: f32, r: f32) -> bool {
    let (dx, dy) = ((x.abs() - (half - r)).max(0.0), (y.abs() - (half - r)).max(0.0));
    x.abs() <= half && y.abs() <= half && dx * dx + dy * dy <= r * r
}
