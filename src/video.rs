//! Turns pictures and sound into an MP4 using the encoder on the graphics card.

use std::io::{Read, Seek, SeekFrom, Write};
use std::mem::ManuallyDrop;
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{E_FAIL, HMODULE, RECT};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D10::ID3D10Multithread;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Media::MediaFoundation::*;
use windows::core::{Error, GUID, HSTRING, Interface, Result};

use crate::audio::RATE;
use crate::capture::Picture;

/// When frame `n` is shown, in 100 ns steps.
pub fn frame_time(n: i64, fps: i64) -> i64 {
    n * 10_000_000 / fps
}

pub enum Output {
    File(PathBuf),
    /// Straight into the replay.
    Stream(IMFByteStream),
}

pub fn make_device() -> Result<ID3D11Device> {
    unsafe {
        let mut device = None;
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            None,
        )?;
        let device = device.unwrap();
        // Windows' capture and encoder threads share this device.
        let _ = device.cast::<ID3D10Multithread>()?.SetMultithreadProtected(true);
        // Our work per frame is tiny, so let it go ahead of a game that fills the card.
        let _ = device.cast::<IDXGIDevice>()?.SetGPUThreadPriority(7);
        Ok(device)
    }
}

/// The size to record at: even numbers, and no bigger than H.264 on graphics cards allows.
pub fn output_size(width: u32, height: u32) -> (u32, u32) {
    let (w, h) = (width.max(1) as f64, height.max(1) as f64);
    let scale = (4096.0 / w).min(2304.0 / h).min(1.0);
    let even = |v: f64| ((v * scale / 2.0).round() as u32 * 2).max(128);
    (even(w), even(h))
}

fn pair(a: u32, b: u32) -> u64 {
    (a as u64) << 32 | b as u64
}

fn video_type(format: &GUID, (w, h): (u32, u32), fps: i64) -> Result<IMFMediaType> {
    unsafe {
        let t = MFCreateMediaType()?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        t.SetGUID(&MF_MT_SUBTYPE, format)?;
        t.SetUINT64(&MF_MT_FRAME_SIZE, pair(w, h))?;
        t.SetUINT64(&MF_MT_FRAME_RATE, pair(fps as u32, 1))?;
        t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pair(1, 1))?;
        t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        // Say which colours these are, or players guess and get them slightly wrong.
        t.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32)?;
        t.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32)?;
        t.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
        t.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
        Ok(t)
    }
}

fn audio_type(format: &GUID, bytes_per_second: u32) -> Result<IMFMediaType> {
    unsafe {
        let t = MFCreateMediaType()?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
        t.SetGUID(&MF_MT_SUBTYPE, format)?;
        t.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
        t.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, RATE)?;
        t.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2)?;
        t.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, bytes_per_second)?;
        Ok(t)
    }
}

fn attributes() -> Result<IMFAttributes> {
    let mut a = None;
    unsafe { MFCreateAttributes(&mut a, 4)? };
    Ok(a.unwrap())
}

pub struct Writer {
    writer: IMFSinkWriter,
    allocator: IMFVideoSampleAllocatorEx,
    painter: Painter,
    video: u32,
    audio: Option<u32>,
    fps: i64,
    /// The last frame, for when nothing changed.
    last: Option<IMFSample>,
}

/// On a frame that shows the same as the one before: that one. Keeps its memory from being used again too early.
const SAME_AS: GUID = GUID::from_u128(0x6b1f0d5e_2c1a_4c39_9d0e_5a7c8f3b2e41);

