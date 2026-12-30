//! The small red dot in the corner of the screen while recording. Clicks go through it, and it is not in the video.

use std::sync::{Mutex, mpsc};
use std::thread;

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{Result, w};

use crate::capture::Handle;

/// The thread that shows the dot, while there is one.
static THREAD: Mutex<Option<u32>> = Mutex::new(None);

/// Shows the dot on the screen that is being recorded, or takes it away.
pub fn show(on: Option<Handle>) {
    let mut now = THREAD.lock().unwrap();
    match (on, *now) {
        (Some(target), None) => {
            let (send, id) = mpsc::channel();
            thread::spawn(move || unsafe {
                let mut msg = MSG::default();
                let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE); // gives this thread a message queue
                let _ = send.send(GetCurrentThreadId());
                let Ok(window) = open(target) else { return };
                while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                    DispatchMessageW(&msg);
                }
                let _ = DestroyWindow(window);
            });
            *now = id.recv().ok();
        }
        (None, Some(id)) => {
            let _ = unsafe { PostThreadMessageW(id, WM_QUIT, WPARAM(0), LPARAM(0)) };
            *now = None;
        }
        _ => {}
    }
}

unsafe extern "system" fn answer(window: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe { DefWindowProcW(window, msg, wparam, lparam) }
}

fn open(target: Handle) -> Result<HWND> {
    unsafe {
        let screen = match target {
            Handle::Screen(m) => HMONITOR(m as _),
            Handle::Window(window) => MonitorFromWindow(HWND(window as _), MONITOR_DEFAULTTOPRIMARY),
        };
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        GetMonitorInfoW(screen, &mut info).ok()?;
        let area = info.rcMonitor;
        let size = ((area.bottom - area.top) / 77).max(12); // 14 on a 1080p screen
        let at = POINT { x: area.right - size * 2, y: area.top + size };

        let class = WNDCLASSW { lpfnWndProc: Some(answer), lpszClassName: w!("Kine dot"), ..Default::default() };
        RegisterClassW(&class);
        let kind = WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
        let window =
            CreateWindowExW(kind, w!("Kine dot"), None, WS_POPUP, at.x, at.y, size, size, None, None, None, None)?;
        // Rather no dot than a dot in the video.
        let shown = SetWindowDisplayAffinity(window, WDA_EXCLUDEFROMCAPTURE).and_then(|_| draw(window, at, size));
        if let Err(e) = shown {
            let _ = DestroyWindow(window);
            return Err(e);
        }
        let _ = ShowWindow(window, SW_SHOWNOACTIVATE);
        Ok(window)
    }
}

fn draw(window: HWND, at: POINT, size: i32) -> Result<()> {
    unsafe {
        let mut about = BITMAPINFO::default();
        about.bmiHeader = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: size,
            biHeight: -size,
            biPlanes: 1,
            biBitCount: 32,
            ..Default::default()
        };
        let mut pixels = std::ptr::null_mut();
        let picture = CreateDIBSection(None, &about, DIB_RGB_COLORS, &mut pixels, None, 0)?;
        let pixels = std::slice::from_raw_parts_mut(pixels as *mut [u8; 4], (size * size) as usize);
        let middle = size as f32 / 2.0;
        for (i, p) in pixels.iter_mut().enumerate() {
            let (x, y) = ((i as i32 % size) as f32 + 0.5, (i as i32 / size) as f32 + 0.5);
            let cover = (middle - (x - middle).hypot(y - middle)).clamp(0.0, 1.0);
            *p = [54.0, 40.0, 230.0, 255.0].map(|v| (v * cover) as u8);
        }
        let canvas = CreateCompatibleDC(None);
        let old = SelectObject(canvas, picture.into());
        let blend = BLENDFUNCTION { SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8, ..Default::default() };
        let (whole, from) = (SIZE { cx: size, cy: size }, POINT::default());
        let done = UpdateLayeredWindow(
            window, None, Some(&at), Some(&whole), Some(canvas), Some(&from), COLORREF(0), Some(&blend), ULW_ALPHA,
        );
        SelectObject(canvas, old);
        let _ = DeleteDC(canvas);
        let _ = DeleteObject(picture.into());
        done
    }
}
