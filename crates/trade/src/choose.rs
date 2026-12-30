//! What a price check of an item asks for: which of its modifiers and properties, and how much
//! of each.
//!
//! A search for everything an item has finds nothing; one for its name alone finds items that
//! have nothing else in common with it. What opens ticked is what a buyer pays for, and the
//! rest is a click away.
//!
//! Several of the rules follow Exiled Exchange 2 (MIT, © 2020 Alexander Drozdov): a weapon by
//! its damage and an armour piece by its defences at full quality, any base of the kind where
//! the base does not matter, and how many sockets are usual.

use serde_json::{Value, json};
use sigil_item::{Item, Mod, ModKind, Rarity};

use crate::{BROAD, ModFilter, StatIndex, normalize};

/// How a price check of an item opens.
#[derive(Debug, Clone)]
pub struct Opening {
    /// The item as a search sees it ([`combined`]). After its own modifiers come the single
    /// ones its totals are made of, for a search that wants one of them by itself (cold
    /// resistance rather than any resistance).
    pub item: Item,
    /// How many of its modifiers come before those.
    pub own: usize,
    /// One for each of its modifiers.
    pub rows: Vec<Row>,
    pub properties: Vec<Property>,
    /// What else a rare rolled, as indices into its modifiers: what does not open ticked, and
    /// the single ones behind its totals. An item with most of these too is the closest there
    /// is ([`most_of`]).
    pub rest: Vec<usize>,
    /// The trade site's category to ask for instead of the base type, where another base
    /// would do as well: any ring, any helmet with these defences.
    pub any_base: Option<&'static str>,
}

/// One modifier as a filter.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Row {
    /// The trade site has a stat for it.
    pub searchable: bool,
    pub ticked: bool,
    /// In sight even while it is not asked for: what was rolled on this very item.
    pub shown: bool,
    /// The number the trade site compares a bound with.
    value: Option<f64>,
    /// The lowest and the highest it can roll on a unique, where every other one has the same
    /// modifier: a step is then a share of what can differ.
    range: Option<(f64, f64)>,
    /// How many decimals the item shows.
    decimals: i32,
    /// "+5 to Level of all Skills": one level less is another price.
    level: bool,
    /// The more of it the worse the item: asked for with a maximum.
    pub worse: bool,
}

impl Row {
    fn new(item: &Item, m: &Mod, stats: Option<&StatIndex>) -> Row {
        let found = stats.and_then(|stats| stats.find(item, m));
        // Without the site's list (still on its way) every modifier is taken for a known one.
        let (value, range) = match (&found, stats) {
            (Some(found), _) => (found.value, found.range),
            (None, None) => (m.average(), average_range(&m.ranges)),
            (None, Some(_)) => (None, None),
        };
        let decimals = |v: &f64| v.to_string().split_once('.').map_or(0, |(_, d)| d.len().min(2) as i32);
        let text = m.text.to_ascii_lowercase();
        Row {
            searchable: found.is_some() || stats.is_none(),
            ticked: false,
            shown: false,
            value,
            range: range.filter(|_| item.rarity == Some(Rarity::Unique)),
            // The average of two whole numbers can lie between two.
            decimals: m.values.iter().map(decimals).max().unwrap_or(0).max(i32::from(m.values.len() > 1)),
            level: text.contains("to level of"),
            worse: normalize(&m.template()).contains("-#") || text.contains(" taken") && (text.contains("increased") || text.contains(" more ")),
        }
    }

    /// The least and the most to ask for at a tolerance (0.1 = 10% under the item's own).
    pub fn bounds(&self, tolerance: f64) -> (Option<f64>, Option<f64>) {
        let Some(value) = self.value else { return (None, None) };
        // A level less, or a roll that is no longer the best there is, is another price.
        let whole = self.level || self.range.is_some_and(|(low, high)| value == if self.worse { low } else { high });
        let step = match self.range {
            _ if whole && tolerance <= BROAD => 0.0,
            Some((low, high)) => (high - low) * tolerance,
            None => value * tolerance,
        };
        if self.worse {
            return (None, Some(-lowered(-value - step, self.decimals)));
        }
        let least = lowered(value - step, self.decimals);
        // No item of the name has less than the lowest roll.
        (Some(self.range.map_or(least, |(low, _)| least.max(low.min(value)))), None)
    }

    /// How good the roll is, from 0 to 1 (more for one corruption took past its range).
    fn roll(&self) -> Option<f64> {
        let (low, high) = self.range.filter(|(low, high)| high > low)?;
        Some((self.value? - low) / (high - low))
    }
}

/// What to ask for of a number at a tolerance (0.1 = 10% less), rounded as [`Row::bounds`] are.
pub fn less(value: f64, tolerance: f64, decimals: i32) -> f64 {
    lowered(value * (1.0 - tolerance), decimals)
}

/// A bound rounded the way that finds more items, but not so far that a small whole number
/// loses a fifth or a half of itself: 10% under 5 is 5.
fn lowered(v: f64, decimals: i32) -> f64 {
    let steps = 10f64.powi(if v.abs() < 10.0 { decimals } else { 0 });
    if steps == 1.0 && v.abs() < 10.0 { v.round() } else { (v * steps + 1e-6).floor() / steps }
}

/// Both ends of a number that is the average of several.
pub(crate) fn average_range(ranges: &[(f64, f64)]) -> Option<(f64, f64)> {
    let n = ranges.len() as f64;
    (!ranges.is_empty()).then(|| (ranges.iter().map(|r| r.0).sum::<f64>() / n, ranges.iter().map(|r| r.1).sum::<f64>() / n))
}

/// The search a price check of `item` opens with.
pub fn opening(item: &Item, stats: Option<&StatIndex>) -> Opening {
    let unique = item.rarity == Some(Rarity::Unique);
    let whole = stats.map_or_else(|| item.clone(), |stats| joined(item, stats));
    // Uniques are found by name, with their own modifiers to compare rolls: no totals.
    let mut search = if item.priced_by_name() { whole.clone() } else { combined(&whole) };
    let own = search.mods.len();
    let singles: Vec<Mod> = whole.mods.iter().filter(|m| shares(m).is_some() && !search.mods.contains(m)).cloned().collect();
    search.mods.extend(singles);
    let mut rows: Vec<Row> = search.mods.iter().map(|m| Row::new(&search, m, stats)).collect();
    let properties = if item.priced_by_name() && !unique { Vec::new() } else { properties(&search) };
    if unique {
        tick_unique(&search, stats, &mut rows);
    } else if !item.priced_by_name() {
        tick(&search, own, &properties, &mut rows);
    }
    let asked = |keys: &[&str]| properties.iter().any(|p| p.wanted && keys.contains(&p.key));
    let any_base = kind_of(item).filter(|kind| {
        item.rarity == Some(Rarity::Rare)
            && !item.unidentified
            && match kind.split_once('.') {
                Some(("accessory", _)) => any_jewellery(&whole).is_some(),
                // What its base gives is in the numbers asked for, unless it gives more.
                Some(("armour", _)) => asked(&DEFENCES) && !search.mods[..own].iter().any(|m| m.kind == ModKind::Implicit),
                Some(("weapon", _)) => asked(&DAMAGE) && !search.mods[..own].iter().any(|m| m.kind == ModKind::Implicit),
                _ => false,
            }
    });
    let rest = if item.rarity == Some(Rarity::Rare) && !item.unidentified && !item.priced_by_name() && item.class != "Waystones" {
        rest(&search, stats, &properties, &rows)
    } else {
        Vec::new()
    };
    Opening { item: search, own, rows, rest, properties, any_base }
}

/// The rolls of an item its search does not ask for one by one ([`Opening::rest`]).
fn rest(item: &Item, stats: Option<&StatIndex>, properties: &[Property], rows: &[Row]) -> Vec<usize> {
    let asked = |keys: &[&str]| properties.iter().any(|p| p.wanted && keys.contains(&p.key));
    let (damage, defences) = (asked(&DAMAGE), asked(&DEFENCES));
    let all = item.mods.iter().zip(rows).enumerate().filter(|(_, (m, row))| {
        let text = normalize(&m.template());
        // What the item's damage and defences count is asked for with those.
        let counted = damage && (adds_damage(&text) || text.ends_with("accuracy rating")) || defences && adds_defences(&text);
        m.kind.is_explicit() && row.searchable && !row.ticked && !counted && stats.is_some_and(|s| s.find(item, m).is_some_and(|f| !f.turned))
    });
    all.map(|(i, _)| i).collect()
}

/// How many of `n` modifiers an item needs to be called close: more than half, one of two. One
/// alone says nothing of the rest.
pub fn most(n: usize) -> Option<usize> {
    match n {
        0 | 1 => None,
        2 => Some(1),
        n => Some(n / 2 + 1),
    }
}

