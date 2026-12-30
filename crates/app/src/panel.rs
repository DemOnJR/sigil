//! The price-check popup, shown right beside the game's item tooltip.
//!
//! * a game-style item header (rarity colour, name, base, item level, quality, sockets, DPS);
//! * the cached exchange price with its 24 h change and a 7-day hourly chart (Sigil API);
//! * for items priced by their mods: every mod with its tier, a checkbox per mod to use it as
//!   a trade filter, Exact / Broad (−10%) and a Search button; results show an estimated
//!   value with a range and a reliability label, plus the cheapest listings.
//!
//! One key press → at most one trade search. Further searches only on a Search click.

use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gpui::{
    App, Bounds, Context, Entity, HighlightStyle, RetainAllImageCache, ScrollHandle, StyledImage, StyledText, Subscription, FocusHandle, FontWeight, Hsla, IntoElement, KeyDownEvent, MouseButton, PathBuilder, Pixels, Render, SharedString, Task, Window, anchored, canvas,
    deferred, div, fill, point, prelude::*, px, rgb, rgba, size,
};
use sigil_item::{Affix, Item, ModKind, Rarity};
use sigil_proto::{History, Point, Price, Tier, item_id};
use sigil_trade::{Estimate, Listing, ModFilter, Opening, PriceCheck, Property, Row, TradeStatus, currency_name, estimate};

use crate::Services;
use crate::worth::{self, Part};

enum Load<T> {
    Loading,
    Ready(T),
    Failed(SharedString),
    Skipped,
}

/// The row the mouse is on, when there is more to see of it: a box beside the row shows it.
#[derive(Clone, Copy, PartialEq)]
enum Look {
    /// A seller's item.
    Listing(usize),
    /// The tiers a modifier comes in.
    Mod(usize),
    /// The same for a modifier of the seller's item that is open.
    SellerMod(usize),
}

/// A seller's item, open beside the list.
#[derive(Clone, Copy)]
struct Opened {
    listing: usize,
    y: Pixels,
    /// A click on the row keeps it open until the next.
    kept: bool,
    /// The mouse is on it.
    under: bool,
}

/// The exalted value of each currency asked about (`None`: Sigil has no price for it).
type RateMap = HashMap<String, Option<f64>>;

/// A search this copy of Sigil ran in the last few minutes: when, what it found (with the
/// listings loaded since) and the rates known.
#[derive(Clone)]
struct Kept {
    at: std::time::Instant,
    check: PriceCheck,
    rates: RateMap,
}

/// Those searches by shared-check key: the same item checked again costs the trade site
/// nothing.
static RECENT: std::sync::Mutex<Vec<(String, Kept)>> = std::sync::Mutex::new(Vec::new());
const RECENT_FOR: Duration = Duration::from_secs(600);
const RECENT_MAX: usize = 24;

fn recent(key: &str) -> Option<Kept> {
    let mut kept = RECENT.lock().ok()?;
    kept.retain(|(_, k)| k.at.elapsed() < RECENT_FOR);
    kept.iter().find(|(k, _)| k == key).map(|(_, k)| k.clone())
}

fn remember(key: &str, new: Kept) {
    let Ok(mut kept) = RECENT.lock() else { return };
    kept.retain(|(k, old)| k != key && old.at.elapsed() < RECENT_FOR);
    if kept.len() >= RECENT_MAX {
        kept.remove(0);
    }
    kept.push((key.to_owned(), new));
}

/// Add listings loaded and rates learned since to a kept search, unless a newer search took
/// its place. It is no younger for it.
fn amend(key: &str, check: &PriceCheck, rates: &RateMap) {
    let Ok(mut kept) = RECENT.lock() else { return };
    let Some((_, k)) = kept.iter_mut().find(|(k, old)| k == key && old.check.query_id == check.query_id) else { return };
    if check.listings.len() > k.check.listings.len() {
        k.check.listings = check.listings.clone();
    }
    k.rates.extend(rates.iter().map(|(c, r)| (c.clone(), *r)));
}

/// How long ago the listings on screen were asked for.
fn checked_ago(age: Duration) -> String {
    match age.as_secs() / 60 {
        0 => "Checked just now".to_owned(),
        m => format!("Checked {m} min ago"),
    }
}

/// A finished trade search with every listing converted to exalted.
struct TradeView {
    /// When the trade site was asked.
    at: std::time::Instant,
    check: PriceCheck,
    /// Value of each listing in exalted, when its currency has a known price.
    exalted: Vec<Option<f64>>,
    estimate: Option<Estimate>,
    /// What was rolled on the player's item, and how alike each listed one is to it.
    own: Vec<(String, f64)>,
    alike: Vec<Option<u8>>,
    /// Exalted per Divine, to show large values in divines and pick the border tier.
    divine: Option<f64>,
    /// Exalted value of each currency seen so far (for listings fetched later).
    rates: RateMap,
}

impl TradeView {
    fn new(Kept { at, check, rates }: Kept, item: &Item) -> Self {
        let mut view = TradeView { at, check, exalted: Vec::new(), estimate: None, own: crate::compare::rolled(item), alike: Vec::new(), divine: None, rates };
        view.reprice();
        view
    }

    fn reprice(&mut self) {
        self.exalted = self
            .check
            .listings
            .iter()
            .map(|l| self.rates.get(&l.currency).copied().flatten().map(|r| r * l.amount))
            .collect();
        self.alike = self.check.listings.iter().map(|l| crate::compare::alike(&self.own, &crate::compare::rolled(l.item.as_ref()?))).collect();
        let known: Vec<f64> = self.exalted.iter().flatten().copied().collect();
        self.estimate = estimate(&known, self.check.total);
        self.divine = self.rates.get("divine").copied().flatten();
    }
}

/// Column the listing table is sorted by (locally; sorting never searches again).
/// Which of the filter dropdowns is open.
#[derive(Clone, Copy, PartialEq)]
enum Menu {
    Listed,
    Priced,
    Status,
}

/// What the filter buttons show for each choice of `sigil_trade::LISTED` and `PRICED`.
const LISTED_SHORT: [&str; 6] = ["Time", "3h", "12h", "1d", "3d", "1w"];
const PRICED_SHORT: [&str; 5] = ["Currency", "Exalted", "Divine", "Ex / Div", "Chaos"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SortKey {
    Price,
    Seller,
    Level,
    Match,
    Age,
}

/// Add the exalted value of every currency in `currencies` missing from `rates`,
/// from the (cached) Sigil price API. A currency the API could not be asked about stays
/// missing, so that it is asked for again.
async fn add_rates(
    api: &crate::api::PriceApi,
    league: &str,
    currencies: impl IntoIterator<Item = String>,
    rates: &mut RateMap,
) {
    rates.entry("exalted".into()).or_insert(Some(1.0));
    // Each once: an API that does not answer is not asked again for every listing.
    let mut wanted: Vec<String> = currencies.into_iter().chain(["divine".to_owned()]).collect();
    wanted.sort_unstable();
    wanted.dedup();
    for currency in wanted {
        if rates.contains_key(&currency) {
            continue;
        }
        let Some(name) = currency_name(&currency) else {
            rates.insert(currency, None);
            continue;
        };
        if let Ok(price) = api.price(league, item_id(name)).await {
            rates.insert(currency, price.map(|p| f64::from(p.exalted)));
        }
    }
}

/// Whether the currency of every listing has been answered for: only then is the estimate
/// made from all the prices it should be.
fn all_rated(listings: &[Listing], rates: &RateMap) -> bool {
    listings.iter().all(|l| rates.contains_key(&l.currency))
}

/// Min and Max field texts per mod for a mode (empty for mods without numbers and for Any).
fn prefilled(rows: &[Row], mode: Mode) -> (Vec<String>, Vec<String>) {
    let text = |bound: Option<f64>| bound.map(format_bound).unwrap_or_default();
    rows.iter().map(|row| mode.tolerance().map_or((None, None), |t| row.bounds(t))).map(|(min, max)| (text(min), text(max))).unzip()
}

/// What one item of a class is called: `Rings` → `ring`, `Quarterstaves` → `quarterstaff`.
fn one_of(class: &str) -> String {
    let class = class.to_lowercase();
    match class.as_str() {
        "gloves" | "boots" => class,
        "foci" => "focus".to_owned(),
        _ => match class.strip_suffix("staves") {
            Some(before) => format!("{before}staff"),
            None => class.strip_suffix('s').unwrap_or(&class).to_owned(),
        },
    }
}

/// `3m`, `5h`, `2d` since a listing was indexed.
/// Longest text the box above "Best to add" takes.
const FILTER_MAX: usize = 40;

/// Whether a target has every word typed in the box: in its text, its lord or what is used.
fn target_matches(t: &crate::upgrade::Target, filter: &str) -> bool {
    if filter.trim().is_empty() {
        return true;
    }
    let hay = format!("{} {} {}", t.text, t.lord.as_deref().unwrap_or(""), t.steps.iter().map(|c| c.name.as_str()).collect::<Vec<_>>().join(" ")).to_lowercase();
    filter.to_lowercase().split_whitespace().all(|word| hay.contains(word))
}

/// `just now`, `12 min ago`, `3 h ago`.
fn sample_age(at: u64) -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs();
    match now.saturating_sub(at) / 60 {
        0 => "just now".to_owned(),
        m if m < 60 => format!("{m} min ago"),
        m => format!("{} h ago", m / 60),
    }
}

fn format_age(indexed_at: Option<u64>) -> String {
    let Some(at) = indexed_at else { return String::new() };
    match now().saturating_sub(at) {
        s if s < 3600 => format!("{}m", (s / 60).max(1)),
        s if s < 86_400 => format!("{}h", s / 3600),
        s => format!("{}d", s / 86_400),
    }
}

/// Where the player's cursor (and so the game's tooltip) was when the popup was asked for.
/// Physical screen pixels, as Win32 reports them.
#[derive(Debug, Clone, Copy)]
pub struct Anchor {
    game: sigil_overlay_win::Rect,
    scale: f32,
}

const GAP: f32 = 8.;

impl Anchor {
    pub fn capture() -> Option<Self> {
        Some(Self {
            game: sigil_overlay_win::game_rect()?,
            scale: sigil_overlay_win::game_scale(),
        })
    }

    /// Top-left corner (physical pixels) for a popup of `w` logical pixels: where the player
    /// last dragged it, else the top middle of the game window. Always where its header can
    /// be reached.
    pub fn origin(&self, w: f32, _h: f32) -> (i32, i32) {
        let w = (w * self.scale).round() as i32;
        let g = self.game;
        let (x, y) = match placed() {
            Some((dx, dy)) => (g.x + dx, g.y + dy),
            None => (g.x + (g.width - w) / 2, g.y + (GAP * self.scale).round() as i32),
        };
        sigil_overlay_win::keep_reachable(g, x, y, w)
    }

    /// The same corner in GPUI's logical pixels, for opening the window.
    pub fn logical_origin(&self, w: f32, h: f32) -> gpui::Point<Pixels> {
        let (x, y) = self.origin(w, h);
        point(px(x as f32 / self.scale), px(y as f32 / self.scale))
    }

    fn max_height(&self) -> f32 {
        self.game.height as f32 / self.scale * 0.8
    }
}

/// Where the player dragged the popup to (from the game's top-left corner, physical px).
static PLACED: std::sync::Mutex<Option<(i32, i32)>> = std::sync::Mutex::new(None);

