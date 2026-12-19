//! The rates bar: a small strip at the bottom of the game with what a Mirror of Kalandra
//! costs in Divine Orbs and a Divine Orb in Exalted and Chaos Orbs. It sits left of the
//! bottom-centre button (where the hideout panel opens), is shown while the game is in
//! front, and folds down to its own button. Prices are the API's, read once a minute.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use gpui::{
    App, AppContext, AsyncApp, BorrowAppContext, Bounds, Context, InteractiveElement, IntoElement, MouseButton, ParentElement, Render, SharedString,
    Styled, Window, WindowBackgroundAppearance, WindowBounds, WindowHandle, WindowKind, WindowOptions, div, point,
    prelude::FluentBuilder, px, rgb, rgba, size,
};
use sigil_proto::item_id;

use crate::Services;
use crate::settings::Settings;

/// The strip, as shares of the game's height (its interface scales with the height): from
/// the centre of the window leftwards, right of the stash's "Highlight Items" box and left
/// of the hideout panel in the middle.
const LEFT_OF_CENTRE: f32 = 0.276;
const WIDTH: f32 = 0.248;
const TOP: f32 = 0.9545;
const HEIGHT: f32 = 0.030;

const ORBS: [&str; 4] = ["Mirror of Kalandra", "Divine Orb", "Exalted Orb", "Chaos Orb"];

#[derive(Clone, Copy, PartialEq)]
struct Rates {
    /// A Mirror of Kalandra, in Divine Orbs.
    mirror_divine: Option<f32>,
    /// A Divine Orb, in Exalted Orbs and in Chaos Orbs.
    divine_exalted: Option<f32>,
    divine_chaos: Option<f32>,
    /// Unix seconds of the oldest price among them: the bar is as fresh as that one.
    as_of: u64,
}

pub struct RateBar {
    open: bool,
    hovered: bool,
    rates: Option<Rates>,
    icons: [Option<PathBuf>; 4],
    /// Logical size of the strip when open, and of the button alone.
    full: (f32, f32),
}

/// `1,226`, `262`, `17.5`: whole numbers from 100 up, one decimal below.
fn amount(v: f32) -> String {
    if v >= 100.0 {
        let n = v.round() as u64;
        if n >= 1000 { format!("{},{:03}", n / 1000, n % 1000) } else { n.to_string() }
    } else {
        format!("{v:.1}")
    }
}

/// `just now`, `12 min ago`, `3 h ago`.
fn age(as_of: u64) -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs();
    match now.saturating_sub(as_of) / 60 {
        0 => "just now".to_owned(),
        m if m < 60 => format!("{m} min ago"),
        m => format!("{} h ago", m / 60),
    }
}

impl RateBar {
    fn orb(&self, i: usize) -> gpui::AnyElement {
        let side = px((self.full.1 * 0.62).round());
        match &self.icons[i] {
            Some(file) => gpui::img(file.clone()).size(side).flex_shrink_0().into_any_element(),
            // No picture yet: the orb's letter.
            None => div().text_color(rgb(0xc8a45a)).child(SharedString::from(&ORBS[i][..1])).into_any_element(),
        }
    }

    fn toggle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open = !self.open;
        let open = self.open;
        cx.update_global::<Settings, _>(|s, _| {
            s.0.rates_bar_open = open;
            s.0.save();
        });
        // Folded, the window is the button alone: the game keeps every click beside it.
        let w = if open { self.full.0 } else { self.full.1 * 0.7 };
        window.resize(size(px(w), px(self.full.1)));
        cx.notify();
    }
}

