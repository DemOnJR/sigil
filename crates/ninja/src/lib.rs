//! poe.ninja PoE2 economy data: a secondary price source.
//!
//! The Sigil server fetches these categories every 30 minutes (13 small requests) and merges
//! them with GGG's Currency Exchange data, so thousands of overlay users cost poe.ninja the
//! same as one. The overlay only calls poe.ninja directly if the Sigil API is unreachable.
//!
//! This is poe.ninja's public but unofficial API: cache aggressively, identify yourself in
//! the User-Agent and credit poe.ninja wherever its prices are shown.

use std::collections::HashMap;
use std::time::Duration;

use serde::Deserialize;

pub const ORIGIN: &str = "https://poe.ninja";

/// Exchange categories that poe.ninja prices for PoE2 (Ritual favours, omens, runes, ...).
pub const CATEGORIES: &[&str] = &[
    "Currency", "Fragments", "Runes", "Essences", "Ritual", "Abyss", "SoulCores", "Idols",
    "UncutGems", "LineageSupportGems", "Breach", "Delirium", "Expedition",
];

/// Unique item categories (priced from stash listings, by name).
pub const UNIQUE_CATEGORIES: &[&str] = &[
    "UniqueArmours", "UniqueWeapons", "UniqueAccessories", "UniqueJewels", "UniqueFlasks",
    "UniqueCharms", "UniqueSanctumRelics", "UniqueTablets",
];

#[derive(Debug, Clone, PartialEq)]
pub struct NinjaPrice {
    pub name: String,
    pub category: String,
    /// Value of one unit in Exalted Orbs.
    pub exalted: f64,
    /// Traded volume, expressed in the primary currency (Divine Orbs), as poe.ninja reports it.
    pub volume: f64,
    /// 7-day change in percent, if known.
    pub change_7d: Option<f64>,
}

/// Display metadata of one poe.ninja item (used by the website catalog).
#[derive(Debug, Clone, PartialEq)]
pub struct NinjaItem {
    pub name: String,
    /// The poe.ninja category it was listed under (one of [`CATEGORIES`]).
    pub category: String,
    /// Icon URL on poe.ninja's asset CDN (or GGG's image service for uniques).
    pub image: Option<String>,
    /// Size in inventory cells (width, height); (1, 1) for stackables.
    pub size: (u8, u8),
    /// The item's own text, as the game shows it (uniques only).
    pub text: Option<Box<ItemText>>,
}

/// A unique's tooltip text from poe.ninja, with the game's `[Tag|Shown]` markup already removed.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ItemText {
    pub base: String,
    /// poe.ninja's item class, e.g. "Gloves".
    pub class: String,
    pub level: Option<u16>,
    /// Armour, evasion, damage, … with their roll ranges.
    pub properties: Vec<String>,
    pub requirements: Vec<String>,
    pub implicits: Vec<String>,
    pub explicits: Vec<String>,
    pub flavour: Option<String>,
}

/// The game's text markup → what it shows: `[Immobilised|Immobilise]` → `Immobilise`, `[Armour]` → `Armour`.
pub fn plain(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find('[') {
        out.push_str(&rest[..open]);
        let Some(len) = rest[open..].find(']') else {
            out.push_str(&rest[open..]);
            return out;
        };
        let inner = &rest[open + 1..open + len];
        out.push_str(inner.rsplit('|').next().unwrap_or(inner));
        rest = &rest[open + len + 1..];
    }
    out.push_str(rest);
    out
}


/// Prices of one league plus the Divine→Exalted rate poe.ninja uses.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NinjaLeague {
    pub divine_in_exalted: Option<f64>,
    pub prices: Vec<NinjaPrice>,
}

#[derive(Deserialize)]
struct Overview {
    core: Core,
    #[serde(default)]
    lines: Vec<Line>,
    #[serde(default)]
    items: Vec<ItemInfo>,
}