/// Of these modifiers, ask for most, whichever they are.
pub fn most_of(query: &mut Value, item: &Item, stats: &StatIndex, of: &[ModFilter]) {
    let filters: Vec<Value> = of
        .iter()
        .filter_map(|f| {
            let mut filter = json!({ "id": stats.find(item, item.mods.get(f.index)?)?.ids.first()? });
            for (key, bound) in [("min", f.min), ("max", f.max)] {
                if let Some(bound) = bound {
                    filter["value"][key] = json!(bound);
                }
            }
            Some(filter)
        })
        .collect();
    let Some(least) = most(filters.len()) else { return };
    let group = json!({ "type": "count", "value": { "min": least }, "filters": filters });
    match query["query"]["stats"].as_array_mut() {
        Some(groups) => groups.push(group),
        None => query["query"]["stats"] = json!([group]),
    }
}

/// The trade site's category of an item, told by its base's name where its class is not known
/// (a tooltip read off the screen).
pub fn kind_of(item: &Item) -> Option<&'static str> {
    item.trade_category().or_else(|| match jewellery(&item.base)? {
        "ring" => Some("accessory.ring"),
        "amulet" => Some("accessory.amulet"),
        _ => Some("accessory.belt"),
    })
}

/// `ring`, `amulet` or `belt` when a base's name ends so ("Sapphire Ring", not "Ring Mail").
pub(crate) fn jewellery(base: &str) -> Option<&'static str> {
    let last = base.split_whitespace().next_back()?;
    ["ring", "amulet", "belt"].into_iter().find(|kind| last.eq_ignore_ascii_case(kind))
}

/// The category of a rare ring, amulet or belt whose base gives nothing a total does not
/// count: another base that reaches the same totals is worth the same. `item` is the item
/// itself, not yet [`combined`].
pub fn any_jewellery(item: &Item) -> Option<&'static str> {
    let kind = kind_of(item).filter(|kind| kind.starts_with("accessory.") && item.rarity == Some(Rarity::Rare))?;
    let mut implicit = item.mods.iter().filter(|m| m.kind == ModKind::Implicit).peekable();
    (implicit.peek().is_some() && implicit.all(|m| shares(m).is_some())).then_some(kind)
}

/// The filters of an item priced by its modifiers.
fn tick(item: &Item, own: usize, properties: &[Property], rows: &mut [Row]) {
    // What every item of the base has says nothing of this one.
    if item.unidentified {
        return;
    }
    let asked = |keys: &[&str]| properties.iter().any(|p| p.wanted && keys.contains(&p.key));
    let (damage, defences, spirit) = (asked(&DAMAGE), asked(&DEFENCES), asked(&["spirit"]));
    // A modifier its item's own numbers already count: asked for with those.
    let counted = |text: &str| {
        damage && (adds_damage(text) || text.ends_with("accuracy rating")) || defences && adds_defences(text) || spirit && text == "#% increased spirit"
    };
    // Items with a few modifiers are told apart by all of them.
    let few = item.rarity == Some(Rarity::Magic) || matches!(item.class.as_str(), "Jewels" | "Tablet" | "Relics" | "Charms" | "Life Flasks" | "Mana Flasks");
    // What the monsters of a map do is not what the map is bought for.
    let map = item.class == "Waystones";
    // A lower tier is rarely what an item is bought for; on a corrupted one it stays for good.
    let lowest = if item.corrupted { 5 } else { 3 };
    for (m, row) in item.mods.iter().zip(rows.iter_mut()).take(own) {
        row.shown = !map && (m.kind.is_explicit() || m.kind == ModKind::Pseudo) || corruption(item, m);
        if !row.searchable {
            continue;
        }
        let text = normalize(&m.template());
        let wanted = !minor_kind(m) && !counted(&text);
        row.ticked = match m.kind {
            ModKind::Pseudo => wanted,
            ModKind::Enchant => wanted && corruption(item, m),
            ModKind::Skill => skill_counts(m),
            ModKind::Implicit | ModKind::Rune => false,
            _ => {
                wanted && !map && (few || m.tier.is_none_or(|t| t <= lowest) || ["to level of", "# to spirit", "increased movement speed"].iter().any(|t| text.contains(t)))
            }
        };
    }
    // An item with none of that is still compared by what it has. For a corrupted one its bonus
    // and its defences alone will not do: what it rolled is there to stay.
    let told = properties.iter().any(|p| p.wanted) || rows.iter().any(|r| r.ticked);
    // A total can be made of the corruption's bonus or of what the base has, and of no roll.
    let of_rolls = |m: &Mod| {
        let total = TOTALS.iter().position(|t| m.text.ends_with(t));
        total.is_some_and(|i| item.mods[own..].iter().any(|part| part.kind.is_explicit() && shares(part).is_some_and(|s| s[i] > 0.0)))
    };
    let rolled = item.mods.iter().zip(rows.iter()).any(|(m, r)| r.ticked && (m.kind.is_explicit() || m.kind == ModKind::Pseudo && of_rolls(m)));
    if map || told && (rolled || !item.corrupted) {
        return;
    }
    // Kinds that rarely decide a price only when there is nothing else to go by.
    for minor in if told { &[false][..] } else { &[false, true] } {
        let mut any = false;
        for (m, row) in item.mods.iter().zip(rows.iter_mut()).take(own) {
            if row.searchable && m.kind.is_explicit() && !counted(&normalize(&m.template())) && (*minor || !minor_kind(m)) {
                (row.ticked, any) = (true, true);
            }
        }
        if any {
            break;
        }
    }
}

/// The filters of a unique: what makes this one better than another of its name.
fn tick_unique(item: &Item, stats: Option<&StatIndex>, rows: &mut [Row]) {
    const FEW: usize = 3;
    let mut rolled: Vec<(usize, f64)> = Vec::new();
    let mut ticked = 0;
    for (i, (m, row)) in item.mods.iter().zip(rows.iter_mut()).enumerate().filter(|(_, (_, row))| row.searchable) {
        // What only some of them have: a corruption's bonus, one of several a unique can come with.
        let choice = m.kind.is_explicit() && stats.and_then(|s| s.find(item, m)).is_some_and(|f| f.ids.iter().all(|id| id.contains('|')));
        let special = choice || m.vaal || corruption(item, m);
        let roll = row.roll().filter(|_| m.kind.is_explicit());
        row.shown = special || roll.is_some();
        row.ticked = special && !doubtful(m);
        ticked += usize::from(row.ticked);
        if let Some(roll) = roll.filter(|_| !row.ticked && !doubtful(m)) {
            rolled.push((i, roll));
        }
    }
    // The best of its rolls: asking for all of many finds none.
    let room = FEW.saturating_sub(ticked);
    if rolled.len() > room {
        rolled.sort_by(|a, b| b.1.total_cmp(&a.1));
        rolled.truncate(room);
    }
    rolled.into_iter().for_each(|(i, _)| rows[i].ticked = true);
}

/// A bonus corruption gave the item. An amulet's anointment is written the same way, and
/// anyone can put another in its place.
fn corruption(item: &Item, m: &Mod) -> bool {
    item.corrupted && m.kind == ModKind::Enchant && !m.text.starts_with("Allocates ")
}

/// A granted skill of a level few items of the base have. Some grant one nobody buys them for.
fn skill_counts(m: &Mod) -> bool {
    m.values.first().is_some_and(|level| *level >= 19.0) && !["Parry", "Raise Shield", "Spear Throw"].iter().any(|s| m.text.ends_with(s))
}

/// Whether more of it is better cannot be told from the words: a player has to say.
fn doubtful(m: &Mod) -> bool {
    const WORDS: [&str; 9] = ["reduced", "less", "fewer", "taken", "lose", "sacrifice", "cost", "requirement", "-"];
    let text = m.text.to_ascii_lowercase();
    WORDS.iter().any(|w| text.split_whitespace().any(|word| word.starts_with(w)))
}

/// A modifier that rarely decides an item's price, whatever it rolled.
pub fn minor_kind(m: &Mod) -> bool {
    const MINOR: [&str; 9] = [
        "stun threshold",
        "ailment threshold",
        "light radius",
        "attribute requirements",
        "total to attributes",
        "thorns",
        "mana regeneration",
        "life regeneration",
        "per enemy killed",
    ];
    let text = m.text.to_ascii_lowercase();
    // How long an ailment lasts on the character.
    MINOR.iter().any(|t| text.contains(t)) || text.contains("duration") && text.ends_with(" on you")
}

