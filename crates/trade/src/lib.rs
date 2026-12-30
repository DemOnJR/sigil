//! Trade search client for items that cannot be priced by name (rares, magic items, ...).
//!
//! Design rules (see the website's "Playing by the rules" section):
//! * Every search is started by the player pressing a hotkey. Nothing polls in the background.
//! * Requests go from the player's own IP, never through the Sigil server, so each player
//!   gets their own rate-limit budget and GGG sees ordinary, individual usage.
//! * Every request goes through [`ratelimit::Limiter`], which waits *before* a limit would
//!   be exceeded and obeys `Retry-After`.
//! * No login, no `POESESSID` cookie.
//!
//! These endpoints belong to the official trade website. They are not part of GGG's
//! documented developer API, so this crate is isolated and can be disabled in settings.

mod choose;
pub mod ratelimit;
pub mod reach;

pub use choose::*;

use std::collections::HashMap;
use std::time::{Duration, Instant};

use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use ratelimit::{Budget, Limiter};
use serde::Deserialize;
use serde_json::{Value, json};
use sigil_item::{Item, Mod, ModKind, Rarity};
use tokio::sync::Mutex;

pub const TRADE_ORIGIN: &str = "https://www.pathofexile.com";
/// The trade site returns at most 10 listings per fetch request.
const FETCH_CHUNK: usize = 10;

#[derive(Debug, thiserror::Error)]
pub enum TradeError {
    /// Said plainly: the address that failed is no use to the player.
    #[error("the trade site did not answer. Press Search to try again")]
    Http(#[from] reqwest::Error),
    /// Turned down for asking too much at once. `again`: what fits was lowered, so the same
    /// search made anew ([`reach::fit`]) asks for less.
    #[error("this is too much for the trade site to look for at once. Untick a modifier and press Search")]
    TooComplex { again: bool },
    #[error("trade site error {code}: {message}")]
    Api { code: i64, message: String },
    /// The site itself failed (502-504 is asked once more first, when the limits allow it soon).
    #[error("the trade site is having trouble ({0}). Press Search to try again")]
    Down(u16),
    #[error("rate limited, retry in {0:?}")]
    RateLimited(Duration),
}

/// Maps mod templates (`+# to maximum Life`) to trade stat ids (`explicit.stat_3299347043`).
#[derive(Debug, Default, Clone)]
pub struct StatIndex {
    by_kind_and_text: HashMap<(String, String), String>,
    /// The "(Local)" stat of a text: the one a weapon's or an armour piece's own mods use
    /// (`# to Armour (Local)` on a body armour, `# to Armour` on a belt).
    local: HashMap<(String, String), String>,
    /// Every stat the trade site lists for a text, whatever label it ends with: the two
    /// `# to Spirit`, `# to Armour` and `# to Armour (Local)`, `#% increased Duration (Charm)`
    /// and `(Flask)`. A mod's own text does not say which one it is, so a search asks for
    /// any of them.
    variants: HashMap<(String, String), Vec<String>>,
    /// The texts of `by_kind_and_text` by group, each after its [`loose`] form: what a line
    /// read off the screen is compared with, made once rather than on every look.
    words: HashMap<String, Vec<(Box<str>, Box<str>)>>,
}

impl StatIndex {
    /// Build from the body of `GET /api/trade2/data/stats`.
    pub fn from_json(body: &str) -> Result<Self, serde_json::Error> {
        #[derive(Deserialize)]
        struct Root { result: Vec<Group> }
        #[derive(Deserialize)]
        struct Group { entries: Vec<Entry> }
        #[derive(Deserialize)]
        struct Entry { id: String, text: String }

        let root: Root = serde_json::from_str(body)?;
        let mut by_kind_and_text: HashMap<(String, String), String> = HashMap::new();
        let (mut local, mut variants) = (HashMap::new(), HashMap::<(String, String), Vec<String>>::new());
        for entry in root.result.into_iter().flat_map(|g| g.entries) {
            let Some((group, _)) = entry.id.split_once('.') else { continue };
            let text = normalize(&entry.text);
            if let Some(plain) = text.strip_suffix(" (local)") {
                local.entry((group.to_owned(), plain.to_owned())).or_insert_with(|| entry.id.clone());
            }
            let all = variants.entry((group.to_owned(), unlabelled(&text).to_owned())).or_default();
            if !all.contains(&entry.id) {
                all.push(entry.id.clone());
            }
            by_kind_and_text.entry((group.to_owned(), text)).or_insert(entry.id);
        }
        let mut words = HashMap::<String, Vec<(Box<str>, Box<str>)>>::new();
        for (group, text) in by_kind_and_text.keys() {
            words.entry(group.clone()).or_default().push((loose(text).into(), text.as_str().into()));
        }
        Ok(Self { by_kind_and_text, local, variants, words })
    }

    /// Where the trade site keeps a modifier of `item`; `None` when it lists none like it.
    ///
    /// A crafted, fractured or desecrated modifier is listed as one of those and among the
    /// explicit ones. The explicit stat is the one to ask for: it finds the modifier however
    /// an item got it, and adds up two of them.
    pub fn find(&self, item: &Item, m: &Mod) -> Option<Found<'_>> {
        let any = matches!(m.kind, ModKind::Crafted | ModKind::Fractured | ModKind::Desecrated).then_some("explicit");
        let groups = || any.into_iter().chain([group_of(m.kind)]);
        let text = match normalize(&m.template()) {
            // Of a flask or a charm.
            text if text == "#% increased charges" => "#% increased maximum charges".to_owned(),
            text => text,
        };
        groups()
            .find_map(|group| {
                let ids = self.listed(item, group, &text);
                (!ids.is_empty()).then(|| Found { ids, turned: false, value: m.average(), range: average_range(&m.ranges) })
            })
            .or_else(|| groups().find_map(|group| self.alike(item, group, m)))
    }

    /// The stat of a modifier `item` could still get, by its template
    /// (`#% increased Movement Speed`).
    pub fn likeliest(&self, item: &Item, template: &str) -> Option<&str> {
        let wanted = Mod { text: template.to_owned(), ..Mod::default() };
        self.find(item, &wanted).filter(|found| !found.turned)?.ids.first().copied()
    }

    /// Every stat the trade site lists for a text, the likeliest on `item` first: the
    /// "(Local)" one on a weapon or an armour piece, whose own mods are the local ones. More
    /// than one where it lists the text several times; a search then asks for any of them.
    fn listed(&self, item: &Item, group: &str, text: &str) -> Vec<&str> {
        let key = (group.to_owned(), text.to_owned());
        let Some(all) = self.variants.get(&key) else {
            return self.by_kind_and_text.get(&key).map(String::as_str).into_iter().collect();
        };
        let local = self.local.get(&key);
        let first = match self.by_kind_and_text.get(&key) {
            _ if local.is_some() && has_local_stats(item) => local,
            Some(plain) => Some(plain),
            // Listed with labels only (`(Charm)` and `(Flask)`): the first of them.
            None => all.iter().find(|id| Some(*id) != local).or(all.first()),
        };
        first.into_iter().chain(all.iter().filter(|id| Some(*id) != first)).map(String::as_str).collect()
    }

    /// [`StatIndex::find`] for a modifier the trade site words another way: in the singular,
    /// with a number of its own in it, or counted the other way round.
    fn alike(&self, item: &Item, group: &str, m: &Mod) -> Option<Found<'_>> {
        let text = m.text.to_lowercase();
        let mine: Vec<&str> = words(&text).collect();
        let (text, fit) = self
            .words
            .get(group)?
            .iter()
            .filter_map(|(_, text)| Some(unlabelled(text)).and_then(|text| Some((text, fit(&mine, text)?))))
            .min_by_key(|(text, fit)| (fit.turned, *text))?;
        let n = fit.places.len() as f64;
        let ranges: Option<Vec<(f64, f64)>> = fit.places.iter().map(|(_, at)| m.ranges.get((*at)?).copied()).collect();
        Some(Found {
            ids: self.listed(item, group, text),
            turned: fit.turned,
            value: (n > 0.0).then(|| fit.places.iter().map(|(v, _)| v).sum::<f64>() / n),
            range: average_range(&ranges.unwrap_or_default()),
        })
    }

    pub fn len(&self) -> usize {
        self.by_kind_and_text.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by_kind_and_text.is_empty()
    }

    /// The stat of a text, whatever item it is on.
    pub fn lookup(&self, kind: ModKind, template: &str) -> Option<&str> {
        let key = (group_of(kind).to_owned(), normalize(template));
        self.by_kind_and_text.get(&key).or_else(|| self.variants.get(&key).and_then(|v| v.first())).map(String::as_str)
    }
}

impl StatIndex {
    /// The known mod text of a group closest to text read off the screen, as the index
    /// keeps it (`# to maximum life`): the same text, or one within a few misread letters.
    /// Numbers and punctuation are not compared, only the words and where the numbers go.
    pub fn closest(&self, group: &str, template: &str) -> Option<&str> {
        let want = loose(template);
        if want.len() < 6 {
            return None;
        }
        let known = self.words.get(group)?;
        // The very words of a known text, as most lines read: nothing can be closer.
        if let Some((_, text)) = known.iter().find(|(have, _)| **have == *want) {
            return Some(&**text);
        }
        let mut best: Option<(&str, f32)> = None;
        for (have, text) in known {
            if have.len().abs_diff(want.len()) > 3 || opposed(have, &want) {
                continue;
            }
            let s = similarity(&want, have);
            if s >= 0.9 && best.is_none_or(|(_, b)| s > b) {
                best = Some((&**text, s));
            }
        }
        best.map(|(t, _)| t)
    }
}

