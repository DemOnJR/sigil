//! Prices for map-device items read from their tooltip (tablets and waystones): the OCR'd
//! lines become a trade search for the same base with the same mods (broad: rolls at least
//! 90% of the shown values).
//!
//! The mod lines and their trade ids come from poe2pricer (MIT), see `data/map-mods.json`.

use std::sync::OnceLock;

use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize)]
struct Data {
    tablets: Vec<String>,
    lines: Vec<ModLine>,
}

#[derive(Deserialize)]
struct ModLine {
    kind: String,
    tablet: Option<String>,
    text: String,
    trade: String,
}

struct Known {
    data: Data,
    /// `lines[i].text` normalised (see [`normalise`]).
    norm: Vec<String>,
}

fn known() -> &'static Known {
    static K: OnceLock<Known> = OnceLock::new();
    K.get_or_init(|| {
        let data: Data = serde_json::from_str(include_str!("../data/map-mods.json")).expect("map-mods.json");
        let norm = data.lines.iter().map(|l| normalise(&l.text)).collect();
        Known { data, norm }
    })
}

/// The search for one tooltip.
#[derive(Debug, Clone, PartialEq)]
pub struct Query {
    /// Trade-site base type: `Breach Tablet`, `Waystone (Tier 15)`.
    pub kind: String,
    /// Stat filters: trade id and the value read from the tooltip.
    pub filters: Vec<(String, f64)>,
    /// A rare item's tooltip: not searched, only looked up among similar items.
    pub rare: Option<RareTip>,
}

/// A rare item's tooltip as read: its base type (the title's last line) and every line of
/// the body with its top edge, to tell the blocks the game separates with rules.
#[derive(Debug, Clone, PartialEq)]
pub struct RareTip {
    /// A rare's base type; a magic item's whole name, which wraps its base.
    pub base: String,
    /// A magic item: one title line, and as few as one mod.
    pub magic: bool,
    pub lines: Vec<(String, f32)>,
    /// Where the tooltip shows a row of text that was not read (its middle).
    pub unread: Vec<f32>,
}

