//! Item recognition: compare filled cells with icon fingerprints. 1×1 items (currency, omens,
//! runes, …) are compared at 16×16; larger items (uniques) at 8×8 per cell.
//!
//! * Only pixels where the icon is opaque count, so the slot background does not matter; the
//!   top-left corner of 1×1 cells is skipped because the stack size is printed there.
//! * Brightness and contrast are normalised on both sides first: the game dims items it shows
//!   on a red background (unusable) and greys out some omens, but their shapes and colour
//!   proportions stay.
//! * A match must clearly beat the best *different-looking* item. Items that share one icon
//!   (e.g. Exalted / Greater / Perfect Exalted Orb) are reported together.

use std::collections::HashMap;

use crate::{Grid, Image, LARGE_CELL, SMALL_SIDE, cell_px, sample_rect};

/// One icon fingerprint: RGBA, `cell_px(w, h) * w` × `cell_px(w, h) * h` pixels.
#[derive(Debug, Clone)]
pub struct Icon {
    pub item: u64,
    pub w: u8,
    pub h: u8,
    pub px: Vec<u8>,
}

/// Icons prepared for fast comparison.
pub struct Catalog {
    small: Vec<Prepared>,
    large: Vec<Prepared>,
    /// Items per distinct picture.
    same_art: HashMap<u64, Vec<u64>>,
    /// Item → (is large, index into `small`/`large`).
    by_item: HashMap<u64, (bool, usize)>,
}

#[derive(Clone)]
struct Prepared {
    item: u64,
    art: u64,
    w: u8,
    h: u8,
    /// RGB per fingerprint pixel (3 bytes each), as the picture has it. Kept as bytes: the
    /// brightness-normalised value is `byte * scale - offset`, worked out while comparing,
    /// which costs a fifth of the memory of keeping it as floats.
    rgb: Vec<u8>,
    scale: f32,
    offset: f32,
    /// Share of each cell the art covers (alpha), row by row: an empty-looking cell is
    /// allowed under an item only where its art is (nearly) transparent.
    cover: Vec<f32>,
    /// Weighted mean colourfulness of the art (max − min channel, 0..1).
    colour: f32,
    /// Weighted mean grey of the art (0..1), before normalising.
    mean: f32,
    /// Alpha weight per pixel, 0–255 (zero where ignored).
    weight: Vec<u8>,
    total: f32,
}

/// A recognised item: its block of cells, the item (the first of those sharing its picture)
/// and how close the match was (lower is better).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Hit {
    pub col: u32,
    pub row: u32,
    pub w: u8,
    pub h: u8,
    pub item: u64,
    pub distance: f32,
}

/// Largest normalised distance trusted for 1×1 items (true matches measured 0.09–0.32,
/// different items ≥ 0.5) and the margin the best must keep over a different-looking item.
pub const SMALL_MAX: f32 = 0.42;
pub const SMALL_MARGIN: f32 = 1.25;
/// Up to this distance a one-cell match is taken whatever lies around it.
pub const SMALL_SURE: f32 = 0.33;
/// Same for multi-cell items (true matches 0.07–0.56, the best other ≥ 0.6).
pub const LARGE_MAX: f32 = 0.62;
pub const LARGE_MARGIN: f32 = 1.15;

/// One byte step of a 0–1 value.
const BYTE: f32 = 1.0 / 255.0;

/// Sum of byte weights as a 0–1 total.
fn weigh(weight: &[u8]) -> f32 {
    weight.iter().map(|&w| w as f32 * BYTE).sum()
}

fn fnv(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &b| (h ^ b as u64).wrapping_mul(0x100_0000_01b3))
}

/// Weighted mean and standard deviation of the grey level.
fn stats(rgb: &[f32], weight: &[u8], total: f32) -> (f32, f32) {
    let mut mean = 0.0;
    for (k, &w) in weight.iter().enumerate() {
        mean += w as f32 * BYTE * (rgb[k * 3] + rgb[k * 3 + 1] + rgb[k * 3 + 2]) / 3.0;
    }
    mean /= total;
    let mut var = 0.0;
    for (k, &w) in weight.iter().enumerate() {
        let g = (rgb[k * 3] + rgb[k * 3 + 1] + rgb[k * 3 + 2]) / 3.0 - mean;
        var += w as f32 * BYTE * g * g;
    }
    (mean, (var / total).sqrt() + 0.02)
}

