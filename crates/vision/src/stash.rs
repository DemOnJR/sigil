//! Special stash tabs (currency, essences, delirium, …): their slots are not a grid but sit at
//! fixed places, given by a table per tab (slot centres at a reference height, keyboard UI).
//! The open tab is the layout whose slots show their own items' pictures; filled and empty
//! slots both show the picture (empty ones darkened), so a tab is told apart even when empty,
//! and only slots that are bright enough get a price.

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

/// The open special tab, if one is open.
pub fn read_stash(img: &Image, layouts: &StashLayouts, catalog: &Catalog) -> Option<StashRead> {
    let k = img.height as f32 / layouts.reference_height;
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
            // A quick look at the first slots: most layouts are ruled out here.
            let probe = tab.slots.len().min(PROBE);
            let matched = tab.slots[..probe]
                .iter()
                .filter(|s| catalog.compare(img, rect(s), s.item).is_some_and(|(d, _)| d <= SMALL_MAX))
                .count();
            if (matched as f32) < probe as f32 * OPEN_SHARE {
                continue;
            }
            let mut shown = 0;
            let mut hits = Vec::new();
            for s in &tab.slots {
                let r = rect(s);
                let Some((distance, brightness)) = catalog.compare(img, r, s.item) else { continue };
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
