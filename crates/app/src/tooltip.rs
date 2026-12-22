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
    /// What the search asks for: the trade site's id and the value read from the tooltip.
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
    /// The item the tooltip describes as a search sees it: [`RareTip::read`] with its totals.
    pub fn item(&self, stats: &sigil_trade::StatIndex) -> Option<sigil_item::Item> {
        self.read(stats).map(|item| sigil_trade::combined(&item))
    }

    /// The item the tooltip describes, or `None` when any line of its explicit mods could not
    /// be read for certain: a guessed number would be a wrong price.
    ///
    /// The game lists implicit and rune mods in blocks above the explicit ones, so the last
    /// block with known mods is the explicit one. Resistances, life and attributes of every
    /// block count towards the totals.
    pub fn read(&self, stats: &sigil_trade::StatIndex) -> Option<sigil_item::Item> {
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
                // What only a base has ("Grants 1 additional Skill Slot"): never asked for, but
                // another base would not do.
                Err(text) if b != explicit && stats.closest("implicit", &sigil_item::template(&text)).is_some() => {
                    mods.push(Mod { display: text.clone(), values: numbers(&text), text, kind: ModKind::Implicit, ..Default::default() });
                }
                Err(_) => {}
            }
        }
        let state = |name: &str| self.lines.iter().any(|(l, _)| l.trim().eq_ignore_ascii_case(name));
        let twice_corrupted = state(TWICE_CORRUPTED);
        let corrupted = twice_corrupted || state(CORRUPTED);
        if self.magic {
            // The name wraps the base ("EXPANDING SAPPHIRE OF REARMING"): the longest known
            // base whose words stand together in it. None known: no search, no price.
            let bases = crate::api::PriceApi::bases_now(&crate::config::dir())?;
            let base = magic_base(&self.base, bases.keys().map(String::as_str))?;
            return Some(sigil_item::Item {
                base,
                name: Some(self.base.clone()),
                rarity: Some(sigil_item::Rarity::Magic),
                magic_base_known: true,
                corrupted,
                twice_corrupted,
                mods,
                ..Default::default()
            });
        }
        Some(sigil_item::Item { base: self.base.clone(), rarity: Some(sigil_item::Rarity::Rare), corrupted, twice_corrupted, mods, ..Default::default() })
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

/// What a tooltip says in red under the mods.
pub const CORRUPTED: &str = "Corrupted";
pub const TWICE_CORRUPTED: &str = "Twice Corrupted";

/// The class the game's copy names for a class of the base list, where a price depends on it
/// (jewellery, whose base matters less, and jewels).
pub fn class_of(code: &str) -> &'static str {
    match code {
        "Ring" => "Rings",
        "Amulet" => "Amulets",
        "Belt" => "Belts",
        "Jewel" => "Jewels",
        _ => "",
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
    let read = sigil_item::template(line);
    // "20% reduced Attribute Requirements" is listed as "increased".
    let known = match stats.closest("explicit", &read) {
        Some(known) => known.to_owned(),
        None => sigil_trade::turned(stats.closest("explicit", &sigil_trade::turned(&read)?)?)?,
    };
    // A digit glued to a letter ("l5%") is a misread number: no guessing.
    let glued = line.split_whitespace().any(|w| w.chars().any(|c| c.is_ascii_digit()) && w.chars().any(char::is_alphabetic));
    if glued {
        return None;
    }
    let values = numbers(line);
    if values.len() != known.matches('#').count() {
        return None;
    }
    // "-10% to Cold Resistance" takes away.
    let minus = |n: usize| read.match_indices('#').nth(n).is_some_and(|(at, _)| read[..at].ends_with(['-', '–', '−']));
    let mut text = String::with_capacity(known.len() + 8);
    let mut next = values.iter().enumerate();
    for c in known.chars() {
        match c {
            '#' => {
                let (n, v) = next.next()?;
                if minus(n) && !text.ends_with('-') {
                    text.push('-');
                }
                text.push_str(&v.to_string());
            }
            c => text.push(c),
        }
    }
    Some(sigil_item::Mod {
        display: text.clone(),
        text,
        values,
        ..Default::default()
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
        let mut query = json!({ "query": { "status": { "option": status.id() }, "type": self.kind }, "sort": { "price": "asc" } });
        // Of several listings of one seller only the cheapest counts.
        query["query"]["filters"]["trade_filters"]["filters"]["collapse"] = json!({ "option": "true" });
        for (id, v) in &self.filters {
            let rolled = sigil_trade::less(*v, sigil_trade::BROAD, 0);
            // An item of a higher level does all a lower one does (a trial is of one level).
            match id.as_str() {
                AREA_LEVEL => sigil_trade::require(&mut query, "misc_filters", "area_level", *v),
                ITEM_LEVEL => sigil_trade::require(&mut query, "type_filters", "ilvl", *v),
                // Uses left are counted, not rolled: a tablet with fewer is another item.
                USES => sigil_trade::require(&mut query, "stat", id, *v),
                _ => match id.strip_prefix(MAP) {
                    Some(bonus) => sigil_trade::require(&mut query, "map_filters", bonus, rolled),
                    None => sigil_trade::require(&mut query, "stat", id, rolled),
                },
            }
        }
        query
    }
}

/// Not stats: the trade site's own filters for an area level, an item level and (after this)
/// the bonuses of a map.
const AREA_LEVEL: &str = "misc.area_level";
const ITEM_LEVEL: &str = "type.ilvl";
const MAP: &str = "map.";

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
    upper.iter().enumerate().find_map(|(i, l)| number_here(&l[l.find(label)? + label.len()..], upper.get(i + 1)).filter(|n| *n <= 100))
}

