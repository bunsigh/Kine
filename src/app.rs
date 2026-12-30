//! The window, the shortcut, and the switch that starts and stops recordings.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use eframe::egui::{self, Align, Color32, CornerRadius, Layout, RichText, Sense, Stroke, vec2};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::Threading::{GetCurrentProcess, GetCurrentProcessId, GetCurrentThreadId, SetProcessWorkingSetSize};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, RegisterHotKey, UnregisterHotKey};
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, HSTRING, w};

use crate::apps::{self, App as Program};
use crate::audio::{self, Source};
use crate::capture::{self, Handle, Target};
use crate::dot;
use crate::icon;
use crate::recorder::{self, Job, Volumes};
use crate::replay::{self, Ring};
use crate::settings::{RATES, REPLAY_LIMITS, ReplaySound, Settings, Shortcut};
use crate::startup;
use crate::theme::{self, Colours, OWN, THEMES, now as colours};
use crate::tray::{self, Look, Pick};
use crate::update::{self, Release};

#[derive(Clone, Copy, PartialEq)]
enum Phase {
    Ready,
    Starting,
    Recording(Instant),
    Saving,
}

/// Everything a replay depends on. When it changes, the replay has to start again.
#[derive(Clone, PartialEq)]
struct Plan {
    target: Target,
    sound: Vec<Source>,
    mic: bool,
    clean_mic: bool,
    fps: i64,
}

impl Plan {
    fn new(target: Target, s: &Settings) -> Self {
        let sound = if s.game { audio::sources(&s.sound_from) } else { Vec::new() };
        Self { target, sound, mic: s.mic, clean_mic: s.clean_mic, fps: s.fps }
    }

    /// Replays can have their own choice of sound.
    fn for_replay(target: Target, s: &Settings) -> Self {
        let same = Self::new(target, s);
        let Some(own) = &s.replay_sound else { return same };
        let sound = if own.everything || !own.from.is_empty() { audio::sources(&own.from) } else { Vec::new() };
        Self { sound, mic: own.mic, ..same }
    }

    fn job(self, volumes: &Arc<Volumes>) -> Job {
        Job {
            target: self.target.handle,
            sound: self.sound,
            mic: self.mic,
            clean_mic: self.clean_mic,
            fps: self.fps,
            volumes: volumes.clone(),
        }
    }
}

/// The part that keeps the last minutes ready.
struct Replay {
    /// What it is recording right now.
    plan: Mutex<Option<Plan>>,
    ring: Mutex<Option<Arc<Ring>>>,
    stop: AtomicBool,
    wake: mpsc::Sender<()>,
    /// Why it is not running, although it is on.
    note: Mutex<String>,
    saving: AtomicBool,
    thread: Mutex<Option<JoinHandle<()>>>,
    save_thread: Mutex<Option<JoinHandle<()>>>,
}

#[derive(Clone, PartialEq)]
enum Update {
    None,
    Looking,
    Found(Release),
    /// How much of it is here, in percent.
    Loading(usize),
}

const NEITHER: usize = 2;

/// Shared between the window, the shortcuts and the recording.
struct Control {
    phase: Mutex<Phase>,
    settings: Mutex<Settings>,
    target: Mutex<Option<Target>>,
    volumes: Arc<Volumes>,
    message: Mutex<String>,
    /// Since when it says that there is no update.
    no_update: Mutex<Option<Instant>>,
    /// The recording the message is about, if it is about one.
    saved: Mutex<Option<PathBuf>>,
    stop: AtomicBool,
    thread: Mutex<Option<JoinHandle<()>>>,
    replay: Replay,
    update: Mutex<Update>,
    closing: AtomicBool,
    /// For recording, and for saving a replay.
    shortcut_taken: [AtomicBool; 2],
    shortcut_thread: AtomicU32,
    /// Which of the two is being changed, or NEITHER. Both are off until that is done.
    choosing: AtomicUsize,
    window: AtomicIsize,
    ctx: egui::Context,
}

impl Control {
    fn phase(&self) -> Phase {
        *self.phase.lock().unwrap()
    }

    fn set_phase(&self, phase: Phase) {
        *self.phase.lock().unwrap() = phase;
        self.refresh_dot();
        self.ctx.request_repaint();
        tray::refresh();
    }

    fn say(&self, text: impl Into<String>) {
        *self.saved.lock().unwrap() = None;
        *self.message.lock().unwrap() = text.into();
        self.ctx.request_repaint();
    }

    fn say_saved(&self, file: PathBuf, note: Option<String>) {
        let size = std::fs::metadata(&file).map(|m| m.len()).unwrap_or(0) as f64 / 1_000_000.0;
        let name = file.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let note = note.map(|n| format!("\n{n}")).unwrap_or_default();
        self.say(format!("Saved {name} ({size:.0} MB){note}"));
        *self.saved.lock().unwrap() = Some(file);
    }

    /// Call this when a recording starts or stops, or the setting changed.
    fn refresh_dot(&self) {
        let on = matches!(self.phase(), Phase::Recording(_)) && self.settings.lock().unwrap().dot;
        let target = self.target.lock().unwrap().as_ref().map(|t| t.handle);
        dot::show(target.filter(|_| on));
    }

    /// What the replay should be recording, if it is on.
    fn wanted_replay(&self) -> Option<Plan> {
        let settings = self.settings.lock().unwrap().clone();
        if settings.replay == 0 || self.closing.load(Ordering::Relaxed) {
            return None;
        }
        Some(Plan::for_replay(self.target.lock().unwrap().clone()?, &settings))
    }

    /// Call this when anything changed that a replay depends on.
    fn refresh_replay(&self) {
        let plan = self.replay.plan.lock().unwrap();
        if *plan != self.wanted_replay() {
            self.replay.stop.store(true, Ordering::Relaxed);
            let _ = self.replay.wake.send(());
        } else if let Some(ring) = &*self.replay.ring.lock().unwrap() {
            ring.set_seconds(self.settings.lock().unwrap().replay);
        }
    }

    fn replay_note(&self, text: impl Into<String>) {
        *self.replay.note.lock().unwrap() = text.into();
        self.ctx.request_repaint();
    }

    fn save_replay(self: &Arc<Self>) {
        let pressed = recorder::now();
        let Some(ring) = self.replay.ring.lock().unwrap().clone() else {
            let off = self.settings.lock().unwrap().replay == 0;
            return self.say(if off { "Replay is off." } else { "There is no replay yet." });
        };
        if self.replay.saving.swap(true, Ordering::Relaxed) {
            return; // still busy with the last one
        }
        self.say("Saving the replay...");
        let folder = self.settings.lock().unwrap().folder.clone();
        let me = self.clone();
        *self.replay.save_thread.lock().unwrap() = Some(thread::spawn(move || {
            match ring.save(&folder, pressed) {
                Ok(file) => me.say_saved(file, None),
                Err(e) => me.say(e),
            }
            me.replay.saving.store(false, Ordering::Relaxed);
            give_memory_back();
        }));
    }

