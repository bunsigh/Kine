//! Opening Kine together with Windows. Windows keeps a list of programs for that in the registry.

use windows::Win32::System::Registry::*;
use windows::core::{HSTRING, PCWSTR, w};

const LIST: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
const NAME: PCWSTR = w!("Kine");
/// Kine gets this when Windows opens it, and then only shows its icon by the clock.
pub const QUIET: &str = "--tray";

fn command() -> String {
    format!("\"{}\" {QUIET}", std::env::current_exe().unwrap_or_default().display())
}

fn listed() -> Option<String> {
    let mut text = [0u16; 1024];
    let mut size = size_of_val(&text) as u32;
    let to = Some(text.as_mut_ptr() as *mut _);
    unsafe { RegGetValueW(HKEY_CURRENT_USER, LIST, NAME, RRF_RT_REG_SZ, None, to, Some(&mut size)) }.ok().ok()?;
    let len = text.iter().position(|c| *c == 0)?;
    Some(String::from_utf16_lossy(&text[..len]))
}

/// Is it on? If Kine was moved since then, this also tells Windows where it is now.
pub fn is_on() -> bool {
    match listed() {
        Some(text) => text == command() || set(true),
        None => false,
    }
}

/// Turns it on or off, and tells which of the two it is now.
pub fn set(on: bool) -> bool {
    unsafe {
        if on {
            let text = HSTRING::from(command());
            let size = (text.len() as u32 + 1) * 2; // with the zero at the end
            let _ = RegSetKeyValueW(HKEY_CURRENT_USER, LIST, NAME, REG_SZ.0, Some(text.as_ptr() as _), size);
        } else {
            let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, LIST, NAME);
        }
    }
    listed().is_some()
}
