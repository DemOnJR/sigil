//! Text drawn with the fonts of Windows, by the processor, through DirectWrite alone: no
//! Direct2D and no graphics device. It looks like GPUI's text in a see-through window: the
//! same rendering mode, greyscale edges, quarter-pixel positions and the same contrast and
//! gamma correction.

#[cfg(windows)]
mod imp {
    use crate::dib::Canvas;
    use std::mem::ManuallyDrop;
    use windows::Win32::Foundation::RECT;
    use windows::Win32::Graphics::DirectWrite::{
        DWRITE_CLUSTER_METRICS, DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_METRICS1, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
        DWRITE_FONT_WEIGHT_NORMAL, DWRITE_GLYPH_OFFSET, DWRITE_GLYPH_RUN, DWRITE_GRID_FIT_MODE, DWRITE_MEASURING_MODE_NATURAL,
        DWRITE_OUTLINE_THRESHOLD_ANTIALIASED, DWRITE_RENDERING_MODE1, DWRITE_RENDERING_MODE1_NATURAL_SYMMETRIC, DWRITE_RENDERING_MODE1_OUTLINE,
        DWRITE_TEXT_ANTIALIAS_MODE_GRAYSCALE, DWRITE_TEXTURE_ALIASED_1x1, DWriteCreateFactory, IDWriteFactory3, IDWriteFontCollection,
        IDWriteFontCollection1, IDWriteFontFace, IDWriteFontFace3, IDWriteRenderingParams1,
    };
    use windows::core::{BOOL, Interface, PCWSTR, w};

    /// A font of Windows in its regular weight. Sizes are in pixels per em.
    pub struct Font {
        factory: IDWriteFactory3,
        face: IDWriteFontFace3,
        /// The same face as glyph runs want it.
        base: IDWriteFontFace,
        /// The family's name, NUL-terminated.
        family: Vec<u16>,
        /// Distances above and below the baseline, in ems.
        ascent: f32,
        descent: f32,
        contrast: f32,
        gamma: [f32; 4],
    }

    impl Font {
        /// `None` when the family is not installed or DirectWrite refuses.
        pub fn new(family: &str) -> Option<Self> {
            let family: Vec<u16> = family.encode_utf16().chain(std::iter::once(0)).collect();
            // SAFETY: plain DirectWrite calls; the name is NUL-terminated and outlives them,
            // and every out-pointer is to a live local.
            unsafe {
                let factory: IDWriteFactory3 = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).ok()?;
                let mut fonts = None::<IDWriteFontCollection1>;
                factory.GetSystemFontCollection(false, &mut fonts, false).ok()?;
                let fonts = fonts?;
                let (mut index, mut exists) = (0u32, BOOL(0));
                fonts.FindFamilyName(PCWSTR(family.as_ptr()), &mut index, &mut exists).ok()?;
                if !exists.as_bool() {
                    return None;
                }
                let base = fonts
                    .GetFontFamily(index)
                    .ok()?
                    .GetFirstMatchingFont(DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL)
                    .ok()?
                    .CreateFontFace()
                    .ok()?;
                let face: IDWriteFontFace3 = base.cast().ok()?;
                let mut metrics = DWRITE_FONT_METRICS1::default();
                face.GetMetrics(&mut metrics);
                let em = f32::from(metrics.Base.designUnitsPerEm.max(1));
                let params: IDWriteRenderingParams1 = factory.CreateRenderingParams().ok()?.cast().ok()?;
                Some(Self {
                    ascent: f32::from(metrics.Base.ascent) / em,
                    descent: f32::from(metrics.Base.descent) / em,
                    contrast: params.GetGrayscaleEnhancedContrast(),
                    gamma: gamma_ratios(params.GetGamma()),
                    factory,
                    face,
                    base,
                    family,
                })
            }
        }

        pub fn ascent(&self, size: f32) -> f32 {
            self.ascent * size
        }

        pub fn descent(&self, size: f32) -> f32 {
            self.descent * size
        }

        pub fn width(&self, text: &str, size: f32) -> f32 {
            self.layout(text, size).map_or(0.0, |(_, width)| width)
        }

