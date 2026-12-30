// Stand-in for ld. The linker that ships with Rust for this setup is an old GNU one that breaks
// programs using several copies of the same Windows library, so this hands the job to Rust's newer one.
// Build: rustc -O tools/ld.rs -o tools/linker/ld.exe
use std::{env, fs, process::{exit, Command, id}};

/// Long commands arrive in a file, with spaces written as "\ ", which the newer linker misreads.
fn unpack(text: &str) -> Vec<String> {
    let (mut list, mut word, mut quote, mut any) = (Vec::new(), String::new(), None, false);
    let mut letters = text.chars();
    while let Some(c) = letters.next() {
        match c {
            '\\' => word.extend(letters.next()),
            '"' | '\'' if quote.is_none() => (quote, any) = (Some(c), true),
            c if quote == Some(c) => quote = None,
            c if c.is_whitespace() && quote.is_none() => {
                if any || !word.is_empty() {
                    list.push(std::mem::take(&mut word));
                }
                any = false;
            }
            c => word.push(c),
        }
    }
    if any || !word.is_empty() {
        list.push(word);
    }
    list
}

fn main() {
    let lld = env::var("USERPROFILE").unwrap()
        + r"\.rustup\toolchains\stable-x86_64-pc-windows-gnu\lib\rustlib\x86_64-pc-windows-gnu\bin\rust-lld.exe";
    let mut lines = String::new();
    for arg in env::args().skip(1) {
        let parts = match arg.strip_prefix('@') {
            Some(file) => unpack(&fs::read_to_string(file).unwrap()),
            None => vec![arg],
        };
        for part in parts {
            lines += &format!("\"{}\"\n", part.replace('\\', "/"));
        }
    }
    let list = env::temp_dir().join(format!("kine-link-{}.txt", id()));
    fs::write(&list, lines).unwrap();
    let status = Command::new(lld).args(["-flavor", "gnu"]).arg(format!("@{}", list.display())).status();
    let _ = fs::remove_file(&list);
    exit(status.ok().and_then(|s| s.code()).unwrap_or(1));
}
