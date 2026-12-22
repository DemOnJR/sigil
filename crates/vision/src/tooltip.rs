//! Find an item tooltip: the game draws its body as an almost pure black panel (channels 0–2),
//! darker than anything else on screen — even empty inventory cells spread over 0–10. The
//! title bar sits directly above the body.

use crate::Image;
use crate::wide::count_black;

/// The tooltip body (below the title bar), in pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Panel {
    pub x: usize,
    pub y: usize,
    pub width: usize,
    pub height: usize,
}

const BLOCK: usize = 8;
/// A block is "tooltip black" when this share of its pixels has every channel <= 2.
const BLACK_SHARE: f32 = 0.6;

/// The largest tooltip-black panel, if one is big enough to be a tooltip: at least a quarter of
/// the screen height wide (≈ 270 px at 1080p) and a tenth of it tall, and nowhere near the whole
/// screen (a loading screen, the dark around a lit spot of a cave). Text lines inside the body
/// break the black up; the panel is the bounding box of the connected black blocks around them.
pub fn find_tooltip(img: &Image) -> Option<Panel> {
    let (bw, bh) = (img.width / BLOCK, img.height / BLOCK);
    if bw == 0 || bh == 0 {
        return None;
    }
    let need = (BLOCK * BLOCK) as f32 * BLACK_SHARE;
    let mut black = vec![false; bw * bh];
    let mut counts = vec![0u32; bw * BLOCK];
    for (by, blocks) in black.chunks_exact_mut(bw).enumerate() {
        counts.fill(0);
        for y in by * BLOCK..(by + 1) * BLOCK {
            count_black(&img.bgra[y * img.width * 4..(y * img.width + bw * BLOCK) * 4], &mut counts);
        }
        for (block, columns) in blocks.iter_mut().zip(counts.as_chunks::<BLOCK>().0) {
            *block = columns.iter().sum::<u32>() as f32 >= need;
        }
    }

    // Connected components (4-neighbours), keep the biggest tooltip-sized one.
    let mut seen = vec![false; bw * bh];
    let mut best: Option<(usize, Panel)> = None;
    let mut stack = Vec::new();
    for start in 0..bw * bh {
        if !black[start] || seen[start] {
            continue;
        }
        seen[start] = true;
        stack.push(start);
        let (mut area, mut x0, mut y0, mut x1, mut y1) = (0, usize::MAX, usize::MAX, 0, 0);
        while let Some(i) = stack.pop() {
            let (x, y) = (i % bw, i / bw);
            area += 1;
            (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x), y1.max(y));
            let mut push = |j: usize| {
                if black[j] && !seen[j] {
                    seen[j] = true;
                    stack.push(j);
                }
            };
            if x > 0 { push(i - 1) }
            if x + 1 < bw { push(i + 1) }
            if y > 0 { push(i - bw) }
            if y + 1 < bh { push(i + bw) }
        }
        let panel = Panel { x: x0 * BLOCK, y: y0 * BLOCK, width: (x1 - x0 + 1) * BLOCK, height: (y1 - y0 + 1) * BLOCK };
        let boxed = (x1 - x0 + 1) * (y1 - y0 + 1);
        let big = panel.width * 4 >= img.height && panel.height * 10 >= img.height;
        let small = panel.width * 10 <= img.height * 9 && panel.height * 10 <= img.height * 9;
        // Text takes up to about half of the body; less than a third black is not a panel.
        if big && small && area * 3 >= boxed && best.is_none_or(|(a, _)| area > a) {
            best = Some((area, panel));
        }
    }
    best.map(|(_, p)| p)
}