fn placed() -> Option<(i32, i32)> {
    *PLACED.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn set_placed(at: Option<(i32, i32)>) {
    *PLACED.lock().unwrap_or_else(|e| e.into_inner()) = at;
}

/// Move the popup with the mouse; where it is dropped is where it opens from then on.
fn drag_popup(hwnd: sigil_overlay_win::RawHwnd, cx: &mut App) {
    let (tx, rx) = tokio::sync::oneshot::channel();
    sigil_overlay_win::drag_window(hwnd, move |at| {
        tx.send(at).ok();
    });
    // A drag that did not move the window drops the sender: nothing is saved.
    cx.spawn(async move |cx| {
        let Ok(at) = rx.await else { return };
        set_placed(Some(at));
        cx.update(|cx| {
            cx.update_global::<crate::settings::Settings, _>(|s, _| {
                s.0.popup_at = Some([at.0, at.1]);
                s.0.save();
            })
        });
    })
    .detach();
}

/// Give Escape back to the game.
fn release_escape(cx: &mut App) {
    if cx.has_global::<crate::hotkeys::Hotkeys>() {
        cx.global_mut::<crate::hotkeys::Hotkeys>().set_escape(false);
    }
}

/// Add pasted text to a one-line field of at most `max` characters: line breaks and tabs
/// become spaces, other control characters are dropped.
fn paste_into(text: &mut String, pasted: &str, max: usize) {
    let room = max.saturating_sub(text.chars().count());
    text.extend(pasted.chars().map(|c| if c.is_whitespace() { ' ' } else { c }).filter(|c| !c.is_control()).take(room));
}

pub struct Panel {
    /// Where the mouse was at the price check: an equipped item's price goes on its slot.
    at: Option<(i32, i32)>,
    item: Item,
    /// The item as searched: `item` with resistances, life and attributes folded into
    /// totals. The mod rows, their ticks and Min/Max fields index its mods.
    search: Item,
    /// `search` without the single mods behind its totals: what similar items are told by.
    folded: Item,
    league: String,
    services: Services,
    anchor: Option<Anchor>,
    price: Load<Option<Price>>,
    history: Option<History>,
    /// One per `search.mods` entry: whether the trade site knows it, and how it opened.
    rows: Vec<Row>,
    /// One flag per `search.mods` entry: use it as a trade filter.
    chosen: Vec<bool>,
    /// How the Min fields are prefilled: Exact, −10%, −50% or Any (no minimum).
    mode: Mode,
    /// Min / Max typed (or prefilled) per mod; empty = no bound.
    mins: Vec<String>,
    maxs: Vec<String>,
    /// The Min/Max field being typed in: (mod index, is the Max field).
    editing: Option<(usize, bool)>,
    /// The whole number of the field being edited is selected: the next key replaces it.
    selected: bool,
    /// A problem report being written (None: the box is closed).
    report: Option<String>,
    report_state: ReportState,
    /// Which listings to search (Instant Buyout, In Person, ...); starts at the Settings default.
    status: TradeStatus,
    /// The status dropdown is open.
    menu: Option<Menu>,
    /// Show the filters that start unticked too (mods the search leaves out, the item's
    /// own properties): hidden until asked for, to keep the popup short.
    show_hidden: bool,
    /// Keyboard focus of the popup (key presses go to the field being edited).
    focus: FocusHandle,
    trade: Load<TradeView>,
    /// Another Sigil user's search for the same item, from the API (shown until a live search).
    shared: Option<(crate::api::SharedCheck, Option<f64>)>,
    /// What players' searches of similar items found (shown instead of searching), with
    /// the exalted value of a Divine.
    similar: Option<(crate::api::Similar, Option<f64>)>,
    /// Filters changed since the last search.
    dirty: bool,
    /// One of the mods asked for may be missing: asked for by a click when nothing has them
    /// all, until a filter changes.
    loose: bool,
    /// What the search on screen asked for, in a few words.
    found: SharedString,
    /// Ask for corrupted listings only (a corrupted item's default); off asks for either.
    match_corrupted: bool,
    /// The trade site's category to ask for in place of the base type, where another base
    /// would do as well, and whether to.
    any_base: Option<(&'static str, bool)>,
    /// The item's other rolls ([`Opening::rest`]), and whether an item must have most of them.
    rest: Vec<usize>,
    close: bool,
    /// The item's own properties a search can ask for, and which are asked.
    props: Vec<(Property, bool)>,
    /// Listings made within this time only: an index of `sigil_trade::LISTED`.
    listed: usize,
    /// Listings priced in this currency only: an index of `sigil_trade::PRICED`.
    priced: usize,
    /// Size last applied to the window (`None` = resize and place on the next frame).
    applied: Rc<Cell<Option<(f32, f32)>>>,
    /// The player moved or resized this popup: stop placing it beside the tooltip.
    user_placed: Rc<Cell<bool>>,
    /// Extra width / height (logical px) dragged onto the compact size; saved in config.
    extra: (f32, f32),
    /// Extra width the player gave the item card by dragging the line between the columns.
    card_extra: f32,
    _resize_task: Option<Task<()>>,
    /// The trade site asked us to wait until then (rate limit); counts down in the UI.
    retry_at: Option<std::time::Instant>,
    /// Key of the search on screen.
    shown_key: Option<String>,
    /// Why Refresh got nothing; the listings it was to replace stay on screen.
    refresh_error: Option<SharedString>,
    /// Asks for the rates missing from the listings on screen.
    _rates_task: Option<Task<()>>,
    /// Searches left when the popup opened without searching, to keep some in reserve.
    held: Option<sigil_trade::ratelimit::Budget>,
    _countdown: Option<Task<()>>,
    _price_task: Task<()>,
    _search_task: Option<Task<()>>,
    /// "Load more" fetch in flight (one click → one fetch of 10 listings).
    more_task: Option<Task<()>>,
    sort: (SortKey, bool),
    /// A short note shown in place of a listing's seller: (listing, text, success).
    row_note: Option<(usize, &'static str, bool)>,
    /// The exalted amount the mouse is on: it shows in full instead of as `8.8k`.
    full: Option<usize>,
    /// What the mouse is on, and how far down the window it is.
    look: Option<Look>,
    look_y: Pixels,
    opened: Option<Opened>,
    /// The keyword under the mouse, and the line it is in.
    word: Option<(String, (&'static str, usize))>,
    word_y: Pixels,
    keywords: Option<crate::keywords::Keywords>,
    _keywords_task: Option<Task<()>>,
    /// The tiers of the listed items looked into, by listing.
    seller_ladders: HashMap<usize, Vec<crate::upgrade::Ladder>>,
    /// Ends a look when the mouse leaves the window (no hover event comes then).
    look_task: Option<Task<()>>,
    /// Whisper being typed into game chat (one at a time: one click → one message).
    whisper_task: Option<Task<()>>,
    /// What sits in each socket (`item.socketed_with`, once the rune effects are known, so
    /// identical runes merged into one line count once per socket).
    socketed: Vec<Option<String>>,
    /// Icon file of each of `socketed`, once known.
    socket_icons: Vec<Option<std::path::PathBuf>>,
    /// The same things counted, with their prices, and what taking them out costs.
    runes: Vec<Part>,
    extraction: Option<f32>,
    /// The emotions that anointed it.
    anoint: Vec<Part>,
    /// An unidentified unique: those of its base, with their prices.
    uniques: Vec<(String, f32)>,
    /// The bands each of the item's modifiers comes in.
    ladders: Vec<crate::upgrade::Ladder>,
    /// The item's picture (downloaded once, kept on disk) and its size in cells.
    picture: Option<(std::path::PathBuf, u8, u8)>,
    _picture_task: Option<Task<()>>,
    _icons_task: Option<Task<()>>,
    /// What the item's free prefixes and suffixes could take (see `upgrade`).
    upgrade: Option<crate::upgrade::Plan>,
    /// The lists under "Upgrade" are unfolded.
    upgrade_open: bool,
    craft_tab: CraftTab,
    /// The item's own prefixes and suffixes, the one picked, and how each comes off.
    own: Vec<crate::upgrade::Own>,
    picked: Option<u16>,
    removals: HashMap<u16, Vec<crate::upgrade::Removal>>,
    mods_open: bool,
    reveal_open: bool,
    /// What can be used on the item as it is, and the pictures of those things by name.
    ways: Vec<crate::upgrade::Way>,
    way_icons: HashMap<String, std::path::PathBuf>,
    /// The modifiers the item can still get, best first, and the sample that ordered them.
    targets: Vec<crate::upgrade::Target>,
    sample: Option<crate::upgrade::Sample>,
    /// The whole list instead of the first few.
    targets_all: bool,
    /// What is typed in the box above "Best to add": only modifiers with every word of it
    /// are listed. `filtering` while the box has the keyboard.
    filter: String,
    filtering: bool,
    /// All of it is selected: typing replaces it, Backspace or Delete empties it.
    filter_selected: bool,
    /// Which box `filter` was typed in.
    filter_for: FilterBox,
    /// What the item's base can hold.
    possible: Option<crate::upgrade::Possible>,
    /// The list under "Add a bonus" is open; what it lists, made when it first opens.
    adding: bool,
    bonuses: Option<Vec<crate::upgrade::Bonus>>,
    /// Bonuses the item does not have and the search also asks for: the listings are then of
    /// items like this one that have them too.
    extras: Vec<Extra>,
    /// What the search on screen asked for on top (`extras` may have changed since).
    found_with: String,
    /// The modifiers it did not ask for, to fit what the trade site takes at once.
    found_without: String,
    /// Where the item is on screen, kept while there are `extras`: a search for another
    /// item's worth must not be pinned on this one.
    at_kept: Option<(i32, i32)>,
    _upgrade_task: Option<Task<()>>,
    /// Scroll position of the seller list (it scrolls on its own; drives its scrollbar).
    list_scroll: ScrollHandle,
    /// Scroll position of the unfolded Upgrade list.
    upgrade_scroll: ScrollHandle,
    bonus_scroll: ScrollHandle,
    /// Pinned: stay on screen even when the game is in the background or minimised.
    /// Kept across Alt+E presses.
    pinned: bool,
    /// Hidden because the game left the foreground (and the popup isn't pinned).
    hidden: bool,
    /// Native handle of the popup window, learned on the first render.
    hwnd: Option<sigil_overlay_win::RawHwnd>,
    /// Wakes only when another window comes to the front (WinEvent hook, no polling).
    _watch: Task<()>,
    /// Re-renders once a minute so the freshness dot ages while the popup is on screen.
    _ticker: Task<()>,
    /// Closes the popup on Escape while the key could not be made a shortcut.
    escape_watch: Option<Task<()>>,
    /// Closes a popup that has stayed hidden for `HIDDEN_FOR`.
    _idle: Option<Task<()>>,
    /// Gives Escape back however the window is closed (Alt+F4 too).
    _release: Subscription,
    /// The pictures this item's popup has shown, let go with it.
    pictures: Entity<RetainAllImageCache>,
    /// A problem report on its way: the answer belongs to this item's popup only.
    _report_task: Option<Task<()>>,
}

pub const PANEL_W: f32 = 420.;
/// Pixels per inventory cell for the card's item picture.
const PICTURE_CELL: f32 = 30.;

/// What [`Panel::found`] says of a search for all but one of the mods.
const LOOSE: &str = "one modifier may be missing";

/// How the Min field of each mod is prefilled (default set in Settings → Trade).
use crate::config::PopupMode as Mode;

/// `28` or `1.5`: what a number field shows.
fn format_bound(v: f64) -> String {
    if v.fract() == 0.0 { format!("{v:.0}") } else { format!("{v}") }
}

/// A typed bound: empty or not a number means "no bound".
fn parse_bound(s: &str) -> Option<f64> {
    s.trim().parse::<f64>().ok().filter(|v| v.is_finite())
}
/// Longest problem report that can be typed.
const REPORT_MAX: usize = 600;

#[derive(Clone, PartialEq)]
enum ReportState {
    Idle,
    Sending,
    Sent,
    Failed(String),
}

/// Width of the pinned item card shown to the left of the Evaluate column.
pub const CARD_W: f32 = 340.;

/// Whether the item gets a pinned card: everything with mods or properties, not currency.
fn has_card(item: &Item) -> bool {
    !matches!(item.rarity, Some(Rarity::Currency | Rarity::DivinationCard))
        && !item.class.contains("Stackable")
        && (!item.mods.is_empty() || !item.properties.is_empty())
}

/// Window width for an item: Evaluate column, plus the item card when it has one.
pub fn window_width(item: &Item) -> f32 {
    if has_card(item) { CARD_W + PANEL_W } else { PANEL_W }
}
pub const PANEL_MIN_H: f32 = 120.;
const BORDER_W: f32 = 2.;

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}

impl Panel {
    pub fn new(mut item: Item, services: Services, anchor: Option<Anchor>, at: Option<(i32, i32)>, cx: &mut Context<Self>) -> Self {
        // A magic item's name wraps its base type: find the base before the first search
        // (from the base list on disk; the card's picture task refreshes it).
        if let Some(bases) = crate::api::PriceApi::bases_now(&crate::config::dir()) {
            item.resolve_magic_base(bases.keys().map(String::as_str));
        }
        let league = services.league();
        let id = item.price_id();
        let stats = services.stats.get();
        let stats = stats.as_deref();

        let Opening { item: search, own, rows, rest, properties, any_base } = sigil_trade::opening(&item, stats);
        let mut folded = search.clone();
        folded.mods.truncate(own);
        let mode = cx.global::<crate::settings::Settings>().0.popup_mode;
        let (mins, maxs) = prefilled(&rows, mode);

        // Cached price + history from the Sigil API (one tiny request each).
        let (s, l) = (services.clone(), league.clone());
        let quest = item.is_quest();
        let price_task = cx.spawn(async move |this, cx| {
            // A quest item is never traded: nothing to look up.
            if quest {
                this.update(cx, |p, cx| {
                    p.price = Load::Skipped;
                    cx.notify();
                })
                .ok();
                return;
            }
            let api = s.api.clone();
            let lg = l.clone();
            let price = s.run(async move { api.price(&lg, id).await }).await;
            this.update(cx, |p, cx| {
                p.price = match price {
                    Some(Ok(v)) => {
                        if let (Some(at), Some(price)) = (p.at, &v) {
                            crate::overlay::pin_checked(at, f64::from(price.exalted));
                        }
                        Load::Ready(v)
                    }
                    Some(Err(e)) => Load::Failed(e.to_string().into()),
                    None => Load::Failed("background runtime stopped".into()),
                };
                cx.notify();
            })
            .ok();
            let api = s.api.clone();
            if let Some(Ok(Some(h))) = s.run(async move { api.history(&l, id).await }).await {
                this.update(cx, |p, cx| {
                    p.history = Some(h);
                    cx.notify();
                })
                .ok();
            }
        });

        let ticker = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(60)).await;
                // A hidden popup is repainted when it is shown again.
                let alive = this.update(cx, |p: &mut Panel, cx| {
                    if !p.hidden {
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        });

        let mut changes = crate::front::changes();
        let watch = cx.spawn(async move |this, cx| {
            while changes.changed().await.is_ok() {
                if this.update(cx, |p, cx| p.sync_visibility(cx)).is_err() {
                    break;
                }
            }
        });

        let mut props: Vec<_> = properties.into_iter().map(|p| { let on = p.wanted; (p, on) }).collect();
        // Room for another modifier is worth something too: asked for on request.
        let (free_p, free_s) = crate::upgrade::free(&item).unwrap_or_default();
        for (label, key, free) in [("Empty Prefixes", "pseudo.pseudo_number_of_empty_prefix_mods", free_p), ("Empty Suffixes", "pseudo.pseudo_number_of_empty_suffix_mods", free_s)] {
            if free > 0 {
                props.push((Property { label, group: "stat", key, value: free as f64, exact: true, wanted: false }, false));
            }
        }
        let item_socketed = item.socketed();
        let mut panel = Self {
            pinned: false,
            hidden: false,
            hwnd: None,
            _watch: watch,
            at,
            item,
            search,
            folded,
            league,
            services,
            anchor,
            price: Load::Loading,
            history: None,
            chosen: rows.iter().map(|row| row.ticked).collect(),
            rows,
            mode,
            mins,
            maxs,
            editing: None,
            selected: false,
            report: None,
            report_state: ReportState::Idle,
            status: cx.global::<crate::settings::Settings>().0.trade_status,
            menu: None,
            show_hidden: false,
            focus: cx.focus_handle(),
            trade: Load::Skipped,
            dirty: false,
            loose: false,
            found: SharedString::default(),
            match_corrupted: true,
            any_base: any_base.map(|kind| (kind, true)),
            rest,
            close: true,
            props,
            listed: {
                let id = &cx.global::<crate::settings::Settings>().0.popup_listed;
                sigil_trade::LISTED.iter().position(|c| c.0 == id.as_str()).unwrap_or(0)
            },
            priced: {
                let id = &cx.global::<crate::settings::Settings>().0.popup_priced;
                sigil_trade::PRICED.iter().position(|c| c.0 == id.as_str()).unwrap_or(0)
            },
            applied: Rc::new(Cell::new(None)),
            user_placed: Rc::new(Cell::new(false)),
            extra: {
                let [w, h] = cx.global::<crate::settings::Settings>().0.popup_extra;
                (w.max(0.), h.max(0.))
            },
            card_extra: cx.global::<crate::settings::Settings>().0.popup_card_extra.clamp(0., 500.),
            _resize_task: None,
            retry_at: None,
            shown_key: None,
            refresh_error: None,
            _rates_task: None,
            held: None,
            _countdown: None,
            _price_task: price_task,
            _search_task: None,
            shared: None,
            similar: None,
            more_task: None,
            sort: (SortKey::Price, false),
            row_note: None,
            full: None,
            look: None,
            look_y: px(0.),
            opened: None,
            word: None,
            word_y: px(0.),
            keywords: None,
            _keywords_task: None,
            seller_ladders: HashMap::new(),
            look_task: None,
            whisper_task: None,
            list_scroll: ScrollHandle::new(),
            upgrade_scroll: ScrollHandle::new(),
            bonus_scroll: ScrollHandle::new(),
            socketed: item_socketed,
            picture: None,
            _picture_task: None,
            socket_icons: Vec::new(),
            runes: Vec::new(),
            extraction: None,
            anoint: Vec::new(),
            uniques: Vec::new(),
            ladders: Vec::new(),
            _icons_task: None,
            upgrade: None,
            upgrade_open: UPGRADE_OPEN.load(std::sync::atomic::Ordering::Relaxed),
            craft_tab: CraftTab::Own,
            own: Vec::new(),
            picked: None,
            removals: HashMap::new(),
            mods_open: MODS_OPEN.load(std::sync::atomic::Ordering::Relaxed),
            reveal_open: REVEAL_OPEN.load(std::sync::atomic::Ordering::Relaxed),
            ways: Vec::new(),
            way_icons: HashMap::new(),
            targets: Vec::new(),
            sample: None,
            targets_all: false,
            filter: String::new(),
            filtering: false,
            filter_selected: false,
            filter_for: FilterBox::Targets,
            possible: None,
            adding: false,
            bonuses: None,
            extras: Vec::new(),
            found_with: String::new(),
            found_without: String::new(),
            at_kept: None,
            _upgrade_task: None,
            _ticker: ticker,
            escape_watch: None,
            _idle: None,
            _release: cx.on_release(|_, cx| release_escape(cx)),
            pictures: RetainAllImageCache::new(cx),
            _report_task: None,
        };
        panel.load_parts(cx);
        panel.load_keywords(cx);
        panel.load_picture(cx);
        panel.load_upgrade(cx);
        // The key press that opened the popup buys exactly one search, and first asks the API
        // whether another Sigil user ran the same search in the last hour.
        if panel.wants_trade() {
            panel.search_shared_first(cx);
        }
        panel
    }

    /// Show another item in the same popup window (resized and placed again for it).
    pub fn replace(&mut self, item: Item, services: Services, anchor: Option<Anchor>, at: Option<(i32, i32)>, cx: &mut Context<Self>) {
        let pinned = self.pinned;
        *self = Panel::new(item, services, anchor, at, cx);
        // The caller raises the window again; the pin survives a new Alt+E. The next render
        // learns the window again and, the caller being done with it, syncs its visibility.
        self.pinned = pinned;
        cx.notify();
    }

    /// Unpinned, the popup is only on screen while the game (or the popup) is in front:
    /// alt-tab, a minimised game or the desktop hide it; the game coming back shows it.
    /// Clicking the popup never takes focus from the game, so it doesn't hide it.
    fn sync_visibility(&mut self, cx: &mut Context<Self>) {
        let Some(hwnd) = self.hwnd else { return };
        let show = self.pinned
            || sigil_overlay_win::is_game_foreground()
            || sigil_overlay_win::foreground_window() == hwnd;
        if show && self.hidden {
            sigil_overlay_win::raise_overlay(hwnd);
            self.hidden = false;
            self._idle = None;
            // The ticker leaves a hidden popup alone: its ages are brought up to date here.
            cx.notify();
        } else if !show && !self.hidden {
            sigil_overlay_win::hide_window(hwnd);
            self.hidden = true;
            // Hidden this long, the player has left the game: the window is closed, so that
            // what it holds can be let go.
            self._idle = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(HIDDEN_FOR).await;
                this.update(cx, |p: &mut Panel, cx| {
                    // A problem report being written is not thrown away.
                    if p.report.as_ref().is_none_or(|text| text.trim().is_empty()) {
                        p.close(cx);
                    }
                })
                .ok();
            }));
        }
        // Escape closes the popup while it is up beside the game; a pinned one stays.
        let wanted = show && !self.pinned;
        let mut taken = false;
        if cx.has_global::<crate::hotkeys::Hotkeys>() {
            let hotkeys = cx.global_mut::<crate::hotkeys::Hotkeys>();
            hotkeys.set_escape(wanted);
            taken = hotkeys.escape_taken();
        }
        if !wanted || taken {
            self.escape_watch = None;
        } else if self.escape_watch.is_none() {
            self.escape_watch = Some(Self::watch_escape(cx));
        }
    }

    /// Escape is normally a shortcut held while the popup is up (`sync_visibility`). While it
    /// is not ours (another program holds it), the key's state is watched instead: the game
    /// then gets the press as well.
    fn watch_escape(cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            // A press from before the popup came up is not for it.
            let mut was_down = true;
            sigil_overlay_win::escape_down();
            loop {
                cx.background_executor().timer(Duration::from_millis(16)).await;
                let down = sigil_overlay_win::escape_down();
                let pressed = down && !was_down;
                was_down = down;
                let watching = this.update(cx, |p: &mut Panel, cx| {
                    // The shortcut can be registered a moment after this began: it then does
                    // the closing.
                    if cx.has_global::<crate::hotkeys::Hotkeys>() && cx.global::<crate::hotkeys::Hotkeys>().escape_taken() {
                        p.escape_watch = None;
                        return false;
                    }
                    // While a field is typed in, Escape leaves the field (see `on_key`).
                    if !pressed || p.typing() {
                        return true;
                    }
                    tracing::debug!("escape pressed: closing the price popup");
                    p.close(cx);
                    false
                });
                if !watching.unwrap_or(false) {
                    break;
                }
            }
        })
    }

    /// Close the popup's window from the popup's own tasks, which have no `Window` at hand.
    fn close(&self, cx: &mut App) {
        release_escape(cx);
        if let Some(hwnd) = self.hwnd {
            sigil_overlay_win::close_window(hwnd);
        }
    }

    /// Stop waiting for whatever is still being fetched: its answer belongs to the search it
    /// was asked for, not to the next one.
    fn drop_pending(&mut self) {
        self._search_task = None;
        self.more_task = None;
        self._rates_task = None;
        self.refresh_error = None;
        self.row_note = None;
        self.close_seller();
        if matches!(self.trade, Load::Loading) {
            self.trade = Load::Skipped;
        }
    }

    /// Items the exchange can't price: rares and magic items by their mods, uniques by name.
    fn wants_trade(&self) -> bool {
        !self.item.is_quest() && !self.item.priced_by_name() || self.item.rarity == Some(Rarity::Unique)
    }

    /// The mods ticked, with their Min/Max fields.
    fn chosen_filters(&self) -> Vec<ModFilter> {
        self
            .chosen
            .iter()
            .enumerate()
            .filter(|(_, c)| **c)
            .map(|(index, _)| ModFilter {
                index,
                min: self.mins.get(index).and_then(|s| parse_bound(s)),
                max: self.maxs.get(index).and_then(|s| parse_bound(s)),
            })
            .collect()
    }

    /// The item's rolls that are not asked for one by one. What the player unticked is left out,
    /// and so is what a total they unticked is made of.
    fn other_rolls(&self) -> Vec<ModFilter> {
        let ticked = |i: usize| self.chosen.get(i) == Some(&true);
        let let_go = |m: &sigil_item::Mod| self.search.mods.iter().enumerate().any(|(i, total)| self.rows.get(i).is_some_and(|r| r.ticked) && !ticked(i) && sigil_trade::part_of(m, total).is_some());
        let rest = self.rest.iter().copied().filter(|&i| !ticked(i) && !let_go(&self.search.mods[i]));
        rest.map(|index| {
            let (min, max) = self.mode.tolerance().map_or((None, None), |t| self.rows[index].bounds(t));
            ModFilter { index, min, max }
        })
        .collect()
    }

    /// The shared-check key of the search the popup would run now.
    fn check_key(&self) -> Option<String> {
        let stats = self.services.stats.get()?;
        Some(sigil_trade::check_key(&self.league, &self.query(&stats).0))
    }

    /// Keep the popup's choices for the next item: the mode, the listing type, how new and
    /// priced in what.
    fn remember(&self, cx: &mut Context<Self>) {
        let (mode, status) = (self.mode, self.status);
        let (listed, priced) = (sigil_trade::LISTED[self.listed].0, sigil_trade::PRICED[self.priced].0);
        cx.update_global::<crate::settings::Settings, _>(|s, _| {
            s.0.popup_mode = mode;
            s.0.trade_status = status;
            s.0.popup_listed = listed.to_owned();
            s.0.popup_priced = priced.to_owned();
            s.0.save();
        });
    }

    /// The search as the popup stands, made to fit what the trade site takes at once, and the
    /// modifiers left out for that.
    fn query(&self, stats: &sigil_trade::StatIndex) -> (serde_json::Value, Vec<String>) {
        use sigil_trade::reach;
        let mut chosen = self.chosen_filters();
        sigil_trade::by_worth(&self.search, &mut chosen);
        let plain = sigil_trade::build_query(&self.search, stats, &chosen, self.status);
        if self.loose
            && let Some(wider) = sigil_trade::all_but_one(&plain, 2).map(|q| self.narrowed(q)).filter(reach::fits)
        {
            return (wider, Vec::new());
        }
        let mut query = self.narrowed(plain);
        let mut out = reach::fit(&mut query);
        if self.loose {
            // "Any one of them missing" is too much to ask: then without the least of them.
            out.extend(reach::give_up(&mut query));
        } else if self.close && out.is_empty() {
            let mut closer = query.clone();
            sigil_trade::most_of(&mut closer, &self.search, stats, &self.other_rolls());
            if reach::fits(&closer) {
                query = closer;
            }
        }
        let name = |id: &String| {
            let extra = self.extras.iter().find(|e| e.stat == *id).map(|e| e.text.clone());
            let own = || {
                let m = chosen.iter().filter_map(|f| self.search.mods.get(f.index)).find(|m| stats.find(&self.search, m).is_some_and(|f| f.ids.contains(&id.as_str())))?;
                Some(m.template())
            };
            let prop = || self.props.iter().find(|(p, _)| p.key == *id).map(|(p, _)| p.label.to_owned());
            named(&extra.or_else(own).or_else(prop).unwrap_or_default())
        };
        (query, out.iter().map(name).collect())
    }

    /// The search with nothing left out, on the trade website: the player's browser may be
    /// logged in there and allowed more. Sigil itself never logs in or sees a cookie.
    fn full_url(&self) -> Option<String> {
        let stats = self.services.stats.get()?;
        let query = self.narrowed(sigil_trade::build_query(&self.search, &stats, &self.chosen_filters(), self.status));
        Some(sigil_trade::query_url(&self.league, &query))
    }

    /// Whether the trade site takes the search with "at least so many of its other bonuses".
    fn others_fit(&self) -> bool {
        self.services.stats.get().is_some_and(|stats| {
            let mut query = self.narrowed(sigil_trade::build_query(&self.search, &stats, &self.chosen_filters(), self.status));
            sigil_trade::most_of(&mut query, &self.search, &stats, &self.other_rolls());
            sigil_trade::reach::fits(&query)
        })
    }

    /// A search for the modifiers ticked, with everything else the popup asks for.
    fn narrowed(&self, mut query: serde_json::Value) -> serde_json::Value {
        if self.search.corrupted && !self.match_corrupted {
            sigil_trade::any_corruption(&mut query);
        }
        if let Some((kind, true)) = self.any_base {
            sigil_trade::any_base(&mut query, kind);
        }
        for (p, _) in self.props.iter().filter(|(_, on)| *on) {
            sigil_trade::require(&mut query, p.group, p.key, self.least(p));
            if p.group == "stat" {
                // Ticked by hand, as the bonuses below: the last to be left out.
                sigil_trade::and_filters(&mut query).rotate_right(1);
            }
        }
        sigil_trade::listed_within(&mut query, sigil_trade::LISTED[self.listed].0);
        sigil_trade::priced_in(&mut query, sigil_trade::PRICED[self.priced].0);
        for e in &self.extras {
            let mut filter = serde_json::json!({ "id": e.stat });
            for (key, bound) in [("min", &e.min), ("max", &e.max)] {
                if let Some(bound) = parse_bound(bound) {
                    filter["value"][key] = bound.into();
                }
            }
            sigil_trade::and_filters(&mut query).insert(0, filter);
        }
        query
    }

    /// What the search asks for of one of the item's properties. Every bow has some damage, so
    /// "any" would say nothing: there it is half of this one's.
    fn least(&self, p: &Property) -> f64 {
        p.min(self.mode.tolerance().unwrap_or(0.5))
    }

    /// The search as the popup stands, in a few words.
    fn asked_for(&self) -> SharedString {
        // Every ticked roll was let go, though the mode asks for some.
        let (mins, maxs) = prefilled(&self.rows, self.mode);
        let mut rolls = (0..self.chosen.len()).filter(|i| self.chosen[*i] && !(mins[*i].is_empty() && maxs[*i].is_empty())).peekable();
        if self.loose {
            LOOSE.into()
        } else if rolls.peek().is_some() && rolls.all(|i| self.mins[i].is_empty() && self.maxs[i].is_empty()) {
            "any roll".into()
        } else {
            format!("{} search", self.mode.label()).into()
        }
    }

    /// The filters are no longer those of the search on screen.
    fn changed(&mut self) {
        self.dirty = true;
        self.loose = false;
    }

    /// Whether a mod has its row in the popup: it is asked for, or was rolled on this item.
    /// The others are shown on request.
    fn in_sight(&self, index: usize) -> bool {
        self.show_hidden || self.chosen.get(index) == Some(&true) || self.rows.get(index).is_some_and(|row| row.ticked || row.shown)
    }

    /// Search for items like this one that also have a modifier it can still get; the same
    /// modifier again goes back to the item as it is.
    fn toggle_target(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(t) = self.targets.get(index) else { return };
        let Some(stat) = t.stat.clone() else { return };
        match self.extras.iter().position(|e| e.stat == stat) {
            Some(at) => self.drop_extra(at),
            None => {
                let text = crate::upgrade::stat_template(&t.text);
                self.add_extra(Extra { stat, text, min: String::new(), max: String::new() });
            }
        }
        self.search_shared_first(cx);
        cx.notify();
    }

    /// Ask for one more bonus. What is found is no longer this item's own worth.
    fn add_extra(&mut self, extra: Extra) {
        if self.extras.is_empty() {
            self.at_kept = self.at.take();
        }
        if !self.extras.iter().any(|e| e.stat == extra.stat) {
            self.extras.push(extra);
        }
        self.changed();
    }

    fn drop_extra(&mut self, index: usize) {
        // A field's row is its place in the list.
        self.stop_editing();
        if index < self.extras.len() {
            self.extras.remove(index);
        }
        if self.extras.is_empty() {
            self.at = self.at_kept.take().or(self.at);
        }
        self.changed();
    }

    /// A bonus of the list under "Add a bonus" becomes a row, with its Min ready to type in.
    /// Nothing is searched until Search or Enter.
    fn pick_bonus(&mut self, stat: &str) {
        let Some(b) = self.bonuses.iter().flatten().find(|b| b.stat == stat) else { return };
        let extra = Extra { stat: b.stat.clone(), text: b.text.clone(), min: String::new(), max: String::new() };
        self.add_extra(extra);
        (self.adding, self.filtering, self.filter_selected) = (false, false, false);
        self.filter.clear();
        if let Some(at) = self.extras.iter().position(|e| e.stat == stat) {
            self.editing = Some((EXTRA + at, false));
            self.selected = false;
        }
    }

    /// The bonuses that go with what is typed, those that say little else first: "cold res"
    /// is Cold Resistance before Cold and Chaos Resistances.
    fn bonuses_found(&self) -> Vec<&crate::upgrade::Bonus> {
        let typed = self.typed_in(FilterBox::Bonus).trim().to_lowercase();
        let goes = |b: &&crate::upgrade::Bonus| {
            let text = b.text.to_lowercase();
            typed.split_whitespace().all(|w| text.contains(w)) && !self.extras.iter().any(|e| e.stat == b.stat)
        };
        let mut found: Vec<_> = self.bonuses.iter().flatten().filter(goes).collect();
        if !typed.is_empty() {
            found.sort_by_key(|b| b.text.len());
        }
        found
    }

    /// What is typed in a box; the two share one text.
    fn typed_in(&self, which: FilterBox) -> &str {
        if self.filter_for == which { &self.filter } else { "" }
    }

    fn list_bonuses(&mut self) {
        if self.bonuses.is_some() {
            return;
        }
        let (Some(possible), Some(stats)) = (&self.possible, self.services.stats.get()) else { return };
        let on_item: Vec<String> = self.search.mods.iter().filter_map(|m| stats.find(&self.search, m)).flat_map(|f| f.ids.into_iter().map(str::to_owned)).collect();
        let stat_of = |line: &str| stats.likeliest(&self.item, &crate::upgrade::stat_template(line)).map(str::to_owned);
        self.bonuses = Some(crate::upgrade::bonuses(possible, sigil_trade::totals(&stats), &on_item, &stat_of));
    }

    /// The bonuses asked for on top of the item's own, and the way to add one.
    fn render_extras(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        const SHOWN: usize = 40;
        let rows = self.extras.iter().enumerate().map(|(i, e)| {
            div()
                .flex()
                .items_start()
                .gap_2()
                .px_1p5()
                .py_0p5()
                .rounded_md()
                .bg(rgba(0xffffff0d))
                .child(div().w(px(30.)).flex_shrink_0().flex().justify_center().child(div().px_1().rounded_sm().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(rgb(UP)).bg(rgb(UP).opacity(0.14)).child("+")))
                .child(div().flex_1().min_w(px(0.)).text_color(rgb(TEXT)).child(e.text.clone()))
                .child(
                    div()
                        .id(("extra-off", i))
                        .w(px(22.))
                        .flex_shrink_0()
                        .flex()
                        .justify_center()
                        .rounded_sm()
                        .text_color(rgb(MUTED))
                        .cursor_pointer()
                        .hover(|s| s.bg(rgba(SURFACE)).text_color(rgb(TEXT)))
                        .child("×")
                        .on_click(cx.listener(move |p, _, _, cx| {
                            p.drop_extra(i);
                            cx.notify();
                        })),
                )
                .child(self.bound_field(EXTRA + i, false, cx))
                .child(self.bound_field(EXTRA + i, true, cx))
        });
        let listed = if self.adding { self.bonuses_found() } else { Vec::new() };
        let found = listed.len();
        div()
            .flex()
            .flex_col()
            .gap_0p5()
            .children(rows)
            .child(
                div()
                    .id("add-bonus")
                    .w_full()
                    .flex()
                    .justify_center()
                    .py_0p5()
                    .rounded_md()
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgba(SURFACE)).text_color(rgb(TEXT)))
                    .child(if self.adding { "Close the list" } else { "+ Add a bonus" })
                    .on_click(cx.listener(|p, _, window, cx| {
                        p.adding = !p.adding;
                        if p.adding {
                            p.list_bonuses();
                            p.start_filter(FilterBox::Bonus, window, cx);
                        } else {
                            p.stop_filter();
                        }
                        cx.notify();
                    })),
            )
            .when(self.adding, |d| {
                d.child(self.render_filter(FilterBox::Bonus, "Type a bonus: life, fire res, spirit…", found, cx)).child(
                    div()
                        .relative()
                        .on_scroll(|_, _, cx| cx.stop_propagation())
                        .child(
                            div()
                                .id("bonuses")
                                .max_h(px(152.))
                                .pr_2()
                                .overflow_y_scroll()
                                .track_scroll(&self.bonus_scroll)
                                .text_xs()
                                .children(listed.into_iter().take(SHOWN).enumerate().map(|(i, b)| {
                                    let stat = b.stat.clone();
                                    div()
                                        .id(("bonus", i))
                                        .flex()
                                        .gap_2()
                                        .px_1p5()
                                        .rounded_sm()
                                        .cursor_pointer()
                                        .hover(|s| s.bg(rgba(SURFACE)))
                                        .child(div().flex_1().min_w(px(0.)).child(b.text.clone()))
                                        .when_some(b.range, |d, (low, high)| d.child(div().flex_shrink_0().text_color(rgb(MUTED)).child(if low == high { format_amount(low) } else { format!("{}–{}", format_amount(low), format_amount(high)) })))
                                        .on_click(cx.listener(move |p, _, _, cx| {
                                            p.pick_bonus(&stat);
                                            cx.notify();
                                        }))
                                }))
                                .when(self.bonuses.is_none(), |d| d.child(div().px_1p5().text_color(rgb(MUTED)).child("The list is still loading: try again in a moment.")))
                                .when(self.bonuses.is_some() && found == 0, |d| d.child(div().px_1p5().text_color(rgb(MUTED)).child("This kind of item has no such bonus.")))
                                .when(found > SHOWN, |d| d.child(div().px_1p5().text_color(rgb(MUTED)).child(format!("{} more: type to find one", found - SHOWN)))),
                        )
                        .child(scrollbar(self.bonus_scroll.clone())),
                )
            })
    }

    /// The band of similar items this popup may read or add to: the mods it opened with,
    /// still ticked, on an item priced by its mods.
    fn band_key(&self) -> Option<String> {
        let as_opened = self.chosen.iter().zip(&self.rows).all(|(on, row)| *on == row.ticked);
        if self.item.priced_by_name() || self.item.rarity == Some(Rarity::Unique) || !as_opened || !self.extras.is_empty() {
            return None;
        }
        let stats = self.services.stats.get()?;
        sigil_trade::band_key(&self.league, &self.folded, &stats, &sigil_trade::identity(&self.folded, &stats))
    }

    /// The band the search about to run is filed under for similar items: only one for all the
    /// mods those are told by, at Exact or −10% of their values and for nothing else. That is
    /// what a look at the item with the mouse searches for as well.
    fn band_to_report(&self) -> Option<String> {
        let (mins, maxs) = prefilled(&self.rows, self.mode);
        let tight = matches!(self.mode, Mode::Exact | Mode::Minus10)
            && self.match_corrupted
            && !self.loose
            // Closer items than the band is of.
            && !(self.close && sigil_trade::most(self.other_rolls().len()).is_some() && self.others_fit())
            && self.found_without.is_empty()
            && self.listed == 0
            && self.priced == 0
            && self.props.iter().all(|(_, on)| !on)
            && self.any_base.is_none_or(|(kind, on)| on == kind.starts_with("accessory."))
            && self.mins == mins
            && self.maxs == maxs;
        let ticked = (0..self.chosen.len()).filter(|i| self.chosen[*i]);
        let stats = self.services.stats.get().filter(|_| tight)?;
        if ticked.eq(sigil_trade::identity(&self.folded, &stats)) { self.band_key() } else { None }
    }

    /// Show another user's search from the API if there is one from the last hour; otherwise
    /// search live. Never touches the trade site on a hit.
    fn search_shared_first(&mut self, cx: &mut Context<Self>) {
        // Nothing of the search before may stay on screen or still arrive.
        self.drop_pending();
        self.shared = None;
        self.similar = None;
        self.held = None;
        self.retry_at = None;
        self._countdown = None;
        self.loose = false;
        self.found = self.asked_for();
        self.found_with = self.extras.iter().map(Extra::says).collect::<Vec<_>>().join(", ");
        self.found_without = self.services.stats.get().map(|stats| self.query(&stats).1.join(", ")).unwrap_or_default();
        let Some(key) = self.check_key() else {
            self.search(cx);
            return;
        };
        if let Some(kept) = recent(&key) {
            self.show_kept(key, kept, cx);
            return;
        }
        let (league, s) = (self.league.clone(), self.services.clone());
        let band = self.band_key();
        if let Some(stats) = self.services.stats.get() {
            let text = sigil_trade::band_text(&self.league, &self.folded, &stats, &sigil_trade::identity(&self.folded, &stats));
            let mods: Vec<String> = self.search.mods.iter().map(|m| format!("{:?} {}", m.kind, m.text)).collect();
            tracing::debug!(base = %self.item.base, ?band, ?text, ?mods, "price check band");
        }
        self.trade = Load::Loading;
        self._search_task = Some(cx.spawn(async move |this, cx| {
            let api = s.api.clone();
            let client = s.trade.clone();
            let (api2, league2) = (api.clone(), league.clone());
            let found = s
                .run(async move {
                    let hit = api.shared_check(&league, &key).await?;
                    let divine = api.price(&league, item_id("Divine Orb")).await.ok().flatten().map(|p| f64::from(p.exalted));
                    Some((hit, divine))
                })
                .await
                .flatten();
            // No one ran this very search: what did searches of similar items find? Shown
            // only when they agree; the trade site is then left for the Search button.
            let alike = match (&found, band) {
                (None, Some(band)) => s
                    .run(async move {
                        let hit = api2.similar(&league2, &band).await.filter(crate::api::Similar::agrees)?;
                        let divine = api2.price(&league2, item_id("Divine Orb")).await.ok().flatten().map(|p| f64::from(p.exalted));
                        Some((hit, divine))
                    })
                    .await
                    .flatten(),
                _ => None,
            };
            if alike.is_some() {
                this.update(cx, |p, cx| {
                    p.similar = alike;
                    p.trade = Load::Skipped;
                    cx.notify();
                })
                .ok();
                return;
            }
            // With under half of the trade site's allowance left, opening the popup no
            // longer searches by itself: the rest is kept for the Search button.
            let budget = match (&found, client) {
                (None, Some(client)) => s.run(async move { client.search_budget().await }).await.flatten(),
                _ => None,
            };
            let low = budget.filter(|b| b.remaining * 2 < b.max);
            this.update(cx, |p, cx| {
                if found.is_none() && low.is_some() {
                    p.held = low;
                    p.trade = Load::Skipped;
                    cx.notify();
                    return;
                }
                match found {
                    Some(hit) => {
                        if let (Some(at), Some(ex)) = (p.at, hit.0.estimate_ex) {
                            crate::overlay::pin_checked(at, ex);
                        }
                        p.shared = Some(hit);
                        p.trade = Load::Skipped;
                        p.dirty = false;
                    }
                    None => {
                        p.trade = Load::Skipped;
                        p.search(cx);
                    }
                }
                cx.notify();
            })
            .ok();
        }));
    }

    /// Show a search kept from the last few minutes, with nothing asked of the trade site.
    fn show_kept(&mut self, key: String, kept: Kept, cx: &mut Context<Self>) {
        let view = TradeView::new(kept, &self.item);
        self.pin(&view);
        self.shared = None;
        self.trade = Load::Ready(view);
        self.shown_key = Some(key);
        self.dirty = false;
        self.complete_rates(cx);
    }

    /// Put the estimate on the item's slot, once it is made from every price it should be.
    fn pin(&self, view: &TradeView) {
        if let (Some(at), Some(e)) = (self.at, view.estimate)
            && all_rated(&view.check.listings, &view.rates)
        {
            crate::overlay::pin_checked(at, e.value);
        }
    }

    /// Ask Sigil's server again for the rates it could not give for the listings on screen.
    fn complete_rates(&mut self, cx: &mut Context<Self>) {
        let (Load::Ready(view), Some(key)) = (&self.trade, self.shown_key.clone()) else { return };
        if all_rated(&view.check.listings, &view.rates) {
            return;
        }
        let (check, mut rates, league, s) = (view.check.clone(), view.rates.clone(), self.league.clone(), self.services.clone());
        let api = s.api.clone();
        self._rates_task = Some(cx.spawn(async move |this, cx| {
            let rates = s
                .run(async move {
                    add_rates(&api, &league, check.listings.iter().map(|l| l.currency.clone()), &mut rates).await;
                    amend(&key, &check, &rates);
                    rates
                })
                .await;
            this.update(cx, |p, cx| {
                if let (Some(rates), Load::Ready(view)) = (rates, &mut p.trade) {
                    view.rates.extend(rates);
                    view.reprice();
                }
                if let Load::Ready(view) = &p.trade {
                    p.pin(view);
                }
                cx.notify();
            })
            .ok();
        }));
    }

    /// Search, Enter, Load sellers: the answer of the last few minutes if there is one, the
    /// trade site otherwise.
    fn search(&mut self, cx: &mut Context<Self>) {
        self.search_or_refresh(false, cx);
    }

    /// `fresh`: ask the trade site even when the same search was just run (Refresh).
    fn search_or_refresh(&mut self, fresh: bool, cx: &mut Context<Self>) {
        if matches!(self.trade, Load::Loading) {
            return;
        }
        // Pressed again with nothing changed: what is on screen is the answer, and listings
        // still loading go on doing so.
        if !fresh
            && let Load::Ready(view) = &self.trade
            && view.at.elapsed() < RECENT_FOR
            && self.shown_key.is_some()
            && self.shown_key == self.check_key()
        {
            self.dirty = false;
            self.complete_rates(cx);
            return;
        }
        self.drop_pending();
        let Some(client) = self.services.trade.clone() else {
            self.trade = Load::Failed("trade search is off in Settings".into());
            return;
        };
        let Some(stats) = self.services.stats.get() else {
            self.trade = Load::Failed("trade stat list still loading, try Search again".into());
            return;
        };
        let (query, without) = self.query(&stats);
        self.found_without = without.join(", ");
        let key = sigil_trade::check_key(&self.league, &query);
        self.held = None;
        self.similar = None;
        self.found = self.asked_for();
        self.found_with = self.extras.iter().map(Extra::says).collect::<Vec<_>>().join(", ");
        let band = self.band_to_report();
        if !fresh && let Some(kept) = recent(&key) {
            self.show_kept(key, kept, cx);
            return;
        }
        let share = cx.global::<crate::settings::Settings>().0.share_checks;
        let (league, s) = (self.league.clone(), self.services.clone());
        let api = s.api.clone();
        let item = self.item.clone();
        self.shared = None;
        self.trade = Load::Loading;
        self.dirty = false;
        self.retry_at = None;
        self._countdown = None;
        let asked = key.clone();
        self._search_task = Some(cx.spawn(async move |this, cx| {
            // The result is kept and shared from the network thread: a popup closed or
            // replaced before the answer comes loses neither.
            let result = s
                .run(async move {
                    let check = client.price_check_query(&league, &query).await?;
                    let mut rates = HashMap::new();
                    let currencies: Vec<String> = check.listings.iter().map(|l| l.currency.clone()).collect();
                    add_rates(&api, &league, currencies, &mut rates).await;
                    // With a rate missing the estimate is off: it is then not shared, and the
                    // rate is asked for again when the search is next looked at.
                    let complete = all_rated(&check.listings, &rates);
                    let kept = Kept { at: std::time::Instant::now(), check, rates };
                    remember(&key, kept.clone());
                    let view = TradeView::new(kept, &item);
                    // Share the summary (prices and a count, nothing about sellers) so the
                    // next player with this search doesn't need the trade site.
                    let converted = view.estimate.is_some() || view.check.total == 0;
                    if share && complete && converted {
                        let prices: Vec<f64> = view.exalted.iter().flatten().copied().collect();
                        let report = crate::api::CheckReport::of(view.estimate.map(|e| e.value), view.check.total, &prices);
                        let (api, league, key) = (api.clone(), league.clone(), key.clone());
                        // On its own, so the listings are not held back until it is sent.
                        tokio::spawn(async move {
                            api.report_check(&league, &key, &report).await;
                            if let Some(band) = band {
                                api.report_similar(&league, &band, &report).await;
                            }
                        });
                    }
                    Ok::<_, sigil_trade::TradeError>((key, view))
                })
                .await;
            this.update(cx, |p, cx| {
                let old = if fresh && !matches!(result, Some(Ok(_))) { recent(&asked) } else { None };
                p.trade = match result {
                    Some(Ok((key, view))) => {
                        p.shown_key = Some(key);
                        p.pin(&view);
                        Load::Ready(view)
                    }
                    Some(Err(sigil_trade::TradeError::RateLimited(wait))) => {
                        p.start_countdown(wait, cx);
                        Load::Failed("rate limited".into())
                    }
                    // Less fits than was thought: once more, asking for less.
                    Some(Err(sigil_trade::TradeError::TooComplex { again: true })) => {
                        p.trade = Load::Skipped;
                        p.search_or_refresh(fresh, cx);
                        cx.notify();
                        return;
                    }
                    Some(Err(e)) => Load::Failed(e.to_string().into()),
                    None => Load::Failed("background runtime stopped".into()),
                };
                // Nothing newer to be had: back to the listings Refresh was pressed on.
                if let Some(old) = old
                    && let Load::Failed(why) = &p.trade
                {
                    p.refresh_error = Some(why.clone());
                    p.show_kept(asked, old, cx);
                }
                cx.notify();
            })
            .ok();
        }));
    }
}

