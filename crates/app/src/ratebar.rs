//! The rates bar: a small strip at the bottom of the game with what a Mirror of Kalandra
//! costs in Divine Orbs and a Divine Orb in Exalted and Chaos Orbs. It sits left of the
//! bottom-centre button (where the hideout panel opens), is shown while the game is in
//! front, and folds down to its own button. Prices are the API's, read once a minute.
//!
//! It is a surface drawn by the processor, and its picture is handed to Windows only when
//! something it shows has changed. While another window is in front it runs no timer.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use gpui::{App, AsyncApp, BorrowAppContext, Task};
use sigil_overlay_win::dib::Canvas;
use sigil_overlay_win::surface::{Mouse, Surface};
use sigil_overlay_win::text::Font;
use sigil_proto::item_id;
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};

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

/// How often the bar, while shown, looks where the game window is.
const FOLLOW_EVERY: Duration = Duration::from_secs(1);
/// How old the prices may get while the bar is shown.
const READ_EVERY: Duration = Duration::from_secs(60);

const PLATE: (u32, u8) = (0x0b0906, 0xd0);
const BORDER: (u32, u8) = (0x6f5c38, 0x80);
const BUTTON: u32 = 0xb89a5a;
const BUTTON_LIT: u32 = 0xf0d48a;
const VALUE: u32 = 0xe6dcc2;
const NOTE: u32 = 0xa39a84;
const LETTER: u32 = 0xc8a45a;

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

/// An orb's picture on disk, and when that file was written.
type File = (PathBuf, SystemTime);

/// An orb's picture at the size it is drawn: a colour and how solid it is for each pixel.
/// `None` when the file does not decode (the orb's letter is shown then).
struct Orb {
    file: File,
    side: u32,
    pixels: Option<Vec<(u32, u8)>>,
}

/// What woke the bar.
enum Wake {
    Mouse(Mouse),
    /// Another window came to the front, or the settings changed.
    Changed,
    Tick,
    Read(Reading),
}

/// What a read of the API brought back.
struct Reading {
    league: String,
    rates: Option<Rates>,
    icons: Vec<Option<File>>,
}

/// The sizes of the bar's parts, in the game's pixels, rounded as GPUI rounds them.
#[derive(Clone, Copy, PartialEq)]
struct Sizes {
    height: i32,
    button: i32,
    triangle: f32,
    triangle_line: i32,
    /// Between the button and the plate.
    apart: i32,
    padding: i32,
    border: i32,
    radius: f32,
    /// Between the things on the plate.
    gap: i32,
    spacer: i32,
    orb: i32,
    text: f32,
    line: i32,
}

/// Everything the picture shows: it is drawn again only when this differs.
#[derive(Clone, PartialEq)]
struct View {
    x: i32,
    y: i32,
    sizes: Sizes,
    open: bool,
    /// The mouse is on the button.
    lit: bool,
    /// The three amounts as written; `None` before the first prices.
    values: Option<[String; 3]>,
    /// The age of the prices, shown instead of them while the mouse is on the bar.
    age: Option<String>,
    icons: [Option<File>; 4],
}

/// One thing on the plate.
enum Part<'a> {
    Orb(usize),
    Text(&'a str, u32),
    Spacer,
}

struct RateBar {
    surface: Surface,
    text: Font,
    /// The triangles are not in the text font.
    symbols: Option<Font>,
    /// Where the mouse is on the surface.
    mouse: Option<(i32, i32)>,
    league: String,
    rates: Option<Rates>,
    icons: [Option<File>; 4],
    orbs: [Option<Orb>; 4],
    drawn: Option<View>,
    /// The button's width as last drawn.
    button: i32,
    reading: bool,
    read_at: Option<Instant>,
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
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_secs();
    match now.saturating_sub(as_of) / 60 {
        0 => "just now".to_owned(),
        m if m < 60 => format!("{m} min ago"),
        m => format!("{} h ago", m / 60),
    }
}

/// Halves go towards zero, as GPUI puts things on whole pixels.
fn round(v: f32) -> i32 {
    (v.abs() - 0.5).ceil().copysign(v) as i32
}

