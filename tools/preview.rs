//! Draws every built-in wallpaper into a folder, for checking designs:
//! `rustc -O tools/preview.rs -o target/preview && target/preview <folder> <width> <height> [seconds]`
#[path = "../src/art.rs"]
mod art;
use std::io::Write;

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let (w, h) = (a[2].parse().unwrap(), a[3].parse().unwrap());
    let t = a.get(4).map_or(0.0, |t| t.parse().unwrap());
    for s in &art::SCENES {
        for (dark, mode) in [(false, "light"), (true, "dark")] {
            let start = std::time::Instant::now();
            let mut f = std::fs::File::create(format!("{}/{}-{mode}.bmp", a[1], s.name)).unwrap();
            assert!(art::draw(s, dark, t, w, h, &mut |b| f.write_all(b).is_ok()));
            println!("v{} {} {mode}: {:?}", art::VERSION, s.name, start.elapsed());
        }
    }
}
