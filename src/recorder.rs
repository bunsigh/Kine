//! Runs one recording from start to finished file.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Media::MediaFoundation::{MF_VERSION, MFSTARTUP_NOSOCKET, MFShutdown, MFStartup};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::Power::*;
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Threading::*;
use windows::core::w;

use crate::audio::{self, Listener, Source};
use crate::capture::{Capture, Handle};
use crate::replay::Ring;
use crate::video::{self, Output, Writer};

const UNFINISHED: &str = ".unfinished.mp4";
/// Sound is written this far behind the picture, so late pieces still make it (100 ns steps).
const SOUND_DELAY: i64 = 2_000_000;

/// This far behind means the PC slept, it is never that busy (100 ns steps).
const ASLEEP: i64 = 100_000_000;

pub struct Job {
    pub target: Handle,
    /// Everything to listen to besides the mic.
    pub sound: Vec<Source>,
    pub mic: bool,
    /// Take the noise out of the mic.
    pub clean_mic: bool,
    pub fps: i64,
    pub volumes: Arc<Volumes>,
}

/// Can be changed while recording. 1.0 is normal.
#[derive(Default)]
pub struct Volumes {
    game: AtomicU32,
    mic: AtomicU32,
}

impl Volumes {
    pub fn set(&self, game: f32, mic: f32) {
        self.game.store(game.to_bits(), Ordering::Relaxed);
        self.mic.store(mic.to_bits(), Ordering::Relaxed);
    }

    fn get(&self, mic: bool) -> f32 {
        let v = if mic { &self.mic } else { &self.game };
        f32::from_bits(v.load(Ordering::Relaxed))
    }
}

pub struct Saved {
    pub file: PathBuf,
    /// Something the user should know, although the recording worked.
    pub note: Option<String>,
    pub report: Report,
}

#[derive(Default, Debug)]
#[allow(dead_code)] // printed by --test
pub struct Report {
    pub encoder: String,
    pub size: (u32, u32),
    pub frames: i64,
    pub repeated: i64,
    pub skipped: i64,
    pub started_after_ms: u128,
    /// When it began, on the clock of `now()`.
    pub began: i64,
    pub saving_ms: u128,
}

/// The one clock everything uses, in 100 ns steps.
pub fn now() -> i64 {
    let (mut t, mut f) = (0, 0);
    unsafe {
        let _ = QueryPerformanceCounter(&mut t);
        let _ = QueryPerformanceFrequency(&mut f);
    }
    (t as i128 * 10_000_000 / f as i128) as i64
}

/// Sleeps exactly. The normal sleep can be several milliseconds late.
struct Alarm(HANDLE);

impl Alarm {
    fn new() -> windows::core::Result<Self> {
        let flags = CREATE_WAITABLE_TIMER_HIGH_RESOLUTION;
        unsafe { CreateWaitableTimerExW(None, None, flags, TIMER_ALL_ACCESS.0).map(Self) }
    }

    fn wait_until(&self, time: i64) {
        let left = time - now();
        if left > 0 {
            unsafe {
                if SetWaitableTimer(self.0, &-left, 0, None, None, false).is_ok() {
                    WaitForSingleObject(self.0, 100);
                }
            }
        }
    }
}

impl Drop for Alarm {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

pub struct Media;

impl Media {
    pub fn start() -> windows::core::Result<Self> {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET)?;
        }
        Ok(Self)
    }
}

impl Drop for Media {
    fn drop(&mut self) {
        unsafe {
            let _ = MFShutdown();
        }
    }
}

/// Windows slows programs down when their window is covered or away. Not while this exists.
struct FullSpeed;

static AT_FULL_SPEED: AtomicU32 = AtomicU32::new(0);

impl FullSpeed {
    fn new() -> Self {
        // A recording and a replay can run at the same time.
        if AT_FULL_SPEED.fetch_add(1, Ordering::Relaxed) == 0 {
            allow_slowing(false);
        }
        Self
    }
}

