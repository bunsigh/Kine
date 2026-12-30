#![windows_subsystem = "windows"]

mod app;
mod apps;
mod audio;
mod capture;
mod dot;
mod icon;
mod recorder;
mod replay;
mod settings;
mod startup;
mod theme;
mod tray;
mod update;
mod video;

use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::time::Duration;

use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::w;

/// Notes for Windows about how to start this program. The linker finds them by their name.
#[repr(C, align(8))]
struct LoadConfig([u32; 80]);

/// Without this, Windows looks for its own libraries next to Kine.exe first. Somebody could put a fake one
/// there, for example in Downloads, and Kine would run it.
#[used]
#[unsafe(export_name = "_load_config_used")]
static LOAD_CONFIG: LoadConfig = {
    const ONLY_FROM_SYSTEM32: u32 = 0x800;
    let mut c = [0; 80];
    c[0] = size_of::<LoadConfig>() as u32;
    c[19] = ONLY_FROM_SYSTEM32 << 16; // DependentLoadFlags, the upper half
    LoadConfig(c)
};

/// As long as this exists, no second Kine opens.
static ONLY_ONE: AtomicIsize = AtomicIsize::new(0);

/// Makes room for a new Kine, right before this one closes.
pub fn make_room() {
    let _ = unsafe { CloseHandle(HANDLE(ONLY_ONE.load(Ordering::Relaxed) as _)) };
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|a| a == "--test") {
        return test(&args[1..]);
    }
    let quiet = args.first().is_some_and(|a| a == startup::QUIET);
    unsafe {
        // Opening it twice shows the one that is already open.
        let only_one = CreateMutexW(None, false, w!("Kine is open"));
        let already = GetLastError() == ERROR_ALREADY_EXISTS;
        ONLY_ONE.store(only_one.unwrap_or_default().0 as isize, Ordering::Relaxed);
        if already {
            if !quiet && let Ok(window) = FindWindowW(w!("Window Class"), w!("Kine")) {
                let _ = ShowWindow(window, SW_RESTORE); // also when it is only in the tray
                let _ = SetForegroundWindow(window);
            }
            return;
        }
    }
    app::run(quiet, args.first().is_some_and(|a| a == update::UPDATED));
}

/// Records without a window:
/// --test <seconds> <folder> <screen, or part of a window's title> [mic, or cleanmic] [fps=120] [app=Some.exe,Other.exe] [replay=30] [dot]
/// With replay, it saves the last so many seconds at the end.
fn test(args: &[String]) {
    if args.first().is_some_and(|a| a == "update") {
        // Looks for a new version and downloads it, but changes nothing.
        let found = update::look();
        println!("this is {}, found {found:?}", update::VERSION);
        if let Ok(Some(release)) = found {
            println!("{:?}", update::download(&release, |_| {}).map(|f| f.len()));
        }
        return;
    }
    let [seconds, folder, wanted, rest @ ..] = args else { return println!("missing something") };
    if seconds == "rescue" {
        return println!("rescued {}", recorder::rescue(folder.as_ref()));
    }
    if seconds == "clean" {
        // Takes the noise out of a file of 48000 Hz mono 32 bit samples: --test clean <from> <to>
        let raw = std::fs::read(folder).unwrap();
        let raw = raw.chunks_exact(4).map(|b| f32::from_le_bytes(b.try_into().unwrap()));
        let mut out = Vec::new();
        audio::Cleaner::new().unwrap().clean(raw, |clean| out.extend(clean.iter().flat_map(|s| s.to_le_bytes())));
        return println!("{:?}", std::fs::write(wanted, out));
    }
    if seconds == "show" {
        return println!("{:?}", app::show_file(folder.as_ref()));
    }
    let list = capture::targets();
    if seconds == "programs" {
        return println!("{:#?}", apps::with_windows(&list));
    }
    let Some(target) = list.iter().find(|t| {
        if wanted == "screen" { matches!(t.handle, capture::Handle::Screen(_)) } else { t.name.contains(wanted) }
    }) else {
        return println!("no such window");
    };
    println!("recording {:?}", target.name);
    let volumes = std::sync::Arc::new(recorder::Volumes::default());
    volumes.set(1.0, 1.0);
    let option = |name: &str| rest.iter().find_map(|a| a.strip_prefix(name)?.strip_prefix('='));
    let job = recorder::Job {
        target: target.handle,
        sound: audio::sources(&option("app").map_or(vec![], |a| {
            a.split(',').map(|a| apps::App { exe: a.into(), name: a.into() }).collect()
        })),
        mic: rest.iter().any(|a| a == "mic" || a == "cleanmic"),
        clean_mic: rest.iter().any(|a| a == "cleanmic"),
        fps: option("fps").and_then(|n| n.parse().ok()).unwrap_or(60),
        volumes,
    };
    if rest.iter().any(|a| a == "dot") {
        dot::show(Some(target.handle));
    }
    let stop = std::sync::Arc::new(AtomicBool::new(false));
    let seconds = Duration::from_secs_f32(seconds.parse().unwrap_or(5.0));
    if let Some(length) = option("replay").and_then(|n| n.parse().ok()) {
        let ring = replay::Ring::new(length).unwrap();
        let (saver, flag, folder) = (ring.clone(), stop.clone(), folder.clone());
        let saving = std::thread::spawn(move || {
            std::thread::sleep(seconds);
            let asked = std::time::Instant::now();
            let saved = saver.save(folder.as_ref(), recorder::now());
            println!("{saved:?} after {:?}, replay file {} MB", asked.elapsed(), saver.file_size() / 1_000_000);
            flag.store(true, Ordering::Relaxed);
        });
        println!("{:?}", recorder::keep_replay(job, &ring, &stop, || {}));
        let _ = saving.join();
        return;
    }
    let flag = stop.clone();
    let begun = move || {
        let flag = flag.clone();
        std::thread::spawn(move || {
            std::thread::sleep(seconds);
            flag.store(true, Ordering::Relaxed);
        });
    };
    match recorder::record(job, folder.as_ref(), &stop, begun, || {}) {
        Ok(saved) => println!("{}\n{:?}\nnote: {:?}", saved.file.display(), saved.report, saved.note),
        Err(e) => println!("FAILED: {e}"),
    }
}
