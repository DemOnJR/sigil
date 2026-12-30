//! Settings window: a sidebar of sections (General, Trade, Overlay, Shortcuts, About) and a
//! pane of rows (label and hint on the left, control on the right). Every change is saved to
//! config.toml at once; shortcuts are re-registered at once (click one, press the keys).

use gpui::{
    AnyElement, App, Bounds, Context, Entity, FocusHandle, FontWeight, Global, IntoElement, KeyDownEvent, PathBuilder,
    Render, RetainAllImageCache, SharedString, Subscription, Window, WindowBounds, WindowHandle, WindowOptions, canvas, div,
    fill, point, prelude::*, px, rgb, size,
};

use crate::Services;
use crate::config::{Config, PopupMode, PriceUnit};
use crate::hotkeys::{self, Action, Hotkeys};

/// The live configuration, shared by everything on the UI thread.
pub struct Settings(pub Config);

impl Global for Settings {}

const BG: u32 = 0x0b0b0f;
const SURFACE: u32 = 0x131318;
const BORDER: u32 = 0x27272a;
const TEXT: u32 = 0xfafafa;
const MUTED: u32 = 0xa1a1aa;
const ACCENT: u32 = 0xf2c14e;
const DANGER: u32 = 0xe5484d;

/// How far the player is with "Uninstall Sigil".
#[derive(Clone, Copy, PartialEq)]
enum Uninstall {
    No,
    /// Pressed once: asked whether they are sure.
    Asked,
    Working,
}

pub struct SettingsView {
    focus: FocusHandle,
    recording: Option<Action>,
    notice: Option<(SharedString, bool)>,
    services: Services,
    league_open: bool,
    status_open: bool,
    uninstall: Uninstall,
    /// Why Sigil is still there after "Remove everything".
    uninstall_failed: Option<SharedString>,
    section: Section,
    /// Where the page on the right is scrolled to.
    scroll: gpui::ScrollHandle,
    /// Pictures of the Divine, Exalted and Chaos Orbs, once loaded.
    orbs: [Option<std::path::PathBuf>; 3],
    _orbs_task: Option<gpui::Task<()>>,
    /// Those pictures decoded, let go with the window.
    pictures: Entity<RetainAllImageCache>,
    /// Ends a recording when another window comes to the front.
    _activation: Subscription,
}

/// The sidebar's sections.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Section {
    General,
    Trade,
    Overlay,
    Shortcuts,
    Credits,
    About,
}

impl Section {
    const ALL: [Section; 6] =
        [Section::General, Section::Trade, Section::Overlay, Section::Shortcuts, Section::Credits, Section::About];

    fn label(self) -> &'static str {
        match self {
            Section::General => "General",
            Section::Trade => "Trade",
            Section::Overlay => "Overlay",
            Section::Shortcuts => "Shortcuts",
            Section::Credits => "Credits",
            Section::About => "About",
        }
    }

    fn blurb(self) -> &'static str {
        match self {
            Section::General => "League and how prices are written.",
            Section::Trade => "The live trade search behind the price popup.",
            Section::Overlay => "Prices drawn on top of the game.",
            Section::Shortcuts => "Click a shortcut, then press the new keys.",
            Section::Credits => "The people and projects Sigil is built on.",
            Section::About => "Sigil is free and open source (MIT).",
        }
    }
}

/// Open the settings window, or bring the open one to the front.
pub fn open(
    cx: &mut App,
    existing: Option<WindowHandle<SettingsView>>,
    services: Services,
) -> Option<gpui::Task<anyhow::Result<WindowHandle<SettingsView>>>> {
    if let Some(handle) = existing {
        if handle.update(cx, |_, window, _| window.activate_window()).is_ok() {
            return None;
        }
    }
    let bounds = Bounds::centered(None, size(px(720.), px(520.)), cx);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        window_min_size: Some(size(px(640.), px(440.))),
        is_resizable: true,
        is_minimizable: true,
        // No Windows title bar: the app's own header carries the name and the window buttons.
        titlebar: Some(gpui::TitlebarOptions { title: Some(TITLE.into()), appears_transparent: true, traffic_light_position: None }),
        // Which menu entry the window belongs to, for its icon in the dock.
        app_id: cfg!(target_os = "linux").then(|| "sigil-poe2".to_owned()),
        window_decorations: cfg!(target_os = "linux").then_some(gpui::WindowDecorations::Client),
        ..Default::default()
    };
    let opened = cx.open_window(options, |window, cx| {
        window.set_window_title(TITLE);
        // Never leave the shortcuts released if the window closes mid-recording.
        window.on_window_should_close(cx, |_, cx| {
            reapply(cx);
            true
        });
        cx.new(|cx| {
            let focus = cx.focus_handle();
            window.focus(&focus, cx);
            let s = services.clone();
            let orbs_task = cx.spawn(async move |this, cx| {
                let (api, league) = (s.api.clone(), s.league());
                let found = s.run(async move { api.orb_icons(&league, &crate::config::dir()).await }).await;
                if let Some(orbs) = found {
                    this.update(cx, |v: &mut SettingsView, cx| {
                        v.orbs = orbs;
                        cx.notify();
                    })
                    .ok();
                }
            });
            // Going back to the game in the middle of a recording must not leave it without
            // its shortcuts.
            let activation = cx.observe_window_activation(window, |v: &mut SettingsView, window, cx| {
                if !window.is_window_active() {
                    v.end_recording(cx);
                }
            });
            SettingsView {
                focus,
                recording: None,
                notice: None,
                uninstall: Uninstall::No,
                uninstall_failed: None,
                services,
                league_open: false,
                status_open: false,
                section: Section::General,
                scroll: gpui::ScrollHandle::new(),
                orbs: [None, None, None],
                _orbs_task: Some(orbs_task),
                pictures: RetainAllImageCache::new(cx),
                _activation: activation,
            }
        })
    });
    Some(opened)
}

