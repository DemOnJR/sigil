//! Sigil overlay: press the price-check hotkey over an item in Path of Exile 2 and a small
//! popup shows its price, its 7-day hourly chart and (for rares) the cheapest listings.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod api;
mod compare;
mod config;
mod front;
mod gpu;
mod hotkeys;
mod icon;
mod labels;
mod overlay;
mod panel;
mod ratebar;
mod settings;
mod startmenu;
mod tooltip;
mod upgrade;
mod keywords;
mod worth;
mod updater;

use std::future::Future;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use gpui::{
    App, AppContext, AsyncApp, Bounds, Task, WindowBackgroundAppearance, WindowBounds,
    WindowHandle, WindowKind, WindowOptions, point, px, size,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use sigil_trade::{StatIndex, TradeClient};

use crate::api::PriceApi;
use crate::config::Config;
use crate::hotkeys::{Action, Hotkeys};
use crate::panel::{Anchor, PANEL_MIN_H, Panel};
use crate::settings::{Settings, SettingsView};

/// Everything the UI needs to talk to the outside world. Network work runs on a small
/// tokio runtime; GPUI tasks await the results.
#[derive(Clone)]
pub struct Services {
    pub rt: tokio::runtime::Handle,
    pub api: Arc<PriceApi>,
    pub trade: Option<Arc<TradeClient>>,
    pub stats: Stats,
    league: Arc<RwLock<League>>,
    /// Leagues the price API has prices for, most active first.
    pub leagues: Arc<RwLock<Vec<String>>>,
}

/// The trade site's list of mods, once there is one. It can be replaced by a newer one at any
/// time: whoever needs it for several steps keeps what `get` gave.
#[derive(Clone, Default)]
pub struct Stats(Arc<RwLock<Option<Arc<StatIndex>>>>);

impl Stats {
    pub fn get(&self) -> Option<Arc<StatIndex>> {
        self.0.read().unwrap().clone()
    }

    fn set(&self, index: StatIndex) {
        tracing::info!(stats = index.len(), "trade stat list ready");
        *self.0.write().unwrap() = Some(Arc::new(index));
    }
}

/// The league to price in.
struct League {
    /// As chosen in Settings; empty = the current league, whichever that is.
    choice: String,
    name: String,
}

impl Services {
    pub fn league(&self) -> String {
        self.league.read().unwrap().name.clone()
    }

    /// Switch league: an empty choice means "the current league", resolved automatically.
    pub fn set_league(&self, choice: &str) {
        let name = if choice.is_empty() {
            current_league(&self.leagues.read().unwrap()).unwrap_or_else(|| "Standard".into())
        } else {
            choice.to_owned()
        };
        let mut league = self.league.write().unwrap();
        if league.name != name {
            tracing::info!(league = %name, "league selected");
        }
        *league = League { choice: choice.to_owned(), name };
    }

    /// The leagues the price API has prices for. With no league chosen, a new challenge
    /// league becomes the one priced in.
    fn set_leagues(&self, leagues: Vec<String>) {
        let current = current_league(&leagues);
        *self.leagues.write().unwrap() = leagues;
        let mut league = self.league.write().unwrap();
        if league.choice.is_empty()
            && let Some(name) = current
            && league.name != name
        {
            tracing::info!(league = %name, "league selected");
            league.name = name;
        }
    }

    /// Run a future on the tokio runtime and await its output from GPUI.
    pub fn run<F>(&self, fut: F) -> impl Future<Output = Option<F::Output>> + use<F>
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static,
    {
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.rt.spawn(async move {
            let _ = tx.send(fut.await);
        });
        async move { rx.await.ok() }
    }
}

/// The current challenge league: the most active league that isn't a permanent one
/// (Standard, Hardcore) or a hardcore/solo variant.
pub fn current_league(leagues: &[String]) -> Option<String> {
    let permanent = |l: &str| {
        let l = l.to_ascii_lowercase();
        l == "standard" || l == "hardcore" || l.starts_with("hc ") || l.starts_with("hardcore ") || l.starts_with("ssf ")
    };
    leagues.iter().find(|l| !permanent(l)).or(leagues.first()).cloned()
}

/// How long to wait after each try that failed: twice as long every time, up to ten minutes.
pub struct Patience(Duration);

impl Patience {
    pub fn starting(first: Duration) -> Self {
        Self(first)
    }

    pub async fn wait(&mut self) {
        tokio::time::sleep(self.0).await;
        self.0 = (self.0 * 2).min(Duration::from_secs(600));
    }
}

/// How often Sigil looks for what only a new league or a patch changes. It can run for weeks.
pub const LOOK_EVERY: Duration = Duration::from_secs(6 * 3600);

/// What Sigil asks for before the player needs it. Started with Windows, it can be running
/// before the network is there: whatever fails is tried again.
async fn warm_up(services: Services) {
    let bases = async {
        let mut patience = Patience::starting(Duration::from_secs(5));
        loop {
            match services.api.bases(&config::dir()).await {
                Ok(_) => {
                    patience = Patience::starting(Duration::from_secs(5));
                    tokio::time::sleep(LOOK_EVERY).await;
                }
                Err(err) => {
                    tracing::warn!(%err, "could not load the item bases");
                    patience.wait().await;
                }
            }
        }
    };
    tokio::join!(follow_leagues(&services), follow_stats(&services), bases);
}

/// Keep the list of leagues, and so the current one, up to date for as long as Sigil runs.
async fn follow_leagues(services: &Services) {
    /// Until the first list comes Standard is priced in, which may not be the league played.
    const FIRST_LIST: Duration = Duration::from_secs(60);
    let mut patience = Patience::starting(Duration::from_secs(5));
    loop {
        match services.api.meta().await {
            Ok(meta) if !meta.leagues.is_empty() => {
                services.set_leagues(meta.leagues);
                patience = Patience::starting(Duration::from_secs(5));
                tokio::time::sleep(LOOK_EVERY).await;
                continue;
            }
            Ok(_) => tracing::warn!("the price API names no league"),
            Err(err) => tracing::warn!(%err, "price API unreachable"),
        }
        if services.leagues.read().unwrap().is_empty() {
            patience.0 = patience.0.min(FIRST_LIST);
        }
        patience.wait().await;
    }
}

/// Keep the trade site's list of mods up to date. It is kept on disk, and asked for again when
/// a day old.
async fn follow_stats(services: &Services) {
    let Some(trade) = &services.trade else { return };
    let path = config::dir().join("trade-stats.json");
    let parse = |body: &str| StatIndex::from_json(body).ok().filter(|index| !index.is_empty());
    let mut patience = Patience::starting(Duration::from_secs(30));
    loop {
        // The one on disk does until a newer one comes: an older list is nearly as good.
        if services.stats.get().is_none()
            && let Some(index) = std::fs::read_to_string(&path).ok().and_then(|body| parse(&body))
        {
            services.stats.set(index);
        }
        let fresh = std::fs::metadata(&path)
            .and_then(|m| m.modified())
            .is_ok_and(|t| t.elapsed().unwrap_or_default() < Duration::from_secs(86_400));
        if fresh && services.stats.get().is_some() {
            tokio::time::sleep(LOOK_EVERY).await;
            continue;
        }
        match trade.stats_json().await.map(|body| (parse(&body), body)) {
            Ok((Some(index), body)) => {
                config::write_whole(&path, body.as_bytes()).ok();
                services.stats.set(index);
                patience = Patience::starting(Duration::from_secs(30));
                tokio::time::sleep(LOOK_EVERY).await;
                continue;
            }
            Ok((None, _)) => tracing::warn!("the trade site's list of mods could not be read"),
            Err(err) => tracing::warn!(%err, "could not load trade stats"),
        }
        patience.wait().await;
    }
}

fn open_panel(
    cx: &mut App,
    item: sigil_item::Item,
    services: Services,
    anchor: Option<Anchor>,
    at: Option<(i32, i32)>,
) -> Task<anyhow::Result<WindowHandle<Panel>>> {
    // Beside the game's tooltip (the panel fits and re-places itself once it has measured its
    // content); without a game window, near the top-left of the screen.
    let width = panel::window_width(&item);
    let origin = anchor.map_or(point(px(96.), px(96.)), |a| a.logical_origin(width, PANEL_MIN_H));
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(origin, size(px(width), px(PANEL_MIN_H))))),
        titlebar: None,
        focus: false,
        show: true,
        kind: WindowKind::PopUp,
        is_movable: true,
        is_resizable: false,
        is_minimizable: false,
        window_background: WindowBackgroundAppearance::Transparent,
        ..Default::default()
    };
    cx.open_window(options, move |window, cx| {
        if let Some(h) = hwnd(window) {
            sigil_overlay_win::style_overlay(h);
        }
        cx.new(|cx| Panel::new(item, services, anchor, at, cx))
    })
}

