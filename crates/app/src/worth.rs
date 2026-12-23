//! What is in an item beside its modifiers and can be bought by itself: the runes, soul cores
//! and idols in its sockets, and the liquid emotions an amulet was anointed with.

use sigil_item::{Item, ModKind};

/// In the order `data/anoints.txt` names them: `a` is the first.
const EMOTIONS: [&str; 13] = [
    "Diluted Liquid Ire",
    "Diluted Liquid Guilt",
    "Diluted Liquid Greed",
    "Liquid Paranoia",
    "Liquid Envy",
    "Liquid Disgust",
    "Liquid Despair",
    "Concentrated Liquid Fear",
    "Concentrated Liquid Suffering",
    "Concentrated Liquid Isolation",
    "Potent Liquid Melancholy",
    "Potent Liquid Ferocity",
    "Potent Liquid Contempt",
];

/// Takes the runes and the like out of an item, which it destroys (poe2db).
pub const EXTRACTION: &str = "Orb of Extraction";

/// The three emotions that anoint an amulet with a notable passive. The recipes are those of
/// Exiled Exchange 2 (MIT), less the few that poe2db.tw gives otherwise.
fn recipe(notable: &str) -> Option<impl Iterator<Item = &'static str>> {
    let code = include_str!("../data/anoints.txt").lines().find_map(|l| l.strip_prefix(notable)?.strip_prefix('\t'))?;
    Some(code.bytes().filter_map(|b| EMOTIONS.get(usize::from(b.wrapping_sub(b'a'))).copied()))
}

/// The emotions the item's anoints took; none for an item without one, or one not known.
pub fn anoint(item: &Item) -> Vec<String> {
    item.mods
        .iter()
        .filter(|m| m.kind == ModKind::Enchant)
        .filter_map(|m| recipe(m.text.strip_prefix("Allocates ")?))
        .flatten()
        .map(str::to_owned)
        .collect()
}

/// One thing in the item, as often as it is there.
#[derive(Clone, Debug, PartialEq)]
pub struct Part {
    pub name: String,
    pub count: usize,
    pub icon: Option<std::path::PathBuf>,
    /// The price of one, once known.
    pub ex: Option<f32>,
}

/// Like things counted together, in the order they come.
pub fn parts(names: impl IntoIterator<Item = String>) -> Vec<Part> {
    let mut out: Vec<Part> = Vec::new();
    for name in names {
        match out.iter_mut().find(|p| p.name == name) {
            Some(p) => p.count += 1,
            None => out.push(Part { name, count: 1, icon: None, ex: None }),
        }
    }
    out
}

/// What the parts cost together, and whether every one of them has a price. `None` while
/// none has.
pub fn total(parts: &[Part]) -> Option<(f32, bool)> {
    let priced: Vec<f32> = parts.iter().filter_map(|p| Some(p.ex? * p.count as f32)).collect();
    (!priced.is_empty()).then(|| (priced.iter().sum(), priced.len() == parts.len()))
}

/// How many make a full stack (`Stack Size: 3/20`).
pub fn full_stack(item: &Item) -> Option<u32> {
    let line = item.properties.iter().find_map(|l| l.strip_prefix("Stack Size: "))?;
    line.split_once('/')?.1.chars().filter(char::is_ascii_digit).collect::<String>().parse().ok()
}

/// The item's pages on the wiki and on poe2db: a unique's own, else its base's. `None` when
/// the base inside a magic item's name is not known.
pub fn pages(item: &Item) -> Option<[(&'static str, String); 2]> {
    use sigil_item::Rarity::{Magic, Unique};
    if item.rarity == Some(Magic) && !item.magic_base_known {
        return None;
    }
    let name = match (item.rarity, &item.name) {
        (Some(Unique), Some(name)) => name,
        _ => &item.base,
    };
    let page = name.replace(' ', "_");
    Some([
        ("Wiki", format!("https://www.poe2wiki.net/wiki/{}", crate::api::encode(&page))),
        ("poe2db", format!("https://poe2db.tw/us/{}", crate::api::encode(&page.replace('\'', "")))),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn amulet(notable: &str) -> Item {
        sigil_item::parse(&format!(
            "Item Class: Amulets\nRarity: Rare\nX\nGold Amulet\n--------\nItem Level: 80\n--------\nAllocates {notable} (enchant)\n--------\n{{ Suffix Modifier \"a\" (Tier: 1) }}\n+40(36-40)% to Cold Resistance\n"
        ))
        .unwrap()
    }

    #[test]
    fn an_anoint_is_the_three_emotions_it_took() {
        // As poe2db.tw lists them.
        assert_eq!(anoint(&amulet("Beef")), ["Concentrated Liquid Fear", "Liquid Disgust", "Concentrated Liquid Fear"]);
        assert_eq!(anoint(&amulet("Hail")), ["Liquid Disgust", "Concentrated Liquid Fear", "Diluted Liquid Greed"]);
        assert_eq!(anoint(&amulet("Something New")), [""; 0]);
        // The beginning of another one's name is not that one.
        assert_eq!(anoint(&amulet("Bee")), [""; 0]);
    }

    #[test]
    fn every_recipe_has_three_known_emotions() {
        let mut n = 0;
        for line in include_str!("../data/anoints.txt").lines() {
            let (name, code) = line.split_once('\t').unwrap();
            assert!(!name.is_empty() && code.len() == 3 && code.bytes().all(|b| (b'a'..=b'm').contains(&b)), "{line}");
            n += 1;
        }
        assert!(n > 900);
    }

    #[test]
    fn parts_are_counted_and_summed() {
        let mut p = parts(["A", "B", "A"].map(str::to_owned));
        assert_eq!(p.iter().map(|p| (p.name.as_str(), p.count)).collect::<Vec<_>>(), [("A", 2), ("B", 1)]);
        assert_eq!(total(&p), None);
        p[0].ex = Some(3.0);
        assert_eq!(total(&p), Some((6.0, false)));
        p[1].ex = Some(1.0);
        assert_eq!(total(&p), Some((7.0, true)));
    }

    #[test]
    fn stacks_and_pages() {
        let orb = sigil_item::parse("Item Class: Stackable Currency\nRarity: Currency\nGemcutter's Prism\n--------\nStack Size: 1,234/5,000\n").unwrap();
        assert_eq!(full_stack(&orb), Some(5000));
        let [wiki, db] = pages(&orb).unwrap();
        assert_eq!((wiki.1.as_str(), db.1.as_str()), ("https://www.poe2wiki.net/wiki/Gemcutter%27s_Prism", "https://poe2db.tw/us/Gemcutters_Prism"));
        let magic = sigil_item::parse("Item Class: Rings\nRarity: Magic\nSturdy Sapphire Ring of the Whale\n--------\nItem Level: 40\n").unwrap();
        assert!(pages(&magic).is_none());
    }
}
