//! The only game-facing code in Sigil. It is deliberately tiny so it is easy to audit.
//!
//! What it does:
//! * finds the Path of Exile 2 window by its class/title and reads its position on screen;
//! * styles Sigil's own windows (always on top, not in Alt-Tab, optionally click-through);
//! * watches for the player's Alt+left click over the game (a passive mouse hook);
//! * on a player key press or Alt+click, sends exactly one Ctrl+C (the game copies the hovered item's text)
//!   or one chat command — one key press, one action.
//!
//! What it never does: read or write game memory, inject code, hook DirectX, read network
//! traffic, or send input on its own.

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
    pub bgra: Vec<u8>,
}

/// The pixel buffer of the last frame let go, kept for the next capture: a frame is 8 MB at
/// 1080p and one is taken about twice a second, so a fresh one each time means Windows
/// handing over (and zeroing) two thousand pages for every look at the game.
static SPARE: std::sync::Mutex<Vec<u8>> = std::sync::Mutex::new(Vec::new());

impl Drop for Frame {
    fn drop(&mut self) {
        if let Ok(mut spare) = SPARE.lock() {
            if self.bgra.capacity() > spare.capacity() {
                *spare = std::mem::take(&mut self.bgra);
            }
        }
    }
}

/// A buffer of `len` bytes for a capture, reusing the spare one. Its contents are whatever
/// the last frame held: the capture overwrites all of it.
fn frame_buffer(len: usize) -> Vec<u8> {
    let mut buf = SPARE.lock().map(|mut s| std::mem::take(&mut *s)).unwrap_or_default();
    buf.resize(len, 0);
    buf
}

/// Let go of the spare frame buffer (the game went to the background).
pub fn drop_spare_frame() {
    if let Ok(mut spare) = SPARE.lock() {
        *spare = Vec::new();
    }
}

/// A native window handle (`HWND` on Windows), as an integer so callers need no FFI types.
pub type RawHwnd = isize;

