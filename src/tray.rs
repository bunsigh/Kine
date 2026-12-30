//! The icon next to the clock, and its menu. It has a thread and a hidden window of its own.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::thread;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, PCWSTR, Result, w};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Pick {
    Open = 1,
    Record,
    SaveReplay,
    Quit,
}

/// How the icon and its menu look right now.
pub struct Look {
    pub recording: bool,
    /// The words in the menu, and whether they can be clicked.
    pub record: (String, bool),
    pub replay: (String, bool),
}

struct Tray {
    look: Box<dyn Fn() -> Look>,
    picked: Box<dyn Fn(Pick)>,
}

/// Something changed: draw the icon again.
const CHANGED: u32 = WM_APP;
/// The icon was clicked.
const CLICKED: u32 = WM_APP + 1;

static WINDOW: AtomicIsize = AtomicIsize::new(0);
static SHOWN: AtomicBool = AtomicBool::new(false);
/// Windows sends this message when the taskbar started again, and all icons are gone.
static NEW_TASKBAR: OnceLock<u32> = OnceLock::new();

thread_local! {
    static TRAY: RefCell<Option<Rc<Tray>>> = const { RefCell::new(None) };
}

/// Puts the icon there. Both functions are called on the icon's own thread.
pub fn start(look: impl Fn() -> Look + Send + 'static, picked: impl Fn(Pick) + Send + 'static) {
    thread::spawn(move || unsafe {
        TRAY.set(Some(Rc::new(Tray { look: Box::new(look), picked: Box::new(picked) })));
        let _ = NEW_TASKBAR.set(RegisterWindowMessageW(w!("TaskbarCreated")));
        let class = WNDCLASSW { lpfnWndProc: Some(answer), lpszClassName: w!("Kine tray"), ..Default::default() };
        RegisterClassW(&class);
        let window = CreateWindowExW(
            Default::default(), w!("Kine tray"), None, WS_OVERLAPPED, 0, 0, 0, 0, None, None, None, None,
        );
        let Ok(window) = window else { return };
        WINDOW.store(window.0 as isize, Ordering::Relaxed);
        draw(window);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            DispatchMessageW(&msg);
        }
    });
}

/// Is there an icon to come back from?
pub fn shown() -> bool {
    SHOWN.load(Ordering::Relaxed)
}

pub fn refresh() {
    let window = HWND(WINDOW.load(Ordering::Relaxed) as _);
    if !window.is_invalid() {
        let _ = unsafe { PostMessageW(Some(window), CHANGED, WPARAM(0), LPARAM(0)) };
    }
}

/// Takes the icon away. Otherwise it stays there until the mouse touches it.
pub fn remove() {
    SHOWN.store(false, Ordering::Relaxed);
    let _ = unsafe { Shell_NotifyIconW(NIM_DELETE, &about(HWND(WINDOW.load(Ordering::Relaxed) as _))) };
}

fn about(window: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW { cbSize: size_of::<NOTIFYICONDATAW>() as u32, hWnd: window, uID: 1, ..Default::default() }
}

fn tray() -> Option<Rc<Tray>> {
    TRAY.with_borrow(|t| t.clone())
}

fn draw(window: HWND) {
    let Some(tray) = tray() else { return };
    let recording = (tray.look)().recording;
    unsafe {
        let Ok(icon) = icon(GetSystemMetrics(SM_CXSMICON).max(16) as usize, recording) else { return };
        let mut data = about(window);
        data.uFlags = NIF_ICON | NIF_TIP | NIF_MESSAGE;
        data.uCallbackMessage = CLICKED;
        data.hIcon = icon;
        for (to, from) in data.szTip.iter_mut().zip((if recording { "Kine, recording" } else { "Kine" }).encode_utf16()) {
            *to = from;
        }
        let there = Shell_NotifyIconW(NIM_MODIFY, &data).as_bool() || Shell_NotifyIconW(NIM_ADD, &data).as_bool();
        SHOWN.store(there, Ordering::Relaxed);
        let _ = DestroyIcon(icon); // Windows keeps its own copy
    }
}

