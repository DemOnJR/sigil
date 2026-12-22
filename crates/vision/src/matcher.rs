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
use std::hash::{BuildHasherDefault, Hasher};
use std::ops::Range;

use crate::sample::{MAX_SIDE, Room, Sample, shrink};
use crate::wide::{wide, word};
use crate::{Grid, Image, LARGE_CELL, SMALL_SIDE, cell_px};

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
    /// Items of more than one cell, those of one size side by side.
    large: Vec<Prepared>,
    /// Where in `large` each size is, in cells.
    sizes: Vec<((u8, u8), Range<usize>)>,
    /// The pictures one after the other, as bytes: for each the weight of every pixel (its
    /// alpha, zero where ignored), then its reds, its greens and its blues as the picture has
    /// them. The brightness-normalised value is `byte * scale - offset`, worked out while
    /// comparing, which costs a fifth of the memory of keeping it as floats.
    pictures: Vec<u8>,
    /// Items per distinct picture.
    same_art: HashMap<u64, Vec<u64>>,
    /// Item → (is large, index into `small`/`large`).
    by_item: HashMap<u64, (bool, usize)>,
}

struct Prepared {
    item: u64,
    art: u64,
    w: u8,
    h: u8,
    /// Where its picture starts in `Catalog::pictures`, and how many pixels it has.
    at: usize,
    len: usize,
    scale: f32,
    offset: f32,
    /// Share of each cell the art covers (alpha), row by row: an empty-looking cell is
    /// allowed under an item only where its art is (nearly) transparent.
    cover: Vec<f32>,
    /// Weighted mean colourfulness of the art (max − min channel, 0..1).
    colour: f32,
    /// Weighted mean grey of the art (0..1), before normalising.
    mean: f32,
    /// Sum of the weights, as 0–1 values.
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
        let mut large: Vec<Prepared> = Vec::new();
        let mut pictures = Vec::with_capacity(icons.iter().map(|i| i.px.len()).sum());
        let mut same_art: HashMap<u64, Vec<u64>> = HashMap::new();
        for icon in icons {
            let side = cell_px(icon.w, icon.h);
            let (pw, ph) = (side * icon.w as usize, side * icon.h as usize);
            if icon.px.len() != pw * ph * 4 || pw.max(ph) > MAX_SIDE {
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
            let at = pictures.len();
            pictures.extend_from_slice(&weight);
            for channel in 0..3 {
                pictures.extend(icon.px.chunks_exact(4).map(|c| c[channel]));
            }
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
            let p = Prepared { item: icon.item, art, w: icon.w, h: icon.h, at, len: pw * ph, scale, offset, cover, colour, mean, total };
            if icon.w == 1 && icon.h == 1 { small.push(p) } else { large.push(p) }
        }
        pictures.shrink_to_fit();
        large.sort_by_key(|p| (p.w, p.h));
        let mut sizes: Vec<((u8, u8), Range<usize>)> = Vec::new();
        for (i, p) in large.iter().enumerate() {
            match sizes.last_mut() {
                Some((size, range)) if *size == (p.w, p.h) => range.end = i + 1,
                _ => sizes.push(((p.w, p.h), i..i + 1)),
            }
        }
        let mut by_item = HashMap::new();
        for (i, p) in small.iter().enumerate() {
            by_item.insert(p.item, (false, i));
        }
        for (i, p) in large.iter().enumerate() {
            by_item.insert(p.item, (true, i));
        }
        Self { small, large, sizes, pictures, same_art, by_item }
    }

    /// Compare one screen box with one known item: its normalised distance (lower is better,
    /// see `SMALL_MAX`) and how bright the box is against the art (an empty special-tab slot
    /// shows the item's picture darkened). `None` if the item has no art.
    pub fn compare(&self, img: &Image, rect: (f32, f32, f32, f32), item: u64) -> Option<(f32, f32)> {
        self.compare_within(img, rect, item, f32::INFINITY, &mut Sample::default())
    }

