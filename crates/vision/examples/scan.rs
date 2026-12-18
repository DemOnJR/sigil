//! Development check: find grids and recognise items on a saved capture.
//!
//! `cargo run --release -p sigil-vision --example scan -- <capture.png> <icon dir> [<unique icon dir>]`
//! The icon dir holds `<id>.webp` files and `../ninja_items.json` (id → name); the unique dir
//! holds `<md5>.png` files and `names.json`.
use std::collections::HashMap;
use std::time::Instant;

use sigil_vision::{Icon, Image, cell_px, fingerprint};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let shot = image::open(&args[0]).expect("capture").to_rgba8();
    let (w, h) = (shot.width() as usize, shot.height() as usize);
    let mut bgra = shot.into_raw();
    for p in bgra.chunks_exact_mut(4) {
        p.swap(0, 2);
    }
    let img = Image { width: w, height: h, bgra: &bgra };

    let mut names: HashMap<u64, String> = HashMap::new();
    let mut icons = Vec::new();
    // `scan <capture> real <icons.bin> <catalog.json>`: the fingerprints the app really uses
    // (as served by the API), names from the API's catalog.
    if args[1] == "real" {
        let set: sigil_proto::IconSet = sigil_proto::decode(&std::fs::read(&args[2]).unwrap()).unwrap();
        let cat: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&args[3]).unwrap()).unwrap();
        let by_id: HashMap<u64, String> = cat["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| (u64::from_str_radix(i["id"].as_str().unwrap(), 16).unwrap(), i["name"].as_str().unwrap().to_owned()))
            .collect();
        // Priced items the icon set has no picture for: they can never be recognised.
        let have: std::collections::HashSet<u64> = set.icons.iter().map(|p| p.item.0).collect();
        let mut without: Vec<&str> = by_id.iter().filter(|(id, _)| !have.contains(id)).map(|(_, n)| n.as_str()).collect();
        without.sort_unstable();
        println!("no picture for {} of {} catalog items: {}", without.len(), by_id.len(), without.join(" | "));
        for p in set.icons {
            names.insert(p.item.0, by_id.get(&p.item.0).cloned().unwrap_or_else(|| format!("(no price) {:x}", p.item.0)));
            icons.push(Icon { item: p.item.0, w: p.w, h: p.h, px: p.px });
        }
    }
    let mut add = |name: &str, path: &std::path::Path, size: (u8, u8)| {
        let Ok(pic) = image::open(path) else { return };
        let pic = pic.to_rgba8();
        let side = cell_px(size.0, size.1);
        let px = fingerprint(pic.as_raw(), pic.width() as usize, pic.height() as usize, side * size.0 as usize, side * size.1 as usize);
        let id = icons.len() as u64;
        names.insert(id, name.to_owned());
        icons.push(Icon { item: id, w: size.0, h: size.1, px });
    };
    let dir = std::path::Path::new(if args[1] == "real" { "." } else { &args[1] });
    let meta: HashMap<String, serde_json::Value> = if args[1] == "real" {
        HashMap::new()
    } else {
        serde_json::from_str(&std::fs::read_to_string(dir.join("../ninja_items.json")).unwrap()).unwrap()
    };
    for (id, v) in &meta {
        add(v["name"].as_str().unwrap(), &dir.join(format!("{id}.webp")), (1, 1));
    }
    if let Some(udir) = args.get(2).filter(|_| args[1] != "real").map(std::path::Path::new) {
        let unames: HashMap<String, String> = serde_json::from_str(&std::fs::read_to_string(udir.join("names.json")).unwrap()).unwrap();
        let urls: HashMap<String, String> =
            serde_json::from_str(&std::fs::read_to_string(udir.join("../unique_icons.json")).unwrap()).unwrap();
        for (file, name) in &unames {
            let path = udir.join(format!("{file}.png"));
            let size = urls.get(name).map(|u| sigil_ninja::size_from_icon_url(u)).unwrap_or((1, 1));
            add(name, &path, size);
        }
    }
    let catalog = sigil_vision::Catalog::new(&icons);
    println!("catalog: {} icons", catalog.len());

    let t = std::time::Instant::now();
    println!("tooltip: {:?} in {:?}", sigil_vision::find_tooltip(&img), t.elapsed());
    {
        let by_name: HashMap<&str, u64> = names.iter().map(|(id, n)| (n.as_str(), *id)).collect();
        let file: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string("crates/app/data/stash-tabs.json").unwrap()).unwrap();
        let tabs = file["tabs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| sigil_vision::TabLayout {
                kind: t["kind"].as_str().unwrap().to_owned(),
                slots: t["slots"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter_map(|s| {
                        let f = |k: &str| s[k].as_f64().unwrap() as f32;
                        Some(sigil_vision::Slot { x: f("x"), y: f("y"), w: f("w"), h: f("h"), item: *by_name.get(s["name"].as_str()?)? })
                    })
                    .collect(),
            })
            .collect();
        let layouts = sigil_vision::StashLayouts { tabs, reference_height: 1440.0, folder_drop: 47.0 };
        println!("layout slots resolved: {:?}", layouts.tabs.iter().map(|t| t.slots.len()).collect::<Vec<_>>());
        let t = std::time::Instant::now();
        match sigil_vision::read_stash(&img, &layouts, &catalog) {
            Some(read) => {
                println!("stash tab {} in {:?}", layouts.tabs[read.tab].kind, t.elapsed());
                for h in read.hits {
                    println!("  {:>5.0},{:<5.0} d {:.3} bright {:.2} {}", h.rect.0, h.rect.1, h.distance, h.brightness, names[&h.item]);
                }
            }
            None => println!("stash: none in {:?}", t.elapsed()),
        }
    }
    let grids = sigil_vision::find_grids(&img);
    // SIGIL_PROBE=<item hex>,<col>,<row>,<w>,<h>: distance of one item at one place of grid 0.
    if let (Ok(p), Some(g)) = (std::env::var("SIGIL_PROBE"), grids.first()) {
        let v: Vec<&str> = p.split(',').collect();
        let item = u64::from_str_radix(v[0], 16).unwrap();
        let n: Vec<u32> = v[1..].iter().map(|x| x.parse().unwrap()).collect();
        println!("probe {:?}", catalog.compare(&img, g.rect(n[0], n[1], n[2], n[3]), item));
    }
    println!("find_grids: {:?}", t.elapsed());
    for g in &grids {
        println!("grid at ({:.1}, {:.1}) cell {:.2} — {} × {}", g.x, g.y, g.cell, g.cols, g.rows);
        let t = Instant::now();
        let hits = sigil_vision::recognise(&img, g, &catalog);
        println!("  recognise: {:?}", t.elapsed());
        for hit in hits {
            let alts: Vec<&str> = catalog.same_art(hit.item).iter().map(|i| names[i].as_str()).collect(); println!("  c{:>2} r{:>2} {}×{} {:<40} {:.4} {:?}", hit.col, hit.row, hit.w, hit.h, names[&hit.item], hit.distance, if alts.len() > 1 { alts } else { vec![] });
        }
    }
}