/// The settings window's title; the shortcuts are not held while it is in front.
pub const TITLE: &str = "Sigil settings";

/// Register the shortcuts from the current settings; returns the problems found.
pub fn reapply(cx: &mut App) -> Vec<String> {
    let config = cx.global::<Settings>().0.clone();
    sigil_overlay_win::set_alt_click_enabled(config.price_check_alt_click);
    cx.update_global::<Hotkeys, _>(|hotkeys, _| hotkeys.apply(&config))
}

impl SettingsView {
    /// Whether the player is choosing a shortcut right now.
    pub fn recording(&self) -> bool {
        self.recording.is_some()
    }

    fn start_recording(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        // Release every shortcut so the keys reach this window instead of triggering actions.
        cx.update_global::<Hotkeys, _>(|hotkeys, _| hotkeys.suspend());
        self.recording = Some(action);
        self.notice = Some(("Press the new key combination · Esc cancels · Backspace clears".into(), false));
        window.focus(&self.focus, cx);
        cx.notify();
    }

    /// Leave a recording without a new key: the shortcuts released for it are taken again.
    fn end_recording(&mut self, cx: &mut Context<Self>) {
        if self.recording.take().is_none() {
            return;
        }
        let problems = reapply(cx);
        self.notice = (!problems.is_empty()).then(|| (problems.join("\n").into(), true));
        cx.notify();
    }

    fn on_key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let Some(action) = self.recording else { return };
        let ks = &event.keystroke;
        let plain = !ks.modifiers.control && !ks.modifiers.alt && !ks.modifiers.shift && !ks.modifiers.platform;
        let new_spec = match ks.key.as_str() {
            "escape" if plain => None,
            "backspace" | "delete" if plain => Some(String::new()),
            "control" | "alt" | "shift" | "platform" | "super" | "win" | "function" => return,
            _ => match hotkeys::spec_from_keystroke(ks) {
                Some(spec) => Some(spec),
                None => {
                    self.notice = Some((format!("“{}” can't be used as a global shortcut, try another key", ks.key).into(), true));
                    cx.notify();
                    return;
                }
            },
        };
        self.recording = None;
        if let Some(spec) = new_spec {
            cx.update_global::<Settings, _>(|s, _| {
                *action.spec_mut(&mut s.0) = spec.clone();
                s.0.save();
            });
            let hint = if !spec.is_empty() && !spec.contains('+') && !spec.starts_with('F') {
                " · Note: a single key without Ctrl/Alt/Shift is taken from the game while Sigil runs."
            } else {
                ""
            };
            self.notice = Some((format!("{} → {}{hint}", action.label(), hotkeys::display(&spec)).into(), false));
        } else {
            self.notice = None;
        }
        let problems = reapply(cx);
        if !problems.is_empty() {
            self.notice = Some((problems.join("\n").into(), true));
        }
        cx.notify();
    }

    fn choose_league(&mut self, choice: String, cx: &mut Context<Self>) {
        cx.update_global::<Settings, _>(|s, _| {
            s.0.league = choice.clone();
            s.0.save();
        });
        self.services.set_league(&choice);
        self.league_open = false;
        self.notice = Some((format!("League → {}", self.services.league()).into(), false));
        cx.notify();
    }
}

