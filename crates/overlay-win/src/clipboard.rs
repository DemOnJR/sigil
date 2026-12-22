//! The clipboard, borrowed for a moment. The game hands over an item's text through it and
//! takes a chat command from it, so what the player keeps there is set aside and put back:
//! text, copied files and pictures, byte for byte, with what says that files were cut or that
//! a password is to stay out of the clipboard's history.

use std::time::Duration;

use windows_sys::Win32::Foundation::{GlobalFree, HANDLE};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber, IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW,
    SetClipboardData,
};
use windows_sys::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock};
use windows_sys::Win32::System::Ole::{CF_DIB, CF_HDROP, CF_UNICODETEXT};
use windows_sys::core::w;

/// Bigger contents (a picture of several screens) are not set aside: copying them would hold
/// up the price check.
const MOST: usize = 64 << 20;

/// The clipboard, open: no other program can use it until this is dropped.
struct Open;

impl Open {
    /// Another program may have it open for a moment: asked for a few times.
    fn new() -> Option<Self> {
        for wait in [1, 2, 4, 8, 0] {
            // SAFETY: opened for this thread, closed when the value is dropped.
            if unsafe { OpenClipboard(std::ptr::null_mut()) } != 0 {
                return Some(Self);
            }
            std::thread::sleep(Duration::from_millis(wait));
        }
        None
    }

    fn read(&self, format: u32) -> Option<Vec<u8>> {
        // SAFETY: the clipboard is open, so the memory it hands out stays valid; it is only
        // read while locked, and no further than its size.
        unsafe {
            if IsClipboardFormatAvailable(format) == 0 {
                return None;
            }
            let memory = GetClipboardData(format);
            if memory.is_null() {
                return None;
            }
            let (len, at) = (GlobalSize(memory), GlobalLock(memory));
            if at.is_null() {
                return None;
            }
            let bytes = (len <= MOST).then(|| std::slice::from_raw_parts(at.cast::<u8>(), len).to_vec());
            GlobalUnlock(memory);
            bytes
        }
    }

    fn write(&self, format: u32, bytes: &[u8]) -> bool {
        // SAFETY: memory of the right size, filled while locked. Windows owns it once it is on
        // the clipboard; until then it is freed here.
        unsafe {
            let memory = GlobalAlloc(GMEM_MOVEABLE, bytes.len().max(1));
            if memory.is_null() {
                return false;
            }
            let at = GlobalLock(memory);
            if !at.is_null() {
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), at.cast::<u8>(), bytes.len());
                GlobalUnlock(memory);
                if !SetClipboardData(format, memory as HANDLE).is_null() {
                    return true;
                }
            }
            GlobalFree(memory);
            false
        }
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        // SAFETY: opened by this thread in `new`.
        unsafe { CloseClipboard() };
    }
}

/// What the player had on the clipboard.
pub struct Kept(Vec<(u32, Vec<u8>)>);

impl Kept {
    pub fn read() -> Self {
        let Some(open) = Open::new() else { return Self(Vec::new()) };
        // SAFETY: the name is NUL-terminated; 0 (never a format) comes back on failure.
        let named = |name| unsafe { RegisterClipboardFormatW(name) };
        let formats = [
            u32::from(CF_UNICODETEXT),
            u32::from(CF_HDROP),
            u32::from(CF_DIB),
            named(w!("PNG")),
            named(w!("Preferred DropEffect")),
            named(w!("CanIncludeInClipboardHistory")),
            named(w!("CanUploadToCloudClipboard")),
        ];
        let mut kept: Vec<_> = formats.into_iter().filter(|f| *f != 0).filter_map(|f| Some((f, open.read(f)?))).collect();
        // This one says what it has to by being there, with anything in it or nothing.
        let private = named(w!("ExcludeClipboardContentFromMonitorProcessing"));
        // SAFETY: a plain query.
        if private != 0 && unsafe { IsClipboardFormatAvailable(private) } != 0 {
            kept.push((private, open.read(private).unwrap_or_default()));
        }
        Self(kept)
    }

    /// Put it back. An empty clipboard is left with what is on it now.
    pub fn put_back(&self) {
        if self.0.is_empty() {
            return;
        }
        if let Some(open) = Open::new() {
            // SAFETY: the clipboard is open.
            unsafe { EmptyClipboard() };
            for (format, bytes) in &self.0 {
                open.write(*format, bytes);
            }
        }
    }
}

/// A number that changes with every change of the clipboard.
pub fn number() -> u32 {
    // SAFETY: no arguments.
    unsafe { GetClipboardSequenceNumber() }
}

/// The text on the clipboard; `None` when there is none, or another program is using it.
pub fn text() -> Option<String> {
    let bytes = Open::new()?.read(u32::from(CF_UNICODETEXT))?;
    let units: Vec<u16> = bytes.as_chunks::<2>().0.iter().map(|b| u16::from_le_bytes(*b)).take_while(|c| *c != 0).collect();
    Some(String::from_utf16_lossy(&units))
}

pub fn set_text(text: &str) -> bool {
    let bytes: Vec<u8> = text.encode_utf16().chain(std::iter::once(0)).flat_map(u16::to_le_bytes).collect();
    let Some(open) = Open::new() else { return false };
    // SAFETY: the clipboard is open.
    unsafe { EmptyClipboard() };
    open.write(u32::from(CF_UNICODETEXT), &bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Uses the real clipboard (and puts it back), so it is run by hand:
    /// `cargo test -p sigil -p sigil-overlay-win the_clipboard -- --ignored`.
    #[test]
    #[ignore]
    fn the_clipboard_comes_back_as_it_was() {
        let before = Kept::read();
        assert!(set_text("Item Class: Rings\r\n\u{e9}"));
        let number_then = number();
        assert_eq!(text().as_deref(), Some("Item Class: Rings\r\n\u{e9}"));
        assert_eq!(number(), number_then, "reading changes nothing");
        let mine = Kept::read();
        assert!(set_text("/hideout"));
        assert_ne!(number(), number_then);
        mine.put_back();
        assert_eq!(text().as_deref(), Some("Item Class: Rings\r\n\u{e9}"));
        // A picture alone: 1 × 1 pixel, as the clipboard keeps them.
        let mut dib = vec![0u8; 44];
        dib[0] = 40;
        (dib[4], dib[8], dib[12], dib[14]) = (1, 1, 1, 32);
        let picture = Kept(vec![(u32::from(CF_DIB), dib.clone())]);
        picture.put_back();
        assert_eq!(text(), None);
        let read = Kept::read();
        assert!(set_text("x"));
        read.put_back();
        assert!(Kept::read().0.iter().any(|(f, b)| *f == u32::from(CF_DIB) && b[..44] == dib[..]));
        before.put_back();
    }
}
