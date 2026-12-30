//! How much one search may ask for.
//!
//! The trade site gives every search a complexity and turns down one that has too much of it
//! ("Query is too complex. Please reduce the amount of filters used"). Such a search still
//! counts towards the limits, and too many of them shut a player out for ten minutes.
//! Someone who is not logged in may ask for little since 30 December 2026, and Sigil never
//! logs in: a search is made to fit before it is sent.

use std::sync::atomic::{AtomicU8, AtomicU32, Ordering};

use serde_json::Value;

/// The complexity the site still takes from someone not logged in.
const MOST: u32 = 100;
/// What the site's own number for the last search was, in percent of [`complexity`]: when it
/// counts differently from today, searches grow or shrink with it.
static COUNTED: AtomicU32 = AtomicU32::new(100);
/// How often a search made to fit may be turned down and made anew before Sigil is started
/// again.
static LOWERED: AtomicU8 = AtomicU8::new(0);
const LOWER_AT_MOST: u8 = 2;

fn groups(query: &Value) -> &[Value] {
    query["query"]["stats"].as_array().map_or(&[], Vec::as_slice)
}

fn filters(group: &Value) -> usize {
    group["filters"].as_array().map_or(0, Vec::len)
}

/// A search's complexity as the site counts it (measured on 30 December 2026, when it told
/// the number with every answer): every filter is 5, and so is each group of them.
fn complexity(query: &Value) -> u32 {
    let stats: usize = groups(query).iter().map(|g| if g["type"] == "and" { 1 } else { 2 } + filters(g)).sum();
    let query = &query["query"];
    let named = ["name", "type"].iter().filter(|key| query.get(**key).is_some()).count();
    let kinds = query["filters"].as_object().into_iter().flat_map(|kinds| kinds.values());
    let others: usize = kinds.map(|k| 1 + k["filters"].as_object().map_or(0, |f| f.len())).sum();
    5 * (3 + named + others + if stats > 0 { 1 + stats } else { 0 }) as u32
}

fn fits_at(query: &Value, counted: u32) -> bool {
    complexity(query) * counted <= MOST * 100
}

/// Whether the trade site takes a search.
pub fn fits(query: &Value) -> bool {
    fits_at(query, COUNTED.load(Ordering::Relaxed))
}

/// Leave out what says the least until the trade site takes the search. First a stat it lists
/// twice under one text ("any one of these two") is asked for as the first of them, which
/// nearly every item has. Then mirrored and sanctified items may be among the listings: few
/// are. Then modifiers go: groups, and the last of those every listing must have
/// ([`crate::by_worth`] puts the most telling ones first). The stats left out are returned.
pub fn fit(query: &mut Value) -> Vec<String> {
    fit_at(query, COUNTED.load(Ordering::Relaxed))
}

fn fit_at(query: &mut Value, counted: u32) -> Vec<String> {
    let mut out = Vec::new();
    if !fits_at(query, counted) {
        plain_twins(query);
    }
    for state in ["mirrored", "sanctified"] {
        if !fits_at(query, counted)
            && let Some(misc) = query["query"]["filters"]["misc_filters"]["filters"].as_object_mut()
            && misc.get(state).is_some_and(|s| s["option"] == "false")
        {
            misc.remove(state);
        }
    }
    while !fits_at(query, counted) {
        let Some(id) = give_up(query) else { break };
        out.push(id);
    }
    out
}

/// Ask for the first of each group of stats that are one and the same modifier.
fn plain_twins(query: &mut Value) {
    let Some(groups) = query["query"]["stats"].as_array_mut() else { return };
    let twins = |g: &Value| {
        let of = g["filters"].as_array().filter(|f| f.len() > 1)?;
        (g["type"] == "count" && g["value"]["min"] == 1 && of.iter().all(|f| f["value"] == of[0]["value"])).then(|| of[0].clone())
    };
    let first: Vec<Value> = groups.iter().filter_map(twins).collect();
    if !first.is_empty() {
        groups.retain(|g| twins(g).is_none());
        crate::and_filters(query).splice(0..0, first);
    }
}

/// Leave out the one modifier that says the least. `None` when only one is left.
pub fn give_up(query: &mut Value) -> Option<String> {
    if groups(query).iter().map(|g| if g["type"] == "and" { filters(g) } else { 1 }).sum::<usize>() < 2 {
        return None;
    }
    let groups = query["query"]["stats"].as_array_mut()?;
    let id = |f: &Value| f["id"].as_str().unwrap_or_default().to_owned();
    if let Some(at) = groups.iter().rposition(|g| g["type"] != "and") {
        return groups.remove(at)["filters"].get(0).map(id);
    }
    let group = groups.iter_mut().rfind(|g| filters(g) > 0)?;
    group["filters"].as_array_mut()?.pop().as_ref().map(id)
}