    /// Starts a recording, or stops the one that is running.
    fn toggle(self: &Arc<Self>) {
        {
            let mut phase = self.phase.lock().unwrap();
            match *phase {
                Phase::Starting | Phase::Recording(_) => return self.stop.store(true, Ordering::Relaxed),
                Phase::Saving => return,
                Phase::Ready => *phase = Phase::Starting,
            }
        }
        self.stop.store(false, Ordering::Relaxed);
        self.say("");
        let Some(target) = self.target.lock().unwrap().clone() else {
            self.set_phase(Phase::Ready);
            return self.say("Pick what to record first.");
        };
        let settings = self.settings.lock().unwrap().clone();
        let me = self.clone();
        *self.thread.lock().unwrap() = Some(thread::spawn(move || {
            let result = recorder::record(
                Plan::new(target, &settings).job(&me.volumes),
                &settings.folder,
                &me.stop,
                || me.set_phase(Phase::Recording(Instant::now())),
                || me.set_phase(Phase::Saving),
            );
            match result {
                Ok(saved) => me.say_saved(saved.file, saved.note),
                Err(e) => me.say(e),
            }
            me.set_phase(Phase::Ready);
            give_memory_back();
        }));
    }

    /// Puts the picture on the window and by the clock.
    fn show_icon(&self) {
        // The window library only changes the small one. The taskbar shows the big one.
        for (which, size) in [(ICON_SMALL, SM_CXSMICON), (ICON_BIG, SM_CXICON)] {
            unsafe {
                let size = GetSystemMetrics(size).max(16) as usize;
                if let Ok(icon) = tray::icon(size, false) {
                    // Windows has at most a few of these in use, so the old one can stay.
                    SendMessageW(self.window(), WM_SETICON, Some(WPARAM(which as usize)), Some(LPARAM(icon.0 as isize)));
                }
            }
        }
        self.ctx.request_repaint();
        tray::refresh();
    }

    fn set_update(&self, update: Update) {
        *self.update.lock().unwrap() = update;
        self.ctx.request_repaint();
    }

    /// Looks for a newer Kine. When nobody asked for it, it only speaks up if there is one.
    fn look_for_update(&self, asked: bool) {
        {
            let mut update = self.update.lock().unwrap();
            if !matches!(*update, Update::None) {
                return;
            }
            *update = Update::Looking;
        }
        let found = update::look();
        let text = match &found {
            Ok(_) => String::new(),
            Err(e) => e.clone(),
        };
        if asked && found == Ok(None) {
            *self.no_update.lock().unwrap() = Some(Instant::now());
        }
        self.set_update(found.ok().flatten().map_or(Update::None, Update::Found));
        if asked {
            self.say(text);
        }
    }

    /// Downloads the new Kine, and goes on as that one.
    fn update(&self, release: Release) {
        self.set_update(Update::Loading(0));
        let mut last = 0;
        let file = update::download(&release, |percent| {
            if percent != last {
                last = percent;
                self.set_update(Update::Loading(percent));
            }
        });
        let busy = || self.phase() != Phase::Ready || self.replay.saving.load(Ordering::Relaxed);
        let done = file.and_then(|file| {
            if busy() { Err("Kine is busy recording. Update when it's done.".into()) } else { update::swap(&file) }
        });
        if let Err(e) = done {
            self.set_update(Update::Found(release));
            return self.say(e);
        }
        self.hide();
        tray::remove();
        self.finish();
        crate::make_room();
        update::open_new();
        std::process::exit(0);
    }

    fn finish(&self) {
        self.closing.store(true, Ordering::Relaxed);
        self.stop.store(true, Ordering::Relaxed);
        self.replay.stop.store(true, Ordering::Relaxed);
        let _ = self.replay.wake.send(());
        // Saving may take a while. The replay only has to stop. If Windows gets stuck, a recording
        // is still there as an unfinished file, and gets saved the next time Kine opens.
        for (thread, limit) in [(&self.thread, 60), (&self.replay.save_thread, 60), (&self.replay.thread, 3)] {
            let thread = thread.lock().unwrap().take();
            if let Some(t) = thread {
                recorder::wait_for(t, Duration::from_secs(limit));
            }
        }
    }

    fn window(&self) -> HWND {
        HWND(self.window.load(Ordering::Relaxed) as _)
    }

    /// Kine goes on without its window. Shortcuts, a recording and the replay keep working.
    fn hide(&self) {
        self.choose(NEITHER);
        let _ = unsafe { ShowWindow(self.window(), SW_HIDE) };
        give_memory_back();
    }

    fn show(&self) {
        unsafe {
            let how = if IsIconic(self.window()).as_bool() { SW_RESTORE } else { SW_SHOW };
            let _ = ShowWindow(self.window(), how);
            let _ = SetForegroundWindow(self.window());
        }
        self.ctx.request_repaint();
    }

    /// What the icon by the clock shows.
    fn look(&self) -> Look {
        let s = self.settings.lock().unwrap().clone();
        let phase = self.phase();
        let (word, on) = match phase {
            Phase::Ready => ("Record", true),
            Phase::Starting => ("Starting...", false),
            Phase::Recording(_) => ("Stop recording", true),
            Phase::Saving => ("Saving...", false),
        };
        Look {
            recording: matches!(phase, Phase::Recording(_)),
            record: (format!("{word}\t{}", s.shortcut.name()), on),
            replay: (format!("Save replay\t{}", s.replay_shortcut.name()), s.replay > 0),
        }
    }

    fn picked(self: &Arc<Self>, pick: Pick) {
        match pick {
            Pick::Open => self.show(),
            Pick::Record => self.toggle(),
            Pick::SaveReplay => self.save_replay(),
            Pick::Quit => {
                // Not by closing the window, because a hidden window does not hear about that.
                self.hide();
                tray::remove();
                self.finish(); // still saves the recording
                std::process::exit(0);
            }
        }
    }

    fn choose(&self, which: usize) {
        if self.choosing.swap(which, Ordering::Relaxed) != which {
            self.refresh_shortcut();
        }
    }

    /// Asks the shortcut's thread to use the shortcut in the settings.
    fn refresh_shortcut(&self) {
        unsafe {
            let _ = PostThreadMessageW(self.shortcut_thread.load(Ordering::Relaxed), WM_APP, WPARAM(0), LPARAM(0));
        }
    }
}

/// Keeps a replay running for as long as it is on.
fn keep_replays(control: Arc<Control>, woken: mpsc::Receiver<()>) {
    let me = control.clone();
    let thread = thread::spawn(move || {
        while !me.closing.load(Ordering::Relaxed) {
            while woken.try_recv().is_ok() {}
            let plan = {
                let mut plan = me.replay.plan.lock().unwrap();
                me.replay.stop.store(false, Ordering::Relaxed);
                *plan = me.wanted_replay();
                plan.clone()
            };
            let Some(plan) = plan else {
                me.replay_note("");
                give_memory_back();
                let _ = woken.recv();
                continue;
            };
            // A game that was closed and opened again is a new window with the same name.
            if let Handle::Window(window) = plan.target.handle
                && !unsafe { IsWindow(Some(HWND(window as _))) }.as_bool()
            {
                match capture::targets().into_iter().find(|t| t.name == plan.target.name) {
                    Some(new) => *me.target.lock().unwrap() = Some(new),
                    None => {
                        me.replay_note("Replay waits until that window is open again.");
                        let _ = woken.recv_timeout(Duration::from_secs(5));
                    }
                }
                continue;
            }
            let seconds = me.settings.lock().unwrap().replay;
            let result = Ring::new(seconds).map_err(|e| e.to_string()).and_then(|ring| {
                let begun = || {
                    *me.replay.ring.lock().unwrap() = Some(ring.clone());
                    me.replay_note("");
                };
                recorder::keep_replay(plan.job(&me.volumes), &ring, &me.replay.stop, begun)
            });
            *me.replay.ring.lock().unwrap() = None;
            if let Err(e) = result
                && !me.replay.stop.load(Ordering::Relaxed)
            {
                me.replay_note(format!("Replay starts again soon: {e}"));
                let _ = woken.recv_timeout(Duration::from_secs(5));
            }
        }
    });
    *control.replay.thread.lock().unwrap() = Some(thread);
}

