//! Linux: the game runs through Proton as an X11 window (on a Wayland desktop through
//! XWayland), so everything goes through the X server. One connection serves the whole
//! program, and one thread sleeps on it until the server reports something: nothing is polled
//! while the player just plays.

mod clipboard;
mod input;
pub(crate) mod shm;
pub(crate) mod surface;

pub(crate) use input::Grabs;
pub use input::{Input, set_alt_click_enabled, watch_input};

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

use x11rb::CURRENT_TIME;
use x11rb::connection::Connection;
use x11rb::protocol::composite::{self, ConnectionExt as _};
use x11rb::protocol::randr::ConnectionExt as _;
use x11rb::protocol::shm::ConnectionExt as _;
use x11rb::protocol::xfixes::ConnectionExt as _;
use x11rb::protocol::xproto::*;
use x11rb::protocol::xtest::ConnectionExt as _;
use x11rb::rust_connection::RustConnection;

use crate::{Frame, Pixels, RawHwnd, Rect, keep_reachable};

const GAME_TITLE: &[u8] = b"Path of Exile 2";
const ESCAPE: u32 = 0xff1b;

x11rb::atom_manager! {
    pub(crate) Atoms: AtomsCookie {
        _NET_ACTIVE_WINDOW,
        _NET_CLIENT_LIST,
        _NET_WM_NAME,
        _NET_WM_PID,
        _NET_WM_WINDOW_TYPE,
        _NET_WM_WINDOW_TYPE_NOTIFICATION,
        WM_PROTOCOLS,
        WM_DELETE_WINDOW,
        UTF8_STRING,
    }
}

/// The connection to the X server, and what is asked of it once.
pub(crate) struct Display {
    pub conn: RustConnection,
    pub root: Window,
    pub atoms: Atoms,
    /// A visual with an alpha channel, and a colormap for it.
    pub argb: Option<(Visualid, Colormap)>,
    /// Pictures can be handed over in shared memory.
    shm: bool,
    /// On XWayland a window's picture is always its own. On a plain X server a full-screen
    /// window may be drawn straight to the screen, with whatever lies over it.
    wayland: bool,
    scale: f32,
    keymap: RwLock<Keymap>,
}

impl Display {
    fn connect() -> Option<Self> {
        let (conn, screen) = x11rb::connect(None).inspect_err(|err| eprintln!("no X server: {err}")).ok()?;
        let atoms = Atoms::new(&conn).ok()?.reply().ok()?;
        let screen = &conn.setup().roots[screen];
        let root = screen.root;
        let visual = screen.allowed_depths.iter().filter(|d| d.depth == 32).flat_map(|d| &d.visuals).find(|v| v.class == VisualClass::TRUE_COLOR);
        let visual = visual.filter(|v| v.red_mask == 0xff0000 && v.blue_mask == 0xff).map(|v| v.visual_id);
        let argb = visual.and_then(|visual| {
            let map = conn.generate_id().ok()?;
            conn.create_colormap(ColormapAlloc::NONE, map, root, visual).ok()?.check().ok()?;
            Some((visual, map))
        });
        // Version 1.2 is the one that takes memory by file descriptor.
        let shm = conn.shm_query_version().ok()?.reply().is_ok_and(|v| (v.major_version, v.minor_version) >= (1, 2));
        conn.xfixes_query_version(5, 0).ok()?.reply().ok()?;
        let wayland = conn.query_extension(b"XWAYLAND").ok()?.reply().is_ok_and(|e| e.present);
        if !wayland {
            conn.composite_query_version(0, 4).ok()?.reply().ok();
        }
        let scale = scale(&conn, root).clamp(0.5, 5.0);
        let keymap = RwLock::new(Keymap::read(&conn)?);
        Some(Self { root, atoms, argb, shm, wayland, scale, keymap, conn })
    }

    fn property(&self, window: Window, name: Atom, words: u32) -> Option<GetPropertyReply> {
        let reply = self.conn.get_property(false, window, name, AtomEnum::ANY, 0, words).ok()?.reply().ok()?;
        (reply.format != 0).then_some(reply)
    }

    fn windows_in(&self, window: Window, name: Atom) -> Vec<Window> {
        self.property(window, name, 4096).and_then(|p| Some(p.value32()?.collect())).unwrap_or_default()
    }

