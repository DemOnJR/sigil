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
}

impl Query {
    /// Cache key: the same item gives the same key.
    pub fn key(&self) -> String {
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
                .map(|(id, v)| json!({ "id": id, "value": { "min": (v * (1.0 - sigil_trade::BROAD)).floor() } }))
                .collect();
            query["stats"] = json!([{ "type": "and", "filters": filters }]);
        }
        json!({ "query": query, "sort": { "price": "asc" } })
    }
}

/// Is the title (OCR'd header lines) one of a tablet or a waystone? Cheap check before
/// reading the whole tooltip.
pub fn is_map_item(header: &[String]) -> bool {
    let t = header.join(" ").to_uppercase();
    t.contains("TABLET") || t.contains("WAYSTONE")
}

/// Build the search from all OCR'd lines of the tooltip (title included). `None` if it is not
/// a tablet or waystone Sigil knows.
pub fn parse(lines: &[String]) -> Option<Query> {
    let k = known();
    let upper: Vec<String> = lines.iter().map(|l| l.to_uppercase()).collect();
    let all = upper.join(" ");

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
    Some(Query { kind, filters })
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
        assert_eq!(q.filters, vec![("explicit.stat_57434274".to_owned(), 15.0)]);
        assert_eq!(q.body(sigil_trade::TradeStatus::Securable)["query"]["stats"][0]["filters"][0]["value"]["min"], 13.0);
    }

    #[test]
    fn tolerates_ocr_noise() {
        let q = parse(&lines(&["BREACH TABLET", "15% increased Experlence gain in Map"])).unwrap();
        assert_eq!(q.filters.len(), 1);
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
}
