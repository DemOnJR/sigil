//! Pictures in memory shared with Windows: it captures the game straight into one, or shows
//! one in a window, while Sigil reads and writes the same bytes. Nothing is copied back and
//! forth and no graphics device is needed.

/// A picture, 4 bytes per pixel (blue, green, red and one more), rows top-down.
pub struct Dib {
    width: u32,
    height: u32,
    #[cfg(windows)]
    bitmap: windows_sys::Win32::Graphics::Gdi::HBITMAP,
    #[cfg(windows)]
    bits: *mut u8,
    #[cfg(not(windows))]
    list: Vec<u8>,
}

#[cfg(windows)]
mod imp {
    use super::Dib;
    use windows_sys::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, GdiFlush, HDC,
        SelectObject,
    };

    // SAFETY: a bitmap belongs to the whole process, and only the owner of a `Dib` uses it.
    unsafe impl Send for Dib {}

    impl Dib {
        /// A picture of this size, all zero. `None` when Windows has no memory for it.
        pub fn new(width: u32, height: u32) -> Option<Self> {
            let (w, h) = (i32::try_from(width).ok()?, i32::try_from(height).ok()?);
            if w == 0 || h == 0 || u64::from(width) * u64::from(height) * 4 > isize::MAX as u64 {
                return None;
            }
            let mut bits = std::ptr::null_mut();
            // SAFETY: a plain description of the picture; `bits` is a valid out-pointer.
            let bitmap = unsafe {
                let mut info: BITMAPINFO = std::mem::zeroed();
                info.bmiHeader = BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h, // rows top-down
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB,
                    ..std::mem::zeroed()
                };
                CreateDIBSection(std::ptr::null_mut(), &info, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0)
            };
            (!bitmap.is_null() && !bits.is_null()).then_some(Self { width, height, bitmap, bits: bits.cast() })
        }

        /// Run `draw` with a device context whose drawing goes into the picture (or which shows
        /// it to whoever reads from it). `None` when Windows could not make one.
        pub(crate) fn with_dc<R>(&mut self, draw: impl FnOnce(HDC) -> R) -> Option<R> {
            // SAFETY: the context is made, used and released here; the bitmap is ours and in no
            // other context. After the flush its bytes hold everything drawn.
            unsafe {
                let dc = CreateCompatibleDC(std::ptr::null_mut());
                if dc.is_null() {
                    return None;
                }
                let old = SelectObject(dc, self.bitmap);
                let out = draw(dc);
                GdiFlush();
                SelectObject(dc, old);
                DeleteDC(dc);
                Some(out)
            }
        }

        pub fn bytes(&self) -> &[u8] {
            // SAFETY: Windows keeps width × height × 4 bytes at `bits` for as long as the
            // bitmap lives, and draws into them only in `with_dc`, which borrows it whole.
            unsafe { std::slice::from_raw_parts(self.bits, self.len()) }
        }

        pub fn bytes_mut(&mut self) -> &mut [u8] {
            // SAFETY: as above, and the borrow is exclusive.
            unsafe { std::slice::from_raw_parts_mut(self.bits, self.len()) }
        }
    }

    impl Drop for Dib {
        fn drop(&mut self) {
            // SAFETY: our own bitmap, selected into no context.
            unsafe { DeleteObject(self.bitmap) };
        }
    }
}

#[cfg(not(windows))]
impl Dib {
    pub fn new(width: u32, height: u32) -> Option<Self> {
        (width > 0 && height > 0).then(|| Self { width, height, list: vec![0; width as usize * height as usize * 4] })
    }

    pub fn bytes(&self) -> &[u8] {
        &self.list
    }

    pub fn bytes_mut(&mut self) -> &mut [u8] {
        &mut self.list
    }
}

impl Dib {
    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    #[cfg(windows)]
    fn len(&self) -> usize {
        self.width as usize * self.height as usize * 4
    }
}

/// A picture to show over the game, drawn by the processor. Its fourth byte is how solid a
/// pixel is (0 see-through, 255 solid), and the colours are already multiplied by it: what
/// Windows wants for a see-through window.
pub struct Canvas {
    dib: Dib,
}

impl Canvas {
    /// See-through everywhere.
    pub fn new(width: u32, height: u32) -> Option<Self> {
        Dib::new(width, height).map(|dib| Self { dib })
    }

    pub fn width(&self) -> u32 {
        self.dib.width()
    }

    pub fn height(&self) -> u32 {
        self.dib.height()
    }

    /// The picture's bytes: blue, green, red (multiplied by the last) and how solid it is.
    pub fn bytes(&self) -> &[u8] {
        self.dib.bytes()
    }

    #[cfg(windows)]
    pub(crate) fn dib(&mut self) -> &mut Dib {
        &mut self.dib
    }