/// Waits for the shortcuts, which work in every program and game.
fn listen_for_shortcut(control: Arc<Control>) {
    thread::spawn(move || unsafe {
        let mut msg = MSG::default();
        let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE); // gives this thread a message queue
        control.shortcut_thread.store(GetCurrentThreadId(), Ordering::Relaxed);
        let choosing = || control.choosing.load(Ordering::Relaxed) != NEITHER;
        let mut timer = 0;
        let mut set = || {
            let s = control.settings.lock().unwrap().clone();
            let _ = UnregisterHotKey(None, 0);
            let _ = UnregisterHotKey(None, 1);
            let _ = KillTimer(None, timer);
            if choosing() {
                // Windows would keep the keys away from the window, and start a recording.
                timer = SetTimer(None, 0, 200, None);
                return;
            }
            // The keys that were just picked should not count as pressed.
            let held = |k: Shortcut| GetAsyncKeyState(k.key as i32) < 0;
            for _ in 0..200 {
                if !held(s.shortcut) && !held(s.replay_shortcut) {
                    break;
                }
                thread::sleep(Duration::from_millis(10));
            }
            for (i, k) in [s.shortcut, s.replay_shortcut].into_iter().enumerate() {
                // While replay is off, other programs can have its shortcut.
                let wanted = i == 0 || s.replay > 0;
                let taken = wanted && RegisterHotKey(None, i as i32, k.modifiers(), k.key).is_err();
                control.shortcut_taken[i].store(taken, Ordering::Relaxed);
            }
            control.ctx.request_repaint();
        };
        set();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            match msg.message {
                // In another program, or with Kine hidden, the shortcuts have to work again.
                WM_TIMER if choosing() && !in_front() => {
                    control.choosing.store(NEITHER, Ordering::Relaxed);
                    set();
                }
                WM_HOTKEY if choosing() => {}
                WM_HOTKEY if msg.wParam.0 == 1 => control.save_replay(),
                WM_HOTKEY => control.toggle(),
                WM_APP => set(),
                _ => {}
            }
        }
    });
}

/// If the keys go to Kine now.
fn in_front() -> bool {
    unsafe {
        let mut process = 0;
        GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut process));
        process == GetCurrentProcessId()
    }
}

/// The window Kine is drawn in. Call this on the thread that made it.
fn own_window() -> isize {
    unsafe extern "system" fn look(window: HWND, found: LPARAM) -> BOOL {
        let mut class = [0u16; 32];
        unsafe {
            let len = GetClassNameW(window, &mut class) as usize;
            if class[..len] == *w!("Window Class").as_wide() {
                *(found.0 as *mut isize) = window.0 as isize;
            }
        }
        true.into()
    }
    let mut found = 0isize;
    let _ = unsafe { EnumThreadWindows(GetCurrentThreadId(), Some(look), LPARAM(&mut found as *mut _ as isize)) };
    found
}

/// The graphics driver grabs memory at the start that it never needs again.
fn give_memory_back() {
    unsafe {
        let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
    }
}

/// Shows Windows' own window for picking a file or folder. On its own thread, so the timer keeps running behind it.
fn pick(what: FILEOPENDIALOGOPTIONS, title: &'static str, done: impl FnOnce(PathBuf) + Send + 'static) {
    thread::spawn(move || unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let pick = || -> windows::core::Result<PathBuf> {
            let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
            dialog.SetOptions(dialog.GetOptions()? | what | FOS_FORCEFILESYSTEM)?;
            dialog.SetTitle(&HSTRING::from(title))?;
            if !what.contains(FOS_PICKFOLDERS) {
                let kinds = w!("*.png;*.jpg;*.jpeg;*.ico;*.bmp;*.gif;*.webp");
                dialog.SetFileTypes(&[Common::COMDLG_FILTERSPEC { pszName: w!("Pictures"), pszSpec: kinds }])?;
            }
            dialog.Show(None)?;
            let name = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
            let path = PathBuf::from(name.to_string().unwrap_or_default());
            CoTaskMemFree(Some(name.0 as _));
            Ok(path)
        };
        if let Ok(path) = pick() {
            done(path);
        }
    });
}

fn pick_folder(control: Arc<Control>) {
    pick(FOS_PICKFOLDERS, "Where should recordings go?", move |path| {
        let mut s = control.settings.lock().unwrap();
        s.folder = path;
        s.save();
        control.ctx.request_repaint();
    });
}

fn pick_icon(control: Arc<Control>) {
    pick(FOS_FILEMUSTEXIST, "Pick a picture for Kine", move |path| match icon::pick(&path) {
        Ok(()) => control.show_icon(),
        Err(_) => control.say("That picture can't be used. Try a PNG or JPG."),
    });
}

fn open_folder(path: &Path) {
    let _ = std::fs::create_dir_all(path);
    unsafe { ShellExecuteW(None, w!("open"), &HSTRING::from(path), None, None, SW_SHOWNORMAL) };
}

/// Opens the folder with the file selected in it.
pub fn show_file(file: &Path) -> windows::core::Result<()> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let mut item = std::ptr::null_mut();
        SHParseDisplayName(&HSTRING::from(file), None, &mut item, 0, None)?;
        let shown = SHOpenFolderAndSelectItems(item, None, 0);
        CoTaskMemFree(Some(item as _));
        shown
    }
}

/// The line that names a saved recording. True when it was double-clicked.
fn saved_line(ui: &mut egui::Ui, text: &str) -> bool {
    let id = ui.scope_id().with("saved");
    let lit = ui.data(|d| d.get_temp::<bool>(id)).unwrap_or(false);
    let label = egui::Label::new(RichText::new(text).color(if lit { colours().text } else { colours().dim })).sense(Sense::click());
    let line = ui.add(label).on_hover_cursor(egui::CursorIcon::PointingHand);
    if line.hovered() != lit {
        ui.data_mut(|d| d.insert_temp(id, line.hovered()));
        ui.ctx().request_repaint();
    }
    line.double_clicked()
}

#[derive(Clone, Copy, PartialEq)]
enum Tab {
    Record,
    Settings,
}

struct App {
    control: Arc<Control>,
    tab: Tab,
    /// Opens together with Windows.
    startup: bool,
    /// The reset button was clicked once.
    sure: bool,
    /// Opened by Windows, so it goes to the tray as soon as it can.
    quiet: bool,
    targets: Vec<Target>,
    list_open: bool,
    programs: Vec<Program>,
    /// The list that the mouse is at.
    near_programs: &'static str,
    /// The number that is being typed, and what it is for.
    typing: Option<(&'static str, String)>,
    opened: Instant,
    tidied: bool,
}

/// When it's quiet, there is only the icon by the clock.
pub fn run(quiet: bool, updated: bool) {
    icon::load();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Kine")
            .with_inner_size([400.0, 670.0])
            .with_decorations(false)
            .with_resizable(false)
            .with_maximize_button(false)
            .with_icon(window_icon()),
        multisampling: 0,
        depth_buffer: 0,
        stencil_buffer: 0,
        centered: true,
        ..Default::default()
    };
    let _ = eframe::run_native("Kine", options, Box::new(move |cc| Ok(Box::new(App::new(cc, quiet, updated)))));
}

fn window_icon() -> egui::IconData {
    egui::IconData { rgba: icon::pixels().to_vec(), width: icon::SIZE as u32, height: icon::SIZE as u32 }
}

