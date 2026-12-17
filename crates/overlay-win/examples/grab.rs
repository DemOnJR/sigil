//! Grab the game's picture once through window capture and save it: `grab <out.png>`.
fn main() {
    let out = std::env::args().nth(1).expect("grab <out.png>");
    sigil_overlay_win::set_window_capture(true);
    let t = std::time::Instant::now();
    let first = sigil_overlay_win::capture_game();
    let t1 = t.elapsed();
    let t = std::time::Instant::now();
    let frame = sigil_overlay_win::capture_game().or(first).expect("no frame");
    println!("{}x{} first {:?} next {:?}", frame.width, frame.height, t1, t.elapsed());
    let mut rgba = frame.bgra.clone();
    for p in rgba.chunks_mut(4) { p.swap(0, 2); p[3] = 255; }
    let file = std::fs::File::create(out).unwrap();
    let mut enc = png::Encoder::new(std::io::BufWriter::new(file), frame.width, frame.height);
    enc.set_color(png::ColorType::Rgba);
    enc.write_header().unwrap().write_image_data(&rgba).unwrap();
}
