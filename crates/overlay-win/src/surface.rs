//! One of Sigil's own windows over the game, drawn by the processor: a layered window that
//! shows a [`Canvas`] with how solid each pixel is. It costs no graphics memory and nothing
//! at all until its picture changes.

#[cfg(not(target_os = "linux"))]
use crate::RawHwnd;
#[cfg(not(target_os = "linux"))]
use crate::dib::Canvas;

/// What the mouse did on a surface, in the surface's own pixels.
pub enum Mouse {
    Move(i32, i32),
    Leave,
    /// The primary button went down.
    Down(i32, i32),
}

#[cfg(windows)]
mod imp {
    use super::{Canvas, Mouse, RawHwnd};
    use std::cell::Cell;
    use std::rc::Rc;
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM};
    use windows_sys::Win32::Graphics::Gdi::{AC_SRC_ALPHA, AC_SRC_OVER, BLENDFUNCTION};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::Controls::WM_MOUSELEAVE;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetCursorPos, GetWindowLongPtrW, HTCLIENT, HWND_TOPMOST, IDC_ARROW, IDC_HAND,
        KillTimer, LoadCursorW, MA_NOACTIVATE, RegisterClassExW, SW_HIDE, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetCursor,
        SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow, ULW_ALPHA, UpdateLayeredWindow, WM_CLOSE, WM_LBUTTONDOWN, WM_MOUSEACTIVATE,
        WM_MOUSEMOVE, WM_SETCURSOR, WM_TIMER, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT,
        WS_POPUP, WindowFromPoint,
    };

    const CLASS: &str = "SigilSurface";
    /// The timer that notices the mouse leaving, and how often it looks.
    const LEAVE_TIMER: usize = 1;
    const LEAVE_EVERY_MS: u32 = 250;

    /// What the window procedure needs; the window holds a pointer to it.
    struct State {
        on_mouse: Option<Box<dyn Fn(Mouse) + Send + Sync>>,
        /// Where the mouse was last seen on the window; `None` while it is elsewhere.
        at: Cell<Option<(i32, i32)>>,
        hand: Cell<bool>,
    }

    impl State {
        fn tell(&self, what: Mouse) {
            if let Some(on_mouse) = &self.on_mouse {
                on_mouse(what);
            }
        }

        fn set_cursor(&self) {
            // SAFETY: the system's own cursors, which are never freed.
            unsafe { SetCursor(LoadCursorW(std::ptr::null_mut(), if self.hand.get() { IDC_HAND } else { IDC_ARROW })) };
        }

        /// The mouse is off the window: stop looking and say so, once.
        fn left(&self, hwnd: HWND) {
            if self.at.take().is_some() {
                // SAFETY: a timer of our own window.
                unsafe { KillTimer(hwnd, LEAVE_TIMER) };
                self.tell(Mouse::Leave);
            }
        }
    }

    /// The client position a mouse message carries (signed, one half of the word each).
    fn point_of(lparam: LPARAM) -> (i32, i32) {
        (i32::from(lparam as u16 as i16), i32::from((lparam >> 16) as u16 as i16))
    }

    unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        // SAFETY: the user data of our class is 0 or the pointer of a live `Rc<State>`: the
        // surface owns it and clears the pointer before letting it go. Another count is taken,
        // so it stays alive until this call returns, whatever the callback does.
        let state = unsafe {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const State;
            (!ptr.is_null()).then(|| {
                Rc::increment_strong_count(ptr);
                Rc::from_raw(ptr)
            })
        };
        match msg {
            // A window tool closing it must not take the prices away for good.
            WM_CLOSE => return 0,
            WM_MOUSEACTIVATE => return MA_NOACTIVATE as LRESULT,
            _ => {}
        }
        if let Some(state) = state {
            match msg {
                WM_SETCURSOR if lparam as u32 & 0xffff == HTCLIENT => {
                    state.set_cursor();
                    return 1;
                }
                WM_MOUSEMOVE => {
                    let at = point_of(lparam);
                    let before = state.at.replace(Some(at));
                    if before.is_none() {
                        let mut track = TRACKMOUSEEVENT {
                            cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                            dwFlags: TME_LEAVE,
                            hwndTrack: hwnd,
                            dwHoverTime: 0,
                        };
                        // SAFETY: a filled-in request about our own window, and a timer on it.
                        unsafe {
                            TrackMouseEvent(&mut track);
                            SetTimer(hwnd, LEAVE_TIMER, LEAVE_EVERY_MS, None);
                        }
                    }
                    if before != Some(at) {
                        state.tell(Mouse::Move(at.0, at.1));
                    }
                    return 0;
                }
                WM_MOUSELEAVE => {
                    state.left(hwnd);
                    return 0;
                }
                // A window that never has the focus is not always told that the mouse left.
                WM_TIMER if wparam == LEAVE_TIMER => {
                    let mut p = POINT { x: 0, y: 0 };
                    // SAFETY: a valid out-pointer, and a plain query about a point.
                    let on_it = unsafe { GetCursorPos(&mut p) != 0 && WindowFromPoint(p) == hwnd };
                    if !on_it {
                        state.left(hwnd);
                    }
                    return 0;
                }
                WM_LBUTTONDOWN => {
                    let at = point_of(lparam);
                    state.tell(Mouse::Down(at.0, at.1));
                    return 0;
                }
                _ => {}
            }
        }
        // SAFETY: the default handling of a message for our own window.
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    fn class_name() -> Vec<u16> {
        CLASS.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// Register the window class, once per process.
    fn registered() -> bool {
        static DONE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *DONE.get_or_init(|| {
            let name = class_name();
            // SAFETY: a plain class description; Windows copies the name.
            unsafe {
                let mut class: WNDCLASSEXW = std::mem::zeroed();
                class.cbSize = size_of::<WNDCLASSEXW>() as u32;
                class.lpfnWndProc = Some(proc);
                class.hInstance = GetModuleHandleW(std::ptr::null());
                class.lpszClassName = name.as_ptr();
                RegisterClassExW(&class) != 0
            }
        })
    }

    /// A window over the game. It belongs to the thread that made it (the handle keeps it
    /// from being sent elsewhere), which has to run a message loop.
    pub struct Surface {
        hwnd: HWND,
        state: Rc<State>,
        shown: bool,
    }

    impl Surface {
        /// A hidden window. Without `on_mouse` every click goes through to the game; with it
        /// the window takes the mouse where its picture is not fully see-through.
        pub fn new(on_mouse: Option<Box<dyn Fn(Mouse) + Send + Sync>>) -> Option<Self> {
            if !registered() {
                return None;
            }
            let mut style = WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST;
            if on_mouse.is_none() {
                style |= WS_EX_TRANSPARENT;
            }
            let name = class_name();
            // SAFETY: a window of our own class; the name outlives the call.
            let hwnd = unsafe {
                CreateWindowExW(
                    style,
                    name.as_ptr(),
                    std::ptr::null(),
                    WS_POPUP,
                    0,
                    0,
                    0,
                    0,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    GetModuleHandleW(std::ptr::null()),
                    std::ptr::null(),
                )
            };
            if hwnd.is_null() {
                return None;
            }
            let state = Rc::new(State { on_mouse, at: Cell::new(None), hand: Cell::new(false) });
            // SAFETY: our own window; the pointer stays good until `drop` clears it.
            unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, Rc::as_ptr(&state) as isize) };
            Some(Self { hwnd, state, shown: false })
        }

        /// Show `picture` with its top-left corner at screen `(x, y)`. A hidden window becomes
        /// visible without being activated; a visible one keeps its place in the z-order.
        pub fn show(&mut self, x: i32, y: i32, picture: &mut Canvas) -> bool {
            let at = POINT { x, y };
            let size = SIZE { cx: picture.width() as i32, cy: picture.height() as i32 };
            let from = POINT { x: 0, y: 0 };
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            let hwnd = self.hwnd;
            let done = picture.dib().with_dc(|dc| {
                // SAFETY: our own layered window; every pointer is to a live local, and the
                // context holds the picture for as long as the call lasts.
                unsafe { UpdateLayeredWindow(hwnd, std::ptr::null_mut(), &at, &size, dc, &from, 0, &blend, ULW_ALPHA) != 0 }
            });
            if done != Some(true) {
                return false;
            }
            if !self.shown {
                // SAFETY: visibility of our own window.
                unsafe { ShowWindow(self.hwnd, SW_SHOWNOACTIVATE) };
                self.shown = true;
            }
            true
        }

        pub fn hide(&mut self) {
            if !self.shown {
                return;
            }
            self.shown = false;
            // Forgotten without a word: whoever hides the window knows the mouse is gone.
            self.state.at.set(None);
            // SAFETY: our own window and its timer.
            unsafe {
                KillTimer(self.hwnd, LEAVE_TIMER);
                ShowWindow(self.hwnd, SW_HIDE);
            }
        }

        pub fn shown(&self) -> bool {
            self.shown
        }

        /// To the top of the topmost windows, without activating it.
        pub fn raise(&self) {
            // SAFETY: z-order change of our own window.
            unsafe { SetWindowPos(self.hwnd, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE) };
        }

        /// The hand cursor, or the arrow, while the mouse is on the window.
        pub fn set_pointer(&self, hand: bool) {
            self.state.hand.set(hand);
            if self.state.at.get().is_some() {
                self.state.set_cursor();
            }
        }

        pub fn hwnd(&self) -> RawHwnd {
            self.hwnd as RawHwnd
        }
    }

    impl Drop for Surface {
        fn drop(&mut self) {
            // SAFETY: our own window. The pointer is cleared first, so no message sent while
            // it is destroyed reaches the callback; its timer goes with it.
            unsafe {
                SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
                DestroyWindow(self.hwnd);
            }
        }
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
mod imp {
    use super::{Canvas, Mouse, RawHwnd};

    /// There is no game to draw over here: no surface is ever made.
    pub struct Surface(std::marker::PhantomData<*const ()>);

    impl Surface {
        pub fn new(_: Option<Box<dyn Fn(Mouse) + Send + Sync>>) -> Option<Self> {
            None
        }

        pub fn show(&mut self, _: i32, _: i32, _: &mut Canvas) -> bool {
            false
        }

        pub fn hide(&mut self) {}

        pub fn shown(&self) -> bool {
            false
        }

        pub fn raise(&self) {}

        pub fn set_pointer(&self, _: bool) {}

        pub fn hwnd(&self) -> RawHwnd {
            0
        }
    }
}

#[cfg(target_os = "linux")]
pub use crate::x11::surface::Surface;
#[cfg(not(target_os = "linux"))]
pub use imp::Surface;

#[cfg(all(test, windows))]
mod tests {
    use super::Surface;
    use crate::dib::{Canvas, Dib};
    use windows_sys::Win32::Graphics::Gdi::{BitBlt, GetDC, ReleaseDC, SRCCOPY};

    /// A pixel near the top left corner of a capture of the screen, once Windows has drawn it.
    fn captured() -> [u8; 3] {
        std::thread::sleep(std::time::Duration::from_millis(150));
        let mut picture = Dib::new(8, 8).unwrap();
        // SAFETY: copies a corner of the screen into our own picture.
        picture.with_dc(|dc| unsafe {
            let screen = GetDC(std::ptr::null_mut());
            BitBlt(dc, 0, 0, 8, 8, screen, 0, 0, SRCCOPY);
            ReleaseDC(std::ptr::null_mut(), screen);
        });
        picture.bytes()[(4 * 8 + 4) * 4..][..3].try_into().unwrap()
    }

    /// Shows a few pixels in the corner of the screen for a moment, so it is run by hand:
    /// `cargo test -p sigil -p sigil-overlay-win captures -- --ignored`.
    #[test]
    #[ignore]
    fn a_surface_can_be_kept_out_of_captures() {
        let mut picture = Canvas::new(8, 8).unwrap();
        picture.fill(0, 0, 8, 8, 0x12c8f0, 255);
        let mut surface = Surface::new(None).unwrap();
        assert!(surface.show(0, 0, &mut picture));
        surface.raise();
        assert_eq!(captured(), [0xf0, 0xc8, 0x12], "a capture has it");
        crate::set_capture_excluded(surface.hwnd(), true);
        assert_ne!(captured(), [0xf0, 0xc8, 0x12], "and no longer does");
    }
}