impl App {
    fn new(cc: &eframe::CreationContext, quiet: bool, updated: bool) -> Self {
        let settings = Settings::load();
        theme::set(Colours::new(&settings));
        style(&cc.egui_ctx);
        if settings.on_top {
            stay_on_top(&cc.egui_ctx, true);
        }
        let volumes = Arc::new(Volumes::default());
        volumes.set(settings.game_volume / 100.0, settings.mic_volume / 100.0);
        let targets = capture::targets();
        let (wake, woken) = mpsc::channel();
        let control = Arc::new(Control {
            phase: Mutex::new(Phase::Ready),
            target: Mutex::new(targets.first().cloned()),
            volumes,
            message: Default::default(),
            no_update: Default::default(),
            saved: Default::default(),
            stop: AtomicBool::new(false),
            thread: Default::default(),
            replay: Replay {
                plan: Default::default(),
                ring: Default::default(),
                stop: AtomicBool::new(false),
                wake,
                note: Default::default(),
                saving: AtomicBool::new(false),
                thread: Default::default(),
                save_thread: Default::default(),
            },
            update: Mutex::new(Update::None),
            closing: AtomicBool::new(false),
            shortcut_taken: Default::default(),
            shortcut_thread: AtomicU32::new(0),
            choosing: AtomicUsize::new(NEITHER),
            window: AtomicIsize::new(own_window()),
            ctx: cc.egui_ctx.clone(),
            settings: Mutex::new(settings.clone()),
        });
        dress(control.window(), DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND.0);
        if quiet {
            dress(control.window(), DWMWA_CLOAK, 1); // nobody can see it now, although Windows thinks it is open
        }
        listen_for_shortcut(control.clone());
        keep_replays(control.clone(), woken);
        let (look, picked) = (control.clone(), control.clone());
        tray::start(move || look.look(), move |pick| picked.picked(pick));

        if updated {
            control.say(format!("Kine is now version {}.", update::VERSION));
        }
        let me = control.clone();
        thread::spawn(move || {
            update::tidy();
            replay::tidy();
            loop {
                if me.settings.lock().unwrap().updates {
                    me.look_for_update(false);
                }
                thread::sleep(Duration::from_secs(24 * 60 * 60));
            }
        });

        let me = control.clone();
        thread::spawn(move || match recorder::rescue(&settings.folder) {
            0 => {}
            1 => me.say("Saved a recording that was cut off last time."),
            n => me.say(format!("Saved {n} recordings that were cut off last time.")),
        });
        Self {
            control,
            tab: Tab::Record,
            startup: startup::is_on(),
            sure: false,
            quiet,
            targets,
            list_open: false,
            programs: Vec::new(),
            near_programs: "",
            typing: None,
            opened: Instant::now(),
            tidied: false,
        }
    }