impl Panel {
    /// Fetch the next 10 listings of the current search (no new search).
    fn load_more(&mut self, cx: &mut Context<Self>) {
        if self.more_task.is_some() {
            return;
        }
        let (Load::Ready(view), Some(client), Some(key)) = (&self.trade, self.services.trade.clone(), self.shown_key.clone()) else { return };
        if view.check.next_page().is_empty() {
            return;
        }
        let (mut check, mut rates, league, s) = (view.check.clone(), view.rates.clone(), self.league.clone(), self.services.clone());
        let api = s.api.clone();
        self.more_task = Some(cx.spawn(async move |this, cx| {
            let result = s
                .run(async move {
                    let more = client.fetch_more(&check).await?;
                    // The listings already shown too: a rate that could not be had is asked for again.
                    check.listings.extend(more.iter().cloned());
                    add_rates(&api, &league, check.listings.iter().map(|l| l.currency.clone()), &mut rates).await;
                    // Kept from here: a popup closed before they come does not lose them.
                    amend(&key, &check, &rates);
                    Ok::<_, sigil_trade::TradeError>((more, rates))
                })
                .await;
            this.update(cx, |p, cx| {
                p.more_task = None;
                match (result, &mut p.trade) {
                    (Some(Ok((more, rates))), Load::Ready(view)) => {
                        let had_all = all_rated(&view.check.listings, &view.rates);
                        view.check.listings.extend(more);
                        view.rates.extend(rates);
                        view.reprice();
                        // The price did not go on its slot while a rate was missing.
                        if let (Some(at), Some(e)) = (p.at, view.estimate)
                            && !had_all
                            && all_rated(&view.check.listings, &view.rates)
                        {
                            crate::overlay::pin_checked(at, e.value);
                        }
                    }
                    (Some(Err(e)), _) => tracing::warn!(%e, "could not load more listings"),
                    _ => {}
                }
                cx.notify();
            })
            .ok();
        }));
    }

    /// Type a listing's whisper into game chat: one click → one chat message.
    fn send_whisper(&mut self, row: usize, whisper: String, cx: &mut Context<Self>) {
        if self.whisper_task.is_some() {
            return;
        }
        self.whisper_task = Some(cx.spawn(async move |this, cx| {
            let sent = cx
                .background_executor()
                .spawn(async move { sigil_overlay_win::chat_command(&whisper) })
                .await;
            this.update(cx, |p, cx| {
                p.whisper_task = None;
                p.row_note = Some(if sent { (row, "Whisper sent", true) } else { (row, "Game not in front: not sent", false) });
                cx.notify();
            })
            .ok();
        }));
    }

    /// A 6 px grab zone along an edge (or a 12 px corner) that resizes the popup.
    fn resize_zone(&self, id: &'static str, right: bool, bottom: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let zone = div().id(id).absolute();
        let zone = match (right, bottom) {
            (true, true) => zone.right_0().bottom_0().size(px(12.)).cursor_nwse_resize(),
            (true, false) => zone.right_0().top_0().bottom(px(12.)).w(px(6.)).cursor_col_resize(),
            _ => zone.left_0().bottom_0().right(px(12.)).h(px(6.)).cursor_row_resize(),
        };
        zone.on_mouse_down(
            MouseButton::Left,
            cx.listener(move |p, _, _, cx| {
                cx.stop_propagation();
                p.start_resize(right, bottom, false, cx);
            }),
        )
    }