/// The sizes for a bar `h` pixels high on a display scaled by `scale`.
fn sizes(h: f32, scale: f32) -> Sizes {
    let text = (h * 0.46).round().max(10.0);
    Sizes {
        height: round(h),
        button: round(h * 0.7),
        triangle: (h * 0.62).round(),
        triangle_line: round((h * 0.7).round()),
        apart: round(h * 0.08),
        padding: round(h * 0.18),
        border: round(scale).max(1),
        radius: 4.0 * scale,
        gap: round(h * 0.13),
        spacer: round(h * 0.1),
        orb: round((h * 0.62).round()),
        text,
        // GPUI's line height.
        line: round(text * std::f32::consts::GOLDEN_RATIO),
    }
}

/// What is on the plate, from left to right.
fn parts<'a>(values: Option<&'a [String; 3]>, age: Option<&'a str>) -> Vec<Part<'a>> {
    use Part::{Orb, Spacer, Text};
    match (age, values) {
        (Some(age), _) => vec![Text(age, NOTE)],
        (None, Some([mirror, exalted, chaos])) => vec![
            Orb(0),
            Text(mirror, VALUE),
            Orb(1),
            Spacer,
            Orb(1),
            Text(exalted, VALUE),
            Orb(2),
            Text(chaos, VALUE),
            Orb(3),
        ],
        (None, None) => vec![Text("Loading rates", NOTE)],
    }
}

/// The colour and solidness of one pixel of the plate: a rounded rectangle with a border
/// inside its edge, as GPUI's shader draws it.
fn plate_pixel(x: i32, y: i32, width: i32, height: i32, border: f32, radius: f32) -> (u32, u8) {
    let (half_w, half_h) = (width as f32 / 2.0, height as f32 / 2.0);
    let radius = radius.min(half_w).min(half_h);
    // The pixel's centre from the edges, mirrored into one quarter: both at most 0 inside.
    let to_x = (x as f32 + 0.5 - half_w).abs() - half_w;
    let to_y = (y as f32 + 0.5 - half_h).abs() - half_h;
    let (cx, cy) = (to_x + radius, to_y + radius);
    let outer = cx.max(0.0).hypot(cy.max(0.0)) + cx.max(cy).min(0.0) - radius;
    let (sx, sy) = (to_x + border, to_y + border);
    let inner = if cx <= 0.0 || cy <= 0.0 {
        -sx.max(sy)
    } else if sx > 0.0 || sy > 0.0 {
        -1.0
    } else {
        -(outer + border)
    };
    let mut color = PLATE.0;
    let mut alpha = f32::from(PLATE.1) / 255.0;
    if inner.max(outer) < 0.5 {
        let over = f32::from(BORDER.1) / 255.0 * (0.5 - inner).clamp(0.0, 1.0);
        let both = over + alpha * (1.0 - over);
        let mix = |shift: u32| {
            let (top, below) = ((BORDER.0 >> shift & 0xff) as f32, (color >> shift & 0xff) as f32);
            (((top * over + below * alpha * (1.0 - over)) / both).round() as u32) << shift
        };
        color = mix(16) | mix(8) | mix(0);
        alpha = both;
    }
    (color, (alpha * (0.5 - outer).clamp(0.0, 1.0) * 255.0 + 0.5) as u8)
}

