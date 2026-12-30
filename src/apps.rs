//! Finds programs, for recording the sound of only one.

use std::path::Path;

use windows::Win32::Foundation::*;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::Diagnostics::ToolHelp::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;
use windows::core::{HSTRING, PWSTR, Result, w};

use crate::capture::{Handle, Target};

#[derive(Clone, PartialEq, Debug)]
pub struct App {
    /// The name of the file, like "RobloxPlayerBeta.exe".
    pub exe: String,
    /// The name people know, like "Roblox".
    pub name: String,
}

/// The programs these windows belong to, each once, by name. Without Windows Explorer: it starts nearly every
/// other program, and the sound of a program includes that of everything it started.
pub fn with_windows(targets: &[Target]) -> Vec<App> {
    let mut list: Vec<App> = Vec::new();
    for t in targets {
        let Handle::Window(window) = t.handle else { continue };
        let mut id = 0;
        unsafe { GetWindowThreadProcessId(HWND(window as _), Some(&mut id)) };
        let Some(path) = path_of(id) else { continue };
        let Some(exe) = Path::new(&path).file_name().map(|n| n.to_string_lossy().into_owned()) else { continue };
        if !exe.eq_ignore_ascii_case("explorer.exe") && list.iter().all(|a| !a.exe.eq_ignore_ascii_case(&exe)) {
            let name = known_name(&path).unwrap_or_else(|| exe.trim_end_matches(".exe").to_string());
            list.push(App { exe, name });
        }
    }
    list.sort_by_key(|a| a.name.to_lowercase());
    list
}

fn path_of(process: u32) -> Option<String> {
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process).ok()?;
        let (mut text, mut len) = ([0u16; 1024], 1024);
        let found = QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, PWSTR(text.as_mut_ptr()), &mut len);
        let _ = CloseHandle(handle);
        found.ok().map(|_| String::from_utf16_lossy(&text[..len as usize]))
    }
}

/// The description written inside the exe.
fn known_name(path: &str) -> Option<String> {
    unsafe {
        let file = HSTRING::from(path);
        let size = GetFileVersionInfoSizeW(&file, None);
        let mut data = vec![0u8; size as usize];
        GetFileVersionInfoW(&file, None, size, data.as_mut_ptr() as _).ok()?;
        let (mut found, mut len) = (std::ptr::null_mut(), 0);
        let read = |what: &HSTRING, found: &mut *mut _, len: &mut u32| {
            VerQueryValueW(data.as_ptr() as _, what, found, len).as_bool() && *len > 0
        };
        if !VerQueryValueW(data.as_ptr() as _, w!("\\VarFileInfo\\Translation"), &mut found, &mut len).as_bool() || len < 4 {
            return None;
        }
        let [language, letters] = (found as *const [u16; 2]).read_unaligned();
        let what = HSTRING::from(format!("\\StringFileInfo\\{language:04x}{letters:04x}\\FileDescription"));
        if !read(&what, &mut found, &mut len) {
            return None;
        }
        // The length comes from the exe too, and can be wrong.
        let left = (data.as_ptr() as usize + data.len()).saturating_sub(found as usize) / 2;
        let text = String::from_utf16_lossy(std::slice::from_raw_parts(found as *const u16, left.min(len as usize)));
        let text = plain(text.split('\0').next()?);
        (!text.is_empty()).then_some(text)
    }
}

/// Without new lines and "|". Those mean something in the settings file, so a name could change other settings.
pub fn plain(text: &str) -> String {
    text.replace(|c: char| c.is_control() || c == '|', " ").trim().to_string()
}

struct Process {
    id: u32,
    parent: u32,
    exe: String,
}

fn processes() -> Vec<Process> {
    let mut all = Vec::new();
    unsafe {
        let Ok(list) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return all };
        let mut p = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut more = Process32FirstW(list, &mut p).is_ok();
        while more {
            let len = p.szExeFile.iter().position(|c| *c == 0).unwrap_or(p.szExeFile.len());
            let exe = String::from_utf16_lossy(&p.szExeFile[..len]);
            all.push(Process { id: p.th32ProcessID, parent: p.th32ParentProcessID, exe });
            more = Process32NextW(list, &mut p).is_ok();
        }
        let _ = CloseHandle(list);
    }
    all
}

pub fn is_running(process: u32) -> bool {
    processes().iter().any(|p| p.id == process)
}

/// The number of a running program. If it runs several times, the one that started the others.
pub fn find(exe: &str) -> Option<u32> {
    let mut same = processes();
    same.retain(|p| p.exe.eq_ignore_ascii_case(exe));
    same.iter().find(|p| same.iter().all(|other| other.id != p.parent)).or(same.first()).map(|p| p.id)
}

/// Whether one of these programs started this one, directly or through others.
pub fn started_by(process: u32, exes: &[String]) -> bool {
    if exes.is_empty() {
        return false;
    }
    let all = processes();
    let mut now = process;
    // A program's number is used again after it ends, so only an older program can be the real parent.
    for _ in 0..32 {
        let Some(parent) = all.iter().find(|p| p.id == now).and_then(|p| all.iter().find(|q| q.id == p.parent)) else {
            return false;
        };
        if parent.id == now || !matches!((born(parent.id), born(now)), (Some(a), Some(b)) if a <= b) {
            return false;
        }
        if exes.iter().any(|e| e.eq_ignore_ascii_case(&parent.exe)) {
            return true;
        }
        now = parent.id;
    }
    false
}

fn born(process: u32) -> Option<u64> {
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process).ok()?;
        let mut times = [FILETIME::default(); 4];
        let [made, ended, kernel, user] = &mut times;
        let read = GetProcessTimes(handle, made, ended, kernel, user);
        let _ = CloseHandle(handle);
        read.ok()?;
        Some((times[0].dwHighDateTime as u64) << 32 | times[0].dwLowDateTime as u64)
    }
}

/// Notices when a program ends.
pub struct Running(HANDLE);

impl Running {
    pub fn open(process: u32) -> Result<Self> {
        unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, process).map(Self) }
    }

    pub fn still_there(&self) -> bool {
        unsafe { WaitForSingleObject(self.0, 0) == WAIT_TIMEOUT }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::process::CommandExt;

    #[test]
    fn knows_who_started_a_program() {
        let mut parent = std::process::Command::new("cmd")
            .args(["/c", "ping -n 4 127.0.0.1 > nul"])
            .creation_flags(0x0800_0000) // no window
            .spawn()
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(1200));
        let all = processes();
        let child = all.iter().find(|p| p.parent == parent.id() && p.exe.eq_ignore_ascii_case("ping.exe")).unwrap().id;
        let names = |n: &[&str]| n.iter().map(|n| n.to_string()).collect::<Vec<_>>();
        assert!(started_by(child, &names(&["other.exe", "CMD.exe"])));
        assert!(!started_by(child, &names(&["other.exe"])));
        assert!(!started_by(child, &[]));
        assert!(!started_by(parent.id(), &names(&["ping.exe"])));
        parent.wait().unwrap();
    }
}
