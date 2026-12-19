//! Sigil overlay: press the price-check hotkey over an item in Path of Exile 2 and a small
//! popup shows its price, its 7-day hourly chart and (for rares) the cheapest listings.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod api;
mod config;
mod hotkeys;
mod icon;
mod overlay;
mod panel;
mod ratebar;
mod settings;
mod startmenu;
mod tooltip;
mod upgrade;
mod updater;

use std::future::Future;
use std::sync::{Arc, OnceLock, RwLock};
use std::time::Duration;

use global_hotkey::{GlobalHotKeyEvent, HotKeyState};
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
    pub stats: Arc<OnceLock<StatIndex>>,
    league: Arc<RwLock<String>>,
    /// Leagues the price API has prices for, most active first.
    pub leagues: Arc<RwLock<Vec<String>>>,
}

impl Services {
    pub fn league(&self) -> String {
        self.league.read().unwrap().clone()
    }

    /// Switch league: an empty choice means "the current league", resolved automatically.
    pub fn set_league(&self, choice: &str) {
        let league = if choice.is_empty() {
            current_league(&self.leagues.read().unwrap()).unwrap_or_else(|| "Standard".into())
        } else {
            choice.to_owned()
        };
        tracing::info!(%league, "league selected");
        *self.league.write().unwrap() = league;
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

/// Pick the league and load the trade stat list (cached on disk for a day).
/// The current challenge league: the most active league that isn't a permanent one
/// (Standard, Hardcore) or a hardcore/solo variant.
pub fn current_league(leagues: &[String]) -> Option<String> {
    let permanent = |l: &str| {
        let l = l.to_ascii_lowercase();
        l == "standard" || l == "hardcore" || l.starts_with("hc ") || l.starts_with("hardcore ") || l.starts_with("ssf ")
    };
    leagues.iter().find(|l| !permanent(l)).or(leagues.first()).cloned()
}

async fn warm_up(services: Services, configured_league: String) {
    match services.api.meta().await {
        Ok(meta) => {
            *services.leagues.write().unwrap() = meta.leagues.clone();
            if configured_league.is_empty() {
                services.set_league("");
            }
        }
        Err(err) => tracing::warn!(%err, "price API unreachable"),
    }
    let Some(trade) = services.trade.clone() else { return };
    let path = config::dir().join("trade-stats.json");
    let fresh = std::fs::metadata(&path)
        .and_then(|m| m.modified())
        .is_ok_and(|t| t.elapsed().unwrap_or_default() < Duration::from_secs(86_400));
    let body = if fresh {
        std::fs::read_to_string(&path).ok()
    } else {
        match trade.stats_json().await {
            Ok(body) => {
                std::fs::write(&path, &body).ok();
                Some(body)
            }
            Err(err) => {
                tracing::warn!(%err, "could not load trade stats");
                std::fs::read_to_string(&path).ok()
            }
        }
    };
    if let Some(index) = body.and_then(|b| StatIndex::from_json(&b).ok()) {
        tracing::info!(stats = index.len(), "trade stat list ready");
        services.stats.set(index).ok();
    }
}


fn open_panel(
    cx: &mut App,
    item: sigil_item::Item,
    services: Services,
    anchor: Option<Anchor>,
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
            sigil_overlay_win::style_overlay(h, false);
        }
        cx.new(|cx| Panel::new(item, services, anchor, cx))
    })
}

