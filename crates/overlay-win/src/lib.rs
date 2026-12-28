//! The only game-facing code in Sigil. It is deliberately small so it is easy to audit.
//!
//! What it does:
//! * finds the Path of Exile 2 window by its class and title and reads its position on screen;
//! * takes a picture of it, the same pixels a screenshot would contain;
//! * shows Sigil's own windows over it (always on top, not in Alt-Tab, optionally click-through);
//! * notices which program is in front, the player's shortcuts, and Alt+left click over the
//!   game (a passive mouse hook, there only while Alt is held);
//! * on a player key press or Alt+click, sends exactly one Ctrl+C (the game copies the hovered item's text)
//!   or one chat command: one key press, one action.
//!
//! What it never does: read or write game memory, inject code, hook DirectX, read network
//! traffic, or send input on its own.

#[cfg(windows)]
mod clipboard;
#[cfg(target_os = "linux")]
mod x11;
pub mod dib;
#[cfg(windows)]
mod input;
pub mod keys;
pub mod ocr;
pub mod surface;
pub mod text;

#[cfg(windows)]
use dib::Dib;
#[cfg(windows)]
pub use input::{Input, set_alt_click_enabled, watch_input};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

/// A captured image of the game's client area, 4 bytes per pixel (blue, green, red, unused).
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub bgra: Pixels,
}

/// The bytes of a [`Frame`]: the memory the system drew the capture into, read where it is, or a
/// list (a saved picture).
pub enum Pixels {
    #[cfg(windows)]
    Captured(Dib),
    #[cfg(target_os = "linux")]
    Shared(x11::shm::Shared),
    List(Vec<u8>),
}

impl std::ops::Deref for Pixels {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        match self {
            #[cfg(windows)]
            Pixels::Captured(dib) => dib.bytes(),
            #[cfg(target_os = "linux")]
            Pixels::Shared(shared) => shared.bytes(),
            Pixels::List(list) => list,
        }
    }
}

impl From<Vec<u8>> for Pixels {
    fn from(list: Vec<u8>) -> Self {
        Pixels::List(list)
    }
}

/// The memory of the last capture let go, kept for the next one: a picture is 8 MB at 1080p
/// and one is taken about twice a second.
#[cfg(windows)]
static SPARE: std::sync::Mutex<Option<Dib>> = std::sync::Mutex::new(None);

impl Drop for Frame {
    fn drop(&mut self) {
        match std::mem::replace(&mut self.bgra, Pixels::List(Vec::new())) {
            #[cfg(windows)]
            Pixels::Captured(dib) => *SPARE.lock().unwrap_or_else(|e| e.into_inner()) = Some(dib),
            #[cfg(target_os = "linux")]
            Pixels::Shared(shared) => shared.give_back(),
            Pixels::List(_) => {}
        }
    }
}

/// Memory for a capture of this size. What it holds is overwritten whole.
#[cfg(windows)]
fn memory_for(width: u32, height: u32) -> Option<Dib> {
    let spare = SPARE.lock().unwrap_or_else(|e| e.into_inner()).take();
    spare.filter(|dib| (dib.width(), dib.height()) == (width, height)).or_else(|| Dib::new(width, height))
}