impl Writer {
    pub fn new(device: &ID3D11Device, out: &Output, size: (u32, u32), fps: i64, sound: bool) -> Result<Self> {
        unsafe {
            let (mut token, mut manager) = (0, None);
            MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
            let manager = manager.unwrap();
            manager.ResetDevice(device, token)?;

            let a = attributes()?;
            a.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1)?;
            a.SetUINT32(&MF_SINK_WRITER_DISABLE_THROTTLING, 1)?;
            a.SetUnknown(&MF_SINK_WRITER_D3D_MANAGER, &manager)?;
            // Written in small finished pieces, so a crash costs a second instead of the file.
            a.SetGUID(&MF_TRANSCODE_CONTAINERTYPE, &MFTranscodeContainerType_FMPEG4)?;
            let stream = match out {
                Output::File(file) => {
                    let name = HSTRING::from(file.as_path());
                    MFCreateFile(MF_ACCESSMODE_READWRITE, MF_OPENMODE_DELETE_IF_EXIST, MF_FILEFLAGS_NONE, &name)?
                }
                Output::Stream(stream) => stream.clone(),
            };
            let writer = MFCreateSinkWriterFromURL(None, &stream, &a)?;

            // About 20 Mbit a second at 1080p, more for bigger pictures. 120 fps gets half as much
            // again and 30 fps a quarter less, because less changes between frames that are close together.
            let rate = size.0 as u64 * size.1 as u64 * (30 + fps as u64 / 2) * 16 / 100;
            let rate = rate.clamp(4_000_000, 90_000_000) as u32;
            let out_kind = out;
            let out = video_type(&MFVideoFormat_H264, size, fps)?;
            out.SetUINT32(&MF_MT_AVG_BITRATE, rate)?;
            out.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32)?;
            let video = writer.AddStream(&out)?;

            let input = video_type(&MFVideoFormat_NV12, size, fps)?;
            let how = attributes()?;
            how.SetUINT32(&CODECAPI_AVEncCommonRateControlMode, eAVEncCommonRateControlMode_PeakConstrainedVBR.0 as u32)?;
            how.SetUINT32(&CODECAPI_AVEncCommonMeanBitRate, rate)?;
            how.SetUINT32(&CODECAPI_AVEncCommonMaxBitRate, rate / 2 * 3)?;
            // A replay can only start at a whole picture, so it gets one every second instead of two.
            let whole_every = if matches!(out_kind, Output::Stream(_)) { 1 } else { 2 };
            how.SetUINT32(&CODECAPI_AVEncMPVGOPSize, fps as u32 * whole_every)?;
            how.SetUINT32(&CODECAPI_AVEncMPVDefaultBPictureCount, 0)?;
            writer.SetInputMediaType(video, &input, &how)?;