impl Catalog {
    pub fn new(icons: &[Icon]) -> Self {
        let mut small = Vec::new();
        let mut large = Vec::new();
        let mut same_art: HashMap<u64, Vec<u64>> = HashMap::new();
        for icon in icons {
            let side = cell_px(icon.w, icon.h);
            let (pw, ph) = (side * icon.w as usize, side * icon.h as usize);
            if icon.px.len() != pw * ph * 4 {
                continue;
            }
            let mut rgb = Vec::with_capacity(pw * ph * 3);
            let mut weight = Vec::with_capacity(pw * ph);
            for y in 0..ph {
                for x in 0..pw {
                    let i = (y * pw + x) * 4;
                    rgb.extend(icon.px[i..i + 3].iter().map(|&v| v as f32 / 255.0));
                    let stack_corner = icon.w == 1 && icon.h == 1 && y < SMALL_SIDE * 3 / 10 && x < SMALL_SIDE * 37 / 100;
                    weight.push(if stack_corner { 0 } else { icon.px[i + 3] });
                }
            }
            let total = weigh(&weight);
            if total < 8.0 {
                continue;
            }
            let (mean, sd) = stats(&rgb, &weight, total);
            let (scale, offset) = (BYTE / sd, mean / sd);
            let bytes: Vec<u8> = icon.px.chunks_exact(4).flat_map(|c| [c[0], c[1], c[2]]).collect();
            let mut cover = vec![0f32; icon.w as usize * icon.h as usize];
            for y in 0..ph {
                for x in 0..pw {
                    cover[(y / side) * icon.w as usize + x / side] += icon.px[(y * pw + x) * 4 + 3] as f32 / 255.0;
                }
            }
            for c in &mut cover {
                *c /= (side * side) as f32;
            }
            let art = fnv(&icon.px) ^ ((icon.w as u64) << 56 | (icon.h as u64) << 48);
            same_art.entry(art).or_default().push(icon.item);
            let colour = rgb
                .chunks_exact(3)
                .zip(&weight)
                .map(|(c, &w)| w as f32 * BYTE * (c[0].max(c[1]).max(c[2]) - c[0].min(c[1]).min(c[2])))
                .sum::<f32>()
                / total;
            let p = Prepared { item: icon.item, art, w: icon.w, h: icon.h, rgb: bytes, scale, offset, cover, colour, mean, weight, total };
            if icon.w == 1 && icon.h == 1 { small.push(p) } else { large.push(p) }
        }
        let mut by_item = HashMap::new();
        for (i, p) in small.iter().enumerate() {
            by_item.insert(p.item, (false, i));
        }
        for (i, p) in large.iter().enumerate() {
            by_item.insert(p.item, (true, i));
        }
        Self { small, large, same_art, by_item }
    }

    /// Compare one screen box with one known item: its normalised distance (lower is better,
    /// see `SMALL_MAX`) and how bright the box is against the art (an empty special-tab slot
    /// shows the item's picture darkened). `None` if the item has no art.
    pub fn compare(&self, img: &Image, rect: (f32, f32, f32, f32), item: u64) -> Option<(f32, f32)> {
        let &(large, i) = self.by_item.get(&item)?;
        let p = if large { &self.large[i] } else { &self.small[i] };
        let side = cell_px(p.w, p.h);
        let (sw, sh) = (side * p.w as usize, side * p.h as usize);
        let mut sample = vec![0.0; sw * sh * 3];
        let (x, y, w, h) = rect;
        sample_rect(img, x + 1.0, y + 1.0, w - 1.0, h - 1.0, sw, sh, &mut sample);
        let (mean, _) = stats(&sample, &p.weight, p.total);
        Some((distance(&sample, p, f32::INFINITY), mean / p.mean.max(0.01)))
    }

