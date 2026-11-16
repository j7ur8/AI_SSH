fn main() {
    // `tauri-build` requires every path in `bundle.resources` to exist when the
    // crate is compiled. On Windows the resource map names the two helpers
    // individually, because they are installed at the install root as
    // `aisshd.exe` and `aissh-mcp.exe` rather than under `binaries/`. A plain
    // `cargo build` or `cargo test` on a fresh checkout runs no staging step, so
    // empty placeholders keep the resource check satisfied; a bundling build
    // replaces them with the real binaries first.
    //
    // The directory stays out of version control and is emptied and repopulated
    // by `scripts/prepare-helpers.mjs` before any bundle, so nothing stray is
    // ever packaged. Cargo runs build scripts from the package root, so the
    // relative path is the crate's own directory.
    let binaries = std::path::Path::new("binaries");
    if !binaries.is_dir() {
        if let Err(error) = std::fs::create_dir_all(binaries) {
            println!(
                "cargo:warning=cannot create {}: {error}",
                binaries.display()
            );
        }
    }

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        for name in ["aisshd.exe", "aissh-mcp.exe"] {
            let helper = binaries.join(name);
            if !helper.is_file() {
                if let Err(error) = std::fs::write(&helper, []) {
                    println!("cargo:warning=cannot create {}: {error}", helper.display());
                }
            }
        }

        // `webview2-com-sys` links the loader dynamically under every toolchain
        // but MSVC. `tauri-build` copies a real one next to the binary, and
        // `scripts/prepare-helpers.mjs` stages that copy for the bundler. A
        // plain `cargo build` runs neither, so an empty placeholder keeps the
        // resource check satisfied; it is replaced before anything is bundled.
        let loader = std::path::Path::new("WebView2Loader.dll");
        if !loader.is_file() {
            if let Err(error) = std::fs::write(loader, []) {
                println!("cargo:warning=cannot create {}: {error}", loader.display());
            }
        }
    }

    tauri_build::build()
}