#[derive(Deserialize)]
struct Core {
    primary: String,
    #[serde(default)]
    rates: HashMap<String, f64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Line {
    id: String,
    primary_value: f64,
    #[serde(default)]
    volume_primary_value: Option<f64>,
    #[serde(default)]
    sparkline: Option<Sparkline>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Sparkline {
    total_change: Option<f64>,
}

#[derive(Deserialize)]
struct ItemInfo {
    id: String,
    name: String,
    #[serde(default)]
    image: Option<String>,
}

/// Parse one `/poe2/api/economy/exchange/current/overview` response.
pub fn parse_overview(category: &str, body: &str) -> Result<NinjaLeague, serde_json::Error> {
    parse_overview_full(category, body).map(|(league, _)| league)
}

/// Like [`parse_overview`], also returning every listed item's display metadata.
pub fn parse_overview_full(category: &str, body: &str) -> Result<(NinjaLeague, Vec<NinjaItem>), serde_json::Error> {
    let o: Overview = serde_json::from_str(body)?;
    let items = o
        .items
        .iter()
        .map(|i| NinjaItem { name: i.name.clone(), category: category.to_owned(), image: i.image.clone(), ..Default::default() })
        .collect();
    Ok((parse_lines(category, &o), items))
}

fn parse_lines(category: &str, o: &Overview) -> NinjaLeague {
    // Values are in the primary currency (normally Divine); convert to Exalted.
    let to_exalted = if o.core.primary == "exalted" { Some(1.0) } else { o.core.rates.get("exalted").copied() };
    let Some(to_exalted) = to_exalted else { return NinjaLeague::default() };
    let names: HashMap<&str, &str> = o.items.iter().map(|i| (i.id.as_str(), i.name.as_str())).collect();
    let prices = o
        .lines
        .iter()
        .filter(|l| l.primary_value > 0.0)
        .filter_map(|l| {
            Some(NinjaPrice {
                name: (*names.get(l.id.as_str())?).to_owned(),
                category: category.to_owned(),
                exalted: l.primary_value * to_exalted,
                volume: l.volume_primary_value.unwrap_or(0.0),
                change_7d: l.sparkline.as_ref().and_then(|s| s.total_change),
            })
        })
        .collect();
    NinjaLeague {
        divine_in_exalted: (o.core.primary == "divine").then_some(to_exalted),
        prices,
    }
}

impl Default for NinjaItem {
    fn default() -> Self {
        Self { name: String::new(), category: String::new(), image: None, size: (1, 1), text: None }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UniqueOverview {
    #[serde(default)]
    lines: Vec<UniqueLine>,
    core: Option<UniqueCore>,
}

#[derive(Deserialize)]
struct UniqueCore {
    #[serde(default)]
    primary: Option<String>,
    #[serde(default)]
    rates: HashMap<String, f64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UniqueLine {
    name: String,
    #[serde(default)]
    icon: Option<String>,
    primary_value: f64,
    #[serde(default)]
    listing_count: u32,
    #[serde(default)]
    sparkline: Option<Sparkline>,
    #[serde(default, rename = "sparkLine")]
    spark_line: Option<Sparkline>,
    #[serde(default)]
    base_type: String,
    #[serde(default, rename = "category")]
    class: String,
    #[serde(default)]
    level_required: Option<u16>,
    #[serde(default)]
    flavour_text: Option<String>,
    #[serde(default)]
    implicit_modifiers: Vec<Modifier>,
    #[serde(default)]
    explicit_modifiers: Vec<Modifier>,
    #[serde(default)]
    property_modifiers: Vec<Modifier>,
    #[serde(default)]
    requirement_modifiers: Vec<Modifier>,
}

#[derive(Deserialize)]
struct Modifier {
    text: String,
}

impl UniqueLine {
    fn text(&self) -> ItemText {
        let lines = |mods: &[Modifier]| mods.iter().map(|m| plain(&m.text)).filter(|t| !t.is_empty()).collect();
        ItemText {
            base: self.base_type.clone(),
            class: self.class.clone(),
            level: self.level_required,
            properties: lines(&self.property_modifiers),
            requirements: lines(&self.requirement_modifiers),
            implicits: lines(&self.implicit_modifiers),
            explicits: lines(&self.explicit_modifiers),
            flavour: self.flavour_text.as_deref().map(plain).filter(|f| !f.is_empty()),
        }
    }
}

/// Size in cells from a GGG image-service URL: `/gen/image/<base64 JSON with "w" and "h">/...`.
pub fn size_from_icon_url(url: &str) -> (u8, u8) {
    let Some(rest) = url.split("/image/").nth(1) else { return (1, 1) };
    let Some(seg) = rest.split('/').next() else { return (1, 1) };
    let Some(json) = base64_decode(seg) else { return (1, 1) };
    let text = String::from_utf8_lossy(&json);
    let num = |key: &str| {
        let i = text.find(&format!("\"{key}\":"))? + key.len() + 3;
        text[i..].chars().take_while(|c| c.is_ascii_digit()).collect::<String>().parse::<u8>().ok()
    };
    match (num("w"), num("h")) {
        (Some(w), Some(h)) if (1..=4).contains(&w) && (1..=4).contains(&h) => (w, h),
        _ => (1, 1),
    }
}

fn base64_decode(s: &str) -> Option<Vec<u8>> {
    let val = |c: u8| match c {
        b'A'..=b'Z' => Some(c - b'A'),
        b'a'..=b'z' => Some(c - b'a' + 26),
        b'0'..=b'9' => Some(c - b'0' + 52),
        b'+' | b'-' => Some(62),
        b'/' | b'_' => Some(63),
        _ => None,
    };
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0);
    for &c in s.as_bytes().iter().filter(|&&c| c != b'=') {
        acc = (acc << 6) | val(c)? as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

/// Parse one `/poe2/api/economy/stash/current/item/overview` response (uniques). A unique
/// listed in several variants is priced by its most-listed one.
pub fn parse_unique_overview(category: &str, body: &str) -> Result<(NinjaLeague, Vec<NinjaItem>), serde_json::Error> {
    let o: UniqueOverview = serde_json::from_str(body)?;
    let core = o.core.as_ref();
    let primary = core.and_then(|c| c.primary.as_deref()).unwrap_or("divine");
    let to_exalted = if primary == "exalted" { Some(1.0) } else { core.and_then(|c| c.rates.get("exalted").copied()) };
    let Some(to_exalted) = to_exalted else { return Ok((NinjaLeague::default(), Vec::new())) };
    let mut best: HashMap<&str, &UniqueLine> = HashMap::new();
    for l in o.lines.iter().filter(|l| l.primary_value > 0.0) {
        let e = best.entry(l.name.as_str()).or_insert(l);
        if l.listing_count > e.listing_count {
            *e = l;
        }
    }
    let mut prices = Vec::new();
    let mut items = Vec::new();
    for (name, l) in best {
        prices.push(NinjaPrice {
            name: name.to_owned(),
            category: category.to_owned(),
            exalted: l.primary_value * to_exalted,
            volume: l.listing_count as f64,
            change_7d: l.sparkline.as_ref().or(l.spark_line.as_ref()).and_then(|s| s.total_change),
        });
        items.push(NinjaItem {
            name: name.to_owned(),
            category: category.to_owned(),
            size: l.icon.as_deref().map(size_from_icon_url).unwrap_or((1, 1)),
            image: l.icon.clone(),
            text: Some(Box::new(l.text())),
        });
    }
    Ok((NinjaLeague { divine_in_exalted: (primary == "divine").then_some(to_exalted), prices }, items))
}

/// Fetch every category for one league, sequentially and slowly (be a good citizen).
pub async fn fetch_league(http: &reqwest::Client, league: &str) -> Result<NinjaLeague, reqwest::Error> {
    fetch_league_full(http, league).await.map(|(league, _)| league)
}

/// Like [`fetch_league`], also returning item display metadata (names, categories, icons).
pub async fn fetch_league_full(
    http: &reqwest::Client,
    league: &str,
) -> Result<(NinjaLeague, Vec<NinjaItem>), reqwest::Error> {
    let mut out = NinjaLeague::default();
    let mut items = Vec::new();
    for category in CATEGORIES {
        let resp = http
            .get(format!("{ORIGIN}/poe2/api/economy/exchange/current/overview"))
            .query(&[("league", league), ("type", category)])
            .send()
            .await?
            .error_for_status()?;
        let body = resp.text().await?;
        match parse_overview_full(category, &body) {
            Ok((part, part_items)) => {
                out.divine_in_exalted = out.divine_in_exalted.or(part.divine_in_exalted);
                out.prices.extend(part.prices);
                items.extend(part_items);
            }
            Err(err) => tracing::warn!(%err, category, "unexpected poe.ninja response"),
        }
        tokio::time::sleep(Duration::from_millis(400)).await;
    }
    for category in UNIQUE_CATEGORIES {
        let resp = http
            .get(format!("{ORIGIN}/poe2/api/economy/stash/current/item/overview"))
            .query(&[("league", league), ("type", category)])
            .send()
            .await?
            .error_for_status()?;
        let body = resp.text().await?;
        match parse_unique_overview(category, &body) {
            Ok((part, part_items)) => {
                out.prices.extend(part.prices);
                items.extend(part_items);
            }
            Err(err) => tracing::warn!(%err, category, "unexpected poe.ninja unique response"),
        }
        tokio::time::sleep(Duration::from_millis(400)).await;
    }
    Ok((out, items))
}

#[cfg(test)]
mod tests {
    use super::*;

    const BODY: &str = r#"{"core":{"items":[],"rates":{"exalted":223.7,"chaos":30.9},"primary":"divine","secondary":"chaos"},
      "lines":[{"id":"alch","primaryValue":0.004758,"volumePrimaryValue":259.6,"sparkline":{"totalChange":-75.34,"data":[]}},
               {"id":"ghost","primaryValue":1.0}],
      "items":[{"id":"alch","name":"Orb of Alchemy","image":"https://assets.poe.ninja/a.webp","category":"Currency"}]}"#;

    #[test]
    fn converts_divine_values_to_exalted() {
        let league = parse_overview("Currency", BODY).unwrap();
        assert_eq!(league.divine_in_exalted, Some(223.7));
        assert_eq!(league.prices.len(), 1, "lines without a name are skipped");
        let alch = &league.prices[0];
        assert_eq!(alch.name, "Orb of Alchemy");
        assert!((alch.exalted - 0.004758 * 223.7).abs() < 1e-9);
        assert_eq!(alch.change_7d, Some(-75.34));
    }

    #[test]
    fn keeps_item_icons_and_category() {
        let (_, items) = parse_overview_full("Currency", BODY).unwrap();
        assert_eq!(items, vec![NinjaItem {
            name: "Orb of Alchemy".into(),
            category: "Currency".into(),
            image: Some("https://assets.poe.ninja/a.webp".into()),
            size: (1, 1),
            text: None,
        }]);
    }

    #[test]
    fn unique_size_comes_from_the_icon_url() {
        let url = "https://web.poecdn.com/gen/image/WzI1LDE0LHsiZiI6IjJESXRlbXMvQXJtb3Vycy9Cb2R5QXJtb3Vycy9VbmlxdWVzL1BpbGdyaW1zSW1hZ2UiLCJ3IjoyLCJoIjozLCJzY2FsZSI6MSwicmVhbG0iOiJwb2UyIn1d/69db95b9aa/PilgrimsImage.png";
        assert_eq!(size_from_icon_url(url), (2, 3));
        assert_eq!(size_from_icon_url("https://assets.poe.ninja/a.webp"), (1, 1));
    }

    #[test]
    fn uniques_use_the_most_listed_variant() {
        let body = r#"{"core":{"primary":"divine","rates":{"exalted":200.0}},"lines":[
            {"name":"Gloomform","icon":null,"primaryValue":0.29,"listingCount":18},
            {"name":"Gloomform","icon":null,"primaryValue":0.005,"listingCount":10000}]}"#;
        let (league, items) = parse_unique_overview("UniqueArmours", body).unwrap();
        assert_eq!(league.prices.len(), 1);
        assert!((league.prices[0].exalted - 1.0).abs() < 1e-9);
        assert_eq!(items[0].size, (1, 1));
    }

    #[test]
    fn empty_category_is_not_an_error() {
        let league = parse_overview("Omens", r#"{"core":{"primary":"divine","rates":{}},"lines":[],"items":[]}"#).unwrap();
        assert!(league.prices.is_empty());
    }

    #[test]
    fn unique_text_without_markup() {
        assert_eq!(super::plain("[Immobilised|Immobilise] enemies, (46-50)% vs [Immobilised] [x"), "Immobilise enemies, (46-50)% vs Immobilised [x");
        let body = r#"{"core":{"primary":"divine","rates":{"exalted":100.0}},"lines":[{"name":"Sine Aequo","baseType":"Grand Manchettes",
            "icon":null,"primaryValue":2.0,"listingCount":3,"category":"Gloves","levelRequired":65,"flavourText":"Honour.",
            "explicitModifiers":[{"text":"(12-14)% increased [SkillSpeed|Skill Speed]","optional":false}],
            "requirementModifiers":[{"text":"Level: 65"}]}]}"#;
        let (_, items) = super::parse_unique_overview("UniqueArmours", body).unwrap();
        let t = items[0].text.as_deref().unwrap();
        assert_eq!((t.base.as_str(), t.class.as_str(), t.level), ("Grand Manchettes", "Gloves", Some(65)));
        assert_eq!(t.explicits, ["(12-14)% increased Skill Speed"]);
        assert_eq!(t.requirements, ["Level: 65"]);
        assert_eq!(t.flavour.as_deref(), Some("Honour."));
    }

}
