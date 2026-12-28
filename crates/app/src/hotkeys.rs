//! Global shortcuts: which key combination triggers which action, registered with the OS so
//! they work while the game has focus. They are held only while the game (or Sigil's own
//! price window) is in front: on the desktop or in any other program every key is the
//! user's again. Changing a shortcut re-registers it immediately.

use gpui::{Global, Keystroke};
use sigil_overlay_win::keys::{Keys, Shortcut};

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

/// Escape's number among the shortcuts held; an action's is its place in `Action::ALL`, from 1.
const ESCAPE: u32 = 100;

/// The shortcuts held for Sigil. Lives on the UI thread, whose message loop delivers the presses.
pub struct Hotkeys {
    keys: Keys,
    /// The shortcuts of the settings that are valid and free, held or not.
    wanted: Vec<(u32, Shortcut)>,
    /// Whether the shortcuts are held right now (see `set_live`).
    live: bool,
    held: Vec<u32>,
    /// Escape, taken only while an unpinned price popup is on screen (see `set_escape`).
    escape_wanted: bool,
    escape_held: bool,
}

impl Global for Hotkeys {}

impl Hotkeys {
    /// `on_press` gets the number of a shortcut (see `action`) each time it is pressed.
    pub fn new(on_press: impl Fn(u32) + Send + Sync + 'static) -> Self {
        Self {
            keys: Keys::new(on_press).expect("a window for the shortcuts"),
            wanted: Vec::new(),
            live: false,
            held: Vec::new(),
            escape_wanted: false,
            escape_held: false,
        }
    }

    /// Escape closes the price popup. The key is taken from the game only while an unpinned
    /// popup is showing: that one press closes the popup, every other reaches the game.
    pub fn set_escape(&mut self, on: bool) {
        self.escape_wanted = on;
        self.follow_escape();
    }

    /// Hold Escape while it is wanted, but never outside the game: there the key is the user's.
    fn follow_escape(&mut self) {
        let hold = self.escape_wanted && self.live;
        if hold && !self.escape_held {
            match self.keys.hold(ESCAPE, Shortcut { key: 0x1b, ..Shortcut::default() }) {
                Ok(()) => self.escape_held = true,
                // Another overlay holds the key: the popup then watches it being pressed.
                Err(err) => tracing::debug!(%err, "Escape is held by another program"),
            }
        } else if !hold && self.escape_held {
            self.keys.give_back(ESCAPE);
            self.escape_held = false;
        }
    }

    /// Whether Escape is ours: when another program holds it, the popup watches the key instead.
    pub fn escape_taken(&self) -> bool {
        self.escape_held
    }

    pub fn is_escape(&self, id: u32) -> bool {
        id == ESCAPE
    }