/// Fit a picture (4 bytes per pixel: red, green, blue, how solid) inside a square of `side`
/// pixels, keeping its proportions. Each new pixel is the average of the area it covers,
/// colours counting as much as their pixels are solid.
fn scale_picture(rgba: &[u8], width: usize, height: usize, side: u32) -> Vec<(u32, u8)> {
    let side = side as usize;
    let mut out = vec![(0, 0); side * side];
    if width == 0 || height == 0 || side == 0 || rgba.len() < width * height * 4 {
        return out;
    }
    let scale = (side as f32 / width as f32).min(side as f32 / height as f32);
    let left = (side as f32 - width as f32 * scale) / 2.0;
    let top = (side as f32 - height as f32 * scale) / 2.0;
    // The source pixels under new pixel `i`, from `from` to `to`.
    let span = |i: usize, offset: f32, size: usize| {
        let from = ((i as f32 - offset) / scale).clamp(0.0, size as f32);
        let to = ((i as f32 + 1.0 - offset) / scale).clamp(0.0, size as f32);
        (from, to)
    };
    // The area of one new pixel, in source pixels.
    let whole = 1.0 / (scale * scale);
    for (i, pixel) in out.iter_mut().enumerate() {
        let (x0, x1) = span(i % side, left, width);
        let (y0, y1) = span(i / side, top, height);
        let (mut sum, mut solid) = ([0.0f32; 3], 0.0f32);
        for y in y0 as usize..(y1.ceil() as usize).min(height) {
            let tall = y1.min(y as f32 + 1.0) - y0.max(y as f32);
            for x in x0 as usize..(x1.ceil() as usize).min(width) {
                let area = tall * (x1.min(x as f32 + 1.0) - x0.max(x as f32));
                let p = &rgba[(y * width + x) * 4..][..4];
                let weight = area * f32::from(p[3]);
                for (sum, c) in sum.iter_mut().zip(p) {
                    *sum += weight * f32::from(*c);
                }
                solid += weight;
            }
        }
        if solid > 0.0 {
            let [r, g, b] = sum.map(|s| (s / solid).round().min(255.0) as u32);
            *pixel = (r << 16 | g << 8 | b, (solid / whole).round().min(255.0) as u8);
        }
    }
    out
}

/// A PNG file as a picture of `side` pixels.
fn decode(path: &Path, side: u32) -> Option<Vec<(u32, u8)>> {
    let file = std::io::BufReader::new(std::fs::File::open(path).ok()?);
    let mut decoder = png::Decoder::new(file);
    // Palettes and low bit depths become plain 8 bit samples.
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().ok()?;
    let mut buf = vec![0; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut buf).ok()?;
    let samples = info.color_type.samples();
    let rgba: Vec<u8> = buf
        .get(..info.buffer_size())?
        .chunks_exact(samples)
        .flat_map(|p| match *p {
            [grey] => [grey, grey, grey, 255],
            [grey, alpha] => [grey, grey, grey, alpha],
            [r, g, b] => [r, g, b, 255],
            [r, g, b, a] => [r, g, b, a],
            _ => [0; 4],
        })
        .collect();
    Some(scale_picture(&rgba, info.width as usize, info.height as usize, side))
}

impl RateBar {
    fn new(surface: Surface, text: Font, symbols: Option<Font>, league: String) -> Self {
        Self {
            surface,
            text,
            symbols,
            mouse: None,
            league,
            rates: None,
            icons: Default::default(),
            orbs: Default::default(),
            drawn: None,
            button: 0,
            reading: false,
            read_at: None,
        }
    }

    /// Take in what the mouse did. A click on the button folds or unfolds the bar.
    fn mouse(&mut self, mouse: Mouse, cx: &mut AsyncApp) {
        match mouse {
            Mouse::Move(x, y) => {
                if self.surface.shown() {
                    self.mouse = Some((x, y));
                    self.surface.set_pointer(x < self.button);
                }
            }
            Mouse::Leave => self.mouse = None,
            Mouse::Down(x, _) => {
                if self.surface.shown() && x < self.button {
                    cx.update(|cx| {
                        cx.update_global::<Settings, _>(|s, _| {
                            s.0.rates_bar_open = !s.0.rates_bar_open;
                            s.0.save();
                        });
                    });
                }
            }
        }
    }

    /// Prices are for one league: another one starts over.
    fn set_league(&mut self, league: String) {
        if league != self.league {
            self.league = league;
            self.rates = None;
            self.icons = Default::default();
            self.read_at = None;
        }
    }

    fn take(&mut self, read: Reading) {
        self.reading = false;
        if read.league != self.league {
            // An answer for a league no longer chosen: ask again for the chosen one.
            self.read_at = None;
            return;
        }
        // A read that failed keeps the last prices.
        self.rates = read.rates.or(self.rates);
        if let Ok(icons) = <[Option<File>; 4]>::try_from(read.icons) {
            self.icons = icons;
        }
    }

