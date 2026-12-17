//! Wire types shared by the Sigil overlay (client) and the Sigil price API (server).
//!
//! Everything on the wire is encoded with [postcard], a compact binary serde format.
//! A single price record is ~20 bytes, versus ~200 bytes as JSON.

use serde::{Deserialize, Serialize};

/// `Content-Type` used for every binary response of the price API.
pub const MEDIA_TYPE: &str = "application/x-sigil-postcard";

/// API version prefix; bump when the wire format changes incompatibly.
pub const API_PREFIX: &str = "/v1";

/// Maximum number of ids accepted by the batch endpoint.
pub const MAX_BATCH: usize = 256;

/// Stable numeric id of an item, derived from its in-game display name.
///
/// Both the server (from GGG metadata → name) and the client (from the copied item text)
/// compute the same id, so no lookup table needs to be downloaded by the overlay.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ItemId(pub u64);

impl ItemId {
    /// Derive the id from an item name such as `"Exalted Orb"` or `"Uncut Skill Gem (Level 20)"`.
    /// Case and surrounding/duplicate whitespace are ignored.
    pub fn from_name(name: &str) -> Self {
        // FNV-1a 64: tiny, fast, deterministic across platforms and versions.
        // Words are joined by single spaces, so leading/trailing/duplicate whitespace is ignored.
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        let mut feed = |byte: u8| {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        };
        for (i, word) in name.split_whitespace().enumerate() {
            if i > 0 {
                feed(b' ');
            }
            for lower in word.chars().flat_map(char::to_lowercase) {
                let mut buf = [0u8; 4];
                lower.encode_utf8(&mut buf).bytes().for_each(&mut feed);
            }
        }
        ItemId(hash)
    }
}

/// Price of one item in one league, aggregated over the server's rolling window.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Price {
    pub item: ItemId,
    /// Value of one unit, in Exalted Orbs.
    pub exalted: f32,
    /// Value of one unit, in Divine Orbs.
    pub divine: f32,
    /// Units traded through the in-game Currency Exchange in the window.
    pub volume: u32,
    /// Relative change of the Exalted value versus the previous window (0.05 = +5%).
    pub change: f32,
    /// Where the price comes from (shown in the UI, so users know what they are looking at).
    pub source: Source,
    /// Unix time (seconds) of the newest data behind this price; drives the freshness dot.
    pub as_of: u64,
}

impl Price {
    pub fn tier(&self) -> Tier {
        Tier::of(self.exalted, self.divine)
    }

    pub fn freshness(&self, now: u64) -> Freshness {
        Freshness::of_age(now.saturating_sub(self.as_of))
    }
}

/// How recent a price is, shown as a small dot next to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Freshness {
    /// Under 30 minutes old: green.
    Fresh,
    /// 30 to 60 minutes old: brown.
    Aging,
    /// Over 60 minutes old: red.
    Stale,
}

impl Freshness {
    pub fn of_age(age_secs: u64) -> Self {
        match age_secs {
            a if a < 30 * 60 => Freshness::Fresh,
            a if a <= 60 * 60 => Freshness::Aging,
            _ => Freshness::Stale,
        }
    }

    /// Dot colour as `0xRRGGBB`.
    pub fn color(self) -> u32 {
        match self {
            Freshness::Fresh => 0x3ecf6e,
            Freshness::Aging => 0xa0703c,
            Freshness::Stale => 0xe5484d,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Source {
    /// GGG's official Currency Exchange history (volume-weighted, hourly).
    Exchange,
    /// poe.ninja, used for items the exchange has little or no volume for.
    Ninja,
}

/// Value tier, used for the coloured borders in the overlay. Thresholds are relative to the
/// Divine Orb so they stay meaningful as the economy inflates during a league.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Tier {
    /// Under 1 Exalted Orb: grey, not worth picking.
    Junk,
    /// 1 Exalted Orb up to 5% of a Divine: white.
    Low,
    /// 5%–25% of a Divine: blue.
    Mid,
    /// 25%–100% of a Divine: purple.
    High,
    /// 1 Divine or more: gold.
    Top,
}

impl Tier {
    pub fn of(exalted: f32, divine: f32) -> Self {
        match (exalted, divine) {
            (_, d) if d >= 1.0 => Tier::Top,
            (_, d) if d >= 0.25 => Tier::High,
            (_, d) if d >= 0.05 => Tier::Mid,
            (e, _) if e >= 1.0 => Tier::Low,
            _ => Tier::Junk,
        }
    }

    /// Border colour as `0xRRGGBB`.
    pub fn color(self) -> u32 {
        match self {
            Tier::Junk => 0x5c606b,
            Tier::Low => 0xc9ccd6,
            Tier::Mid => 0x4f8cff,
            Tier::High => 0xb06cff,
            Tier::Top => 0xf2c14e,
        }
    }
}

/// Snapshot information returned by `GET /v1/meta`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Meta {
    /// Increments every time the server publishes new prices.
    pub version: u64,
    /// Unix time (seconds) when the next snapshot is expected.
    pub next_update: u64,
    /// Leagues with price data, most active first.
    pub leagues: Vec<String>,
}

/// Hours of history served by `GET /v1/{league}/h/{item}` (7 days).
pub const HISTORY_HOURS: usize = 168;

/// One hour of trading for one item.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Point {
    /// Volume-weighted value in Exalted Orbs during that hour (0 when nothing traded).
    pub exalted: f32,
    /// Units traded that hour.
    pub volume: u32,
}

