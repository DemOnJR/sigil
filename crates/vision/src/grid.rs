//! Grid finding. Inventory-style grids are drawn with 1-pixel lines a little brighter than the
//! cells on both sides. Long runs of such line pixels cross each other at every cell corner;
//! those crossings form a lattice whose spacing is the cell size. Items cover some lines, so
//! the lattice has holes, but the empty cells around them keep enough crossings to find it.

use crate::Image;
use crate::lines::{RIDGE as LINE_RIDGE, crossings};
use crate::wide::{light, wide, word};

/// One grid on screen: top-left corner, cell size (px, may be fractional), and size in cells.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Grid {
    pub x: f32,
    pub y: f32,
    pub cell: f32,
    pub cols: u32,
    pub rows: u32,
}

impl Grid {
    /// Screen rectangle of a block of cells: (x, y, w, h).
    pub fn rect(&self, col: u32, row: u32, w: u32, h: u32) -> (f32, f32, f32, f32) {
        (self.x + col as f32 * self.cell, self.y + row as f32 * self.cell, w as f32 * self.cell, h as f32 * self.cell)
    }

    /// Whether a cell shows the plain empty slot background (near-black and flat).
    pub fn is_empty(&self, img: &Image, col: u32, row: u32) -> bool {
        let (x, y, w, h) = self.rect(col, row, 1, 1);
        let inset = w * 0.18;
        let (x0, y0) = ((x + inset) as usize, (y + inset) as usize);
        let (x1, y1) = (((x + w - inset) as usize).min(img.width), ((y + h - inset) as usize).min(img.height));
        if x0 >= x1 || y0 >= y1 {
            return false;
        }
        let (sum, squares) = light_sums(img.bgra, img.width, (x0, x1), (y0, y1));
        let n = ((x1 - x0) * (y1 - y0)) as f64;
        let mean = sum as f64 / 3.0 / n;
        let std = (squares as f64 / 9.0 / n - mean * mean).max(0.0).sqrt();
        mean < 22.0 && std < 7.0
    }
}

wide! {
    /// The light of every pixel in columns `x` and rows `y` (first to one past the last), three
    /// times its grey, added up; and the squares of those. In whole numbers.
    fn light_sums(bgra: &[u8], width: usize, x: (usize, usize), y: (usize, usize)) -> (u64, u64) {
        let (mut sum, mut squares) = (0u64, 0u64);
        for yy in y.0..y.1 {
            let (px, _) = bgra[(yy * width + x.0) * 4..(yy * width + x.1) * 4].as_chunks::<4>();
            let (mut s, mut q) = (0u32, 0u32);
            for p in px {
                let v = light(word(p));
                s += v;
                q += v * v;
            }
            sum += u64::from(s);
            squares += u64::from(q);
        }
        (sum, squares)
    }
}

const RIDGE: i16 = LINE_RIDGE as i16;

/// Find every item grid in the picture.
pub fn find_grids(img: &Image) -> Vec<Grid> {
    let (w, h) = (img.width, img.height);
    if w < 64 || h < 64 {
        return Vec::new();
    }
    let points = crossings(img, (h / 40).max(16));
    lattices(img, &dedupe(points), h)
}

/// Collapse each blob of neighbouring crossing pixels into one point.
fn dedupe(mut points: Vec<(usize, usize)>) -> Vec<(f32, f32)> {
    points.sort_unstable();
    let mut out: Vec<(f32, f32, f32)> = Vec::new(); // x sum, y sum, count — merged per blob
    let mut centres: Vec<(f32, f32)> = Vec::new();
    for (x, y) in points {
        let (xf, yf) = (x as f32, y as f32);
        if let Some(i) = centres.iter().rposition(|&(cx, cy)| (cx - xf).abs() <= 3.0 && (cy - yf).abs() <= 3.0) {
            out[i].0 += xf;
            out[i].1 += yf;
            out[i].2 += 1.0;
            centres[i] = (out[i].0 / out[i].2, out[i].1 / out[i].2);
        } else {
            out.push((xf, yf, 1.0));
            centres.push((xf, yf));
        }
    }
    centres
}