    fn title(&self, window: Window) -> Option<Vec<u8>> {
        let title = self.property(window, self.atoms._NET_WM_NAME, 64).or_else(|| self.property(window, AtomEnum::WM_NAME.into(), 64));
        title.map(|t| t.value)
    }

    fn is_own(&self, window: Window) -> bool {
        self.property(window, self.atoms._NET_WM_PID, 1).and_then(|p| p.value32()?.next()) == Some(std::process::id())
    }

    /// The window with the keyboard: the program's own window, not a part or the frame of it.
    pub fn front(&self) -> Window {
        let focus = self.conn.get_input_focus().ok().and_then(|c| c.reply().ok()).map_or(0, |f| f.focus);
        // 1 is "whatever the pointer is on": no window in particular.
        if focus <= 1 || focus == self.root {
            return 0;
        }
        let mut at = focus;
        for _ in 0..8 {
            if self.property(at, AtomEnum::WM_CLASS.into(), 1).is_some() {
                return at;
            }
            match self.conn.query_tree(at).ok().and_then(|c| c.reply().ok()) {
                Some(tree) if tree.parent != 0 && tree.parent != self.root => at = tree.parent,
                _ => break,
            }
        }
        focus
    }

    pub fn is_game(&self, window: Window) -> bool {
        window > 1
            && self.title(window).is_some_and(|t| t.starts_with(GAME_TITLE))
            && self.property(window, AtomEnum::WM_CLASS.into(), 64).is_some_and(|c| is_game_class(&c.value))
    }

    pub fn root_event_mask(&self, mask: EventMask) {
        self.conn.change_window_attributes(self.root, &ChangeWindowAttributesAux::new().event_mask(mask)).ok();
        self.conn.flush().ok();
    }

    pub fn key_code(&self, shortcut_key: u16) -> Option<Keycode> {
        self.keymap.read().unwrap_or_else(|e| e.into_inner()).code_of(shortcut_key)
    }

    pub fn read_keymap(&self) {
        if let Some(new) = Keymap::read(&self.conn) {
            *self.keymap.write().unwrap_or_else(|e| e.into_inner()) = new;
        }
    }

    /// Whether any of these keys is held right now.
    pub fn held(&self, codes: &[Keycode]) -> bool {
        let Some(keys) = self.conn.query_keymap().ok().and_then(|c| c.reply().ok()) else { return false };
        codes.iter().any(|c| keys.keys[usize::from(c / 8)] & (1 << (c % 8)) != 0)
    }

    fn pointer(&self) -> Option<QueryPointerReply> {
        self.conn.query_pointer(self.root).ok()?.reply().ok()
    }
}

/// Programs Proton runs have the class `steam_app_<number>`; other ways to run Wine use the
/// name of the exe. A browser tab with the game's name in its title has neither.
fn is_game_class(class: &[u8]) -> bool {
    let class = class.to_ascii_lowercase();
    class.starts_with(b"steam_app_") || class.starts_with(b"steam_proton") || class.windows(11).any(|w| w == b"pathofexile")
}

pub(crate) fn display() -> Option<&'static Display> {
    static DISPLAY: OnceLock<Option<Display>> = OnceLock::new();
    DISPLAY.get_or_init(Display::connect).as_ref()
}

/// Screen pixels per logical pixel, found the way GPUI finds it for its windows.
fn scale(conn: &RustConnection, root: Window) -> f32 {
    if let Some(set) = std::env::var("GPUI_X11_SCALE_FACTOR").ok().and_then(|v| v.parse::<f32>().ok()).filter(|v| v.is_normal() && *v > 0.0) {
        return set;
    }
    let database = x11rb::resource_manager::new_from_default(conn).ok();
    if let Some(dpi) = database.and_then(|d| d.get_value::<f32>("Xft.dpi", "Xft.dpi").ok().flatten()) {
        return dpi / 96.0;
    }
    let monitors = conn.randr_get_monitors(root, true).ok().and_then(|c| c.reply().ok()).map(|m| m.monitors).unwrap_or_default();
    let sized = || monitors.iter().filter(|m| m.width_in_millimeters > 0 && m.height_in_millimeters > 0);
    let Some(m) = sized().find(|m| m.primary).or_else(|| sized().next()) else { return 1.0 };
    // Twelfths, as GPUI rounds them.
    let per_mm = (f64::from(m.width) * f64::from(m.height) / (f64::from(m.width_in_millimeters) * f64::from(m.height_in_millimeters))).sqrt();
    let scale = ((per_mm * (12.0 * 25.4 / 96.0)).round() / 12.0).max(1.0) as f32;
    if scale <= 20.0 { scale } else { 1.0 }
}