impl StatIndex {
    /// Like [`StatIndex::closest`], comparing the words only: for a line whose numbers
    /// were not read.
    pub fn closest_words(&self, group: &str, words: &str) -> Option<&str> {
        // A loose text without its numbers' places.
        let bare = |t: &str| t.replace('#', " ").split_whitespace().collect::<Vec<_>>().join(" ");
        let want = bare(&loose(words));
        if want.len() < 8 {
            return None;
        }
        self.words
            .get(group)?
            .iter()
            .find(|(have, _)| {
                let have = bare(have);
                have.len().abs_diff(want.len()) <= 2 && similarity(&want, &have) >= 0.92
            })
            .map(|(_, text)| &**text)
    }
}

/// Where the trade site keeps a modifier: [`StatIndex::find`].
#[derive(Debug, Clone, PartialEq)]
pub struct Found<'a> {
    /// Every stat it may be, the likeliest first.
    pub ids: Vec<&'a str>,
    /// The site counts it the other way round: an item with "20% reduced Attribute
    /// Requirements" is at -20 of its `#% increased Attribute Requirements`.
    pub turned: bool,
    /// The number the site compares a bound with, as the item has it (not turned).
    pub value: Option<f64>,
    /// What that number would be with the lowest rolls and with the highest.
    pub range: Option<(f64, f64)>,
}

/// How a modifier's words go with those of a stat.
#[derive(Default)]
struct Fit {
    turned: bool,
    /// The number at each `#` of the stat, and which one of the modifier's it is.
    places: Vec<(f64, Option<usize>)>,
}

const OPPOSITES: [(&str, &str); 3] = [("increased", "reduced"), ("more", "less"), ("faster", "slower")];

/// The word that says the opposite of a direction ("increased" for "reduced").
fn opposite(word: &str) -> Option<&'static str> {
    OPPOSITES.iter().find_map(|(a, b)| if word.eq_ignore_ascii_case(a) { Some(*b) } else { word.eq_ignore_ascii_case(b).then_some(*a) })
}

/// The same text counted the other way round (`#% reduced X` → `#% increased X`); `None` for
/// one that has no direction, or several.
pub fn turned(text: &str) -> Option<String> {
    let mut parts = text.split(' ').filter(|w| opposite(w).is_some());
    let word = parts.next().filter(|_| parts.next().is_none())?;
    Some(text.replacen(word, opposite(word)?, 1))
}

/// Whether two [`loose`] texts say opposite things: a few letters apart, and no misreading.
fn opposed(a: &str, b: &str) -> bool {
    a.split(' ').zip(b.split(' ')).any(|(a, b)| opposite(a) == Some(b))
}

/// The words of a lower-case text one after another: a number, a `%` and the minus sign of a
/// number are each one, other signs are none.
fn words(text: &str) -> impl Iterator<Item = &str> {
    let mut rest = text;
    std::iter::from_fn(move || {
        loop {
            let c = rest.chars().next()?;
            let end = |more: fn(char) -> bool| rest.find(|c| !more(c)).unwrap_or(rest.len());
            let len = match c {
                '0'..='9' => end(|c| c.is_ascii_digit() || c == '.'),
                c if c.is_alphabetic() => end(|c| c.is_alphabetic() || c == '\''),
                c => c.len_utf8(),
            };
            let (word, after) = rest.split_at(len);
            rest = after;
            let sign = c == '-' && after.starts_with(|c: char| c.is_ascii_digit() || c == '#');
            if c.is_alphanumeric() || matches!(c, '#' | '%') || sign {
                return Some(word.trim_end_matches('.'));
            }
        }
    })
}

/// Compare a modifier's [`words`] with a stat's text.
fn fit(mine: &[&str], stat: &str) -> Option<Fit> {
    // "2 additional Projectiles" is listed as "# additional Projectile".
    let same = |a: &str, b: &str| {
        let (short, long) = if a.len() < b.len() { (a, b) } else { (b, a) };
        matches!(long.strip_prefix(short), Some("" | "s" | "es"))
    };
    let mut fit = Fit::default();
    let mut mine = mine.iter().copied().peekable();
    let mut numbers = 0;
    for theirs in words(stat) {
        let mut word = mine.next()?;
        // "-10% to Cold Resistance" is listed as "#% to Cold Resistance".
        if word == "-" && theirs != "-" {
            fit.turned = true;
            word = mine.next()?;
        }
        let additional = mine.peek() == Some(&"additional");
        let number = word.parse::<f64>().ok().filter(|_| word.starts_with(|c: char| c.is_ascii_digit()));
        match (number, theirs) {
            (Some(n), "#") => fit.places.push((n, Some(numbers))),
            // "Loads 2 additional bolts" is listed as "Loads an additional bolt"...
            (Some(_), "a" | "an") if additional => {}
            // ... and "fire an additional Arrow" as "fire # additional Arrows".
            (None, "#") if additional && matches!(word, "a" | "an") => fit.places.push((1.0, None)),
            // A number of the stat's own: "per 10 Intelligence".
            (Some(n), _) if theirs.parse() == Ok(n) => {}
            (None, _) if same(word, theirs) => {}
            (None, _) if opposite(word) == Some(theirs) => fit.turned = true,
            _ => return None,
        }
        numbers += usize::from(number.is_some());
    }
    // What is counted the other way round has to be one number.
    (mine.next().is_none() && (!fit.turned || fit.places.len() == 1)).then_some(fit)
}

/// Lower-case letters, each number one `#`, anything else one space.
fn loose(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut prev_num = false;
    for c in text.chars() {
        let num = c.is_ascii_digit() || c == '#' || (prev_num && c == '.');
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

/// The trade site writes `# to maximum Life` where the item says `+32 to maximum Life`.
fn group_of(kind: ModKind) -> &'static str {
    match kind {
        ModKind::Explicit => "explicit",
        ModKind::Implicit => "implicit",
        ModKind::Rune => "rune",
        ModKind::Enchant => "enchant",
        ModKind::Crafted => "crafted",
        ModKind::Fractured => "fractured",
        ModKind::Desecrated => "desecrated",
        ModKind::Pseudo => "pseudo",
        ModKind::Skill => "skill",
        ModKind::Sanctum => "sanctum",
    }
}

/// A stat's text without the label the trade site ends some with (`(local)`, `(jewel)`,
/// `(gold piles)`): words in brackets with no number among them.
fn unlabelled(text: &str) -> &str {
    let Some(open) = text.rfind(" (") else { return text };
    let label = &text[open + 2..];
    match label.strip_suffix(')') {
        Some(inner) if !inner.is_empty() && inner.chars().all(|c| c.is_ascii_alphabetic() || c == ' ') => &text[..open],
        _ => text,
    }
}

/// A weapon or an armour piece: it shows the damage or the defences its own mods change.
fn has_local_stats(item: &Item) -> bool {
    item.physical_damage.is_some()
        || !item.elemental_damage.is_empty()
        || item.chaos_damage.is_some()
        || item.attacks_per_second.is_some()
        || item.properties.iter().any(|p| ["Armour:", "Evasion Rating:", "Energy Shield:"].iter().any(|d| p.starts_with(d)))
}

fn normalize(template: &str) -> String {
    template.replace("+#", "#").to_ascii_lowercase()
}

/// Which listings a search returns: the trade site's "status" option. The ids are the
/// trade API's own (`/api/trade2/data/filters`, `status_filters`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TradeStatus {
    /// Instant Buyout and In Person.
    Available,
    /// Instant Buyout only (the default).
    #[default]
    Securable,
    /// In Person, seller online in the league.
    OnlineLeague,
    /// In Person, seller online.
    Online,
    Any,
}

impl TradeStatus {
    pub const ALL: [TradeStatus; 5] =
        [TradeStatus::Available, TradeStatus::Securable, TradeStatus::OnlineLeague, TradeStatus::Online, TradeStatus::Any];

    /// The value of `query.status.option`.
    pub fn id(self) -> &'static str {
        match self {
            TradeStatus::Available => "available",
            TradeStatus::Securable => "securable",
            TradeStatus::OnlineLeague => "onlineleague",
            TradeStatus::Online => "online",
            TradeStatus::Any => "any",
        }
    }

    /// The trade site's own wording.
    pub fn label(self) -> &'static str {
        match self {
            TradeStatus::Available => "Instant Buyout and In Person",
            TradeStatus::Securable => "Instant Buyout",
            TradeStatus::OnlineLeague => "In Person (Online in League)",
            TradeStatus::Online => "In Person (Online)",
            TradeStatus::Any => "Any",
        }
    }
}

/// The default tolerance (−10%): a filter's min is the rolled value lowered by this much.
pub const BROAD: f64 = 0.1;

/// One mod used as a search filter: an index into `item.mods` and optional bounds
/// (`None` = no minimum / no maximum: the mod only has to be present).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ModFilter {
    pub index: usize,
    pub min: Option<f64>,
    pub max: Option<f64>,
}

/// Ask a search for a minimum of one of the item's properties.
pub fn require(query: &mut Value, group: &str, key: &str, min: f64) {
    if group != "stat" {
        // A trial is of one area level, not "at least" one: a higher one is another trial.
        query["query"]["filters"][group]["filters"][key] = if key == "area_level" { json!({ "min": min, "max": min }) } else { json!({ "min": min }) };
        return;
    }
    and_filters(query).push(json!({ "id": key, "value": { "min": min } }));
}