impl Render for RateBar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let h = self.full.1;
        let text = px((h * 0.46).round().max(10.0));
        // A bare triangle sitting on the experience bar, like the game's own small button:
        // no plate, no frame. It points up when the strip is folded away.
        let button = div()
            .id("rates-toggle")
            .w(px(h * 0.7))
            .h(px(h))
            .flex_shrink_0()
            .flex()
            .items_end()
            .justify_center()
            .text_color(rgb(0xb89a5a))
            .text_size(px((h * 0.62).round()))
            .line_height(px((h * 0.7).round()))
            .cursor_pointer()
            .hover(|s| s.text_color(rgb(0xf0d48a)))
            .child(if self.open { "\u{25bd}" } else { "\u{25b3}" })
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| this.toggle(window, cx)));
        let value = |v: Option<f32>| div().text_color(rgb(0xe6dcc2)).child(SharedString::from(v.map_or("\u{2013}".to_owned(), amount)));
        let rates = self.rates;
        let body = match (self.hovered, rates) {
            (true, Some(r)) => div().text_color(rgb(0xa39a84)).child(SharedString::from(format!("Updated {}", age(r.as_of)))),
            (_, Some(r)) => div()
                .flex()
                .items_center()
                .gap(px(h * 0.13))
                .child(self.orb(0))
                .child(value(r.mirror_divine))
                .child(self.orb(1))
                .child(div().w(px(h * 0.1)))
                .child(self.orb(1))
                .child(value(r.divine_exalted))
                .child(self.orb(2))
                .child(value(r.divine_chaos))
                .child(self.orb(3)),
            (_, None) => div().text_color(rgb(0xa39a84)).child("Loading rates"),
        };
        div()
            .id("rates-bar")
            .size_full()
            .flex()
            .items_center()
            .gap(px(h * 0.08))
            .text_size(text)
            .child(button)
            .when(self.open, |d| {
                d.child(div().h(px(h)).px(px(h * 0.18)).flex().items_center().bg(rgba(0x0b0906d0)).border_1().border_color(rgba(0x6f5c3880)).rounded_sm().child(body))
            })
    }
}

async fn read_rates(services: &Services) -> Option<Rates> {
    let league = services.league();
    let price = |name: &'static str| {
        let (api, league) = (services.api.clone(), league.clone());
        async move { api.price(&league, item_id(name)).await.ok().flatten() }
    };
    let (mirror, divine, chaos) = (price(ORBS[0]).await, price(ORBS[1]).await, price(ORBS[3]).await);
    let divine_exalted = divine.map(|d| d.exalted).filter(|v| *v > 0.0);
    let rates = Rates {
        mirror_divine: mirror.map(|m| m.divine).filter(|v| *v > 0.0),
        divine_exalted,
        divine_chaos: divine_exalted.zip(chaos.map(|c| c.exalted).filter(|v| *v > 0.0)).map(|(d, c)| d / c),
        as_of: [mirror, divine, chaos].iter().flatten().map(|p| p.as_of).min()?,
    };
    (rates.mirror_divine.is_some() || rates.divine_exalted.is_some()).then_some(rates)
}

/// Where the strip goes for a game window: (x, y, width, height) in physical pixels.
fn place(game: sigil_overlay_win::Rect) -> (i32, i32, f32, f32) {
    let h = game.height as f32;
    let x = game.x as f32 + game.width as f32 / 2.0 - h * LEFT_OF_CENTRE;
    (x.round() as i32, (game.y as f32 + h * TOP).round() as i32, h * WIDTH, h * HEIGHT)
}

fn open(cx: &mut App, game: sigil_overlay_win::Rect, open: bool) -> gpui::Task<anyhow::Result<WindowHandle<RateBar>>> {
    let scale = sigil_overlay_win::game_scale().max(0.5);
    let (x, y, w, h) = place(game);
    let full = (w / scale, h / scale);
    let width = if open { full.0 } else { full.1 * 0.7 };
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(px(x as f32 / scale), px(y as f32 / scale)), size(px(width), px(full.1))))),
        titlebar: None,
        focus: false,
        show: true,
        kind: WindowKind::PopUp,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        window_background: WindowBackgroundAppearance::Transparent,
        ..Default::default()
    };
    cx.open_window(options, move |window, cx| {
        // Like the labels' window: never closed from outside.
        window.on_window_should_close(cx, |_, _| false);
        if let Some(hwnd) = crate::hwnd(window) {
            // On top and never taking the keyboard from the game; it does take clicks.
            sigil_overlay_win::style_overlay(hwnd, false);
            sigil_overlay_win::no_frame(hwnd);
            sigil_overlay_win::place_client(hwnd, x, y);
            sigil_overlay_win::clip_to_client(hwnd);
        }
        cx.new(|_| RateBar { open, hovered: false, rates: None, icons: [None, None, None, None], full })
    })
}

