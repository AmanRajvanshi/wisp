//! Regenerates src/bindings.rs with only the Windows APIs that src/win.rs uses:
//! `cargo run --manifest-path tools/bindgen/Cargo.toml`
//! (The full `windows` crate works too, but takes minutes to compile.)
fn main() {
    let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
    let (out, apis) = (format!("{root}/src/bindings.rs"), format!("{root}/tools/bindgen/apis.txt"));
    let names = std::fs::read_to_string(apis).unwrap();
    let mut args = vec!["--out", &out, "--flat", "--implement", "--filter"];
    args.extend(names.split_whitespace());
    print!("{}", windows_bindgen::bindgen(args));
}