fn find(parent: &mut [usize], i: usize) -> usize {
    let mut r = i;
    while parent[r] != r {
        r = parent[r];
    }
    let mut i = i;
    while parent[i] != r {
        let next = parent[i];
        parent[i] = r;
        i = next;
    }
    r
}

/// Group crossings into lattices and turn each plausible one into a grid.
fn lattices(img: &Image, pts: &[(f32, f32)], height: usize) -> Vec<Grid> {
    let (smin, smax) = (height as f32 / 48.0, height as f32 / 8.0);
    let n = pts.len();
    let mut parent: Vec<usize> = (0..n).collect();
    let mut links: Vec<(usize, f32)> = Vec::new(); // (point, link length)
    for i in 0..n {
        let (xi, yi) = pts[i];
        // Nearest neighbour to the right on the same line, and below on the same column.
        let right = (0..n)
            .filter(|&j| (pts[j].1 - yi).abs() <= 1.5 && pts[j].0 - xi >= smin && pts[j].0 - xi <= smax)
            .min_by(|&a, &b| pts[a].0.total_cmp(&pts[b].0));
        let down = (0..n)
            .filter(|&j| (pts[j].0 - xi).abs() <= 1.5 && pts[j].1 - yi >= smin && pts[j].1 - yi <= smax)
            .min_by(|&a, &b| pts[a].1.total_cmp(&pts[b].1));
        for (j, d) in [(right, right.map(|j| pts[j].0 - xi)), (down, down.map(|j| pts[j].1 - yi))]
            .into_iter()
            .filter_map(|(j, d)| Some((j?, d?)))
        {
            let (a, b) = (find(&mut parent, i), find(&mut parent, j));
            parent[a] = b;
            links.push((i, d));
        }
    }
    let mut groups: std::collections::HashMap<usize, Vec<usize>> = std::collections::HashMap::new();
    for i in 0..n {
        let r = find(&mut parent, i);
        groups.entry(r).or_default().push(i);
    }
    let mut grids = Vec::new();
    for members in groups.values().filter(|m| m.len() >= 6) {
        let root = find(&mut parent, members[0]);
        let mut lens: Vec<f32> = links.iter().filter(|(i, _)| find(&mut parent, *i) == root).map(|l| l.1).collect();
        if lens.len() < 4 {
            continue;
        }
        lens.sort_by(f32::total_cmp);
        // The cell size is the shortest common link (longer links jump over covered lines).
        let mode = lens
            .iter()
            .map(|&l| (l, lens.iter().filter(|&&m| (m - l).abs() <= 1.5).count()))
            .max_by(|a, b| a.1.cmp(&b.1).then(b.0.total_cmp(&a.0)))
            .map(|(l, _)| l)
            .unwrap_or(0.0);
        let close: Vec<f32> = lens.iter().copied().filter(|&l| (l - mode).abs() <= 1.5).collect();
        let s0 = close.iter().sum::<f32>() / close.len() as f32;
        let xs = lines(members.iter().map(|&i| pts[i].0));
        let ys = lines(members.iter().map(|&i| pts[i].1));
        let (Some((x0, sx, nx)), Some((y0, sy, ny))) = (fit(&xs, s0), fit(&ys, s0)) else { continue };
        if nx < 2 || ny < 2 {
            continue;
        }
        // Weight each axis by how many cells it spans (more lines → better estimate).
        let cell = (sx * nx as f32 + sy * ny as f32) / (nx + ny) as f32;
        let mut grid = Grid { x: x0, y: y0, cell, cols: nx, rows: ny };
        if std::env::var_os("SIGIL_VISION_DEBUG").is_some() {
            eprintln!("lattice: s0 {s0:.2} sx {sx:.2} sy {sy:.2} xs {xs:.0?} ys {ys:.0?} -> {grid:?}");
        }
        grow(img, &mut grid);
        snap_to_known(img, &mut grid);
        if grid.cols >= 3 && grid.rows >= 2 && grid.cols <= 24 && grid.rows <= 24 {
            grids.push(grid);
        }
    }
    grids.sort_by(|a, b| a.x.total_cmp(&b.x));
    grids
}