impl Drop for FullSpeed {
    fn drop(&mut self) {
        if AT_FULL_SPEED.fetch_sub(1, Ordering::Relaxed) == 1 {
            allow_slowing(true);
        }
    }
}

fn allow_slowing(yes: bool) {
    let set = |what: u32| {
        let how = PROCESS_POWER_THROTTLING_STATE {
            Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            ControlMask: if yes { 0 } else { what }, // nothing to control means Windows decides
            StateMask: 0,
        };
        let size = size_of_val(&how) as u32;
        unsafe { SetProcessInformation(GetCurrentProcess(), ProcessPowerThrottling, &how as *const _ as _, size) }
    };
    let speed = PROCESS_POWER_THROTTLING_EXECUTION_SPEED;
    if set(speed | PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION).is_err() {
        let _ = set(speed); // older Windows
    }
}

fn file_name() -> String {
    let t = unsafe { GetLocalTime() };
    format!("{:04}-{:02}-{:02} {:02}-{:02}-{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond)
}

/// Waits until a thread is done, but not for ever. True if it is.
pub fn wait_for(thread: thread::JoinHandle<()>, limit: Duration) -> bool {
    let since = Instant::now();
    while !thread.is_finished() {
        if since.elapsed() > limit {
            return false;
        }
        thread::sleep(Duration::from_millis(5));
    }
    true
}

/// How a recording went.
struct Ended {
    report: Report,
    problem: Option<String>,
    window_closed: bool,
    /// What there was nothing to hear from.
    silent: Vec<Source>,
}

/// Records into a file until `stop` is set. `begun` is called at the first picture, `saving` when it ends.
pub fn record(job: Job, folder: &Path, stop: &AtomicBool, begun: impl Fn(), saving: impl Fn()) -> Result<Saved, String> {
    let _media = Media::start().map_err(|e| format!("Windows' video parts did not start ({})", e.message()))?;
    fs::create_dir_all(folder).map_err(|e| format!("Can't use that folder ({e})"))?;
    let rough = folder.join(format!("{}{UNFINISHED}", file_name()));
    // Don't let the PC or screen fall asleep in the middle.
    unsafe { SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED) };
    let job_fps = job.fps;
    let ended = run(&job, &Output::File(rough.clone()), stop, |_| begun(), || saving());
    unsafe { SetThreadExecutionState(ES_CONTINUOUS) };
    let Ended { mut report, problem, window_closed, silent } = ended?;

    let asked = Instant::now();
    let expected = report.frames - report.skipped;
    if !has_video(&rough) {
        discard(&rough);
        return Err(match problem {
            Some(p) if report.frames > job_fps => format!("Recording stopped: {p}"),
            _ => "That was too short to save.".into(),
        });
    }
    let (file, whole) = finish_file(&rough, expected).map_err(|e| match &problem {
        Some(p) => format!("Recording stopped: {p}"),
        None => format!("Could not save the recording ({e})"),
    })?;
    report.saving_ms = asked.elapsed().as_millis();

    let note = if !whole {
        Some("Its end may be missing. The whole recording is in the \"raw\" file next to it.".into())
    } else if let Some(p) = problem {
        Some(format!("Stopped early: {p}"))
    } else if window_closed {
        Some("The window was closed, so recording stopped.".into())
    } else if !silent.is_empty() {
        let missing = silent.iter().map(|s| match s {
            Source::Mic => "No microphone was found.".to_string(),
            Source::Everything => "No sound output was found.".to_string(),
            Source::App(app, _) => format!("{} was not open, so its sound is missing.", app.name),
        });
        Some(missing.collect::<Vec<_>>().join("\n"))
    } else if report.skipped > 0 {
        Some(format!("The PC was too busy for {} of {} frames.", report.skipped, report.frames))
    } else {
        None
    };
    Ok(Saved { file, note, report })
}