fn menu(window: HWND) -> Result<()> {
    let Some(tray) = tray() else { return Ok(()) };
    let look = (tray.look)();
    unsafe {
        let menu = CreatePopupMenu()?;
        let add = |pick: Pick, text: &str, on: bool| {
            AppendMenuW(menu, if on { MF_STRING } else { MF_GRAYED }, pick as usize, &HSTRING::from(text))
        };
        add(Pick::Open, "Open Kine", true)?;
        SetMenuDefaultItem(menu, Pick::Open as u32, 0)?;
        add(Pick::Record, &look.record.0, look.record.1)?;
        add(Pick::SaveReplay, &look.replay.0, look.replay.1)?;
        AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null())?;
        add(Pick::Quit, "Quit", true)?;

        let mut at = POINT::default();
        let _ = GetCursorPos(&mut at);
        let _ = SetForegroundWindow(window); // or the menu does not close when you click next to it
        let picked = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_BOTTOMALIGN | TPM_RIGHTBUTTON, at.x, at.y, None, window, None);
        DestroyMenu(menu)?;
        let all = [Pick::Open, Pick::Record, Pick::SaveReplay, Pick::Quit];
        if let Some(pick) = all.into_iter().find(|p| *p as i32 == picked.0) {
            (tray.picked)(pick);
        }
    }
    Ok(())
}

unsafe extern "system" fn answer(window: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        CHANGED => draw(window),
        CLICKED => match lparam.0 as u32 {
            WM_LBUTTONUP => {
                if let Some(tray) = tray() {
                    (tray.picked)(Pick::Open);
                }
            }
            WM_RBUTTONUP => {
                let _ = menu(window);
            }
            _ => {}
        },
        _ if Some(&msg) == NEW_TASKBAR.get() => draw(window),
        _ => return unsafe { DefWindowProcW(window, msg, wparam, lparam) },
    }
    LRESULT(0)
}

/// Kine's picture in a small size, with a red dot while recording.
pub fn icon(size: usize, recording: bool) -> Result<HICON> {
    let big = crate::icon::pixels();
    const BIG: usize = crate::icon::SIZE;
    let mut pixels = Vec::with_capacity(size * size * 4);
    for y in 0..size {
        for x in 0..size {
            // The average of what this pixel covers. See-through pixels have no say in the colour.
            let (mut sum, mut count) = ([0u32; 4], 0);
            let range = |i: usize| i * BIG / size..((i + 1) * BIG).div_ceil(size);
            for by in range(y) {
                for bx in range(x) {
                    let p = &big[(by * BIG + bx) * 4..][..4];
                    let alpha = p[3] as u32;
                    for c in 0..3 {
                        sum[c] += p[c] as u32 * alpha;
                    }
                    sum[3] += alpha;
                    count += 1;
                }
            }
            let colour = |c: usize| (sum[c] / sum[3].max(1)) as f32;
            let mut p = [colour(0), colour(1), colour(2), (sum[3] / count) as f32];
            if recording {
                let n = size as f32;
                let from_middle = (x as f32 + 0.5 - n * 0.72).hypot(y as f32 + 0.5 - n * 0.72);
                let dot = (n * 0.28 - from_middle + 0.5).clamp(0.0, 1.0);
                for (have, want) in p.iter_mut().zip([230.0, 40.0, 54.0, 255.0]) {
                    *have += (want - *have) * dot;
                }
            }
            pixels.extend([p[2], p[1], p[0], p[3]].map(|v| v.round() as u8));
        }
    }
    let mask = vec![0u8; size.div_ceil(16) * 2 * size];
    unsafe { CreateIcon(None, size as i32, size as i32, 1, 32, mask.as_ptr(), pixels.as_ptr()) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn puts_an_icon_by_the_clock() {
        let look = || Look { recording: true, record: ("Record".into(), true), replay: ("Save replay".into(), true) };
        let (send, picked) = std::sync::mpsc::channel();
        start(look, move |p| send.send(p).unwrap());
        thread::sleep(Duration::from_millis(500));
        assert!(shown());
        let window = HWND(WINDOW.load(Ordering::Relaxed) as _);
        let icon = NOTIFYICONIDENTIFIER {
            cbSize: size_of::<NOTIFYICONIDENTIFIER>() as u32,
            hWnd: window,
            uID: 1,
            ..Default::default()
        };
        assert!(unsafe { Shell_NotifyIconGetRect(&icon) }.is_ok());
        unsafe { PostMessageW(Some(window), CLICKED, WPARAM(1), LPARAM(WM_LBUTTONUP as isize)) }.unwrap();
        assert_eq!(picked.recv_timeout(Duration::from_secs(2)), Ok(Pick::Open));
        remove();
        assert!(unsafe { Shell_NotifyIconGetRect(&icon) }.is_err());
    }
}
