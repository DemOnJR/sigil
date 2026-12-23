//! Parser for the item text Path of Exile 2 puts on the clipboard when the player presses Ctrl+C
//! (or Ctrl+Alt+C for the advanced description) while hovering an item.
//!
//! This is the *only* way Sigil learns about items: the game itself writes this text.
//! Sigil never reads game memory, files or network traffic.
//!
//! ```text
//! Item Class: Rings
//! Rarity: Rare
//! Gloom Loop
//! Sapphire Ring
//! --------
//! Requires: Level 40
//! --------
//! Item Level: 75
//! --------
//! +20% to Cold Resistance (implicit)
//! --------
//! +32 to maximum Life
//! ```

use sigil_proto::{ItemId, item_id};

const SEPARATOR: &str = "--------";

/// Said of an item the character cannot use (shown red in the game), under its rarity. The
/// item's name then comes after the first separator.
const UNUSABLE: &str = "You cannot use this item";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rarity {
    Normal,
    Magic,
    Rare,
    Unique,
    Currency,
    Gem,
    DivinationCard,
    Quest,
    Other,
}

impl Rarity {
    fn parse(s: &str) -> Self {
        match s.trim() {
            "Normal" => Self::Normal,
            "Magic" => Self::Magic,
            "Rare" => Self::Rare,
            "Unique" => Self::Unique,
            "Currency" => Self::Currency,
            "Gem" => Self::Gem,
            "Divination Card" => Self::DivinationCard,
            "Quest" => Self::Quest,
            _ => Self::Other,
        }
    }
}

/// Where a modifier comes from, taken from the `(implicit)`-style suffix the game appends or,
/// in the advanced copy, from the `{ ... }` line above it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ModKind {
    #[default]
    Explicit,
    Implicit,
    Rune,
    Enchant,
    Crafted,
    Fractured,
    Desecrated,
    /// A skill the item grants (`Grants Skill: Level 20 Chaos Bolt`).
    Skill,
    /// A relic's modifier: the trade site keeps those in a list of their own.
    Sanctum,
    /// A total over several mods ("+89% total Elemental Resistance"), made for a trade
    /// search: the game never writes one on an item.
    Pseudo,
}

impl ModKind {
    /// Rolled on this very item, whichever way it got there: what tells it from its base.
    pub fn is_explicit(self) -> bool {
        matches!(self, Self::Explicit | Self::Crafted | Self::Fractured | Self::Desecrated | Self::Sanctum)
    }
}

/// Prefix or suffix, known only from the advanced copy (Ctrl+Alt+C).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Affix {
    Prefix,
    Suffix,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Mod {
    /// Text without the kind suffix and without roll ranges, e.g. `+32 to maximum Life`.
    pub text: String,
    /// Text as the game shows it in the advanced copy, roll ranges kept: `+32(30-39) to maximum Life`.
    pub display: String,
    pub kind: ModKind,
    /// Numbers that appear in the text, in order (`+12% ... 3 to 5` → `[12, 3, 5]`).
    pub values: Vec<f64>,
    /// The lowest and the highest each of `values` can be, from the advanced copy's roll
    /// ranges; a fixed number is both. Empty when the text has no ranges.
    pub ranges: Vec<(f64, f64)>,
    /// From the advanced copy's `{ Prefix Modifier "Name" (Tier: 2) — ... }` line.
    pub affix: Option<Affix>,
    /// Mod tier from the advanced copy (`Tier: 1` is the best roll band).
    pub tier: Option<u8>,
    /// For mods granted by a socketed item (rune, soul core, idol): that item's name, when
    /// the advanced copy's `{ ... "Name" ... }` header gives one.
    pub source: Option<String>,
    /// Which `{ ... }` line of the advanced copy the mod stands under, counted from 1 (0:
    /// none). One modifier can take several lines.
    pub block: u16,
    /// The other modifiers a line adds up, by the same count (a listed item's: the trade site
    /// writes two rolls of one stat as one line).
    pub also: Vec<u16>,
    /// A modifier corruption put on a unique (`{ Vaal Unique Modifier }`).
    pub vaal: bool,
}

impl Mod {
    /// Whether the line is that modifier's (see [`Mod::block`]), or counts it in.
    pub fn of_block(&self, block: u16) -> bool {
        block > 0 && (self.block == block || self.also.contains(&block))
    }

    /// The text with every number replaced by `#`, the form used by the trade stat list.
    /// `+32 to maximum Life` → `+# to maximum Life`.
    pub fn template(&self) -> String {
        template(&self.text)
    }

    /// Average of the numbers in the mod, used as the "min" for a trade search.
    pub fn average(&self) -> Option<f64> {
        (!self.values.is_empty()).then(|| self.values.iter().sum::<f64>() / self.values.len() as f64)
    }

    /// The same mod with other numbers, in the order of its own.
    pub fn with_values(&self, values: Vec<f64>) -> Mod {
        let text = with_numbers(&self.text, &values);
        Mod { display: text.clone(), text, values, ranges: Vec::new(), ..self.clone() }
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Item {
    /// The text as the game copied it (sent with a problem report).
    pub raw: String,
    pub class: String,
    pub rarity: Option<Rarity>,
    /// Unique/rare name, if the item has one (rares and uniques have two header lines).
    pub name: Option<String>,
    /// Base type, e.g. `Sapphire Ring`, or the full name for currency (`Exalted Orb`). For a
    /// magic item, its whole name until [`Item::resolve_magic_base`] finds the base in it.
    pub base: String,
    /// A magic item's base type was found in its name (see [`Item::resolve_magic_base`]).
    pub magic_base_known: bool,
    pub item_level: Option<u32>,
    pub quality: Option<u32>,
    pub gem_level: Option<u32>,
    pub stack_size: Option<u32>,
    pub corrupted: bool,
    /// Corrupted a second time (`corrupted` is set too).
    pub twice_corrupted: bool,
    pub mirrored: bool,
    pub sanctified: bool,
    /// The game says so of an item nothing more can be done to.
    pub unmodifiable: bool,
    pub unidentified: bool,
    /// `Unidentified (Tier 4)`.
    pub unidentified_tier: Option<u32>,
    /// Desecrated modifiers still to be revealed (`Desecrated Prefix`).
    pub unrevealed: u32,
    /// Property lines as the game shows them (`Physical Damage: 130-216 (augmented)`,
    /// `Requires: Level 65, 120 Str`, ...), in order, for the item card.
    pub properties: Vec<String>,
    /// Number of sockets (`Sockets: S S` → 2).
    pub sockets: u32,
    /// Sockets of a skill gem (`Sockets: G G G` → 3).
    pub gem_sockets: u32,
    /// Weapon damage ranges as shown on the item (already including its local mods).
    pub physical_damage: Option<(f64, f64)>,
    /// One range per element (`Fire Damage`, `Cold Damage`, ... or `Elemental Damage: a-b, c-d`).
    pub elemental_damage: Vec<(f64, f64)>,
    pub chaos_damage: Option<(f64, f64)>,
    pub attacks_per_second: Option<f64>,
    pub mods: Vec<Mod>,
}

/// Damage per second of a weapon, computed from the properties the game shows.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Dps {
    pub physical: f64,
    pub elemental: f64,
    pub chaos: f64,
}

impl Dps {
    pub fn total(&self) -> f64 {
        self.physical + self.elemental + self.chaos
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParseError {
    /// The clipboard did not contain PoE item text.
    NotAnItem,
    /// The header was cut short.
    MissingName,
}

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotAnItem => f.write_str("clipboard does not contain a Path of Exile item"),
            Self::MissingName => f.write_str("item text has no name line"),
        }
    }
}

impl std::error::Error for ParseError {}

