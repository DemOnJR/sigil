//! Global shortcuts: which key combination triggers which action, registered with the OS so
//! they work while the game has focus. They are held only while the game (or Sigil's own
//! price window) is in front: on the desktop or in any other program every key is the
//! user's again. Changing a shortcut re-registers it immediately.

use std::collections::HashMap;

use global_hotkey::GlobalHotKeyManager;
use global_hotkey::hotkey::HotKey;
use gpui::{Global, Keystroke};

use crate::config::Config;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Action {
    PriceCheck,
    PriceCheckAdvanced,
    Hideout,
    Snapshot,
}

impl Action {
    pub const ALL: [Action; 4] = [Action::PriceCheck, Action::PriceCheckAdvanced, Action::Hideout, Action::Snapshot];

    pub fn label(self) -> &'static str {
        match self {
            Action::PriceCheck => "Price check",
            Action::PriceCheckAdvanced => "Price check (advanced copy)",
            Action::Hideout => "Go to hideout",
            Action::Snapshot => "Save a screenshot for diagnosis",
        }
    }

    pub fn spec(self, config: &Config) -> &str {
        match self {
            Action::PriceCheck => &config.hotkey_price_check,
            Action::PriceCheckAdvanced => &config.hotkey_price_check_advanced,
            Action::Hideout => &config.hotkey_hideout,
            Action::Snapshot => &config.hotkey_snapshot,
        }
    }

    pub fn spec_mut(self, config: &mut Config) -> &mut String {
        match self {
            Action::PriceCheck => &mut config.hotkey_price_check,
            Action::PriceCheckAdvanced => &mut config.hotkey_price_check_advanced,
            Action::Hideout => &mut config.hotkey_hideout,
            Action::Snapshot => &mut config.hotkey_snapshot,
        }
    }
}

/// The OS registrations. Lives on the UI thread, whose message loop delivers the presses.
pub struct Hotkeys {
    manager: GlobalHotKeyManager,
    /// The shortcuts of the settings that are valid and free, held or not.
    wanted: Vec<HotKey>,
    /// Whether the shortcuts are held right now (see `set_live`).
    live: bool,
    registered: Vec<HotKey>,
    actions: HashMap<u32, Action>,
    /// Shortcuts whose combination contains Alt: the game then copies the advanced text anyway.
    with_alt: HashMap<u32, bool>,
    /// Escape, taken only while an unpinned price popup is on screen (see `set_escape`).
    escape: Option<HotKey>,
}

impl Global for Hotkeys {}

impl Hotkeys {
    pub fn new() -> Self {
        Self {
            manager: GlobalHotKeyManager::new().expect("global hotkeys"),
            wanted: Vec::new(),
            live: false,
            registered: Vec::new(),
            actions: HashMap::new(),
            with_alt: HashMap::new(),
            escape: None,
        }
    }

    /// Escape closes the price popup. The key is taken from the game only while an unpinned
    /// popup is showing: that one press closes the popup, every other reaches the game.
    pub fn set_escape(&mut self, on: bool) {
        match (on, self.escape) {
            // Never outside the game: there the key is the user's.
            (true, None) if !self.live => {}
            (true, None) => {
                let key = HotKey::new(None, global_hotkey::hotkey::Code::Escape);
                match self.manager.register(key) {
                    Ok(()) => self.escape = Some(key),
                    // Another overlay holds the key: the popup then watches it being pressed.
                    Err(err) => tracing::debug!(%err, "Escape is held by another program"),
                }
            }
            (false, Some(key)) => {
                self.manager.unregister(key).ok();
                self.escape = None;
            }
            _ => {}
        }
    }

    /// Whether Escape is ours: when another program holds it, the popup watches the key instead.
    pub fn escape_taken(&self) -> bool {
        self.escape.is_some()
    }

    pub fn is_escape(&self, id: u32) -> bool {
        self.escape.is_some_and(|k| k.id() == id)
    }

    /// Replace every registration with the ones in `config`. Returns a message per shortcut
    /// that could not be registered (taken by another program, or invalid).
    pub fn apply(&mut self, config: &Config) -> Vec<String> {
        self.suspend();
        let mut problems = Vec::new();
        for action in Action::ALL {
            let spec = action.spec(config).trim();
            if spec.is_empty() {
                continue;
            }
            let Ok(hotkey) = spec.parse::<HotKey>() else {
                problems.push(format!("{}: “{spec}” is not a valid shortcut", action.label()));
                continue;
            };
            if self.actions.contains_key(&hotkey.id()) {
                problems.push(format!("{}: {} is already used by another action", action.label(), display(spec)));
                continue;
            }
            // Registered even when not held, to learn now whether another program has the key.
            match self.manager.register(hotkey) {
                Ok(()) => {
                    self.wanted.push(hotkey);
                    if self.live {
                        self.registered.push(hotkey);
                    } else {
                        self.manager.unregister(hotkey).ok();
                    }
                    self.actions.insert(hotkey.id(), action);
                    self.with_alt.insert(hotkey.id(), spec.contains("Alt"));
                }
                Err(err) => problems.push(format!("{}: {} is taken by another program ({err})", action.label(), display(spec))),
            }
        }
        for p in &problems {
            tracing::warn!("{p}");
        }
        problems
    }

