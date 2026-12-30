//! The screen price layer: a price under every recognised item in the Ritual window, the
//! inventory and stash tabs, drawn in a click-through window over the game.
//!
//! A background thread captures the game's client area (only while the game is in front, about
//! twice a second, and skips frames where nothing changed), finds the grids and recognises the
//! items by their icons (`sigil-vision`). The UI thread turns what it finds into labels: a tiny
//! pixel-font price in the top-right corner of each item and a border in its price-tier colour
//! (half transparent, on the game's slot). Prices it has are drawn at once; the others are
//! asked for in one request and drawn when they come. The window is only touched when a label
//! changed (see `labels`), and is excluded from screen captures or the game is read from its
//! own window, so the scanner never sees Sigil's labels.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU8, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use gpui::{App, AsyncApp};
use sigil_proto::{ItemId, Price, Tier, item_id};
use sigil_trade::TradeStatus;
use sigil_vision::{Catalog, Grid, Icon, Image, Memory};
use tokio::sync::mpsc::UnboundedSender;

use crate::Services;
use crate::config::PriceUnit;
use crate::labels::{Label, Layer, columns};

/// One recognised item on screen, in physical pixels of the game's client area.
#[derive(Debug, Clone)]
struct Seen {
    rect: (f32, f32, f32, f32),
    cell: f32,
    /// The item, and every item drawn with the same picture (Greater/Perfect variants).
    items: Vec<ItemId>,
    /// Where it is (`IN_INVENTORY`…), 0 when that was not worked out.
    place: u8,
    /// How many of the item the label prices (a reward list's "3x Exalted Orb"); 1 on items.
    qty: f32,
}

/// What the scanner found in one frame.
#[derive(Clone)]
struct Scene {
    game: sigil_overlay_win::Rect,
    /// Where the mouse was as the frame was taken (screen).
    cursor: Option<(i32, i32)>,
    /// There are items on screen, in a window or as a tooltip: a price check may be asked for
    /// at any moment.
    checkable: bool,
    seen: Vec<Seen>,
    /// An open tablet or waystone tooltip.
    tooltip: Option<TipSeen>,
    /// Tablets and waystones priced while hovered, still in their slot: (rect, cell, search key).
    pinned: Vec<((f32, f32, f32, f32), f32, String)>,
    /// Items a price check priced: (rect, cell, exalted value, in an equipment slot).
    equipped: Vec<((f32, f32, f32, f32), f32, f64, bool)>,
    /// Cards of the uniques collection tab: (picture area, cell, the title as read).
    cards: Vec<((f32, f32, f32, f32), f32, String, u8)>,
    /// Reward rows that give a random unique of a class: (label place, cell, class key).
    classes: Vec<((f32, f32, f32, f32), f32, String)>,
    /// Where the stack size of an item ends, by the item's top-left corner: `(x, y, end)`.
    /// A price that would run into it ("1940") is written without its trend mark.
    crowded: Vec<(f32, f32, f32)>,
}

impl Scene {
    fn empty(game: sigil_overlay_win::Rect) -> Self {
        Self {
            game,
            cursor: None,
            checkable: false,
            seen: Vec::new(),
            tooltip: None,
            pinned: Vec::new(),
            equipped: Vec::new(),
            cards: Vec::new(),
            classes: Vec::new(),
            crowded: Vec::new(),
        }
    }

    /// Whether anything on screen gets a label, or may once its price is known.
    fn has_any(&self) -> bool {
        !self.seen.is_empty()
            || self.tooltip.is_some()
            || !self.pinned.is_empty()
            || !self.equipped.is_empty()
            || !self.cards.is_empty()
            || !self.classes.is_empty()
    }
}

/// An equipped item priced by a price check. Its mods set its price, and only the copied text
/// has them, so the price is the last check's; it stays while the slot looks the same.
#[derive(serde::Serialize, serde::Deserialize)]
struct Equip {
    slot: usize,
    exalted: f64,
    look: Option<[u8; 16]>,
    /// The league the price is of. Empty in files from before it was kept: shown in any.
    #[serde(default)]
    league: String,
}

/// The equipment slots, in inventory cells from the top-left of the 12×5 inventory grid:
/// (x, y, width, height). Measured on the game's own layout, which scales with the cell.
const EQUIP_SLOTS: [(f32, f32, f32, f32); 15] = [
    (1.08, -8.91, 2.0, 4.0), // main hand
    (8.96, -8.91, 2.0, 4.0), // off hand
    (5.02, -9.14, 2.0, 2.0), // helmet
    (5.02, -6.90, 2.0, 3.0), // body armour
    (2.55, -4.67, 2.0, 2.0), // gloves
    (7.47, -4.67, 2.0, 2.0), // boots
    (5.02, -3.66, 2.0, 1.0), // belt
    (3.54, -5.91, 1.0, 1.0), // left ring
    (7.47, -5.91, 1.0, 1.0), // right ring
    (7.47, -7.16, 1.0, 1.0), // amulet
    (3.06, -2.41, 1.0, 2.0), // life flask
    (8.01, -2.41, 1.0, 2.0), // mana flask
    (4.52, -1.91, 1.0, 1.0), // charms
    (5.52, -1.91, 1.0, 1.0),
    (6.52, -1.91, 1.0, 1.0),
];

fn equip_file() -> std::path::PathBuf {
    crate::config::dir().join("equipped.json")
}

/// Price checks that gave a value: where the mouse was (screen) and the exalted value.
static CHECKED: std::sync::Mutex<Vec<((i32, i32), f64)>> = std::sync::Mutex::new(Vec::new());

/// A price check at screen `at` valued the item at `exalted`: if it is an equipped item, the
/// price goes on its slot.
pub fn pin_checked(at: (i32, i32), exalted: f64) {
    note(&CHECKED, (at, exalted));
}

/// Leave something for the scanner. With the prices on items switched off there is none to
/// pick it up: only the newest few are kept.
fn note<T>(list: &std::sync::Mutex<Vec<T>>, entry: T) {
    let mut list = list.lock().unwrap_or_else(|e| e.into_inner());
    if list.len() >= 16 {
        list.remove(0);
    }
    list.push(entry);
}

/// Tooltips priced while the mouse was on them: where the mouse was (screen) and the value.
static TIP_AT: std::sync::Mutex<Vec<((i32, i32), f64)>> = std::sync::Mutex::new(Vec::new());

/// The tooltip under the mouse at screen `at` was valued at `exalted`: on a piece of worn
/// gear the price stays on its slot, as after a price check. No key needs pressing.
fn pin_hovered(at: (i32, i32), exalted: f64) {
    let mut hovered = TIP_AT.lock().unwrap_or_else(|e| e.into_inner());
    hovered.clear();
    hovered.push((at, exalted));
}

/// A slot whose item was priced from its tooltip. The price stays on it until the slot's
/// picture changes (`hash` is taken once the mouse has left, since hovering tints the slot).
struct Pin {
    rect: (f32, f32, f32, f32),
    cell: f32,
    key: String,
    /// Coarse picture of the slot (4×4 mean brightness, inside the slot frame), taken once the
    /// mouse is off it; the price stays while the slot still looks like that.
    look: Option<[u8; 16]>,
    /// The same picture taken while the mouse was on the slot. Should the first look taken
    /// after the mouse left be of another item (the tab was changed at once), the price goes.
    hover: Option<[u8; 16]>,
    /// A quest item found by a price check: the slot gets no label at all.
    quest: bool,
}

/// A tablet or waystone tooltip on screen: its title bar (physical pixels in the game's client
/// area) and the search for its price.
#[derive(Clone)]
struct TipSeen {
    title: (f32, f32, f32, f32),
    query: crate::tooltip::Query,
}

/// What prices are for: the league, and which listings a search asks for.
type Market = (String, &'static str);

enum Msg {
    Scene(Scene),
    /// A tooltip search finished: what it was for, its key, the estimated exalted value
    /// (`None`: no listings or failed), and when it failed, how soon to try again.
    Priced(Market, String, Option<f64>, Option<Duration>),
    /// The prices asked for have come, or (`false`) the server did not answer.
    Prices(bool),
    /// The names of a league's uniques, with their letters only.
    Uniques(String, Option<Vec<(String, ItemId)>>),
    /// What a random unique of each class is worth in a league.
    Classes(String, Option<HashMap<String, (f32, f32)>>),
    /// Time to ask again for what could not be had.
    Again,
}

enum Tip {
    /// Its search started then.
    Pending(Instant),
    Done { exalted: Option<f64>, failed: bool, retry: Duration, at: Instant },
}

impl Tip {
    /// Whether to search (again).
    fn stale(&self) -> bool {
        match self {
            Tip::Pending(since) => since.elapsed() > TIP_LOST,
            Tip::Done { retry, at, .. } => at.elapsed() > *retry,
        }
    }
}

/// Tooltip prices are kept this long; failed searches are retried after a minute.
const TIP_FRESH: Duration = Duration::from_secs(15 * 60);
/// Searches of the trade site's longer windows kept for the price checks the player asks for.
const TIP_RESERVE: u32 = 4;
const TIP_RETRY: Duration = Duration::from_secs(60);
/// A search that has not come back after this long never will.
const TIP_LOST: Duration = Duration::from_secs(5 * 60);
/// Past this many tooltip prices the old ones are dropped.
const TIPS_KEPT: usize = 256;

/// Something a league's labels need besides prices. Asked for when first needed, again once
/// it is old, and after a growing wait when no answer came.
struct Lookup<T> {
    league: String,
    value: Option<T>,
    /// When to ask next; `None` while an answer is on its way.
    ask_at: Option<Instant>,
    wait: Duration,
}

impl<T> Lookup<T> {
    const FIRST_WAIT: Duration = Duration::from_secs(5);

    fn new(league: String) -> Self {
        Self { league, value: None, ask_at: Some(Instant::now()), wait: Self::FIRST_WAIT }
    }

    /// Whether the caller has to ask now, and bring the answer to `take`.
    fn wanted(&mut self, league: &str) -> bool {
        if self.league != league {
            *self = Self::new(league.to_owned());
        }
        self.ask_at.take_if(|at| *at <= Instant::now()).is_some()
    }

    /// The answer, or none: then how long to wait before asking again.
    fn take(&mut self, league: &str, value: Option<T>, fresh_for: Duration) -> Option<Duration> {
        if self.league != league {
            return None;
        }
        let (keep, retry) = if value.is_some() {
            self.value = value;
            self.wait = Self::FIRST_WAIT;
            (fresh_for, None)
        } else {
            let wait = self.wait;
            self.wait = (wait * 2).min(Duration::from_secs(600));
            (wait, Some(wait))
        };
        self.ask_at = Some(Instant::now() + keep);
        retry
    }
}

/// The UI thread's side: what is on screen, what is known about it, and its labels.
struct Board {
    services: Services,
    tx: UnboundedSender<Msg>,
    layer: Layer,
    /// `None` when nothing on screen gets a label.
    scene: Option<Scene>,
    /// There are items on screen that the player can check.
    checkable: bool,
    market: Market,
    tips: HashMap<String, Tip>,
    /// Where the mouse was when each tooltip was last seen (screen).
    tip_at: HashMap<String, (i32, i32)>,
    /// Unique names, to tell which unique a card's title is.
    uniques: Lookup<Vec<(String, ItemId)>>,
    /// For reward lists.
    classes: Lookup<HashMap<String, (f32, f32)>>,
    /// A request for prices is on its way.
    asking: bool,
}

impl Board {
    fn new(services: Services, tx: UnboundedSender<Msg>) -> Self {
        let league = services.league();
        Self {
            services,
            tx,
            layer: Layer::default(),
            scene: None,
            checkable: false,
            market: (league.clone(), ""),
            tips: HashMap::new(),
            tip_at: HashMap::new(),
            uniques: Lookup::new(league.clone()),
            classes: Lookup::new(league),
            asking: false,
        }
    }

    /// Take in a message. What it changes is drawn by `refresh`.
    fn take(&mut self, msg: Msg) {
        match msg {
            Msg::Scene(scene) => {
                self.checkable = scene.checkable;
                // The price of the tooltip under the mouse belongs to the slot it is of.
                if let (Some(tip), Some(at)) = (&scene.tooltip, scene.cursor) {
                    let key = tip.query.key();
                    if let Some(Tip::Done { exalted: Some(exalted), failed: false, .. }) = self.tips.get(&key) {
                        pin_hovered(at, *exalted);
                    }
                    if self.tip_at.len() > 64 {
                        self.tip_at.clear();
                    }
                    self.tip_at.insert(key, at);
                }
                // A search finishing later must not bring back labels of a scene that is over.
                self.scene = scene.has_any().then_some(scene);
            }
            Msg::Priced(market, key, exalted, retry) => {
                // Prices of a league or of listings no longer chosen.
                if market != self.market {
                    return;
                }
                // The mouse may have moved on while the search ran: the price still belongs
                // to the slot the tooltip was on.
                if let (Some(exalted), Some(at)) = (exalted, self.tip_at.get(&key)) {
                    pin_hovered(*at, exalted);
                }
                if self.tips.len() >= TIPS_KEPT {
                    self.tips.retain(|_, tip| !tip.stale());
                }
                let failed = retry.is_some();
                self.tips.insert(key, Tip::Done { exalted, failed, retry: retry.unwrap_or(TIP_FRESH), at: Instant::now() });
                self.look_again(retry);
            }
            Msg::Prices(came) => {
                self.asking = false;
                self.look_again((!came).then_some(crate::api::RETRY_AFTER));
            }
            Msg::Uniques(league, names) => {
                let retry = self.uniques.take(&league, names, Duration::from_secs(86_400));
                self.look_again(retry);
            }
            Msg::Classes(league, values) => {
                let retry = self.classes.take(&league, values, Duration::from_secs(3600));
                self.look_again(retry);
            }
            Msg::Again => {}
        }
    }

    /// Something could not be had: come back to it then. A picture that stands still brings no
    /// new scene, and nothing else would ask again.
    fn look_again(&self, retry: Option<Duration>) {
        let Some(wait) = retry else { return };
        let tx = self.tx.clone();
        self.services.rt.spawn(async move {
            tokio::time::sleep(wait + Duration::from_secs(1)).await;
            tx.send(Msg::Again).ok();
        });
    }

    /// Bring the labels up to date, and have the graphics driver ready for a price window while
    /// there are items on screen.
    fn refresh(&mut self, cx: &mut AsyncApp) {
        self.draw(cx);
        cx.update(|cx| crate::gpu::expect(cx, self.checkable));
    }

    /// The labels, from everything known; what is missing is asked for.
    fn draw(&mut self, cx: &mut AsyncApp) {
        let (status, tooltips, share, unit) = cx.update(|cx| {
            let c = &cx.global::<crate::settings::Settings>().0;
            (c.trade_status, c.hover_prices, c.share_checks, c.price_unit)
        });
        // Prices are per league and listing status: a change makes them all stale.
        let market = (self.services.league(), status.id());
        if self.market != market {
            self.tips.clear();
            self.market = market;
        }
        let Some(mut scene) = self.scene.take() else {
            self.layer.clear();
            return;
        };
        self.name_cards(&mut scene);
        if !scene.classes.is_empty() && self.classes.wanted(&self.market.0) {
            let (api, league, tx) = (self.services.api.clone(), self.market.0.clone(), self.tx.clone());
            self.services.rt.spawn(async move {
                let values = api.unique_classes(&league, &crate::config::dir()).await;
                let values = values.inspect_err(|err| tracing::warn!(%err, "no prices by unique class")).ok();
                tx.send(Msg::Classes(league, values)).ok();
            });
        }
        if tooltips && let Some(tip) = &scene.tooltip {
            self.price_tip(&tip.query, status, share);
        }

        let mut ids: Vec<ItemId> = scene.seen.iter().flat_map(|s| s.items.iter().copied()).collect();
        // Rates for the label's currency.
        ids.extend([item_id("Divine Orb"), item_id("Chaos Orb")]);
        ids.sort_unstable_by_key(|i| i.0);
        ids.dedup();
        let (prices, missing) = self.services.api.cached(&self.market.0, &ids);
        self.ask(missing);

        let mut labels = build_labels(&scene, &prices, unit);
        labels.extend(tooltip_label(&scene, &self.tips, &prices, unit));
        labels.extend(pinned_labels(&scene, &self.tips, &prices, unit));
        labels.extend(equipped_labels(&scene, &prices, unit));
        labels.extend(class_labels(&scene, self.classes.value.as_ref(), &prices, unit));
        tracing::debug!(labels = labels.len(), "labels");
        self.layer.show(scene.game, labels, adopt);
        self.scene = Some(scene);
    }

    /// Ask the server for these prices, one request at a time.
    fn ask(&mut self, items: Vec<ItemId>) {
        if self.asking || items.is_empty() {
            return;
        }
        self.asking = true;
        let (api, league, tx) = (self.services.api.clone(), self.market.0.clone(), self.tx.clone());
        self.services.rt.spawn(async move {
            let done = api.fetch(&league, &items).await;
            if let Err(err) = &done {
                tracing::warn!(%err, "prices could not be loaded");
            }
            tx.send(Msg::Prices(done.is_ok())).ok();
        });
    }

    /// Turn the cards of the uniques tab into items, once the names of the uniques are known.
    fn name_cards(&mut self, scene: &mut Scene) {
        if scene.cards.is_empty() {
            return;
        }
        if self.uniques.wanted(&self.market.0) {
            let (api, league, tx) = (self.services.api.clone(), self.market.0.clone(), self.tx.clone());
            self.services.rt.spawn(async move {
                let art = api.unique_art(&league, &crate::config::dir()).await;
                let names = art.inspect_err(|err| tracing::warn!(%err, "no list of uniques")).ok();
                tx.send(Msg::Uniques(league, names.map(|art| art.keys().map(|n| (letters(n), item_id(n))).collect()))).ok();
            });
        }
        let Some(names) = &self.uniques.value else { return };
        for (rect, cell, title, place) in scene.cards.drain(..) {
            if let Some(id) = match_name(&title, names) {
                scene.seen.push(Seen { rect, cell, items: vec![id], place, qty: 1.0 });
            }
        }
    }

    /// Start the search for a tooltip that has no (fresh) price yet: one per item.
    fn price_tip(&mut self, query: &crate::tooltip::Query, status: TradeStatus, share: bool) {
        let key = query.key();
        if self.tips.get(&key).is_some_and(|tip| !tip.stale()) || (query.rare.is_none() && self.services.trade.is_none()) {
            return;
        }
        self.tips.insert(key.clone(), Tip::Pending(Instant::now()));
        let (services, tx, market, query) = (self.services.clone(), self.tx.clone(), self.market.clone(), query.clone());
        self.services.rt.spawn(async move {
            let (exalted, retry) = match (&query.rare, &services.trade) {
                (Some(rare), _) => price_rare(&services, &market.0, rare, status, share).await,
                (None, Some(trade)) => {
                    tracing::info!(kind = %query.kind, mods = query.filters.len(), "tooltip price search");
                    let mut body = query.body(status);
                    sigil_trade::reach::fit(&mut body);
                    let out = price_tooltip(&services, trade, &market.0, &body, share).await;
                    if let Err(err) = &out {
                        tracing::warn!(%err, "tooltip price search failed");
                    }
                    (out.as_ref().ok().and_then(|(value, _)| *value), out.err().map(|err| retry_in(&err)))
                }
                (None, None) => (None, Some(TIP_RETRY)),
            };
            tx.send(Msg::Priced(market, key, exalted, retry)).ok();
        });
    }
}

/// Held back by the trade site's limit: try again once it allows; other failures after a
/// minute.
fn retry_in(err: &anyhow::Error) -> Duration {
    match err.downcast_ref() {
        Some(sigil_trade::TradeError::RateLimited(d)) => (*d).clamp(Duration::from_secs(2), TIP_RETRY),
        _ => TIP_RETRY,
    }
}

/// What a rare is worth, in exalted, or how soon to try again: what players' searches of
/// similar items found; failing that, its own search, of which hovering starts one every few
/// seconds at most.
async fn price_rare(
    services: &Services,
    league: &str,
    rare: &crate::tooltip::RareTip,
    status: TradeStatus,
    share: bool,
) -> (Option<f64>, Option<Duration>) {
    const AGAIN: Duration = Duration::from_secs(10 * 60);
    let stats = services.stats.get();
    let band = stats.as_deref().and_then(|stats| rare.band(league, stats));
    let found = match &band {
        Some(band) => services.api.similar(league, band).await.filter(crate::api::Similar::agrees),
        None => None,
    };
    tracing::info!(base = %rare.base, ?band, found = found.is_some(), "rare tooltip estimate");
    if let Some(alike) = found {
        return (Some(alike.estimate_ex), None);
    }
    if services.trade.is_some() && stats.is_none() {
        // The list of mods is still on its way.
        return (None, Some(TIP_RETRY));
    }
    let search = services.trade.as_ref().zip(stats.as_deref().and_then(|stats| Some((rare.read(stats)?, stats))));
    let Some((trade, (mut item, stats))) = search else { return (None, Some(AGAIN)) };
    // The tooltip writes the base in capitals; the trade site wants its name. A base not
    // known (misread) is not searched at all.
    let known = crate::api::PriceApi::bases_now(&crate::config::dir()).and_then(|bases| {
        let (name, art) = bases.iter().find(|(name, _)| name.eq_ignore_ascii_case(&item.base))?;
        Some((name.clone(), crate::tooltip::class_of(&art.c)))
    });
    let Some((base, class)) = known else {
        tracing::info!(base = %item.base, "rare tooltip: base not known, no search");
        return (None, Some(AGAIN));
    };
    (item.base, item.class) = (base, class.to_owned());
    let any_base = sigil_trade::any_jewellery(&item);
    let item = sigil_trade::combined(&item);
    if let Some(wait) = hover_search_wait() {
        return (None, Some(wait));
    }
    // Items with at least 90% of each mod that tells this one apart: what the popup asks at
    // "-10%" with all of them ticked (a tooltip shows no tiers to choose by).
    let mut chosen: Vec<sigil_trade::ModFilter> =
        sigil_trade::identity(&item, stats).into_iter().map(|index| sigil_trade::as_much(&item, stats, index, sigil_trade::BROAD)).collect();
    sigil_trade::by_worth(&item, &mut chosen);
    let mut body = sigil_trade::build_query(&item, stats, &chosen, status);
    if let Some(kind) = any_base {
        sigil_trade::any_base(&mut body, kind);
    }
    // With some of its mods left out it is no search of the band, and an estimate only.
    let whole = sigil_trade::reach::fit(&mut body).is_empty();
    let band = band.filter(|_| whole);
    let mut out = price_tooltip(services, trade, league, &body, share).await;
    // Nothing listed has all of its mods: what items with all but one of them are listed
    // for. Shown as an estimate ("~"), and not filed as a search of similar items, which it
    // is not.
    let mut loose = false;
    if matches!(out, Ok((None, _)))
        // With under four mods, one fewer says too little.
        && whole
        && let Some(wider) = sigil_trade::all_but_one(&body, 4).filter(sigil_trade::reach::fits).or_else(|| one_less(&body))
    {
        loose = true;
        // A second search: it waits for its own turn, so hovering never sends more than one
        // search every 10 seconds.
        while let Some(wait) = hover_search_wait() {
            tokio::time::sleep(wait).await;
        }
        out = price_tooltip(services, trade, league, &wider, share).await.map(|(value, _)| (value, None));
    }
    tracing::info!(base = %rare.base, loose, value = ?out.as_ref().ok().and_then(|o| o.0), "rare tooltip search");
    match out {
        Ok((value, report)) => {
            if let (Some(report), Some(band), true) = (report, &band, share) {
                services.api.report_similar(league, band, &report).await;
            }
            (value, None)
        }
        Err(err) => {
            tracing::warn!(%err, "rare tooltip search failed");
            (None, Some(retry_in(&err)))
        }
    }
}

/// The search without the last of its mods, of four or more.
fn one_less(body: &serde_json::Value) -> Option<serde_json::Value> {
    sigil_trade::all_but_one(body, 4)?;
    let mut less = body.clone();
    sigil_trade::reach::give_up(&mut less).map(|_| less)
}

/// Start the scanner thread and the UI task that turns its scenes into labels.
pub fn start(cx: &mut App, services: Services) {
    let (tx, mut messages) = tokio::sync::mpsc::unbounded_channel::<Msg>();
    let (catalog_tx, catalog_rx) = mpsc::channel::<(Catalog, usize)>();

    // Icons: from the price API, cached on disk. Without them there is nothing to recognise,
    // so they are asked for until they come. A league or a patch brings new items while Sigil
    // keeps running: they are looked for now and then.
    {
        let api = services.api.clone();
        services.rt.spawn(async move {
            let mut patience = crate::Patience::starting(Duration::from_secs(5));
            let mut sent = None;
            loop {
                let checked = match api.icons(&crate::config::dir()).await {
                    Ok(icons) => {
                        if sent != Some(icons.stamp) {
                            sent = Some(icons.stamp);
                            let list: Vec<Icon> =
                                icons.set.icons.into_iter().map(|p| Icon { item: p.item.0, w: p.w, h: p.h, px: p.px }).collect();
                            tracing::info!(icons = list.len(), "icon fingerprints loaded");
                            catalog_tx.send((Catalog::new(&list), list.len())).ok();
                        }
                        icons.checked
                    }
                    Err(err) => {
                        tracing::warn!(%err, "no icon fingerprints: prices on items are off");
                        false
                    }
                };
                if checked {
                    patience = crate::Patience::starting(Duration::from_secs(5));
                    tokio::time::sleep(crate::LOOK_EVERY).await;
                } else {
                    patience.wait().await;
                }
            }
        });
    }

    {
        let (tx, services) = (tx.clone(), services.clone());
        std::thread::Builder::new()
            .name("sigil-vision".into())
            .spawn(move || scan_loop(catalog_rx, tx, || services.league()))
            .expect("vision thread");
    }

    cx.spawn(async move |cx: &mut AsyncApp| {
        let mut board = Board::new(services, tx);
        while let Some(msg) = messages.recv().await {
            // Whatever else has come meanwhile first: only the newest scene is drawn.
            board.take(msg);
            while let Ok(msg) = messages.try_recv() {
                board.take(msg);
            }
            board.refresh(cx);
        }
    })
    .detach();
}

/// Places whose labels the player turned off in Settings (a set bit hides that place).
static HIDDEN: AtomicU8 = AtomicU8::new(0);
/// Places whose labels are drawn only on the item under the mouse.
static HOVERED: AtomicU8 = AtomicU8::new(0);
const IN_INVENTORY: u8 = 1;
const IN_EQUIPMENT: u8 = 2;
const IN_STASH: u8 = 4;
const IN_GUILD_STASH: u8 = 8;
const IN_OTHER: u8 = 16;
/// Marks a row of a reward list (with `IN_OTHER`): text, not an item in a slot.
const LISTED: u8 = 32;
/// With `LISTED`: the label starts at the rect's left edge (after the row's text and
/// picture) instead of ending at its right edge.
const AFTER: u8 = 64;

/// Apply the "labels in …" switches of the settings.
pub fn set_label_places(c: &crate::config::Config) {
    use crate::config::Show;
    let places = [
        (c.labels_inventory, IN_INVENTORY),
        (c.labels_equipment, IN_EQUIPMENT),
        (c.labels_stash, IN_STASH),
        (c.labels_guild_stash, IN_GUILD_STASH),
        (c.labels_other, IN_OTHER),
    ];
    let bits = |mode: Show| places.iter().filter(|(m, _)| *m == mode).fold(0, |acc, (_, b)| acc | b);
    HIDDEN.store(bits(Show::Off), Ordering::Relaxed);
    HOVERED.store(bits(Show::Hover), Ordering::Relaxed);
}

/// Which window a title names. The game's ornate lettering reads badly ("UILD STASH",
/// "IJII-D STASH", "GUILD Sl ASH"), so the guild stash is told from the stash by the word
/// in front, not by its spelling.
fn title_place(text: &str) -> u8 {
    if !text.contains("ASH") {
        return IN_OTHER;
    }
    if text.chars().filter(|c| c.is_alphanumeric()).count() >= 8 { IN_GUILD_STASH } else { IN_STASH }
}

/// Which window is open on the left, from its title: the stash, the guild stash, or anything
/// else (a merchant, a vendor, the Ritual window). Read again only when the title's picture
/// changes. 0 when it cannot be read: nothing is hidden on a guess.
fn left_window(ocr: Option<&sigil_overlay_win::ocr::Ocr>, frame: &Image, last: &mut (u64, u8)) -> u8 {
    let Some(ocr) = ocr else { return 0 };
    let fh = frame.height;
    let (x, y, w, h) = (fh * 6 / 100, fh * 25 / 1000, fh * 49 / 100, fh * 5 / 100);
    if x + w > frame.width || w == 0 || h == 0 {
        return 0;
    }
    let hash = region_hash(frame, x, y, w, h);
    if hash != last.0 {
        let text: String = ocr.read(&crop(frame, x, y, w, h), w as u32, h as u32).iter().map(|l| l.text.to_uppercase()).collect::<Vec<_>>().join(" ");
        tracing::debug!(%text, "left window title");
        let place = title_place(&text);
        *last = (hash, place);
    }
    last.1
}

/// Cell of the gem stash tab and the x of its first line, as shares of the window's height.
const GEM_CELL: f32 = 48.0 / 1080.0;
const GEM_LEFT: f32 = 31.0 / 1080.0;
/// An uncut gem told by its upper part: the catalog's picture is a looser fit there (the
/// right kind measured 0.52–0.80, the next kind 1.30–1.44, other items above 1.0).
const UPPER_MAX: f32 = 0.85;
const UPPER_MARGIN: f32 = 1.5;
const UNCUT: [&str; 3] = ["Uncut Skill Gem", "Uncut Spirit Gem", "Uncut Support Gem"];

/// Uncut gems of every level → which kind (index into [`UNCUT`]).
fn uncut() -> &'static HashMap<ItemId, usize> {
    static MAP: std::sync::OnceLock<HashMap<ItemId, usize>> = std::sync::OnceLock::new();
    MAP.get_or_init(|| {
        UNCUT.iter().enumerate().flat_map(|(k, name)| (1..=20).map(move |l| (item_id(&format!("{name} (Level {l})")), k))).collect()
    })
}

