//! Calibration helper: saves the game's client area as PNG every 3 s, 12 times, into
//! `calibration/` (switch views in the game while it runs).
use std::time::{Duration, Instant};

fn main() {
    std::fs::create_dir_all("calibration").unwrap();
    for i in 0..12 {
        let t = Instant::now();
        match sigil_overlay_win::capture_game() {
            Some(mut frame) if sigil_overlay_win::is_game_foreground() => {
                let elapsed = t.elapsed();
                let mut rgba = std::mem::take(&mut frame.bgra);
                for px in rgba.chunks_exact_mut(4) {
                    px.swap(0, 2);
                    px[3] = 255;
                }
                let path = format!("calibration/capture_{i:02}.png");
                let file = std::io::BufWriter::new(std::fs::File::create(&path).unwrap());
                let mut enc = png::Encoder::new(file, frame.width, frame.height);
                enc.set_color(png::ColorType::Rgba);
                enc.set_depth(png::BitDepth::Eight);
                enc.write_header().unwrap().write_image_data(&rgba).unwrap();
                println!("{path}: {}x{} captured in {:?}", frame.width, frame.height, elapsed);
            }
            _ => println!("#{i}: game not in front, skipped"),
        }
        std::thread::sleep(Duration::from_secs(3));
    }
}