/// Save the game's picture as PNG in `%APPDATA%\sigil\diagnostics` (Sigil's own windows are
/// excluded from captures, so the picture shows exactly what recognition sees).
fn save_snapshot() -> anyhow::Result<std::path::PathBuf> {
    let mut frame = sigil_overlay_win::capture_game().ok_or_else(|| anyhow::anyhow!("game window not found"))?;
    let dir = config::dir().join("diagnostics");
    std::fs::create_dir_all(&dir)?;
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs();
    let path = dir.join(format!("sigil-{stamp}.png"));
    let mut rgba = std::mem::take(&mut frame.bgra);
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
    // Blocking clipboard work happens off the UI thread.
    let text = cx
        .background_executor()
        .spawn(async move { sigil_overlay_win::copy_hovered_item(advanced) })
        .await;
    let Some(text) = text else {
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
        && let Some((x, y)) = sigil_overlay_win::cursor_pos()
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
            panel.replace(item, services, anchor, cx);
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
    let opening = cx.update(|cx| open_panel(cx, item, services, anchor));
    match opening.await {
        Ok(handle) => {
            tracing::info!("price check: popup opened");
            *popup = Some(handle);
        }
        Err(err) => tracing::warn!(%err, "could not open the price popup"),
    }
}

/// Everything that wakes the UI thread. A blocking thread per source forwards into one
/// channel, so the UI sleeps until something happens (no polling: zero CPU while idle).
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
        stats: Arc::new(OnceLock::new()),
        league: Arc::new(RwLock::new(if config.league.is_empty() { "Standard".into() } else { config.league.clone() })),
        leagues: Arc::new(RwLock::new(Vec::new())),
    };
    rt_handle.spawn(warm_up(services.clone(), config.league.clone()));

    // Sigil lives in the tray: closing its last window (Settings, with no price on screen)
    // must not end it. Only the tray's Quit and an update do.
    gpui_platform::application().with_quit_mode(gpui::QuitMode::Explicit).run(move |cx: &mut App| {
        let (tx, mut events) = tokio::sync::mpsc::unbounded_channel();

        // Shortcuts are registered on the UI thread, whose message loop delivers them.
        let first_run = config.first_run;
        cx.set_global(Hotkeys::new());
        panel::set_placed(config.popup_at.map(|[x, y]| (x, y)));
        cx.set_global(Settings(config));
        settings::reapply(cx);
        // The shortcuts are held only while the game or Sigil's price window is in front; in
        // any other program (and in Settings) the keys stay the user's.
        cx.spawn(async move |cx: &mut AsyncApp| {
            let mut was = None;
            loop {
                let live = sigil_overlay_win::is_game_foreground()
                    || sigil_overlay_win::own_foreground_title().is_some_and(|title| title != settings::TITLE);
                // Only a change touches the registrations (and wakes whatever watches them).
                if was != Some(live) {
                    was = Some(live);
                    cx.update(|cx| cx.global_mut::<Hotkeys>().set_live(live));
                }
                cx.background_executor().timer(Duration::from_millis(150)).await;
            }
        })
        .detach();
        {
            // The mouse hook is cheap and does nothing unless Alt+click is switched on.
            let tx = tx.clone();
            sigil_overlay_win::watch_alt_click(move || {
                tx.send(Event::AltClick).ok();
            });
        }
        {
            let tx = tx.clone();
            std::thread::Builder::new()
                .name("sigil-hotkeys".into())
                .spawn(move || {
                    while let Ok(event) = GlobalHotKeyEvent::receiver().recv() {
                        if event.state == HotKeyState::Pressed && tx.send(Event::Hotkey(event.id)).is_err() {
                            break;
                        }
                    }
                })
                .expect("hotkey thread");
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
        // A button on the taskbar (and a place under "Apps" in Task Manager): it opens the
        // settings; closing it quits.
        {
            let (open_tx, quit_tx) = (tx.clone(), tx.clone());
            sigil_overlay_win::taskbar_entry(
                move || {
                    open_tx.send(Event::OpenSettings).ok();
                },
                move || {
                    quit_tx.send(Event::Quit).ok();
                },
            );
        }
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
            ratebar::start(cx, services.clone());
        }
        tracing::info!(
            hotkey = %cx.global::<Settings>().0.hotkey_price_check,
            "Sigil ready: hover an item in Path of Exile 2 and press the price-check shortcut (change it from the tray icon)"
        );

        let update_tx = tx.clone();
        cx.spawn(async move |cx: &mut AsyncApp| {
            let _tray = tray; // keep the icon alive
            let mut popup: Option<WindowHandle<Panel>> = None;
            let mut settings_window: Option<WindowHandle<SettingsView>> = None;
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
                        let existing = settings_window.clone();
                        if let Some(opening) = cx.update(|cx| settings::open(cx, existing, services.clone())) {
                            match opening.await {
                                Ok(handle) => settings_window = Some(handle),
                                Err(err) => tracing::warn!(%err, "could not open settings"),
                            }
                        }
                    }
                    Event::UpdateReady(path) => {
                        // Never restart under an open price popup (a search may be running in it).
                        let popup_open = popup.as_ref().is_some_and(|h| h.update(cx, |_, _, _| ()).is_ok());
                        if popup_open {
                            tracing::info!("updater: a price popup is open, waiting for it to close");
                            let tx = update_tx.clone();
                            services.rt.spawn(async move {
                                tokio::time::sleep(Duration::from_secs(15)).await;
                                tx.send(Event::UpdateReady(path)).ok();
                            });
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
}
