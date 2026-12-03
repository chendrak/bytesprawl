//! On Windows, embeds the icon, the application manifest (long paths, DPI
//! awareness, no elevation by default) and version info into the binaries.

fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    println!("cargo:rerun-if-changed=assets/bytesprawl.rc");
    println!("cargo:rerun-if-changed=assets/bytesprawl.exe.manifest");
    println!("cargo:rerun-if-changed=assets/bytesprawl.ico");
    let v = |k: &str| std::env::var(k).unwrap_or_else(|_| "0".into());
    let defines = [
        format!("VERSION_MAJOR={}", v("CARGO_PKG_VERSION_MAJOR")),
        format!("VERSION_MINOR={}", v("CARGO_PKG_VERSION_MINOR")),
        format!("VERSION_PATCH={}", v("CARGO_PKG_VERSION_PATCH")),
        format!("VERSION_STR=\"{}\"", v("CARGO_PKG_VERSION")),
    ];
    // The app, plus examples and tests, so they behave the same (long paths).
    let result = embed_resource::compile_for_everything("assets/bytesprawl.rc", defines);
    // A real Windows build must embed them. A cross-check from macOS or Linux
    // (`cargo clippy --target x86_64-pc-windows-msvc`) usually has no resource
    // compiler: there it builds without them, with a warning.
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
