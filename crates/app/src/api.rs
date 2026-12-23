//! Client for the Sigil price API. Asks only for the item being checked; responses are
//! postcard-encoded and cached in memory until the server's next hourly update.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use sigil_proto::{BatchRequest, BatchResponse, History, IconSet, ItemId, MEDIA_TYPE, Meta, Price};

use crate::config::write_whole;

/// Prices by league and item, each with the time it was read; `None` is "has no price".
type Prices = HashMap<(String, ItemId), (Instant, Option<Price>)>;

pub struct PriceApi {
    http: reqwest::Client,
    base: String,
    prices: Mutex<Prices>,
    /// Items of a batch that failed, and when: not asked for again for a moment.
    failed: Mutex<HashMap<(String, ItemId), Instant>>,
    /// When a currency picture was last asked for in vain, and how long to wait from then.
    pictures_failed: tokio::sync::Mutex<Option<(Instant, Duration)>>,
}

const CACHE_FOR: Duration = Duration::from_secs(15 * 60);
/// Prices the server failed to answer for are asked for again after this long.
pub const RETRY_AFTER: Duration = Duration::from_secs(30);
/// Past this many cached prices, those older than a day are dropped.
const KEEP_PRICES: usize = 20_000;

/// A price past its time still stands in when the server fails, so entries are only dropped
/// when there are very many of them.
fn bound(cache: &mut Prices) {
    if cache.len() > KEEP_PRICES {
        cache.retain(|_, (at, _)| at.elapsed() < Duration::from_secs(86_400));
    }
}

/// The wait after a failed look for pictures: a minute, then twice the last one, up to an hour.
fn next_wait(last: Option<Duration>) -> Duration {
    last.map_or(Duration::from_secs(60), |wait| (wait * 2).min(Duration::from_secs(3600)))
}

/// The base list, once loaded (shared by every popup).
static BASES: Mutex<Option<Arc<HashMap<String, Art>>>> = Mutex::new(None);

/// An item picture: its URL and size in inventory cells (`c`: item class or catalog category).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Art {
    pub icon: String,
    pub w: u8,
    pub h: u8,
    #[serde(default)]
    pub c: String,
    /// A unique's base type.
    #[serde(default)]
    pub b: String,
}

/// The icon fingerprints, as they were had.
pub struct Icons {
    pub set: IconSet,
    /// The same for the same set, and different for another one.
    pub stamp: u64,
    /// Whether it is the server's set of today. Otherwise the server could not be asked.
    pub checked: bool,
}

fn stamp(bytes: &[u8]) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    bytes.hash(&mut hasher);
    hasher.finish()
}

/// Middle and highest price per class and group, from (class, price) pairs.
pub fn class_values(priced: impl Iterator<Item = (String, f32)>) -> HashMap<String, (f32, f32)> {
    let mut by: HashMap<String, Vec<f32>> = HashMap::new();
    for (class, ex) in priced {
        let key: String = class.chars().filter(|c| c.is_alphabetic()).flat_map(char::to_lowercase).collect();
        let group = match key.as_str() {
            "ring" | "amulet" | "belt" => Some("jewellery"),
            "bodyarmour" | "helmet" | "gloves" | "boots" | "focus" | "buckler" | "targe" | "towershield" | "crestshield" => Some("armour"),
            "quiver" | "jewel" => None,
            k if k.ends_with("flask") => None,
            _ => Some("weapon"),
        };
        if let Some(group) = group {
            by.entry(group.to_owned()).or_default().push(ex);
        }
        by.entry(key).or_default().push(ex);
    }
    by.into_iter()
        // Too few to speak of a typical one.
        .filter(|(_, v)| v.len() >= 3)
        .map(|(k, mut v)| {
            v.sort_by(f32::total_cmp);
            let mid = if v.len() % 2 == 1 { v[v.len() / 2] } else { (v[v.len() / 2 - 1] + v[v.len() / 2]) / 2.0 };
            (k, (mid, v[v.len() - 1]))
        })
        .collect()
}

/// A live search's summary as the API keeps it: never an account, a whisper or item data.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct CheckReport {
    pub estimate_ex: Option<f64>,
    pub listed: u64,
    pub prices_ex: Vec<f64>,
}

/// A shared check as the API serves it: the median of up to 5 players' reports.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct SharedCheck {
    pub estimate_ex: Option<f64>,
    pub listed: u64,
    pub prices_ex: Vec<f64>,
    /// Unix seconds.
    pub at: u64,
    pub reports: usize,
}

/// What players' searches of similar items found in the last day (the API's `similar`).
#[derive(Debug, Clone, serde::Deserialize)]
pub struct Similar {
    pub low_ex: f64,
    pub estimate_ex: f64,
    pub high_ex: f64,
    pub reports: usize,
    #[serde(default)]
    pub empty: usize,
    pub newest: u64,
    #[serde(default)]
    pub oldest: u64,
}

impl Similar {
    /// Worth showing as an estimate: at least two players' searches, within 3× of each
    /// other, and no more searches that found nothing than ones that found a price.
    pub fn agrees(&self) -> bool {
        self.reports >= 2 && self.low_ex > 0.0 && self.high_ex <= self.low_ex * 3.0 && self.empty <= self.reports
    }

    pub fn hours_ago(&self) -> u64 {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs();
        now.saturating_sub(self.newest) / 3600
    }
}

