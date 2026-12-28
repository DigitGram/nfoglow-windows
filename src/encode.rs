// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 DigitGram
//! Writes an MP4 with H.264 and AAC, by the encoders that Windows brings along (Media Foundation).
#[cfg(windows)]
pub use windows_encoder::Encoder;

#[cfg(windows)]
mod windows_encoder {
    use crate::clip::FPS;
    use crate::i18n::{own, NO_ENCODER};
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use windows::core::{s, w, Interface, Result, GUID, HRESULT, PCSTR, PCWSTR};
    use windows::Win32::Foundation::E_NOTIMPL;
    use windows::Win32::Media::MediaFoundation::*;
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};

    const SECOND: i64 = 10_000_000; // the clock of Media Foundation: 100 ns
    const QUALITY: u32 = 80; // 0 to 100
    const BITS: u32 = 10_000_000; // a second, for an encoder that does not know QUALITY

    type Create = unsafe extern "system" fn(*mut *mut c_void) -> HRESULT;

    /// The functions of Media Foundation, looked up when a video is made: Windows N comes without it, and a program that
    /// is linked to it would not even start there.
    struct Api {
        startup: unsafe extern "system" fn(u32, u32) -> HRESULT,
        shutdown: unsafe extern "system" fn() -> HRESULT,
        media_type: Create,
        attributes: unsafe extern "system" fn(*mut *mut c_void, u32) -> HRESULT,
        sample: Create,
        buffer: unsafe extern "system" fn(u32, *mut *mut c_void) -> HRESULT,
        writer: unsafe extern "system" fn(PCWSTR, *mut c_void, *mut c_void, *mut *mut c_void) -> HRESULT,
    }

    /// SAFETY: F is the type of the function `name`.
    unsafe fn function<F: Copy>(dll: PCWSTR, name: PCSTR) -> std::result::Result<F, String> {
        let missing = || own(NO_ENCODER).to_string();
        let library = LoadLibraryExW(dll, None, LOAD_LIBRARY_SEARCH_SYSTEM32).map_err(|_| missing())?;
        let found = GetProcAddress(library, name).ok_or_else(missing)?;
        assert_eq!(size_of::<F>(), size_of_val(&found));
        Ok(std::mem::transmute_copy(&found))
    }

    impl Api {
        fn load() -> std::result::Result<Self, String> {
            let (plat, readwrite) = (w!("mfplat.dll"), w!("mfreadwrite.dll"));
            // SAFETY: the types are those of the documentation
            unsafe {
                Ok(Api {
                    startup: function(plat, s!("MFStartup"))?,
                    shutdown: function(plat, s!("MFShutdown"))?,
                    media_type: function(plat, s!("MFCreateMediaType"))?,
                    attributes: function(plat, s!("MFCreateAttributes"))?,
                    sample: function(plat, s!("MFCreateSample"))?,
                    buffer: function(plat, s!("MFCreateMemoryBuffer"))?,
                    writer: function(readwrite, s!("MFCreateSinkWriterFromURL"))?,
                })
            }
        }
    }

    /// Without the Media Feature Pack, Windows N may have the functions, but they only answer E_NOTIMPL.
    fn say(error: windows::core::Error) -> String {
        if [MF_E_TOPO_CODEC_NOT_FOUND, E_NOTIMPL].contains(&error.code()) { own(NO_ENCODER).into() } else { error.to_string() }
    }

    /// The object that a function of Media Foundation hands out.
    fn made<T: Interface>(create: impl FnOnce(*mut *mut c_void) -> HRESULT) -> Result<T> {
        let mut object = std::ptr::null_mut();
        create(&mut object).ok()?;
        // SAFETY: the call went well, so this is an object of the type its function makes, and it is ours
        Ok(unsafe { T::from_raw(object) })
    }

    /// Media Foundation in this thread, until it is dropped.
    struct Session(Api);

    impl Session {
        fn start() -> std::result::Result<Self, String> {
            let api = Api::load()?;
            // SAFETY: paired with the calls in drop, or here when the second one fails
            unsafe {
                CoInitializeEx(None, COINIT_MULTITHREADED).ok().map_err(say)?;
                if let Err(e) = (api.startup)(MF_VERSION, MFSTARTUP_FULL).ok() {
                    let text = say(e);
                    CoUninitialize();
                    return Err(text);
                }
                Ok(Session(api))
            }
        }

        fn media_type(&self, guids: &[(GUID, GUID)], numbers: &[(GUID, u32)], pairs: &[(GUID, u32, u32)]) -> Result<IMFMediaType> {
            // SAFETY: plain calls of a living object
            unsafe {
                let kind: IMFMediaType = made(|p| (self.0.media_type)(p))?;
                for (key, value) in guids {
                    kind.SetGUID(key, value)?;
                }
                for (key, value) in numbers {
                    kind.SetUINT32(key, *value)?;
                }
                for (key, high, low) in pairs {
                    kind.SetUINT64(key, (*high as u64) << 32 | *low as u64)?;
                }
                Ok(kind)
            }
        }
    }

    impl Drop for Session {
        fn drop(&mut self) {
            // SAFETY: the objects are gone: the session is dropped last
            unsafe {
                let _ = (self.0.shutdown)();
                CoUninitialize();
            }
        }
    }

    pub struct Encoder {
        writer: IMFSinkWriter,
        video: u32,
        audio: Option<(u32, i64)>, // its stream, the samples a second
        pictures: i64,
        heard: i64, // pairs of samples so far
        session: Session, // the last field: dropped after the writer
    }

    impl Encoder {
        /// rate: of the sound, two channels; None: a silent video.
        pub fn new(path: &Path, size: [u32; 2], rate: Option<u32>) -> std::result::Result<Self, String> {
            let session = Session::start()?;
            let (writer, video, audio) = Self::open(&session, path, size, rate).map_err(say)?;
            Ok(Encoder { writer, video, audio, pictures: 0, heard: 0, session })
        }

        /// The writer, its stream for the pictures, and that for the sound with the samples a second.
        fn open(session: &Session, path: &Path, [w, h]: [u32; 2], rate: Option<u32>) -> Result<(IMFSinkWriter, u32, Option<(u32, i64)>)> {
            let name: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
            // SAFETY: name ends in 0 and lives on; no byte stream and no attributes
            let writer: IMFSinkWriter = made(|p| unsafe { (session.0.writer)(PCWSTR(name.as_ptr()), std::ptr::null_mut(), std::ptr::null_mut(), p) })?;
            let picture = |kind: GUID, more: &[(GUID, u32)]| {
                let numbers = [&[(MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32), (MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32),
                    (MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32), (MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32),
                    (MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)], more].concat();
                session.media_type(&[(MF_MT_MAJOR_TYPE, MFMediaType_Video), (MF_MT_SUBTYPE, kind)], &numbers,
                    &[(MF_MT_FRAME_SIZE, w, h), (MF_MT_FRAME_RATE, FPS, 1), (MF_MT_PIXEL_ASPECT_RATIO, 1, 1)])
            };
            let sound = |kind: GUID, rate: u32, more: &[(GUID, u32)]| {
                let numbers = [&[(MF_MT_AUDIO_NUM_CHANNELS, 2), (MF_MT_AUDIO_BITS_PER_SAMPLE, 16), (MF_MT_AUDIO_SAMPLES_PER_SECOND, rate)], more].concat();
                session.media_type(&[(MF_MT_MAJOR_TYPE, MFMediaType_Audio), (MF_MT_SUBTYPE, kind)], &numbers, &[])
            };
            // SAFETY: plain calls of living objects
            unsafe {
                let video = writer.AddStream(&picture(MFVideoFormat_H264, &[(MF_MT_AVG_BITRATE, BITS), (MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32)])?)?;
                let raw = picture(MFVideoFormat_NV12, &[(MF_MT_DEFAULT_STRIDE, w)])?;
                let wish: IMFAttributes = made(|p| (session.0.attributes)(p, 2))?;
                wish.SetUINT32(&CODECAPI_AVEncCommonRateControlMode, eAVEncCommonRateControlMode_Quality.0 as u32)?;
                wish.SetUINT32(&CODECAPI_AVEncCommonQuality, QUALITY)?;
                writer.SetInputMediaType(video, &raw, &wish).or_else(|_| writer.SetInputMediaType(video, &raw, None))?;
                let audio = rate.map(|rate| {
                    let stream = writer.AddStream(&sound(MFAudioFormat_AAC, rate, &[(MF_MT_AUDIO_AVG_BYTES_PER_SECOND, 20_000)])?)?; // 160 kbit/s
                    let raw = sound(MFAudioFormat_PCM, rate, &[(MF_MT_AUDIO_BLOCK_ALIGNMENT, 4), (MF_MT_AUDIO_AVG_BYTES_PER_SECOND, rate * 4), (MF_MT_ALL_SAMPLES_INDEPENDENT, 1)])?;
                    writer.SetInputMediaType(stream, &raw, None)?;
                    Result::Ok((stream, rate as i64))
                }).transpose()?;
                writer.BeginWriting()?;
                Ok((writer, video, audio))
            }
        }

        /// The next picture, as NV12.
        pub fn picture(&mut self, nv12: &[u8]) -> std::result::Result<(), String> {
            let at = |i: i64| i * SECOND / FPS as i64;
            let i = self.pictures;
            self.pictures += 1;
            self.write(self.video, nv12, at(i), at(i + 1)).map_err(say)
        }

        /// The sound that goes on from the last call, left and right in turn.
        pub fn sound(&mut self, samples: &[i16]) -> std::result::Result<(), String> {
            let Some((stream, rate)) = self.audio else { return Ok(()) };
            let (from, to) = (self.heard, self.heard + samples.len() as i64 / 2);
            self.heard = to;
            let bytes: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
            self.write(stream, &bytes, from * SECOND / rate, to * SECOND / rate).map_err(say)
        }

        fn write(&self, stream: u32, data: &[u8], from: i64, to: i64) -> Result<()> {
            // SAFETY: the buffer has room for data, and nobody else has it while it is locked
            unsafe {
                let buffer: IMFMediaBuffer = made(|p| (self.session.0.buffer)(data.len() as u32, p))?;
                let mut room = std::ptr::null_mut();
                buffer.Lock(&mut room, None, None)?;
                std::ptr::copy_nonoverlapping(data.as_ptr(), room, data.len());
                buffer.Unlock()?;
                buffer.SetCurrentLength(data.len() as u32)?;
                let sample: IMFSample = made(|p| (self.session.0.sample)(p))?;
                sample.AddBuffer(&buffer)?;
                sample.SetSampleTime(from)?;
                sample.SetSampleDuration(to - from)?;
                self.writer.WriteSample(stream, &sample)
            }
        }

        pub fn finish(self) -> std::result::Result<(), String> {
            // SAFETY: a plain call of a living object
            unsafe { self.writer.Finalize() }.map_err(say)
        }
    }

    #[test]
    fn missing_encoders_are_explained() {
        for (code, explained) in [(E_NOTIMPL, true), (MF_E_TOPO_CODEC_NOT_FOUND, true), (MF_E_INVALIDMEDIATYPE, false)] {
            assert_eq!(say(code.into()).contains("Media Feature Pack"), explained, "{code:?}");
        }
    }
}