            let audio = if sound {
                let index = writer.AddStream(&audio_type(&MFAudioFormat_AAC, 24_000)?)?;
                let pcm = audio_type(&MFAudioFormat_PCM, RATE * 4)?;
                pcm.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, 4)?;
                writer.SetInputMediaType(index, &pcm, None)?;
                Some(index)
            } else {
                None
            };

            let mut raw = std::ptr::null_mut();
            MFCreateVideoSampleAllocatorEx(&IMFVideoSampleAllocatorEx::IID, &mut raw)?;
            let allocator = IMFVideoSampleAllocatorEx::from_raw(raw);
            allocator.SetDirectXManager(&manager)?;
            let a = attributes()?;
            a.SetUINT32(&MF_SA_D3D11_BINDFLAGS, (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_VIDEO_ENCODER.0) as u32)?;
            allocator.InitializeSampleAllocatorEx(4, (fps as u32 / 3).max(8), &a, &input)?;

            writer.BeginWriting()?;
            Ok(Self { writer, allocator, painter: Painter::new(device, size)?, video, audio, fps, last: None })
        }
    }

    /// The name of the encoder Windows picked, for testing.
    pub fn encoder_name(&self) -> String {
        unsafe {
            let Ok(ex) = self.writer.cast::<IMFSinkWriterEx>() else { return "unknown".into() };
            for i in 0..4 {
                let (mut kind, mut transform) = (GUID::zeroed(), None);
                if ex.GetTransformForStream(self.video, i, Some(&mut kind), &mut transform).is_err() {
                    break;
                }
                if kind != MFT_CATEGORY_VIDEO_ENCODER {
                    continue;
                }
                let Some(a) = transform.and_then(|t| t.GetAttributes().ok()) else { continue };
                let hardware = a.GetStringLength(&MFT_ENUM_HARDWARE_URL_Attribute).is_ok();
                let mut text = [0u16; 128];
                let _ = a.GetString(&MFT_FRIENDLY_NAME_Attribute, &mut text, None);
                let text = String::from_utf16_lossy(&text);
                let name = text.trim_end_matches('\0');
                return format!("{name} ({})", if hardware { "graphics card" } else { "processor" });
            }
            "software".into()
        }
    }

    /// Writes one frame. `new` is false when the picture is the same as last time, which saves most of the work.
    /// Returns false if the encoder is too far behind and the frame was skipped.
    pub fn picture(&mut self, picture: &Picture, new: bool, n: i64) -> Result<bool> {
        unsafe {
            let sample = if let Some(last) = self.last.as_ref().filter(|_| !new) {
                let sample = MFCreateSample()?;
                sample.AddBuffer(&last.GetBufferByIndex(0)?)?;
                sample.SetUnknown(&SAME_AS, last)?;
                sample
            } else {
                self.last = None;
                let sample = match self.allocator.AllocateSample() {
                    Ok(s) => s,
                    Err(e) if e.code() == MF_E_SAMPLEALLOCATOR_EMPTY => return Ok(false),
                    Err(e) => return Err(e),
                };
                let buffer = sample.GetBufferByIndex(0)?;
                self.painter.paint(picture, &buffer.cast()?)?;
                buffer.SetCurrentLength(buffer.cast::<IMF2DBuffer>()?.GetContiguousLength()?)?;
                self.last = Some(sample.clone());
                sample
            };
            let time = frame_time(n, self.fps);
            sample.SetSampleTime(time)?;
            sample.SetSampleDuration(frame_time(n + 1, self.fps) - time)?;
            self.writer.WriteSample(self.video, &sample)?;
            Ok(true)
        }
    }

    /// Writes a block of sound starting at sample `from` of the recording.
    pub fn sound(&mut self, from: i64, block: &[[f32; 2]]) -> Result<()> {
        let Some(stream) = self.audio else { return Ok(()) };
        unsafe {
            let bytes = block.len() as u32 * 4;
            let buffer = MFCreateMemoryBuffer(bytes)?;
            let mut data = std::ptr::null_mut();
            buffer.Lock(&mut data, None, None)?;
            for (i, s) in block.iter().enumerate() {
                let out = s.map(|v| (soft(v) * 32767.0) as i16);
                (data as *mut [i16; 2]).add(i).write_unaligned(out);
            }
            buffer.Unlock()?;
            buffer.SetCurrentLength(bytes)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buffer)?;
            let time = |s: i64| s * 10_000_000 / RATE as i64;
            sample.SetSampleTime(time(from))?;
            sample.SetSampleDuration(time(from + block.len() as i64) - time(from))?;
            self.writer.WriteSample(stream, &sample)
        }
    }

    pub fn finish(self) -> Result<()> {
        unsafe {
            self.writer.Finalize()
        }
    }
}

/// Rounds off sound that is too loud instead of letting it crackle.
fn soft(v: f32) -> f32 {
    const KNEE: f32 = 0.85;
    let a = v.abs();
    if a <= KNEE { v } else { (KNEE + (1.0 - KNEE) * ((a - KNEE) / (1.0 - KNEE)).tanh()) * v.signum() }
}

/// Fits a picture into the frame and changes its colours to the kind video uses, on the card.
struct Painter {
    device: ID3D11VideoDevice,
    context: ID3D11VideoContext1,
    size: (u32, u32),
    ready: Option<((u32, u32), ID3D11VideoProcessorEnumerator, ID3D11VideoProcessor)>,
}

impl Painter {
    fn new(device: &ID3D11Device, size: (u32, u32)) -> Result<Self> {
        let context = unsafe { device.GetImmediateContext()? };
        Ok(Self { device: device.cast()?, context: context.cast()?, size, ready: None })
    }

