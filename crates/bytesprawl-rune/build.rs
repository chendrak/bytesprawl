//! On Windows, embeds the egui app's icon, application manifest (long paths, DPI awareness,
//! no elevation by default) and version info into the binary, so the shipped Bytesprawl.exe
//! looks and behaves the same whichever UI it has. A no-op elsewhere.

fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    // rc.exe finds the icon and manifest next to the .rc file.
    let rc = "../bytesprawl/assets/bytesprawl.rc";
    for f in ["bytesprawl.rc", "bytesprawl.exe.manifest", "bytesprawl.ico"] {
        println!("cargo:rerun-if-changed=../bytesprawl/assets/{f}");
    }
    let v = |k: &str| std::env::var(k).unwrap_or_else(|_| "0".into());
    let defines = [
        format!("VERSION_MAJOR={}", v("CARGO_PKG_VERSION_MAJOR")),
        format!("VERSION_MINOR={}", v("CARGO_PKG_VERSION_MINOR")),
        format!("VERSION_PATCH={}", v("CARGO_PKG_VERSION_PATCH")),
        format!("VERSION_STR=\"{}\"", v("CARGO_PKG_VERSION")),
    ];
    let result = embed_resource::compile_for_everything(rc, defines);
    // A cross-check from macOS or Linux usually has no resource compiler: build without them.
    let on_windows = std::env::var("HOST").is_ok_and(|h| h.contains("windows"));
    match result {
        embed_resource::CompilationResult::NotAttempted(why) if !on_windows => {
            println!(
                "cargo:warning=Windows resources (icon, manifest, version) not embedded: {why}"
            );
        }
        other => other.manifest_required().unwrap(),
    }
}