    /// Ask for fresh prices when they are due: at once the first time and for a new league
    /// (unless the bar is switched off), then once a minute while it is shown. One request is in flight at most, and the
    /// bar does not wait for it.
    fn read(&mut self, wanted: bool, services: &Services, wake: &UnboundedSender<Wake>) {
        let due = self.read_at.map_or(wanted, |at| self.surface.shown() && at.elapsed() >= READ_EVERY);
        if self.reading || !due {
            return;
        }
        self.reading = true;
        self.read_at = Some(Instant::now());
        let (s, league, wake) = (services.clone(), self.league.clone(), wake.clone());
        let read = services.rt.spawn({
            let league = league.clone();
            async move {
                let dir = crate::config::dir();
                let icons: Vec<Option<File>> = s
                    .api
                    .named_icons(&league, &dir, &ORBS)
                    .await
                    .into_iter()
                    .map(|path| path.and_then(|p| std::fs::metadata(&p).and_then(|m| m.modified()).ok().map(|at| (p, at))))
                    .collect();
                (read_rates(&s, &league).await, icons)
            }
        });
        // Waited for apart, so that the bar hears back even if the read panics.
        services.rt.spawn(async move {
            let (rates, icons) = read.await.unwrap_or_default();
            wake.send(Wake::Read(Reading { league, rates, icons })).ok();
        });
    }

    fn view(&self, game: sigil_overlay_win::Rect, scale: f32, open: bool) -> View {
        let (x, y, _, h) = place(game);
        let sizes = sizes(h, scale);
        let rates = self.rates.filter(|_| open);
        let written = |v: Option<f32>| v.map_or_else(|| "\u{2013}".to_owned(), amount);
        View {
            x,
            y,
            sizes,
            open,
            lit: self.mouse.is_some_and(|(x, _)| x < sizes.button),
            values: rates.map(|r| [written(r.mirror_divine), written(r.divine_exalted), written(r.divine_chaos)]),
            age: rates.filter(|_| self.mouse.is_some()).map(|r| format!("Updated {}", age(r.as_of))),
            icons: if open { self.icons.clone() } else { Default::default() },
        }
    }

    /// Show the bar beside the game. Nothing is drawn if it already shows all of this.
    fn show(&mut self, view: View) {
        if self.surface.shown() && self.drawn.as_ref() == Some(&view) {
            return;
        }
        let Some(mut picture) = self.draw(&view) else { return };
        let hidden = !self.surface.shown();
        let done = self.surface.show(view.x, view.y, &mut picture);
        if done && hidden {
            self.surface.raise();
        }
        self.button = view.sizes.button;
        self.drawn = done.then_some(view);
    }

    fn hide(&mut self) {
        self.surface.hide();
        self.mouse = None;
        self.drawn = None;
    }

    /// Decode the orbs whose file or size changed.
    fn load_orbs(&mut self, files: &[Option<File>; 4], side: u32) {
        for (orb, file) in self.orbs.iter_mut().zip(files) {
            let Some(file) = file else {
                *orb = None;
                continue;
            };
            if orb.as_ref().is_none_or(|o| o.file != *file || o.side != side) {
                *orb = Some(Orb { file: file.clone(), side, pixels: decode(&file.0, side) });
            }
        }
    }

    fn orb_pixels(&self, view: &View, i: usize) -> Option<&[(u32, u8)]> {
        view.icons[i].as_ref()?;
        self.orbs[i].as_ref()?.pixels.as_deref()
    }

    fn part_width(&self, view: &View, part: &Part) -> i32 {
        let s = view.sizes;
        let width = |text: &str| self.text.width(text, s.text).ceil() as i32;
        match part {
            Part::Orb(i) if self.orb_pixels(view, *i).is_some() => s.orb,
            Part::Orb(i) => width(&ORBS[*i][..1]),
            Part::Text(text, _) => width(text),
            Part::Spacer => s.spacer,
        }
    }

