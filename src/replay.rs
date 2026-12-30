//! Keeps the last minutes of video at hand, ready to be saved.
//!
//! The encoder writes its video in small pieces (about 0.3 seconds). They go into a temporary file,
//! where new pieces take the place of old ones, so neither the memory nor the file keeps growing.
//! Windows deletes the file by itself when it is closed, also after a crash.

use std::collections::VecDeque;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::windows::fs::{FileExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{E_NOTIMPL, S_OK, STG_E_MEDIUMFULL};
use windows::Win32::Media::MediaFoundation::{IMFByteStream, MFCreateMFByteStreamOnStream};
use windows::Win32::System::Com::*;
use windows::core::{HRESULT, Ref, Result, implement};

use crate::apps;
use crate::recorder::{Media, free_name};
use crate::video::{self, Cut};

/// One piece: a "moof" and "mdat" pair of the MP4, holding picture and sound of the same moment.
struct Piece {
    at: u64,
    len: u64,
    /// Where the encoder thinks it is.
    written_at: u64,
    /// When the picture and the sound in it start and end, in 100 ns steps.
    picture: (i64, i64),
    sound: i64,
}

#[derive(Default)]
struct Inside {
    /// Bytes that are not a whole box yet, the first one being byte `base` of the stream.
    rest: Vec<u8>,
    base: u64,
    head: Vec<u8>,
    /// The number and time steps per second of each track, the first being the picture.
    tracks: Vec<(u32, u64)>,
    /// How far each track has come, in its own steps.
    come: Vec<u64>,
    moof: Option<(u64, Vec<u8>)>,
    pieces: VecDeque<Arc<Piece>>,
    /// Thrown out, but perhaps still being copied into a saved replay.
    old: Vec<Arc<Piece>>,
}

pub struct Ring {
    file: File,
    inside: Mutex<Inside>,
    seconds: AtomicU32,
    /// When the recording began, on the clock of `now()`.
    pub began: std::sync::atomic::AtomicI64,
}

fn number(b: &[u8], at: usize) -> u64 {
    b.get(at..at + 4).map_or(0, |b| u32::from_be_bytes(b.try_into().unwrap()) as u64)
}

/// The boxes inside this stretch of an MP4: name, and where its contents start and end.
fn boxes(b: &[u8], from: usize, to: usize) -> Vec<([u8; 4], usize, usize)> {
    let (mut list, mut at) = (Vec::new(), from);
    while at + 8 <= to {
        let size = number(b, at) as usize;
        if size < 8 || at + size > to {
            break;
        }
        list.push((b[at + 4..at + 8].try_into().unwrap(), at + 8, at + size));
        at += size;
    }
    list
}

fn find(b: &[u8], from: usize, to: usize, path: &[&[u8; 4]]) -> Option<(usize, usize)> {
    let (_, a, e) = boxes(b, from, to).into_iter().find(|x| &x.0 == path[0])?;
    if path.len() == 1 { Some((a, e)) } else { find(b, a, e, &path[1..]) }
}

/// Deletes what a Kine left behind that crashed or lost power. It shows what was on the screen.
pub fn tidy() {
    for file in fs::read_dir(std::env::temp_dir()).into_iter().flatten().flatten() {
        if whose(&file.file_name().to_string_lossy()).is_some_and(|process| !apps::is_running(process)) {
            let _ = fs::remove_file(file.path());
        }
    }
}

/// The number of the Kine that made this temporary file.
fn whose(name: &str) -> Option<u32> {
    let saving = name.strip_prefix("kine-save-").and_then(|n| n.strip_suffix(".mp4"));
    let running = || name.strip_prefix("kine-replay-")?.strip_suffix(".tmp")?.split_once('-').map(|n| n.0);
    saving.or_else(running)?.parse().ok()
}

impl Ring {
    pub fn new(seconds: u32) -> std::io::Result<Arc<Self>> {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let number = COUNT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("kine-replay-{}-{number}.tmp", std::process::id()));
        // "Temporary" asks Windows to keep it off the disk while there is memory to spare.
        const TEMPORARY: u32 = 0x100;
        const DELETE_ON_CLOSE: u32 = 0x0400_0000;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .attributes(TEMPORARY)
            .custom_flags(DELETE_ON_CLOSE)
            .open(path)?;
        Ok(Arc::new(Self {
            file,
            inside: Default::default(),
            seconds: seconds.into(),
            began: Default::default(),
        }))
    }

    pub fn file_size(&self) -> u64 {
        self.file.metadata().map(|m| m.len()).unwrap_or(0)
    }

    pub fn set_seconds(&self, seconds: u32) {
        self.seconds.store(seconds, Ordering::Relaxed);
    }

    /// A stream for the encoder that ends up in here.
    pub fn stream(self: &Arc<Self>) -> Result<IMFByteStream> {
        let stream: IStream = Tap { ring: self.clone(), at: Mutex::new((0, 0)) }.into();
        unsafe { MFCreateMFByteStreamOnStream(&stream) }
    }

    fn write(&self, at: u64, data: &[u8]) -> std::io::Result<()> {
        let mut i = self.inside.lock().unwrap();
        // Going back to correct something that is already stored does not happen for pieces.
        let Some(start) = at.checked_sub(i.base) else { return Ok(()) };
        let (start, end) = (start as usize, start as usize + data.len());
        if i.rest.len() < end {
            i.rest.resize(end, 0);
        }
        i.rest[start..end].copy_from_slice(data);

        loop {
            let size = number(&i.rest, 0);
            if size < 8 || (i.rest.len() as u64) < size {
                return Ok(());
            }
            let whole: Vec<u8> = i.rest.drain(..size as usize).collect();
            let place = i.base;
            i.base += size;
            match &whole[4..8] {
                b"moof" => i.moof = Some((place, whole)),
                b"mdat" => {
                    if let Some((written_at, moof)) = i.moof.take() {
                        self.keep(&mut i, written_at, moof, whole)?;
                    }
                }
                _ if i.pieces.is_empty() && i.come.iter().all(|c| *c == 0) => {
                    if &whole[4..8] == b"moov" {
                        i.read_tracks(&whole);
                    }
                    i.head.extend(whole);
                }
                _ => {}
            }
        }
    }

    fn keep(&self, i: &mut Inside, written_at: u64, moof: Vec<u8>, mdat: Vec<u8>) -> std::io::Result<()> {
        let before = i.times();
        i.advance(&moof);
        let after = i.times();

        // Throw out what is too old. A bit more is kept, because a replay starts at a whole picture.
        let oldest = after.0 - (self.seconds.load(Ordering::Relaxed) as i64 + 4) * 10_000_000;
        while i.pieces.front().is_some_and(|p| p.picture.1 < oldest) {
            let p = i.pieces.pop_front().unwrap();
            i.old.push(p);
        }
        i.old.retain(|p| Arc::strong_count(p) > 1);

        // The first gap that is big enough, or the end of the file.
        let len = (moof.len() + mdat.len()) as u64;
        let mut used: Vec<(u64, u64)> = i.pieces.iter().chain(&i.old).map(|p| (p.at, p.len)).collect();
        used.sort_unstable();
        let mut at = 0;
        for (start, size) in used {
            if start >= at + len {
                break;
            }
            at = at.max(start + size);
        }
        self.put(at, &moof)?;
        self.put(at + moof.len() as u64, &mdat)?;
        i.pieces.push_back(Arc::new(Piece { at, len, written_at, picture: (before.0, after.0), sound: before.1 }));
        Ok(())
    }

    fn put(&self, mut at: u64, mut data: &[u8]) -> std::io::Result<()> {
        while !data.is_empty() {
            let n = self.file.seek_write(data, at)?;
            data = &data[n..];
            at += n as u64;
        }
        Ok(())
    }

    /// Saves the time before `pressed` as a normal MP4.
    pub fn save(&self, folder: &Path, pressed: i64) -> std::result::Result<PathBuf, String> {
        let end = pressed - self.began.load(Ordering::Relaxed);
        // The last moment is still on its way through the encoder.
        let waited = Instant::now();
        while self.inside.lock().unwrap().times().0 < end && waited.elapsed() < Duration::from_secs(3) {
            thread::sleep(Duration::from_millis(30));
        }
        let start = end - self.seconds.load(Ordering::Relaxed) as i64 * 10_000_000;
        let (head, pieces) = {
            let i = self.inside.lock().unwrap();
            // Two seconds extra to find a whole picture in.
            let wanted = |p: &&Arc<Piece>| p.picture.1 > start - 20_000_000 && p.picture.0 < end;
            (i.head.clone(), i.pieces.iter().filter(wanted).cloned().collect::<Vec<_>>())
        };
        let Some(first) = pieces.first() else { return Err("There is no replay yet.".into()) };

        fs::create_dir_all(folder).map_err(|e| format!("Can't use that folder ({e})"))?;
        let _media = Media::start().map_err(|e| e.message())?;
        let rough = std::env::temp_dir().join(format!("kine-save-{}.mp4", std::process::id()));
        let file = free_name(folder, "Replay ");
        let make = || -> std::result::Result<(), String> {
            let mut out = File::create(&rough).map_err(|e| e.to_string())?;
            out.write_all(&head).map_err(|e| e.to_string())?;
            let (mut place, mut data) = (head.len() as u64, Vec::new());
            for p in &pieces {
                data.resize(p.len as usize, 0);
                let mut done = 0;
                while done < data.len() {
                    match self.file.seek_read(&mut data[done..], p.at + done as u64).map_err(|e| e.to_string())? {
                        0 => return Err("the replay file ended early".into()),
                        n => done += n,
                    }
                }
                move_piece(&mut data, p.written_at, place);
                out.write_all(&data).map_err(|e| e.to_string())?;
                place += p.len;
            }
            drop(out);
            let zero = first.picture.0;
            let cut = Cut { from: start - zero, to: end - zero, sound_late: first.sound - zero };
            video::tidy_up(&rough, &file, Some(cut)).map(|_| ()).map_err(|e| e.message())
        };
        let made = make();
        let _ = fs::remove_file(&rough);
        if let Err(e) = made {
            let _ = fs::remove_file(&file); // half a copy made just now
            return Err(format!("Could not save the replay ({e})"));
        }
        Ok(file)
    }
}

