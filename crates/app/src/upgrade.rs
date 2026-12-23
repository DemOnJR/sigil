//! What can still be added to an item: how many prefixes and suffixes it holds, how many it
//! can hold, and which modifiers the free ones could take. The list of possible modifiers
//! comes from the API (`GET /v1/mods/{base}`); the item's own come from the advanced copy.
//!
//! Nothing here is a chance: the data says what can appear, not how often.

use serde::Deserialize;
use sigil_item::{Affix, Item, Rarity};

#[derive(Deserialize, Clone, Debug)]
pub struct Tier {
    pub name: String,
    pub level: u16,
    pub text: String,
}

/// A modifier in all its bands, weakest first. An item holds one modifier per group.
#[derive(Deserialize, Clone, Debug)]
pub struct Family {
    pub id: String,
    pub groups: Vec<String>,
    pub tiers: Vec<Tier>,
}

/// A modifier a desecration can reveal on the base, and whose it is ("Ulaman", "Amanamu",
/// "Kurgal": the omens name them).
#[derive(Deserialize, Clone, Debug, PartialEq)]
pub struct Desecrated {
    pub lord: String,
    pub level: u16,
    pub text: String,
    #[serde(default)]
    pub groups: Vec<String>,
}

#[derive(Deserialize, Clone, Debug)]
pub struct Possible {
    pub prefix: Vec<Family>,
    pub suffix: Vec<Family>,
    #[serde(default)]
    pub desecrated_prefix: Vec<Desecrated>,
    #[serde(default)]
    pub desecrated_suffix: Vec<Desecrated>,
}