/// The filters of a search's stat group of type "and", which is added when there is none: a
/// filter every listing has to match must not join an "any one of" group.
pub fn and_filters(query: &mut Value) -> &mut Vec<Value> {
    let stats = &mut query["query"]["stats"];
    if !stats.is_array() {
        *stats = json!([]);
    }
    let groups = stats.as_array_mut().expect("an array of groups");
    let at = match groups.iter().position(|g| g["type"] == "and" && g["filters"].is_array()) {
        Some(at) => at,
        None => {
            groups.push(json!({ "type": "and", "filters": [] }));
            groups.len() - 1
        }
    };
    groups[at]["filters"].as_array_mut().expect("an array of filters")
}

/// How long ago a listing may have been made, as the trade site names it.
pub const LISTED: [(&str, &str); 6] =
    [("", "Any time"), ("3hours", "3 hours"), ("12hours", "12 hours"), ("1day", "1 day"), ("3days", "3 days"), ("1week", "1 week")];

/// The currency a listing may be priced in, as the trade site names it.
pub const PRICED: [(&str, &str); 5] =
    [("", "Any currency"), ("exalted", "Exalted"), ("divine", "Divine"), ("exalted_divine", "Exalted or Divine"), ("chaos", "Chaos")];

/// Ask a search for listings priced in a currency (an id of [`PRICED`]; empty for any).
pub fn priced_in(query: &mut Value, id: &str) {
    if !id.is_empty() {
        query["query"]["filters"]["trade_filters"]["filters"]["price"] = json!({ "option": id });
    }
}

/// Ask a search for listings made within a time (an id of [`LISTED`]; empty for any).
pub fn listed_within(query: &mut Value, id: &str) {
    if !id.is_empty() {
        query["query"]["filters"]["trade_filters"]["filters"]["indexed"] = json!({ "option": id });
    }
}

/// Build the trade search body for an item. Each filter whose stat is known becomes a stat
/// filter with its `min`/`max` (whichever is set); unknown mods are skipped (and reported by
/// the UI). Uniques are searched by name, plus any chosen mods (to find better rolls). Of
/// several listings of one seller only the cheapest counts.
pub fn build_query(item: &Item, stats: &StatIndex, chosen: &[ModFilter], status: TradeStatus) -> Value {
    let mut query = json!({ "status": { "option": status.id() } });
    match (item.rarity, &item.name) {
        (Some(Rarity::Unique), Some(name)) => {
            query["name"] = json!(name);
            query["type"] = json!(item.base);
        }
        // A magic item's name around an unknown base ("Sturdy … of the Whale") is no base
        // type: search its category instead, or the search finds nothing.
        (Some(Rarity::Magic), _) if !item.magic_base_known => {}
        _ => query["type"] = json!(item.base),
    }
    // A stat with twins under the same text is asked for as "any one of them".
    let mut either: Vec<Value> = Vec::new();
    let filters: Vec<Value> = chosen
        .iter()
        .filter_map(|f| {
            let Found { ids, turned, .. } = stats.find(item, item.mods.get(f.index)?)?;
            let mut filter = json!({ "id": *ids.first()? });
            let mut value = serde_json::Map::new();
            // At least 20 less is at most -20 more.
            let turn = |v: Option<f64>| v.map(|v| 0.0 - v);
            let (min, max) = if turned { (turn(f.max), turn(f.min)) } else { (f.min, f.max) };
            if let Some(min) = min {
                value.insert("min".into(), json!(min));
            }
            if let Some(max) = max {
                value.insert("max".into(), json!(max));
            }
            if !value.is_empty() {
                filter["value"] = Value::Object(value);
            }
            let twins = &ids[1..];
            if twins.is_empty() {
                return Some(filter);
            }
            let mut any = vec![filter.clone()];
            any.extend(twins.iter().map(|t| {
                let mut twin = filter.clone();
                twin["id"] = json!(t);
                twin
            }));
            either.push(json!({ "type": "count", "value": { "min": 1 }, "filters": any }));
            None
        })
        .collect();
    let mut groups = Vec::new();
    if !filters.is_empty() {
        groups.push(json!({ "type": "and", "filters": filters }));
    }
    groups.extend(either);
    if !groups.is_empty() {
        query["stats"] = Value::Array(groups);
    }
    query["filters"] = json!({ "trade_filters": { "filters": { "collapse": { "option": "true" } } } });
    let mut ask = |group: &str, key: &str, option: &str| query["filters"][group]["filters"][key] = json!({ "option": option });
    let equipment = matches!(item.rarity, Some(Rarity::Normal | Rarity::Magic | Rarity::Rare | Rarity::Unique));
    if asks_corruption(item) {
        ask("misc_filters", "corrupted", yes(item.corrupted));
        if item.corrupted && equipment {
            ask("misc_filters", "twice_corrupted", yes(item.twice_corrupted));
        }
    }
    // A mirrored or a sanctified item can no longer be improved, so it goes for less. One of
    // those itself is worth what any like it is.
    if equipment && !item.mirrored && !item.sanctified {
        ask("misc_filters", "mirrored", "false");
        if !item.corrupted {
            ask("misc_filters", "sanctified", "false");
        }
    }
    // An unidentified item sells as one (its mods are a gamble), and it copies no name: an
    // unidentified unique is only its base type, so the rarity has to be asked for.
    if item.unidentified {
        ask("misc_filters", "identified", "false");
    }
    let rarity = match item.rarity {
        Some(Rarity::Unique) if item.unidentified => Some("unique"),
        Some(Rarity::Normal) => Some("normal"),
        // A rare jewel with the same two modifiers has two more.
        Some(Rarity::Magic) if item.class == "Jewels" || item.unidentified => Some("magic"),
        Some(Rarity::Rare) if item.unidentified => Some("rare"),
        Some(Rarity::Magic | Rarity::Rare) => Some("nonunique"),
        _ => None,
    };
    if let Some(rarity) = rarity {
        ask("type_filters", "rarity", rarity);
    }
    if query.get("type").is_none() && let Some(category) = item.trade_category() {
        query["filters"]["type_filters"]["filters"]["category"] = json!({ "option": category });
    }
    json!({ "query": query, "sort": { "price": "asc" } })
}

/// Whether a search for an item asks for corrupted ones or for the others: a map is run either
/// way, and nobody improves a sanctified item.
pub fn asks_corruption(item: &Item) -> bool {
    item.class != "Waystones" && !item.sanctified
}

/// A yes or a no as the trade site's filters take it.
fn yes(v: bool) -> &'static str {
    if v { "true" } else { "false" }
}

/// Ask a search of [`build_query`] for any base of a category ([`Opening::any_base`]).
pub fn any_base(query: &mut Value, category: &str) {
    if let Some(query) = query["query"].as_object_mut() {
        query.remove("type");
    }
    query["query"]["filters"]["type_filters"]["filters"]["category"] = json!({ "option": category });
}

/// The same search asking for all but one of its mods, whichever: for an item nothing listed
/// matches in full. `None` with fewer than `least` mods, where one fewer says too little.
pub fn all_but_one(body: &Value, least: usize) -> Option<Value> {
    let mut wider = body.clone();
    let group = wider["query"]["stats"].as_array_mut()?.iter_mut().find(|g| g["type"] == "and")?;
    let mods = group["filters"].as_array()?.len();
    if mods < least.max(2) {
        return None;
    }
    group["type"] = json!("count");
    group["value"] = json!({ "min": mods - 1 });
    Some(wider)
}