impl Inside {
    /// How far picture and sound have come, in 100 ns steps.
    fn times(&self) -> (i64, i64) {
        let time = |n: usize| match (self.come.get(n), self.tracks.get(n)) {
            (Some(come), Some((_, steps))) => (*come as i128 * 10_000_000 / (*steps).max(1) as i128) as i64,
            _ => 0,
        };
        (time(0), time(1))
    }

    fn read_tracks(&mut self, moov: &[u8]) {
        for (name, a, e) in boxes(moov, 8, moov.len()) {
            if &name != b"trak" {
                continue;
            }
            let (Some((id, _)), Some((time, _))) = (find(moov, a, e, &[b"tkhd"]), find(moov, a, e, &[b"mdia", b"mdhd"]))
            else {
                continue;
            };
            // Newer versions of these boxes have longer dates in front.
            let id = number(moov, id + if moov[id] == 1 { 20 } else { 12 }) as u32;
            let steps = number(moov, time + if moov[time] == 1 { 20 } else { 12 });
            self.tracks.push((id, steps));
            self.come.push(0);
        }
    }

    /// Adds up how long the picture and sound in a piece are.
    fn advance(&mut self, moof: &[u8]) {
        for (name, a, e) in boxes(moof, 8, moof.len()) {
            if &name != b"traf" {
                continue;
            }
            let Some((head, _)) = find(moof, a, e, &[b"tfhd"]) else { continue };
            let flags = number(moof, head) & 0xff_ffff;
            let id = number(moof, head + 4) as u32;
            let Some(track) = self.tracks.iter().position(|t| t.0 == id) else { continue };
            let usual = head + 8 + if flags & 1 != 0 { 8 } else { 0 } + if flags & 2 != 0 { 4 } else { 0 };
            let usual = if flags & 8 != 0 { number(moof, usual) } else { 0 };
            for (name, a, _) in boxes(moof, a, e) {
                if &name != b"trun" {
                    continue;
                }
                let (flags, count) = (number(moof, a) & 0xff_ffff, number(moof, a + 4));
                let first = a + 8 + 4 * ((flags & 1) + (flags >> 2 & 1)) as usize;
                let each = 4 * (flags >> 8 & 15).count_ones() as usize;
                self.come[track] += if flags & 0x100 != 0 {
                    (0..count as usize).map(|n| number(moof, first + n * each)).sum()
                } else {
                    usual * count
                };
            }
        }
    }
}