impl SettingsView {
    fn update(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut Config)) {
        cx.update_global::<Settings, _>(|s, _| {
            f(&mut s.0);
            s.0.save();
        });
        cx.notify();
    }

    // ----- building blocks -------------------------------------------------------------

    /// One setting: label and a one-line hint on the left, the control on the right.
    fn row(label: &str, hint: impl Into<SharedString>, control: impl IntoElement) -> gpui::Div {
        div()
            .flex()
            .items_center()
            .justify_between()
            .gap_4()
            .min_h(px(56.))
            .flex_shrink_0()
            .py_2()
            .px_4()
            .border_b_1()
            .border_color(rgb(BORDER))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .min_w(px(0.))
                    .flex_1()
                    .child(div().text_sm().text_color(rgb(TEXT)).child(label.to_owned()))
                    .child(div().text_xs().text_color(rgb(MUTED)).child(hint.into())),
            )
            .child(div().flex_shrink_0().child(control))
    }

    /// A card holding rows, like a shadcn card.
    fn card(rows: Vec<AnyElement>) -> gpui::Div {
        // Every row draws a line under itself; the last one's would double the card's own
        // border, so the rows sit one pixel lower than the card is tall and it is cut off.
        div()
            .rounded_lg()
            .border_1()
            .border_color(rgb(BORDER))
            .bg(rgb(SURFACE))
            .overflow_hidden()
            .child(div().flex().flex_col().mb(px(-1.)).children(rows))
    }

    fn toggle(id: &'static str, on: bool, cx: &mut Context<Self>, flip: fn(&mut Config)) -> impl IntoElement {
        div()
            .id(id)
            .w(px(36.))
            .h(px(20.))
            .rounded_full()
            .p(px(2.))
            .flex()
            .cursor_pointer()
            .when(on, |d| d.justify_end())
            .bg(rgb(if on { ACCENT } else { BORDER }))
            .child(div().size(px(16.)).rounded_full().bg(rgb(if on { BG } else { MUTED })))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.update(cx, flip);
                match id {
                    "alt-click" => {
                        reapply(cx);
                    }
                    "auto-update" => crate::updater::set_auto(cx.global::<Settings>().0.auto_update),
                    "start-windows" => crate::updater::set_autostart(cx.global::<Settings>().0.start_with_windows),
                    "screen-share" => crate::overlay::set_visible_on_screen_share(cx.global::<Settings>().0.visible_on_screen_share),
                    _ => {}
                }
            }))
    }

    /// Segmented control: one chip per option, the chosen one in gold.
    fn segmented<T: Copy + PartialEq + 'static>(
        &self,
        options: &[(T, &'static str)],
        current: T,
        cx: &mut Context<Self>,
        set: fn(&mut Config, T),
    ) -> impl IntoElement {
        div().flex().p(px(2.)).gap(px(2.)).rounded_md().bg(rgb(BG)).border_1().border_color(rgb(BORDER)).children(
            options.iter().map(|&(value, label)| {
                let on = value == current;
                div()
                    .id(label)
                    .px_2p5()
                    .py(px(3.))
                    .rounded_sm()
                    .text_xs()
                    .cursor_pointer()
                    .text_color(rgb(if on { BG } else { MUTED }))
                    .when(on, |d| d.bg(rgb(ACCENT)))
                    .when(!on, |d| d.hover(|s| s.text_color(rgb(TEXT))))
                    .on_click(cx.listener(move |this, _, _, cx| this.update(cx, |c| set(c, value))))
                    .child(label)
            }),
        )
    }

    /// The currency of the price labels: ALL (each price in the currency that suits it), then
    /// one button per orb with its picture. An orb whose picture is not here yet shows its name.
    fn unit_buttons(&self, options: &[(PriceUnit, &'static str)], current: PriceUnit, cx: &mut Context<Self>) -> impl IntoElement {
        div().flex().p(px(2.)).gap(px(2.)).rounded_md().bg(rgb(BG)).border_1().border_color(rgb(BORDER)).children(options.iter().map(|&(value, label)| {
            let on = value == current;
            let picture = match value {
                PriceUnit::Auto => None,
                PriceUnit::Divine => self.orbs[0].clone(),
                PriceUnit::Exalted => self.orbs[1].clone(),
                PriceUnit::Chaos => self.orbs[2].clone(),
            };
            let button = div()
                .id(label)
                .flex()
                .items_center()
                .justify_center()
                .h(px(26.))
                .min_w(px(32.))
                .px_1p5()
                .rounded_sm()
                .text_xs()
                .cursor_pointer()
                .text_color(rgb(if on { TEXT } else { MUTED }))
                .when(on, |d| d.bg(rgb(BORDER)))
                .when(!on, |d| d.opacity(0.7).hover(|s| s.opacity(0.9)))
                .on_click(cx.listener(move |this, _, _, cx| this.update(cx, |c| c.price_unit = value)));
            match picture {
                Some(file) => button.child(gpui::img(file).size(px(20.))),
                None => button.child(if value == PriceUnit::Auto { "ALL" } else { label }),
            }
        }))
    }

    /// A dropdown button; its options open as a list under the row.
    fn dropdown_button(id: &'static str, label: String, open: bool) -> gpui::Stateful<gpui::Div> {
        div()
            .id(id)
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .min_w(px(220.))
            .px_3()
            .py(px(6.))
            .rounded_md()
            .border_1()
            .border_color(rgb(if open { ACCENT } else { BORDER }))
            .bg(rgb(BG))
            .text_sm()
            .text_color(rgb(TEXT))
            .cursor_pointer()
            .hover(|s| s.border_color(rgb(MUTED)))
            .child(label)
            .child(chevron(open))
    }

    fn dropdown_list(items: Vec<AnyElement>) -> gpui::Div {
        div()
            .mx_4()
            .my_2()
            .flex()
            .flex_col()
            .py_1()
            .rounded_md()
            .border_1()
            .border_color(rgb(BORDER))
            .bg(rgb(BG))
            .children(items)
    }

    fn option(id: impl Into<gpui::ElementId>, text: String, selected: bool) -> gpui::Stateful<gpui::Div> {
        div()
            .id(id)
            .px_3()
            .py(px(5.))
            .text_sm()
            .text_color(rgb(if selected { ACCENT } else { TEXT }))
            .cursor_pointer()
            .hover(|s| s.bg(rgb(SURFACE)))
            .child(text)
    }

    // ----- sections --------------------------------------------------------------------

    fn general(&mut self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let config = cx.global::<Settings>().0.clone();
        let leagues = self.services.leagues.read().unwrap().clone();
        let current = crate::current_league(&leagues);
        let label = if config.league.is_empty() {
            format!("Current · {}", current.clone().unwrap_or_else(|| "loading…".into()))
        } else {
            config.league.clone()
        };
        let open = self.league_open;
        let league = Self::dropdown_button("league", label, open).on_click(cx.listener(|this, _, _, cx| {
            this.league_open = !this.league_open;
            cx.notify();
        }));
        let mut rows = vec![Self::row("League", "Prices and trade searches use this league.", league).into_any_element()];
        if open {
            let mut options: Vec<(String, String)> =
                vec![(String::new(), format!("Current league (automatic){}", current.map(|c| format!(" · {c}")).unwrap_or_default()))];
            options.extend(leagues.into_iter().map(|l| (l.clone(), l)));
            let items = options
                .into_iter()
                .enumerate()
                .map(|(i, (value, text))| {
                    let selected = value == config.league;
                    Self::option(("league-option", i), text, selected)
                        .on_click(cx.listener(move |this, _, _, cx| this.choose_league(value.clone(), cx)))
                        .into_any_element()
                })
                .collect();
            rows.push(Self::dropdown_list(items).into_any_element());
        }
        let units: Vec<(PriceUnit, &'static str)> = PriceUnit::ALL.iter().map(|u| (*u, u.label())).collect();
        let hint = match config.price_unit {
            PriceUnit::Auto => "Exalted up to 100, divine above: 75E, .7D, 2.7D",
            PriceUnit::Divine => "Everything in divine: .12D, 2.7D",
            PriceUnit::Exalted => "Everything in exalted: 75E, 580E",
            PriceUnit::Chaos => "Everything in chaos: 12C, 900C",
        };
        rows.push(
            Self::row("Prices on items in", hint, self.unit_buttons(&units, config.price_unit, cx)).into_any_element(),
        );
        rows.push(
            Self::row(
                if cfg!(windows) { "Start with Windows" } else { "Start when you sign in" },
                "Starts Sigil in the tray, ready for the game.",
                Self::toggle("start-windows", config.start_with_windows, cx, |c| c.start_with_windows = !c.start_with_windows),
            )
            .into_any_element(),
        );
        rows.push(
            Self::row(
                "Update automatically",
                "Installs new builds and restarts Sigil, never while a price popup is open.",
                Self::toggle("auto-update", config.auto_update, cx, |c| c.auto_update = !c.auto_update),
            )
            .into_any_element(),
        );
        rows.push(self.update_row(cx).into_any_element());
        rows
    }

    /// "Check for updates": the button, and under it what happened last.
    fn update_row(&mut self, cx: &mut Context<Self>) -> gpui::Div {
        use crate::updater::{self, Status};
        let busy = updater::busy();
        let status = updater::status();
        let (text, bad) = match &status {
            Status::Idle => ("Checks at startup and every 30 minutes.".to_owned(), false),
            Status::Checking => ("Checking…".to_owned(), false),
            Status::UpToDate => ("Up to date".to_owned(), false),
            Status::Available(v) => (format!("A newer build is available ({})", pretty_build(v)), false),
            Status::Downloading => ("Downloading…".to_owned(), false),
            Status::Restarting => ("Restarting…".to_owned(), false),
            Status::Failed(err) => (format!("Update failed: {err}"), true),
            Status::DevBuild => ("This is a local development build; it is never replaced.".to_owned(), false),
        };
        let checked = updater::last_check().map(|t| format!(" · last checked {}", ago(t))).unwrap_or_default();
        let button = div()
            .id("check-updates")
            .px_3()
            .py(px(6.))
            .rounded_md()
            .border_1()
            .border_color(rgb(BORDER))
            .bg(rgb(BG))
            .text_sm()
            .text_color(rgb(if busy { MUTED } else { TEXT }))
            .when(!busy, |d| d.cursor_pointer().hover(|s| s.border_color(rgb(MUTED))))
            .child(if busy { "Working…" } else { "Check for updates" })
            .on_click(cx.listener(|this, _, _, cx| {
                let _ = this;
                if updater::busy() {
                    return;
                }
                updater::check_now();
                // Redraw while the check runs.
                cx.spawn(async move |this, cx| {
                    loop {
                        cx.background_executor().timer(std::time::Duration::from_millis(400)).await;
                        let more = this.update(cx, |_, cx| {
                            cx.notify();
                            updater::busy()
                        });
                        if !more.unwrap_or(false) {
                            break;
                        }
                    }
                })
                .detach();
                cx.notify();
            }));
        let hint: SharedString = format!("{text}{checked}").into();
        let mut row = Self::row("Check for updates", hint, button);
        if bad {
            row = row.text_color(rgb(DANGER));
        }
        row
    }

    fn trade(&mut self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let config = cx.global::<Settings>().0.clone();
        let open = self.status_open;
        let status = Self::dropdown_button("status", config.trade_status.label().to_owned(), open).on_click(cx.listener(
            |this, _, _, cx| {
                this.status_open = !this.status_open;
                cx.notify();
            },
        ));
        let mut rows = vec![
            Self::row("Live trade search", "Searches the official trade site from your PC. Applies after a restart.", {
                Self::toggle("trade-search", config.trade_search, cx, |c| c.trade_search = !c.trade_search)
            })
            .into_any_element(),
            Self::row("Listings to show", "The default; the popup can change it per search.", status).into_any_element(),
        ];
        if open {
            let items = sigil_trade::TradeStatus::ALL
                .iter()
                .map(|&s| {
                    Self::option(s.id(), s.label().to_owned(), s == config.trade_status)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.status_open = false;
                            this.update(cx, |c| c.trade_status = s);
                        }))
                        .into_any_element()
                })
                .collect();
            rows.push(Self::dropdown_list(items).into_any_element());
        }
        rows.push(
            Self::row(
                "Share price checks with other Sigil users",
                "Only prices and counts are shared, never your account",
                Self::toggle("share-checks", config.share_checks, cx, |c| c.share_checks = !c.share_checks),
            )
            .into_any_element(),
        );
        let modes: Vec<(PopupMode, &'static str)> = PopupMode::ALL.iter().map(|m| (*m, m.label())).collect();
        rows.push(
            Self::row(
                "Mod values",
                "How each mod's Min is prefilled: the roll itself, 90% or 50% of it, or just present.",
                self.segmented(&modes, config.popup_mode, cx, |c, m| c.popup_mode = m),
            )
            .into_any_element(),
        );
        rows
    }

    fn overlay(&mut self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let config = cx.global::<Settings>().0.clone();
        let mut rows = vec![
            Self::row(
                "Prices on items",
                "Labels on items in your inventory, stash and the Ritual window. Applies after a restart.",
                Self::toggle("screen-prices", config.screen_prices, cx, |c| c.screen_prices = !c.screen_prices),
            )
            .into_any_element(),
            Self::row(
                "In the inventory",
                "Labels on the items you carry. Hover: only on the item under the mouse.",
                div().id("labels-inventory").child(self.segmented(&crate::config::Show::ALL, config.labels_inventory, cx, |c, v| {
                    c.labels_inventory = v;
                    crate::overlay::set_label_places(c);
                })),
            )
            .into_any_element(),
            Self::row(
                "On equipped items",
                "The price of your last price check on each piece of gear you wear.",
                div().id("labels-equipment").child(self.segmented(&crate::config::Show::ALL, config.labels_equipment, cx, |c, v| {
                    c.labels_equipment = v;
                    crate::overlay::set_label_places(c);
                })),
            )
            .into_any_element(),
            Self::row(
                "In the stash",
                "Labels in your own stash tabs.",
                div().id("labels-stash").child(self.segmented(&crate::config::Show::ALL, config.labels_stash, cx, |c, v| {
                    c.labels_stash = v;
                    crate::overlay::set_label_places(c);
                })),
            )
            .into_any_element(),
            Self::row(
                "In the guild stash",
                "Labels in your guild's stash tabs.",
                div().id("labels-guild").child(self.segmented(&crate::config::Show::ALL, config.labels_guild_stash, cx, |c, v| {
                    c.labels_guild_stash = v;
                    crate::overlay::set_label_places(c);
                })),
            )
            .into_any_element(),
            Self::row(
                "At merchants and other windows",
                "Labels in merchant and vendor windows, the Ritual window and any other window with items.",
                div().id("labels-other").child(self.segmented(&crate::config::Show::ALL, config.labels_other, cx, |c, v| {
                    c.labels_other = v;
                    crate::overlay::set_label_places(c);
                })),
            )
            .into_any_element(),
            Self::row(
                "Exchange rates bar",
                "A strip at the bottom of the game: a Mirror in Divine, a Divine in Exalted and Chaos. Its own button folds it.",
                Self::toggle("rates-bar", config.rates_bar, cx, |c| c.rates_bar = !c.rates_bar),
            )
            .into_any_element(),
            Self::row(
                "Price check on hover",
                "Searches for rare gear, tablets and waystones as soon as the mouse is on them. Uses up trade searches; off, only your shortcut does.",
                Self::toggle("hover-prices", config.hover_prices, cx, |c| c.hover_prices = !c.hover_prices),
            )
            .into_any_element(),
            Self::row(
                "Show on screen share",
                "Discord, OBS and recordings see the prices on your items. Off hides them from every capture.",
                Self::toggle("screen-share", config.visible_on_screen_share, cx, |c| {
                    c.visible_on_screen_share = !c.visible_on_screen_share
                }),
            )
            .into_any_element(),
        ];
        // X11 has no way to keep a window out of captures, so there is nothing to switch.
        if cfg!(target_os = "linux") {
            rows.pop();
        }
        rows
    }

    fn shortcuts(&mut self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let config = cx.global::<Settings>().0.clone();
        let mut rows: Vec<AnyElement> = Action::ALL
            .iter()
            .map(|&action| {
                let spec = action.spec(&config).to_owned();
                let recording = self.recording == Some(action);
                let chip = if recording {
                    key_chip_row(vec!["Press keys…".to_owned()], true)
                } else if spec.is_empty() {
                    key_chip_row(vec!["Not set".to_owned()], false).opacity(0.6)
                } else {
                    key_chip_row(hotkeys::display(&spec).split(" + ").map(str::to_owned).collect(), false)
                };
                let control = div()
                    .id(action.label())
                    .cursor_pointer()
                    .rounded_md()
                    .p_1()
                    .hover(|s| s.bg(rgb(BG)))
                    .on_click(cx.listener(move |this, _, window, cx| this.start_recording(action, window, cx)))
                    .child(chip);
                Self::row(action.label(), action_hint(action), control).into_any_element()
            })
            .collect();
        rows.push(
            Self::row(
                "Also price check with Alt + left click",
                "The click itself is kept from the game, so the item isn't picked up.",
                Self::toggle("alt-click", config.price_check_alt_click, cx, |c| c.price_check_alt_click = !c.price_check_alt_click),
            )
            .into_any_element(),
        );
        rows
    }

    /// "Uninstall Sigil": asks once more, then removes everything.
    fn uninstall_row(&self, cx: &mut Context<Self>) -> gpui::Div {
        let button = |id: &'static str, text: &'static str, color: u32| {
            div()
                .id(id)
                .px_3()
                .py(px(6.))
                .rounded_md()
                .border_1()
                .border_color(rgb(BORDER))
                .bg(rgb(BG))
                .text_sm()
                .text_color(rgb(color))
                .cursor_pointer()
                .hover(|s| s.border_color(rgb(MUTED)))
                .child(text)
        };
        let to = |state: Uninstall| {
            cx.listener(move |this: &mut Self, _: &gpui::ClickEvent, _: &mut Window, cx: &mut Context<Self>| {
                this.uninstall = state;
                this.uninstall_failed = None;
                cx.notify();
            })
        };
        match self.uninstall {
            Uninstall::No => Self::row(
                "Uninstall Sigil",
                self.uninstall_failed.clone().unwrap_or("Removes the program, its settings and every other file of it.".into()),
                button("uninstall", "Uninstall", TEXT).on_click(to(Uninstall::Asked)),
            )
            .when(self.uninstall_failed.is_some(), |row| row.text_color(rgb(DANGER))),
            Uninstall::Asked => Self::row(
                "Uninstall Sigil?",
                "Your settings go too. This can't be undone.",
                div().flex().flex_none().gap_2().child(button("uninstall-no", "Keep it", TEXT).on_click(to(Uninstall::No))).child(
                    button("uninstall-yes", "Remove everything", DANGER).on_click(cx.listener(|this, _, _, cx| {
                        this.uninstall = Uninstall::Working;
                        cx.notify();
                        // Comes back only when it did not work, or the password was not given.
                        let work = cx.background_executor().spawn(async { crate::uninstall::run().to_string() });
                        cx.spawn(async move |this, cx| {
                            let err = work.await;
                            this.update(cx, |this, cx| {
                                this.uninstall = Uninstall::No;
                                this.uninstall_failed = Some(format!("Not removed: {err}").into());
                                cx.notify();
                            })
                            .ok();
                        })
                        .detach();
                    })),
                ),
            ),
            Uninstall::Working => Self::row("Uninstall Sigil", "Removing…", div()),
        }
    }

    /// Who and what Sigil owes something to: the same list as "Credits" in the README.
    fn credits() -> Vec<AnyElement> {
        let mut rows: Vec<(&str, &str, &str, &str)> = vec![
            ("Sigil", "Made by DemOnJR and everyone who contributes on GitHub.", "Contributors", "https://github.com/DemOnJR/sigil/graphs/contributors"),
            ("Grinding Gear Games", "Path of Exile 2, its Currency Exchange prices and the official trade site.", "pathofexile2.com", "https://pathofexile2.com"),
            ("poe.ninja", "Prices of items the Currency Exchange trades little or not at all.", "poe.ninja", "https://poe.ninja/poe2"),
            ("poe2pricer", "Stash tab layouts, map modifiers and feature ideas. By saxe78, MIT.", "GitHub", "https://github.com/saxe78/poe2pricer"),
            ("Exiled Exchange 2", "Rules for what a price check asks for, and the anoint recipes. MIT, © 2020 Alexander Drozdov.", "GitHub", "https://github.com/Kvan7/Exiled-Exchange-2"),
            ("poe2db", "Facts about modifiers, crafting and anoints.", "poe2db.tw", "https://poe2db.tw"),
            ("PoE Overlay II", "Feature ideas.", "", ""),
            ("GPUI", "Draws Sigil's windows. By Zed Industries, Apache 2.0.", "gpui.rs", "https://gpui.rs"),
        ];
        if cfg!(target_os = "linux") {
            rows.push(("Tesseract", "Reads item names on the screen on Linux. Apache 2.0.", "GitHub", "https://github.com/tesseract-ocr/tesseract"));
        }
        rows.push(("Supporters", "Sponsors pay for the server that fetches the prices every hour.", "Sponsor", "https://github.com/sponsors/DemOnJR"));
        rows.into_iter()
            .map(|(name, what, text, url)| {
                Self::row(name, what, div().flex_none().when(!url.is_empty(), |d| d.child(link(name, text, url)))).into_any_element()
            })
            .collect()
    }

    fn about(&mut self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let config_path = crate::config::dir().join("config.toml");
        vec![
            Self::row("Version", format!("Sigil {} · build {}", env!("CARGO_PKG_VERSION"), pretty_build(crate::updater::BUILD)), div())
                .into_any_element(),
            Self::row(
                "Links",
                "Website and source code.",
                div()
                    .flex()
                    .gap_4()
                    .child(link("site", "poe2.pbcv.dev", "https://poe2.pbcv.dev"))
                    .child(link("source", "GitHub", "https://github.com/DemOnJR/sigil")),
            )
            .into_any_element(),
            Self::row("Settings file", config_path.display().to_string(), div()).into_any_element(),
            self.uninstall_row(cx).into_any_element(),
            div()
                .px_4()
                .py_3()
                .text_xs()
                .text_color(rgb(MUTED))
                .child(
                    "Sigil isn't affiliated with or endorsed by Grinding Gear Games. Path of Exile is a trademark of \
                     Grinding Gear Games. Sigil never reads or changes game memory and sends one action per key press.",
                )
                .into_any_element(),
        ]
    }

    fn nav_item(&self, section: Section, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let on = self.section == section;
        div()
            .id(section.label())
            .flex()
            .items_center()
            .gap_2p5()
            .px_3()
            .py(px(7.))
            .rounded_md()
            .text_sm()
            .cursor_pointer()
            .text_color(rgb(if on { TEXT } else { MUTED }))
            .when(on, |d| d.bg(rgb(SURFACE)))
            .hover(|s| s.text_color(rgb(TEXT)))
            .child(section_icon(section, on))
            .child(section.label())
            .on_click(cx.listener(move |this, _, _, cx| {
                // The chip waiting for keys is not on the other page.
                if this.section != section {
                    this.end_recording(cx);
                }
                this.section = section;
                this.league_open = false;
                this.status_open = false;
                cx.notify();
            }))
    }
}

/// `abc1234-202612171530` → `abc1234 · 2026-12-17 15:30 UTC`; a local build is just "local".
fn pretty_build(build: &str) -> String {
    match build.split_once('-') {
        Some((sha, t)) if t.len() == 12 && t.bytes().all(|b| b.is_ascii_digit()) => {
            format!("{sha} · {}-{}-{} {}:{} UTC", &t[0..4], &t[4..6], &t[6..8], &t[8..10], &t[10..12])
        }
        _ if build == "dev" => "local".to_owned(),
        _ => build.to_owned(),
    }
}

fn ago(t: std::time::SystemTime) -> String {
    let secs = t.elapsed().unwrap_or_default().as_secs();
    match secs {
        0..=59 => "just now".to_owned(),
        60..=3599 => format!("{} min ago", secs / 60),
        _ => format!("{} h ago", secs / 3600),
    }
}

fn action_hint(action: Action) -> &'static str {
    match action {
        Action::PriceCheck => "Hover an item in the game and press it.",
        Action::PriceCheckAdvanced => "Same, with the advanced copy (mod tiers and ranges).",
        Action::Hideout => "Types /hideout in chat: one key press, one command.",
        Action::Snapshot => "Saves the game picture to the diagnostics folder.",
    }
}