/// Distinct line positions among crossing coordinates (merged within 2 px).
fn lines(values: impl Iterator<Item = f32>) -> Vec<f32> {
    let mut v: Vec<f32> = values.collect();
    v.sort_by(f32::total_cmp);
    let mut out: Vec<(f32, f32)> = Vec::new();
    for x in v {
        match out.last_mut() {
            Some((sum, n)) if (x - *sum / *n).abs() <= 2.0 => {
                *sum += x;
                *n += 1.0;
            }
            _ => out.push((x, 1.0)),
        }
    }
    out.into_iter().map(|(s, n)| s / n).collect()
}

/// Fit `pos = origin + k * step` to line positions; returns (origin, step, cells spanned).
/// Lines more than 3 px off the lattice (other UI art) are dropped first.
fn fit(lines: &[f32], step: f32) -> Option<(f32, f32, u32)> {
    // Anchor on the line with the most lattice-conforming neighbours, then keep conforming ones.
    let conforming = |anchor: f32| -> Vec<f32> {
        lines
            .iter()
            .copied()
            .filter(|&p| {
                let k = (p - anchor) / step;
                (k - k.round()).abs() * step <= 3.0 && k.abs() <= 25.0
            })
            .collect()
    };
    let best = lines.iter().copied().max_by_key(|&a| conforming(a).len())?;
    let lines = conforming(best);
    let lines = lines.as_slice();
    let first = *lines.first()?;
    let ks: Vec<f32> = lines.iter().map(|&p| ((p - first) / step).round()).collect();
    let n = lines.len() as f32;
    let (mk, mp) = (ks.iter().sum::<f32>() / n, lines.iter().sum::<f32>() / n);
    let var: f32 = ks.iter().map(|k| (k - mk) * (k - mk)).sum();
    let step = if var > 0.0 {
        ks.iter().zip(lines).map(|(k, p)| (k - mk) * (p - mp)).sum::<f32>() / var
    } else {
        step
    };
    let origin = mp - step * mk;
    let span = ks.last()?.round() as u32;
    Some((origin, step, span))
}

/// Fraction of a line's pixels that are ridges (a grid line). `vertical`: the line x = `at`
/// from `from` to `to` in y; otherwise y = `at` from `from` to `to` in x.
fn ridge_fraction(img: &Image, vertical: bool, at: f32, from: f32, to: f32) -> f32 {
    let gray = |x: usize, y: usize| {
        let [r, g, b] = img.rgb(x, y);
        (r as i16 + g as i16 + b as i16) / 3
    };
    let (mut hits, mut n) = (0, 0);
    let a = at.round() as isize;
    let (f, t) = ((from + 6.0) as usize, (to - 6.0).max(0.0) as usize);
    for k in f..t {
        // The line may sit one pixel either side of the fitted position.
        let hit = (a - 1..=a + 1).any(|p| {
            if p < 2 {
                return false;
            }
            let p = p as usize;
            if vertical {
                p + 2 < img.width && k < img.height && {
                    let c = gray(p, k);
                    c > gray(p - 2, k) + RIDGE && c > gray(p + 2, k) + RIDGE
                }
            } else {
                p + 2 < img.height && k < img.width && {
                    let c = gray(k, p);
                    c > gray(k, p - 2) + RIDGE && c > gray(k, p + 2) + RIDGE
                }
            }
        });
        hits += hit as u32;
        n += 1;
    }
    if n == 0 { 0.0 } else { hits as f32 / n as f32 }
}