/// Keep the bar beside the game for as long as the app runs.
pub fn start(cx: &mut App, services: Services) {
    cx.spawn(async move |cx: &mut AsyncApp| {
        let mut bar: Option<(WindowHandle<RateBar>, sigil_overlay_win::Rect)> = None;
        let mut shown = false;
        let mut read_at: Option<Instant> = None;
        let mut rates: Option<Rates> = None;
        let mut icons: [Option<PathBuf>; 4] = [None, None, None, None];
        loop {
            cx.background_executor().timer(Duration::from_millis(250)).await;
            let (wanted, folded) = cx.update(|cx| {
                let c = &cx.global::<Settings>().0;
                (c.rates_bar, !c.rates_bar_open)
            });
            let game = sigil_overlay_win::game_rect().filter(|_| wanted);
            // The game is in front, or the bar itself was just clicked.
            let ours = bar.as_ref().and_then(|(w, _)| w.update(cx, |_, window, _| crate::hwnd(window)).ok().flatten());
            let front = sigil_overlay_win::is_game_foreground() || ours.is_some_and(|h| sigil_overlay_win::foreground_window() == h);
            let Some(game) = game.filter(|_| front) else {
                if let (true, Some(hwnd)) = (shown, ours) {
                    sigil_overlay_win::hide_window(hwnd);
                    shown = false;
                }
                if !wanted && let Some((old, _)) = bar.take() {
                    let _ = old.update(cx, |_, window, _| window.remove_window());
                }
                continue;
            };
            // Opened beside the game, and again when the game moves or changes size.
            if bar.as_ref().is_none_or(|(_, at)| *at != game) {
                if let Some((old, _)) = bar.take() {
                    let _ = old.update(cx, |_, window, _| window.remove_window());
                }
                let opening = cx.update(|cx| open(cx, game, !folded));
                match opening.await {
                    Ok(window) => {
                        let _ = window.update(cx, |b, _, cx| {
                            (b.rates, b.icons) = (rates, icons.clone());
                            cx.notify();
                        });
                        bar = Some((window, game));
                        shown = true;
                    }
                    Err(err) => {
                        tracing::warn!(%err, "the rates bar could not be opened");
                        continue;
                    }
                }
            } else if !shown && let Some(hwnd) = ours {
                sigil_overlay_win::raise_overlay(hwnd);
                shown = true;
            }
            // Whether the mouse is on the strip is read from its position: a window that
            // never takes the focus is not always told when the mouse leaves it.
            let (x, y, w, h) = place(game);
            let on_it = sigil_overlay_win::cursor_pos()
                .is_some_and(|(mx, my)| mx >= x && my >= y && (mx as f32) < x as f32 + w && (my as f32) < y as f32 + h);
            if let Some((window, _)) = &bar {
                let _ = window.update(cx, |b, _, cx| {
                    if b.hovered != on_it {
                        b.hovered = on_it;
                        cx.notify();
                    }
                });
            }
            // Fresh numbers once a minute (the API's own cache answers most of these).
            if read_at.is_none_or(|at| at.elapsed() > Duration::from_secs(60)) {
                read_at = Some(Instant::now());
                let s = services.clone();
                let read = services.rt.spawn(async move {
                    let dir = crate::config::dir();
                    let icons = s.api.named_icons(&s.league(), &dir, &ORBS).await;
                    (read_rates(&s).await, icons)
                });
                if let Ok((new_rates, new_icons)) = read.await {
                    rates = new_rates.or(rates);
                    if let Ok(found) = <[Option<PathBuf>; 4]>::try_from(new_icons) {
                        icons = found;
                    }
                    if let Some((window, _)) = &bar {
                        let _ = window.update(cx, |b, _, cx| {
                            (b.rates, b.icons) = (rates, icons.clone());
                            cx.notify();
                        });
                    }
                }
            }
        }
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn amounts_read_like_prices() {
        assert_eq!(amount(1226.4), "1,226");
        assert_eq!(amount(262.0), "262");
        assert_eq!(amount(17.46), "17.5");
    }

    #[test]
    fn the_strip_ends_left_of_the_bottom_centre_button() {
        let game = sigil_overlay_win::Rect { x: 0, y: 0, width: 1920, height: 1080 };
        let (x, y, w, h) = place(game);
        // Right of the stash's "Highlight Items" box, which ends at 653 px on a 1080p screen.
        assert!(x >= 658, "{x}");
        // Left of where the hideout panel begins (943 px), with room to spare.
        assert!(x as f32 + w <= 932.0, "{}", x as f32 + w);
        // Above the experience bar, inside the window.
        assert!(y as f32 + h <= 1066.0);
    }
}
