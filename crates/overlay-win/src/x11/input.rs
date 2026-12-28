//! What the player does outside of Sigil's windows: which program comes to the front, Sigil's
//! shortcuts, and Alt+left click over the game. One thread waits for all of it; the X server
//! wakes it. Only the combinations asked for are reported, nothing else that is typed.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::*;

use super::{ALT_L, Display, display, surface};
use crate::keys::Shortcut;
use crate::surface::Mouse;

/// Something the player did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Input {
    /// Another window is in front now (or the game became the one in front).
    Front,
    /// Alt+left click over the game. The click itself is kept from the game.
    AltClick,
}

static ON_INPUT: OnceLock<Box<dyn Fn(Input) + Send + Sync>> = OnceLock::new();
static ALT_CLICK: AtomicBool = AtomicBool::new(false);
/// The game, while it is the window in front.
static GAME: AtomicU32 = AtomicU32::new(0);
/// The game window whose Alt+clicks are Sigil's for now.
static CLICKS_OF: Mutex<Option<Window>> = Mutex::new(None);

/// Caps Lock and Num Lock make a combination another one for the X server: each is asked for
/// with all four.
const LOCKS: [u16; 4] = [0, 2, 16, 18];

/// How often to see whether a shortcut's key was let go, while it is held.
const HELD_EVERY: Duration = Duration::from_millis(20);

struct Held {
    id: u32,
    code: Keycode,
    with: u16,
}

type OnPress = Arc<dyn Fn(u32) + Send + Sync>;

struct Shortcuts {
    held: Vec<Held>,
    on_press: Option<OnPress>,
}

static SHORTCUTS: Mutex<Shortcuts> = Mutex::new(Shortcuts { held: Vec::new(), on_press: None });

fn shortcuts() -> std::sync::MutexGuard<'static, Shortcuts> {
    SHORTCUTS.lock().unwrap_or_else(|e| e.into_inner())
}

