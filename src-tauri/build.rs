fn main() {
    // The frontend is embedded into the binary at compile time (production and
    // `fast` builds). Without this Cargo does not know that a changed
    // `src/*.html`/`*.js` should rebuild the crate, and the app silently keeps
    // showing the old page. A directory watches everything below it.
    println!("cargo:rerun-if-changed=../src");
    // Same reason for the panel's own config: `generate_context!` reads it at
    // compile time, so changing the window settings without a rebuild would ship
    // the old ones.
    println!("cargo:rerun-if-changed=soundboard");
    // The manifest is embedded into all three executables (see the file itself for
    // the `asInvoker`/`supportedOS` reasoning, SECURITY-AUDIT.md S-17).
    // `app_manifest` takes the *contents*, not a path.
    println!("cargo:rerun-if-changed=app.manifest");

    let attributes = tauri_build::Attributes::new().windows_attributes(
        tauri_build::WindowsAttributes::new().app_manifest(include_str!("app.manifest")),
    );
    match tauri_build::try_build(attributes) {
        Ok(()) => {}
        Err(err) => panic!("tauri-build failed: {err:?}"),
    }
}
