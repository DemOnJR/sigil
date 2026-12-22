//! What the player does outside of Sigil's windows: which program comes to the front, and
//! Alt+left click over the game. One thread waits for both; Windows wakes it.
//!
//! A mouse hook is asked about every single movement of the mouse, up to a thousand times a
//! second, before the game gets it. So it is there only while the player holds Alt with the
//! game in front, and never otherwise.

use std::cell::Cell;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST};
use windows_sys::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_MENU};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, CreateWindowExW, DefWindowProcW, DispatchMessageW, EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_MINIMIZEEND, EVENT_SYSTEM_MINIMIZESTART,
    GA_ROOT, GetAncestor, GetForegroundWindow, GetMessageW, HC_ACTION, HHOOK, HWND_MESSAGE, KillTimer, MSG, MSLLHOOKSTRUCT, PostMessageW,
    RegisterClassW, SetCoalescableTimer, SetTimer, SetWindowsHookExW, UnhookWindowsHookEx, WH_MOUSE_LL, WINEVENT_OUTOFCONTEXT, WM_APP, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_TIMER, WNDCLASSW, WindowFromPoint,
};

/// Something the player did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Input {
    /// Another window is in front now (or the game became the one in front).
    Front,
    /// Alt+left click over the game. The click itself is kept from the game.
    AltClick,
}

static ON_INPUT: OnceLock<Box<dyn Fn(Input) + Send + Sync>> = OnceLock::new();
/// The thread's window, to wake it with.
static WINDOW: AtomicIsize = AtomicIsize::new(0);
static ALT_CLICK: AtomicBool = AtomicBool::new(false);

/// The settings switched Alt+click on or off.
const SWITCHED: u32 = WM_APP + 1;

/// Timers of the thread's window.
const LOOK_AGAIN: usize = 1;
const LOOK_SOON: usize = 2;
const WATCH_ALT: usize = 3;

/// Windows reports every change of the window in front. Should one ever go missing, it is
/// noticed this much later.
const LOOK_AGAIN_EVERY: u32 = 10_000;
/// How soon to look again when no window at all is in front.
const SOON: u32 = 60;
/// How often to see whether Alt is held, while the game is in front: well under the time
/// between pressing Alt and clicking.
const ALT_EVERY: u32 = 15;

thread_local! {
    /// The window in front as last reported, and whether it was the game.
    static FRONT: Cell<(isize, bool)> = const { Cell::new((0, false)) };
    static HOOK: Cell<HHOOK> = const { Cell::new(std::ptr::null_mut()) };
    /// When a click was kept from the game whose release is still to come.
    static KEPT: Cell<Option<Instant>> = const { Cell::new(None) };
}

/// Call `on` for whatever the player does (see [`Input`]), from a thread of its own. Passive:
/// Windows reports the changes, and nothing is loaded into any other program. Call once.
pub fn watch_input(on: impl Fn(Input) + Send + Sync + 'static) {
    if ON_INPUT.set(Box::new(on)).is_err() {
        return;
    }
    let started = std::thread::Builder::new().name("sigil-input".into()).stack_size(256 << 10).spawn(run);
    if let Err(err) = started {
        eprintln!("no thread for the player's input: {err}");
    }
}

/// Turn the Alt+click price check on or off.
pub fn set_alt_click_enabled(on: bool) {
    ALT_CLICK.store(on, Ordering::Relaxed);
    let hwnd = WINDOW.load(Ordering::Acquire);
    if hwnd != 0 {
        // SAFETY: a message to our own window, which lives as long as the program.
        unsafe { PostMessageW(hwnd as HWND, SWITCHED, 0, 0) };
    }
}

fn run() {
    let class = windows_sys::core::w!("SigilInput");
    // SAFETY: a window class and a message-only window of our own, made and served on this
    // thread; the callbacks are valid `extern "system"` functions that live for ever.
    unsafe {
        let module = GetModuleHandleW(std::ptr::null());
        let wc = WNDCLASSW { lpfnWndProc: Some(window_proc), hInstance: module, lpszClassName: class, ..std::mem::zeroed() };
        RegisterClassW(&wc);
        let hwnd = CreateWindowExW(0, class, class, 0, 0, 0, 0, 0, HWND_MESSAGE, std::ptr::null_mut(), module, std::ptr::null());
        if hwnd.is_null() {
            return;
        }
        WINDOW.store(hwnd as isize, Ordering::Release);
        // Minimising the game doesn't always move another window to the front at once.
        for event in [EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZEEND] {
            SetWinEventHook(event, event, std::ptr::null_mut(), Some(front_event), 0, 0, WINEVENT_OUTOFCONTEXT);
        }
        SetCoalescableTimer(hwnd, LOOK_AGAIN, LOOK_AGAIN_EVERY, None, LOOK_AGAIN_EVERY / 2);
        // While the hook is on, the mouse waits for this thread.
        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
        look(true, true);
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            DispatchMessageW(&msg);
        }
    }
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match (msg, wparam) {
        (WM_TIMER, WATCH_ALT) => watch_alt(),
        (WM_TIMER, LOOK_AGAIN) => look(false, false),
        (WM_TIMER, LOOK_SOON) => look(true, true),
        (SWITCHED, _) => follow_alt(),
        // SAFETY: the default handling of a message for our own window.
        _ => return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
    0
}

