//! Where long thin lines cross. A line pixel is a little brighter than the pixels two away on
//! both sides; long runs of them down and across the picture meet at the corners of a grid's
//! cells. The whole picture is held as one bit per pixel, so that a run of any length is found
//! by shifting and combining rows, 64 pixels at a time.

use std::cell::RefCell;

use crate::Image;
use crate::wide::{light, wide, word};

/// How much brighter than both sides (0–255 grey) a line pixel is, at least one more than this.
pub(crate) const RIDGE: u8 = 6;
/// Pixels missing in a row that do not end a run.
const GAP: usize = 2;

/// What one look at a picture needs, kept for the next (half a megabyte at 1080p).
#[derive(Default)]
struct Work {
    /// The last five rows in grey, by row number modulo 5.
    grey: [Vec<u8>; 5],
    /// Pixels of lines that go down.
    down: Vec<u64>,
    /// Pixels of lines that go across.
    across: Vec<u64>,
}

thread_local! {
    static WORK: RefCell<Work> = RefCell::default();
}

/// Every pixel where a run of at least `min_run` line pixels across the picture touches one
/// that goes down it (at most a pixel apart). Gaps of up to two pixels do not end a run.
pub(crate) fn crossings(img: &Image, min_run: usize) -> Vec<(usize, usize)> {
    let (w, h) = (img.width, img.height);
    WORK.with_borrow_mut(|work| {
        // Bridging a gap moves the end of a run `GAP` pixels on: room for that past the edges.
        let words = (w + GAP).div_ceil(64);
        read_lines(img, words, work);
        let mut points = Vec::new();
        if !keep_runs_down(&mut work.down, words, min_run) {
            return points;
        }
        let mut near = vec![0u64; words];
        for y in 2..h - 2 {
            let row = &mut work.across[y * words..(y + 1) * words];
            if !keep_runs_across(row, min_run) {
                continue;
            }
            let (above, here, below) = (&work.down[(y - 1) * words..], &work.down[y * words..], &work.down[(y + 1) * words..]);
            for (k, n) in near.iter_mut().enumerate() {
                *n = above[k] | here[k] | below[k];
            }
            for (k, run) in row.iter().enumerate() {
                let before = if k > 0 { near[k - 1] >> 63 } else { 0 };
                let after = if k + 1 < words { near[k + 1] << 63 } else { 0 };
                let mut hits = run & (near[k] | near[k] << 1 | near[k] >> 1 | before | after);
                while hits != 0 {
                    points.push((k * 64 + hits.trailing_zeros() as usize, y));
                    hits &= hits - 1;
                }
            }
        }
        points
    })
}

/// Fill `work.down` and `work.across` with the picture's line pixels.
fn read_lines(img: &Image, words: usize, work: &mut Work) {
    let (w, h) = (img.width, img.height);
    for row in &mut work.grey {
        row.resize(w, 0);
    }
    work.down.clear();
    work.down.resize(words * (h + GAP), 0);
    work.across.clear();
    work.across.resize(words * h, 0);
    for y in 0..h {
        grey_row(&img.bgra[y * w * 4..(y + 1) * w * 4], &mut work.grey[y % 5]);
        let row = &work.grey[y % 5];
        mark(&row[2..w - 2], &row[..w - 4], &row[4..], 2, &mut work.down[y * words..(y + 1) * words]);
        if y >= 4 {
            let y = y - 2;
            mark(&work.grey[y % 5], &work.grey[(y - 2) % 5], &work.grey[(y + 2) % 5], 0, &mut work.across[y * words..(y + 1) * words]);
        }
    }
}

wide! {
    fn grey_row(bgra: &[u8], grey: &mut [u8]) {
        let (px, _) = bgra.as_chunks::<4>();
        for (p, g) in px.iter().zip(grey) {
            // A third, exactly: the sum is far below what the factor's rounding could spoil.
            *g = ((light(word(p)) * 21_846) >> 16) as u8;
        }
    }
}