impl Item {
    /// Name used for price lookups on the Sigil price API (see [`sigil_proto::ItemId`]).
    ///
    /// Uniques are priced by name, stackables by base type, uncut gems by base + level,
    /// matching the display names in GGG's item data.
    pub fn price_name(&self) -> String {
        match (self.rarity, &self.name) {
            (Some(Rarity::Unique), Some(name)) => name.clone(),
            _ if self.base.starts_with("Uncut ") && self.gem_level.is_some() => {
                format!("{} (Level {})", self.base, self.gem_level.unwrap_or_default())
            }
            _ => self.base.clone(),
        }
    }

    /// pDPS / eDPS / chaos DPS for weapons (items with an attack speed).
    pub fn dps(&self) -> Option<Dps> {
        let aps = self.attacks_per_second?;
        let avg = |(lo, hi): (f64, f64)| (lo + hi) / 2.0 * aps;
        Some(Dps {
            physical: self.physical_damage.map_or(0.0, avg),
            elemental: self.elemental_damage.iter().copied().map(avg).sum(),
            chaos: self.chaos_damage.map_or(0.0, avg),
        })
    }

    /// Nothing seals it: its quality can still be raised.
    pub fn modifiable(&self) -> bool {
        !(self.corrupted || self.mirrored || self.sanctified || self.unmodifiable)
    }

    /// The number the game shows for a property (`Armour: 3,075 (augmented)` → 3075).
    pub fn property(&self, name: &str) -> Option<f64> {
        let line = self.properties.iter().find_map(|l| l.strip_prefix(name)?.strip_prefix(':'))?;
        first_number(&without_separators(line))
    }

    /// What sits in each socket, in order: `Some(name)` when the copy names the rune / soul
    /// core / idol, `None` for a filled socket of unknown content. Without names, each
    /// `(rune)` line counts as one socketed item. See [`Item::socketed_with`], which also
    /// counts identical runes the game merged into one line.
    pub fn socketed(&self) -> Vec<Option<String>> {
        self.socketed_with(&[])
    }

    /// [`Item::socketed`], knowing what each socketable does. The game merges the lines of
    /// identical runes (two Greater Desert Runes: `Adds 26 to 32 Fire Damage (rune)`), so a
    /// line is matched against every socketable's single-socket effect with the same wording,
    /// and the values divided by that effect's give how many are socketed (rounded, at least
    /// one, never more than the sockets). An unnamed line nothing fits counts as one unknown
    /// socketed item. Never more entries than sockets.
    pub fn socketed_with(&self, socketables: &[Socketable]) -> Vec<Option<String>> {
        let sockets = self.sockets as usize;
        // (name, count) per socketed item, in order.
        let mut out: Vec<(Option<String>, usize)> = Vec::new();
        let mut last_header: Option<&str> = None;
        for m in self.mods.iter().filter(|m| m.kind == ModKind::Rune) {
            let fit = best_fit(m, socketables, sockets.max(1));
            match m.source.as_deref() {
                Some(name) => {
                    let count = fit.filter(|(n, _)| *n == name).map_or(1, |(_, c)| c);
                    // Several lines from one named rune come under one header.
                    match out.last_mut() {
                        Some((Some(prev), c)) if last_header == Some(name) && prev == name => *c = (*c).max(count),
                        _ => out.push((Some(name.to_owned()), count)),
                    }
                }
                None => match fit {
                    // A rune with several lines: its other lines name the same rune.
                    Some((name, count)) => match out.last_mut() {
                        Some((Some(prev), c)) if prev == name => *c = (*c).max(count),
                        _ => out.push((Some(name.to_owned()), count)),
                    },
                    None => out.push((None, 1)),
                },
            }
            last_header = m.source.as_deref();
        }
        let mut slots: Vec<Option<String>> = out.into_iter().flat_map(|(name, n)| std::iter::repeat_n(name, n)).collect();
        slots.truncate(sockets);
        slots
    }

    /// A magic item's copy has one name line, prefix and suffix around the base type
    /// ("Sturdy Sapphire Ring of the Whale"). Replace `base` with the longest known base name
    /// in it; returns whether one was found. Other rarities are left as they are.
    pub fn resolve_magic_base<'a>(&mut self, bases: impl IntoIterator<Item = &'a str>) -> bool {
        if self.rarity != Some(Rarity::Magic) {
            return true;
        }
        let line = self.base.clone();
        let found = bases
            .into_iter()
            .filter(|b| !b.is_empty() && contains_words(&line, b))
            .max_by_key(|b| b.len());
        match found {
            Some(base) => {
                // The full name stays shown; `base` is what the trade site searches.
                self.name.get_or_insert(line);
                self.base = base.to_owned();
                self.magic_base_known = true;
                true
            }
            None => false,
        }
    }

    /// The trade site's category for this item's class (`Rings` → `accessory.ring`), to search
    /// by category when the base type is unknown.
    pub fn trade_category(&self) -> Option<&'static str> {
        Some(match self.class.as_str() {
            "Rings" => "accessory.ring",
            "Amulets" => "accessory.amulet",
            "Belts" => "accessory.belt",
            "Body Armours" => "armour.chest",
            "Helmets" => "armour.helmet",
            "Gloves" => "armour.gloves",
            "Boots" => "armour.boots",
            "Quivers" => "armour.quiver",
            "Shields" => "armour.shield",
            "Tower Shields" => "armour.towershield",
            "Targes" => "armour.targe",
            "Crest Shields" => "armour.crestshield",
            "Bucklers" => "armour.buckler",
            "Foci" => "armour.focus",
            "Claws" => "weapon.claw",
            "Daggers" => "weapon.dagger",
            "One Hand Swords" => "weapon.onesword",
            "One Hand Axes" => "weapon.oneaxe",
            "One Hand Maces" => "weapon.onemace",
            "Spears" => "weapon.spear",
            "Flails" => "weapon.flail",
            "Two Hand Swords" => "weapon.twosword",
            "Two Hand Axes" => "weapon.twoaxe",
            "Two Hand Maces" => "weapon.twomace",
            "Quarterstaves" => "weapon.warstaff",
            "Talismans" => "weapon.talisman",
            "Bows" => "weapon.bow",
            "Crossbows" => "weapon.crossbow",
            "Traps" => "weapon.trap",
            "Wands" => "weapon.wand",
            "Sceptres" => "weapon.sceptre",
            "Staves" => "weapon.staff",
            "Jewels" => "jewel",
            "Life Flasks" => "flask.life",
            "Mana Flasks" => "flask.mana",
            "Charms" => "flask.charm",
            "Waystones" => "map.waystone",
            "Tablet" => "map.tablet",
            "Relics" => "sanctum.relic",
            _ => return None,
        })
    }

    pub fn price_id(&self) -> ItemId {
        item_id(&self.price_name())
    }

    /// Whether the cached price API is the right source (currency-like, priced by name),
    /// as opposed to a trade search (rares and other items priced by their mods).
    /// A quest item: bound to the character, never traded, so it has no price.
    pub fn is_quest(&self) -> bool {
        self.rarity == Some(Rarity::Quest) || self.class.starts_with("Quest")
    }

    pub fn priced_by_name(&self) -> bool {
        // Currency that has an item level and no stack is one of a kind (a wombgift): it is
        // sold on the trade site by that level, not on the exchange by its name.
        let single = self.item_level.is_some() && self.stack_size.is_none();
        matches!(self.rarity, Some(Rarity::DivinationCard | Rarity::Unique))
            || (self.rarity == Some(Rarity::Currency) || self.class.contains("Stackable")) && !single
            || self.base.starts_with("Uncut ")
    }
}

/// `needle` appears in `line` as whole words ("Ring" in "Sapphire Ring of X", not in "Ringmail").
fn contains_words(line: &str, needle: &str) -> bool {
    line.match_indices(needle).any(|(i, _)| {
        let before = line[..i].chars().next_back();
        let after = line[i + needle.len()..].chars().next();
        before.is_none_or(|c| c == ' ') && after.is_none_or(|c| c == ' ')
    })
}

