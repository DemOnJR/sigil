//! Memory shared with the X server, which writes the game's picture straight into it.

use std::fs::File;
use std::sync::Mutex;

use memmap2::MmapRaw;
use x11rb::connection::Connection;
use x11rb::protocol::shm::{ConnectionExt as _, Seg};
use x11rb::protocol::xproto::{ImageFormat, Window};

use super::{Display, display};

/// A picture in shared memory. The server writes into it only while `capture` waits for it.
pub struct Shared {
    seg: Seg,
    map: MmapRaw,
}

/// The memory of the last picture let go, kept for the next one.
static SPARE: Mutex<Option<Shared>> = Mutex::new(None);

impl Shared {
    fn new(d: &Display, len: usize) -> Option<Self> {
        let seg = d.conn.generate_id().ok()?;
        let made = d.conn.shm_create_segment(seg, u32::try_from(len).ok()?, false).ok()?.reply().ok()?;
        let map = MmapRaw::map_raw(&File::from(made.shm_fd)).ok()?;
        (map.len() >= len).then_some(Self { seg, map })
    }

    pub fn bytes(&self) -> &[u8] {
        // SAFETY: the mapping lives as long as `self`, and is written to only by a request of
        // `capture`, which holds it alone and has waited for the server's answer.
        unsafe { std::slice::from_raw_parts(self.map.as_ptr(), self.map.len()) }
    }

    /// Keep it for the next picture.
    pub fn give_back(self) {
        *SPARE.lock().unwrap_or_else(|e| e.into_inner()) = Some(self);
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        if let Some(d) = display() {
            d.conn.shm_detach(self.seg).ok();
            d.conn.flush().ok();
        }
    }
}

pub fn drop_spare() {
    let spare = SPARE.lock().unwrap_or_else(|e| e.into_inner()).take();
    drop(spare);
}

pub fn capture(d: &Display, window: Window, width: u16, height: u16) -> Option<Shared> {
    let len = usize::from(width) * usize::from(height) * 4;
    let spare = SPARE.lock().unwrap_or_else(|e| e.into_inner()).take();
    let shared = spare.filter(|s| s.map.len() == len).or_else(|| Shared::new(d, len))?;
    let asked = d.conn.shm_get_image(window, 0, 0, width, height, !0, ImageFormat::Z_PIXMAP.into(), shared.seg, 0).ok()?;
    let done = asked.reply().is_ok_and(|image| image.size as usize == len);
    if done {
        return Some(shared);
    }
    shared.give_back();
    None
}