        /// Each character with its distance from the start of the line, and the line's width,
        /// as DirectWrite shapes it (kerning included). GPUI lays its lines out the same way.
        fn layout(&self, text: &str, size: f32) -> Option<(Vec<(char, f32)>, f32)> {
            let wide: Vec<u16> = text.encode_utf16().collect();
            if wide.is_empty() {
                return Some((Vec::new(), 0.0));
            }
            // There is never more than one cluster for each UTF-16 unit.
            let mut clusters = vec![DWRITE_CLUSTER_METRICS::default(); wide.len()];
            let mut count = 0u32;
            // SAFETY: the name is NUL-terminated, and the buffers live across the calls.
            unsafe {
                let format = self
                    .factory
                    .CreateTextFormat(
                        PCWSTR(self.family.as_ptr()),
                        None::<&IDWriteFontCollection>,
                        DWRITE_FONT_WEIGHT_NORMAL,
                        DWRITE_FONT_STYLE_NORMAL,
                        DWRITE_FONT_STRETCH_NORMAL,
                        size,
                        w!("en-US"),
                    )
                    .ok()?;
                let layout = self.factory.CreateTextLayout(&wide, &format, f32::INFINITY, f32::INFINITY).ok()?;
                layout.GetClusterMetrics(Some(&mut clusters), &mut count).ok()?;
            }
            let mut chars = text.chars();
            let mut glyphs = Vec::with_capacity(wide.len());
            let mut start = 0.0;
            for cluster in clusters.iter().take(count as usize) {
                let each = cluster.width / f32::from(cluster.length.max(1));
                let (mut left, mut at) = (usize::from(cluster.length), start);
                while left > 0 {
                    let Some(ch) = chars.next() else { break };
                    glyphs.push((ch, at));
                    at += each * ch.len_utf16() as f32;
                    left = left.saturating_sub(ch.len_utf16());
                }
                start += cluster.width;
            }
            Some((glyphs, start))
        }

        /// Draw `text` in `color` (`0xRRGGBB`), starting at `x` on the given baseline.
        pub fn draw(&self, canvas: &mut Canvas, x: f32, baseline: f32, text: &str, size: f32, color: u32) {
            let Some((glyphs, _)) = self.layout(text, size) else { return };
            // How solid each level of coverage is shown in this colour.
            let channel = |shift: u32| (color >> shift & 0xff) as f32 / 255.0;
            let brightness = channel(16) * 0.30 + channel(8) * 0.59 + channel(0) * 0.11;
            let solid: [u8; 256] = std::array::from_fn(|i| correct(i as f32 / 255.0, brightness, self.contrast, self.gamma));
            let top = round(baseline) as i32;
            let mut coverage = Vec::new();
            for (ch, pen) in glyphs {
                // Quarter pixels across, whole pixels down.
                let quarters = round((x + pen) * 4.0) as i32;
                let Some(bounds) = self.rasterize(ch, size, quarters.rem_euclid(4) as f32 / 4.0, &mut coverage) else { continue };
                let (left, width) = (quarters.div_euclid(4) + bounds.left, (bounds.right - bounds.left) as usize);
                for (row, line) in coverage.chunks_exact(width).enumerate() {
                    for (column, level) in line.iter().enumerate() {
                        canvas.dab(left + column as i32, top + bounds.top + row as i32, color, solid[usize::from(*level)]);
                    }
                }
            }
        }