/// The mods that tell similar items apart, as indices into a [`combined`] item: its
/// explicit mods and totals with a known stat, minor kinds left out.
pub fn identity(item: &Item, stats: &StatIndex) -> Vec<usize> {
    item.mods
        .iter()
        .enumerate()
        .filter(|(_, m)| (m.kind.is_explicit() || m.kind == ModKind::Pseudo) && !minor_kind(m))
        .filter(|(_, m)| stats.find(item, m).is_some())
        .map(|(i, _)| i)
        .collect()
}

/// Put the filters a price hangs on most first: when a search has room for a few only, those
/// are asked for ([`crate::reach::fit`]).
pub fn by_worth(item: &Item, filters: &mut [ModFilter]) {
    filters.sort_by_key(|f| {
        let Some(m) = item.mods.get(f.index) else { return (true, u32::MAX) };
        let text = normalize(&m.template());
        let sought = m.kind == ModKind::Pseudo || ["to level of", "# to spirit", "increased movement speed"].iter().any(|t| text.contains(t));
        // No tier is told of: between the good ones and the others.
        (minor_kind(m), if sought { 0 } else { m.tier.map_or(3, u32::from) })
    });
}

/// The filter for items with as much of a modifier as `item` has, less a tolerance.
pub fn as_much(item: &Item, stats: &StatIndex, index: usize, tolerance: f64) -> ModFilter {
    let (min, max) = item.mods.get(index).map_or((None, None), |m| Row::new(item, m, Some(stats)).bounds(tolerance));
    ModFilter { index, min, max }
}

/// The item with every modifier the trade site lists as one stat on one line: some take
/// several on the item (`Adds a Mirror of Delirium to a Map` / `10 uses remaining`).
fn joined(item: &Item, stats: &StatIndex) -> Item {
    const LINES: usize = 5;
    let whole = |lines: &[Mod]| {
        let line = |of: fn(&Mod) -> &str| lines.iter().map(of).collect::<Vec<_>>().join(" ");
        // A line without ranges has fixed numbers.
        let ranges = lines.iter().flat_map(|m| if m.ranges.is_empty() { m.values.iter().map(|v| (*v, *v)).collect() } else { m.ranges.clone() });
        Mod {
            text: line(|m| &m.text),
            display: line(|m| &m.display),
            values: lines.iter().flat_map(|m| m.values.iter().copied()).collect(),
            ranges: if lines.iter().all(|m| m.ranges.is_empty()) { Vec::new() } else { ranges.collect() },
            ..lines[0].clone()
        }
    };
    let mut mods = Vec::with_capacity(item.mods.len());
    let mut rest = &item.mods[..];
    while let Some(first) = rest.first() {
        let lines = rest.iter().take_while(|m| m.block > 0 && m.block == first.block && m.kind == first.kind).count();
        let one = (2..=lines.min(LINES)).rev().find_map(|n| {
            let one = whole(&rest[..n]);
            stats.find(item, &one).is_some().then_some((n, one))
        });
        let (n, one) = one.unwrap_or_else(|| (1, first.clone()));
        mods.push(one);
        rest = &rest[n..];
    }
    Item { mods, ..item.clone() }
}

/// The totals of [`combined`], as written after their number.
const TOTALS: [&str; 4] = ["% total Elemental Resistance", " total maximum Life", " total to Attributes", "% total to Chaos Resistance"];

/// The totals a search can ask for whatever the item has: each with its stat.
pub fn totals(stats: &StatIndex) -> Vec<(String, String)> {
    TOTALS.iter().filter_map(|t| Some((format!("+#{t}"), stats.lookup(ModKind::Pseudo, &format!("+#{t}"))?.to_owned()))).collect()
}

/// What one point of a modifier's number adds to each of [`TOTALS`].
fn shares(m: &Mod) -> Option<[f64; 4]> {
    if m.kind == ModKind::Pseudo || m.values.len() != 1 {
        return None;
    }
    Some(match normalize(&m.template()).as_str() {
        "#% to fire resistance" | "#% to cold resistance" | "#% to lightning resistance" => [1.0, 0.0, 0.0, 0.0],
        "#% to fire and cold resistances" | "#% to fire and lightning resistances" | "#% to cold and lightning resistances" => [2.0, 0.0, 0.0, 0.0],
        "#% to all elemental resistances" => [3.0, 0.0, 0.0, 0.0],
        "#% to fire and chaos resistances" | "#% to cold and chaos resistances" | "#% to lightning and chaos resistances" => [1.0, 0.0, 0.0, 1.0],
        "#% to chaos resistance" => [0.0, 0.0, 0.0, 1.0],
        "# to maximum life" => [0.0, 1.0, 0.0, 0.0],
        "# to strength" => [0.0, 2.0, 1.0, 0.0],
        "# to dexterity" | "# to intelligence" => [0.0, 0.0, 1.0, 0.0],
        "# to strength and dexterity" | "# to strength and intelligence" => [0.0, 2.0, 2.0, 0.0],
        "# to dexterity and intelligence" => [0.0, 0.0, 2.0, 0.0],
        "# to all attributes" => [0.0, 2.0, 3.0, 0.0],
        _ => return None,
    })
}

/// What a modifier of the item adds to one of its totals: +27 to Strength is 54 of its life.
pub fn part_of(m: &Mod, total: &Mod) -> Option<f64> {
    let i = TOTALS.iter().position(|t| total.kind == ModKind::Pseudo && total.text.ends_with(t))?;
    Some(shares(m)?[i] * m.values[0]).filter(|n| *n > 0.0)
}

/// The item as a search sees it: resistances, life and attributes from every source
/// (explicit, implicit, runes) folded into the trade site's totals, the way a buyer
/// compares items. A ring with +10% and +12% to all and +23% to cold becomes
/// "+89% total Elemental Resistance", which also finds rings that reach it differently.
/// Each total takes the place of the first mod it replaces. Strength counts twice
/// towards life (2 life each) when the item has a life mod, as on the trade site.
///
/// A total of runes alone is none of the item's worth, for anyone can socket them: those stay
/// as they are. Two modifiers of one stat become one, as the trade site adds them up.
pub fn combined(item: &Item) -> Item {
    const LIFE: usize = 1;
    let own = |m: &&Mod| m.kind != ModKind::Rune;
    let has_life = item.mods.iter().filter(own).any(|m| normalize(&m.template()) == "# to maximum life" && m.values.len() == 1);
    // Which of the totals the item gets.
    let mut made = [false; 4];
    for m in item.mods.iter().filter(own) {
        for (i, share) in shares(m).into_iter().flatten().enumerate() {
            made[i] |= share > 0.0 && (i != LIFE || has_life);
        }
    }
    // What a modifier adds to each of those.
    let adds = |m: &Mod| -> [f64; 4] {
        let Some(shares) = shares(m) else { return [0.0; 4] };
        std::array::from_fn(|i| if made[i] { shares[i] * m.values[0] } else { 0.0 })
    };
    let total = |i: usize| {
        let parts = || item.mods.iter().filter(|m| adds(m)[i] > 0.0);
        let n: f64 = parts().map(|m| adds(m)[i]).sum();
        let text = format!("+{n}{}", TOTALS[i]);
        Mod { display: text.clone(), text, kind: ModKind::Pseudo, values: vec![n], tier: parts().filter_map(|m| m.tier).min(), ..Mod::default() }
    };
    let mut placed = [false; 4];
    let mut mods: Vec<Mod> = Vec::with_capacity(item.mods.len());
    for m in &item.mods {
        let adds = adds(m);
        if adds.iter().all(|v| *v <= 0.0) {
            match mods.iter_mut().find(|o| same_stat(o, m)) {
                Some(twin) => *twin = added(twin, m),
                None => mods.push(m.clone()),
            }
            continue;
        }
        for i in (0..4).filter(|i| adds[*i] > 0.0) {
            if !std::mem::replace(&mut placed[i], true) {
                mods.push(total(i));
            }
        }
    }
    Item { mods, ..item.clone() }
}

/// Two rolled modifiers with the same words: a hybrid roll beside a plain one. Not one with a
/// number among its words (`per 10 Spirit`), which two of them would add up as well.
fn same_stat(a: &Mod, b: &Mod) -> bool {
    let text = normalize(&a.template());
    a.kind.is_explicit()
        && b.kind.is_explicit()
        && a.values.len() == b.values.len()
        && (a.values.len() == 1 || a.values.len() == 2 && text.starts_with("adds # to # "))
        && text == normalize(&b.template())
}

fn added(a: &Mod, b: &Mod) -> Mod {
    let tier = a.tier.into_iter().chain(b.tier).min();
    Mod { tier, ..a.with_values(a.values.iter().zip(&b.values).map(|(a, b)| a + b).collect()) }
}