    /// Sets the processor up for pictures of this size. Bars fill what does not fit.
    unsafe fn prepare(&mut self, from: (u32, u32)) -> Result<()> {
        unsafe {
            let rate = DXGI_RATIONAL { Numerator: 60, Denominator: 1 };
            let desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                InputFrameRate: rate,
                InputWidth: from.0,
                InputHeight: from.1,
                OutputFrameRate: rate,
                OutputWidth: self.size.0,
                OutputHeight: self.size.1,
                Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
            };
            let list = self.device.CreateVideoProcessorEnumerator(&desc)?;
            let p = self.device.CreateVideoProcessor(&list, 0)?;
            let c = &self.context;

            let (w, h) = (self.size.0 as f64, self.size.1 as f64);
            let scale = (w / from.0 as f64).min(h / from.1 as f64);
            let (iw, ih) = ((from.0 as f64 * scale).round(), (from.1 as f64 * scale).round());
            // A pixel of rounding is not worth a black line at the edge.
            let (iw, ih) = (if w - iw < 3.0 { w } else { iw }, if h - ih < 3.0 { h } else { ih });
            let (x, y) = (((w - iw) / 2.0).floor() as i32, ((h - ih) / 2.0).floor() as i32);
            let target = RECT { left: x, top: y, right: x + iw as i32, bottom: y + ih as i32 };
            let source = RECT { left: 0, top: 0, right: from.0 as i32, bottom: from.1 as i32 };
            c.VideoProcessorSetStreamSourceRect(&p, 0, true, Some(&source));
            c.VideoProcessorSetStreamDestRect(&p, 0, true, Some(&target));
            c.VideoProcessorSetStreamFrameFormat(&p, 0, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE);
            c.VideoProcessorSetStreamAutoProcessingMode(&p, 0, false); // no "improving" by the driver
            c.VideoProcessorSetStreamColorSpace1(&p, 0, DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709);
            c.VideoProcessorSetOutputColorSpace1(&p, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709);
            let black = D3D11_VIDEO_COLOR {
                Anonymous: D3D11_VIDEO_COLOR_0 { RGBA: D3D11_VIDEO_COLOR_RGBA { R: 0.0, G: 0.0, B: 0.0, A: 1.0 } },
            };
            c.VideoProcessorSetOutputBackgroundColor(&p, false, &black);
            self.ready = Some((from, list, p));
            Ok(())
        }
    }

    unsafe fn paint(&mut self, picture: &Picture, target: &IMFDXGIBuffer) -> Result<()> {
        unsafe {
            let from = (picture.width, picture.height);
            if self.ready.as_ref().is_none_or(|r| r.0 != from) {
                self.prepare(from)?;
            }
            let (_, list, processor) = self.ready.as_ref().unwrap();

            let desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                ..Default::default()
            };
            let mut input = None;
            self.device.CreateVideoProcessorInputView(&picture.texture, list, &desc, Some(&mut input))?;

            let mut raw = std::ptr::null_mut();
            target.GetResource(&ID3D11Texture2D::IID, &mut raw)?;
            let texture = ID3D11Texture2D::from_raw(raw);
            let mut about = D3D11_TEXTURE2D_DESC::default();
            texture.GetDesc(&mut about);
            let mut desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                ..Default::default()
            };
            if about.ArraySize > 1 {
                desc.ViewDimension = D3D11_VPOV_DIMENSION_TEXTURE2DARRAY;
                desc.Anonymous.Texture2DArray = D3D11_TEX2D_ARRAY_VPOV {
                    MipSlice: 0,
                    FirstArraySlice: target.GetSubresourceIndex()?,
                    ArraySize: 1,
                };
            }
            let mut output = None;
            self.device.CreateVideoProcessorOutputView(&texture, list, &desc, Some(&mut output))?;

            let mut stream = [D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: true.into(),
                pInputSurface: ManuallyDrop::new(input),
                ..Default::default()
            }];
            let done = self.context.VideoProcessorBlt(processor, output.as_ref(), 0, &stream);
            ManuallyDrop::drop(&mut stream[0].pInputSurface);
            done
        }
    }
}