/// A modifier a free slot could take.
#[derive(Clone, Debug, PartialEq)]
pub struct Open {
    /// The best band the item's level allows, as the game words it.
    pub text: String,
    /// Bands the item's level allows, of all the modifier has.
    pub reach: usize,
    pub of: usize,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Side {
    pub used: usize,
    pub max: usize,
    pub open: Vec<Open>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Plan {
    pub prefix: Side,
    pub suffix: Side,
    /// Why nothing can be added, when that is so.
    pub closed: Option<&'static str>,
    /// What a desecration could reveal on this item, prefixes then suffixes: every one the
    /// base has, less those of a group the item already holds.
    pub reveal: (Vec<Desecrated>, Vec<Desecrated>),
}

impl Plan {
    pub fn free(&self) -> (usize, usize) {
        let free = |s: &Side| s.max.saturating_sub(s.used);
        if self.closed.is_some() { (0, 0) } else { (free(&self.prefix), free(&self.suffix)) }
    }
}

/// The prefixes and suffixes written on the item, by their names: the advanced copy heads
/// each with `{ Prefix Modifier "Virile" (Tier: 6) — Life }`.
pub fn affixes(raw: &str) -> Vec<(Affix, String)> {
    raw.lines()
        .filter(|l| l.starts_with('{'))
        .filter_map(|l| {
            let affix = if l.contains("Prefix Modifier") {
                Affix::Prefix
            } else if l.contains("Suffix Modifier") {
                Affix::Suffix
            } else {
                return None;
            };
            Some((affix, l.split('"').nth(1).unwrap_or("").to_owned()))
        })
        .collect()
}

/// How many prefixes and suffixes the item can hold, or `None` for an item that takes none
/// (uniques, currency, gems…).
pub fn room(item: &Item) -> Option<(usize, usize)> {
    let jewel = item.class.contains("Jewel");
    match item.rarity? {
        Rarity::Rare if jewel => Some((2, 2)),
        Rarity::Rare => Some((3, 3)),
        Rarity::Magic => Some((1, 1)),
        _ => None,
    }
}

/// Whether the copy is the advanced one: only that names prefixes and suffixes.
pub fn readable(item: &Item) -> bool {
    room(item).is_some() && !item.unidentified && (item.mods.is_empty() || !affixes(&item.raw).is_empty() || item.raw.contains("Modifier"))
}

pub fn plan(item: &Item, possible: &Possible) -> Option<Plan> {
    let (max_prefix, max_suffix) = room(item)?;
    let on_item = affixes(&item.raw);
    let count = |side: Affix| on_item.iter().filter(|(a, _)| *a == side).count();
    let closed = if item.corrupted {
        Some("Corrupted: it can no longer be changed")
    } else if item.mirrored {
        Some("Mirrored: it can no longer be changed")
    } else if item.sanctified {
        Some("Sanctified: it can no longer be changed")
    } else if item.unmodifiable {
        Some("Unmodifiable: it can no longer be changed")
    } else {
        None
    };
    // The groups the item's own modifiers are in: no second modifier of a group can appear.
    let taken: Vec<&str> = on_item
        .iter()
        .filter_map(|(affix, name)| {
            let side = if *affix == Affix::Prefix { &possible.prefix } else { &possible.suffix };
            side.iter().find(|f| f.tiers.iter().any(|t| t.name == *name))
        })
        .flat_map(|f| f.groups.iter().map(String::as_str))
        .collect();
    let level = item.item_level.map_or(u16::MAX, |l| l.min(u32::from(u16::MAX)) as u16);
    let side = |affix: Affix, max: usize, families: &[Family]| {
        let used = count(affix);
        let mut open: Vec<Open> = Vec::new();
        if used < max && closed.is_none() {
            for f in families.iter().filter(|f| !f.groups.iter().any(|g| taken.contains(&g.as_str()))) {
                let reach = f.tiers.iter().filter(|t| t.level <= level).count();
                if let Some(best) = f.tiers.iter().filter(|t| t.level <= level).max_by_key(|t| t.level) {
                    open.push(Open { text: best.text.replace('\n', " · "), reach, of: f.tiers.len() });
                }
            }
            // By what they say, numbers and signs aside: like modifiers end up together.
            open.sort_by_key(|o| o.text.chars().filter(|c| c.is_alphabetic() || *c == ' ').collect::<String>().trim().to_lowercase());
        }
        Side { used, max, open }
    };
    let reveal = |list: &[Desecrated]| -> Vec<Desecrated> {
        if closed.is_some() {
            return Vec::new();
        }
        list.iter().filter(|d| !d.groups.iter().any(|g| taken.contains(&g.as_str()))).cloned().collect()
    };
    Some(Plan {
        prefix: side(Affix::Prefix, max_prefix, &possible.prefix),
        suffix: side(Affix::Suffix, max_suffix, &possible.suffix),
        closed,
        reveal: (reveal(&possible.desecrated_prefix), reveal(&possible.desecrated_suffix)),
    })
}

/// Free prefixes and suffixes of an item that can still be added to.
pub fn free(item: &Item) -> Option<(usize, usize)> {
    let (max_p, max_s) = room(item)?;
    if !readable(item) || !item.modifiable() {
        return None;
    }
    let on_item = affixes(&item.raw);
    let used = |side: Affix| on_item.iter().filter(|(a, _)| *a == side).count();
    Some((max_p.saturating_sub(used(Affix::Prefix)), max_s.saturating_sub(used(Affix::Suffix))))
}

/// A modifier the item has, among all the bands it comes in.
#[derive(Clone, Debug, PartialEq)]
pub struct Ladder {
    /// The `{ ... }` line it stands under (`Mod::block`).
    pub block: u16,
    pub affix: Affix,
    /// Best first.
    pub bands: Vec<Band>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Band {
    pub tier: u8,
    /// `25–27`, or `3–5 / 7–9` for a modifier of several numbers.
    pub rolls: String,
    /// The item level it needs.
    pub level: u16,
    /// The one on the item.
    pub here: bool,
}

/// The bands of each of the item's own prefixes and suffixes. Numbered from the item's: the
/// game's list and ours can differ at the top.
pub fn ladders(item: &Item, possible: &Possible) -> Vec<Ladder> {
    let heads = item.raw.lines().filter(|l| l.starts_with('{'));
    heads
        .zip(1u16..)
        .filter_map(|(head, block)| {
            let (affix, name) = affixes(head).pop()?;
            let mods: Vec<&sigil_item::Mod> = item.mods.iter().filter(|m| m.of_block(block)).collect();
            let side = if affix == Affix::Prefix { &possible.prefix } else { &possible.suffix };
            let named = || side.iter().filter(|f| f.tiers.iter().any(|t| t.name == name));
            // Two modifiers can share a name: then the one that says what the item says.
            let says = |f: &&Family| f.tiers.iter().any(|t| t.text.lines().any(|l| mods.iter().any(|m| m.template() == stat_template(l))));
            let family = named().find(says).or_else(|| named().next())?;
            let at = family.tiers.iter().position(|t| t.name == name)?;
            let tier = head.split_once("(Tier: ").and_then(|(_, t)| t.split(')').next()?.trim().parse().ok());
            let own = tier.unwrap_or(family.tiers.len() - at);
            let bands = family
                .tiers
                .iter()
                .enumerate()
                .rev()
                .filter_map(|(i, t)| {
                    let tier = u8::try_from((own + at).checked_sub(i)?).ok().filter(|t| *t > 0)?;
                    Some(Band { tier, rolls: rolls(&t.text), level: t.level, here: i == at })
                })
                .collect();
            Some(Ladder { block, affix, bands })
        })
        .collect()
}

/// The ranges in a band's text, or its fixed numbers when it has none: `+(25-27) to
/// Intelligence` → `25–27`.
fn rolls(text: &str) -> String {
    let range = |s: &str| {
        // The dash between the two, not the sign of the first.
        let dash = s.char_indices().skip(1).find(|(_, c)| *c == '-')?.0;
        let (low, high) = (&s[..dash], &s[dash + 1..]);
        (low.parse::<f64>().is_ok() && high.parse::<f64>().is_ok()).then(|| format!("{low}–{high}"))
    };
    let ranges: Vec<String> = text.split('(').skip(1).filter_map(|s| range(s.split_once(')')?.0)).collect();
    if !ranges.is_empty() {
        return ranges.join(" / ");
    }
    let digits = |c: char| !(c.is_ascii_digit() || c == '.');
    text.split(digits).filter(|n| n.parse::<f64>().is_ok()).collect::<Vec<_>>().join(" / ")
}

/// A currency item or omen that changes an item's modifiers, from the API
/// (`GET /v1/{league}/craft`): its description is the game's own.
#[derive(Deserialize, Clone, Debug, PartialEq)]
pub struct CraftItem {
    pub name: String,
    pub d: String,
    #[serde(default)]
    pub icon: Option<String>,
    pub ex: f32,
}

/// One way to change the item: the currency that does it (plain, Greater, Perfect…) and the
/// omens that steer it.
#[derive(Clone, Debug, PartialEq)]
pub struct Way {
    /// What the game says the currency does.
    pub does: String,
    /// Each currency, with what sets it apart where the game's text does not say.
    pub with: Vec<(CraftItem, Option<&'static str>)>,
    pub omens: Vec<CraftItem>,
    /// What this costs the item where the description does not say it.
    pub warn: Option<&'static str>,
}

/// Whether the game's description is of something that takes modifiers away from the item
/// or closes it to further changes: shown in red.
pub fn destructive(description: &str) -> bool {
    let d = description.to_lowercase();
    ["remove", "replace all", "corrupt", "destroy"].iter().any(|word| d.contains(word))
}

impl Plan {
    /// The sides a desecration can land on: those with a free slot, or both on a full item
    /// (it then makes room by removing a modifier). Each only if the base has any there.
    pub fn reveal_sides(&self) -> (bool, bool) {
        let (free_p, free_s) = self.free();
        let full = free_p + free_s == 0;
        ((full || free_p > 0) && !self.reveal.0.is_empty(), (full || free_s > 0) && !self.reveal.1.is_empty())
    }
}

/// What an item is, as the game's descriptions name it ("Desecrates a Rare Weapon or Quiver").
fn kind(class: &str) -> Option<&'static str> {
    let has = |words: &[&str]| words.iter().any(|w| class.contains(w));
    if has(&["Amulet"]) {
        Some("Amulet")
    } else if has(&["Ring"]) {
        Some("Ring")
    } else if has(&["Belt"]) {
        Some("Belt")
    } else if has(&["Quiver"]) {
        Some("Quiver")
    } else if has(&["Jewel"]) {
        Some("Jewel")
    } else if has(&["Body Armour", "Helmet", "Glove", "Boot", "Shield", "Buckler", "Foci", "Focus"]) {
        Some("Armour")
    } else if has(&["Mace", "Sword", "Axe", "Bow", "Crossbow", "Wand", "Stave", "Quarterstave", "Staff", "Sceptre", "Spear", "Flail", "Dagger", "Claw", "Talisman"]) {
        Some("Weapon")
    } else {
        None
    }
}

/// What sets a currency apart from its plain form, where the game's text is the same for
/// all of them. From poe2db.tw's page of each; the description in the game does not state it.
fn apart(name: &str) -> Option<&'static str> {
    match name {
        "Greater Exalted Orb" | "Greater Regal Orb" | "Greater Chaos Orb" => Some("Adds modifiers of level 35 or higher (poe2db)"),
        "Perfect Exalted Orb" | "Perfect Regal Orb" | "Perfect Chaos Orb" => Some("Adds modifiers of level 50 or higher (poe2db)"),
        "Greater Orb of Augmentation" => Some("Adds modifiers of level 44 or higher (poe2db)"),
        "Perfect Orb of Augmentation" => Some("Adds modifiers of level 70 or higher (poe2db)"),
        "Ancient Jawbone" | "Ancient Rib" | "Ancient Collarbone" => Some("Modifiers of level 40 or higher (poe2db)"),
        "Gnawed Jawbone" | "Gnawed Rib" | "Gnawed Collarbone" => Some("Only for items of level 64 or lower (poe2db)"),
        _ => None,
    }
}

/// The currency and omens that can be used on the item as it is now, grouped by what they
/// do. Essences and alloys are left out: there are dozens, each for one modifier.
pub fn ways(item: &Item, plan: &Plan, craft: &[CraftItem]) -> Vec<Way> {
    if plan.closed.is_some() {
        return Vec::new();
    }
    let rare = item.rarity == Some(Rarity::Rare);
    let magic = item.rarity == Some(Rarity::Magic);
    let (free_p, free_s) = plan.free();
    let (used_p, used_s) = (plan.prefix.used, plan.suffix.used);
    let used = used_p + used_s;
    let fractured = item.mods.iter().any(|m| m.kind == sigil_item::ModKind::Fractured);
    let desecrated = item.mods.iter().any(|m| m.kind == sigil_item::ModKind::Desecrated);
    let what = kind(&item.class);
    let jewellery = matches!(what, Some("Amulet" | "Ring" | "Belt"));

    // (what the omens call it, whether it adds or removes, free prefixes and suffixes it
    // could fill). A Regal Orb makes the item rare: three of each then.
    struct Group {
        word: &'static str,
        adds: bool,
        removes: bool,
        room: (usize, usize),
    }
    let group = |c: &CraftItem| -> Option<Group> {
        let d = c.d.as_str();
        // An essence or alloy adds one set modifier: dozens of them, each its own case.
        if c.name.contains("Essence") || d.contains("guaranteed") {
            None
        } else if d.starts_with("Augments a Rare item") {
            (rare && free_p + free_s > 0).then_some(Group { word: "Exalted Orb", adds: true, removes: false, room: (free_p, free_s) })
        } else if d.starts_with("Augments a Magic item") {
            (magic && free_p + free_s > 0).then_some(Group { word: "Orb of Augmentation", adds: true, removes: false, room: (free_p, free_s) })
        } else if d.starts_with("Upgrades a Magic item to a Rare item") {
            magic.then_some(Group { word: "Regal Orb", adds: true, removes: false, room: (3 - used_p.min(3), 3 - used_s.min(3)) })
        } else if d.starts_with("Removes a random modifier and augments a Rare item") {
            (rare && used > 0).then_some(Group { word: "Chaos Orb", adds: false, removes: true, room: (free_p, free_s) })
        } else if d.starts_with("Removes a random modifier from") {
            ((rare || magic) && used > 0).then_some(Group { word: "Orb of Annulment", adds: false, removes: true, room: (free_p, free_s) })
        } else if d.starts_with("Fracture") {
            (rare && used >= 4 && !fractured).then_some(Group { word: "Fracturing Orb", adds: false, removes: false, room: (0, 0) })
        } else if d.starts_with("Desecrates a Rare") {
            // "Desecrates a Rare Amulet, Ring or Belt": only for the kinds it names.
            // An item is desecrated once; a Gnawed bone is for items up to level 64 (poe2db).
            let too_high = c.name.starts_with("Gnawed") && item.item_level.is_some_and(|l| l > 64);
            // Nothing to reveal on this base (sceptres have no desecrated modifiers), or none
            // on a side it could land on.
            let none = plan.reveal_sides() == (false, false);
            (rare && !desecrated && !too_high && !none && what.is_some_and(|w| d.contains(w))).then_some(Group { word: "Desecration", adds: true, removes: false, room: (free_p, free_s) })
        } else {
            None
        }
    };
    let order = ["Exalted Orb", "Orb of Augmentation", "Regal Orb", "Desecration", "Chaos Orb", "Orb of Annulment", "Fracturing Orb"];
    let mut ways: Vec<(Group, Way)> = Vec::new();
    for c in craft {
        let Some(g) = group(c) else { continue };
        match ways.iter_mut().find(|(have, _)| have.word == g.word) {
            Some((_, way)) => way.with.push((c.clone(), apart(&c.name))),
            None => {
                // A full item makes room by losing a modifier (poe2db, Desecrated Modifiers).
                let warn = (g.word == "Desecration" && free_p + free_s == 0).then_some("The item is full: a random modifier is removed to make room (poe2db)");
                ways.push((g, Way { does: c.d.clone(), with: vec![(c.clone(), apart(&c.name))], omens: Vec::new(), warn }));
            }
        }
    }
    for (g, way) in &mut ways {
        // Cheapest first: the plain orb, then Greater, then Perfect.
        way.with.sort_by(|a, b| a.0.ex.total_cmp(&b.0.ex));
        // The plainest wording names the group; a currency that says more shows its own.
        if let Some(plain) = way.with.iter().map(|(c, _)| &c.d).min_by_key(|d| d.len()) {
            way.does = plain.clone();
        }
        let next = format!("your next {}", g.word);
        way.omens = craft
            .iter()
            .filter(|o| o.name.starts_with("Omen") && (o.d.contains(&next) || (g.word == "Desecration" && !o.d.contains("your next Orb") && o.d.contains("Desecrat"))))
            .filter(|o| !o.d.contains("Waystone"))
            .filter(|o| {
                let d = o.d.to_lowercase();
                // An omen for one side only is of use while that side has room (to add) or
                // holds something (to remove).
                let side = |word: &str, free: usize, held: usize| !d.contains(word) || if g.removes && d.contains("remove") { held > 0 } else if g.adds { free > 0 } else { true };
                // A desecration for one side only needs something to reveal on that side.
                let sides = plan.reveal_sides();
                let reveals = |word: &str, on: bool| g.word != "Desecration" || !d.contains(word) || on;
                side("only prefix", g.room.0, used_p)
                    && side("only suffix", g.room.1, used_s)
                    && reveals("only prefix", sides.0)
                    && reveals("only suffix", sides.1)
                    && (!d.contains("add two") || g.room.0 + g.room.1 >= 2)
                    && (!d.contains("remove two") || used >= 2)
                    && (!d.contains("weapon or jewellery") || what == Some("Weapon") || jewellery)
                    && (!d.contains("only desecrated") || desecrated)
            })
            .cloned()
            .collect();
        way.omens.sort_by(|a, b| a.name.cmp(&b.name));
    }
    ways.sort_by_key(|(g, _)| order.iter().position(|w| *w == g.word).unwrap_or(order.len()));
    ways.into_iter().map(|(_, way)| way).collect()
}

/// A bonus a search can ask for on top of what the item has.
#[derive(Clone, Debug, PartialEq)]
pub struct Bonus {
    /// `+# to maximum Life`
    pub text: String,
    pub stat: String,
    /// The lowest and highest it comes in on the base, where that is known.
    pub range: Option<(f64, f64)>,
}

/// Every bonus the base can have, the totals first; `on_item` are the stats that have a row
/// already. `stat_of` gives a text's trade stat id.
pub fn bonuses(possible: &Possible, totals: Vec<(String, String)>, on_item: &[String], stat_of: &dyn Fn(&str) -> Option<String>) -> Vec<Bonus> {
    let mut out: Vec<Bonus> = totals.into_iter().map(|(text, stat)| Bonus { text, stat, range: None }).collect();
    let first = out.len();
    let lines = |text: &str| text.split('\n').flat_map(|l| l.split(" · ")).map(str::to_owned).collect::<Vec<_>>();
    let rolled = possible.prefix.iter().chain(&possible.suffix).flat_map(|f| &f.tiers).flat_map(|t| lines(&t.text));
    let revealed = possible.desecrated_prefix.iter().chain(&possible.desecrated_suffix).flat_map(|d| lines(&d.text));
    let mut known: std::collections::HashMap<String, Option<usize>> = std::collections::HashMap::new();
    for line in rolled.chain(revealed) {
        let text = stat_template(&line);
        let at = *known.entry(text.clone()).or_insert_with(|| {
            let stat = stat_of(&line)?;
            // Two wordings of one stat are one bonus.
            Some(out.iter().position(|b| b.stat == stat).unwrap_or_else(|| {
                out.push(Bonus { text: text.clone(), stat, range: None });
                out.len() - 1
            }))
        });
        // The range of a single number: a search compares the average of several.
        let bands = rolls(&line);
        if let Some(b) = at.and_then(|at| out.get_mut(at)).filter(|b| b.text == text && !bands.contains('/')) {
            let ends: Vec<f64> = bands.split('–').filter_map(|n| n.parse().ok()).collect();
            if let (Some(low), Some(high)) = (ends.first(), ends.last()) {
                // "(35-25)% reduced" has its best roll first.
                let (low, high) = (low.min(*high), low.max(*high));
                b.range = Some(b.range.map_or((low, high), |(l, h)| (l.min(low), h.max(high))));
            }
        }
    }
    let words = |b: &Bonus| b.text.chars().filter(|c| c.is_alphabetic() || *c == ' ').collect::<String>().trim().trim_start_matches("to ").to_lowercase();
    out[first..].sort_by_key(words);
    out.retain(|b| !on_item.contains(&b.stat));
    out
}

/// One of the item's own prefixes and suffixes, as the list to pick from shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct Own {
    /// The `{ ... }` line it stands under (`Mod::block`).
    pub block: u16,
    pub affix: Affix,
    pub tier: Option<u8>,
    pub text: String,
    /// The item level it needs, where our list knows the modifier.
    pub level: Option<u16>,
    /// Fractured: nothing takes it off.
    pub locked: bool,
    pub desecrated: bool,
}

/// The item's prefixes, then its suffixes.
pub fn own(item: &Item, possible: &Possible) -> Vec<Own> {
    let ladders = ladders(item, possible);
    let mut out: Vec<Own> = item
        .raw
        .lines()
        .filter(|l| l.starts_with('{'))
        .zip(1u16..)
        .filter_map(|(head, block)| {
            let (affix, _) = affixes(head).pop()?;
            let mods: Vec<&sigil_item::Mod> = item.mods.iter().filter(|m| m.of_block(block)).collect();
            let has = |kind: sigil_item::ModKind| mods.iter().any(|m| m.kind == kind);
            let desecrated = has(sigil_item::ModKind::Desecrated) || head.contains("Desecrated");
            let level = ladders.iter().find(|l| l.block == block).and_then(|l| l.bands.iter().find(|b| b.here)).map(|b| b.level).or_else(|| {
                let list = if affix == Affix::Prefix { &possible.desecrated_prefix } else { &possible.desecrated_suffix };
                list.iter().find(|d| desecrated && d.text.split(" · ").any(|l| mods.iter().any(|m| m.template() == stat_template(l)))).map(|d| d.level)
            });
            let text = mods.iter().map(|m| m.text.as_str()).collect::<Vec<_>>().join(" · ");
            Some(Own {
                block,
                affix,
                tier: mods.iter().find_map(|m| m.tier),
                text: if text.is_empty() { "Not revealed yet".to_owned() } else { text },
                level,
                locked: has(sigil_item::ModKind::Fractured) || head.contains("Fractured"),
                desecrated,
            })
        })
        .collect();
    out.sort_by_key(|o| o.affix != Affix::Prefix);
    out
}

/// What comes where the modifier was.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Puts {
    Nothing,
    Random,
    /// The set modifier of an essence or alloy.
    Set,
    /// A desecrated one, still to be revealed.
    Hidden,
}