/// A piece can hold the place in the file where its data is. Corrects that for its new place.
fn move_piece(data: &mut [u8], from: u64, to: u64) {
    let size = number(data, 0) as usize;
    let mut fixes = Vec::new();
    for (name, a, e) in boxes(data, 8, size) {
        if &name == b"traf"
            && let Some((head, _)) = find(data, a, e, &[b"tfhd"])
            && number(data, head) & 1 != 0
        {
            fixes.push(head + 8);
        }
    }
    for f in fixes {
        let old = number(data, f) << 32 | number(data, f + 4);
        data[f..f + 8].copy_from_slice(&((old + to).saturating_sub(from)).to_be_bytes());
    }
}

/// What the encoder thinks is a file.
#[implement(IStream)]
struct Tap {
    ring: Arc<Ring>,
    /// Where it is writing, and how long the "file" is.
    at: Mutex<(u64, u64)>,
}

impl ISequentialStream_Impl for Tap_Impl {
    fn Read(&self, _: *mut core::ffi::c_void, _: u32, got: *mut u32) -> HRESULT {
        if !got.is_null() {
            unsafe { *got = 0 };
        }
        E_NOTIMPL
    }

    fn Write(&self, data: *const core::ffi::c_void, len: u32, wrote: *mut u32) -> HRESULT {
        let mut at = self.at.lock().unwrap();
        let data = unsafe { std::slice::from_raw_parts(data as *const u8, len as usize) };
        if self.ring.write(at.0, data).is_err() {
            return STG_E_MEDIUMFULL;
        }
        at.0 += len as u64;
        at.1 = at.1.max(at.0);
        if !wrote.is_null() {
            unsafe { *wrote = len };
        }
        S_OK
    }
}