/// Keys as small keycaps: `Alt` `E`.
fn key_chip_row(keys: Vec<String>, active: bool) -> gpui::Div {
    div().flex().items_center().gap_1().children(keys.into_iter().map(move |k| {
        div()
            .min_w(px(24.))
            .px_2()
            .py(px(2.))
            .flex()
            .justify_center()
            .rounded(px(5.))
            .border_1()
            .border_b_2()
            .border_color(rgb(if active { ACCENT } else { BORDER }))
            .bg(rgb(BG))
            .text_xs()
            .font_weight(FontWeight::MEDIUM)
            .text_color(rgb(if active { ACCENT } else { TEXT }))
            .child(k)
    }))
}

fn chevron(open: bool) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |b, _, window, _| {
            let at = |x: f32, y: f32| point(b.origin.x + b.size.width * x, b.origin.y + b.size.height * y);
            let (a, m) = if open { (0.65, 0.35) } else { (0.35, 0.65) };
            let mut v = PathBuilder::stroke(px(1.4));
            v.move_to(at(0.15, a));
            v.line_to(at(0.5, m));
            v.line_to(at(0.85, a));
            if let Ok(path) = v.build() {
                window.paint_path(path, rgb(MUTED));
            }
        },
    )
    .size(px(10.))
}

/// A word that opens a page in the browser.
fn link(id: &'static str, text: &'static str, url: &'static str) -> impl IntoElement {
    div()
        .id(id)
        .text_sm()
        .text_color(rgb(ACCENT))
        .cursor_pointer()
        .hover(|s| s.underline())
        .child(text)
        .on_click(move |_, _, cx: &mut App| cx.open_url(url))
}