/// One way to take a modifier off, which may take another instead.
#[derive(Clone, Debug, PartialEq)]
pub struct Removal {
    /// The currency, then the omen that narrows what it takes.
    pub with: Vec<CraftItem>,
    /// An essence or alloy goes with it, to be chosen by the player: ours is not a list of
    /// which one works on which item.
    pub essence: bool,
    pub cost_ex: f32,
    /// The others it can take instead (`Own::block`), each as likely as this one as far as
    /// is known. None: it takes this one for sure.
    pub risk: Vec<u16>,
    pub puts: Puts,
}

/// The ways to take the modifier of `block` off the item: the surest first, then the
/// cheapest. Of two that leave the same, one that is no surer and no cheaper is left out.
pub fn removals(item: &Item, plan: &Plan, own: &[Own], craft: &[CraftItem], block: u16) -> Vec<Removal> {
    let Some(target) = own.iter().find(|o| o.block == block).filter(|o| !o.locked && plan.closed.is_none()) else { return Vec::new() };
    let rare = item.rarity == Some(Rarity::Rare);
    let prefix = target.affix == Affix::Prefix;
    let (side, side_plan) = if prefix { ("only prefix", &plan.prefix) } else { ("only suffix", &plan.suffix) };
    let cheapest = |start: &str| craft.iter().filter(|c| !c.name.contains("Essence") && !c.d.contains("guaranteed") && c.d.starts_with(start)).min_by(|a, b| a.ex.total_cmp(&b.ex)).cloned();
    let omen = |words: [&str; 2]| craft.iter().find(|o| o.name.starts_with("Omen") && !o.d.contains("Waystone") && words.iter().all(|w| o.d.to_lowercase().contains(w))).cloned();
    let others = |keep: &dyn Fn(&Own) -> bool| own.iter().filter(|o| o.block != block && !o.locked && keep(o)).map(|o| o.block).collect::<Vec<_>>();
    let (any, same_side) = (others(&|_| true), others(&|o| o.affix == target.affix));
    let mut out: Vec<Removal> = Vec::new();
    let mut add = |with: Vec<Option<CraftItem>>, essence: bool, risk: &[u16], puts: Puts| {
        // One that is not on the market has no price to compare.
        let Some(with) = with.into_iter().collect::<Option<Vec<_>>>() else { return };
        out.push(Removal { cost_ex: with.iter().map(|c| c.ex).sum(), with, essence, risk: risk.to_vec(), puts });
    };

    let annul = cheapest("Removes a random modifier from");
    add(vec![annul.clone()], false, &any, Puts::Nothing);
    add(vec![annul.clone(), omen(["your next orb of annulment", side])], false, &same_side, Puts::Nothing);
    if target.desecrated {
        add(vec![annul, omen(["your next orb of annulment", "only desecrated"])], false, &others(&|o| o.desecrated), Puts::Nothing);
    }
    if rare {
        let chaos = cheapest("Removes a random modifier and augments a Rare item");
        add(vec![chaos.clone()], false, &any, Puts::Random);
        add(vec![chaos.clone(), omen(["your next chaos orb", side])], false, &same_side, Puts::Random);
        // The lowest level of all goes: only told when every level is known.
        let levels: Option<Vec<(u16, u16)>> = own.iter().filter(|o| !o.locked).map(|o| Some((o.block, o.level?))).collect();
        if let Some(levels) = levels
            && let Some(lowest) = levels.iter().map(|l| l.1).min()
            && levels.contains(&(block, lowest))
        {
            let ties: Vec<u16> = levels.iter().filter(|l| l.1 == lowest && l.0 != block).map(|l| l.0).collect();
            add(vec![chaos, omen(["your next chaos orb", "lowest level"])], false, &ties, Puts::Random);
        }
        // An essence or alloy that adds to this side. On a full side it can only make room there.
        let full = side_plan.used >= side_plan.max;
        if full {
            add(Vec::new(), true, &same_side, Puts::Set);
        } else {
            add(Vec::new(), true, &any, Puts::Set);
            add(vec![omen(["alloy", side])], true, &same_side, Puts::Set);
        }
        // A bone makes room on a full item; told to add to this side, only here.
        let what = kind(&item.class);
        let bone = craft
            .iter()
            .filter(|c| c.d.starts_with("Desecrates a Rare") && what.is_some_and(|w| c.d.contains(w)))
            .filter(|c| !(c.name.starts_with("Gnawed") && item.item_level.is_some_and(|l| l > 64)))
            .min_by(|a, b| a.ex.total_cmp(&b.ex))
            .cloned();
        let reveals = if prefix { &plan.reveal.0 } else { &plan.reveal.1 };
        if !own.iter().any(|o| o.desecrated) {
            if plan.free() == (0, 0) && plan.reveal_sides() != (false, false) {
                add(vec![bone.clone()], false, &any, Puts::Hidden);
            }
            if full && !reveals.is_empty() {
                add(vec![bone, omen(["your next desecration", side])], false, &same_side, Puts::Hidden);
            }
        }
    }
    let beaten = |r: &Removal| out.iter().any(|o| o != r && o.puts == r.puts && o.risk.len() <= r.risk.len() && o.cost_ex <= r.cost_ex);
    let mut best: Vec<Removal> = out.iter().filter(|r| !beaten(r)).cloned().collect();
    best.sort_by(|a, b| a.risk.len().cmp(&b.risk.len()).then(a.cost_ex.total_cmp(&b.cost_ex)));
    best
}

