//! The prices on the screen: small labels over the game's item slots, in a window that lets
//! every click through to the game. Its picture is drawn by the processor, no bigger than the
//! labels need, and only when one of them changed. With nothing to show there is no window on
//! the screen at all, so the game is shown as if Sigil was not there.

use sigil_overlay_win::dib::Canvas;
use sigil_overlay_win::surface::Surface;
use sigil_overlay_win::{RawHwnd, Rect};

/// A price, with a border in its tier's colour when it is worth more than a little.
#[derive(Debug, Clone, PartialEq)]
pub struct Label {
    /// The slot it belongs to, in pixels of the game's client area: x, y, width, height.
    pub rect: (f32, f32, f32, f32),
    /// Screen pixels per pixel of the font, and the border's thickness.
    pub dot: i32,
    pub text: String,
    pub color: u32,
    pub border: Option<u32>,
    /// Opacity of the whole label (1 = the usual look).
    pub alpha: f32,
}

/// 4×7 pixel font, one row per entry, the highest bit of a glyph's width = left column;
/// `.` is two columns wide (a 2×2 dot, so a decimal is not missed), `^` and `v` five.
fn glyph(c: char) -> [u8; 7] {
    match c {
        '0' => [6, 9, 9, 9, 9, 9, 6],
        '1' => [4, 12, 4, 4, 4, 4, 14],
        '2' => [6, 9, 1, 2, 4, 8, 15],
        '3' => [14, 1, 1, 6, 1, 1, 14],
        '4' => [9, 9, 9, 15, 1, 1, 1],
        '5' => [15, 8, 8, 14, 1, 1, 14],
        '6' => [6, 8, 8, 14, 9, 9, 6],
        '7' => [15, 1, 2, 2, 4, 4, 4],
        '8' => [6, 9, 9, 6, 9, 9, 6],
        '9' => [6, 9, 9, 7, 1, 1, 6],
        '.' => [0, 0, 0, 0, 0, 3, 3],
        'E' => [15, 8, 8, 14, 8, 8, 15],
        'D' => [14, 9, 9, 9, 9, 9, 14],
        'C' => [7, 8, 8, 8, 8, 8, 7],
        // Price trend: ∧ up and ∨ down, five columns wide, on the digits' middle rows.
        '^' => [0, 0, 4, 10, 17, 0, 0],
        'v' => [0, 0, 17, 10, 4, 0, 0],
        '?' => [6, 9, 1, 2, 4, 0, 4],
        // "About": in front of an estimate from similar items.
        '~' => [0, 0, 5, 10, 0, 0, 0],
        // "To": between the usual and the best price of a class of uniques.
        '-' => [0, 0, 0, 7, 0, 0, 0],
        _ => [0; 7],
    }
}

fn glyph_width(c: char) -> i32 {
    match c {
        '.' => 2,
        '^' | 'v' => 5,
        _ => 4,
    }
}

/// How many font pixels wide a text is, with one between two letters.
pub fn columns(text: &str) -> i32 {
    text.chars().map(|c| glyph_width(c) + 1).sum::<i32>() - i32::from(!text.is_empty())
}

/// A part of the screen: left, top, and one past the right and the bottom.
type Area = (i32, i32, i32, i32);

fn both((a0, b0, a1, b1): Area, (c0, d0, c1, d1): Area) -> Area {
    (a0.min(c0), b0.min(d0), a1.max(c1), b1.max(d1))
}

impl Label {
    /// The border runs over the game's own cell lines: the screen pixel each line is drawn on
    /// (a line at 283.5 is the pixel row 283), both edges included.
    fn frame(&self) -> Area {
        let (x, y, w, h) = self.rect;
        (x.floor() as i32, y.floor() as i32, (x + w - 0.5).floor() as i32 + 1, (y + h - 0.5).floor() as i32 + 1)
    }

    /// The dark plate of the text in the top-right corner (the stack size sits top-left), on
    /// whole screen pixels so every font pixel is one sharp square.
    fn plate(&self) -> Area {
        let (x, y, w, _) = self.rect;
        let (tw, th) = (self.dot * (columns(&self.text) + 2), self.dot * 9);
        let left = (x + w - (tw + self.dot * 2) as f32).round() as i32;
        let top = (y + (self.dot * 2) as f32).round() as i32;
        (left, top, left + tw, top + th)
    }

    fn area(&self) -> Area {
        if self.border.is_some() { both(self.frame(), self.plate()) } else { self.plate() }
    }

    /// Draw it on a picture whose top-left corner is at `(ox, oy)` of the game.
    fn draw(&self, canvas: &mut Canvas, ox: i32, oy: i32) {
        let t = self.dot;
        let solid = |full: f32| (full * self.alpha) as u8;
        if let Some(color) = self.border {
            let (x0, y0, x1, y1) = self.frame();
            let (x0, y0, w, h) = (x0 - ox, y0 - oy, x1 - x0, y1 - y0);
            // Half see-through; the corners belong to the top and the bottom.
            let mut line = |x, y, w, h| canvas.fill(x, y, w, h, color, solid(128.0));
            line(x0, y0, w, t);
            line(x0, y0 + h - t, w, t);
            line(x0, y0 + t, t, h - t * 2);
            line(x0 + w - t, y0 + t, t, h - t * 2);
        }
        let (x0, y0, x1, y1) = self.plate();
        canvas.fill(x0 - ox, y0 - oy, x1 - x0, y1 - y0, 0, solid(217.0));
        let (mut x, y) = (x0 - ox + t, y0 - oy + t);
        for c in self.text.chars() {
            let width = glyph_width(c);
            for (row, bits) in (0..).zip(glyph(c)) {
                for column in (0..width).filter(|column| bits & (1 << (width - 1 - column)) != 0) {
                    canvas.fill(x + t * column, y + t * row, t, t, self.color, solid(255.0));
                }
            }
            x += t * (width + 1);
        }
    }
}