/// Small line icons for the sidebar, painted (no icon font).
fn section_icon(section: Section, on: bool) -> impl IntoElement {
    let color = rgb(if on { ACCENT } else { MUTED });
    canvas(
        |_, _, _| (),
        move |b, _, window, _| {
            let at = |x: f32, y: f32| point(b.origin.x + b.size.width * x, b.origin.y + b.size.height * y);
            let mut p = PathBuilder::stroke(px(1.3));
            let mut line = |pts: &[(f32, f32)]| {
                p.move_to(at(pts[0].0, pts[0].1));
                for &(x, y) in &pts[1..] {
                    p.line_to(at(x, y));
                }
            };
            match section {
                // Sliders.
                Section::General => {
                    for (y, k) in [(0.22, 0.32), (0.5, 0.68), (0.78, 0.45)] {
                        line(&[(0.08, y), (0.92, y)]);
                        line(&[(k, y - 0.12), (k, y + 0.12)]);
                    }
                }
                // Two opposite arrows.
                Section::Trade => {
                    line(&[(0.1, 0.32), (0.9, 0.32), (0.7, 0.14)]);
                    line(&[(0.9, 0.68), (0.1, 0.68), (0.3, 0.86)]);
                }
                // A frame with a price tag in the corner.
                Section::Overlay => {
                    line(&[(0.08, 0.12), (0.92, 0.12), (0.92, 0.88), (0.08, 0.88), (0.08, 0.12)]);
                    line(&[(0.5, 0.88), (0.5, 0.58), (0.92, 0.58)]);
                }
                // A keycap.
                Section::Shortcuts => {
                    line(&[(0.1, 0.2), (0.9, 0.2), (0.9, 0.8), (0.1, 0.8), (0.1, 0.2)]);
                    line(&[(0.32, 0.62), (0.68, 0.62)]);
                }
                // A heart.
                Section::Credits => {
                    line(&[
                        (0.5, 0.9), (0.1, 0.48), (0.08, 0.28), (0.2, 0.14), (0.36, 0.14), (0.5, 0.3),
                        (0.64, 0.14), (0.8, 0.14), (0.92, 0.28), (0.9, 0.48), (0.5, 0.9),
                    ]);
                }
                // The Sigil diamond.
                Section::About => {
                    line(&[(0.5, 0.06), (0.94, 0.5), (0.5, 0.94), (0.06, 0.5), (0.5, 0.06)]);
                    line(&[(0.5, 0.36), (0.64, 0.5), (0.5, 0.64), (0.36, 0.5), (0.5, 0.36)]);
                }
            }
            if let Ok(path) = p.build() {
                window.paint_path(path, color);
            }
        },
    )
    .size(px(14.))
}

