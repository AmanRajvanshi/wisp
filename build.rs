fn main() {
    println!("cargo:rerun-if-changed=assets/wisp.res");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let dir = std::env::var("CARGO_MANIFEST_DIR").unwrap();
        println!("cargo:rustc-link-arg-bins={dir}/assets/wisp.res"); // icon + manifest
        println!("cargo:rustc-link-arg-bins=/NODEFAULTLIB"); // no C runtime
        println!("cargo:rustc-link-arg-bins=/ENTRY:start");
    }
}