/// The number in the rest of a line behind its label, or alone on the next line: the reader may
/// put it, drawn in another colour, on a line of its own. `None` for one with a letter in it
/// ("+1O5%"), which was misread.
fn number_here(rest: &str, next: Option<&String>) -> Option<u32> {
    let alone = || next.map(|n| n.trim()).filter(|n| n.chars().all(|c| c.is_ascii_digit() || matches!(c, '+' | '%')));
    let has_digit = |t: &&str| t.contains(|c: char| c.is_ascii_digit());
    let word = rest.split_whitespace().find(has_digit).or_else(|| alone().filter(has_digit))?;
    if word.contains(char::is_alphabetic) {
        return None;
    }
    let digits: String = word.chars().skip_while(|c| !c.is_ascii_digit()).take_while(char::is_ascii_digit).collect();
    digits.parse().ok().filter(|n| *n > 0)
}

/// What a map gives, as filters: `ITEM RARITY: +52%` among the upper-cased lines. `None` when a
/// bonus is there and its number was not read for certain: without it the search would be for
/// a lesser map.
fn map_bonuses(upper: &[String]) -> Option<Vec<(String, f64)>> {
    let mut out = Vec::new();
    for (name, key) in sigil_trade::MAP_BONUSES {
        let name = name.to_uppercase();
        let found = upper.iter().enumerate().find_map(|(i, line)| {
            let line = line.trim();
            let rest = match line.split_once(':') {
                // A letter or two of the name may be misread.
                Some((label, rest)) if similarity(label.trim(), &name) >= 0.8 => rest,
                _ => line.strip_prefix(name.as_str())?,
            };
            Some(number_here(rest, upper.get(i + 1)))
        });
        if let Some(number) = found {
            out.push((format!("{MAP}{key}"), f64::from(number?)));
        }
    }
    Some(out)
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

/// Whether these lines, all of a waystone's, say what it gives, be the numbers read or not.
pub fn names_bonuses(lines: &[String]) -> bool {
    let upper: Vec<String> = lines.iter().map(|l| l.to_uppercase()).collect();
    map_bonuses(&upper).is_none_or(|found| !found.is_empty())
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

    // A map is bought for what it gives, not for what its monsters do.
    if let Some(tier) = tier_number(&all).filter(|_| all.contains("WAYSTONE")) {
        let filters = map_bonuses(&upper)?;
        if !filters.is_empty() {
            return Some(Query { kind: format!("Waystone (Tier {tier})"), filters, rare: None });
        }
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
    fn a_waystone_is_searched_by_what_it_gives() {
        let q = parse(&lines(&["TWISTED VECTOR", "WAYSTONE (TIER 14)", "Revives Available: 2", "Item Rarity: +52%", "Pack Size: +9%", "Waystone Drop Chance:", "105", "20% increased Monster Damage"])).unwrap();
        assert_eq!(q.kind, "Waystone (Tier 14)");
        assert_eq!(q.filters, [("map.map_iir".to_owned(), 52.0), ("map.map_packsize".to_owned(), 9.0), ("map.map_bonus".to_owned(), 105.0)]);
        let body = q.body(sigil_trade::TradeStatus::Securable);
        assert!(body["query"].get("stats").is_none());
        assert_eq!(body["query"]["filters"]["map_filters"]["filters"], json!({ "map_iir": { "min": 46.0 }, "map_packsize": { "min": 8.0 }, "map_bonus": { "min": 94.0 } }));
        // Misread letters: of a name they do no harm, in a number they make it another one.
        let with = |bonus: &str| parse(&lines(&["WAYSTONE (TIER 15)", bonus, "Pack Size: +9%"]));
        assert_eq!(with("lTEM RARlTY: +52%").unwrap().filters, [("map.map_iir".to_owned(), 52.0), ("map.map_packsize".to_owned(), 9.0)]);
        assert_eq!(with("Item Rarity +52%").unwrap().filters.len(), 2);
        for bad in ["Item Rarity: +5O%", "Item Rarity: +1O5%", "Item Rarity:"] {
            assert!(with(bad).is_none(), "{bad}");
            assert!(names_bonuses(&lines(&["WAYSTONE (TIER 15)", bad])), "{bad}");
        }
        assert!(!names_bonuses(&lines(&["WAYSTONE (TIER 15)", "Revives Available: 2", "30% increased Monster Damage", "9% increased Pack Size"])));
        // Without any of them it goes by what its monsters do, as a magic one may.
        let q = parse(&lines(&["WAYSTONE (TIER 15)", "30% increased Monster Damage"])).unwrap();
        assert!(q.filters.len() == 1 && !q.filters[0].0.starts_with(MAP), "{:?}", q.filters);
    }

    #[test]
    fn a_reduced_mod_is_read_as_one() {
        let stats = sigil_trade::StatIndex::from_json(r##"{"result":[{"entries":[{"id":"explicit.stat_1","text":"#% increased Attribute Requirements"},{"id":"explicit.stat_2","text":"#% increased Slowing Potency of Debuffs on You"}]}]}"##).unwrap();
        assert_eq!(line_mod("20(18-22)% reduced Attribute Requirements", &stats).unwrap().text, "20% reduced attribute requirements");
        // Long enough for the other direction to pass for a misreading.
        let slow = line_mod("30% reduced Slowing Potency of Debuffs on You", &stats).unwrap();
        assert_eq!(slow.text, "30% reduced slowing potency of debuffs on you");
        assert!(stats.find(&sigil_item::Item::default(), &slow).unwrap().turned);
        assert_eq!(line_mod("30% lncreased Slowing Potency of Debuffs on You", &stats).unwrap().text, "30% increased slowing potency of debuffs on you");
    }

    #[test]
    fn a_mod_that_takes_away_adds_nothing_to_a_total() {
        let stats = sigil_trade::StatIndex::from_json(r##"{"result":[{"entries":[{"id":"explicit.stat_1","text":"#% to Cold Resistance"},{"id":"explicit.stat_2","text":"#% to Fire Resistance"},{"id":"implicit.stat_3","text":"Grants # additional Skill Slot"}]}]}"##).unwrap();
        assert_eq!(line_mod("-10(-15--10)% TO COLD RESISTANCE", &stats).unwrap().text, "-10% to cold resistance");
        let ring = |first: &str, state: &str| RareTip {
            base: "UNSET RING".into(),
            magic: false,
            // 22 from line to line and 32 from block to block, as on a screen of 1080 lines.
            lines: [
                (first, 0.0),
                ("+12% TO FIRE RESISTANCE", 32.0),
                ("+30% TO FIRE RESISTANCE", 64.0),
                ("-10% TO COLD RESISTANCE", 86.0),
                ("+20% TO FIRE RESISTANCE", 108.0),
                ("+1% TO FIRE RESISTANCE", 130.0),
                ("+2% TO FIRE RESISTANCE", 152.0),
                (state, 153.0),
            ]
            .into_iter()
            .map(|(l, y)| (l.to_owned(), y))
            .collect(),
            unread: Vec::new(),
        };
        let item = ring("GRANTS 1 ADDITIONAL SKILL SLOT", "Twice Corrupted").read(&stats).unwrap();
        assert!(item.corrupted && item.twice_corrupted);
        assert_eq!(sigil_trade::combined(&item).mods.iter().map(|m| m.text.as_str()).collect::<Vec<_>>(), ["GRANTS 1 ADDITIONAL SKILL SLOT", "+65% total Elemental Resistance", "-10% to cold resistance"]);
        // What its base has is no other ring's.
        assert_eq!(sigil_trade::any_jewellery(&item), None);
        let plain = ring("Expedition", "Corrupted").read(&stats).unwrap();
        assert!(plain.corrupted && !plain.twice_corrupted);
        assert_eq!(sigil_trade::any_jewellery(&plain), Some("accessory.ring"));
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