    /// Hold the shortcuts (`true`: the game or the price window is in front) or give the keys
    /// back to whatever program the user is in.
    pub fn set_live(&mut self, live: bool) {
        if live == self.live {
            return;
        }
        self.live = live;
        if live {
            for key in self.wanted.clone() {
                match self.manager.register(key) {
                    Ok(()) => self.registered.push(key),
                    Err(err) => tracing::debug!(%err, "a shortcut is held by another program right now"),
                }
            }
        } else {
            if !self.registered.is_empty() {
                self.manager.unregister_all(&self.registered).ok();
            }
            self.registered.clear();
            // Escape too: the popup asks for it again when it is back on screen.
            self.set_escape(false);
        }
    }

    /// Release every shortcut (while the user records a new one, so the keys reach the window).
    pub fn suspend(&mut self) {
        if !self.registered.is_empty() {
            self.manager.unregister_all(&self.registered).ok();
        }
        self.wanted.clear();
        self.registered.clear();
        self.actions.clear();
        self.with_alt.clear();
    }

    pub fn action(&self, id: u32) -> Option<(Action, bool)> {
        self.actions.get(&id).map(|a| (*a, self.with_alt.get(&id).copied().unwrap_or(false)))
    }
}

/// Convert a key press recorded in the settings window to `global-hotkey` syntax
/// (e.g. `Alt+KeyE`). `None` for keys the OS hotkey API can't use.
pub fn spec_from_keystroke(k: &Keystroke) -> Option<String> {
    let key = k.key.as_str();
    let code = match key {
        k if k.len() == 1 && k.as_bytes()[0].is_ascii_alphabetic() => format!("Key{}", k.to_ascii_uppercase()),
        k if k.len() == 1 && k.as_bytes()[0].is_ascii_digit() => format!("Digit{k}"),
        k if k.starts_with('f') && k[1..].parse::<u8>().is_ok_and(|n| (1..=24).contains(&n)) => k.to_ascii_uppercase(),
        "space" => "Space".into(),
        "enter" => "Enter".into(),
        "tab" => "Tab".into(),
        "backspace" => "Backspace".into(),
        "delete" => "Delete".into(),
        "insert" => "Insert".into(),
        "home" => "Home".into(),
        "end" => "End".into(),
        "pageup" => "PageUp".into(),
        "pagedown" => "PageDown".into(),
        "up" => "ArrowUp".into(),
        "down" => "ArrowDown".into(),
        "left" => "ArrowLeft".into(),
        "right" => "ArrowRight".into(),
        "-" => "Minus".into(),
        "=" => "Equal".into(),
        "[" => "BracketLeft".into(),
        "]" => "BracketRight".into(),
        "\\" => "Backslash".into(),
        ";" => "Semicolon".into(),
        "'" => "Quote".into(),
        "," => "Comma".into(),
        "." => "Period".into(),
        "/" => "Slash".into(),
        "`" => "Backquote".into(),
        _ => return None,
    };
    let m = &k.modifiers;
    let mut parts = Vec::new();
    if m.control {
        parts.push("Control");
    }
    if m.alt {
        parts.push("Alt");
    }
    if m.shift {
        parts.push("Shift");
    }
    if m.platform {
        parts.push("Super");
    }
    let mut spec = parts.join("+");
    if !spec.is_empty() {
        spec.push('+');
    }
    spec.push_str(&code);
    spec.parse::<HotKey>().is_ok().then_some(spec)
}

/// Human-readable form of a shortcut: `Alt+KeyE` → `Alt + E`.
pub fn display(spec: &str) -> String {
    if spec.trim().is_empty() {
        return "Not set".into();
    }
    spec.split('+')
        .map(|part| {
            let part = part.trim();
            if let Some(rest) = part.strip_prefix("Key") {
                return rest.to_owned();
            }
            if let Some(rest) = part.strip_prefix("Digit") {
                return rest.to_owned();
            }
            match part {
                "Control" => "Ctrl",
                "Super" => "Win",
                "ArrowUp" => "↑",
                "ArrowDown" => "↓",
                "ArrowLeft" => "←",
                "ArrowRight" => "→",
                "Minus" => "-",
                "Equal" => "=",
                "BracketLeft" => "[",
                "BracketRight" => "]",
                "Backslash" => "\\",
                "Semicolon" => ";",
                "Quote" => "'",
                "Comma" => ",",
                "Period" => ".",
                "Slash" => "/",
                "Backquote" => "`",
                other => other,
            }
            .to_owned()
        })
        .collect::<Vec<_>>()
        .join(" + ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::Modifiers;

    fn ks(key: &str, alt: bool, control: bool, shift: bool) -> Keystroke {
        Keystroke {
            modifiers: Modifiers { alt, control, shift, ..Default::default() },
            key: key.into(),
            key_char: None,
        }
    }

    #[test]
    fn keystrokes_become_hotkey_specs() {
        assert_eq!(spec_from_keystroke(&ks("e", true, false, false)).as_deref(), Some("Alt+KeyE"));
        assert_eq!(spec_from_keystroke(&ks("f5", false, false, false)).as_deref(), Some("F5"));
        assert_eq!(spec_from_keystroke(&ks("3", false, true, true)).as_deref(), Some("Control+Shift+Digit3"));
        assert_eq!(spec_from_keystroke(&ks("`", false, true, false)).as_deref(), Some("Control+Backquote"));
        assert_eq!(spec_from_keystroke(&ks("escape", false, false, false)), None);
    }

    #[test]
    fn specs_display_nicely() {
        assert_eq!(display("Alt+KeyE"), "Alt + E");
        assert_eq!(display("Control+Shift+Digit3"), "Ctrl + Shift + 3");
        assert_eq!(display(""), "Not set");
    }
}