#[derive(Debug, Clone, Deserialize)]
pub struct SearchResult {
    pub id: String,
    pub total: u64,
    pub result: Vec<String>,
    /// How much the site found this search to ask for ([`reach`]).
    #[serde(default)]
    complexity: Option<u32>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Listing {
    pub amount: f64,
    pub currency: String,
    /// Account name of the seller.
    pub seller: String,
    /// When the listing was indexed, as the trade site gives it (`2026-12-16T10:20:30Z`).
    pub indexed: String,
    /// The ready-to-send trade whisper (`@Character Hi, I would like to buy your ...`),
    /// filled in the same way the trade website fills it.
    pub whisper: Option<String>,
    /// The item on sale, as the trade site describes it: to look at before buying.
    pub item: Option<Item>,
}

/// The trade site marks game terms as `[Tag]` or `[Tag|shown text]`: keep what is shown.
fn plain(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find('[') {
        out.push_str(&rest[..open]);
        let Some(close) = rest[open..].find(']') else {
            rest = &rest[open..];
            break;
        };
        let inner = &rest[open + 1..open + close];
        out.push_str(inner.rsplit('|').next().unwrap_or(inner));
        rest = &rest[open + close + 1..];
    }
    out.push_str(rest);
    out
}

/// A listed item from the trade site's own description of it (`fetch`'s `item`).
pub fn listed_item(v: &Value) -> Option<Item> {
    let text = |key: &str| v[key].as_str().map(plain).filter(|s| !s.is_empty());
    let base = text("typeLine").or_else(|| text("baseType"))?;
    let rarity = match v["rarity"].as_str().unwrap_or("") {
        "Normal" => Some(Rarity::Normal),
        "Magic" => Some(Rarity::Magic),
        "Rare" => Some(Rarity::Rare),
        "Unique" => Some(Rarity::Unique),
        _ => None,
    };
    // "Quality: +20%", "Requires: Level 65, 42 Str".
    let line = |p: &Value| {
        let name = plain(p["name"].as_str()?);
        let values: Vec<String> =
            p["values"].as_array().into_iter().flatten().filter_map(|pair| pair[0].as_str().map(plain)).collect();
        Some((name, values))
    };
    let mut properties: Vec<String> = v["properties"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(line)
        .map(|(name, values)| if values.is_empty() { name } else { format!("{name}: {}", values.join(", ")) })
        .collect();
    let class = if properties.first().is_some_and(|p| !p.contains(": ")) { properties.remove(0) } else { String::new() };
    let needs: Vec<String> =
        v["requirements"].as_array().into_iter().flatten().filter_map(line).map(|(name, values)| {
            let value = values.join(" ");
            if name == "Level" { format!("Level {value}") } else { format!("{value} {name}") }
        }).collect();
    properties.extend(v["grantedSkills"].as_array().into_iter().flatten().filter_map(line).map(|(name, values)| format!("{name}: {}", values.join(", "))));
    if !needs.is_empty() {
        properties.push(format!("Requires: {}", needs.join(", ")));
    }
    let mut mods = Vec::new();
    // Its prefixes and suffixes, headed as the game's advanced copy heads them: that is what
    // finds their tiers.
    let mut heads: Vec<String> = Vec::new();
    for (key, kind) in [
        ("enchantMods", ModKind::Enchant),
        ("runeMods", ModKind::Rune),
        ("implicitMods", ModKind::Implicit),
        ("fracturedMods", ModKind::Fractured),
        ("explicitMods", ModKind::Explicit),
        ("desecratedMods", ModKind::Desecrated),
        ("craftedMods", ModKind::Crafted),
    ] {
        for m in v[key].as_array().into_iter().flatten() {
            // A line of text, or the line with the modifiers behind it ("P2": a prefix of tier 2).
            let Some(line) = m.as_str().or_else(|| m["description"].as_str()) else { continue };
            let rolled = m["mods"][0]["tier"].as_str().unwrap_or("");
            let affix = match rolled.chars().next() {
                Some('P') => Some(sigil_item::Affix::Prefix),
                Some('S') => Some(sigil_item::Affix::Suffix),
                _ => None,
            };
            let tier = rolled.get(1..).and_then(|t| t.parse::<u8>().ok());
            let mut blocks: Vec<u16> = Vec::new();
            for part in m["mods"].as_array().into_iter().flatten() {
                let (name, tier) = (part["name"].as_str().unwrap_or(""), part["tier"].as_str().unwrap_or(""));
                let side = match tier.chars().next() {
                    Some('P') => "Prefix",
                    Some('S') => "Suffix",
                    _ => continue,
                };
                let head = format!("{{ {side} Modifier \"{name}\" (Tier: {}) }}", &tier[1..]);
                // A modifier of two lines is named at both.
                let at = heads.iter().position(|h| *h == head).unwrap_or_else(|| {
                    heads.push(head);
                    heads.len() - 1
                });
                blocks.push(at as u16 + 1);
            }
            let block = if blocks.is_empty() { 0 } else { blocks.remove(0) };
            for part in plain(line).lines() {
                let text = part.to_owned();
                mods.push(Mod { display: text.clone(), text, kind, affix, tier, block, also: blocks.clone(), ..Mod::default() });
            }
        }
    }
    // A magic item has its base inside its name.
    let (name, base) = match text("baseType").filter(|b| rarity == Some(Rarity::Magic) && *b != base) {
        Some(inner) => (Some(base), inner),
        None => (text("name"), base),
    };
    Some(Item {
        raw: heads.join("\n"),
        class,
        rarity,
        name,
        base,
        item_level: v["ilvl"].as_u64().map(|l| l as u32).filter(|l| *l > 0),
        corrupted: v["corrupted"].as_bool().unwrap_or(false),
        mirrored: v["duplicated"].as_bool().unwrap_or(false),
        sanctified: v["sanctified"].as_bool().unwrap_or(false),
        unidentified: v["identified"].as_bool() == Some(false),
        sockets: v["sockets"].as_array().map_or(0, |s| s.len() as u32),
        properties,
        mods,
        ..Item::default()
    })
}

impl Listing {
    /// Unix time of [`Listing::indexed`], for sorting by age.
    pub fn indexed_at(&self) -> Option<u64> {
        parse_rfc3339(&self.indexed)
    }
}

#[derive(Debug, Clone)]
pub struct PriceCheck {
    pub total: u64,
    pub listings: Vec<Listing>,
    /// Opens the same search on the official trade website.
    pub url: String,
    /// Search id and every result hash it returned (up to 100), for fetching more on request.
    pub query_id: String,
    pub hashes: Vec<String>,
    /// The search body, to open variants of it (e.g. one seller's listings) on the website.
    pub query: Value,
    pub league: String,
}

impl PriceCheck {
    /// Hashes of the next page of listings not fetched yet (empty when all are in).
    pub fn next_page(&self) -> &[String] {
        let from = self.listings.len().min(self.hashes.len());
        &self.hashes[from..(from + FETCH_CHUNK).min(self.hashes.len())]
    }

    /// The same search restricted to one seller, as a trade-website link (the website runs
    /// it, not Sigil). There the player can use "Travel to Hideout" with their own login.
    pub fn seller_url(&self, account: &str) -> String {
        let mut query = self.query.clone();
        query["query"]["filters"]["trade_filters"] = json!({ "filters": { "account": { "input": account } } });
        query_url(&self.league, &query)
    }
}

/// A search not run yet, as a trade-website link: the website runs it as whoever is logged in
/// there, who may ask for more at once than Sigil may ([`reach`]).
pub fn query_url(league: &str, body: &Value) -> String {
    format!("{TRADE_ORIGIN}/trade2/search/poe2/{}?q={}", encode(league), encode(&body.to_string()))
}

pub struct TradeClient {
    http: reqwest::Client,
    search_limit: Mutex<Limiter>,
    fetch_limit: Mutex<Limiter>,
    data_limit: Mutex<Limiter>,
    /// Where a search lockout is kept (the Unix second it ends), so a restart does not
    /// search straight into it.
    lock_file: Option<std::path::PathBuf>,
}

impl TradeClient {
    /// Keep search lockouts in `file` and obey one that is still running.
    pub fn with_lock_file(mut self, file: std::path::PathBuf) -> Self {
        let until = std::fs::read_to_string(&file).ok().and_then(|s| s.trim().parse::<u64>().ok()).unwrap_or(0);
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        if let Some(left) = lockout_left(until, now) {
            self.search_limit.get_mut().block_for(Instant::now(), left);
        }
        self.lock_file = Some(file);
        self
    }

    /// `user_agent` must identify the tool and a contact, as GGG asks of every tool,
    /// e.g. `Sigil/0.1.0 (contact: maintainers@example.org)`.
    pub fn new(user_agent: &str) -> Result<Self, TradeError> {
        let http = reqwest::Client::builder()
            .user_agent(user_agent)
            .timeout(Duration::from_secs(15))
            .build()?;
        Ok(Self {
            http,
            search_limit: Mutex::new(Limiter::new()),
            fetch_limit: Mutex::new(Limiter::new()),
            data_limit: Mutex::new(Limiter::new()),
            lock_file: None,
        })
    }

    pub async fn search_budget(&self) -> Option<Budget> {
        self.search_limit.lock().await.budget(Instant::now())
    }

    /// Whether a search the player did not ask for may go out (see [`Limiter::spares`]).
    pub async fn spares_search(&self, reserve: u32) -> bool {
        self.search_limit.lock().await.spares(Instant::now(), reserve)
    }

    /// `GET /api/trade2/data/stats`, raw body (cache it on disk; refresh daily).
    pub async fn stats_json(&self) -> Result<String, TradeError> {
        let resp = self.send(&self.data_limit, self.http.get(format!("{TRADE_ORIGIN}/api/trade2/data/stats"))).await?;
        Ok(resp.text().await?)
    }

    pub async fn search(&self, league: &str, body: &Value) -> Result<SearchResult, TradeError> {
        let url = format!("{TRADE_ORIGIN}/api/trade2/search/poe2/{}", encode(league));
        let resp = match self.send(&self.search_limit, self.http.post(url).json(body)).await {
            Err(TradeError::Api { message, .. }) if message.contains("too complex") => {
                return Err(TradeError::TooComplex { again: reach::lower(body) });
            }
            resp => resp?,
        };
        let found: SearchResult = resp.json().await?;
        if let Some(counted) = found.complexity {
            reach::learn(body, counted);
        }
        Ok(found)
    }

    pub async fn fetch(&self, query_id: &str, hashes: &[String]) -> Result<Vec<Listing>, TradeError> {
        #[derive(Deserialize)]
        struct Root { result: Vec<Option<Entry>> }
        #[derive(Deserialize)]
        struct Entry { listing: RawListing, item: Option<Value> }
        #[derive(Deserialize)]
        struct RawListing { indexed: String, price: Option<RawPrice>, account: Account, whisper: Option<String> }
        #[derive(Deserialize)]
        struct RawPrice { amount: f64, currency: String }
        #[derive(Deserialize)]
        struct Account { name: String }

        let mut out = Vec::new();
        for chunk in hashes.chunks(FETCH_CHUNK) {
            let url = format!("{TRADE_ORIGIN}/api/trade2/fetch/{}?query={}", chunk.join(","), encode(query_id));
            let root: Root = self.send(&self.fetch_limit, self.http.get(url)).await?.json().await?;
            out.extend(root.result.into_iter().flatten().filter_map(|e| {
                let price = e.listing.price?;
                let item_name = e.item.as_ref().map(|i| format!("{} {}", i["name"].as_str().unwrap_or(""), i["typeLine"].as_str().unwrap_or("")).trim().to_owned()).unwrap_or_default();
                let item = e.item.as_ref().and_then(listed_item);
                let whisper = e.listing.whisper.map(|w| fill_whisper(&w, &item_name, price.amount, &price.currency));
                Some(Listing {
                    amount: price.amount,
                    currency: price.currency,
                    seller: e.listing.account.name,
                    indexed: e.listing.indexed,
                    whisper,
                    item,
                })
            }));
        }
        Ok(out)
    }

    /// One user action → one search + one fetch of the cheapest 10 listings.
    pub async fn price_check(
        &self,
        league: &str,
        item: &Item,
        stats: &StatIndex,
        chosen: &[ModFilter],
        status: TradeStatus,
    ) -> Result<PriceCheck, TradeError> {
        self.price_check_query(league, &build_query(item, stats, chosen, status)).await
    }

    /// [`TradeClient::price_check`] for a search body already built.
    pub async fn price_check_query(&self, league: &str, query: &Value) -> Result<PriceCheck, TradeError> {
        let search = self.search(league, query).await?;
        let first: Vec<String> = search.result.iter().take(FETCH_CHUNK).cloned().collect();
        let listings = if first.is_empty() { Vec::new() } else { self.fetch(&search.id, &first).await? };
        Ok(PriceCheck {
            total: search.total,
            listings,
            url: trade_url(league, &search.id),
            query_id: search.id,
            hashes: search.result,
            query: query.clone(),
            league: league.to_owned(),
        })
    }

    /// One click → one fetch of the next 10 listings of an earlier search (no new search).
    pub async fn fetch_more(&self, check: &PriceCheck) -> Result<Vec<Listing>, TradeError> {
        let next = check.next_page();
        if next.is_empty() {
            return Ok(Vec::new());
        }
        self.fetch(&check.query_id, next).await
    }

    async fn send(&self, limiter: &Mutex<Limiter>, req: reqwest::RequestBuilder) -> Result<reqwest::Response, TradeError> {
        let searching = std::ptr::eq(limiter, &self.search_limit);
        // Hold the limiter for the whole request so concurrent calls queue in order.
        let mut limiter = limiter.lock().await;
        let wait = limiter.delay(Instant::now());
        if wait > Duration::from_secs(5) {
            return Err(TradeError::RateLimited(wait));
        }
        tokio::time::sleep(wait).await;
        limiter.record(Instant::now());
        // The trade site now and then answers 502-504 for a request that works a moment
        // later: such an answer is asked once more (and counted as a request of its own),
        // unless the limits would keep that waiting: the limiter is held all the while.
        let again = req.try_clone();
        let mut resp = req.send().await?;
        if matches!(resp.status().as_u16(), 502..=504) && let Some(again) = again {
            let wait = Duration::from_millis(1200).max(limiter.delay(Instant::now()));
            if wait <= Duration::from_secs(5) {
                tokio::time::sleep(wait).await;
                limiter.record(Instant::now());
                resp = again.send().await?;
            }
        }
        let now = Instant::now();
        let headers = resp.headers().clone();
        limiter.update(now, |name| headers.get(name).and_then(|v| v.to_str().ok()));
        if resp.status() == reqwest::StatusCode::TOO_MANY_REQUESTS {
            let retry = headers
                .get("retry-after")
                .and_then(|v| v.to_str().ok()?.parse().ok())
                .map_or(Duration::from_secs(60), Duration::from_secs);
            limiter.block_for(now, retry);
        }
        // A lockout, told by the status or by the headers of a good answer: remember it.
        if searching && let (Some(left), Some(file)) = (limiter.blocked_for(now), &self.lock_file) {
            let until = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs()) + left.as_secs();
            std::fs::write(file, until.to_string()).ok();
        }
        if resp.status() == reqwest::StatusCode::TOO_MANY_REQUESTS {
            return Err(TradeError::RateLimited(limiter.blocked_for(now).unwrap_or(Duration::from_secs(60))));
        }
        if !resp.status().is_success() {
            #[derive(Deserialize)]
            struct ErrRoot { error: ErrBody }
            #[derive(Deserialize)]
            struct ErrBody { code: i64, message: String }
            let status = resp.status();
            if status.is_server_error() {
                return Err(TradeError::Down(status.as_u16()));
            }
            return Err(match resp.json::<ErrRoot>().await {
                Ok(e) => TradeError::Api { code: e.error.code, message: e.error.message },
                Err(_) => TradeError::Api { code: i64::from(status.as_u16()), message: status.to_string() },
            });
        }
        Ok(resp)
    }
}

/// How long a saved lockout (the Unix second it ends) still lasts. None of the trade site's
/// lasts two hours: one further off was saved by a wrong clock.
fn lockout_left(until: u64, now: u64) -> Option<Duration> {
    (until > now && until - now <= 7200).then(|| Duration::from_secs(until - now))
}

/// Display name of a trade-site currency id (`divine` → `Divine Orb`), so its value can be
/// looked up on the Sigil price API. `None` for ids Sigil doesn't know.
pub fn currency_name(id: &str) -> Option<&'static str> {
    Some(match id {
        "exalted" => "Exalted Orb",
        "divine" => "Divine Orb",
        "chaos" => "Chaos Orb",
        "regal" => "Regal Orb",
        "annul" => "Orb of Annulment",
        "alch" => "Orb of Alchemy",
        "vaal" => "Vaal Orb",
        "aug" => "Orb of Augmentation",
        "transmute" => "Orb of Transmutation",
        "chance" => "Orb of Chance",
        "mirror" => "Mirror of Kalandra",
        "gcp" => "Gemcutter's Prism",
        "bauble" => "Glassblower's Bauble",
        "artificers" => "Artificer's Orb",
        "wisdom" => "Scroll of Wisdom",
        _ => return None,
    })
}

