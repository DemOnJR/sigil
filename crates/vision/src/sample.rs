//! Boxes of the screen, shrunk to the size of an icon's fingerprint.

use crate::Image;
use crate::wide::wide;

/// Most parts a box is split into along one side (items are at most four cells tall, and
/// `Catalog::new` leaves out anything above this).
pub(crate) const MAX_SIDE: usize = 64;

/// One box averaged down to a fingerprint's size, with what every comparison needs of it
/// worked out once. All values are from 0 to 1.
#[derive(Default)]
pub(crate) struct Sample {
    /// Red, green and blue, one plane after the other.
    pub rgb: Vec<f32>,
    /// The mean of the three channels.
    pub grey: Vec<f32>,
    /// The highest channel less the lowest: how colourful it is.
    pub colour: Vec<f32>,
    pub room: Room,
}

/// Room for `shrink` to work in, kept between calls.
#[derive(Default)]
pub(crate) struct Room {
    /// The rows of one part added up, column by column: four channels each.
    rows: Vec<u16>,
    /// What is left of each column, added up.
    before: Vec<[u32; 4]>,
}

impl Sample {
    /// Read a box of the screen (x, y, width, height) in `w` × `h` parts.
    pub fn read(&mut self, img: &Image, rect: (f32, f32, f32, f32), w: usize, h: usize) {
        self.rgb.resize(w * h * 3, 0.0);
        shrink(img, rect, w, h, &mut self.rgb, &mut self.room);
        self.derive();
    }

    /// Work out grey and colour again after `rgb` was filled.
    pub fn derive(&mut self) {
        let len = self.rgb.len() / 3;
        self.grey.resize(len, 0.0);
        self.colour.resize(len, 0.0);
        derive(&self.rgb, &mut self.grey, &mut self.colour);
    }
}

wide! {
    fn derive(rgb: &[f32], grey: &mut [f32], colour: &mut [f32]) {
        let (r, rest) = rgb.split_at(grey.len());
        let (g, b) = rest.split_at(grey.len());
        for ((((r, g), b), grey), colour) in r.iter().zip(g).zip(b).zip(grey).zip(colour) {
            *grey = (r + g + b) / 3.0;
            *colour = r.max(*g).max(*b) - r.min(*g).min(*b);
        }
    }
}

wide! {
    /// Average colour of a screen box in `out_w` × `out_h` parts, written as planes of red,
    /// green and blue (`out` holds three times that many). Parts off the picture are black.
    pub(crate) fn shrink(img: &Image, rect: (f32, f32, f32, f32), out_w: usize, out_h: usize, out: &mut [f32], room: &mut Room) {
        let (x, y, w, h) = rect;
        // First column of each part and one past its last.
        let mut cols = [(0usize, 0usize); MAX_SIDE];
        let cols = &mut cols[..out_w];
        for (ox, col) in cols.iter_mut().enumerate() {
            let a = (x + w * ox as f32 / out_w as f32) as usize;
            let b = ((x + w * (ox + 1) as f32 / out_w as f32) as usize).max(a + 1).min(img.width);
            *col = (a.min(b), b);
        }
        let (left, right) = (cols[0].0, cols[out_w - 1].1.max(cols[0].0));
        let len = out_w * out_h;
        for oy in 0..out_h {
            let ya = (y + h * oy as f32 / out_h as f32) as usize;
            let yb = ((y + h * (oy + 1) as f32 / out_h as f32) as usize).max(ya + 1).min(img.height);
            room.rows.clear();
            room.rows.resize((right - left) * 4, 0);
            for yy in ya..yb {
                let row = &img.bgra[(yy * img.width + left) * 4..(yy * img.width + right) * 4];
                for (s, v) in room.rows.iter_mut().zip(row) {
                    *s += *v as u16;
                }
            }
            room.before.clear();
            let mut sum = [0u32; 4];
            room.before.push(sum);
            for p in room.rows.as_chunks::<4>().0 {
                for (s, v) in sum.iter_mut().zip(p) {
                    *s += *v as u32;
                }
                room.before.push(sum);
            }
            // A part is what is left of its end less what is left of its start. Divided a row
            // at a time: most of the work in here is divisions.
            let (mut parts, mut pixels) = ([[0f32; MAX_SIDE]; 3], [1f32; MAX_SIDE]);
            for (ox, &(xa, xb)) in cols.iter().enumerate() {
                let (from, to) = (&room.before[xa - left], &room.before[xb - left]);
                for (c, part) in parts.iter_mut().enumerate() {
                    part[ox] = (to[2 - c] - from[2 - c]) as i32 as f32;
                }
                pixels[ox] = ((xb - xa) * yb.saturating_sub(ya)).max(1) as f32;
            }
            for (c, part) in parts.iter().enumerate() {
                let line = &mut out[c * len + oy * out_w..][..out_w];
                for ((o, sum), n) in line.iter_mut().zip(part).zip(&pixels) {
                    *o = sum / n / 255.0;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The definition, pixel by pixel.
    fn slow(img: &Image, (x, y, w, h): (f32, f32, f32, f32), out_w: usize, out_h: usize) -> Vec<f32> {
        let mut out = vec![0.0; out_w * out_h * 3];
        for oy in 0..out_h {
            let ya = (y + h * oy as f32 / out_h as f32) as usize;
            let yb = ((y + h * (oy + 1) as f32 / out_h as f32) as usize).max(ya + 1).min(img.height);
            for ox in 0..out_w {
                let xa = (x + w * ox as f32 / out_w as f32) as usize;
                let xb = ((x + w * (ox + 1) as f32 / out_w as f32) as usize).max(xa + 1).min(img.width);
                let (mut sum, mut n) = ([0u32; 3], 0u32);
                for yy in ya..yb {
                    for xx in xa..xb {
                        for (s, v) in sum.iter_mut().zip(img.rgb(xx, yy)) {
                            *s += v as u32;
                        }
                        n += 1;
                    }
                }
                for (c, s) in sum.iter().enumerate() {
                    out[c * out_w * out_h + oy * out_w + ox] = *s as f32 / n.max(1) as f32 / 255.0;
                }
            }
        }
        out
    }

    #[test]
    fn boxes_shrink_to_the_mean_of_their_pixels() {
        let (w, h) = (90, 70);
        let px: Vec<u8> = (0..w * h * 4).map(|i| (i as u32).wrapping_mul(2_654_435_761).to_le_bytes()[3]).collect();
        let img = Image { width: w, height: h, bgra: &px };
        // Whole and broken positions, a box smaller than its parts, and boxes off the picture.
        for rect in [(3.0, 4.0, 52.0, 52.0), (3.4, 4.7, 51.53, 50.2), (10.0, 10.0, 9.0, 7.5), (60.3, 40.0, 52.5, 52.5), (95.0, 10.0, 20.0, 20.0), (-4.0, -3.0, 40.0, 40.0)] {
            for (ow, oh) in [(16, 16), (8, 8), (8, 32), (16, 24)] {
                let mut s = Sample::default();
                s.read(&img, rect, ow, oh);
                assert_eq!(s.rgb, slow(&img, rect, ow, oh), "{rect:?} in {ow}×{oh}");
                assert_eq!((s.grey.len(), s.colour.len()), (ow * oh, ow * oh));
            }
        }
    }
}