/// Which key gives which letter.
struct Keymap {
    first: Keycode,
    per_key: usize,
    syms: Vec<Keysym>,
}

impl Keymap {
    fn read(conn: &RustConnection) -> Option<Self> {
        let (first, last) = (conn.setup().min_keycode, conn.setup().max_keycode);
        let map = conn.get_keyboard_mapping(first, last - first + 1).ok()?.reply().ok()?;
        Some(Self { first, per_key: usize::from(map.keysyms_per_keycode).max(1), syms: map.keysyms })
    }

    fn code_of_sym(&self, sym: Keysym) -> Option<Keycode> {
        // The unshifted letters first: a key that only gives it with another held is no match.
        let at = self.syms.chunks_exact(self.per_key).position(|key| key[0] == sym)?;
        self.first.checked_add(u8::try_from(at).ok()?)
    }

    /// The key for a Windows key number, which is how the settings name keys.
    fn code_of(&self, key: u16) -> Option<Keycode> {
        keysym(key).and_then(|sym| self.code_of_sym(sym)).or_else(|| place_on_us_keyboard(key))
    }
}

/// The X name (keysym) of a key by its Windows number.
fn keysym(key: u16) -> Option<Keysym> {
    let key = u32::from(key);
    Some(match key {
        0x41..=0x5a => key + 0x20,
        0x30..=0x39 => key,
        0x60..=0x69 => 0xffb0 + (key - 0x60),
        0x70..=0x87 => 0xffbe + (key - 0x70),
        0x08 => 0xff08,
        0x09 => 0xff09,
        0x0d => 0xff0d,
        0x13 => 0xff13,
        0x14 => 0xffe5,
        0x1b => ESCAPE,
        0x20 => 0x20,
        0x21 => 0xff55,
        0x22 => 0xff56,
        0x23 => 0xff57,
        0x24 => 0xff50,
        0x25 => 0xff51,
        0x26 => 0xff52,
        0x27 => 0xff53,
        0x28 => 0xff54,
        0x2c => 0xff61,
        0x2d => 0xff63,
        0x2e => 0xffff,
        0x6a => 0xffaa,
        0x6b => 0xffab,
        0x6d => 0xffad,
        0x6e => 0xffae,
        0x6f => 0xffaf,
        0x90 => 0xff7f,
        0x91 => 0xff14,
        0xad => 0x1008_ff12,
        0xae => 0x1008_ff11,
        0xaf => 0x1008_ff13,
        0xb0 => 0x1008_ff17,
        0xb1 => 0x1008_ff16,
        0xb2 => 0x1008_ff15,
        0xb3 | 0xfa => 0x1008_ff14,
        0xba => 0x3b,
        0xbb => 0x3d,
        0xbc => 0x2c,
        0xbd => 0x2d,
        0xbe => 0x2e,
        0xbf => 0x2f,
        0xc0 => 0x60,
        0xdb => 0x5b,
        0xdc => 0x5c,
        0xdd => 0x5d,
        0xde => 0x27,
        _ => return None,
    })
}

/// Where a key is on a US keyboard, for layouts without it (Cyrillic has no C; French digits
/// need Shift; the number pad's digits need Num Lock).
fn place_on_us_keyboard(key: u16) -> Option<Keycode> {
    let at = |row: &[u8], first: u8| row.iter().position(|c| u16::from(*c) == key).map(|i| first + i as u8);
    at(b"1234567890", 10).or_else(|| at(b"QWERTYUIOP", 24)).or_else(|| at(b"ASDFGHJKL", 38)).or_else(|| at(b"ZXCVBNM", 52)).or(match key {
        0x60 => Some(90),
        0x61..=0x63 => Some(87 + (key - 0x61) as u8),
        0x64..=0x66 => Some(83 + (key - 0x64) as u8),
        0x67..=0x69 => Some(79 + (key - 0x67) as u8),
        0x6e => Some(91),
        0xba => Some(47),
        0xbb => Some(21),
        0xbc => Some(59),
        0xbd => Some(20),
        0xbe => Some(60),
        0xbf => Some(61),
        0xc0 => Some(49),
        0xdb => Some(34),
        0xdc => Some(51),
        0xdd => Some(35),
        0xde => Some(48),
        _ => None,
    })
}