    /// The same, given up as soon as the distance is above `limit`: it is then infinite.
    pub(crate) fn compare_within(&self, img: &Image, rect: (f32, f32, f32, f32), item: u64, limit: f32, sample: &mut Sample) -> Option<(f32, f32)> {
        let &(large, i) = self.by_item.get(&item)?;
        let p = if large { &self.large[i] } else { &self.small[i] };
        let side = cell_px(p.w, p.h);
        let (x, y, w, h) = rect;
        sample.read(img, (x + 1.0, y + 1.0, w - 1.0, h - 1.0), side * p.w as usize, side * p.h as usize);
        let picture = &self.pictures[p.at..][..p.len * 4];
        let (d, mean) = distance_once(sample, &picture[..p.len], &picture[p.len..], p, p.total, limit);
        Some((d, mean / p.mean.max(0.01)))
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
        let mut sample = Sample::default();
        sample.read(img, (x + 1.0, y + 1.0, w - 1.0, h - 1.0), SMALL_SIDE, SMALL_SIDE);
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
            let picture = &self.pictures[icon.at..][..icon.len * 4];
            let mut upper = picture[..icon.len].to_vec();
            upper[SMALL_SIDE * 55 / 100 * SMALL_SIDE..].fill(0);
            let total = weigh(&upper);
            if total <= 0.0 {
                continue;
            }
            let (d, _) = distance_once(&sample, &upper, &picture[icon.len..], icon, total, f32::INFINITY);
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

/// Values worked on side by side: fingerprints are whole multiples of this long.
const LANES: usize = 16;

/// The sum of a set of lanes.
#[inline(always)]
fn sum(lanes: [f32; LANES]) -> f32 {
    let eight: [f32; 8] = std::array::from_fn(|i| lanes[i] + lanes[i + 8]);
    let four: [f32; 4] = std::array::from_fn(|i| eight[i] + eight[i + 4]);
    (four[0] + four[2]) + (four[1] + four[3])
}

/// Normalised distance between a box of the screen and a picture (its weights, and its red,
/// green and blue planes), and the box's mean grey under those weights. `total` is the sum
/// of the weights. Stops early once the distance exceeds `limit`: it is then infinite.
#[inline(always)]
fn distance(sample: &Sample, weight: &[u8], rgb: &[u8], icon: &Prepared, total: f32, limit: f32) -> (f32, f32) {
    let len = weight.len();
    let lanes = |plane: usize| sample.rgb[plane * len..][..len].as_chunks::<LANES>().0;
    let art = |plane: usize| rgb[plane * len..][..len].as_chunks::<LANES>().0;
    let weight = weight.as_chunks::<LANES>().0;
    let grey = sample.grey[..len].as_chunks::<LANES>().0;
    // One pass over the box for its weighted mean, spread and colourfulness. Weights stay
    // as bytes here (0–255), so every total below is 255 times the 0–1 one.
    let total = total * 255.0;
    let (mut s, mut squares, mut colour) = ([0f32; LANES], [0f32; LANES], [0f32; LANES]);
    for ((w, g), c) in weight.iter().zip(grey).zip(sample.colour[..len].as_chunks::<LANES>().0) {
        for j in 0..LANES {
            let w = w[j] as f32;
            s[j] += w * g[j];
            squares[j] += w * g[j] * g[j];
            colour[j] += w * c[j];
        }
    }
    let mean = sum(s) / total;
    let sd = (sum(squares) / total - mean * mean).max(0.0).sqrt() + 0.02;
    // Greyed out (Favours you cannot afford): the box has far less colour than the art, or
    // none at all. Then only the shape (brightness) can be compared. Otherwise colour counts:
    // some currency differs only by colour.
    let colour = sum(colour) / total;
    let greyed = colour < GREY_SATURATION || (icon.colour > 0.08 && colour < icon.colour * GREYED_SHARE);
    // `(box - mean) / sd - (byte * scale - offset)`, with the constants gathered.
    let inv = 1.0 / sd;
    let shift = icon.offset - mean * inv;
    let (red, green, blue) = (art(0), art(1), art(2));
    let mut acc = 0.0;
    if greyed {
        let stop = limit * total;
        for k in 0..weight.len() {
            let (w, g) = (&weight[k], &grey[k]);
            let (r, gr, b) = (&red[k], &green[k], &blue[k]);
            let mut part = [0f32; LANES];
            for j in 0..LANES {
                let art = (r[j] as f32 + gr[j] as f32 + b[j] as f32) / 3.0 * icon.scale;
                let d = g[j] * inv + shift - art;
                part[j] = d * d * w[j] as f32;
            }
            acc += sum(part);
            if acc > stop {
                return (f32::INFINITY, mean);
            }
        }
        return (acc / total, mean);
    }
    let stop = limit * total * 3.0;
    let (box_red, box_green, box_blue) = (lanes(0), lanes(1), lanes(2));
    for k in 0..weight.len() {
        let w = &weight[k];
        let (r, g, b) = (&red[k], &green[k], &blue[k]);
        let (br, bg, bb) = (&box_red[k], &box_green[k], &box_blue[k]);
        let mut part = [0f32; LANES];
        for j in 0..LANES {
            let d0 = br[j] * inv + shift - r[j] as f32 * icon.scale;
            let d1 = bg[j] * inv + shift - g[j] as f32 * icon.scale;
            let d2 = bb[j] * inv + shift - b[j] as f32 * icon.scale;
            part[j] = (d0 * d0 + d1 * d1 + d2 * d2) * w[j] as f32;
        }
        acc += sum(part);
        if acc > stop {
            return (f32::INFINITY, mean);
        }
    }
    (acc / total / 3.0, mean)
}

wide! {
    fn distance_once(sample: &Sample, weight: &[u8], rgb: &[u8], icon: &Prepared, total: f32, limit: f32) -> (f32, f32) {
        distance(sample, weight, rgb, icon, total, limit)
    }
}

/// The best picture for a box, by its place among those compared, with its distance and that
/// of the closest different picture.
#[derive(Debug, Clone, Copy)]
struct Match {
    distance: f32,
    icon: u32,
    second: f32,
}

wide! {
    /// Compare a box with all of `icons` whose art leaves the cells in `empty` (one bit per
    /// cell, row by row) nearly free. Nothing further away than `cap` twice over is told apart.
    fn best_two(sample: &Sample, pictures: &[u8], icons: &[Prepared], empty: u64, cap: f32) -> Option<Match> {
        let mut best: Option<Match> = None;
        let mut second = f32::INFINITY;
        for (i, icon) in icons.iter().enumerate() {
            let mut left = empty;
            let mut fits = true;
            while left != 0 {
                fits &= icon.cover[left.trailing_zeros() as usize] < 0.25;
                left &= left - 1;
            }
            if !fits {
                continue;
            }
            let picture = &pictures[icon.at..][..icon.len * 4];
            // A candidate only matters if it beats the runner-up bound.
            let limit = second.min(cap * 2.0);
            let (d, _) = distance(sample, &picture[..icon.len], &picture[icon.len..], icon, icon.total, limit);
            if !d.is_finite() {
                continue;
            }
            match best {
                Some(b) if d < b.distance => {
                    if icons[b.icon as usize].art != icon.art {
                        second = second.min(b.distance);
                    }
                    best = Some(Match { distance: d, icon: i as u32, second });
                }
                Some(b) => {
                    if icons[b.icon as usize].art != icon.art {
                        second = second.min(d);
                    }
                }
                None => best = Some(Match { distance: d, icon: i as u32, second }),
            }
        }
        best.map(|b| Match { second, ..b })
    }
}

/// Keys that are already well mixed numbers need no hashing of their own.
#[derive(Default)]
struct AsIs(u64);

impl Hasher for AsIs {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = mix(self.0, b as u64);
        }
    }

