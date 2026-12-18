//! User settings, stored as TOML in the platform config directory
//! (`%APPDATA%\sigil\config.toml` on Windows).

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// League to price in. Empty = the most active league reported by the price API.
    pub league: String,
    /// Base URL of the Sigil price API.
    pub api_url: String,
    /// Price check with Alt + left click on an item (the click is not passed to the game).
    pub price_check_alt_click: bool,
    /// Optional keyboard hotkeys, in `global-hotkey` syntax; empty = off.
    pub hotkey_price_check: String,
    pub hotkey_price_check_advanced: String,
    pub hotkey_hideout: String,
    /// Saves the game picture (without Sigil's labels) to the diagnostics folder.
    pub hotkey_snapshot: String,
    /// Live trade search for items that have no cached price (rares, magic items).
    /// Uses the official trade site from your own IP; see the README before enabling.
    pub trade_search: bool,
    /// Which listings the trade search returns; Instant Buyout by default.
    pub trade_status: sigil_trade::TradeStatus,
    /// Extra width and height (logical px) the player gave the price popup by dragging its
    /// edges; 0 = the compact size.
    pub popup_extra: [f32; 2],
    /// Extra width (logical px) the player gave the item card on the popup's left.
    pub popup_card_extra: f32,
    /// Where the player dragged the price popup to, from the game's top-left corner
    /// (physical px); unset = top middle.
    pub popup_at: Option<[i32; 2]>,
    /// The strip at the bottom of the game with the Mirror and Divine rates.
    pub rates_bar: bool,
    /// Whether that strip is unfolded (its own button folds it).
    pub rates_bar_open: bool,
    /// How the price popup prefills each mod's Min: Exact, −10%, −50% or Any.
    pub popup_mode: PopupMode,
    /// The price popup's last choice of how new listings may be and what they are priced
    /// in (the trade site's names; empty for any). Kept from one item to the next.
    pub popup_listed: String,
    pub popup_priced: String,
    /// Price tablets and waystones from their tooltip (one trade search per item).
    pub tooltip_prices: bool,
    /// Upload the summary of each live trade search (prices and counts only) so other Sigil
    /// users get the same search from the API. Reading shared checks always works.
    pub share_checks: bool,
    /// Show prices on items in the Ritual window, inventory and stash (screen recognition).
    pub screen_prices: bool,
    /// Where those labels are drawn: each place is always on, only under the mouse, or off.
    pub labels_inventory: Show,
    pub labels_equipment: Show,
    pub labels_stash: Show,
    pub labels_guild_stash: Show,
    /// Merchants, vendors, the Ritual window and every other window with items.
    pub labels_other: Show,
    /// Let screen sharing and recordings (Discord, OBS) see Sigil's labels. The game is then
    /// read from its own window instead of the screen, so the labels never get in the way.
    pub visible_on_screen_share: bool,
    /// Currency of the prices drawn on items.
    pub price_unit: PriceUnit,
    /// Download and install new builds by itself (restarts Sigil when the game popup is closed).
    pub auto_update: bool,
    /// Start Sigil when you sign in to Windows (an entry under HKCU\...\Run).
    pub start_with_windows: bool,
    /// Contact sent in the User-Agent to the trade site, as GGG asks of every tool.
    pub contact: String,
    /// Set only in memory on the very first start, to show the settings window once.
    #[serde(skip)]
    pub first_run: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            league: String::new(),
            api_url: "https://poe2.pbcv.dev".to_owned(),
            price_check_alt_click: false,
            hotkey_price_check: "Alt+KeyE".to_owned(),
            hotkey_price_check_advanced: String::new(),
            hotkey_hideout: "F5".to_owned(),
            hotkey_snapshot: "Control+Alt+KeyF".to_owned(),
            trade_search: true,
            trade_status: sigil_trade::TradeStatus::Securable,
            popup_extra: [0.0, 0.0],
            popup_card_extra: 0.0,
            popup_at: None,
            rates_bar: true,
            rates_bar_open: true,
            popup_mode: PopupMode::Minus10,
            popup_listed: String::new(),
            popup_priced: String::new(),
            tooltip_prices: true,
            share_checks: true,
            screen_prices: true,
            labels_inventory: Show::Always,
            labels_equipment: Show::Always,
            labels_stash: Show::Always,
            labels_guild_stash: Show::Always,
            labels_other: Show::Always,
            price_unit: PriceUnit::Auto,
            visible_on_screen_share: true,
            auto_update: true,
            // Off here so an existing config.toml without the key keeps its state; a new
            // install turns it on in `load`.
            start_with_windows: false,
            contact: "https://poe2.pbcv.dev".to_owned(),
            first_run: false,
        }
    }
}

/// When the labels of one place are drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Show {
    #[default]
    Always,
    /// Only on the item under the mouse.
    Hover,
    Off,
}