impl RareTip {
    /// The item the tooltip describes, as a search sees it, or `None` when any line of its
    /// explicit mods could not be read for certain: a guessed number would be a wrong price.
    ///
    /// The game lists implicit and rune mods in blocks above the explicit ones, so the last
    /// block with known mods is the explicit one. Resistances, life and attributes of every
    /// block count towards the totals.
    pub fn item(&self, stats: &sigil_trade::StatIndex) -> Option<sigil_item::Item> {
        use sigil_item::{Mod, ModKind};
        if self.lines.len() < if self.magic { 1 } else { 2 } {
            return None;
        }
        let mut gaps: Vec<f32> = self.lines.windows(2).map(|w| w[1].1 - w[0].1).filter(|g| *g > 0.0).collect();
        gaps.sort_by(f32::total_cmp);
        // A magic item with one mod has no second line to measure the spacing by.
        let usual = gaps.get(gaps.len() / 2).copied().or(self.magic.then_some(24.0))?;
        // (block, mod or the unread line's text)
        let mut read: Vec<(usize, Result<Mod, String>)> = Vec::new();
        // Where the lines read as mods are.
        let mut places: Vec<f32> = Vec::new();
        let (mut block, mut i) = (0, 0);
        while i < self.lines.len() {
            if i > 0 && self.lines[i].1 - self.lines[i - 1].1 > usual * 1.2 {
                block += 1;
            }
            let one = line_mod(&self.lines[i].0, stats);
            // A long mod wraps onto the next line of the same block.
            let wrapped = self.lines.get(i + 1).filter(|next| next.1 - self.lines[i].1 <= usual * 1.2).and_then(|next| {
                line_mod(&format!("{} {}", self.lines[i].0, next.0), stats)
            });
            match (one, wrapped) {
                (None, Some(m)) => {
                    places.push(self.lines[i + 1].1);
                    read.push((block, Ok(m)));
                    i += 2;
                }
                (one, _) => {
                    if one.is_some() {
                        places.push(self.lines[i].1);
                    }
                    read.push((block, one.ok_or_else(|| self.lines[i].0.clone())));
                    i += 1;
                }
            }
        }
        let explicit = read.iter().rev().find(|(_, m)| m.is_ok()).map(|(b, _)| *b)?;
        // A row of text that was not read, from the first mod to one line past the last:
        // a mod is missing.
        let (first, last) = (places.iter().copied().fold(f32::MAX, f32::min), places.iter().copied().fold(f32::MIN, f32::max));
        if self.unread.iter().any(|y| *y >= first - usual * 0.2 && *y <= last + usual * 1.35) {
            return None;
        }
        let mut mods = Vec::new();
        for (b, line) in read {
            match line {
                Ok(mut m) => {
                    m.kind = if b == explicit { ModKind::Explicit } else { ModKind::Implicit };
                    mods.push(m);
                }
                // An unread line may be a mod whose number was lost: among the explicit mods
                // when it has a number or reads like a known mod, and anywhere when it would
                // count towards a total (a rune's resistance).
                Err(text) if counted(&text) || (b == explicit && (text.chars().any(|c| c.is_ascii_digit()) || known_mod(&text, stats))) => {
                    return None;
                }
                Err(_) => {}
            }
        }
        let corrupted = self.lines.iter().any(|(l, _)| l.trim().eq_ignore_ascii_case("corrupted"));
        if self.magic {
            // The name wraps the base ("EXPANDING SAPPHIRE OF REARMING"): the longest known
            // base whose words stand together in it. None known: no search, no price.
            let bases = crate::api::PriceApi::bases_now(&crate::config::dir())?;
            let base = magic_base(&self.base, bases.keys().map(String::as_str))?;
            let item = sigil_item::Item {
                base,
                name: Some(self.base.clone()),
                rarity: Some(sigil_item::Rarity::Magic),
                magic_base_known: true,
                corrupted,
                mods,
                ..Default::default()
            };
            return Some(sigil_trade::combined(&item));
        }
        let item = sigil_item::Item { base: self.base.clone(), rarity: Some(sigil_item::Rarity::Rare), corrupted, mods, ..Default::default() };
        Some(sigil_trade::combined(&item))
    }

    /// The band of similar items for this tooltip (`sigil_trade::band_key`).
    pub fn band(&self, league: &str, stats: &sigil_trade::StatIndex) -> Option<String> {
        let item = self.item(stats)?;
        let text = sigil_trade::band_text(league, &item, stats, &sigil_trade::identity(&item, stats));
        let mods: Vec<String> = item.mods.iter().map(|m| format!("{:?} {}", m.kind, m.text)).collect();
        tracing::debug!(base = %self.base, ?text, ?mods, "tooltip band");
        sigil_trade::band_key(league, &item, stats, &sigil_trade::identity(&item, stats))
    }
}

/// The base a magic item's name wraps: the longest of `bases` whose words stand together in
/// the name, whatever the letters' case ("EXPANDING SAPPHIRE OF REARMING" → "Sapphire").
pub fn magic_base<'a>(name: &str, bases: impl IntoIterator<Item = &'a str>) -> Option<String> {
    let words: Vec<String> = name.split_whitespace().map(|w| w.trim_matches(|c: char| !c.is_alphanumeric()).to_uppercase()).filter(|w| !w.is_empty()).collect();
    bases
        .into_iter()
        .filter(|b| {
            let want: Vec<String> = b.split_whitespace().map(str::to_uppercase).collect();
            !want.is_empty() && words.windows(want.len()).any(|w| w == want.as_slice())
        })
        .max_by_key(|b| b.len())
        .map(str::to_owned)
}

