//! Listens to the game sound (whatever the PC plays) or the mic.
//!
//! Every sound card runs on its own slightly wrong clock. To keep sound and picture together on
//! long recordings, each piece of sound is placed by the time Windows gives it, on the same clock
//! the pictures use, and small differences are pulled straight by playing 0.05% faster or slower.

use std::collections::VecDeque;
use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use df::tract::{DfParams, DfTract, RuntimeParams};
use ndarray::{ArrayView2, ArrayViewMut2};
use windows::Win32::Foundation::E_FAIL;
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::*;
use windows::Win32::System::Threading::AvSetMmThreadCharacteristicsW;
use windows::Win32::System::Variant::VT_BLOB;
use windows::core::{Error, HRESULT, Interface, Ref, Result, implement, w};

use crate::apps::{self, App};

pub const RATE: u32 = 48_000;
/// Windows keeps 200 ms of sound for us, so there is no hurry in getting it.
const PAUSE: Duration = Duration::from_millis(25);

/// Turns a time (in 100 ns steps) into a sample number on the shared clock.
pub fn sample_at(time: i64) -> i64 {
    (time as i128 * RATE as i128 / 10_000_000) as i64
}

#[derive(Clone, PartialEq, Debug)]
pub enum Source {
    /// Whatever the PC plays.
    Everything,
    /// Only this program. It may start later, or restart. The names are the exes of the other picked programs.
    App(App, Vec<String>),
    Mic,
}

/// Sound waiting to be written, `first` being the sample number of the oldest one.
#[derive(Default)]
struct Waiting {
    first: i64,
    samples: VecDeque<[f32; 2]>,
}

impl Waiting {
    fn end(&self) -> i64 {
        self.first + self.samples.len() as i64
    }

    fn put(&mut self, at: i64, sample: [f32; 2]) {
        if self.samples.is_empty() {
            self.first = at;
        }
        if at < self.end() {
            return; // already have this moment
        }
        while self.end() < at {
            self.samples.push_back([0.0; 2]); // nothing was playing
        }
        self.samples.push_back(sample);
        while self.samples.len() > RATE as usize * 5 {
            self.samples.pop_front();
            self.first += 1;
        }
    }

    /// Adds samples `from..` to `out`, moving the volume smoothly from `v0` to `v1`.
    fn mix_into(&mut self, from: i64, out: &mut [[f32; 2]], v0: f32, v1: f32) {
        let len = out.len() as f32;
        for (i, o) in out.iter_mut().enumerate() {
            let at = from + i as i64 - self.first;
            if at >= 0
                && let Some(s) = self.samples.get(at as usize)
            {
                let v = v0 + (v1 - v0) * (i as f32 / len);
                o[0] += s[0] * v;
                o[1] += s[1] * v;
            }
        }
        let done = (from + out.len() as i64 - self.first).clamp(0, self.samples.len() as i64);
        self.samples.drain(..done as usize);
        self.first += done;
    }
}

/// Places sound on the shared clock and keeps it there.
#[derive(Default)]
struct Placer {
    next: Option<i64>,
    error: f64,
    fixing: bool,
    past: [[f32; 2]; 4],
    between: f64,
}

impl Placer {
    /// `at` is where Windows says this piece starts, as a sample number.
    fn add(&mut self, at: f64, broken: bool, input: impl Iterator<Item = [f32; 2]>, out: &mut Waiting) {
        let mut next = self.next.unwrap_or(i64::MIN);
        let off = if self.next.is_some() { at - next as f64 } else { f64::MAX };
        if off.abs() > 960.0 || (broken && off.abs() > 240.0) {
            // First piece, or silence before it: jump to the right place.
            *self = Self::default();
            next = at.round() as i64;
        } else {
            self.error += (off - self.error) * 0.02;
        }
        if self.error.abs() > 96.0 {
            self.fixing = true; // 2 ms off
        } else if self.error.abs() < 8.0 {
            self.fixing = false;
        }
        let step = if self.fixing { 1.0 - 0.0005 * self.error.signum() } else { 1.0 };

        for sample in input {
            self.past.rotate_left(1);
            self.past[3] = sample;
            while self.between < 1.0 {
                out.put(next, curve(&self.past, self.between as f32));
                next += 1;
                self.between += step;
            }
            self.between -= 1.0;
        }
        self.next = Some(next);
    }
}