/// A price estimate from the cheapest listings, all in the same unit (exalted).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Estimate {
    pub value: f64,
    pub low: f64,
    pub high: f64,
    pub reliability: Reliability,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reliability {
    Low,
    Medium,
    High,
}

impl Reliability {
    pub fn label(self) -> &'static str {
        match self {
            Reliability::Low => "low reliability",
            Reliability::Medium => "medium reliability",
            Reliability::High => "high reliability",
        }
    }
}

/// Estimated value from listing prices (any order): the second-cheapest when there are at
/// least 4 listings (the cheapest is often a price-fixer or mistake), else the cheapest.
/// Range = cheapest to the median of what was fetched. Reliability grows with the number of
/// listings on the market (`total`) and shrinks with the spread of the cheapest ones.
pub fn estimate(prices: &[f64], total: u64) -> Option<Estimate> {
    estimate_inner(prices, total)
}

/// The shared-check key of a search: 32 hex digits from the league and the canonical form of
/// the search body (object keys sorted, filter lists sorted), so the same search from any
/// player gives the same key. Only the query counts, not the sort.
pub fn check_key(league: &str, body: &Value) -> String {
    use sha2::{Digest, Sha256};
    let query = body.get("query").unwrap_or(body);
    let canonical = canonical(query);
    let digest = Sha256::digest(format!("{league}\n{canonical}").as_bytes());
    digest[..16].iter().map(|b| format!("{b:02x}")).collect()
}

/// The key similar items share: the item's kind and its ticked mods, each value in a band
/// about 20% wide, so two rings with 85% and 89% total resistance and the same other mods
/// are one band. 32 hex digits; `None` with fewer than two known mods ticked (one mod says
/// too little about a price). Jewellery is banded by class (its implicit is among the mods
/// or folded into a total); everything else by base type, whose defences or damage differ.
pub fn band_key(league: &str, item: &Item, stats: &StatIndex, chosen: &[usize]) -> Option<String> {
    use sha2::{Digest, Sha256};
    let text = band_text(league, item, stats, chosen)?;
    Some(Sha256::digest(text.as_bytes())[..16].iter().map(|b| format!("{b:02x}")).collect())
}

/// What [`band_key`] hashes: the league, the item's kind, whether it is corrupted and
/// each mod's stat with its band.
pub fn band_text(league: &str, item: &Item, stats: &StatIndex, chosen: &[usize]) -> Option<String> {
    let mut mods: Vec<String> = chosen
        .iter()
        .filter_map(|i| {
            let m = item.mods.get(*i)?;
            // The stat itself, whichever way it got on the item (explicit, fractured…).
            let id = stats.find(item, m)?.ids.first()?.rsplit('.').next()?;
            let band = m.average().filter(|v| *v > 0.0).map_or(0, |v| (v.ln() / 1.2f64.ln()).floor() as i64);
            Some(format!("{id}:{band}"))
        })
        .collect();
    if mods.len() < 2 {
        return None;
    }
    mods.sort();
    let letters = || item.base.to_ascii_lowercase().chars().filter(char::is_ascii_alphabetic).collect::<String>();
    let kind = jewellery(&item.base).map_or_else(letters, str::to_owned);
    Some(format!("{league}\n{kind}\n{}\n{}", item.corrupted, mods.join(",")))
}

/// JSON text with object keys sorted and arrays (filter lists) sorted by their own canonical
/// text, so neither field order nor the order mods were ticked in changes the key. (Sorted by
/// hand: another crate in the workspace turns on serde_json's `preserve_order`.)
fn canonical(v: &Value) -> String {
    match v {
        Value::Object(map) => {
            let mut fields: Vec<(&String, String)> = map.iter().map(|(k, v)| (k, canonical(v))).collect();
            fields.sort_by(|a, b| a.0.cmp(b.0));
            let inner: Vec<String> = fields.into_iter().map(|(k, v)| format!("{}:{v}", Value::String(k.clone()))).collect();
            format!("{{{}}}", inner.join(","))
        }
        Value::Array(items) => {
            let mut items: Vec<String> = items.iter().map(canonical).collect();
            items.sort();
            format!("[{}]", items.join(","))
        }
        other => other.to_string(),
    }
}