/// Does an unread line look like one that counts towards a total (a rune's resistance,
/// an implicit's life)? Its number is then missing from the sum.
fn counted(line: &str) -> bool {
    let l = line.to_ascii_lowercase();
    ["resist", "life", "strength", "dexterity", "intelligence", "attribute"].iter().any(|w| l.contains(w))
}

/// Is the line a known mod's words, whatever became of its numbers?
fn known_mod(line: &str, stats: &sigil_trade::StatIndex) -> bool {
    let words: String = line.chars().filter(|c| c.is_alphabetic() || c.is_whitespace()).collect();
    words.split_whitespace().count() >= 3 && stats.closest_words("explicit", &words).is_some()
}

/// The line without the roll ranges the game adds with Alt held: "24(23-28)%" is "24%".
fn without_ranges(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut depth = 0u32;
    for c in line.chars() {
        match c {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            c if depth == 0 => out.push(c),
            _ => {}
        }
    }
    out
}

/// A tooltip line as a mod, when it is a known explicit mod and every number it should
/// carry was read.
fn line_mod(line: &str, stats: &sigil_trade::StatIndex) -> Option<sigil_item::Mod> {
    let line = &without_ranges(line);
    let known = stats.closest("explicit", &sigil_item::template(line))?;
    // A digit glued to a letter ("l5%") is a misread number: no guessing.
    let glued = line.split_whitespace().any(|w| w.chars().any(|c| c.is_ascii_digit()) && w.chars().any(char::is_alphabetic));
    if glued {
        return None;
    }
    let values = numbers(line);
    if values.len() != known.matches('#').count() {
        return None;
    }
    let mut text = String::with_capacity(known.len() + 8);
    let mut next = values.iter();
    for c in known.chars() {
        match c {
            '#' => text.push_str(&next.next()?.to_string()),
            c => text.push(c),
        }
    }
    Some(sigil_item::Mod {
        display: text.clone(),
        text,
        kind: sigil_item::ModKind::Explicit,
        values,
        affix: None,
        tier: None,
        source: None,
    })
}

impl Query {
    /// Cache key: the same item gives the same key.
    pub fn key(&self) -> String {
        if let Some(rare) = &self.rare {
            let lines: Vec<&str> = rare.lines.iter().map(|(l, _)| l.as_str()).collect();
            return format!("rare|{}|{}{}", rare.base, lines.join("|"), if rare.unread.is_empty() { String::new() } else { format!("|?{}", rare.unread.len()) });
        }
        let mut k = self.kind.clone();
        for (id, v) in &self.filters {
            k.push_str(&format!("|{id}={v}"));
        }
        k
    }

    pub fn body(&self, status: sigil_trade::TradeStatus) -> Value {
        let mut query = json!({ "status": { "option": status.id() }, "type": self.kind });
        if !self.filters.is_empty() {
            let filters: Vec<Value> = self
                .filters
                .iter()
                .filter(|(id, _)| id != AREA_LEVEL && id != ITEM_LEVEL)
                // Uses left are counted, not rolled: a tablet with fewer is another item.
                .map(|(id, v)| if id == USES { json!({ "id": id, "value": { "min": v } }) } else { json!({ "id": id, "value": { "min": (v * (1.0 - sigil_trade::BROAD)).floor() } }) })
                .collect();
            if !filters.is_empty() {
                query["stats"] = json!([{ "type": "and", "filters": filters }]);
            }
        }
        for (id, v) in &self.filters {
            // A trial is of one area level; an item of a higher level does all a lower one does.
            if id == AREA_LEVEL {
                query["filters"]["misc_filters"]["filters"]["area_level"] = json!({ "min": v, "max": v });
            } else if id == ITEM_LEVEL {
                query["filters"]["type_filters"]["filters"]["ilvl"] = json!({ "min": v });
            }
        }
        json!({ "query": query, "sort": { "price": "asc" } })
    }
}

/// Not stats: the trade site's own filters for an area level and an item level.
const AREA_LEVEL: &str = "misc.area_level";
const ITEM_LEVEL: &str = "type.ilvl";