/// Save the game's picture as PNG in `%APPDATA%\sigil\diagnostics` (Sigil's own windows are
/// excluded from captures, so the picture shows exactly what recognition sees).
fn save_snapshot() -> anyhow::Result<std::path::PathBuf> {
    let frame = sigil_overlay_win::capture_game().ok_or_else(|| anyhow::anyhow!("game window not found"))?;
    let dir = config::dir().join("diagnostics");
    std::fs::create_dir_all(&dir)?;
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs();
    let path = dir.join(format!("sigil-{stamp}.png"));
    let mut rgba = frame.bgra.to_vec();
    for px in rgba.chunks_exact_mut(4) {
        px.swap(0, 2);
        px[3] = 255;
    }
    let mut enc = png::Encoder::new(std::io::BufWriter::new(std::fs::File::create(&path)?), frame.width, frame.height);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header()?.write_image_data(&rgba)?;
    Ok(path)
}

/// Native handle of a GPUI window, for the Win32 overlay helpers.
pub fn hwnd(window: &gpui::Window) -> Option<sigil_overlay_win::RawHwnd> {
    match HasWindowHandle::window_handle(window).ok()?.as_raw() {
        RawWindowHandle::Win32(win32) => Some(win32.hwnd.get()),
        _ => None,
    }
}

