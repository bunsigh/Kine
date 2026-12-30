use std::{env, fs};

/// A list for Windows with where its own libraries are. Without it, some of them would be looked for next to
/// Kine.exe first, where somebody could put a fake one. `LOAD_CONFIG` in main.rs does the same for the
/// libraries Kine asks for itself, this also covers the ones that those ask for.
fn libraries() -> String {
    let files = include_str!("assets/libraries.txt").split_whitespace();
    let files: String = files.map(|f| format!("<file name=\"{f}\" loadFrom=\"%SystemRoot%\\system32\\\"/>\n")).collect();
    format!("<assembly xmlns=\"urn:schemas-microsoft-com:asm.v1\" manifestVersion=\"1.0\">\n{files}</assembly>\n")
}

/// Packs it the way the linker wants it: as a resource file with one manifest (kind 24, number 1).
fn resource(text: &str) -> Vec<u8> {
    let entry = |kind: u16, name: u16, data: &[u8]| {
        let mut out = [data.len() as u32, 32].map(u32::to_le_bytes).concat();
        out.extend([0xffff, kind, 0xffff, name].map(u16::to_le_bytes).concat());
        out.extend([0; 16]);
        out.extend(data);
        out.resize(out.len().next_multiple_of(4), 0);
        out
    };
    [entry(0, 0, &[]), entry(24, 1, text.as_bytes())].concat()
}

fn main() {
    let here = env::var("CARGO_MANIFEST_DIR").unwrap().replace('\\', "/");
    let list = env::var("OUT_DIR").unwrap().replace('\\', "/") + "/libraries.res";
    fs::write(&list, resource(&libraries())).unwrap();
    println!("cargo:rustc-link-arg=-B{here}/tools/linker/"); // see tools/ld.rs for why
    println!("cargo:rustc-link-arg-bins={here}/assets/icon.res");
    println!("cargo:rustc-link-arg-bins={list}");
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/icon.res");
    println!("cargo:rerun-if-changed=assets/libraries.txt");
}