impl SharedCheck {
    pub fn minutes_ago(&self) -> u64 {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs();
        now.saturating_sub(self.at) / 60
    }
}

impl CheckReport {
    /// The summary of a live search: the estimate and the 10 cheapest prices it could convert.
    pub fn of(estimate: Option<f64>, total: u64, prices: &[f64]) -> Self {
        let mut prices_ex: Vec<f64> = prices.iter().copied().filter(|v| v.is_finite() && *v >= 0.0).collect();
        prices_ex.sort_by(f64::total_cmp);
        prices_ex.truncate(10);
        CheckReport { estimate_ex: estimate.filter(|_| total > 0), listed: total, prices_ex }
    }
}

/// What the player reads when the price API fails: the status code is no use to them.
const UNREACHABLE: &str = "Sigil's price server did not answer. Try again in a moment";

impl PriceApi {
    pub fn new(base: &str, user_agent: &str) -> Result<Self> {
        Ok(Self {
            http: reqwest::Client::builder()
                .user_agent(user_agent)
                .timeout(Duration::from_secs(8))
                .build()?,
            base: base.trim_end_matches('/').to_owned(),
            prices: Mutex::new(HashMap::new()),
            failed: Mutex::new(HashMap::new()),
            pictures_failed: tokio::sync::Mutex::new(None),
        })
    }

    /// One read from the price API. A gateway error or a dropped connection is tried once
    /// more after a second: the server restarts for a moment when it is updated.
    async fn get(&self, path: &str) -> Result<Option<Vec<u8>>> {
        let mut second_try = false;
        loop {
            let sent = self.http.get(format!("{}{path}", self.base)).header(reqwest::header::ACCEPT, MEDIA_TYPE).send().await;
            let passing = match &sent {
                Ok(resp) => matches!(resp.status().as_u16(), 502..=504),
                Err(err) => err.is_connect() || err.is_timeout(),
            };
            if passing && !second_try {
                second_try = true;
                tokio::time::sleep(Duration::from_secs(1)).await;
                continue;
            }
            let resp = sent.map_err(|_| anyhow::anyhow!("{UNREACHABLE}"))?;
            if resp.status() == reqwest::StatusCode::NOT_FOUND {
                return Ok(None);
            }
            if !resp.status().is_success() {
                tracing::warn!(status = %resp.status(), path, "price API error");
                bail!("{UNREACHABLE}");
            }
            return Ok(Some(resp.bytes().await?.to_vec()));
        }
    }

    pub async fn meta(&self) -> Result<Meta> {
        match self.get("/v1/meta").await? {
            Some(bytes) => Ok(sigil_proto::decode(&bytes)?),
            None => bail!("price API has no meta endpoint"),
        }
    }

    pub async fn price(&self, league: &str, item: ItemId) -> Result<Option<Price>> {
        let key = (league.to_owned(), item);
        if let Some((at, cached)) = self.prices.lock().unwrap().get(&key) {
            if at.elapsed() < CACHE_FOR {
                return Ok(*cached);
            }
        }
        let path = format!("/v1/{}/p/{:016x}", encode(league), item.0);
        let price = match self.get(&path).await? {
            Some(bytes) => Some(sigil_proto::decode::<Price>(&bytes)?),
            None => None,
        };
        let mut cache = self.prices.lock().unwrap();
        cache.insert(key, (Instant::now(), price));
        bound(&mut cache);
        Ok(price)
    }

    /// A search another Sigil user ran in the last hour (`key`: `sigil_trade::check_key`).
    /// `None` when there is none, or the API can't be reached (then the live search runs).
    pub async fn shared_check(&self, league: &str, key: &str) -> Option<SharedCheck> {
        let path = format!("/v1/{}/checks/{key}", encode(league));
        let resp = self.http.get(format!("{}{path}", self.base)).timeout(Duration::from_secs(3)).send().await.ok()?;
        if !resp.status().is_success() {
            return None;
        }
        resp.json::<SharedCheck>().await.ok()
    }

    /// Every prefix and suffix a base type can hold (see `upgrade`). `None` when the API does
    /// not know the base or can't be reached.
    pub async fn possible_mods(&self, base: &str) -> Option<crate::upgrade::Possible> {
        let path = format!("/v1/mods/{}", encode(base));
        let resp = self.http.get(format!("{}{path}", self.base)).timeout(Duration::from_secs(5)).send().await.ok()?;
        if !resp.status().is_success() {
            return None;
        }
        resp.json().await.ok()
    }

    /// The currency and omens that change an item's modifiers, with the game's description,
    /// picture and price of each (see `upgrade`). `None` when the API can't be reached.
    pub async fn craft(&self, league: &str) -> Option<Vec<crate::upgrade::CraftItem>> {
        let path = format!("/v1/{}/craft", encode(league));
        let resp = self.http.get(format!("{}{path}", self.base)).timeout(Duration::from_secs(5)).send().await.ok()?;
        if !resp.status().is_success() {
            return None;
        }
        resp.json().await.ok()
    }

    /// Which modifiers the dear listings of a kind of equipment carry (see `upgrade::Sample`).
    /// `None` until the API has sampled that kind, or when it can't be reached.
    pub async fn modstats(&self, league: &str, category: &str) -> Option<crate::upgrade::Sample> {
        let path = format!("/v1/{}/modstats/{category}", encode(league));
        let resp = self.http.get(format!("{}{path}", self.base)).timeout(Duration::from_secs(5)).send().await.ok()?;
        if !resp.status().is_success() {
            return None;
        }
        resp.json().await.ok()
    }