/// Let go of the memory kept for the next capture (the game went to the background).
fn drop_spare_frame() {
    #[cfg(windows)]
    {
        *SPARE.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
    #[cfg(target_os = "linux")]
    x11::shm::drop_spare();
}

/// A native window handle (`HWND` on Windows, the window's id on X11), as an integer so callers need no FFI types.
pub type RawHwnd = isize;

#[cfg(windows)]
mod imp {
    use super::clipboard::{self, Kept};
    use super::{Frame, Pixels, RawHwnd, Rect};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};
    use windows_sys::Win32::Foundation::{HWND, POINT, RECT};
    use windows_sys::Win32::Graphics::Gdi::{BitBlt, ClientToScreen, GetDC, ReleaseDC, SRCCOPY};
    use windows_sys::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetCurrentProcessId, SetProcessWorkingSetSize};
    use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput, VIRTUAL_KEY, VK_CONTROL, VK_ESCAPE, VK_LBUTTON,
        VK_LWIN, VK_MENU, VK_RBUTTON, VK_RETURN, VK_RWIN, VK_SHIFT,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        FindWindowExW, GWL_EXSTYLE, GetClassNameW, GetClientRect, GetCursorPos, GetForegroundWindow, GetSystemMetrics, GetWindowLongPtrW, GetWindowRect,
        GetWindowTextW, GetWindowThreadProcessId, HWND_TOPMOST, PostMessageW, SM_SWAPBUTTON, SW_HIDE, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE,
        SWP_NOSIZE, SWP_NOZORDER, SetForegroundWindow, SetWindowDisplayAffinity, SetWindowLongPtrW, SetWindowPos, ShowWindow, WDA_EXCLUDEFROMCAPTURE,
        WDA_NONE, WM_CLOSE, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT,
    };
    use windows_sys::core::w;

    const GAME_CLASS: &str = "POEWindowClass";
    const GAME_TITLE: &str = "Path of Exile 2";
    const VK_C: VIRTUAL_KEY = 0x43;
    const VK_V: VIRTUAL_KEY = 0x56;

    /// Whether a window is the game's. The first Path of Exile has windows of the same class,
    /// and a folder of files may have the same title: both have to fit.
    pub(crate) fn is_game(hwnd: RawHwnd) -> bool {
        let mut text = [0u16; 64];
        let starts_with = |text: &[u16], start: &str| {
            let mut units = text.iter().copied();
            start.encode_utf16().all(|c| units.next() == Some(c))
        };
        // SAFETY: the buffer and its length match; for a stale or null window 0 is returned.
        let class = unsafe { GetClassNameW(hwnd as HWND, text.as_mut_ptr(), text.len() as i32) }.max(0) as usize;
        if class != GAME_CLASS.len() || !starts_with(&text[..class], GAME_CLASS) {
            return false;
        }
        // SAFETY: as above.
        let title = unsafe { GetWindowTextW(hwnd as HWND, text.as_mut_ptr(), text.len() as i32) }.max(0) as usize;
        starts_with(&text[..title], GAME_TITLE)
    }

    /// The game's window: the one in front if it runs twice, else the first there is.
    pub fn game_window() -> Option<RawHwnd> {
        // SAFETY: no arguments.
        let front = unsafe { GetForegroundWindow() } as RawHwnd;
        if is_game(front) {
            return Some(front);
        }
        let mut last = std::ptr::null_mut();
        loop {
            // SAFETY: the class name is NUL-terminated; a window closed meanwhile ends the search.
            last = unsafe { FindWindowExW(std::ptr::null_mut(), last, w!("POEWindowClass"), std::ptr::null()) };
            if last.is_null() {
                return None;
            }
            if is_game(last as RawHwnd) {
                return Some(last as RawHwnd);
            }
        }
    }

    /// Hand the pages this process is not using back to Windows. Start-up touches far more
    /// than the idle app needs (the icon set being read, a popup's graphics driver); what is
    /// needed again comes back on first use. For quiet moments only: never while the game is
    /// in front.
    pub fn trim_memory() {
        super::drop_spare_frame();
        // SAFETY: the pseudo-handle of this process; (MAX, MAX) asks for a trim, no limits.
        unsafe { SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX) };
    }

    pub fn is_game_foreground() -> bool {
        // SAFETY: no arguments.
        is_game(unsafe { GetForegroundWindow() } as RawHwnd)
    }

    /// Display scale of the game window (1.0 = 96 DPI), to convert its physical pixels
    /// into the logical pixels GPUI uses.
    pub fn game_scale() -> f32 {
        let Some(hwnd) = game_window() else { return 1.0 };
        // SAFETY: a stale hwnd returns 0, handled below.
        let dpi = unsafe { GetDpiForWindow(hwnd as HWND) };
        if dpi == 0 { 1.0 } else { dpi as f32 / 96.0 }
    }

    pub fn foreground_window() -> RawHwnd {
        // SAFETY: no arguments.
        unsafe { GetForegroundWindow() as RawHwnd }
    }

    /// The title of the window in front when it is one of this program's own, else `None`.
    pub fn own_foreground_title() -> Option<String> {
        // SAFETY: plain queries on a handle that may be stale (they then return 0); the
        // buffer is ours and its length is passed.
        unsafe {
            let fg = GetForegroundWindow();
            if fg.is_null() {
                return None;
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(fg, &mut pid);
            if pid != GetCurrentProcessId() {
                return None;
            }
            let mut buf = [0u16; 128];
            let n = GetWindowTextW(fg, buf.as_mut_ptr(), buf.len() as i32).max(0) as usize;
            Some(String::from_utf16_lossy(&buf[..n]))
        }
    }

    /// Mouse position on screen, in physical pixels.
    pub fn cursor_pos() -> Option<(i32, i32)> {
        let mut p = POINT { x: 0, y: 0 };
        // SAFETY: valid out-pointer.
        (unsafe { GetCursorPos(&mut p) } != 0).then_some((p.x, p.y))
    }

    /// Bring a window to the front with keyboard focus: one of Sigil's own (right after the
    /// player clicked it, so they can type in it) or the game (to hand the keyboard back).
    pub fn focus_window(hwnd: RawHwnd) {
        // SAFETY: plain activation request; Windows refuses it unless the player's last input
        // went to this process, which is the case right after a click on our window.
        unsafe { SetForegroundWindow(hwnd as HWND) };
    }

    /// Ask one of Sigil's own windows to close, as its close button would.
    pub fn close_window(hwnd: RawHwnd) {
        // SAFETY: a message posted to a window we own.
        unsafe { PostMessageW(hwnd as HWND, WM_CLOSE, 0, 0) };
    }

    /// Whether Escape is held, or was pressed since the last call (a tap can be shorter than
    /// the time between two calls). The key's state, as the system reports it.
    pub fn escape_down() -> bool {
        // SAFETY: reads a key's state.
        unsafe { GetAsyncKeyState(VK_ESCAPE as i32) as u16 & 0x8001 != 0 }
    }

    /// Whether Alt is held right now.
    pub fn alt_down() -> bool {
        // SAFETY: reads a key's state.
        unsafe { GetAsyncKeyState(VK_MENU as i32) < 0 }
    }

    /// Hide one of Sigil's own windows without closing it (`raise_overlay` shows it again).
    pub fn hide_window(hwnd: RawHwnd) {
        // SAFETY: visibility change on a window we own.
        unsafe { ShowWindow(hwnd as HWND, SW_HIDE) };
    }

    /// Move one of Sigil's own windows (physical pixels), keeping its size and z-order.
    pub fn move_window(hwnd: RawHwnd, x: i32, y: i32) {
        // SAFETY: position change on a window we own.
        unsafe { SetWindowPos(hwnd as HWND, std::ptr::null_mut(), x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE) };
    }

    /// Follow the mouse while the button that was pressed is held: `on_move(dx, dy)` gets the
    /// distance from the press in physical pixels. True when it moved at all. Blocks.
    fn follow_mouse(every: Duration, mut on_move: impl FnMut(i32, i32)) -> bool {
        // SAFETY: a plain query. With the buttons swapped in Windows, the one that clicks is
        // the right one, and a key's state is that of the button itself.
        let button = if unsafe { GetSystemMetrics(SM_SWAPBUTTON) } != 0 { VK_RBUTTON } else { VK_LBUTTON };
        let Some(start) = cursor_pos() else { return false };
        let mut last = start;
        // SAFETY: plain state query.
        while unsafe { GetAsyncKeyState(button as i32) } < 0 {
            if let Some(p) = cursor_pos().filter(|p| *p != last) {
                last = p;
                on_move(p.0 - start.0, p.1 - start.1);
            }
            std::thread::sleep(every);
        }
        last != start
    }

    /// Move one of Sigil's windows with the mouse until the button is released (GPUI has no
    /// window dragging on Windows). Runs on its own short-lived thread, ~120 moves a second.
    /// `on_drop` gets where it was dropped, from the game's top-left corner (physical
    /// pixels), on that thread: only when it was moved and the game is there.
    pub fn drag_window(hwnd: RawHwnd, on_drop: impl FnOnce((i32, i32)) + Send + 'static) {
        std::thread::spawn(move || {
            let mut rect = RECT { left: 0, top: 0, right: 0, bottom: 0 };
            // SAFETY: valid out-pointer; a closed window makes the call fail.
            if unsafe { GetWindowRect(hwnd as HWND, &mut rect) } == 0 {
                return;
            }
            let moved = follow_mouse(Duration::from_millis(8), |dx, dy| {
                let (x, y) = (rect.left + dx, rect.top + dy);
                let (x, y) = game_rect().map_or((x, y), |g| super::keep_reachable(g, x, y, rect.right - rect.left));
                move_window(hwnd, x, y);
            });
            let mut end = RECT { left: 0, top: 0, right: 0, bottom: 0 };
            // SAFETY: as above.
            if moved
                && unsafe { GetWindowRect(hwnd as HWND, &mut end) } != 0
                && let Some(g) = game_rect()
            {
                on_drop((end.left - g.x, end.top - g.y));
            }
        });
    }

    /// Follow the mouse while the button is held (after a press on a resize edge):
    /// `on_move(dx, dy)` gets the distance from the press in physical pixels, `on_end` runs
    /// on release. Runs on its own short-lived thread.
    pub fn track_drag(on_move: impl Fn(i32, i32) + Send + 'static, on_end: impl FnOnce() + Send + 'static) {
        std::thread::spawn(move || {
            follow_mouse(Duration::from_millis(12), on_move);
            on_end();
        });
    }

    pub fn game_rect() -> Option<Rect> {
        game_rect_of(game_window()?)
    }

    /// Screen position and size of a window's client area.
    pub fn game_rect_of(hwnd: RawHwnd) -> Option<Rect> {
        let hwnd = hwnd as HWND;
        let mut rect = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        let mut origin = POINT { x: 0, y: 0 };
        // SAFETY: valid out-pointers; a stale hwnd makes the calls fail and return 0.
        unsafe {
            if GetClientRect(hwnd, &mut rect) == 0 || ClientToScreen(hwnd, &mut origin) == 0 {
                return None;
            }
        }
        Some(Rect { x: origin.x, y: origin.y, width: rect.right - rect.left, height: rect.bottom - rect.top })
    }

    /// Always on top, hidden from Alt-Tab, never takes the focus from the game. It does take
    /// clicks.
    pub fn style_overlay(hwnd: RawHwnd) {
        let hwnd = hwnd as HWND;
        // SAFETY: plain style manipulation on a window we own.
        unsafe {
            let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
            let ex = (ex | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST) & !WS_EX_TRANSPARENT;
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex as isize);
            SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        }
    }

    /// Show the window again above the game without taking focus.
    pub fn raise_overlay(hwnd: RawHwnd) {
        let hwnd = hwnd as HWND;
        // SAFETY: z-order change on a window we own.
        unsafe {
            ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        }
    }

    /// Keep one of Sigil's windows out of screen captures and screen sharing (Windows 10 2004
    /// and later), or let it be seen there.
    pub fn set_capture_excluded(hwnd: RawHwnd, excluded: bool) {
        // SAFETY: display affinity of a window we own.
        unsafe { SetWindowDisplayAffinity(hwnd as HWND, if excluded { WDA_EXCLUDEFROMCAPTURE } else { WDA_NONE }) };
    }

    fn key(vk: VIRTUAL_KEY, up: bool) -> INPUT {
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT { wVk: vk, wScan: 0, dwFlags: if up { KEYEVENTF_KEYUP } else { 0 }, time: 0, dwExtraInfo: 0 },
            },
        }
    }

    fn send(inputs: &[INPUT]) {
        // SAFETY: slice pointer/length and struct size are consistent.
        unsafe { SendInput(inputs.len() as u32, inputs.as_ptr(), size_of::<INPUT>() as i32) };
    }

    fn chord(modifiers: &[VIRTUAL_KEY], vk: VIRTUAL_KEY) -> Vec<INPUT> {
        let mut v: Vec<INPUT> = modifiers.iter().map(|m| key(*m, false)).collect();
        v.push(key(vk, false));
        v.push(key(vk, true));
        v.extend(modifiers.iter().rev().map(|m| key(*m, true)));
        v
    }

    /// Wait until the game is in front, when Sigil's own window was (a field of it had the
    /// keyboard, or it was clicked): the game is asked to come forward once. While focus
    /// moves between windows Windows reports none in front, so that is waited out too.
    /// False when another program is in front, or the game did not come forward in time.
    fn game_in_front_after_sigil() -> bool {
        let Some(game) = game_window() else { return false };
        // SAFETY: plain query.
        let own = unsafe { GetCurrentProcessId() };
        let deadline = Instant::now() + Duration::from_millis(500);
        let mut asked = false;
        while Instant::now() < deadline {
            // SAFETY: plain queries; a stale or null window gives pid 0.
            let (fg, pid) = unsafe {
                let fg = GetForegroundWindow();
                let mut pid = 0u32;
                if !fg.is_null() {
                    GetWindowThreadProcessId(fg, &mut pid);
                }
                (fg, pid)
            };
            if fg as RawHwnd == game {
                // One frame for the game to notice the cursor again.
                std::thread::sleep(Duration::from_millis(60));
                return true;
            }
            if !fg.is_null() && pid != own {
                return false;
            }
            if pid == own && !asked {
                asked = true;
                focus_window(game);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }

    /// What the player had on the clipboard before a chat command took its place, and the
    /// clipboard's number with the command on it. The game pastes when it gets to it, so the
    /// player's content goes back a moment later.
    static LENT: Mutex<Option<(Kept, u32)>> = Mutex::new(None);

    /// Set aside what the player keeps on the clipboard. True with it when the clipboard holds
    /// a chat command of Sigil's right now, not theirs.
    fn borrow_clipboard() -> (Kept, bool) {
        let lent = LENT.lock().unwrap_or_else(|e| e.into_inner()).take();
        match lent {
            Some((kept, number)) if number == clipboard::number() => (kept, true),
            _ => (Kept::read(), false),
        }
    }

    /// Ask the game to copy the hovered item (Ctrl+C, or Ctrl+Alt+C for the advanced text)
    /// and return the text. What the player had on the clipboard is put back afterwards.
    pub fn copy_hovered_item(advanced: bool) -> Option<String> {
        let mut tries = 1;
        if !is_game_foreground() {
            // A click or a scroll in Sigil's own window leaves it in front, and the game
            // then ignores the copy. Hand the focus back to the game first; any other
            // program in front is left alone.
            if !game_in_front_after_sigil() {
                return None;
            }
            // Right after it gets the focus back the game can miss the first copy.
            tries = 2;
        }
        let (kept, not_theirs) = borrow_clipboard();
        let modifiers: &[VIRTUAL_KEY] = if advanced { &[VK_CONTROL, VK_MENU] } else { &[VK_CONTROL] };

        // The clipboard's number says when something new is on it, so what was there need not
        // be cleared first: when the game copies nothing, the player's content is untouched.
        let before = clipboard::number();
        let mut read = before;
        let mut text = None;
        'ask: for _ in 0..tries {
            send(&chord(modifiers, VK_C));
            let deadline = Instant::now() + Duration::from_millis(400);
            while Instant::now() < deadline {
                let number = clipboard::number();
                if number != read
                    && let Some(t) = clipboard::text()
                {
                    read = number;
                    if t.starts_with("Item Class:") || t.contains("\nRarity:") {
                        text = Some(t);
                        break 'ask;
                    }
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        // Also when what came was no item's text (a game in another language).
        if not_theirs || clipboard::number() != before {
            kept.put_back();
        }
        text
    }

    static WINDOW_CAPTURE: AtomicBool = AtomicBool::new(false);

    /// Read the game from its own window instead of the screen. Sigil's labels are then never
    /// in the picture, so they may be shown to screen sharing.
    pub fn set_window_capture(on: bool) {
        WINDOW_CAPTURE.store(on, Ordering::Relaxed);
    }

    pub fn window_capture_supported() -> bool {
        true
    }

    /// The game's picture. Passive: the same pixels a screenshot would contain; nothing is read
    /// from the game. With window capture on it comes from the game window itself (`PrintWindow`
    /// with full content, which the compositor renders without any window above it; no graphics
    /// device of our own), and never from the screen, which would contain Sigil's visible
    /// labels. Otherwise it is what the screen shows there.
    pub fn capture_game() -> Option<Frame> {
        const PW_CLIENTONLY: PRINT_WINDOW_FLAGS = 1;
        const PW_RENDERFULLCONTENT: PRINT_WINDOW_FLAGS = 2;
        let hwnd = game_window()?;
        let r = game_rect_of(hwnd)?;
        let (width, height) = (u32::try_from(r.width).ok()?, u32::try_from(r.height).ok()?);
        let mut dib = super::memory_for(width, height)?;
        // SAFETY: both draw into the context they are given, which holds a picture of this
        // size; the screen's context is released right after use.
        let drawn = dib.with_dc(|dc| unsafe {
            if WINDOW_CAPTURE.load(Ordering::Relaxed) {
                PrintWindow(hwnd as HWND, dc, PW_CLIENTONLY | PW_RENDERFULLCONTENT) != 0
            } else {
                let screen = GetDC(std::ptr::null_mut());
                let ok = BitBlt(dc, 0, 0, r.width, r.height, screen, r.x, r.y, SRCCOPY) != 0;
                ReleaseDC(std::ptr::null_mut(), screen);
                ok
            }
        });
        (drawn == Some(true)).then(|| Frame { width, height, bgra: Pixels::Captured(dib) })
    }

    /// Wait until the player has let go of the keys held for the shortcut. Held on, they would
    /// change the keys sent next (Alt+Enter switches the game to full screen).
    fn hands_off() -> bool {
        let deadline = Instant::now() + Duration::from_millis(1500);
        // SAFETY: plain state queries.
        while [VK_CONTROL, VK_MENU, VK_SHIFT, VK_LWIN, VK_RWIN].iter().any(|k| unsafe { GetAsyncKeyState(i32::from(*k)) } < 0) {
            if Instant::now() > deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        true
    }

    /// Type one chat command (e.g. `/hideout`) and send it: Enter, paste, Enter.
    /// Bound to a single hotkey, this is one key press → one server action.
    pub fn chat_command(command: &str) -> bool {
        if !is_game_foreground() || !hands_off() || !is_game_foreground() {
            return false;
        }
        let (kept, _) = borrow_clipboard();
        if !clipboard::set_text(command) {
            kept.put_back();
            return false;
        }
        let number = clipboard::number();
        *LENT.lock().unwrap_or_else(|e| e.into_inner()) = Some((kept, number));
        let mut inputs = chord(&[], VK_RETURN);
        inputs.extend(chord(&[VK_CONTROL], VK_V));
        inputs.extend(chord(&[], VK_RETURN));
        send(&inputs);
        // Put back too early, what the player had on the clipboard would be pasted into the
        // chat and sent. A slow frame takes well under a second.
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(1));
            let mut lent = LENT.lock().unwrap_or_else(|e| e.into_inner());
            // Not when another command took over, or something newer was copied since.
            if lent.as_ref().is_some_and(|(_, n)| *n == number)
                && let Some((kept, _)) = lent.take()
                && clipboard::number() == number
            {
                kept.put_back();
            }
        });
        true
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
mod imp {
    //! Stubs for other systems so the workspace builds (and the server/tests run) everywhere.
    use super::{RawHwnd, Rect};
    pub fn game_window() -> Option<RawHwnd> { None }
    pub fn is_game_foreground() -> bool { false }
    pub fn trim_memory() { super::drop_spare_frame() }
    pub fn game_scale() -> f32 { 1.0 }
    pub fn foreground_window() -> RawHwnd { 0 }
    pub fn own_foreground_title() -> Option<String> { None }
    pub fn game_rect() -> Option<Rect> { None }
    pub fn game_rect_of(_: RawHwnd) -> Option<Rect> { None }
    pub fn cursor_pos() -> Option<(i32, i32)> { None }
    pub fn move_window(_: RawHwnd, _: i32, _: i32) {}
    pub fn drag_window(_: RawHwnd, _: impl FnOnce((i32, i32)) + Send + 'static) {}
    pub fn track_drag(_: impl Fn(i32, i32) + Send + 'static, on_end: impl FnOnce() + Send + 'static) { on_end() }
    pub fn hide_window(_: RawHwnd) {}
    pub fn close_window(_: RawHwnd) {}
    pub fn escape_down() -> bool { false }
    pub fn alt_down() -> bool { false }
    pub fn focus_window(_: RawHwnd) {}
    pub fn style_overlay(_: RawHwnd) {}
    pub fn raise_overlay(_: RawHwnd) {}
    pub fn copy_hovered_item(_: bool) -> Option<String> { None }
    pub fn set_alt_click_enabled(_: bool) {}
    pub fn capture_game() -> Option<super::Frame> { None }
    pub fn set_window_capture(_: bool) {}
    pub fn window_capture_supported() -> bool { false }
    pub fn set_capture_excluded(_: RawHwnd, _: bool) {}
    pub fn chat_command(_: &str) -> bool { false }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Input {
        Front,
        AltClick,
    }
    pub fn watch_input(_: impl Fn(Input) + Send + Sync + 'static) {}
}

#[cfg(target_os = "linux")]
pub use x11::{
    Input, alt_down, capture_game, chat_command, close_window, copy_hovered_item, cursor_pos, drag_window, escape_down, focus_window,
    foreground_window, game_rect, game_rect_of, game_scale, game_window, hide_window, is_game_foreground, move_window, own_foreground_title,
    raise_overlay, set_alt_click_enabled, set_capture_excluded, set_window_capture, style_overlay, track_drag, trim_memory, watch_input,
    window_capture_supported,
};
#[cfg(not(target_os = "linux"))]
pub use imp::*;

/// A place for a window of this width from which it can still be dragged: its top edge
/// (where the header is) and a good part of its width stay inside the game window `g`.
pub fn keep_reachable(g: Rect, x: i32, y: i32, width: i32) -> (i32, i32) {
    let (grip, header) = (120.min(width), 48);
    let left = g.x - (width - grip);
    (x.clamp(left, (g.x + g.width - grip).max(left)), y.clamp(g.y, (g.y + g.height - header).max(g.y)))
}