    /// Lay a colour (`0xRRGGBB`), `alpha` of 255 solid, over a rectangle. What falls outside
    /// the picture is left out.
    pub fn fill(&mut self, x: i32, y: i32, width: i32, height: i32, color: u32, alpha: u8) {
        let (w, h) = (self.width() as i32, self.height() as i32);
        let (x0, x1) = (x.clamp(0, w), x.saturating_add(width).clamp(0, w));
        let (y0, y1) = (y.clamp(0, h), y.saturating_add(height).clamp(0, h));
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let stride = w as usize * 4;
        for row in self.dib.bytes_mut()[y0 as usize * stride..y1 as usize * stride].chunks_exact_mut(stride) {
            for p in row[x0 as usize * 4..x1 as usize * 4].as_chunks_mut::<4>().0 {
                over(p, color, alpha);
            }
        }
    }

    /// Make the see-through pixels of a rectangle take the mouse: Windows gives a click to
    /// a see-through window only where its picture is not fully see-through. The least there
    /// is of black can't be seen.
    pub fn catch_clicks(&mut self, x: i32, y: i32, width: i32, height: i32) {
        let (w, h) = (self.width() as i32, self.height() as i32);
        let (x0, x1) = (x.clamp(0, w), x.saturating_add(width).clamp(0, w));
        let (y0, y1) = (y.clamp(0, h), y.saturating_add(height).clamp(0, h));
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let stride = w as usize * 4;
        for row in self.dib.bytes_mut()[y0 as usize * stride..y1 as usize * stride].chunks_exact_mut(stride) {
            for p in row[x0 as usize * 4..x1 as usize * 4].as_chunks_mut::<4>().0 {
                p[3] = p[3].max(1);
            }
        }
    }

    /// The same for one pixel: the edge of a letter covers part of it.
    pub fn dab(&mut self, x: i32, y: i32, color: u32, alpha: u8) {
        if alpha > 0 && x >= 0 && y >= 0 && x < self.width() as i32 && y < self.height() as i32 {
            let at = (y as usize * self.width() as usize + x as usize) * 4;
            if let Some(p) = self.dib.bytes_mut()[at..].first_chunk_mut::<4>() {
                over(p, color, alpha);
            }
        }
    }
}

/// `a * b / 255`, rounded.
fn part(a: u32, b: u32) -> u32 {
    let v = a * b + 128;
    (v + (v >> 8)) >> 8
}

/// Lay a colour over a pixel.
fn over(p: &mut [u8; 4], color: u32, alpha: u8) {
    let alpha = u32::from(alpha);
    let new = [color & 0xff, color >> 8 & 0xff, color >> 16 & 0xff, 255];
    for (old, new) in p.iter_mut().zip(new) {
        *old = (part(new, alpha) + part(u32::from(*old), 255 - alpha)).min(255) as u8;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(c: &Canvas, x: usize, y: usize) -> [u8; 4] {
        c.bytes()[(y * c.width() as usize + x) * 4..][..4].try_into().unwrap()
    }

    #[test]
    fn colours_are_laid_over_one_another() {
        let mut c = Canvas::new(8, 4).unwrap();
        assert!(c.bytes().iter().all(|b| *b == 0));
        // Half solid orange: the colours are multiplied by how solid it is.
        c.fill(1, 1, 2, 2, 0xff8000, 128);
        assert_eq!(at(&c, 1, 1), [0, 64, 128, 128]);
        assert_eq!(at(&c, 0, 1), [0; 4]);
        assert_eq!(at(&c, 3, 1), [0; 4]);
        // The same again over it: three quarters solid.
        c.fill(1, 1, 1, 1, 0xff8000, 128);
        assert_eq!(at(&c, 1, 1), [0, 96, 192, 192]);
        // Solid hides whatever was there.
        c.fill(1, 1, 1, 1, 0x102030, 255);
        assert_eq!(at(&c, 1, 1), [0x30, 0x20, 0x10, 255]);
    }

    #[test]
    fn what_falls_outside_is_left_out() {
        let mut c = Canvas::new(4, 4).unwrap();
        c.fill(-3, -3, 4, 4, 0xffffff, 255);
        c.fill(3, 3, i32::MAX, i32::MAX, 0xffffff, 255);
        c.fill(9, 9, 3, 3, 0xffffff, 255);
        c.dab(-1, 0, 0xffffff, 255);
        c.dab(0, 4, 0xffffff, 255);
        let lit: Vec<usize> = c.bytes().chunks_exact(4).enumerate().filter(|(_, p)| p[3] > 0).map(|(i, _)| i).collect();
        assert_eq!(lit, [0, 15]);
    }
}