    /// Searches of similar items from the last day (`key`: `sigil_trade::band_key`).
    pub async fn similar(&self, league: &str, key: &str) -> Option<Similar> {
        let path = format!("/v1/{}/similar/{key}", encode(league));
        let resp = self.http.get(format!("{}{path}", self.base)).timeout(Duration::from_secs(3)).send().await.ok()?;
        if !resp.status().is_success() {
            return None;
        }
        resp.json::<Similar>().await.ok()
    }

    /// File a live search under its band of similar items. Best effort.
    pub async fn report_similar(&self, league: &str, key: &str, report: &CheckReport) {
        let url = format!("{}/v1/{}/similar/{key}", self.base, encode(league));
        if let Err(err) = self.http.post(url).json(report).send().await {
            tracing::debug!(%err, "could not share a similar check");
        }
    }

    /// Send a problem report written in the price popup. The error is one to show the player.
    pub async fn report_problem(&self, report: &serde_json::Value) -> std::result::Result<(), String> {
        // A report carries what the player wrote: it never travels unencrypted, whatever
        // address the settings name.
        if !self.base.starts_with("https://") {
            return Err("reports are only sent over HTTPS".into());
        }
        let url = format!("{}/v1/reports", self.base);
        match self.http.post(url).json(report).send().await {
            Ok(resp) if resp.status().is_success() => Ok(()),
            Ok(resp) if resp.status().as_u16() == 429 => Err("too many reports this hour".into()),
            Ok(resp) => Err(format!("the server answered {}", resp.status().as_u16())),
            Err(_) => Err("the server could not be reached".into()),
        }
    }

    /// Share the summary of a live search (prices and a count only). Best effort.
    pub async fn report_check(&self, league: &str, key: &str, report: &CheckReport) {
        let url = format!("{}/v1/{}/checks/{key}", self.base, encode(league));
        match self.http.post(url).json(report).send().await {
            Ok(resp) if resp.status().is_success() => {}
            Ok(resp) => tracing::debug!(status = %resp.status(), "shared check not stored"),
            Err(err) => tracing::debug!(%err, "could not share a check"),
        }
    }

    /// What the memory cache knows, without the network: every price it holds, past its time
    /// or not, and the items to ask for now (never seen, or past their time, and not among
    /// those the server failed to answer for a moment ago).
    pub fn cached(&self, league: &str, items: &[ItemId]) -> (HashMap<ItemId, Price>, Vec<ItemId>) {
        let mut known = HashMap::new();
        let mut ask = Vec::new();
        let cache = self.prices.lock().unwrap();
        let mut failed = self.failed.lock().unwrap();
        failed.retain(|_, at| at.elapsed() < RETRY_AFTER);
        for &item in items {
            let key = (league.to_owned(), item);
            let held = cache.get(&key);
            if let Some((_, Some(price))) = held {
                known.insert(item, *price);
            }
            if held.is_none_or(|(at, _)| at.elapsed() >= CACHE_FOR) && !failed.contains_key(&key) {
                ask.push(item);
            }
        }
        (known, ask)
    }

    /// Ask for many items at once (the screen layer asks for every item it sees); the cache
    /// holds the answers afterwards, "no price" for an item the server does not know. After an
    /// error the items not answered for are left alone for `RETRY_AFTER`.
    pub async fn fetch(&self, league: &str, items: &[ItemId]) -> Result<()> {
        for (n, chunk) in items.chunks(sigil_proto::MAX_BATCH).enumerate() {
            let body = match self.ask_batch(league, chunk).await {
                Ok(body) => body,
                Err(err) => {
                    // The chunks after this one are not asked for either.
                    let rest = &items[n * sigil_proto::MAX_BATCH..];
                    let now = Instant::now();
                    self.failed.lock().unwrap().extend(rest.iter().map(|&item| ((league.to_owned(), item), now)));
                    return Err(err);
                }
            };
            let now = Instant::now();
            let mut cache = self.prices.lock().unwrap();
            cache.extend(chunk.iter().map(|&item| ((league.to_owned(), item), (now, None))));
            cache.extend(body.prices.into_iter().map(|p| ((league.to_owned(), p.item), (now, Some(p)))));
            bound(&mut cache);
        }
        Ok(())
    }

    async fn ask_batch(&self, league: &str, items: &[ItemId]) -> Result<BatchResponse> {
        let resp = self
            .http
            .post(format!("{}/v1/{}/batch", self.base, encode(league)))
            .header(reqwest::header::ACCEPT, MEDIA_TYPE)
            .header(reqwest::header::CONTENT_TYPE, MEDIA_TYPE)
            .body(sigil_proto::encode(&BatchRequest { items: items.to_vec() }))
            .send()
            .await?;
        if !resp.status().is_success() {
            tracing::warn!(status = %resp.status(), "price API batch error");
            bail!("{UNREACHABLE}");
        }
        Ok(sigil_proto::decode(&resp.bytes().await?)?)
    }