    pub fn len(&self) -> usize {
        self.small.len() + self.large.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Which of `items` a one-cell box shows, judged by its upper part only: the game writes
    /// a gem's level across the lower part, which a whole-picture match trips over. Returns
    /// the item, its distance and the distance of the closest different picture.
    pub fn closest_above(&self, img: &Image, rect: (f32, f32, f32, f32), items: &[u64]) -> Option<(u64, f32, f32)> {
        let (x, y, w, h) = rect;
        let mut sample = vec![0f32; SMALL_SIDE * SMALL_SIDE * 3];
        sample_rect(img, x + 1.0, y + 1.0, w - 1.0, h - 1.0, SMALL_SIDE, SMALL_SIDE, &mut sample);
        let mut best: Option<(u64, u64, f32)> = None;
        let mut second = f32::INFINITY;
        let mut tried: Vec<u64> = Vec::new();
        for item in items {
            let Some(&(false, i)) = self.by_item.get(item) else { continue };
            let icon = &self.small[i];
            if tried.contains(&icon.art) {
                continue;
            }
            tried.push(icon.art);
            let mut upper = icon.clone();
            for (k, w) in upper.weight.iter_mut().enumerate() {
                if k / SMALL_SIDE >= SMALL_SIDE * 55 / 100 {
                    *w = 0;
                }
            }
            upper.total = weigh(&upper.weight);
            if upper.total <= 0.0 {
                continue;
            }
            let d = distance(&sample, &upper, f32::INFINITY);
            match best {
                Some((_, _, bd)) if d >= bd => second = second.min(d),
                Some((_, _, bd)) => {
                    second = second.min(bd);
                    best = Some((icon.item, icon.art, d));
                }
                None => best = Some((icon.item, icon.art, d)),
            }
        }
        best.map(|(item, _, d)| (item, d, second))
    }

    /// Every item drawn with the same picture as `item` (including itself).
    pub fn same_art(&self, item: u64) -> &[u64] {
        self.small
            .iter()
            .chain(&self.large)
            .find(|p| p.item == item)
            .and_then(|p| self.same_art.get(&p.art))
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }
}

/// Whether the picture continues across any edge of a hit: along the edge, the share of points
/// with art (not backdrop) a few pixels inside and a few pixels outside the grid line.
fn art_crosses_edge(img: &Image, grid: &Grid, hit: &Hit) -> bool {
    let (x, y, w, h) = grid.rect(hit.col, hit.row, hit.w as u32, hit.h as u32);
    let off = (grid.cell * 0.08).max(2.0);
    let art = |px: f32, py: f32| {
        if px < 0.0 || py < 0.0 || px as usize >= img.width || py as usize >= img.height {
            return false;
        }
        let [r, g, b] = img.rgb(px as usize, py as usize);
        r.max(g).max(b) >= ART_LEVEL && r.max(g).max(b) - r.min(g).min(b) < 160
    };
    let share = |pts: &mut dyn Iterator<Item = (f32, f32, f32, f32)>| {
        let (mut both, mut n) = (0, 0);
        for (ax, ay, bx, by) in pts {
            n += 1;
            if art(ax, ay) && art(bx, by) {
                both += 1;
            }
        }
        n > 0 && both as f32 / n as f32 >= CROSS_SHARE
    };
    let (gx, gy) = (grid.x, grid.y);
    let inside_x = |cx: f32| cx > gx + 1.0 && cx < gx + grid.cell * grid.cols as f32 - 1.0;
    let inside_y = |cy: f32| cy > gy + 1.0 && cy < gy + grid.cell * grid.rows as f32 - 1.0;
    let steps = |len: f32| (0..(len as usize)).step_by(2).map(|t| t as f32 + 0.5);
    let left = inside_x(x - off) && share(&mut steps(h).map(|t| (x + off, y + t, x - off, y + t)));
    let right = inside_x(x + w + off) && share(&mut steps(h).map(|t| (x + w - off, y + t, x + w + off, y + t)));
    let top = inside_y(y - off) && share(&mut steps(w).map(|t| (x + t, y + off, x + t, y - off)));
    let bottom = inside_y(y + h + off) && share(&mut steps(w).map(|t| (x + t, y + h - off, x + t, y + h + off)));
    left || right || top || bottom
}

/// Brighter than any backdrop (blue/green/red ≈ 29, empty slot ≈ 6, grid line ≈ 45).
const ART_LEVEL: u8 = 60;
/// Share of an edge where art sits on both sides of the line for the match to be cut.
const CROSS_SHARE: f32 = 0.12;

/// Normalised distance between a screen sample (RGB 0..1) and an icon; stops early (returns
/// infinity) once it exceeds `limit`.
/// Below this mean colourfulness (max − min channel, 0..1) a screen box counts as greyed out:
/// the game draws items the player cannot take (Favours without enough tribute) in grey.
/// Largest distance for a 2×1 (belt) match.
const BELT_MAX: f32 = 0.33;
/// Largest distance for a one-cell match in the half-size cells of a quad tab.
const QUAD_SMALL_MAX: f32 = 0.33;
const GREY_SATURATION: f32 = 0.035;
/// Below this mean colourfulness an empty-looking cell is a bare slot (grey, ~0.0), not an
/// item's tinted backdrop (blue, green or red, ~0.08–0.1).
const BARE_COLOUR: f32 = 0.03;
/// A box with less than this share of its art's colourfulness is the art greyed out.
const GREYED_SHARE: f32 = 0.45;

fn distance(sample: &[f32], icon: &Prepared, limit: f32) -> f32 {
    // One pass over the box for its weighted mean, spread and colourfulness. Weights stay
    // as bytes here (0–255), so every total below is 255 times the 0–1 one.
    let total = icon.total * 255.0;
    let (mut sum, mut squares, mut colour) = (0f32, 0f32, 0f32);
    for (c, &w) in sample.chunks_exact(3).zip(&icon.weight) {
        if w == 0 {
            continue;
        }
        let w = w as f32;
        let g = (c[0] + c[1] + c[2]) / 3.0;
        sum += w * g;
        squares += w * g * g;
        colour += w * (c[0].max(c[1]).max(c[2]) - c[0].min(c[1]).min(c[2]));
    }
    let mean = sum / total;
    let sd = (squares / total - mean * mean).max(0.0).sqrt() + 0.02;
    // Greyed out (Favours you cannot afford): the box has far less colour than the art, or
    // none at all. Then only the shape (brightness) can be compared. Otherwise colour counts:
    // some currency differs only by colour.
    let colour = colour / total;
    let greyed = colour < GREY_SATURATION || (icon.colour > 0.08 && colour < icon.colour * GREYED_SHARE);
    // `(box - mean) / sd - (byte * scale - offset)`, with the constants gathered.
    let inv = 1.0 / sd;
    let shift = icon.offset - mean * inv;
    if greyed {
        let stop = limit * total;
        let mut acc = 0.0;
        for ((c, i), &w) in sample.chunks_exact(3).zip(icon.rgb.chunks_exact(3)).zip(&icon.weight) {
            if w == 0 {
                continue;
            }
            let art = (i[0] as f32 + i[1] as f32 + i[2] as f32) / 3.0 * icon.scale;
            let d = (c[0] + c[1] + c[2]) / 3.0 * inv + shift - art;
            acc += d * d * w as f32;
            if acc > stop {
                return f32::INFINITY;
            }
        }
        return acc / total;
    }
    let stop = limit * total * 3.0;
    let mut acc = 0.0;
    for ((c, i), &w) in sample.chunks_exact(3).zip(icon.rgb.chunks_exact(3)).zip(&icon.weight) {
        if w == 0 {
            continue;
        }
        let d0 = c[0] * inv + shift - i[0] as f32 * icon.scale;
        let d1 = c[1] * inv + shift - i[1] as f32 * icon.scale;
        let d2 = c[2] * inv + shift - i[2] as f32 * icon.scale;
        acc += (d0 * d0 + d1 * d1 + d2 * d2) * w as f32;
        if acc > stop {
            return f32::INFINITY;
        }
    }
    acc / total / 3.0
}

/// Best and runner-up (different picture) among `icons` for one sample.
fn best_two<'a>(sample: &[f32], icons: impl Iterator<Item = &'a Prepared>, cap: f32) -> Option<(f32, &'a Prepared, f32)> {
    let mut best: Option<(f32, &Prepared)> = None;
    let mut second = f32::INFINITY;
    for icon in icons {
        // A candidate only matters if it beats the runner-up bound.
        let limit = second.min(cap * 2.0);
        let d = distance(sample, icon, limit);
        if !d.is_finite() {
            continue;
        }
        match best {
            Some((bd, b)) if d < bd => {
                if b.art != icon.art {
                    second = second.min(bd);
                }
                best = Some((d, icon));
            }
            Some((_, b)) => {
                if b.art != icon.art {
                    second = second.min(d);
                }
            }
            None => best = Some((d, icon)),
        }
    }
    best.map(|(d, icon)| (d, icon, second))
}

