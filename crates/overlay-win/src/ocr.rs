//! Text recognition with the OCR engine built into Windows (Windows.Media.Ocr): used to read
//! item tooltips the player is looking at (waystones, tablets). Nothing is installed or sent
//! anywhere; English text recognition ships with English Windows.

/// One recognised line: its text and box in the picture's pixels (x, y, width, height).
#[derive(Debug, Clone, PartialEq)]
pub struct Line {
    pub text: String,
    pub rect: (f32, f32, f32, f32),
}

#[cfg(windows)]
pub struct Ocr {
    engine: windows::Media::Ocr::OcrEngine,
}

#[cfg(windows)]
impl Ocr {
    /// The English engine, or the one for the user's languages; `None` if Windows has no OCR
    /// language installed.
    pub fn new() -> Option<Self> {
        use windows::Globalization::Language;
        use windows::Media::Ocr::OcrEngine;
        let english = Language::CreateLanguage(&windows::core::HSTRING::from("en-US"))
            .and_then(|l| OcrEngine::TryCreateFromLanguage(&l))
            .ok();
        let engine = english.or_else(|| OcrEngine::TryCreateFromUserProfileLanguages().ok())?;
        Some(Self { engine })
    }

    /// Recognise the lines in a BGRA picture (rows top-down).
    pub fn read(&self, bgra: &[u8], width: u32, height: u32) -> Vec<Line> {
        self.try_read(bgra, width, height).unwrap_or_default()
    }

    fn try_read(&self, bgra: &[u8], width: u32, height: u32) -> windows::core::Result<Vec<Line>> {
        use windows::Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap};
        use windows::Security::Cryptography::CryptographicBuffer;
        let buffer = CryptographicBuffer::CreateFromByteArray(bgra)?;
        let bitmap = SoftwareBitmap::CreateCopyFromBuffer(&buffer, BitmapPixelFormat::Bgra8, width as i32, height as i32)?;
        let result = self.engine.RecognizeAsync(&bitmap)?.join()?;
        let mut out = Vec::new();
        for line in result.Lines()? {
            let mut rect: Option<(f32, f32, f32, f32)> = None;
            for word in line.Words()? {
                let r = word.BoundingRect()?;
                rect = Some(match rect {
                    None => (r.X, r.Y, r.X + r.Width, r.Y + r.Height),
                    Some((x0, y0, x1, y1)) => (x0.min(r.X), y0.min(r.Y), x1.max(r.X + r.Width), y1.max(r.Y + r.Height)),
                });
            }
            if let Some((x0, y0, x1, y1)) = rect {
                out.push(Line { text: line.Text()?.to_string(), rect: (x0, y0, x1 - x0, y1 - y0) });
            }
        }
        Ok(out)
    }
}

#[cfg(not(windows))]
pub struct Ocr;

#[cfg(not(windows))]
impl Ocr {
    pub fn new() -> Option<Self> {
        None
    }
    pub fn read(&self, _: &[u8], _: u32, _: u32) -> Vec<Line> {
        Vec::new()
    }
}