/// A rune, soul core or idol and what one of it adds, per kind of item:
/// `"Martial Weapon: Adds 13 to 16 Fire Damage"` (several stats separated by `, `).
#[derive(Debug, Clone, PartialEq)]
pub struct Socketable {
    pub name: String,
    pub effects: Vec<String>,
}

/// The socketable (and how many of it) whose single-socket effect reads like `m` and whose
/// values divide `m`'s into the same whole number, closest fit first.
fn best_fit<'a>(m: &Mod, socketables: &'a [Socketable], max: usize) -> Option<(&'a str, usize)> {
    let wanted = m.template();
    if m.values.is_empty() {
        return None;
    }
    let mut best: Option<(&str, usize, f64)> = None;
    for s in socketables {
        let parts = s.effects.iter().filter_map(|e| e.split_once(": ").map(|(_, t)| t)).flat_map(|t| t.split(", "));
        for part in parts {
            if template(part) != wanted {
                continue;
            }
            let one = numbers(part);
            if one.len() != m.values.len() || one.iter().any(|v| *v <= 0.0) {
                continue;
            }
            let ratios: Vec<f64> = m.values.iter().zip(&one).map(|(v, o)| v.abs() / o.abs()).collect();
            let count = (ratios.iter().sum::<f64>() / ratios.len() as f64).round();
            if count < 1.0 || count > max as f64 {
                continue;
            }
            let err = ratios.iter().map(|r| (r - count).abs()).fold(0.0, f64::max);
            // Rune effects are fixed numbers: a merge is an exact multiple.
            if err <= 0.05 && best.is_none_or(|(_, _, e)| err < e) {
                best = Some((&s.name, count as usize, err));
            }
        }
    }
    best.map(|(n, c, _)| (n, c))
}

/// Parse clipboard text into an [`Item`].
pub fn parse(text: &str) -> Result<Item, ParseError> {
    let mut item = parse_text(text)?;
    item.raw = text.to_owned();
    Ok(item)
}

fn parse_text(text: &str) -> Result<Item, ParseError> {
    let text = text.replace("\r\n", "\n");
    // Only the advanced copy has `{ ... }` lines. Each of its modifiers stands under one or
    // says what it is, so any other line there is flavour text or a hint.
    let advanced = text.lines().any(|l| l.trim_start().starts_with('{'));
    let mut sections = text.split(SEPARATOR).map(|s| {
        s.lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect::<Vec<_>>()
    });

    let header = sections.next().ok_or(ParseError::NotAnItem)?;
    let mut item = Item::default();
    let mut header_rest = Vec::new();
    let mut unusable = false;
    for line in header.into_iter().filter(|l| !l.starts_with('{')) {
        if let Some(v) = line.strip_prefix("Item Class:") {
            item.class = v.trim().to_owned();
        } else if let Some(v) = line.strip_prefix("Rarity:") {
            item.rarity = Some(Rarity::parse(v));
        } else if line.starts_with(UNUSABLE) {
            unusable = true;
        } else {
            header_rest.push(line);
        }
    }
    if item.rarity.is_none() && item.class.is_empty() {
        return Err(ParseError::NotAnItem);
    }
    if unusable && header_rest.is_empty() {
        header_rest = sections.next().unwrap_or_default();
    }
    match header_rest.as_slice() {
        [] => return Err(ParseError::MissingName),
        [base] => item.base = (*base).to_owned(),
        [name, base, ..] => {
            item.name = Some((*name).to_owned());
            item.base = (*base).to_owned();
        }
    }

    let skip_mods = matches!(item.rarity, Some(Rarity::Currency | Rarity::Gem | Rarity::DivinationCard));
    let mut block = 0;
    for section in sections {
        // A modifier can have a ": " in it (`Bonded: +5 to maximum Life (rune)`).
        let modifiers = section.iter().any(|l| l.starts_with('{') || without_marks(l).1.is_some());
        // A flask and a charm describe themselves without one.
        let mut properties = !modifiers && section.iter().any(|l| l.starts_with("Currently has ") && l.ends_with(" Charges"));
        let mut lines = Vec::new();
        let mut hint = false;
        for line in section {
            if line.starts_with('{') {
                hint = false;
                lines.push(line);
                continue;
            }
            // Reminder text such as `(Bleeding deals Physical Damage over time)`, which can
            // take several lines.
            if hint || line.starts_with('(') {
                hint = !line.ends_with(')');
                continue;
            }
            if mark(&mut item, line) {
                continue;
            }
            match line.split_once(": ") {
                Some((GRANTS_SKILL, _)) => {
                    item.properties.push(line.to_owned());
                    item.mods.push(Mod { text: line.to_owned(), display: line.to_owned(), kind: ModKind::Skill, values: numbers(line), ..Mod::default() });
                }
                Some((key, value)) if !modifiers => {
                    properties = true;
                    item.properties.push(line.to_owned());
                    read_property(&mut item, key, &without_separators(value));
                }
                _ => lines.push(line),
            }
        }
        if properties || skip_mods {
            continue;
        }
        // In the advanced copy a `{ ... }` header line describes the mod lines that follow it.
        let mut header = Header::default();
        for line in lines {
            if line.starts_with('{') {
                block += 1;
                header = Header { block, ..parse_mod_header(line) };
            } else if let Some(m) = parse_mod(line, &header, advanced) {
                item.mods.push(m);
            }
        }
    }
    // The game puts a word before the base's name while there is no other name to put it in.
    if item.rarity == Some(Rarity::Normal) || item.unidentified {
        for word in ["Superior ", "Exceptional "] {
            if let Some(base) = item.base.strip_prefix(word) {
                item.base = base.to_owned();
            }
        }
    }
    if item.class == "Relics" {
        item.mods.iter_mut().filter(|m| m.kind.is_explicit()).for_each(|m| m.kind = ModKind::Sanctum);
    }
    Ok(item)
}

/// How an item says it grants a skill (`Grants Skill: Level 20 Chaos Bolt`).
const GRANTS_SKILL: &str = "Grants Skill";

/// Take in a line that says something of the whole item; `false` for any other line.
fn mark(item: &mut Item, line: &str) -> bool {
    match line {
        "Corrupted" => item.corrupted = true,
        "Twice Corrupted" => (item.corrupted, item.twice_corrupted) = (true, true),
        "Mirrored" => item.mirrored = true,
        "Sanctified" => item.sanctified = true,
        "Unmodifiable" => item.unmodifiable = true,
        "Unidentified" => item.unidentified = true,
        "Desecrated Prefix" | "Desecrated Suffix" => item.unrevealed += 1,
        "Split" | "Fractured Item" | "Foil Unique" => {}
        _ => {
            let Some(tier) = line.strip_prefix("Unidentified (Tier ") else { return false };
            (item.unidentified, item.unidentified_tier) = (true, first_number(tier).map(|n| n as u32));
        }
    }
    true
}

/// Take in what Sigil knows of a `Name: value` line (thousands separators already out).
fn read_property(item: &mut Item, key: &str, value: &str) {
    let number = first_number(value).map(|n| n as u32);
    let ranges = || pairs(&numbers(&strip_ranges(value)));
    let sockets = |kind: char| value.split_whitespace().filter(|s| s.starts_with(kind)).count() as u32;
    match key {
        "Item Level" => item.item_level = number,
        "Level" => item.gem_level = number,
        "Stack Size" => item.stack_size = number,
        "Sockets" => (item.sockets, item.gem_sockets) = (sockets('S'), sockets('G')),
        "Physical Damage" => item.physical_damage = ranges().first().copied(),
        "Elemental Damage" | "Fire Damage" | "Cold Damage" | "Lightning Damage" => item.elemental_damage.extend(ranges()),
        "Chaos Damage" => item.chaos_damage = ranges().first().copied(),
        "Attacks per Second" => item.attacks_per_second = first_number(value),
        // Rings and amulets have one that raises some of their modifiers only:
        // `Quality (Fire Modifiers): +40%`.
        _ if key == "Quality" || key.starts_with("Quality (") => item.quality = number,
        _ => {}
    }
}