/// Records into a replay until `stop` is set. Returns why it ended, if that was not the reason.
pub fn keep_replay(job: Job, ring: &Arc<Ring>, stop: &AtomicBool, begun: impl Fn()) -> Result<(), String> {
    let _media = Media::start().map_err(|e| format!("Windows' video parts did not start ({})", e.message()))?;
    let stream = ring.stream().map_err(|e| e.message())?;
    let started = |time| {
        ring.began.store(time, Ordering::Relaxed);
        begun();
    };
    let ended = run(&job, &Output::Stream(stream), stop, started, || {})?;
    match ended.problem {
        Some(p) => Err(p),
        None if ended.window_closed => Err("the window was closed".into()),
        None => Ok(()),
    }
}

fn run(job: &Job, out: &Output, stop: &AtomicBool, begun: impl Fn(i64), ending: impl Fn()) -> Result<Ended, String> {
    let asked = Instant::now();
    let _speed = FullSpeed::new();
    // Listen first, so the sound is already running at the first picture.
    let mut sounds: Vec<(Source, Listener)> = Vec::new();
    for source in &job.sound {
        sounds.push((source.clone(), Listener::start(source.clone(), false)));
    }
    if job.mic {
        sounds.push((Source::Mic, Listener::start(Source::Mic, job.clean_mic)));
    }

    let device = video::make_device().map_err(|e| format!("The graphics card did not start ({})", e.message()))?;
    let capture =
        Capture::start(&device, job.target, job.fps).map_err(|e| format!("Can't record that window ({})", e.message()))?;
    let mut picture = loop {
        if let Some(p) = capture.take() {
            break p;
        }
        if capture.closed() || asked.elapsed() > Duration::from_secs(20) || stop.load(Ordering::Relaxed) {
            return Err("No picture came from that window. Is it minimised?".into());
        }
        thread::sleep(Duration::from_millis(2));
    };
    let (w, h) = capture.size().unwrap_or((picture.width, picture.height));
    let size = video::output_size(w, h);

    let mut writer = Writer::new(&device, out, size, job.fps, !sounds.is_empty()).map_err(|e| {
        let hint = if job.fps > 60 { " Try 60 fps." } else { "" };
        format!("The video encoder did not start ({}).{hint}", e.message().trim_end_matches('.'))
    })?;
    let mut report = Report { encoder: writer.encoder_name(), size, ..Default::default() };

    let alarm = Alarm::new().map_err(|e| e.message())?;
    unsafe {
        let mut index = 0;
        let _ = AvSetMmThreadCharacteristicsW(w!("Capture"), &mut index);
    }

    let start = now();
    let first_sample = audio::sample_at(start);
    report.started_after_ms = asked.elapsed().as_millis();
    report.began = start;
    begun(start);

    let mut block = vec![[0.0f32; 2]; 1024];
    let mut heard = 0i64;
    let mut write_sound = |writer: &mut Writer, until: i64| -> windows::core::Result<()> {
        while !sounds.is_empty() && heard + block.len() as i64 <= until {
            block.fill([0.0; 2]);
            for (source, listener) in &mut sounds {
                listener.mix_into(first_sample + heard, &mut block, job.volumes.get(*source == Source::Mic));
            }
            writer.sound(heard, &block)?;
            heard += block.len() as i64;
        }
        Ok(())
    };

    let mut frame = 0i64;
    let mut new = true;
    let mut problem = None;
    let mut window_closed = false;
    while !stop.load(Ordering::Relaxed) {
        // Don't make up for hours of missing frames.
        if now() - start - video::frame_time(frame, job.fps) > ASLEEP {
            problem = Some("the PC was asleep.".into());
            break;
        }
        alarm.wait_until(start + video::frame_time(frame, job.fps));
        match capture.take() {
            Some(p) => (picture, new) = (p, true),
            None => report.repeated += 1,
        }
        // Normally one frame. More if the PC was busy, so the video never falls behind the sound.
        let mut step = || -> windows::core::Result<()> {
            let passed = now() - start;
            while video::frame_time(frame, job.fps) <= passed {
                if writer.picture(&picture, new, frame)? {
                    new = false;
                } else {
                    report.skipped += 1;
                }
                frame += 1;
            }
            write_sound(&mut writer, audio::sample_at(passed - SOUND_DELAY))
        };
        if let Err(e) = step() {
            problem = Some(e.message());
            break;
        }
        if capture.closed() {
            window_closed = true;
            break;
        }
    }

    ending();
    report.frames = frame;
    drop(capture);
    if problem.is_none() {
        // The last bit of sound is still on its way.
        thread::sleep(Duration::from_nanos(SOUND_DELAY as u64 * 100));
        problem = write_sound(&mut writer, audio::sample_at(video::frame_time(frame, job.fps))).err().map(|e| e.message());
    }
    let silent = sounds.iter().filter(|(_, l)| !l.working()).map(|(s, _)| s.clone()).collect();
    drop(sounds);
    if let Err(e) = writer.finish() {
        problem.get_or_insert(e.message());
    }
    Ok(Ended { report, problem, window_closed, silent })
}