/// Kinds priced by their name and one level, longest names first.
const LEVELLED: [(&str, &str); 11] = [
    ("Test of Strength Barya", AREA_LEVEL),
    ("Test of Cunning Barya", AREA_LEVEL),
    ("Test of Will Barya", AREA_LEVEL),
    ("Test of Time Barya", AREA_LEVEL),
    ("Djinn Barya", AREA_LEVEL),
    ("Inscribed Ultimatum", AREA_LEVEL),
    ("Revelatory Wombgift", ITEM_LEVEL),
    ("Ornate Wombgift", ITEM_LEVEL),
    ("Banded Wombgift", ITEM_LEVEL),
    ("Lavish Wombgift", ITEM_LEVEL),
    ("Signet Wombgift", ITEM_LEVEL),
];

/// The number written after `label` ("AREA LEVEL: 43") among the upper-cased lines.
fn number_after(upper: &[String], label: &str) -> Option<u32> {
    let digits = |t: &str| t.chars().skip_while(|c| !c.is_ascii_digit()).take_while(char::is_ascii_digit).collect::<String>();
    upper.iter().enumerate().find_map(|(i, l)| {
        let rest = &l[l.find(label)? + label.len()..];
        // The reader may put the number, drawn in another colour, on a line of its own.
        let alone = || upper.get(i + 1).filter(|n| !n.is_empty() && n.trim().chars().all(|c| c.is_ascii_digit())).map(|n| n.trim().to_owned());
        let found = Some(digits(rest)).filter(|d| !d.is_empty()).or_else(alone)?;
        found.parse().ok().filter(|n| (1..=100).contains(n))
    })
}

/// The trade site's count of a tablet's uses left.
const USES: &str = "pseudo.pseudo_number_of_uses_remaining";

/// "10 USES REMAINING" among the upper-cased lines; the reader may take 1 and 0 for letters.
fn uses_left(upper: &[String]) -> Option<u32> {
    upper.iter().find_map(|l| {
        let before = l[..l.find("USES REMAINING")?].trim_end();
        let word = before.rsplit(' ').next()?;
        let digits: String = word.chars().map(|c| match c { 'O' | 'Q' | 'D' => '0', 'I' | 'L' | '|' | '!' => '1', c => c }).collect();
        digits.parse().ok().filter(|n| (1..=99).contains(n))
    })
}

/// Is the title (OCR'd header lines) one of a tablet or a waystone? Cheap check before
/// reading the whole tooltip.
pub fn is_map_item(header: &[String]) -> bool {
    let t = header.join(" ").to_uppercase();
    ["TABLET", "WAYSTONE", "WOMBGIFT", "ULTIMATUM", "BARYA"].iter().any(|w| t.contains(w))
}