/// A smooth curve through four samples, read at `t` between the middle two.
fn curve(p: &[[f32; 2]; 4], t: f32) -> [f32; 2] {
    std::array::from_fn(|c| {
        let [a, b, d, e] = [p[0][c], p[1][c], p[2][c], p[3][c]];
        let c1 = 0.5 * (d - a);
        let c2 = a - 2.5 * b + 2.0 * d - 0.5 * e;
        let c3 = 0.5 * (e - a) + 1.5 * (b - d);
        ((c3 * t + c2) * t + c1) * t + b
    })
}

/// Takes everything but the voice out of a mic: keyboard, mouse, fans. The voice comes out the same on both sides.
/// Uses DeepFilterNet, a small neural network that runs on the processor.
pub struct Cleaner {
    network: DfTract,
    /// How many samples of what comes out next are from before the first one.
    early: usize,
    /// How many pieces of total silence came after the last sound.
    silent: usize,
    /// Not enough for a whole piece yet.
    rest: Vec<f32>,
    clean: Vec<f32>,
}

impl Cleaner {
    /// Takes about 0.15 seconds.
    pub fn new() -> Option<Self> {
        // With its normal limits it also swallows bits of the voice while you type. These keep all of it.
        let how = RuntimeParams { min_db_thresh: -15.0, max_db_erb_thresh: 35.0, max_db_df_thresh: 35.0, ..Default::default() };
        let network = DfTract::new(DfParams::default(), &how).ok()?;
        // It looks at a few pieces before giving the first one back, 30 ms in all.
        let early = (network.lookahead + 1) * network.hop_size;
        let clean = vec![0.0; network.hop_size];
        Some(Self { network, early, silent: usize::MAX, rest: Vec::new(), clean })
    }

    /// Takes the next sound, and gives back what is clean by now. That is 30 to 40 ms behind.
    pub fn clean(&mut self, sound: impl Iterator<Item = f32>, mut out: impl FnMut(&[f32])) {
        self.rest.extend(sound);
        let len = self.network.hop_size;
        let shape = (1, len);
        let hiss: Vec<f32> = (0..len).map(|i| if i % 2 == 0 { 3.3e-4 } else { -3.3e-4 }).collect();
        let mut done = 0;
        while let Some(mut raw) = self.rest.get(done..done + len) {
            // The network stands still in total silence, with the end of the last word still inside.
            // The faintest sound it reacts to, too high to hear, brings that out.
            let silent = raw.iter().map(|v| v * v).sum::<f32>() / len as f32 <= 1e-7;
            self.silent = if silent { self.silent.saturating_add(1) } else { 0 };
            if (1..=4).contains(&self.silent) {
                raw = &hiss;
            }
            let worked = ArrayView2::from_shape(shape, raw).ok().zip(ArrayViewMut2::from_shape(shape, &mut self.clean).ok());
            if worked.is_none_or(|(raw, clean)| self.network.process(raw, clean).is_err()) {
                self.clean.fill(0.0);
            }
            let skip = self.early.min(len);
            self.early -= skip;
            out(&self.clean[skip..]);
            done += len;
        }
        self.rest.drain(..done);
    }
}

/// Where a listener puts its sound. The noise is taken out here, on the listener's own thread,
/// so the pictures never have to wait for it.
struct Inbox {
    ready: Arc<Mutex<Waiting>>,
    cleaner: Option<Cleaner>,
    /// Sound that still has its noise.
    raw: Waiting,
    /// Where the next clean sample goes.
    next: i64,
}

impl Inbox {
    fn add(&mut self, placer: &mut Placer, at: f64, broken: bool, input: impl Iterator<Item = [f32; 2]>) {
        let Some(cleaner) = &mut self.cleaner else {
            return placer.add(at, broken, input, &mut self.ready.lock().unwrap());
        };
        placer.add(at, broken, input, &mut self.raw);
        if self.next == i64::MIN {
            self.next = self.raw.first;
        }
        let (ready, next) = (&self.ready, &mut self.next);
        cleaner.clean(self.raw.samples.drain(..).map(|s| (s[0] + s[1]) * 0.5), |clean| {
            let mut ready = ready.lock().unwrap();
            for s in clean {
                ready.put(*next, [*s; 2]);
                *next += 1;
            }
        });
    }
}

pub struct Listener {
    waiting: Arc<Mutex<Waiting>>,
    working: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    volume: f32,
}

