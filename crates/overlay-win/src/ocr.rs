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

#[cfg(target_os = "linux")]
pub use tesseract::Ocr;

/// Linux has no text recognition of its own. Tesseract is in every distribution, and is used
/// when it is installed: looked up at run time, so Sigil starts without it just as well.
#[cfg(target_os = "linux")]
mod tesseract {
    use super::Line;
    use std::cell::Cell;
    use std::ffi::{CStr, c_char, c_float, c_int, c_uchar, c_void};

    type Handle = *mut c_void;

    /// Lines of text one below the other, in no particular order otherwise.
    const PAGE_BLOCK: c_int = 6;
    const ENGINE_LSTM: c_int = 1;
    const TEXT_LINE: c_int = 2;
    /// How sure of a line Tesseract has to be (of 100). Pictures read as text are well below.
    const SURE: f32 = 30.0;
    /// Letters are read best about 30 pixels high; the game's are half that.
    const LARGER: usize = 2;

    struct Api {
        create: unsafe extern "C" fn() -> Handle,
        delete: unsafe extern "C" fn(Handle),
        init: unsafe extern "C" fn(Handle, *const c_char, *const c_char, c_int) -> c_int,
        set_variable: unsafe extern "C" fn(Handle, *const c_char, *const c_char) -> c_int,
        set_mode: unsafe extern "C" fn(Handle, c_int),
        set_image: unsafe extern "C" fn(Handle, *const c_uchar, c_int, c_int, c_int, c_int),
        set_resolution: unsafe extern "C" fn(Handle, c_int),
        recognize: unsafe extern "C" fn(Handle, *mut c_void) -> c_int,
        clear: unsafe extern "C" fn(Handle),
        iterator: unsafe extern "C" fn(Handle) -> Handle,
        iterator_delete: unsafe extern "C" fn(Handle),
        next: unsafe extern "C" fn(Handle, c_int) -> c_int,
        text: unsafe extern "C" fn(Handle, c_int) -> *mut c_char,
        text_delete: unsafe extern "C" fn(*const c_char),
        confidence: unsafe extern "C" fn(Handle, c_int) -> c_float,
        page_iterator: unsafe extern "C" fn(Handle) -> Handle,
        bounds: unsafe extern "C" fn(Handle, c_int, *mut c_int, *mut c_int, *mut c_int, *mut c_int) -> c_int,
        _library: libloading::Library,
    }

    impl Api {
        fn load() -> Option<Self> {
            // SAFETY: a system library without side effects when loaded; the names and types
            // are those of its C interface (tesseract/capi.h), unchanged since version 4.
            unsafe {
                let library = ["libtesseract.so.5", "libtesseract.so.4"].iter().find_map(|name| libloading::Library::new(name).ok())?;
                macro_rules! named {
                    ($name:literal) => {
                        *library.get($name).ok()?
                    };
                }
                Some(Self {
                    create: named!(b"TessBaseAPICreate\0"),
                    delete: named!(b"TessBaseAPIDelete\0"),
                    init: named!(b"TessBaseAPIInit2\0"),
                    set_variable: named!(b"TessBaseAPISetVariable\0"),
                    set_mode: named!(b"TessBaseAPISetPageSegMode\0"),
                    set_image: named!(b"TessBaseAPISetImage\0"),
                    set_resolution: named!(b"TessBaseAPISetSourceResolution\0"),
                    recognize: named!(b"TessBaseAPIRecognize\0"),
                    clear: named!(b"TessBaseAPIClear\0"),
                    iterator: named!(b"TessBaseAPIGetIterator\0"),
                    iterator_delete: named!(b"TessResultIteratorDelete\0"),
                    next: named!(b"TessResultIteratorNext\0"),
                    text: named!(b"TessResultIteratorGetUTF8Text\0"),
                    text_delete: named!(b"TessDeleteText\0"),
                    confidence: named!(b"TessResultIteratorConfidence\0"),
                    page_iterator: named!(b"TessResultIteratorGetPageIterator\0"),
                    bounds: named!(b"TessPageIteratorBoundingBox\0"),
                    _library: library,
                })
            }
        }
    }

    pub struct Ocr {
        api: Api,
        /// Made for the first text there is to read: it takes some 20 MB.
        engine: Cell<Option<Handle>>,
    }

    impl Ocr {
        /// `None` when Tesseract or its English data is not installed.
        pub fn new() -> Option<Self> {
            let ocr = Self { api: Api::load()?, engine: Cell::new(None) };
            ocr.engine()?;
            ocr.rest();
            Some(ocr)
        }