// Keys every keyboard has at the same place.
const CONTROL_L: Keycode = 37;
const CONTROL_R: Keycode = 105;
const SHIFT_L: Keycode = 50;
const SHIFT_R: Keycode = 62;
const ALT_L: Keycode = 64;
const SUPER_L: Keycode = 133;
const SUPER_R: Keycode = 134;
const ENTER: Keycode = 36;

/// The game's window as last found; it is looked for again when it is no longer the game's.
static GAME: AtomicU32 = AtomicU32::new(0);

pub fn game_window() -> Option<RawHwnd> {
    let d = display()?;
    let front = d.front();
    let known = GAME.load(Ordering::Relaxed);
    if front != known && d.is_game(front) {
        GAME.store(front, Ordering::Relaxed);
        return Some(front as RawHwnd);
    }
    if d.is_game(known) {
        return Some(known as RawHwnd);
    }
    // Without a window manager's list, the windows on the root are all there is.
    let mut all = d.windows_in(d.root, d.atoms._NET_CLIENT_LIST);
    if all.is_empty() {
        all = d.conn.query_tree(d.root).ok()?.reply().ok()?.children;
    }
    let found = all.into_iter().find(|w| d.is_game(*w));
    GAME.store(found.unwrap_or(0), Ordering::Relaxed);
    found.map(|w| w as RawHwnd)
}

pub fn is_game_foreground() -> bool {
    display().is_some_and(|d| d.is_game(d.front()))
}

/// Hand memory this process has freed back to the system.
pub fn trim_memory() {
    crate::drop_spare_frame();
    #[cfg(target_env = "gnu")]
    {
        unsafe extern "C" {
            fn malloc_trim(pad: usize) -> i32;
        }
        // SAFETY: a call of the C library this program runs on; it only gives back free pages.
        unsafe { malloc_trim(0) };
    }
}

pub fn game_scale() -> f32 {
    display().map_or(1.0, |d| d.scale)
}

pub fn foreground_window() -> RawHwnd {
    display().map_or(0, |d| d.front() as RawHwnd)
}

pub fn own_foreground_title() -> Option<String> {
    let d = display()?;
    let front = d.front();
    (front != 0 && d.is_own(front)).then(|| d.title(front).map_or_else(String::new, |t| String::from_utf8_lossy(&t).into_owned()))
}

pub fn game_rect() -> Option<Rect> {
    game_rect_of(game_window()?)
}

pub fn game_rect_of(hwnd: RawHwnd) -> Option<Rect> {
    let (d, window) = (display()?, hwnd as Window);
    let size = d.conn.get_geometry(window).ok()?;
    let at = d.conn.translate_coordinates(window, d.root, 0, 0).ok()?;
    let (size, at) = (size.reply().ok()?, at.reply().ok()?);
    Some(Rect { x: at.dst_x.into(), y: at.dst_y.into(), width: size.width.into(), height: size.height.into() })
}

pub fn cursor_pos() -> Option<(i32, i32)> {
    display()?.pointer().map(|p| (p.root_x.into(), p.root_y.into()))
}

fn change(hwnd: RawHwnd, how: impl FnOnce(&Display, Window)) {
    if let Some(d) = display() {
        how(d, hwnd as Window);
        d.conn.flush().ok();
    }
}

pub fn focus_window(hwnd: RawHwnd) {
    change(hwnd, |d, window| {
        // The game may never have stopped being the active window while a field of the popup
        // had the keyboard, so it is given the keyboard itself, too.
        if !d.is_own(window) {
            let ask = ClientMessageEvent::new(32, window, d.atoms._NET_ACTIVE_WINDOW, [2, CURRENT_TIME, 0, 0, 0]);
            d.conn.send_event(false, d.root, EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY, ask).ok();
        }
        d.conn.set_input_focus(InputFocus::PARENT, window, CURRENT_TIME).ok();
    });
}

pub fn close_window(hwnd: RawHwnd) {
    change(hwnd, |d, window| {
        let ask = ClientMessageEvent::new(32, window, d.atoms.WM_PROTOCOLS, [d.atoms.WM_DELETE_WINDOW, CURRENT_TIME, 0, 0, 0]);
        d.conn.send_event(false, window, EventMask::NO_EVENT, ask).ok();
    });
}