/// A weapon's own modifier that its damage per second counts, by its text.
fn adds_damage(text: &str) -> bool {
    matches!(text, "#% increased physical damage" | "#% increased attack speed")
        || text
            .strip_prefix("adds # to # ")
            .and_then(|t| t.strip_suffix(" damage"))
            .is_some_and(|kind| matches!(kind, "physical" | "fire" | "cold" | "lightning" | "chaos"))
}

/// An armour piece's own modifier that the defences it shows count, by its text
/// (`# to maximum energy shield`, `#% increased armour and evasion`).
fn adds_defences(text: &str) -> bool {
    text.strip_prefix("#% increased ")
        .or_else(|| text.strip_prefix("# to "))
        .is_some_and(|t| t.split([' ', ',']).all(|w| matches!(w, "" | "and" | "maximum" | "armour" | "evasion" | "rating" | "energy" | "shield")))
}

const DAMAGE: [&str; 3] = ["pdps", "edps", "dps"];
const DEFENCES: [&str; 3] = ["ar", "ev", "es"];

/// A property of the item itself that the trade site can filter on: its level, quality,
/// defences, sockets or damage per second.
#[derive(Debug, Clone, PartialEq)]
pub struct Property {
    pub label: &'static str,
    /// The trade site's filter group and key (`equipment_filters`, `ar`), or `stat` and a
    /// stat's id.
    pub group: &'static str,
    pub key: &'static str,
    pub value: f64,
    /// Asked for as it is (a level, a socket count) rather than within the search's tolerance.
    pub exact: bool,
    /// Ticked when the popup opens: the price hangs on it (a weapon's damage, a tablet's uses).
    pub wanted: bool,
}

impl Property {
    /// The minimum to ask for at a tolerance (0.1 = 10% below the item's own).
    pub fn min(&self, tolerance: f64) -> f64 {
        if self.exact { self.value } else { less(self.value, tolerance, if matches!(self.key, "aps" | "crit") { 2 } else { 0 }) }
    }
}

/// What a waystone gives, which is what it is bought for: the game's name of each bonus and
/// the trade site's (of its `map_filters`).
pub const MAP_BONUSES: [(&str, &str); 5] = [
    ("Item Rarity", "map_iir"),
    ("Pack Size", "map_packsize"),
    ("Monster Rarity", "map_rare_monsters"),
    ("Monster Effectiveness", "map_magic_monsters"),
    ("Waystone Drop Chance", "map_bonus"),
];

/// The properties of an item a search can ask for, in the order the item shows them.
pub fn properties(item: &Item) -> Vec<Property> {
    use Rarity::{Gem, Magic, Normal, Rare, Unique};
    let mut out: Vec<Property> = Vec::new();
    // A label, where the trade site keeps it, its value, and whether it is asked for as it is
    // and from the start.
    let mut push = |label, group, key, value: f64, exact, wanted| {
        if value > 0.0 {
            out.push(Property { label, group, key, value, exact, wanted });
        }
    };
    let shown = |name: &str| item.property(name).unwrap_or(0.0);
    let (unique, rare, class) = (item.rarity == Some(Unique), item.rarity == Some(Rare), item.class.as_str());
    // Of its base, every other item has the same damage and defences: they tell items with
    // modifiers apart.
    let rolled = matches!(item.rarity, Some(Rare | Magic)) && !item.unidentified;
    let quality = f64::from(item.quality.unwrap_or(0));
    // The site lists damage and defences as they would be at 20% quality, unless the item can
    // no longer be improved.
    let best = if item.modifiable() { (100.0 + quality.max(20.0)) / (100.0 + quality) } else { 1.0 };
    if let (Some(dps), Some(aps)) = (item.dps(), item.attacks_per_second) {
        let physical = item.physical_damage.map_or(0.0, |(low, high)| ((low * best).round() + (high * best).round()) / 2.0 * aps);
        let total = physical + dps.elemental + dps.chaos;
        // Of one sort, or mostly: that sort is what the weapon is bought for.
        let mostly = |part: f64| rolled && part >= total * 0.67;
        push("Physical DPS", "equipment_filters", "pdps", physical, false, mostly(physical));
        push("Elemental DPS", "equipment_filters", "edps", dps.elemental, false, mostly(dps.elemental));
        push("Total DPS", "equipment_filters", "dps", total, false, rolled && total > physical && total > dps.elemental);
        push("Attacks per Second", "equipment_filters", "aps", aps, false, false);
        push("Critical Hit Chance", "equipment_filters", "crit", shown("Critical Hit Chance"), false, false);
    }
    push("Armour", "equipment_filters", "ar", (shown("Armour") * best).round(), false, rolled);
    push("Evasion Rating", "equipment_filters", "ev", (shown("Evasion Rating") * best).round(), false, rolled);
    push("Energy Shield", "equipment_filters", "es", (shown("Energy Shield") * best).round(), false, rolled);
    push("Runic Ward", "equipment_filters", "ward", (shown("Runic Ward") * best).round(), false, false);
    push("Block Chance", "equipment_filters", "block", shown("Block chance"), false, false);
    push("Spirit", "equipment_filters", "spirit", shown("Spirit"), false, rolled);
    if class == "Waystones" {
        for (label, key) in MAP_BONUSES {
            push(label, "map_filters", key, shown(label), false, true);
        }
        push("Revives Available", "map_filters", "map_revives", shown("Revives Available"), true, false);
    }
    push("Gem Level", "misc_filters", "gem_level", f64::from(item.gem_level.unwrap_or(0)), true, item.gem_level >= Some(19));
    push("Gem Sockets", "misc_filters", "gem_sockets", f64::from(item.gem_sockets), true, item.gem_sockets >= 3);
    // Anyone can bring an item to 20%, and a finished one is not bought for more.
    let fine = if item.rarity == Some(Gem) { quality >= 16.0 } else { quality > 20.0 && !rare || class == "Charms" && quality >= 10.0 };
    push("Quality", "type_filters", "quality", quality, true, fine);
    // A level above this adds nothing the item could still get.
    let enough = match class {
        "Tablet" | "Jewels" | "Waystones" => u32::MAX,
        "Wands" | "Staves" => 81,
        "Relics" => 80,
        _ => 82,
    };
    let level = item.item_level.unwrap_or(0).min(if item.trade_category().is_some() { enough } else { u32::MAX });
    // An item with nothing rolled on it that shows is told from others of its name by its
    // level: a trial's key by its area level (its item level says nothing more), a wombgift by
    // its own. A map's name has its tier in it.
    let plain = (item.mods.is_empty() || item.unidentified) && !item.priced_by_name() && class != "Waystones";
    let area = shown("Area Level");
    push("Item Level", "type_filters", "ilvl", f64::from(level), true, class == "Tablet" || (plain || item.rarity == Some(Normal) && class != "Waystones") && area == 0.0);
    push("Rune Sockets", "equipment_filters", "rune_sockets", f64::from(item.sockets), true, item.sockets > usual_sockets(item));
    push("Area Level", "misc_filters", "area_level", area, true, plain);
    push("Unidentified Tier", "misc_filters", "unidentified_tier", f64::from(item.unidentified_tier.unwrap_or(0)), true, item.unidentified_tier >= Some(5));
    push("Unrevealed Modifiers", "stat", "pseudo.pseudo_number_of_unrevealed_mods", f64::from(item.unrevealed), true, unique);
    // A tablet is priced by how often it can still be used and by its level: one with a
    // single use left, or of a low level, sells for a fraction of a full one.
    if class == "Tablet" {
        let uses = item.mods.iter().find_map(|m| {
            let text = m.text.to_ascii_lowercase();
            (text.contains("uses remaining") || text.contains("use remaining")).then(|| m.values.first().copied()).flatten()
        });
        push("Uses remaining", "stat", "pseudo.pseudo_number_of_uses_remaining", uses.unwrap_or(0.0), true, true);
    }
    out
}