        fn engine(&self) -> Option<Handle> {
            if let Some(engine) = self.engine.get() {
                return Some(engine);
            }
            let api = &self.api;
            // SAFETY: an engine of our own, deleted when it can't be set up; the texts are
            // NUL-terminated.
            unsafe {
                let engine = (api.create)();
                if engine.is_null() {
                    return None;
                }
                if (api.init)(engine, std::ptr::null(), c"eng".as_ptr(), ENGINE_LSTM) != 0 {
                    (api.delete)(engine);
                    return None;
                }
                (api.set_mode)(engine, PAGE_BLOCK);
                (api.set_variable)(engine, c"debug_file".as_ptr(), c"/dev/null".as_ptr());
                self.engine.set(Some(engine));
                Some(engine)
            }
        }

        /// Let go of what reading needs; it is there again with the next text.
        pub fn rest(&self) {
            if let Some(engine) = self.engine.take() {
                // SAFETY: our own engine, used no more.
                unsafe { (self.api.delete)(engine) };
            }
        }

        /// Recognise the lines in a BGRA picture (rows top-down).
        pub fn read(&self, bgra: &[u8], width: u32, height: u32) -> Vec<Line> {
            let (w, h) = (width as usize, height as usize);
            if w == 0 || h == 0 || bgra.len() < w * h * 4 {
                return Vec::new();
            }
            let Some(engine) = self.engine() else { return Vec::new() };
            let picture = larger(bgra, w, h);
            let (pw, ph) = ((w * LARGER) as c_int, (h * LARGER) as c_int);
            let api = &self.api;
            let mut lines = Vec::new();
            // SAFETY: the picture has pw × ph bytes and outlives its use (`clear`); the
            // iterator and every text are given back once and not used after.
            unsafe {
                (api.set_image)(engine, picture.as_ptr(), pw, ph, 1, pw);
                (api.set_resolution)(engine, 200);
                if (api.recognize)(engine, std::ptr::null_mut()) == 0 {
                    let at = (api.iterator)(engine);
                    while !at.is_null() {
                        let text = (api.text)(at, TEXT_LINE);
                        if !text.is_null() {
                            let read = CStr::from_ptr(text).to_string_lossy().trim().to_owned();
                            (api.text_delete)(text);
                            let (mut x0, mut y0, mut x1, mut y1) = (0, 0, 0, 0);
                            let there = (api.bounds)((api.page_iterator)(at), TEXT_LINE, &mut x0, &mut y0, &mut x1, &mut y1) != 0;
                            if there && !read.is_empty() && (api.confidence)(at, TEXT_LINE) >= SURE {
                                let [x0, y0, x1, y1] = [x0, y0, x1, y1].map(|v| v as f32 / LARGER as f32);
                                lines.push(Line { text: read, rect: (x0, y0, x1 - x0, y1 - y0) });
                            }
                        }
                        if (api.next)(at, TEXT_LINE) == 0 {
                            break;
                        }
                    }
                    if !at.is_null() {
                        (api.iterator_delete)(at);
                    }
                }
                (api.clear)(engine);
            }
            lines
        }
    }

    impl Drop for Ocr {
        fn drop(&mut self) {
            self.rest();
        }
    }

    /// The picture in grey, dark on light as Tesseract wants its text, and larger.
    fn larger(bgra: &[u8], w: usize, h: usize) -> Vec<u8> {
        // The brightest channel: the game's coloured names are then as clear as its white text.
        let mut grey: Vec<u8> = bgra[..w * h * 4].as_chunks::<4>().0.iter().map(|p| p[0].max(p[1]).max(p[2])).collect();
        let bright = grey.iter().map(|v| u64::from(*v)).sum::<u64>() / grey.len() as u64;
        if bright < 128 {
            grey.iter_mut().for_each(|v| *v = 255 - *v);
        }
        let mut out = vec![0u8; w * h * LARGER * LARGER];
        // Between two pixels of the picture, their average.
        for y in 0..h * LARGER {
            let (a, b) = (&grey[y / 2 * w..][..w], &grey[((y / 2 + y % 2).min(h - 1)) * w..][..w]);
            for (x, to) in out[y * w * LARGER..][..w * LARGER].iter_mut().enumerate() {
                let (l, r) = (x / 2, (x / 2 + x % 2).min(w - 1));
                *to = ((u16::from(a[l]) + u16::from(a[r]) + u16::from(b[l]) + u16::from(b[r]) + 2) / 4) as u8;
            }
        }
        out
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
pub struct Ocr;

#[cfg(not(any(windows, target_os = "linux")))]
impl Ocr {
    pub fn new() -> Option<Self> {
        None
    }
    pub fn read(&self, _: &[u8], _: u32, _: u32) -> Vec<Line> {
        Vec::new()
    }
}