impl Listener {
    /// `clean` takes out noise, for a mic.
    pub fn start(source: Source, clean: bool) -> Self {
        let waiting: Arc<Mutex<Waiting>> = Default::default();
        let working = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));
        let (w, k, s) = (waiting.clone(), working.clone(), stop.clone());
        let thread = thread::spawn(move || unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let mut index = 0;
            let _ = AvSetMmThreadCharacteristicsW(w!("Audio"), &mut index);
            let cleaner = if clean { Cleaner::new() } else { None };
            let mut inbox = Inbox { ready: w, cleaner, raw: Waiting::default(), next: i64::MIN };
            // If the device goes away (headphones unplugged), carry on with the next one.
            while !s.load(Ordering::Relaxed) {
                let _ = listen(&source, &mut inbox, &k, &s);
                k.store(false, Ordering::Relaxed);
                for _ in 0..5 {
                    if !s.load(Ordering::Relaxed) {
                        thread::sleep(Duration::from_millis(50));
                    }
                }
            }
        });
        Self { waiting, working, stop, thread: Some(thread), volume: -1.0 }
    }

    /// False when there is no device to listen to.
    pub fn working(&self) -> bool {
        self.working.load(Ordering::Relaxed)
    }

    pub fn mix_into(&mut self, from: i64, out: &mut [[f32; 2]], volume: f32) {
        let before = if self.volume < 0.0 { volume } else { self.volume };
        self.volume = volume;
        self.waiting.lock().unwrap().mix_into(from, out, before, volume);
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            crate::recorder::wait_for(t, Duration::from_secs(1)); // a stuck device must not cost the recording
        }
    }
}

unsafe fn device_id(device: &IMMDevice) -> Result<String> {
    unsafe {
        let id = device.GetId()?;
        let text = id.to_string().unwrap_or_default();
        CoTaskMemFree(Some(id.0 as _));
        Ok(text)
    }
}

/// What to listen to for these programs, or for everything if there are none.
pub fn sources(programs: &[App]) -> Vec<Source> {
    if programs.is_empty() {
        return vec![Source::Everything];
    }
    let others = |a: &App| programs.iter().filter(|b| b.exe != a.exe).map(|b| b.exe.clone()).collect();
    programs.iter().map(|a| Source::App(a.clone(), others(a))).collect()
}

/// Tells `app_client` that Windows is done.
#[implement(IActivateAudioInterfaceCompletionHandler, IAgileObject)]
struct Done(mpsc::Sender<()>);

impl IAgileObject_Impl for Done_Impl {}

impl IActivateAudioInterfaceCompletionHandler_Impl for Done_Impl {
    fn ActivateCompleted(&self, _: Ref<IActivateAudioInterfaceAsyncOperation>) -> Result<()> {
        let _ = self.0.send(());
        Ok(())
    }
}

/// Opens the sound of one program and everything it started.
unsafe fn app_client(process: u32) -> Result<IAudioClient> {
    unsafe {
        let mut wanted = AUDIOCLIENT_ACTIVATION_PARAMS {
            ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
            Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
                ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                    TargetProcessId: process,
                    ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
                },
            },
        };
        let mut packed = PROPVARIANT::default();
        {
            let inside = &mut *packed.Anonymous.Anonymous;
            inside.vt = VT_BLOB;
            inside.Anonymous.blob = BLOB { cbSize: size_of_val(&wanted) as u32, pBlobData: &mut wanted as *mut _ as _ };
        }
        // Windows would try to free what it points to, and that is ours.
        let packed = ManuallyDrop::new(packed);
        let (done, wait) = mpsc::channel();
        let handler: IActivateAudioInterfaceCompletionHandler = Done(done).into();
        let job = ActivateAudioInterfaceAsync(
            VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
            &IAudioClient::IID,
            Some(&*packed),
            &handler,
        )?;
        let _ = wait.recv_timeout(Duration::from_secs(5));
        let (mut result, mut client) = (HRESULT(0), None);
        job.GetActivateResult(&mut result, &mut client)?;
        result.ok()?;
        client.ok_or_else(|| Error::from(E_FAIL))?.cast()
    }
}