    /// Icon fingerprints, cached on disk with their ETag (re-validated at most once a day).
    /// Whenever the server cannot give a newer set, the one on disk is used.
    pub async fn icons(&self, cache_dir: &std::path::Path) -> Result<Icons> {
        let (file, tag_file) = (cache_dir.join("icons.bin"), cache_dir.join("icons.etag"));
        // A set with no icons is no use: it is asked for again and never stands in.
        let cached = std::fs::read(&file)
            .ok()
            .and_then(|b| Some(Icons { set: sigil_proto::decode(&b).ok()?, stamp: stamp(&b), checked: true }))
            .filter(|icons| !icons.set.icons.is_empty());
        let fresh = std::fs::metadata(&file)
            .and_then(|m| m.modified())
            .is_ok_and(|t| t.elapsed().unwrap_or_default() < Duration::from_secs(86_400));
        let cached = match cached {
            Some(icons) if fresh => return Ok(icons),
            cached => cached,
        };
        let mut req = self
            .http
            .get(format!("{}/v1/icons", self.base))
            .header(reqwest::header::ACCEPT, MEDIA_TYPE)
            .timeout(Duration::from_secs(60));
        if cached.is_some()
            && let Ok(tag) = std::fs::read_to_string(&tag_file)
        {
            req = req.header(reqwest::header::IF_NONE_MATCH, tag.trim());
        }
        // `None`: the set on disk is still the server's.
        let fetched = async {
            let resp = req.send().await?;
            if resp.status() == reqwest::StatusCode::NOT_MODIFIED && cached.is_some() {
                return Ok(None);
            }
            if !resp.status().is_success() {
                bail!("icon set unavailable ({})", resp.status());
            }
            let tag = resp.headers().get(reqwest::header::ETAG).and_then(|v| v.to_str().ok()).map(str::to_owned);
            let bytes = resp.bytes().await?;
            let set: IconSet = sigil_proto::decode(&bytes)?;
            anyhow::ensure!(!set.icons.is_empty() || cached.is_none(), "the server's icon set is empty");
            Ok::<_, anyhow::Error>(Some((set, bytes, tag)))
        }
        .await;
        match (fetched, cached) {
            (Ok(Some((set, bytes, tag))), _) => {
                // The tag goes in after the set it names: the other way round, a failed write
                // would have the old set confirmed as the new one.
                if write_whole(&file, &bytes).is_ok()
                    && let Some(tag) = tag
                {
                    write_whole(&tag_file, tag.as_bytes()).ok();
                }
                Ok(Icons { set, stamp: stamp(&bytes), checked: true })
            }
            (Ok(None), Some(icons)) => {
                // A new date puts the next check a day away.
                let dated = std::fs::File::options()
                    .write(true)
                    .open(&file)
                    .and_then(|f| f.set_modified(std::time::SystemTime::now()));
                if dated.is_err() {
                    write_whole(&file, &sigil_proto::encode(&icons.set)).ok();
                }
                Ok(icons)
            }
            (Ok(None), None) => bail!("icon set unavailable"),
            (Err(err), Some(icons)) => {
                tracing::warn!(%err, "icon set not refreshed, using the one on disk");
                Ok(Icons { checked: false, ..icons })
            }
            (Err(err), None) => Err(err),
        }
    }

    /// What a random unique of each item class is worth: (the middle price, the highest), in
    /// exalted, keyed by the class in lower-case letters ("ring", "bodyarmour") plus the
    /// groups "jewellery", "weapon" and "armour". From the league's catalog and `/v1/bases`.
    pub async fn unique_classes(&self, league: &str, cache_dir: &std::path::Path) -> Result<HashMap<String, (f32, f32)>> {
        #[derive(serde::Deserialize)]
        struct Catalog {
            items: Vec<Entry>,
        }
        #[derive(serde::Deserialize)]
        struct Entry {
            #[serde(default)]
            cat: String,
            base: Option<String>,
            ex: Option<f32>,
        }
        let bases = self.bases(cache_dir).await?;
        let resp = self
            .http
            .get(format!("{}/v1/{}/catalog", self.base, encode(league)))
            .header(reqwest::header::ACCEPT, "application/json")
            .timeout(Duration::from_secs(30))
            .send()
            .await?;
        if !resp.status().is_success() {
            bail!("catalog returned {}", resp.status());
        }
        let catalog: Catalog = resp.json().await?;
        let priced = catalog.items.into_iter().filter(|e| e.cat.starts_with("Unique")).filter_map(|e| {
            let class = bases.get(e.base.as_deref()?)?.c.clone();
            Some((class, e.ex.filter(|v| *v > 0.0)?))
        });
        Ok(class_values(priced))
    }

