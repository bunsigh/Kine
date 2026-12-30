//! Looks on GitHub for a newer Kine, and puts it in the place of this one.

use std::ffi::c_void;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

use windows::Win32::Networking::WinHttp::*;
use windows::Win32::Security::Cryptography::{BCRYPT_SHA256_ALG_HANDLE, BCryptHash};
use windows::core::{HSTRING, PCWSTR, w};

const LATEST: &str = "https://api.github.com/repos/bunsigh/Kine/releases/latest";
const FILES: &str = "https://github.com/bunsigh/Kine/releases/download";
pub const PAGE: PCWSTR = w!("https://github.com/bunsigh/Kine/releases");
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// A new Kine gets this when the old one opens it.
pub const UPDATED: &str = "--updated";

#[derive(Clone, PartialEq, Debug)]
pub struct Release {
    pub version: String,
    /// The fingerprint GitHub gives for the file.
    sha256: String,
}

/// The newest release, if it is newer than this Kine.
pub fn look() -> Result<Option<Release>, String> {
    let text = String::from_utf8_lossy(&get(LATEST, 1 << 20, |_| {})?).into_owned();
    let release = read(&text).ok_or("GitHub gave an answer that Kine doesn't understand.")?;
    Ok(Some(release).filter(|r| numbers(&r.version) > numbers(VERSION)))
}

/// Downloads the release and makes sure it is the file that was published.
pub fn download(release: &Release, progress: impl FnMut(usize)) -> Result<Vec<u8>, String> {
    let file = get(&format!("{FILES}/v{}/Kine.exe", release.version), 200 << 20, progress)?;
    let mut sum = [0u8; 32];
    let done = unsafe { BCryptHash(BCRYPT_SHA256_ALG_HANDLE, None, &file, &mut sum) };
    let sum: String = sum.iter().map(|b| format!("{b:02x}")).collect();
    if done.is_err() || sum != release.sha256 {
        return Err("The download was damaged, so nothing was changed. Try again.".into());
    }
    Ok(file)
}

/// This program, the new one next to it, and where the old one goes.
fn places() -> Result<[PathBuf; 3], String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    Ok([exe.with_extension("exe.new"), exe.with_extension("exe.old"), exe])
}

/// Puts the new file in the place of this program. Windows allows renaming a program that is open.
pub fn swap(file: &[u8]) -> Result<(), String> {
    let [new, old, exe] = places()?;
    let failed = |e: std::io::Error| format!("Could not replace Kine.exe, so nothing was changed: {e}");
    let _ = fs::remove_file(&old);
    let written = fs::write(&new, file).and_then(|_| fs::rename(&exe, &old));
    if let Err(e) = written.and_then(|_| fs::rename(&new, &exe).inspect_err(|_| drop(fs::rename(&old, &exe)))) {
        let _ = fs::remove_file(&new);
        return Err(failed(e));
    }
    Ok(())
}

/// Opens the new Kine. When Windows refuses to, the old one comes back.
pub fn open_new() {
    let Ok([_, old, exe]) = places() else { return };
    if Command::new(&exe).arg(UPDATED).spawn().is_err() && fs::rename(&old, &exe).is_ok() {
        let _ = Command::new(&exe).spawn();
    }
}