/// Developing on Linux: ffmpeg stands in.
#[cfg(not(windows))]
pub struct Encoder {
    video: std::process::Child,
    sound: Option<(std::fs::File, u32)>, // raw samples beside the video, and how many a second
    path: std::path::PathBuf,
}

#[cfg(not(windows))]
impl Encoder {
    pub fn new(path: &std::path::Path, size: [u32; 2], rate: Option<u32>) -> Result<Self, String> {
        let input = format!("-f rawvideo -pix_fmt nv12 -s {}x{} -r {} -i - -c:v libx264 -preset veryfast -crf 19", size[0], size[1], crate::clip::FPS);
        let video = Self::ffmpeg(&input, &path.with_extension("h264.mp4")).stdin(std::process::Stdio::piped()).spawn().map_err(|_| crate::i18n::own(crate::i18n::NO_ENCODER))?;
        let sound = rate.map(|rate| std::fs::File::create(path.with_extension("pcm")).map(|f| (f, rate))).transpose().map_err(|e| e.to_string())?;
        Ok(Encoder { video, sound, path: path.to_path_buf() })
    }

    fn ffmpeg(args: &str, out: &std::path::Path) -> std::process::Command {
        let mut command = std::process::Command::new("ffmpeg");
        command.args("-v error -y".split(' ')).args(args.split(' ')).arg(out);
        command
    }

