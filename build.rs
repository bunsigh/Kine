use std::env;

/// A list for Windows with where its own libraries are. Without it, some of them would be looked for next to
/// Kine.exe first, where somebody could put a fake one.
fn libraries() -> String {
    let files = include_str!("assets/libraries.txt").split_whitespace();
    let files: String = files.map(|f| format!("<file name=\"{f}\" loadFrom=\"%SystemRoot%\\system32\\\"/>\n")).collect();
    format!("<assembly xmlns=\"urn:schemas-microsoft-com:asm.v1\" manifestVersion=\"1.0\">\n{files}</assembly>\n")
}

/// Gives Kine.exe its icon, and what Windows shows about it under Properties, Details.
fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/icon.ico");
    println!("cargo:rerun-if-changed=assets/libraries.txt");
    if env::var("CARGO_CFG_TARGET_ENV").unwrap() != "msvc" {
        return println!("cargo:warning=Only good for testing: without Microsoft's tools, Kine gets no icon and no protection.");
    }
    winresource::WindowsResource::new()
        .set_icon("assets/icon.ico")
        .set_manifest(&libraries())
        .set("CompanyName", "bunsigh")
        .set("FileDescription", "Kine")
        .set("ProductName", "Kine")
        .set("InternalName", "Kine")
        .set("OriginalFilename", "Kine.exe")
        .set("LegalCopyright", "MIT licence, https://github.com/bunsigh/Kine")
        .compile()
        .unwrap();
    // The same as the list, for the libraries that Kine asks for itself.
    println!("cargo:rustc-link-arg-bins=/DEPENDENTLOADFLAG:0x800");
}