/// The site's own number for a search it took.
pub(crate) fn learn(query: &Value, counted: u32) {
    if counted > 0 {
        COUNTED.store((counted * 100).div_ceil(complexity(query)), Ordering::Relaxed);
    }
}

/// The trade site turned this search down as too complex: ask for less from now on. `false`
/// when that was tried often enough.
pub(crate) fn lower(query: &Value) -> bool {
    if LOWERED.fetch_add(1, Ordering::Relaxed) >= LOWER_AT_MOST {
        return false;
    }
    // A good step at once, for another one turned down costs more than a modifier left out:
    // the number that comes with the next answer puts it right.
    let step = COUNTED.load(Ordering::Relaxed) + 25;
    COUNTED.fetch_max(too_much(query).max(step), Ordering::Relaxed);
    true
}

/// What the site must count at least for this search not to fit.
fn too_much(query: &Value) -> u32 {
    MOST * 100 / complexity(query) + 1
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The corrupted armour of the first report, with these modifiers.
    fn search(musts: &[&str], group: &[&str]) -> Value {
        let list = |ids: &[&str]| ids.iter().map(|id| json!({ "id": id })).collect::<Vec<_>>();
        let mut stats = vec![json!({ "type": "and", "filters": list(musts) })];
        if !group.is_empty() {
            stats.push(json!({ "type": "count", "value": { "min": 1 }, "filters": list(group) }));
        }
        json!({ "query": { "stats": stats, "filters": {
            "trade_filters": { "filters": { "collapse": 1 } },
            "misc_filters": { "filters": { "corrupted": { "option": "true" }, "twice_corrupted": { "option": "false" } } },
            "type_filters": { "filters": { "rarity": 1, "category": 1 } },
            "equipment_filters": { "filters": { "ar": 1, "es": 1 } },
        } } })
    }

    #[test]
    fn complexity_is_what_the_site_says() {
        let of = |stats: Value, filters: Value| complexity(&json!({ "query": { "stats": stats, "filters": filters } }));
        let collapse = json!({ "trade_filters": { "filters": { "collapse": 1 } } });
        let group = |kind: &str, n: usize| json!({ "type": kind, "filters": vec![json!({ "id": "a" }); n] });
        assert_eq!(of(json!([]), collapse.clone()), 25);
        assert_eq!(of(json!([group("and", 1)]), collapse.clone()), 40);
        assert_eq!(of(json!([group("and", 4)]), collapse.clone()), 55);
        assert_eq!(of(json!([group("count", 2)]), collapse.clone()), 50);
        assert_eq!(of(json!([group("count", 3)]), collapse.clone()), 55);
        assert_eq!(complexity(&json!({ "query": { "type": "Corvus Mantle", "filters": collapse } })), 30);
        assert_eq!(complexity(&search(&["a", "b", "c", "d"], &[])), 100);
        // Taken and turned down, without a number.
        assert!(fits_at(&search(&[], &["a", "b"]), 100) && !fits_at(&search(&[], &["a", "b", "c"]), 100));
        assert!(!fits_at(&search(&["a", "b", "c", "d", "e"], &[]), 100));
    }

    #[test]
    fn a_search_is_made_to_fit() {
        let four = search(&["life", "spirit", "armour", "resistance"], &[]);
        assert!(fit_at(&mut four.clone(), 100).is_empty());
        let mut many = search(&["life", "armour", "resistance", "x", "y"], &["spirit", "spirit2"]);
        assert_eq!(fit_at(&mut many, 100), ["y", "x"]);
        assert_eq!(many, search(&["spirit", "life", "armour", "resistance"], &[]));
        // Two different modifiers are no twins.
        let mut group = search(&["life", "spirit", "armour", "resistance"], &["a", "b"]);
        group["query"]["stats"][1]["filters"][0]["value"] = json!({ "min": 5 });
        assert_eq!(fit_at(&mut group, 100), ["a"]);
        assert_eq!(group, four);
        // "Not mirrored" makes room for a modifier.
        let mut state = four.clone();
        state["query"]["filters"]["misc_filters"]["filters"]["mirrored"] = json!({ "option": "false" });
        assert!(fit_at(&mut state, 100).is_empty());
        assert_eq!(state, four);
        // Something is always asked for.
        assert_eq!(give_up(&mut search(&["life"], &[])), None);
        assert_eq!(fit_at(&mut json!({ "query": { "type": "Waystone" } }), 100), [""; 0]);
    }

    #[test]
    fn it_follows_the_site_when_that_counts_differently() {
        let mut all = search(&["life", "spirit", "armour", "resistance"], &["a", "b", "c"]);
        assert!(fit_at(&mut all, 40).is_empty(), "as before that day");
        let mut less = search(&["life", "spirit", "armour", "resistance"], &[]);
        let counted = too_much(&less);
        assert_eq!(fit_at(&mut less, counted), ["resistance"]);
    }
}