    /// Every equipment base's picture, size and class (`/v1/bases`), kept on disk and refreshed
    /// at most once a day; also kept in memory for [`PriceApi::bases_now`].
    pub async fn bases(&self, cache_dir: &std::path::Path) -> Result<Arc<HashMap<String, Art>>> {
        let file = cache_dir.join("bases.json");
        let fresh = std::fs::metadata(&file)
            .and_then(|m| m.modified())
            .is_ok_and(|t| t.elapsed().unwrap_or_default() < Duration::from_secs(86_400));
        // What is in memory is what is on disk: only the lines below write that file.
        if fresh && let Some(held) = BASES.lock().unwrap().clone() {
            return Ok(held);
        }
        let read = || -> Option<HashMap<String, Art>> { serde_json::from_slice(&std::fs::read(&file).ok()?).ok() };
        let map = match (fresh, read()) {
            (true, Some(map)) => map,
            (_, cached) => {
                let fetched = async {
                    let resp = self.http.get(format!("{}/v1/bases", self.base)).timeout(Duration::from_secs(30)).send().await?;
                    if !resp.status().is_success() {
                        bail!("bases returned {}", resp.status());
                    }
                    Ok::<_, anyhow::Error>(resp.bytes().await?)
                }
                .await;
                match fetched.and_then(|b| Ok((serde_json::from_slice::<HashMap<String, Art>>(&b)?, b))) {
                    Ok((map, bytes)) => {
                        write_whole(&file, &bytes).ok();
                        map
                    }
                    Err(err) => cached.ok_or(err)?,
                }
            }
        };
        let map = Arc::new(map);
        *BASES.lock().unwrap() = Some(map.clone());
        Ok(map)
    }

    /// The base list if it is already in memory, or on disk (read once): no network.
    pub fn bases_now(cache_dir: &std::path::Path) -> Option<Arc<HashMap<String, Art>>> {
        let mut held = BASES.lock().unwrap();
        if held.is_none() {
            let map: HashMap<String, Art> = serde_json::from_slice(&std::fs::read(cache_dir.join("bases.json")).ok()?).ok()?;
            *held = Some(Arc::new(map));
        }
        held.clone()
    }

    /// Unique items' pictures and sizes by name, from the league's catalog (cached a day).
    pub async fn unique_art(&self, league: &str, cache_dir: &std::path::Path) -> Result<HashMap<String, Art>> {
        let file = cache_dir.join(format!("uniques2-{:016x}.json", sigil_proto::item_id(league).0));
        let fresh = std::fs::metadata(&file)
            .and_then(|m| m.modified())
            .is_ok_and(|t| t.elapsed().unwrap_or_default() < Duration::from_secs(86_400));
        let read = || -> Option<HashMap<String, Art>> { serde_json::from_slice(&std::fs::read(&file).ok()?).ok() };
        if fresh && let Some(map) = read() {
            return Ok(map);
        }
        #[derive(serde::Deserialize)]
        struct Catalog {
            items: Vec<Entry>,
        }
        #[derive(serde::Deserialize)]
        struct Entry {
            name: String,
            #[serde(default)]
            cat: String,
            icon: Option<String>,
            #[serde(default)]
            w: u8,
            #[serde(default)]
            h: u8,
            #[serde(default)]
            base: Option<String>,
        }
        let fetched = async {
            let resp = self
                .http
                .get(format!("{}/v1/{}/catalog", self.base, encode(league)))
                .header(reqwest::header::ACCEPT, "application/json")
                .timeout(Duration::from_secs(30))
                .send()
                .await?;
            if !resp.status().is_success() {
                bail!("catalog returned {}", resp.status());
            }
            Ok::<_, anyhow::Error>(resp.json::<Catalog>().await?)
        }
        .await;
        match fetched {
            Ok(catalog) => {
                let map: HashMap<String, Art> = catalog
                    .items
                    .into_iter()
                    .filter(|e| e.cat.starts_with("Unique"))
                    .filter_map(|e| Some((e.name, Art { icon: e.icon?, w: e.w.max(1), h: e.h.max(1), c: e.cat, b: e.base.unwrap_or_default() })))
                    .collect();
                write_whole(&file, &serde_json::to_vec(&map).unwrap_or_default()).ok();
                Ok(map)
            }
            Err(err) => read().ok_or(err),
        }
    }

    /// The uniques an unidentified one of this base can turn out to be, dearest first.
    pub async fn uniques_on(&self, league: &str, base: &str, cache_dir: &std::path::Path) -> Vec<(String, f32)> {
        let Ok(all) = self.unique_art(league, cache_dir).await else { return Vec::new() };
        let names: Vec<&String> = all.iter().filter(|(_, art)| art.b == base).map(|(name, _)| name).collect();
        let prices = self.prices_of(league, names.iter().map(|n| n.as_str())).await;
        let mut out: Vec<(String, f32)> = names.into_iter().filter_map(|n| Some((n.clone(), *prices.get(n.as_str())?))).collect();
        out.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        out
    }