/// How many sockets an item of its kind can be given: more came with it, or from corruption.
fn usual_sockets(item: &Item) -> u32 {
    let named = match item.name.as_deref().filter(|_| item.rarity == Some(Rarity::Unique)) {
        Some("Atziri's Splendour") => 6,
        Some("Runeseeker's Call") => 5,
        Some("Greymake" | "Morior Invictus" | "The Bringer of Rain") => 4,
        Some("Serle's Grit") => 3,
        Some("Darkness Enthroned" | "Mahuxotl's Machination") => 2,
        _ => match item.base.as_str() {
            "Grasping Ring" | "Corona Amulet" | "Stalking Belt" => 1,
            _ => 0,
        },
    };
    let usual = match item.trade_category() {
        Some("armour.quiver") | None => 0,
        Some("armour.chest") => 2,
        Some(
            "weapon.twosword" | "weapon.twoaxe" | "weapon.twomace" | "weapon.warstaff" | "weapon.talisman" | "weapon.bow" | "weapon.crossbow" | "weapon.staff",
        ) => 2,
        Some(kind) if kind.starts_with("armour.") || kind.starts_with("weapon.") => 1,
        Some(_) => 0,
    };
    usual.max(named)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{TradeStatus, build_query};

    /// The trade site's own texts and ids, as many as these tests need.
    fn stats() -> StatIndex {
        let list: &[(&str, &str)] = &[
            ("explicit.stat_3299347043", "# to maximum Life"),
            ("explicit.stat_3372524247", "#% to Fire Resistance"),
            ("explicit.stat_4220027924", "#% to Cold Resistance"),
            ("explicit.stat_1671376347", "#% to Lightning Resistance"),
            ("explicit.stat_378817135", "#% to Fire and Chaos Resistances"),
            ("explicit.stat_4080418644", "# to Strength"),
            ("explicit.stat_328541901", "# to Intelligence"),
            ("explicit.stat_1509134228", "#% increased Physical Damage"),
            ("explicit.stat_1940865751", "Adds # to # Physical Damage (Local)"),
            ("explicit.stat_3336890334", "Adds # to # Lightning Damage (Local)"),
            ("explicit.stat_1202301673", "# to Level of all Projectile Skills"),
            ("explicit.stat_1967051901", "Loads an additional bolt"),
            ("explicit.stat_3885405204", "Bow Attacks fire # additional Arrows"),
            ("explicit.stat_2866361420", "#% increased Armour"),
            ("explicit.stat_3639275092", "#% increased Attribute Requirements"),
            ("explicit.stat_1692879867", "#% increased Duration of Bleeding on You"),
            ("explicit.stat_2748665614", "#% increased maximum Mana per 10 Intelligence"),
            ("explicit.stat_915769802", "# to Stun Threshold"),
            ("explicit.stat_1263695895", "#% increased Light Radius"),
            ("explicit.stat_2250533757", "#% increased Movement Speed"),
            ("explicit.stat_737908626", "#% increased Critical Hit Chance for Spells"),
            ("explicit.stat_1782086450", "#% faster start of Energy Shield Recharge"),
            ("explicit.stat_1366840608", "#% increased maximum Charges"),
            ("explicit.stat_1890519597", "#% increased Monster Damage"),
            ("explicit.stat_264262054|5", "Legacy of Gold"),
            ("explicit.stat_264262054|11", "Legacy of Silver"),
            ("explicit.stat_2801937280", "Blood Magic"),
            ("explicit.stat_3831171903|5", "Blood Magic"),
            ("implicit.stat_4220027924", "#% to Cold Resistance"),
            ("implicit.stat_1416292992", "Has # Charm Slot"),
            ("implicit.stat_3879011313", "Adds a Mirror of Delirium to a Map \n# use remaining"),
            ("enchant.stat_3299347043", "# to maximum Life"),
            ("enchant.stat_2954116742|56776", "Allocates Cooked"),
            ("enchant.stat_387439868", "#% increased Elemental Damage with Attacks"),
            ("fractured.stat_4220027924", "#% to Cold Resistance"),
            ("desecrated.stat_99", "#% more Something Desecrated"),
            ("skill.chaosbolt", "Level # Chaos Bolt"),
            ("skill.chaosbolt_granted", "Grants Skill: Level # Chaos Bolt"),
            ("sanctum.stat_1", "#% increased Defences"),
            ("pseudo.pseudo_total_life", "+# total maximum Life"),
            ("pseudo.pseudo_total_attributes", "+# total to Attributes"),
            ("pseudo.pseudo_total_elemental_resistance", "+#% total Elemental Resistance"),
            ("pseudo.pseudo_total_chaos_resistance", "+#% total to Chaos Resistance"),
        ];
        let entries: Vec<_> = list.iter().map(|(id, text)| serde_json::json!({ "id": id, "text": text })).collect();
        StatIndex::from_json(&serde_json::json!({ "result": [{ "entries": entries }] }).to_string()).unwrap()
    }

    /// An advanced copy: its header, then its blocks one after another.
    fn copy(class: &str, rarity: &str, names: &str, blocks: &[&str]) -> Item {
        let text = format!("Item Class: {class}\nRarity: {rarity}\n{names}\n--------\n{}\n", blocks.join("\n--------\n"));
        sigil_item::parse(&text).unwrap()
    }

    fn ticked(o: &Opening) -> Vec<&str> {
        o.item.mods.iter().zip(&o.rows).filter(|(_, r)| r.ticked).map(|(m, _)| m.text.as_str()).collect()
    }

    fn wanted(o: &Opening) -> Vec<(&str, f64)> {
        o.properties.iter().filter(|p| p.wanted).map(|p| (p.key, p.value)).collect()
    }

    #[test]
    fn a_modifier_is_found_however_the_trade_site_words_it() {
        let stats = stats();
        let item = Item::default();
        let find = |kind: ModKind, text: &str| {
            let values: Vec<f64> = text.split(|c: char| !c.is_ascii_digit() && c != '.').filter_map(|n| n.parse().ok()).collect();
            let m = Mod { text: text.to_owned(), kind, values, ..Mod::default() };
            stats.find(&item, &m).map(|f| (f.ids[0].to_owned(), f.turned, f.value))
        };
        let explicit = |text: &str| find(ModKind::Explicit, text);
        let is = |id: &str, turned: bool, value: Option<f64>| Some((id.to_owned(), turned, value));
        assert_eq!(explicit("+32 to maximum Life"), is("explicit.stat_3299347043", false, Some(32.0)));
        // One or several.
        assert_eq!(explicit("Loads an additional bolt"), is("explicit.stat_1967051901", false, None));
        assert_eq!(explicit("Loads 2 additional bolts"), is("explicit.stat_1967051901", false, None));
        assert_eq!(explicit("Bow Attacks fire an additional Arrow"), is("explicit.stat_3885405204", false, Some(1.0)));
        assert_eq!(explicit("Bow Attacks fire 2 additional Arrows"), is("explicit.stat_3885405204", false, Some(2.0)));
        assert_eq!(find(ModKind::Implicit, "Has 3 Charm Slots"), is("implicit.stat_1416292992", false, Some(3.0)));
        // Counted the other way round.
        assert_eq!(explicit("20% reduced Attribute Requirements"), is("explicit.stat_3639275092", true, Some(20.0)));
        assert_eq!(explicit("12% slower start of Energy Shield Recharge"), is("explicit.stat_1782086450", true, Some(12.0)));
        assert_eq!(explicit("-10% to Cold Resistance"), is("explicit.stat_4220027924", true, Some(10.0)));
        // A number of the stat's own is not the one compared, and has to be the same.
        assert_eq!(explicit("5% increased maximum Mana per 10 Intelligence"), is("explicit.stat_2748665614", false, Some(5.0)));
        assert_eq!(explicit("5% increased maximum Mana per 20 Intelligence"), None);
        assert_eq!(explicit("51% increased Charges"), is("explicit.stat_1366840608", false, Some(51.0)));
        // The explicit stat finds it whichever way an item got it; its own when there is no such.
        assert_eq!(find(ModKind::Fractured, "+37% to Cold Resistance"), is("explicit.stat_4220027924", false, Some(37.0)));
        assert_eq!(find(ModKind::Desecrated, "9% more Something Desecrated"), is("desecrated.stat_99", false, Some(9.0)));
        assert_eq!(find(ModKind::Skill, "Grants Skill: Level 20 Chaos Bolt"), is("skill.chaosbolt_granted", false, Some(20.0)));
        assert_eq!(find(ModKind::Sanctum, "5% increased Defences"), is("sanctum.stat_1", false, Some(5.0)));
        // Words that only begin alike are other words.
        assert_eq!(explicit("+32 to maximum Life and Mana"), None);
        assert_eq!(explicit("+32 to maximum"), None);
        assert_eq!(stats.likeliest(&item, "#% increased Movement Speed"), Some("explicit.stat_2250533757"));
        assert_eq!(stats.likeliest(&item, "#% reduced Movement Speed"), None, "it would find the opposite");
    }

    #[test]
    fn what_is_counted_the_other_way_round_is_asked_for_so() {
        let stats = stats();
        let wand = copy("Wands", "Rare", "X\nWithered Wand", &["Item Level: 80", "{ Suffix Modifier \"a\" (Tier: 1) }\n20% reduced Attribute Requirements"]);
        let body = |min, max| build_query(&wand, &stats, &[ModFilter { index: 0, min, max }], TradeStatus::Any)["query"]["stats"][0]["filters"][0]["value"].clone();
        assert_eq!(body(Some(18.0), None), serde_json::json!({ "max": -18.0 }), "at least 18 less is at most -18 more");
        assert_eq!(body(Some(18.0), Some(25.0)), serde_json::json!({ "min": -25.0, "max": -18.0 }));
        assert_eq!(as_much(&wand, &stats, 0, 0.1), ModFilter { index: 0, min: Some(18.0), max: None });
        // The more of it the worse: no more than this one has.
        let ring = copy("Rings", "Rare", "X\nRuby Ring", &["Item Level: 80", "{ Suffix Modifier \"a\" (Tier: 1) }\n-10(-15--10)% to Cold Resistance"]);
        assert_eq!(as_much(&ring, &stats, 0, 0.1), ModFilter { index: 0, min: None, max: Some(11.0) });
    }

    #[test]
    fn a_minimum_loses_a_tenth_and_never_much_more() {
        let least = |v: f64, t: f64| less(v, t, 0);
        assert_eq!([1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0].map(|v| least(v, 0.1)), [1.0, 2.0, 3.0, 4.0, 5.0, 5.0, 6.0]);
        assert_eq!([10.0, 32.0, 100.0, 251.0].map(|v| least(v, 0.1)), [9.0, 28.0, 90.0, 225.0]);
        assert_eq!((least(1.0, 0.5), least(100.0, 0.0), least(60.0, 0.5)), (1.0, 100.0, 30.0));
        assert_eq!((less(4.4, 0.1, 1), less(1.2, 0.1, 2), less(7.59, 0.0, 2)), (3.9, 1.08, 7.59));
        // One level less is another price; half of the levels is what −50% says.
        let stats = stats();
        let bow = copy("Bows", "Rare", "X\nRider Bow", &["Item Level: 80", "{ Suffix Modifier \"a\" (Tier: 1) }\n+12 to Level of all Projectile Skills"]);
        assert_eq!((as_much(&bow, &stats, 0, 0.1).min, as_much(&bow, &stats, 0, 0.5).min), (Some(12.0), Some(6.0)));
    }

    #[test]
    fn a_weapon_is_told_by_its_damage_and_not_by_what_makes_it() {
        let stats = stats();
        let bolt = [
            "Physical Damage: 78-130\nAttacks per Second: 1.22\nCritical Hit Chance: 5.00%",
            "Item Level: 84",
            "{ Prefix Modifier \"a\" (Tier: 1) }\n155(155-169)% increased Physical Damage\n{ Suffix Modifier \"b\" (Tier: 2) }\n+7 to Level of all Projectile Skills\n{ Suffix Modifier \"c\" (Tier: 1) }\nLoads 2 additional bolts",
        ];
        let o = opening(&copy("Crossbows", "Rare", "X\nSiege Crossbow", &bolt), Some(&stats));
        // As the trade site lists it: 78-130 becomes 94-156 at 20% quality.
        assert_eq!(wanted(&o), [("pdps", 152.5)]);
        assert_eq!(ticked(&o), ["+7 to Level of all Projectile Skills", "Loads 2 additional bolts"]);
        assert!(o.rows.iter().all(|r| r.shown), "every modifier it rolled is in sight");
        assert_eq!(o.any_base, Some("weapon.crossbow"));
        // What its base alone has makes the base count.
        let own = ["{ Implicit Modifier }\nLoads an additional bolt", bolt[0], bolt[1], bolt[2]];
        assert_eq!(opening(&copy("Crossbows", "Rare", "X\nGemini Crossbow", &own), Some(&stats)).any_base, None);
        // A corrupted weapon stays as it is.
        let done = opening(&copy("Crossbows", "Rare", "X\nSiege Crossbow", &[bolt[0], bolt[1], bolt[2], "Corrupted"]), Some(&stats));
        assert_eq!(wanted(&done), [("pdps", 104.0 * 1.22)]);
        // Damage of several sorts: all of it, and the most of it when it is mostly of one.
        let both = |lightning: &str| {
            let mixed = format!("Physical Damage: 100-100\nElemental Damage: {lightning} (lightning)\nAttacks per Second: 1.00");
            wanted(&opening(&copy("Bows", "Rare", "X\nRider Bow", &["Quality: +20%", &mixed, "Item Level: 80", bolt[2]]), Some(&stats))).iter().map(|p| p.0.to_owned()).collect::<Vec<_>>()
        };
        assert_eq!(both("100-100"), ["dps"]);
        assert_eq!(both("20-20"), ["pdps", "dps"]);
        assert_eq!(both("300-300"), ["edps", "dps"]);
    }

    #[test]
    fn an_armour_piece_is_told_by_its_defences() {
        let stats = stats();
        let mods = "{ Prefix Modifier \"a\" (Tier: 1) }\n100(92-100)% increased Armour\n{ Prefix Modifier \"b\" (Tier: 4) }\n+120(100-129) to maximum Life\n{ Suffix Modifier \"c\" (Tier: 5) }\n+20(16-20)% to Fire Resistance\n{ Suffix Modifier \"d\" (Tier: 2) }\n+200 to Stun Threshold\n{ Suffix Modifier \"e\" (Tier: 6) }\n10% increased Movement Speed";
        let o = opening(&copy("Body Armours", "Rare", "X\nSoldier Cuirass", &["Armour: 1,000 (augmented)", "Sockets: S S S", "Item Level: 85", mods]), Some(&stats));
        assert_eq!(wanted(&o), [("ar", 1200.0), ("rune_sockets", 3.0)], "at 20% quality; a third socket is one more than usual");
        // The totals and the speed whatever their tier; its armour is asked for already and a
        // stun threshold decides no price.
        assert_eq!(ticked(&o), ["+120 total maximum Life", "+20% total Elemental Resistance", "10% increased Movement Speed"]);
        assert_eq!(o.any_base, Some("armour.chest"));
        assert_eq!(o.properties.iter().find(|p| p.key == "ilvl").map(|p| (p.value, p.wanted)), Some((82.0, false)));
        // After its own rows come those the totals are made of, for one of them by itself.
        assert_eq!(o.item.mods[o.own..].iter().map(|m| m.text.as_str()).collect::<Vec<_>>(), ["+120 to maximum Life", "+20% to Fire Resistance"]);
        assert!(o.rows[o.own..].iter().all(|r| r.searchable && !r.ticked && !r.shown));
        // Bare, it is only its base at its level.
        let bare = opening(&copy("Body Armours", "Normal", "Soldier Cuirass", &["Armour: 500", "Item Level: 81"]), Some(&stats));
        assert_eq!((wanted(&bare), bare.any_base), (vec![("ilvl", 81.0)], None));
    }

    #[test]
    fn a_corrupted_items_bonus_is_asked_for() {
        let stats = stats();
        let body = "{ Prefix Modifier \"a\" (Tier: 1) }\n+50(48-52) to Strength\n{ Suffix Modifier \"b\" (Tier: 1) }\n30(28-32)% increased Critical Hit Chance for Spells";
        let ring = |state: &str| opening(&copy("Rings", "Rare", "X\nIron Ring", &["{ Corruption Enhancement }\n24(20-30)% increased Elemental Damage with Attacks", "Item Level: 80", body, state]), Some(&stats));
        let o = ring("Corrupted");
        assert_eq!(ticked(&o), ["24% increased Elemental Damage with Attacks", "30% increased Critical Hit Chance for Spells"]);
        assert_eq!(ticked(&ring("Note: ~price 1 divine")), ["30% increased Critical Hit Chance for Spells"]);
        // Nothing can take the place of what it rolled: that counts to a lower tier, and
        // whatever the tier when there is nothing better.
        let low = |class: &str, base: &str, shown: &str, tier: u8, state: &str| {
            let mods = format!("{{ Suffix Modifier \"a\" (Tier: {tier}) }}\n12% increased Critical Hit Chance for Spells\n{{ Suffix Modifier \"b\" (Tier: {tier}) }}\n6% increased Light Radius");
            opening(&copy(class, "Rare", &format!("X\n{base}"), &[shown, "Item Level: 80", &mods, state]), Some(&stats))
        };
        let bonus = "{ Corruption Enhancement }\n24(20-30)% increased Elemental Damage with Attacks";
        for tier in [5, 8] {
            assert_eq!(ticked(&low("Rings", "Iron Ring", bonus, tier, "Corrupted")), ["24% increased Elemental Damage with Attacks", "12% increased Critical Hit Chance for Spells"]);
            assert_eq!(ticked(&low("Gloves", "Y", "Armour: 100", tier, "Corrupted")), ["12% increased Critical Hit Chance for Spells"]);
            // A total made of the bonus alone, or of what the base has, is none of its rolls.
            for (own, total) in [("{ Corruption Enhancement }\n+38(30-40) to maximum Life", "+38 total maximum Life"), ("{ Implicit Modifier }\n+25(20-30)% to Cold Resistance", "+25% total Elemental Resistance")] {
                assert_eq!(ticked(&low("Rings", "Iron Ring", own, tier, "Corrupted")), [total, "12% increased Critical Hit Chance for Spells"]);
            }
            assert_eq!(ticked(&low("Gloves", "Y", "Armour: 100", tier, "Unmodifiable")), [""; 0], "its armour tells it");
        }
        // An amulet's anointment looks the same and is anyone's to change.
        let amulet = opening(&copy("Amulets", "Rare", "X\nGold Amulet", &["Allocates Cooked (enchant)", "Item Level: 80", body, "Corrupted"]), Some(&stats));
        assert_eq!(ticked(&amulet), ["30% increased Critical Hit Chance for Spells"]);
        // Its life counts with the rest of its life.
        let life = opening(&copy("Rings", "Rare", "X\nIron Ring", &["{ Corruption Enhancement }\n+38(30-40) to maximum Life", "Item Level: 80", "{ Prefix Modifier \"a\" (Tier: 1) }\n+100(95-104) to maximum Life", "Corrupted"]), Some(&stats));
        assert_eq!(ticked(&life), ["+138 total maximum Life"]);
    }

    #[test]
    fn something_is_always_asked_for() {
        let stats = stats();
        let ring = |mods: &str| opening(&copy("Rings", "Rare", "X\nIron Ring", &["Item Level: 12", mods]), Some(&stats));
        // Low tiers only: all of them, rather than any ring at all.
        let o = ring("{ Suffix Modifier \"a\" (Tier: 8) }\n5% increased Critical Hit Chance for Spells\n{ Suffix Modifier \"b\" (Tier: 7) }\n6% increased Light Radius");
        assert_eq!(ticked(&o), ["5% increased Critical Hit Chance for Spells"]);
        assert_eq!(ticked(&ring("{ Suffix Modifier \"b\" (Tier: 7) }\n6% increased Light Radius")), ["6% increased Light Radius"]);
        // Magic items have few: all that count, whatever their tier.
        let magic = opening(&copy("Rings", "Magic", "X Iron Ring of Y", &["Item Level: 12", "{ Suffix Modifier \"a\" (Tier: 8) }\n5% increased Critical Hit Chance for Spells"]), Some(&stats));
        assert_eq!(ticked(&magic), ["5% increased Critical Hit Chance for Spells"]);
        // Without the trade site's list every modifier is taken for one it knows.
        let blind = opening(&copy("Rings", "Rare", "X\nIron Ring", &["Item Level: 12", "{ Suffix Modifier \"a\" (Tier: 1) }\nSomething new 5"]), None);
        assert_eq!((ticked(&blind), blind.rows[0].bounds(0.1).0), (vec!["Something new 5"], Some(5.0)));
        assert_eq!(ticked(&ring("{ Suffix Modifier \"a\" (Tier: 1) }\nSomething new 5")), [""; 0]);
    }

    #[test]
    fn an_unidentified_item_is_told_by_its_level() {
        let o = opening(&copy("Rings", "Magic", "Sapphire Ring", &["Item Level: 54", "{ Implicit Modifier }\n+23(20-30)% to Cold Resistance", "Unidentified (Tier 5)"]), Some(&stats()));
        assert_eq!((ticked(&o), wanted(&o)), (vec![], vec![("ilvl", 54.0), ("unidentified_tier", 5.0)]));
    }

    #[test]
    fn a_unique_is_told_by_its_best_rolls() {
        let stats = stats();
        let unique = |mods: &str| opening(&copy("Rings", "Unique", "Glow\nRuby Ring", &["Item Level: 80", mods]), Some(&stats));
        let row = |o: &Opening, text: &str| o.rows[o.item.mods.iter().position(|m| m.text.contains(text)).unwrap()];
        let o = unique("{ Unique Modifier }\n+58(40-60) to maximum Life\n{ Unique Modifier }\n+20(20-40)% to Fire Resistance\n{ Unique Modifier }\n30% increased Light Radius\n{ Unique Modifier }\n25(20-30)% reduced Attribute Requirements");
        // All of up to three; what every one of the name has is left out of sight, and what
        // may be good or bad is left to the player.
        assert_eq!(ticked(&o), ["+58 to maximum Life", "+20% to Fire Resistance"]);
        assert_eq!((row(&o, "Light").shown, row(&o, "Attribute").shown, row(&o, "Attribute").ticked), (false, true, false));
        // A tolerance is a share of what the roll can be, and never under the lowest.
        assert_eq!((row(&o, "Life").bounds(0.1).0, row(&o, "Life").bounds(0.5).0), (Some(56.0), Some(48.0)));
        assert_eq!(row(&o, "Fire").bounds(0.1).0, Some(20.0));
        assert_eq!(row(&unique("{ Unique Modifier }\n+60(40-60) to maximum Life"), "Life").bounds(0.1).0, Some(60.0), "the best there is");
        // Of more than three the best.
        let many = unique("{ Unique Modifier }\n+41(40-60) to maximum Life\n{ Unique Modifier }\n+40(20-40)% to Fire Resistance\n{ Unique Modifier }\n+35(20-40)% to Lightning Resistance\n{ Unique Modifier }\n+30(20-40) to Strength\n{ Unique Modifier }\n+21(20-40) to Intelligence");
        assert_eq!(ticked(&many), ["+40% to Fire Resistance", "+35% to Lightning Resistance", "+30 to Strength"]);
        assert!(many.rows.iter().all(|r| r.shown));
        assert!(many.any_base.is_none() && wanted(&many).is_empty());
    }

    #[test]
    fn what_only_some_of_a_unique_have_is_asked_for() {
        let stats = stats();
        let belt = copy(
            "Belts",
            "Unique",
            "Mageblood\nUtility Belt",
            &["{ Corruption Enhancement }\n+38(30-40) to maximum Life", "Item Level: 80", "{ Unique Modifier }\nLegacy of Gold(...) — Unscalable Value\n{ Unique Modifier }\nLegacy of Silver(...) — Unscalable Value\n{ Unique Modifier }\nBlood Magic\n{ Unique Modifier }\n+30(20-40) to Strength", "Corrupted"],
        );
        // Its bonus and its choices; a keystone all of them have is no choice, and no room is
        // left for a roll.
        assert_eq!(ticked(&opening(&belt, Some(&stats))), ["+38 to maximum Life", "Legacy of Gold", "Legacy of Silver"]);
    }

    #[test]
    fn a_map_is_told_by_what_it_gives() {
        let text = ["Revives Available: 2 (augmented)\nItem Rarity: +52% (augmented)\nPack Size: +9% (augmented)\nWaystone Drop Chance: +105% (augmented)", "Item Level: 82", "{ Prefix Modifier \"a\" (Tier: 1) }\n30(30-40)% increased Monster Damage", "Corrupted"];
        let o = opening(&copy("Waystones", "Rare", "Twisted Vector\nWaystone (Tier 15)", &text), Some(&stats()));
        assert_eq!(wanted(&o), [("map_iir", 52.0), ("map_packsize", 9.0), ("map_bonus", 105.0)]);
        assert!(ticked(&o).is_empty() && !o.rows[0].shown && o.any_base.is_none());
        let body = build_query(&o.item, &stats(), &[], TradeStatus::Any);
        assert!(body["query"]["filters"]["misc_filters"]["filters"].get("corrupted").is_none(), "it is run either way");
        let bare = opening(&copy("Waystones", "Normal", "Waystone (Tier 15)", &["Item Level: 82"]), Some(&stats()));
        assert!(wanted(&bare).is_empty(), "its tier is in its name");
    }

    #[test]
    fn totals_take_in_every_source_but_runes_alone() {
        let texts = |item: &Item| combined(item).mods.iter().map(|m| m.text.clone()).collect::<Vec<_>>();
        let amulet = copy("Amulets", "Rare", "X\nGold Amulet", &["Item Level: 80", "{ Fractured Suffix Modifier \"a\" (Tier: 2) }\n+37(36-40)% to Cold Resistance\n{ Desecrated Suffix Modifier \"b\" (Tier: 1) }\n+17(16-18)% to Fire and Chaos Resistances"]);
        assert_eq!(texts(&amulet), ["+54% total Elemental Resistance", "+17% total to Chaos Resistance"]);
        // Runes count with what the item has itself, and alone they are only runes.
        let boots = |own: &str| copy("Boots", "Rare", "X\nY", &["+14% to Fire Resistance (rune)", "Item Level: 80", own]);
        assert_eq!(texts(&boots("{ Suffix Modifier \"a\" (Tier: 1) }\n+40% to Cold Resistance")), ["+54% total Elemental Resistance"]);
        assert_eq!(texts(&boots("{ Suffix Modifier \"a\" (Tier: 1) }\n+40 to Stun Threshold")), ["+14% to Fire Resistance", "+40 to Stun Threshold"]);
        // The trade site adds up two rolls of one stat.
        let twice = copy("Bows", "Rare", "X\nRider Bow", &["Item Level: 80", "{ Prefix Modifier \"a\" (Tier: 3) }\n120(110-134)% increased Physical Damage\n{ Prefix Modifier \"b\" (Tier: 1) }\n78(75-79)% increased Physical Damage"]);
        // Not when its words have a number too.
        let per = copy("Wands", "Rare", "X\nWithered Wand", &["Item Level: 80", "{ Prefix Modifier \"a\" (Tier: 3) }\n8% increased Spell Damage per 10 Spirit\n{ Desecrated Prefix Modifier \"b\" (Tier: 1) }\n3% increased Spell Damage per 10 Spirit"]);
        assert_eq!(texts(&per), ["8% increased Spell Damage per 10 Spirit", "3% increased Spell Damage per 10 Spirit"]);
        let one = &combined(&twice).mods;
        assert_eq!((one.len(), one[0].text.as_str(), one[0].tier), (1, "198% increased Physical Damage", Some(1)));
    }

    #[test]
    fn a_stat_of_several_lines_is_one_filter() {
        let tablet = copy("Tablet", "Magic", "Delirium Tablet of Mirrors", &["Item Level: 80", "{ Implicit Modifier }\nAdds a Mirror of Delirium to a Map\n10 uses remaining"]);
        let o = opening(&tablet, Some(&stats()));
        assert_eq!(o.item.mods.iter().map(|m| m.text.as_str()).collect::<Vec<_>>(), ["Adds a Mirror of Delirium to a Map 10 uses remaining"]);
        assert!(o.rows[0].searchable);
        assert_eq!(wanted(&o), [("ilvl", 80.0), ("pseudo.pseudo_number_of_uses_remaining", 10.0)]);
        // Two modifiers of one line each stay two.
        let two = joined(&copy("Rings", "Rare", "X\nY", &["Item Level: 80", "{ Prefix Modifier \"a\" (Tier: 1) }\n+10 to Strength\n+20 to maximum Life"]), &stats());
        assert_eq!(two.mods.len(), 2);
    }

    #[test]
    fn a_close_item_has_most_of_the_other_rolls_too() {
        let lines = ["Item Level: 80", "{ Prefix Modifier \"a\" (Tier: 3) }\n+100 to maximum Life", "{ Suffix Modifier \"b\" (Tier: 3) }\n+30% to Fire Resistance", "{ Suffix Modifier \"c\" (Tier: 3) }\n+30% to Cold Resistance", "{ Suffix Modifier \"d\" (Tier: 3) }\n+20 to Intelligence"];
        let o = opening(&copy("Rings", "Rare", "X\nGold Ring", &lines), Some(&stats()));
        let rest: Vec<&str> = o.rest.iter().map(|i| o.item.mods[*i].text.as_str()).collect();
        assert_eq!(rest, ["+100 to maximum Life", "+30% to Fire Resistance", "+30% to Cold Resistance", "+20 to Intelligence"]);
        let of: Vec<ModFilter> = o.rest.iter().map(|&index| { let (min, max) = o.rows[index].bounds(0.1); ModFilter { index, min, max } }).collect();
        let mut query = build_query(&o.item, &stats(), &[], TradeStatus::default());
        most_of(&mut query, &o.item, &stats(), &of);
        let group = query["query"]["stats"].as_array().unwrap().last().unwrap().clone();
        assert_eq!((group["type"].as_str(), group["value"]["min"].as_u64(), group["filters"].as_array().unwrap().len()), (Some("count"), Some(3), 4));
        assert_eq!(group["filters"][0], json!({ "id": "explicit.stat_3299347043", "value": { "min": 90.0 } }));
        // One other roll says nothing of an item, and a magic one is told by all it has.
        assert_eq!((most(1), most(2), most(3), most(5)), (None, Some(1), Some(2), Some(3)));
        assert!(opening(&copy("Rings", "Magic", "Gold Ring", &lines), Some(&stats())).rest.is_empty());
    }

    #[test]
    fn jewellery_of_another_base_is_as_good_when_only_totals_count() {
        let sums = combined(&copy("Rings", "Rare", "X\nY", &["Item Level: 80", "{ Suffix Modifier \"a\" (Tier: 1) }\n+40% to Cold Resistance\n{ Prefix Modifier \"b\" (Tier: 1) }\n+90 to maximum Life"]));
        let cold = &copy("Rings", "Rare", "X\nY", &["Item Level: 80", "{ Suffix Modifier \"a\" (Tier: 1) }\n+40% to Cold Resistance"]).mods[0];
        assert_eq!(sums.mods.iter().map(|total| part_of(cold, total)).collect::<Vec<_>>(), [Some(40.0), None]);
        let ring = |base: &str, implicit: &str| copy("Rings", "Rare", &format!("X\n{base}"), &[implicit, "Item Level: 80", "{ Suffix Modifier \"a\" (Tier: 1) }\n+40% to Fire Resistance"]);
        let sapphire = ring("Sapphire Ring", "{ Implicit Modifier }\n+25(20-30)% to Cold Resistance");
        let o = opening(&sapphire, Some(&stats()));
        assert_eq!((o.any_base, ticked(&o)), (Some("accessory.ring"), vec!["+65% total Elemental Resistance"]));
        let mut query = build_query(&o.item, &stats(), &[], TradeStatus::Any);
        crate::any_base(&mut query, "accessory.ring");
        assert!(query["query"].get("type").is_none());
        assert_eq!(query["query"]["filters"]["type_filters"]["filters"], serde_json::json!({ "rarity": { "option": "nonunique" }, "category": { "option": "accessory.ring" } }));
        // An implicit no total counts, and no implicit at all: the base says something.
        assert_eq!(any_jewellery(&ring("Gold Ring", "{ Implicit Modifier }\n10(6-15)% increased Light Radius")), None);
        assert_eq!(any_jewellery(&copy("Rings", "Rare", "X\nBreach Ring", &["Item Level: 80"])), None);
        // Read off a tooltip there is no class, only the name of the base.
        assert_eq!(any_jewellery(&Item { class: String::new(), ..sapphire }), Some("accessory.ring"));
        assert_eq!((jewellery("Ring Mail"), jewellery("HEAVY BELT")), (None, Some("belt")));
    }

    #[test]
    fn a_finished_items_state_goes_into_its_search() {
        let filters = |class: &str, rarity: &str, state: &str| {
            let item = copy(class, rarity, if rarity == "Normal" { "Ruby Ring" } else { "X\nRuby Ring" }, &["Item Level: 80", state]);
            let q = build_query(&item, &stats(), &[], TradeStatus::Any);
            assert_eq!(q["query"]["filters"]["trade_filters"]["filters"]["collapse"]["option"], "true");
            let of = |group: &str, key: &str| q["query"]["filters"][group]["filters"][key]["option"].as_str().unwrap_or("-").to_owned();
            [of("misc_filters", "corrupted"), of("misc_filters", "twice_corrupted"), of("misc_filters", "mirrored"), of("misc_filters", "sanctified"), of("type_filters", "rarity")]
        };
        assert_eq!(filters("Rings", "Rare", "-"), ["false", "-", "false", "false", "nonunique"]);
        assert_eq!(filters("Rings", "Rare", "Corrupted"), ["true", "false", "false", "-", "nonunique"]);
        assert_eq!(filters("Rings", "Rare", "Twice Corrupted"), ["true", "true", "false", "-", "nonunique"]);
        assert_eq!(filters("Rings", "Rare", "Mirrored"), ["false", "-", "-", "-", "nonunique"]);
        assert_eq!(filters("Rings", "Rare", "Sanctified"), ["-", "-", "-", "-", "nonunique"]);
        assert_eq!(filters("Rings", "Normal", "-"), ["false", "-", "false", "false", "normal"]);
        assert_eq!(filters("Jewels", "Magic", "-")[4], "magic", "a rare jewel has two more");
        assert_eq!(filters("Rings", "Unique", "-")[4], "-", "its name says it");
    }
}
