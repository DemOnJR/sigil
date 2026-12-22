//! Which program is in front: the game, one of Sigil's windows or something else. Windows
//! reports every change (see `sigil_overlay_win::watch_input`), and whatever depends on it
//! waits here instead of asking again and again.

use std::sync::{LazyLock, OnceLock};
use std::thread::Thread;

use tokio::sync::watch;

static CHANGES: LazyLock<watch::Sender<u64>> = LazyLock::new(|| watch::Sender::new(0));

/// A thread that waits by being parked: the scanner.
static PARKED: OnceLock<Thread> = OnceLock::new();

/// Another window came to the front.
pub fn changed() {
    CHANGES.send_modify(|n| *n += 1);
    if let Some(thread) = PARKED.get() {
        thread.unpark();
    }
}

/// Changes whenever another window comes to the front.
pub fn changes() -> watch::Receiver<u64> {
    CHANGES.subscribe()
}

/// From now on every change ends a `std::thread::park` of the calling thread. For one thread.
pub fn wake_this_thread() {
    PARKED.set(std::thread::current()).ok();
}