/// True if this H.264 frame can be shown without the ones before it.
unsafe fn is_whole_picture(sample: &IMFSample) -> Result<bool> {
    unsafe {
        let buffer = sample.ConvertToContiguousBuffer()?;
        let (mut data, mut len) = (std::ptr::null_mut(), 0);
        buffer.Lock(&mut data, None, Some(&mut len))?;
        let whole = first_slice_is_whole(std::slice::from_raw_parts(data, len as usize));
        buffer.Unlock()?;
        Ok(whole)
    }
}

fn first_slice_is_whole(data: &[u8]) -> bool {
    let marked = data.starts_with(&[0, 0, 1]) || data.starts_with(&[0, 0, 0, 1]);
    let mut at = 0;
    while at + 4 < data.len() {
        // Parts either start with a 0 0 1 mark, or with their length in four bytes.
        let (start, next) = if marked {
            match data[at..].windows(3).position(|w| w == [0, 0, 1]) {
                Some(i) => (at + i + 3, at + i + 3),
                None => return false,
            }
        } else {
            (at + 4, at + 4 + u32::from_be_bytes(data[at..at + 4].try_into().unwrap()) as usize)
        };
        match data.get(start).map(|b| b & 31) {
            Some(5) => return true,
            Some(1..=4) | None => return false,
            _ => at = next, // settings and notes that come before the picture
        }
    }
    false
}

/// Prepares a crash-safe file for Windows' MP4 reader, which has a quirk: when the header of a piece lies
/// across a 256 KB mark near the end of the file, it stops there and the rest would be missing. Empty space
/// at the end keeps that from happening. A last piece that is only half there (after a crash) is cut off.
fn round_off(file: &Path) -> std::io::Result<()> {
    const EMPTY: u32 = 1 << 20;
    let mut f = std::fs::OpenOptions::new().read(true).write(true).open(file)?;
    let len = f.metadata()?.len();
    let (mut at, mut whole) = (0, 0);
    while at + 8 <= len {
        let mut head = [0u8; 8];
        f.seek(SeekFrom::Start(at))?;
        f.read_exact(&mut head)?;
        let size = u32::from_be_bytes(head[..4].try_into().unwrap()) as u64;
        if size < 8 || at + size > len {
            break;
        }
        at += size;
        // A "moof" is worth nothing without the "mdat" after it.
        if &head[4..] != b"moof" {
            whole = at;
        }
    }
    f.set_len(whole)?;
    f.seek(SeekFrom::Start(whole))?;
    f.write_all(&EMPTY.to_be_bytes())?;
    f.write_all(b"free")?;
    f.set_len(whole + EMPTY as u64)
}

/// Which part of a file to keep, in 100 ns steps from its first frame.
pub struct Cut {
    pub from: i64,
    pub to: i64,
    /// How much later the sound in the file really starts than the picture.
    pub sound_late: i64,
}

