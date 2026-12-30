//! Kine's picture, or one of your own. Your own one is kept in a file next to Kine, and only you see it.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use windows::Win32::Foundation::GENERIC_READ;
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::StructuredStorage::CreateStreamOnHGlobal;
use windows::Win32::System::Com::*;
use windows::Win32::UI::Shell::*;
use windows::core::{HSTRING, Interface, Result};

/// How wide and high `pixels` are.
pub const SIZE: usize = 64;
const SIZES: [u32; 5] = [256, 64, 48, 32, 16];

static OWN: Mutex<Option<Arc<Vec<u8>>>> = Mutex::new(None);

fn file() -> PathBuf {
    std::env::current_exe().unwrap_or_default().with_file_name("My icon.ico")
}

/// The picture as red, green, blue and see-through. The normal one is made from assets/icon.png by tools/icon.py.
pub fn pixels() -> Arc<Vec<u8>> {
    let own = OWN.lock().unwrap().clone();
    own.unwrap_or_else(|| Arc::new(include_bytes!("../assets/icon.rgba").to_vec()))
}

pub fn is_own() -> bool {
    OWN.lock().unwrap().is_some()
}

/// Brings back your own picture from last time.
pub fn load() {
    start_com();
    if let Ok(own) = read(&file(), SIZE as u32) {
        *OWN.lock().unwrap() = Some(Arc::new(own));
    }
}

/// Uses this picture from now on.
pub fn pick(picture: &Path) -> Result<()> {
    start_com();
    let own = read(picture, SIZE as u32)?;
    let images = SIZES.iter().map(|n| Ok((*n, png(&read(picture, *n)?, *n)?))).collect::<Result<Vec<_>>>()?;
    fs::write(file(), ico(&images))?;
    *OWN.lock().unwrap() = Some(Arc::new(own));
    shortcuts(Some(&file()));
    Ok(())
}

/// Back to Kine's own picture.
pub fn normal() {
    if OWN.lock().unwrap().take().is_none() {
        return;
    }
    start_com();
    shortcuts(None);
    let _ = fs::remove_file(file());
}

fn start_com() {
    let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }; // no problem if it already runs
}

fn factory() -> Result<IWICImagingFactory> {
    unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }
}

/// Opens any picture Windows knows, fitted into a square. What is left over is see-through.
fn read(from: &Path, size: u32) -> Result<Vec<u8>> {
    unsafe {
        let f = factory()?;
        let open = f.CreateDecoderFromFilename(&HSTRING::from(from), None, GENERIC_READ, WICDecodeMetadataCacheOnDemand)?;
        // An icon file holds several sizes, take the biggest.
        let (mut best, mut width) = (open.GetFrame(0)?, 0);
        for i in 0..open.GetFrameCount()? {
            let (frame, mut w, mut h) = (open.GetFrame(i)?, 0, 0);
            frame.GetSize(&mut w, &mut h)?;
            if w > width {
                (best, width) = (frame, w);
            }
        }
        // Colours are weighed by how see-through they are, or the edges turn dark.
        let weighed = f.CreateFormatConverter()?;
        weighed.Initialize(&best, &GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom)?;
        let (mut w, mut h) = (0, 0);
        weighed.GetSize(&mut w, &mut h)?;
        let big = w.max(h).max(1) as u64;
        let fit = |n: u32| ((n as u64 * size as u64 + big / 2) / big).clamp(1, size as u64) as u32;
        let (fw, fh) = (fit(w), fit(h));
        let small = f.CreateBitmapScaler()?;
        small.Initialize(&weighed, fw, fh, WICBitmapInterpolationModeFant)?;
        let mut data = vec![0u8; (fw * fh * 4) as usize];
        small.CopyPixels(std::ptr::null(), fw * 4, &mut data)?;

        let mut out = vec![0u8; (size * size * 4) as usize];
        let (left, top) = ((size - fw) / 2, (size - fh) / 2);
        for (y, row) in data.chunks_exact(fw as usize * 4).enumerate() {
            for (x, p) in row.chunks_exact(4).enumerate() {
                let at = (((top + y as u32) * size + left + x as u32) * 4) as usize;
                let alpha = p[3] as u32;
                let colour = |v: u8| ((v as u32 * 255 + alpha / 2) / alpha.max(1)).min(255) as u8;
                out[at..at + 4].copy_from_slice(&[colour(p[2]), colour(p[1]), colour(p[0]), p[3]]);
            }
        }
        Ok(out)
    }
}

fn png(pixels: &[u8], size: u32) -> Result<Vec<u8>> {
    unsafe {
        let f = factory()?;
        let stream = CreateStreamOnHGlobal(Default::default(), true)?;
        let encoder = f.CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null())?;
        encoder.Initialize(&stream, WICBitmapEncoderNoCache)?;
        let mut frame = None;
        encoder.CreateNewFrame(&mut frame, std::ptr::null_mut())?;
        let frame = frame.unwrap();
        frame.Initialize(None)?;
        frame.SetSize(size, size)?;
        frame.SetPixelFormat(&mut GUID_WICPixelFormat32bppBGRA.clone())?;
        // Windows' own order is blue first.
        let pixels: Vec<u8> = pixels.chunks_exact(4).flat_map(|p| [p[2], p[1], p[0], p[3]]).collect();
        let picture = f.CreateBitmapFromMemory(size, size, &GUID_WICPixelFormat32bppBGRA, size * 4, &pixels)?;
        frame.WriteSource(&picture, std::ptr::null())?;
        frame.Commit()?;
        encoder.Commit()?;
        let mut about = STATSTG::default();
        stream.Stat(&mut about, STATFLAG_NONAME)?;
        stream.Seek(0, STREAM_SEEK_SET, None)?;
        let mut data = vec![0u8; about.cbSize as usize];
        stream.Read(data.as_mut_ptr() as _, data.len() as u32, None).ok()?;
        Ok(data)
    }
}