/// The labels in one picture, and where it goes in a game window of this size. `None` when
/// there is nothing to see.
fn picture(labels: &[Label], width: i32, height: i32) -> Option<(i32, i32, Canvas)> {
    let (x0, y0, x1, y1) = labels.iter().map(Label::area).reduce(both)?;
    let (x0, y0, x1, y1) = (x0.max(0), y0.max(0), x1.min(width), y1.min(height));
    let mut canvas = Canvas::new(u32::try_from(x1 - x0).ok()?, u32::try_from(y1 - y0).ok()?)?;
    for label in labels {
        label.draw(&mut canvas, x0, y0);
    }
    Some((x0, y0, canvas))
}

/// The window the labels are in. Made with the first label and kept from then on.
#[derive(Default)]
pub struct Layer {
    window: Option<Surface>,
    /// The labels on screen, and the game window they are over.
    shown: Option<(Rect, Vec<Label>)>,
}

impl Layer {
    /// Show these labels over the game, and no others. Nothing happens when they are the ones
    /// already on screen. `made` gets the window when it is made.
    pub fn show(&mut self, game: Rect, labels: Vec<Label>, made: impl FnOnce(RawHwnd)) {
        if self.shown.as_ref().is_some_and(|(at, on)| *at == game && *on == labels) {
            return;
        }
        let Some((x, y, mut canvas)) = picture(&labels, game.width, game.height) else {
            self.clear();
            return;
        };
        if self.window.is_none() {
            self.window = Surface::new(None);
            if let Some(window) = &self.window {
                made(window.hwnd());
            }
        }
        // Not remembered as shown when it could not be: the next look at the game tries again.
        let done = self.window.as_mut().is_some_and(|w| w.show(game.x + x, game.y + y, &mut canvas));
        if !done {
            tracing::warn!("the prices could not be shown");
        }
        self.shown = done.then_some((game, labels));
    }

    /// Take every label off the screen.
    pub fn clear(&mut self) {
        self.shown = None;
        if let Some(window) = &mut self.window {
            window.hide();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn label(rect: (f32, f32, f32, f32), text: &str) -> Label {
        Label { rect, dot: 1, text: text.into(), color: 0xe6e8ee, border: None, alpha: 1.0 }
    }

    /// The picture as text: `#` a letter, `.` the plate, `+` the border, blank see-through.
    fn drawn(labels: &[Label]) -> (i32, i32, Vec<String>) {
        let (x, y, canvas) = picture(labels, 1920, 1080).unwrap();
        let rows = canvas.bytes().chunks_exact(canvas.width() as usize * 4).map(|row| {
            row.as_chunks::<4>().0.iter().map(|[b, _, _, a]| match (*a, *b) { (0, _) => ' ', (255, _) => '#', (217, 0) => '.', _ => '+' }).collect::<String>().trim_end().to_owned()
        });
        (x, y, rows.collect())
    }

    #[test]
    fn a_price_is_drawn_in_the_top_right_corner() {
        let (x, y, rows) = drawn(&[label((100.0, 50.0, 53.0, 53.0), "1.5E")]);
        // Two pixels from the top and from the right edge of the slot.
        assert_eq!((x + rows[0].len() as i32, y), (151, 52));
        assert_eq!(rows, [
            "...................",
            "..#......####.####.",
            ".##......#....#....",
            "..#......#....#....",
            "..#......###..###..",
            "..#.........#.#....",
            "..#...##....#.#....",
            ".###..##.###..####.",
            "...................",
        ]);
        assert_eq!(columns("1.5E"), 17);
        assert_eq!(columns(""), 0);
    }

    #[test]
    fn a_border_follows_the_slots_lines() {
        let one = Label { border: Some(0xffb347), ..label((283.5, 40.2, 30.0, 14.0), "9") };
        let (x, y, rows) = drawn(std::slice::from_ref(&one));
        assert_eq!((x, y), (283, 40));
        // From the pixel the left line is on to the pixel the right one is on.
        assert_eq!(rows[0], "+".repeat(31));
        assert_eq!(rows.len(), 14);
        assert_eq!(rows[13], "+".repeat(31));
        assert_eq!(rows[1], format!("+{}+", " ".repeat(29)));
        // Twice the size: the same picture, every pixel four.
        let (_, _, big) = drawn(&[Label { dot: 2, ..label((0.0, 0.0, 106.0, 106.0), "3D^") }]);
        let (_, _, small) = drawn(&[label((0.0, 0.0, 53.0, 53.0), "3D^")]);
        let doubled: Vec<String> = small.iter().flat_map(|r| { let r: String = r.chars().flat_map(|c| [c, c]).collect(); [r.clone(), r] }).collect();
        assert_eq!(big, doubled);
    }

    #[test]
    fn nothing_is_drawn_outside_the_game() {
        let (x, y, canvas) = picture(&[label((1890.0, 1060.0, 53.0, 53.0), "12E"), label((-20.0, -4.0, 53.0, 53.0), "7E")], 1920, 1080).unwrap();
        assert!(x >= 0 && y >= 0 && x + canvas.width() as i32 <= 1920 && y + canvas.height() as i32 <= 1080);
        assert!(picture(&[label((3000.0, 0.0, 53.0, 53.0), "7E")], 1920, 1080).is_none());
        assert!(picture(&[], 1920, 1080).is_none());
    }
}
