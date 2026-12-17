//! Find the tooltip panel in screenshots: `tip <png>...`.
fn main() {
    for path in std::env::args().skip(1) {
        let decoder = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(&path).unwrap()));
        let mut reader = decoder.read_info().unwrap();
        let mut buf = vec![0; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut buf).unwrap();
        let ch = info.color_type.samples();
        let mut bgra = Vec::with_capacity(info.width as usize * info.height as usize * 4);
        for p in buf[..info.buffer_size()].chunks(ch) {
            bgra.extend_from_slice(&[p[2], p[1], p[0], 255]);
        }
        let img = sigil_vision::Image { width: info.width as usize, height: info.height as usize, bgra: &bgra };
        println!("{path}: {:?}", sigil_vision::find_tooltip(&img));
    }
}
