//! Build script: run bindgen against the ghostty fork's `ghostty.h` and drop
//! the generated bindings into `$OUT_DIR/bindings.rs`.
use std::path::PathBuf;

fn main() {
    // Locate the ghostty fork. GHOSTTY_ROOT wins; else try a sibling `ghostty`
    // directory; else fall back to the VM's conventional local clone.
    let root = if let Some(v) = std::env::var_os("GHOSTTY_ROOT") {
        PathBuf::from(v)
    } else {
        let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let sibling = manifest.join("..").join("ghostty");
        if sibling.join("include").join("ghostty.h").exists() {
            sibling
        } else {
            PathBuf::from(r"C:\Users\DAVEOWEN\ghostty-local")
        }
    };
    let header = root.join("include").join("ghostty.h");
    println!("cargo:rerun-if-changed={}", header.display());
    println!("cargo:rerun-if-changed=build.rs");

    // Ensure bindgen finds libclang.
    if std::env::var_os("LIBCLANG_PATH").is_none() {
        let default = PathBuf::from(r"C:\Program Files\LLVM\bin");
        if default.exists() {
            std::env::set_var("LIBCLANG_PATH", &default);
        }
    }

    let bindings = bindgen::Builder::default()
        .header(header.to_string_lossy().into_owned())
        .allowlist_function("ghostty_.*")
        .allowlist_type("ghostty_.*")
        .allowlist_var("GHOSTTY_.*")
        .derive_default(true)
        .default_enum_style(bindgen::EnumVariation::Consts)
        .generate()
        .expect("bindgen failed");

    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    bindings
        .write_to_file(out.join("bindings.rs"))
        .expect("failed to write bindings.rs");
}