    /// A 6 px grab zone on the line between the item card and the price column: dragging it
    /// widens the card (and what is under it).
    fn card_zone(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("resize-card")
            .absolute()
            .left(px(CARD_W + self.card_extra - 3.))
            .top_0()
            .bottom(px(12.))
            .w(px(6.))
            .cursor_col_resize()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|p, _, _, cx| {
                    cx.stop_propagation();
                    p.start_resize(false, false, true, cx);
                }),
            )
    }

    /// Follow the mouse until the button is released: the drag grows the Evaluate column
    /// (width) and the seller list (height); the window fits itself around them. Never
    /// smaller than the compact size. The size is remembered in config.
    fn start_resize(&mut self, right: bool, bottom: bool, card: bool, cx: &mut Context<Self>) {
        self.user_placed.set(true);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Option<(i32, i32)>>();
        let end = tx.clone();
        sigil_overlay_win::track_drag(
            move |dx, dy| {
                tx.send(Some((dx, dy))).ok();
            },
            move || {
                end.send(None).ok();
            },
        );
        let (start, scale) = (self.extra, sigil_overlay_win::game_scale().max(0.5));
        let start_card = self.card_extra;
        self._resize_task = Some(cx.spawn(async move |this, cx| {
            while let Some(msg) = rx.recv().await {
                let done = msg.is_none();
                let alive = this.update(cx, |p, cx| {
                    if let Some((dx, dy)) = msg {
                        if right {
                            p.extra.0 = (start.0 + dx as f32 / scale).clamp(0., 700.);
                        }
                        if bottom {
                            p.extra.1 = (start.1 + dy as f32 / scale).clamp(0., 900.);
                        }
                        if card {
                            p.card_extra = (start_card + dx as f32 / scale).clamp(0., 500.);
                        }
                        cx.notify();
                    } else {
                        let extra = [p.extra.0.round(), p.extra.1.round()];
                        let card_extra = p.card_extra.round();
                        cx.update_global::<crate::settings::Settings, _>(|s, _| {
                            s.0.popup_card_extra = card_extra;
                            s.0.popup_extra = extra;
                            s.0.save();
                        });
                    }
                });
                if alive.is_err() || done {
                    break;
                }
            }
        }));
    }

    /// Show "retry in N s", counting down once a second until the wait is over.
    fn start_countdown(&mut self, wait: Duration, cx: &mut Context<Self>) {
        let at = std::time::Instant::now() + wait;
        self.retry_at = Some(at);
        self._countdown = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let left = at.saturating_duration_since(std::time::Instant::now());
                if this.update(cx, |_, cx| cx.notify()).is_err() || left.is_zero() {
                    break;
                }
            }
        }));
    }

    /// Look up icons for the named runes / soul cores / idols in the sockets (catalog and
    /// images are cached on disk, so this is network-free after the first time).
    /// The card's picture: a unique's own from the catalog, else its base type's (`/v1/bases`).
    /// Missing pictures leave no gap.
    fn load_picture(&mut self, cx: &mut Context<Self>) {
        if !has_card(&self.item) {
            return;
        }
        let (s, league, item) = (self.services.clone(), self.league.clone(), self.item.clone());
        let api = s.api.clone();
        self._picture_task = Some(cx.spawn(async move |this, cx| {
            let found = s
                .run(async move {
                    let dir = crate::config::dir();
                    let bases = api.bases(&dir).await.ok();
                    let unique = match (item.rarity, &item.name) {
                        (Some(Rarity::Unique), Some(name)) => api.unique_art(&league, &dir).await.ok().and_then(|m| m.get(name).cloned()),
                        _ => None,
                    };
                    let mut base = item.clone();
                    if let Some(b) = &bases {
                        base.resolve_magic_base(b.keys().map(String::as_str));
                    }
                    let art = unique.or_else(|| bases.as_ref()?.get(&base.base).cloned())?;
                    let file = api.icon_file(&art.icon, &dir).await.ok()?;
                    Some((file, art.w, art.h))
                })
                .await
                .flatten();
            if found.is_some() {
                this.update(cx, |p, cx| {
                    p.picture = found;
                    cx.notify();
                })
                .ok();
            }
        }));
    }

    /// Ask the API what the item's base can hold, for the "Upgrade" rows.
    fn load_upgrade(&mut self, cx: &mut Context<Self>) {
        if !crate::upgrade::readable(&self.item) {
            return;
        }
        let (s, item, league) = (self.services.clone(), self.item.clone(), self.league.clone());
        let api = s.api.clone();
        self._upgrade_task = Some(cx.spawn(async move |this, cx| {
            let base = item.base.clone();
            let api2 = api.clone();
            let Some(possible) = s.run(async move { api2.possible_mods(&base).await }).await.flatten() else { return };
            let Some(plan) = crate::upgrade::plan(&item, &possible) else {
                // Nothing to craft; bonuses can still be added to the search.
                this.update(cx, |p, cx| {
                    p.possible = Some(possible);
                    cx.notify();
                })
                .ok();
                return;
            };
            let own = crate::upgrade::own(&item, &possible);
            let mine = own.clone();
            this.update(cx, |p, cx| {
                p.own = mine;
                p.ladders = crate::upgrade::ladders(&item, &possible);
                p.possible = Some(possible);
                p.upgrade = Some(plan.clone());
                cx.notify();
            })
            .ok();
            // What can be used on it, then the pictures of those things.
            let found = s
                .run(async move {
                    let craft = api.craft(&league).await?;
                    let ways = crate::upgrade::ways(&item, &plan, &craft);
                    let removals: HashMap<_, _> = own.iter().map(|o| (o.block, crate::upgrade::removals(&item, &plan, &own, &craft, o.block))).collect();
                    let dir = crate::config::dir();
                    let mut icons = HashMap::new();
                    let wanted: HashMap<String, String> = ways
                        .iter()
                        .flat_map(|w| w.with.iter().map(|pair| pair.0.clone()).chain(w.omens.iter().cloned()))
                        .chain(removals.values().flatten().flat_map(|r| r.with.iter().cloned()))
                        .filter_map(|c| Some((c.name, c.icon?)))
                        .collect();
                    for (name, url) in wanted {
                        if let Ok(file) = api.icon_file(&url, &dir).await {
                            icons.insert(name, file);
                        }
                    }
                    // Which modifiers the dear listings of this kind carry (none until sampled).
                    let sample = match item.trade_category() {
                        Some(category) => api.modstats(&league, category).await,
                        None => None,
                    };
                    Some((ways, removals, icons, sample))
                })
                .await
                .flatten();
            if let Some((ways, removals, icons, sample)) = found {
                this.update(cx, |p, cx| {
                    let stats = p.services.stats.get();
                    let stats = stats.as_deref();
                    let item = &p.item;
                    let stat_of = |text: &str| {
                        let template = crate::upgrade::stat_template(text);
                        stats?.likeliest(item, &template).map(str::to_owned)
                    };
                    p.targets = p.upgrade.as_ref().map(|plan| crate::upgrade::targets(plan, &ways, sample.as_ref(), &stat_of)).unwrap_or_default();
                    (p.ways, p.removals, p.way_icons, p.sample) = (ways, removals, icons, sample);
                    cx.notify();
                })
                .ok();
            }
        }));
    }

    /// The row under the item (`head`): whether there is room for more. What it unfolds
    /// (`body`), under the item card when there is one: the item's own modifiers and how each
    /// comes off, what can be added, and everything that can be used on it.
    fn render_upgrade(&self, plan: &crate::upgrade::Plan, head: bool, body: bool, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let (free_p, free_s) = plan.free();
        let can_open = plan.closed.is_none();
        let open = body && self.upgrade_open && can_open;
        div()
            .flex()
            .flex_col()
            .gap_1()
            .when(head, |d| {
                d.child(
                    div()
                        .id("upgrade")
                        .flex()
                        .items_center()
                        .justify_between()
                        .px_1()
                        .py_0p5()
                        .rounded_md()
                        .text_xs()
                        .when(can_open, |d| d.cursor_pointer().hover(|s| s.bg(rgba(SURFACE))))
                        .child(match plan.closed {
                            Some(why) => div().text_color(rgb(MUTED)).child(why),
                            None => div().text_color(rgb(TEXT)).child(format!("Upgrade or change {}", if self.upgrade_open { "▾" } else { "▸" })),
                        })
                        // A closed item shows its reason alone: both do not fit the card.
                        .when(can_open, |d| {
                            d.child(match free_p + free_s {
                                0 => div().flex_shrink_0().text_color(rgb(MUTED)).child("No free slot"),
                                n => div().flex_shrink_0().text_color(rgb(UP)).child(format!("{n} free slot{}", if n == 1 { "" } else { "s" })),
                            })
                        })
                        .on_click(cx.listener(move |p, _, _, cx| {
                            cx.stop_propagation();
                            if can_open {
                                p.upgrade_open = !p.upgrade_open;
                                if !p.upgrade_open {
                                    p.stop_filter();
                                }
                                UPGRADE_OPEN.store(p.upgrade_open, std::sync::atomic::Ordering::Relaxed);
                                cx.notify();
                            }
                        })),
                )
            })
            .when(open, |d| {
                let tab = |tab: CraftTab, label: &'static str| {
                    let on = self.craft_tab == tab;
                    div()
                        .id(label)
                        .flex_1()
                        .flex()
                        .justify_center()
                        .py_0p5()
                        .rounded_md()
                        .cursor_pointer()
                        .when(on, |d| d.bg(rgba(0xffffff1f)).text_color(rgb(TEXT)))
                        .when(!on, |d| d.text_color(rgb(MUTED)).hover(|s| s.text_color(rgb(TEXT))))
                        .child(label)
                        .on_click(cx.listener(move |p, _, _, cx| {
                            cx.stop_propagation();
                            p.show_craft(tab, cx);
                        }))
                };
                d.child(
                    div()
                        .flex()
                        .gap_0p5()
                        .p_0p5()
                        .rounded_lg()
                        .border_1()
                        .border_color(rgba(BORDER))
                        .text_xs()
                        .child(tab(CraftTab::Own, "Your modifiers"))
                        .child(tab(CraftTab::Add, "Add one"))
                        .child(tab(CraftTab::Orbs, "All orbs")),
                )
                .child(match self.craft_tab {
                    CraftTab::Own => self.render_own(plan, cx).into_any_element(),
                    CraftTab::Add => self.render_add(plan, cx).into_any_element(),
                    CraftTab::Orbs => self.render_orbs(plan, cx).into_any_element(),
                })
            })
    }

    fn show_craft(&mut self, tab: CraftTab, cx: &mut Context<Self>) {
        if self.craft_tab != tab {
            self.stop_filter();
            self.craft_tab = tab;
            self.upgrade_scroll.set_offset(point(px(0.), px(0.)));
            cx.notify();
        }
    }

    /// The item's own modifiers, side by side with its free slots. A click on one tells how it
    /// comes off, what that costs and what may go in its place.
    fn render_own(&self, plan: &crate::upgrade::Plan, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let mut list = div().flex().flex_col().gap_0p5().text_xs();
        for (affix, name, side) in [(Affix::Prefix, "Prefixes", &plan.prefix), (Affix::Suffix, "Suffixes", &plan.suffix)] {
            let free = side.max.saturating_sub(side.used);
            list = list.child(div().px_1().pt_1().text_color(rgb(MUTED)).child(format!("{name} {} of {}", side.used, side.max)));
            for o in self.own.iter().filter(|o| o.affix == affix) {
                let (block, on) = (o.block, self.picked == Some(o.block));
                list = list.child(
                    div()
                        .id(("own", usize::from(block)))
                        .flex()
                        .items_start()
                        .gap_2()
                        .px_1()
                        .py_0p5()
                        .rounded_md()
                        .cursor_pointer()
                        .hover(|s| s.bg(rgba(SURFACE)))
                        .when(on, |d| d.bg(rgba(0xffffff1f)))
                        .child(match o.tier {
                            Some(t) => div().w(px(24.)).flex_shrink_0().font_weight(FontWeight::SEMIBOLD).text_color(rgb(mod_tier_color(t))).child(format!("T{t}")),
                            None => div().w(px(24.)).flex_shrink_0(),
                        })
                        .child(div().flex_1().min_w(px(0.)).text_color(rgb(IMPLICIT)).child(o.text.clone()))
                        .child(div().flex_shrink_0().text_color(rgb(MUTED)).child(match (o.locked, on) {
                            (true, _) => "Fractured",
                            (_, true) => "▾",
                            _ => "Remove ▸",
                        }))
                        .on_click(cx.listener(move |p, _, _, cx| {
                            cx.stop_propagation();
                            p.picked = (p.picked != Some(block)).then_some(block);
                            cx.notify();
                        })),
                );
                if on {
                    list = list.child(self.render_removals(o));
                }
            }
            if free > 0 {
                list = list.child(
                    div()
                        .id(name)
                        .px_1()
                        .py_0p5()
                        .rounded_md()
                        .border_1()
                        .border_dashed()
                        .border_color(rgba(BORDER))
                        .text_color(rgb(UP))
                        .cursor_pointer()
                        .hover(|s| s.bg(rgba(SURFACE)))
                        .child(format!("+ {free} free: see what can be added"))
                        .on_click(cx.listener(|p, _, _, cx| {
                            cx.stop_propagation();
                            p.show_craft(CraftTab::Add, cx);
                        })),
                );
            }
        }
        list.when(self.picked.is_none(), |d| d.child(div().px_1().pt_1().text_color(rgba(0xffffff70)).child("Click a modifier to see how it can be removed.")))
    }

    /// How one modifier comes off: by how likely it is that it goes and not another.
    fn render_removals(&self, own: &crate::upgrade::Own) -> impl IntoElement + use<> {
        use crate::upgrade::Puts;
        let muted = |text: String| div().text_color(rgba(0xffffff70)).child(text);
        let mut body = div().ml(px(8.)).pl_2().pb_1().border_l_1().border_color(rgba(0xffffff33)).flex().flex_col().gap_0p5();
        if own.locked {
            return body.child(muted("Fractured: it is locked on the item. Nothing takes it off, and nothing else can take its place.".to_owned()));
        }
        let Some(ways) = self.removals.get(&own.block).filter(|w| !w.is_empty()) else {
            return body.child(muted(if self.ways.is_empty() { "Loading what can remove it…" } else { "Nothing on the market takes it off." }.to_owned()));
        };
        let side = if own.affix == Affix::Prefix { "prefix" } else { "suffix" };
        let sure = ways.iter().find(|w| w.risk.is_empty());
        body = body.child(div().text_color(rgb(TEXT)).child(match sure {
            Some(_) => "It can be removed without touching the rest.".to_owned(),
            None => format!("Nothing removes only this one. At best it is 1 in {}: another one may go instead.", ways[0].risk.len() + 1),
        }));
        let mut last: Option<&[u16]> = None;
        for w in ways {
            // One heading for all that can take the same ones.
            if last != Some(w.risk.as_slice()) {
                last = Some(&w.risk);
                let (odds, color) = match w.risk.len() {
                    0 => ("For sure".to_owned(), UP),
                    n @ 1..=2 => (format!("1 in {}", n + 1), 0xe0a84a),
                    n => (format!("1 in {}", n + 1), 0xe5686c),
                };
                let others: Vec<&crate::upgrade::Own> = w.risk.iter().filter_map(|b| self.own.iter().find(|o| o.block == *b)).collect();
                let may = match others.len() {
                    0 => "only this one goes".to_owned(),
                    1..=2 => format!("or it takes {}", others.iter().map(|o| o.text.as_str()).collect::<Vec<_>>().join(" or ")),
                    n => format!("or it takes any of your other {n}"),
                };
                body = body.child(
                    div()
                        .flex()
                        .items_start()
                        .gap_2()
                        .pt_1()
                        .child(div().flex_shrink_0().font_weight(FontWeight::SEMIBOLD).text_color(rgb(color)).child(odds))
                        .child(div().flex_1().min_w(px(0.)).text_color(rgb(MUTED)).child(may)),
                );
            }
            let mut names: Vec<String> = w.with.iter().map(|c| c.name.clone()).collect();
            if w.essence {
                names.insert(0, "Perfect Essence or Alloy".to_owned());
            }
            let price = match (w.essence, w.with.is_empty()) {
                (true, true) => "price varies".to_owned(),
                (true, false) => format!("{} + it", format_exalted(w.cost_ex)),
                _ => format_exalted(w.cost_ex),
            };
            let then = match w.puts {
                Puts::Nothing => "Leaves the slot free.".to_owned(),
                Puts::Random => "Puts a random modifier on instead.".to_owned(),
                Puts::Set => format!("Puts its own modifier on instead. Take one that works on this item and adds a {side}."),
                Puts::Hidden => "Puts a hidden modifier on instead: you choose 1 of 3 at the Well of Souls.".to_owned(),
            };
            body = body
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .children(w.with.iter().filter_map(|c| self.way_icons.get(&c.name)).map(|file| gpui::img(file.clone()).size(px(16.)).flex_shrink_0()))
                        .child(div().flex_1().min_w(px(0.)).child(names.join(" + ")))
                        .child(div().flex_shrink_0().text_color(rgb(TEXT)).child(price)),
                )
                .child(muted(then).pl_2());
        }
        body.child(div().pt_1().text_color(rgba(0xffffff50)).child("One try each. The game does not publish the odds: they take each modifier as equally likely to go."))
    }

    /// What the item can still get.
    fn render_add(&self, plan: &crate::upgrade::Plan, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let (free_p, free_s) = plan.free();
        let has_free = free_p + free_s > 0;
        let list = |title: String, side: &crate::upgrade::Side| {
            div()
                .flex()
                .flex_col()
                .gap_0p5()
                .child(div().text_xs().text_color(rgb(MUTED)).child(title))
                .children(side.open.iter().map(|o| {
                    div()
                        .flex()
                        .items_baseline()
                        .justify_between()
                        .gap_2()
                        .px_1()
                        .text_xs()
                        .child(div().child(o.text.clone()))
                        // The best band the item's level allows; `top` when that is the best there is.
                        .child(div().flex_shrink_0().text_color(if o.reach == o.of { rgb(ACCENT) } else { rgb(MUTED) }).child(if o.reach == o.of {
                            "top".to_owned()
                        } else {
                            format!("{} of {}", o.reach, o.of)
                        }))
                }))
        };
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(div().px_1().text_xs().text_color(rgb(if has_free { TEXT } else { 0xe0a84a })).child(match (free_p, free_s) {
                (0, 0) if self.targets.is_empty() => "No free slot. Remove a modifier first: see \"Your modifiers\".".to_owned(),
                (0, 0) => "No free slot: what is below also removes a random modifier. To choose which one goes, see \"Your modifiers\".".to_owned(),
                (p, 0) => format!("Room for {p} more prefix{}.", if p == 1 { "" } else { "es" }),
                (0, s) => format!("Room for {s} more suffix{}.", if s == 1 { "" } else { "es" }),
                (p, s) => format!("Room for {p} more prefix{} and {s} more suffix{}.", if p == 1 { "" } else { "es" }, if s == 1 { "" } else { "es" }),
            }))
            .child(self.render_targets(cx))
            .when(has_free, |d| {
                d.child(
                    div()
                        .id("upgrade-mods")
                        .px_1()
                        .py_0p5()
                        .rounded_md()
                        .text_xs()
                        .text_color(rgb(MUTED))
                        .cursor_pointer()
                        .hover(|s| s.bg(rgba(SURFACE)))
                        .child(format!("Every modifier with its best values {}", if self.mods_open { "▾" } else { "▸" }))
                        .on_click(cx.listener(|p, _, _, cx| {
                            cx.stop_propagation();
                            p.mods_open = !p.mods_open;
                            MODS_OPEN.store(p.mods_open, std::sync::atomic::Ordering::Relaxed);
                            cx.notify();
                        })),
                )
            })
            .when(has_free && self.mods_open, |d| {
                d.when(free_p > 0, |d| d.child(list("Prefixes".to_owned(), &plan.prefix)))
                    .when(free_s > 0, |d| d.child(list("Suffixes".to_owned(), &plan.suffix)))
                    .child(div().text_xs().text_color(rgba(0xffffff50)).child("The best values this item's level allows. What can appear, not how likely it is."))
            })
    }

    /// Everything that can be used on the item, in the game's own words.
    fn render_orbs(&self, plan: &crate::upgrade::Plan, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let thing = |c: &crate::upgrade::CraftItem, omen: bool| {
            div()
                .flex()
                .items_center()
                .gap_1p5()
                .px_1()
                .when(omen, |d| d.pl_4())
                .text_xs()
                .when(omen, |d| d.text_color(rgb(0xc9b8e8)))
                // Red for what takes modifiers away or closes the item.
                .when(crate::upgrade::destructive(&c.d), |d| d.text_color(rgba(DANGER)))
                .child(match self.way_icons.get(&c.name) {
                    Some(file) => gpui::img(file.clone()).size(px(16.)).flex_shrink_0().into_any_element(),
                    None => div().size(px(16.)).flex_shrink_0().into_any_element(),
                })
                .child(div().flex_1().child(c.name.clone()))
                .child(div().flex_shrink_0().text_color(rgb(MUTED)).child(format_exalted(c.ex)))
        };
        let small = |text: String, omen: bool| div().px_1().when(omen, |d| d.pl(px(38.))).text_xs().text_color(rgba(0xffffff70)).child(text);
        div()
            .flex()
            .flex_col()
            .child(div().px_1().pb_1().text_xs().text_color(rgb(MUTED)).child("What can be used on it now. Red removes something."))
            .children(self.ways.iter().map(|way| {
                div()
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .py_1()
                    .border_t_1()
                    .border_color(rgba(BORDER))
                    .child(small(way.does.clone(), false).when(crate::upgrade::destructive(&way.does), |d| d.text_color(rgba(DANGER))))
                    .when_some(way.warn, |d, warn| d.child(small(warn.to_owned(), false).text_color(rgba(DANGER))))
                    .children(way.with.iter().map(|(c, apart)| {
                        div()
                            .flex()
                            .flex_col()
                            .child(thing(c, false))
                            // Its own wording, where it is not the group's ("…with a chance for otherworldly modifiers").
                            .when(c.d != way.does, |d| d.child(small(c.d.clone(), true)))
                            .when_some(*apart, |d, a| d.child(small(a.to_owned(), true)))
                    }))
                    .children(way.omens.iter().map(|o| {
                        // The game's sentence, without the part every omen shares.
                        let does = o.d.trim_start_matches("While this item is active in your inventory").trim().to_owned();
                        div().flex().flex_col().child(thing(o, true)).child(small(does, true))
                    }))
                    .when(way.does.starts_with("Desecrates"), |d| d.child(self.render_reveal(plan, cx)))
            }))
            .child(div().text_xs().text_color(rgba(0xffffff50)).child("Descriptions are the game's own. Essences and alloys are not listed."))
    }

    /// A box to type in, over a list it narrows.
    fn render_filter(&self, which: FilterBox, hint: &'static str, found: usize, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let typed = self.typed_in(which);
        let searching = !typed.trim().is_empty();
        let typing = self.filtering && self.filter_for == which;
        let selected = self.filter_selected && typing;
        div()
            .id(("filter", which as usize))
            .flex()
            .items_center()
            .gap_1()
            .mx_1()
            .my_0p5()
            .px_1p5()
            .py_0p5()
            .rounded_md()
            .border_1()
            .border_color(if typing { rgba(0xffffff60) } else { rgba(BORDER) })
            .text_xs()
            .cursor_text()
            .child(
                div().flex_1().flex().when(!searching && !typing, |d| d.text_color(rgba(0xffffff50))).child(
                    // Selected text is shown on a lighter ground, without the caret.
                    div().when(selected, |d| d.px_0p5().rounded_sm().bg(rgba(0x4c8dff80))).child(match (typed.is_empty(), typing, selected) {
                        (true, false, _) => hint.to_owned(),
                        (_, true, false) => format!("{typed}|"),
                        _ => typed.to_owned(),
                    }),
                ),
            )
            .when(searching, |d| d.child(div().flex_shrink_0().text_color(rgb(MUTED)).child(format!("{found} found"))))
            .when(!typed.is_empty(), |d| {
                d.child(
                    div()
                        .id(("filter-clear", which as usize))
                        .flex_shrink_0()
                        .px_1()
                        .rounded_sm()
                        .text_color(rgb(MUTED))
                        .cursor_pointer()
                        .hover(|s| s.bg(rgba(SURFACE)))
                        .child("×")
                        .on_click(cx.listener(|p, _, _, cx| {
                            cx.stop_propagation();
                            p.filter.clear();
                            p.stop_filter();
                            cx.notify();
                        })),
                )
            })
            .on_click(cx.listener(move |p, _, window, cx| {
                cx.stop_propagation();
                p.start_filter(which, window, cx);
            }))
    }

    /// How wanted a modifier is, going by how much more often the expensive listings have it.
    fn demand(&self, t: &crate::upgrade::Target) -> Option<(&'static str, u32)> {
        let ((dear, cheap), s) = t.seen.zip(self.sample.as_ref())?;
        let share = |n: u32, of: u32| f64::from(n) / f64::from(of.max(1));
        let (dear, cheap) = (share(dear, s.dear_n), share(cheap, s.cheap_n));
        match () {
            _ if dear >= 0.15 && dear >= 1.5 * cheap => Some(("in demand", UP)),
            _ if dear >= 0.05 && dear > cheap => Some(("useful", ACCENT)),
            _ => None,
        }
    }

    /// The modifiers the item can still get, those most common on dear listings
    /// first, each with the cheapest way found to try for it.
    fn render_targets(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        const FIRST: usize = 6;
        let kind = self.item.class.to_lowercase();
        // With something typed, every modifier that has it is listed.
        let typed = self.typed_in(FilterBox::Targets);
        let searching = !typed.trim().is_empty();
        let shown = if self.targets_all || searching { self.targets.len() } else { FIRST.min(self.targets.len()) };
        let matches = self.targets.iter().filter(|t| target_matches(t, typed)).count();
        let room = self.upgrade.as_ref().is_some_and(|plan| plan.free() != (0, 0));
        let filter = self.render_filter(FilterBox::Targets, "Search a modifier…", matches, cx);
        let muted = |text: String| div().px_1().text_xs().text_color(rgba(0xffffff70)).child(text);
        let rows = self.targets.iter().enumerate().filter(|(_, t)| target_matches(t, typed)).take(shown).map(|(index, t)| {
            let picked = t.stat.as_ref().is_some_and(|stat| self.extras.iter().any(|e| e.stat == *stat));
            let way = t.steps.iter().map(|c| c.name.as_str()).collect::<Vec<_>>().join(" + ");
            let among = match (&t.lord, t.offered, t.steps.len() > 1) {
                (Some(lord), true, true) if t.steps[1].d.to_lowercase().contains(&lord.to_lowercase()) => format!("one of {} {lord} modifiers; you choose from 3 offered", t.among),
                (_, true, _) => format!("one of {} it can reveal; you choose from 3 offered", t.among),
                _ => format!("one of {} it can give", t.among),
            };
            div()
                .id(("target", index))
                .flex()
                .flex_col()
                .py_0p5()
                .rounded_md()
                .when(picked, |d| d.bg(rgba(SURFACE)))
                // A click searches the market for items like this one that have it too.
                .when(t.stat.is_some(), |d| {
                    d.cursor_pointer().hover(|s| s.bg(rgba(SURFACE))).on_click(cx.listener(move |p, _, _, cx| {
                        cx.stop_propagation();
                        p.toggle_target(index, cx);
                    }))
                })
                .child(
                    div()
                        .flex()
                        .items_baseline()
                        .gap_1p5()
                        .px_1()
                        .text_xs()
                        .child(div().flex_shrink_0().text_color(rgb(MUTED)).child(if t.prefix { "P" } else { "S" }))
                        .child(div().flex_1().child(t.text.clone()))
                        .child(match self.demand(t) {
                            Some((label, color)) => div().flex_shrink_0().text_color(rgb(color)).child(label),
                            None => div(),
                        }),
                )
                .child(muted(format!("{way}, {}: {among}", format_exalted(t.cost_ex))).pl_4())
                .when_some(t.seen.zip(self.sample.as_ref()), |d, ((dear, cheap), s)| {
                    d.child(muted(format!("On {dear} of {} expensive and {cheap} of {} cheap ones", s.dear_n, s.cheap_n)).pl_4())
                })
                // With no free slot at all the line above the list says it once.
                .when_some(t.warn.filter(|_| room), |d, warn| d.child(muted(warn.to_owned()).pl_4().text_color(rgba(DANGER))))
        });
        let more = self.targets.len().saturating_sub(FIRST);
        div()
            .flex()
            .flex_col()
            .pb_1()
            .when(!self.targets.is_empty(), |d| {
                d.child(filter)
                    .children(rows)
                    .when(searching && matches == 0, |d| d.child(div().px_1().text_xs().text_color(rgba(0xffffff70)).child("No modifier this item can still get has that.")))
                    .when(more > 0 && !searching, |d| {
                        d.child(
                            div()
                                .id("targets-all")
                                .px_1()
                                .py_0p5()
                                .rounded_md()
                                .text_xs()
                                .text_color(rgb(MUTED))
                                .cursor_pointer()
                                .hover(|s| s.bg(rgba(SURFACE)))
                                .child(if self.targets_all { "Show fewer ▾".to_owned() } else { format!("Show {more} more ▸") })
                                .on_click(cx.listener(|p, _, _, cx| {
                                    cx.stop_propagation();
                                    p.targets_all = !p.targets_all;
                                    cx.notify();
                                })),
                        )
                    })
                    .child(div().px_1().text_xs().text_color(rgba(0xffffff50)).child(match &self.sample {
                        Some(s) => format!(
                            "Compared: {kind} listed at 1 Divine Orb or more, and at 1 Exalted Orb (read {}). Asking prices, not sales, and not the chance to get it. Click one to search for items like yours that have it.",
                            sample_age(s.at)
                        ),
                        None => format!("No listed {kind} read yet, so these are in no order of worth."),
                    }))
            })
    }

    /// What a desecration could reveal on the item: a folded list, by side and by lord.
    fn render_reveal(&self, plan: &crate::upgrade::Plan, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let sides = plan.reveal_sides();
        let level = self.item.item_level.unwrap_or(u32::MAX);
        let list = |title: &'static str, mods: &[crate::upgrade::Desecrated]| {
            let mut rows: Vec<gpui::AnyElement> = Vec::new();
            let mut lord = "";
            for m in mods {
                if m.lord != lord {
                    lord = &m.lord;
                    rows.push(div().px_1().pt_0p5().text_xs().text_color(rgb(0xc9b8e8)).child(format!("{title} · {}", m.lord)).into_any_element());
                }
                rows.push(
                    // A long line wraps inside the card.
                    div().w_full().pl_3().pr_1().text_xs().child(m.text.clone()).into_any_element(),
                );
            }
            div().flex().flex_col().children(rows)
        };
        let count = if sides.0 { plan.reveal.0.len() } else { 0 } + if sides.1 { plan.reveal.1.len() } else { 0 };
        let above = plan.reveal.0.iter().chain(&plan.reveal.1).map(|m| u32::from(m.level)).filter(|l| *l > level).max();
        div()
            .flex()
            .flex_col()
            .gap_0p5()
            .child(
                div()
                    .id("upgrade-reveal")
                    .px_1()
                    .py_0p5()
                    .rounded_md()
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgba(SURFACE)))
                    .child(format!("What it can reveal ({count}) {}", if self.reveal_open { "▾" } else { "▸" }))
                    .on_click(cx.listener(|p, _, _, cx| {
                        cx.stop_propagation();
                        p.reveal_open = !p.reveal_open;
                        REVEAL_OPEN.store(p.reveal_open, std::sync::atomic::Ordering::Relaxed);
                        cx.notify();
                    })),
            )
            .when(self.reveal_open, |d| {
                d.when(sides.0, |d| d.child(list("Prefix", &plan.reveal.0)))
                    .when(sides.1, |d| d.child(list("Suffix", &plan.reveal.1)))
                    // The game data lists a level with each; said once, when the item is below it.
                    .when_some(above, |d, needs| {
                        d.child(div().px_1().text_xs().text_color(rgba(DANGER)).child(format!(
                            "The game data lists these at level {needs}; this item is level {level}. Whether a lower item can get them is not confirmed."
                        )))
                    })
                    .child(div().px_1().text_xs().text_color(rgba(0xffffff50)).child("You choose one of three offered at the Well of Souls (poe2db). What can appear, not how likely it is."))
            })
    }

    /// What is in the sockets or was anointed on the item, with pictures and prices; for an
    /// unidentified unique, which ones it can be.
    fn load_parts(&mut self, cx: &mut Context<Self>) {
        let runes = self.item.mods.iter().any(|m| m.kind == ModKind::Rune);
        let anoint = worth::anoint(&self.item);
        let unknown = self.item.rarity == Some(Rarity::Unique) && self.item.unidentified && self.item.name.is_none();
        if !runes && anoint.is_empty() && !unknown {
            return;
        }
        let (s, league, item) = (self.services.clone(), self.league.clone(), self.item.clone());
        self._icons_task = Some(cx.spawn(async move |this, cx| {
            let (api, lg) = (s.api.clone(), league.clone());
            let found = s
                .run(async move {
                    let dir = crate::config::dir();
                    if unknown {
                        return (Vec::new(), Vec::new(), Vec::new(), api.uniques_on(&lg, &item.base, &dir).await);
                    }
                    // Count identical runes the game merged into one line.
                    let names = if !runes {
                        Vec::new()
                    } else {
                        match api.socketable_effects(&lg, &dir).await {
                            Ok(effects) => item.socketed_with(&effects),
                            Err(_) => item.socketed(),
                        }
                    };
                    let urls = api.socketable_icons(&lg, &dir).await.unwrap_or_default();
                    let picture = async |name: Option<&String>| api.icon_file(urls.get(name?)?, &dir).await.ok();
                    let mut files = Vec::new();
                    for name in &names {
                        files.push(picture(name.as_ref()).await);
                    }
                    let mut anoint = worth::parts(anoint);
                    for part in &mut anoint {
                        part.icon = picture(Some(&part.name)).await;
                    }
                    (names, files, anoint, Vec::new())
                })
                .await;
            let Some((names, files, mut anoint, uniques)) = found else { return };
            let mut runes = worth::parts(names.iter().flatten().cloned());
            let shown = this.update(cx, |p, cx| {
                p.socketed = if names.is_empty() { p.item.socketed() } else { names };
                p.socket_icons = files;
                p.anoint = anoint.clone();
                p.uniques = uniques;
                cx.notify();
            });
            if shown.is_err() || runes.is_empty() && anoint.is_empty() {
                return;
            }
            let api = s.api.clone();
            let priced = s
                .run(async move {
                    let mut wanted: Vec<String> = runes.iter().chain(&anoint).map(|p| p.name.clone()).collect();
                    if !runes.is_empty() {
                        wanted.push(worth::EXTRACTION.to_owned());
                    }
                    let prices = api.prices_of(&league, wanted.iter().map(String::as_str)).await;
                    for part in runes.iter_mut().chain(&mut anoint) {
                        part.ex = prices.get(part.name.as_str()).copied();
                    }
                    (runes, anoint, prices.get(worth::EXTRACTION).copied())
                })
                .await;
            let Some((runes, anoint, extraction)) = priced else { return };
            this.update(cx, |p, cx| {
                (p.runes, p.anoint, p.extraction) = (runes, anoint, extraction);
                cx.notify();
            })
            .ok();
        }));
    }

    /// What the words in the item's lines mean, for the box a word shows.
    fn load_keywords(&mut self, cx: &mut Context<Self>) {
        if self.item.mods.is_empty() {
            return;
        }
        let s = self.services.clone();
        self._keywords_task = Some(cx.spawn(async move |this, cx| {
            let api = s.api.clone();
            let known = s.run(async move { api.keywords(&crate::config::dir()).await }).await.flatten();
            if known.is_some() {
                this.update(cx, |p, cx| {
                    p.keywords = known;
                    cx.notify();
                })
                .ok();
            }
        }));
    }

    /// A line of an item, the words the game explains underlined: the mouse on one shows what
    /// it means.
    fn explained(&self, id: (&'static str, usize), text: &str, cx: &mut Context<Self>) -> gpui::AnyElement {
        self.explained_with(id, text, None, cx)
    }

    /// The same, with a few words of another colour at the end.
    fn explained_with(&self, id: (&'static str, usize), text: &str, end: Option<(String, u32)>, cx: &mut Context<Self>) -> gpui::AnyElement {
        let found: Vec<_> = self.keywords.iter().flat_map(|k| k.find(text)).map(|(range, word)| (range, word.to_owned())).collect();
        let (text, end) = match end {
            Some((words, color)) => (format!("{text} {words}"), Some((text.len() + 1..text.len() + 1 + words.len(), HighlightStyle { color: Some(rgb(color).into()), ..HighlightStyle::default() }))),
            None => (text.to_owned(), None),
        };
        if found.is_empty() {
            return div().child(StyledText::new(text).with_highlights(end)).into_any_element();
        }
        let line = gpui::UnderlineStyle { thickness: px(1.), color: Some(rgba(0xffffff40).into()), wavy: false };
        let marks: Vec<_> = found.iter().map(|(range, _)| (range.clone(), HighlightStyle { underline: Some(line), ..HighlightStyle::default() })).chain(end).collect();
        let panel = cx.entity().downgrade();
        let styled = gpui::InteractiveText::new(id, StyledText::new(text).with_highlights(marks)).on_hover(move |at, event, _, cx| {
            let word = at.and_then(|at| found.iter().find(|(range, _)| range.contains(&at))).map(|(_, word)| word.clone());
            let y = event.position.y;
            panel.update(cx, |p, cx| p.on_word(id, word, y, cx)).ok();
        });
        // The text itself does not tell when the mouse leaves it.
        div()
            .id((id.0, id.1 + 10_000))
            .on_hover(cx.listener(move |p, on: &bool, _, cx| {
                if !on {
                    p.on_word(id, None, px(0.), cx);
                }
            }))
            .child(styled)
            .into_any_element()
    }

    /// The mouse is on this word of a line, or on none of its words. The line it left may tell
    /// after the one it came to: that one's word stays.
    fn on_word(&mut self, line: (&'static str, usize), word: Option<String>, y: Pixels, cx: &mut Context<Self>) {
        let word = word.map(|word| (word, line));
        if self.word != word && (word.is_some() || self.word.as_ref().is_some_and(|(_, on)| *on == line)) {
            self.word = word;
            self.word_y = y;
            cx.notify();
        }
    }

    /// The mouse came onto a row there is more to see of, or left it.
    fn look_at(&mut self, what: Look, on: bool, window: &Window, cx: &mut Context<Self>) {
        let look = if on { Some(what) } else { self.look.filter(|at| *at != what) };
        if self.look == look {
            return;
        }
        self.look = look;
        self.look_y = window.mouse_position().y;
        // Kept, or with Alt held, the open item stays while the mouse goes over to it.
        if !self.opened.is_some_and(|o| o.kept || o.under || sigil_overlay_win::alt_down()) {
            self.follow_row();
        }
        self.watch_look(cx);
        cx.notify();
    }

    /// Open the item of the row under the mouse, or none.
    fn follow_row(&mut self) {
        self.opened = match self.look {
            Some(Look::Listing(listing)) => Some(Opened { listing, y: self.look_y, kept: false, under: false }),
            _ => None,
        };
    }

    /// A click on a seller's row keeps the item open; another one lets go of it.
    fn keep_open(&mut self, listing: usize, window: &Window, cx: &mut Context<Self>) {
        let kept = !self.opened.is_some_and(|o| o.kept && o.listing == listing);
        let y = self.opened.filter(|o| o.listing == listing).map_or(window.mouse_position().y, |o| o.y);
        self.opened = Some(Opened { listing, y, kept, under: false });
        self.watch_look(cx);
        cx.notify();
    }

    /// The mouse came onto the open item, or left it.
    fn on_seller_card(&mut self, on: bool, cx: &mut Context<Self>) {
        let Some(open) = &mut self.opened else { return };
        open.under = on;
        let listing = open.listing;
        if on {
            self.load_seller_ladders(listing, cx);
        }
        self.watch_look(cx);
    }

    /// No hover event comes when the mouse leaves the window or Alt is let go: look, while
    /// something is open that ends with either.
    fn watch_look(&mut self, cx: &mut Context<Self>) {
        if self.look.is_none() && self.opened.is_none_or(|o| o.kept) {
            self.look_task = None;
        } else if self.look_task.is_none() {
            self.look_task = Some(cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(Duration::from_millis(150)).await;
                    if !this.update(cx, |p, cx| p.look_goes_on(cx)).unwrap_or(false) {
                        break;
                    }
                }
            }));
        }
    }

    fn look_goes_on(&mut self, cx: &mut Context<Self>) -> bool {
        let window = self.hwnd.and_then(sigil_overlay_win::game_rect_of);
        let inside = window.zip(sigil_overlay_win::cursor_pos()).is_some_and(|(w, (x, y))| {
            (w.x..w.x + w.width).contains(&x) && (w.y..w.y + w.height).contains(&y)
        });
        if !inside {
            self.look = None;
            self.word = None;
        }
        let (before, row) = (self.opened.map(|o| o.listing), self.look);
        if let Some(open) = &mut self.opened {
            open.under &= inside;
            if !open.kept && !open.under && row != Some(Look::Listing(open.listing)) && !(inside && sigil_overlay_win::alt_down()) {
                self.follow_row();
            }
        }
        if !inside || before != self.opened.map(|o| o.listing) {
            cx.notify();
        }
        let on = self.look.is_some() || self.opened.is_some_and(|o| !o.kept);
        if !on {
            self.look_task = None;
        }
        on
    }

    /// Another search has other sellers.
    fn close_seller(&mut self) {
        self.opened = None;
        self.word = None;
        self.seller_ladders.clear();
        self.look = self.look.filter(|l| matches!(l, Look::Mod(_)));
    }

    /// Ask the API for the tiers of a listed item's base, once the mouse goes into the item.
    fn load_seller_ladders(&mut self, listing: usize, cx: &mut Context<Self>) {
        let Some(item) = self.listed(listing).and_then(|l| l.item.clone()) else { return };
        if self.seller_ladders.contains_key(&listing) || item.raw.is_empty() || crate::upgrade::room(&item).is_none() {
            return;
        }
        self.seller_ladders.insert(listing, Vec::new());
        let s = self.services.clone();
        cx.spawn(async move |this, cx| {
            let (api, base) = (s.api.clone(), item.base.clone());
            let possible = s.run(async move { api.possible_mods(&base).await }).await.flatten();
            this.update(cx, |p, cx| {
                // Another search can have come in between.
                if p.listed(listing).and_then(|l| l.item.as_ref()) != Some(&item) {
                    return;
                }
                match possible {
                    Some(possible) => p.seller_ladders.insert(listing, crate::upgrade::ladders(&item, &possible)),
                    // Asked again when the mouse comes back.
                    None => p.seller_ladders.remove(&listing),
                };
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn listed(&self, listing: usize) -> Option<&Listing> {
        let Load::Ready(view) = &self.trade else { return None };
        view.check.listings.get(listing)
    }

    /// The boxes beside what the mouse is on, never past the window: a seller's item over the
    /// item card, its right edge at the rows' left one, and the tiers of a modifier.
    fn render_look(&self, window: &Window, cx: &mut Context<Self>) -> Vec<gpui::Deferred> {
        let edge = px(CARD_W + self.card_extra + 6.);
        let float = |anchor, x: Pixels, y: Pixels, shown: gpui::AnyElement| {
            deferred(anchored().anchor(anchor).position(point(x, y)).snap_to_window_with_margin(px(4.)).child(shown))
        };
        let room = f32::from(window.viewport_size().height);
        let mut boxes = Vec::new();
        let opened = self.opened.and_then(|o| Some((o, self.listed(o.listing)?)));
        let opened = opened.and_then(|(o, l)| Some((o, l, l.item.as_ref()?)));
        if let Some((o, l, item)) = opened {
            let hint = if o.kept { "Click the row again to close" } else { "Click the row or hold Alt to keep this open" };
            let card = div()
                .id("seller-card")
                .occlude()
                .w(px(CARD_W))
                .on_hover(cx.listener(|p, on: &bool, _, cx| p.on_seller_card(*on, cx)))
                .child(self.render_card(item, Some(l), cx).child(div().mt_1p5().w_full().text_center().text_color(rgb(MUTED)).child(hint)));
            boxes.push(float(gpui::Anchor::TopRight, edge, o.y - px(28.), card.into_any_element()));
        }
        let y = self.look_y - px(28.);
        match self.look {
            Some(Look::Mod(i)) => {
                if let Some(bands) = self.render_bands(i, room) {
                    boxes.push(float(gpui::Anchor::TopRight, edge, y, bands.into_any_element()).with_priority(1));
                }
            }
            // To the right of the item it belongs to.
            Some(Look::SellerMod(i)) => {
                if let Some((o, _, item)) = opened
                    && let Some(m) = item.mods.get(i)
                    && let Some(ladders) = self.seller_ladders.get(&o.listing)
                {
                    let ladders: Vec<_> = ladders.iter().filter(|l| m.of_block(l.block)).collect();
                    if let Some(bands) = bands_box(item, &ladders, room) {
                        boxes.push(float(gpui::Anchor::TopLeft, edge + px(4.), y, bands.into_any_element()).with_priority(1));
                    }
                }
            }
            _ => {}
        }
        // What a word means, under it: beside the tiers, not on them.
        if let Some((word, (line, _))) = &self.word
            && (*line != SELLER_LINE || self.opened.is_some())
            && let Some((term, meaning)) = self.keywords.as_ref().and_then(|k| k.meaning(word))
        {
            let shown = div()
                .w(px(300.))
                .flex()
                .flex_col()
                .gap_1()
                .p_2()
                .rounded_lg()
                .text_xs()
                .bg(rgb(0x15171e))
                .border_1()
                .border_color(rgba(0xffffff33))
                .shadow_lg()
                .child(div().font_weight(FontWeight::SEMIBOLD).text_color(rgb(TEXT)).child(term.clone()))
                .children(meaning.lines().filter(|l| !l.trim().is_empty()).map(|l| div().text_color(rgb(0xc4c8d4)).child(l.to_owned())));
            // Over the line where there is no room under it. Some 46 letters to a line of 19 px.
            let height = 45. + meaning.lines().map(|l| l.chars().count().div_ceil(46) as f32 * 19. + 4.).sum::<f32>();
            let over = self.word_y + px(16. + height) > window.viewport_size().height;
            let y = self.word_y + px(if over { -14. } else { 16. });
            let (anchor, x) = match (*line == SELLER_LINE, over) {
                (true, false) => (gpui::Anchor::TopRight, edge - px(6.)),
                (true, true) => (gpui::Anchor::BottomRight, edge - px(6.)),
                (false, false) => (gpui::Anchor::TopLeft, edge + px(8.)),
                (false, true) => (gpui::Anchor::BottomLeft, edge + px(8.)),
            };
            boxes.push(float(anchor, x, y, shown.into_any_element()).with_priority(2));
        }
        boxes
    }

    /// The tiers of the modifier or modifiers a row of the popup stands for.
    fn render_bands(&self, index: usize, room: f32) -> Option<gpui::Div> {
        let m = self.search.mods.get(index)?;
        // A line made of several of the item's modifiers stands for all of them.
        let own = self.item.mods.iter().filter(|o| {
            o.affix.is_some() && o.block > 0 && (o.block == m.block || o.kind == m.kind && o.template() == m.template() || sigil_trade::part_of(o, m).is_some())
        });
        let mut blocks: Vec<u16> = own.map(|o| o.block).collect();
        blocks.dedup();
        let ladders: Vec<_> = self.ladders.iter().filter(|l| blocks.contains(&l.block)).collect();
        // What a total is made of, the parts without tiers (runes, the base's own) too.
        let parts: Vec<(&sigil_item::Mod, f64)> = self.item.mods.iter().filter_map(|o| Some((o, sigil_trade::part_of(o, m)?))).collect();
        if parts.len() < 2 && !parts.iter().any(|(o, _)| o.affix.is_none()) {
            return bands_box(&self.item, &ladders, room);
        }
        let source = |o: &sigil_item::Mod| match (o.kind, o.affix) {
            (ModKind::Rune, _) => "Rune",
            (ModKind::Implicit, _) => "Implicit",
            (ModKind::Enchant, _) => "Enchant",
            (_, Some(Affix::Prefix)) => "Prefix",
            (_, Some(Affix::Suffix)) => "Suffix",
            _ => "",
        };
        let made = div()
            .px_1()
            .flex()
            .flex_col()
            .child(div().text_color(rgb(TEXT)).child(m.text.clone()))
            .children(parts.iter().map(|(o, n)| {
                div()
                    .flex()
                    .gap_2()
                    .child(div().w(px(42.)).flex_shrink_0().text_color(rgb(MUTED)).child(source(o)))
                    .child(div().flex_1().min_w(px(0.)).text_color(rgb(IMPLICIT)).child(o.text.clone()))
                    .child(div().flex_shrink_0().text_color(rgb(UP)).child(plus(*n, m)))
            }));
        // A line of text is 19 px; a long one takes two.
        let taken = 30. + 19. * parts.iter().map(|(o, _)| if o.text.len() > 24 { 2. } else { 1. }).sum::<f32>();
        let rule = || div().my_1p5().h(px(1.)).w_full().bg(rgba(BORDER));
        Some(match bands_box(&self.item, &ladders, room - taken) {
            Some(bands) => floating_box().child(made).child(rule()).child(bands.p_0().w_full().border_0().bg(gpui::transparent_black()).shadow_none()),
            None => floating_box().child(made),
        })
    }

    /// Start typing in a Min/Max field: the popup takes the keyboard (otherwise the keys
    /// would go to the game and move the character).
    fn start_editing(&mut self, row: usize, is_max: bool, window: &mut Window, cx: &mut Context<Self>) {
        // A click selects the number, so typing replaces it; a click on the field already
        // being edited lets go of the selection, to add to the number instead.
        self.selected = self.editing != Some((row, is_max)) || !self.selected;
        self.selected &= self.field_mut(row, is_max).is_some_and(|t| !t.is_empty());
        self.editing = Some((row, is_max));
        // The keys are the field's now, not the modifier search box's.
        self.filtering = false;
        self.filter_selected = false;
        window.focus(&self.focus, cx);
        if let Some(h) = self.hwnd {
            sigil_overlay_win::focus_window(h);
        }
        cx.notify();
    }

    /// Leave a number field being typed in (a problem report being written is kept), and
    /// say whether there was one.
    pub fn leave_field(&mut self, cx: &mut Context<Self>) -> bool {
        let editing = (self.editing.is_some() || self.filtering) && self.report.is_none();
        if editing {
            self.stop_editing();
            self.stop_filter();
            cx.notify();
        }
        editing
    }

    /// Start typing in one of the two boxes; the popup takes the keyboard.
    fn start_filter(&mut self, which: FilterBox, window: &mut Window, cx: &mut Context<Self>) {
        self.stop_editing();
        if self.filter_for != which {
            self.filter_for = which;
            self.filter.clear();
        }
        // A click selects what is there, so typing replaces it; a second click lets go of
        // the selection, to add to it instead (as in the Min and Max fields).
        self.filter_selected = !self.filter.is_empty() && (!self.filtering || !self.filter_selected);
        self.filtering = true;
        window.focus(&self.focus, cx);
        if let Some(h) = self.hwnd {
            sigil_overlay_win::focus_window(h);
        }
        cx.notify();
    }

    /// Stop typing there (what was typed stays) and hand the keyboard back.
    fn stop_filter(&mut self) {
        self.filter_selected = false;
        if std::mem::take(&mut self.filtering) {
            self.hand_back();
        }
    }

    /// The keyboard goes back to the game, unless the popup has something else to type in.
    fn hand_back(&self) {
        if !self.typing()
            && let Some(game) = sigil_overlay_win::game_window()
        {
            sigil_overlay_win::focus_window(game);
        }
    }

    /// Whether the keys are for the problem report: a field clicked while it is being written
    /// has them until it is left.
    fn reporting(&self) -> bool {
        self.report.is_some() && self.editing.is_none() && !self.filtering
    }

    /// Whether a field of the popup has the keyboard.
    pub fn typing(&self) -> bool {
        self.editing.is_some() || self.report.is_some() || self.filtering
    }

    /// Leave the field being typed in, or, when there is none, give up the problem report.
    pub fn cancel_typing(&mut self, cx: &mut Context<Self>) {
        if self.reporting() {
            self.close_report();
        } else {
            self.stop_editing();
            self.stop_filter();
        }
        cx.notify();
    }

    fn close_report(&mut self) {
        if self.report.take().is_some() {
            self.hand_back();
        }
    }

    /// Open the box for a problem report.
    fn start_report(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // The answer to an earlier report must not close this new one.
        self._report_task = None;
        self.report = Some(String::new());
        self.report_state = ReportState::Idle;
        self.type_report(window, cx);
    }

    /// Type in the problem report (on); the popup takes the keyboard.
    fn type_report(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.stop_editing();
        self.stop_filter();
        window.focus(&self.focus, cx);
        if let Some(h) = self.hwnd {
            sigil_overlay_win::focus_window(h);
        }
        cx.notify();
    }

    /// Send what was written, with the item's text and what the popup shows. Nothing about
    /// the player goes with it.
    fn send_report(&mut self, cx: &mut Context<Self>) {
        // Enter held down asks for it again and again.
        if self.report_state == ReportState::Sending {
            return;
        }
        let Some(message) = self.report.as_ref().map(|t| t.trim().to_owned()).filter(|t| !t.is_empty()) else { return };
        let trade = match &self.trade {
            Load::Loading => "searching".to_owned(),
            Load::Failed(e) => format!("failed: {e}"),
            Load::Skipped => "not searched".to_owned(),
            Load::Ready(_) => "shown".to_owned(),
        };
        let price = match &self.price {
            Load::Ready(Some(p)) => format!("{} ex", p.exalted),
            Load::Ready(None) => "none".to_owned(),
            Load::Failed(e) => format!("failed: {e}"),
            _ => "not asked".to_owned(),
        };
        let filters: Vec<String> = (0..self.search.mods.len())
            .filter(|i| self.chosen.get(*i).copied().unwrap_or(false))
            .map(|i| format!("{} [{}..{}]", self.search.mods[i].text, self.mins.get(i).map_or("", String::as_str), self.maxs.get(i).map_or("", String::as_str)))
            .chain(self.props.iter().filter(|(_, on)| *on).map(|(p, _)| format!("{} {}", p.label, p.value)))
            .chain(self.any_base.filter(|(_, on)| *on).map(|(kind, _)| kind.to_owned()))
            .collect();
        let context = format!("api price: {price}\ntrade: {trade}\nfilters: {}", filters.join(" | "));
        let body = serde_json::json!({
            "message": message,
            "version": format!("{} {}", env!("CARGO_PKG_VERSION"), crate::updater::BUILD),
            "league": self.league,
            "item": self.item.raw.chars().take(7900).collect::<String>(),
            "context": context.chars().take(3900).collect::<String>(),
        });
        self.report_state = ReportState::Sending;
        let api = self.services.api.clone();
        let sending = self.services.rt.spawn(async move {
            let result = api.report_problem(&body).await;
            // The popup may be gone by the time the answer comes: a failure is still noted.
            if let Err(why) = &result {
                tracing::warn!(%why, "problem report not sent");
            }
            result
        });
        self._report_task = Some(cx.spawn(async move |this, cx| {
            let result = sending.await.unwrap_or_else(|_| Err("the report was not sent".into()));
            this.update(cx, |p, cx| {
                match result {
                    Ok(()) => {
                        p.report_state = ReportState::Sent;
                        p.close_report();
                    }
                    Err(why) => p.report_state = ReportState::Failed(why),
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    /// The last row of the popup: a link that opens a box to describe a problem.
    fn render_report(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let note = |text: String, color: Hsla| div().text_xs().text_color(color).child(text);
        let Some(text) = &self.report else {
            let url = match &self.trade {
                Load::Ready(view) => Some(view.check.url.clone()),
                _ => None,
            };
            return div()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .id("report")
                        .text_xs()
                        .text_color(rgb(MUTED))
                        .cursor_pointer()
                        .hover(|s| s.text_color(rgb(TEXT)).underline())
                        .child("Report a problem")
                        .on_click(cx.listener(|p, _, window, cx| {
                            cx.stop_propagation();
                            p.start_report(window, cx);
                        })),
                )
                .child(
                    div().flex().gap_3().text_xs().text_color(rgb(ACCENT)).children(
                        worth::pages(&self.item).into_iter().flatten().chain(url.map(|url| ("This search", url))).map(|(name, url)| {
                            div()
                                .id(name)
                                .cursor_pointer()
                                .hover(|s| s.underline())
                                .child(format!("{name} ↗"))
                                .on_click(move |_, _, cx: &mut App| cx.open_url(&url))
                        }),
                    ),
                )
                .when(self.report_state == ReportState::Sent, |d| d.child(note("Sent. Thank you.".into(), rgb(UP).into())));
        };
        let sending = self.report_state == ReportState::Sending;
        let typing = self.reporting();
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .id("report-text")
                    .min_h(px(44.))
                    .p_1p5()
                    .rounded_md()
                    .text_xs()
                    .bg(rgba(0x00000040))
                    .border_1()
                    .border_color(if typing { rgb(ACCENT).into() } else { Hsla::from(rgba(BORDER)) })
                    .cursor_text()
                    .when(text.is_empty(), |d| d.text_color(rgba(0xffffff40)).child("What went wrong? (wrong price, no price, a label in the wrong place…)"))
                    .when(!text.is_empty(), |d| d.text_color(rgb(TEXT)).child(format!("{text}{}", if typing { "▏" } else { "" })))
                    .on_click(cx.listener(|p, _, window, cx| {
                        cx.stop_propagation();
                        p.type_report(window, cx);
                    })),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(match &self.report_state {
                        ReportState::Sending => note("Sending…".into(), rgb(MUTED).into()),
                        ReportState::Failed(why) => note(format!("Not sent: {why}"), rgb(DOWN).into()),
                        _ => note("Sent with this item's text. Enter sends, Esc cancels.".into(), rgb(MUTED).into()),
                    })
                    .child(
                        div()
                            .id("report-send")
                            .px_2()
                            .py_0p5()
                            .rounded_md()
                            .text_xs()
                            .bg(rgba(0xffffff14))
                            .when(!sending && !text.trim().is_empty(), |d| d.cursor_pointer().hover(|s| s.bg(rgba(0xffffff24))))
                            .when(sending || text.trim().is_empty(), |d| d.text_color(rgb(MUTED)))
                            .child("Send")
                            .on_click(cx.listener(|p, _, _, cx| {
                                cx.stop_propagation();
                                p.send_report(cx);
                            })),
                    ),
            )
    }

    /// Stop typing and hand the keyboard back to the game.
    fn stop_editing(&mut self) {
        self.selected = false;
        if self.editing.take().is_some() {
            self.hand_back();
        }
    }

    /// Digits, `.` and `-` type; Backspace deletes; Tab moves to the next field;
    /// Enter searches; Escape stops editing.
    fn on_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        // Ctrl+V: the clipboard's text, as if typed.
        let pasted = (event.keystroke.modifiers.control && event.keystroke.key == "v")
            .then(|| cx.read_from_clipboard().and_then(|c| c.text()).unwrap_or_default());
        if self.reporting() {
            cx.stop_propagation();
            match event.keystroke.key.as_str() {
                _ if pasted.is_some() => {
                    if let Some(text) = self.report.as_mut() {
                        paste_into(text, pasted.as_deref().unwrap_or(""), REPORT_MAX);
                    }
                }
                "enter" => self.send_report(cx),
                "escape" => self.cancel_typing(cx),
                "backspace" => {
                    self.report.as_mut().map(String::pop);
                }
                _ => {
                    let typed = event.keystroke.key_char.as_deref().unwrap_or("");
                    if let Some(text) = self.report.as_mut().filter(|t| t.chars().count() + typed.chars().count() <= REPORT_MAX) {
                        text.extend(typed.chars().filter(|c| !c.is_control()));
                    }
                }
            }
            cx.notify();
            return;
        }
        if self.filtering {
            cx.stop_propagation();
            let ctrl = event.keystroke.modifiers.control;
            let selected = std::mem::take(&mut self.filter_selected);
            match event.keystroke.key.as_str() {
                _ if pasted.is_some() => {
                    if selected {
                        self.filter.clear();
                    }
                    paste_into(&mut self.filter, pasted.as_deref().unwrap_or(""), FILTER_MAX);
                }
                // Ctrl+A selects it all; Ctrl+C copies and Ctrl+X cuts what is selected.
                "a" if ctrl => self.filter_selected = !self.filter.is_empty(),
                "c" | "x" if ctrl => {
                    if selected {
                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(self.filter.clone()));
                        if event.keystroke.key == "x" {
                            self.filter.clear();
                        } else {
                            self.filter_selected = true;
                        }
                    }
                }
                _ if ctrl => self.filter_selected = selected,
                // The first one found, with its Min to type in next.
                "enter" if self.filter_for == FilterBox::Bonus && !self.filter.trim().is_empty() => {
                    let first = self.bonuses_found().first().map(|b| b.stat.clone());
                    if let Some(stat) = first {
                        self.pick_bonus(&stat);
                    }
                }
                "enter" | "escape" | "tab" => self.stop_filter(),
                "backspace" | "delete" => {
                    if selected || event.keystroke.key == "delete" {
                        self.filter.clear();
                    } else {
                        self.filter.pop();
                    }
                }
                _ => {
                    let typed = event.keystroke.key_char.as_deref().unwrap_or("");
                    if selected && typed.chars().any(|c| !c.is_control()) {
                        self.filter.clear();
                    } else {
                        self.filter_selected = selected && typed.is_empty();
                    }
                    if self.filter.chars().count() + typed.chars().count() <= FILTER_MAX {
                        self.filter.extend(typed.chars().filter(|c| !c.is_control()));
                    }
                }
            }
            cx.notify();
            return;
        }
        let Some((row, is_max)) = self.editing else { return };
        cx.stop_propagation();
        match event.keystroke.key.as_str() {
            "enter" => {
                self.stop_editing();
                self.search(cx);
            }
            "escape" => self.stop_editing(),
            "tab" => {
                let back = event.keystroke.modifiers.shift;
                let next = self.next_field(row, is_max, back);
                self.editing = Some(next);
                self.selected = self.field_mut(next.0, next.1).is_some_and(|t| !t.is_empty());
            }
            "backspace" | "delete" => {
                let all = std::mem::take(&mut self.selected) || event.keystroke.key == "delete";
                if let Some(text) = self.field_mut(row, is_max) {
                    if all {
                        text.clear();
                    } else {
                        text.pop();
                    }
                }
                self.edited(row);
            }
            // Ctrl+A selects the number; an arrow or End lets go of the selection.
            "a" if event.keystroke.modifiers.control => {
                self.selected = self.field_mut(row, is_max).is_some_and(|t| !t.is_empty());
            }
            "left" | "right" | "home" | "end" => self.selected = false,
            _ => {
                let typed = pasted.as_deref().map(str::trim).or(event.keystroke.key_char.as_deref()).unwrap_or("");
                if !typed.is_empty() && typed.len() <= 9 && typed.chars().all(|c| c.is_ascii_digit() || c == '.' || c == '-') {
                    let replace = std::mem::take(&mut self.selected);
                    if let Some(text) = self.field_mut(row, is_max) {
                        if replace {
                            text.clear();
                        }
                        if text.len() + typed.len() <= 9 {
                            text.push_str(typed);
                        }
                    }
                    self.edited(row);
                }
            }
        }
        cx.notify();
    }

    fn field_mut(&mut self, row: usize, is_max: bool) -> Option<&mut String> {
        if let Some(e) = row.checked_sub(EXTRA) {
            return self.extras.get_mut(e).map(|e| if is_max { &mut e.max } else { &mut e.min });
        }
        if is_max { self.maxs.get_mut(row) } else { self.mins.get_mut(row) }
    }

    /// A typed bound makes the mod a filter and marks the filters as changed.
    fn edited(&mut self, row: usize) {
        if let Some(c) = self.chosen.get_mut(row) {
            *c = true;
        }
        self.changed();
    }

    /// Next (or previous) Min/Max field among the searchable mods on screen, wrapping around.
    fn next_field(&self, row: usize, is_max: bool, back: bool) -> (usize, bool) {
        let fields: Vec<(usize, bool)> = (0..self.search.mods.len())
            .filter(|i| self.rows.get(*i).is_some_and(|r| r.searchable))
            // The rows `render_mods` draws, and the one being typed in.
            .filter(|i| *i == row || self.in_sight(*i))
            .chain((0..self.extras.len()).map(|i| EXTRA + i))
            .flat_map(|i| [(i, false), (i, true)])
            .collect();
        let Some(at) = fields.iter().position(|f| *f == (row, is_max)) else { return (row, is_max) };
        let n = fields.len();
        fields[if back { (at + n - 1) % n } else { (at + 1) % n }]
    }

    /// A small number field (Min or Max) for one mod.
    fn bound_field(&self, row: usize, is_max: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let text = match row.checked_sub(EXTRA).map(|i| &self.extras[i]) {
            Some(e) => if is_max { &e.max } else { &e.min },
            None => if is_max { &self.maxs[row] } else { &self.mins[row] },
        };
        let active = self.editing == Some((row, is_max));
        div()
            .id(("bound", row * 2 + usize::from(is_max)))
            .w(px(42.))
            .h(px(20.))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_end()
            .px_1()
            .rounded_sm()
            .text_xs()
            .bg(rgba(0x00000040))
            .border_1()
            .border_color(if active { rgb(ACCENT).into() } else { Hsla::from(rgba(BORDER)) })
            .cursor_text()
            .when(text.is_empty() && !active, |d| d.text_color(rgba(0xffffff30)).child(if is_max { "max" } else { "min" }))
            .when(!text.is_empty(), |d| {
                let chosen = active && self.selected;
                d.text_color(rgb(TEXT)).child(div().when(chosen, |t| t.bg(rgb(ACCENT)).text_color(rgb(0x0b0d12)).rounded_sm().px_px()).child(text.clone()))
            })
            .when(active && !self.selected, |d| d.child(div().ml_px().w(px(1.)).h(px(12.)).bg(rgb(ACCENT))))
            .on_click(cx.listener(move |p, _, window, cx| {
                cx.stop_propagation();
                p.start_editing(row, is_max, window, cx);
            }))
    }

    /// Listing indices in the chosen column order.
    fn sorted_listings(&self, view: &TradeView) -> Vec<usize> {
        let mut order: Vec<usize> = (0..view.check.listings.len()).collect();
        let (key, descending) = self.sort;
        let l = &view.check.listings;
        match key {
            // Unknown currencies go last; ties keep the trade site's order.
            SortKey::Price => order.sort_by(|&a, &b| {
                let v = |i: usize| view.exalted.get(i).copied().flatten().unwrap_or(f64::INFINITY);
                v(a).total_cmp(&v(b))
            }),
            SortKey::Seller => order.sort_by_key(|&i| l[i].seller.to_lowercase()),
            // Highest item level first.
            SortKey::Level => order.sort_by_key(|&i| std::cmp::Reverse(l[i].item.as_ref().and_then(|it| it.item_level).unwrap_or(0))),
            // Most alike first.
            SortKey::Match => order.sort_by_key(|&i| std::cmp::Reverse(view.alike.get(i).copied().flatten())),
            // Newest first.
            SortKey::Age => order.sort_by_key(|&i| std::cmp::Reverse(l[i].indexed_at().unwrap_or(0))),
        }
        if descending {
            order.reverse();
        }
        order
    }

    fn render_listings(&self, view: &TradeView, cx: &mut Context<Self>) -> impl IntoElement {
        let header = |id: &'static str, label: &'static str, key: SortKey| {
            let (current, descending) = self.sort;
            let arrow = if current == key { if descending { " ↓" } else { " ↑" } } else { "" };
            div()
                .id(id)
                .cursor_pointer()
                .text_color(if current == key { rgb(TEXT) } else { rgb(MUTED) })
                .hover(|s| s.text_color(rgb(TEXT)))
                .child(format!("{label}{arrow}"))
                .on_click(cx.listener(move |p, _, _, cx| {
                    p.sort = if p.sort.0 == key { (key, !p.sort.1) } else { (key, false) };
                    cx.notify();
                }))
        };
        // Gear has an item level worth a column, and the room beside the list to show the item in.
        let shown = has_card(&self.item);
        let levels = shown && view.check.listings.iter().any(|l| l.item.as_ref().is_some_and(|it| it.item_level.is_some()));
        // An item with rolls is told by them: its level is a look at the seller's item away.
        let matches = shown && view.alike.iter().any(Option::is_some);
        let levels = levels && !matches;
        let actions = 56.;
        let head = div()
            .flex()
            .items_center()
            .gap_2()
            .px_1()
            .pb_1()
            .text_xs()
            .border_b_1()
            .border_color(rgba(BORDER))
            .child(div().w(px(118.)).flex_shrink_0().child(header("sort-price", "Price", SortKey::Price)))
            .child(div().flex_1().min_w(px(0.)).child(header("sort-seller", "Seller", SortKey::Seller)))
            .when(levels, |d| d.child(div().w(px(28.)).flex_shrink_0().child(header("sort-level", "iLvl", SortKey::Level))))
            .when(matches, |d| d.child(div().w(px(48.)).flex_shrink_0().whitespace_nowrap().child(header("sort-match", "Match", SortKey::Match))))
            .child(div().w(px(34.)).flex_shrink_0().child(header("sort-age", "Listed", SortKey::Age)))
            .child(div().w(px(actions)).flex_shrink_0());

        let rows = self.sorted_listings(view).into_iter().map(|i| {
            let l = &view.check.listings[i];
            let ex = view.exalted.get(i).copied().flatten().filter(|_| l.currency != "exalted");
            let whisper = l.whisper.clone();
            let send = l.whisper.clone();
            let note = self.row_note.filter(|(row, _, _)| *row == i);
            div()
                .id(("listing", i))
                // While the mouse is on the row, the seller's item shows beside it; a click keeps it.
                .when(l.item.is_some() && shown, |d| {
                    d.on_hover(cx.listener(move |p, on: &bool, window, cx| p.look_at(Look::Listing(i), *on, window, cx)))
                        .cursor_pointer()
                        .on_click(cx.listener(move |p, _, window, cx| p.keep_open(i, window, cx)))
                })
                .when(self.opened.is_some_and(|o| o.listing == i), |d| d.bg(rgba(if self.opened.is_some_and(|o| o.kept) { 0x7aa2ff26 } else { SURFACE })))
                .flex()
                .items_center()
                .gap_2()
                .px_1()
                .py_0p5()
                .rounded_md()
                .hover(|s| s.bg(rgba(SURFACE)))
                .child(
                    div()
                        .w(px(118.))
                        .flex_shrink_0()
                        .flex()
                        .items_baseline()
                        .gap_1()
                        .child(div().font_weight(FontWeight::MEDIUM).child(format!("{} {}", format_amount(l.amount), l.currency)))
                        .when_some(ex, |d, ex| d.child(div().text_xs().text_color(rgb(MUTED)).child(self.exalted_text(100 + i, ex as f32, "≈", cx)))),
                )
                // Click the seller: copy the trade whisper, ready to paste in game chat.
                .child(
                    div()
                        .id(("seller", i))
                        .flex_1()
                        .min_w(px(0.))
                        .text_xs()
                        .truncate()
                        .when(whisper.is_some(), |d| d.cursor_pointer().hover(|s| s.text_color(rgb(ACCENT))))
                        .text_color(match note {
                            Some((_, _, true)) => rgb(UP),
                            Some((_, _, false)) => rgb(DOWN),
                            None => rgb(TEXT),
                        })
                        .child(note.map_or_else(|| l.seller.clone(), |(_, text, _)| text.to_owned()))
                        .on_click(cx.listener(move |p, _, _, cx| {
                            if let Some(w) = &whisper {
                                cx.write_to_clipboard(gpui::ClipboardItem::new_string(w.clone()));
                                p.row_note = Some((i, "Whisper copied", true));
                                cx.notify();
                            }
                        })),
                )
                .when(levels, |d| {
                    let level = l.item.as_ref().and_then(|it| it.item_level).map(|v| v.to_string()).unwrap_or_default();
                    d.child(div().w(px(28.)).flex_shrink_0().text_xs().text_color(rgb(MUTED)).child(level))
                })
                .when(matches, |d| {
                    let alike = view.alike.get(i).copied().flatten();
                    // Close enough for its price to say something of this one's.
                    let color = if alike >= Some(70) { UP } else { MUTED };
                    d.child(div().w(px(48.)).flex_shrink_0().text_xs().text_color(rgb(color)).child(alike.map(|a| format!("{a}%")).unwrap_or_default()))
                })
                .child(div().w(px(34.)).flex_shrink_0().text_xs().text_color(rgb(MUTED)).child(format_age(l.indexed_at())))
                .child(
                    div()
                        .w(px(actions))
                        .flex_shrink_0()
                        .flex()
                        .justify_end()
                        .gap_1()
                        // One click → one chat message (the whisper), like the hideout key.
                        // Message icon: sends the listing's "Hi, I would like to buy your …"
                        // whisper to the seller. Instant Buyout listings come without a whisper
                        // (they're bought on the trade site), so those rows show no icon.
                        .child(match send {
                            Some(w) => div()
                                .id(("send", i))
                                .size(px(20.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded_sm()
                                .cursor_pointer()
                                .hover(|s| s.bg(rgba(0xffffff14)))
                                .child(message_icon(true))
                                .on_click(cx.listener(move |p, _, _, cx| {
                                    cx.stop_propagation();
                                    p.send_whisper(i, w.clone(), cx);
                                })),
                            None => div().id(("send", i)).size(px(20.)),
                        })
                        // This seller's listings on the trade website (Travel to Hideout is there).
                        .child(
                            div()
                                .id(("site", i))
                                .px_1()
                                .rounded_sm()
                                .text_xs()
                                .text_color(rgb(ACCENT))
                                .cursor_pointer()
                                .hover(|s| s.bg(rgba(0xffffff14)))
                                .child("↗")
                                // The link is built when asked for, not for every row of every frame.
                                .on_click(cx.listener(move |p, _, _, cx| {
                                    cx.stop_propagation();
                                    if let Load::Ready(view) = &p.trade
                                        && let Some(l) = view.check.listings.get(i)
                                    {
                                        cx.open_url(&view.check.seller_url(&l.seller));
                                    }
                                })),
                        ),
                )
        });

        let remaining = view.check.next_page().len();
        let loading = self.more_task.is_some();
        div()
            .flex()
            .flex_col()
            .child(head)
            // The list scrolls on its own (about 7 rows) under the fixed header row; a wheel
            // over it never scrolls the whole popup, and a thin bar shows where you are.
            .child(
                div()
                    .relative()
                    .on_scroll(|_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .id("listings")
                            .max_h(px(LIST_MAX_H + self.extra.1))
                            .pr_2()
                            .overflow_y_scroll()
                            .track_scroll(&self.list_scroll)
                            .child(div().flex().flex_col().children(rows)),
                    )
                    .child(scrollbar(self.list_scroll.clone())),
            )
            .when(remaining > 0, |d| {
                d.child(
                    div()
                        .id("load-more")
                        .mt_1()
                        .py_1()
                        .rounded_md()
                        .flex()
                        .justify_center()
                        .text_xs()
                        .bg(rgba(SURFACE))
                        .text_color(if loading { rgb(MUTED) } else { rgb(TEXT) })
                        .when(!loading, |d| d.cursor_pointer().hover(|s| s.bg(rgba(0xffffff14))))
                        .child(if loading {
                            "Loading…".to_owned()
                        } else {
                            format!("Load {remaining} more ({} of {} shown)", view.check.listings.len(), view.check.hashes.len())
                        })
                        .on_click(cx.listener(|p, _, _, cx| {
                            p.load_more(cx);
                            cx.notify();
                        })),
                )
            })
    }
}

const BG: u32 = 0x111318f2;
const SURFACE: u32 = 0xffffff0a;
const BORDER: u32 = 0xffffff1f;
const MUTED: u32 = 0x8b90a0;
const TEXT: u32 = 0xe8eaf0;
const ACCENT: u32 = 0x7aa2ff;
const UP: u32 = 0x5fd39a;
const DOWN: u32 = 0xff7a7a;
const IMPLICIT: u32 = 0x8888ff;

fn rarity_color(r: Option<Rarity>) -> Hsla {
    rgb(match r {
        Some(Rarity::Magic) => 0x8888ff,
        Some(Rarity::Rare) => 0xffff77,
        Some(Rarity::Unique) => 0xaf6025,
        Some(Rarity::Currency) => 0xaa9e82,
        Some(Rarity::Gem) => 0x1ba29b,
        _ => TEXT,
    })
    .into()
}

/// T1 gold, T2 purple, T3 blue, lower tiers grey (the same palette as the value tiers).
fn mod_tier_color(tier: u8) -> u32 {
    match tier {
        1 => Tier::Top.color(),
        2 => Tier::High.color(),
        3 => Tier::Mid.color(),
        _ => Tier::Junk.color(),
    }
}

/// What the things in an item cost together (`≥` while one of them has no price).
fn total_text(parts: &[Part]) -> Option<gpui::Div> {
    let (ex, all) = worth::total(parts)?;
    Some(div().ml_1().font_weight(FontWeight::SEMIBOLD).child(format!("{} {}", if all { "≈" } else { "≥" }, format_exalted(ex))))
}

/// The things in an item by name, each with its price when there are several.
fn parts_text(parts: &[Part]) -> Option<gpui::Div> {
    let one = |p: &Part| {
        let name = if p.count > 1 { format!("{} × {}", p.count, p.name) } else { p.name.clone() };
        match p.ex.filter(|_| p.count > 1 || parts.len() > 1) {
            Some(ex) => format!("{name} {}{}", format_exalted(ex), if p.count > 1 { " each" } else { "" }),
            None => name,
        }
    };
    (!parts.is_empty()).then(|| div().w_full().text_center().text_color(rgb(MUTED)).child(parts.iter().map(one).collect::<Vec<_>>().join(" · ")))
}

/// The lines of a seller's item, by their element id.
const SELLER_LINE: &str = "seller-text";

/// A part of a total, in the total's own unit: `+90`, `+12%`.
fn plus(part: f64, total: &sigil_item::Mod) -> String {
    format!("+{}{}", format_amount(part), if total.text.contains('%') { "%" } else { "" })
}

/// What the player's item has of a line of the seller's, in brackets: green where the own one
/// is better, red where it is worse.
fn beside(ours: &crate::compare::Ours) -> (String, u32) {
    let color = match ours.better {
        Some(std::cmp::Ordering::Greater) => UP,
        Some(std::cmp::Ordering::Less) => DOWN,
        _ => MUTED,
    };
    (format!("({})", ours.value.as_deref().unwrap_or("none")), color)
}

/// The box the tiers of a modifier show in.
fn floating_box() -> gpui::Div {
    div()
        .w(px(250.))
        .flex()
        .flex_col()
        .p_2()
        .rounded_lg()
        .text_xs()
        .bg(rgb(0x15171e))
        .border_1()
        .border_color(rgba(0xffffff33))
        .shadow_lg()
}

/// Every band the modifiers come in, best first: its tier, what it rolls and the item level it
/// needs, the item's own lit. When all of them do not fit the window's height (`room`), those
/// around the item's own.
fn bands_box(item: &Item, ladders: &[&crate::upgrade::Ladder], room: f32) -> Option<gpui::Div> {
    if ladders.is_empty() {
        return None;
    }
    // A line of text is 19 px; a modifier takes one for its side, one or two for its words.
    let near = bands_that_fit(&ladders.iter().map(|l| (l.bands.iter().find(|b| b.here).map_or(0, |b| b.tier), l.bands.len())).collect::<Vec<_>>(), room);
    let level = item.item_level.unwrap_or(u32::MAX);
    let mut list = floating_box();
    for (n, ladder) in ladders.iter().enumerate() {
        let side = if ladder.affix == Affix::Prefix { "Prefix" } else { "Suffix" };
        let lines = item.mods.iter().filter(|o| o.of_block(ladder.block)).map(|o| {
            let (text, marks) = rolled(&o.display);
            div().text_color(rgb(IMPLICIT)).child(StyledText::new(text).with_highlights(marks))
        });
        let at = ladder.bands.iter().find(|b| b.here).map_or(0, |b| b.tier);
        let rows = ladder.bands.iter().filter(move |b| b.tier.abs_diff(at) <= near).map(|b| {
            let color = mod_tier_color(b.tier);
            div()
                .flex()
                .items_center()
                .gap_2()
                .px_1()
                .rounded_sm()
                .when(b.here, |d| d.bg(rgba(0xffffff1f)))
                // Out of this item's reach.
                .when(!b.here && u32::from(b.level) > level, |d| d.opacity(0.45))
                .child(div().w(px(24.)).flex_shrink_0().font_weight(FontWeight::SEMIBOLD).text_color(rgb(color)).child(format!("T{}", b.tier)))
                .child(div().flex_1().min_w(px(0.)).text_color(rgb(TEXT)).child(b.rolls.clone()))
                .child(div().flex_shrink_0().text_color(rgb(if b.here { TEXT } else { MUTED })).child(b.level.to_string()))
        });
        list = list
            .when(n > 0, |d| d.child(div().my_1p5().h(px(1.)).w_full().bg(rgba(BORDER))))
            .child(div().px_1().flex().justify_between().text_color(rgb(MUTED)).child(side).child("Item Level"))
            .child(div().px_1().pb_1().flex().flex_col().children(lines))
            .children(rows);
    }
    Some(list)
}

/// How many tiers above and below an item's own can be listed for each of its modifiers
/// (`(tier, tiers there are)`) in a box no higher than `room`.
fn bands_that_fit(ladders: &[(u8, usize)], room: f32) -> u8 {
    const LINE: f32 = 19.;
    let height = |near: u8| -> f32 {
        let rows = |(at, len): &(u8, usize)| (at.saturating_add(near) as usize).min(*len) + 1 - at.saturating_sub(near).max(1) as usize;
        26. + ladders.iter().map(|l| rows(l) as f32 * LINE + 3. * LINE + 17.).sum::<f32>()
    };
    let most = ladders.iter().map(|l| l.1).max().unwrap_or(0).min(usize::from(u8::MAX)) as u8;
    (0..=most).rev().find(|near| height(*near) <= room).unwrap_or(0)
}

/// `+26(25-27) to Intelligence` as it is shown over the tiers: `+26 (25–27) to Intelligence`,
/// the roll in green and its range dim.
fn rolled(display: &str) -> (String, Vec<(std::ops::Range<usize>, HighlightStyle)>) {
    let color = |c: u32| HighlightStyle { color: Some(rgb(c).into()), ..HighlightStyle::default() };
    let (mut out, mut marks, mut rest) = (String::new(), Vec::new(), display);
    while let Some((before, (range, after))) = rest.split_once('(').and_then(|(b, a)| Some((b, a.split_once(')')?))) {
        out.push_str(before);
        let number = |c: char| c.is_ascii_digit() || matches!(c, '.' | ',' | '-' | '+');
        if range.chars().all(number) && before.ends_with(|c: char| c.is_ascii_digit()) {
            let start = out.trim_end_matches(number).len();
            marks.push((start..out.len(), color(UP)));
            out.push(' ');
            let start = out.len();
            // The dash between the two, not the sign of the first.
            let dash = range.char_indices().skip(1).find(|(_, c)| *c == '-').map(|(i, _)| i);
            let range = dash.map_or_else(|| range.to_owned(), |i| format!("{}–{}", &range[..i], &range[i + 1..]));
            out.push_str(&format!("({range})"));
            marks.push((start..out.len(), color(MUTED)));
        } else {
            out.push_str(&format!("({range})"));
        }
        rest = after;
    }
    out.push_str(rest);
    (out, marks)
}

/// The same amount in full, thousands set apart by dots: `8.778 ex`. Under a thousand it is
/// the short form.
pub fn format_exalted_full(ex: f32) -> String {
    if ex < 999.5 {
        return format_exalted(ex);
    }
    let digits = format!("{:.0}", ex);
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push('.');
        }
        out.push(c);
    }
    format!("{out} ex")
}

/// An amount in exalted, short: thousands as `8.8k`, `29k`, millions as `1.2m`.
pub fn format_exalted(ex: f32) -> String {
    let short = |v: f32, unit: &str| {
        // One decimal under ten of the unit, none above; never rounded up into the next unit.
        let text = if v < 9.95 { format!("{v:.1}") } else { format!("{v:.0}") };
        format!("{}{unit} ex", text.trim_end_matches(".0"))
    };
    match ex {
        v if v >= 999_500.0 => short(v / 1_000_000.0, "m"),
        v if v >= 999.5 => short(v / 1000.0, "k"),
        v if v >= 100.0 => format!("{v:.0} ex"),
        v if v >= 1.0 => format!("{v:.1} ex"),
        v => format!("{v:.2} ex"),
    }
}

fn format_amount(v: f64) -> String {
    if v.fract() == 0.0 { format!("{v:.0}") } else { format!("{v:.2}").trim_end_matches('0').to_owned() }
}

impl Render for Panel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.hwnd.is_none() {
            self.hwnd = crate::hwnd(window);
            self.sync_visibility(cx);
        }
        // Opened before the trade site's list was here.
        if self.adding {
            self.list_bonuses();
        }
        // Measure the content's natural height and fit the window to it (up to 80% of the
        // game's height; past that the content scrolls), then place it beside the tooltip.
        let applied = self.applied.clone();
        let anchor = self.anchor;
        let max_h = anchor.map_or(720., |a| a.max_height()).max(PANEL_MIN_H);
        let card = has_card(&self.item);
        let width = window_width(&self.item) + self.extra.0 + if card { self.card_extra } else { 0. };
        let user_placed = self.user_placed.clone();
        let measure = canvas(
            move |bounds, window, _| {
                let wanted = f32::from(bounds.size.height).clamp(PANEL_MIN_H, max_h).ceil();
                if applied.get().is_none_or(|(w, h)| (h - wanted).abs() > 1. || (w - width).abs() > 1.) {
                    applied.set(Some((width, wanted)));
                    window.on_next_frame(move |window, cx| {
                        // Beside the tooltip, until the player moves or resizes the popup.
                        if let (Some(a), Some(hwnd), false) = (anchor, crate::hwnd(window), user_placed.get()) {
                            let (x, y) = a.origin(width, wanted);
                            // Right after this, as `resize` does it: Windows tells GPUI of the
                            // move at once, and GPUI cannot take that in while it is at work.
                            cx.spawn(async move |_| sigil_overlay_win::move_window(hwnd, x, y)).detach();
                        }
                        window.resize(size(px(width), px(wanted)));
                    });
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full();

        let evaluate = div()
            .w(px(PANEL_W + self.extra.0))
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap_2()
            .p_2p5()
            .bg(rgba(BG))
            .border(px(BORDER_W))
            .border_color(self.border())
            .when(card, |d| d.rounded_r_xl())
            .when(!card, |d| d.rounded_xl())
            .child(self.render_header(cx))
            .when(self.item.is_quest(), |d| {
                d.child(
                    div()
                        .text_sm()
                        .text_color(rgb(MUTED))
                        .child("Quest item: it can't be traded or sold, so it has no price."),
                )
            })
            .when(!matches!(self.price, Load::Skipped), |d| d.child(self.render_price(cx)))
            .when_some(self.history.as_ref(), |d, h| d.child(render_chart(h)))
            .when(self.wants_trade() && !(self.item.mods.is_empty() && self.props.is_empty()), |d| d.child(self.render_mods(cx)))
            .when(self.wants_trade(), |d| d.child(self.render_controls(cx)).child(self.render_trade(cx)))
            .when_some(self.upgrade.as_ref().filter(|_| !card), |d, plan| d.child(self.render_upgrade(plan, true, true, cx)))
            .child(self.render_report(cx));

        // One window, two touching columns: the pinned item card (the game hides its own
        // tooltip once the mouse leaves the item) and the Evaluate column. They open, move
        // and close together. The row's natural height is what `measure` sees.
        // Under the item card: the Upgrade row and what it unfolds, where there is room for a long list.
        let unfolded = self.upgrade.as_ref().filter(|_| card).map(|plan| {
            // It hangs from under the card: no gap and no line between them. Folded, it is a
            // small tab; open, it is as wide as the card.
            let open = self.upgrade_open && plan.closed.is_none();
            div()
                .when(open, |d| d.w_full().rounded_bl_xl())
                .when(!open, |d| d.w(gpui::relative(0.7)).mx_auto().rounded_b_xl())
                .p_1p5()
                .bg(rgba(0x0b0c10f5))
                .border(px(BORDER_W))
                .border_t_0()
                .border_color(rgba(BORDER))
                .child(self.render_upgrade(plan, true, false, cx))
                // The list scrolls on its own, with a thin bar, so the popup stays on screen.
                .when(self.upgrade_open && plan.closed.is_none(), |d| {
                    d.child(
                        div()
                            .relative()
                            .mt_1()
                            .on_scroll(|_, _, cx| cx.stop_propagation())
                            .child(
                                div()
                                    .id("upgrade-list")
                                    .max_h(px(UPGRADE_MAX_H + self.extra.1))
                                    .pr_2()
                                    .overflow_y_scroll()
                                    .track_scroll(&self.upgrade_scroll)
                                    .child(self.render_upgrade(plan, false, true, cx)),
                            )
                            .child(scrollbar(self.upgrade_scroll.clone())),
                    )
                })
        });
        let row = div()
            .relative()
            .flex_shrink_0()
            .w_full()
            .flex()
            // Each column keeps its own height: the card ends where its text ends.
            .items_start()
            .child(measure)
            .when(card, |d| d.child(div().w(px(CARD_W + self.card_extra)).flex_shrink_0().flex().flex_col().child(self.render_card(&self.item, None, cx)).children(unfolded)))
            .child(evaluate);

        div()
            // Every picture under here is decoded into the popup's own cache.
            .image_cache(self.pictures.clone())
            .size_full()
            .rounded_xl()
            .overflow_hidden()
            .when(cfg!(target_os = "linux"), |s| s.font_family(crate::ui_font()))
            .text_sm()
            .text_color(rgb(TEXT))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|p, event: &KeyDownEvent, _, cx| p.on_key(event, cx)))
            .child(div().id("scroll").size_full().overflow_y_scroll().child(row))
            // Resize from the right edge, the bottom edge or the bottom-right corner.
            .child(self.resize_zone("resize-right", true, false, cx))
            .child(self.resize_zone("resize-bottom", false, true, cx))
            .child(self.resize_zone("resize-corner", true, true, cx))
            .when(card, |d| d.child(self.card_zone(cx)))
            .when(card, |d| d.children(self.render_look(window, cx)))
    }
}

impl Panel {
    /// Value-tier colour from the exchange price or the trade estimate, neutral otherwise.
    fn border(&self) -> Hsla {
        if let Load::Ready(Some(p)) = &self.price {
            return rgb(p.tier().color()).into();
        }
        if let Load::Ready(TradeView { estimate: Some(e), divine: Some(d), .. }) = &self.trade {
            return rgb(Tier::of(e.value as f32, (e.value / d) as f32).color()).into();
        }
        rgba(BORDER).into()
    }

    /// Item name block in the game's style: rarity-coloured, centred, on a tinted band.
    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let item = &self.item;
        let color = rarity_color(item.rarity);
        let mut facts: Vec<String> = Vec::new();
        // The card beside the popup already shows the level, quality and sockets.
        let carded = has_card(item);
        if let Some(l) = item.item_level.filter(|_| !carded) {
            facts.push(format!("Item Level {l}"));
        }
        if let Some(q) = item.quality.filter(|q| *q > 0 && !carded) {
            facts.push(format!("Quality +{q}%"));
        }
        if item.sockets > 0 && !carded {
            facts.push(format!("{} socket{}", item.sockets, if item.sockets == 1 { "" } else { "s" }));
        }
        if let Some(n) = item.stack_size.filter(|n| *n > 1) {
            facts.push(format!("Stack {n}"));
        }
        facts.push(self.league.clone());

        let name_line = |text: String| {
            div().w_full().flex().justify_center().text_color(color).font_weight(FontWeight::SEMIBOLD).child(text)
        };
        div()
            .relative()
            .flex()
            .flex_col()
            .items_center()
            .gap_0p5()
            .px_8()
            .py_1p5()
            .rounded_lg()
            .bg(color.opacity(0.08))
            .border_b_1()
            .border_color(color.opacity(0.45))
            // Drag the header to move the popup.
            .cursor_move()
            .on_mouse_down(MouseButton::Left, {
                let user_placed = self.user_placed.clone();
                move |_, window, cx| {
                    if let Some(h) = crate::hwnd(window) {
                        user_placed.set(true);
                        drag_popup(h, cx);
                    }
                }
            })
            // With the item card beside it, the card already shows the name and base.
            .when(!has_card(item), |d| {
                d.when_some(item.name.clone(), |d, n| d.child(name_line(n).text_base())).child(name_line(item.base.clone()))
            })
            .child(div().text_xs().text_color(rgb(MUTED)).child(facts.join(" · ")))
            .when(item.unidentified, |d| d.child(div().text_xs().text_color(rgb(DOWN)).child("Unidentified")))
            .when_some(item.dps().filter(|d| d.total() > 0.), |d, dps| {
                let stat = |label: &'static str, v: f64, c: u32| {
                    div()
                        .flex()
                        .gap_1()
                        .child(div().text_color(rgb(MUTED)).child(label))
                        .child(div().text_color(rgb(c)).font_weight(FontWeight::MEDIUM).child(format!("{v:.1}")))
                };
                d.child(
                    div()
                        .mt_1()
                        .flex()
                        .gap_3()
                        .text_xs()
                        .child(stat("pDPS", dps.physical, TEXT))
                        .when(dps.elemental > 0., |d| d.child(stat("eDPS", dps.elemental, 0x7aa2ff)))
                        .when(dps.chaos > 0., |d| d.child(stat("Chaos", dps.chaos, 0xd06cff)))
                        .child(stat("DPS", dps.total(), Tier::Top.color())),
                )
            })
            .child(
                div()
                    .absolute()
                    .top_1()
                    .right_1()
                    .flex()
                    .items_center()
                    .gap_0p5()
                    // Pin: keep the popup on screen when the game is in the background.
                    .child(
                        div()
                            .id("pin")
                            .size(px(22.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded_md()
                            .cursor_pointer()
                            .when(self.pinned, |d| d.bg(rgb(ACCENT).opacity(0.22)))
                            .hover(|s| s.bg(rgba(0xffffff14)))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .child(pin_icon(self.pinned))
                            .on_click(cx.listener(|p, _, _, cx| {
                                p.pinned = !p.pinned;
                                p.sync_visibility(cx);
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .id("close")
                            .px_2()
                            .rounded_md()
                            .text_color(rgb(MUTED))
                            .hover(|s| s.bg(rgba(0xffffff14)).text_color(rgb(TEXT)))
                            .cursor_pointer()
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .child("✕")
                            .on_click(cx.listener(|_, _, window, cx| {
                                release_escape(cx);
                                window.remove_window();
                            })),
                    ),
            )
    }

    /// One circle per socket: the socketed item's icon when known, a generic rune glyph for
    /// a filled socket of unknown content, a dim outline for an empty one.
    fn render_sockets(&self) -> impl IntoElement {
        let filled = &self.socketed;
        let slot = |i: usize| {
            let base = div().size(px(20.)).flex_shrink_0().rounded_full().flex().items_center().justify_center();
            match (filled.get(i), self.socket_icons.get(i).cloned().flatten()) {
                (Some(_), Some(icon)) => base.bg(rgba(0x00000060)).border_1().border_color(rgb(0x8a7a52)).child(
                    gpui::img(icon).size(px(18.)).rounded_full(),
                ),
                (Some(_), None) => base
                    .bg(rgb(0x2a2418))
                    .border_1()
                    .border_color(rgb(0x8a7a52))
                    .child(div().size(px(7.)).rounded_sm().bg(rgb(0xc8a860))),
                (None, _) => base.border_1().border_color(rgba(0xffffff26)),
            }
        };
        div()
            .w_full()
            .flex()
            .justify_center()
            .items_center()
            .gap_1()
            .py_0p5()
            .child(div().text_color(rgb(MUTED)).mr_1().child("Sockets:"))
            .children((0..self.item.sockets as usize).map(slot))
            .children(total_text(&self.runes))
    }

    /// The emotions of an amulet's anoint, and what they cost together.
    fn render_anoint(&self) -> impl IntoElement {
        let icons = self.anoint.iter().flat_map(|p| std::iter::repeat_n(p.icon.clone(), p.count)).flatten();
        div()
            .w_full()
            .flex()
            .justify_center()
            .items_center()
            .gap_1()
            .py_0p5()
            .child(div().text_color(rgb(MUTED)).mr_1().child("Anoint:"))
            .children(icons.map(|file| gpui::img(file).size(px(20.)).object_fit(gpui::ObjectFit::Contain)))
            .children(total_text(&self.anoint))
    }

    /// Runes worth more than the cheapest item like this one, once they are out of it.
    fn render_takeout(&self) -> Option<impl IntoElement> {
        let Load::Ready(view) = &self.trade else { return None };
        let left = worth::total(&self.runes)?.0 - self.extraction?;
        let cheapest = view.exalted.iter().flatten().copied().fold(f64::INFINITY, f64::min);
        (f64::from(left) > cheapest && cheapest > 0.).then(|| {
            div().w_full().text_center().text_color(rgb(UP)).child(format!(
                "Taken apart: {} after an Orb of Extraction. The item and socket-bound runes are lost.",
                format_exalted(left)
            ))
        })
    }

    /// A copy of the game's tooltip from the advanced copy: the player's own item (its mods are
    /// the rows of the popup), or a seller's, with every mod, Prefix/Suffix in the margin and
    /// its tier at the end.
    fn render_card(&self, item: &Item, seller: Option<&Listing>, cx: &mut Context<Self>) -> gpui::Div {
        let own = seller.is_none();
        let color = rarity_color(item.rarity);
        let separator = || div().my_1p5().h(px(1.)).w_full().bg(color.opacity(0.35));
        let centered = |text: String| div().w_full().flex().justify_center().child(text);

        // A seller's item is told by what the player's own has of the same.
        let known = !own && !item.unidentified && !self.item.unidentified;
        let compared = known.then(|| crate::compare::compare(&self.item, item));
        let property = |line: &String| {
            let ours = Some(line).filter(|l| known && !["Item Level", "Requires", "Sockets"].iter().any(|k| l.starts_with(k))).and_then(|l| crate::compare::property(&self.item, l));
            let (key, value) = line.split_once(": ").unwrap_or((line.as_str(), ""));
            let augmented = value.contains("(augmented)");
            let value = value.replace(" (augmented)", "");
            div()
                .w_full()
                .flex()
                .justify_center()
                .gap_1()
                .child(div().text_color(rgb(MUTED)).child(format!("{key}:")))
                .child(div().text_color(if augmented { rgb(IMPLICIT) } else { rgb(TEXT) }).child(value))
                .when_some(ours.map(|o| beside(&o)), |d, (words, color)| d.child(div().text_color(rgb(color)).child(words)))
        };
        let (requirements, properties): (Vec<&String>, Vec<&String>) = item
            .properties
            .iter()
            .filter(|l| !l.starts_with("Item Level") && !l.starts_with("Sockets"))
            .partition(|l| l.starts_with("Requires"));

        let mut card = div()
            .w_full()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .p_2p5()
            .text_xs()
            .bg(rgba(0x0b0c10f5))
            .border(px(BORDER_W))
            .border_color(color.opacity(0.55))
            // Square below when the Upgrade box hangs from it.
            .when(own, |d| d.border_r_0().rounded_tl_xl().when(self.upgrade.is_none(), |d| d.rounded_bl_xl()))
            // Beside the list, over whatever is there.
            .when(!own, |d| d.bg(rgb(0x0b0c10)).rounded_xl().shadow_lg())
            // Drag the card to move the popup too.
            .on_mouse_down(MouseButton::Left, {
                let user_placed = self.user_placed.clone();
                move |_, window, cx| {
                    if let Some(h) = crate::hwnd(window) {
                        user_placed.set(true);
                        drag_popup(h, cx);
                    }
                }
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .py_1p5()
                    .rounded_md()
                    .bg(color.opacity(0.1))
                    .text_color(color)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_sm()
                    .when_some(item.name.clone(), |d, n| d.child(centered(n)))
                    .child(centered(item.base.clone())),
            )
            .when(own, |d| d.child(div().mt_1().w_full().flex().justify_center().text_color(rgb(MUTED)).child(item.class.clone())))
            .when_some(seller, |d, l| {
                d.child(div().mt_1().w_full().flex().justify_center().text_color(rgb(ACCENT)).child(format!("{} {} · {}", format_amount(l.amount), l.currency, l.seller)))
            })
            .when(known, |d| d.child(div().w_full().flex().justify_center().text_color(rgb(MUTED)).child("In brackets: your item")))
            // The item's picture at its inventory size (30 px a cell), whole, never cropped.
            .when_some(self.picture.clone().filter(|_| own), |d, (file, w, h)| {
                d.child(
                    div().w_full().flex().justify_center().pt_2().child(
                        gpui::img(file)
                            .w(px(f32::from(w) * PICTURE_CELL))
                            .h(px(f32::from(h) * PICTURE_CELL))
                            .object_fit(gpui::ObjectFit::Contain),
                    ),
                )
            });

        if !properties.is_empty() {
            card = card.child(separator()).children(properties.into_iter().map(property));
        }
        if !requirements.is_empty() || item.item_level.is_some() || item.sockets > 0 {
            card = card
                .child(separator())
                .when_some(item.item_level, |d, l| d.child(property(&format!("Item Level: {l}"))))
                .children(requirements.into_iter().map(property))
                .when(item.sockets > 0 && own, |d| d.child(self.render_sockets()).children(parts_text(&self.runes)).children(self.render_takeout()))
                .when(own && !self.anoint.is_empty(), |d| d.child(self.render_anoint()).children(parts_text(&self.anoint)))
                .when(item.sockets > 0 && !own, |d| d.child(property(&format!("Sockets: {}", item.sockets))));
        }

        let mut mod_line = |i: usize, m: &sigil_item::Mod, text_color: u32| {
            let margin = match m.affix {
                Some(Affix::Prefix) => "Prefix",
                Some(Affix::Suffix) => "Suffix",
                None => "",
            };
            div()
                .id(("seller-mod", i))
                .when(m.block > 0, |d| {
                    d.rounded_sm()
                        .hover(|s| s.bg(rgba(0xffffff14)))
                        .on_hover(cx.listener(move |p, on: &bool, window, cx| p.look_at(Look::SellerMod(i), *on, window, cx)))
                })
                .w_full()
                .flex()
                .items_start()
                .gap_1p5()
                .py_0p5()
                .child(div().w(px(34.)).flex_shrink_0().text_color(rgb(MUTED)).opacity(0.8).child(margin))
                .child(div().flex_1().min_w(px(0.)).text_color(rgb(text_color)).child(self.explained_with((SELLER_LINE, i), &m.display, compared.as_ref().and_then(|c| c.beside.get(i)?.as_ref()).map(beside), cx)))
                .child(div().w(px(22.)).flex_shrink_0().flex().justify_end().when_some(m.tier, |d, t| {
                    d.child(
                        div()
                            .px_0p5()
                            .rounded_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(mod_tier_color(t)))
                            .bg(rgb(mod_tier_color(t)).opacity(0.14))
                            .child(format!("T{t}")),
                    )
                }))
        };
        let groups: [(&[ModKind], u32); 3] = [
            (&[ModKind::Enchant, ModKind::Rune], 0xb4b4ff),
            (&[ModKind::Implicit], IMPLICIT),
            (&[ModKind::Explicit, ModKind::Fractured, ModKind::Desecrated, ModKind::Crafted], IMPLICIT),
        ];
        for (kinds, text_color) in groups {
            let mods: Vec<(usize, &sigil_item::Mod)> = item.mods.iter().enumerate().filter(|(_, m)| kinds.contains(&m.kind)).collect();
            // The player's own mods are the rows of the popup: the card lists only a seller's.
            if !mods.is_empty() && !own {
                card = card.child(separator()).children(mods.into_iter().map(|(i, m)| {
                    let c = match m.kind {
                        ModKind::Fractured => 0xa29162,
                        ModKind::Desecrated => 0xb4524b,
                        _ => text_color,
                    };
                    mod_line(i, m, c)
                }));
            }
        }
        if let Some(c) = compared.as_ref().filter(|c| !c.only_ours.is_empty()) {
            card = card.child(separator()).child(div().text_color(rgb(MUTED)).child("Only on yours")).children(c.only_ours.iter().map(|m| {
                div()
                    .w_full()
                    .flex()
                    .gap_1p5()
                    .child(div().flex_1().min_w(px(0.)).text_color(rgb(UP)).child(match m.kind {
                        ModKind::Rune => format!("{} (rune)", m.text),
                        _ => m.text.clone(),
                    }))
                    .when_some(m.tier, |d, t| d.child(div().flex_shrink_0().px_0p5().font_weight(FontWeight::SEMIBOLD).text_color(rgb(mod_tier_color(t))).child(format!("T{t}"))))
            }));
        }
        // As the game has them at the end of its tooltip.
        let states = [
            (item.corrupted && !item.twice_corrupted, "Corrupted", 0xd20000),
            (item.twice_corrupted, "Twice Corrupted", 0xd20000),
            (item.mirrored, "Mirrored", IMPLICIT),
            (item.sanctified, "Sanctified", ACCENT),
            (item.unidentified, "Unidentified", DOWN),
        ];
        if states.iter().any(|(on, ..)| *on) {
            card = card.child(separator());
            for (_, state, color) in states.into_iter().filter(|(on, ..)| *on) {
                card = card.child(centered(state.into()).text_color(rgb(color)));
            }
        }
        card
    }

    fn render_price(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let body = match &self.price {
            Load::Loading => div().text_color(rgb(MUTED)).child("Loading price…"),
            Load::Failed(e) => div().text_color(rgb(DOWN)).child(format!("Price API: {e}")),
            // An item priced by its mods has nothing to say here: the mod list is the answer.
            Load::Skipped | Load::Ready(None) if !(self.item.rarity == Some(Rarity::Unique) || self.item.priced_by_name()) => div(),
            Load::Skipped | Load::Ready(None) if !self.uniques.is_empty() => div()
                .flex()
                .flex_col()
                .text_xs()
                .child(div().pb_0p5().text_color(rgb(MUTED)).child(if self.uniques.len() == 1 { "The one unique with a price on this base" } else { "Unidentified: the uniques with a price on this base" }))
                .children(self.uniques.iter().map(|(name, ex)| {
                    div()
                        .flex()
                        .justify_between()
                        .gap_2()
                        .child(div().text_color(rarity_color(Some(Rarity::Unique))).child(name.clone()))
                        .child(format_exalted(*ex))
                })),
            Load::Skipped | Load::Ready(None) => div().text_xs().text_color(rgb(MUTED)).child(if self.item.rarity == Some(Rarity::Unique) {
                "No cached price for this unique: search live listings below."
            } else {
                "No exchange trades for this item yet."
            }),
            Load::Ready(Some(p)) => {
                let change = p.change * 100.0;
                let age_min = now().saturating_sub(p.as_of) / 60;
                let fresh = p.freshness(now());
                let source = match p.source {
                    sigil_proto::Source::Exchange => "Currency Exchange",
                    sigil_proto::Source::Ninja => "poe.ninja",
                };
                let window = if p.source == sigil_proto::Source::Ninja { "7d" } else { "24h" };
                let qty = self.item.stack_size.unwrap_or(1).max(1) as f32;
                let full = worth::full_stack(&self.item).map(|n| n as f32).filter(|n| *n > qty);
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .flex()
                            .items_baseline()
                            .gap_2()
                            .child(div().text_2xl().font_weight(FontWeight::BOLD).child(self.exalted_text(4, p.exalted, "", cx)))
                            .child(div().text_color(rgb(MUTED)).child(format!("{:.4} div", p.divine)))
                            .child(
                                div()
                                    .text_color(rgb(if change >= 0.0 { UP } else { DOWN }))
                                    .child(format!("{change:+.1}% {window}")),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .text_xs()
                            .text_color(rgb(MUTED))
                            .child(div().size(px(7.)).rounded_full().bg(rgb(fresh.color())))
                            .child(format!("Updated {age_min} min ago · {source}")),
                    )
                    // The volume is Currency Exchange volume; poe.ninja prices have none to show.
                    .child(div().text_xs().text_color(rgb(MUTED)).child(match (p.source, qty > 1.0) {
                        (sigil_proto::Source::Ninja, true) => format!("Stack of {qty}: {}", format_exalted(p.exalted * qty)),
                        (sigil_proto::Source::Ninja, false) => "Priced by poe.ninja".to_owned(),
                        (_, true) => {
                            format!("Stack of {qty}: {} · {} traded in 24 h", format_exalted(p.exalted * qty), p.volume)
                        }
                        (_, false) => format!("{} traded through the Currency Exchange in 24 h", p.volume),
                    }))
                    .when_some(full, |d, n| d.child(div().text_xs().text_color(rgb(MUTED)).child(format!("Full stack of {n}: {}", format_exalted(p.exalted * n)))))
            }
        };
        div().child(body)
    }

    /// Every mod with its tier and a checkbox that makes it a search filter.
    fn render_mods(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut list = div().flex().flex_col().gap_0p5();
        let mut last_block = None;
        let mut hidden = 0;
        for (i, m) in self.search.mods.iter().enumerate() {
            let searchable = self.rows.get(i).is_some_and(|row| row.searchable);
            let checked = self.chosen.get(i).copied().unwrap_or(false);
            // Neither asked for nor rolled on this item: out of sight until asked for.
            if !self.in_sight(i) {
                hidden += 1;
                continue;
            }
            // A thin rule between what the base has and what was rolled, like the game's
            // separators, and before the single mods the totals are made of.
            let block = match m.kind {
                _ if i >= self.folded.mods.len() => 2,
                kind => u8::from(kind.is_explicit() || kind == ModKind::Pseudo),
            };
            if last_block.is_some_and(|last| last != block) {
                list = list.child(div().my_1().h(px(1.)).w_full().bg(rgba(BORDER)));
            }
            last_block = Some(block);
            let text_color = match m.kind {
                _ if !searchable => rgb(MUTED),
                ModKind::Explicit | ModKind::Pseudo | ModKind::Sanctum => rgb(TEXT),
                ModKind::Implicit | ModKind::Rune | ModKind::Enchant | ModKind::Skill => rgb(IMPLICIT),
                ModKind::Fractured => rgb(0xa29162),
                ModKind::Desecrated => rgb(0xb4524b),
                ModKind::Crafted => rgb(0xb4b4ff),
            };
            // A total has the tier of the biggest roll in it, and says what is only socketed.
            let mut tier = m.tier;
            let mut socketed = None;
            if m.kind == ModKind::Pseudo {
                let parts = || self.item.mods.iter().filter_map(|o| Some((o, sigil_trade::part_of(o, m)?)));
                tier = parts().filter(|(o, _)| o.tier.is_some()).max_by(|a, b| a.1.total_cmp(&b.1)).and_then(|(o, _)| o.tier).or(tier);
                let runes: f64 = parts().filter(|(o, _)| o.kind == ModKind::Rune).map(|(_, n)| n).sum();
                socketed = (runes > 0.0).then(|| format!("{} from runes", plus(runes, m).trim_start_matches('+')));
            }
            let badge = match (tier, m.kind) {
                (Some(t), _) => Some((format!("T{t}"), mod_tier_color(t))),
                (None, ModKind::Implicit) => Some(("imp".to_owned(), MUTED)),
                (None, ModKind::Rune) => Some(("rune".to_owned(), MUTED)),
                (None, ModKind::Enchant) => Some(("ench".to_owned(), MUTED)),
                (None, ModKind::Skill) => Some(("skill".to_owned(), MUTED)),
                (None, ModKind::Pseudo) => Some(("sum".to_owned(), MUTED)),
                _ => None,
            };
            let affix = match m.affix {
                Some(Affix::Prefix) => "P",
                Some(Affix::Suffix) => "S",
                None => "",
            };
            list = list.child(
                div()
                    .id(("mod", i))
                    .on_hover(cx.listener(move |p, on: &bool, window, cx| p.look_at(Look::Mod(i), *on, window, cx)))
                    .flex()
                    .items_start()
                    .gap_2()
                    .px_1p5()
                    .py_0p5()
                    .rounded_md()
                    .when(searchable, |d| {
                        d.cursor_pointer().hover(|s| s.bg(rgba(SURFACE))).on_click(cx.listener(move |p, _, _, cx| {
                            if let Some(c) = p.chosen.get_mut(i) {
                                *c = !*c;
                                p.changed();
                                cx.notify();
                            }
                        }))
                    })
                    // Ticked by a click on the row itself: a chosen mod is lit, the others dim.
                    .when(checked, |d| d.bg(rgba(0xffffff0d)))
                    .when(!checked, |d| d.opacity(if searchable { 0.5 } else { 0.3 }))
                    .child(
                        div()
                            .w(px(30.))
                            .flex_shrink_0()
                            .flex()
                            .justify_center()
                            .when_some(badge, |d, (label, color)| {
                                d.child(
                                    div()
                                        .px_1()
                                        .rounded_sm()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(color))
                                        .bg(rgb(color).opacity(0.14))
                                        .child(label),
                                )
                            }),
                    )
                    .child(div().flex_1().min_w(px(0.)).text_color(text_color).child(
                        // On the line of the total where there is room, else under it.
                        div()
                            .flex()
                            .flex_wrap()
                            .items_baseline()
                            .gap_x_2()
                            .child(div().min_w(px(0.)).max_w_full().child(self.explained(("mod-text", i), &m.text, cx)))
                            .when_some(socketed, |d, text| d.child(div().text_xs().text_color(rgb(IMPLICIT)).child(text))),
                    ))
                    .child(div().w(px(10.)).flex_shrink_0().text_xs().text_color(rgb(MUTED)).child(affix))
                    .when(searchable, |d| d.child(self.bound_field(i, false, cx)).child(self.bound_field(i, true, cx)))
                    .when(!searchable, |d| d.child(div().w(px(92.)).flex_shrink_0())),
            );
        }
        let head = div()
            .flex()
            .justify_end()
            .gap_2()
            .pr_1p5()
            .text_xs()
            .text_color(rgb(MUTED))
            .child(div().w(px(42.)).flex().justify_center().child("Min"))
            .child(div().w(px(42.)).flex().justify_center().child("Max"));
        // What the item is compared with: one of two, a click apart.
        let choice = |id: &'static str, on: bool, color: u32, text: String, turn: fn(&mut Panel)| {
            div()
                .id(id)
                .flex()
                .items_start()
                .gap_2()
                .px_1p5()
                .py_0p5()
                .rounded_md()
                .cursor_pointer()
                .hover(|s| s.bg(rgba(SURFACE)))
                .on_click(cx.listener(move |p, _, _, cx| {
                    turn(p);
                    p.changed();
                    cx.notify();
                }))
                .when(on, |d| d.bg(rgba(0xffffff0d)))
                .when(!on, |d| d.opacity(0.5))
                .child(div().w(px(30.)).flex_shrink_0())
                .child(div().flex_1().min_w(px(0.)).text_color(rgb(if on { color } else { MUTED })).child(text))
        };
        let corrupted = self.search.corrupted && sigil_trade::asks_corruption(&self.search);
        let others = self.other_rolls().len();
        let most = sigil_trade::most(others).filter(|_| self.others_fit());
        if last_block.is_some() && (corrupted || self.any_base.is_some() || most.is_some()) {
            list = list.child(div().my_1().h(px(1.)).w_full().bg(rgba(BORDER)));
        }
        // Any ring with these totals is as good as this one.
        if let Some((_, on)) = self.any_base {
            let text = if on { format!("Any {}", one_of(&self.item.class)) } else { format!("{} only", self.search.base) };
            list = list.child(choice("any-base", on, TEXT, text, |p| p.any_base = p.any_base.map(|(kind, on)| (kind, !on))));
        }
        // The closest items have most of its other rolls too.
        if let Some(most) = most {
            let text = format!("At least {most} of its {others} other bonuses");
            list = list.child(choice("closest", self.close, TEXT, text, |p| p.close = !p.close));
            if self.close {
                let names: Vec<String> = self.other_rolls().iter().map(|f| named(&self.search.mods[f.index].template())).collect();
                list = list.child(div().pl(px(44.)).pr_1p5().text_xs().text_color(rgb(MUTED)).child(names.join(", ")));
            }
        }
        // A corrupted item is compared with corrupted ones; unticked, with either kind.
        if corrupted {
            let on = self.match_corrupted;
            let text = if on { "Corrupted" } else { "Corrupted or not" };
            list = list.child(choice("corrupted", on, 0xd20000, text.to_owned(), |p| p.match_corrupted = !p.match_corrupted));
        }
        // The item's own properties: those its price does not hang on, on request.
        hidden += self.props.iter().filter(|(_, on)| !on && !self.show_hidden).count();
        if self.props.iter().any(|(_, on)| *on || self.show_hidden) {
            if last_block.is_some() || corrupted || self.any_base.is_some() || most.is_some() {
                list = list.child(div().my_1().h(px(1.)).w_full().bg(rgba(BORDER)));
            }
            for (i, (p, on)) in self.props.iter().enumerate() {
                let on = *on;
                if !on && !self.show_hidden {
                    continue;
                }
                list = list.child(
                    div()
                        .id(("prop", i))
                        .flex()
                        .items_start()
                        .gap_2()
                        .px_1p5()
                        .py_0p5()
                        .rounded_md()
                        .cursor_pointer()
                        .hover(|s| s.bg(rgba(SURFACE)))
                        .on_click(cx.listener(move |p, _, _, cx| {
                            if let Some((_, on)) = p.props.get_mut(i) {
                                *on = !*on;
                                p.changed();
                                cx.notify();
                            }
                        }))
                        .when(on, |d| d.bg(rgba(0xffffff0d)))
                        .when(!on, |d| d.opacity(0.5))
                        .child(div().w(px(30.)).flex_shrink_0())
                        .child(div().flex_1().min_w(px(0.)).text_color(rgb(TEXT)).child(p.label))
                        .child(
                            div()
                                .w(px(92.))
                                .flex_shrink_0()
                                .flex()
                                .justify_end()
                                .pr_1()
                                .text_xs()
                                .text_color(rgb(TEXT))
                                .child(format!("{} {}", if p.key == "area_level" { "=" } else { "≥" }, format_bound(self.least(p)))),
                        ),
                );
            }
        }
        if hidden > 0 || self.show_hidden {
            let label = if self.show_hidden { "Hide unused filters".to_owned() } else { format!("Show {hidden} more filter{}", if hidden == 1 { "" } else { "s" }) };
            list = list.child(
                div()
                    .id("hidden")
                    .w_full()
                    .flex()
                    .justify_center()
                    .py_0p5()
                    .rounded_md()
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgba(SURFACE)).text_color(rgb(TEXT)))
                    .child(label)
                    .on_click(cx.listener(|p, _, _, cx| {
                        p.show_hidden = !p.show_hidden;
                        cx.notify();
                    })),
            );
        }
        // Over the fields of the mods in sight; a map may have none.
        div()
            .flex()
            .flex_col()
            .gap_0p5()
            .when(last_block.is_some(), |d| d.child(head))
            .child(list)
            .when(self.possible.is_some() && self.services.trade.is_some() && self.wants_trade(), |d| d.child(self.render_extras(cx)))
    }

    /// A dropdown button of the filter row: its choice, lit when it narrows the search.
    fn menu_button(&self, id: &'static str, menu: Menu, label: &'static str, any: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let open = self.menu == Some(menu);
        div()
            .id(id)
            .flex_shrink_0()
            .flex()
            .items_center()
            .px_1p5()
            .py_1()
            .rounded_lg()
            .text_xs()
            .cursor_pointer()
            .bg(rgba(SURFACE))
            .border_1()
            // Lit when it narrows the search; the listing type always holds a choice.
            .border_color(if open || (!any && menu != Menu::Status) { rgb(ACCENT).into() } else { Hsla::from(rgba(BORDER)) })
            .text_color(if any { rgb(MUTED) } else { rgb(TEXT) })
            .hover(|s| s.bg(rgba(0xffffff14)))
            .child(label)
            .on_click(cx.listener(move |p, _, _, cx| {
                p.menu = if p.menu == Some(menu) { None } else { Some(menu) };
                cx.notify();
            }))
    }

    /// The open dropdown's choices for the time or the currency of listings.
    fn render_choice_menu(&self, menu: Menu, cx: &mut Context<Self>) -> impl IntoElement {
        let (labels, current): (Vec<&'static str>, usize) = match menu {
            Menu::Listed => (sigil_trade::LISTED.iter().map(|c| c.1).collect(), self.listed),
            _ => (sigil_trade::PRICED.iter().map(|c| c.1).collect(), self.priced),
        };
        div().flex().flex_col().p_0p5().rounded_lg().bg(rgba(SURFACE)).border_1().border_color(rgba(BORDER)).children(
            labels.into_iter().enumerate().map(|(i, label)| {
                let on = i == current;
                div()
                    .id(("choice", i))
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .text_xs()
                    .cursor_pointer()
                    .text_color(if on { rgb(ACCENT) } else { rgb(TEXT) })
                    .hover(|s| s.bg(rgba(0xffffff14)))
                    .child(label)
                    .on_click(cx.listener(move |p, _, _, cx| {
                        let slot = if menu == Menu::Listed { &mut p.listed } else { &mut p.priced };
                        if *slot != i {
                            *slot = i;
                            p.changed();
                            p.remember(cx);
                        }
                        p.menu = None;
                        cx.notify();
                    }))
            }),
        )
    }

    fn render_status_menu(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .p_0p5()
            .rounded_lg()
            .bg(rgba(SURFACE))
            .border_1()
            .border_color(rgba(BORDER))
            .children(TradeStatus::ALL.map(|status| {
                let on = status == self.status;
                div()
                    .id(status.id())
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .text_xs()
                    .cursor_pointer()
                    .text_color(if on { rgb(ACCENT) } else { rgb(TEXT) })
                    .hover(|s| s.bg(rgba(0xffffff14)))
                    .child(status.label())
                    .on_click(cx.listener(move |p, _, _, cx| {
                        if p.status != status {
                            p.status = status;
                            p.changed();
                            p.remember(cx);
                        }
                        p.menu = None;
                        cx.notify();
                    }))
            }))
    }

    fn render_controls(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let segment = |id: &'static str, mode: Mode| {
            let active = self.mode == mode;
            div()
                .id(id)
                .px_1()
                .py_1()
                .rounded_md()
                .text_xs()
                .cursor_pointer()
                .when(active, |d| d.bg(rgba(0xffffff1a)).text_color(rgb(TEXT)))
                .when(!active, |d| d.text_color(rgb(MUTED)).hover(|s| s.text_color(rgb(TEXT))))
                .child(mode.label())
                .on_click(cx.listener(move |p, _, _, cx| {
                    let (mins, maxs) = prefilled(&p.rows, mode);
                    if p.mode != mode || p.mins != mins {
                        // Every Min is filled again; typed Max values stay.
                        p.mode = mode;
                        p.mins = mins;
                        for (i, max) in maxs.into_iter().enumerate().filter(|(i, _)| p.rows[*i].worse) {
                            p.maxs[i] = max;
                        }
                        p.changed();
                        p.remember(cx);
                        cx.notify();
                    }
                }))
        };
        let busy = matches!(self.trade, Load::Loading);
        let enabled = !busy && self.services.trade.is_some();
        let row = div()
            .flex()
            .items_center()
            .justify_between()
            .gap_1()
            .child(
                div()
                    .flex()
                    .flex_shrink_0()
                    .p_0p5()
                    .rounded_lg()
                    .bg(rgba(SURFACE))
                    .border_1()
                    .border_color(rgba(BORDER))
                    .child(segment("exact", Mode::Exact))
                    .child(segment("minus10", Mode::Minus10))
                    .child(segment("minus50", Mode::Minus50))
                    .child(segment("any", Mode::Any)),
            )
            .child(div().flex_1())
            .child(self.menu_button("listed", Menu::Listed, LISTED_SHORT[self.listed], self.listed == 0, cx))
            .child(self.menu_button("priced", Menu::Priced, PRICED_SHORT[self.priced], self.priced == 0, cx))
            .child(self.menu_button("status", Menu::Status, short_status(self.status), false, cx))
            .child(
                div()
                    .id("search")
                    .flex_shrink_0()
                    .px_2()
                    .py_1p5()
                    .rounded_lg()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .when(enabled, |d| {
                        d.cursor_pointer()
                            .bg(if self.dirty { rgb(ACCENT) } else { rgb(0xe8eaf0) })
                            .text_color(rgb(0x111318))
                            .hover(|s| s.opacity(0.9))
                            .on_click(cx.listener(|p, _, _, cx| {
                                p.search(cx);
                                cx.notify();
                            }))
                    })
                    .when(!enabled, |d| d.bg(rgba(SURFACE)).text_color(rgb(MUTED)))
                    .child(if busy { "Searching…" } else { "Search" }),
            );
        div().flex().flex_col().gap_1().child(row).when_some(self.menu, |d, menu| match menu {
            Menu::Status => d.child(self.render_status_menu(cx)),
            menu => d.child(self.render_choice_menu(menu, cx)),
        })
    }

    fn render_trade(&self, cx: &mut Context<Self>) -> impl IntoElement {
        match &self.trade {
            Load::Skipped => match &self.shared {
                Some((shared, divine)) => self.render_shared(shared, *divine, cx),
                None if self.similar.is_some() => {
                    let (alike, divine) = self.similar.as_ref().unwrap();
                    let e = Estimate {
                        value: alike.estimate_ex,
                        low: alike.low_ex,
                        high: alike.high_ex,
                        reliability: if alike.reports >= 4 { sigil_trade::Reliability::Medium } else { sigil_trade::Reliability::Low },
                    };
                    let ago = match alike.hours_ago() {
                        0 => "under an hour ago".to_owned(),
                        h => format!("{h} h ago"),
                    };
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(self.estimate_box(&e, *divine, cx))
                        .child(div().text_xs().text_color(rgb(MUTED)).child(format!(
                            "From {} players' searches of similar items, newest {ago}. Not this exact item: press Search for live listings.",
                            alike.reports
                        )))
                }
                None => match self.held {
                    Some(b) => div().text_xs().text_color(rgb(MUTED)).child(format!(
                        "Not searched yet: {} of {} trade-site searches left for the next {}. Press Search to use one.",
                        b.remaining,
                        b.max,
                        match b.period.as_secs() {
                            s if s >= 120 => format!("{} min", s / 60),
                            s => format!("{s} s"),
                        }
                    )),
                    None => div(),
                },
            },
            Load::Loading => div().text_xs().text_color(rgb(MUTED)).child("Searching the trade site…"),
            Load::Failed(e) => match self.retry_at {
                Some(at) => {
                    let left = at.saturating_duration_since(std::time::Instant::now()).as_secs_f32().ceil() as u64;
                    if left > 0 {
                        div().text_xs().text_color(rgb(0xe0b050)).child(format!("Trade site busy, retry in {left} s"))
                    } else {
                        div().text_xs().text_color(rgb(MUTED)).child("Trade site ready again: press Search")
                    }
                }
                None => div().text_xs().text_color(rgb(DOWN)).child(format!("Trade: {e}")),
            },
            Load::Ready(view) => {
                let mut body = div().flex().flex_col().gap_2();
                body = match &view.estimate {
                    Some(e) => body.child(self.estimate_box(e, view.divine, cx)),
                    None if view.check.total == 0 => body
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(MUTED))
                                .child("No listings online. Untick some mods or try −10% / −50% / Any, then Search."),
                        )
                        .children(self.render_wider(cx)),
                    None => body.child(div().text_xs().text_color(rgb(MUTED)).child("Listed in currencies Sigil has no price for.")),
                };
                body.child(
                    div().text_xs().text_color(rgb(MUTED)).child(format!(
                        "{} listed online · {}",
                        view.check.total,
                        self.found
                    )),
                )
                .when(!self.found_without.is_empty(), |d| {
                    d.child(
                        div()
                            .flex()
                            .justify_between()
                            .gap_2()
                            .text_xs()
                            .child(div().min_w_0().text_color(rgb(0xe0b050)).child(format!("Left out, too much for one search: {}", self.found_without)))
                            .child(
                                div()
                                    .id("full-search")
                                    .flex_shrink_0()
                                    .text_color(rgb(ACCENT))
                                    .cursor_pointer()
                                    .hover(|s| s.underline())
                                    .child("Full search ↗")
                                    .on_click(cx.listener(|p, _, _, cx| {
                                        if let Some(url) = p.full_url() {
                                            cx.open_url(&url);
                                        }
                                    })),
                            ),
                    )
                })
                .child(self.render_age(view, cx))
                .when(!view.check.listings.is_empty(), |d| d.child(self.render_listings(view, cx)))
            }
        }
    }

    /// How old the listings on screen are, and the button that asks the trade site for new ones.
    fn render_age(&self, view: &TradeView, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let left = self.retry_at.map_or(0, |at| at.saturating_duration_since(std::time::Instant::now()).as_secs_f32().ceil() as u64);
        // As tall without the button: the listings stay where they are.
        let row = div().min_h(px(24.)).flex().items_center().justify_between().gap_2().text_xs().text_color(rgb(MUTED));
        let row = match &self.refresh_error {
            _ if left > 0 => return row.child(checked_ago(view.at.elapsed())).child(div().text_color(rgb(0xe0b050)).child(format!("Trade site busy, retry in {left} s"))),
            Some(e) if self.retry_at.is_none() => row.child(div().min_w_0().text_color(rgb(DOWN)).child(format!("Not refreshed: {e}"))),
            _ => row.child(checked_ago(view.at.elapsed())),
        };
        row.when(self.services.trade.is_some() && !self.dirty, |d| {
            d.child(
                div()
                    .id("refresh")
                    .flex_shrink_0()
                    .px_2()
                    .py_0p5()
                    .rounded_md()
                    .border_1()
                    .border_color(rgba(BORDER))
                    .text_color(rgb(TEXT))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgba(SURFACE)))
                    .child("Refresh")
                    .on_click(cx.listener(|p, _, _, cx| {
                        p.search_or_refresh(true, cx);
                        cx.notify();
                    })),
            )
        })
    }

    /// When nothing is listed: one search further away that finds more, on a click.
    fn render_wider(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let button = |id: &'static str, label: &'static str| {
            div()
                .id(id)
                .flex_1()
                .flex()
                .justify_center()
                .py_1p5()
                .rounded_lg()
                .border_1()
                .border_color(rgba(BORDER))
                .text_xs()
                .text_color(rgb(TEXT))
                .cursor_pointer()
                .hover(|s| s.bg(rgba(SURFACE)))
                .child(label)
        };
        // Every unique of the name has the same modifiers: only its rolls can be let go.
        let rolls = self.item.rarity == Some(Rarity::Unique)
            && self.chosen.iter().zip(self.mins.iter().zip(&self.maxs)).any(|(on, (min, max))| *on && !(min.is_empty() && max.is_empty()));
        let one_less = !self.loose
            && self.services.stats.get().is_some_and(|stats| {
                sigil_trade::all_but_one(&sigil_trade::build_query(&self.search, &stats, &self.chosen_filters(), self.status), 2).is_some()
            });
        let others = self.close && !self.loose && sigil_trade::most(self.other_rolls().len()).is_some() && self.others_fit();
        if !one_less && !rolls && !others {
            return None;
        }
        let row = div()
            .flex()
            .gap_1p5()
            .when(others, |d| {
                d.child(button("no-others", "Without its other bonuses").on_click(cx.listener(|p, _, _, cx| {
                    p.close = false;
                    p.changed();
                    p.search(cx);
                    cx.notify();
                })))
            })
            .when(one_less, |d| {
                d.child(button("one-less", "One modifier may be missing").on_click(cx.listener(|p, _, _, cx| {
                    p.loose = true;
                    p.search(cx);
                    cx.notify();
                })))
            })
            .when(rolls, |d| {
                d.child(button("any-roll", "Any roll").on_click(cx.listener(|p, _, _, cx| {
                    p.mins.iter_mut().chain(&mut p.maxs).for_each(String::clear);
                    p.changed();
                    p.search(cx);
                    cx.notify();
                })))
            });
        Some(row)
    }

    /// Another player's search from the API: the estimate at once, sellers on request.
    fn render_shared(&self, shared: &crate::api::SharedCheck, divine: Option<f64>, cx: &mut Context<Self>) -> gpui::Div {
        let range = estimate(&shared.prices_ex, shared.listed);
        let shown = shared.estimate_ex.map(|value| match range {
            Some(e) => Estimate { value, ..e },
            None => Estimate { value, low: value, high: value, reliability: sigil_trade::Reliability::Low },
        });
        let ago = match shared.minutes_ago() {
            0 => "just now".to_owned(),
            m => format!("{m} min ago"),
        };
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(match &shown {
                Some(e) => self.estimate_box(e, divine, cx).into_any_element(),
                None => div()
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .child("No listings online when this was checked.")
                    .into_any_element(),
            })
            .when(shown.is_none(), |d| d.children(self.render_wider(cx)))
            .child(div().text_xs().text_color(rgb(MUTED)).child(format!(
                "Shared check · {ago} · {} listed",
                shared.listed
            )))
            .child(
                div()
                    .id("load-sellers")
                    .flex()
                    .justify_center()
                    .py_1p5()
                    .rounded_lg()
                    .border_1()
                    .border_color(rgba(BORDER))
                    .text_xs()
                    .text_color(rgb(TEXT))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgba(SURFACE)))
                    .child("Load sellers")
                    .on_click(cx.listener(|p, _, _, cx| {
                        p.search(cx);
                        cx.notify();
                    })),
            )
    }
}