/// Whether a one-cell strip just outside the grid belongs to it: two neighbouring empty slots
/// in it with a drawn cell line between them (dark background next to a grid has no lines).
fn strip_is_grid(img: &Image, strip: &Grid) -> bool {
    let along_cols = strip.rows == 1;
    let n = if along_cols { strip.cols } else { strip.rows };
    let empty: Vec<bool> =
        (0..n).map(|i| if along_cols { strip.is_empty(img, i, 0) } else { strip.is_empty(img, 0, i) }).collect();
    (1..n as usize).any(|i| {
        if !(empty[i - 1] && empty[i]) {
            return false;
        }
        let c = strip.cell;
        if along_cols {
            ridge_fraction(img, true, strip.x + i as f32 * c, strip.y, strip.y + c) >= 0.5
        } else {
            ridge_fraction(img, false, strip.y + i as f32 * c, strip.x, strip.x + c) >= 0.5
        }
    })
}

/// Grow the grid by whole cells while the next row/column still belongs to it. Outer lines are
/// often hidden by the window frame, and rows full of items have no crossings, so the lattice
/// alone can miss them.
fn grow(img: &Image, grid: &mut Grid) {
    for _ in 0..24 {
        let mut grew = false;
        if grid.x - grid.cell >= 0.0 && strip_is_grid(img, &Grid { x: grid.x - grid.cell, cols: 1, ..*grid }) {
            grid.x -= grid.cell;
            grid.cols += 1;
            grew = true;
        }
        if grid.x + (grid.cols + 1) as f32 * grid.cell <= img.width as f32
            && strip_is_grid(img, &Grid { x: grid.x + grid.cols as f32 * grid.cell, cols: 1, ..*grid })
        {
            grid.cols += 1;
            grew = true;
        }
        if grid.y - grid.cell >= 0.0 && strip_is_grid(img, &Grid { y: grid.y - grid.cell, rows: 1, ..*grid }) {
            grid.y -= grid.cell;
            grid.rows += 1;
            grew = true;
        }
        if grid.y + (grid.rows + 1) as f32 * grid.cell <= img.height as f32
            && strip_is_grid(img, &Grid { y: grid.y + grid.rows as f32 * grid.cell, rows: 1, ..*grid })
        {
            grid.rows += 1;
            grew = true;
        }
        if !grew || grid.cols > 24 || grid.rows > 24 {
            break;
        }
    }
}

/// Grid sizes the game uses: Ritual favours, inventory, stash, quad stash.
/// Share of a line one row past an end that must be drawn for the grid to go on there.
const GRID_ROW_LOOK: f32 = 0.8;
const KNOWN: [(u32, u32); 4] = [(12, 10), (12, 5), (12, 12), (24, 24)];