    /// How wide the plate is with these things on it.
    fn plate_width(&self, view: &View, parts: &[Part]) -> i32 {
        let s = view.sizes;
        let content: i32 = parts.iter().map(|p| self.part_width(view, p)).sum();
        content + s.gap * (parts.len() as i32 - 1).max(0) + 2 * (s.padding + s.border)
    }

    /// A line of text in the middle of the bar's height.
    fn draw_line(&self, canvas: &mut Canvas, x: i32, view: &View, text: &str, color: u32) {
        let s = view.sizes;
        let (ascent, descent) = (self.text.ascent(s.text), self.text.descent(s.text));
        let top = round((s.height - s.line) as f32 / 2.0);
        let baseline = top as f32 + (s.line as f32 - ascent - descent) / 2.0 + ascent;
        self.text.draw(canvas, x as f32, baseline, text, s.text, color);
    }

    /// The bare triangle at the bottom of the button's area: it points up when the bar is
    /// folded away.
    fn draw_button(&self, canvas: &mut Canvas, view: &View) {
        let s = view.sizes;
        let font = self.symbols.as_ref().unwrap_or(&self.text);
        let glyph = if view.open { "\u{25bd}" } else { "\u{25b3}" };
        let width = font.width(glyph, s.triangle).ceil() as i32;
        let (ascent, descent) = (font.ascent(s.triangle), font.descent(s.triangle));
        let top = s.height - s.triangle_line;
        let baseline = top as f32 + (s.triangle_line as f32 - ascent - descent) / 2.0 + ascent;
        let color = if view.lit { BUTTON_LIT } else { BUTTON };
        font.draw(canvas, round((s.button - width) as f32 / 2.0) as f32, baseline, glyph, s.triangle, color);
    }

    fn draw(&mut self, view: &View) -> Option<Canvas> {
        let s = view.sizes;
        let height = u32::try_from(s.height).ok()?;
        if !view.open {
            // The button alone: the game keeps every click beside it.
            let mut canvas = Canvas::new(u32::try_from(s.button).ok()?, height)?;
            self.draw_button(&mut canvas, view);
            canvas.catch_clicks(0, 0, s.button, s.height);
            return Some(canvas);
        }
        self.load_orbs(&view.icons, u32::try_from(s.orb).ok()?);
        let parts_shown = parts(view.values.as_ref(), view.age.as_deref());
        let plate = self.plate_width(view, &parts_shown);
        // The age is shorter than the prices. The window stays as wide as with the prices,
        // so the mouse does not fall off it when the plate shrinks under it.
        let widest = plate.max(self.plate_width(view, &parts(view.values.as_ref(), None)));
        let left = s.button + s.apart;
        let mut canvas = Canvas::new(u32::try_from(left + widest).ok()?, height)?;
        for y in 0..s.height {
            for x in 0..plate {
                let (color, alpha) = plate_pixel(x, y, plate, s.height, s.border as f32, s.radius);
                canvas.dab(left + x, y, color, alpha);
            }
        }
        self.draw_button(&mut canvas, view);
        let mut x = left + s.border + s.padding;
        for part in &parts_shown {
            match part {
                Part::Orb(i) => match self.orb_pixels(view, *i) {
                    Some(pixels) => {
                        let top = round((s.height - s.orb) as f32 / 2.0);
                        for (at, (color, alpha)) in (0..).zip(pixels) {
                            canvas.dab(x + at % s.orb, top + at / s.orb, *color, *alpha);
                        }
                    }
                    None => self.draw_line(&mut canvas, x, view, &ORBS[*i][..1], LETTER),
                },
                Part::Text(text, color) => self.draw_line(&mut canvas, x, view, text, *color),
                Part::Spacer => {}
            }
            x += self.part_width(view, part) + s.gap;
        }
        let width = canvas.width() as i32;
        canvas.catch_clicks(0, 0, width, s.height);
        Some(canvas)
    }
}