    /// The prices of a few things by name, in exalted: from memory, or asked for in one go.
    pub async fn prices_of<'a>(&self, league: &str, names: impl Iterator<Item = &'a str>) -> HashMap<&'a str, f32> {
        let names: Vec<(&str, ItemId)> = names.map(|n| (n, sigil_proto::item_id(n))).collect();
        let ids: Vec<ItemId> = names.iter().map(|(_, id)| *id).collect();
        let (_, ask) = self.cached(league, &ids);
        if !ask.is_empty()
            && let Err(err) = self.fetch(league, &ask).await
        {
            tracing::debug!(%err, "no prices for what is in the item");
        }
        let (known, _) = self.cached(league, &ids);
        names.into_iter().filter_map(|(n, id)| Some((n, known.get(&id)?.exalted))).collect()
    }

    /// What one of each rune, soul core and idol adds, per kind of item (from the league's
    /// details: `"Martial Weapon: Adds 13 to 16 Fire Damage"`), to count identical runes the
    /// game merged into one line. Kept on disk and refreshed at most once a day.
    pub async fn socketable_effects(&self, league: &str, cache_dir: &std::path::Path) -> Result<Vec<sigil_item::Socketable>> {
        let file = cache_dir.join(format!("socketable-effects-{:016x}.json", sigil_proto::item_id(league).0));
        let fresh = std::fs::metadata(&file)
            .and_then(|m| m.modified())
            .is_ok_and(|t| t.elapsed().unwrap_or_default() < Duration::from_secs(86_400));
        let cached = || -> Option<Vec<(String, Vec<String>)>> { serde_json::from_slice(&std::fs::read(&file).ok()?).ok() };
        let to_list = |v: Vec<(String, Vec<String>)>| {
            v.into_iter().map(|(name, effects)| sigil_item::Socketable { name, effects }).collect::<Vec<_>>()
        };
        if fresh {
            if let Some(v) = cached() {
                return Ok(to_list(v));
            }
        }
        #[derive(serde::Deserialize)]
        struct Details {
            #[serde(default)]
            e: Vec<String>,
        }
        let fetched = async {
            let names = self.socketable_icons(league, cache_dir).await?;
            let resp = self
                .http
                .get(format!("{}/v1/{}/details", self.base, encode(league)))
                .header(reqwest::header::ACCEPT, "application/json")
                .timeout(Duration::from_secs(30))
                .send()
                .await?;
            if !resp.status().is_success() {
                bail!("details returned {}", resp.status());
            }
            let details: HashMap<String, Details> = resp.json().await?;
            let mut out: Vec<(String, Vec<String>)> = names
                .into_keys()
                .filter_map(|name| {
                    let d = details.get(&format!("{:016x}", sigil_proto::item_id(&name).0))?;
                    (!d.e.is_empty()).then(|| (name, d.e.clone()))
                })
                .collect();
            out.sort();
            Ok::<_, anyhow::Error>(out)
        }
        .await;
        match fetched {
            Ok(v) => {
                write_whole(&file, &serde_json::to_vec(&v).unwrap_or_default()).ok();
                Ok(to_list(v))
            }
            Err(err) => cached().map(to_list).ok_or(err),
        }
    }

    /// What the game's words mean (see `keywords`). Kept on disk and refreshed at most once a day.
    pub async fn keywords(&self, cache_dir: &std::path::Path) -> Option<crate::keywords::Keywords> {
        let file = cache_dir.join("keywords.json");
        let fresh = std::fs::metadata(&file)
            .and_then(|m| m.modified())
            .is_ok_and(|t| t.elapsed().unwrap_or_default() < Duration::from_secs(86_400));
        let cached = || serde_json::from_slice(&std::fs::read(&file).ok()?).ok();
        if fresh && let Some(known) = cached() {
            return Some(known);
        }
        let fetched = async {
            let resp = self.http.get(format!("{}/v1/keywords", self.base)).timeout(Duration::from_secs(10)).send().await.ok()?;
            let body = resp.error_for_status().ok()?.bytes().await.ok()?;
            let known = serde_json::from_slice(&body).ok()?;
            write_whole(&file, &body).ok();
            Some(known)
        };
        match fetched.await {
            Some(known) => Some(known),
            None => cached(),
        }
    }

    /// Icon URLs of socketable items (runes, soul cores, idols) and of the emotions that anoint
    /// an amulet by name, from the league's
    /// catalog. Kept on disk next to icons.bin and refreshed at most once a day.
    pub async fn socketable_icons(&self, league: &str, cache_dir: &std::path::Path) -> Result<HashMap<String, String>> {
        let file = cache_dir.join(format!("socketables2-{:016x}.json", sigil_proto::item_id(league).0));
        let fresh = std::fs::metadata(&file)
            .and_then(|m| m.modified())
            .is_ok_and(|t| t.elapsed().unwrap_or_default() < Duration::from_secs(86_400));
        let cached = || -> Option<HashMap<String, String>> { serde_json::from_slice(&std::fs::read(&file).ok()?).ok() };
        if fresh {
            if let Some(map) = cached() {
                return Ok(map);
            }
        }
        #[derive(serde::Deserialize)]
        struct Catalog {
            items: Vec<Entry>,
        }
        #[derive(serde::Deserialize)]
        struct Entry {
            name: String,
            #[serde(default)]
            cat: String,
            icon: Option<String>,
        }
        let fetched = async {
            let resp = self
                .http
                .get(format!("{}/v1/{}/catalog", self.base, encode(league)))
                .header(reqwest::header::ACCEPT, "application/json")
                .timeout(Duration::from_secs(30))
                .send()
                .await?;
            if !resp.status().is_success() {
                bail!("catalog returned {}", resp.status());
            }
            Ok::<_, anyhow::Error>(resp.json::<Catalog>().await?)
        }
        .await;
        match fetched {
            Ok(catalog) => {
                let map: HashMap<String, String> = catalog
                    .items
                    .into_iter()
                    .filter(|e| matches!(e.cat.as_str(), "Runes" | "SoulCores" | "Idols" | "Delirium"))
                    .filter_map(|e| Some((e.name, e.icon?)))
                    .collect();
                write_whole(&file, &serde_json::to_vec(&map).unwrap_or_default()).ok();
                Ok(map)
            }
            Err(err) => cached().ok_or(err),
        }
    }

    /// The pictures of the Divine, Exalted and Chaos Orbs, for the buttons that choose a
    /// currency. Looked up in the catalog once, then read from `cache_dir/icons/`.
    pub async fn orb_icons(&self, league: &str, cache_dir: &std::path::Path) -> [Option<std::path::PathBuf>; 3] {
        let found = self.named_icons(league, cache_dir, &["Divine Orb", "Exalted Orb", "Chaos Orb"]).await;
        <[Option<std::path::PathBuf>; 3]>::try_from(found).unwrap_or([None, None, None])
    }

    /// The pictures of currency items by name, in the order asked. While one is missing, the
    /// catalog is asked for it again only after a wait that grows with each failure.
    pub async fn named_icons(&self, league: &str, cache_dir: &std::path::Path, names: &[&str]) -> Vec<Option<std::path::PathBuf>> {
        let file = |name: &str| cache_dir.join("icons").join(format!("orb-{}.png", name.split(' ').next().unwrap_or(name).to_ascii_lowercase()));
        let missing = || names.iter().any(|n| !file(n).exists());
        if missing() {
            // Held while asking, so that a second caller waits for the pictures and does not
            // ask for them too.
            let mut failed = self.pictures_failed.lock().await;
            let last = *failed;
            if missing() && last.is_none_or(|(at, wait)| at.elapsed() >= wait) {
                let started = Instant::now();
                #[derive(serde::Deserialize)]
                struct Catalog {
                    items: Vec<Entry>,
                }
                #[derive(serde::Deserialize)]
                struct Entry {
                    name: String,
                    icon: Option<String>,
                }
                let catalog = async {
                    let resp = self
                        .http
                        .get(format!("{}/v1/{}/catalog", self.base, encode(league)))
                        .header(reqwest::header::ACCEPT, "application/json")
                        .timeout(Duration::from_secs(30))
                        .send()
                        .await
                        .ok()?;
                    resp.json::<Catalog>().await.ok()
                }
                .await;
                for e in catalog.map(|c| c.items).unwrap_or_default() {
                    if let (true, Some(url)) = (names.contains(&e.name.as_str()), &e.icon)
                        && let Ok(cached) = self.icon_file(url, cache_dir).await
                        && let Ok(bytes) = std::fs::read(cached)
                    {
                        write_whole(&file(&e.name), &bytes).ok();
                    }
                }
                *failed = missing().then(|| (started, next_wait(last.map(|(_, wait)| wait))));
            }
        }
        names.iter().map(|n| Some(file(n)).filter(|f| f.exists())).collect()
    }

    /// An icon image, downloaded once into `cache_dir/icons/` and read from there afterwards.
    pub async fn icon_file(&self, url: &str, cache_dir: &std::path::Path) -> Result<std::path::PathBuf> {
        let ext = if url.ends_with(".webp") { "webp" } else { "png" };
        let dir = cache_dir.join("icons");
        let path = dir.join(format!("{:016x}.{ext}", sigil_proto::item_id(url).0));
        if path.exists() {
            return Ok(path);
        }
        let resp = self.http.get(url).timeout(Duration::from_secs(20)).send().await?;
        if !resp.status().is_success() {
            bail!("icon returned {}", resp.status());
        }
        let bytes = resp.bytes().await?;
        // Another caller may have written the same picture and have it open.
        if let Err(err) = write_whole(&path, &bytes)
            && !path.exists()
        {
            return Err(err.into());
        }
        Ok(path)
    }

    pub async fn history(&self, league: &str, item: ItemId) -> Result<Option<History>> {
        let path = format!("/v1/{}/h/{:016x}", encode(league), item.0);
        Ok(match self.get(&path).await? {
            Some(bytes) => Some(sigil_proto::decode(&bytes)?),
            None => None,
        })
    }
}