/// Complete a grid whose outer rows or columns are full of items (they have no empty slots
/// and no visible crossings) to the nearest size the game uses. The missing cells go on the
/// side whose would-be outer line is actually drawn.
fn snap_to_known(img: &Image, grid: &mut Grid) {
    // Already a known size (a full 12 × 10 Favours grid must not become a 12 × 12 stash).
    if KNOWN.contains(&(grid.cols, grid.rows)) {
        return;
    }
    // The paged grids of special tabs (tablets, trials, wombgifts) are 12 × 8 and end there.
    // Their cells are smaller than any other grid's (48.6 px at 1080p; the stash has 52.5).
    let share = grid.cell / img.height as f32;
    if (grid.cols, grid.rows) == (12, 8) && (0.0440..0.0460).contains(&share) {
        return;
    }
    // A merchant's 12 × 12 shop with its first rows red (items you can't afford) can show
    // only 10 of its rows: when a grid line is clearly drawn one row past an end, the bigger size
    // is the one.
    let c = grid.cell;
    let (x0, x1) = (grid.x, grid.x + grid.cols as f32 * c);
    let above = if grid.y - c >= 2.0 { ridge_fraction(img, false, grid.y - c, x0, x1) } else { 0.0 };
    let below_line = grid.y + (grid.rows + 1) as f32 * c;
    let below = if below_line + 2.0 < img.height as f32 { ridge_fraction(img, false, below_line, x0, x1) } else { 0.0 };
    let prefer_big = grid.rows <= 10 && above.max(below) >= GRID_ROW_LOOK;
    let order: Vec<(u32, u32)> = if prefer_big {
        let mut k: Vec<_> = KNOWN.to_vec();
        k.sort_by_key(|&(c, r)| std::cmp::Reverse(c * r));
        k
    } else {
        KNOWN.to_vec()
    };
    for (kc, kr) in order {
        let (dc, dr) = (kc as i32 - grid.cols as i32, kr as i32 - grid.rows as i32);
        // One side short, or (a big grid, like a merchant's full 12 × 12 shop) both.
        let one = (dc == 0 && (1..=3).contains(&dr)) || (dr == 0 && (1..=3).contains(&dc));
        let both = (1..=2).contains(&dc) && (1..=2).contains(&dr) && grid.cols >= 9 && grid.rows >= 9;
        if !(one || both) {
            continue;
        }
        let c = grid.cell;
        for _ in 0..dc.max(0) {
            let left_line = grid.x - c;
            let right_line = grid.x + (grid.cols + 1) as f32 * c;
            let (y0, y1) = (grid.y, grid.y + grid.rows as f32 * c);
            let left = if left_line >= 2.0 { ridge_fraction(img, true, left_line, y0, y1) } else { -1.0 };
            let right = if right_line + 2.0 < img.width as f32 { ridge_fraction(img, true, right_line, y0, y1) } else { -1.0 };
            // Neither outer line drawn as a thin line (a merchant's thick frame): the missing
            // column is the side that looks like the grid's own outer column.
            let left = if left.max(right) < 0.3 { -strip_difference(img, true, grid.x - c, grid.x, y0, y1, c) } else { left };
            let right = if left.max(right) < 0.3 && left < 0.0 {
                -strip_difference(img, true, grid.x + grid.cols as f32 * c, grid.x + (grid.cols - 1) as f32 * c, y0, y1, c)
            } else {
                right
            };
            // Never past the screen's edge: a grid touching it can only grow the other way.
            let room_left = grid.x - c >= -c * 0.15;
            let room_right = grid.x + (grid.cols + 1) as f32 * c <= img.width as f32 + c * 0.15;
            if room_left && (left >= right || !room_right) {
                grid.x -= c;
            }
            grid.cols += 1;
        }
        for _ in 0..dr.max(0) {
            let top_line = grid.y - c;
            let bottom_line = grid.y + (grid.rows + 1) as f32 * c;
            let (x0, x1) = (grid.x, grid.x + grid.cols as f32 * c);
            let top = if top_line >= 2.0 { ridge_fraction(img, false, top_line, x0, x1) } else { -1.0 };
            let bottom = if bottom_line + 2.0 < img.height as f32 { ridge_fraction(img, false, bottom_line, x0, x1) } else { -1.0 };
            let weak = top.max(bottom) < 0.3;
            let top = if top.max(bottom) < 0.3 { -strip_difference(img, false, grid.y - c, grid.y, x0, x1, c) } else { top };
            let bottom = if top.max(bottom) < 0.3 && top < 0.0 {
                -strip_difference(img, false, grid.y + grid.rows as f32 * c, grid.y + (grid.rows - 1) as f32 * c, x0, x1, c)
            } else {
                bottom
            };
            // A thin line can be some other panel's edge: the side whose strip looks nothing
            // like the grid's own outer row loses anyway.
            let (dt, db) = (
                strip_difference(img, false, grid.y - c, grid.y, x0, x1, c),
                strip_difference(img, false, grid.y + grid.rows as f32 * c, grid.y + (grid.rows - 1) as f32 * c, x0, x1, c),
            );
            let (top, bottom) = if dt > db * 2.5 + 0.05 { (-1.0, 1.0) } else if db > dt * 2.5 + 0.05 { (1.0, -1.0) } else { (top, bottom) };
            // The grid's current edge on the true side is the panel's frame, not a thin line:
            // the missing row lies past the edge that is still a thin inner line.
            let (et, eb) = (
                ridge_fraction(img, false, grid.y, x0, x1),
                ridge_fraction(img, false, grid.y + grid.rows as f32 * c, x0, x1),
            );
            let (top, bottom) = if et < 0.05 && eb > 0.15 { (-1.0, 1.0) } else if eb < 0.05 && et > 0.15 { (1.0, -1.0) } else { (top, bottom) };
            // With no thin outer line to go by: the grid's current edge line on the true side is the panel's
            // frame, coloured unlike the grid's inner lines.
            let (ft, fb) = (
                line_difference(img, false, grid.y, grid.y + c, x0, x1),
                line_difference(img, false, grid.y + grid.rows as f32 * c, grid.y + (grid.rows - 1) as f32 * c, x0, x1),
            );
            let (top, bottom) = if weak && ft > 0.12 && ft > fb * 1.5 { (-1.0, 1.0) } else if weak && fb > 0.12 && fb > ft * 1.5 { (1.0, -1.0) } else { (top, bottom) };
            let room_top = grid.y - c >= -c * 0.15;
            let room_bottom = grid.y + (grid.rows + 1) as f32 * c <= img.height as f32 + c * 0.15;
            if room_top && (top >= bottom || !room_bottom) {
                grid.y -= c;
            }
            grid.rows += 1;
        }
        return;
    }
}