#[cfg(windows)]
mod imp {
    use super::{Frame, RawHwnd, Rect};
    use std::time::{Duration, Instant};
    use windows_sys::Win32::Foundation::{HWND, POINT, RECT};
    use windows_sys::Win32::Graphics::Gdi::ClientToScreen;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput, VIRTUAL_KEY, VK_CONTROL,
        VK_MENU, VK_RETURN,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        FindWindowW, GWL_EXSTYLE, GetClientRect, GetForegroundWindow, GetWindowLongPtrW, GetWindowTextW,
        HWND_TOPMOST, LWA_ALPHA, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetLayeredWindowAttributes,
        SetWindowLongPtrW, SetWindowPos, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
        WS_EX_TRANSPARENT,
    };

    const GAME_CLASS: &str = "POEWindowClass";
    const GAME_TITLE: &str = "Path of Exile 2";
    const VK_C: VIRTUAL_KEY = 0x43;
    const VK_V: VIRTUAL_KEY = 0x56;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn title(hwnd: HWND) -> String {
        let mut buf = [0u16; 256];
        // SAFETY: buffer and length match; hwnd may be stale, in which case 0 is returned.
        let len = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
        String::from_utf16_lossy(&buf[..len.max(0) as usize])
    }

    pub fn game_window() -> Option<RawHwnd> {
        let class = wide(GAME_CLASS);
        let name = wide(GAME_TITLE);
        // SAFETY: both strings are NUL-terminated UTF-16 and outlive the calls.
        let by_class = unsafe { FindWindowW(class.as_ptr(), std::ptr::null()) };
        if !by_class.is_null() && title(by_class).starts_with(GAME_TITLE) {
            return Some(by_class as RawHwnd);
        }
        let by_title = unsafe { FindWindowW(std::ptr::null(), name.as_ptr()) };
        (!by_title.is_null()).then_some(by_title as RawHwnd)
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> isize;
        fn SetProcessWorkingSetSize(process: isize, min: usize, max: usize) -> i32;
    }

    /// Hand the pages this process is not using back to Windows. Start-up touches far more
    /// than the idle app needs (the graphics driver, fonts, the icon set being read); what is
    /// needed again comes back on first use. For quiet moments only: never while the game is
    /// in front.
    pub fn trim_memory() {
        super::drop_spare_frame();
        // SAFETY: the pseudo-handle of this process; (MAX, MAX) asks for a trim, no limits.
        unsafe { SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX) };
    }

    pub fn is_game_foreground() -> bool {
        // SAFETY: no arguments.
        let fg = unsafe { GetForegroundWindow() };
        !fg.is_null() && game_window() == Some(fg as RawHwnd)
    }

    /// Display scale of the game window (1.0 = 96 DPI), to convert its physical pixels
    /// into the logical pixels GPUI uses.
    pub fn game_scale() -> f32 {
        let Some(hwnd) = game_window() else { return 1.0 };
        // SAFETY: a stale hwnd returns 0, handled below.
        let dpi = unsafe { windows_sys::Win32::UI::HiDpi::GetDpiForWindow(hwnd as HWND) };
        if dpi == 0 { 1.0 } else { dpi as f32 / 96.0 }
    }

    pub fn foreground_window() -> RawHwnd {
        // SAFETY: no arguments.
        unsafe { GetForegroundWindow() as RawHwnd }
    }

    /// The title of the window in front when it is one of this program's own, else `None`.
    pub fn own_foreground_title() -> Option<String> {
        use windows_sys::Win32::UI::WindowsAndMessaging::{GetWindowTextW, GetWindowThreadProcessId};
        // SAFETY: plain queries on a handle that may be stale (they then return 0); the
        // buffer is ours and its length is passed.
        unsafe {
            let fg = GetForegroundWindow();
            if fg.is_null() {
                return None;
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(fg, &mut pid);
            if pid != windows_sys::Win32::System::Threading::GetCurrentProcessId() {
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
        (unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut p) } != 0).then_some((p.x, p.y))
    }

    /// Hide one of Sigil's own windows without closing it (`raise_overlay` shows it again).
    /// Bring a window to the front with keyboard focus: one of Sigil's own (right after the
    /// player clicked it, so they can type in it) or the game (to hand the keyboard back).
    pub fn focus_window(hwnd: RawHwnd) {
        use windows_sys::Win32::UI::WindowsAndMessaging::SetForegroundWindow;
        // SAFETY: plain activation request; Windows refuses it unless the player's last input
        // went to this process, which is the case right after a click on our window.
        unsafe { SetForegroundWindow(hwnd as HWND) };
    }

    /// Ask one of Sigil's own windows to close, as its close button would.
    pub fn close_window(hwnd: RawHwnd) {
        use windows_sys::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_CLOSE};
        // SAFETY: a message posted to a window we own.
        unsafe { PostMessageW(hwnd as HWND, WM_CLOSE, 0, 0) };
    }

    /// Whether Escape is held, or was pressed since the last call (a tap can be shorter than
    /// the time between two calls). The key's state, as the system reports it.
    pub fn escape_down() -> bool {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_ESCAPE};
        // SAFETY: reads a key's state.
        unsafe { GetAsyncKeyState(VK_ESCAPE as i32) as u16 & 0x8001 != 0 }
    }

    pub fn hide_window(hwnd: RawHwnd) {
        use windows_sys::Win32::UI::WindowsAndMessaging::{SW_HIDE, ShowWindow};
        // SAFETY: visibility change on a window we own.
        unsafe { ShowWindow(hwnd as HWND, SW_HIDE) };
    }

    /// Move one of Sigil's own windows (physical pixels), keeping its size and z-order.
    pub fn move_window(hwnd: RawHwnd, x: i32, y: i32) {
        use windows_sys::Win32::UI::WindowsAndMessaging::SWP_NOZORDER;
        // SAFETY: position change on a window we own.
        unsafe { SetWindowPos(hwnd as HWND, std::ptr::null_mut(), x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE) };
    }

    /// Put a window's client area (where it draws) exactly at screen `(x, y)`. GPUI's frameless
    /// pop-ups keep an invisible frame at the bottom only and split it over top and bottom, so
    /// the drawing area lands a few pixels above where it was asked to be.
    pub fn place_client(hwnd: RawHwnd, x: i32, y: i32) {
        use windows_sys::Win32::Graphics::Gdi::ClientToScreen;
        use windows_sys::Win32::UI::WindowsAndMessaging::{GetWindowRect, SWP_NOZORDER};
        let hwnd = hwnd as HWND;
        let mut win = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        let mut origin = POINT { x: 0, y: 0 };
        // SAFETY: geometry queries and a position change on a window we own.
        unsafe {
            if GetWindowRect(hwnd, &mut win) == 0 || ClientToScreen(hwnd, &mut origin) == 0 {
                return;
            }
            let (dx, dy) = (x - origin.x, y - origin.y);
            if dx != 0 || dy != 0 {
                SetWindowPos(hwnd, std::ptr::null_mut(), win.left + dx, win.top + dy, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
            }
        }
    }

    /// Move one of Sigil's windows with the mouse until the left button is released (GPUI has
    /// no window dragging on Windows). Runs on its own short-lived thread, ~120 moves a second.
    pub fn drag_window(hwnd: RawHwnd) {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON};
        use windows_sys::Win32::UI::WindowsAndMessaging::{GetCursorPos, GetWindowRect};
        std::thread::spawn(move || {
            let (mut start, mut rect) = (POINT { x: 0, y: 0 }, RECT { left: 0, top: 0, right: 0, bottom: 0 });
            // SAFETY: valid out-pointers; a closed window makes the calls fail.
            if unsafe { GetCursorPos(&mut start) == 0 || GetWindowRect(hwnd as HWND, &mut rect) == 0 } {
                return;
            }
            let mut last = start;
            // SAFETY: plain state query.
            while unsafe { GetAsyncKeyState(VK_LBUTTON as i32) } as u16 & 0x8000 != 0 {
                let mut p = POINT { x: 0, y: 0 };
                // SAFETY: valid out-pointer.
                if unsafe { GetCursorPos(&mut p) } != 0 && (p.x != last.x || p.y != last.y) {
                    last = p;
                    let (x, y) = (rect.left + p.x - start.x, rect.top + p.y - start.y);
                    let (x, y) = game_rect().map_or((x, y), |g| super::keep_reachable(g, x, y, rect.right - rect.left));
                    move_window(hwnd, x, y);
                }
                std::thread::sleep(std::time::Duration::from_millis(8));
            }
            // Where it was dropped, for the next popup (see `take_drop`).
            let mut end = RECT { left: 0, top: 0, right: 0, bottom: 0 };
            // SAFETY: valid out-pointer; a closed window makes the call fail.
            if (last.x != start.x || last.y != start.y) && unsafe { GetWindowRect(hwnd as HWND, &mut end) } != 0 {
                if let Some(g) = game_rect() {
                    *DROPPED.lock().unwrap_or_else(|e| e.into_inner()) = Some((end.left - g.x, end.top - g.y));
                }
            }
        });
    }

    /// Where the player last dropped a dragged window, from the game's top-left corner
    /// (physical pixels). Read once.
    pub fn take_drop() -> Option<(i32, i32)> {
        DROPPED.lock().unwrap_or_else(|e| e.into_inner()).take()
    }

    /// A place for a window of this width from which it can still be dragged: its top edge
    /// (where the header is) and a good part of its width stay inside the game window.


    /// Follow the mouse while the left button is held (after a press on a resize edge):
    /// `on_move(dx, dy)` gets the distance from the press in physical pixels, `on_end` runs
    /// on release. Runs on its own short-lived thread.
    pub fn track_drag(on_move: impl Fn(i32, i32) + Send + 'static, on_end: impl FnOnce() + Send + 'static) {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON};
        use windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos;
        std::thread::spawn(move || {
            let mut start = POINT { x: 0, y: 0 };
            // SAFETY: valid out-pointer.
            if unsafe { GetCursorPos(&mut start) } == 0 {
                on_end();
                return;
            }
            let mut last = start;
            // SAFETY: plain state query.
            while unsafe { GetAsyncKeyState(VK_LBUTTON as i32) } as u16 & 0x8000 != 0 {
                let mut p = POINT { x: 0, y: 0 };
                // SAFETY: valid out-pointer.
                if unsafe { GetCursorPos(&mut p) } != 0 && (p.x != last.x || p.y != last.y) {
                    last = p;
                    on_move(p.x - start.x, p.y - start.y);
                }
                std::thread::sleep(std::time::Duration::from_millis(12));
            }
            on_end();
        });
    }

    static DROPPED: std::sync::Mutex<Option<(i32, i32)>> = std::sync::Mutex::new(None);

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

    /// Always on top, hidden from Alt-Tab, never steals focus from the game.
    /// With `click_through`, mouse input passes to the window underneath (the game).
    pub fn style_overlay(hwnd: RawHwnd, click_through: bool) {
        let hwnd = hwnd as HWND;
        // SAFETY: plain style manipulation on a window we own.
        unsafe {
            let mut ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
            ex |= WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST;
            if click_through {
                ex |= WS_EX_LAYERED | WS_EX_TRANSPARENT;
            } else {
                ex &= !WS_EX_TRANSPARENT;
            }
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex as isize);
            if ex & WS_EX_LAYERED != 0 {
                // A layered window must declare its opacity or it is not drawn at all.
                SetLayeredWindowAttributes(hwnd, 0, 255, LWA_ALPHA);
            }
            SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        }
    }

    /// Keep a window out of screen captures (Windows 10 2004+), so the overlay's own labels
    /// never end up in the pictures it recognises items from.
    pub fn exclude_from_capture(hwnd: RawHwnd) {
        use windows_sys::Win32::UI::WindowsAndMessaging::{SetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE};
        // SAFETY: display affinity of a window we own.
        unsafe {
            SetWindowDisplayAffinity(hwnd as HWND, WDA_EXCLUDEFROMCAPTURE);
        }
    }

    /// Show the window again above the game without taking focus.
    pub fn raise_overlay(hwnd: RawHwnd) {
        use windows_sys::Win32::UI::WindowsAndMessaging::{SW_SHOWNOACTIVATE, ShowWindow};
        let hwnd = hwnd as HWND;
        // SAFETY: z-order change on a window we own.
        unsafe {
            ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        }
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
        use windows_sys::Win32::UI::WindowsAndMessaging::{GetWindowThreadProcessId, SetForegroundWindow};
        let Some(game) = game_window() else { return false };
        // SAFETY: plain query.
        let own = unsafe { windows_sys::Win32::System::Threading::GetCurrentProcessId() };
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
                // SAFETY: a refused request is reported by the loop running out.
                unsafe { SetForegroundWindow(game as HWND) };
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }

    /// Ask the game to copy the hovered item (Ctrl+C, or Ctrl+Alt+C for the advanced text)
    /// and return the text. The player's previous clipboard is restored afterwards.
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
        let mut clipboard = arboard::Clipboard::new().ok()?;
        let previous = clipboard.get_text().ok();
        clipboard.clear().ok();
        let modifiers: &[VIRTUAL_KEY] = if advanced { &[VK_CONTROL, VK_MENU] } else { &[VK_CONTROL] };

        let mut text = None;
        'ask: for _ in 0..tries {
            send(&chord(modifiers, VK_C));
            let deadline = Instant::now() + Duration::from_millis(400);
            while Instant::now() < deadline {
                if let Ok(t) = clipboard.get_text() {
                    if t.starts_with("Item Class:") || t.contains("\nRarity:") {
                        text = Some(t);
                        break 'ask;
                    }
                }
                std::thread::sleep(Duration::from_millis(15));
            }
        }
        if let Some(prev) = previous {
            clipboard.set_text(prev).ok();
        }
        text
    }

    static ALT_CLICK: std::sync::OnceLock<Box<dyn Fn() + Send + Sync>> = std::sync::OnceLock::new();
    static SWALLOWED_DOWN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    static ALT_CLICK_ON: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

    /// Turn the Alt+click price check on or off without removing the hook.
    pub fn set_alt_click_enabled(on: bool) {
        ALT_CLICK_ON.store(on, std::sync::atomic::Ordering::Relaxed);
    }

    unsafe extern "system" fn mouse_hook(code: i32, wparam: usize, lparam: isize) -> isize {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
        use windows_sys::Win32::UI::WindowsAndMessaging::{CallNextHookEx, HC_ACTION, WM_LBUTTONDOWN, WM_LBUTTONUP};
        use std::sync::atomic::Ordering;
        if code == HC_ACTION as i32 {
            let msg = wparam as u32;
            // SAFETY: plain key-state query.
            let alt_down = unsafe { GetAsyncKeyState(VK_MENU as i32) } as u16 & 0x8000 != 0;
            if msg == WM_LBUTTONDOWN && alt_down && ALT_CLICK_ON.load(Ordering::Relaxed) && is_game_foreground() {
                SWALLOWED_DOWN.store(true, Ordering::Relaxed);
                if let Some(cb) = ALT_CLICK.get() {
                    cb();
                }
                return 1; // the game doesn't get this click, so the item is not picked up
            }
            if msg == WM_LBUTTONUP && SWALLOWED_DOWN.swap(false, Ordering::Relaxed) {
                return 1; // matching release of the click we kept from the game
            }
        }
        // SAFETY: forwarding the event unchanged, as the hook contract requires.
        unsafe { CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam) }
    }

    /// Call `on_click` whenever the player Alt+left-clicks while the game is in front.
    /// Only observes the mouse (a passive low-level hook); the click itself is kept from the
    /// game so the hovered item is not picked up. Runs its own thread; call once.
    pub fn watch_alt_click(on_click: impl Fn() + Send + Sync + 'static) {
        use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows_sys::Win32::UI::WindowsAndMessaging::{GetMessageW, MSG, SetWindowsHookExW, WH_MOUSE_LL};
        if ALT_CLICK.set(Box::new(on_click)).is_err() {
            return;
        }
        std::thread::Builder::new()
            .name("sigil-mouse".into())
            .spawn(|| unsafe {
                // SAFETY: the hook procedure is a valid `extern "system"` fn for this process;
                // the thread runs a message loop as low-level hooks require.
                let module = GetModuleHandleW(std::ptr::null());
                let hook = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_hook), module, 0);
                if hook.is_null() {
                    return;
                }
                let mut msg: MSG = std::mem::zeroed();
                while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {}
            })
            .ok();
    }

    static FOREGROUND: std::sync::OnceLock<Box<dyn Fn() + Send + Sync>> = std::sync::OnceLock::new();

    unsafe extern "system" fn foreground_event(
        _hook: windows_sys::Win32::UI::Accessibility::HWINEVENTHOOK,
        _event: u32,
        _hwnd: HWND,
        _object: i32,
        _child: i32,
        _thread: u32,
        _time: u32,
    ) {
        if let Some(cb) = FOREGROUND.get() {
            cb();
        }
    }

    /// Call `on_change` whenever another window comes to the front (alt-tab, the game being
    /// minimised or restored, ...). Passive: Windows reports the change through an
    /// out-of-context WinEvent hook, so nothing is loaded into any other process and no
    /// polling is needed. Runs its own thread; call once.
    pub fn watch_foreground(on_change: impl Fn() + Send + Sync + 'static) {
        use windows_sys::Win32::UI::Accessibility::SetWinEventHook;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_MINIMIZEEND, EVENT_SYSTEM_MINIMIZESTART, GetMessageW, MSG,
            WINEVENT_OUTOFCONTEXT,
        };
        if FOREGROUND.set(Box::new(on_change)).is_err() {
            return;
        }
        std::thread::Builder::new()
            .name("sigil-foreground".into())
            .spawn(|| unsafe {
                // SAFETY: the callback is a valid `extern "system"` fn; out-of-context hooks are
                // delivered through this thread's message loop.
                let hook = |event| {
                    SetWinEventHook(event, event, std::ptr::null_mut(), Some(foreground_event), 0, 0, WINEVENT_OUTOFCONTEXT)
                };
                if hook(EVENT_SYSTEM_FOREGROUND).is_null() {
                    return;
                }
                // Minimising the game doesn't always move the foreground at once.
                hook(EVENT_SYSTEM_MINIMIZESTART);
                hook(EVENT_SYSTEM_MINIMIZEEND);
                let mut msg: MSG = std::mem::zeroed();
                while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {}
            })
            .ok();
    }

    /// Copy the game's client area from the screen (what the player sees), as BGRA pixels.
    /// Passive: the same pixels a screenshot would contain; nothing is read from the game.
    /// Read the game from its own window (Windows Graphics Capture) instead of the screen.
    /// Sigil's labels are then never in the picture, so they may be shown to screen sharing.
    pub fn set_window_capture(on: bool) {
        WINDOW_CAPTURE.store(on, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn window_capture_supported() -> bool {
        true
    }

    static WINDOW_CAPTURE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

    /// Show or hide a window of Sigil's in screen captures and screen sharing.
    /// Take away the thin frame line Windows 11 draws along the edge of a window: a
    /// see-through strip would show it over the game.
    pub fn no_frame(hwnd: RawHwnd) {
        use windows_sys::Win32::Graphics::Dwm::{DWMWA_BORDER_COLOR, DWMWA_COLOR_NONE, DwmSetWindowAttribute};
        let none: u32 = DWMWA_COLOR_NONE;
        // SAFETY: a 4-byte attribute read from a live local, on a window we own.
        unsafe { DwmSetWindowAttribute(hwnd as HWND, DWMWA_BORDER_COLOR as u32, (&raw const none).cast(), 4) };
    }

    /// Sigil's entry on the taskbar: a window that stays minimised and draws nothing. With
    /// only click-through overlays the app would have no button there and Task Manager
    /// would list it among the background processes. Opening the entry calls `on_open`
    /// (the window itself stays minimised); closing it calls `on_close`. Call once, from
    /// the thread that runs the message loop.
    pub fn taskbar_entry(on_open: impl Fn() + Send + Sync + 'static, on_close: impl Fn() + Send + Sync + 'static) {
        use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            CW_USEDEFAULT, CreateWindowExW, DefWindowProcW, LoadIconW, RegisterClassW, SC_MAXIMIZE, SC_RESTORE, SW_SHOWMINNOACTIVE, ShowWindow,
            WM_CLOSE, WM_QUERYOPEN, WM_SYSCOMMAND, WNDCLASSW, WS_OVERLAPPEDWINDOW,
        };
        type Call = Box<dyn Fn() + Send + Sync>;
        static CALLS: std::sync::OnceLock<(Call, Call)> = std::sync::OnceLock::new();
        if CALLS.set((Box::new(on_open), Box::new(on_close))).is_err() {
            return;
        }
        unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wparam: usize, lparam: isize) -> isize {
            let calls = CALLS.get();
            match msg {
                // Asked to open (a click on the taskbar button, Alt+Tab): stay minimised.
                WM_QUERYOPEN => {
                    if let Some((open, _)) = calls {
                        open();
                    }
                    0
                }
                WM_SYSCOMMAND if matches!((wparam & 0xFFF0) as u32, SC_RESTORE | SC_MAXIMIZE) => {
                    if let Some((open, _)) = calls {
                        open();
                    }
                    0
                }
                WM_CLOSE => {
                    if let Some((_, close)) = calls {
                        close();
                    }
                    0
                }
                // SAFETY: the default handling of a message for our own window.
                _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
            }
        }
        let wide = |s: &str| s.encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>();
        let (class, title) = (wide("SigilTaskbarEntry"), wide("Sigil POE2 Overlay"));
        // SAFETY: a window class and a window of our own, made on the calling thread; the
        // strings outlive the calls; icon resource 1 is the exe's own (a null icon is fine).
        unsafe {
            let module = GetModuleHandleW(std::ptr::null());
            let mut wc: WNDCLASSW = std::mem::zeroed();
            wc.lpfnWndProc = Some(proc);
            wc.hInstance = module;
            wc.lpszClassName = class.as_ptr();
            wc.hIcon = LoadIconW(module, 1 as *const u16);
            if RegisterClassW(&wc) == 0 {
                return;
            }
            let hwnd = CreateWindowExW(
                0,
                class.as_ptr(),
                title.as_ptr(),
                WS_OVERLAPPEDWINDOW,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                320,
                200,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                module,
                std::ptr::null(),
            );
            if !hwnd.is_null() {
                TASKBAR_ENTRY.store(hwnd as isize, std::sync::atomic::Ordering::Relaxed);
                ShowWindow(hwnd, SW_SHOWMINNOACTIVE);
            }
        }
    }

    /// The window behind the taskbar button, 0 until it is made.
    static TASKBAR_ENTRY: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

    /// Show or hide the taskbar button. While the settings window is open it has a button of
    /// its own, and a second, empty one beside it would only confuse.
    pub fn taskbar_entry_visible(visible: bool) {
        use windows_sys::Win32::UI::WindowsAndMessaging::{SW_HIDE, SW_SHOWMINNOACTIVE, ShowWindow};
        let hwnd = TASKBAR_ENTRY.load(std::sync::atomic::Ordering::Relaxed);
        if hwnd != 0 {
            // SAFETY: our own window, made once and never destroyed.
            unsafe { ShowWindow(hwnd as HWND, if visible { SW_SHOWMINNOACTIVE } else { SW_HIDE }) };
        }
    }

    /// Cut a window down to its client area: whatever Windows draws around it (the frame
    /// line along the top, shown while the mouse is on the window) is then not drawn at all.
    /// The cut is generous to the right and below, so it holds when the window is resized.
    pub fn clip_to_client(hwnd: RawHwnd) {
        use windows_sys::Win32::Graphics::Gdi::{ClientToScreen, CreateRectRgn, SetWindowRgn};
        use windows_sys::Win32::UI::WindowsAndMessaging::GetWindowRect;
        let hwnd = hwnd as HWND;
        let mut outer = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        let mut origin = POINT { x: 0, y: 0 };
        // SAFETY: valid out-pointers on a window we own; the region is handed to the
        // system, which frees it.
        unsafe {
            if GetWindowRect(hwnd, &mut outer) == 0 || ClientToScreen(hwnd, &mut origin) == 0 {
                return;
            }
            let (left, top) = (origin.x - outer.left, origin.y - outer.top);
            let region = CreateRectRgn(left, top, left + 16_000, top + 16_000);
            SetWindowRgn(hwnd, region, 1);
        }
    }

    pub fn set_capture_excluded(hwnd: RawHwnd, excluded: bool) {
        use windows_sys::Win32::UI::WindowsAndMessaging::{SetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE, WDA_NONE};
        // SAFETY: display affinity of a window we own.
        unsafe { SetWindowDisplayAffinity(hwnd as HWND, if excluded { WDA_EXCLUDEFROMCAPTURE } else { WDA_NONE }) };
    }

    /// The game's picture: from its own window when window capture is on (never falls back
    /// to the screen then, which would contain Sigil's visible labels), else from the screen.
    pub fn capture_game() -> Option<Frame> {
        if WINDOW_CAPTURE.load(std::sync::atomic::Ordering::Relaxed) {
            return capture(true);
        }
        capture(false)
    }

    /// Copy the game's client area: from the game window itself (`PrintWindow` with full
    /// content, which the compositor renders without any window above it, ~15 ms, no GPU
    /// device of our own) or from the screen (`BitBlt`, everything shown there).
    fn capture(from_window: bool) -> Option<Frame> {
        use windows_sys::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};
        const PW_CLIENTONLY: PRINT_WINDOW_FLAGS = 1;
        const PW_RENDERFULLCONTENT: PRINT_WINDOW_FLAGS = 2;
        let hwnd = game_window()? as HWND;
        use windows_sys::Win32::Graphics::Gdi::{
            BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DIB_RGB_COLORS,
            DeleteDC, DeleteObject, GetDC, GetDIBits, ReleaseDC, SRCCOPY, SelectObject,
        };
        let r = game_rect()?;
        if r.width <= 0 || r.height <= 0 {
            return None;
        }
        // SAFETY: standard GDI capture; every handle created here is released below.
        unsafe {
            let screen = GetDC(std::ptr::null_mut());
            let mem = CreateCompatibleDC(screen);
            let bmp = CreateCompatibleBitmap(screen, r.width, r.height);
            let old = SelectObject(mem, bmp);
            let ok = if from_window {
                PrintWindow(hwnd, mem, PW_CLIENTONLY | PW_RENDERFULLCONTENT) != 0
            } else {
                BitBlt(mem, 0, 0, r.width, r.height, screen, r.x, r.y, SRCCOPY) != 0
            };
            let mut info: BITMAPINFO = std::mem::zeroed();
            info.bmiHeader = BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: r.width,
                biHeight: -r.height, // top-down rows
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..std::mem::zeroed()
            };
            let mut pixels = super::frame_buffer((r.width * r.height * 4) as usize);
            let rows = if ok {
                GetDIBits(mem, bmp, 0, r.height as u32, pixels.as_mut_ptr().cast(), &mut info, DIB_RGB_COLORS)
            } else {
                0
            };
            SelectObject(mem, old);
            DeleteObject(bmp);
            DeleteDC(mem);
            ReleaseDC(std::ptr::null_mut(), screen);
            (rows == r.height).then(|| Frame { width: r.width as u32, height: r.height as u32, bgra: pixels })
        }
    }

    /// Type one chat command (e.g. `/hideout`) and send it: Enter, paste, Enter.
    /// Bound to a single hotkey, this is one key press → one server action.
    pub fn chat_command(command: &str) -> bool {
        if !is_game_foreground() {
            return false;
        }
        let Ok(mut clipboard) = arboard::Clipboard::new() else { return false };
        let previous = clipboard.get_text().ok();
        if clipboard.set_text(command.to_owned()).is_err() {
            return false;
        }
        let mut inputs = chord(&[], VK_RETURN);
        inputs.extend(chord(&[VK_CONTROL], VK_V));
        inputs.extend(chord(&[], VK_RETURN));
        send(&inputs);
        std::thread::sleep(Duration::from_millis(60));
        if let Some(prev) = previous {
            clipboard.set_text(prev).ok();
        }
        true
    }
}

