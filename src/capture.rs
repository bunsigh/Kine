//! Finds screens and windows, and hands over their newest picture.
//! Uses Windows Graphics Capture, so games and covered windows work.

use std::sync::{Arc, Mutex};

use windows::Foundation::{TimeSpan, TypedEventHandler};
use windows::Graphics::Capture::*;
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::System::WinRT::Direct3D11::*;
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, Interface, Result, factory};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Handle {
    Screen(isize),
    Window(isize),
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Target {
    pub handle: Handle,
    pub name: String,
}

/// Every screen first, then every open window.
pub fn targets() -> Vec<Target> {
    let mut list: Vec<Target> = Vec::new();
    unsafe {
        let param = LPARAM(&mut list as *mut _ as isize);
        let _ = EnumDisplayMonitors(None, None, Some(add_screen), param);
        list.sort_by_key(|t| !t.name.contains("main")); // the main screen comes first
        for (i, t) in list.iter_mut().enumerate() {
            t.name = format!("Screen {}{}", i + 1, t.name);
        }
        let _ = EnumWindows(Some(add_window), param);
    }
    list
}

unsafe extern "system" fn add_screen(m: HMONITOR, _: HDC, _: *mut RECT, param: LPARAM) -> BOOL {
    unsafe {
        let list = &mut *(param.0 as *mut Vec<Target>);
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        if GetMonitorInfoW(m, &mut info).as_bool() {
            let r = info.rcMonitor;
            let main = if info.dwFlags & 1 != 0 { ", main" } else { "" };
            list.push(Target {
                handle: Handle::Screen(m.0 as isize),
                name: format!(" ({} x {}{main})", r.right - r.left, r.bottom - r.top),
            });
        }
        true.into()
    }
}

unsafe extern "system" fn add_window(hwnd: HWND, param: LPARAM) -> BOOL {
    unsafe {
        let list = &mut *(param.0 as *mut Vec<Target>);
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let mut hidden = 0u32; // Store apps keep invisible windows around
        let _ = DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, &mut hidden as *mut _ as _, 4);
        let tool = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0 != 0;
        if !IsWindowVisible(hwnd).as_bool() || hidden != 0 || tool || pid == GetCurrentProcessId() {
            return true.into();
        }
        let mut text = [0u16; 256];
        let len = GetWindowTextW(hwnd, &mut text) as usize;
        let name = String::from_utf16_lossy(&text[..len]);
        if !name.trim().is_empty() && name != "Program Manager" {
            list.push(Target { handle: Handle::Window(hwnd.0 as isize), name });
        }
        true.into()
    }
}

/// The Direct3D device is made for use from several threads (see make_device), Rust just can't know.
struct Shared(IDirect3DDevice);
unsafe impl Send for Shared {}
unsafe impl Sync for Shared {}

impl Shared {
    fn get(&self) -> &IDirect3DDevice {
        &self.0
    }
}

pub struct Capture {
    item: GraphicsCaptureItem,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    newest: Arc<Mutex<Option<Direct3D11CaptureFrame>>>,
    handle: Handle,
}

/// One picture. It goes back to Windows when dropped.
pub struct Picture {
    frame: Direct3D11CaptureFrame,
    pub texture: ID3D11Texture2D,
    pub width: u32,
    pub height: u32,
}

impl Drop for Picture {
    fn drop(&mut self) {
        let _ = self.frame.Close();
    }
}

impl Capture {
    /// `fps` is how many pictures a second will be used.
    pub fn start(device: &ID3D11Device, handle: Handle, fps: i64) -> Result<Self> {
        const FORMAT: DirectXPixelFormat = DirectXPixelFormat::B8G8R8A8UIntNormalized;
        unsafe {
            let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
            let item: GraphicsCaptureItem = match handle {
                Handle::Screen(m) => interop.CreateForMonitor(HMONITOR(m as _))?,
                Handle::Window(w) => interop.CreateForWindow(HWND(w as _))?,
            };
            let winrt: IDirect3DDevice =
                CreateDirect3D11DeviceFromDXGIDevice(&device.cast::<IDXGIDevice>()?)?.cast()?;
            let size = item.Size()?;
            let size = SizeInt32 { Width: size.Width.max(1), Height: size.Height.max(1) };

            // Four buffers: one being recorded, one waiting, two for Windows to draw into.
            let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&winrt, FORMAT, 4, size)?;
            let newest: Arc<Mutex<Option<Direct3D11CaptureFrame>>> = Default::default();

            let slot = newest.clone();
            let pool_size = Mutex::new(size);
            let winrt = Shared(winrt);
            pool.FrameArrived(&TypedEventHandler::new(
                move |pool: windows::core::Ref<Direct3D11CaptureFramePool>, _| {
                    let Some(pool) = pool.as_ref() else { return Ok(()) };
                    let frame = pool.TryGetNextFrame()?;
                    let now = frame.ContentSize()?;
                    if let Some(old) = slot.lock().unwrap().replace(frame) {
                        let _ = old.Close();
                    }
                    // The window was resized: ask for pictures of the new size.
                    let mut size = pool_size.lock().unwrap();
                    if now != *size && now.Width > 0 && now.Height > 0 {
                        *size = now;
                        pool.Recreate(winrt.get(), FORMAT, 4, now)?;
                    }
                    Ok(())
                },
            ))?;
            let session = pool.CreateCaptureSession(&item)?;
            // Not every Windows version has these, and recording works without them.
            let _ = session.SetIsBorderRequired(false);
            // Two pictures for every frame, so there is always a fresh one. More would be thrown away on a fast screen.
            let _ = session.SetMinUpdateInterval(TimeSpan { Duration: 5_000_000 / fps });
            session.StartCapture()?;
            Ok(Self { item, pool, session, newest, handle })
        }
    }

    pub fn size(&self) -> Result<(u32, u32)> {
        let s = self.item.Size()?;
        Ok((s.Width.max(0) as u32, s.Height.max(0) as u32))
    }

    /// True once the recorded window is gone. (Windows' own "closed" event never came in testing.)
    pub fn closed(&self) -> bool {
        matches!(self.handle, Handle::Window(w) if !unsafe { IsWindow(Some(HWND(w as _))) }.as_bool())
    }

    /// The newest picture, if there is a new one since last time.
    pub fn take(&self) -> Option<Picture> {
        let frame = self.newest.lock().unwrap().take()?;
        let open = || -> Result<(ID3D11Texture2D, u32, u32)> {
            let access: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
            let texture: ID3D11Texture2D = unsafe { access.GetInterface()? };
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            unsafe { texture.GetDesc(&mut desc) };
            let size = frame.ContentSize()?;
            Ok((texture, desc.Width.min(size.Width as u32), desc.Height.min(size.Height as u32)))
        };
        let (texture, width, height) = open().ok()?;
        Some(Picture { frame, texture, width, height })
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
        if let Some(frame) = self.newest.lock().unwrap().take() {
            let _ = frame.Close();
        }
    }
}