fn estimate_inner(prices: &[f64], total: u64) -> Option<Estimate> {
    let mut p: Vec<f64> = prices.iter().copied().filter(|v| v.is_finite() && *v > 0.0).collect();
    if p.is_empty() {
        return None;
    }
    p.sort_by(f64::total_cmp);
    let value = if p.len() >= 4 { p[1] } else { p[0] };
    let low = p[0];
    let high = p[(p.len() - 1) / 2].max(value);
    let spread = if value > 0.0 { p[p.len().min(5) - 1] / value } else { f64::INFINITY };
    let reliability = match (total, p.len()) {
        (t, n) if t >= 10 && n >= 5 && spread <= 2.0 => Reliability::High,
        (t, n) if t >= 4 && n >= 3 => Reliability::Medium,
        _ => Reliability::Low,
    };
    Some(Estimate { value, low, high, reliability })
}

/// The trade site's whisper is a template: `{0}` is the item, `{1}` the price.
fn fill_whisper(template: &str, item: &str, amount: f64, currency: &str) -> String {
    let amount = if amount.fract() == 0.0 { format!("{amount:.0}") } else { amount.to_string() };
    template.replace("{0}", item).replace("{1}", &format!("{amount} {currency}"))
}

/// `2026-12-16T10:20:30Z` (or with fractional seconds / `+00:00`) → Unix seconds.
fn parse_rfc3339(s: &str) -> Option<u64> {
    let num = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let (y, mo, d, h, mi, se) = (num(0..4)?, num(5..7)?, num(8..10)?, num(11..13)?, num(14..16)?, num(17..19)?);
    // Days from civil (Howard Hinnant's algorithm).
    let y = if mo <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (mo + if mo > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    u64::try_from(days * 86_400 + h * 3600 + mi * 60 + se).ok()
}

/// Drop the corrupted filter from a query of [`build_query`]: corrupted and uncorrupted
/// listings both match.
pub fn any_corruption(query: &mut Value) {
    if let Some(filters) = query["query"]["filters"]["misc_filters"]["filters"].as_object_mut() {
        filters.remove("corrupted");
        filters.remove("twice_corrupted");
    }
}

pub fn trade_url(league: &str, query_id: &str) -> String {
    format!("{TRADE_ORIGIN}/trade2/search/poe2/{}/{}", encode(league), encode(query_id))
}

fn encode(s: &str) -> String {
    utf8_percent_encode(s, NON_ALPHANUMERIC).to_string()
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_listed_item_reads_as_the_site_describes_it() {
        let v = serde_json::json!({
            "rarity": "Rare", "name": "Hypnotic Gnarl", "typeLine": "Rattling Sceptre", "ilvl": 82, "corrupted": true,
            "properties": [{ "name": "Sceptre", "values": [] }, { "name": "[Spirit]", "values": [["130", 1]] }],
            "requirements": [{ "name": "Level", "values": [["64", 0]] }, { "name": "[Intelligence|Int]", "values": [["65", 0]] }],
            "sockets": [{ "type": "rune" }],
            "implicitMods": ["Allies in your [Presence] deal 40% increased Damage"],
            "explicitMods": ["+190 to maximum [Mana]", { "description": "+4 to Level of all [Minion] [Skill|Skills]", "mods": [{ "name": "x", "tier": "P1" }] }],
        });
        let item = super::listed_item(&v).unwrap();
        assert_eq!((item.name.as_deref(), item.base.as_str(), item.class.as_str()), (Some("Hypnotic Gnarl"), "Rattling Sceptre", "Sceptre"));
        assert_eq!(item.properties, ["Spirit: 130", "Requires: Level 64, 65 Int"]);
        assert_eq!((item.item_level, item.sockets, item.corrupted), (Some(82), 1, true));
        assert_eq!((item.mods[2].affix, item.mods[2].tier), (Some(sigil_item::Affix::Prefix), Some(1)));
        let lines: Vec<_> = item.mods.iter().map(|m| m.text.as_str()).collect();
        assert_eq!(lines, ["Allies in your Presence deal 40% increased Damage", "+190 to maximum Mana", "+4 to Level of all Minion Skills"]);
    }

    #[test]
    fn a_listed_items_modifiers_are_told_apart() {
        let v = serde_json::json!({
            "rarity": "Magic", "name": "", "typeLine": "Heavy Maul of Skill", "baseType": "Maul",
            "explicitMods": [
                { "description": "90% increased [Physical] Damage", "mods": [{ "name": "Heavy", "tier": "P5" }, { "name": "Squire's", "tier": "P7" }] },
                { "description": "+30 to [Accuracy|Accuracy] Rating", "mods": [{ "name": "Squire's", "tier": "P7" }] },
                { "description": "5% increased Attack Speed", "mods": [{ "name": "of Skill", "tier": "S8" }] },
            ],
        });
        let item = super::listed_item(&v).unwrap();
        assert_eq!((item.name.as_deref(), item.base.as_str()), (Some("Heavy Maul of Skill"), "Maul"));
        assert_eq!(item.raw.lines().collect::<Vec<_>>(), ["{ Prefix Modifier \"Heavy\" (Tier: 5) }", "{ Prefix Modifier \"Squire's\" (Tier: 7) }", "{ Suffix Modifier \"of Skill\" (Tier: 8) }"]);
        assert_eq!(item.mods.iter().map(|m| (m.block, m.also.clone())).collect::<Vec<_>>(), [(1, vec![2]), (2, vec![]), (3, vec![])]);
        assert!(item.mods[0].of_block(2) && !item.mods[1].of_block(1));
    }

    #[test]
    fn a_tablet_is_searched_by_its_level_and_uses() {
        let text = "Item Class: Tablet\r\nRarity: Magic\r\nDelirium Tablet of Mirrors\r\n--------\r\nItem Level: 80\r\n--------\r\n{ Implicit Modifier }\nAdds a Mirror of Delirium to a Map\n10 uses remaining\r\n--------\r\n{ Suffix Modifier \"of Mirrors\" (Tier: 1) }\nDelirium Fog in Map spawns 17(15-30)% increased Fracturing Mirrors\r\n--------\r\nCan be used in a personal Map Device to add modifiers to a Map.\r\n";
        let item = sigil_item::parse(text).unwrap();
        let wanted: Vec<_> = properties(&item).into_iter().filter(|p| p.wanted).map(|p| (p.label, p.value)).collect();
        assert_eq!(wanted, vec![("Item Level", 80.0), ("Uses remaining", 10.0)]);
        let mut q = json!({ "query": {} });
        require(&mut q, "stat", "pseudo.pseudo_number_of_uses_remaining", 10.0);
        assert_eq!(q["query"]["stats"][0]["filters"][0], json!({ "id": "pseudo.pseudo_number_of_uses_remaining", "value": { "min": 10.0 } }));
    }

    #[test]
    fn an_items_own_properties_can_be_asked_for() {
        let text = "Item Class: Gloves\nRarity: Rare\nMaelström Fist\nSignet Cuffs\n--------\nQuality: +20% (augmented)\nArmour: 101 (augmented)\nEnergy Shield: 29 (augmented)\n--------\nRequires: Level 65, 42 Str, 42 Int\n--------\nSockets: S \n--------\nItem Level: 83\n--------\n+44% to Cold Resistance\n--------\nCorrupted\n";
        let item = sigil_item::parse(text).unwrap();
        let props = super::properties(&item);
        let seen: Vec<_> = props.iter().map(|p| (p.key, p.value)).collect();
        assert_eq!(seen, [("ar", 101.0), ("es", 29.0), ("quality", 20.0), ("ilvl", 82.0), ("rune_sockets", 1.0)], "82 is as good as 83");
        assert_eq!(props[0].min(0.1), 90.0);
        assert_eq!(props[3].min(0.1), 82.0, "a level is asked for as it is");
        let mut query = serde_json::json!({ "query": { "filters": {} } });
        super::require(&mut query, "equipment_filters", "ar", 90.0);
        super::listed_within(&mut query, "1day");
        super::listed_within(&mut query, "");
        assert_eq!(query["query"]["filters"]["equipment_filters"]["filters"]["ar"]["min"], 90.0);
        assert_eq!(query["query"]["filters"]["trade_filters"]["filters"]["indexed"]["option"], "1day");
    }

    use super::*;

    const STATS: &str = r##"{"result":[
      {"id":"explicit","label":"Explicit","entries":[
        {"id":"explicit.stat_3299347043","text":"# to maximum Life","type":"explicit"},
        {"id":"explicit.stat_3372524247","text":"#% to Fire Resistance","type":"explicit"}]},
      {"id":"implicit","label":"Implicit","entries":[
        {"id":"implicit.stat_4220027924","text":"#% to Cold Resistance","type":"implicit"}]}]}"##;

    const RARE: &str = "Item Class: Rings\nRarity: Rare\nGloom Loop\nSapphire Ring\n--------\nItem Level: 75\n--------\n+20% to Cold Resistance (implicit)\n--------\n+32 to maximum Life\n+15% to Fire Resistance\nSome unknown mod 5\n";

    #[test]
    fn a_required_stat_never_joins_an_any_one_of_group() {
        let mut query = json!({ "query": { "stats": [
            { "type": "count", "value": { "min": 1 }, "filters": [{ "id": "a" }, { "id": "b" }] },
            { "type": "weight2", "filters": [] },
        ] } });
        require(&mut query, "stat", "c", 2.0);
        and_filters(&mut query).push(json!({ "id": "d" }));
        let groups = query["query"]["stats"].as_array().unwrap();
        assert_eq!(groups.len(), 3);
        assert_eq!(groups[0]["filters"].as_array().unwrap().len(), 2);
        assert_eq!(groups[2], json!({ "type": "and", "filters": [{ "id": "c", "value": { "min": 2.0 } }, { "id": "d" }] }));
        let mut bare = json!({ "query": {} });
        assert!(and_filters(&mut bare).is_empty());
        assert_eq!(bare["query"]["stats"], json!([{ "type": "and", "filters": [] }]));
    }

    #[test]
    fn a_saved_lockout_holds_unless_the_clock_was_wrong() {
        assert_eq!(lockout_left(4_600, 1_000), Some(Duration::from_secs(3600)));
        assert_eq!(lockout_left(8_200, 1_000), Some(Duration::from_secs(7200)));
        assert_eq!(lockout_left(8_201, 1_000), None);
        assert_eq!(lockout_left(1_000, 1_000), None);
        assert_eq!(lockout_left(0, 1_000), None);
    }

    #[test]
    fn the_prepared_texts_find_what_a_walk_of_the_whole_list_finds() {
        let stats = StatIndex::from_json(STATS).unwrap();
        // Walks every stat and lower-cases it on the spot: the plain way to the same answers.
        let closest = |group: &str, read: &str| {
            let want = loose(read);
            let mut best: Option<(&str, f32)> = None;
            for (g, text) in stats.by_kind_and_text.keys() {
                let have = loose(text);
                if want.len() < 6 || g != group || have.len().abs_diff(want.len()) > 3 {
                    continue;
                }
                let s = similarity(&want, &have);
                if s >= 0.9 && best.is_none_or(|(_, b)| s > b) {
                    best = Some((text.as_str(), s));
                }
            }
            best.map(|(t, _)| t)
        };
        let closest_words = |group: &str, read: &str| {
            let bare = |t: &str| loose(t).replace('#', " ").split_whitespace().collect::<Vec<_>>().join(" ");
            let want = bare(read);
            stats.by_kind_and_text.keys().find_map(|(g, text)| {
                let have = bare(text);
                (want.len() >= 8 && g == group && have.len().abs_diff(want.len()) <= 2 && similarity(&want, &have) >= 0.92)
                    .then_some(text.as_str())
            })
        };
        // As written, in other letters and signs, a letter misread, and no stat at all.
        for read in ["# to maximum life", "+32 to Maximum Life", "+32 to maximun Life", "15% to Fire Resistance", "+15 to Fire Resistancc", "to Cold Resistance", "Some unknown mod 5", "Life"] {
            for group in ["explicit", "implicit", "rune"] {
                assert_eq!(stats.closest(group, read), closest(group, read), "{group}: {read}");
                assert_eq!(stats.closest_words(group, read), closest_words(group, read), "{group}: {read}");
            }
        }
        assert_eq!(stats.closest("explicit", "+32 to maximun Life"), Some("# to maximum life"));
    }

    #[test]
    fn stat_index_matches_item_mods() {
        let stats = StatIndex::from_json(STATS).unwrap();
        assert_eq!(stats.lookup(ModKind::Explicit, "+# to maximum Life"), Some("explicit.stat_3299347043"));
        assert_eq!(stats.lookup(ModKind::Implicit, "+#% to Cold Resistance"), Some("implicit.stat_4220027924"));
        assert_eq!(stats.lookup(ModKind::Explicit, "+#% to Cold Resistance"), None);
    }

    #[test]
    fn magic_items_search_their_base_or_their_category() {
        let stats = StatIndex::from_json(STATS).unwrap();
        let text = "Item Class: Rings\nRarity: Magic\nSturdy Sapphire Ring of the Whale\n--------\n+20% to Cold Resistance (implicit)\n--------\n+30 to maximum Life\n";
        let mut item = sigil_item::parse(text).unwrap();
        // Base unknown: no type (the whole name would find nothing), the ring category instead.
        let q = build_query(&item, &stats, &[], TradeStatus::default());
        assert!(q["query"].get("type").is_none());
        assert_eq!(q["query"]["filters"]["type_filters"]["filters"]["category"]["option"], "accessory.ring");
        assert!(item.resolve_magic_base(["Sapphire Ring", "Ruby Ring"]));
        let q = build_query(&item, &stats, &[], TradeStatus::default());
        assert_eq!(q["query"]["type"], "Sapphire Ring");
        assert!(q["query"]["filters"]["type_filters"]["filters"].get("category").is_none());
    }

    #[test]
    fn an_unidentified_unique_is_searched_as_one() {
        let text = "Item Class: Jewels\r\nRarity: Unique\r\nDiamond\r\n--------\r\nItem Level: 76\r\n--------\r\nUnidentified\r\n--------\r\nCorrupted\r\n";
        let item = sigil_item::parse(text).unwrap();
        assert!(item.unidentified && item.corrupted);
        let q = build_query(&item, &StatIndex::default(), &[], TradeStatus::default());
        assert_eq!(q["query"]["type"], "Diamond");
        assert!(q["query"].get("name").is_none());
        let filters = &q["query"]["filters"];
        assert_eq!(filters["misc_filters"]["filters"]["identified"]["option"], "false");
        assert_eq!(filters["misc_filters"]["filters"]["corrupted"]["option"], "true");
        let mut either = build_query(&item, &StatIndex::default(), &[], TradeStatus::default());
        any_corruption(&mut either);
        assert!(either["query"]["filters"]["misc_filters"]["filters"].get("corrupted").is_none());
        assert_eq!(either["query"]["filters"]["misc_filters"]["filters"]["identified"]["option"], "false");
        assert_eq!(filters["type_filters"]["filters"]["rarity"]["option"], "unique");
    }

    #[test]
    fn resistances_life_and_attributes_become_totals() {
        let text = "Item Class: Body Armours\nRarity: Rare\nViper Curtain\nCorvus Mantle\n--------\nItem Level: 68\n--------\n+75 to maximum Life (rune)\n+18% to Fire Resistance (rune)\n--------\n+79 to maximum Life\n+53 to Spirit\n+27 to Strength\n+31% to Lightning Resistance\n+10% to all Elemental Resistances\n+198 to Stun Threshold\n";
        let item = combined(&sigil_item::parse(text).unwrap());
        let texts: Vec<&str> = item.mods.iter().map(|m| m.text.as_str()).collect();
        assert_eq!(
            texts,
            ["+208 total maximum Life", "+79% total Elemental Resistance", "+53 to Spirit", "+27 total to Attributes", "+198 to Stun Threshold"]
        );
        assert!(minor_kind(&item.mods[3]) && minor_kind(&item.mods[4]) && !minor_kind(&item.mods[0]));
        let stats = StatIndex::from_json(
            r#"{"result":[{"entries":[{"id":"pseudo.pseudo_total_life","text":"+# total maximum Life"}]}]}"#,
        )
        .unwrap();
        let q = build_query(&item, &stats, &[as_much(&item, &stats, 0, 0.0)], TradeStatus::Any);
        let filters = q["query"]["stats"][0]["filters"].as_array().unwrap();
        assert_eq!(filters[0]["id"], "pseudo.pseudo_total_life");
        assert_eq!(filters[0]["value"]["min"], 208.0);
    }

    #[test]
    fn similar_rolls_share_a_band() {
        let stats = StatIndex::from_json(STATS).unwrap();
        let ring = |life: u32, fire: u32| {
            let text = RARE.replace("+32 to maximum Life", &format!("+{life} to maximum Life")).replace("+15% to Fire", &format!("+{fire}% to Fire"));
            sigil_item::parse(&text).unwrap()
        };
        let key = |life, fire| band_key("L", &ring(life, fire), &stats, &[1, 2]);
        assert!(key(32, 16).is_some());
        assert_eq!(key(32, 16), key(34, 17), "close rolls: one band");
        assert_ne!(key(32, 16), key(64, 16), "twice the life: another band");
        assert_eq!(band_key("L", &ring(32, 15), &stats, &[1]), None, "one mod is not enough");
    }

    #[test]
    fn query_uses_matched_mods_with_tolerance() {
        let stats = StatIndex::from_json(STATS).unwrap();
        let item = sigil_item::parse(RARE).unwrap();
        let all: Vec<ModFilter> = (0..item.mods.len()).map(|index| as_much(&item, &stats, index, 0.1)).collect();
        let q = build_query(&item, &stats, &all, TradeStatus::default());
        assert_eq!(q["query"]["type"], "Sapphire Ring");
        assert_eq!(q["query"]["status"]["option"], "securable");
        let filters = q["query"]["stats"][0]["filters"].as_array().unwrap();
        assert_eq!(filters.len(), 3);
        assert_eq!(filters[1]["id"], "explicit.stat_3299347043");
        assert_eq!(filters[1]["value"]["min"], 28.0);
    }

    #[test]
    fn query_uses_only_chosen_mods_and_exact_values() {
        let stats = StatIndex::from_json(STATS).unwrap();
        let item = sigil_item::parse(RARE).unwrap();
        let q = build_query(&item, &stats, &[ModFilter { index: 2, min: Some(15.0), max: Some(20.0) }], TradeStatus::Any);
        let filters = q["query"]["stats"][0]["filters"].as_array().unwrap();
        assert_eq!(filters.len(), 1);
        assert_eq!(filters[0]["id"], "explicit.stat_3372524247");
        assert_eq!(filters[0]["value"]["min"], 15.0);
        assert_eq!(filters[0]["value"]["max"], 20.0);
        // "Any": the mod only has to be present.
        let q = build_query(&item, &stats, &[ModFilter { index: 2, min: None, max: None }], TradeStatus::Any);
        assert!(q["query"]["stats"][0]["filters"][0].get("value").is_none());
        assert!(build_query(&item, &stats, &[], TradeStatus::Any)["query"].get("stats").is_none());
        assert_eq!(as_much(&item, &stats, 1, 0.5).min, Some(16.0));
        assert_eq!(as_much(&item, &stats, 3, 0.5).min, None, "the trade site has no such stat");
    }

    #[test]
    fn a_search_with_no_match_is_widened_by_one_mod() {
        let f = |n: usize| json!({ "query": { "stats": [
            { "type": "count", "value": { "min": 1 }, "filters": [{ "id": "a" }, { "id": "b" }] },
            { "type": "and", "filters": (0..n).map(|i| json!({ "id": format!("s{i}"), "value": { "min": 1 } })).collect::<Vec<_>>() },
        ] } });
        let wider = all_but_one(&f(5), 4).unwrap();
        assert_eq!(wider["query"]["stats"][1]["type"], "count");
        assert_eq!(wider["query"]["stats"][1]["value"]["min"], 4);
        // The "either stat" group and every bound stay as they were.
        assert_eq!(wider["query"]["stats"][0], f(5)["query"]["stats"][0]);
        assert_eq!(wider["query"]["stats"][1]["filters"], f(5)["query"]["stats"][1]["filters"]);
        // Three mods: two of them say too little about a price.
        assert!(all_but_one(&f(3), 4).is_none());
        assert_eq!(all_but_one(&f(2), 0).unwrap()["query"]["stats"][1]["value"]["min"], 1);
        assert!(all_but_one(&f(1), 0).is_none(), "none of one is any item");
    }

    #[test]
    fn an_armour_piece_is_searched_by_its_local_stats() {
        let stats = StatIndex::from_json(
            r##"{"result":[{"entries":[
                {"id":"explicit.stat_3484657501","text":"# to Armour (Local)"},
                {"id":"explicit.stat_809229260","text":"# to Armour"},
                {"id":"explicit.stat_3981240776","text":"# to Spirit"},
                {"id":"explicit.stat_2704225257","text":"# to Spirit"},
                {"id":"explicit.stat_3299347043","text":"# to maximum Life"}]}]}"##,
        )
        .unwrap();
        let armour = sigil_item::parse("Item Class: Body Armours\nRarity: Rare\nHypnotic Shell\nHeroic Armour\n--------\nArmour: 607 (augmented)\nEvasion Rating: 573 (augmented)\n--------\nItem Level: 79\n--------\n+115 to Armour\n+59 to Spirit\n+192 to maximum Life\n").unwrap();
        let all = [0, 1, 2].map(|index| ModFilter { index, min: Some(1.0), max: None });
        let q = build_query(&armour, &stats, &all, TradeStatus::Any);
        let groups = q["query"]["stats"].as_array().unwrap();
        let ids = |group: &Value| -> Vec<String> { group["filters"].as_array().unwrap().iter().map(|f| f["id"].as_str().unwrap().to_owned()).collect() };
        // Life has one stat only.
        assert_eq!(groups[0]["type"], "and");
        assert_eq!(ids(&groups[0]), ["explicit.stat_3299347043"]);
        // Armour is listed twice: any of the two, the armour piece's own (local) one first.
        assert_eq!(groups[1]["type"], "count");
        assert_eq!(groups[1]["value"]["min"], 1);
        assert_eq!(ids(&groups[1]), ["explicit.stat_3484657501", "explicit.stat_809229260"]);
        // Two stats are called "# to Spirit": either one will do, each with the bound.
        assert_eq!(ids(&groups[2]), ["explicit.stat_3981240776", "explicit.stat_2704225257"]);
        assert_eq!(groups[2]["filters"][1]["value"]["min"], 1.0);
        // A belt shows no defences of its own: the plain stat comes first.
        let belt = sigil_item::parse("Item Class: Belts\nRarity: Rare\nX\nPlate Belt\n--------\nItem Level: 79\n--------\n+115 to Armour\n").unwrap();
        let q = build_query(&belt, &stats, &all[..1], TradeStatus::Any);
        assert_eq!(ids(&q["query"]["stats"][0]), ["explicit.stat_809229260", "explicit.stat_3484657501"]);
        assert_eq!(stats.find(&armour, &armour.mods[0]).unwrap().ids[0], "explicit.stat_3484657501");
        assert_eq!(stats.find(&belt, &belt.mods[0]).unwrap().ids[0], "explicit.stat_809229260");
        // A stat listed with labels only is still found.
        let labelled = StatIndex::from_json(r##"{"result":[{"entries":[{"id":"explicit.stat_1","text":"#% increased Duration (Charm)"},{"id":"explicit.stat_2","text":"#% increased Duration (Flask)"}]}]}"##).unwrap();
        assert_eq!(labelled.listed(&belt, "explicit", "#% increased duration"), ["explicit.stat_1", "explicit.stat_2"]);
        assert_eq!(unlabelled("# to armour (local)"), "# to armour");
        assert_eq!(unlabelled("adds # to # damage (# seconds)"), "adds # to # damage (# seconds)");
    }

    #[test]
    fn unique_query_has_name_and_chosen_mods() {
        let stats = StatIndex::from_json(STATS).unwrap();
        let unique = "Item Class: Rings\nRarity: Unique\nGlowswarm\nSapphire Ring\n--------\nItem Level: 75\n--------\n+32 to maximum Life\n";
        let item = sigil_item::parse(unique).unwrap();
        let q = build_query(&item, &stats, &[], TradeStatus::Any);
        assert_eq!(q["query"]["name"], "Glowswarm");
        assert!(q["query"].get("stats").is_none());
        let q = build_query(&item, &stats, &[ModFilter { index: 0, min: Some(28.0), max: None }], TradeStatus::Any);
        assert_eq!(q["query"]["stats"][0]["filters"][0]["id"], "explicit.stat_3299347043");
    }

    #[test]
    fn estimate_skips_the_cheapest_outlier() {
        let e = estimate(&[1.0, 10.0, 11.0, 12.0, 14.0, 15.0], 40).unwrap();
        assert_eq!(e.value, 10.0);
        assert_eq!(e.low, 1.0);
        assert_eq!(e.high, 11.0);
        assert_eq!(e.reliability, Reliability::High);
        let e = estimate(&[5.0, 3.0], 2).unwrap();
        assert_eq!((e.value, e.reliability), (3.0, Reliability::Low));
        assert_eq!(estimate(&[], 0), None);
        assert_eq!(currency_name("divine"), Some("Divine Orb"));
    }

    #[test]
    fn trade_status_ids_match_the_trade_api() {
        let ids: Vec<&str> = TradeStatus::ALL.iter().map(|s| s.id()).collect();
        assert_eq!(ids, ["available", "securable", "onlineleague", "online", "any"]);
        for s in TradeStatus::ALL {
            assert_eq!(serde_json::to_value(s).unwrap(), s.id());
        }
    }

    #[test]
    fn whisper_and_dates() {
        let w = fill_whisper("@Bob Hi, I would like to buy your {0} listed for {1} in Standard", "Doom Loop Sapphire Ring", 3.0, "divine");
        assert_eq!(w, "@Bob Hi, I would like to buy your Doom Loop Sapphire Ring listed for 3 divine in Standard");
        assert_eq!(parse_rfc3339("1970-01-02T00:00:01Z"), Some(86_401));
        assert_eq!(parse_rfc3339("2024-03-01T00:00:00.000Z"), Some(1_709_251_200));
        assert_eq!(parse_rfc3339("garbage"), None);
    }

    #[test]
    fn pages_and_seller_link() {
        let check = PriceCheck {
            total: 25,
            listings: vec![],
            url: String::new(),
            query_id: "q".into(),
            hashes: (0..25).map(|i| i.to_string()).collect(),
            query: json!({ "query": { "type": "Sapphire Ring" } }),
            league: "Standard".into(),
        };
        assert_eq!(check.next_page().len(), 10);
        let url = check.seller_url("Bob#1234");
        assert!(url.starts_with("https://www.pathofexile.com/trade2/search/poe2/Standard?q=%7B"));
        assert!(url.contains("Bob%231234"));
    }

    #[test]
    fn trade_url_is_encoded() {
        assert_eq!(
            trade_url("HC Conquerors of Wraeclast", "abc"),
            "https://www.pathofexile.com/trade2/search/poe2/HC%20Conquerors%20of%20Wraeclast/abc"
        );
    }
}

