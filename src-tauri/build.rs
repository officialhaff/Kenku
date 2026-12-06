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
    tauri_build::build()
}