async fn price_check(cx: &mut AsyncApp, services: &Services, advanced: bool, popup: &mut Option<WindowHandle<Panel>>) {
    // A field of the popup that has the keyboard keeps Sigil in front, and the game then
    // ignores the copy: leave the field first, which hands the keyboard back to the game.
    let typing = popup.as_ref().is_some_and(|h| {
        h.update(cx, |p, _, cx| p.leave_field(cx)).unwrap_or(false)
    });
    if typing {
        cx.background_executor().timer(std::time::Duration::from_millis(120)).await;
    }
    // Where the item is: the mouse may be elsewhere by the time everything is ready.
    let at = sigil_overlay_win::cursor_pos();
    // Blocking clipboard work happens off the UI thread, which meanwhile gets ready to draw.
    let copying = cx.background_executor().spawn(async move { sigil_overlay_win::copy_hovered_item(advanced) });
    cx.update(gpu::need);
    let Some(text) = copying.await else {
        tracing::info!(
            game_foreground = sigil_overlay_win::is_game_foreground(),
            "price check: the game copied no item text (is the cursor over an item?)"
        );
        return;
    };
    let item = match sigil_item::parse(&text) {
        Ok(item) => item,
        Err(err) => {
            tracing::info!(%err, first_line = text.lines().next().unwrap_or(""), "price check: copied text is not an item");
            return;
        }
    };
    tracing::info!(base = %item.base, name = ?item.name, rarity = ?item.rarity, class = %item.class, quest = item.is_quest(), "price check: parsed item");
    if item.is_quest()
        && let Some((x, y)) = at
    {
        overlay::mark_quest_at(x, y);
    }
    // The tooltip is where the cursor is; the popup goes beside it.
    let anchor = Anchor::capture();
    // One popup window, reused: the new item replaces the old one and the window is raised
    // above the game again (re-creating windows lost the z-order fight with the game).
    if let Some(handle) = popup.as_ref() {
        let (item, services) = (item.clone(), services.clone());
        let reused = handle.update(cx, |panel, window, cx| {
            panel.replace(item, services, anchor, at, cx);
            if let Some(h) = hwnd(window) {
                sigil_overlay_win::raise_overlay(h);
            }
        });
        if reused.is_ok() {
            tracing::info!("price check: popup updated");
            return;
        }
    }
    let services = services.clone();
    let opening = cx.update(|cx| open_panel(cx, item, services, anchor, at));
    match opening.await {
        Ok(handle) => {
            tracing::info!("price check: popup opened");
            *popup = Some(handle);
        }
        Err(err) => tracing::warn!(%err, "could not open the price popup"),
    }
}