    fn write_u64(&mut self, v: u64) {
        self.0 = v;
    }
}

#[inline(always)]
fn mix(h: u64, v: u64) -> u64 {
    (h ^ v).wrapping_mul(0x9e37_79b9_7f4a_7c15).rotate_left(29)
}

/// A number for what columns `x` and rows `y` of the picture show (first to one past the last):
/// the same pixels give the same number.
fn signature(img: &Image, x: (usize, usize), y: (usize, usize)) -> u64 {
    // Two pixels at a time, without the byte that means nothing.
    const COLOURS: u64 = 0x00ff_ffff_00ff_ffff;
    let mut lanes = [1u64, 2, 3, 4];
    for yy in y.0..y.1 {
        let (eights, rest) = img.bgra[(yy * img.width + x.0) * 4..(yy * img.width + x.1) * 4].as_chunks::<32>();
        for e in eights {
            for (lane, two) in lanes.iter_mut().zip(e.as_chunks::<8>().0) {
                *lane = mix(*lane, u64::from_le_bytes(*two) & COLOURS);
            }
        }
        for p in rest.as_chunks::<4>().0 {
            lanes[0] = mix(lanes[0], u64::from(word(p)) & COLOURS);
        }
    }
    lanes.into_iter().fold(((x.1 - x.0) as u64) << 32 | (y.1 - y.0) as u64, mix)
}

