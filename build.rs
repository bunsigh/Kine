use std::{env, fs};

/// A list for Windows with where its own libraries are. Without it, some of them would be looked for next to
/// Kine.exe first, where somebody could put a fake one. `LOAD_CONFIG` in main.rs does the same for the
/// libraries Kine asks for itself, this also covers the ones that those ask for.
fn libraries() -> String {
    let files = include_str!("assets/libraries.txt").split_whitespace();
    let files: String = files.map(|f| format!("<file name=\"{f}\" loadFrom=\"%SystemRoot%\\system32\\\"/>\n")).collect();
    format!("<assembly xmlns=\"urn:schemas-microsoft-com:asm.v1\" manifestVersion=\"1.0\">\n{files}</assembly>\n")
}

/// What Windows shows under Properties, Details. Programs without it look suspicious to virus scanners.
fn about() -> Vec<u8> {
    let version = env::var("CARGO_PKG_VERSION").unwrap();
    // Every part is: its length, the length of its value, 1 for text, its name, its value, and the parts inside it.
    let part = |text: bool, name: &str, value: &[u8], inside: &[Vec<u8>]| {
        let mut out = vec![0; 2];
        out.extend((if text { value.len() / 2 } else { value.len() } as u16).to_le_bytes());
        out.extend((text as u16).to_le_bytes());
        out.extend(name.encode_utf16().chain([0]).flat_map(u16::to_le_bytes));
        for more in std::iter::once(value).chain(inside.iter().map(|i| i.as_slice())) {
            out.resize(out.len().next_multiple_of(4), 0);
            out.extend(more);
        }
        let len = (out.len() as u16).to_le_bytes();
        out[..2].copy_from_slice(&len);
        out
    };
    let texts = [
        ("CompanyName", "bunsigh"),
        ("FileDescription", "Kine"),
        ("FileVersion", version.as_str()),
        ("InternalName", "Kine"),
        ("LegalCopyright", "MIT licence, https://github.com/bunsigh/Kine"),
        ("OriginalFilename", "Kine.exe"),
        ("ProductName", "Kine"),
        ("ProductVersion", version.as_str()),
    ];
    let texts = texts.map(|(name, value)| {
        let value: Vec<u8> = value.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect();
        part(true, name, &value, &[])
    });
    let n: Vec<u32> = version.split('.').map(|n| n.parse().unwrap()).collect();
    let (high, low) = (n[0] << 16 | n[1], n[2] << 16);
    let fixed = [0xfeef04bd, 0x10000, high, low, high, low, 0x3f, 0, 0x40004, 1, 0, 0, 0].map(u32::to_le_bytes).concat();
    let english = [0x09, 0x04, 0xb0, 0x04];
    part(false, "VS_VERSION_INFO", &fixed, &[
        part(true, "StringFileInfo", &[], &[part(true, "040904b0", &[], &texts)]),
        part(true, "VarFileInfo", &[], &[part(false, "Translation", &english, &[])]),
    ])
}

/// Packs them the way the linker wants it: as a resource file. A manifest is kind 24, facts about the file are 16.
fn resource(text: &str) -> Vec<u8> {
    let entry = |kind: u16, name: u16, data: &[u8]| {
        let mut out = [data.len() as u32, 32].map(u32::to_le_bytes).concat();
        out.extend([0xffff, kind, 0xffff, name].map(u16::to_le_bytes).concat());
        out.extend([0; 16]);
        out.extend(data);
        out.resize(out.len().next_multiple_of(4), 0);
        out
    };
    [entry(0, 0, &[]), entry(24, 1, text.as_bytes()), entry(16, 1, &about())].concat()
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