    /// Kine draws its own title bar, with the tabs in it.
    fn title_bar(&mut self, ui: &mut egui::Ui) {
        let bar = ui.max_rect();
        if ui.interact(bar, ui.scope_id().with("move"), Sense::drag()).drag_started() {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
        }
        let font = egui::FontId::proportional(16.0);
        ui.painter().text(bar.center(), egui::Align2::CENTER_CENTER, "Kine", font, colours().text);
        ui.horizontal_centered(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            let mut pick = None;
            if icon_button(ui, "Record", self.tab == Tab::Record, record_icon) {
                pick = Some(Tab::Record);
            }
            if icon_button(ui, "Settings", self.tab == Tab::Settings, gear_icon) {
                pick = Some(Tab::Settings);
            }
            if let Some(tab) = pick {
                self.tab = tab;
                self.control.choose(NEITHER);
                self.sure = false;
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let close = |p: &egui::Painter, at: egui::Pos2, ink| {
                    for y in [-4.5, 4.5] {
                        p.line_segment([at - vec2(4.5, y), at + vec2(4.5, y)], Stroke::new(1.6, ink));
                    }
                };
                if icon_button(ui, "Close", false, close) {
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                }
                let small = |p: &egui::Painter, at: egui::Pos2, ink| {
                    p.line_segment([at - vec2(5.0, 0.0), at + vec2(5.0, 0.0)], Stroke::new(1.6, ink));
                };
                if icon_button(ui, "Minimise", false, small) {
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Minimized(true));
                }
            });
        });
    }

    /// The big button with the timer above it.
    fn top(&mut self, ui: &mut egui::Ui) {
        let phase = self.control.phase();
        let seconds = if let Phase::Recording(since) = phase { since.elapsed().as_secs() } else { 0 };
        let time = format!("{:02}:{:02}:{:02}", seconds / 3600, seconds / 60 % 60, seconds % 60);
        let color = if matches!(phase, Phase::Recording(_)) { colours().text } else { colours().dim };
        ui.vertical_centered(|ui| {
            ui.label(RichText::new(time).size(42.0).color(color));
            ui.add_space(6.0);
            let text = match phase {
                Phase::Ready => "Record",
                Phase::Starting => "Starting...",
                Phase::Recording(_) => "Stop",
                Phase::Saving => "Saving...",
            };
            let on = matches!(phase, Phase::Ready | Phase::Recording(_));
            let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 46.0), Sense::click());
            let fill = if !on {
                colours().field
            } else if response.hovered() {
                colours().accent_lit
            } else {
                colours().accent
            };
            ui.painter().rect_filled(rect, 8.0, fill);
            let font = egui::FontId::proportional(18.0);
            let ink = if on { colours().on_accent } else { colours().dim };
            ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, text, font, ink);
            if on {
                let name = self.control.settings.lock().unwrap().shortcut.name();
                let at = rect.right_center() - vec2(14.0, 0.0);
                let ink = colours().on_accent.gamma_multiply(0.7);
                ui.painter().text(at, egui::Align2::RIGHT_CENTER, name, egui::FontId::proportional(13.0), ink);
            }
            if on && response.clicked() {
                self.control.toggle();
            }
        });
    }

    fn source(&mut self, ui: &mut egui::Ui) {
        ui.label(RichText::new("What to record").color(colours().dim));
        let mut target = self.control.target.lock().unwrap();
        let text = target.as_ref().map(|t| t.name.clone()).unwrap_or_else(|| "Pick a screen or window".into());
        let open = list(ui, "source", text, |ui| {
            for t in &self.targets {
                let picked = target.as_ref().is_some_and(|now| now.handle == t.handle);
                if ui.selectable_label(picked, &t.name).clicked() {
                    *target = Some(t.clone());
                }
            }
        });
        drop(target);
        if open && !self.list_open {
            self.targets = capture::targets(); // windows opened since last time
            ui.ctx().request_repaint();
        }
        self.list_open = open;
    }

    fn sound(&self, ui: &mut egui::Ui, name: &str, on: &mut bool, volume: &mut f32, in_replay: bool, ready: bool) {
        ui.horizontal(|ui| {
            // Which sounds to record is fixed once it runs, how loud is not.
            ui.add_enabled_ui(ready, |ui| ui.add_sized([110.0, 24.0], Left(on, name)));
            ui.add_enabled_ui(*on || in_replay, |ui| {
                ui.spacing_mut().slider_width = ui.available_width() - 56.0;
                ui.add(egui::Slider::new(volume, 0.0..=200.0).show_value(false).step_by(1.0));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(RichText::new(format!("{volume:.0}%")).color(if *on || in_replay { colours().text } else { colours().dim }));
                });
            });
        });
    }

    /// Which programs to listen to.
    fn sound_from(&mut self, ui: &mut egui::Ui, settings: &mut Settings) {
        let from = &settings.sound_from;
        let text = if from.is_empty() { "Everything".to_string() } else { names(from).join(", ") };
        self.pick_sound(ui, "sound from", text, settings, |ui, programs, settings| {
            let from = &mut settings.sound_from;
            let mut everything = from.is_empty();
            if ui.checkbox(&mut everything, "Everything").clicked() {
                from.clear();
            }
            tick_programs(ui, programs, from);
        });
    }

    /// What replays hear. It starts empty when it stops being the same as a recording.
    fn replay_sound(&mut self, ui: &mut egui::Ui, settings: &mut Settings) {
        let text = match &settings.replay_sound {
            None => "Same as above".to_string(),
            Some(sound) => {
                let mut list = if sound.everything { vec!["Everything"] } else { names(&sound.from) };
                list.extend(sound.mic.then_some("Mic"));
                if list.is_empty() { "No sound".to_string() } else { list.join(", ") }
            }
        };
        self.pick_sound(ui, "replay sound", text, settings, |ui, programs, settings| {
            let mut same = settings.replay_sound.is_none();
            if ui.checkbox(&mut same, "Same as above").clicked() {
                settings.replay_sound = if same { None } else { Some(ReplaySound::default()) };
            }
            let mut sound = settings.replay_sound.clone().unwrap_or_default();
            ui.checkbox(&mut sound.mic, "Mic");
            if ui.checkbox(&mut sound.everything, "Everything").clicked() {
                sound.from.clear();
            }
            if tick_programs(ui, programs, &mut sound.from) {
                sound.everything = false;
            }
            if settings.replay_sound.is_some() || sound != ReplaySound::default() {
                settings.replay_sound = Some(sound);
            }
        });
    }

    /// A list to tick sounds in, with the programs that are open now.
    fn pick_sound(
        &mut self,
        ui: &mut egui::Ui,
        id: &'static str,
        text: String,
        settings: &mut Settings,
        add: impl FnOnce(&mut egui::Ui, &[Program], &mut Settings),
    ) {
        let near = row(ui, "Sound from", |ui| {
            let list = combo(ui, id, text).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside);
            let shown = list.show_ui(ui, |ui| add(ui, &self.programs, settings));
            shown.inner.is_some() || shown.response.hovered()
        });
        // Look when the mouse gets there, so the list is complete (and tall enough) when it opens.
        if near && self.near_programs != id {
            self.near_programs = id;
            self.programs = apps::with_windows(&capture::targets());
            // Those that are picked but not open stay in the list.
            let replay = settings.replay_sound.iter().flat_map(|s| &s.from);
            for a in settings.sound_from.iter().chain(replay) {
                if self.programs.iter().all(|p| p.exe != a.exe) {
                    self.programs.push(a.clone());
                }
            }
            ui.ctx().request_repaint();
        } else if !near && self.near_programs == id {
            self.near_programs = "";
        }
    }

    fn frame_rate(&mut self, ui: &mut egui::Ui, settings: &mut Settings) {
        row(ui, "Frame rate", |ui| {
            list(ui, "frame rate", format!("{} fps", settings.fps), |ui| {
                for fps in RATES {
                    ui.selectable_value(&mut settings.fps, fps, format!("{fps} fps"));
                }
            })
        });
    }

    /// A box to type a number in.
    fn number(&mut self, ui: &mut egui::Ui, name: &'static str, now: u32, (least, most): (u32, u32), unit: &str) -> u32 {
        row(ui, name, |ui| {
            let typed = self.typing.take_if(|t| t.0 == name).map(|t| t.1);
            let typing = typed.is_some();
            let mut text = typed.unwrap_or_else(|| now.to_string());
            let id = egui::Id::unique(name);
            let edit = egui::TextEdit::singleline(&mut text).id(id).char_limit(4).margin(vec2(4.0, 0.0));
            let field = ui.add_sized([70.0, 27.0], edit.align(egui::Align2::CENTER_CENTER));
            ui.label(RichText::new(unit).color(colours().dim));
            if field.gained_focus() {
                let mut state = egui::text_edit::TextEditState::load(ui.ctx(), id).unwrap_or_default();
                let place = egui::text::CCursor::new;
                state.cursor.set_char_range(Some(egui::text::CCursorRange::two(place(0), place(text.len()))));
                state.store(ui.ctx(), id);
            }
            if field.has_focus() {
                let line = Stroke::new(1.0, colours().accent);
                ui.painter().rect_stroke(field.rect, ui.visuals().widgets.active.corner_radius, line, egui::StrokeKind::Inside);
            }
            text.retain(|c| c.is_ascii_digit());
            // Not while typing, or a replay would lose all but the last seconds on the way to "150".
            let away = ui.input(|i| i.pointer.any_pressed()) && !field.hovered();
            if field.has_focus() && !away {
                self.typing = Some((name, text));
            } else if typing && !ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                ui.memory_mut(|m| m.surrender_focus(id));
                return text.parse().map_or(now, |n: u32| n.clamp(least, most));
            }
            now
        })
    }

    fn replay(&mut self, ui: &mut egui::Ui, settings: &mut Settings) {
        ui.horizontal(|ui| {
            let mut on = settings.replay > 0;
            if ui.add_sized([110.0, 24.0], Left(&mut on, "Replay")).clicked() {
                settings.replay = if on { settings.replay_length } else { 0 };
            }
            ui.label(RichText::new(length_name(settings.replay_length)).color(if on { colours().text } else { colours().dim }));
            let can = on && !self.control.replay.saving.load(Ordering::Relaxed);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add_enabled_ui(can, |ui| {
                    if ui.add_sized([70.0, 28.0], egui::Button::new("Save")).clicked() {
                        self.control.save_replay();
                    }
                });
            });
        });
        ui.add_enabled_ui(settings.replay > 0, |ui| self.replay_sound(ui, settings));
        let note = self.control.replay.note.lock().unwrap().clone();
        if settings.replay > 0 && !note.is_empty() {
            ui.label(RichText::new(note).color(colours().dim));
        }
    }

    fn replay_length(&mut self, ui: &mut egui::Ui, settings: &mut Settings) {
        let length = settings.replay_length;
        settings.replay_length = self.number(ui, "Replay length", length, REPLAY_LIMITS, "seconds");
        if settings.replay > 0 {
            settings.replay = settings.replay_length;
        }
    }

    fn shortcut(&mut self, ui: &mut egui::Ui, which: usize, name: &str, shortcut: &mut Shortcut) {
        let choosing = self.control.choosing.load(Ordering::Relaxed) == which;
        row(ui, name, |ui| {
            let text = if choosing { "Press the new keys...".to_string() } else { shortcut.name() };
            if ui.add_sized([ui.available_width(), 28.0], egui::Button::new(text)).clicked() {
                self.control.choose(if choosing { NEITHER } else { which });
            }
        });
        if choosing {
            let pressed = ui.input(|i| {
                i.events.iter().find_map(|e| match e {
                    egui::Event::Key { key, pressed: true, modifiers, .. } => Some((*key, *modifiers)),
                    _ => None,
                })
            });
            if let Some((key, held)) = pressed {
                if key == egui::Key::Escape {
                    self.control.choose(NEITHER);
                } else if let Some(key) = windows_key(key, held.ctrl || held.alt) {
                    *shortcut = Shortcut { ctrl: held.ctrl, alt: held.alt, shift: held.shift, key };
                    self.control.choose(NEITHER);
                }
            }
        } else if self.control.shortcut_taken[which].load(Ordering::Relaxed) {
            ui.label(RichText::new("Another program uses that shortcut. Click it to pick another.").color(colours().accent_ink));
        }
    }

    /// The line at the bottom. When it names a recording, a double-click shows the file.
    fn message(&mut self, ui: &mut egui::Ui) {
        let text = self.control.message.lock().unwrap().clone();
        let saved = self.control.saved.lock().unwrap().clone();
        let Some(file) = saved else {
            ui.label(RichText::new(text).color(colours().dim));
            return;
        };
        if saved_line(ui, &text) {
            if file.exists() {
                thread::spawn(move || show_file(&file));
            } else {
                self.control.say("That recording was moved or deleted.");
            }
        }
    }

    fn folder(&mut self, ui: &mut egui::Ui, folder: &Path) {
        row(ui, "Save to", |ui| {
            let width = ui.available_width() - 70.0 - ui.spacing().item_spacing.x;
            let text = egui::Label::new(folder.display().to_string()).truncate();
            ui.scope(|ui| {
                ui.set_width(width);
                ui.add(text);
            });
            if ui.add_sized([70.0, 28.0], egui::Button::new("Change")).clicked() {
                pick_folder(self.control.clone());
            }
        });
    }

    fn record_tab(&mut self, ui: &mut egui::Ui, settings: &mut Settings, ready: bool) {
        self.top(ui);
        ui.add_space(6.0);
        card(ui, |ui| {
            ui.add_enabled_ui(ready, |ui| self.source(ui));
        });
        card(ui, |ui| {
            let own = settings.replay_sound.as_ref().filter(|_| settings.replay > 0);
            let (sound, mic) = own.map_or((false, false), |s| (s.everything || !s.from.is_empty(), s.mic));
            self.sound(ui, "Sound", &mut settings.game, &mut settings.game_volume, sound, ready);
            ui.add_enabled_ui(ready && settings.game, |ui| self.sound_from(ui, settings));
            self.sound(ui, "Mic", &mut settings.mic, &mut settings.mic_volume, mic, ready);
            ui.add_enabled_ui(ready && (settings.mic || mic), |ui| {
                row(ui, "", |ui| ui.checkbox(&mut settings.clean_mic, "Noise suppression"))
            });
        });
        card(ui, |ui| self.replay(ui, settings));
        if ui.add_sized([ui.available_width(), 32.0], egui::Button::new("Open recordings")).clicked() {
            open_folder(&settings.folder);
        }
    }

    /// Theme, colours and icon.
    fn look(&mut self, ui: &mut egui::Ui, settings: &mut Settings) {
        heading(ui, "Look");
        row(ui, "Theme", |ui| {
            list(ui, "theme", settings.theme.clone(), |ui| {
                for name in THEMES.iter().map(|t| t.name).chain([OWN]) {
                    if ui.selectable_label(settings.theme == name, name).clicked() && settings.theme != name {
                        theme::switch(settings, name);
                    }
                }
            })
        });
        if settings.theme == OWN {
            row(ui, "Colors", |ui| {
                for (colour, name) in settings.own_theme.iter_mut().zip(["Background", "Cards", "Words"]) {
                    ui.color_edit_button_srgb(colour).on_hover_text(name);
                }
            });
        }
        row(ui, "Accent color", |ui| {
            let normal = theme::own_accent(settings);
            let mut accent = settings.accent.unwrap_or(normal);
            if ui.color_edit_button_srgb(&mut accent).changed() {
                settings.accent = Some(accent);
            }
            reset_button(ui, settings.accent.is_some_and(|a| a != normal), || settings.accent = None);
        });
        row(ui, "App icon", |ui| {
            if ui.add_sized([70.0, 28.0], egui::Button::new("Change")).clicked() {
                pick_icon(self.control.clone());
            }
            reset_button(ui, icon::is_own(), || {
                icon::normal();
                self.control.show_icon();
            });
        });
    }

    fn settings_tab(&mut self, ui: &mut egui::Ui, settings: &mut Settings, ready: bool) {
        card(ui, |ui| {
            heading(ui, "Videos");
            ui.add_enabled_ui(ready, |ui| {
                self.frame_rate(ui, settings);
                self.replay_length(ui, settings);
                self.folder(ui, &settings.folder);
            });
        });
        card(ui, |ui| {
            heading(ui, "Shortcuts");
            ui.add_enabled_ui(ready, |ui| {
                self.shortcut(ui, 0, "Record", &mut settings.shortcut);
                self.shortcut(ui, 1, "Save replay", &mut settings.replay_shortcut);
            });
        });
        card(ui, |ui| self.look(ui, settings));
        card(ui, |ui| {
            heading(ui, "Kine");
            if ui.checkbox(&mut self.startup, "Start with Windows, in the tray").clicked() {
                self.startup = startup::set(self.startup);
            }
            ui.checkbox(&mut settings.to_tray, "Close to the tray");
            ui.checkbox(&mut settings.on_top, "Always on top");
            ui.checkbox(&mut settings.dot, "Red dot on the screen while recording");
            ui.checkbox(&mut settings.updates, "Check for updates automatically");
        });
        ui.horizontal(|ui| {
            let width = (ui.available_width() - ui.spacing().item_spacing.x) / 2.0;
            let looking = *self.control.update.lock().unwrap() == Update::Looking;
            let text = if looking { "Looking..." } else { "Check for updates" };
            if ui.add_sized([width, 32.0], egui::Button::new(text)).clicked() {
                let me = self.control.clone();
                thread::spawn(move || me.look_for_update(true));
            }
            let text = if self.sure { "Click again to reset" } else { "Reset settings" };
            let reset = ui.add_enabled_ui(ready, |ui| ui.add_sized([width, 32.0], egui::Button::new(text))).inner;
            if reset.clicked() && self.sure {
                *settings = Settings::default();
                self.control.settings.lock().unwrap().folder = settings.folder.clone();
                self.startup = startup::set(false);
                icon::normal();
                self.control.show_icon();
                self.control.say("All settings are reset.");
            }
            if reset.clicked() {
                self.sure = !self.sure;
            }
        });
    }

    /// Which Kine this is, or a button when there is a newer one.
    fn version(&mut self, ui: &mut egui::Ui) {
        let update = self.control.update.lock().unwrap().clone();
        match update {
            Update::Found(release) => {
                let text = RichText::new(format!("Update to {}", release.version)).color(colours().on_accent);
                let can = self.control.phase() == Phase::Ready;
                if ui.add_enabled(can, egui::Button::new(text).fill(colours().accent)).clicked() {
                    let me = self.control.clone();
                    thread::spawn(move || me.update(release));
                }
            }
            Update::Loading(percent) => {
                ui.label(format!("Updating {percent}%"));
            }
            Update::None | Update::Looking => {
                let text = RichText::new(format!("v{}", update::VERSION)).color(colours().dim);
                let label = ui.add(egui::Label::new(text).sense(Sense::click())).on_hover_text("See what's new");
                if label.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    unsafe { ShellExecuteW(None, w!("open"), update::PAGE, None, None, SW_SHOWNORMAL) };
                }
            }
        }
    }

    /// Pops up for a moment when somebody looked for an update and there is none.
    fn no_update(&self, ctx: &egui::Context) {
        const SHOWN: f32 = 2.5;
        const FADE: f32 = 0.15;
        let mut since = self.control.no_update.lock().unwrap();
        let Some(passed) = since.map(|s| s.elapsed().as_secs_f32()) else { return };
        if passed >= SHOWN {
            *since = None;
            return;
        }
        let left = SHOWN - passed;
        let place = egui::Area::new(egui::Id::unique("no update")).order(egui::Order::Foreground).interactable(false);
        place.anchor(egui::Align2::CENTER_BOTTOM, vec2(0.0, -96.0)).show(ctx, |ui| {
            ui.set_opacity((passed / FADE).min(left / FADE).min(1.0));
            egui::Frame::popup(ui.style()).inner_margin(egui::Margin::symmetric(16, 9)).show(ui, |ui| {
                ui.add(egui::Label::new("No updates found").extend());
            });
        });
        // Only draws all the time while it fades.
        let wait = if passed < FADE || left <= FADE { 0.0 } else { left - FADE };
        ctx.request_repaint_after(Duration::from_secs_f32(wait));
    }

    /// The bar at the bottom: what just happened, and which Kine this is.
    fn status_bar(&mut self, ui: &mut egui::Ui) {
        ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
            self.version(ui);
            ui.with_layout(Layout::top_down(Align::Min), |ui| {
                if self.tab == Tab::Record && self.control.shortcut_taken.iter().any(|t| t.load(Ordering::Relaxed)) {
                    ui.label(RichText::new("Another program uses a shortcut. See Settings.").color(colours().accent_ink));
                }
                self.message(ui);
            });
        });
    }
}