unsafe extern "system" fn front_event(_: HWINEVENTHOOK, _: u32, _: HWND, _: i32, _: i32, _: u32, _: u32) {
    look(false, true);
}

/// See which window is in front, and report it when that changed. For a moment between two
/// windows there is none, which is reported only when it is still so a little later (`sure`).
/// With `told`, Windows spoke of a change: reported even when the window is the same as
/// before, for whoever looked in between saw another one or none.
fn look(sure: bool, told: bool) {
    let hwnd = WINDOW.load(Ordering::Relaxed) as HWND;
    // SAFETY: a plain query, and a timer on our own window.
    let front = unsafe {
        let front = GetForegroundWindow();
        if front.is_null() && !sure {
            SetTimer(hwnd, LOOK_SOON, SOON, None);
            return;
        }
        KillTimer(hwnd, LOOK_SOON);
        front
    };
    let now = (front as isize, crate::is_game(front as isize));
    if FRONT.replace(now) == now && !told {
        return;
    }
    follow_alt();
    if let Some(on) = ON_INPUT.get() {
        on(Input::Front);
    }
}

/// Watch the Alt key while a click with it would mean something, and only then.
fn follow_alt() {
    let hwnd = WINDOW.load(Ordering::Relaxed) as HWND;
    // SAFETY: a timer on our own window.
    if ALT_CLICK.load(Ordering::Relaxed) && FRONT.get().1 {
        unsafe { SetTimer(hwnd, WATCH_ALT, ALT_EVERY, None) };
    } else {
        unsafe { KillTimer(hwnd, WATCH_ALT) };
        hook(false);
    }
}

/// Hold the mouse hook while Alt is held, and until a click kept from the game is released.
fn watch_alt() {
    // SAFETY: reads a key's state.
    let alt = unsafe { GetAsyncKeyState(i32::from(VK_MENU)) } < 0;
    // A release that never came (it went to a window with more rights) is not waited for.
    if KEPT.get().is_some_and(|at| at.elapsed() > Duration::from_secs(10)) {
        KEPT.set(None);
    }
    hook(alt || KEPT.get().is_some());
}

fn hook(on: bool) {
    let hook = HOOK.get();
    // SAFETY: the hook procedure is a valid function of this program, and this thread runs the
    // message loop such a hook needs; the handle is the one given out for it.
    unsafe {
        if on && hook.is_null() {
            HOOK.set(SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_hook), GetModuleHandleW(std::ptr::null()), 0));
        } else if !on && !hook.is_null() {
            UnhookWindowsHookEx(hook);
            HOOK.set(std::ptr::null_mut());
            KEPT.set(None);
        }
    }
}

unsafe extern "system" fn mouse_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        match wparam as u32 {
            WM_LBUTTONDOWN if ALT_CLICK.load(Ordering::Relaxed) => {
                // SAFETY: for this message Windows passes a pointer to this structure; the key
                // state is a plain query.
                let (at, alt) = unsafe { ((*(lparam as *const MSLLHOOKSTRUCT)).pt, GetAsyncKeyState(i32::from(VK_MENU)) < 0) };
                if alt && on_game(at) {
                    KEPT.set(Some(Instant::now()));
                    if let Some(on) = ON_INPUT.get() {
                        on(Input::AltClick);
                    }
                    return 1; // the game doesn't get this click, so the item is not picked up
                }
            }
            // The release that belongs to the click kept from the game.
            WM_LBUTTONUP if KEPT.take().is_some() => return 1,
            _ => {}
        }
    }
    // SAFETY: forwarding the event unchanged, as the hook contract requires.
    unsafe { CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam) }
}

/// Whether a click here is for the game: on its picture, with no other window (Sigil's popup,
/// another program's) on top of it there. Windows that let clicks through do not count.
fn on_game(at: windows_sys::Win32::Foundation::POINT) -> bool {
    // SAFETY: plain queries.
    let (front, under) = unsafe { (GetForegroundWindow(), GetAncestor(WindowFromPoint(at), GA_ROOT)) };
    under == front
        && crate::is_game(front as isize)
        && crate::game_rect_of(front as isize).is_some_and(|r| (r.x..r.x + r.width).contains(&at.x) && (r.y..r.y + r.height).contains(&at.y))
}