impl Panel {
    /// The estimate: value, divine equivalent, range and reliability.
    fn estimate_box(&self, e: &Estimate, divine: Option<f64>, cx: &mut Context<Self>) -> gpui::Div {
        let in_div = divine.filter(|d| *d > 0. && e.value >= *d).map(|d| format!("{:.2} div", e.value / d));
        // What lacks one of its mods says little for certain of its own worth.
        let loose = self.found == LOOSE;
        let reliability = if loose { sigil_trade::Reliability::Low } else { e.reliability };
        let reliability_color = match reliability {
            sigil_trade::Reliability::High => UP,
            sigil_trade::Reliability::Medium => 0xe0b050,
            sigil_trade::Reliability::Low => DOWN,
        };
        div()
            .flex()
            .flex_col()
            .gap_0p5()
            .px_2p5()
            .py_2()
            .rounded_lg()
            .bg(rgba(SURFACE))
            .child(div().text_xs().text_color(rgb(MUTED)).child(match self.found_with.as_str() {
                with if !with.is_empty() => format!("Estimated value of one like it with {with}"),
                _ if loose => "Estimated value of one like it".to_owned(),
                _ => "Estimated value".to_owned(),
            }))
            .child(
                div()
                    .flex()
                    .items_baseline()
                    .gap_2()
                    .child(
                        div()
                            .text_2xl()
                            .font_weight(FontWeight::BOLD)
                            .child(self.exalted_text(1, e.value as f32, "≈ ", cx)),
                    )
                    .when_some(in_div, |d, v| d.child(div().text_color(rgb(MUTED)).child(v))),
            )
            .child(
                div()
                    .flex()
                    .gap_1()
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .child(self.exalted_text(2, e.low as f32, "", cx))
                    .child("–")
                    .child(self.exalted_text(3, e.high as f32, "", cx))
                    .child("·")
                    .child(div().text_color(rgb(reliability_color)).child(reliability.label())),
            )
    }