pub(crate) fn encode(segment: &str) -> String {
    segment
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

#[cfg(test)]
mod live_api_tests {
    use super::*;

    /// Against a running API: `SIGIL_TEST_API=http://127.0.0.1:8788 cargo test -p sigil shared_check -- --ignored`.
    #[tokio::test]
    #[ignore]
    async fn report_then_read_back() {
        let Ok(base) = std::env::var("SIGIL_TEST_API") else { return };
        let api = PriceApi::new(&base, "sigil-test").unwrap();
        let body = serde_json::json!({ "query": { "status": { "option": "securable" }, "type": "Breach Tablet" }, "sort": { "price": "asc" } });
        let key = sigil_trade::check_key("Standard", &body);
        assert!(api.shared_check("Standard", &key).await.is_none(), "nothing shared yet");
        api.report_check("Standard", &key, &CheckReport::of(Some(42.0), 7, &[40.0, 42.0, 50.0])).await;
        let hit = api.shared_check("Standard", &key).await.expect("the report is served");
        assert_eq!((hit.estimate_ex, hit.listed, hit.reports), (Some(42.0), 7, 1));
        assert_eq!(hit.prices_ex, [40.0, 42.0, 50.0]);
        assert_eq!(hit.minutes_ago(), 0);
    }

    /// Against the live API: `SIGIL_TEST_API=https://poe2.pbcv.dev cargo test -p sigil unique_classes -- --ignored --nocapture`.
    #[tokio::test]
    #[ignore]
    async fn unique_classes_from_the_live_catalog() {
        let Ok(base) = std::env::var("SIGIL_TEST_API") else { return };
        let api = PriceApi::new(&base, "sigil-test").unwrap();
        let dir = std::env::temp_dir().join(format!("sigil-test-{}", std::process::id()));
        let values = api.unique_classes("Conquerors of Wraeclast", &dir).await.unwrap();
        for class in ["ring", "belt", "amulet", "jewellery"] {
            let (usual, best) = values[class];
            println!("{class}: usual {usual} ex, best {best} ex");
            assert!(usual > 0.0 && best >= usual);
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Against the live API: `SIGIL_TEST_API=https://poe2.pbcv.dev cargo test -p sigil merged_runes -- --ignored`.
    #[tokio::test]
    #[ignore]
    async fn merged_runes_from_live_effects() {
        let Ok(base) = std::env::var("SIGIL_TEST_API") else { return };
        let api = PriceApi::new(&base, "sigil-test").unwrap();
        let dir = std::env::temp_dir().join(format!("sigil-test-{}", std::process::id()));
        let effects = api.socketable_effects("Conquerors of Wraeclast", &dir).await.unwrap();
        assert!(effects.len() > 100, "runes, soul cores and idols: {}", effects.len());
        let text = "Item Class: Crossbows\nRarity: Rare\nHorror Core\nPiercing Crossbow\n--------\nSockets: S S \n--------\nItem Level: 79\n--------\nAdds 26 to 32 Fire Damage (rune)\n";
        let item = sigil_item::parse(text).unwrap();
        assert_eq!(item.socketed_with(&effects), vec![Some("Greater Desert Rune".to_owned()); 2]);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Against an API with `/v1/bases`: `SIGIL_TEST_API=http://127.0.0.1:8788
    /// SIGIL_TEST_CATALOG_API=https://poe2.pbcv.dev cargo test -p sigil pictures -- --ignored`.
    #[tokio::test]
    #[ignore]
    async fn pictures_for_bases_uniques_and_runes() {
        let Ok(base) = std::env::var("SIGIL_TEST_API") else { return };
        let api = PriceApi::new(&base, "sigil-test").unwrap();
        let dir = std::env::temp_dir().join(format!("sigil-pictures-{}", std::process::id()));
        let bases = api.bases(&dir).await.unwrap();
        assert!(bases.len() > 300, "equipment bases: {}", bases.len());
        let crossbow = &bases["Piercing Crossbow"];
        assert_eq!((crossbow.w, crossbow.h), (2, 4));
        let file = api.icon_file(&crossbow.icon, &dir).await.unwrap();
        assert!(std::fs::metadata(&file).unwrap().len() > 1000);
        assert!(PriceApi::bases_now(&dir).is_some_and(|b| b.contains_key("Sapphire Ring")));
        // Catalogs (uniques, runes) from another API if given: a fresh local one has no poe.ninja data yet.
        let api = std::env::var("SIGIL_TEST_CATALOG_API").map_or(api, |b| PriceApi::new(&b, "sigil-test").unwrap());
        let league = "Conquerors of Wraeclast";
        let uniques = api.unique_art(league, &dir).await.unwrap();
        let (name, art) = uniques.iter().next().expect("uniques in the catalog");
        assert!(api.icon_file(&art.icon, &dir).await.is_ok(), "picture of {name}");
        let runes = api.socketable_icons(league, &dir).await.unwrap();
        let rune = api.icon_file(&runes["Greater Desert Rune"], &dir).await.unwrap();
        assert!(std::fs::metadata(&rune).unwrap().len() > 500);
        std::fs::remove_dir_all(&dir).ok();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_price_past_its_time_is_known_and_asked_for_again() {
        let api = PriceApi::new("http://127.0.0.1:1", "sigil-test").unwrap();
        let price = |item| Price { item, exalted: 2.0, divine: 0.01, volume: 1, change: 0.0, source: sigil_proto::Source::Exchange, as_of: 0 };
        let (fresh, old, none, unseen) = (ItemId(1), ItemId(2), ItemId(3), ItemId(4));
        // A machine started under a quarter hour ago has no such moment to name.
        let Some(past) = Instant::now().checked_sub(CACHE_FOR) else { return };
        {
            let mut cache = api.prices.lock().unwrap();
            cache.insert(("L".to_owned(), fresh), (Instant::now(), Some(price(fresh))));
            cache.insert(("L".to_owned(), old), (past, Some(price(old))));
            cache.insert(("L".to_owned(), none), (Instant::now(), None));
        }
        let (known, ask) = api.cached("L", &[fresh, old, none, unseen]);
        assert!(known.len() == 2 && known.contains_key(&fresh) && known.contains_key(&old));
        assert_eq!(ask, [old, unseen]);
        // The server did not answer for one of them a moment ago: it is let be for now.
        api.failed.lock().unwrap().insert(("L".to_owned(), old), Instant::now());
        let (known, ask) = api.cached("L", &[old, unseen]);
        assert!(known.contains_key(&old));
        assert_eq!(ask, [unseen]);
    }

    #[test]
    fn the_wait_for_pictures_doubles_up_to_an_hour() {
        let mut wait = None;
        let waits: Vec<u64> = (0..8)
            .map(|_| {
                let next = next_wait(wait);
                wait = Some(next);
                next.as_secs()
            })
            .collect();
        assert_eq!(waits, [60, 120, 240, 480, 960, 1920, 3600, 3600]);
    }
}
