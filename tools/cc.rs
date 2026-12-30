//! Stands in for a C compiler ("gcc") and "ar", so you do not have to install them.
//!
//! DeepFilterNet's maths library (tract) has some routines written in assembly. Its build asks a C compiler
//! to assemble them and "ar" to put them in one file. Rust can assemble too, so this passes the work on.
//!
//! Build with: rustc -O tools/cc.rs -o tools/cc.exe

use std::process::{Command, exit};
use std::{env, fs};

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let after = |flag: &str| args.iter().position(|a| a == flag).and_then(|i| args.get(i + 1));
    if let (Some(from), Some(to)) = (args.iter().find(|a| a.ends_with(".S")), after("-o")) {
        assemble(from, to);
    } else if args.first().is_some_and(|a| a.starts_with(['c', 'q', 'r'])) {
        collect(&args[1], &args[2..]);
    } else if args.first().is_some_and(|a| !a.starts_with('s')) {
        // The build only asks which compiler this is, and copes with not getting an answer.
        exit(1);
    }
}

fn assemble(from: &str, to: &str) {
    let from = fs::canonicalize(from).unwrap();
    let code = format!(
        "#![no_std]\ncore::arch::global_asm!(include_str!(r\"{}\"), options(raw));\n",
        from.display().to_string().trim_start_matches(r"\\?\")
    );
    let rust = format!("{to}.rs");
    fs::write(&rust, code).unwrap();
    let done = Command::new(env::var("RUSTC").unwrap_or("rustc".into()))
        .args(["-Awarnings", "--crate-type=lib", "--crate-name=asm", "--edition=2021", "-Cpanic=abort", "-Ccodegen-units=1"])
        .args(["-Ctarget-feature=+avx2,+fma,+avx512f", "--target=x86_64-pc-windows-gnu"])
        .arg(format!("--emit=obj={to}"))
        .arg(&rust)
        .status()
        .unwrap();
    exit(done.code().unwrap_or(1));
}

/// Writes the files one after the other into an archive, or adds them to it.
fn collect(to: &str, files: &[String]) {
    let mut all = fs::read(to).unwrap_or(b"!<arch>\n".to_vec());
    for f in files {
        let data = fs::read(f).unwrap();
        // The names only have to be short and different.
        let name = format!("{}.o/", all.len());
        all.extend(format!("{name:<16}{:<12}{:<6}{:<6}{:<8}{:<10}`\n", 0, 0, 0, 644, data.len()).bytes());
        all.extend(&data);
        if data.len() % 2 == 1 {
            all.push(b'\n');
        }
    }
    fs::write(to, all).unwrap();
}