fn reset_button(ui: &mut egui::Ui, on: bool, reset: impl FnOnce()) {
    if ui.add_enabled(on, egui::Button::new("Reset").min_size(vec2(70.0, 28.0))).clicked() {
        reset();
    }
}

fn names(programs: &[Program]) -> Vec<&str> {
    programs.iter().map(|a| a.name.as_str()).collect()
}

/// True when one was clicked.
fn tick_programs(ui: &mut egui::Ui, programs: &[Program], picked: &mut Vec<Program>) -> bool {
    let mut clicked = false;
    for a in programs {
        let mut on = picked.iter().any(|b| b.exe == a.exe);
        if ui.checkbox(&mut on, &a.name).clicked() {
            picked.retain(|b| b.exe != a.exe);
            if on {
                picked.push(a.clone());
            }
            clicked = true;
        }
    }
    clicked
}

fn heading(ui: &mut egui::Ui, text: &str) {
    ui.label(RichText::new(text).size(15.0));
}

fn length_name(seconds: u32) -> String {
    format!("Last {seconds} seconds")
}

fn stay_on_top(ctx: &egui::Context, on: bool) {
    let level = if on { egui::WindowLevel::AlwaysOnTop } else { egui::WindowLevel::Normal };
    ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(level));
}

/// Sets how Windows shows the window.
fn dress(window: HWND, what: DWMWINDOWATTRIBUTE, how: i32) {
    let _ = unsafe { DwmSetWindowAttribute(window, what, &how as *const _ as _, size_of::<i32>() as u32) };
}