/// The rows of the gem stash tab. Its cells are smaller than a stash tab's and stand in
/// strips under headings, so they are found by the lines between their 12 columns: a pixel
/// row is part of a cell row when nearly all 11 lines show on it.
fn gem_rows(frame: &Image) -> Vec<sigil_vision::Grid> {
    let (fw, fh) = (frame.width, frame.height);
    let cell = fh as f32 * GEM_CELL;
    let left = fh as f32 * GEM_LEFT;
    let off = ((fh as f32 / 540.0).round() as usize).max(2);
    let lines: Vec<usize> = (1..12).map(|k| (left + k as f32 * cell).round() as usize).collect();
    if lines.iter().any(|&x| x + off >= fw || x < off) {
        return Vec::new();
    }
    let lum = |x: usize, y: usize| {
        let i = (y * fw + x) * 4;
        i32::from(frame.bgra[i]) + i32::from(frame.bgra[i + 1]) + i32::from(frame.bgra[i + 2])
    };
    let shown = |y: usize| lines.iter().filter(|&&x| ((lum(x - off, y) + lum(x + off, y)) / 2 - lum(x, y)).abs() > 9).count() >= 9;
    let (y0, y1) = (fh * 15 / 100, fh * 70 / 100);
    let mut grids: Vec<sigil_vision::Grid> = Vec::new();
    let mut y = y0;
    while y < y1 {
        if !shown(y) {
            y += 1;
            continue;
        }
        let start = y;
        while y < y1 && shown(y) {
            y += 1;
        }
        let len = (y - start + 1) as f32;
        let rows = (len / cell).round();
        if rows < 1.0 || (len - rows * cell).abs() > cell * 0.15 {
            continue;
        }
        let top = start as f32 - 0.5;
        match grids.last_mut() {
            Some(g) if (top - (g.y + g.rows as f32 * g.cell)).abs() < 3.0 => g.rows += rows as u32,
            _ => grids.push(sigil_vision::Grid { x: left + 0.5, y: top, cell, cols: 12, rows: rows as u32 }),
        }
    }
    grids
}

/// The level written on a gem: a white Roman numeral in the cell's lower right. `None` when
/// it does not read as a number from 1 to 20.
fn gem_level(frame: &Image, rect: (f32, f32, f32, f32)) -> Option<u8> {
    let (fw, fh) = (frame.width, frame.height);
    let cell = rect.2;
    let (x0, x1) = ((rect.0 + cell * 0.1) as usize, ((rect.0 + cell) as usize).min(fw));
    let (y0, y1) = ((rect.1 + cell * 0.45) as usize, ((rect.1 + cell) as usize).min(fh));
    if x1 <= x0 + 4 || y1 <= y0 + 4 {
        return None;
    }
    let white = |x: usize, y: usize| {
        let i = (y * fw + x) * 4;
        frame.bgra[i..i + 3].iter().all(|&c| c > 205)
    };
    // The numeral's rows: the band of its height holding the most white.
    let tall = ((cell * 0.208).round() as usize).max(4);
    // Judged on the cell's right part, where the numeral ends: glints of the picture on the left must not pull the band off it.
    let from = (rect.0 + cell * 0.55) as usize;
    let per_row: Vec<usize> = (y0..y1).map(|y| (from..x1).filter(|&x| white(x, y)).count()).collect();
    let top = (0..per_row.len().saturating_sub(tall) + 1).max_by_key(|&t| per_row[t..(t + tall).min(per_row.len())].iter().sum::<usize>())? + y0;
    let bottom = (top + tall).min(y1);
    // Glyphs from the right: runs of columns with white in the band.
    let column = |x: usize| (top..bottom).filter(|&y| white(x, y)).count();
    let mut glyphs = Vec::new();
    let mut x = x1;
    let mut gap = 0;
    while x > x0 {
        x -= 1;
        if column(x) == 0 {
            gap += 1;
            if !glyphs.is_empty() && gap as f32 > cell * 0.14 {
                break;
            }
            continue;
        }
        gap = 0;
        let right = x;
        while x > x0 && column(x - 1) > 0 {
            x -= 1;
        }
        let width = right - x + 1;
        let height = (top..bottom).filter(|&y| (x..=right).any(|c| white(c, y))).count();
        if height * 10 < tall * 8 {
            // Not a letter: a glint of the picture. Letters left of it would not be trusted.
            if glyphs.is_empty() { continue } else { break }
        }
        let glyph = if width as f32 <= cell * 0.07 {
            'I'
        } else if width as f32 > cell * 0.25 {
            return None;
        } else {
            // X stands on two feet, V on a point.
            let feet: Vec<usize> = (x..=right).filter(|&c| white(c, bottom - 1) || white(c, bottom - 2)).collect();
            let spread = feet.last().zip(feet.first()).map_or(0, |(b, a)| b - a + 1);
            if spread * 10 >= width * 6 { 'X' } else { 'V' }
        };
        glyphs.push(glyph);
    }
    let numeral: String = glyphs.into_iter().rev().collect();
    const ROMAN: [&str; 20] = ["I", "II", "III", "IV", "V", "VI", "VII", "VIII", "IX", "X", "XI", "XII", "XIII", "XIV", "XV", "XVI", "XVII", "XVIII", "XIX", "XX"];
    ROMAN.iter().position(|r| *r == numeral).map(|i| i as u8 + 1)
}

/// "3x Orb of Alchemy" → (3, "Orb of Alchemy"). The count's 1 often reads as I or l.
fn reward_line(text: &str) -> Option<(f32, &str)> {
    let (count, name) = text.trim().split_once(' ')?;
    let digits = count.strip_suffix(['x', 'X'])?;
    let n = match digits {
        "I" | "l" | "i" | "|" => 1,
        d => d.parse::<u32>().ok().filter(|n| (1..1000).contains(n))?,
    };
    let name = name.trim();
    (name.len() >= 3).then_some((n as f32, name))
}

/// "Unique Ring" → "ring": a row that gives a random unique of a class.
fn reward_class(text: &str) -> Option<String> {
    let mut words = text.split_whitespace();
    if !words.next()?.eq_ignore_ascii_case("unique") {
        return None;
    }
    let class: String = words.flat_map(|w| w.chars()).filter(|c| c.is_alphabetic()).flat_map(char::to_lowercase).collect();
    (class.len() >= 3).then_some(class)
}

/// What a row of a reward list gives.
#[derive(Debug, Clone, PartialEq)]
enum Reward {
    /// An item and how many.
    Item(ItemId, f32),
    /// A random unique of a class.
    Class(String),
}

/// Rows of a reward list written on parchment at the left of the screen: where to put each
/// row's label (just left of its text), the item and how many. Read again only when the
/// list's picture changes; the page is told by its look before any text is read.
fn reward_rows(
    ocr: &sigil_overlay_win::ocr::Ocr,
    frame: &Image,
    last: &mut (u64, Vec<((f32, f32, f32, f32), Reward)>),
) -> Vec<((f32, f32, f32, f32), Reward)> {
    let (fw, fh) = (frame.width, frame.height);
    let (x0, y0) = (fh * 37 / 1000, fh * 10 / 100);
    let (w, h) = (fh * 48 / 100, fh * 53 / 100);
    if x0 + w > fw || w < 16 || h < 16 {
        return Vec::new();
    }
    if !reward_page(frame, x0, y0, w, h) {
        *last = (0, Vec::new());
        return Vec::new();
    }
    let hash = region_hash(frame, x0, y0, w, h);
    if hash == last.0 {
        return last.1.clone();
    }
    let side = fh as f32 * 0.05;
    let rows = ocr
        .read(&crop(frame, x0, y0, w, h), w as u32, h as u32)
        .into_iter()
        .filter_map(|line| {
            let reward = match reward_line(&line.text) {
                Some((qty, name)) => Reward::Item(item_id(name), qty),
                None => Reward::Class(reward_class(&line.text)?),
            };
            let (x, y) = (line.rect.0 + x0 as f32, line.rect.1 + y0 as f32);
            Some(((x - side - side * 0.2, y - 2.0, side, line.rect.3 + 4.0), reward))
        })
        .collect::<Vec<_>>();
    *last = (hash, rows.clone());
    rows
}