/// Hourly price history for one item, oldest first, for the overlay's 7-day chart.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct History {
    pub item: ItemId,
    /// Unix time (seconds) of the first point; each following point is one hour later.
    pub start: u64,
    pub points: Vec<Point>,
}

/// Body of `POST /v1/{league}/batch`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BatchRequest {
    pub items: Vec<ItemId>,
}

/// Response of `POST /v1/{league}/batch`: only the items that have a price.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BatchResponse {
    pub prices: Vec<Price>,
}

/// A small fingerprint of an item's icon, for recognising it on screen
/// (`GET /v1/icons`). `px` is RGBA, 16×16 for 1×1 items, 8×8 per cell for larger ones.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IconPrint {
    pub item: ItemId,
    /// Size in inventory cells.
    pub w: u8,
    pub h: u8,
    pub px: Vec<u8>,
}

/// Every known icon fingerprint. Changes rarely (new items); cache it on disk.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct IconSet {
    pub version: u64,
    pub icons: Vec<IconPrint>,
}

#[derive(Debug, thiserror::Error)]
pub enum WireError {
    #[error("invalid binary payload: {0}")]
    Decode(#[from] postcard::Error),
}

pub fn encode<T: Serialize>(value: &T) -> Vec<u8> {
    postcard::to_stdvec(value).expect("postcard encoding of wire types cannot fail")
}

pub fn decode<'a, T: Deserialize<'a>>(bytes: &'a [u8]) -> Result<T, WireError> {
    Ok(postcard::from_bytes(bytes)?)
}

/// Shorthand for [`ItemId::from_name`].
pub fn item_id(name: &str) -> ItemId {
    ItemId::from_name(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn id_ignores_case_and_whitespace() {
        assert_eq!(item_id("Exalted Orb"), item_id("  exalted   ORB "));
        assert_ne!(item_id("Exalted Orb"), item_id("Divine Orb"));
    }

    #[test]
    fn id_is_stable() {
        // Pinned so an accidental change to the hash breaks the build, not production.
        assert_eq!(item_id("Divine Orb"), item_id("divine orb"));
        assert_eq!(item_id("a").0, 0xaf63_dc4c_8601_ec8c);
    }

    #[test]
    fn price_is_compact_and_round_trips() {
        let p = Price {
            item: item_id("Divine Orb"), exalted: 412.5, divine: 1.0, volume: 18_250, change: -0.031,
            source: Source::Exchange, as_of: 1_797_456_000,
        };
        let bytes = encode(&p);
        assert!(bytes.len() <= 34, "price record is {} bytes", bytes.len());
        assert_eq!(decode::<Price>(&bytes).unwrap(), p);
    }

    #[test]
    fn freshness_thresholds() {
        assert_eq!(Freshness::of_age(0), Freshness::Fresh);
        assert_eq!(Freshness::of_age(29 * 60), Freshness::Fresh);
        assert_eq!(Freshness::of_age(30 * 60), Freshness::Aging);
        assert_eq!(Freshness::of_age(60 * 60), Freshness::Aging);
        assert_eq!(Freshness::of_age(61 * 60), Freshness::Stale);
    }

    #[test]
    fn tiers_follow_divine_value() {
        assert_eq!(Tier::of(0.4, 0.001), Tier::Junk);
        assert_eq!(Tier::of(3.0, 0.01), Tier::Low);
        assert_eq!(Tier::of(40.0, 0.1), Tier::Mid);
        assert_eq!(Tier::of(150.0, 0.5), Tier::High);
        assert_eq!(Tier::of(400.0, 1.0), Tier::Top);
    }

    #[test]
    fn week_of_history_is_about_a_kilobyte() {
        let h = History {
            item: item_id("Divine Orb"),
            start: 1_797_000_000,
            points: vec![Point { exalted: 412.5, volume: 1_500 }; HISTORY_HOURS],
        };
        let bytes = encode(&h);
        assert!(bytes.len() < 1_100, "history is {} bytes", bytes.len());
        assert_eq!(decode::<History>(&bytes).unwrap(), h);
    }
}