/// A modifier's line without what the game says about it at its end (`(rune)`,
/// `— Unscalable Value`), the kind it names, and whether nothing can make its numbers grow.
fn without_marks(line: &str) -> (&str, Option<ModKind>, bool) {
    const SUFFIXES: [(&str, ModKind); 7] = [
        (" (implicit)", ModKind::Implicit),
        (" (rune)", ModKind::Rune),
        (" (added rune)", ModKind::Rune),
        (" (enchant)", ModKind::Enchant),
        (" (crafted)", ModKind::Crafted),
        (" (fractured)", ModKind::Fractured),
        (" (desecrated)", ModKind::Desecrated),
    ];
    let (mut rest, mut kind, mut fixed) = (line, None, false);
    loop {
        if let Some(before) = rest.strip_suffix("Unscalable Value") {
            (rest, fixed) = (before.trim_end_matches([' ', '—', '–', '-']), true);
        } else if let Some((before, named)) = SUFFIXES.iter().find_map(|(suffix, kind)| Some((rest.strip_suffix(suffix)?, *kind))) {
            (rest, kind) = (before, Some(named));
        } else {
            return (rest, kind, fixed);
        }
    }
}

/// What a `{ ... }` line of the advanced copy says of the modifier under it.
#[derive(Default)]
struct Header {
    kind: Option<ModKind>,
    affix: Option<Affix>,
    tier: Option<u8>,
    name: Option<String>,
    /// `— 40% Increased`: the item makes the modifier this much stronger than its line says.
    stronger: Option<f64>,
    vaal: bool,
    block: u16,
}

/// `{ Prefix Modifier "Virile" (Tier: 6) — Life }` → a prefix of tier 6.
fn parse_mod_header(line: &str) -> Header {
    // What it is comes before its name, its tier and its tags.
    let head = line.split(['"', '(', '—', '–']).next().unwrap_or(line);
    let kind = [
        ("Implicit", ModKind::Implicit),
        ("Enhancement", ModKind::Enchant),
        ("Fractured", ModKind::Fractured),
        ("Desecrated", ModKind::Desecrated),
        ("Crafted", ModKind::Crafted),
    ]
    .into_iter()
    .find_map(|(word, kind)| head.contains(word).then_some(kind));
    let affix = if head.contains("Prefix Modifier") {
        Some(Affix::Prefix)
    } else if head.contains("Suffix Modifier") {
        Some(Affix::Suffix)
    } else {
        None
    };
    let tier = line
        .split_once("Tier: ")
        .and_then(|(_, rest)| rest.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok());
    let name = line.split('"').nth(1).filter(|n| !n.is_empty()).map(str::to_owned);
    let stronger = line
        .trim_end_matches(['}', ' '])
        .strip_suffix("% Increased")
        .and_then(|l| l.rsplit(' ').next()?.parse().ok());
    Header { kind, affix, tier, name, stronger, vaal: head.contains("Vaal"), block: 0 }
}

/// A modifier's line, or `None` for flavour text and descriptions: those stand under no
/// `{ ... }` line, name no kind and (told from a plain copy's modifiers) have no numbers.
fn parse_mod(line: &str, header: &Header, advanced: bool) -> Option<Mod> {
    let (line, named, fixed) = without_marks(line);
    // A unique's choice of one of several is written with what it could be left out.
    let display = line.replace("(...)", "");
    let plain = without_separators(&display);
    let mut text = strip_ranges(&plain);
    let mut values = numbers(&text);
    if named.is_none() && header.block == 0 && (advanced || values.is_empty()) {
        return None;
    }
    let mut ranges = roll_ranges(&plain);
    if ranges.len() != values.len() {
        ranges.clear();
    }
    if let Some(by) = header.stronger.filter(|_| !fixed) {
        // Rounded towards zero, as the game does: whole numbers stay whole.
        let grown = |v: f64| {
            let (v, steps) = (v + v * by / 100.0, if v.fract() == 0.0 { 1.0 } else { 100.0 });
            (v * steps).trunc() / steps
        };
        let words = template(&text);
        let words: Vec<&str> = words.split('#').collect();
        for (i, v) in values.iter_mut().enumerate().filter(|(i, _)| !words.get(*i..i + 2).is_some_and(|w| worded(w[0], w[1]))) {
            *v = grown(*v);
            if let Some((low, high)) = ranges.get_mut(i) {
                (*low, *high) = (grown(*low), grown(*high));
            }
        }
        text = with_numbers(&text, &values);
    }
    let kind = named.or(header.kind).unwrap_or_default();
    let source = header.name.clone().filter(|_| kind == ModKind::Rune && header.affix.is_none());
    Some(Mod { text, display, kind, values, ranges, affix: header.affix, tier: header.tier, source, block: header.block, also: Vec::new(), vaal: header.vaal })
}

/// Whether the number between two pieces of a modifier's text belongs to its words, not to what
/// it rolled: `per 10 Spirit`, `for 4 seconds`, `within 3 metres`.
fn worded(before: &str, after: &str) -> bool {
    let last = before.split_whitespace().next_back().unwrap_or("");
    ["per", "every", "each", "past", "over", "within", "least", "than"].iter().any(|w| last.eq_ignore_ascii_case(w))
        || [" second", " metre"].iter().any(|unit| after.starts_with(unit))
}

/// The range each number of a line can roll in, as the advanced copy writes it after the
/// number (`Adds 3(2-4) to 7(6-9)` → `[(2, 4), (6, 9)]`), the lower end first. A number
/// without one is both its ends; empty when none has one.
fn roll_ranges(text: &str) -> Vec<(f64, f64)> {
    let mut out = Vec::new();
    let mut any = false;
    let mut rest = text;
    while let Some(start) = rest.find(|c: char| c.is_ascii_digit()) {
        let end = start + rest[start..].find(|c: char| !c.is_ascii_digit() && c != '.').unwrap_or(rest.len() - start);
        let number = rest[start..end].trim_end_matches('.').parse().unwrap_or(0.0);
        // A number's sign is not part of its value, so it is taken out of the range too.
        let sign = if rest[..start].ends_with('-') { -1.0 } else { 1.0 };
        rest = &rest[end..];
        let range = rest.strip_prefix('(').and_then(|r| r.split_once(')')).and_then(|(range, after)| Some((ends(range)?, after)));
        out.push(match range {
            Some(((from, to), after)) => {
                (any, rest) = (true, after);
                let (from, to) = (from * sign, to * sign);
                (from.min(to), from.max(to))
            }
            None => (number, number),
        });
    }
    if any { out } else { Vec::new() }
}

/// `-15--10` → `(-15, -10)`.
fn ends(range: &str) -> Option<(f64, f64)> {
    // The dash between the two, not the sign of the first.
    let (at, dash) = range.char_indices().skip(1).find(|(_, c)| matches!(c, '-' | '–' | '—'))?;
    let number = |s: &str| s.trim().parse::<f64>().ok();
    Some((number(&range[..at])?, number(&range[at + dash.len_utf8()..])?))
}

/// `text` with its numbers replaced by `values`, in order, to two decimals at most.
fn with_numbers(text: &str, values: &[f64]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut values = values.iter();
    for (i, part) in template(text).split('#').enumerate() {
        if i > 0 && let Some(v) = values.next() {
            out.push_str(&((v * 100.0).round() / 100.0).to_string());
        }
        out.push_str(part);
    }
    out
}