/// Whether this part of the screen shows a reward list: its rows are pale strips right across
/// the page, all of one height (3.6% of the screen's). They are looked for between the pictures
/// at a row's left end and the text at its right, in three columns of which two must agree.
/// Bright ground in the world is pale too, but not in strips.
fn reward_page(frame: &Image, x0: usize, y0: usize, w: usize, h: usize) -> bool {
    let parchment = |x: usize, y: usize| {
        let i = (y * frame.width + x) * 4;
        let (b, g, r) = (i32::from(frame.bgra[i]), i32::from(frame.bgra[i + 1]), i32::from(frame.bgra[i + 2]));
        r > 165 && g > 150 && b > 130 && r >= g && g >= b && r - b < 60
    };
    let columns = [37, 43, 49].map(|share| x0 + w * share / 100);
    let heights = frame.height * 26 / 1000..=frame.height * 50 / 1000;
    let mut top = None;
    for y in (y0..y0 + h).step_by(4) {
        let pale = columns.iter().filter(|&&x| parchment(x, y)).count() >= 2;
        match top {
            None if pale => top = Some(y),
            Some(from) if !pale => {
                if heights.contains(&(y - from)) {
                    return true;
                }
                top = None;
            }
            _ => {}
        }
    }
    false
}

/// The title bar of the tooltip by the mouse: in the mouse's own column, or, when that
/// column runs through the ornament at a bar's end or misses a narrow one, a little to
/// either side (a bar is at least a quarter of the screen's height wide).
fn title_bar_near(frame: &Image, cursor: (f32, f32)) -> Option<(usize, usize, usize)> {
    let step = frame.height as f32 / 10.0;
    [0.0, step, -step, step * 2.0, -step * 2.0].into_iter().find_map(|dx| find_title_bar(frame, (cursor.0 + dx, cursor.1)))
}

/// Every title bar on screen, wherever the mouse is: looked for down columns less than a
/// bar's width apart, from several heights (each finds the bar nearest to it).
fn title_bars(frame: &Image) -> Vec<(usize, usize, usize)> {
    let (fw, fh) = (frame.width, frame.height);
    let step = (fh / 5).max(16);
    let mut bars: Vec<(usize, usize, usize)> = Vec::new();
    for cx in (step / 2..fw).step_by(step) {
        let rules = title_rules(frame, cx);
        for cy in [0, fh / 4, fh / 2, fh * 3 / 4] {
            if let Some(bar) = nearest_bar(frame, &rules, cy)
                // The same bar comes back from other columns and from its lower rule, with
                // ends a little off: one per place.
                && !bars.iter().any(|b| b.0 < bar.0 + bar.2 && bar.0 < b.0 + b.2 && b.1.abs_diff(bar.1) <= fh * 60 / 1080)
            {
                bars.push(bar);
            }
        }
    }
    bars
}

/// The essence a line of a monster's tooltip names ("PERFECT ESSENCE OF COMMAND", then the
/// essence's small picture, which may be read as stray signs): the words of the name only.
fn essence_name(text: &str) -> Option<String> {
    let words: Vec<&str> = text.split_whitespace().take_while(|w| w.chars().all(|c| c.is_alphabetic() || c == '\'')).collect();
    let at = words.iter().position(|w| w.eq_ignore_ascii_case("essence"))?;
    // "[Lesser|Greater|Perfect] Essence of <word>…"
    (at <= 1 && words.get(at + 1).is_some_and(|w| w.eq_ignore_ascii_case("of")) && words.len() >= at + 3).then(|| words.join(" "))
}

/// The essences named in a tooltip panel: where each one's label goes (just left of its
/// line) and the item.
fn essence_rows(ocr: &sigil_overlay_win::ocr::Ocr, frame: &Image, x: usize, y: usize, w: usize, h: usize) -> Vec<((f32, f32, f32, f32), ItemId)> {
    let side = frame.height as f32 * 0.05;
    ocr.read(&crop(frame, x, y, w, h), w as u32, h as u32)
        .into_iter()
        .filter_map(|line| {
            let name = essence_name(&line.text)?;
            let (lx, ly) = (line.rect.0 + x as f32, line.rect.1 + y as f32);
            // The name ends where its share of the line's letters does (stray signs read
            // from the picture may follow); the essence's picture comes next, about a line
            // and a half wide. The label starts after it.
            let share = name.chars().count() as f32 / line.text.trim().chars().count().max(1) as f32;
            let after = lx + line.rect.2 * share.min(1.0) + line.rect.3 * 2.7;
            Some(((after, ly - 2.0, side, line.rect.3 + 4.0), item_id(&name)))
        })
        .collect()
}

/// Letters of a name, upper case: what is left of a title once its ornaments and spacing
/// are gone.
fn letters(s: &str) -> String {
    s.chars().filter(|c| c.is_alphabetic()).flat_map(char::to_uppercase).collect()
}

/// The unique a card title names. The card's corner ornaments often hide the first and last
/// letters, so a title that is part of exactly one name counts too.
fn match_name(title: &str, names: &[(String, ItemId)]) -> Option<ItemId> {
    let t = letters(title);
    if t.len() < 4 {
        return None;
    }
    if let Some((_, id)) = names.iter().find(|(n, _)| *n == t) {
        return Some(*id);
    }
    let mut part = names.iter().filter(|(n, _)| n.contains(&t) && n.len() <= t.len() + 3);
    match (part.next(), part.next()) {
        (Some((_, id)), None) => return Some(*id),
        (Some(_), Some(_)) => return None,
        _ => {}
    }
    // Letters read wrongly over the card's ornate bar ("ISTONE OF I-AZHWAI"): the one name
    // within a few letters of the title, when no other name comes anywhere near.
    let t: Vec<char> = t.chars().collect();
    let mut near: Vec<(usize, ItemId)> = names
        .iter()
        .filter(|(n, _)| n.chars().count().abs_diff(t.len()) <= 3)
        .map(|(n, id)| (edits(&t, &n.chars().collect::<Vec<_>>()), *id))
        .collect();
    near.sort_unstable_by_key(|(d, _)| *d);
    match (near.first(), near.get(1)) {
        (Some((d, id)), second) if *d * 10 <= t.len() * 3 && second.is_none_or(|(s, _)| *s >= *d + 3) => Some(*id),
        _ => None,
    }
}

/// How many letters must be changed, added or dropped to turn one name into the other.
fn edits(a: &[char], b: &[char]) -> usize {
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.iter().enumerate() {
        let mut diagonal = row[0];
        row[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let next = (diagonal + usize::from(ca != cb)).min(row[j] + 1).min(row[j + 1] + 1);
            diagonal = row[j + 1];
            row[j + 1] = next;
        }
    }
    row[b.len()]
}

/// Part of the screen in pixels: left, top, width, height.
type Area = (usize, usize, usize, usize);

/// The list of the uniques collection tab: from under its category buttons to its bottom.
fn cards_area(frame: &Image) -> Option<Area> {
    let (fw, fh) = (frame.width, frame.height);
    let (x0, x1) = (fh * 2 / 100, (fh * 60 / 100).min(fw));
    let (y0, y1) = (fh * 25 / 100, fh * 685 / 1000);
    (x1 > x0 + 8 && y1 > y0 + 8).then(|| (x0, y0, x1 - x0, y1 - y0))
}

/// The cards of the uniques collection tab: an orange frame with the unique's name in its
/// top bar. Returns the bar with the name and the picture area below it of everything that
/// has such a frame; no text is read.
fn find_cards(frame: &Image) -> Vec<(Area, (f32, f32, f32, f32))> {
    let Some((x0, y0, w, h)) = cards_area(frame) else { return Vec::new() };
    let (fw, fh, y1) = (frame.width, frame.height, y0 + h);
    let orange = |p: &[u8]| p[2] > 150 && i32::from(p[2]) - i32::from(p[0]) > 90;
    let bands = |hits: Vec<usize>| -> Vec<(usize, usize)> {
        let mut out: Vec<(usize, usize)> = Vec::new();
        for v in hits {
            match out.last_mut() {
                Some(b) if v <= b.1 + 2 => b.1 = v,
                _ => out.push((v, v)),
            }
        }
        out
    };
    // The frames' vertical sides: left and right of each card.
    let mut tall = vec![0usize; w];
    for y in (y0..y1).step_by(4) {
        let row = &frame.bgra[(y * fw + x0) * 4..][..w * 4];
        for (n, p) in tall.iter_mut().zip(row.as_chunks::<4>().0) {
            *n += usize::from(orange(p));
        }
    }
    let rows = h.div_ceil(4);
    let sides = bands((0..w).filter(|&x| tall[x] * 4 >= rows).map(|x| x0 + x).collect());
    let title_h = fh * 35 / 1000;
    let mut cards = Vec::new();
    for pair in sides.chunks_exact(2) {
        let (left, right) = (pair[0].0, pair[1].1);
        if right < left + fh / 20 {
            continue;
        }
        let across = (right - left).div_ceil(4);
        let lines = bands(
            (y0..y1)
                .filter(|&y| frame.bgra[(y * fw + left) * 4..(y * fw + right) * 4].as_chunks::<4>().0.iter().step_by(4).filter(|p| orange(*p)).count() * 10 >= across * 6)
                .collect(),
        );
        for (i, line) in lines.iter().enumerate() {
            let top = line.1 + 1;
            if line.1 == line.0 || top + title_h >= y1 {
                continue;
            }
            let art = top + title_h;
            let bottom = lines[i + 1..].iter().map(|l| l.0).find(|&b| b > art + fh / 40).unwrap_or(y1);
            cards.push(((left, top, right - left, title_h), (left as f32, art as f32, (right - left + 1) as f32, (bottom - art) as f32)));
        }
    }
    cards
}

/// The cards that have a name: each one's picture area and the name as read. Read again only
/// when the tab's picture changes.
fn read_cards(
    ocr: &sigil_overlay_win::ocr::Ocr,
    frame: &Image,
    cards: &[(Area, (f32, f32, f32, f32))],
    last: &mut (u64, Vec<((f32, f32, f32, f32), String)>),
) -> Vec<((f32, f32, f32, f32), String)> {
    let Some((x, y, w, h)) = cards_area(frame) else { return Vec::new() };
    let hash = region_hash(frame, x, y, w, h);
    if hash != last.0 {
        let read = |&((x, y, w, h), art): &(Area, _)| Some((art, read_title(ocr, frame, x, y, w, h))).filter(|(_, title)| letters(title).len() >= 4);
        *last = (hash, cards.iter().filter_map(read).collect());
    }
    last.1.clone()
}

/// The name in a card's top bar. Windows' text recognition sometimes returns nothing for a
/// name it reads without trouble at twice the size, so a strip that gave no name is read
/// once more enlarged.
fn read_title(ocr: &sigil_overlay_win::ocr::Ocr, frame: &Image, x: usize, y: usize, w: usize, h: usize) -> String {
    let first = read_padded(ocr, frame, x, y, w, h);
    if letters(&first).len() >= 4 {
        return first;
    }
    const PAD: usize = 30;
    let strip = crop(frame, x, y, w, h);
    let (pw, ph) = (w * 2 + 2 * PAD, h * 2 + 2 * PAD);
    let mut buf = vec![0u8; pw * ph * 4];
    for px in buf.chunks_exact_mut(4) {
        px.copy_from_slice(&[10, 15, 20, 255]);
    }
    for row in 0..h * 2 {
        for col in 0..w * 2 {
            let from = ((row / 2) * w + col / 2) * 4;
            let at = ((row + PAD) * pw + col + PAD) * 4;
            buf[at..at + 4].copy_from_slice(&strip[from..from + 4]);
        }
    }
    ocr.read(&buf, pw as u32, ph as u32).into_iter().map(|l| l.text).max_by_key(String::len).unwrap_or_default()
}

/// Read a small strip of text: Windows' text recognition needs room around the letters, so
/// the strip is set on a dark margin. Returns the longest line.
fn read_padded(ocr: &sigil_overlay_win::ocr::Ocr, frame: &Image, x: usize, y: usize, w: usize, h: usize) -> String {
    const PAD: usize = 30;
    let (pw, ph) = (w + 2 * PAD, h + 2 * PAD);
    let mut buf = vec![0u8; pw * ph * 4];
    for px in buf.chunks_exact_mut(4) {
        px.copy_from_slice(&[10, 15, 20, 255]);
    }
    let strip = crop(frame, x, y, w, h);
    for row in 0..h {
        let at = ((row + PAD) * pw + PAD) * 4;
        buf[at..at + w * 4].copy_from_slice(&strip[row * w * 4..(row + 1) * w * 4]);
    }
    ocr.read(&buf, pw as u32, ph as u32).into_iter().map(|l| l.text).max_by_key(String::len).unwrap_or_default()
}

/// Screen points where a price check found a quest item, for the scan loop to pick up.
static QUEST_AT: std::sync::Mutex<Vec<(i32, i32)>> = std::sync::Mutex::new(Vec::new());

/// A price check found a quest item under the mouse at screen `(x, y)`: no label on that slot
/// while the item stays there.
pub fn mark_quest_at(x: i32, y: i32) {
    note(&QUEST_AT, (x, y));
}

/// The price layer's window, to change its capture visibility while it is open.
static LAYER: AtomicIsize = AtomicIsize::new(0);
/// Labels visible to screen sharing (and the game read from its own window).
static SHARED: AtomicBool = AtomicBool::new(false);

/// Show Sigil's labels to screen sharing (Discord, OBS) or hide them. Shown, the game is read
/// from its own window, which never contains the labels; where that is unavailable the labels
/// stay hidden.
pub fn set_visible_on_screen_share(on: bool) {
    let on = on && sigil_overlay_win::window_capture_supported();
    // Order matters: never read the screen while the labels are visible on it.
    if on {
        sigil_overlay_win::set_window_capture(true);
    }
    SHARED.store(on, Ordering::Relaxed);
    let h = LAYER.load(Ordering::Relaxed);
    if h != 0 && std::env::var_os("SIGIL_CAPTURABLE").is_none() {
        sigil_overlay_win::set_capture_excluded(h, !on);
    }
    if !on {
        sigil_overlay_win::set_window_capture(false);
    }
    tracing::info!(visible = on, "labels on screen share");
}

/// The labels' window has just been made.
fn adopt(window: sigil_overlay_win::RawHwnd) {
    LAYER.store(window, Ordering::Relaxed);
    // Hidden from captures unless the game is read from its own window (or
    // SIGIL_CAPTURABLE=1, to check the labels' placement on a snapshot).
    let shared = SHARED.load(Ordering::Relaxed) || std::env::var_os("SIGIL_CAPTURABLE").is_some();
    sigil_overlay_win::set_capture_excluded(window, !shared);
}

/// Out of the game for this long, Windows gets back the memory the scans reuse.
const TRIM_AFTER: Duration = Duration::from_secs(10);
/// How long a price check of a worn item waits for the inventory to be on screen again.
const LATE_CHECK: Duration = Duration::from_secs(10);

/// A see-through tooltip read by its title bar, and what tells whether it is still the same.
#[derive(Default)]
struct BarRead {
    hash: u64,
    /// The slot under the mouse (its corner in the frame).
    slot: Option<(usize, usize)>,
    title: Area,
    look: Vec<u8>,
    at: Option<Instant>,
    tip: Option<TipSeen>,
}