    /// Replace every registration with the ones in `config`. Returns a message per shortcut
    /// that could not be registered (taken by another program, or invalid).
    pub fn apply(&mut self, config: &Config) -> Vec<String> {
        self.suspend();
        let mut problems = Vec::new();
        for (id, action) in (1..).zip(Action::ALL) {
            let spec = action.spec(config).trim();
            if spec.is_empty() {
                continue;
            }
            let Some(shortcut) = parse(spec) else {
                problems.push(format!("{}: “{spec}” is not a valid shortcut", action.label()));
                continue;
            };
            if self.wanted.iter().any(|(_, s)| *s == shortcut) {
                problems.push(format!("{}: {} is already used by another action", action.label(), display(spec)));
                continue;
            }
            // Registered even when not held, to learn now whether another program has the key.
            match self.keys.hold(id, shortcut) {
                Ok(()) => {
                    self.wanted.push((id, shortcut));
                    if self.live {
                        self.held.push(id);
                    } else {
                        self.keys.give_back(id);
                    }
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
            for &(id, shortcut) in &self.wanted {
                match self.keys.hold(id, shortcut) {
                    Ok(()) => self.held.push(id),
                    Err(err) => tracing::debug!(%err, "a shortcut is held by another program right now"),
                }
            }
        } else {
            self.give_back_all();
        }
        self.follow_escape();
    }

    fn give_back_all(&mut self) {
        for id in self.held.drain(..) {
            self.keys.give_back(id);
        }
    }

    /// Release every shortcut (while the user records a new one, so the keys reach the window).
    pub fn suspend(&mut self) {
        self.give_back_all();
        self.wanted.clear();
    }

    /// The action of a shortcut that was pressed, and whether Alt is part of it: the game then
    /// copies the advanced text anyway.
    pub fn action(&self, id: u32) -> Option<(Action, bool)> {
        let (_, shortcut) = self.wanted.iter().find(|(i, _)| *i == id)?;
        Some((*Action::ALL.get(id as usize - 1)?, shortcut.alt))
    }
}

/// A shortcut as the settings file has it: keys joined by `+`, the one that is not a modifier
/// last (`Alt+KeyE`, `Control+Shift+Digit3`, `F5`).
fn parse(spec: &str) -> Option<Shortcut> {
    let mut parts: Vec<&str> = spec.split('+').map(str::trim).collect();
    let mut shortcut = Shortcut { key: key_number(parts.pop()?)?, ..Shortcut::default() };
    for part in parts {
        match part.to_ascii_uppercase().as_str() {
            "CONTROL" | "CTRL" | "COMMANDORCONTROL" | "COMMANDORCTRL" | "CMDORCTRL" | "CMDORCONTROL" => shortcut.control = true,
            "ALT" | "OPTION" => shortcut.alt = true,
            "SHIFT" => shortcut.shift = true,
            "SUPER" | "COMMAND" | "CMD" => shortcut.windows = true,
            _ => return None,
        }
    }
    Some(shortcut)
}

/// The Windows number (virtual-key code) of a key by its name in the settings file.
fn key_number(name: &str) -> Option<u16> {
    let name = name.to_ascii_uppercase();
    let rest = |start: &str| name.strip_prefix(start);
    let number = |start: &str| rest(start).and_then(|n| n.parse::<u16>().ok());
    // A letter's or a digit's number is its own.
    if let [c @ (b'A'..=b'Z' | b'0'..=b'9')] = rest("KEY").or(rest("DIGIT")).unwrap_or(&name).as_bytes() {
        return Some(u16::from(*c));
    }
    if let Some(n @ 1..=24) = number("F") {
        return Some(0x6f + n);
    }
    if let Some(n @ 0..=9) = number("NUMPAD").or(number("NUM")) {
        return Some(0x60 + n);
    }
    Some(match name.as_str() {
        "BACKSPACE" => 0x08,
        "TAB" => 0x09,
        "ENTER" | "NUMPADENTER" | "NUMENTER" => 0x0d,
        "PAUSE" | "PAUSEBREAK" | "MEDIAPAUSE" => 0x13,
        "CAPSLOCK" => 0x14,
        "ESCAPE" | "ESC" => 0x1b,
        "SPACE" => 0x20,
        "PAGEUP" => 0x21,
        "PAGEDOWN" => 0x22,
        "END" => 0x23,
        "HOME" => 0x24,
        "ARROWLEFT" | "LEFT" => 0x25,
        "ARROWUP" | "UP" => 0x26,
        "ARROWRIGHT" | "RIGHT" => 0x27,
        "ARROWDOWN" | "DOWN" => 0x28,
        "PRINTSCREEN" => 0x2c,
        "INSERT" => 0x2d,
        "DELETE" => 0x2e,
        "NUMPADMULTIPLY" | "NUMMULTIPLY" => 0x6a,
        "NUMPADADD" | "NUMADD" | "NUMPADPLUS" | "NUMPLUS" => 0x6b,
        "NUMPADSUBTRACT" | "NUMSUBTRACT" => 0x6d,
        "NUMPADDECIMAL" | "NUMDECIMAL" => 0x6e,
        "NUMPADDIVIDE" | "NUMDIVIDE" => 0x6f,
        "NUMLOCK" => 0x90,
        "SCROLLLOCK" => 0x91,
        "AUDIOVOLUMEMUTE" | "VOLUMEMUTE" => 0xad,
        "AUDIOVOLUMEDOWN" | "VOLUMEDOWN" => 0xae,
        "AUDIOVOLUMEUP" | "VOLUMEUP" => 0xaf,
        "MEDIATRACKNEXT" => 0xb0,
        "MEDIATRACKPREV" | "MEDIATRACKPREVIOUS" => 0xb1,
        "MEDIASTOP" => 0xb2,
        "MEDIAPLAYPAUSE" => 0xb3,
        "MEDIAPLAY" => 0xfa,
        "SEMICOLON" | ";" => 0xba,
        "EQUAL" | "=" => 0xbb,
        "COMMA" | "," => 0xbc,
        "MINUS" | "-" => 0xbd,
        "PERIOD" | "." => 0xbe,
        "SLASH" | "/" => 0xbf,
        "BACKQUOTE" | "`" => 0xc0,
        "BRACKETLEFT" | "[" => 0xdb,
        "BACKSLASH" | "\\" => 0xdc,
        "BRACKETRIGHT" | "]" => 0xdd,
        "QUOTE" | "'" => 0xde,
        _ => return None,
    })
}

/// Convert a key press recorded in the settings window to the settings file's form
/// (e.g. `Alt+KeyE`). `None` for keys that can't be a shortcut.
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
    parse(&spec).is_some().then_some(spec)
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
    fn specs_name_keys() {
        let plain = Shortcut::default();
        assert_eq!(parse("Alt+KeyE"), Some(Shortcut { alt: true, key: 0x45, ..plain }));
        assert_eq!(parse("ctrl + shift + 3"), Some(Shortcut { control: true, shift: true, key: 0x33, ..plain }));
        assert_eq!(parse("Super+ArrowUp"), Some(Shortcut { windows: true, key: 0x26, ..plain }));
        assert_eq!(parse("F5"), Some(Shortcut { key: 0x74, ..plain }));
        assert_eq!(parse("F24"), Some(Shortcut { key: 0x87, ..plain }));
        assert_eq!(parse("Numpad7"), Some(Shortcut { key: 0x67, ..plain }));
        assert_eq!(parse("Control+Backslash"), Some(Shortcut { control: true, key: 0xdc, ..plain }));
        // Everything the recorder can produce is understood.
        for key in ["f", "7", "f13", "space", "enter", "tab", "pageup", "left", "-", "=", "[", "]", "\\", ";", "'", ",", ".", "/", "`"] {
            assert!(spec_from_keystroke(&ks(key, true, false, false)).is_some(), "{key}");
        }
        for wrong in ["", "Alt", "Alt+", "KeyE+Alt", "Alt+KeyE+KeyF", "F25", "F0", "KeyEE", "Numpad12", "Hyper+KeyE"] {
            assert_eq!(parse(wrong), None, "{wrong}");
        }
    }

    #[test]
    fn specs_display_nicely() {
        assert_eq!(display("Alt+KeyE"), "Alt + E");
        assert_eq!(display("Control+Shift+Digit3"), "Ctrl + Shift + 3");
        assert_eq!(display(""), "Not set");
    }
}