impl Show {
    pub const ALL: [(Show, &'static str); 3] = [(Show::Always, "On"), (Show::Hover, "Hover"), (Show::Off, "Off")];
}

/// These settings were on/off switches first: `true` and `false` still read.
impl<'de> Deserialize<'de> for Show {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Switch(bool),
            Text(String),
        }
        Ok(match Raw::deserialize(d)? {
            Raw::Switch(false) => Show::Off,
            Raw::Text(t) if t == "off" => Show::Off,
            Raw::Text(t) if t == "hover" => Show::Hover,
            _ => Show::Always,
        })
    }
}

/// Currency of the prices drawn on items; every price ends in its letter (`E`, `D`, `C`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PriceUnit {
    /// Exalted up to 100 exalted, divine above.
    #[default]
    Auto,
    Divine,
    Exalted,
    Chaos,
}

impl PriceUnit {
    pub const ALL: [PriceUnit; 4] = [PriceUnit::Auto, PriceUnit::Exalted, PriceUnit::Chaos, PriceUnit::Divine];

    pub fn label(self) -> &'static str {
        match self {
            PriceUnit::Auto => "Auto",
            PriceUnit::Divine => "Divine",
            PriceUnit::Exalted => "Exalted",
            PriceUnit::Chaos => "Chaos",
        }
    }
}

/// How the price popup prefills each mod's Min field.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PopupMode {
    /// The rolled value itself: listings at least as good.
    Exact,
    /// 90% of the rolled value.
    #[default]
    Minus10,
    /// 50% of the rolled value.
    Minus50,
    /// The mod only has to be present: no minimum.
    Any,
}

impl PopupMode {
    pub const ALL: [PopupMode; 4] = [PopupMode::Exact, PopupMode::Minus10, PopupMode::Minus50, PopupMode::Any];

    pub fn tolerance(self) -> Option<f64> {
        match self {
            PopupMode::Exact => Some(0.0),
            PopupMode::Minus10 => Some(0.1),
            PopupMode::Minus50 => Some(0.5),
            PopupMode::Any => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            PopupMode::Exact => "Exact",
            PopupMode::Minus10 => "−10%",
            PopupMode::Minus50 => "−50%",
            PopupMode::Any => "Any",
        }
    }
}

pub fn dir() -> PathBuf {
    directories::ProjectDirs::from("", "", "sigil")
        .map(|d| d.config_dir().to_owned())
        .unwrap_or_else(|| PathBuf::from("."))
}

impl Config {
    /// Load the config, writing the defaults on first run so users can find and edit it.
    pub fn load() -> Self {
        let path = dir().join("config.toml");
        match std::fs::read_to_string(&path) {
            Ok(text) => {
                let mut config: Self = toml::from_str(&text).unwrap_or_else(|err| {
                    tracing::warn!(%err, "invalid config.toml, using defaults");
                    Self::default()
                });
                // Earlier defaults (Ctrl+D, then Alt+click) move to the current one: Alt+E.
                let old_default = config.hotkey_price_check == "Control+KeyD"
                    || (config.hotkey_price_check.is_empty() && config.price_check_alt_click);
                if old_default {
                    config.hotkey_price_check = "Alt+KeyE".to_owned();
                    config.hotkey_price_check_advanced.clear();
                    config.price_check_alt_click = false;
                    std::fs::write(&path, toml::to_string_pretty(&config).unwrap_or_default()).ok();
                }
                config
            }
            Err(_) => {
                let mut config = Self::default();
                config.first_run = true;
                config.start_with_windows = true;
                if std::fs::create_dir_all(dir()).is_ok() {
                    std::fs::write(&path, toml::to_string_pretty(&config).unwrap_or_default()).ok();
                }
                config
            }
        }
    }

    /// Write the settings back to config.toml.
    pub fn save(&self) {
        let path = dir().join("config.toml");
        if std::fs::create_dir_all(dir()).is_ok() {
            if let Err(err) = std::fs::write(&path, toml::to_string_pretty(self).unwrap_or_default()) {
                tracing::warn!(%err, "could not save config.toml");
            }
        }
    }

    pub fn user_agent(&self) -> String {
        format!("Sigil/{} (contact: {})", env!("CARGO_PKG_VERSION"), self.contact)
    }
}

#[cfg(test)]
mod show_tests {
    use super::{Config, Show};

    #[test]
    fn old_switches_still_read() {
        let c: Config = toml::from_str("labels_inventory = false\nlabels_stash = true\nlabels_other = \"hover\"").unwrap();
        assert_eq!((c.labels_inventory, c.labels_stash, c.labels_other, c.labels_equipment), (Show::Off, Show::Always, Show::Hover, Show::Always));
        let back: Config = toml::from_str(&toml::to_string(&c).unwrap()).unwrap();
        assert_eq!((back.labels_inventory, back.labels_other), (Show::Off, Show::Hover));
    }
}
