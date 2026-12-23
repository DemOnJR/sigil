//! A seller's item beside the player's own: what the own one has of each line, and what only it
//! has.

use std::cmp::Ordering;

use sigil_item::{Item, Mod, ModKind};

/// What the player's item has where the seller's has a line.
#[derive(Debug, Clone, PartialEq)]
pub struct Ours {
    /// `35%`, `3–5`; `None` when it has nothing of the kind.
    pub value: Option<String>,
    /// How the own one does: `Greater` is better. `None` where numbers do not tell.
    pub better: Option<Ordering>,
}

#[derive(Debug, Default, PartialEq)]
pub struct Compared<'a> {
    /// One for each of the seller's modifiers; `None` for a second line of the same thing.
    pub beside: Vec<Option<Ours>>,
    /// The own item's modifiers the seller's has nothing of.
    pub only_ours: Vec<&'a Mod>,
}

/// Lines are the same when they say the same of the same part of the item: a rune's life is
/// not a rolled one.
fn key(m: &Mod) -> (u8, String) {
    let part = match m.kind {
        ModKind::Enchant => 0,
        ModKind::Rune => 1,
        ModKind::Implicit => 2,
        _ => 3,
    };
    // The game writes "39% of Armour also applies…", the trade site "+39% of…".
    (part, m.template().to_lowercase().trim_start_matches('+').to_owned())
}

/// The numbers in a text.
fn numbers(text: &str) -> Vec<f64> {
    text.split(|c: char| !c.is_ascii_digit() && c != '.').filter_map(|n| n.parse().ok()).collect()
}

/// The numbers of all lines of one kind added up, as the trade site writes them.
fn added(mods: &[Mod], key_of: &(u8, String)) -> Option<Vec<f64>> {
    mods.iter().filter(|m| key(m) == *key_of).map(|m| numbers(&m.text)).reduce(|mut a, b| {
        a.iter_mut().zip(&b).for_each(|(a, b)| *a += b);
        a
    })
}

fn average(values: &[f64]) -> Option<f64> {
    (!values.is_empty()).then(|| values.iter().sum::<f64>() / values.len() as f64)
}

fn number(v: f64) -> String {
    let text = format!("{v:.2}");
    text.trim_end_matches('0').trim_end_matches('.').to_owned()
}

pub fn compare<'a>(own: &'a Item, other: &Item) -> Compared<'a> {
    let keys: Vec<_> = other.mods.iter().map(key).collect();
    let beside = keys.iter().enumerate().map(|(i, k)| {
        if keys[..i].contains(k) {
            return None;
        }
        let Some(ours) = added(&own.mods, k) else { return Some(Ours { value: None, better: None }) };
        let theirs = added(&other.mods, k).unwrap_or_default();
        let text = &k.1;
        // More damage taken is worse, and so is more of what the item asks for.
        let less = text.contains("-#") || text.contains("increased") && (text.contains(" taken") || text.contains("requirements"));
        let better = average(&ours).zip(average(&theirs)).and_then(|(a, b)| if less { b.partial_cmp(&a) } else { a.partial_cmp(&b) });
        let percent = if text.contains("#%") && ours.len() == 1 { "%" } else { "" };
        let value = match ours.is_empty() {
            true => "same".to_owned(),
            false => ours.iter().map(|v| number(*v)).collect::<Vec<_>>().join("–") + percent,
        };
        Some(Ours { value: Some(value), better })
    });
    Compared { beside: beside.collect(), only_ours: own.mods.iter().filter(|m| !keys.contains(&key(m))).collect() }
}

/// The own item's value of a property line of the seller's (`Armour: 273`).
pub fn property(own: &Item, line: &str) -> Option<Ours> {
    let (name, theirs) = line.split_once(": ")?;
    let numbers = |v: &str| average(&numbers(v));
    let ours = own.properties.iter().filter_map(|l| l.split_once(": ")).find(|(n, _)| *n == name).map(|(_, v)| v.replace(" (augmented)", ""));
    // Of a reload time, less is better.
    let better = ours.as_deref().and_then(numbers).zip(numbers(theirs)).and_then(|(a, b)| if name.contains("Time") { b.partial_cmp(&a) } else { a.partial_cmp(&b) });
    Some(Ours { value: ours, better })
}

/// What was rolled on an item, added up by kind: what [`alike`] goes by. The three elemental
/// resistances are one, for a buyer takes any of them.
pub fn rolled(item: &Item) -> Vec<(String, f64)> {
    let mut out: Vec<(String, f64)> = Vec::new();
    for m in item.mods.iter().filter(|m| m.kind.is_explicit()) {
        let mut text = key(m).1;
        if ["fire", "cold", "lightning"].iter().any(|e| text == format!("#% to {e} resistance")) {
            text = "#% to elemental resistance".to_owned();
        }
        let value = average(&numbers(&m.text)).unwrap_or(1.0);
        match out.iter_mut().find(|(t, _)| *t == text) {
            Some((_, v)) => *v += value,
            None => out.push((text, value)),
        }
    }
    out
}

