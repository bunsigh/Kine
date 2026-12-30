// Stand-in for dlltool. The one that ships with Rust needs an assembler that Rust does not bring along,
// so this hands the job to Rust's own linker, which can write the same import libraries.
// Build: rustc -O tools/dlltool.rs -o tools/dlltool.exe
use std::{env, process::{exit, Command}};

fn main() {
    let args: Vec<String> = env::args().collect();
    let after = |flag: &str| args.iter().position(|a| a == flag).and_then(|i| args.get(i + 1)).cloned();
    let (Some(def), Some(out), Some(dll)) = (after("-d"), after("-l"), after("-D")) else { exit(2) };
    // Rust gives the name of the DLL on the command line, the linker wants it inside the file.
    let text = std::fs::read_to_string(&def).unwrap();
    std::fs::write(&def, format!("LIBRARY \"{dll}\"\n{text}")).unwrap();
    let lld = env::var("USERPROFILE").unwrap()
        + r"\.rustup\toolchains\stable-x86_64-pc-windows-gnu\lib\rustlib\x86_64-pc-windows-gnu\bin\rust-lld.exe";
    let status = Command::new(lld)
        .args(["-flavor", "link", "/lib", "/machine:x64", "/nologo"])
        .arg(format!("/def:{def}"))
        .arg(format!("/out:{out}"))
        .status();
    exit(status.ok().and_then(|s| s.code()).unwrap_or(1));
}
