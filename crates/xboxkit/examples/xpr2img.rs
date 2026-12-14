//! Decodes XPR textures: `cargo run --example xpr2img -- a.xpr` writes `a.xpr.rs.jpg` (tbn) and `a.xpr.rs.png` (lossless).
fn main() {
    for path in std::env::args().skip(1) {
        let data = std::fs::read(&path).expect("read");
        if let Some(image) = xboxkit::xpr::decode_xpr(&data) {
            image.save(format!("{path}.rs.png")).expect("png");
        }
        match xboxkit::xpr::convert_to_image(&data) {
            Some(image) => {
                std::fs::write(format!("{path}.rs.jpg"), image).expect("write");
                println!("{path}: true");
            }
            None => println!("{path}: false"),
        }
    }
}