    /// An exalted amount: short (`8.8k ex`), and in full (`8.778 ex`) while the mouse is on it.
    fn exalted_text(&self, id: usize, ex: f32, before: &'static str, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let text = if self.full == Some(id) { format_exalted_full(ex) } else { format_exalted(ex) };
        div().id(("exalted", id)).child(format!("{before}{text}")).on_hover(cx.listener(move |p, on: &bool, _, cx| {
            let full = if *on { Some(id) } else { p.full.filter(|at| *at != id) };
            if p.full != full {
                p.full = full;
                cx.notify();
            }
        }))
    }
}

/// A push-pin icon, painted; accent-coloured when pinned.
fn pin_icon(pinned: bool) -> impl IntoElement {
    let color = if pinned { rgb(ACCENT) } else { rgb(MUTED) };
    canvas(
        |_, _, _| (),
        move |b, _, window, _| {
            let at = |x: f32, y: f32| point(b.origin.x + b.size.width * x, b.origin.y + b.size.height * y);
            let mut pin = PathBuilder::stroke(px(1.4));
            pin.move_to(at(0.3, 0.1));
            pin.line_to(at(0.7, 0.1));
            pin.move_to(at(0.38, 0.1));
            pin.line_to(at(0.38, 0.5));
            pin.move_to(at(0.62, 0.1));
            pin.line_to(at(0.62, 0.5));
            pin.move_to(at(0.18, 0.56));
            pin.line_to(at(0.82, 0.56));
            pin.move_to(at(0.5, 0.56));
            pin.line_to(at(0.5, 0.95));
            if let Ok(path) = pin.build() {
                window.paint_path(path, color);
            }
        },
    )
    .size(px(13.))
}