/// `414-1,043` → `414-1043`: the thousands separators the game writes.
fn without_separators(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let digit = |at: usize| chars.get(at).is_some_and(char::is_ascii_digit);
    let separates = |at: usize| {
        matches!(chars[at], ',' | '\u{a0}' | '\u{202f}') && at > 0 && digit(at - 1) && (1..=3).all(|n| digit(at + n)) && !digit(at + 4)
    };
    (0..chars.len()).filter(|at| !separates(*at)).map(|at| chars[at]).collect()
}

/// Remove the roll ranges the advanced copy writes after each number:
/// `Adds 3(2-4) to 7(6-9) Physical Damage` → `Adds 3 to 7 Physical Damage`,
/// `+66(65-74)%` → `+66%`, `-10(-15--10)%` → `-10%`.
pub fn strip_ranges(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find('(') {
        let after_digit = rest[..open].chars().next_back().is_some_and(|c| c.is_ascii_digit());
        let close = rest[open..].find(')').map(|c| open + c);
        match close {
            Some(close)
                if after_digit
                    && close > open + 1
                    && rest[open + 1..close].chars().all(|c| c.is_ascii_digit() || matches!(c, '.' | '-' | '+' | '–' | '—'))
                    && rest[open + 1..close].chars().any(|c| c.is_ascii_digit()) =>
            {
                out.push_str(&rest[..open]);
                rest = &rest[close + 1..];
            }
            _ => {
                out.push_str(&rest[..=open]);
                rest = &rest[open + 1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// `[10, 20, 5, 80]` → `[(10, 20), (5, 80)]`.
fn pairs(values: &[f64]) -> Vec<(f64, f64)> {
    values.chunks_exact(2).map(|c| (c[0], c[1])).collect()
}

fn numbers(s: &str) -> Vec<f64> {
    let mut out = Vec::new();
    let mut current = String::new();
    for ch in s.chars().chain(std::iter::once(' ')) {
        if ch.is_ascii_digit() || (ch == '.' && !current.is_empty()) {
            current.push(ch);
        } else if !current.is_empty() {
            if let Ok(n) = current.trim_end_matches('.').parse() {
                out.push(n);
            }
            current.clear();
        }
    }
    out
}

fn first_number(s: &str) -> Option<f64> {
    numbers(s).into_iter().next()
}

/// Replace each number in `text` with `#`.
pub fn template(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_number = false;
    for ch in text.chars() {
        let numeric = ch.is_ascii_digit() || (in_number && ch == '.');
        if numeric {
            if !in_number {
                out.push('#');
            }
        } else {
            out.push(ch);
        }
        in_number = numeric;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_implicit_named_only_by_its_header_is_an_implicit() {
        let text = "Item Class: Body Armours\nRarity: Rare\nViper Curtain\nCorvus Mantle\n--------\nItem Level: 68\n--------\n{ Implicit Modifier - Minion }\nTemporary Minion Skills have +2(1-2) to Limit of Minions summoned\n--------\n{ Prefix Modifier \"Stout\" (Tier: 9) - Life }\n+79(60-79) to maximum Life\n";
        let item = parse(text).unwrap();
        assert_eq!(item.mods[0].kind, ModKind::Implicit);
        assert_eq!(item.mods[1].kind, ModKind::Explicit);
        assert_eq!(item.mods[1].tier, Some(9));
    }

    const RARE: &str = "Item Class: Rings\r\nRarity: Rare\r\nGloom Loop\r\nSapphire Ring\r\n--------\r\nRequires: Level 40\r\n--------\r\nItem Level: 75\r\n--------\r\n+20% to Cold Resistance (implicit)\r\n--------\r\n+32 to maximum Life\r\n+15% to Fire Resistance\r\nAdds 3 to 7 Physical Damage to Attacks\r\n--------\r\nCorrupted\r\n";

    #[test]
    fn an_item_the_character_cannot_use_keeps_its_name() {
        let red = |text: &str| {
            let mut lines: Vec<&str> = text.split("\r\n").flat_map(|l| l.split('\n')).collect();
            let rarity = lines.iter().position(|l| l.starts_with("Rarity:")).unwrap();
            lines.splice(rarity + 1..rarity + 1, ["You cannot use this item. Its stats will be ignored", SEPARATOR]);
            lines.join("\r\n")
        };
        for text in [RARE, UNIQUE, ADVANCED, CURRENCY, UNCUT] {
            let (usable, unusable) = (parse(text).unwrap(), parse(&red(text)).unwrap());
            assert_eq!(unusable, Item { raw: unusable.raw.clone(), ..usable });
        }
        let nameless = "Item Class: Rings\nRarity: Rare\nYou cannot use this item. Its stats will be ignored\n";
        assert_eq!(parse(nameless), Err(ParseError::MissingName));
    }

    #[test]
    fn quest_items() {
        let quest = parse("Item Class: Quest Items\nRarity: Quest\nAncient Crisis Fragment\n--------\nA carved piece of something older than the Vaal.\n").unwrap();
        assert!(quest.is_quest());
        assert!(!parse(CURRENCY).unwrap().is_quest());
    }

    #[test]
    fn a_wombgift_is_not_priced_by_its_name() {
        let gift = parse("Item Class: Wombgifts\r\nRarity: Currency\r\nLavish Wombgift\r\n--------\r\nItem Level: 79\r\nRequires 558 Hiveblood\r\n--------\r\nCan grow into a Currency item on the Genesis Tree\r\n").unwrap();
        assert_eq!(gift.item_level, Some(79));
        assert!(!gift.priced_by_name());
        assert!(parse(CURRENCY).unwrap().priced_by_name());
        assert!(parse(UNCUT).unwrap().priced_by_name());
    }

    const CURRENCY: &str = "Item Class: Stackable Currency\nRarity: Currency\nExalted Orb\n--------\nStack Size: 3/20\n--------\nAugments a Rare item with a new random modifier\n--------\nRight click this item then left click a rare item to apply it.\n";

    const UNCUT: &str = "Item Class: Uncut Skill Gems\nRarity: Currency\nUncut Skill Gem\n--------\nLevel: 20\n--------\nCreates a Skill Gem or Level an existing gem to level 20\n";

    const UNIQUE: &str = "Item Class: Body Armours\nRarity: Unique\nThe Covenant\nSpidersilk Robe\n--------\nQuality: +20% (augmented)\nEnergy Shield: 210 (augmented)\n--------\nItem Level: 80\n--------\n+40 to maximum Energy Shield\n--------\nA quote that is flavour text\n";

    #[test]
    fn parses_rare_ring() {
        let item = parse(RARE).unwrap();
        assert_eq!(item.class, "Rings");
        assert_eq!(item.rarity, Some(Rarity::Rare));
        assert_eq!(item.name.as_deref(), Some("Gloom Loop"));
        assert_eq!(item.base, "Sapphire Ring");
        assert_eq!(item.item_level, Some(75));
        assert!(item.corrupted);
        assert_eq!(item.mods.len(), 4);
        assert_eq!(item.mods[0].kind, ModKind::Implicit);
        assert_eq!(item.mods[0].text, "+20% to Cold Resistance");
        assert_eq!(item.mods[1].template(), "+# to maximum Life");
        assert_eq!(item.mods[3].values, vec![3.0, 7.0]);
        assert_eq!(item.mods[3].average(), Some(5.0));
        assert!(!item.priced_by_name());
    }

    #[test]
    fn parses_currency_without_mods() {
        let item = parse(CURRENCY).unwrap();
        assert_eq!(item.base, "Exalted Orb");
        assert_eq!(item.stack_size, Some(3));
        assert!(item.mods.is_empty());
        assert!(item.priced_by_name());
        assert_eq!(item.price_id(), item_id("Exalted Orb"));
    }

    #[test]
    fn uncut_gem_name_includes_level() {
        let item = parse(UNCUT).unwrap();
        assert_eq!(item.price_name(), "Uncut Skill Gem (Level 20)");
        assert!(item.priced_by_name());
    }

    #[test]
    fn unique_is_priced_by_name_and_skips_flavour() {
        let item = parse(UNIQUE).unwrap();
        assert_eq!(item.price_name(), "The Covenant");
        assert_eq!(item.quality, Some(20));
        assert_eq!(item.mods.len(), 1);
    }

    /// Ctrl+Alt+C on a rare weapon: mod headers with affix/tier, roll ranges after numbers.
    const ADVANCED: &str = "Item Class: Two Hand Maces\r\nRarity: Rare\r\nDoom Crusher\r\nTemple Maul\r\n--------\r\nQuality: +20% (augmented)\r\nPhysical Damage: 130-216 (augmented)\r\nFire Damage: 20-35 (augmented)\r\nCritical Hit Chance: 5.00%\r\nAttacks per Second: 1.20 (augmented)\r\n--------\r\nRequires: Level 65, 120 Str\r\n--------\r\nSockets: S S \r\n--------\r\nItem Level: 81\r\n--------\r\n{ Implicit Modifier }\r\n30(25-35)% increased Stun Buildup (implicit)\r\n--------\r\n{ Prefix Modifier \"Tyrannical\" (Tier: 2) — Damage, Physical, Attack }\r\n155(155-169)% increased Physical Damage\r\n{ Prefix Modifier \"Scorching\" (Tier: 4) — Damage, Elemental, Fire, Attack }\r\nAdds 20(17-24) to 35(30-41) Fire Damage\r\n{ Suffix Modifier \"of Celebration\" (Tier: 1) — Attack, Speed }\r\n10(8-10)% increased Attack Speed\r\n{ Suffix Modifier \"of the Brute\" (Tier: 6) — Attribute }\r\n+14(13-16) to Strength\r\n(Strength increases your Life and Melee Damage)\r\n--------\r\nCorrupted\r\n";

    #[test]
    fn parses_advanced_copy() {
        let item = parse(ADVANCED).unwrap();
        assert_eq!(item.base, "Temple Maul");
        assert_eq!(item.item_level, Some(81));
        assert_eq!(item.sockets, 2);
        assert!(item.corrupted);
        assert_eq!(item.mods.len(), 5);

        let implicit = &item.mods[0];
        assert_eq!(implicit.kind, ModKind::Implicit);
        assert_eq!(implicit.text, "30% increased Stun Buildup");
        assert_eq!((implicit.affix, implicit.tier), (None, None));

        let phys = &item.mods[1];
        assert_eq!(phys.text, "155% increased Physical Damage");
        assert_eq!(phys.display, "155(155-169)% increased Physical Damage");
        assert!(item.properties.contains(&"Requires: Level 65, 120 Str".to_owned()));
        assert_eq!(item.properties[0], "Quality: +20% (augmented)");
        assert_eq!(phys.values, vec![155.0]);
        assert_eq!((phys.affix, phys.tier), (Some(Affix::Prefix), Some(2)));

        let fire = &item.mods[2];
        assert_eq!(fire.template(), "Adds # to # Fire Damage");
        assert_eq!(fire.values, vec![20.0, 35.0]);
        assert_eq!(fire.tier, Some(4));

        assert_eq!((item.mods[3].affix, item.mods[3].tier), (Some(Affix::Suffix), Some(1)));
        assert_eq!(item.mods[4].text, "+14 to Strength");
    }

    /// The advanced copy of a finished weapon: damage above a thousand, a mod in two lines, a
    /// fractured mod marked at its end and a desecrated one marked in its header.
    const CROSSBOW: &str = "Item Class: Crossbows\r\nRarity: Rare\r\nGrim Core\r\nSiege Crossbow\r\n--------\r\nQuality: +29% (augmented)\r\nPhysical Damage: 414-1,043 (augmented)\r\nCritical Hit Chance: 5.00%\r\nAttacks per Second: 2.07 (augmented)\r\nReload Time: 0.60 (augmented)\r\n--------\r\nRequires: Level 79, 89 (unmet) Str, 89 Dex\r\n--------\r\nSockets: S S \r\n--------\r\nItem Level: 82\r\n--------\r\n36% increased Physical Damage (rune)\r\n--------\r\n{ Implicit Modifier }\r\nGrenade Skills Fire an additional Projectile\r\n--------\r\n{ Prefix Modifier \"Dictator's\" (Tier: 1) — Damage, Physical, Attack }\r\n78(75-79)% increased Physical Damage\r\n+175(175-200) to Accuracy Rating\r\n\r\n{ Desecrated Prefix Modifier \"Flaring\" (Tier: 1) — Damage, Physical, Attack }\r\nAdds 54(37-55) to 94(63-94) Physical Damage\r\n{ Suffix Modifier \"of Infamy\" — Attack, Speed }\r\n25(23-25)% increased Attack Speed (fractured)\r\n(Attack Speed also makes\r\nyou reload 3 times faster)\r\n{ Suffix Modifier \"of Bursting\" (Tier: 1) — Attack }\r\nLoads 2 additional bolts\r\n--------\r\nFractured Item\r\n";

    #[test]
    fn a_finished_weapon_is_read_whole() {
        let item = parse(CROSSBOW).unwrap();
        assert_eq!(item.physical_damage, Some((414.0, 1043.0)), "a thousand and more is one number");
        assert!((item.dps().unwrap().physical - 1507.995).abs() < 0.01);
        assert_eq!((item.quality, item.sockets, item.corrupted), (Some(29), 2, false));
        let seen: Vec<_> = item.mods.iter().map(|m| (m.kind, m.text.as_str(), m.block)).collect();
        assert_eq!(
            seen,
            [
                (ModKind::Rune, "36% increased Physical Damage", 0),
                (ModKind::Implicit, "Grenade Skills Fire an additional Projectile", 1),
                (ModKind::Explicit, "78% increased Physical Damage", 2),
                (ModKind::Explicit, "+175 to Accuracy Rating", 2),
                (ModKind::Desecrated, "Adds 54 to 94 Physical Damage", 3),
                (ModKind::Fractured, "25% increased Attack Speed", 4),
                (ModKind::Explicit, "Loads 2 additional bolts", 5),
            ]
        );
        assert_eq!(item.mods[4].ranges, [(37.0, 55.0), (63.0, 94.0)]);
        assert!(item.mods[0].ranges.is_empty(), "a rune has no range");
    }

    #[test]
    fn a_unique_keeps_every_modifier_and_none_of_its_story() {
        let text = "Item Class: Belts\nRarity: Unique\nStrange Belt\nUtility Belt\n--------\nRequires: Level 55\n--------\nSockets: S \n--------\nItem Level: 81\n--------\n{ Corruption Enhancement — Life }\n+38(30-40) to maximum Life\n--------\n18% increased Armour (rune)\n--------\n{ Implicit Modifier — Charm }\nHas 2(1-3) Charm Slots\n--------\n{ Unique Modifier }\nLegacy of Gold(...) — Unscalable Value\n{ Unique Modifier — Life, Mana }\nBlood Magic — Unscalable Value\n{ Vaal Unique Modifier — Gem }\n+2(2-4) to Level of all Skills\n{ Unique Modifier — Cold }\n-10(-15--10)% to Cold Resistance\n--------\nRivers of 7 powers coursed\nthrough their veins.\n--------\nCorrupted\n";
        let item = parse(text).unwrap();
        let seen: Vec<_> = item.mods.iter().map(|m| (m.kind, m.text.as_str(), m.vaal)).collect();
        assert_eq!(
            seen,
            [
                (ModKind::Enchant, "+38 to maximum Life", false),
                (ModKind::Rune, "18% increased Armour", false),
                (ModKind::Implicit, "Has 2 Charm Slots", false),
                (ModKind::Explicit, "Legacy of Gold", false),
                (ModKind::Explicit, "Blood Magic", false),
                (ModKind::Explicit, "+2 to Level of all Skills", true),
                (ModKind::Explicit, "-10% to Cold Resistance", false),
            ]
        );
        assert_eq!(item.mods[6].ranges, [(10.0, 15.0)], "without the sign, like the number");
        assert!(item.corrupted && !item.twice_corrupted);
    }

    #[test]
    fn a_modifier_the_item_strengthens_counts_with_its_real_numbers() {
        let text = "Item Class: Rings\nRarity: Rare\nPhoenix Coil\nBreach Ring\n--------\nQuality (Fire Modifiers): +40% (augmented)\n--------\nItem Level: 82\n--------\n{ Suffix Modifier \"of Magma\" (Tier: 2) — Elemental, Fire, Resistance  — 40% Increased }\n+37(36-40)% to Fire Resistance\n{ Prefix Modifier \"Leeching\" (Tier: 1) — Life  — 40% Increased }\nLeeches 7.59(7-7.9)% of Physical Damage as Life\n{ Prefix Modifier \"Set\" (Tier: 1)  — 40% Increased }\n67(60-80)% increased Desecrated Modifier magnitudes — Unscalable Value (desecrated)\n";
        let item = parse(text).unwrap();
        assert_eq!(item.quality, Some(40));
        assert_eq!((item.mods[0].text.as_str(), item.mods[0].values[0], item.mods[0].ranges[0]), ("+51% to Fire Resistance", 51.0, (50.0, 56.0)));
        assert_eq!(item.mods[0].display, "+37(36-40)% to Fire Resistance", "shown as the game shows it");
        assert_eq!(item.mods[1].text, "Leeches 10.62% of Physical Damage as Life");
        assert_eq!((item.mods[2].kind, item.mods[2].values[0]), (ModKind::Desecrated, 67.0), "nothing raises this one");
        assert_eq!(item.mods[2].display, "67(60-80)% increased Desecrated Modifier magnitudes");
    }

    #[test]
    fn an_items_state_is_read_from_its_last_lines() {
        let ring = |state: &str| parse(&format!("Item Class: Rings\nRarity: Rare\nX\nRuby Ring\n--------\nItem Level: 80\n--------\n{state}\n")).unwrap();
        assert!(ring("nothing").modifiable());
        let twice = ring("Twice Corrupted");
        assert!(twice.corrupted && twice.twice_corrupted && !twice.modifiable());
        assert!(ring("Mirrored").mirrored && ring("Sanctified").sanctified && ring("Unmodifiable").unmodifiable);
        assert_eq!((ring("Unidentified (Tier 4)").unidentified, ring("Unidentified (Tier 4)").unidentified_tier), (true, Some(4)));
        assert_eq!((ring("Unidentified").unidentified, ring("Unidentified").unidentified_tier), (true, None));
        let hidden = parse("Item Class: Jewels\nRarity: Unique\nHeart\nDiamond\n--------\nLimited to: 1\n--------\n{ Prefix Modifier \"Veiled\" }\nDesecrated Prefix\n{ Suffix Modifier \"Veiled\" }\nDesecrated Suffix\n").unwrap();
        assert_eq!((hidden.unrevealed, hidden.mods.len()), (2, 0));
    }

    #[test]
    fn a_base_is_named_without_the_word_before_it() {
        let normal = parse("Item Class: Helmets\nRarity: Normal\nSuperior Divine Crown\n--------\nQuality: +9% (augmented)\nArmour: 1,174 (augmented)\n--------\nItem Level: 81\n").unwrap();
        assert_eq!(normal.base, "Divine Crown");
        assert_eq!((normal.property("Armour"), normal.property("Evasion Rating")), (Some(1174.0), None));
        let unknown = parse("Item Class: Rings\nRarity: Magic\nExceptional Sapphire Ring\n--------\nItem Level: 54\n--------\nUnidentified\n").unwrap();
        assert_eq!(unknown.base, "Sapphire Ring");
        // A rare's own name may well begin with it.
        assert_eq!(parse("Item Class: Rings\nRarity: Rare\nX\nSuperior Ring\n").unwrap().base, "Superior Ring");
        // As a player reported it: "Unknown item base type".
        let reported = parse("Item Class: Two Hand Swords\nRarity: Normal\nExceptional Regalia Longsword\n--------\nQuality: +22% (augmented)\nPhysical Damage: 77-127 (augmented)\nCritical Hit Chance: 5.00%\nAttacks per Second: 1.25\n--------\nRequires: Level 58, 63 (augmented) Str, 44 (augmented) Dex\n--------\nItem Level: 82\n--------\n{ Implicit Modifier }\nPurifies on Killing Blow\n").unwrap();
        assert_eq!((reported.base.as_str(), reported.quality, reported.item_level), ("Regalia Longsword", Some(22), Some(82)));
        // A name of its own, not a word before one.
        assert_eq!(parse("Item Class: Stackable Currency\nRarity: Currency\nExceptional Verisium\n--------\nStack Size: 1/20\n").unwrap().base, "Exceptional Verisium");
    }

    #[test]
    fn granted_skills_gem_sockets_and_relics() {
        let wand = parse("Item Class: Wands\nRarity: Rare\nX\nWithered Wand\n--------\nItem Level: 82\n--------\nGrants Skill: Level 20 Chaos Bolt\n--------\n{ Suffix Modifier \"of the Apt\" (Tier: 4) }\n20% reduced Attribute Requirements\n").unwrap();
        assert_eq!((wand.mods[0].kind, wand.mods[0].values[0], wand.mods.len()), (ModKind::Skill, 20.0, 2));
        assert!(wand.properties.contains(&"Grants Skill: Level 20 Chaos Bolt".to_owned()), "the card shows it");
        let gem = parse("Rarity: Gem\nMirage Archer\n--------\nBuff, Persistent\nLevel: 14\n--------\nSockets: G G G G \n--------\nMirage duration is 5.7 seconds\n").unwrap();
        assert_eq!((gem.gem_level, gem.gem_sockets, gem.sockets, gem.mods.len()), (Some(14), 4, 0, 0));
        let relic = parse("Item Class: Relics\nRarity: Magic\nX Urn Relic\n--------\nItem Level: 60\n--------\n{ Prefix Modifier \"X\" (Tier: 1) }\n5(4-6)% increased Defences\n").unwrap();
        assert_eq!(relic.mods[0].kind, ModKind::Sanctum);
        assert!(relic.mods[0].kind.is_explicit());
    }

    #[test]
    fn a_charm_or_a_flask_describes_itself_without_modifiers() {
        let text = "Item Class: Charms\nRarity: Magic\nSprouting Silver Charm\n--------\nLasts 3.40 Seconds\nConsumes 20 of 60 Charges on use\nCurrently has 0 Charges\nYour speed is unaffected by Slows\n--------\nItem Level: 80\n--------\n+5 to Strength\n";
        let mods: Vec<_> = parse(text).unwrap().mods.into_iter().map(|m| m.text).collect();
        assert_eq!(mods, ["+5 to Strength"]);
    }

    #[test]
    fn roll_ranges_go_with_their_numbers() {
        assert_eq!(roll_ranges("Adds 1 to 50(46-66) Lightning Damage"), [(1.0, 1.0), (46.0, 66.0)]);
        assert_eq!(roll_ranges("48(50-46)% reduced Duration of Bleeding on You"), [(46.0, 50.0)]);
        assert_eq!(roll_ranges("+4.4(3.81-4.4)% to Critical Hit Chance"), [(3.81, 4.4)]);
        assert_eq!(roll_ranges("+3(-5-10)% to Chaos Resistance"), [(-5.0, 10.0)]);
        assert!(roll_ranges("+7 to Level of all Projectile Skills").is_empty());
        assert_eq!(without_separators("1,234/5,000, 12,34"), "1234/5000, 12,34");
        assert_eq!(with_numbers("Adds 3 to 7.5% x", &[4.0, 7.849999]), "Adds 4 to 7.85% x");
    }

    #[test]
    fn socketed_items_fill_sockets_in_order() {
        let text = "Item Class: Body Armours\nRarity: Rare\nX\nY\n--------\nSockets: S S S \n--------\nItem Level: 80\n--------\n{ Rune Modifier \"Perfect Desert Rune\" }\n+14(12-16)% to Fire Resistance (rune)\n+10% to Fire Damage (rune)\n+20 to maximum Life (rune)\n";
        let item = parse(text).unwrap();
        assert_eq!(item.mods[0].source.as_deref(), Some("Perfect Desert Rune"));
        assert_eq!(item.mods[0].text, "+14% to Fire Resistance");
        // Two lines from the named rune → one socket; the line after it under the same
        // header also names it, so it is the same rune too.
        assert_eq!(item.socketed(), vec![Some("Perfect Desert Rune".to_owned())]);

        let plain = parse("Item Class: Body Armours\nRarity: Rare\nX\nY\n--------\nSockets: S S \n--------\n+14% to Fire Resistance (rune)\n+20 to maximum Life (rune)\n+5 to Strength (rune)\n").unwrap();
        assert_eq!(plain.socketed(), vec![None, None]);
    }

    #[test]
    fn stack_size_with_thousands_separators() {
        let item = parse("Item Class: Stackable Currency\nRarity: Currency\nGold\n--------\nStack Size: 1,234/5,000\n").unwrap();
        assert_eq!(item.stack_size, Some(1234));
        assert_eq!(parse(CURRENCY).unwrap().stack_size, Some(3));
    }

    #[test]
    fn magic_item_base_is_found_in_its_name() {
        let text = "Item Class: Rings\nRarity: Magic\nSturdy Sapphire Ring of the Whale\n--------\nItem Level: 40\n--------\n+20% to Cold Resistance (implicit)\n--------\n+30 to maximum Life\n";
        let mut item = parse(text).unwrap();
        assert_eq!(item.base, "Sturdy Sapphire Ring of the Whale");
        assert_eq!(item.trade_category(), Some("accessory.ring"));
        assert!(item.resolve_magic_base(["Ring", "Sapphire Ring", "Ruby Ring", "Iron Ring"]));
        assert_eq!(item.base, "Sapphire Ring", "the longest known base wins");
        let mut unknown = parse(text).unwrap();
        assert!(!unknown.resolve_magic_base(["Ruby Ring", "Ringmail"]));
        assert_eq!(unknown.base, "Sturdy Sapphire Ring of the Whale");
        // Whole words only.
        let mut mail = parse("Item Class: Body Armours\nRarity: Magic\nGlinting Ringmail of Ice\n--------\n+10 to Armour\n").unwrap();
        assert!(mail.resolve_magic_base(["Ring", "Ringmail"]));
        assert_eq!(mail.base, "Ringmail");
    }

    fn desert_runes() -> Vec<Socketable> {
        let rune = |name: &str, armour: &str, weapon: &str| Socketable {
            name: name.to_owned(),
            effects: vec![format!("Armour: {armour}"), format!("Martial Weapon: {weapon}")],
        };
        vec![
            rune("Lesser Desert Rune", "+10% to Fire Resistance", "Adds 4 to 6 Fire Damage"),
            rune("Desert Rune", "+14% to Fire Resistance", "Adds 7 to 11 Fire Damage"),
            rune("Greater Desert Rune", "+18% to Fire Resistance", "Adds 13 to 16 Fire Damage"),
            rune("Perfect Desert Rune", "+22% to Fire Resistance", "Adds 17 to 20 Fire Damage"),
        ]
    }

    #[test]
    fn identical_runes_merged_into_one_line_fill_every_socket() {
        // Horror Core: two Greater Desert Runes, shown by the game as one summed line.
        let text = "Item Class: Crossbows\nRarity: Rare\nHorror Core\nPiercing Crossbow\n--------\nSockets: S S \n--------\nItem Level: 79\n--------\nAdds 26 to 32 Fire Damage (rune)\n--------\n+40 to Dexterity\n";
        let item = parse(text).unwrap();
        assert_eq!(item.socketed(), vec![None], "without rune data: one unknown rune");
        let two = Some("Greater Desert Rune".to_owned());
        assert_eq!(item.socketed_with(&desert_runes()), vec![two.clone(), two]);
        // The popup still searches it as one mod with the summed values.
        let runes: Vec<&Mod> = item.mods.iter().filter(|m| m.kind == ModKind::Rune).collect();
        assert_eq!(runes.len(), 1);
        assert_eq!(runes[0].values, [26.0, 32.0]);
    }

    #[test]
    fn merged_rune_count_is_capped_and_mixed_runes_kept() {
        // Three Desert Runes' worth on two sockets is more than fits, and 2 x Perfect (44) is
        // not 42: no fit, one unknown rune.
        let capped = parse("Item Class: Body Armours\nRarity: Rare\nX\nY\n--------\nSockets: S S \n--------\n+42% to Fire Resistance (rune)\n").unwrap();
        assert_eq!(capped.socketed_with(&desert_runes()), vec![None], "3x is more than the sockets: no fit");
        let mixed = parse("Item Class: Body Armours\nRarity: Rare\nX\nY\n--------\nSockets: S S S \n--------\n+36% to Fire Resistance (rune)\n+20 to maximum Life (rune)\n").unwrap();
        let greater = Some("Greater Desert Rune".to_owned());
        assert_eq!(mixed.socketed_with(&desert_runes()), vec![greater.clone(), greater, None]);
        // Named by the advanced copy: the name stays, the values give the count.
        let named = parse("Item Class: Body Armours\nRarity: Rare\nX\nY\n--------\nSockets: S S \n--------\n{ Rune Modifier \"Desert Rune\" }\n+28% to Fire Resistance (rune)\n").unwrap();
        assert_eq!(named.socketed_with(&desert_runes()), vec![Some("Desert Rune".to_owned()); 2]);
    }

    #[test]
    fn computes_weapon_dps() {
        let dps = parse(ADVANCED).unwrap().dps().unwrap();
        assert!((dps.physical - 207.6).abs() < 0.01);
        assert!((dps.elemental - 33.0).abs() < 0.01);
        assert!((dps.total() - 240.6).abs() < 0.01);
        assert_eq!(parse(RARE).unwrap().dps(), None);
    }

    #[test]
    fn strips_roll_ranges_only() {
        assert_eq!(strip_ranges("+66(65-74)% to Fire Resistance"), "+66% to Fire Resistance");
        assert_eq!(strip_ranges("-10(-15--10)% to Cold Resistance"), "-10% to Cold Resistance");
        assert_eq!(strip_ranges("1.5(1.2-1.8)% of Damage"), "1.5% of Damage");
        assert_eq!(strip_ranges("Grants (augmented) 5"), "Grants (augmented) 5");
        assert_eq!(strip_ranges("Gain 5 (Level 3)"), "Gain 5 (Level 3)");
    }

    #[test]
    fn rejects_random_text() {
        assert_eq!(parse("hello world"), Err(ParseError::NotAnItem));
    }

    #[test]
    fn template_handles_decimals() {
        assert_eq!(template("1.5% of Damage Leeched as Life"), "#% of Damage Leeched as Life");
    }
}