/// Copies a crash-safe recording into a normal MP4, which every player and editor likes.
/// Nothing is compressed again, so it is quick and loses no quality.
/// Returns how many pictures it copied.
pub fn tidy_up(from: &Path, to: &Path, cut: Option<Cut>) -> Result<i64> {
    round_off(from).map_err(|_| Error::from(E_FAIL))?;
    unsafe {
        let reader = MFCreateSourceReaderFromURL(&HSTRING::from(from), None)?;
        let a = attributes()?;
        a.SetUINT32(&MF_SINK_WRITER_DISABLE_THROTTLING, 1)?;
        a.SetGUID(&MF_TRANSCODE_CONTAINERTYPE, &MFTranscodeContainerType_MPEG4)?;
        let writer = MFCreateSinkWriterFromURL(&HSTRING::from(to), None, &a)?;

        let (mut streams, mut video) = (Vec::new(), None);
        while let Ok(kind) = reader.GetNativeMediaType(streams.len() as u32, 0) {
            let index = writer.AddStream(&kind)?;
            writer.SetInputMediaType(index, &kind, None)?;
            reader.SetStreamSelection(streams.len() as u32, true)?;
            if kind.GetGUID(&MF_MT_MAJOR_TYPE)? == MFMediaType_Video {
                video = Some(streams.len() as u32);
            }
            streams.push(index);
        }
        if streams.is_empty() {
            return Err(MF_E_INVALIDMEDIATYPE.into());
        }
        writer.BeginWriting()?;

        let cut = cut.unwrap_or(Cut { from: 0, to: i64::MAX, sound_late: 0 });
        // A video has to start at a whole picture. So hold samples back until it is clear which whole
        // picture is the last one before the cut, and that one becomes time 0.
        let mut held: Vec<(u32, i64, IMFSample)> = Vec::new();
        let (mut whole_at, mut zero) = (None, None);
        let (mut left, mut wrote) = (streams.len(), 0i64);
        let mut sound_zero = None;
        let mut put = |stream: u32, time: i64, mut zero: i64, sample: &IMFSample| -> Result<i64> {
            if video != Some(stream) {
                // Sound comes in packets of 21 ms. Start with the one nearest to the first picture, because
                // some players can't handle sound that starts a little later.
                if sound_zero.is_none() && time >= zero - 106_667 {
                    sound_zero = Some(time);
                }
                zero = sound_zero.unwrap_or(i64::MAX);
            }
            if time < zero || time >= cut.to {
                return Ok(0);
            }
            sample.SetSampleTime(time - zero)?;
            // Left over from the file it was cut from, and wrong after moving it.
            let _ = sample.DeleteItem(&MFSampleExtension_DecodeTimestamp);
            writer.WriteSample(streams[stream as usize], sample)?;
            Ok((video == Some(stream)) as i64)
        };
        while left > 0 {
            let (mut stream, mut flags, mut sample) = (0, 0, None);
            let read = reader.ReadSample(
                MF_SOURCE_READER_ANY_STREAM.0 as u32,
                0,
                Some(&mut stream),
                Some(&mut flags),
                None,
                Some(&mut sample),
            );
            // A recording cut off by a crash can end in half a piece. Keep everything before it.
            if read.is_err() || flags & MF_SOURCE_READERF_ERROR.0 as u32 != 0 {
                break;
            }
            if let Some(sample) = sample {
                let mut time = sample.GetSampleTime()?;
                if video == Some(stream) {
                    // Windows wrongly calls one early frame a jump point, so look for ourselves.
                    let whole = is_whole_picture(&sample)?;
                    sample.SetUINT32(&MFSampleExtension_CleanPoint, whole as u32)?;
                    if zero.is_none() {
                        if whole && (whole_at.is_none() || time <= cut.from) {
                            whole_at = Some(time);
                            held.retain(|(s, t, _)| Some(*s) != video && *t >= time);
                        }
                        if whole_at.is_some() && time >= cut.from {
                            zero = whole_at;
                        }
                    }
                } else {
                    time += cut.sound_late;
                }
                match zero {
                    None => held.push((stream, time, sample)),
                    Some(zero) => {
                        for (stream, time, sample) in held.drain(..) {
                            wrote += put(stream, time, zero, &sample)?;
                        }
                        wrote += put(stream, time, zero, &sample)?;
                    }
                }
            }
            if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                left -= 1;
            }
        }
        if let (None, Some(zero)) = (zero, whole_at) {
            for (stream, time, sample) in held.drain(..) {
                wrote += put(stream, time, zero, &sample)?;
            }
        }
        if wrote == 0 {
            return Err(MF_E_INVALIDMEDIATYPE.into());
        }
        writer.Finalize()?;
        Ok(wrote)
    }
}
