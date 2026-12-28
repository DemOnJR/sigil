//! The clipboard, borrowed for a moment. On X it is not a place but a program: whoever copied
//! last hands the content out when asked. So what the player had is read before the game takes
//! over, and Sigil then hands it out in its owner's place until something else is copied.

use std::os::fd::{AsRawFd, BorrowedFd};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use x11rb::connection::{Connection, RequestConnection};
use x11rb::protocol::Event;
use x11rb::protocol::xfixes::{ConnectionExt as _, SelectionEventMask};
use x11rb::protocol::xproto::*;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;
use x11rb::{COPY_DEPTH_FROM_PARENT, COPY_FROM_PARENT, CURRENT_TIME, NONE};

/// Bigger contents are not set aside, and reading them takes no longer than this: both would
/// hold up the price check.
const MOST: usize = 15 << 20;
const AT_MOST: Duration = Duration::from_millis(250);
const ANSWER_AT_MOST: Duration = Duration::from_millis(80);

/// The forms worth keeping, of all a program may offer the same content in.
const FORMS: [&str; 10] = [
    "UTF8_STRING",
    "text/plain;charset=utf-8",
    "STRING",
    "text/html",
    "text/uri-list",
    "x-special/gnome-copied-files",
    "application/x-kde-cutselection",
    "x-kde-passwordManagerHint",
    "image/png",
    "image/bmp",
];

x11rb::atom_manager! {
    Atoms: AtomsCookie {
        CLIPBOARD,
        TARGETS,
        INCR,
        UTF8_STRING,
        SIGIL_CLIPBOARD,
    }
}

/// A connection of its own: its events are for the one that asked, and nobody waits for it.
pub struct Clipboard {
    conn: RustConnection,
    window: Window,
    atoms: Atoms,
}

/// What was on the clipboard, in each of its forms.
#[derive(Default)]
pub struct Kept(Vec<(String, Vec<u8>)>);

impl Kept {
    pub fn of_text(text: &str) -> Self {
        Self(["UTF8_STRING", "text/plain;charset=utf-8"].map(|form| (form.to_owned(), text.as_bytes().to_vec())).into())
    }
}

impl Clipboard {
    pub fn open() -> Option<Self> {
        let (conn, screen) = x11rb::connect(None).ok()?;
        let atoms = Atoms::new(&conn).ok()?.reply().ok()?;
        let root = conn.setup().roots[screen].root;
        let window = conn.generate_id().ok()?;
        let events = CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE);
        conn.create_window(COPY_DEPTH_FROM_PARENT, window, root, 0, 0, 1, 1, 0, WindowClass::INPUT_ONLY, COPY_FROM_PARENT, &events).ok()?;
        conn.xfixes_query_version(5, 0).ok()?.reply().ok()?;
        conn.xfixes_select_selection_input(window, atoms.CLIPBOARD, SelectionEventMask::SET_SELECTION_OWNER).ok()?.check().ok()?;
        Some(Self { conn, window, atoms })
    }

    /// The next event before the deadline.
    fn next(&self, deadline: Instant) -> Option<Event> {
        loop {
            if let Some(event) = self.conn.poll_for_event().ok()? {
                return Some(event);
            }
            let left = deadline.checked_duration_since(Instant::now())?;
            // SAFETY: the connection keeps its socket open for as long as it lives.
            let socket = unsafe { BorrowedFd::borrow_raw(self.conn.stream().as_raw_fd()) };
            let left = Timespec { tv_sec: left.as_secs() as i64, tv_nsec: left.subsec_nanos().into() };
            poll(&mut [PollFd::new(&socket, PollFlags::IN)], Some(&left)).ok()?;
        }
    }

    /// Wait until something new was copied. False when nothing was until the deadline.
    pub fn wait_for_change(&mut self, deadline: Instant) -> bool {
        while let Some(event) = self.next(deadline) {
            if matches!(event, Event::XfixesSelectionNotify(e) if e.owner != NONE) {
                return true;
            }
        }
        false
    }

    /// The content in one form.
    fn read(&self, form: Atom, deadline: Instant) -> Option<Vec<u8>> {
        let a = &self.atoms;
        self.conn.delete_property(self.window, a.SIGIL_CLIPBOARD).ok()?;
        self.conn.convert_selection(self.window, a.CLIPBOARD, form, a.SIGIL_CLIPBOARD, CURRENT_TIME).ok()?;
        self.conn.flush().ok()?;
        loop {
            if let Event::SelectionNotify(e) = self.next(deadline)?
                && e.target == form
            {
                if e.property == NONE {
                    return None;
                }
                break;
            }
        }
        let take = || self.conn.get_property(true, self.window, a.SIGIL_CLIPBOARD, AtomEnum::ANY, 0, (MOST / 4) as u32).ok()?.reply().ok();
        let first = take()?;
        if first.type_ != a.INCR {
            return (first.bytes_after == 0).then_some(first.value);
        }
        // Handed over in parts; one with nothing in it is the end.
        let mut all = Vec::new();
        loop {
            if let Event::PropertyNotify(e) = self.next(deadline)?
                && e.atom == a.SIGIL_CLIPBOARD
                && e.state == Property::NEW_VALUE
            {
                let part = take()?;
                if part.value.is_empty() {
                    return Some(all);
                }
                all.extend(part.value);
                if all.len() > MOST {
                    return None;
                }
            }
        }
    }

    pub fn text(&self) -> Option<String> {
        let text = self.read(self.atoms.UTF8_STRING, Instant::now() + AT_MOST)?;
        Some(String::from_utf8_lossy(&text).trim_end_matches('\0').to_owned())
    }

    /// Set aside what is there now.
    pub fn keep(&self) -> Kept {
        self.try_keep(Instant::now() + AT_MOST).unwrap_or_default()
    }

    fn try_keep(&self, deadline: Instant) -> Option<Kept> {
        if self.conn.get_selection_owner(self.atoms.CLIPBOARD).ok()?.reply().ok()?.owner == NONE {
            return None;
        }
        // A program that hangs, or is gone, answers nothing at all.
        let offered = self.read(self.atoms.TARGETS, Instant::now() + ANSWER_AT_MOST)?;
        let offered: Vec<Atom> = offered.as_chunks::<4>().0.iter().map(|b| u32::from_ne_bytes(*b)).collect();
        let forms = FORMS.map(|form| self.conn.intern_atom(false, form.as_bytes()));
        let mut kept = Vec::new();
        for (form, atom) in FORMS.iter().zip(forms) {
            let atom = atom.ok()?.reply().ok()?.atom;
            if offered.contains(&atom)
                && let Some(content) = self.read(atom, deadline)
            {
                kept.push(((*form).to_owned(), content));
            }
        }
        Some(Kept(kept))
    }

    /// Hand `content` out to whoever asks, until something else is copied.
    fn serve(&self, content: &[(Atom, Vec<u8>)]) {
        while let Ok(event) = self.conn.wait_for_event() {
            match event {
                Event::SelectionClear(e) if e.selection == self.atoms.CLIPBOARD => return,
                Event::SelectionRequest(e) => {
                    let property = if e.property == NONE { e.target } else { e.property };
                    let done = self.answer(&e, property, content).is_some();
                    let answer = SelectionNotifyEvent {
                        response_type: SELECTION_NOTIFY_EVENT,
                        sequence: 0,
                        time: e.time,
                        requestor: e.requestor,
                        selection: e.selection,
                        target: e.target,
                        property: if done { property } else { NONE },
                    };
                    self.conn.send_event(false, e.requestor, EventMask::NO_EVENT, answer).ok();
                    self.conn.flush().ok();
                }
                _ => {}
            }
        }
    }

    fn answer(&self, e: &SelectionRequestEvent, property: Atom, content: &[(Atom, Vec<u8>)]) -> Option<()> {
        if e.target == self.atoms.TARGETS {
            let forms: Vec<Atom> = content.iter().map(|(form, _)| *form).chain([self.atoms.TARGETS]).collect();
            self.conn.change_property32(PropMode::REPLACE, e.requestor, property, AtomEnum::ATOM, &forms).ok()?;
            return Some(());
        }
        let (form, bytes) = content.iter().find(|(form, _)| *form == e.target)?;
        self.conn.change_property8(PropMode::REPLACE, e.requestor, property, *form, bytes).ok()?.check().ok()
    }
}