pub fn escape_down() -> bool {
    display().is_some_and(|d| d.held(&[d.key_code(0x1b).unwrap_or(9)]))
}

pub fn alt_down() -> bool {
    display().is_some_and(|d| d.held(&[ALT_L]))
}

pub fn hide_window(hwnd: RawHwnd) {
    change(hwnd, |d, window| {
        d.conn.unmap_window(window).ok();
    });
}

pub fn move_window(hwnd: RawHwnd, x: i32, y: i32) {
    change(hwnd, |d, window| {
        d.conn.configure_window(window, &ConfigureWindowAux::new().x(x).y(y)).ok();
    });
}

pub fn style_overlay(hwnd: RawHwnd) {
    change(hwnd, |d, window| {
        // GPUI's popups already lie over every window and never get the keyboard by
        // themselves. Told of the focus, the shortcuts follow it.
        d.conn.change_window_attributes(window, &ChangeWindowAttributesAux::new().event_mask(EventMask::FOCUS_CHANGE)).ok();
        d.conn.configure_window(window, &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE)).ok();
    });
}

pub fn raise_overlay(hwnd: RawHwnd) {
    change(hwnd, |d, window| {
        d.conn.map_window(window).ok();
        d.conn.configure_window(window, &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE)).ok();
    });
}

/// Follow the mouse while its first button is held: `on_move(dx, dy)` gets the distance from
/// the start. True when it moved at all. Blocks.
fn follow_mouse(every: Duration, mut on_move: impl FnMut(i32, i32)) -> bool {
    let Some(d) = display() else { return false };
    let Some(start) = d.pointer() else { return false };
    let mut last = (start.root_x, start.root_y);
    while let Some(now) = d.pointer().filter(|p| p.mask.contains(KeyButMask::BUTTON1)) {
        let at = (now.root_x, now.root_y);
        if at != last {
            last = at;
            on_move(i32::from(at.0) - i32::from(start.root_x), i32::from(at.1) - i32::from(start.root_y));
        }
        std::thread::sleep(every);
    }
    last != (start.root_x, start.root_y)
}

/// Move one of Sigil's windows with the mouse until the button is released. `on_drop` gets
/// where it was dropped, from the game's top-left corner: only when it was moved and the game
/// is there. On a short-lived thread.
pub fn drag_window(hwnd: RawHwnd, on_drop: impl FnOnce((i32, i32)) + Send + 'static) {
    std::thread::spawn(move || {
        let Some(from) = game_rect_of(hwnd) else { return };
        let game = game_rect();
        let mut end = None;
        let moved = follow_mouse(Duration::from_millis(8), |dx, dy| {
            let (x, y) = (from.x + dx, from.y + dy);
            let to = game.map_or((x, y), |g| keep_reachable(g, x, y, from.width));
            end = Some(to);
            move_window(hwnd, to.0, to.1);
        });
        if let (true, Some((x, y)), Some(g)) = (moved, end, game) {
            on_drop((x - g.x, y - g.y));
        }
    });
}

pub fn track_drag(on_move: impl Fn(i32, i32) + Send + 'static, on_end: impl FnOnce() + Send + 'static) {
    std::thread::spawn(move || {
        follow_mouse(Duration::from_millis(12), on_move);
        on_end();
    });
}

// The picture is always read from the game's own window, which never has Sigil's labels in it.
pub fn set_window_capture(_: bool) {}

pub fn window_capture_supported() -> bool {
    true
}

/// X has no way to keep a window out of screen sharing.
pub fn set_capture_excluded(_: RawHwnd, _: bool) {}

/// The game's picture, as a screenshot of its window would have it. Nothing is read from the
/// game itself. The X server writes it into memory shared with Sigil.
pub fn capture_game() -> Option<Frame> {
    let d = display()?;
    let window = game_window()? as Window;
    let size = d.conn.get_geometry(window).ok()?.reply().ok()?;
    if size.width == 0 || size.height == 0 || size.depth < 24 {
        return None;
    }
    if !d.wayland {
        keep_apart(d, window);
    }
    let (width, height) = (u32::from(size.width), u32::from(size.height));
    let bgra = match d.shm.then(|| shm::capture(d, window, size.width, size.height)).flatten() {
        Some(shared) => Pixels::Shared(shared),
        None => {
            let image = d.conn.get_image(ImageFormat::Z_PIXMAP, window, 0, 0, size.width, size.height, !0).ok()?.reply().ok()?;
            Pixels::List(image.data)
        }
    };
    (bgra.len() == width as usize * height as usize * 4).then_some(Frame { width, height, bgra })
}