/// The shortcuts held for Sigil.
pub(crate) struct Grabs(&'static Display);

impl Grabs {
    pub fn new(on_press: impl Fn(u32) + Send + Sync + 'static) -> Option<Self> {
        let d = display()?;
        shortcuts().on_press = Some(Arc::new(on_press));
        start(d);
        Some(Self(d))
    }

    pub fn hold(&self, id: u32, shortcut: Shortcut) -> std::io::Result<()> {
        let code = self.0.key_code(shortcut.key).ok_or_else(|| std::io::Error::other("the keyboard has no such key"))?;
        let with = [(shortcut.control, ModMask::CONTROL), (shortcut.alt, ModMask::M1), (shortcut.shift, ModMask::SHIFT), (shortcut.windows, ModMask::M4)];
        let with = with.into_iter().filter(|(on, _)| *on).fold(0, |all, (_, bit)| all | u16::from(bit));
        // Known before it is held: the first press may come at once.
        shortcuts().held.push(Held { id, code, with });
        let asked: Vec<_> = LOCKS
            .iter()
            .map(|lock| self.0.conn.grab_key(false, self.0.root, ModMask::from(with | *lock), code, GrabMode::ASYNC, GrabMode::ASYNC))
            .collect();
        let mut refused = None;
        for answer in asked {
            if let Err(err) = answer.map_err(x11rb::errors::ReplyError::from).and_then(|c| c.check()) {
                refused = Some(err);
            }
        }
        match refused {
            None => Ok(()),
            Some(err) => {
                self.give_back(id);
                Err(match err {
                    x11rb::errors::ReplyError::X11Error(_) => std::io::Error::other("already in use"),
                    err => std::io::Error::other(err),
                })
            }
        }
    }

    pub fn give_back(&self, id: u32) {
        let mut all = shortcuts();
        if let Some(at) = all.held.iter().position(|h| h.id == id) {
            let held = all.held.swap_remove(at);
            for lock in LOCKS {
                self.0.conn.ungrab_key(held.code, self.0.root, ModMask::from(held.with | lock)).ok();
            }
            self.0.conn.flush().ok();
        }
    }
}

impl Drop for Grabs {
    fn drop(&mut self) {
        let ids: Vec<u32> = shortcuts().held.iter().map(|h| h.id).collect();
        ids.into_iter().for_each(|id| self.give_back(id));
        shortcuts().on_press = None;
    }
}

/// Call `on` for whatever the player does (see [`Input`]), from a thread of its own.
pub fn watch_input(on: impl Fn(Input) + Send + Sync + 'static) {
    if ON_INPUT.set(Box::new(on)).is_ok()
        && let Some(d) = display()
    {
        start(d);
        look(d);
    }
}

pub fn set_alt_click_enabled(on: bool) {
    ALT_CLICK.store(on, Ordering::Relaxed);
    if let Some(d) = display() {
        follow_clicks(d);
    }
}

fn start(d: &'static Display) {
    static STARTED: OnceLock<()> = OnceLock::new();
    STARTED.get_or_init(|| {
        d.root_event_mask(EventMask::PROPERTY_CHANGE);
        let started = std::thread::Builder::new().name("sigil-input".into()).stack_size(256 << 10).spawn(move || run(d));
        if let Err(err) = started {
            eprintln!("no thread for the player's input: {err}");
        }
        let started = std::thread::Builder::new().name("sigil-pointer".into()).stack_size(256 << 10).spawn(move || free_pointer(d));
        match started {
            Ok(thread) => _ = POINTER.set(thread.thread().clone()),
            Err(err) => eprintln!("no thread for the pointer: {err}"),
        }
    });
}

static POINTER: OnceLock<std::thread::Thread> = OnceLock::new();

/// Let the player click on Sigil's windows. Wine keeps the mouse for itself all the time a game
/// fills the screen, and every click would go to the game. It lets go while another program has
/// the keyboard, without the game losing the focus: so Sigil has it for as long as the mouse is
/// over one of its windows, and passes on what is typed (see [`run`]). Nobody tells where the
/// mouse is meanwhile, so this looks, and only while the game is in front.
fn free_pointer(d: &Display) {
    const BUTTONS: u16 = 0x1f00;
    let mut has = false;
    let mut last = (0, false);
    loop {
        let game = GAME.load(Ordering::Relaxed) != 0;
        let over = game
            && d.pointer().is_some_and(|p| {
                if p.child != last.0 {
                    last = (p.child, p.child != 0 && d.is_own(p.child));
                }
                // A window being moved or resized can fall behind the mouse.
                last.1 || (has && u16::from(p.mask) & BUTTONS != 0)
            });
        if over && !has {
            let asked = d.conn.grab_keyboard(false, d.root, x11rb::CURRENT_TIME, GrabMode::ASYNC, GrabMode::ASYNC);
            has = asked.ok().and_then(|c| c.reply().ok()).is_some_and(|r| r.status == GrabStatus::SUCCESS);
        } else if has && !over {
            d.conn.ungrab_keyboard(x11rb::CURRENT_TIME).ok();
            d.conn.flush().ok();
            has = false;
        }
        if game {
            std::thread::sleep(Duration::from_millis(if has { 30 } else { 60 }));
        } else {
            std::thread::park();
        }
    }
}

/// Give the game a key that came to Sigil only because it had the keyboard.
fn pass_on(d: &Display, key: KeyPressEvent, mask: EventMask) {
    let game = GAME.load(Ordering::Relaxed);
    if game != 0 {
        d.conn.send_event(false, game, mask, KeyPressEvent { event: game, child: 0, ..key }).ok();
        d.conn.flush().ok();
    }
}

fn run(d: &Display) {
    // The key of a shortcut that is still down: the keyboard repeats it, the shortcut does not.
    let mut down: Option<Keycode> = None;
    loop {
        let event = if let Some(code) = down {
            match d.conn.poll_for_event() {
                Ok(Some(event)) => Ok(event),
                Ok(None) => {
                    std::thread::sleep(HELD_EVERY);
                    if !d.held(&[code]) {
                        down = None;
                    }
                    continue;
                }
                Err(err) => Err(err),
            }
        } else {
            d.conn.wait_for_event()
        };
        let Ok(event) = event else {
            eprintln!("the X server is gone");
            return;
        };
        match event {
            Event::PropertyNotify(e) if e.atom == d.atoms._NET_ACTIVE_WINDOW => look(d),
            Event::FocusIn(e) | Event::FocusOut(e) if e.mode != NotifyMode::GRAB && e.mode != NotifyMode::UNGRAB => look(d),
            Event::KeyPress(e) => {
                // The keyboard stays Sigil's until the key is let go, and the X server gives it
                // back by itself. Given back sooner, every repeat of a key held down would take
                // it again: Wine needs 100 ms for each time, and would read what is sent to it
                // long after. Other keys pressed meanwhile come here too: they are the game's.
                if down != Some(e.detail) {
                    if press(e.detail, u16::from(e.state)) {
                        down = Some(e.detail);
                    } else {
                        pass_on(d, e, EventMask::KEY_PRESS);
                    }
                }
            }
            // A key held down is let go and pressed again and again for the X server.
            Event::KeyRelease(e) if down != Some(e.detail) && !d.held(&[e.detail]) => pass_on(d, e, EventMask::KEY_RELEASE),
            Event::ButtonPress(e) if CLICKS_OF.lock().unwrap_or_else(|e| e.into_inner()).is_some_and(|w| w == e.event) => {
                if let Some(on) = ON_INPUT.get() {
                    on(Input::AltClick);
                }
            }
            Event::ButtonPress(e) if e.detail == 1 => surface::tell(e.event, Mouse::Down(e.event_x.into(), e.event_y.into())),
            Event::MotionNotify(e) => surface::tell(e.event, Mouse::Move(e.event_x.into(), e.event_y.into())),
            Event::EnterNotify(e) => surface::tell(e.event, Mouse::Move(e.event_x.into(), e.event_y.into())),
            Event::LeaveNotify(e) if e.mode == NotifyMode::NORMAL => surface::tell(e.event, Mouse::Leave),
            Event::MappingNotify(e) if e.request == Mapping::KEYBOARD => d.read_keymap(),
            _ => {}
        }
    }
}

/// Tell of a shortcut. False when the keys are none.
fn press(code: Keycode, state: u16) -> bool {
    let with = state & u16::from(ModMask::CONTROL | ModMask::M1 | ModMask::SHIFT | ModMask::M4);
    let all = shortcuts();
    let id = all.held.iter().find(|h| h.code == code && h.with == with).map(|h| h.id);
    let on_press = all.on_press.clone();
    // Whoever is told may want to change the shortcuts.
    drop(all);
    if let (Some(id), Some(on_press)) = (id, on_press) {
        on_press(id);
    }
    id.is_some()
}

fn look(d: &Display) {
    let front = d.front();
    GAME.store(if d.is_game(front) { front } else { 0 }, Ordering::Relaxed);
    if let Some(pointer) = POINTER.get() {
        pointer.unpark();
    }
    follow_clicks(d);
    if let Some(on) = ON_INPUT.get() {
        on(Input::Front);
    }
}

/// Have Alt+clicks on the game while it is in front, and only then.
fn follow_clicks(d: &Display) {
    let game = GAME.load(Ordering::Relaxed);
    let wanted = (game != 0 && ALT_CLICK.load(Ordering::Relaxed)).then_some(game);
    let mut has = CLICKS_OF.lock().unwrap_or_else(|e| e.into_inner());
    if *has == wanted {
        return;
    }
    for lock in LOCKS {
        let with = ModMask::from(u16::from(ModMask::M1) | lock);
        if let Some(old) = *has {
            d.conn.ungrab_button(ButtonIndex::M1, old, with).ok();
        }
        if let Some(new) = wanted {
            let (events, none) = (EventMask::BUTTON_PRESS | EventMask::BUTTON_RELEASE, x11rb::NONE);
            d.conn.grab_button(false, new, events, GrabMode::ASYNC, GrabMode::ASYNC, none, none, ButtonIndex::M1, with).ok();
        }
        // With Alt itself Sigil's, Wine lets go of the mouse in time for the click (see
        // [`free_pointer`]). Not on an X11 desktop: its own Alt+Tab would no longer work.
        if d.wayland {
            let lock = ModMask::from(lock);
            if has.is_some() {
                d.conn.ungrab_key(ALT_L, d.root, lock).ok();
            }
            if wanted.is_some() {
                d.conn.grab_key(false, d.root, lock, ALT_L, GrabMode::ASYNC, GrabMode::ASYNC).ok();
            }
        }
    }
    d.conn.flush().ok();
    *has = wanted;
}