/// The Sigil mark (see icon.rs), drawn as vectors for the title row.
fn sigil_mark(side: f32) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |b, _, window, _| {
            let s = b.size.width;
            let c = point(b.origin.x + s * 0.5, b.origin.y + s * 0.5);
            window.paint_quad(fill(b, rgb(0x121218)).corner_radii(s * 0.17));
            // Unit coordinates of the mark (-1..1 across), as in icon.rs.
            let at = |x: f32, y: f32| point(c.x + s * 0.5 * x, c.y + s * 0.5 * y);
            let fill_poly = |pts: &[(f32, f32)], sign: f32, window: &mut Window| {
                let mut p = PathBuilder::fill();
                p.move_to(at(pts[0].0 * sign, pts[0].1 * sign));
                for q in &pts[1..] {
                    p.line_to(at(q.0 * sign, q.1 * sign));
                }
                p.close();
                if let Ok(path) = p.build() {
                    window.paint_path(path, rgb(ACCENT));
                }
            };
            // The upper-left chevron; the lower-right one is the same turned half round.
            const CHEVRON: [(f32, f32); 8] =
                [(0.345, -0.455), (0.0, -0.8), (-0.8, 0.0), (-0.455, 0.345), (-0.315, 0.205), (-0.52, 0.0), (0.0, -0.52), (0.205, -0.315)];
            fill_poly(&CHEVRON, 1.0, window);
            fill_poly(&CHEVRON, -1.0, window);
            fill_poly(&[(0.0, -0.24), (0.24, 0.0), (0.0, 0.24), (-0.24, 0.0)], 1.0, window);
        },
    )
    .size(px(side))
}