/// Build the search from all OCR'd lines of the tooltip (title included). `None` if it is not
/// a tablet or waystone Sigil knows.
pub fn parse(lines: &[String]) -> Option<Query> {
    let k = known();
    let upper: Vec<String> = lines.iter().map(|l| l.to_uppercase()).collect();
    let all = upper.join(" ");

    // Items with nothing rolled on them: their kind and one level say what they are.
    if let Some(kind) = LEVELLED.iter().find(|(name, _)| all.contains(&name.to_uppercase())) {
        let (name, level) = *kind;
        let label = if level == AREA_LEVEL { "AREA LEVEL" } else { "ITEM LEVEL" };
        return Some(Query { kind: name.to_owned(), filters: vec![(level.to_owned(), f64::from(number_after(&upper, label)?))], rare: None });
    }

    let (kind, family, tablet) = if let Some(t) = k.data.tablets.iter().find(|t| all.contains(&t.to_uppercase())) {
        (t.clone(), "tablet", Some(t.as_str()))
    } else if all.contains("WAYSTONE") {
        let tier = tier_number(&all)?;
        (format!("Waystone (Tier {tier})"), "waystone", None)
    } else {
        return None;
    };

    let candidates: Vec<usize> = (0..k.data.lines.len())
        .filter(|&i| {
            let l = &k.data.lines[i];
            l.kind == family && (l.tablet.is_none() || l.tablet.as_deref() == tablet)
        })
        .collect();

    let mut filters: Vec<(String, f64)> = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        // A long mod may wrap onto the next line: try it joined too.
        let single = best_match(&lines[i], &candidates);
        let joined = lines.get(i + 1).map(|next| {
            let both = format!("{} {}", lines[i], next);
            (best_match(&both, &candidates), both)
        });
        let (hit, text, used) = match (single, joined) {
            (s, Some((Some(j), both))) if s.is_none_or(|s| j.1 > s.1 + 0.05) => (Some(j), both, 2),
            (s, _) => (s, lines[i].clone(), 1),
        };
        if let Some((line, _)) = hit {
            let id = &k.data.lines[line].trade;
            let holes = k.data.lines[line].text.matches('#').count().max(1);
            if let Some(value) = average(&numbers(&text), holes)
                && !filters.iter().any(|(f, _)| f == id)
            {
                filters.push((id.clone(), value));
            }
            i += used;
        } else {
            i += 1;
        }
    }
    // A tablet is worth what its uses are: without them read, the cheapest listing would be
    // a used-up one and the price a wrong one.
    if family == "tablet" {
        filters.push((USES.to_owned(), f64::from(uses_left(&upper)?)));
    }
    Some(Query { kind, filters, rare: None })
}

/// Best known line for an OCR'd line and its similarity (0–1), if at least 0.82.
fn best_match(text: &str, candidates: &[usize]) -> Option<(usize, f32)> {
    let n = normalise(text);
    if n.len() < 8 {
        return None;
    }
    let k = known();
    candidates
        .iter()
        .map(|&i| (i, similarity(&n, &k.norm[i])))
        .max_by(|a, b| a.1.total_cmp(&b.1))
        .filter(|(_, s)| *s >= 0.82)
}