/// What one cell holds, as far as its own pixels tell.
#[derive(Clone, Copy)]
struct Cell {
    /// Its pixels and its exact place: the name of what was found out about it.
    key: u64,
    filled: bool,
    /// Empty and plain grey: a bare slot, not a dark corner of an item's tinted backdrop.
    bare: bool,
    /// The one-cell item it looks like: distance and item.
    small: Option<(f32, u64)>,
}

/// What cells were found to hold, kept from one look at the screen to the next. In a window
/// that is open all slots but the one under the mouse look the same every time, and comparing
/// a slot with the whole catalog is by far the most work there is.
#[derive(Default)]
pub struct Memory {
    look: u32,
    cells: HashMap<u64, (u32, Cell), BuildHasherDefault<AsIs>>,
    blocks: HashMap<u64, (u32, Option<Match>), BuildHasherDefault<AsIs>>,
}

/// How many cells and blocks of cells are remembered before those not seen lately go: a few
/// windows full.
const CELLS_KEPT: usize = 4096;
const BLOCKS_KEPT: usize = 8192;
/// "Lately": looked at in one of the last so many calls.
const LATELY: u32 = 12;

/// Recognise the items of one grid, without remembering anything (see [`Memory::recognise`]).
pub fn recognise(img: &Image, grid: &Grid, catalog: &Catalog) -> Vec<Hit> {
    Memory::default().recognise(img, grid, catalog)
}