/// A rounded box with things that belong together.
fn card(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    let frame = egui::Frame::new().fill(colours().card).stroke(Stroke::new(1.0, colours().edge)).corner_radius(10).inner_margin(12);
    frame.show(ui, |ui| {
        ui.set_width(ui.available_width());
        add(ui);
    });
    ui.add_space(2.0);
}

/// A button in the title bar. The drawing gets the middle, and the colour to draw in.
fn icon_button(ui: &mut egui::Ui, name: &str, open: bool, draw: impl FnOnce(&egui::Painter, egui::Pos2, Color32)) -> bool {
    let (rect, button) = ui.allocate_exact_size(vec2(32.0, 32.0), Sense::click());
    let fill = if open { colours().accent_dark } else if button.hovered() { colours().field_lit } else { colours().card };
    let ink = if open { colours().accent_ink } else if button.hovered() { colours().text } else { colours().dim };
    ui.painter().rect_filled(rect, 7.0, fill);
    draw(ui.painter(), rect.center(), ink);
    button.on_hover_text(name).clicked()
}

fn record_icon(painter: &egui::Painter, at: egui::Pos2, ink: Color32) {
    painter.circle_stroke(at, 7.5, Stroke::new(1.6, ink));
    painter.circle_filled(at, 3.2, ink);
}

fn gear_icon(painter: &egui::Painter, at: egui::Pos2, ink: Color32) {
    for i in 0..8 {
        let way = egui::Vec2::angled(i as f32 * std::f32::consts::TAU / 8.0);
        painter.line_segment([at + way * 5.5, at + way * 8.2], Stroke::new(2.6, ink));
    }
    painter.circle_stroke(at, 5.2, Stroke::new(1.8, ink));
    painter.circle_stroke(at, 1.9, Stroke::new(1.4, ink));
}

/// A name on the left and something to set on the right.
fn row<R>(ui: &mut egui::Ui, name: &str, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    ui.horizontal(|ui| {
        ui.add_sized([110.0, 24.0], LeftLabel(name));
        add(ui)
    })
    .inner
}

/// A list to pick from, as wide as the space it gets. True while it is open.
fn list(ui: &mut egui::Ui, id: &str, text: String, add: impl FnOnce(&mut egui::Ui)) -> bool {
    combo(ui, id, text).show_ui(ui, add).inner.is_some()
}

fn combo(ui: &egui::Ui, id: &str, text: String) -> egui::ComboBox<'static> {
    egui::ComboBox::from_id_salt(id).width(ui.available_width()).height(350.0).truncate().selected_text(text)
}

/// Function keys work alone. Letters and digits need Ctrl or Alt, or you could not type them any more.
fn windows_key(key: egui::Key, held: bool) -> Option<u32> {
    let name = key.name();
    if let Some(n) = name.strip_prefix('F').and_then(|n| n.parse::<u32>().ok()) {
        return (1..=24).contains(&n).then_some(111 + n);
    }
    let one = name.len() == 1 && name.as_bytes()[0].is_ascii_alphanumeric();
    (held && one).then(|| name.as_bytes()[0].to_ascii_uppercase() as u32)
}

/// A checkbox and a label that keep to the left of the space they get.
struct Left<'a>(&'a mut bool, &'a str);

impl egui::Widget for Left<'_> {
    fn ui(self, ui: &mut egui::Ui) -> egui::Response {
        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
            ui.set_min_width(ui.available_width());
            ui.checkbox(self.0, self.1)
        })
        .inner
    }
}

struct LeftLabel<'a>(&'a str);

impl egui::Widget for LeftLabel<'_> {
    fn ui(self, ui: &mut egui::Ui) -> egui::Response {
        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
            ui.set_min_width(ui.available_width());
            ui.label(RichText::new(self.0).color(colours().dim))
        })
        .inner
    }
}

impl eframe::App for App {
    // This also runs while the window is minimised.
    fn logic(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        // The X only puts the window away. Quit is in the menu of the icon by the clock.
        let closing = ctx.input(|i| i.viewport().close_requested()) && self.control.settings.lock().unwrap().to_tray;
        if closing && tray::shown() && !self.control.window().is_invalid() {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.control.hide();
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
        let ready = self.control.phase() == Phase::Ready;
        let before = self.control.settings.lock().unwrap().clone();
        let mut settings = before.clone();

        let bar = egui::Frame::new().fill(colours().card);
        let title = egui::Panel::top("title").exact_size(44.0).show_separator_line(false);
        let shown = title.frame(bar.inner_margin(egui::Margin::symmetric(8, 0))).show(ui, |ui| self.title_bar(ui));
        let line = shown.response.rect;
        ui.painter().hline(line.x_range(), line.bottom() - 1.0, Stroke::new(2.0, colours().accent));
        let status = egui::Panel::bottom("status").show_separator_line(false);
        let shown = status.frame(bar.inner_margin(egui::Margin::symmetric(14, 8))).show(ui, |ui| self.status_bar(ui));
        let line = shown.response.rect;
        ui.painter().hline(line.x_range(), line.top(), Stroke::new(1.0, colours().edge));
        // Room for the scroll bar next to the cards.
        let right = if self.tab == Tab::Settings { 3 } else { 14 };
        let margin = egui::Margin { left: 14, right, top: 14, bottom: 14 };
        egui::CentralPanel::default().frame(egui::Frame::new().fill(colours().back).inner_margin(margin)).show(ui, |ui| {
            match self.tab {
                Tab::Record => self.record_tab(ui, &mut settings, ready),
                Tab::Settings => {
                    egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                        ui.set_max_width(ui.available_width() - 11.0);
                        self.settings_tab(ui, &mut settings, ready);
                    });
                }
            }
        });