/// Puts pictures of several sizes together into an icon file.
fn ico(images: &[(u32, Vec<u8>)]) -> Vec<u8> {
    let mut file = vec![0, 0, 1, 0, images.len() as u8, 0];
    let mut at = 6 + 16 * images.len();
    for (size, png) in images {
        let size = *size as u8; // 256 is written as 0
        file.extend([size, size, 0, 0, 1, 0, 32, 0]);
        file.extend((png.len() as u32).to_le_bytes());
        file.extend((at as u32).to_le_bytes());
        at += png.len();
    }
    images.iter().for_each(|(_, png)| file.extend(png));
    file
}

/// Gives Kine's shortcuts the picture too: on the desktop, in the Start menu and on the taskbar.
fn shortcuts(icon: Option<&Path>) {
    let Ok(exe) = std::env::current_exe() else { return };
    let mut places = Vec::new();
    for (id, inside) in [
        (&FOLDERID_Desktop, ""),
        (&FOLDERID_Programs, ""),
        (&FOLDERID_RoamingAppData, r"Microsoft\Internet Explorer\Quick Launch\User Pinned\TaskBar"),
    ] {
        if let Ok(path) = unsafe { SHGetKnownFolderPath(id, KNOWN_FOLDER_FLAG(0), None) } {
            places.push(PathBuf::from(unsafe { path.to_string() }.unwrap_or_default()).join(inside));
            unsafe { CoTaskMemFree(Some(path.0 as _)) };
        }
    }
    for file in places.iter().filter_map(|p| fs::read_dir(p).ok()).flatten().flatten().map(|f| f.path()) {
        if file.extension().is_some_and(|e| e.eq_ignore_ascii_case("lnk")) {
            let _ = shortcut(&file, &exe, icon.unwrap_or(&exe));
        }
    }
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None) };
}

/// Changes one shortcut, if it is one to this Kine.
fn shortcut(file: &Path, exe: &Path, icon: &Path) -> Result<()> {
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        let disk: IPersistFile = link.cast()?;
        disk.Load(&HSTRING::from(file), STGM_READWRITE)?;
        let mut target = [0u16; 1024];
        link.GetPath(&mut target, std::ptr::null_mut(), 0)?;
        let len = target.iter().position(|c| *c == 0).unwrap_or(0);
        if !String::from_utf16_lossy(&target[..len]).eq_ignore_ascii_case(&exe.to_string_lossy()) {
            return Ok(());
        }
        link.SetIconLocation(&HSTRING::from(icon), 0)?;
        disk.Save(None, true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_becomes_an_icon() {
        start_com();
        // Twice as wide as high, red, and half see-through on the right.
        let (w, h) = (200u32, 100u32);
        let wide: Vec<u8> = (0..w * h).flat_map(|i| [220, 30, 40, if i % w < 100 { 255 } else { 128 }]).collect();
        let mut square = vec![0u8; (w * w * 4) as usize];
        square[..wide.len()].copy_from_slice(&wide);
        let file = std::env::temp_dir().join(format!("kine-test-{}.ico", std::process::id()));
        fs::write(&file, ico(&[(16, png(&vec![9; 16 * 16 * 4], 16).unwrap()), (w, png(&square, w).unwrap())])).unwrap();
        let small = read(&file, 64).unwrap();
        fs::remove_file(&file).unwrap();
        let at = |x: usize, y: usize| &small[(y * 64 + x) * 4..][..4];
        let near = |a: &[u8], b: [u8; 4]| a.iter().zip(b).all(|(a, b)| a.abs_diff(b) <= 3);
        assert!(near(at(10, 10), [220, 30, 40, 255]), "{:?}", at(10, 10));
        assert!(near(at(50, 10), [220, 30, 40, 128]), "{:?}", at(50, 10));
        assert_eq!(at(10, 50)[3], 0);
    }

    #[test]
    fn only_kines_shortcuts_change() {
        start_com();
        let file = std::env::temp_dir().join(format!("kine-test-{}.lnk", std::process::id()));
        let (exe, icon) = (Path::new(r"C:\Windows\notepad.exe"), Path::new(r"C:\Some where\My icon.ico"));
        let picture = || unsafe {
            let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).unwrap();
            link.cast::<IPersistFile>().unwrap().Load(&HSTRING::from(file.as_path()), STGM_READ).unwrap();
            let (mut path, mut number) = ([0u16; 260], 0);
            link.GetIconLocation(&mut path, &mut number).unwrap();
            String::from_utf16_lossy(&path).trim_end_matches('\0').to_string()
        };
        unsafe {
            let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).unwrap();
            link.SetPath(&HSTRING::from(exe)).unwrap();
            link.cast::<IPersistFile>().unwrap().Save(&HSTRING::from(file.as_path()), true).unwrap();
        }
        shortcut(&file, Path::new(r"C:\Other.exe"), icon).unwrap();
        assert_eq!(picture(), "");
        shortcut(&file, exe, icon).unwrap();
        assert_eq!(picture(), icon.to_string_lossy());
        fs::remove_file(&file).unwrap();
    }
}