/// The number of the last content Sigil put on the clipboard.
static LAST: AtomicU64 = AtomicU64::new(0);

/// Something Sigil put on the clipboard.
pub struct Offer {
    number: u64,
    stands: Arc<AtomicBool>,
}

impl Offer {
    /// It is still what is on the clipboard.
    pub fn stands(&self) -> bool {
        self.stands.load(Ordering::Acquire)
    }

    pub fn replaced_by_own(&self) -> bool {
        LAST.load(Ordering::Acquire) != self.number
    }
}

/// Put `kept` on the clipboard. With nothing in it, what is there now stays. A thread hands it
/// out, asleep until somebody pastes, and is gone with the next copy.
pub fn offer(kept: Kept) -> Option<Offer> {
    if kept.0.is_empty() {
        return None;
    }
    let clip = Clipboard::open()?;
    let conn = &clip.conn;
    let most = conn.maximum_request_bytes() - 64;
    let mut content = Vec::new();
    for (form, bytes) in kept.0 {
        if bytes.len() <= most {
            content.push((conn.intern_atom(false, form.as_bytes()).ok()?.reply().ok()?.atom, bytes));
        }
    }
    conn.set_selection_owner(clip.window, clip.atoms.CLIPBOARD, CURRENT_TIME).ok()?;
    if conn.get_selection_owner(clip.atoms.CLIPBOARD).ok()?.reply().ok()?.owner != clip.window {
        return None;
    }
    let offer = Offer { number: LAST.fetch_add(1, Ordering::AcqRel) + 1, stands: Arc::new(AtomicBool::new(true)) };
    let stands = offer.stands.clone();
    let serving = std::thread::Builder::new().name("sigil-clipboard".into()).stack_size(128 << 10).spawn(move || {
        clip.serve(&content);
        stands.store(false, Ordering::Release);
    });
    serving.ok().map(|_| offer)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Uses the real clipboard (and puts it back), so it is run by hand:
    /// `cargo test -p sigil-overlay-win the_clipboard -- --ignored`.
    #[test]
    #[ignore = "uses the clipboard"]
    fn the_clipboard_comes_back_as_it_was() {
        let mut clip = Clipboard::open().unwrap();
        let before = clip.keep();
        let soon = || Instant::now() + Duration::from_millis(500);
        let first = offer(Kept::of_text("Item Class: Rings\n\u{e9}")).unwrap();
        assert!(clip.wait_for_change(soon()));
        assert_eq!(clip.text().as_deref(), Some("Item Class: Rings\n\u{e9}"));
        let picture = Kept(vec![("image/png".into(), vec![7; 3 << 20])]);
        offer(picture).unwrap();
        assert!(clip.wait_for_change(soon()) && first.replaced_by_own());
        assert_eq!(clip.text(), None);
        let kept = clip.keep();
        offer(Kept::of_text("x")).unwrap();
        offer(kept).unwrap();
        let back = clip.keep();
        assert!(back.0.iter().any(|(form, bytes)| form == "image/png" && *bytes == vec![7; 3 << 20]));
        offer(before);
    }
}