/// How alike two items are by their rolls, in percent: 100 for the very same ones. A modifier
/// only one of them has counts against it, and so does a much higher or lower roll. `None`
/// when there is nothing to go by.
pub fn alike(own: &[(String, f64)], other: &[(String, f64)]) -> Option<u8> {
    if own.is_empty() || other.is_empty() {
        return None;
    }
    let of = |all: &[(String, f64)], text: &str| all.iter().find(|(t, _)| t == text).map_or(0.0, |(_, v)| *v);
    let (mut same, mut all) = (0.0, 0.0);
    for text in own.iter().map(|(t, _)| t).chain(other.iter().map(|(t, _)| t).filter(|t| own.iter().all(|(o, _)| o != *t))) {
        // Light radius and the like say little about an item.
        let weight = if sigil_trade::minor_kind(&Mod { text: text.clone(), ..Mod::default() }) { 0.3 } else { 1.0 };
        let (a, b) = (of(own, text), of(other, text));
        let most = a.max(b);
        same += weight * if most > 0.0 { a.min(b) / most } else { 1.0 };
        all += weight;
    }
    Some((100.0 * same / all).round() as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(lines: &[(ModKind, &str)]) -> Item {
        let line = |(kind, text): &(ModKind, &str)| Mod { text: (*text).to_owned(), kind: *kind, ..Mod::default() };
        Item { mods: lines.iter().map(line).collect(), ..Item::default() }
    }

    #[test]
    fn the_own_value_stands_beside_each_line() {
        use ModKind::{Explicit, Implicit, Rune};
        let own = item(&[(Explicit, "+30 to maximum Life"), (Explicit, "+12 to maximum Life"), (Rune, "+90 to maximum Life"), (Explicit, "Adds 3 to 5 Fire damage"), (Explicit, "5% increased Damage taken"), (Explicit, "+27 to Strength"), (Explicit, "39% of Armour also applies")]);
        let other = item(&[(Explicit, "+40 to Maximum Life"), (Explicit, "Adds 4 to 9 Fire damage"), (Explicit, "10% increased Damage taken"), (Implicit, "+25% to Cold Resistance"), (Explicit, "+36% of Armour also applies")]);
        let c = compare(&own, &other);
        let ours = |value: &str, better| Some(Ours { value: Some(value.to_owned()), better: Some(better) });
        assert_eq!(c.beside, [ours("42", Ordering::Greater), ours("3–5", Ordering::Less), ours("5%", Ordering::Greater), Some(Ours { value: None, better: None }), ours("39%", Ordering::Greater)]);
        assert_eq!(c.only_ours.iter().map(|m| m.text.as_str()).collect::<Vec<_>>(), ["+90 to maximum Life", "+27 to Strength"]);
    }

    #[test]
    fn the_same_rolls_are_the_most_alike() {
        use ModKind::{Explicit, Rune};
        let of = |lines: &[&str]| rolled(&item(&lines.iter().map(|l| (Explicit, *l)).collect::<Vec<_>>()));
        let own = of(&["+80 to maximum Life", "+30% to Fire Resistance"]);
        assert_eq!(alike(&own, &own), Some(100));
        // Cold is as good as fire; half the life is half as alike.
        assert_eq!(alike(&own, &of(&["+80 to maximum Life", "+30% to Cold Resistance"])), Some(100));
        assert_eq!(alike(&own, &of(&["+40 to maximum Life", "+30% to Fire Resistance"])), Some(75));
        // Far better is another item too, and a modifier too many counts.
        assert_eq!(alike(&own, &of(&["+160 to maximum Life", "+30% to Fire Resistance"])), Some(75));
        assert_eq!(alike(&own, &of(&["+80 to maximum Life", "+30% to Fire Resistance", "+50 to Spirit"])), Some(67));
        assert_eq!(alike(&own, &of(&["+50 to Spirit"])), Some(0));
        // Nothing rolled, nothing to say; a rune is no roll.
        assert_eq!(alike(&rolled(&item(&[(Rune, "+90 to maximum Life")])), &own), None);
    }

    #[test]
    fn a_property_is_compared_by_its_numbers() {
        let own = Item { properties: vec!["Armour: 445 (augmented)".into(), "Physical Damage: 10-20".into()], ..Item::default() };
        assert_eq!(property(&own, "Armour: 273"), Some(Ours { value: Some("445".into()), better: Some(Ordering::Greater) }));
        assert_eq!(property(&own, "Physical Damage: 12-22 (augmented)").and_then(|o| o.better), Some(Ordering::Less));
        assert_eq!(property(&own, "Energy Shield: 76"), Some(Ours { value: None, better: None }));
    }
}