impl Memory {
    /// Recognise the items of one grid. Multi-cell items are placed best-first, then the
    /// remaining filled cells are tried as 1×1 items. Cells that match nothing are left out.
    /// Cells that look as they did before are not compared again; always for one catalog.
    pub fn recognise(&mut self, img: &Image, grid: &Grid, catalog: &Catalog) -> Vec<Hit> {
        let (cols, rows) = (grid.cols as usize, grid.rows as usize);
        self.look = self.look.wrapping_add(1);
        let look = self.look;
        let lately = |at: u32| look.wrapping_sub(at) <= LATELY;
        if self.cells.len() > CELLS_KEPT {
            self.cells.retain(|_, (at, _)| lately(*at));
        }
        if self.blocks.len() > BLOCKS_KEPT {
            self.blocks.retain(|_, (at, _)| lately(*at));
        }

        // Every filled cell as a 1×1 item first: a multi-cell guess must not swallow cells that
        // clearly hold small items of their own (a 2×1 belt laid over two runes).
        // Quad tabs (a guild stash) draw items at half size: less detail, so a closer match.
        let small_max = if grid.cell < 36.0 { QUAD_SMALL_MAX } else { SMALL_MAX };
        let mut sample = Sample::default();
        let mut room = Room::default();
        let cells: Vec<Cell> = (0..rows * cols)
            .map(|i| {
                let (c, r) = ((i % cols) as u32, (i / cols) as u32);
                let (x, y, w, h) = grid.rect(c, r, 1, 1);
                let end = |from: f32, len: f32, max: usize| ((from + len) as usize).max((from + 1.0) as usize + 1).min(max);
                let (x1, y1) = (end(x, w, img.width), end(y, h, img.height));
                let shown = signature(img, (((x + 1.0) as usize).min(x1), x1), (((y + 1.0) as usize).min(y1), y1));
                let key = [x.to_bits(), y.to_bits(), grid.cell.to_bits()].into_iter().fold(shown, |k, v| mix(k, v as u64));
                if let Some((at, cell)) = self.cells.get_mut(&key) {
                    *at = look;
                    return *cell;
                }
                let inner = (x + 1.0, y + 1.0, w - 1.0, h - 1.0);
                let filled = !grid.is_empty(img, c, r);
                let mut cell = Cell { key, filled, bare: false, small: None };
                if filled {
                    sample.read(img, inner, SMALL_SIDE, SMALL_SIDE);
                    if let Some(m) = best_two(&sample, &catalog.pictures, &catalog.small, 0, small_max)
                        && m.distance <= small_max
                        && m.second >= m.distance * SMALL_MARGIN
                    {
                        cell.small = Some((m.distance, catalog.small[m.icon as usize].item));
                    }
                } else if !catalog.large.is_empty() {
                    // A dark cell may still be part of an item (its art does not reach it) when it
                    // carries the item's tinted backdrop; a bare slot is plain grey and never
                    // belongs to one.
                    sample.read(img, inner, LARGE_CELL, LARGE_CELL);
                    cell.bare = sample.colour.iter().sum::<f32>() / ((LARGE_CELL * LARGE_CELL) as f32) < BARE_COLOUR;
                }
                self.cells.insert(key, (look, cell));
                cell
            })
            .collect();

        let mut taken = vec![false; rows * cols];
        let mut hits = Vec::new();
        // 8×8 parts of the cells some block needs compared, each read once.
        const PLANE: usize = LARGE_CELL * LARGE_CELL;
        let mut parts: Vec<f32> = Vec::new();
        let mut read = vec![false; if catalog.large.is_empty() { 0 } else { rows * cols }];
        // Per top-left cell and size: the best icon, if it clearly beats different-looking ones.
        let mut candidates: Vec<(f32, usize, usize, &Prepared)> = Vec::new();
        for i in (0..rows * cols).filter(|&i| cells[i].filled) {
            let (r, c) = (i / cols, i % cols);
            for ((iw, ih), range) in &catalog.sizes {
                let (iw, ih) = (*iw as usize, *ih as usize);
                if c + iw > cols || r + ih > rows {
                    continue;
                }
                let place = |k: usize| (r + k / iw) * cols + c + k % iw;
                // Empty-looking cells are allowed only where the item's art is transparent
                // (some items' art does not reach their last cell: a spear's tip leaves its 4th
                // cell dark); most of the block must look filled.
                let empty = (0..iw * ih).filter(|&k| !cells[place(k)].filled).fold(0u64, |bits, k| bits | 1 << k);
                if empty.count_ones() as usize * 4 > iw * ih || (0..iw * ih).any(|k| cells[place(k)].bare) {
                    continue;
                }
                let key = (0..iw * ih).fold((iw << 8 | ih) as u64, |h, k| mix(h, cells[place(k)].key));
                let found = match self.blocks.get_mut(&key) {
                    Some((at, found)) => {
                        *at = look;
                        *found
                    }
                    None => {
                        parts.resize(rows * cols * PLANE * 3, 0.0);
                        let pw = iw * LARGE_CELL;
                        let len = pw * ih * LARGE_CELL;
                        sample.rgb.resize(len * 3, 0.0);
                        for k in 0..iw * ih {
                            let i = place(k);
                            let part = &mut parts[i * PLANE * 3..][..PLANE * 3];
                            if !read[i] {
                                read[i] = true;
                                let (x, y, w, h) = grid.rect((i % cols) as u32, (i / cols) as u32, 1, 1);
                                shrink(img, (x + 1.0, y + 1.0, w - 1.0, h - 1.0), LARGE_CELL, LARGE_CELL, part, &mut room);
                            }
                            for (n, line) in part.chunks_exact(LARGE_CELL).enumerate() {
                                let (plane, y) = (n / LARGE_CELL, n % LARGE_CELL);
                                let at = plane * len + ((k / iw) * LARGE_CELL + y) * pw + (k % iw) * LARGE_CELL;
                                sample.rgb[at..at + LARGE_CELL].copy_from_slice(line);
                            }
                        }
                        sample.derive();
                        let found = best_two(&sample, &catalog.pictures, &catalog.large[range.clone()], empty, LARGE_MAX);
                        self.blocks.insert(key, (look, found));
                        found
                    }
                };
                if let Some(m) = found {
                    let beaten = (0..iw * ih).any(|k| cells[place(k)].small.is_some_and(|(sd, _)| sd < m.distance));
                    // A 2×1 is the shape most easily formed by two halves of other items (a belt
                    // across a shield and a circlet): it must match closely.
                    let max = if iw == 2 && ih == 1 { BELT_MAX } else { LARGE_MAX };
                    if m.distance <= max && m.second >= m.distance * LARGE_MARGIN && !beaten {
                        candidates.push((m.distance, r, c, &catalog.large[range.start + m.icon as usize]));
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

        for i in (0..rows * cols).filter(|&i| !taken[i]) {
            if let Some((d, item)) = cells[i].small {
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
}