/// The status as it fits on the popup's button.
fn short_status(status: TradeStatus) -> &'static str {
    match status {
        TradeStatus::Available => "Both",
        TradeStatus::Securable => "Instant",
        TradeStatus::OnlineLeague => "League",
        TradeStatus::Online => "In Person",
        TradeStatus::Any => "Any",
    }
}

/// The boxes to type in: over what the item can still get, and under "Add a bonus".
#[derive(Clone, Copy, PartialEq, Eq)]
enum FilterBox {
    Targets,
    Bonus,
}

/// The rows of `extras` in the numbering of the Min and Max fields: after any item's own.
const EXTRA: usize = 1000;

/// A bonus asked for on top of the item's own.
struct Extra {
    stat: String,
    /// `+# to maximum Life`
    text: String,
    min: String,
    max: String,
}

impl Extra {
    /// `+70 to maximum Life`; without a number, only what it is.
    fn says(&self) -> String {
        match self.min.is_empty() || self.text.matches('#').count() != 1 {
            true => named(&self.text),
            false => self.text.replace('#', &self.min),
        }
    }
}

/// What a modifier is, without its number: `+#% to Fire Resistance` is Fire Resistance.
fn named(template: &str) -> String {
    template.replace("+#%", "").replace("+#", "").replace("#%", "").trim().trim_start_matches("to ").to_owned()
}