impl Render for SettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let section = self.section;
        // Minimise, maximise or restore, close: Windows' own glyphs, and Windows is told which
        // is which so snap layouts and the usual clicks work on them.
        let maximized = window.is_maximized();
        let control = |id: &'static str, glyph: &'static str, area: gpui::WindowControlArea, close: bool| {
            div()
                .id(id)
                .w(px(40.))
                .h(px(30.))
                .flex()
                .items_center()
                .justify_center()
                .rounded_md()
                .when(cfg!(windows), |s| s.font_family("Segoe Fluent Icons"))
                // Windows acts on these areas by itself, other systems do not.
                .when(!cfg!(windows), |s| {
                    s.on_click(move |_, window, cx| match area {
                        gpui::WindowControlArea::Max => window.zoom_window(),
                        _ => {
                            reapply(cx);
                            window.remove_window();
                        }
                    })
                })
                .text_size(px(10.))
                .text_color(rgb(MUTED))
                .hover(move |s| if close { s.bg(rgb(0xc42b1c)).text_color(rgb(0xffffff)) } else { s.bg(rgb(SURFACE)).text_color(rgb(TEXT)) })
                // Over the header's drag area: without this the header is found first under
                // the mouse and a click on a button only drags the window.
                .occlude()
                .window_control_area(area)
                .child(glyph)
        };
        // Minimise, maximise, restore, close.
        let glyphs = if cfg!(windows) { ["\u{e921}", "\u{e922}", "\u{e923}", "\u{e8bb}"] } else { ["\u{2013}", "\u{25a1}", "\u{25a3}", "\u{00d7}"] };
        let controls = div()
            .flex()
            .items_center()
            .gap_0p5()
            // No click handlers of our own: Windows acts on the press and release itself, and a
            // handler here would take the press away from it (closing goes through
            // `on_window_should_close`, like the old title bar's button).
            // Sigil lives in the tray, not on the taskbar: minimising closes this window too, and
            // the tray icon opens it again.
            .child(control("win-min", glyphs[0], gpui::WindowControlArea::Close, false))
            .child(control("win-max", if maximized { glyphs[2] } else { glyphs[1] }, gpui::WindowControlArea::Max, false))
            .child(control("win-close", glyphs[3], gpui::WindowControlArea::Close, true));
        let rows = match section {
            Section::General => self.general(cx),
            Section::Trade => self.trade(cx),
            Section::Overlay => self.overlay(cx),
            Section::Shortcuts => self.shortcuts(cx),
            Section::Credits => Self::credits(),
            Section::About => self.about(cx),
        };
        let sidebar = div()
            .w(px(184.))
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap_0p5()
            .p_3()
            .border_r_1()
            .border_color(rgb(BORDER))
            .children({
                let mut items = Vec::new();
                for s in Section::ALL {
                    items.push(self.nav_item(s, cx));
                }
                items
            });
        let pane = div()
            .id("pane")
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .p_6()
            .flex()
            .flex_col()
            .gap_4()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(div().text_lg().font_weight(FontWeight::SEMIBOLD).text_color(rgb(TEXT)).child(section.label()))
                    .child(div().text_sm().text_color(rgb(MUTED)).child(section.blurb())),
            )
            // The card keeps its height: a page longer than the window scrolls, it is not squeezed.
            .child(Self::card(rows).flex_shrink_0())
            .children(self.notice.clone().map(|(text, bad)| {
                div().flex_shrink_0().text_xs().text_color(rgb(if bad { DANGER } else { MUTED })).child(text)
            }));
        let pane = div().relative().flex_1().min_w(px(0.)).min_h(px(0.)).child(pane).child(crate::panel::scrollbar(self.scroll.clone()));
        div()
            .image_cache(self.pictures.clone())
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key))
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(BG))
            .font_family(crate::ui_font())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2p5()
                    .pl_4()
                    .pr_2()
                    .py_2()
                    .border_b_1()
                    .border_color(rgb(BORDER))
                    // The header is the window's title bar: drag it to move the window.
                    .window_control_area(gpui::WindowControlArea::Drag)
                    .when(!cfg!(windows), |s| s.on_mouse_down(gpui::MouseButton::Left, |_, window, _| window.start_window_move()))
                    .child(sigil_mark(22.))
                    .child(div().text_base().font_weight(FontWeight::SEMIBOLD).text_color(rgb(TEXT)).child("Sigil"))
                    .child(
                        div()
                            .px_1p5()
                            .rounded_sm()
                            .bg(rgb(SURFACE))
                            .border_1()
                            .border_color(rgb(BORDER))
                            .text_xs()
                            .text_color(rgb(MUTED))
                            .child(format!("v{} · {}", env!("CARGO_PKG_VERSION"), pretty_build(crate::updater::BUILD).split(" · ").next().unwrap_or(""))),
                    )
                    .child(div().flex_1())
                    .child(controls),
            )
            .child(div().flex_1().min_h(px(0.)).flex().child(sidebar).child(pane))
    }
}