/// How many listed items of a kind carry each modifier (`GET /v1/{league}/modstats/{category}`):
/// `dear` of the `dear_n` cheapest at one Divine Orb or more, `cheap` of the `cheap_n`
/// cheapest at one Exalted Orb. Asked prices, not sales, and not a chance to roll.
#[derive(Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Sample {
    pub at: u64,
    pub dear_n: u32,
    pub cheap_n: u32,
    pub stats: Vec<StatCount>,
}

#[derive(Deserialize, Clone, Debug, PartialEq)]
pub struct StatCount {
    pub id: String,
    pub dear: u32,
    pub cheap: u32,
}

/// A modifier's text as the trade site lists it: `+(57-61) to Spirit` → `+# to Spirit`.
pub fn stat_template(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find('(') {
        let (before, after) = rest.split_at(open);
        match after.find(')') {
            Some(close) if after[1..close].chars().all(|c| c.is_ascii_digit() || c == '.' || c == '-') && close > 1 => {
                out.push_str(before);
                out.push('#');
                rest = &after[close + 1..];
            }
            _ => {
                out.push_str(before);
                out.push('(');
                rest = &after[1..];
            }
        }
    }
    out.push_str(rest);
    sigil_item::template(&out)
}

/// One modifier the item can still get, and the cheapest way found to try for it.
#[derive(Clone, Debug, PartialEq)]
pub struct Target {
    pub text: String,
    pub prefix: bool,
    /// Whose it is, for a desecrated modifier.
    pub lord: Option<String>,
    /// Its trade stat (`explicit.stat_…`), when the text is one the trade site lists.
    pub stat: Option<String>,
    /// Of the sample's dear and cheap listings, how many carry it. `None` when there is no
    /// sample, or the modifier's stats can't be told from another modifier's.
    pub seen: Option<(u32, u32)>,
    /// What to use, in order: the currency, then an omen that narrows it.
    pub steps: Vec<CraftItem>,
    pub cost_ex: f32,
    /// How many different modifiers this way can give; the target is one of them.
    pub among: usize,
    /// A desecration: three are offered and one is chosen.
    pub offered: bool,
    pub warn: Option<&'static str>,
    /// How it can be taken off again, as far as a source says.
    pub undo: &'static str,
}

