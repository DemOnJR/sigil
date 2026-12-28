//! One of Sigil's own windows over the game. The X server keeps its picture and draws it when
//! needed, so once shown it costs this program nothing until the picture changes.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use x11rb::connection::{Connection, RequestConnection};
use x11rb::protocol::shape;
use x11rb::protocol::xfixes::ConnectionExt as _;
use x11rb::protocol::xproto::*;
use x11rb::wrapper::ConnectionExt as _;

use super::{Display, display};
use crate::RawHwnd;
use crate::dib::Canvas;
use crate::surface::Mouse;

type OnMouse = Box<dyn Fn(Mouse) + Send + Sync>;

/// The surfaces that take the mouse. The thread that hears from the X server tells them.
static LISTENING: Mutex<Option<HashMap<Window, Arc<State>>>> = Mutex::new(None);

struct State {
    on_mouse: OnMouse,
    shown: AtomicBool,
}

/// The mouse did something on a window of ours.
pub fn tell(window: Window, what: Mouse) {
    let state = LISTENING.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|all| all.get(&window).cloned());
    if let Some(state) = state.filter(|s| s.shown.load(Ordering::Relaxed)) {
        (state.on_mouse)(what);
    }
}

pub struct Surface {
    display: &'static Display,
    window: Window,
    state: Option<Arc<State>>,
    shown: bool,
    /// Where it is and how big.
    at: Option<(i32, i32, u32, u32)>,
    hand: std::cell::Cell<bool>,
}

impl Surface {
    /// A hidden window. Without `on_mouse` every click goes through to the game.
    pub fn new(on_mouse: Option<OnMouse>) -> Option<Self> {
        let display = display()?;
        let (visual, colormap) = display.argb?;
        let conn = &display.conn;
        let window = conn.generate_id().ok()?;
        let events = if on_mouse.is_some() {
            EventMask::POINTER_MOTION | EventMask::BUTTON_PRESS | EventMask::ENTER_WINDOW | EventMask::LEAVE_WINDOW
        } else {
            EventMask::NO_EVENT
        };
        let look = CreateWindowAux::new().override_redirect(1).border_pixel(0).background_pixel(0).colormap(colormap).event_mask(events);
        conn.create_window(32, window, display.root, 0, 0, 1, 1, 0, WindowClass::INPUT_OUTPUT, visual, &look).ok()?.check().ok()?;
        let a = &display.atoms;
        conn.change_property8(PropMode::REPLACE, window, AtomEnum::WM_CLASS, AtomEnum::STRING, b"sigil\0sigil\0").ok()?;
        conn.change_property8(PropMode::REPLACE, window, a._NET_WM_NAME, a.UTF8_STRING, b"Sigil prices").ok()?;
        conn.change_property32(PropMode::REPLACE, window, a._NET_WM_PID, AtomEnum::CARDINAL, &[std::process::id()]).ok()?;
        conn.change_property32(PropMode::REPLACE, window, a._NET_WM_WINDOW_TYPE, AtomEnum::ATOM, &[a._NET_WM_WINDOW_TYPE_NOTIFICATION]).ok()?;
        if on_mouse.is_none() {
            // No part of it takes the mouse.
            let nothing = conn.generate_id().ok()?;
            conn.xfixes_create_region(nothing, &[]).ok()?;
            conn.xfixes_set_window_shape_region(window, shape::SK::INPUT, 0, 0, nothing).ok()?;
            conn.xfixes_destroy_region(nothing).ok()?;
        }
        conn.flush().ok()?;
        let state = on_mouse.map(|on_mouse| Arc::new(State { on_mouse, shown: AtomicBool::new(false) }));
        if let Some(state) = &state {
            LISTENING.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_default().insert(window, state.clone());
        }
        Some(Self { display, window, state, shown: false, at: None, hand: std::cell::Cell::new(false) })
    }

    /// Show `picture` with its top-left corner at screen `(x, y)`.
    pub fn show(&mut self, x: i32, y: i32, picture: &mut Canvas) -> bool {
        let (width, height) = (picture.width(), picture.height());
        if self.paint(picture).is_none() {
            return false;
        }
        let conn = &self.display.conn;
        let at = (x, y, width, height);
        if self.at.replace(at) != Some(at) {
            conn.configure_window(self.window, &ConfigureWindowAux::new().x(x).y(y).width(width).height(height)).ok();
        }
        conn.clear_area(false, self.window, 0, 0, 0, 0).ok();
        if !self.shown {
            conn.configure_window(self.window, &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE)).ok();
            conn.map_window(self.window).ok();
            self.set_shown(true);
        }
        conn.flush().is_ok()
    }

    /// Make the picture the window's background: the server then draws it by itself.
    fn paint(&self, picture: &Canvas) -> Option<()> {
        let conn = &self.display.conn;
        let (width, height) = (u16::try_from(picture.width()).ok()?, u16::try_from(picture.height()).ok()?);
        let (pixmap, gc) = (conn.generate_id().ok()?, conn.generate_id().ok()?);
        conn.create_pixmap(32, pixmap, self.window, width, height).ok()?;
        conn.create_gc(gc, pixmap, &CreateGCAux::new()).ok()?;
        // As many rows at a time as one request may have.
        let row = usize::from(width) * 4;
        let rows = ((conn.maximum_request_bytes().min(4 << 20) - 64) / row).max(1);
        for (i, part) in picture.bytes().chunks(rows * row).enumerate() {
            let (top, high) = ((i * rows) as i16, (part.len() / row) as u16);
            conn.put_image(ImageFormat::Z_PIXMAP, pixmap, gc, width, high, 0, top, 0, 32, part).ok()?;
        }
        conn.change_window_attributes(self.window, &ChangeWindowAttributesAux::new().background_pixmap(pixmap)).ok()?;
        // The window keeps the picture.
        conn.free_gc(gc).ok()?;
        conn.free_pixmap(pixmap).ok()?;
        Some(())
    }

    fn set_shown(&mut self, on: bool) {
        self.shown = on;
        if let Some(state) = &self.state {
            state.shown.store(on, Ordering::Relaxed);
        }
    }

    pub fn hide(&mut self) {
        if self.shown {
            self.set_shown(false);
            self.display.conn.unmap_window(self.window).ok();
            self.display.conn.flush().ok();
        }
    }

    pub fn shown(&self) -> bool {
        self.shown
    }

    pub fn raise(&self) {
        self.display.conn.configure_window(self.window, &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE)).ok();
        self.display.conn.flush().ok();
    }

    /// The hand cursor, or the arrow, while the mouse is on the window.
    pub fn set_pointer(&self, hand: bool) {
        if self.hand.replace(hand) == hand {
            return;
        }
        let conn = &self.display.conn;
        let named = || {
            let database = x11rb::resource_manager::new_from_default(conn).ok()?;
            let theme = x11rb::cursor::Handle::new(conn, 0, &database).ok()?.reply().ok()?;
            theme.load_cursor(conn, "hand2").ok()
        };
        let cursor = if hand { named().unwrap_or(0) } else { 0 };
        conn.change_window_attributes(self.window, &ChangeWindowAttributesAux::new().cursor(cursor)).ok();
        if cursor != 0 {
            conn.free_cursor(cursor).ok();
        }
        conn.flush().ok();
    }

    pub fn hwnd(&self) -> RawHwnd {
        self.window as RawHwnd
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        if let Some(all) = LISTENING.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            all.remove(&self.window);
        }
        self.display.conn.destroy_window(self.window).ok();
        self.display.conn.flush().ok();
    }
}
