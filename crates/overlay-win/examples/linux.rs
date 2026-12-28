//! What Sigil sees and does through the X server, step by step:
//! `cargo run -p sigil-overlay-win --example linux -- [copy|keys|chat|surface]`.
#[cfg(target_os = "linux")]
fn main() {
    use sigil_overlay_win as o;
    use std::time::{Duration, Instant};
    println!("game {:?} at {:?}, in front {}", o::game_window(), o::game_rect(), o::is_game_foreground());
    println!("front {:#x}, cursor {:?}, scale {}", o::foreground_window(), o::cursor_pos(), o::game_scale());
    for _ in 0..5 {
        let t = Instant::now();
        let seen = o::capture_game().map(|f| (f.width, f.height, f.bgra.iter().map(|b| u64::from(*b)).sum::<u64>()));
        println!("capture {seen:?} (with a sum) in {:?}", t.elapsed());
    }
    match std::env::args().nth(1).as_deref() {
        Some("copy") => {
            let t = Instant::now();
            println!("copied {:?} in {:?}", o::copy_hovered_item(false), t.elapsed());
            std::thread::sleep(Duration::from_secs(4));
        }
        // F9 for ten seconds: how long after the press the item's text is there.
        Some("keys") => {
            let (tx, rx) = std::sync::mpsc::channel();
            let keys = o::keys::Keys::new(move |id| tx.send((id, Instant::now())).unwrap()).unwrap();
            keys.hold(1, o::keys::Shortcut { key: 0x78, ..Default::default() }).unwrap();
            let end = Instant::now() + Duration::from_secs(10);
            while let Ok((id, at)) = rx.recv_timeout(end.saturating_duration_since(Instant::now())) {
                let got = o::copy_hovered_item(false).is_some();
                println!("key {id}: copied {got} after {:?}", at.elapsed());
            }
        }
        Some("chat") => {
            println!("sent {}", o::chat_command("/hideout"));
            std::thread::sleep(Duration::from_secs(4));
        }
        Some("surface") => {
            let mut canvas = o::dib::Canvas::new(300, 60).unwrap();
            canvas.fill(0, 0, 300, 60, 0x203040, 200);
            let font = o::text::Font::new("Segoe UI").unwrap();
            font.draw(&mut canvas, 10.0, 38.0, "1,226 △▽ Updated", 24.0, 0xffd080);
            let mut surface = o::surface::Surface::new(None).unwrap();
            println!("shown {}", surface.show(400, 300, &mut canvas));
            std::thread::sleep(Duration::from_secs(8));
        }
        _ => {}
    }
}

#[cfg(not(target_os = "linux"))]
fn main() {}