/// Lower case letters, every number as one `#`, everything else a single space: OCR'd text
/// and the templates (`#% increased …`) read the same.
fn normalise(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut prev_num = false;
    for c in text.chars() {
        let num = c.is_ascii_digit() || c == '#' || (prev_num && (c == '.' || c == ','));
        if num {
            if !prev_num {
                out.push('#');
            }
        } else if c.is_alphabetic() {
            out.extend(c.to_lowercase());
        } else if !out.ends_with(' ') {
            out.push(' ');
        }
        prev_num = num;
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn similarity(a: &str, b: &str) -> f32 {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let longest = a.len().max(b.len());
    if longest == 0 {
        return 1.0;
    }
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.iter().enumerate() {
        let mut prev = row[0];
        row[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let cur = row[j + 1];
            row[j + 1] = (prev + usize::from(ca != cb)).min(row[j] + 1).min(cur + 1);
            prev = cur;
        }
    }
    1.0 - row[b.len()] as f32 / longest as f32
}

fn numbers(text: &str) -> Vec<f64> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for c in text.chars().chain(std::iter::once(' ')) {
        if c.is_ascii_digit() || (c == '.' && !cur.is_empty()) {
            cur.push(c);
        } else if !cur.is_empty() {
            if let Ok(v) = cur.trim_end_matches('.').parse() {
                out.push(v);
            }
            cur.clear();
        }
    }
    out
}

/// The trade site's value of a line with `holes` numbers: their average ("Adds 8 to 17").
fn average(values: &[f64], holes: usize) -> Option<f64> {
    let v = values.get(..holes.min(values.len()))?;
    (!v.is_empty()).then(|| v.iter().sum::<f64>() / v.len() as f64)
}

fn tier_number(text: &str) -> Option<u32> {
    let at = text.find("TIER")?;
    numbers(&text[at..]).first().map(|&v| v as u32).filter(|t| (1..=16).contains(t))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(s: &[&str]) -> Vec<String> {
        s.iter().map(|l| (*l).to_owned()).collect()
    }

    #[test]
    fn normalises_ocr_and_templates_alike() {
        assert_eq!(normalise("#% increased Experience gain in Map"), "# increased experience gain in map");
        assert_eq!(normalise("12% INCREASED EXPERIENCE GAIN IN MAP"), "# increased experience gain in map");
        assert_eq!(normalise("+1.5 to x"), "# to x");
    }

    #[test]
    fn reads_a_tablet() {
        let q = parse(&lines(&[
            "ELEVATED BREACH TABLET",
            "BREACH TABLET",
            "Adds an Otherworldly Breach to a Map",
            "8 uses remaining",
            "15% increased Experience gain in Map",
        ]))
        .unwrap();
        assert_eq!(q.kind, "Breach Tablet");
        assert_eq!(q.filters, vec![("explicit.stat_57434274".to_owned(), 15.0), (USES.to_owned(), 8.0)]);
        let body = q.body(sigil_trade::TradeStatus::Securable);
        assert_eq!(body["query"]["stats"][0]["filters"][0]["value"]["min"], 13.0);
        // Uses are asked for as they are, not ten per cent under.
        assert_eq!(body["query"]["stats"][0]["filters"][1]["value"]["min"], 8.0);
    }

    #[test]
    fn trials_and_wombgifts_are_searched_by_kind_and_level() {
        let q = parse(&lines(&["INSCRIBED ULTIMATUM", "AREA LEVEL: 43", "NUMBER OF TRIALS: 4"])).unwrap();
        assert_eq!(q.kind, "Inscribed Ultimatum");
        let body = q.body(sigil_trade::TradeStatus::Securable);
        assert_eq!(body["query"]["filters"]["misc_filters"]["filters"]["area_level"], json!({ "min": 43.0, "max": 43.0 }));
        assert!(body["query"].get("stats").is_none());
        let q = parse(&lines(&["Lavish Wombgift", "Item Level: 79", "Requires 558 Hiveblood"])).unwrap();
        assert_eq!(q.body(sigil_trade::TradeStatus::Securable)["query"]["filters"]["type_filters"]["filters"]["ilvl"], json!({ "min": 79.0 }));
        let split = parse(&lines(&["LAVISH WOMBGIFT", "ITEM LEVEL:", "79", "REQUIRES 558 HIVEBLOOD"])).unwrap();
        assert_eq!(split.key(), q.key());
        // Without its level read there is no price to give.
        assert!(parse(&lines(&["DJINN BARYA", "Number of Trials: 4"])).is_none());
        assert_ne!(parse(&lines(&["DJINN BARYA", "Area Level: 75"])).unwrap().key(), parse(&lines(&["DJINN BARYA", "Area Level: 60"])).unwrap().key());
    }

    #[test]
    fn a_tablet_without_its_uses_read_has_no_price() {
        assert!(parse(&lines(&["BREACH TABLET", "15% increased Experience gain in Map"])).is_none());
        let q = parse(&lines(&["RITUAL TABLET", "Adds Ritual Altars to a Map", "IO uses remaining"])).unwrap();
        assert_eq!(q.filters, vec![(USES.to_owned(), 10.0)]);
    }

    #[test]
    fn tolerates_ocr_noise() {
        let q = parse(&lines(&["BREACH TABLET", "15% increased Experlence gain in Map", "3 uses remaining"])).unwrap();
        assert_eq!(q.filters.len(), 2);
    }

    #[test]
    fn a_rare_tooltip_gives_the_band_of_its_price_check() {
        let stats = sigil_trade::StatIndex::from_json(
            r##"{"result":[{"entries":[
                {"id":"explicit.stat_1","text":"# to maximum Life"},
                {"id":"explicit.stat_2","text":"#% to Fire Resistance"},
                {"id":"explicit.stat_3","text":"#% to Cold Resistance"},
                {"id":"explicit.stat_4","text":"#% increased Fire Damage"},
                {"id":"explicit.stat_5","text":"# to Stun Threshold"},
                {"id":"pseudo.pseudo_total_life","text":"+# total maximum Life"},
                {"id":"pseudo.pseudo_total_elemental_resistance","text":"+#% total Elemental Resistance"}]}]}"##,
        )
        .unwrap();
        let tip = |fire: &str| RareTip {
            magic: false,
            base: "SAPPHIRE RING".into(),
            lines: [("Ring", 0.0), ("Requires: Level 40", 20.0), ("+20% to Cold Resistance", 50.0), ("+32 to maximum Life", 80.0), (fire, 100.0), ("24% lncreased Fire Damage", 120.0), ("+90 to Stun Threshold", 140.0)]
                .into_iter()
                .map(|(l, y)| (l.to_owned(), y))
                .collect(),
            unread: Vec::new(),
        };
        let item = tip("+15% to Fire Resistance").item(&stats).unwrap();
        let texts: Vec<&str> = item.mods.iter().map(|m| m.text.as_str()).collect();
        assert_eq!(texts, ["+35% total Elemental Resistance", "+32 total maximum Life", "24% increased fire damage", "90 to stun threshold"]);
        // The same ring price-checked from its copied text.
        let copied = sigil_item::parse("Item Class: Rings\nRarity: Rare\nGloom Loop\nSapphire Ring\n--------\nItem Level: 75\n--------\n+20% to Cold Resistance (implicit)\n--------\n+32 to maximum Life\n+15% to Fire Resistance\n24% increased Fire Damage\n+90 to Stun Threshold\n").unwrap();
        let copied = sigil_trade::combined(&copied);
        let checked = sigil_trade::band_key("L", &copied, &stats, &sigil_trade::identity(&copied, &stats));
        assert!(checked.is_some());
        assert_eq!(tip("+15% to Fire Resistance").band("L", &stats), checked);
        // A number that did not read as one: no estimate at all.
        assert_eq!(tip("+l5% to Fire Resistance").band("L", &stats), None);
        // A row of text among the mods that was not read (a mod in another colour): none either.
        let mut gap = tip("+15% to Fire Resistance");
        gap.unread = vec![68.0];
        assert_eq!(gap.band("L", &stats), None);
        // Text under the tooltip is not its concern.
        gap.unread = vec![230.0];
        assert_eq!(gap.band("L", &stats), checked);
    }

    #[test]
    fn reads_a_waystone() {
        let q = parse(&lines(&["WAYSTONE (TIER 15)", "20% increased Monster Damage"])).unwrap();
        assert_eq!(q.kind, "Waystone (Tier 15)");
        assert_eq!(q.filters, vec![("explicit.stat_1890519597".to_owned(), 20.0)]);
    }

    #[test]
    fn other_items_are_not_map_items() {
        assert!(parse(&lines(&["REARGUARD", "BLUNT QUIVER", "+198 TO ARMOUR"])).is_none());
        assert!(!is_map_item(&lines(&["REARGUARD", "BLUNT QUIVER"])));
    }

    #[test]
    fn a_magic_items_name_gives_its_base() {
        let bases = ["Ruby", "Sapphire", "Sapphire Ring", "Time-Lost Sapphire", "Ring"];
        assert_eq!(magic_base("EXPANDING SAPPHIRE OF REARMING", bases).as_deref(), Some("Sapphire"));
        assert_eq!(magic_base("Burning Time-Lost Sapphire of the Fox", bases).as_deref(), Some("Time-Lost Sapphire"));
        assert_eq!(magic_base("SEETHING SAPPHIRE RING", bases).as_deref(), Some("Sapphire Ring"));
        // "Ringmail" is not the word "Ring"; an unknown base gives none, and so no search.
        assert_eq!(magic_base("STOUT RINGMAIL OF THE WHALE", bases), None);
    }
}