    pub fn picture(&mut self, nv12: &[u8]) -> Result<(), String> {
        std::io::Write::write_all(self.video.stdin.as_mut().unwrap(), nv12).map_err(|e| e.to_string())
    }

    pub fn sound(&mut self, samples: &[i16]) -> Result<(), String> {
        let Some((file, _)) = &mut self.sound else { return Ok(()) };
        std::io::Write::write_all(file, &samples.iter().flat_map(|s| s.to_le_bytes()).collect::<Vec<u8>>()).map_err(|e| e.to_string())
    }

    pub fn finish(mut self) -> Result<(), String> {
        drop(self.video.stdin.take());
        self.video.wait().map_err(|e| e.to_string())?;
        let (silent, pcm) = (self.path.with_extension("h264.mp4"), self.path.with_extension("pcm"));
        if let Some((_, rate)) = self.sound {
            let args = format!("-i {} -f s16le -ar {rate} -ac 2 -i {} -c:v copy -c:a aac", silent.display(), pcm.display());
            Self::ffmpeg(&args, &self.path).status().map_err(|e| e.to_string())?;
        } else {
            std::fs::copy(&silent, &self.path).map_err(|e| e.to_string())?;
        }
        Ok(())
    }
}

#[cfg(not(windows))]
impl Drop for Encoder {
    fn drop(&mut self) {
        let _ = (self.video.kill(), self.video.wait());
        for ending in ["h264.mp4", "pcm"] {
            let _ = std::fs::remove_file(self.path.with_extension(ending));
        }
    }
}
