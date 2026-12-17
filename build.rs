fn main() {
    println!("cargo:rerun-if-changed=assets/ScannerRS.rc");
    println!("cargo:rerun-if-changed=assets/ScannerRS.ico");
    println!("cargo:rerun-if-changed=assets/ScannerRS.manifest");
    let version = format!(
        "SCANNER_VERSION={},{},{},0",
        env!("CARGO_PKG_VERSION_MAJOR"),
        env!("CARGO_PKG_VERSION_MINOR"),
        env!("CARGO_PKG_VERSION_PATCH"),
    );
    let version_string = concat!("SCANNER_VERSION_STRING=\"", env!("CARGO_PKG_VERSION"), "\"");
    embed_resource::compile("assets/ScannerRS.rc", &[version.as_str(), version_string])
        .manifest_required()
        .expect("failed to embed Scanner RS resources");

    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        let path =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/ScannerRS.manifest");
        println!("cargo:rustc-link-arg=/MANIFEST:EMBED");
        println!("cargo:rustc-link-arg=/MANIFESTINPUT:{}", path.display());
        println!("cargo:rustc-link-arg=/MANIFESTUAC:NO");
    }
}
