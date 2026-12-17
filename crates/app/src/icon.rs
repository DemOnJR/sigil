// The Sigil mark: a gold diamond ring around a small diamond, cut by a thin vertical stroke
// (a rune-like sigil), on a dark rounded square. Original artwork, drawn in code so the
// exe icon, the window icons and the tray icon are the same picture at every size.
//
// Also included by `build.rs`, which writes the multi-size `.ico` embedded in the exe, so
// this file must stay free of crate imports.

/// The mark as `size × size` RGBA pixels (straight alpha), anti-aliased by 4×4 supersampling.
pub fn rgba(size: u32) -> Vec<u8> {
    const GOLD: [f32; 3] = [242.0, 193.0, 78.0];
    const BG: [f32; 3] = [18.0, 18.0, 24.0];
    const EDGE: [f32; 3] = [58.0, 52.0, 40.0];
    const SS: u32 = 4;
    let n = size as f32;
    let mut out = Vec::with_capacity((size * size * 4) as usize);
    for py in 0..size {
        for px in 0..size {
            let (mut gold, mut bg, mut edge) = (0.0f32, 0.0f32, 0.0f32);
            for sy in 0..SS {
                for sx in 0..SS {
                    // -1..1 across the icon.
                    let x = ((px * SS + sx) as f32 + 0.5) / (n * SS as f32) * 2.0 - 1.0;
                    let y = ((py * SS + sy) as f32 + 0.5) / (n * SS as f32) * 2.0 - 1.0;
                    let in_square = rounded_square(x, y, 0.96, 0.34);
                    let in_inner = rounded_square(x, y, 0.90, 0.30);
                    let d = x.abs() + y.abs();
                    let ring = (0.58..=0.80).contains(&d);
                    let core = d <= 0.22;
                    let stroke = x.abs() <= 0.05 && y.abs() <= 0.58 && d >= 0.30;
                    if in_square && (ring || core || stroke) {
                        gold += 1.0;
                    } else if in_inner {
                        bg += 1.0;
                    } else if in_square {
                        edge += 1.0;
                    }
                }
            }
            let total = (SS * SS) as f32;
            let alpha = (gold + bg + edge) / total;
            let mut rgb = [0.0f32; 3];
            if alpha > 0.0 {
                for c in 0..3 {
                    rgb[c] = (GOLD[c] * gold + BG[c] * bg + EDGE[c] * edge) / (gold + bg + edge);
                }
            }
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