/// Runs until told to stop, the device or program goes away, or Windows switches to another device.
unsafe fn listen(source: &Source, inbox: &mut Inbox, working: &AtomicBool, stop: &AtomicBool) -> Result<()> {
    unsafe {
        let all: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let flow = if *source == Source::Mic { eCapture } else { eRender };
        let mut device = String::new();
        let mut program = None;
        let client: IAudioClient = if let Source::App(app, others) = source {
            let id = apps::find(&app.exe).ok_or_else(|| Error::from(E_FAIL))?;
            let running = apps::Running::open(id)?;
            if apps::started_by(id, others) {
                // Its sound is already in the sound of the program that started it.
                working.store(true, Ordering::Relaxed);
                while !stop.load(Ordering::Relaxed) && running.still_there() && apps::started_by(id, others) {
                    for _ in 0..20 {
                        if !stop.load(Ordering::Relaxed) {
                            thread::sleep(Duration::from_millis(50));
                        }
                    }
                }
                return Ok(());
            }
            program = Some(running);
            app_client(id)?
        } else {
            let now = all.GetDefaultAudioEndpoint(flow, eConsole)?;
            device = device_id(&now)?;
            now.Activate(CLSCTX_ALL, None)?
        };

        // Always stereo at 48000. Windows converts whatever the device really uses.
        let format = WAVEFORMATEX {
            wFormatTag: 3, // floating point
            nChannels: 2,
            nSamplesPerSec: RATE,
            nAvgBytesPerSec: RATE * 8,
            nBlockAlign: 8,
            wBitsPerSample: 32,
            cbSize: 0,
        };
        let mut flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        if *source != Source::Mic {
            flags |= AUDCLNT_STREAMFLAGS_LOOPBACK;
        }
        client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 2_000_000, 0, &format, None)?;
        let capture: IAudioCaptureClient = client.GetService()?;
        client.Start()?;
        working.store(true, Ordering::Relaxed);

        let mut placer = Placer::default();
        let mut checked = Instant::now();
        while !stop.load(Ordering::Relaxed) {
            while capture.GetNextPacketSize()? > 0 {
                let (mut data, mut count, mut flags, mut time) = (std::ptr::null_mut(), 0, 0, 0u64);
                capture.GetBuffer(&mut data, &mut count, &mut flags, None, Some(&mut time))?;
                let silent = flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0;
                let broken = flags & AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY.0 as u32 != 0;
                let at = time as f64 * RATE as f64 / 10_000_000.0;
                let input = (0..count as usize).map(|i| {
                    if silent { [0.0; 2] } else { (data as *const [f32; 2]).add(i).read_unaligned() }
                });
                inbox.add(&mut placer, at, broken, input);
                capture.ReleaseBuffer(count)?;
            }
            if checked.elapsed() > Duration::from_secs(1) {
                checked = Instant::now();
                let gone = match &program {
                    Some(p) => !p.still_there(),
                    None => device_id(&all.GetDefaultAudioEndpoint(flow, eConsole)?)? != device,
                };
                if gone {
                    break;
                }
            }
            thread::sleep(PAUSE);
        }
        client.Stop()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A sound card whose clock is 0.01% fast, for 20 minutes, with uneven time stamps.
    #[test]
    fn stays_in_place_when_the_clock_is_off() {
        let (mut placer, mut out) = (Placer::default(), Waiting::default());
        let real = RATE as f64 * 1.0001;
        let mut worst = 0.0f64;
        for piece in 0..(20 * 60 * 100) {
            let sent = piece as f64 * 480.0;
            let jitter = ((piece * 7919) % 100) as f64 / 100.0 * 20.0 - 10.0;
            let at = sent / real * RATE as f64 + jitter;
            placer.add(at, false, (0..480).map(|_| [0.1; 2]), &mut out);
            if piece > 1000 {
                let should = (sent + 480.0) / real * RATE as f64;
                worst = worst.max((placer.next.unwrap() as f64 - should).abs());
            }
        }
        assert!(worst < 48.0 * 4.0, "{} ms off", worst / 48.0);
    }

    #[test]
    fn silence_is_filled_in() {
        let (mut placer, mut out) = (Placer::default(), Waiting::default());
        placer.add(1000.0, false, (0..480).map(|_| [0.5; 2]), &mut out);
        placer.add(49_000.0, false, (0..480).map(|_| [0.5; 2]), &mut out);
        assert_eq!(out.first, 1000);
        assert_eq!(out.end(), 49_480);
        let mut block = [[0.0; 2]; 100];
        out.mix_into(20_000, &mut block, 1.0, 1.0);
        assert!(block.iter().all(|s| s[0] == 0.0));
        out.mix_into(49_100, &mut block, 1.0, 1.0);
        assert!(block.iter().all(|s| (s[0] - 0.5).abs() < 0.001));
    }
}