        self.no_update(ui.ctx());

        if settings != before {
            self.control.volumes.set(settings.game_volume / 100.0, settings.mic_volume / 100.0);
            // Two shortcuts can't be the same keys, the one that was there first keeps them.
            if settings.shortcut == settings.replay_shortcut {
                settings.shortcut = before.shortcut;
                settings.replay_shortcut = before.replay_shortcut;
                self.control.say("That shortcut is already used by Kine.");
            }
            let keys = |s: &Settings| (s.shortcut, s.replay_shortcut, s.replay > 0);
            let new_shortcut = keys(&settings) != keys(&before);
            let on_top = settings.on_top;
            let look = Colours::new(&settings);
            if look != colours() {
                theme::set(look);
                style(ui.ctx());
                ui.ctx().request_repaint();
            }
            {
                let mut now = self.control.settings.lock().unwrap();
                let folder = now.folder.clone(); // the folder window may have changed it meanwhile
                *now = Settings { folder, ..settings };
                now.save();
            }
            if new_shortcut {
                self.control.refresh_shortcut();
            }
            self.control.refresh_dot();
            if on_top != before.on_top {
                stay_on_top(ui.ctx(), on_top);
            }
        }

        self.control.refresh_replay();

        // Windows can only put it away after the first picture is there.
        if self.quiet {
            if self.opened.elapsed() > Duration::from_millis(300) {
                self.quiet = false;
                self.control.hide();
                dress(self.control.window(), DWMWA_CLOAK, 0);
            }
            ui.ctx().request_repaint_after(Duration::from_millis(100));
        }

        // Draw again only when something changes: on the next second while recording.
        if let Phase::Recording(since) = self.control.phase() {
            let into = since.elapsed().subsec_millis() as u64;
            ui.ctx().request_repaint_after(Duration::from_millis(1005 - into));
        }
        if !self.tidied {
            let age = self.opened.elapsed();
            if age > Duration::from_secs(2) {
                self.tidied = true;
                give_memory_back();
            } else {
                ui.ctx().request_repaint_after(Duration::from_millis(2050) - age);
            }
        }
    }

    fn on_exit(&mut self, _: Option<&eframe::glow::Context>) {
        self.control.hide(); // or it looks frozen until the recording is saved
        tray::remove();
        self.control.finish();
    }
}

fn style(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::empty();
    if let Ok(bytes) = std::fs::read(r"C:\Windows\Fonts\segoeui.ttf") {
        fonts.font_data.insert("segoe".into(), Arc::new(egui::FontData::from_owned(bytes)));
        for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
            fonts.families.insert(family, vec!["segoe".into()]);
        }
    }
    ctx.set_fonts(fonts);
    ctx.set_theme(egui::Theme::Dark);
    ctx.all_styles_mut(|s| {
        for font in s.text_styles.values_mut() {
            font.size = 14.0;
        }
        s.spacing.item_spacing = vec2(8.0, 8.0);
        s.spacing.button_padding = vec2(10.0, 5.0);
        s.spacing.interact_size.y = 26.0;
        s.interaction.selectable_labels = false;
        let v = &mut s.visuals;
        v.panel_fill = colours().back;
        v.window_fill = colours().field;
        v.window_stroke = Stroke::new(1.0, colours().edge);
        v.extreme_bg_color = colours().field;
        v.selection.bg_fill = colours().accent;
        v.selection.stroke = Stroke::new(1.0, colours().on_accent);
        v.slider_trailing_fill = true;
        for (w, fill) in [
            (&mut v.widgets.noninteractive, colours().back),
            (&mut v.widgets.inactive, colours().field),
            (&mut v.widgets.hovered, colours().field_lit),
            (&mut v.widgets.active, colours().field_lit),
            (&mut v.widgets.open, colours().field_lit),
        ] {
            w.bg_fill = fill;
            w.weak_bg_fill = fill;
            w.bg_stroke = Stroke::new(1.0, colours().edge);
            w.fg_stroke = Stroke::new(1.5, colours().text);
            w.corner_radius = CornerRadius::same(6);
            w.expansion = 0.0;
        }
        v.widgets.inactive.bg_fill = colours().rail; // slider rail and handle
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replays_can_have_their_own_sound() {
        let game = Program { exe: "Game.exe".into(), name: "Game".into() };
        let target = Target { handle: Handle::Screen(1), name: "Screen".into() };
        let mut s = Settings { mic: true, sound_from: vec![game.clone()], ..Default::default() };
        let hears = |s: &Settings| {
            let plan = Plan::for_replay(target.clone(), s);
            (plan.sound, plan.mic)
        };
        let only_game = vec![Source::App(game.clone(), vec![])];
        assert_eq!(hears(&s), (only_game.clone(), true));
        s.replay_sound = Some(ReplaySound::default());
        assert_eq!(hears(&s), (vec![], false));
        s.replay_sound = Some(ReplaySound { mic: true, everything: true, from: vec![] });
        assert_eq!(hears(&s), (vec![Source::Everything], true));
        (s.game, s.mic, s.sound_from) = (false, false, vec![]);
        s.replay_sound = Some(ReplaySound { mic: false, everything: false, from: vec![game] });
        assert_eq!(hears(&s), (only_game, false));
        assert_eq!(Plan::new(target.clone(), &s).sound, vec![]);
    }

    /// Clicks on the line at these times (in seconds), and counts the double-clicks it noticed.
    fn click_at(times: &[f64]) -> usize {
        let ctx = egui::Context::default();
        style(&ctx);
        let mut noticed = 0;
        let mut frame = |time: f64, events: Vec<egui::Event>| {
            let input = egui::RawInput {
                time: Some(time),
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(400.0, 100.0))),
                events,
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| {
                noticed += saved_line(ui, "Saved 2026-12-29 22-56-49.mp4 (2 MB)") as usize;
            });
            output.textures_delta.clear(); // nothing gets drawn here
        };
        let pos = egui::pos2(60.0, 10.0);
        frame(0.0, vec![]);
        frame(0.1, vec![egui::Event::PointerMoved(pos)]);
        for t in times {
            for (pressed, later) in [(true, 0.0), (false, 0.05)] {
                let button = egui::PointerButton::Primary;
                frame(t + later, vec![egui::Event::PointerButton { pos, button, pressed, modifiers: Default::default() }]);
            }
        }
        noticed
    }

    #[test]
    fn only_a_double_click_shows_the_file() {
        assert_eq!(click_at(&[1.0]), 0);
        assert_eq!(click_at(&[1.0, 3.0]), 0);
        assert_eq!(click_at(&[1.0, 1.2]), 1);
    }
}