wide! {
    /// Set the bit of every pixel of `row` brighter than the ones at the same place in `a` and
    /// `b`. The first pixel of the row is bit `from`.
    fn mark(row: &[u8], a: &[u8], b: &[u8], from: usize, bits: &mut [u64]) {
        #[inline(always)]
        fn above(c: u8, a: u8, b: u8) -> u8 {
            (c.saturating_sub(a).min(c.saturating_sub(b)) > RIDGE) as u8
        }
        let (rows, last) = row.as_chunks::<64>();
        let ((aa, a_last), (bb, b_last)) = (a.as_chunks::<64>(), b.as_chunks::<64>());
        let (first, shift) = (from / 64, from % 64);
        let mut put = |k: usize, v: u64| {
            bits[first + k] |= v << shift;
            if shift > 0 && let Some(next) = bits.get_mut(first + k + 1) {
                *next |= v >> (64 - shift);
            }
        };
        for (k, ((c, a), b)) in rows.iter().zip(aa).zip(bb).enumerate() {
            let mut flags = [0u8; 64];
            for j in 0..64 {
                flags[j] = above(c[j], a[j], b[j]);
            }
            put(k, gather(&flags));
        }
        if !last.is_empty() {
            let mut flags = [0u8; 64];
            for (j, f) in flags.iter_mut().enumerate().take(last.len()) {
                *f = above(last[j], a_last[j], b_last[j]);
            }
            put(rows.len(), gather(&flags));
        }
    }
}

/// 64 bytes of 0 or 1 as the bits of one number, the first byte lowest.
#[inline(always)]
fn gather(flags: &[u8; 64]) -> u64 {
    let (eights, _) = flags.as_chunks::<8>();
    let mut out = 0;
    for (k, e) in eights.iter().enumerate() {
        // The factor moves the lowest bit of byte i to bit i of the top byte.
        out |= (u64::from_le_bytes(*e).wrapping_mul(0x0102_0408_1020_4080) >> 56) << (k * 8);
    }
    out
}

wide! {
    /// `rows[y] &= rows[y + by]` for every row, top to bottom; past the end there is nothing.
    fn and_below(bits: &mut [u64], words: usize, by: usize) {
        let kept = bits.len() - by * words;
        for at in (0..kept).step_by(words) {
            let (row, rest) = bits[at..].split_at_mut(words);
            for (b, below) in row.iter_mut().zip(&rest[(by - 1) * words..by * words]) {
                *b &= below;
            }
        }
        bits[kept..].fill(0);
    }
}

wide! {
    /// `rows[y] |= rows[y - by]` for every row, bottom to top.
    fn or_above(bits: &mut [u64], words: usize, by: usize) {
        for at in (by * words..bits.len()).step_by(words).rev() {
            let (rest, row) = bits.split_at_mut(at);
            for (b, above) in row[..words].iter_mut().zip(&rest[at - by * words..]) {
                *b |= above;
            }
        }
    }
}

/// Keep the runs of at least `min_run` pixels down each column, with their gaps filled in.
/// False when there are none.
fn keep_runs_down(bits: &mut [u64], words: usize, min_run: usize) -> bool {
    // Every pixel drawn out over the gap below it: runs with gaps become whole ones, all of
    // them `GAP` longer.
    or_above(bits, words, 1);
    or_above(bits, words, 1);
    // Down to the pixels with a whole run below them, and back out to the full runs.
    let long = min_run + GAP;
    let mut have = 1;
    while have < long {
        let step = have.min(long - have);
        and_below(bits, words, step);
        have += step;
    }
    if bits.iter().all(|&b| b == 0) {
        return false;
    }
    have = 1;
    while have < long {
        let step = have.min(long - have);
        or_above(bits, words, step);
        have += step;
    }
    // Off with what the first step added.
    and_below(bits, words, 1);
    and_below(bits, words, 1);
    true
}

wide! {
    /// The same along one row.
    fn keep_runs_across(row: &mut [u64], min_run: usize) -> bool {
        before(row, 1);
        before(row, 1);
        let long = min_run + GAP;
        let mut have = 1;
        while have < long {
            let step = have.min(long - have);
            after(row, step);
            have += step;
            // Most rows have nothing longer than specks.
            if row.iter().fold(0, |all, b| all | b) == 0 {
                return false;
            }
        }
        have = 1;
        while have < long {
            let step = have.min(long - have);
            before(row, step);
            have += step;
        }
        after(row, 1);
        after(row, 1);
        true
    }
}

/// Keep the bits of a row that are also set `by` places after.
#[inline(always)]
fn after(row: &mut [u64], by: usize) {
    let (whole, part) = (by / 64, by % 64);
    if whole == 0 {
        for k in 0..row.len() - 1 {
            row[k] &= row[k] >> part | row[k + 1] << (64 - part);
        }
        let last = row.len() - 1;
        row[last] &= row[last] >> part;
        return;
    }
    for k in 0..row.len() {
        let at = |i: usize| row.get(i).copied().unwrap_or(0);
        let v = if part == 0 { at(k + whole) } else { at(k + whole) >> part | at(k + whole + 1) << (64 - part) };
        row[k] &= v;
    }
}