/// Everything that wakes the UI thread: it sleeps until something happens (no polling: zero
/// CPU while idle).
enum Event {
    Hotkey(u32),
    AltClick,
    OpenSettings,
    /// A verified new build is staged on disk; swap it in once nothing is open.
    UpdateReady(std::path::PathBuf),
    Quit,
}

/// The Sigil mark for the tray: the exe's own icon resource (the same picture as the exe and
/// window icons), or the same mark drawn here if the resource can't be loaded.
fn tray_icon_image() -> tray_icon::Icon {
    tray_icon::Icon::from_resource(1, Some((32, 32)))
        .or_else(|_| tray_icon::Icon::from_rgba(icon::rgba(32), 32, 32))
        .expect("tray icon")
}

fn main() {
    // Sigil has no console: SIGIL_LOG_FILE names a file for the log, and a crash of any
    // thread is always noted in crash.log beside the config (a dead scan thread would
    // otherwise only show as prices frozen on screen).
    let filter = tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into());
    match std::env::var_os("SIGIL_LOG_FILE").and_then(|p| std::fs::File::create(p).ok()) {
        Some(file) => tracing_subscriber::fmt().with_env_filter(filter).with_ansi(false).with_writer(std::sync::Mutex::new(file)).init(),
        None => tracing_subscriber::fmt().with_env_filter(filter).init(),
    }
    std::panic::set_hook(Box::new(|info| {
        use std::io::Write;
        tracing::error!(%info, "panic");
        let dir = config::dir();
        let _ = std::fs::create_dir_all(&dir);
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("crash.log")) {
            let at = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
            let _ = writeln!(f, "{at} {} {info}", env!("CARGO_PKG_VERSION"));
        }
    }));

    // One Sigil at a time: a second start exits at once; one started by the updater waits for
    // the old process to leave.
    if !updater::single_instance() {
        // Started again (from the Start menu, the desktop): the running one shows its settings.
        tracing::info!("Sigil is already running");
        updater::ask_open_settings();
        return;
    }
    updater::clean_leftovers();
    let config = Config::load();
    updater::sync_autostart(config.start_with_windows);
    startmenu::sync();
    updater::set_auto(config.auto_update);
    overlay::set_visible_on_screen_share(config.visible_on_screen_share);
    overlay::set_label_places(&config);
    // One background thread for all networking: requests are rare and tiny.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    let rt_handle = runtime.handle().clone();
    std::thread::Builder::new()
        .name("sigil-net".into())
        .spawn(move || runtime.block_on(std::future::pending::<()>()))
        .expect("network thread");

    let services = Services {
        rt: rt_handle.clone(),
        api: Arc::new(PriceApi::new(&config.api_url, &config.user_agent()).expect("http client")),
        trade: config
            .trade_search
            .then(|| TradeClient::new(&config.user_agent()).ok().map(|c| Arc::new(c.with_lock_file(config::dir().join("trade-lock")))))
            .flatten(),
        stats: Stats::default(),
        league: Arc::new(RwLock::new(League {
            choice: config.league.clone(),
            name: if config.league.is_empty() { "Standard".into() } else { config.league.clone() },
        })),
        leagues: Arc::new(RwLock::new(Vec::new())),
    };
    rt_handle.spawn(warm_up(services.clone()));

    // Sigil lives in the tray: closing its last window (Settings, with no price on screen)
    // must not end it. Only the tray's Quit and an update do. It starts without a graphics
    // device: see `gpu`.
    let app = gpui_platform::application().with_quit_mode(gpui::QuitMode::Explicit).with_windowing(gpui::WindowingRequest::Headless);
    app.run(move |cx: &mut App| {
        let (tx, mut events) = tokio::sync::mpsc::unbounded_channel();

        // Shortcuts are registered on the UI thread, whose message loop delivers them.
        let first_run = config.first_run;
        {
            let tx = tx.clone();
            cx.set_global(Hotkeys::new(move |id| {
                tx.send(Event::Hotkey(id)).ok();
            }));
        }
        panel::set_placed(config.popup_at.map(|[x, y]| (x, y)));
        cx.set_global(Settings(config));
        settings::reapply(cx);
        // The shortcuts are held only while the game or Sigil's price window is in front; in
        // any other program (and in Settings) the keys stay the user's.
        cx.spawn(async move |cx: &mut AsyncApp| {
            let mut changes = front::changes();
            let mut was = None;
            loop {
                let live = sigil_overlay_win::is_game_foreground()
                    || sigil_overlay_win::own_foreground_title().is_some_and(|title| title != settings::TITLE);
                // Only a change touches the registrations (and wakes whatever watches them).
                if was != Some(live) {
                    was = Some(live);
                    cx.update(|cx| cx.global_mut::<Hotkeys>().set_live(live));
                }
                if changes.changed().await.is_err() {
                    break;
                }
            }
        })
        .detach();
        {
            let tx = tx.clone();
            sigil_overlay_win::watch_input(move |input| match input {
                sigil_overlay_win::Input::Front => front::changed(),
                sigil_overlay_win::Input::AltClick => {
                    tx.send(Event::AltClick).ok();
                }
            });
        }

        {
            let tx = tx.clone();
            updater::start(&services.rt, move |path| {
                tx.send(Event::UpdateReady(path)).ok();
            });
        }

        // Tray icon: the way to reach the settings and to quit.
        let menu = tray_icon::menu::Menu::new();
        let open_item = tray_icon::menu::MenuItem::new("Settings…", true, None);
        let quit_item = tray_icon::menu::MenuItem::new("Quit Sigil", true, None);
        menu.append_items(&[&open_item, &tray_icon::menu::PredefinedMenuItem::separator(), &quit_item]).ok();
        let (open_id, quit_id) = (open_item.id().clone(), quit_item.id().clone());
        {
            let tx = tx.clone();
            tray_icon::menu::MenuEvent::set_event_handler(Some(move |e: tray_icon::menu::MenuEvent| {
                if e.id == open_id {
                    tx.send(Event::OpenSettings).ok();
                } else if e.id == quit_id {
                    tx.send(Event::Quit).ok();
                }
            }));
        }
        {
            let tx = tx.clone();
            tray_icon::TrayIconEvent::set_event_handler(Some(move |e: tray_icon::TrayIconEvent| {
                // A left click opens the settings at once; the menu (Quit) is on right click.
                if let tray_icon::TrayIconEvent::Click {
                    button: tray_icon::MouseButton::Left,
                    button_state: tray_icon::MouseButtonState::Up,
                    ..
                } = e
                {
                    tx.send(Event::OpenSettings).ok();
                }
            }));
        }
        {
            let open_tx = tx.clone();
            updater::on_open_settings(move || {
                open_tx.send(Event::OpenSettings).ok();
            });
        }
        // No taskbar button: Sigil is reached from the tray icon, the Start menu and search.
        let tray = tray_icon::TrayIconBuilder::new()
            .with_tooltip("Sigil · Path of Exile 2 prices")
            .with_icon(tray_icon_image())
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(false)
            .build()
            .map_err(|err| tracing::warn!(%err, "no tray icon"))
            .ok();
        // `sigil.exe --settings` opens the settings window at launch (for a shortcut).
        if first_run || std::env::args().any(|a| a == "--settings") {
            tx.send(Event::OpenSettings).ok();
        }
        if cx.global::<Settings>().0.screen_prices {
            overlay::start(cx, services.clone());
        }
        ratebar::start(cx, services.clone());
        tracing::info!(
            hotkey = %cx.global::<Settings>().0.hotkey_price_check,
            "Sigil ready: hover an item in Path of Exile 2 and press the price-check shortcut (change it from the tray icon)"
        );

        let update_tx = tx.clone();
        cx.spawn(async move |cx: &mut AsyncApp| {
            let _tray = tray; // keep the icon alive
            let mut popup: Option<WindowHandle<Panel>> = None;
            let mut settings_window: Option<WindowHandle<SettingsView>> = None;
            // Brings a build that could not be put in place yet up again: one at a time.
            let mut _update_later: Option<Task<()>> = None;
            while let Some(event) = events.recv().await {
                match event {
                    Event::AltClick => {
                        // Alt is held, so the game makes this the advanced copy (Ctrl+Alt+C).
                        price_check(cx, &services, true, &mut popup).await;
                    }
                    Event::Hotkey(id) => {
                        if cx.update(|cx| cx.global::<Hotkeys>().is_escape(id)) {
                            // Escape first leaves a field being typed in, then closes the popup.
                            let closed = popup.as_ref().and_then(|h| {
                                h.update(cx, |p, window, cx| {
                                    if p.typing() {
                                        p.cancel_typing(cx);
                                        false
                                    } else {
                                        window.remove_window();
                                        true
                                    }
                                })
                                .ok()
                            });
                            if closed != Some(false) {
                                popup.take();
                                cx.update(|cx| cx.global_mut::<Hotkeys>().set_escape(false));
                            }
                            continue;
                        }
                        let Some((action, with_alt)) = cx.update(|cx| cx.global::<Hotkeys>().action(id)) else { continue };
                        tracing::info!(?action, "shortcut pressed");
                        match action {
                            // With Alt in the shortcut the game makes it the advanced copy anyway.
                            Action::PriceCheck => price_check(cx, &services, with_alt, &mut popup).await,
                            Action::PriceCheckAdvanced => price_check(cx, &services, true, &mut popup).await,
                            Action::Snapshot => {
                                let saved = cx.background_executor().spawn(async { save_snapshot() }).await;
                                match saved {
                                    Ok(path) => tracing::info!(path = %path.display(), "diagnostic screenshot saved"),
                                    Err(err) => tracing::warn!(%err, "could not save a screenshot"),
                                }
                            }
                            Action::Hideout => {
                                // One key press → one chat command.
                                cx.background_executor()
                                    .spawn(async { sigil_overlay_win::chat_command("/hideout") })
                                    .await;
                            }
                        }
                    }
                    Event::OpenSettings => {
                        cx.update(gpu::need);
                        if let Some(opening) = cx.update(|cx| settings::open(cx, settings_window, services.clone())) {
                            match opening.await {
                                Ok(handle) => settings_window = Some(handle),
                                Err(err) => tracing::warn!(%err, "could not open settings"),
                            }
                        }
                    }
                    Event::UpdateReady(path) => {
                        // Never restart under an open price popup (a search may be running in it),
                        // nor while a shortcut is being chosen in the settings.
                        let popup_open = popup.as_ref().is_some_and(|h| h.update(cx, |_, _, _| ()).is_ok());
                        let recording = settings_window.as_ref().is_some_and(|h| h.update(cx, |v, _, _| v.recording()).unwrap_or(false));
                        if popup_open || recording {
                            tracing::info!("updater: one of Sigil's windows is in use, waiting for it to close");
                            let tx = update_tx.clone();
                            _update_later = Some(cx.spawn(async move |cx: &mut AsyncApp| {
                                cx.background_executor().timer(Duration::from_secs(15)).await;
                                tx.send(Event::UpdateReady(path)).ok();
                            }));
                            continue;
                        }
                        match updater::install(&path) {
                            Ok(()) => {
                                cx.update(|cx| cx.quit());
                                break;
                            }
                            Err(err) => {
                                updater::install_failed(&err);
                                std::fs::remove_file(&path).ok();
                            }
                        }
                    }
                    Event::Quit => {
                        cx.update(|cx| cx.quit());
                        break;
                    }
                }
            }
        })
        .detach();
    });
    // What was last clicked in the settings may still be on its way to the disk.
    config::finish_saves();
}
