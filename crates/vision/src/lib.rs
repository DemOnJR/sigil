//! Screen recognition for the price layer: find item grids (Ritual favours, inventory, stash
//! tabs, any size) on a picture of the game, tell empty cells from filled ones, and recognise
//! items by comparing them with small fingerprints of their icons.
//!
//! Everything here works on pixels the player already sees; nothing is read from the game.
//! No calibration: grids are found by their 1-pixel cell lines, at any resolution.

mod grid;
mod lines;
mod matcher;
mod sample;
mod stash;
mod tooltip;
mod wide;

pub use grid::{Grid, find_grids};
pub use matcher::{Catalog, Hit, Icon, Memory, SMALL_MARGIN, SMALL_MAX, SMALL_SURE, recognise};
pub use stash::{FILLED_BRIGHTNESS, Slot, SlotHit, StashLayouts, StashRead, TabLayout, free_slots, read_stash};
pub use tooltip::{Panel, find_tooltip};

/// A picture of the game: 4 bytes per pixel in blue, green, red, unused order, rows top-down.
#[derive(Clone, Copy)]
pub struct Image<'a> {
    pub width: usize,
    pub height: usize,
    pub bgra: &'a [u8],
}

impl Image<'_> {
    #[inline]
    pub fn rgb(&self, x: usize, y: usize) -> [u8; 3] {
        let i = (y * self.width + x) * 4;
        [self.bgra[i + 2], self.bgra[i + 1], self.bgra[i]]
    }
}

/// Side of one fingerprint cell for 1×1 items (stackables have fine detail).
pub const SMALL_SIDE: usize = 16;
/// Pixels per inventory cell for multi-cell items (uniques).
pub const LARGE_CELL: usize = 8;

/// Pixels per cell a fingerprint of an item `w`×`h` cells uses.
pub fn cell_px(w: u8, h: u8) -> usize {
    if w == 1 && h == 1 { SMALL_SIDE } else { LARGE_CELL }
}

/// Shrink an RGBA picture to `out_w`×`out_h` by area averaging. Colours are averaged weighted
/// by alpha, so transparent pixels do not darken edges; alpha is averaged plainly.
pub fn fingerprint(rgba: &[u8], w: usize, h: usize, out_w: usize, out_h: usize) -> Vec<u8> {
    let mut out = vec![0u8; out_w * out_h * 4];
    for oy in 0..out_h {
        let (y0, y1) = (oy * h / out_h, ((oy + 1) * h / out_h).max(oy * h / out_h + 1));
        for ox in 0..out_w {
            let (x0, x1) = (ox * w / out_w, ((ox + 1) * w / out_w).max(ox * w / out_w + 1));
            let (mut r, mut g, mut b, mut a, mut n) = (0u64, 0u64, 0u64, 0u64, 0u64);
            for y in y0..y1.min(h) {
                for x in x0..x1.min(w) {
                    let i = (y * w + x) * 4;
                    let al = rgba[i + 3] as u64;
                    r += rgba[i] as u64 * al;
                    g += rgba[i + 1] as u64 * al;
                    b += rgba[i + 2] as u64 * al;
                    a += al;
                    n += 1;
                }
            }
            let o = (oy * out_w + ox) * 4;
            if a > 0 {
                out[o] = (r / a) as u8;
                out[o + 1] = (g / a) as u8;
                out[o + 2] = (b / a) as u8;
            }
            out[o + 3] = (a / n.max(1)) as u8;
        }
    }
    out
}