impl IStream_Impl for Tap_Impl {
    fn Seek(&self, by: i64, from: STREAM_SEEK, new: *mut u64) -> Result<()> {
        let mut at = self.at.lock().unwrap();
        let base = match from {
            STREAM_SEEK_CUR => at.0 as i64,
            STREAM_SEEK_END => at.1 as i64,
            _ => 0,
        };
        at.0 = (base + by).max(0) as u64;
        if !new.is_null() {
            unsafe { *new = at.0 };
        }
        Ok(())
    }

    fn SetSize(&self, _: u64) -> Result<()> {
        Ok(())
    }

    fn CopyTo(&self, _: Ref<IStream>, _: u64, _: *mut u64, _: *mut u64) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn Commit(&self, _: &STGC) -> Result<()> {
        Ok(())
    }

    fn Revert(&self) -> Result<()> {
        Ok(())
    }

    fn LockRegion(&self, _: u64, _: u64, _: &LOCKTYPE) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn UnlockRegion(&self, _: u64, _: u64, _: u32) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn Stat(&self, about: *mut STATSTG, _: &STATFLAG) -> Result<()> {
        let size = self.at.lock().unwrap().1;
        unsafe {
            *about = STATSTG { r#type: STGTY_STREAM.0 as u32, cbSize: size, grfMode: STGM_READWRITE, ..Default::default() };
        }
        Ok(())
    }

    fn Clone(&self) -> Result<IStream> {
        Err(E_NOTIMPL.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_old_leftovers_are_deleted() {
        assert_eq!((whose("kine-save-12.mp4"), whose("kine-replay-34-0.tmp")), (Some(12), Some(34)));
        assert_eq!((whose("kine-save-.mp4"), whose("kine-replay-x-0.tmp"), whose("holiday.mp4")), (None, None, None));
        // Windows only gives programs numbers that can be divided by four, so nobody has this one.
        let file = |n: u32| std::env::temp_dir().join(format!("kine-save-{n}.mp4"));
        let (old, now) = (file(u32::MAX), file(std::process::id()));
        for f in [&old, &now] {
            fs::write(f, "test").unwrap();
        }
        tidy();
        let left = (old.exists(), now.exists());
        fs::remove_file(now).unwrap();
        assert_eq!(left, (false, true));
    }
}