/// The modifiers the item can still get; first those the dear listings carry more often
/// than the cheap ones.
/// `stat_of` gives a text's trade stat id.
pub fn targets(plan: &Plan, ways: &[Way], sample: Option<&Sample>, stat_of: &dyn Fn(&str) -> Option<String>) -> Vec<Target> {
    let way = |start: &str| ways.iter().find(|w| w.with.iter().any(|(c, _)| c.d.starts_with(start)));
    let omen = |w: &Way, word: &str| w.omens.iter().find(|o| o.d.to_lowercase().contains(word) && !o.d.to_lowercase().contains("two")).cloned();
    let seen = |text: &str| -> (Option<String>, Option<(u32, u32)>) {
        // A modifier of several lines shares its stats with others: it can't be counted.
        if text.contains(" · ") || text.contains('\n') {
            return (None, None);
        }
        let stat = stat_of(text);
        let count = match (&stat, sample) {
            (Some(id), Some(s)) => {
                let bare = id.split_once('.').map_or(id.as_str(), |(_, b)| b);
                Some(s.stats.iter().find(|c| c.id == bare).map_or((0, 0), |c| (c.dear, c.cheap)))
            }
            _ => None,
        };
        (stat, count)
    };
    let mut out = Vec::new();
    let (free_p, free_s) = plan.free();

    // A free slot: the orb that adds a modifier, and the omen for the side when both are free.
    if let Some(w) = way("Augments a Rare item").or_else(|| way("Augments a Magic item")) {
        let rare = w.with.iter().any(|(c, _)| c.d.starts_with("Augments a Rare item"));
        for (prefix, side, free) in [(true, &plan.prefix, free_p), (false, &plan.suffix, free_s)] {
            if free == 0 {
                continue;
            }
            let other_free = if prefix { free_s } else { free_p } > 0;
            let narrow = (rare && other_free).then(|| omen(w, if prefix { "only prefix" } else { "only suffix" })).flatten();
            let among = if narrow.is_some() || !other_free { side.open.len() } else { plan.prefix.open.len() + plan.suffix.open.len() };
            let steps: Vec<CraftItem> = w.with.first().map(|(c, _)| c.clone()).into_iter().chain(narrow).collect();
            let cost_ex = steps.iter().map(|c| c.ex).sum();
            for o in &side.open {
                let (stat, seen) = seen(&o.text);
                out.push(Target {
                    text: o.text.clone(),
                    prefix,
                    lord: None,
                    stat,
                    seen,
                    steps: steps.clone(),
                    cost_ex,
                    among,
                    offered: false,
                    warn: None,
                    undo: "An Orb of Annulment or a Chaos Orb can take it off again, but they pick at random.",
                });
            }
        }
    }

    // A desecration: the cheapest bone, and the omen of the modifier's lord where one is listed.
    if let Some(w) = way("Desecrates a Rare") {
        let sides = plan.reveal_sides();
        let lists = [(true, sides.0, &plan.reveal.0), (false, sides.1, &plan.reveal.1)];
        let total: usize = lists.iter().filter(|l| l.1).map(|l| l.2.len()).sum();
        for (prefix, on, list) in lists {
            if !on {
                continue;
            }
            for m in list {
                let by_lord = match m.lord.as_str() {
                    "Ulaman" => omen(w, "ulaman"),
                    "Amanamu" => omen(w, "amanamu"),
                    "Kurgal" => omen(w, "kurgal"),
                    _ => None,
                };
                // One omen at a time: whether two work together is not confirmed.
                let by_side = by_lord.is_none().then(|| (sides.0 && sides.1).then(|| omen(w, if prefix { "only prefix" } else { "only suffix" })).flatten()).flatten();
                let among = if by_lord.is_some() {
                    lists.iter().filter(|l| l.1).flat_map(|l| l.2.iter()).filter(|d| d.lord == m.lord).count()
                } else if by_side.is_some() {
                    list.len()
                } else {
                    total
                };
                let steps: Vec<CraftItem> = w.with.first().map(|(c, _)| c.clone()).into_iter().chain(by_lord).chain(by_side).collect();
                let (stat, seen) = seen(&m.text);
                out.push(Target {
                    text: m.text.clone(),
                    prefix,
                    lord: Some(m.lord.clone()),
                    stat,
                    seen,
                    cost_ex: steps.iter().map(|c| c.ex).sum(),
                    steps,
                    among,
                    offered: true,
                    warn: w.warn,
                    undo: "An Orb of Annulment with an Omen of Light removes only desecrated modifiers (poe2db).",
                });
            }
        }
    }
    // What the dear listings carry more often than the cheap ones comes first (a modifier on
    // every item says little); then the more common, the narrower and the cheaper way.
    out.sort_by(|a, b| {
        let more = |t: &Target| t.seen.map_or(i64::MIN, |s| i64::from(s.0) - i64::from(s.1));
        let dear = |t: &Target| t.seen.map_or(0, |s| s.0);
        more(b).cmp(&more(a)).then(dear(b).cmp(&dear(a))).then(a.among.cmp(&b.among)).then(a.cost_ex.total_cmp(&b.cost_ex)).then(a.text.cmp(&b.text))
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn possible() -> Possible {
        let tier = |name: &str, level: u16, text: &str| Tier { name: name.into(), level, text: text.into() };
        let family = |id: &str, group: &str, tiers: Vec<Tier>| Family { id: id.into(), groups: vec![group.into()], tiers };
        Possible {
            prefix: vec![
                family("IncreasedLife", "IncreasedLife", vec![tier("Hale", 1, "+(10-19) to maximum Life"), tier("Virile", 60, "+(150-174) to maximum Life"), tier("Prime", 80, "+(225-250) to maximum Life")]),
                family("BaseSpirit", "BaseSpirit", vec![tier("Lady's", 16, "+(30-33) to Spirit"), tier("Empress's", 78, "+(57-61) to Spirit")]),
                family("Thorns", "Thorns", vec![tier("Thorny", 74, "(101-151) to (152-220) Physical Thorns damage")]),
            ],
            suffix: vec![
                family("FireResistance", "FireResistance", vec![tier("of the Whelpling", 1, "+(6-10)% to Fire Resistance"), tier("of Tzteosh", 82, "+(41-45)% to Fire Resistance")]),
                family("Strength", "Strength", vec![tier("of the Brute", 1, "+(5-8) to Strength")]),
            ],
            // Armour: suffixes only, as in the game.
            desecrated_prefix: Vec::new(),
            desecrated_suffix: vec![
                Desecrated { lord: "Amanamu".into(), level: 65, text: "+(13-17)% to Fire and Chaos Resistances".into(), groups: vec!["FireAndChaos".into()] },
                Desecrated { lord: "Ulaman".into(), level: 65, text: "+(9-15) to Strength and Dexterity".into(), groups: vec!["Strength".into()] },
            ],
        }
    }

    fn item(rarity: &str, extra: &str) -> Item {
        let text = format!(
            "Item Class: Body Armours\nRarity: {rarity}\nViper Curtain\nCorvus Mantle\n--------\nItem Level: 68\n--------\n\
             {{ Prefix Modifier \"Virile\" (Tier: 4) — Life }}\n+160(150-174) to maximum Life\n\
             {{ Suffix Modifier \"of the Brute\" (Tier: 8) — Attribute }}\n+7(5-8) to Strength\n{extra}"
        );
        sigil_item::parse(&text).unwrap()
    }

    #[test]
    fn a_rare_with_room_lists_what_its_level_allows() {
        let plan = plan(&item("Rare", ""), &possible()).unwrap();
        assert_eq!((plan.prefix.used, plan.prefix.max, plan.suffix.used, plan.suffix.max), (1, 3, 1, 3));
        assert_eq!(plan.free(), (2, 2));
        // Life is on the item already; Thorns needs level 74; Spirit only in its lower band.
        assert_eq!(plan.prefix.open, [Open { text: "+(30-33) to Spirit".into(), reach: 1, of: 2 }]);
        assert_eq!(plan.suffix.open, [Open { text: "+(6-10)% to Fire Resistance".into(), reach: 1, of: 2 }]);
    }

    #[test]
    fn a_modifier_stands_among_its_bands() {
        let item = item("Rare", "");
        let found = ladders(&item, &possible());
        assert_eq!(found.iter().map(|l| (l.block, l.affix, l.bands.len())).collect::<Vec<_>>(), [(1, Affix::Prefix, 3), (2, Affix::Suffix, 1)]);
        // Numbered by the item's own tier (4), best first.
        let bands: Vec<_> = found[0].bands.iter().map(|b| (b.tier, b.rolls.as_str(), b.level, b.here)).collect();
        assert_eq!(bands, [(3, "225–250", 80, false), (4, "150–174", 60, true), (5, "10–19", 1, false)]);
        assert_eq!(free(&item), Some((2, 2)));
        assert_eq!(free(&self::item("Rare", "--------\nCorrupted\n")), None);
    }

    #[test]
    fn two_modifiers_of_one_name_are_told_apart_by_what_they_say() {
        let mut possible = possible();
        let tier = |text: &str| vec![Tier { name: "of the Brute".into(), level: 1, text: text.into() }];
        possible.suffix.insert(0, Family { id: "Glory".into(), groups: vec![], tiers: tier("(1-3)% chance to gain Glory") });
        assert_eq!(ladders(&item("Rare", ""), &possible)[1].bands[0].rolls, "5–8");
    }

    #[test]
    fn a_bands_numbers() {
        assert_eq!(rolls("Adds (3-5) to (7-9) Fire Damage"), "3–5 / 7–9");
        assert_eq!(rolls("+(72-85) to Armour\n+(22-25) to maximum Energy Shield"), "72–85 / 22–25");
        assert_eq!(rolls("(-15--10)% to Cold Resistance"), "-15–-10");
        assert_eq!(rolls("(1.5-2.5)% of Damage Leeched"), "1.5–2.5");
        assert_eq!(rolls("+1 to Level of all Skills"), "1");
        assert_eq!(rolls("Cannot be Frozen"), "");
    }

    #[test]
    fn a_magic_item_holds_one_of_each() {
        let plan = plan(&item("Magic", ""), &possible()).unwrap();
        assert_eq!(plan.free(), (0, 0));
        assert!(plan.prefix.open.is_empty() && plan.suffix.open.is_empty());
    }

    #[test]
    fn a_corrupted_item_takes_nothing() {
        let plan = plan(&item("Rare", "--------\nCorrupted\n"), &possible()).unwrap();
        assert_eq!(plan.closed, Some("Corrupted: it can no longer be changed"));
        assert_eq!(plan.free(), (0, 0));
        assert!(plan.prefix.open.is_empty());
    }

    fn craft() -> Vec<CraftItem> {
        let c = |name: &str, d: &str, ex: f32| CraftItem { name: name.into(), d: d.into(), icon: None, ex };
        vec![
            c("Perfect Exalted Orb", "Augments a Rare item with a new random modifier", 460.0),
            c("Exalted Orb", "Augments a Rare item with a new random modifier", 1.0),
            c("Regal Orb", "Upgrades a Magic item to a Rare item, adding 1 modifier", 1.0),
            c("Orb of Augmentation", "Augments a Magic item with a new random modifier", 0.2),
            c("Chaos Orb", "Removes a random modifier and augments a Rare item with a new random modifier", 14.0),
            c("Orb of Annulment", "Removes a random modifier from an item", 64.0),
            c("Fracturing Orb", "Fracture a random modifier on a rare item with at least 4 Fracturable modifiers, locking it in place.", 525.0),
            c("Altered Rib", "Desecrates a Rare Armour with a chance for otherworldly modifiers", 100.0),
            c("Preserved Rib", "Desecrates a Rare Armour", 12.0),
            c("Gnawed Rib", "Desecrates a Rare Armour", 7.0),
            c("Ancient Jawbone", "Desecrates a Rare Weapon or Quiver", 1500.0),
            c("Essence of the Body", "Upgrades a Magic item to a Rare item, adding a guaranteed modifier", 10.0),
            c("Mystic Alloy", "Removes a random modifier and augments a Rare item with a new guaranteed modifier", 5.0),
            c("Omen of Sinistral Exaltation", "While this item is active in your inventory your next Exalted Orb will add only prefix modifiers", 8.0),
            c("Omen of Dextral Exaltation", "While this item is active in your inventory your next Exalted Orb will add only suffix modifiers", 6.0),
            c("Omen of Greater Exaltation", "While this item is active in your inventory your next Exalted Orb will add two random modifiers", 30.0),
            c("Omen of Sinistral Annulment", "While this item is active in your inventory your next Orb of Annulment will remove only prefix modifiers", 90.0),
            c("Omen of Chaotic Rarity", "While this item is active in your inventory your next Chaos Orb will replace all Modifiers on a Waystone with Modifiers that do not grant Item Rarity", 2.0),
            c("Omen of the Sovereign", "While this item is active in your inventory your next Weapon or Jewellery Desecration attempt will guarantee a random Ulaman modifier", 40.0),
            c("Omen of Sinistral Necromancy", "While this item is active in your inventory your next Desecration attempt will add only prefix modifiers", 20.0),
            c("Omen of Abyssal Echoes", "While this item is active in your inventory the next time you reveal Desecrated modifiers you can reroll the options once", 60.0),
            c("Omen of Light", "While this item is active in your inventory your next Orb of Annulment will remove only Desecrated modifiers", 2400.0),
        ]
    }

    fn names(ways: &[Way]) -> Vec<(Vec<&str>, Vec<&str>)> {
        ways.iter().map(|w| (w.with.iter().map(|(c, _)| c.name.as_str()).collect(), w.omens.iter().map(|o| o.name.as_str()).collect())).collect()
    }

    #[test]
    fn a_rare_with_room_gets_the_orbs_and_omens_that_fit_it() {
        // One prefix and one suffix on a rare body armour: two free of each.
        let item = item("Rare", "");
        let plan = plan(&item, &possible()).unwrap();
        let ways = ways(&item, &plan, &craft());
        assert_eq!(
            names(&ways),
            [
                (vec!["Exalted Orb", "Perfect Exalted Orb"], vec!["Omen of Dextral Exaltation", "Omen of Greater Exaltation", "Omen of Sinistral Exaltation"]),
                // The rib is for armour, the jawbone is not; the Sovereign's omen is for weapons and jewellery.
                // Armour has no desecrated prefix, so no omen for prefixes only.
                (vec!["Preserved Rib", "Altered Rib"], vec!["Omen of Abyssal Echoes"]),
                (vec!["Chaos Orb"], vec![]),
                (vec!["Orb of Annulment"], vec!["Omen of Sinistral Annulment"]),
            ]
        );
        assert_eq!(ways[0].with[1].1, Some("Adds modifiers of level 50 or higher (poe2db)"));
        assert_eq!(ways[0].with[0].1, None);
        assert_eq!(ways[1].does, "Desecrates a Rare Armour");
        // What it could reveal: the base's suffixes, less the group the item already holds.
        assert!(plan.reveal.0.is_empty());
        assert_eq!(plan.reveal.1.iter().map(|d| d.lord.as_str()).collect::<Vec<_>>(), ["Amanamu"]);
        assert_eq!(plan.reveal_sides(), (false, true));
    }

    #[test]
    fn a_full_side_drops_the_omens_for_it() {
        let full = "{ Prefix Modifier \"Lady's\" (Tier: 1) — Spirit }\n+30(30-33) to Spirit\n{ Prefix Modifier \"Thorny\" (Tier: 1) — Damage }\n101(101-151) to 152(152-220) Physical Thorns damage\n";
        let item = item("Rare", full);
        let plan = plan(&item, &possible()).unwrap();
        assert_eq!(plan.free(), (0, 2));
        let ways = ways(&item, &plan, &craft());
        // Prefixes are full: no omen that adds only prefixes; four modifiers: it can be fractured.
        assert_eq!(ways[0].omens.iter().map(|o| o.name.as_str()).collect::<Vec<_>>(), ["Omen of Dextral Exaltation", "Omen of Greater Exaltation"]);
        assert!(ways.iter().any(|w| w.with[0].0.name == "Fracturing Orb"));
        assert!(ways.iter().all(|w| w.warn.is_none()), "a suffix is still free");
        assert!(destructive("Removes a random modifier from an item"));
        assert!(destructive("your next Desecration attempt will replace all modifiers on the item creating an item with up to 6 Unrevealed modifiers and Corrupting the item"));
        assert!(!destructive("Augments a Rare item with a new random modifier"));
        assert!(!destructive("your next Exalted Orb will add only prefix modifiers"));
        assert!(!ways.iter().any(|w| w.omens.iter().any(|o| o.name == "Omen of Sinistral Necromancy")));
    }

    #[test]
    fn a_magic_item_gets_the_regal_orb_and_a_corrupted_one_nothing() {
        let magic = item("Magic", "");
        let plan_m = plan(&magic, &possible()).unwrap();
        assert_eq!(names(&ways(&magic, &plan_m, &craft())), [(vec!["Regal Orb"], vec![]), (vec!["Orb of Annulment"], vec!["Omen of Sinistral Annulment"])]);
        let corrupted = item("Rare", "--------\nCorrupted\n");
        let plan_c = plan(&corrupted, &possible()).unwrap();
        assert!(ways(&corrupted, &plan_c, &craft()).is_empty());
    }

    /// Prints the plan for a copied item against saved API answers:
    /// `SIGIL_ITEM=<item.txt> SIGIL_POSSIBLE=<mods.json> SIGIL_CRAFT=<craft.json> cargo test -p sigil real_upgrade -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn real_upgrade() {
        let read = |var: &str| std::fs::read_to_string(std::env::var(var).unwrap()).unwrap();
        let item = sigil_item::parse(&read("SIGIL_ITEM")).unwrap();
        let possible: Possible = serde_json::from_str(&read("SIGIL_POSSIBLE")).unwrap();
        let craft: Vec<CraftItem> = serde_json::from_str(&read("SIGIL_CRAFT")).unwrap();
        let plan = plan(&item, &possible).unwrap();
        println!("{} · ilvl {:?} · prefixes {}/{} suffixes {}/{} · closed {:?}", item.base, item.item_level, plan.prefix.used, plan.prefix.max, plan.suffix.used, plan.suffix.max, plan.closed);
        for (name, side) in [("prefix", &plan.prefix), ("suffix", &plan.suffix)] {
            for o in &side.open {
                println!("  {name}: {} [{} of {}]", o.text, o.reach, o.of);
            }
        }
        for way in ways(&item, &plan, &craft) {
            println!("- {}", way.does);
            for (c, apart) in &way.with {
                println!("    {} · {} ex {}", c.name, c.ex, apart.unwrap_or(""));
            }
            for o in &way.omens {
                println!("      + {} · {} ex", o.name, o.ex);
            }
        }
        // With the trade site's stat list and a sample: the targets, best first.
        let (Ok(stats), Ok(sample)) = (std::env::var("SIGIL_STATS"), std::env::var("SIGIL_SAMPLE")) else { return };
        let stats = sigil_trade::StatIndex::from_json(&std::fs::read_to_string(stats).unwrap()).unwrap();
        let sample: Sample = serde_json::from_str(&std::fs::read_to_string(sample).unwrap()).unwrap();
        let stat_of = |text: &str| stats.likeliest(&item, &stat_template(text)).map(str::to_owned);
        let found = targets(&plan, &ways(&item, &plan, &craft), Some(&sample), &stat_of);
        println!("targets: {} ({} without a stat)", found.len(), found.iter().filter(|t| t.stat.is_none()).count());
        for t in &found {
            let way: Vec<&str> = t.steps.iter().map(|c| c.name.as_str()).collect();
            println!("  {:?} {} {} [{:?}] · {} · {:.1} ex · one of {}", t.seen, if t.prefix { "P" } else { "S" }, t.text, t.lord, way.join(" + "), t.cost_ex, t.among);
        }
    }

    #[test]
    fn every_weapon_class_is_a_weapon() {
        let classes = [
            "Claws", "Daggers", "One Hand Swords", "One Hand Axes", "One Hand Maces", "Spears", "Flails", "Two Hand Swords", "Two Hand Axes",
            "Two Hand Maces", "Quarterstaves", "Talismans", "Bows", "Crossbows", "Wands", "Sceptres", "Staves",
        ];
        let mut weapon = item("Rare", "");
        for class in classes {
            weapon.class = class.into();
            assert!(weapon.trade_category().is_some_and(|c| c.starts_with("weapon.")), "{class}");
            assert_eq!(kind(class), Some("Weapon"), "{class}");
        }
    }

    #[test]
    fn uniques_have_no_plan() {
        assert!(room(&item("Unique", "")).is_none());
    }
    #[test]
    fn a_modifier_text_becomes_the_trade_sites_wording() {
        assert_eq!(stat_template("+(57-61) to Spirit"), "+# to Spirit");
        assert_eq!(stat_template("Adds (3-5) to (7-9) Fire Damage"), "Adds # to # Fire Damage");
        assert_eq!(stat_template("(8-12)% increased Damage (Local)"), "#% increased Damage (Local)");
        assert_eq!(stat_template("+1 to Level of all Skills"), "+# to Level of all Skills");
    }

    #[test]
    fn targets_come_dearest_first_with_the_way_that_narrows_most() {
        let item = item("Rare", "{ Prefix Modifier \"Hale\" (Tier: 2) }\n+15 to maximum Life\n");
        let mut plan = plan(&item, &possible()).unwrap();
        plan.reveal = (
            vec![],
            vec![
                Desecrated { lord: "Kurgal".into(), level: 65, text: "(12-20)% increased amount of Mana Leeched".into(), groups: vec![] },
                Desecrated { lord: "Ulaman".into(), level: 65, text: "(3-6)% increased Skill Speed".into(), groups: vec![] },
            ],
        );
        let ways = ways(&item, &plan, &craft());
        let sample = Sample { at: 1, dear_n: 100, cheap_n: 100, stats: vec![StatCount { id: "stat_speed".into(), dear: 40, cheap: 3 }] };
        let stat_of = |text: &str| text.contains("Skill Speed").then(|| "explicit.stat_speed".to_owned()).or_else(|| text.contains("Mana Leeched").then(|| "explicit.stat_leech".to_owned()));
        let found = targets(&plan, &ways, Some(&sample), &stat_of);
        let first = &found[0];
        assert_eq!((first.text.as_str(), first.seen, first.offered), ("(3-6)% increased Skill Speed", Some((40, 3)), true));
        // A modifier the sample never met is counted as zero, not left out.
        let leech = found.iter().find(|t| t.text.contains("Mana Leeched")).unwrap();
        assert_eq!(leech.seen, Some((0, 0)));
        assert!(leech.steps.len() >= 1 && leech.cost_ex > 0.0);
        // Free slots are there too, each with the orb that fills one.
        assert!(found.iter().any(|t| !t.offered && t.steps.first().is_some_and(|c| c.name == "Exalted Orb")));
        // Without a sample nothing is counted.
        assert!(targets(&plan, &ways, None, &stat_of).iter().all(|t| t.seen.is_none()));
    }

    #[test]
    fn a_bonus_is_listed_once_with_all_it_comes_in() {
        let tier = |text: &str| Tier { name: String::new(), level: 1, text: text.into() };
        let family = |tiers: Vec<Tier>| Family { id: String::new(), groups: vec![], tiers };
        let possible = Possible {
            prefix: vec![family(vec![tier("+(10-19) to maximum Life"), tier("+(20-29) to maximum Life")]), family(vec![tier("+(3-5) to Armour\n+(30-34) to maximum Life")])],
            suffix: vec![family(vec![tier("+(6-10)% to Fire Resistance")]), family(vec![tier("(35-25)% reduced effect of Curses on you")]), family(vec![tier("Adds (1-2) to (3-4) Fire Damage")])],
            desecrated_prefix: Vec::new(),
            desecrated_suffix: vec![Desecrated { lord: String::new(), level: 1, text: "Glory · +(1-2) to Unknown".into(), groups: vec![] }],
        };
        let stat_of = |line: &str| (!line.contains("Unknown")).then(|| stat_template(line));
        let found = bonuses(&possible, vec![("+# total maximum Life".into(), "total".into())], &[stat_template("+(6-10)% to Fire Resistance")], &stat_of);
        let found: Vec<_> = found.iter().map(|b| (b.text.as_str(), b.range)).collect();
        assert_eq!(found, [("+# total maximum Life", None), ("Adds # to # Fire Damage", None), ("+# to Armour", Some((3., 5.))), ("Glory", None), ("+# to maximum Life", Some((10., 34.))), ("#% reduced effect of Curses on you", Some((25., 35.)))]);
    }

    #[test]
    fn what_takes_one_modifier_off_and_what_it_can_take_instead() {
        let c = |name: &str, ex: f32, d: &str| CraftItem { name: name.into(), d: d.into(), icon: None, ex };
        let craft = [
            c("Orb of Annulment", 128., "Removes a random modifier from an item"),
            c("Omen of Sinistral Annulment", 1568., "your next Orb of Annulment will remove only prefix modifiers"),
            c("Omen of Dextral Annulment", 1254., "your next Orb of Annulment will remove only suffix modifiers"),
            c("Omen of Light", 4079., "your next Orb of Annulment will remove only Desecrated modifiers"),
            c("Chaos Orb", 12., "Removes a random modifier and augments a Rare item with a new random modifier"),
            c("Perfect Chaos Orb", 841., "Removes a random modifier and augments a Rare item with a new random modifier"),
            c("Omen of Whittling", 1139., "your next Chaos Orb will remove the lowest level modifier"),
            c("Omen of Dextral Erasure", 1245., "your next Chaos Orb will remove only suffix modifiers"),
            c("Omen of Dextral Crystallisation", 76., "your next Alloy, Perfect or Corrupted Essence will remove only Suffix modifiers"),
            c("Swift Alloy", 5., "Removes a random modifier and augments a Rare item with a new guaranteed modifier"),
            c("Preserved Rib", 6., "Desecrates a Rare Armour"),
            c("Gnawed Rib", 1., "Desecrates a Rare Armour"),
            c("Omen of Dextral Necromancy", 45., "your next Desecration attempt will add only suffix modifiers"),
        ];
        let tier = |name: &str, level: u16, text: &str| Tier { name: name.into(), level, text: text.into() };
        let family = |id: &str, tiers: Vec<Tier>| Family { id: id.into(), groups: vec![id.into()], tiers };
        let possible = Possible {
            prefix: vec![family("Life", vec![tier("Hale", 1, "+(10-19) to maximum Life")]), family("Spirit", vec![tier("Lady's", 16, "+(30-33) to Spirit")]), family("Armour", vec![tier("Hard", 30, "+(80-100) to Armour")])],
            suffix: vec![
                family("Fire", vec![tier("of Fire", 12, "+(6-10)% to Fire Resistance")]),
                family("Cold", vec![tier("of Cold", 12, "+(6-10)% to Cold Resistance")]),
                family("Strength", vec![tier("of the Brute", 8, "+(5-8) to Strength")]),
            ],
            desecrated_prefix: Vec::new(),
            desecrated_suffix: vec![Desecrated { lord: "Kurgal".into(), level: 65, text: "+(9-12) to Glory".into(), groups: vec![] }],
        };
        let armour = |mods: &str| {
            sigil_item::parse(&format!("Item Class: Body Armours\nRarity: Rare\nX\nY\n--------\nItem Level: 80\n--------\n{mods}")).unwrap()
        };
        let full = "{ Prefix Modifier \"Hale\" (Tier: 3) }\n+15 to maximum Life\n{ Prefix Modifier \"Lady's\" (Tier: 2) }\n+31 to Spirit\n{ Prefix Modifier \"Hard\" (Tier: 1) }\n+90 to Armour\n{ Suffix Modifier \"of Fire\" (Tier: 1) }\n+8% to Fire Resistance\n{ Suffix Modifier \"of Cold\" (Tier: 1) }\n+8% to Cold Resistance\n{ Suffix Modifier \"of the Brute\" (Tier: 1) }\n+7 to Strength\n";
        let ways = |item: &Item, block: u16| {
            let own = own(item, &possible);
            let plan = plan(item, &possible).unwrap();
            removals(item, &plan, &own, &craft, block).into_iter().map(|r| (r.with.iter().map(|c| c.name.clone()).collect::<Vec<_>>().join(" + "), r.essence, r.risk.len(), r.puts)).collect::<Vec<_>>()
        };
        let item = armour(full);
        // The lowest of all: whittled off for sure. A full side makes an essence and a bone take from it.
        assert_eq!(ways(&item, 1), [
            ("Chaos Orb + Omen of Whittling".to_owned(), false, 0, Puts::Random),
            (String::new(), true, 2, Puts::Set),
            ("Orb of Annulment + Omen of Sinistral Annulment".into(), false, 2, Puts::Nothing),
            ("Preserved Rib".into(), false, 5, Puts::Hidden),
            ("Chaos Orb".into(), false, 5, Puts::Random),
            ("Orb of Annulment".into(), false, 5, Puts::Nothing),
        ]);
        // Not the lowest: no Whittling; the bone can be told its side.
        let fire = ways(&item, 4);
        assert!(!fire.iter().any(|w| w.0.contains("Whittling")));
        assert!(fire.contains(&("Preserved Rib + Omen of Dextral Necromancy".to_owned(), false, 2, Puts::Hidden)));
        // A locked one stays, and takes no part in the draw. With room on the side, an essence can take from either.
        let some = armour("{ Fractured Prefix Modifier \"Hale\" (Tier: 3) }\n+15 to maximum Life (fractured)\n{ Prefix Modifier \"Lady's\" (Tier: 2) }\n+31 to Spirit\n{ Suffix Modifier \"of Fire\" (Tier: 1) }\n+8% to Fire Resistance\n");
        assert!(ways(&some, 1).is_empty());
        let fire = ways(&some, 3);
        assert!(fire.contains(&("Orb of Annulment".to_owned(), false, 1, Puts::Nothing)));
        assert!(fire.contains(&("Omen of Dextral Crystallisation".to_owned(), true, 0, Puts::Set)));
        assert!(!fire.iter().any(|w| w.3 == Puts::Hidden), "an item with room loses nothing to a bone");
        // A desecrated one can be singled out, and there is no second desecration.
        let dark = armour(&full.replace("{ Suffix Modifier \"of the Brute\" (Tier: 1) }\n+7 to Strength", "{ Desecrated Suffix Modifier \"of Kurgal\" (Tier: 1) }\n+10 to Glory (desecrated)"));
        let glory = ways(&dark, 6);
        assert_eq!(glory[0], ("Orb of Annulment + Omen of Light".to_owned(), false, 0, Puts::Nothing));
        assert!(!glory.iter().any(|w| w.3 == Puts::Hidden));
    }
}