/// On a plain X server: have the game's window drawn into memory of its own, so that its
/// picture is there without what lies over it. Once for each window.
fn keep_apart(d: &Display, window: Window) {
    static DONE: AtomicU32 = AtomicU32::new(0);
    if DONE.swap(window, Ordering::Relaxed) != window {
        d.conn.composite_redirect_window(window, composite::Redirect::AUTOMATIC).ok();
    }
}

/// Press and release keys in the game, in this order. They are handed to the game's window
/// alone: whatever else happens on the desktop, no other program can get them. With
/// `SIGIL_XTEST=1` they are typed as if on the keyboard instead (on GNOME the desktop then asks
/// for permission first).
fn send(game: Window, keys: &[(Keycode, bool)]) {
    let Some(d) = display() else { return };
    static TYPED: OnceLock<bool> = OnceLock::new();
    let typed = *TYPED.get_or_init(|| std::env::var_os("SIGIL_XTEST").is_some_and(|v| v == "1"));
    let mut state = d.pointer().map_or(KeyButMask::default(), |p| p.mask);
    for &(code, down) in keys {
        let kind = if down { KEY_PRESS_EVENT } else { KEY_RELEASE_EVENT };
        if typed {
            d.conn.xtest_fake_input(kind, code, CURRENT_TIME, d.root, 0, 0, 0).ok();
            continue;
        }
        let event = KeyPressEvent {
            response_type: kind,
            detail: code,
            sequence: 0,
            time: CURRENT_TIME,
            root: d.root,
            event: game,
            child: 0,
            root_x: 0,
            root_y: 0,
            event_x: 0,
            event_y: 0,
            state,
            same_screen: true,
        };
        let mask = if down { EventMask::KEY_PRESS } else { EventMask::KEY_RELEASE };
        d.conn.send_event(false, game, mask, event).ok();
        let bit = match code {
            CONTROL_L => KeyButMask::CONTROL,
            ALT_L => KeyButMask::MOD1,
            _ => continue,
        };
        state = if down { state | bit } else { KeyButMask::from(u16::from(state) & !u16::from(bit)) };
    }
    d.conn.flush().ok();
}

fn chord(with: &[Keycode], key: Keycode) -> Vec<(Keycode, bool)> {
    let down = with.iter().map(|k| (*k, true));
    down.chain([(key, true), (key, false)]).chain(with.iter().rev().map(|k| (*k, false))).collect()
}