/// The parts of what "Upgrade or change" unfolds.
#[derive(Clone, Copy, PartialEq, Eq)]
enum CraftTab {
    Own,
    Add,
    Orbs,
}

/// How long an unpinned popup stays hidden before it closes itself.
const HIDDEN_FOR: Duration = Duration::from_secs(600);
/// Height of the seller list's own scroll area: about 7 rows.
const LIST_MAX_H: f32 = 168.;
/// Colour of what takes something away from the item: red at half strength.
const DANGER: u32 = 0xe5686cd0;
/// Whether the Upgrade section and its modifier list were left open: the next item opens the same way.
static UPGRADE_OPEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static MODS_OPEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static REVEAL_OPEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Height of the unfolded Upgrade list under the item card before it scrolls.
const UPGRADE_MAX_H: f32 = 360.;

/// A thin scrollbar along the right edge of its (relative) parent, for `handle`'s scroll
/// area. Painted only when the content overflows; reads the position at paint time.
pub(crate) fn scrollbar(handle: ScrollHandle) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |b, _, window, _| {
            let max = f32::from(handle.max_offset().y);
            let view = f32::from(handle.bounds().size.height);
            if max <= 0.5 || view <= 0. {
                return;
            }
            let thumb = (view * view / (view + max)).max(18.);
            let at = (-f32::from(handle.offset().y) / max).clamp(0., 1.) * (view - thumb);
            let x = b.origin.x + b.size.width - px(3.);
            window.paint_quad(fill(Bounds::new(point(x, b.origin.y), size(px(3.), px(view))), rgba(0xffffff0d)));
            window.paint_quad(
                fill(Bounds::new(point(x, b.origin.y + px(at)), size(px(3.), px(thumb))), rgba(0xffffff4d))
                    .corner_radii(px(1.5)),
            );
        },
    )
    .absolute()
    .top_0()
    .right_0()
    .w(px(4.))
    .h_full()
}

/// A small speech-bubble icon, painted (no icon font needed).
fn message_icon(enabled: bool) -> impl IntoElement {
    let color = if enabled { rgb(ACCENT) } else { rgba(0xffffff30) };
    canvas(
        |_, _, _| (),
        move |b, _, window, _| {
            let at = |x: f32, y: f32| point(b.origin.x + b.size.width * x, b.origin.y + b.size.height * y);
            let mut bubble = PathBuilder::stroke(px(1.3));
            bubble.move_to(at(0.08, 0.1));
            bubble.line_to(at(0.92, 0.1));
            bubble.line_to(at(0.92, 0.7));
            bubble.line_to(at(0.45, 0.7));
            bubble.line_to(at(0.22, 0.92));
            bubble.line_to(at(0.25, 0.7));
            bubble.line_to(at(0.08, 0.7));
            bubble.close();
            if let Ok(path) = bubble.build() {
                window.paint_path(path, color);
            }
        },
    )
    .size(px(13.))
}

fn render_chart(history: &History) -> impl IntoElement {
    let points = history.points.clone();
    let traded: Vec<f32> = points.iter().filter(|p| p.volume > 0).map(|p| p.exalted).collect();
    let low = traded.iter().copied().fold(f32::INFINITY, f32::min);
    let high = traded.iter().copied().fold(0.0, f32::max);
    let label = if traded.is_empty() {
        "No trades in the last 7 days".to_owned()
    } else {
        format!("7 days, hourly · low {} · high {}", format_exalted(low), format_exalted(high))
    };
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(div().text_xs().text_color(rgb(MUTED)).child(label))
        .child(
            div()
                .h(px(64.))
                .w_full()
                .rounded_md()
                .bg(rgba(0xffffff08))
                .child(canvas(|_, _, _| (), move |bounds, _, window, _| paint_chart(bounds, &points, window)).size_full()),
        )
}

fn paint_chart(bounds: Bounds<Pixels>, points: &[Point], window: &mut Window) {
    let n = points.len();
    let traded: Vec<(usize, &Point)> = points.iter().enumerate().filter(|(_, p)| p.volume > 0).collect();
    if n < 2 || traded.is_empty() {
        return;
    }
    let (lo, hi) = traded
        .iter()
        .fold((f32::INFINITY, f32::NEG_INFINITY), |(lo, hi), (_, p)| (lo.min(p.exalted), hi.max(p.exalted)));
    let span = (hi - lo).max(hi * 0.02).max(f32::EPSILON);
    let max_volume = traded.iter().map(|(_, p)| p.volume).max().unwrap_or(1) as f32;
    let h = bounds.size.height;
    let x_at = |i: usize| bounds.origin.x + bounds.size.width * (i as f32 / (n - 1) as f32);

    // Volume bars along the bottom third.
    for (i, p) in &traded {
        let bar = h * (0.3 * p.volume as f32 / max_volume);
        window.paint_quad(fill(
            Bounds::new(point(x_at(*i), bounds.bottom() - bar), size(px(1.5), bar)),
            rgba(0x7aa2ff40),
        ));
    }

    // Price line in the top part; hours without trades are skipped.
    let mut line = PathBuilder::stroke(px(1.5));
    for (k, (i, p)) in traded.iter().enumerate() {
        let y = bounds.origin.y + h * 0.08 + h * 0.6 * (1.0 - (p.exalted - lo) / span);
        let pt = point(x_at(*i), y);
        if k == 0 { line.move_to(pt) } else { line.line_to(pt) }
    }
    if let Ok(path) = line.build() {
        window.paint_path(path, rgb(ACCENT));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_kept_search_gains_listings_and_rates_but_no_time() {
        let listing = |currency: &str| Listing { amount: 1.0, currency: currency.into(), seller: String::new(), indexed: String::new(), whisper: None, item: None };
        let check = |id: &str, listings: Vec<Listing>| PriceCheck {
            total: 20,
            listings,
            url: String::new(),
            query_id: id.into(),
            hashes: Vec::new(),
            query: serde_json::Value::Null,
            league: String::new(),
        };
        let at = std::time::Instant::now();
        // A rate that could not be had does not keep the search from being kept.
        remember("k", Kept { at, check: check("a", vec![listing("divine")]), rates: HashMap::new() });
        assert!(!all_rated(&recent("k").unwrap().check.listings, &recent("k").unwrap().rates));

        amend("k", &check("a", vec![listing("divine"), listing("exalted")]), &HashMap::from([("exalted".to_owned(), Some(1.0))]));
        // Told later, by a task that started with fewer listings: neither takes from the other.
        amend("k", &check("a", vec![listing("divine")]), &HashMap::from([("divine".to_owned(), Some(300.0))]));
        // From before the search was run again.
        amend("k", &check("old", vec![listing("chaos"), listing("chaos"), listing("chaos")]), &HashMap::from([("chaos".to_owned(), None)]));
        let kept = recent("k").unwrap();
        assert_eq!((kept.at, kept.check.listings.len(), kept.rates.len()), (at, 2, 2));
        assert!(all_rated(&kept.check.listings, &kept.rates));

        remember("k", Kept { at, check: check("b", Vec::new()), rates: HashMap::new() });
        assert_eq!(recent("k").unwrap().check.query_id, "b");
        if let Some(long_ago) = at.checked_sub(RECENT_FOR) {
            remember("k", Kept { at: long_ago, check: check("c", Vec::new()), rates: HashMap::new() });
            assert!(recent("k").is_none());
        }
    }

    #[test]
    fn the_age_of_the_listings_is_told_in_minutes() {
        assert_eq!(checked_ago(Duration::from_secs(59)), "Checked just now");
        assert_eq!(checked_ago(Duration::from_secs(60)), "Checked 1 min ago");
        assert_eq!(checked_ago(Duration::from_secs(599)), "Checked 9 min ago");
    }

    #[test]
    fn the_tiers_shown_fit_the_window() {
        assert_eq!(bands_that_fit(&[(3, 8)], 700.), 8);
        // Two above T3 and two below are 5 lines.
        assert_eq!(bands_that_fit(&[(3, 8)], 26. + 8. * 19. + 17.), 2);
        assert_eq!(bands_that_fit(&[(8, 8), (7, 8), (8, 8)], 306.), 0);
        assert_eq!(bands_that_fit(&[(1, 1)], 10.), 0);
    }

    #[test]
    fn a_roll_and_its_range_are_told_apart() {
        let marked = |display: &str| {
            let (text, marks) = rolled(display);
            let parts: Vec<String> = marks.iter().map(|(r, _)| text[r.clone()].to_owned()).collect();
            (text, parts)
        };
        assert_eq!(marked("+26(25-27) to Intelligence"), ("+26 (25–27) to Intelligence".into(), vec!["+26".into(), "(25–27)".into()]));
        assert_eq!(marked("Adds 20(17-24) to 35(30-41) Fire Damage").0, "Adds 20 (17–24) to 35 (30–41) Fire Damage");
        assert_eq!(marked("-10(-15--10)% to Cold Resistance").0, "-10 (-15–-10)% to Cold Resistance");
        assert_eq!(marked("Gain a Charge (once)"), ("Gain a Charge (once)".into(), vec![]));
    }

    #[test]
    fn formats_prices_by_magnitude() {
        assert_eq!(format_exalted(412.4), "412 ex");
        assert_eq!(format_exalted(999.0), "999 ex");
        assert_eq!(format_exalted(1000.0), "1k ex");
        assert_eq!(format_exalted(2040.0), "2k ex");
        assert_eq!(format_exalted(8778.0), "8.8k ex");
        assert_eq!(format_exalted(9960.0), "10k ex");
        assert_eq!(format_exalted(29_400.0), "29k ex");
        assert_eq!(format_exalted(65_835.0), "66k ex");
        assert_eq!(format_exalted(999_800.0), "1m ex");
        assert_eq!(format_exalted(1_240_000.0), "1.2m ex");
        assert_eq!(format_exalted_full(8778.0), "8.778 ex");
        assert_eq!(format_exalted_full(65_835.0), "65.835 ex");
        assert_eq!(format_exalted_full(1_240_000.0), "1.240.000 ex");
        assert_eq!(format_exalted_full(412.4), "412 ex");
        assert_eq!(format_exalted(15.25), "15.2 ex");
        assert_eq!(format_exalted(0.125), "0.12 ex");
        assert_eq!(format_amount(3.0), "3");
        assert_eq!(format_amount(1.50), "1.5");
    }

    fn anchor() -> Anchor {
        Anchor { game: sigil_overlay_win::Rect { x: 0, y: 0, width: 1920, height: 1080 }, scale: 1.0 }
    }

    #[test]
    fn a_currency_without_an_answer_leaves_the_listings_unrated() {
        let listing = |currency: &str| Listing { amount: 1.0, currency: currency.into(), seller: String::new(), indexed: String::new(), whisper: None, item: None };
        let listings = [listing("exalted"), listing("divine")];
        let mut rates = HashMap::from([("exalted".to_owned(), Some(1.0))]);
        assert!(!all_rated(&listings, &rates));
        // Answered for, with a price or without one.
        rates.insert("divine".to_owned(), None);
        assert!(all_rated(&listings, &rates));
    }

    #[test]
    fn pasted_text_is_one_line_and_fits_the_field() {
        let mut text = "a".to_owned();
        paste_into(&mut text, "line one\r\nline\ttwo\u{7}", 100);
        assert_eq!(text, "aline one  line two");
        paste_into(&mut text, &"x".repeat(500), 30);
        assert_eq!(text.chars().count(), 30);
    }

    #[test]
    fn popup_opens_top_middle_until_it_is_dragged_and_stays_reachable() {
        set_placed(None);
        let (x, y) = anchor().origin(PANEL_W, 400.);
        assert_eq!((x, y), ((1920 - PANEL_W as i32) / 2, 8));
        // Dropped somewhere: it opens there.
        set_placed(Some((300, 200)));
        assert_eq!(anchor().origin(PANEL_W, 400.), (300, 200));
        // A place saved under another resolution, or far down: the header stays in reach.
        set_placed(Some((5000, 5000)));
        let (x, y) = anchor().origin(PANEL_W, 400.);
        assert!(x + 120 <= 1920 && y + 48 <= 1080);
        set_placed(Some((-5000, -50)));
        let (x, y) = anchor().origin(PANEL_W, 400.);
        assert!(x + PANEL_W as i32 >= 120 && y == 0);
        set_placed(None);
    }
}