        /// One glyph's coverage, a byte per pixel, and where it lies from its origin.
        /// `None` when there is nothing to draw (a space).
        fn rasterize(&self, ch: char, size: f32, offset: f32, coverage: &mut Vec<u8>) -> Option<RECT> {
            let code = u32::from(ch);
            let mut glyph = 0u16;
            let advance = 0.0f32;
            let shift = DWRITE_GLYPH_OFFSET::default();
            // SAFETY: the run points at locals that outlive the analysis. Its face is a copy
            // of our own handle which is never released through the run (`ManuallyDrop`).
            unsafe {
                self.base.GetGlyphIndices(&code, 1, &mut glyph).ok()?;
                let mut mode = DWRITE_RENDERING_MODE1::default();
                let mut grid = DWRITE_GRID_FIT_MODE::default();
                self.face
                    .GetRecommendedRenderingMode(
                        size,
                        96.0,
                        96.0,
                        None,
                        false,
                        DWRITE_OUTLINE_THRESHOLD_ANTIALIASED,
                        DWRITE_MEASURING_MODE_NATURAL,
                        None,
                        &mut mode,
                        &mut grid,
                    )
                    .ok()?;
                // Outlines can't be turned into a picture of coverage.
                if mode == DWRITE_RENDERING_MODE1_OUTLINE {
                    mode = DWRITE_RENDERING_MODE1_NATURAL_SYMMETRIC;
                }
                let run = DWRITE_GLYPH_RUN {
                    fontFace: ManuallyDrop::new(Some(std::ptr::read(&self.base))),
                    fontEmSize: size,
                    glyphCount: 1,
                    glyphIndices: &glyph,
                    glyphAdvances: &advance,
                    glyphOffsets: &shift,
                    isSideways: BOOL(0),
                    bidiLevel: 0,
                };
                let analysis = self
                    .factory
                    .CreateGlyphRunAnalysis(&run, None, mode, DWRITE_MEASURING_MODE_NATURAL, grid, DWRITE_TEXT_ANTIALIAS_MODE_GRAYSCALE, offset, 0.0)
                    .ok()?;
                let bounds = analysis.GetAlphaTextureBounds(DWRITE_TEXTURE_ALIASED_1x1).ok()?;
                if bounds.right <= bounds.left || bounds.bottom <= bounds.top {
                    return None;
                }
                coverage.clear();
                coverage.resize((bounds.right - bounds.left) as usize * (bounds.bottom - bounds.top) as usize, 0);
                analysis.CreateAlphaTexture(DWRITE_TEXTURE_ALIASED_1x1, &bounds, coverage).ok()?;
                Some(bounds)
            }
        }
    }

    /// Halves go towards zero, as GPUI places its glyphs.
    fn round(v: f32) -> f32 {
        (v.abs() - 0.5).ceil().copysign(v)
    }

    // The two corrections below are those of GPUI's shader for greyscale text.

    fn correct(coverage: f32, brightness: f32, contrast: f32, g: [f32; 4]) -> u8 {
        // Less contrast is added the lighter the text is.
        let k = contrast * (4.0 * (0.75 - brightness)).clamp(0.0, 1.0);
        let a = coverage * (k + 1.0) / (coverage * k + 1.0);
        let a = a + a * (1.0 - a) * ((g[0] * brightness + g[1]) * a + (g[2] * brightness + g[3]));
        (a.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
    }

    /// GPUI's table (from Windows Terminal) for gamma 1.0 to 2.2, in steps of 0.1.
    fn gamma_ratios(gamma: f32) -> [f32; 4] {
        const TABLE: [[f32; 4]; 13] = [
            [0.0000, 0.0000, 0.0000, 0.0000],
            [0.0166, -0.0807, 0.2227, -0.0751],
            [0.0350, -0.1760, 0.4325, -0.1370],
            [0.0543, -0.2821, 0.6302, -0.1876],
            [0.0739, -0.3963, 0.8167, -0.2287],
            [0.0933, -0.5161, 0.9926, -0.2616],
            [0.1121, -0.6395, 1.1588, -0.2877],
            [0.1300, -0.7649, 1.3159, -0.3080],
            [0.1469, -0.8911, 1.4644, -0.3234],
            [0.1627, -1.0170, 1.6051, -0.3347],
            [0.1773, -1.1420, 1.7385, -0.3426],
            [0.1908, -1.2652, 1.8650, -0.3476],
            [0.2031, -1.3864, 1.9851, -0.3501],
        ];
        const NORM13: f32 = ((0x10000 as f64) / (255.0 * 255.0) * 4.0) as f32;
        const NORM24: f32 = ((0x100 as f64) / 255.0 * 4.0) as f32;
        let r = TABLE[((gamma * 10.0).round() as usize).clamp(10, 22) - 10];
        [r[0] / 4.0 * NORM13, r[1] / 4.0 * NORM24, r[2] / 4.0 * NORM13, r[3] / 4.0 * NORM24]
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn text_is_measured_and_drawn() {
            let font = Font::new("Segoe UI").expect("a font of every Windows");
            let one = font.width("1", 20.0);
            assert!(one > 5.0 && one < 20.0, "{one}");
            assert!(font.width("111", 20.0) > 2.0 * one);
            assert_eq!(font.width("", 20.0), 0.0);
            let mut canvas = Canvas::new(40, 30).unwrap();
            font.draw(&mut canvas, 2.0, font.ascent(20.0), "8", 20.0, 0xffffff);
            assert!(canvas.bytes().chunks_exact(4).any(|p| p[3] > 200));
            assert!(Font::new("No such family at all").is_none());
        }
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use crate::dib::Canvas;
    use ab_glyph::{Font as _, FontRef, GlyphId, PxScale, ScaleFont as _, point};

    /// What stands in for a font of Windows, by how wide and heavy its letters are.
    const LIKE_IT: [&str; 11] = [
        "Selawik", "Open Sans", "Noto Sans", "Adwaita Sans", "Inter", "Ubuntu Sans", "Ubuntu", "Cantarell", "Roboto", "DejaVu Sans", "Liberation Sans",
    ];
    /// The same for signs (triangles).
    const SIGNS: [&str; 4] = ["Noto Sans Symbols2", "Noto Sans Symbols 2", "DejaVu Sans", "Noto Sans Math"];

    /// The name of the family used in place of `family`: itself when it is installed.
    pub fn family_for(family: &str) -> Option<String> {
        find(family).map(|(name, _, _)| name)
    }

    /// The family's name, and its regular font: the file and its place in it.
    fn find(family: &str) -> Option<(String, std::path::PathBuf, u32)> {
        let mut fonts = fontdb::Database::new();
        fonts.load_system_fonts();
        let named = |name: &str| {
            let id = fonts.query(&fontdb::Query { families: &[fontdb::Family::Name(name)], ..Default::default() })?;
            let face = fonts.face(id)?;
            match &face.source {
                fontdb::Source::File(path) | fontdb::Source::SharedFile(path, _) => Some((name.to_owned(), path.clone(), face.index)),
                fontdb::Source::Binary(_) => None,
            }
        };
        let others = if family.ends_with("Symbol") { &SIGNS[..] } else { &LIKE_IT[..] };
        named(family).or_else(|| others.iter().find_map(|name| named(name)))
    }

    /// A font of this system in its regular weight. Sizes are in pixels per em.
    pub struct Font(FontRef<'static>);

    impl Font {
        /// `family`, or the installed one most like it. `None` when there is none at all.
        pub fn new(family: &str) -> Option<Self> {
            let (_, path, index) = find(family)?;
            // SAFETY: a font file of the system, which its package replaces and never rewrites
            // in place. Only the parts that are drawn from are ever read into memory.
            let file = unsafe { memmap2::Mmap::map(&std::fs::File::open(path).ok()?) }.ok()?;
            // Used for as long as the program runs.
            let bytes: &'static memmap2::Mmap = Box::leak(Box::new(file));
            FontRef::try_from_slice_and_index(bytes, index).ok().map(Self)
        }

        /// ab_glyph measures a font by its height from ascent to descent, not by its em.
        fn scale(&self, size: f32) -> PxScale {
            let em = self.0.units_per_em().unwrap_or(1000.0);
            PxScale::from(size * self.0.height_unscaled() / em)
        }

        pub fn ascent(&self, size: f32) -> f32 {
            self.0.as_scaled(self.scale(size)).ascent()
        }

        pub fn descent(&self, size: f32) -> f32 {
            -self.0.as_scaled(self.scale(size)).descent()
        }

        /// Each glyph with its distance from the start of the line, and the line's width.
        fn layout(&self, text: &str, size: f32) -> (Vec<(GlyphId, f32)>, f32) {
            let font = self.0.as_scaled(self.scale(size));
            let (mut at, mut before) = (0.0, None);
            let mut glyphs = Vec::new();
            for glyph in text.chars().map(|c| font.glyph_id(c)) {
                at += before.map_or(0.0, |b| font.kern(b, glyph));
                glyphs.push((glyph, at));
                at += font.h_advance(glyph);
                before = Some(glyph);
            }
            (glyphs, at)
        }

        pub fn width(&self, text: &str, size: f32) -> f32 {
            self.layout(text, size).1
        }

        /// Draw `text` in `color` (`0xRRGGBB`), starting at `x` on the given baseline.
        pub fn draw(&self, canvas: &mut Canvas, x: f32, baseline: f32, text: &str, size: f32, color: u32) {
            let scale = self.scale(size);
            for (glyph, pen) in self.layout(text, size).0 {
                // Quarter pixels across, whole pixels down, as GPUI places its letters.
                let across = ((x + pen) * 4.0).round() / 4.0;
                let Some(shape) = self.0.outline_glyph(glyph.with_scale_and_position(scale, point(across, baseline.round()))) else { continue };
                let from = shape.px_bounds().min;
                shape.draw(|dx, dy, level| {
                    // A little more solid than it is: light letters on dark look thin otherwise.
                    let solid = level.clamp(0.0, 1.0).powf(0.8);
                    canvas.dab(from.x as i32 + dx as i32, from.y as i32 + dy as i32, color, (solid * 255.0 + 0.5) as u8);
                });
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn text_is_measured_and_drawn() {
            // A bare build machine may have no fonts at all.
            let Some(font) = Font::new("Segoe UI") else { return };
            let one = font.width("1", 20.0);
            assert!(one > 5.0 && one < 20.0, "{one}");
            assert!(font.width("111", 20.0) > 2.0 * one);
            assert_eq!(font.width("", 20.0), 0.0);
            assert!((15.0..30.0).contains(&font.ascent(20.0)) && (2.0..12.0).contains(&font.descent(20.0)));
            let mut canvas = Canvas::new(40, 30).unwrap();
            font.draw(&mut canvas, 2.0, font.ascent(20.0), "8", 20.0, 0xffffff);
            assert!(canvas.bytes().chunks_exact(4).any(|p| p[3] > 200));
        }
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
mod imp {
    use crate::dib::Canvas;

    /// No fonts of Windows here: none is ever made.
    pub struct Font(());

    impl Font {
        pub fn new(_: &str) -> Option<Self> {
            None
        }

        pub fn width(&self, _: &str, _: f32) -> f32 {
            0.0
        }

        pub fn ascent(&self, _: f32) -> f32 {
            0.0
        }

        pub fn descent(&self, _: f32) -> f32 {
            0.0
        }

        pub fn draw(&self, _: &mut Canvas, _: f32, _: f32, _: &str, _: f32, _: u32) {}
    }
}

pub use imp::Font;
#[cfg(target_os = "linux")]
pub use imp::family_for;
