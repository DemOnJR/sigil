//! Special stash tabs (currency, essences, delirium, …): their slots are not a grid but sit at
//! fixed places, given by a table per tab (slot centres at a reference height, keyboard UI).
//! The open tab is the layout whose slots show their own items' pictures; filled and empty
//! slots both show the picture (empty ones darkened), so a tab is told apart even when empty,
//! and only slots that are bright enough get a price.

use crate::sample::Sample;
use crate::{Catalog, Image, SMALL_MAX};

/// One slot: centre and size in reference pixels, and the item the game keeps there.
#[derive(Debug, Clone)]
pub struct Slot {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub item: u64,
}

#[derive(Debug, Clone)]
pub struct TabLayout {
    pub kind: String,
    pub slots: Vec<Slot>,
}

/// The table: every tab, the height its pixels are given at, and how much lower a tab inside
/// a folder sits.
#[derive(Debug, Clone)]
pub struct StashLayouts {
    pub tabs: Vec<TabLayout>,
    pub reference_height: f32,
    pub folder_drop: f32,
}

/// A filled slot of the open tab, in screen pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SlotHit {
    pub rect: (f32, f32, f32, f32),
    pub item: u64,
    pub distance: f32,
    /// Brightness of the slot against the item's art (empty slots are darkened).
    pub brightness: f32,
}

/// What a slot must reach to count as filled (its picture at full brightness). Empty slots
/// show it dimmed. Tuned on captures: see the debug log line "stash slots".
pub const FILLED_BRIGHTNESS: f32 = 0.7;
/// How unlike its picture a filled slot may look and still be its item (see `read_stash`).
const FILLED_MAX: f32 = SMALL_MAX * 2.0;
/// Share of a layout's slots that must show their own picture for it to be the open tab.
const OPEN_SHARE: f32 = 0.35;
/// Slots looked at before a layout is read in full.
const PROBE: usize = 12;

/// An open special tab: which one (index into `layouts.tabs`), the area its slots cover
/// (screen pixels: x, y, width, height) and the slots that show their item.
#[derive(Debug, Clone)]
pub struct StashRead {
    pub tab: usize,
    pub area: (f32, f32, f32, f32),
    pub hits: Vec<SlotHit>,
}

/// The free slots of a special tab: framed cells that take any item of the tab's kind (the
/// two rows of seven under the currency tab). Each is its own one-cell grid, since frames
/// stand between them. Measured at 1080p from the tab's first slot: (left, top) of the first
/// cell, the step to the next column and row, the cell's side, columns and rows.
const FREE_SLOTS: [(&str, (f32, f32), (f32, f32), f32, u32, u32); 1] = [("Orbs", (87.5, 473.0), (60.75, 60.0), 52.0, 7, 2)];

/// The free slots of the tab that was read, as one-cell grids in screen pixels.
pub fn free_slots(img: &Image, layouts: &StashLayouts, read: &StashRead) -> Vec<crate::Grid> {
    let k = img.height as f32 / 1080.0;
    let kind = layouts.tabs[read.tab].kind.as_str();
    FREE_SLOTS
        .iter()
        .filter(|f| f.0 == kind)
        .flat_map(|&(_, (x, y), (dx, dy), side, cols, rows)| {
            (0..rows).flat_map(move |r| (0..cols).map(move |c| (x + c as f32 * dx, y + r as f32 * dy, side)))
        })
        .map(|(x, y, side)| crate::Grid { x: read.area.0 + x * k, y: read.area.1 + y * k, cell: side * k, cols: 1, rows: 1 })
        .collect()
}

/// The open special tab, if one is open.
pub fn read_stash(img: &Image, layouts: &StashLayouts, catalog: &Catalog) -> Option<StashRead> {
    let k = img.height as f32 / layouts.reference_height;
    let mut sample = Sample::default();
    let mut best: Option<(f32, StashRead)> = None;
    for (t, tab) in layouts.tabs.iter().enumerate() {
        for drop in [0.0, layouts.folder_drop] {
            let rect = |s: &Slot| ((s.x - s.w / 2.0) * k, (s.y + drop - s.h / 2.0) * k, s.w * k, s.h * k);
            let fits = |s: &Slot| {
                let (x, y, w, h) = rect(s);
                x >= 0.0 && y >= 0.0 && x + w <= img.width as f32 && y + h <= img.height as f32
            };
            if !tab.slots.iter().all(fits) {
                continue;
            }
            // A quick look at a few slots: most layouts are ruled out here. They are taken
            // from all over the tab, not its first rows: a tooltip lying over one part of it
            // must not make the whole tab unknown.
            let probe = tab.slots.len().min(PROBE);
            let step = (tab.slots.len() / probe.max(1)).max(1);
            let needed = probe as f32 * OPEN_SHARE;
            let (mut matched, mut left) = (0, probe);
            for s in tab.slots.iter().step_by(step).take(probe) {
                left -= 1;
                matched += catalog.compare_within(img, rect(s), s.item, SMALL_MAX, &mut sample).is_some_and(|(d, _)| d <= SMALL_MAX) as usize;
                // Settled one way or the other.
                if matched as f32 >= needed || ((matched + left) as f32) < needed {
                    break;
                }
            }
            if (matched as f32) < needed {
                continue;
            }
            let mut shown = 0;
            let mut hits = Vec::new();
            for s in &tab.slots {
                let r = rect(s);
                let Some((distance, brightness)) = catalog.compare_within(img, r, s.item, FILLED_MAX, &mut sample) else { continue };
                if distance <= SMALL_MAX {
                    shown += 1;
                    hits.push(SlotHit { rect: r, item: s.item, distance, brightness });
                } else if distance <= FILLED_MAX && brightness >= FILLED_BRIGHTNESS {
                    // A filled slot whose stack number hides much of a small picture: the
                    // slot names its item, so a looser likeness is enough. It does not
                    // count towards telling which tab is open.
                    hits.push(SlotHit { rect: r, item: s.item, distance, brightness });
                }
            }
            let share = shown as f32 / tab.slots.len() as f32;
            if share >= OPEN_SHARE && best.as_ref().is_none_or(|(b, _)| share > *b) {
                let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, 0f32, 0f32);
                for s in &tab.slots {
                    let (x, y, w, h) = rect(s);
                    (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x + w), y1.max(y + h));
                }
                best = Some((share, StashRead { tab: t, area: (x0, y0, x1 - x0, y1 - y0), hits }));
            }
        }
    }
    best.map(|(_, read)| read)
}