/// Wait until the game has the keyboard, when one of Sigil's windows had it. False when another
/// program has it, or the game did not get it in time.
fn game_in_front_after_sigil() -> bool {
    let (Some(d), Some(game)) = (display(), game_window()) else { return false };
    let deadline = Instant::now() + Duration::from_millis(500);
    let mut asked = false;
    while Instant::now() < deadline {
        let front = d.front();
        if front == game as Window {
            // One frame for the game to notice the cursor again.
            std::thread::sleep(Duration::from_millis(60));
            return true;
        }
        let own = front != 0 && d.is_own(front);
        if front != 0 && !own {
            return false;
        }
        if own && !asked {
            asked = true;
            focus_window(game);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    false
}

fn is_item(text: &str) -> bool {
    text.starts_with("Item Class:") || text.contains("\nRarity:")
}

/// Ask the game to copy the item under the mouse and return its text. What the player had on
/// the clipboard is put back afterwards.
pub fn copy_hovered_item(advanced: bool) -> Option<String> {
    let d = display()?;
    let mut tries = 1;
    if !is_game_foreground() {
        if !game_in_front_after_sigil() {
            return None;
        }
        // Right after it gets the keyboard back the game can miss the first copy.
        tries = 2;
    }
    let game = game_window()? as Window;
    let key = d.key_code(0x43)?;
    // Alt may already be held for the shortcut: pressing and releasing it again would leave
    // the game thinking it was let go.
    let with: &[Keycode] = if advanced && !alt_down() { &[CONTROL_L, ALT_L] } else { &[CONTROL_L] };
    let mut clip = clipboard::Clipboard::open()?;
    // A chat command of a moment ago is not theirs: what they had is already set aside.
    let lent = LENT.lock().unwrap_or_else(|e| e.into_inner()).take();
    let kept = lent.unwrap_or_else(|| clip.keep());
    let mut text = None;
    let mut changed = false;
    'ask: for _ in 0..tries {
        send(game, &chord(with, key));
        let deadline = Instant::now() + Duration::from_millis(400);
        while clip.wait_for_change(deadline) {
            changed = true;
            if let Some(t) = clip.text().filter(|t| is_item(t)) {
                text = Some(t);
                break 'ask;
            }
        }
    }
    if changed {
        clipboard::offer(kept);
    }
    text
}

/// What the player had on the clipboard before a chat command took its place.
static LENT: Mutex<Option<clipboard::Kept>> = Mutex::new(None);

/// Wait until the player has let go of the keys held for the shortcut: held on, they would
/// change the keys sent next.
fn hands_off(d: &Display) -> bool {
    let deadline = Instant::now() + Duration::from_millis(1500);
    while d.held(&[CONTROL_L, CONTROL_R, ALT_L, SHIFT_L, SHIFT_R, SUPER_L, SUPER_R]) {
        if Instant::now() > deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    true
}

/// Type one chat command and send it: Enter, paste, Enter. One key press, one action.
pub fn chat_command(command: &str) -> bool {
    let Some(d) = display() else { return false };
    if !is_game_foreground() || !hands_off(d) || !is_game_foreground() {
        return false;
    }
    let (Some(game), Some(paste)) = (game_window(), d.key_code(0x56)) else { return false };
    let Some(clip) = clipboard::Clipboard::open() else { return false };
    let mut lent = LENT.lock().unwrap_or_else(|e| e.into_inner());
    // A command sent a moment ago is still there: what the player had is already set aside.
    let kept = lent.take().unwrap_or_else(|| clip.keep());
    let Some(offer) = clipboard::offer(clipboard::Kept::of_text(command)) else {
        clipboard::offer(kept);
        return false;
    };
    *lent = Some(kept);
    drop(lent);
    // Wine learns of the new clipboard on its own time, and would paste the old one until then.
    std::thread::sleep(Duration::from_millis(80));
    let mut keys = chord(&[], ENTER);
    keys.extend(chord(&[CONTROL_L], paste));
    keys.extend(chord(&[], ENTER));
    send(game as Window, &keys);
    std::thread::spawn(move || {
        // Put back too early, the player's own content would be pasted into the chat.
        std::thread::sleep(Duration::from_secs(1));
        let mut lent = LENT.lock().unwrap_or_else(|e| e.into_inner());
        // Not when another command took over, or something newer was copied since.
        if !offer.replaced_by_own() {
            let kept = lent.take();
            if let Some(kept) = kept.filter(|_| offer.stands()) {
                clipboard::offer(kept);
            }
        }
    });
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_game_is_told_from_other_windows() {
        assert!(is_game_class(b"steam_app_2694490\0steam_app_2694490\0"));
        assert!(is_game_class(b"PathOfExileSteam.exe\0PathOfExileSteam.exe\0"));
        assert!(!is_game_class(b"firefox\0firefox\0"));
        assert!(!is_game_class(b""));
    }

    #[test]
    fn keys_have_their_x_names() {
        assert_eq!([keysym(0x45), keysym(0x33), keysym(0x74), keysym(0x87)], [Some(0x65), Some(0x33), Some(0xffc2), Some(0xffd5)]);
        assert_eq!([place_on_us_keyboard(0x43), place_on_us_keyboard(0x56), place_on_us_keyboard(0x30)], [Some(54), Some(55), Some(19)]);
        // A Russian layout: no key gives a C, so the one at its place is it.
        let russian = Keymap { first: 8, per_key: 1, syms: vec![0x6c1; 248] };
        assert_eq!(russian.code_of(0x43), Some(54));
    }

    #[test]
    fn a_chord_lets_go_in_reverse() {
        assert_eq!(chord(&[1, 2], 3), [(1, true), (2, true), (3, true), (3, false), (2, false), (1, false)]);
    }
}