/// How different the cell-wide strip at `at` looks from the one at `inside` (mean colour of
/// each, 0..1). Strips run along `from..to`; `vertical` means columns.
fn strip_difference(img: &Image, vertical: bool, at: f32, inside: f32, from: f32, to: f32, cell: f32) -> f32 {
    let mean = |start: f32| {
        let mut sum = [0f32; 3];
        let mut n = 0f32;
        let mut a = start + 2.0;
        while a < start + cell - 2.0 {
            let mut k = from + 2.0;
            while k < to - 2.0 {
                let (x, y) = if vertical { (a, k) } else { (k, a) };
                if x >= 0.0 && y >= 0.0 && (x as usize) < img.width && (y as usize) < img.height {
                    let p = img.rgb(x as usize, y as usize);
                    for i in 0..3 {
                        sum[i] += p[i] as f32;
                    }
                    n += 1.0;
                }
                k += 3.0;
            }
            a += 3.0;
        }
        if n == 0.0 { None } else { Some(sum.map(|v| v / n / 255.0)) }
    };
    match (mean(at), mean(inside)) {
        (Some(a), Some(b)) => (0..3).map(|i| (a[i] - b[i]).abs()).sum::<f32>(),
        _ => f32::INFINITY,
    }
}

/// How differently coloured the grid line at `at` is from the one at `inner` (0..3): the
/// brightest pixel within a pixel of each line, averaged along `from..to`.
fn line_difference(img: &Image, vertical: bool, at: f32, inner: f32, from: f32, to: f32) -> f32 {
    let line = |at: f32| {
        let mut sum = [0f32; 3];
        let mut n = 0f32;
        let mut k = from + 4.0;
        while k < to - 4.0 {
            let mut best = [0u8; 3];
            for d in -1..=1 {
                let a = at.round() as isize + d;
                let (x, y) = if vertical { (a, k as isize) } else { (k as isize, a) };
                if x >= 0 && y >= 0 && (x as usize) < img.width && (y as usize) < img.height {
                    let p = img.rgb(x as usize, y as usize);
                    if p.iter().map(|&v| v as u16).sum::<u16>() > best.iter().map(|&v| v as u16).sum::<u16>() {
                        best = p;
                    }
                }
            }
            for i in 0..3 {
                sum[i] += best[i] as f32;
            }
            n += 1.0;
            k += 2.0;
        }
        if n == 0.0 { None } else { Some(sum.map(|v| v / n / 255.0)) }
    };
    match (line(at), line(inner)) {
        (Some(a), Some(b)) => (0..3).map(|i| (a[i] - b[i]).abs()).sum(),
        _ => 0.0,
    }
}
