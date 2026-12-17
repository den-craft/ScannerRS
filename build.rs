fn main() {
    println!("cargo:rerun-if-changed=assets/ScannerRS.manifest");
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        let path =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/ScannerRS.manifest");
        println!("cargo:rustc-link-arg=/MANIFEST:EMBED");
        println!("cargo:rustc-link-arg=/MANIFESTINPUT:{}", path.display());
        println!("cargo:rustc-link-arg=/MANIFESTUAC:NO");
    }
}