#[cfg(test)]
mod check_key_tests {
    use super::*;

    #[test]
    fn same_search_same_key_whatever_the_order() {
        let a = json!({ "query": { "status": { "option": "securable" }, "type": "Breach Tablet",
            "stats": [{ "type": "and", "filters": [{ "id": "a", "value": { "min": 5.0 } }, { "id": "b", "value": { "min": 9.0 } }] }] },
            "sort": { "price": "asc" } });
        let b = json!({ "sort": { "price": "asc" }, "query": { "type": "Breach Tablet", "status": { "option": "securable" },
            "stats": [{ "filters": [{ "value": { "min": 9.0 }, "id": "b" }, { "id": "a", "value": { "min": 5.0 } }], "type": "and" }] } });
        let k = check_key("Standard", &a);
        assert_eq!(k.len(), 32);
        assert_eq!(k, check_key("Standard", &b));
        assert_ne!(k, check_key("Hardcore", &a), "league is part of the key");
        let mut c = a.clone();
        c["query"]["status"]["option"] = json!("online");
        assert_ne!(k, check_key("Standard", &c), "status is part of the key");
        let mut d = a.clone();
        d["query"]["stats"][0]["filters"][0]["value"]["min"] = json!(6.0);
        assert_ne!(k, check_key("Standard", &d), "values are part of the key");
    }
}