/// A name for a new video that is not taken yet.
pub fn free_name(folder: &Path, before: &str) -> PathBuf {
    not_taken(folder, &format!("{before}{}", file_name()))
}

fn not_taken(folder: &Path, name: &str) -> PathBuf {
    let mut file = folder.join(format!("{name}.mp4"));
    let mut number = 2;
    while file.exists() {
        file = folder.join(format!("{name} ({number}).mp4"));
        number += 1;
    }
    file
}

/// The description of the video comes at the start of the file, before any picture. Without it there is nothing to save.
fn has_video(rough: &Path) -> bool {
    let mut start = Vec::new();
    let read = fs::File::open(rough).and_then(|f| f.take(65_536).read_to_end(&mut start));
    read.is_err() || start.windows(4).any(|w| w == b"moov")
}

/// Windows may hold on to a file for a moment after the recording ended.
fn discard(file: &Path) {
    for _ in 0..20 {
        if fs::remove_file(file).is_ok() {
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
}

/// Turns the crash-safe file into the normal MP4. If that fails, keeps the crash-safe one.
/// Also says whether all the pictures made it, and only then removes the crash-safe file.
fn finish_file(rough: &Path, pictures: i64) -> Result<(PathBuf, bool), String> {
    let name = rough.file_name().unwrap_or_default().to_string_lossy().replace(UNFINISHED, "");
    let file = not_taken(rough.parent().unwrap_or(Path::new(".")), &name);
    let size = fs::metadata(rough).map(|m| m.len()).unwrap_or(0);
    let mut result = video::tidy_up(rough, &file, None);
    for _ in 0..3 {
        if !matches!(result, Ok(n) if n < pictures) {
            break;
        }
        thread::sleep(Duration::from_millis(300));
        result = video::tidy_up(rough, &file, None);
    }
    match result {
        Ok(n) if n < pictures => {
            let _ = fs::rename(rough, file.with_extension("raw.mp4"));
            return Ok((file, false));
        }
        Ok(_) => {
            let _ = fs::remove_file(rough);
        }
        Err(e) => {
            let _ = fs::remove_file(&file); // half a copy made just now
            if size < 10_000 {
                return Err(e.message());
            }
            fs::rename(rough, &file).map_err(|e| e.to_string())?;
        }
    }
    Ok((file, true))
}

/// Saves recordings that were cut off by a crash or power cut. Returns how many.
pub fn rescue(folder: &Path) -> usize {
    let Ok(list) = fs::read_dir(folder) else { return 0 };
    let cut_off: Vec<PathBuf> =
        list.flatten().map(|f| f.path()).filter(|p| p.to_string_lossy().ends_with(UNFINISHED)).collect();
    if cut_off.is_empty() {
        return 0;
    }
    let Ok(_media) = Media::start() else { return 0 };
    let saved = |p: &&PathBuf| {
        if has_video(p) {
            return finish_file(p, 0).is_ok();
        }
        discard(p);
        false
    };
    cut_off.iter().filter(saved).count()
}
