fn main() {
    let here = std::env::var("CARGO_MANIFEST_DIR").unwrap().replace('\\', "/");
    println!("cargo:rustc-link-arg=-B{here}/tools/linker/"); // see tools/ld.rs for why
    println!("cargo:rustc-link-arg-bins={here}/assets/icon.res");
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/icon.res");
}