/// Deletes the old Kine, as soon as it has closed.
pub fn tidy() {
    let Ok([_, old, _]) = places() else { return };
    for _ in 0..20 {
        if !old.exists() || fs::remove_file(&old).is_ok() {
            return;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

/// Finds the version and the fingerprint of Kine.exe in GitHub's answer.
fn read(text: &str) -> Option<Release> {
    let version = values(text, "tag_name").next()?.1.trim_start_matches('v').to_string();
    if version.is_empty() || !version.chars().all(|c| c.is_ascii_digit() || c == '.') {
        return None;
    }
    let (at, _) = values(text, "name").find(|(_, name)| *name == "Kine.exe")?;
    let sha256 = values(&text[at..], "digest").next()?.1.strip_prefix("sha256:")?.to_lowercase();
    Some(Release { version, sha256 })
}

/// All texts with this name in a piece of JSON, and where they end.
fn values<'a>(text: &'a str, name: &str) -> impl Iterator<Item = (usize, &'a str)> {
    let name = format!("\"{name}\"");
    let mut at = 0;
    std::iter::from_fn(move || {
        loop {
            at += text[at..].find(&name)? + name.len();
            let rest = text[at..].trim_start().strip_prefix(':').map(str::trim_start);
            if let Some(value) = rest.and_then(|r| r.strip_prefix('"')).and_then(|r| r.split('"').next()) {
                return Some((at, value));
            }
        }
    })
}

fn numbers(version: &str) -> Vec<u32> {
    let mut list: Vec<u32> = version.split('.').map(|n| n.parse().unwrap_or(0)).collect();
    list.resize(4, 0); // 1.2 is the same as 1.2.0
    list
}

/// Something of WinHTTP that has to be closed again.
struct Open(*mut c_void);

impl Open {
    fn new(handle: *mut c_void) -> windows::core::Result<Self> {
        if handle.is_null() { Err(windows::core::Error::from_thread()) } else { Ok(Self(handle)) }
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        let _ = unsafe { WinHttpCloseHandle(self.0) };
    }
}

/// Gets a file from the internet. Tells how much is there, in percent.
fn get(url: &str, limit: usize, mut progress: impl FnMut(usize)) -> Result<Vec<u8>, String> {
    let (kind, rest) = url.split_once("://").unwrap_or_default();
    let (host, path) = rest.split_once('/').unwrap_or_default();
    let (host, port) = host.split_once(':').unwrap_or((host, if kind == "https" { "443" } else { "80" }));
    let flags = if kind == "https" { WINHTTP_FLAG_SECURE } else { Default::default() };
    let mut run = || -> windows::core::Result<(u32, Vec<u8>)> {
        unsafe {
            let none = PCWSTR::null();
            let session = Open::new(WinHttpOpen(w!("Kine"), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, none, none, 0))?;
            WinHttpSetTimeouts(session.0, 10_000, 10_000, 10_000, 20_000)?;
            let port = port.parse().unwrap_or(443);
            let server = Open::new(WinHttpConnect(session.0, &HSTRING::from(host), port, 0))?;
            let path = HSTRING::from(format!("/{path}"));
            let ask = WinHttpOpenRequest(server.0, w!("GET"), &path, none, none, std::ptr::null(), flags);
            let ask = Open::new(ask)?;
            WinHttpSendRequest(ask.0, None, None, 0, 0, 0)?;
            WinHttpReceiveResponse(ask.0, std::ptr::null_mut())?;
            let number = |what: u32| {
                let (mut value, mut size) = (0u32, 4u32);
                let to = Some(&mut value as *mut u32 as *mut c_void);
                let what = what | WINHTTP_QUERY_FLAG_NUMBER;
                WinHttpQueryHeaders(ask.0, what, none, to, &mut size, std::ptr::null_mut()).map(|_| value)
            };
            let status = number(WINHTTP_QUERY_STATUS_CODE)?;
            let whole = number(WINHTTP_QUERY_CONTENT_LENGTH).unwrap_or(0) as usize;
            let mut data = Vec::new();
            let mut block = vec![0u8; 1 << 16];
            loop {
                let mut got = 0;
                WinHttpReadData(ask.0, block.as_mut_ptr() as _, block.len() as u32, &mut got)?;
                if got == 0 || data.len() > limit {
                    return Ok((status, data));
                }
                data.extend_from_slice(&block[..got as usize]);
                if whole > 0 {
                    progress(data.len() * 100 / whole);
                }
            }
        }
    };
    match run() {
        Ok((200, data)) if data.len() <= limit => Ok(data),
        Ok((status, _)) => Err(format!("GitHub can't be reached right now ({status}). Try again later.")),
        Err(_) => Err("Can't reach GitHub. Is the internet on?".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn understands_what_github_says() {
        let text = r#"{"tag_name": "v1.10.0", "name": "Kine 1.10.0", "assets": [
            {"name": "notes.txt", "digest": "sha256:00"},
            {"name":"Kine.exe","uploader":{"login":"bunsigh"},"size":5,"digest":"sha256:AB12"}],
            "body": "a \"tag_name\": \"v9\" in the text"}"#;
        assert_eq!(read(text), Some(Release { version: "1.10.0".into(), sha256: "ab12".into() }));
        assert_eq!(read(&text.replace("v1.10.0", "../evil")), None);
        assert_eq!(read(&text.replace("Kine.exe", "Other.exe")), None);
        assert_eq!(read("<html>"), None);
        assert!(numbers("1.10.0") > numbers("1.9.2") && numbers("2") > numbers("1.10.0"));
        assert_eq!(numbers("1.2"), numbers("1.2.0"));
    }
}