/// Scanner thread: capture → (skip if unchanged) → grids → items → scene. `league` tells the
/// league the prices are in.
fn scan_loop(catalog_rx: mpsc::Receiver<(Catalog, usize)>, tx: UnboundedSender<Msg>, league: impl Fn() -> String) {
    let Ok((mut catalog, n)) = catalog_rx.recv() else { return };
    tracing::info!(icons = n, "price layer ready");
    // In the background this thread sleeps until another window comes to the front.
    crate::front::wake_this_thread();
    let mut memory = Memory::default();
    let mut last_league = league();
    let mut last_hash = 0u64;
    // Whether the last scene sent had anything in it.
    let mut showing = false;
    let mut last: Vec<Seen> = Vec::new();
    // What was seen the last time the mouse was on no item: the reference while it is on one.
    let mut calm: Vec<Seen> = Vec::new();
    // How bright each of `calm` was.
    let mut calm_light: Vec<u8> = Vec::new();
    // Where items of more than one cell were last recognised (frame pixels). The hint the
    // game shows beside a hovered item can lie over part of one: it is then not recognised,
    // and its cells must not be read as small items.
    let mut big: Vec<((f32, f32, f32, f32), Instant)> = Vec::new();
    let ocr = sigil_overlay_win::ocr::Ocr::new();
    if ocr.is_none() {
        #[cfg(target_os = "linux")]
        tracing::warn!("Tesseract with its English data is not installed (tesseract-ocr): no tablet or waystone prices");
        #[cfg(not(target_os = "linux"))]
        tracing::warn!("Windows has no OCR language installed: no tablet or waystone prices");
    }
    let layouts = stash_layouts();
    // The last tooltip read: its picture's hash, whether a name stands over it, what it was.
    let mut last_tip: (u64, bool, Option<TipSeen>) = (0, false, None);
    #[allow(clippy::type_complexity)]
    let mut last_rare: ((usize, usize, usize, usize), Vec<u8>, Option<(TipSeen, (f32, f32, f32, f32))>) = ((0, 0, 0, 0), Vec::new(), None);
    let mut pins: Vec<Pin> = Vec::new();
    let mut last_title: (u64, u8) = (0, 0);
    let mut last_cards: (u64, Vec<((f32, f32, f32, f32), String)>) = (0, Vec::new());
    let mut last_rewards: (u64, Vec<((f32, f32, f32, f32), Reward)>) = (0, Vec::new());
    let mut last_bar = BarRead::default();
    let mut essences_read = Instant::now();
    #[allow(clippy::type_complexity)]
    let mut world_essences: Vec<(u64, Vec<((f32, f32, f32, f32), ItemId)>)> = Vec::new();
    // Title bars on screen whose text is still to be read: left, top, width, since when.
    let mut unread_bars: Vec<(usize, usize, usize, Instant)> = Vec::new();
    let mut last_hidden = (HIDDEN.load(Ordering::Relaxed), HOVERED.load(Ordering::Relaxed));
    let mut last_cursor = None;
    let (mut was_hovering, mut last_left) = (false, 0u8);
    // Items in a grid priced by a price check: (rect, cell, exalted, look). The check knows
    // what the picture cannot show (unidentified, corrupted, the mods), so it wins over it.
    let mut checks: Vec<((f32, f32, f32, f32), f32, f64, Option<[u8; 16]>)> = Vec::new();
    // Price checks that came when nothing was at their place (the inventory was just closed).
    let mut late: Vec<((i32, i32), f64, Instant)> = Vec::new();
    let mut equip: Vec<Equip> = std::fs::read(equip_file()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    equip.retain(|e| e.slot < EQUIP_SLOTS.len());
    // Since when the game is in the background, and whether memory was given back since.
    let (mut away, mut trimmed) = (None, false);
    loop {
        let started = Instant::now();
        let in_front = sigil_overlay_win::is_game_foreground();
        // The cursor as the frame is taken: read after the slow work, it may already be on
        // the next item.
        let cursor_screen = sigil_overlay_win::cursor_pos();
        let frame = if in_front { sigil_overlay_win::capture_game() } else { None };
        let (Some(frame), Some(game)) = (frame, sigil_overlay_win::game_rect()) else {
            if showing {
                showing = false;
                last_hash = 0;
                // Empty scene: hide the labels while the game is in the background.
                let game = sigil_overlay_win::game_rect().unwrap_or(sigil_overlay_win::Rect { x: 0, y: 0, width: 0, height: 0 });
                if tx.send(Msg::Scene(Scene::empty(game))).is_err() {
                    return;
                }
            }
            if in_front {
                // No picture of it for now: it is just starting, or being minimised.
                std::thread::sleep(Duration::from_millis(700));
                continue;
            }
            // Asleep until another window comes to the front. After ten seconds Windows gets
            // back what the scans keep and the app is not using, though never while the player
            // is in one of Sigil's own windows.
            let left = TRIM_AFTER.saturating_sub(away.get_or_insert(started).elapsed());
            if trimmed || (left.is_zero() && sigil_overlay_win::own_foreground_title().is_some()) {
                std::thread::park();
            } else if !left.is_zero() {
                std::thread::park_timeout(left);
            } else {
                memory = Memory::default();
                #[cfg(target_os = "linux")]
                if let Some(ocr) = &ocr {
                    ocr.rest();
                }
                sigil_overlay_win::trim_memory();
                trimmed = true;
            }
            continue;
        };
        (away, trimmed) = (None, false);
        let img = Image { width: frame.width as usize, height: frame.height as usize, bgra: &frame.bgra };
        let hash = frame_hash(&img);
        // Pictures of items that are new since the start.
        if let Ok((newer, n)) = catalog_rx.try_recv() {
            tracing::info!(icons = n, "price layer up to date");
            catalog = newer;
            memory = Memory::default();
            last_hash = 0;
        }
        // Prices on slots are of one league.
        let league = league();
        if league != last_league {
            checks.clear();
            late.clear();
            pins.retain(|p| p.quest);
            last_league.clone_from(&league);
            last_hash = 0;
        }
        // A finished price check may belong on a slot of a frame that has not changed.
        if !CHECKED.lock().unwrap_or_else(|e| e.into_inner()).is_empty() {
            last_hash = 0;
        }
        let hidden = HIDDEN.load(Ordering::Relaxed);
        let hovered = HOVERED.load(Ordering::Relaxed);
        if (hidden, hovered) != last_hidden {
            last_hidden = (hidden, hovered);
            last_hash = 0;
        }
        // Hover-only labels follow the mouse even where the game's picture does not change.
        if hovered != 0 && cursor_screen != last_cursor {
            last_cursor = cursor_screen;
            last_hash = 0;
        }
        if hash != last_hash {
            last_hash = hash;
            let mut seen = Vec::new();
            let mut grids = Vec::new();
            // A special stash tab: slots at fixed places, read against the table. Grids found
            // inside its area are only its slot frames lining up, never a real grid.
            let stash = sigil_vision::read_stash(&img, &layouts, &catalog);
            let half = img.width as f32 / 2.0;
            let mut found = sigil_vision::find_grids(&img);
            // A special tab's free slots take any item: read like cells of a grid.
            let free = stash.as_ref().map(|read| sigil_vision::free_slots(&img, &layouts, read)).unwrap_or_default();
            // The gem tab: rows of 12 smaller cells under headings, found by their own lines.
            let gem_cell = img.height as f32 * GEM_CELL;
            let known_left = found.iter().any(|g| g.x < half && matches!(g.cols, 12 | 24) && (g.cell / gem_cell - 1.0).abs() > 0.03);
            let gems = if stash.is_none() && !known_left { gem_rows(&img) } else { Vec::new() };
            let gem_tab = !gems.is_empty();
            if gem_tab {
                found.retain(|g| g.x >= half);
                found.extend(gems);
            }
            // Which window is on the left only matters when one of its switches is off, and with
            // slots to price on it. A tooltip may lie over the title while the mouse is on an
            // item: keep what the window was before.
            let left = if (hidden | hovered) & (IN_STASH | IN_GUILD_STASH | IN_OTHER) == 0 {
                last_left = 0;
                0
            } else if stash.is_none() && found.iter().all(|g| g.x > half) {
                0
            } else {
                if !was_hovering || last_left == 0 {
                    last_left = left_window(ocr.as_ref(), &img, &mut last_title);
                }
                last_left
            };
            let scan_at = Instant::now();
            let mouse = cursor_screen.map(|(mx, my)| ((mx - game.x) as f32, (my - game.y) as f32));
            let mut mouse_on_grid = false;
            for (grid, is_free) in found.into_iter().map(|g| (g, false)).chain(free.into_iter().map(|g| (g, true))) {
                let reach = grid.cell * 2.0;
                mouse_on_grid |= mouse.is_some_and(|(mx, my)| {
                    mx >= grid.x - reach && mx < grid.x + grid.cell * grid.cols as f32 + reach && my >= grid.y - reach && my < grid.y + grid.cell * grid.rows as f32 + reach
                });
                if let Some(read) = stash.as_ref().filter(|_| !is_free) {
                    let (gx, gy, gw, gh) = (grid.x, grid.y, grid.cell * grid.cols as f32, grid.cell * grid.rows as f32);
                    let (ax, ay, aw, ah) = read.area;
                    if gx < ax + aw && gx + gw > ax && gy < ay + ah && gy + gh > ay {
                        continue;
                    }
                }
                // Any grid on the right is the inventory: a tooltip lying over part of it makes
                // it come out smaller than 12 x 5.
                let inventory = grid.x > img.width as f32 / 2.0;
                let place = if inventory { IN_INVENTORY } else { left };
                if hidden & place != 0 {
                    grids.push(grid);
                    continue;
                }
                let mut taken = vec![false; (grid.cols * grid.rows) as usize];
                for hit in memory.recognise(&img, &grid, &catalog) {
                    let at = grid.rect(hit.col, hit.row, hit.w as u32, hit.h as u32);
                    if hit.w as u32 * hit.h as u32 > 1 {
                        big.retain(|(r, _)| r.0 + r.2 <= at.0 + 2.0 || at.0 + at.2 <= r.0 + 2.0 || r.1 + r.3 <= at.1 + 2.0 || at.1 + at.3 <= r.1 + 2.0);
                        big.push((at, scan_at));
                    } else if hit.distance > sigil_vision::SMALL_SURE {
                        let (cx, cy) = (at.0 + at.2 / 2.0, at.1 + at.3 / 2.0);
                        if big.iter().any(|(r, _)| cx > r.0 && cx < r.0 + r.2 && cy > r.1 && cy < r.1 + r.3) {
                            continue;
                        }
                    }
                    for (c, r) in (hit.col..hit.col + hit.w as u32).flat_map(|c| (hit.row..hit.row + hit.h as u32).map(move |r| (c, r))) {
                        taken[(r * grid.cols + c) as usize] = true;
                    }
                    let mut item = seen_item(&grid, &hit, &catalog);
                    item.place = place;
                    // Uncut gems share one picture: the numeral on it is the level.
                    if hit.w == 1 && hit.h == 1 && let Some(kind) = item.items.iter().find_map(|i| uncut().get(i)) && let Some(level) = gem_level(&img, item.rect) {
                        item.items = vec![item_id(&format!("{} (Level {level})", UNCUT[*kind]))];
                    }
                    item.rect = snap_to_lines(&img, item.rect);
                    seen.push(item);
                }
                // A long numeral hides enough of an uncut gem that its picture is not
                // matched: where a level reads, tell the kind by the picture's upper part.
                for i in (0..taken.len()).filter(|&i| !taken[i]) {
                    let (c, r) = (i as u32 % grid.cols, i as u32 / grid.cols);
                    if grid.is_empty(&img, c, r) {
                        continue;
                    }
                    let rect = grid.rect(c, r, 1, 1);
                    let Some(level) = gem_level(&img, rect) else { continue };
                    let ids: Vec<u64> = uncut().keys().map(|i| i.0).collect();
                    if let Some((item, d, second)) = catalog.closest_above(&img, rect, &ids)
                        && d <= UPPER_MAX
                        && second >= d * UPPER_MARGIN
                        && let Some(kind) = uncut().get(&ItemId(item))
                    {
                        let items = vec![item_id(&format!("{} (Level {level})", UNCUT[*kind]))];
                        seen.push(Seen { rect: snap_to_lines(&img, rect), cell: grid.cell, items, place, qty: 1.0 });
                    }
                }
                grids.push(grid);
            }
            // Kept for a while as long as the mouse is on a window with items (a hint may be
            // lying over them); with the mouse elsewhere, only what this scan saw counts.
            big.retain(|(_, seen)| if mouse_on_grid { seen.elapsed() < Duration::from_secs(20) } else { *seen == scan_at });
            if let Some(read) = &stash {
                tracing::debug!(
                    tab = %layouts.tabs[read.tab].kind,
                    shown = read.hits.len(),
                    brightness = ?read.hits.iter().map(|h| (h.brightness * 100.0).round() as i32).collect::<Vec<_>>(),
                    "stash slots"
                );
                for hit in read.hits.iter().filter(|h| hidden & left == 0 && h.brightness >= sigil_vision::FILLED_BRIGHTNESS) {
                    // The slot names its item: no look-alike variants to hedge for.
                    // The table's slot is the picture's area; the game's gold frame sits 3 px
                    // (at 1440p) outside it, and the tier border belongs on that frame.
                    let e = img.height as f32 / 1440.0 * 3.0;
                    let (x, y, w, h) = hit.rect;
                    let rect = (x - e, y - e, w + 2.0 * e, h + 2.0 * e);
                    seen.push(Seen { rect, cell: hit.rect.2.min(hit.rect.3), items: vec![ItemId(hit.item)], place: left, qty: 1.0 });
                }
            }
            // The uniques collection tab has no slots: cards with the unique's name on top.
            let mut cards = Vec::new();
            if stash.is_none() && !known_left && !gem_tab && let Some(ocr) = ocr.as_ref() {
                // By their frames first: most of the time no window is open at all, and reading
                // the place of its title takes far longer.
                let found = find_cards(&img);
                let place = if found.is_empty() { 0 } else { left_window(Some(ocr), &img, &mut last_title) };
                if place & (IN_STASH | IN_GUILD_STASH) != 0 && hidden & place == 0 {
                    let cell = img.height as f32 * 0.0487;
                    cards = read_cards(ocr, &img, &found, &mut last_cards).into_iter().map(|(rect, title)| (rect, cell, title, place)).collect();
                }
            }
            let mut classes = Vec::new();
            // A reward list on parchment (Runeshape Combinations): rows of "3x Exalted Orb".
            if hidden & IN_OTHER == 0 && let Some(ocr) = ocr.as_ref() {
                let cell = img.height as f32 * 0.0487;
                for (rect, reward) in reward_rows(ocr, &img, &mut last_rewards) {
                    match reward {
                        Reward::Item(item, qty) => seen.push(Seen { rect, cell, items: vec![item], place: IN_OTHER | LISTED, qty }),
                        Reward::Class(class) => classes.push((rect, cell, class)),
                    }
                }
            }
            // An open tooltip: no labels over it, and its own price if it is a tablet or waystone.
            let cursor = cursor_screen.map(|(mx, my)| ((mx - game.x) as f32, (my - game.y) as f32));
            let under = |r: &(f32, f32, f32, f32)| cursor.is_some_and(|(mx, my)| mx >= r.0 && mx < r.0 + r.2 && my >= r.1 && my < r.1 + r.3);
            let mut tip_box = None;
            // The mouse is on an item: the game draws its tooltip and a key-hint box beside it,
            // over neighbouring slots.
            let on_item = cursor.is_some_and(|at| grids.iter().any(|g| cell_at(g, at).is_some_and(|(c, r)| !g.is_empty(&img, c, r))));
            let slot_at = |at: (f32, f32)| grids.iter().find_map(|g| cell_at(g, at).map(|(c, r)| (g.rect(c, r, 1, 1), g.cell)));
            let panel = sigil_vision::find_tooltip(&img);
            // The dark of a cave can look like a tooltip, but no name stands over it.
            let mut named = panel.is_some();
            let tooltip = 'tip: {
                let Some(panel) = &panel else { break 'tip None };
                let title_h = img.height * 6 / 100;
                let (x, top) = (panel.x, panel.y.saturating_sub(title_h));
                let (w, h) = (panel.width.min(img.width - x), panel.y + panel.height - top);
                seen.retain(|s| {
                    let (sx, sy, sw, sh) = s.rect;
                    !(sx < (x + w) as f32 && sx + sw > x as f32 && sy < (top + h) as f32 && sy + sh > top as f32)
                });
                tip_box = Some((x as f32, top as f32, w as f32, h as f32));
                // Reading it needs Windows OCR; without it the tooltip is only kept clear.
                let Some(ocr) = &ocr else { break 'tip None };
                let hash = region_hash(&img, x, top, w, h);
                if hash != last_tip.0 {
                    named = lettered(&img, x, top, w, panel.y - top);
                    last_tip = (hash, named, if named { read_tooltip(ocr, &img, x, top, w, panel.y - top, h, false) } else { None });
                }
                named = last_tip.1;
                last_tip.2.clone()
            };
            // A rare item's tooltip is see-through, so it is found by its title instead.
            // Only with an item window open: nothing to hover otherwise.
            // The mouse on an item, or over what is above a grid (the worn items).
            let by_items = on_item
                || cursor.is_some_and(|(mx, my)| grids.iter().any(|g| mx >= g.x && mx < g.x + g.cell * g.cols as f32 && my < g.y));
            let tooltip = match (tooltip, &ocr) {
                (None, Some(ocr)) if by_items => match rare_mask(&img) {
                    Some(found) => {
                        if !found.same_as(last_rare.0, &last_rare.1) {
                            last_rare = (found.title, found.look.clone(), read_rare_mask(ocr, &img, &found, false));
                        }
                        if let Some((_, area)) = &last_rare.2 {
                            let (x, y, w, h) = *area;
                            seen.retain(|s| !(s.rect.0 < x + w && s.rect.0 + s.rect.2 > x && s.rect.1 < y + h && s.rect.1 + s.rect.3 > y));
                            tip_box = Some(*area);
                        }
                        last_rare.2.as_ref().map(|(tip, _)| tip.clone())
                    }
                    None => {
                        // The next tooltip is read afresh, whatever it looks like.
                        last_rare.1.clear();
                        // Over a bright window the body of any tooltip is see-through and no
                        // black panel: it is found by its title bar, which is solid.
                        let title_h = img.height * 4 / 100;
                        match cursor.and_then(|at| title_bar_near(&img, at)) {
                            Some((x, top, w)) if top + title_h * 2 <= img.height => {
                                let slot = cursor.and_then(slot_at).map(|(r, _)| (r.0 as usize, r.1 as usize));
                                // The tooltip ends where the hovered item starts, when it is above it.
                                let longest = img.height * 50 / 100;
                                let h = match slot {
                                    Some((_, st)) if st > top + title_h * 2 => (st - top).min(longest),
                                    _ => longest.min(img.height - top),
                                };
                                let hash = region_hash(&img, x, top, w, h);
                                if hash != last_bar.hash {
                                    // What shows through it may move: it is the same tooltip while
                                    // its text is where it was. An orb used on the item can change
                                    // nothing but a number, so now and then it is read anyway.
                                    let found = mask_of(&img, (x, top, w, title_h), (x, top + title_h, w, h - title_h));
                                    let same = last_bar.slot == slot && found.same_as(last_bar.title, &last_bar.look);
                                    if !same || last_bar.at.is_none_or(|at| at.elapsed() >= Duration::from_secs(2)) {
                                        // A tablet or waystone; failing that, a magic item (its
                                        // blue name is one line in the bar).
                                        let tip = read_tooltip(ocr, &img, x, top, w, title_h, h, true)
                                            .or_else(|| read_rare_mask(ocr, &img, &found, true).map(|(tip, _)| tip));
                                        last_bar = BarRead { hash, slot, title: found.title, look: found.look, at: Some(Instant::now()), tip };
                                    } else {
                                        // Its turn comes, on a picture that stands still too.
                                        last_hash = 0;
                                    }
                                }
                                if last_bar.tip.is_some() {
                                    seen.retain(|s| {
                                        let (sx, sy, sw, sh) = s.rect;
                                        !(sx < (x + w) as f32 && sx + sw > x as f32 && sy < (top + h) as f32 && sy + sh > top as f32)
                                    });
                                    tip_box = Some((x as f32, top as f32, w as f32, h as f32));
                                }
                                last_bar.tip.clone()
                            }
                            _ => None,
                        }
                    }
                },
                (tip, _) => tip,
            };
            let overlaps_tip = |r: &(f32, f32, f32, f32)| {
                tip_box.is_some_and(|(x, y, w, h)| r.0 < x + w && r.0 + r.2 > x && r.1 < y + h && r.1 + r.3 > y)
            };
            // The game paints the hovered item's slot green, so it may not match while the mouse
            // is on it: keep what was there before. (Items under the tooltip stay hidden until it
            // closes, so labels never cover the tooltip's text.)
            for old in last.iter().filter(|o| under(&o.rect) && !overlaps_tip(&o.rect)) {
                let overlaps = |a: &(f32, f32, f32, f32), b: &(f32, f32, f32, f32)| {
                    a.0 < b.0 + b.2 - 2.0 && b.0 < a.0 + a.2 - 2.0 && a.1 < b.1 + b.3 - 2.0 && b.1 < a.1 + a.3 - 2.0
                };
                // Only while something says that it is still there: its slot holds something (an
                // item picked up leaves no label), or, where there are no slots to look at, the
                // window it was in is still open. A tooltip can hide all of a grid.
                let mut slots = grids.iter().filter_map(|g| cell_at(g, (old.rect.0 + 1.0, old.rect.1 + 1.0)).map(|(c, r)| !g.is_empty(&img, c, r))).peekable();
                let still_there = match slots.peek() {
                    Some(_) => slots.all(|filled| filled),
                    None => stash.is_some() || tip_box.is_some() || (old.place & LISTED != 0 && !last_rewards.1.is_empty()),
                };
                if still_there && !seen.iter().any(|n| overlaps(&n.rect, &old.rect)) {
                    seen.push(old.clone());
                }
            }
            // Essences named in the tooltip of an imprisoned monster: priced like list rows.
            // The tooltip stays up without the mouse on it: found by its title bar, looked for
            // down columns less than a bar's width apart. Its bar is solid, so the text under it
            // is read again only when the bar changes, not with every move of the world behind
            // it, and never more than twice a second. Not with an item's tooltip up, and with
            // an item window open only where there is a tooltip for certain.
            let mut essences: Vec<Seen> = Vec::new();
            let mut titled = false;
            if tooltip.is_none()
                && !by_items
                && (grids.is_empty() || panel.is_some())
                && hidden & IN_OTHER == 0
                && let Some(ocr) = &ocr
            {
                let fh = img.height;
                let cell = fh as f32 * 0.0487;
                // Other things on screen can pass for a bar: every one found is read, and
                // what was read under each is remembered by the look of the bar's inside
                // (its ends and the rows around it show the world, which never stands still).
                let bars: Vec<(usize, usize, usize, usize, u64)> = title_bars(&img)
                    .into_iter()
                    .filter_map(|(x, top, w)| {
                        let h = (fh * 28 / 100).min(fh - top);
                        let (inset, down, rows) = (fh * 60 / 1080, fh * 8 / 1080, fh * 20 / 1080);
                        if w <= inset * 2 + 16 || down + rows >= h {
                            return None;
                        }
                        let hash = region_hash(&img, x + inset, top + down, w - inset * 2, rows) ^ ((x as u64) << 40 | (top as u64) << 20 | w as u64);
                        Some((x, top, w, h, hash))
                    })
                    .collect();
                titled = !bars.is_empty();
                world_essences.retain(|(look, _)| bars.iter().any(|b| b.4 == *look));
                // The one that has waited longest is next, or something that passes for a bar and
                // never looks the same twice would take every turn.
                let mut waiting: Vec<(usize, usize, usize, Instant)> = Vec::new();
                let mut next: Option<(usize, usize, usize, usize, u64, Instant)> = None;
                for &(x, top, w, h, look) in bars.iter().filter(|b| !world_essences.iter().any(|(known, _)| *known == b.4)) {
                    let same_place = |b: &&(usize, usize, usize, Instant)| b.0 < x + w && x < b.0 + b.2 && b.1.abs_diff(top) <= fh * 60 / 1080;
                    let since = unread_bars.iter().find(same_place).map_or(started, |b| b.3);
                    waiting.push((x, top, w, since));
                    if next.is_none_or(|n| since < n.5) {
                        next = Some((x, top, w, h, look, since));
                    }
                }
                if let Some((x, top, w, h, look, _)) = next
                    && essences_read.elapsed() >= Duration::from_millis(500)
                {
                    essences_read = Instant::now();
                    world_essences.push((look, essence_rows(ocr, &img, x, top, w, h)));
                    waiting.retain(|b| (b.0, b.1, b.2) != (x, top, w));
                }
                unread_bars = waiting;
                if !unread_bars.is_empty() {
                    // They get their turn on a picture that stands still too.
                    last_hash = 0;
                }
                for (rect, item) in bars.iter().filter_map(|b| world_essences.iter().find(|(look, _)| *look == b.4)).flat_map(|(_, rows)| rows) {
                    // One label per line, should two bars lead to the same text.
                    if !essences.iter().any(|e| (e.rect.0 - rect.0).abs() < cell && (e.rect.1 - rect.1).abs() < rect.3) {
                        essences.push(Seen { rect: *rect, cell, items: vec![*item], place: IN_OTHER | LISTED | AFTER, qty: 1.0 });
                    }
                }
            }
            // The hovered slot of a priced tooltip keeps that price after the mouse moves on.
            if let Some(tip) = &tooltip
                && let Some(slot) = cursor.and_then(slot_at)
            {
                let key = tip.query.key();
                // An item of several cells has one price, in its top right cell, whichever of
                // its cells the mouse is on.
                let centre = (slot.0.0 + slot.0.2 / 2.0, slot.0.1 + slot.0.3 / 2.0);
                let whole = calm.iter().chain(&seen).map(|s| s.rect).find(|r| {
                    r.2 > slot.1 * 1.5 || r.3 > slot.1 * 1.5
                } && centre.0 >= r.0 && centre.0 < r.0 + r.2 && centre.1 >= r.1 && centre.1 < r.1 + r.3);
                let slot = match whole {
                    Some(r) => ((slot.0.0 + ((r.0 + r.2 - slot.0.0 - slot.0.2) / slot.1).round() * slot.1, slot.0.1 - ((slot.0.1 - r.1) / slot.1).round() * slot.1, slot.0.2, slot.0.3), slot.1),
                    None => slot,
                };
                // Not recognised as one item: the same tooltip read a few cells away is the
                // same item still, so its earlier price moves here.
                let reach = slot.1 * 3.5;
                pins.retain(|p| p.rect != slot.0 && !(p.key == key && !p.quest && (p.rect.0 - slot.0.0).abs() < reach && (p.rect.1 - slot.0.1).abs() < reach));
                pins.push(Pin { rect: slot.0, cell: slot.1, key, look: None, hover: Some(slot_look(&img, slot.0)), quest: false });
                // Over so many, the oldest price goes.
                if pins.len() > 64
                    && let Some(oldest) = pins.iter().position(|p| !p.quest)
                {
                    pins.remove(oldest);
                }
            }
            // Slots a price check found to hold a quest item (it shares its picture with a
            // tradeable item, so only the copied text tells them apart).
            let on_game = |(sx, sy): (i32, i32)| ((sx - game.x) as f32, (sy - game.y) as f32);
            for place in std::mem::take(&mut *QUEST_AT.lock().unwrap_or_else(|e| e.into_inner())) {
                if let Some((rect, cell)) = slot_at(on_game(place)) {
                    pins.retain(|p| p.rect != rect);
                    pins.push(Pin { rect, cell, key: String::new(), look: None, hover: None, quest: true });
                }
            }
            let (fw, fh) = (img.width, img.height);
            let hovering = on_item || tip_box.is_some();
            // Text of the tooltip or the hint box over items can look like a big item: while
            // hovering, a multi-cell item counts only if it was there before.
            if hovering {
                seen.retain(|s| {
                    let big = s.rect.2 > s.cell * 1.5 || s.rect.3 > s.cell * 1.5;
                    let same = |c: &Seen| (c.rect.0 - s.rect.0).abs() < 3.0 && (c.rect.1 - s.rect.1).abs() < 3.0 && (c.rect.2 - s.rect.2).abs() < 3.0 && (c.rect.3 - s.rect.3).abs() < 3.0;
                    let before = calm.iter().position(same);
                    if big && before.is_none() {
                        return false;
                    }
                    // A tooltip over a window is see-through: the items under it still match,
                    // only darker. One that lost most of its light since the mouse came to
                    // rest on an item is under the tooltip, and a label there would sit on
                    // the tooltip's text.
                    match before.and_then(|i| calm_light.get(i)) {
                        Some(lit) => u32::from(light_of(&img, s.rect)) * 5 >= u32::from(*lit) * 2,
                        // Not there before the mouse came to rest: the highlight of the hovered
                        // item (any of its cells, when it has several) or the hint box makes
                        // a cell look like some small item. Close to the mouse, in a grid
                        // already seen at rest, nothing new is believed.
                        None => {
                            let mid = |r: &(f32, f32, f32, f32)| (r.0 + r.2 / 2.0, r.1 + r.3 / 2.0);
                            let within = |g: &sigil_vision::Grid, (x, y): (f32, f32)| x >= g.x && y >= g.y && x < g.x + g.cell * g.cols as f32 && y < g.y + g.cell * g.rows as f32;
                            let (sx, sy) = mid(&s.rect);
                            let near = cursor.is_some_and(|(mx, my)| (mx - sx).abs() < s.cell * 4.5 && (my - sy).abs() < s.cell * 4.5);
                            let known = grids.iter().find(|g| within(g, (sx, sy))).is_some_and(|g| calm.iter().any(|c| within(g, mid(&c.rect))));
                            !(near && known)
                        }
                    }
                });
                // The hint box beside a hovered item covers part of its neighbours, which then
                // match some other picture. Nothing changes place while the mouse rests on
                // an item: what a slot held before, it still holds.
                for s in &mut seen {
                    // By its middle: a half-covered item may be found by another way, with
                    // edges a few pixels off.
                    let mid = |r: &(f32, f32, f32, f32)| (r.0 + r.2 / 2.0, r.1 + r.3 / 2.0);
                    let (mx, my) = mid(&s.rect);
                    if let Some(c) = calm.iter().find(|c| (mid(&c.rect).0 - mx).abs() < s.cell * 0.25 && (mid(&c.rect).1 - my).abs() < s.cell * 0.25) {
                        s.items = c.items.clone();
                    }
                }
                // The item under the mouse is lit up, and a picture matched only just is then
                // not matched at all: it is still the item it was, as long as its slot has
                // not gone dark (picked up).
                let mid = |r: &(f32, f32, f32, f32)| (r.0 + r.2 / 2.0, r.1 + r.3 / 2.0);
                let lost = calm.iter().zip(&calm_light).find(|(c, lit)| {
                    under(&c.rect)
                        && !seen.iter().any(|s| (mid(&s.rect).0 - mid(&c.rect).0).abs() < c.cell * 0.25 && (mid(&s.rect).1 - mid(&c.rect).1).abs() < c.cell * 0.25)
                        && u32::from(light_of(&img, c.rect)) * 5 >= u32::from(**lit) * 2
                });
                if let Some((c, _)) = lost {
                    seen.push(c.clone());
                }
            } else {
                calm_light = seen.iter().map(|s| light_of(&img, s.rect)).collect();
                calm = seen.clone();
            }
            was_hovering = hovering;
            pins.retain_mut(|p| {
                let (x, y, w, h) = p.rect;
                // Only while a grid still covers the slot. With the mouse on an item its tooltip
                // can lie over so much of a grid that the grid is not found for a moment: the
                // price waits until the mouse is on none.
                if !grids.iter().any(|g| x >= g.x - 2.0 && y >= g.y - 2.0 && x + w <= g.x + g.cell * g.cols as f32 + 2.0 && y + h <= g.y + g.cell * g.rows as f32 + 2.0) {
                    return hovering;
                }
                if under(&p.rect) {
                    return true;
                }
                // The item left the slot (moved with the mouse still on it).
                if grids.iter().any(|g| cell_at(g, (x + w / 2.0, y + h / 2.0)).is_some_and(|(c, r)| g.is_empty(&img, c, r))) {
                    return false;
                }
                // The hint box of a hovered neighbour may lie over this slot: judge its look
                // only while the mouse is on no item.
                if hovering {
                    return true;
                }
                // Inside the slot frame (the hover highlight is drawn on it), with some tolerance
                // for the highlight fading and the game's own small animations.
                let now = slot_look(&img, p.rect);
                // Hovering only tints a slot: a first look far from the hovered one is of
                // another item.
                if p.look.is_none() && p.hover.is_some_and(|h| !same_picture(&h, &now)) {
                    return false;
                }
                let then = *p.look.get_or_insert(now);
                let moved = then.iter().zip(&now).filter(|(a, b)| a.abs_diff(**b) > 24).count();
                moved <= 2
            });
            for q in pins.iter().filter(|p| p.quest) {
                let (cx, cy) = (q.rect.0 + q.rect.2 / 2.0, q.rect.1 + q.rect.3 / 2.0);
                seen.retain(|s| !(cx >= s.rect.0 && cx < s.rect.0 + s.rect.2 && cy >= s.rect.1 && cy < s.rect.1 + s.rect.3));
            }
            // Equipped items: the price of the last price check on each slot.
            let checked = std::mem::take(&mut *CHECKED.lock().unwrap_or_else(|e| e.into_inner()));
            let mut equipped = Vec::new();
            let mut in_grid: Vec<((i32, i32), f64)> = Vec::new();
            late.retain(|(.., since)| since.elapsed() < LATE_CHECK);
            if let Some(inv) = grids.iter().find(|g| g.cols == 12 && g.rows == 5) {
                let slot_rect = |i: usize| {
                    let (dx, dy, w, h) = EQUIP_SLOTS[i];
                    (inv.x + dx * inv.cell, inv.y + dy * inv.cell, w * inv.cell, h * inv.cell)
                };
                let worn_at = |(mx, my): (f32, f32)| {
                    (0..EQUIP_SLOTS.len()).find(|&i| {
                        let r = slot_rect(i);
                        mx >= r.0 && mx < r.0 + r.2 && my >= r.1 && my < r.1 + r.3
                    })
                };
                let of_league = |e: &Equip| e.league.is_empty() || e.league == league;
                let mut priced: Vec<(usize, f64)> = Vec::new();
                for (place, exalted) in checked {
                    match worn_at(on_game(place)) {
                        Some(slot) => priced.push((slot, exalted)),
                        None => in_grid.push((place, exalted)),
                    }
                }
                // What is worn is where it was when the inventory opens again.
                priced.extend(late.drain(..).filter_map(|(place, exalted, _)| Some((worn_at(on_game(place))?, exalted))));
                // A tooltip priced while the mouse was on a worn item: the same, without a key.
                for (place, exalted) in std::mem::take(&mut *TIP_AT.lock().unwrap_or_else(|e| e.into_inner())) {
                    if let Some(slot) = worn_at(on_game(place))
                        && !equip.iter().any(|e| e.slot == slot && of_league(e) && (e.exalted - exalted).abs() < 0.005)
                    {
                        priced.push((slot, exalted));
                    }
                }
                let mut changed = !priced.is_empty();
                for (slot, exalted) in priced {
                    equip.retain(|e| e.slot != slot || !of_league(e));
                    equip.push(Equip { slot, exalted, look: None, league: league.clone() });
                }
                let on_slot = (0..EQUIP_SLOTS.len()).any(|i| under(&slot_rect(i)));
                equip.retain_mut(|e| {
                    let (x, y, w, h) = slot_rect(e.slot);
                    // A tooltip or the hint box may lie over the slot: judge its look only
                    // while the mouse is on no item.
                    if !of_league(e) || y < 0.0 || hovering || on_slot {
                        return true;
                    }
                    let inset = (w.min(h) * 0.15).max(4.0);
                    let (x, y) = ((x + inset).max(0.0) as usize, (y + inset).max(0.0) as usize);
                    let side = |v: f32| (v - 2.0 * inset).max(4.0) as usize;
                    let (w, h) = (side(w).min(fw.saturating_sub(x)), side(h).min(fh.saturating_sub(y)));
                    let now = coarse_look(&img, x, y, w, h);
                    let then = match e.look {
                        Some(then) => then,
                        None => {
                            e.look = Some(now);
                            changed = true;
                            now
                        }
                    };
                    let same = then.iter().zip(&now).filter(|(a, b)| a.abs_diff(**b) > 24).count() <= 2;
                    changed |= !same;
                    same
                });
                if changed && let Ok(json) = serde_json::to_vec(&equip) {
                    crate::config::write_whole(&equip_file(), &json).ok();
                }
                equipped = equip
                    .iter()
                    .filter(|e| hidden & IN_EQUIPMENT == 0 && of_league(e))
                    .map(|e| (snap_to_lines(&img, slot_rect(e.slot)), inv.cell, e.exalted, true))
                    .filter(|(r, ..)| !overlaps_tip(r))
                    .collect();
            } else {
                in_grid = checked;
            }
            // A price check on an item in a grid: its price replaces the picture's.
            let at = |r: &(f32, f32, f32, f32), x: f32, y: f32| x >= r.0 && x < r.0 + r.2 && y >= r.1 && y < r.1 + r.3;
            for (place, exalted) in in_grid {
                let (mx, my) = on_game(place);
                let slot = seen.iter().find(|s| at(&s.rect, mx, my)).map(|s| (s.rect, s.cell)).or_else(|| slot_at((mx, my)));
                let Some((rect, cell)) = slot else {
                    late.push((place, exalted, started));
                    continue;
                };
                checks.retain(|c| !at(&c.0, rect.0 + rect.2 / 2.0, rect.1 + rect.3 / 2.0));
                checks.push((rect, cell, exalted, None));
                if checks.len() > 64 {
                    checks.remove(0);
                }
            }
            checks.retain_mut(|(rect, _, _, look)| {
                let (x, y, w, h) = *rect;
                let (cx, cy) = (x + w / 2.0, y + h / 2.0);
                let Some(g) = grids.iter().find(|g| cx >= g.x && cy >= g.y && cx < g.x + g.cell * g.cols as f32 && cy < g.y + g.cell * g.rows as f32) else {
                    // As for the pins above: the tooltip may be hiding the grid.
                    return hovering;
                };
                if under(rect) || hovering {
                    return true;
                }
                // Top-left cell of the item: empty once the item is gone.
                let (c, r) = (((x + g.cell / 2.0 - g.x) / g.cell).floor().max(0.0) as u32, ((y + g.cell / 2.0 - g.y) / g.cell).floor().max(0.0) as u32);
                if g.is_empty(&img, c, r) {
                    return false;
                }
                let inset = (w.min(h) * 0.15).max(4.0);
                let (x, y) = ((x + inset).max(0.0) as usize, (y + inset).max(0.0) as usize);
                let side = |v: f32| (v - 2.0 * inset).max(4.0) as usize;
                let (w, h) = (side(w).min(fw.saturating_sub(x)), side(h).min(fh.saturating_sub(y)));
                let now = coarse_look(&img, x, y, w, h);
                let then = *look.get_or_insert(now);
                then.iter().zip(&now).filter(|(a, b)| a.abs_diff(**b) > 24).count() <= 2
            });
            for (rect, cell, exalted, _) in &checks {
                let (cx, cy) = (rect.0 + rect.2 / 2.0, rect.1 + rect.3 / 2.0);
                seen.retain(|s| !at(&s.rect, cx, cy));
                if !overlaps_tip(rect) {
                    equipped.push((*rect, *cell, *exalted, false));
                }
            }
            // A rare or magic item's price was read from its own mods: the picture in its
            // slot only names the base (a plain Ruby), so the tooltip's price is the one shown.
            for p in pins.iter().filter(|p| !p.quest && p.key.starts_with("rare|")) {
                let (cx, cy) = (p.rect.0 + p.rect.2 / 2.0, p.rect.1 + p.rect.3 / 2.0);
                seen.retain(|s| !(cx >= s.rect.0 && cx < s.rect.0 + s.rect.2 && cy >= s.rect.1 && cy < s.rect.1 + s.rect.3));
            }
            let pinned: Vec<_> = pins
                .iter()
                .filter(|p| !p.quest)
                .filter(|p| !overlaps_tip(&p.rect) && !seen.iter().any(|s| s.rect.0 <= p.rect.0 + 1.0 && s.rect.1 <= p.rect.1 + 1.0 && s.rect.0 + s.rect.2 >= p.rect.0 + p.rect.2 - 1.0 && s.rect.1 + s.rect.3 >= p.rect.1 + p.rect.3 - 1.0))
                .map(|p| (p.rect, p.cell, p.key.clone()))
                .collect();
            last = seen.clone();
            // Places set to "hover": only the item under the mouse keeps its label.
            if hovered != 0 {
                let under = |r: &(f32, f32, f32, f32)| cursor.is_some_and(|(mx, my)| mx >= r.0 && mx < r.0 + r.2 && my >= r.1 && my < r.1 + r.3);
                // The hovered slot is tinted and a tooltip may cover its neighbours, so the
                // item under the mouse is the one seen there before the mouse came, when
                // there is one.
                let before = calm.iter().find(|c| hovered & c.place != 0 && under(&c.rect)).cloned();
                seen.retain(|s| hovered & s.place == 0 || (before.is_none() && under(&s.rect)));
                if let Some(item) = before {
                    seen.retain(|s| !under(&s.rect));
                    seen.push(item);
                }
                cards.retain(|c| hovered & c.3 == 0 || under(&c.0));
                if hovered & IN_EQUIPMENT != 0 {
                    equipped.retain(|e| !e.3 || under(&e.0));
                }
            }
            tracing::debug!(items = seen.len(), tooltip = tooltip.is_some(), pinned = pinned.len(), took = ?started.elapsed(), "scanned");
            let crowded = seen.iter().filter_map(|s| Some((s.rect.0, s.rect.1, count_end(&img, s)?))).collect();
            // After everything that clears labels from under a tooltip: these are in it.
            seen.extend(essences);
            // A tooltip is of an item in a window, or of one lying on the ground.
            let checkable = !grids.is_empty() || stash.is_some() || named || titled;
            let scene = Scene { game, cursor: cursor_screen, checkable, seen, tooltip, pinned, equipped, cards, classes, crowded };
            // Out in the world there is nothing to show, scan after scan: that is said once.
            let any = checkable || scene.has_any();
            if (any || showing) && tx.send(Msg::Scene(scene)).is_err() {
                return;
            }
            showing = any;
        }
        std::thread::sleep(Duration::from_millis(450).saturating_sub(started.elapsed()).max(Duration::from_millis(150)));
    }
}

/// Read a tablet's or waystone's tooltip as a search. `title_h` is the height of its title
/// above the black body.
fn read_tooltip(
    ocr: &sigil_overlay_win::ocr::Ocr,
    frame: &Image,
    x: usize,
    top: usize,
    w: usize,
    title_h: usize,
    h: usize,
    see_through: bool,
) -> Option<TipSeen> {
    let t = Instant::now();
    let (lines, bar) = tooltip_lines(ocr, frame, (x, top, w, h), title_h, see_through)?;
    let Some(query) = crate::tooltip::parse(&lines) else {
        tracing::debug!(?lines, "tooltip not understood");
        if cfg!(test) {
            println!("  lines {lines:?}");
        }
        return None;
    };
    tracing::debug!(?query, took = ?t.elapsed(), "tooltip read");
    Some(TipSeen { title: bar, query })
}

/// OCR a tooltip: the title strip first (cheap), the whole tooltip only for tablets and
/// waystones. Its lines, and where its title is.
fn tooltip_lines(
    ocr: &sigil_overlay_win::ocr::Ocr,
    frame: &Image,
    (x, top, w, h): (usize, usize, usize, usize),
    title_h: usize,
    see_through: bool,
) -> Option<(Vec<String>, (f32, f32, f32, f32))> {
    // What shows through a see-through tooltip is dim, its text bright: only the text is
    // left for the reader, or the window's own words behind would break the lines up.
    let crop = |x: usize, y: usize, w: usize, h: usize| {
        let mut px = crop(frame, x, y, w, h);
        if see_through {
            for p in px.chunks_exact_mut(4) {
                if p[0].max(p[1]).max(p[2]) < 80 {
                    p[..3].fill(0);
                }
            }
        }
        px
    };
    let title = ocr.read(&crop(x, top, w, title_h), w as u32, title_h as u32);
    let header: Vec<String> = title.iter().map(|l| l.text.clone()).collect();
    let first = title.iter().map(|l| l.rect.1).fold(f32::MAX, f32::min);
    let title_top = top as f32 + (first - title_h as f32 * 0.25).max(0.0);
    let bar = (x as f32, title_top, w as f32, top as f32 + title_h as f32 - title_top);
    if !crate::tooltip::is_map_item(&header) {
        if cfg!(test) {
            println!("  header {header:?}");
        }
        return None;
    }
    let body = ocr.read(&crop(x, top + title_h, w, h - title_h), w as u32, (h - title_h) as u32);
    let mut lines = header;
    lines.extend(body.iter().map(|l| l.text.clone()));
    Some((lines, bar))
}

/// Where the item's stack size (white digits, top left) ends: its right edge in the frame.
fn count_end(frame: &Image, seen: &Seen) -> Option<f32> {
    let (x, y, w, h) = seen.rect;
    // Only one-cell items stack.
    if w > seen.cell * 1.5 || h > seen.cell * 1.5 || x < 0.0 || y < 0.0 {
        return None;
    }
    let (fw, fh) = (frame.width, frame.height);
    let (x0, x1) = (x as usize, ((x + w * 0.8) as usize).min(fw));
    let (y0, y1) = ((y + h * 0.06) as usize, ((y + h * 0.36) as usize).min(fh));
    let lit = |xx: usize| {
        (y0..y1)
            .filter(|yy| {
                let i = (yy * fw + xx) * 4;
                frame.bgra[i] >= 180 && frame.bgra[i + 1] >= 180 && frame.bgra[i + 2] >= 180
            })
            .count()
            >= 2
    };
    // Digits start near the left edge and follow each other closely.
    let gap = (w * 0.12) as usize;
    let first = (x0..x0 + (w * 0.25) as usize).find(|xx| *xx < fw && lit(*xx))?;
    let (mut end, mut xx) = (first, first);
    while xx < x1 && xx - end <= gap {
        if lit(xx) {
            end = xx;
        }
        xx += 1;
    }
    Some(end as f32)
}

/// Mean brightness of an item's place in the frame.
fn light_of(frame: &Image, rect: (f32, f32, f32, f32)) -> u8 {
    let (fw, fh) = (frame.width, frame.height);
    let (x0, y0) = ((rect.0.max(0.0) as usize).min(fw), (rect.1.max(0.0) as usize).min(fh));
    let (x1, y1) = (((rect.0 + rect.2).max(0.0) as usize).min(fw), ((rect.1 + rect.3).max(0.0) as usize).min(fh));
    let (mut sum, mut n) = (0u32, 0u32);
    for y in (y0..y1).step_by(3) {
        for x in (x0..x1).step_by(3) {
            let i = (y * fw + x) * 4;
            sum += u32::from(frame.bgra[i].max(frame.bgra[i + 1]).max(frame.bgra[i + 2]));
            n += 1;
        }
    }
    (sum / n.max(1)) as u8
}

/// Whether a strip of the screen can be a tooltip's title: letters, with dark around them. On
/// titles 7 to 21% of the strip is lit and half of it or more is dark.
fn lettered(frame: &Image, x: usize, y: usize, w: usize, h: usize) -> bool {
    let (mut lit, mut dark, mut all) = (0usize, 0usize, 0usize);
    for row in y..y + h {
        for p in frame.bgra[(row * frame.width + x) * 4..][..w * 4].as_chunks::<4>().0.iter().step_by(3) {
            let level = p[0].max(p[1]).max(p[2]);
            lit += usize::from(level > 110);
            dark += usize::from(level < 40);
            all += 1;
        }
    }
    (all / 100..=all * 2 / 5).contains(&lit) && dark * 3 >= all && all > 0
}

/// The title bar of a tooltip, found as what it is: a thin rule of one even colour along
/// its top, a dark band under it with the item's name in it. `(left, top, width)` of the
/// one nearest the mouse that spans it sideways. For tooltips whose body is see-through
/// (over a bright window), which are no black panel.
fn find_title_bar(frame: &Image, cursor: (f32, f32)) -> Option<(usize, usize, usize)> {
    if cursor.0 < 0.0 || cursor.1 < 0.0 || cursor.0 >= frame.width as f32 || cursor.1 >= frame.height as f32 {
        return None;
    }
    nearest_bar(frame, &title_rules(frame, cursor.0 as usize), cursor.1 as usize)
}

/// The even rules running through column `cx` with the dark band of a name under them, from
/// the top down: `(y, left, right)`.
fn title_rules(frame: &Image, cx: usize) -> Vec<(usize, usize, usize)> {
    let (fw, fh) = (frame.width, frame.height);
    let level = |x: usize, y: usize| {
        let i = (y * fw + x) * 4;
        i32::from(frame.bgra[i].max(frame.bgra[i + 1]).max(frame.bgra[i + 2]))
    };
    // The band under the rule: this many rows, starting a few rows below it.
    let (skip, band, min_w) = (fh * 6 / 1080, fh * 18 / 1080, fh / 4);
    let mut rules: Vec<(usize, usize, usize)> = Vec::new();
    for y in 0..fh.saturating_sub(skip + band + 1) {
        let even = level(cx, y);
        if !(60..=170).contains(&even) {
            continue;
        }
        // The rule runs both ways from the mouse's column while it keeps its colour.
        let same = |x: usize| (level(x, y) - even).abs() <= 6;
        let (mut left, mut miss, mut x) = (cx, 0, cx);
        while x > 0 && miss <= 2 {
            x -= 1;
            if same(x) { left = x; miss = 0 } else { miss += 1 }
        }
        let (mut right, mut miss, mut x) = (cx, 0, cx);
        while x + 1 < fw && miss <= 2 {
            x += 1;
            if same(x) { right = x; miss = 0 } else { miss += 1 }
        }
        if right - left < min_w {
            continue;
        }
        // Under it: dark, with the bright letters of a name and nothing else.
        let named = |from: usize, least_dark: usize| {
            let (mut dark, mut bright, mut all) = (0usize, 0usize, 0usize);
            for yy in (from..from + band).step_by(2) {
                for xx in (left..=right).step_by(3) {
                    let v = level(xx, yy);
                    all += 1;
                    dark += usize::from(v < 40);
                    bright += usize::from(v > 150);
                }
            }
            dark * 100 >= all * least_dark && bright * 200 >= all && bright * 4 <= all
        };
        if named(y + skip, 75) {
            rules.push((y, left, right));
        } else if y >= skip + band && y <= fh * 50 / 1080 && named(y - skip - band, 60) {
            // A tooltip against the top of the screen: its bar's upper rule is cut off, and
            // this is the lower one, with the name above it (a long name in the bar's large
            // letters leaves less of it dark). The bar starts at the top.
            rules.push((0, left, right));
        }
    }
    rules
}

/// Of the rules of one column, the title bar nearest to height `cy`: `(left, top, width)`.
fn nearest_bar(frame: &Image, rules: &[(usize, usize, usize)], cy: usize) -> Option<(usize, usize, usize)> {
    let (fw, fh) = (frame.width, frame.height);
    // The nearest one to the mouse, above it rather than below. The bar's lower rule has
    // the tooltip's first lines under it and passes too: of rules stacked closely with the
    // same ends, the top one is the bar's.
    let away = |y: usize| if y <= cy { cy - y } else { (y - cy) * 2 };
    let mut bar = *rules.iter().min_by_key(|r| away(r.0))?;
    while let Some(upper) = rules.iter().rev().find(|r| r.0 < bar.0 && bar.0 - r.0 <= fh * 60 / 1080 && r.1.abs_diff(bar.1) <= 8 && r.2.abs_diff(bar.2) <= 8) {
        bar = *upper;
    }
    // The ornaments at the bar's two ends lie outside the rule.
    let cap = fh * 30 / 1080;
    let x0 = bar.1.saturating_sub(cap);
    Some((x0, bar.0.saturating_sub(2), (bar.2 + cap).min(fw - 1) - x0))
}

/// A rare item's tooltip, found by its yellow two-line title: the title bar and the area
/// of its body. The body is see-through over the game world, so it is no black panel.
fn find_rare_tip(frame: &Image) -> Option<((usize, usize, usize, usize), (usize, usize, usize, usize))> {
    let (fw, fh) = (frame.width, frame.height);
    let is_yellow = |p: &[u8]| {
        let (b, g, r) = (i32::from(p[0]), i32::from(p[1]), i32::from(p[2]));
        // A rare's name: (240, 224, 80) and close to it.
        // The gold of window headers has more blue: (216, 184, 112).
        r > 205 && g > 180 && (0..=45).contains(&(r - g)) && (40..98).contains(&b)
    };
    let yellow = |x: usize, y: usize| is_yellow(&frame.bgra[(y * fw + x) * 4..][..3]);
    // Title-yellow pixels counted in coarse cells; a title is a connected patch of them
    // (words and its two lines are less than two cells apart).
    let cell = (fh / 68).max(8);
    let (gw, gh) = (fw / cell, fh / cell);
    let mut count = vec![0u16; gw * gh];
    for y in (0..gh * cell).step_by(2) {
        let row = &frame.bgra[y * fw * 4..][..gw * cell * 4];
        for (i, p) in row.chunks(8).enumerate() {
            if is_yellow(p) {
                count[(y / cell) * gw + i * 2 / cell] += 1;
            }
        }
    }
    let (min_h, max_h) = (fh * 30 / 1000, fh * 80 / 1000);
    let mut seen = vec![false; gw * gh];
    let mut best: Option<(usize, usize, usize, usize, usize)> = None;
    for start in 0..gw * gh {
        if seen[start] || count[start] < 2 {
            continue;
        }
        let (mut stack, mut cells) = (vec![start], Vec::new());
        seen[start] = true;
        while let Some(c) = stack.pop() {
            cells.push(c);
            let (cx, cy) = ((c % gw) as isize, (c / gw) as isize);
            for dy in -1..=1isize {
                for dx in -2..=2isize {
                    let (nx, ny) = (cx + dx, cy + dy);
                    if nx < 0 || ny < 0 || nx >= gw as isize || ny >= gh as isize {
                        continue;
                    }
                    let n = ny as usize * gw + nx as usize;
                    if !seen[n] && count[n] >= 2 {
                        seen[n] = true;
                        stack.push(n);
                    }
                }
            }
        }
        // The patch's exact box, from its pixels.
        let (mut x0, mut y0, mut x1, mut y1, mut n) = (fw, fh, 0, 0, 0);
        for c in &cells {
            let (cx, cy) = ((c % gw) * cell, (c / gw) * cell);
            for y in (cy..cy + cell).step_by(2) {
                for x in (cx..cx + cell).step_by(2) {
                    if yellow(x, y) {
                        (x0, y0, x1, y1, n) = (x0.min(x), y0.min(y), x1.max(x), y1.max(y), n + 1);
                    }
                }
            }
        }
        if n < 150 {
            continue;
        }
        let (w, h) = (x1 - x0, y1 + 1 - y0);
        if (min_h..=max_h).contains(&h) && w >= fh * 60 / 1000 && w <= fh * 700 / 1000 && best.is_none_or(|b| n > b.4) {
            best = Some((x0, y0, w, h, n));
        }
    }
    let (tx, ty, tw, th, _) = best?;
    // The title bar is opaque and dark: it runs out from the text to the frame's ornaments.
    let mid = ty + th / 2;
    // The bar has a lighter upper half and the row between the two lines may fall in it:
    // of the rows around the middle, follow the darkest.
    let level = |x: usize, y: usize| {
        let i = (y * fw + x) * 4;
        frame.bgra[i].max(frame.bgra[i + 1]).max(frame.bgra[i + 2])
    };
    let mid = [mid.saturating_sub(3), mid, (mid + 3).min(fh - 1)]
        .into_iter()
        .min_by_key(|y| (tx.saturating_sub(12)..tx).map(|x| u32::from(level(x, *y))).sum::<u32>())
        .unwrap_or(mid);
    let dark = |x: usize| level(x, mid) < 48 || yellow(x, mid);
    let mut left = tx;
    while left > 0 && dark(left - 1) {
        left -= 1;
    }
    let mut right = tx + tw;
    while right + 1 < fw && dark(right + 1) {
        right += 1;
    }
    let pad = th / 3;
    let title = (left, ty.saturating_sub(pad), right - left, (th + 2 * pad).min(fh - ty.saturating_sub(pad)));
    let body_top = ty + th + pad;
    let body_h = (fh * 55 / 100).min(fh.saturating_sub(body_top));
    (body_h > th && right - left > th * 3).then_some((title, (left, body_top, right - left, body_h)))
}

/// Read a rare item's tooltip. The body is read from its mod text alone (the game's
/// mod blue, white on black for the reader): whatever shows through the tooltip from the
/// world behind it is left out. `None` when there is no such tooltip.
#[cfg(test)]
fn read_rare_tip(ocr: &sigil_overlay_win::ocr::Ocr, frame: &Image) -> Option<(TipSeen, (f32, f32, f32, f32))> {
    read_rare_mask(ocr, frame, &rare_mask(frame)?, false)
}

/// A rare tooltip's place and its text alone, white on black.
struct RareMask {
    title: (usize, usize, usize, usize),
    body: (usize, usize, usize, usize),
    mask: Vec<u8>,
    red_mask: Vec<u8>,
    red: usize,
    /// Bright pixels of any colour in each row of the body: where text is.
    bright: Vec<u16>,
    /// Where the text is, coarsely: the world moving behind the tooltip does not change it.
    look: Vec<u8>,
}

impl RareMask {
    /// The same tooltip as the one that gave `look`?
    fn same_as(&self, title: (usize, usize, usize, usize), look: &[u8]) -> bool {
        self.title == title && self.look.len() == look.len() && self.look.iter().zip(look).filter(|(a, b)| a != b).count() <= 2
    }
}

fn rare_mask(frame: &Image) -> Option<RareMask> {
    let (title, body) = find_rare_tip(frame)?;
    Some(mask_of(frame, title, body))
}

/// The text of a tooltip's body by its colours, for a title and body found either way.
fn mask_of(frame: &Image, title: (usize, usize, usize, usize), body: (usize, usize, usize, usize)) -> RareMask {
    let (bx, by, bw, bh) = body;
    let fw = frame.width;
    let mut mask = vec![0u8; bw * bh * 4];
    let mut red_mask = vec![0u8; bw * bh * 4];
    let mut red = 0usize;
    let mut bright = vec![0u16; bh];
    // Lit text pixels in cells of 16 by 8.
    let (cw, ch) = (bw.div_ceil(16), bh.div_ceil(8));
    let mut lit_in = vec![0u16; cw * ch];
    for y in 0..bh {
        for x in 0..bw {
            let i = ((by + y) * fw + bx + x) * 4;
            let (b, g, r) = (i32::from(frame.bgra[i]), i32::from(frame.bgra[i + 1]), i32::from(frame.bgra[i + 2]));
            // Mod text is (136, 136, 255), its edges the same hue, darker.
            let blue = b > 120 && (r - g).abs() < 16 && r * 100 > b * 40 && r * 100 < b * 66;
            // Mods of socketed runes are a paler blue: (184, 216, 240).
            let pale = b > 140 && g * 100 > b * 84 && g * 100 < b * 96 && r * 100 > b * 68 && r * 100 < b * 84;
            // A fractured or desecrated mod is gold: (160, 144, 96).
            let gold = (120..190).contains(&r) && g * 100 > r * 84 && g * 100 < r * 96 && b * 100 > r * 52 && b * 100 < r * 67;
            // "Corrupted": (208, 88, 88).
            let is_red = r > 130 && g * 100 < r * 50 && b * 100 < r * 50 && (g - b).abs() < 14;
            red += usize::from(is_red);
            bright[y] += u16::from(r.max(g).max(b) > 165);
            if (blue || pale) && b > 200 || gold && r > 150 || is_red && r > 190 {
                lit_in[(y / 8) * cw + x / 16] += 1;
            }
            let v = if blue || pale { (b + 40).min(255) as u8 } else if gold { (r + 70).min(255) as u8 } else { 0 };
            let o = (y * bw + x) * 4;
            mask[o..o + 4].copy_from_slice(&[v, v, v, 255]);
            let v = if is_red { 255 } else { 0 };
            red_mask[o..o + 4].copy_from_slice(&[v, v, v, 255]);
        }
    }
    let look = lit_in.iter().map(|n| u8::from(*n >= 4)).collect();
    RareMask { title, body, mask, red_mask, red, bright, look }
}

fn read_rare_mask(ocr: &sigil_overlay_win::ocr::Ocr, frame: &Image, found: &RareMask, magic: bool) -> Option<(TipSeen, (f32, f32, f32, f32))> {
    let t = Instant::now();
    let ((tx, ty, tw, th), (_, by, bw, bh)) = (found.title, found.body);
    let (mask, red_mask, red) = (&found.mask, &found.red_mask, found.red);
    let title = ocr.read(&crop(frame, tx, ty, tw, th), tw as u32, th as u32);
    let mut header: Vec<(f32, String)> = title.iter().map(|l| (l.rect.1, l.text.trim().to_owned())).filter(|(_, l)| l.len() >= 3).collect();
    header.sort_by(|a, b| a.0.total_cmp(&b.0));
    // Name and base type: a rare's two title lines. A magic item has one, its name.
    if header.len() != if magic { 1 } else { 2 } {
        return None;
    }
    let base = header.last()?.1.clone();
    let mut lines: Vec<(String, f32)> = ocr.read(mask, bw as u32, bh as u32).into_iter().map(|l| (l.text, l.rect.1)).collect();
    lines.sort_by(|a, b| a.1.total_cmp(&b.1));
    // Lines far below the last one are not the tooltip's (blue text of the world).
    let mut gaps: Vec<f32> = lines.windows(2).map(|w| w[1].1 - w[0].1).collect();
    gaps.sort_by(f32::total_cmp);
    if let Some(usual) = gaps.get(gaps.len() / 2).copied() {
        let cut = lines.windows(2).position(|w| w[1].1 - w[0].1 > usual * 6.0).map(|i| i + 1);
        lines.truncate(cut.unwrap_or(lines.len()));
    }
    // Every row of text among the mods must be a line that was read: a mod in a colour
    // not known here, or one the reader dropped, would be missing from the price.
    let wordy = |t: &str| t.split_whitespace().filter(|w| w.chars().filter(|c| c.is_alphabetic()).count() >= 2).count() >= 2;
    let mut unread: Vec<f32> = Vec::new();
    if let (Some(usual), Some(first), Some(last)) = (gaps.get(gaps.len() / 2).copied(), lines.iter().find(|l| wordy(&l.0)).map(|l| l.1), lines.last().map(|l| l.1)) {
        let (from, to) = ((first - usual * 0.2).max(0.0) as usize, ((last + usual * 1.35) as usize).min(bh));
        let mut y = from;
        while y < to {
            if found.bright[y] < 10 {
                y += 1;
                continue;
            }
            let top = y;
            while y < bh && found.bright[y] >= 10 {
                y += 1;
            }
            let (mid, height) = ((top + y) as f32 / 2.0, (y - top) as f32);
            // Rules and bars are thinner than text; the world past the tooltip's end is taller.
            if height >= 7.0 && height <= usual * 1.1 && !lines.iter().any(|l| mid >= l.1 - usual * 0.35 && mid <= l.1 + usual) {
                tracing::debug!(top, height, "rare tooltip: a row of text was not read");
                unread.push(mid);
            }
        }
    }
    // "Corrupted" is written in red under the mods (other red may be anything).
    let said = if red > 60 { ocr.read(red_mask, bw as u32, bh as u32) } else { Vec::new() };
    if let Some(state) = said.iter().map(|l| l.text.to_ascii_lowercase()).find(|l| l.contains("corrupt")) {
        let state = if state.contains("twice") { crate::tooltip::TWICE_CORRUPTED } else { crate::tooltip::CORRUPTED };
        lines.push((state.to_owned(), lines.last().map_or(0.0, |l| l.1 + 1.0)));
    }
    tracing::debug!(%base, ?lines, ?unread, took = ?t.elapsed(), "rare tooltip read");
    let bottom = lines.last().map_or(by as f32, |l| by as f32 + l.1 + th as f32);
    let bar = (tx as f32, ty as f32, tw as f32, th as f32);
    let area = (tx as f32, ty as f32, tw as f32, bottom - ty as f32);
    // A rare tablet or waystone is searched like any other: by its kind and what it rolls.
    if crate::tooltip::is_map_item(std::slice::from_ref(&base)) {
        // What a waystone gives stands in grey above its mods: all of its text is read for it.
        // With a number of it unread there is no price, not one for what its mods do.
        let end = (bottom as usize + th).min(frame.height);
        let whole = || tooltip_lines(ocr, frame, (tx, ty, tw, end.checked_sub(ty)?), by - ty, true).map(|(lines, _)| lines);
        if base.to_uppercase().contains("WAYSTONE") && let Some(all) = whole().filter(|all| crate::tooltip::names_bonuses(all)) {
            return Some((TipSeen { title: bar, query: crate::tooltip::parse(&all)? }, area));
        }
        let mut all = vec![base];
        all.extend(lines.into_iter().map(|l| l.0));
        // Every row must have been read, or the search would be for a lesser item.
        let query = crate::tooltip::parse(&all).filter(|_| unread.is_empty())?;
        return Some((TipSeen { title: bar, query }, area));
    }
    let rare = crate::tooltip::RareTip { base: base.clone(), magic, lines, unread };
    Some((TipSeen { title: bar, query: crate::tooltip::Query { kind: base, filters: Vec::new(), rare: Some(rare) } }, area))
}

fn crop(frame: &Image, x: usize, y: usize, w: usize, h: usize) -> Vec<u8> {
    let fw = frame.width;
    let mut out = Vec::with_capacity(w * h * 4);
    for row in y..y + h {
        out.extend_from_slice(&frame.bgra[(row * fw + x) * 4..(row * fw + x + w) * 4]);
    }
    out
}

/// The coarse look of a slot, inside its frame (the hover highlight is drawn on the frame).
fn slot_look(frame: &Image, (x, y, w, h): (f32, f32, f32, f32)) -> [u8; 16] {
    let (fw, fh) = (frame.width, frame.height);
    let inset = (w * 0.15).max(4.0);
    let (x, y) = ((x + inset).max(0.0) as usize, (y + inset).max(0.0) as usize);
    let side = |v: f32| (v - 2.0 * inset).max(4.0) as usize;
    coarse_look(frame, x, y, side(w).min(fw.saturating_sub(x)), side(h).min(fh.saturating_sub(y)))
}

/// Whether two looks are of one item, whatever tint lies evenly over one of them: the same
/// item differs in one field at most, another item in five or more.
fn same_picture(a: &[u8; 16], b: &[u8; 16]) -> bool {
    let mean = |l: &[u8; 16]| l.iter().map(|v| i32::from(*v)).sum::<i32>() / 16;
    let (ma, mb) = (mean(a), mean(b));
    a.iter().zip(b).filter(|(x, y)| ((i32::from(**x) - ma) - (i32::from(**y) - mb)).abs() > 24).count() < 4
}

/// Mean brightness of 4×4 blocks of a region: a picture that survives small changes.
fn coarse_look(frame: &Image, x: usize, y: usize, w: usize, h: usize) -> [u8; 16] {
    let fw = frame.width;
    let mut out = [0u8; 16];
    for by in 0..4 {
        for bx in 0..4 {
            let (mut sum, mut n) = (0u32, 0u32);
            for yy in (y + by * h / 4..y + (by + 1) * h / 4).step_by(2) {
                for xx in (x + bx * w / 4..x + (bx + 1) * w / 4).step_by(2) {
                    let i = (yy * fw + xx) * 4;
                    if let Some(p) = frame.bgra.get(i..i + 3) {
                        sum += (p[0] as u32 + p[1] as u32 + p[2] as u32) / 3;
                        n += 1;
                    }
                }
            }
            out[by * 4 + bx] = (sum / n.max(1)) as u8;
        }
    }
    out
}

fn region_hash(frame: &Image, x: usize, y: usize, w: usize, h: usize) -> u64 {
    let fw = frame.width;
    let mut hash = 0xcbf2_9ce4_8422_2325u64 ^ ((x as u64) << 32 | y as u64);
    for row in (y..y + h).step_by(3) {
        for col in (x..x + w).step_by(3) {
            let i = (row * fw + col) * 4;
            for &b in &frame.bgra[i..i + 3] {
                hash = (hash ^ (b >> 4) as u64).wrapping_mul(0x100_0000_01b3);
            }
        }
    }
    hash
}

/// When the last search started by hovering a rare began.
static HOVER_SEARCH: std::sync::Mutex<Option<Instant>> = std::sync::Mutex::new(None);
/// Hovering starts a search of the trade site this often at most, however many items the
/// mouse passes over: the site's allowance stays with the price check the player asks for.
const HOVER_SEARCH_EVERY: Duration = Duration::from_secs(10);

/// How long a search started by hovering must still wait; `None` takes the turn.
fn hover_search_wait() -> Option<Duration> {
    let mut last = HOVER_SEARCH.lock().unwrap_or_else(|e| e.into_inner());
    match last.map(|at| at.elapsed()) {
        Some(since) if since < HOVER_SEARCH_EVERY => Some(HOVER_SEARCH_EVERY - since),
        _ => {
            *last = Some(Instant::now());
            None
        }
    }
}

/// One trade search + one fetch for a tooltip: the estimate in exalted, and the summary of
/// the live search when there was one (none when the price came from a shared check).
async fn price_tooltip(
    services: &Services,
    trade: &sigil_trade::TradeClient,
    league: &str,
    body: &serde_json::Value,
    share: bool,
) -> anyhow::Result<(Option<f64>, Option<crate::api::CheckReport>)> {
    // Another Sigil user priced the same tablet or waystone in the last hour: no trade search.
    let key = sigil_trade::check_key(league, body);
    if let Some(hit) = services.api.shared_check(league, &key).await {
        tracing::info!(minutes = hit.minutes_ago(), reports = hit.reports, "tooltip price from a shared check");
        return Ok((hit.estimate_ex, None));
    }
    // Known already, as a rule. With Sigil's server not answering the listings could not be
    // valued, and the search would be for nothing.
    services.api.price(league, item_id("Divine Orb")).await?;
    // Nobody asked for this one: the last searches of the trade site's windows stay with the
    // price checks the player does ask for.
    if !trade.spares_search(TIP_RESERVE).await {
        return Err(sigil_trade::TradeError::RateLimited(Duration::from_secs(10)).into());
    }
    let search = trade.search(league, body).await?;
    let first: Vec<String> = search.result.iter().take(10).cloned().collect();
    if first.is_empty() {
        let report = crate::api::CheckReport::of(None, 0, &[]);
        if share {
            services.api.report_check(league, &key, &report).await;
        }
        return Ok((None, Some(report)));
    }
    let listings = trade.fetch(&search.id, &first).await?;
    let mut rates: HashMap<String, Option<f64>> = HashMap::new();
    let mut values = Vec::new();
    for l in &listings {
        if !rates.contains_key(&l.currency) {
            let rate = if l.currency == "exalted" {
                Some(1.0)
            } else {
                match sigil_trade::currency_name(&l.currency) {
                    // With a rate missing the estimate would be off.
                    Some(name) => services.api.price(league, item_id(name)).await?.map(|p| f64::from(p.exalted)),
                    None => None,
                }
            };
            rates.insert(l.currency.clone(), rate);
        }
        if let Some(Some(rate)) = rates.get(&l.currency) {
            values.push(l.amount * rate);
        }
    }
    let value = sigil_trade::estimate(&values, search.total).map(|e| e.value);
    let report = crate::api::CheckReport::of(value, search.total, &values);
    if share && value.is_some() {
        services.api.report_check(league, &key, &report).await;
    }
    Ok((value, value.is_some().then_some(report)))
}

/// The tooltip's price, top right in its title bar (`?` grey: nothing listed).
fn tooltip_label(scene: &Scene, tips: &HashMap<String, Tip>, prices: &HashMap<ItemId, Price>, unit: PriceUnit) -> Option<Label> {
    let tip = scene.tooltip.as_ref()?;
    let Some(Tip::Done { exalted, failed: false, .. }) = tips.get(&tip.query.key()) else { return None };
    let rates = Rates::from(prices);
    let (text, color) = match exalted {
        Some(ex) => {
            let ex = *ex as f32;
            let tier = Tier::of(ex, rates.divine.map_or(0.0, |d| ex / d));
            let about = if tip.query.rare.is_some() { "~" } else { "" };
            (format!("{about}{}", format_value(ex, unit, rates)), tier_text(tier))
        }
        None => ("?".to_owned(), 0x8a8f9c),
    };
    let (x, y, w, h) = tip.title;
    let dot = (h / 30.0).round().max(1.0);
    // The plate is 9 dots tall and starts 2 dots below the rect's top: centre it in the bar,
    // clear of the corner ornament.
    let top = y + (h - 9.0 * dot) / 2.0 - 2.0 * dot;
    let right = x + w - h * 0.9;
    Some(Label {
        rect: (x, top, right - x, h),
        dot: dot as i32,
        text,
        color,
        border: None,
        alpha: 1.0,
    })
}

/// Prices of tablets and waystones read from their tooltips, on their slots.
fn pinned_labels(scene: &Scene, tips: &HashMap<String, Tip>, prices: &HashMap<ItemId, Price>, unit: PriceUnit) -> Vec<Label> {
    let rates = Rates::from(prices);
    scene
        .pinned
        .iter()
        .filter_map(|((x, y, w, h), cell, key)| {
            let Some(Tip::Done { exalted: Some(ex), failed: false, .. }) = tips.get(key) else { return None };
            let ex = *ex as f32;
            let tier = Tier::of(ex, rates.divine.map_or(0.0, |d| ex / d));
            Some(Label {
                rect: (*x, *y, *w, *h),
                dot: font_pixel(*cell),
                // An estimate from similar items: marked "about", and no tier border.
                text: format!("{}{}", if key.starts_with("rare|") { "~" } else { "" }, format_value(ex, unit, rates)),
                color: tier_text(tier),
                border: (tier >= Tier::Mid && !key.starts_with("rare|")).then(|| tier.color()),
                alpha: 1.0,
            })
        })
        .collect()
}

/// Prices of equipped items, from the last price check on each slot.
fn equipped_labels(scene: &Scene, prices: &HashMap<ItemId, Price>, unit: PriceUnit) -> Vec<Label> {
    let rates = Rates::from(prices);
    scene
        .equipped
        .iter()
        .map(|((x, y, w, h), cell, ex, slot)| {
            let ex = *ex as f32;
            let tier = Tier::of(ex, rates.divine.map_or(0.0, |d| ex / d));
            Label {
                rect: (*x, *y, *w, *h),
                dot: font_pixel(*cell),
                text: format_value(ex, unit, rates),
                color: tier_text(tier),
                border: (tier >= Tier::Mid).then(|| tier.color()),
                // Equipped gear sits over the character art: a quieter label.
                alpha: if *slot { 0.75 } else { 1.0 },
            }
        })
        .collect()
}

/// The special stash tab table (`data/stash-tabs.json`, from poe2pricer, MIT).
fn stash_layouts() -> sigil_vision::StashLayouts {
    #[derive(serde::Deserialize)]
    struct File {
        reference_height: f32,
        folder_drop: f32,
        tabs: Vec<Tab>,
    }
    #[derive(serde::Deserialize)]
    struct Tab {
        kind: String,
        slots: Vec<SlotSpec>,
    }
    #[derive(serde::Deserialize)]
    struct SlotSpec {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        name: String,
    }
    let file: File = serde_json::from_str(include_str!("../data/stash-tabs.json")).expect("stash-tabs.json");
    sigil_vision::StashLayouts {
        reference_height: file.reference_height,
        folder_drop: file.folder_drop,
        tabs: file
            .tabs
            .into_iter()
            .map(|t| sigil_vision::TabLayout {
                kind: t.kind,
                slots: t
                    .slots
                    .into_iter()
                    .map(|s| sigil_vision::Slot { x: s.x, y: s.y, w: s.w, h: s.h, item: item_id(&s.name).0 })
                    .collect(),
            })
            .collect(),
    }
}

/// The cell of a grid that a point of the frame is on, if it is on the grid.
fn cell_at(g: &Grid, (x, y): (f32, f32)) -> Option<(u32, u32)> {
    let (c, r) = (((x - g.x) / g.cell).floor(), ((y - g.y) / g.cell).floor());
    (c >= 0.0 && r >= 0.0 && c < g.cols as f32 && r < g.rows as f32).then_some((c as u32, r as u32))
}

fn seen_item(grid: &Grid, hit: &sigil_vision::Hit, catalog: &Catalog) -> Seen {
    let rect = grid.rect(hit.col, hit.row, hit.w as u32, hit.h as u32);
    let mut items: Vec<ItemId> = catalog.same_art(hit.item).iter().map(|&i| ItemId(i)).collect();
    if items.is_empty() {
        items.push(ItemId(hit.item));
    }
    Seen { rect, cell: grid.cell, items, place: 0, qty: 1.0 }
}

/// Move each edge of an item's rectangle onto the pixel its grid line is actually drawn on
/// (the fitted lines can be half a pixel off), so the tier border covers the game's line.
/// Edges come out as whole pixels: left/top on the line, right/bottom just past it.
fn snap_to_lines(img: &Image, (x, y, w, h): (f32, f32, f32, f32)) -> (f32, f32, f32, f32) {
    let gray = |px: isize, py: isize| -> i32 {
        if px < 0 || py < 0 || px as usize >= img.width || py as usize >= img.height {
            return 0;
        }
        let [r, g, b] = img.rgb(px as usize, py as usize);
        (r as i32 + g as i32 + b as i32) / 3
    };
    // Brightest ridge within 2 px of `at`, summed along the edge; `vertical` edges are columns.
    let line = |at: f32, vertical: bool, from: f32, to: f32| -> f32 {
        let base = at.floor() as isize;
        let (f, t) = ((from + 4.0) as isize, (to - 4.0) as isize);
        let mut best = (0i32, at.round());
        for p in base - 2..=base + 2 {
            let mut score = 0;
            for k in (f..t).step_by(2) {
                let (c, a, b) = if vertical {
                    (gray(p, k), gray(p - 2, k), gray(p + 2, k))
                } else {
                    (gray(k, p), gray(k, p - 2), gray(k, p + 2))
                };
                score += (c - a.max(b)).max(0);
            }
            if score > best.0 {
                best = (score, p as f32);
            }
        }
        best.1
    };
    let (x0, x1) = (line(x, true, y, y + h), line(x + w, true, y, y + h));
    let (y0, y1) = (line(y, false, x, x + w), line(y + h, false, x, x + w));
    (x0, y0, x1 + 1.0 - x0, y1 + 1.0 - y0)
}

/// Cheap change detector: a sparse sample of the frame.
fn frame_hash(frame: &Image) -> u64 {
    let (w, h) = (frame.width, frame.height);
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for y in (0..h).step_by(7) {
        for x in (0..w).step_by(11) {
            let i = (y * w + x) * 4;
            // Ignore the lowest bits: tiny shimmer of animated art should not trigger a scan.
            for &b in &frame.bgra[i..i + 3] {
                hash = (hash ^ (b >> 3) as u64).wrapping_mul(0x100_0000_01b3);
            }
        }
    }
    hash
}

/// Exalted value of one divine and one chaos orb.
#[derive(Debug, Clone, Copy, Default)]
struct Rates {
    divine: Option<f32>,
    chaos: Option<f32>,
}

impl Rates {
    fn from(prices: &HashMap<ItemId, Price>) -> Self {
        let rate = |name: &str| prices.get(&item_id(name)).map(|p| p.exalted).filter(|v| *v > 0.0);
        Rates {
            divine: rate("Divine Orb").or_else(|| prices.values().find_map(|p| (p.divine > 0.0).then(|| p.exalted / p.divine))),
            chaos: rate("Chaos Orb"),
        }
    }
}

/// Rows that give a random unique of a class: what such a unique is usually worth and the
/// most one is worth, as `~2E-609D`. The usual one is the middle price, not the average,
/// which a single chase unique would carry far above what the row will give.
fn class_labels(scene: &Scene, values: Option<&HashMap<String, (f32, f32)>>, prices: &HashMap<ItemId, Price>, unit: PriceUnit) -> Vec<Label> {
    let Some(values) = values else { return Vec::new() };
    let rates = Rates::from(prices);
    scene
        .classes
        .iter()
        .filter_map(|((x, y, w, h), cell, class)| {
            let (usual, best) = *values.get(class)?;
            let tier = Tier::of(usual, rates.divine.map_or(0.0, |d| usual / d));
            Some(Label {
                rect: (*x, *y, *w, *h),
                dot: font_pixel(*cell),
                text: format!("~{}-{}", format_value(usual, unit, rates), format_value(best, unit, rates)),
                color: tier_text(tier),
                border: None,
                alpha: 1.0,
            })
        })
        .collect()
}

/// Screen pixels per font pixel on a slot of this size: one at 1080p (cell ≈ 53 px), two from
/// 1440p.
fn font_pixel(cell: f32) -> i32 {
    (cell / 36.0).round().max(1.0) as i32
}

fn build_labels(scene: &Scene, prices: &HashMap<ItemId, Price>, unit: PriceUnit) -> Vec<Label> {
    let rates = Rates::from(prices);
    // The rows of a reward list are compared with each other: what each is worth in all.
    let listed: Vec<f32> = scene
        .seen
        .iter()
        .filter(|seen| seen.place & LISTED != 0)
        .filter_map(|seen| seen.items.iter().filter_map(|i| prices.get(i)).map(|p| p.exalted * seen.qty).min_by(f32::total_cmp))
        .collect();
    let (best, worst) = (listed.iter().copied().fold(f32::MIN, f32::max), listed.iter().copied().fold(f32::MAX, f32::min));
    scene
        .seen
        .iter()
        .filter_map(|seen| {
            let known: Vec<&Price> = seen.items.iter().filter_map(|i| prices.get(i)).collect();
            let cheapest = known.iter().min_by(|a, b| a.exalted.total_cmp(&b.exalted))?;
            let shared = seen.items.len() > 1 && known.len() > 1;
            let (x, y, w, h) = seen.rect;
            let mut text = format_value(cheapest.exalted * seen.qty, unit, rates);
            // ∧: worth at least this much (the picture is shared with a pricier variant), or
            // the price rose since the previous window. ∨: it fell.
            // A currency shown in its own unit (a Divine Orb is always 1D) has a fixed price: no mark.
            let own_unit = match text.chars().last() {
                Some('D') => "Divine Orb",
                Some('E') => "Exalted Orb",
                Some('C') => "Chaos Orb",
                _ => "",
            };
            let fixed = !own_unit.is_empty() && known.iter().any(|p| p.item == item_id(own_unit));
            if fixed {
            } else if shared || cheapest.change >= TREND {
                text.push('^');
            } else if cheapest.change <= -TREND {
                text.push('v');
            }
            // The plate of the text starts this far from the slot's right edge (see
            // `Label::plate`); where it would cover the stack size, the mark goes.
            let dot = font_pixel(seen.cell);
            let plate = |text: &str| (dot * (columns(text) + 4)) as f32;
            if text.ends_with(['^', 'v'])
                && scene.crowded.iter().any(|c| c.0 == x && c.1 == y && c.2 + dot as f32 >= x + w - plate(&text))
            {
                text.pop();
            }
            let tier = cheapest.tier();
            // A row of a reward list has room beside its text: the price is twice the size,
            // in the middle of the row's height, and coloured by its place in the list (the
            // most valuable row gold, the least grey; a pricier tier keeps its own colour).
            if seen.place & LISTED != 0 {
                let dot = dot * 2;
                let total = cheapest.exalted * seen.qty;
                let color = if tier >= Tier::Mid {
                    tier.color()
                } else if listed.len() > 1 && best > worst && total >= best {
                    Tier::Top.color()
                } else if listed.len() > 1 && best > worst && total <= worst {
                    tier_text(Tier::Junk)
                } else if tier == Tier::Junk {
                    tier_text(Tier::Junk)
                } else {
                    // Worth an exalted or more, under the blue tier: green, so no price in a
                    // list is plain white.
                    0x7ddc8a
                };
                // The plate (9 dots high) is drawn 2 dots under the rect's top, and ends 2
                // dots before the rect's right edge.
                let top = y + (h - (dot * 9) as f32) / 2.0 - (dot * 2) as f32;
                let (x, w) = if seen.place & AFTER != 0 { (x, (dot * (columns(&text) + 4)) as f32) } else { (x, w) };
                return Some(Label {
                    rect: (x, top, w, h),
                    dot,
                    text,
                    color,
                    border: None,
                    alpha: 1.0,
                });
            }
            Some(Label {
                rect: seen.rect,
                dot,
                text,
                color: tier_text(tier),
                // A row of a reward list is text, not a slot: no border around it.
                border: (tier >= Tier::Mid && seen.place & LISTED == 0).then(|| tier.color()),
                alpha: 1.0,
            })
        })
        .collect()
}

/// A price in the chosen currency, always ending in its letter: `75E`, `2.7D`, `12C`.
/// Without a rate for that currency the value stays in exalted.
fn format_value(exalted: f32, unit: PriceUnit, rates: Rates) -> String {
    let (v, letter) = match unit {
        PriceUnit::Auto => match rates.divine {
            // Over a hundred exalted the number is easier read in divine: 150E is .7D.
            Some(d) if exalted > 100.0 => (exalted / d, 'D'),
            _ => (exalted, 'E'),
        },
        PriceUnit::Divine => rates.divine.map_or((exalted, 'E'), |d| (exalted / d, 'D')),
        PriceUnit::Chaos => rates.chaos.map_or((exalted, 'E'), |c| (exalted / c, 'C')),
        PriceUnit::Exalted => (exalted, 'E'),
    };
    let number = if v >= 100.0 {
        format!("{v:.0}")
    } else if v >= 10.0 {
        format!("{v:.0}")
    } else if v >= 1.0 {
        format!("{v:.1}").trim_end_matches(".0").to_owned()
    } else if v >= 0.01 {
        format!("{v:.2}").trim_start_matches('0').trim_end_matches('0').trim_end_matches('.').to_owned()
    } else if v >= 0.0005 {
        // Under a hundredth of the unit (an Exalted item read in Divine): one more digit
        // rather than a price of nothing.
        format!("{v:.3}").trim_start_matches('0').to_owned()
    } else {
        // Under a thousandth: it rounds to nothing.
        "0".to_owned()
    };
    format!("{number}{letter}")
}

fn tier_text(tier: Tier) -> u32 {
    match tier {
        Tier::Junk => 0x8a8f9c,
        Tier::Low => 0xe6e8ee,
        _ => tier.color(),
    }
}

/// Smallest change against the previous window that gets a trend mark (3%).
const TREND: f32 = 0.03;

#[cfg(test)]
mod tests {
    use super::{PriceUnit, Rates, format_value};

    #[test]
    fn an_essence_line_gives_the_essences_name() {
        use super::essence_name;
        assert_eq!(essence_name("PERFECT ESSENCE OF COMMAND").as_deref(), Some("PERFECT ESSENCE OF COMMAND"));
        assert_eq!(essence_name("Essence of the Infinite %").as_deref(), Some("Essence of the Infinite"));
        assert_eq!(essence_name("Greater Essence of Haste @ ="), Some("Greater Essence of Haste".to_owned()));
        assert_eq!(essence_name("The monster is imprisoned by powerful Essences."), None);
        assert_eq!(essence_name("Volatile Crag"), None);
        assert_eq!(essence_name("Essence of"), None);
    }

    #[test]
    fn reward_lines_give_count_and_name() {
        use super::reward_line;
        assert_eq!(reward_line("3x Orb of Alchemy"), Some((3.0, "Orb of Alchemy")));
        assert_eq!(reward_line("IX Lesser Ward Rune"), Some((1.0, "Lesser Ward Rune")));
        assert_eq!(reward_line("Unique Jewellery"), None);
        assert_eq!(super::reward_class("Unique Jewellery").as_deref(), Some("jewellery"));
        assert_eq!(super::reward_class("Unique Body Armour").as_deref(), Some("bodyarmour"));
        assert_eq!(super::reward_class("3x Orb of Alchemy"), None);
        let values = crate::api::class_values(
            [("Belt", 1.0), ("Belt", 2.0), ("Belt", 139_300.0), ("Ring", 3.0), ("Ring", 5.0), ("Amulet", 2.0)].into_iter().map(|(c, v)| (c.to_owned(), v)),
        );
        assert_eq!(values["belt"], (2.0, 139_300.0));
        assert_eq!(values["jewellery"], (2.5, 139_300.0));
        assert!(!values.contains_key("ring"), "two rings are too few to speak of a usual one");
        assert_eq!(reward_line("Runeshape Combinations"), None);
    }

    #[test]
    fn a_badly_read_title_still_names_its_window() {
        use super::{IN_GUILD_STASH, IN_OTHER, IN_STASH, title_place};
        for guild in ["GUILD STASH", "UILD STASH", "IJII-D STASH", "GUILD Sl ASH"] {
            assert_eq!(title_place(guild), IN_GUILD_STASH, "{guild}");
        }
        assert_eq!(title_place("STASH"), IN_STASH);
        assert_eq!(title_place("Sl ASH"), IN_STASH);
        assert_eq!(title_place("MERCHANT"), IN_OTHER);
    }

    #[test]
    fn a_card_title_read_badly_still_names_its_unique() {
        use super::{letters, match_name};
        use sigil_proto::{ItemId, item_id};
        let names: Vec<(String, ItemId)> =
            ["Stone of Lazhwar", "Stormweaver", "The Three Dragons", "Ming's Heart", "Decree of Loyalty", "Sanguine Diviner", "Sanguis Heroum", "Cloak of Defiance"].iter().map(|n| (letters(n), item_id(n))).collect();
        assert_eq!(match_name("ISTONE OF I-AZHw\u{e6}i", &names), Some(item_id("Stone of Lazhwar")));
        assert_eq!(match_name("TONE OF LAZHWA", &names), Some(item_id("Stone of Lazhwar")));
        assert_eq!(match_name("I$DECREE OF LOYALTI&", &names), Some(item_id("Decree of Loyalty")));
        assert_eq!(match_name("NGUINE DIVINE", &names), Some(item_id("Sanguine Diviner")));
        assert_eq!(match_name("[OAK OF DEFIANC&", &names), Some(item_id("Cloak of Defiance")));
        // Nothing like any name: no price rather than a wrong one.
        assert_eq!(match_name("STORM OF LAZARUS", &names), None);
        assert_eq!(match_name("ORNATE FRAME", &names), None);
    }

    /// Reads the cards of a saved capture of the uniques collection tab:
    /// `SIGIL_TEST_PNG=<file> cargo test -p sigil cards_of_a_capture -- --ignored --nocapture`.
    #[test]
    #[ignore = "needs a capture and Windows text recognition"]
    fn cards_of_a_capture() {
        let path = std::env::var("SIGIL_TEST_PNG").expect("SIGIL_TEST_PNG");
        let mut reader = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(path).unwrap())).read_info().unwrap();
        let mut buf = vec![0; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut buf).unwrap();
        let ch = info.color_type.samples();
        let bgra: Vec<u8> = buf[..info.buffer_size()].chunks_exact(ch).flat_map(|p| [p[2], p[1], p[0], 255]).collect();
        let frame = sigil_vision::Image { width: info.width as usize, height: info.height as usize, bgra: &bgra };
        let ocr = sigil_overlay_win::ocr::Ocr::new().expect("text recognition");
        // A rare's tooltip: its lines, the mods they give, and its band (SIGIL_TEST_STATS:
        // the trade site's stat list).
        {
            let img = frame;
            if let Some(panel) = sigil_vision::find_tooltip(&img) {
                let title_h = img.height * 6 / 100;
                let (x, top) = (panel.x, panel.y.saturating_sub(title_h));
                let (w, h) = (panel.width.min(img.width - x), panel.y + panel.height - top);
                println!("panel {panel:?}; essences {:?}", super::essence_rows(&ocr, &frame, x, top, w, h));
            }
            let fh = frame.height;
            let step = (fh / 5).max(16);
            let t = std::time::Instant::now();
            let _ = step;
            let bars = super::title_bars(&frame);
            println!("bars anywhere {bars:?} in {:?}", t.elapsed());
            for (x, top, w) in bars {
                println!("  essences anywhere {:?}", super::essence_rows(&ocr, &frame, x, top, w, (fh * 28 / 100).min(fh - top)));
            }
            {
                println!("rare tip at {:?}", super::find_rare_tip(&frame));
                let tip = super::read_rare_tip(&ocr, &frame).map(|(t, _)| t);
                let _ = &img;
                if let Some(map) = tip.as_ref().filter(|t| t.query.rare.is_none()) {
                    println!("map item {:?}", map.query);
                }
                if let Some(rare) = tip.and_then(|t| t.query.rare) {
                    println!("rare base {:?}", rare.base);
                    for (l, y) in &rare.lines {
                        println!("  {y:6.1} {l}");
                    }
                    if let Some(stats) = std::env::var("SIGIL_TEST_STATS").ok().and_then(|p| std::fs::read_to_string(p).ok()).and_then(|b| sigil_trade::StatIndex::from_json(&b).ok()) {
                        match rare.item(&stats) {
                            Some(item) => {
                                for m in &item.mods {
                                    println!("  mod {:?} {}", m.kind, m.text);
                                }
                                println!("  band {:?}", rare.band("L", &stats));
                            }
                            None => println!("  not read for certain: no estimate"),
                        }
                    }
                }
            }
        }
        // A see-through tooltip, found by its title bar (SIGIL_TEST_MOUSE: "x,y" in the capture).
        if let Some((mx, my)) = std::env::var("SIGIL_TEST_MOUSE").ok().and_then(|m| m.split_once(',').map(|(x, y)| (x.parse::<f32>().unwrap(), y.parse::<f32>().unwrap()))) {
            let bar = super::title_bar_near(&frame, (mx, my));
            println!("title bar {bar:?}");
            if let Some((x, top, w)) = bar {
                let title_h = frame.height * 4 / 100;
                let h = (my as usize).saturating_sub(top).max(title_h * 2);
                println!("  read {:?}", super::read_tooltip(&ocr, &frame, x, top, w, title_h, h, true).map(|t| t.query));
                let found = super::mask_of(&frame, (x, top, w, title_h), (x, top + title_h, w, h.saturating_sub(title_h)));
                let magic = super::read_rare_mask(&ocr, &frame, &found, true).and_then(|(t, _)| t.query.rare);
                println!("  magic {:?}", magic.as_ref().map(|r| (&r.base, &r.lines, &r.unread)));
                if let (Some(rare), Some(stats)) = (&magic, std::env::var("SIGIL_TEST_STATS").ok().and_then(|p| std::fs::read_to_string(p).ok()).and_then(|b| sigil_trade::StatIndex::from_json(&b).ok())) {
                    println!("  magic item {:?}", rare.item(&stats).map(|i| (i.base, i.mods.iter().map(|m| m.text.clone()).collect::<Vec<_>>())));
                    println!("  magic band {:?}", rare.band("L", &stats));
                }
                let fh = frame.height;
                println!("  essences {:?}", super::essence_rows(&ocr, &frame, x, top, w, (fh * 28 / 100).min(fh - top)));
            }
        }
        let mut title = (0, 0);
        println!("left window: {}", super::left_window(Some(&ocr), &frame, &mut title));
        for grid in super::gem_rows(&frame) {
            println!("gem rows {grid:?}");
            for row in 0..grid.rows {
                let levels: Vec<String> = (0..12).map(|c| super::gem_level(&frame, grid.rect(c, row, 1, 1)).map_or("-".into(), |l| l.to_string())).collect();
                println!("  {}", levels.join(" "));
            }
        }
        // With the cached pictures: what each gem cell is taken for.
        if let Some(set) = std::fs::read(crate::config::dir().join("icons.bin")).ok().and_then(|b| sigil_proto::decode::<sigil_proto::IconSet>(&b).ok()) {
            let icons: Vec<sigil_vision::Icon> = set.icons.into_iter().map(|p| sigil_vision::Icon { item: p.item.0, w: p.w, h: p.h, px: p.px }).collect();
            let catalog = sigil_vision::Catalog::new(&icons);
            let img = frame;
            let ids: Vec<u64> = super::uncut().keys().map(|i| i.0).collect();
            for grid in super::gem_rows(&frame) {
                let hits = sigil_vision::recognise(&img, &grid, &catalog);
                println!("matched whole: {:?}", hits.iter().map(|h| (h.col, h.row, (h.distance * 100.0) as u32)).collect::<Vec<_>>());
                for row in 0..grid.rows {
                    let line: Vec<String> = (0..12)
                        .map(|c| match catalog.closest_above(&img, grid.rect(c, row, 1, 1), &ids) {
                            Some((item, d, second)) if !grid.is_empty(&img, c, row) => {
                                format!("{}{:.2}/{:.2}", ["Sk", "Sp", "Su"][super::uncut()[&sigil_proto::ItemId(item)]], d, second)
                            }
                            _ => "-".into(),
                        })
                        .collect();
                    println!("  upper: {}", line.join(" "));
                }
            }
        }
        for (rect, reward) in super::reward_rows(&ocr, &frame, &mut (0, Vec::new())) {
            println!("reward {rect:?} {reward:?}");
        }
        let started = std::time::Instant::now();
        let cards = super::read_cards(&ocr, &frame, &super::find_cards(&frame), &mut (0, Vec::new()));
        println!("{} cards in {:?}", cards.len(), started.elapsed());
        for (rect, name) in cards {
            println!("{rect:?} {name}");
        }
    }

    const R: Rates = Rates { divine: Some(214.0), chaos: Some(0.5) };

    #[test]
    fn every_price_names_its_currency() {
        assert_eq!(format_value(75.53, PriceUnit::Auto, R), "76E");
        // 1.1 exalted in divine is no "0D".
        assert_eq!(format_value(1.1, PriceUnit::Divine, R), ".005D");
        assert_eq!(format_value(0.05, PriceUnit::Divine, R), "0D");
        assert_eq!(format_value(568.0, PriceUnit::Auto, R), "2.7D");
        assert_eq!(format_value(100.0, PriceUnit::Auto, R), "100E");
        assert_eq!(format_value(150.0, PriceUnit::Auto, R), ".7D");
        assert_eq!(format_value(150.0, PriceUnit::Auto, Rates::default()), "150E");
        assert_eq!(format_value(0.25, PriceUnit::Auto, R), ".25E");
        assert_eq!(format_value(1.0, PriceUnit::Auto, R), "1E");
        assert_eq!(format_value(21.4, PriceUnit::Divine, R), ".1D");
        assert_eq!(format_value(6.0, PriceUnit::Chaos, R), "12C");
        assert_eq!(format_value(150.0, PriceUnit::Exalted, Rates::default()), "150E");
        assert_eq!(format_value(150.0, PriceUnit::Divine, Rates::default()), "150E");
        assert_eq!(format_value(0.5, PriceUnit::Divine, R), ".002D");
        // Just under one rounds up to a whole number, never "1.E".
        assert_eq!(format_value(0.996, PriceUnit::Exalted, R), "1E");
    }
}
