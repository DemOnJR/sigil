//! Read the text of a saved capture (or a part of it): `ocr <png> [x y w h]`.
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let file = std::fs::File::open(&args[0]).unwrap();
    let mut reader = png::Decoder::new(std::io::BufReader::new(file)).read_info().unwrap();
    let mut buf = vec![0; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut buf).unwrap();
    let (w, h) = (info.width as usize, info.height as usize);
    let ch = info.color_type.samples();
    let n: Vec<u32> = args[1..].iter().map(|a| a.parse().unwrap()).collect();
    let (x0, y0, cw, chh) = if n.len() == 4 { (n[0] as usize, n[1] as usize, n[2] as usize, n[3] as usize) } else { (0, 0, w, h) };
    let mut bgra = Vec::with_capacity(cw * chh * 4);
    for y in y0..y0 + chh {
        for x in x0..x0 + cw {
            let i = (y * w + x) * ch;
            bgra.extend_from_slice(&[buf[i + 2], buf[i + 1], buf[i], 255]);
        }
    }
    let ocr = sigil_overlay_win::ocr::Ocr::new().expect("no Windows OCR language installed");
    let t = std::time::Instant::now();
    let lines = ocr.read(&bgra, cw as u32, chh as u32);
    println!("{} lines in {:?}", lines.len(), t.elapsed());
    for l in lines {
        println!("{:>6.0} {:>6.0} {:>5.0}x{:<4.0} {}", l.rect.0, l.rect.1, l.rect.2, l.rect.3, l.text);
    }
}
