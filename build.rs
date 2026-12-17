fn main() {
    println!("cargo:rerun-if-changed=assets/ScannerRS.rc");
    println!("cargo:rerun-if-changed=assets/ScannerRS.ico");
    println!("cargo:rerun-if-changed=assets/ScannerRS.manifest");
    embed_resource::compile("assets/ScannerRS.rc", embed_resource::NONE)
        .manifest_required()
        .expect("failed to embed the Scanner RS icon");

    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        let path =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/ScannerRS.manifest");
        println!("cargo:rustc-link-arg=/MANIFEST:EMBED");
        println!("cargo:rustc-link-arg=/MANIFESTINPUT:{}", path.display());
        println!("cargo:rustc-link-arg=/MANIFESTUAC:NO");
    }
}