async fn read_rates(services: &Services, league: &str) -> Option<Rates> {
    let price = |name: &'static str| async move { services.api.price(league, item_id(name)).await.ok().flatten() };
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

/// Keep the bar beside the game for as long as the app runs.
pub fn start(cx: &mut App, services: Services) {
    cx.spawn(async move |cx: &mut AsyncApp| {
        let (wake, mut wakes) = unbounded_channel();
        let mouse = wake.clone();
        let surface = Surface::new(Some(Box::new(move |m| {
            mouse.send(Wake::Mouse(m)).ok();
        })));
        let (Some(surface), Some(text)) = (surface, Font::new("Segoe UI")) else {
            tracing::warn!("the rates bar could not be made: no window or no font");
            return;
        };
        let mut bar = RateBar::new(surface, text, Font::new("Segoe UI Symbol"), services.league());

        // Switching the bar on or off, or folding it from elsewhere, works at once.
        let settings = wake.clone();
        let _settings = cx.update(|cx| {
            cx.observe_global::<Settings>(move |_| {
                settings.send(Wake::Changed).ok();
            })
        });
        let (front, mut changes) = (wake.clone(), crate::front::changes());
        let _front = cx.spawn(async move |_: &mut AsyncApp| {
            while changes.changed().await.is_ok() && front.send(Wake::Changed).is_ok() {}
        });

        // Runs only while the game is in front; dropping it stops it.
        let mut ticker: Option<Task<()>> = None;
        let mut woken = Wake::Changed;
        loop {
            match woken {
                Wake::Mouse(mouse) => bar.mouse(mouse, cx),
                Wake::Read(read) => bar.take(read),
                Wake::Changed | Wake::Tick => {}
            }
            let (wanted, open) = cx.update(|cx| {
                let c = &cx.global::<Settings>().0;
                (c.rates_bar, c.rates_bar_open)
            });
            bar.set_league(services.league());
            // The game is in front, or the bar itself is.
            let front = wanted
                && (sigil_overlay_win::is_game_foreground() || sigil_overlay_win::foreground_window() == bar.surface.hwnd());
            match sigil_overlay_win::game_rect().filter(|g| front && g.height > 0) {
                Some(game) => {
                    let view = bar.view(game, sigil_overlay_win::game_scale().max(0.5), open);
                    bar.show(view);
                }
                None => bar.hide(),
            }
            if !front {
                ticker = None;
            } else if ticker.is_none() {
                let tick = wake.clone();
                ticker = Some(cx.spawn(async move |cx: &mut AsyncApp| {
                    loop {
                        cx.background_executor().timer(FOLLOW_EVERY).await;
                        if tick.send(Wake::Tick).is_err() {
                            break;
                        }
                    }
                }));
            }
            bar.read(wanted, &services, &wake);
            let Some(next) = wakes.recv().await else { break };
            woken = next;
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

    #[test]
    fn halves_go_towards_zero() {
        assert_eq!([round(2.5), round(2.51), round(-2.5), round(32.4)], [2, 3, -2, 32]);
        let s = sizes(1080.0 * HEIGHT, 1.0);
        assert_eq!((s.height, s.button, s.orb, s.gap, s.padding, s.border), (32, 23, 20, 4, 6, 1));
        assert_eq!((s.text, s.line), (15.0, 24));
    }

    #[test]
    fn the_plate_has_a_border_and_round_corners() {
        let at = |x, y| plate_pixel(x, y, 100, 32, 1.0, 4.0);
        assert_eq!(at(50, 16), PLATE);
        // The border lies over the fill: more solid, and lighter.
        let (color, alpha) = at(50, 0);
        assert!(color != PLATE.0 && alpha > PLATE.1);
        assert_eq!(at(0, 16), (color, alpha));
        assert_eq!(at(99, 16), (color, alpha));
        // Nothing in the very corner.
        assert!(at(0, 0).1 < 40);
    }

    #[test]
    fn pictures_are_averaged_by_how_solid_they_are() {
        // Solid red beside see-through green, made one pixel: red, half solid.
        let two = [255, 0, 0, 255, 0, 255, 0, 0];
        assert_eq!(scale_picture(&two, 2, 1, 1), [(0xff0000, 64)]);
        // In a square of two it keeps its proportions: half of each row is covered.
        assert_eq!(scale_picture(&two, 2, 1, 2), [(0xff0000, 128), (0, 0), (0xff0000, 128), (0, 0)]);
    }
}