#[cfg(not(windows))]
mod imp {
    //! Non-Windows stubs so the workspace builds (and the server/tests run) everywhere.
    use super::{RawHwnd, Rect};
    pub fn game_window() -> Option<RawHwnd> { None }
    pub fn is_game_foreground() -> bool { false }
    pub fn trim_memory() {}
    /// Display scale of the game window (1.0 = 96 DPI), to convert its physical pixels
    /// into the logical pixels GPUI uses.
    pub fn game_scale() -> f32 {
        let Some(hwnd) = game_window() else { return 1.0 };
        // SAFETY: a stale hwnd returns 0, handled below.
        let dpi = unsafe { windows_sys::Win32::UI::HiDpi::GetDpiForWindow(hwnd as HWND) };
        if dpi == 0 { 1.0 } else { dpi as f32 / 96.0 }
    }

    pub fn foreground_window() -> RawHwnd { 0 }
    pub fn own_foreground_title() -> Option<String> { None }
    pub fn game_scale() -> f32 { 1.0 }
    pub fn game_rect() -> Option<Rect> { None }
    pub fn cursor_pos() -> Option<(i32, i32)> { None }
    pub fn move_window(_: RawHwnd, _: i32, _: i32) {}
    pub fn place_client(_: RawHwnd, _: i32, _: i32) {}
    pub fn drag_window(_: RawHwnd) {}
    pub fn take_drop() -> Option<(i32, i32)> { None }
    pub fn track_drag(_: impl Fn(i32, i32) + Send + 'static, on_end: impl FnOnce() + Send + 'static) { on_end() }
    pub fn hide_window(_: RawHwnd) {}
    pub fn close_window(_: RawHwnd) {}
    pub fn escape_down() -> bool { false }
    pub fn focus_window(_: RawHwnd) {}
    pub fn style_overlay(_: RawHwnd, _: bool) {}
    pub fn raise_overlay(_: RawHwnd) {}
    pub fn exclude_from_capture(_: RawHwnd) {}
    pub fn copy_hovered_item(_: bool) -> Option<String> { None }
    pub fn watch_alt_click(_: impl Fn() + Send + Sync + 'static) {}
    pub fn watch_foreground(_: impl Fn() + Send + Sync + 'static) {}
    pub fn set_alt_click_enabled(_: bool) {}
    pub fn capture_game() -> Option<super::Frame> { None }
    pub fn set_window_capture(_: bool) {}
    pub fn window_capture_supported() -> bool { false }
    pub fn set_capture_excluded(_: RawHwnd, _: bool) {}
    pub fn no_frame(_: RawHwnd) {}
    pub fn taskbar_entry(_: impl Fn() + Send + Sync + 'static, _: impl Fn() + Send + Sync + 'static) {}
    pub fn taskbar_entry_visible(_: bool) {}
    pub fn clip_to_client(_: RawHwnd) {}
    pub fn game_rect_of(_: RawHwnd) -> Option<Rect> { None }
    pub fn chat_command(_: &str) -> bool { false }
}

pub use imp::*;

/// A place for a window of this width from which it can still be dragged: its top edge
/// (where the header is) and a good part of its width stay inside the game window `g`.
pub fn keep_reachable(g: Rect, x: i32, y: i32, width: i32) -> (i32, i32) {
    let (grip, header) = (120.min(width), 48);
    let left = g.x - (width - grip);
    (x.clamp(left, (g.x + g.width - grip).max(left)), y.clamp(g.y, (g.y + g.height - header).max(g.y)))
}

pub mod ocr;