/// Set the bits of a row that are set `by` places before.
#[inline(always)]
fn before(row: &mut [u64], by: usize) {
    let (whole, part) = (by / 64, by % 64);
    if whole == 0 {
        for k in (1..row.len()).rev() {
            row[k] |= row[k] << part | row[k - 1] >> (64 - part);
        }
        row[0] |= row[0] << part;
        return;
    }
    for k in (0..row.len()).rev() {
        let at = |i: Option<usize>| i.map_or(0, |i| row[i]);
        let v = if part == 0 {
            at(k.checked_sub(whole))
        } else {
            at(k.checked_sub(whole)) << part | at(k.checked_sub(whole + 1)) >> (64 - part)
        };
        row[k] |= v;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The definition, pixel by pixel: runs down and across, and where they touch.
    fn slow(img: &Image, min_run: usize) -> Vec<(usize, usize)> {
        let (w, h) = (img.width, img.height);
        let g = |x: usize, y: usize| {
            let [r, g, b] = img.rgb(x, y);
            (r as i16 + g as i16 + b as i16) / 3
        };
        let ridge = RIDGE as i16;
        // Runs of a line of `n` pixels: (first, last).
        let runs = |n: usize, line: &dyn Fn(usize) -> bool| {
            let mut out: Vec<(usize, usize)> = Vec::new();
            for i in (0..n).filter(|&i| line(i)) {
                match out.last_mut() {
                    Some((_, last)) if i - *last <= GAP + 1 => *last = i,
                    _ => out.push((i, i)),
                }
            }
            out.retain(|(s, l)| l + 1 - s >= min_run);
            out
        };
        let mut down = vec![false; w * h];
        for x in 2..w - 2 {
            for (s, l) in runs(h, &|y| g(x, y) > g(x - 2, y) + ridge && g(x, y) > g(x + 2, y) + ridge) {
                (s..=l).for_each(|y| down[y * w + x] = true);
            }
        }
        let mut points = Vec::new();
        for y in 2..h - 2 {
            for (s, l) in runs(w, &|x| g(x, y) > g(x, y - 2) + ridge && g(x, y) > g(x, y + 2) + ridge) {
                for x in s..=l {
                    if (y - 1..=y + 1).any(|yy| (x.saturating_sub(1)..=(x + 1).min(w - 1)).any(|xx| down[yy * w + xx])) {
                        points.push((x, y));
                    }
                }
            }
        }
        points
    }

    /// Noise with lines through it, some broken, some running off the picture.
    fn picture(w: usize, h: usize, seed: u32) -> Vec<u8> {
        let mut state = seed;
        let mut next = || {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            state >> 16
        };
        let mut px: Vec<u8> = (0..w * h).flat_map(|_| [0; 4]).collect();
        for p in px.chunks_exact_mut(4) {
            let v = (next() % 14) as u8;
            p.copy_from_slice(&[v, v / 2, v, 255]);
        }
        for _ in 0..(w + h) / 12 {
            let down = next() % 2 == 0;
            let (len, across) = if down { (h, w) } else { (w, h) };
            let at = next() as usize % across;
            let (from, to) = (next() as usize % len, next() as usize % (len + 40));
            for i in from..to.min(len) {
                if next() % 9 < 7 {
                    let (x, y) = if down { (at, i) } else { (i, at) };
                    px[(y * w + x) * 4..][..3].fill(30 + (next() % 20) as u8);
                }
            }
        }
        px
    }

    #[test]
    fn crossings_are_the_ones_of_the_definition() {
        for (n, &(w, h)) in [(64, 64), (65, 80), (126, 97), (127, 70), (128, 131), (200, 150), (321, 190)].iter().enumerate() {
            for seed in 0..12 {
                let px = picture(w, h, seed * 31 + n as u32);
                let img = Image { width: w, height: h, bgra: &px };
                for min_run in [16, 17, 27, 40] {
                    assert_eq!(crossings(&img, min_run), slow(&img, min_run), "{w}×{h}, seed {seed}, runs of {min_run}");
                }
            }
        }
    }

    #[test]
    fn a_long_run_is_kept_across_words() {
        // Longer than a word, in the middle of a row of five: shifts by whole words are used.
        for (from, len) in [(3usize, 150usize), (64, 128), (63, 66), (0, 318)] {
            let mut row = [0u64; 5];
            for i in from..from + len {
                row[i / 64] |= 1 << (i % 64);
            }
            let whole = row;
            assert!(keep_runs_across(&mut row, len));
            assert_eq!(row, whole);
            assert!(!keep_runs_across(&mut row, len + 1));
        }
    }
}