/// Recognise the items of one grid. Multi-cell items are placed best-first, then the
/// remaining filled cells are tried as 1×1 items. Cells that match nothing are left out.
pub fn recognise(img: &Image, grid: &Grid, catalog: &Catalog) -> Vec<Hit> {
    let (cols, rows) = (grid.cols as usize, grid.rows as usize);
    let filled: Vec<bool> = (0..rows * cols).map(|i| !grid.is_empty(img, (i % cols) as u32, (i / cols) as u32)).collect();
    let mut taken = vec![false; rows * cols];
    let mut hits = Vec::new();

    // Every filled cell as a 1×1 item first: a multi-cell guess must not swallow cells that
    // clearly hold small items of their own (a 2×1 belt laid over two runes).
    // Quad tabs (a guild stash) draw items at half size: less detail, so a closer match.
    let small_max = if grid.cell < 36.0 { QUAD_SMALL_MAX } else { SMALL_MAX };
    let mut small: Vec<Option<(f32, u64)>> = vec![None; rows * cols];
    let mut sample = vec![0f32; SMALL_SIDE * SMALL_SIDE * 3];
    for i in (0..rows * cols).filter(|&i| filled[i]) {
        let (x, y, w, h) = grid.rect((i % cols) as u32, (i / cols) as u32, 1, 1);
        sample_rect(img, x + 1.0, y + 1.0, w - 1.0, h - 1.0, SMALL_SIDE, SMALL_SIDE, &mut sample);
        if let Some((d, icon, second)) = best_two(&sample, catalog.small.iter(), small_max) {
            if d <= small_max && second >= d * SMALL_MARGIN {
                small[i] = Some((d, icon.item));
            }
        }
    }

    if !catalog.large.is_empty() {
        // 8×8 samples of every cell, computed once. Empty-looking cells are sampled too: some
        // items' art does not reach their last cell (a spear's tip leaves its 4th cell dark).
        let per = LARGE_CELL * LARGE_CELL * 3;
        let mut cells = vec![0f32; rows * cols * per];
        for i in 0..rows * cols {
            let (x, y, w, h) = grid.rect((i % cols) as u32, (i / cols) as u32, 1, 1);
            sample_rect(img, x + 1.0, y + 1.0, w - 1.0, h - 1.0, LARGE_CELL, LARGE_CELL, &mut cells[i * per..(i + 1) * per]);
        }
        // A dark cell may still be part of an item (its art does not reach it) when it carries
        // the item's tinted backdrop; a bare slot is plain grey and never belongs to one.
        let bare: Vec<bool> = (0..rows * cols)
            .map(|i| {
                let px = &cells[i * per..(i + 1) * per];
                let colour: f32 = px.chunks(3).map(|p| p[0].max(p[1]).max(p[2]) - p[0].min(p[1]).min(p[2])).sum::<f32>()
                    / (LARGE_CELL * LARGE_CELL) as f32;
                !filled[i] && colour < BARE_COLOUR
            })
            .collect();
        // Per top-left cell and size: the best icon, if it clearly beats different-looking ones.
        let mut sizes: Vec<(u8, u8)> = catalog.large.iter().map(|p| (p.w, p.h)).collect();
        sizes.sort_unstable();
        sizes.dedup();
        let mut sample = Vec::new();
        let mut candidates: Vec<(f32, usize, usize, &Prepared)> = Vec::new();
        for r in 0..rows {
            for c in 0..cols {
                for &(iw, ih) in &sizes {
                    let (iw, ih) = (iw as usize, ih as usize);
                    if c + iw > cols || r + ih > rows {
                        continue;
                    }
                    // Empty-looking cells are allowed only where the item's art is transparent
                    // (checked per icon below); most of the block must look filled.
                    let empty: Vec<usize> =
                        (0..iw * ih).filter(|&k| !filled[(r + k / iw) * cols + c + k % iw]).collect();
                    if empty.len() * 4 > iw * ih
                        || !filled[r * cols + c]
                        || empty.iter().any(|&k| bare[(r + k / iw) * cols + c + k % iw])
                    {
                        continue;
                    }
                    let pw = iw * LARGE_CELL;
                    sample.clear();
                    sample.resize(pw * ih * LARGE_CELL * 3, 0.0);
                    for dy in 0..ih {
                        for dx in 0..iw {
                            let src = &cells[((r + dy) * cols + c + dx) * per..][..per];
                            for y in 0..LARGE_CELL {
                                let row0 = ((dy * LARGE_CELL + y) * pw + dx * LARGE_CELL) * 3;
                                sample[row0..row0 + LARGE_CELL * 3].copy_from_slice(&src[y * LARGE_CELL * 3..(y + 1) * LARGE_CELL * 3]);
                            }
                        }
                    }
                    let same_size = catalog
                        .large
                        .iter()
                        .filter(|p| p.w as usize == iw && p.h as usize == ih && empty.iter().all(|&k| p.cover[k] < 0.25));
                    if let Some((d, icon, second)) = best_two(&sample, same_size, LARGE_MAX) {
                        let beaten = (0..ih * iw).any(|k| small[(r + k / iw) * cols + c + k % iw].is_some_and(|(sd, _)| sd < d));
                        // A 2×1 is the shape most easily formed by two halves of other items (a belt
                        // across a shield and a circlet): it must match closely.
                        let max = if iw == 2 && ih == 1 { BELT_MAX } else { LARGE_MAX };
                        if d <= max && second >= d * LARGE_MARGIN && !beaten {
                            candidates.push((d, r, c, icon));
                        }
                    }
                }
            }
        }
        candidates.sort_by(|a, b| a.0.total_cmp(&b.0));
        for (d, r, c, icon) in candidates {
            let (iw, ih) = (icon.w as usize, icon.h as usize);
            if (0..ih).any(|dy| (0..iw).any(|dx| taken[(r + dy) * cols + c + dx])) {
                continue;
            }
            for dy in 0..ih {
                for dx in 0..iw {
                    taken[(r + dy) * cols + c + dx] = true;
                }
            }
            hits.push(Hit { col: c as u32, row: r as u32, w: icon.w, h: icon.h, item: icon.item, distance: d });
        }
    }

    for i in (0..rows * cols).filter(|&i| !taken[i]) {
        if let Some((d, item)) = small[i] {
            hits.push(Hit { col: (i % cols) as u32, row: (i / cols) as u32, w: 1, h: 1, item, distance: d });
        }
    }
    // A multi-cell match whose art runs on across one of its edges cuts through a bigger item
    // (a 1×4 unique on one column of a 2×4 crossbow): an item's art never leaves its own cells.
    // The same for a one-cell match that is not a close one: a cell of a bigger item the
    // catalog has no picture for (the tip of a two-handed sword read as an orb). A close
    // match stays: neighbouring items' art may touch across a line.
    hits.retain(|h| (h.w as u32 * h.h as u32 == 1 && h.distance <= SMALL_SURE) || !art_crosses_edge(img, grid, h));
    hits
}
