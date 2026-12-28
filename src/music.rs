// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 DigitGram
//! Background music: the built-in chiptunes by Stennish (CC BY 4.0, see assets/music/README.md), or the tracks of a
//! folder (OGG, MP3, FLAC, WAV, and the tracker modules MOD, XM, S3M, IT through xmrsplayer). Ported from music.py of
//! NfoGlow for Linux.
use rodio::Source;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// What the player plays from a folder. Linux also knows .mptm and .opus (libopenmpt, GStreamer); rodio and
/// xmrsplayer do not.
pub const AUDIO: [&str; 10] = [".mod", ".xm", ".s3m", ".it", ".ogg", ".oga", ".mp3", ".flac", ".wav", ".m4a"];
const TRACKERS: [&str; 4] = [".mod", ".xm", ".s3m", ".it"];
const TRACKER_RATE: u32 = 48_000;
const TRACKER_PIECE: usize = 4096; // samples (both channels) rendered ahead at a time
// built-in tracks: intro 0-8 s, loop 8-48 s; the loop plays twice per track
pub const INTRO: f32 = 8.;
pub const LOOP_END: f32 = 48.;
const LOOPS: usize = 2;
// seconds: start of the music, end of each track, switching it off
pub const FADE_IN: f32 = 3.;
const FADE_END: f32 = 3.;
pub const FADE_OFF: f32 = 1.5;

/// A tracker module played by xmrsplayer, as a source for the player. The player borrows the module, so both live in a
/// thread of their own that renders a few pieces ahead; dropping the source ends the thread.
struct Tracker {
    pieces: std::sync::mpsc::Receiver<Vec<f32>>,
    piece: Vec<f32>,
    at: usize,
    length: f32, // seconds
}

impl Tracker {
    /// The module in bytes; suffix (".xm" ...) says which format, since a MOD has no sign that it is one.
    fn new(bytes: &[u8], suffix: &str) -> Result<Self, String> {
        use xmrs::prelude::Module;
        let module = match suffix {
            ".xm" => Module::load_xm(bytes),
            ".s3m" => Module::load_s3m(bytes),
            ".it" => Module::load_it(bytes),
            _ => Module::load_mod(bytes),
        }
        .map_err(|e| format!("{e:?}"))?;
        let length = xmrsplayer::prelude::XmrsPlayer::new(&module, TRACKER_RATE, 0).duration_seconds() as f32;
        if !(length > 0.5) {
            return Err("no music in it".into()); // nothing to play, or something that only looked like a module
        }
        let (send, pieces) = std::sync::mpsc::sync_channel(8);
        std::thread::spawn(move || {
            let mut player = xmrsplayer::prelude::XmrsPlayer::new(&module, TRACKER_RATE, 0);
            player.set_max_loop_count(1); // once through; a song that jumps back for ever ends at its loop
            // never longer than it says it is (and a few seconds of the last notes ringing out)
            let mut left = ((length + 5.) * TRACKER_RATE as f32 * 2.) as usize;
            while left > 0 {
                let piece: Vec<f32> = player.by_ref().take(TRACKER_PIECE.min(left)).map(|v| v as f32 / 32768.).collect();
                left = if piece.len() < TRACKER_PIECE { 0 } else { left - piece.len() };
                if piece.is_empty() || send.send(piece).is_err() {
                    break; // the end, or nobody listens any more
                }
            }
        });
        Ok(Tracker { pieces, piece: Vec::new(), at: 0, length })
    }
}

impl Iterator for Tracker {
    type Item = rodio::Sample;
    fn next(&mut self) -> Option<Self::Item> {
        if self.at >= self.piece.len() {
            self.piece = self.pieces.recv().ok()?;
            self.at = 0;
        }
        self.at += 1;
        self.piece.get(self.at - 1).copied()
    }
}

impl Source for Tracker {
    fn current_span_len(&self) -> Option<usize> {
        None
    }
    fn channels(&self) -> rodio::ChannelCount {
        rodio::ChannelCount::new(2).unwrap()
    }
    fn sample_rate(&self) -> rodio::SampleRate {
        rodio::SampleRate::new(TRACKER_RATE).unwrap()
    }
    fn total_duration(&self) -> Option<Duration> {
        Some(Duration::from_secs_f32(self.length))
    }
}

/// A piece of music: a built-in one by its number, or a file.
#[derive(Clone, Debug, PartialEq)]
pub enum Song {
    Builtin(usize),
    File(PathBuf),
}

impl Song {
    pub fn open(&self) -> Result<Box<dyn Source + Send>, String> {
        let path = match self {
            Song::Builtin(i) => return Ok(Box::new(rodio::Decoder::try_from(std::io::Cursor::new(BUILTIN[*i])).map_err(|e| e.to_string())?)),
            Song::File(path) => path,
        };
        if let Some(suffix) = TRACKERS.iter().find(|s| path.to_string_lossy().to_lowercase().ends_with(*s)) {
            return Ok(Box::new(Tracker::new(&std::fs::read(path).map_err(|e| e.to_string())?, suffix)?));
        }
        let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
        Ok(Box::new(rodio::Decoder::try_from(file).map_err(|e| e.to_string())?))
    }

    pub fn name(&self) -> String {
        match self {
            Song::Builtin(_) => "Stennish".into(),
            Song::File(path) => path.file_name().unwrap_or_default().to_string_lossy().into_owned(),
        }
    }
}

/// The tracks of a folder, or the built-in ones when it has none.
pub fn songs(folder: &str) -> Vec<Song> {
    let files = if folder.is_empty() { Vec::new() } else { tracks(Path::new(folder)) };
    if files.is_empty() { (0..BUILTIN.len()).map(Song::Builtin).collect() } else { files.into_iter().map(Song::File).collect() }
}

pub fn shuffle<T>(list: &mut [T], seed: &mut u64) {
    for i in (1..list.len()).rev() {
        *seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        list.swap(i, (*seed >> 33) as usize % (i + 1));
    }
}

/// A seed from the clock of the computer.
pub fn seed() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(1, |d| d.as_nanos() as u64)
}

/// The audio files of a folder, sorted by name.
pub fn tracks(folder: &Path) -> Vec<PathBuf> {
    let low = |p: &PathBuf| p.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
    let mut files: Vec<PathBuf> = std::fs::read_dir(folder).into_iter().flatten().flatten().map(|e| e.path()).collect();
    files.retain(|p| AUDIO.iter().any(|s| low(p).ends_with(s)));
    files.sort_by_key(low);
    files
}

/// A built-in track as it is played: its intro once and then its loop, twice, without a gap. samples: all channels
/// interleaved, per_second of them a second.
pub fn looped<T: Copy>(samples: &[T], per_second: usize) -> Vec<T> {
    let at = |seconds: f32| ((seconds * per_second as f32) as usize).min(samples.len());
    let mut out = samples[..at(LOOP_END)].to_vec();
    for _ in 1..LOOPS {
        out.extend_from_slice(&samples[at(INTRO)..at(LOOP_END)]);
    }
    out
}

/// How loud the player is set for a volume 0..1: fading in (0..1), towards the end of a track (seconds left, when
/// tracks end softly) and while switching off (1..0). Squared sounds more even.
pub fn gain(volume: f32, fade_in: f32, left: Option<f32>, off: Option<f32>) -> f32 {
    (volume * fade_in * left.map_or(1., |l| (l / FADE_END).clamp(0., 1.)) * off.unwrap_or(1.)).powi(2)
}

/// The loudness of a window of samples in dB (0 = full scale), never under -60.
pub fn loudness(window: &[f32]) -> f32 {
    let mean = window.iter().map(|s| s * s).sum::<f32>() / window.len().max(1) as f32;
    (10. * mean.log10()).max(-60.)
}

/// Turns the loudness of 25 ms windows (dB, in the order they are heard) into a pulse 0..1 that jumps on a beat and
/// fades out until the next one.
///
/// The loudness itself hardly moves in dense music: a chiptune stays within a few dB, so a glow that follows it only
/// flickers around the middle. A beat is a window that is clearly louder than the moment before it, so the pulse
/// follows that rise, measured against the strongest rises of the last second: loud and quiet tracks pulse alike,
/// small rises (hi-hats, the notes of a melody) stay under the threshold, a long tone flashes once and then rests.
pub struct Beat {
    avg: f32,
    reference: f32,
    pub value: f32,
}

impl Beat {
    pub const STEP: f32 = 0.025; // seconds per window
    const THRESHOLD: f32 = 0.5; // a rise must be at least half the recent strongest one to count
    const RELEASE: f32 = 0.18; // seconds for the pulse to fall to a third

    pub fn new() -> Self {
        Beat { avg: -60., reference: 3., value: 0. }
    }

    pub fn feed(&mut self, db: f32) -> f32 {
        let db = db.max(-60.);
        let heard = db.max(self.avg - 12.); // a moment of silence between two notes is no beat when the next one comes
        let rise = (heard - self.avg).max(0.);
        self.avg += (heard - self.avg) * (Self::STEP / 0.3); // the loudness of about the last 0.3 s
        self.reference = rise.max(3.).max(self.reference * (-Self::STEP).exp()); // the strongest rise of about the last second
        let loud = ((db + 30.) / 20.).clamp(0., 1.); // a soft beat pulses a little less
        let hit = ((rise / self.reference - Self::THRESHOLD) / ((1. - Self::THRESHOLD) * 0.85)).clamp(0., 1.) * (0.5 + 0.5 * loud);
        self.value = hit.max(self.value * (-Self::STEP / Self::RELEASE).exp());
        self.value
    }
}

/// A source that also tells how loud each 25 ms window of it is (in dB), for the beat.
struct Meter<S> {
    inner: S,
    window: Vec<f32>,
    levels: Arc<Mutex<VecDeque<f32>>>,
}

impl<S: Source> Iterator for Meter<S> {
    type Item = rodio::Sample;
    fn next(&mut self) -> Option<Self::Item> {
        let sample = self.inner.next()?;
        self.window.push(sample);
        if self.window.len() as f32 >= self.inner.sample_rate().get() as f32 * self.inner.channels().get() as f32 * Beat::STEP {
            let mut levels = self.levels.lock().unwrap();
            levels.push_back(loudness(&self.window));
            let old = levels.len().saturating_sub(200); // nobody listens: keep the last five seconds
            levels.drain(..old);
            self.window.clear();
        }
        Some(sample)
    }
}

impl<S: Source> Source for Meter<S> {
    fn current_span_len(&self) -> Option<usize> {
        self.inner.current_span_len()
    }
    fn channels(&self) -> rodio::ChannelCount {
        self.inner.channels()
    }
    fn sample_rate(&self) -> rodio::SampleRate {
        self.inner.sample_rate()
    }
    fn total_duration(&self) -> Option<Duration> {
        self.inner.total_duration()
    }
}

const BUILTIN_NAMES: [&str; 9] = [
    "stennish-2020-06-10-906pm.ogg",
    "stennish-2020-12-03-1146am.ogg",
    "stennish-2020-12-04-247am.ogg",
    "stennish-2020-12-05-1136am.ogg",
    "stennish-2020-12-05-518am.ogg",
    "stennish-2020-12-06-207pm.ogg",
    "stennish-2020-12-06-256am.ogg",
    "stennish-2020-12-08-105pm.ogg",
    "stennish-2021-06-18-135am.ogg",
];

const BUILTIN: [&[u8]; 9] = [
    include_bytes!("../assets/music/stennish-2020-06-10-906pm.ogg"),
    include_bytes!("../assets/music/stennish-2020-12-03-1146am.ogg"),
    include_bytes!("../assets/music/stennish-2020-12-04-247am.ogg"),
    include_bytes!("../assets/music/stennish-2020-12-05-1136am.ogg"),
    include_bytes!("../assets/music/stennish-2020-12-05-518am.ogg"),
    include_bytes!("../assets/music/stennish-2020-12-06-207pm.ogg"),
    include_bytes!("../assets/music/stennish-2020-12-06-256am.ogg"),
    include_bytes!("../assets/music/stennish-2020-12-08-105pm.ogg"),
    include_bytes!("../assets/music/stennish-2021-06-18-135am.ogg"),
];

/// The pulse of a built-in track, from its measured beat grid (tools/analyze_beats.py of NfoGlow for Linux).
///
/// The built-in tracks run at 120 bpm and are so dense that loudness hardly shows the beat. So the pulse does not
/// listen: it follows the grid of eighth notes of the track. A beat (every second eighth) flashes fully, the eighth in
/// between a little, each by the accent measured for that position of the bar; then it fades until the next.
pub struct Grid {
    phase: f32,
    accents: Vec<f32>,
}

impl Grid {
    const STEP: f32 = 0.25; // seconds per eighth note
    const RELEASE: f32 = 0.18; // seconds for the pulse to fall to a third
    const OFF: f32 = 0.35; // strength of the eighth between two beats

    /// The pulse 0..1 at t seconds in the file.
    pub fn at(&self, t: f32) -> f32 {
        let u = (t - self.phase) / Self::STEP;
        let k = u.floor();
        let accent = self.accents[(k as i64).rem_euclid(self.accents.len() as i64) as usize];
        (if k as i64 % 2 == 0 { 1. } else { Self::OFF }) * (0.5 + 0.5 * accent) * (-(u - k) * Self::STEP / Self::RELEASE).exp()
    }
}

/// The grids of the built-in tracks, in the order of BUILTIN (empty when the data does not read).
pub fn grids() -> Vec<Grid> {
    let read = || -> Option<Vec<Grid>> {
        let json: serde_json::Value = serde_json::from_str(include_str!("../assets/music/beats.json")).ok()?;
        BUILTIN_NAMES.iter().map(|name| {
            let track = &json["tracks"][name];
            Some(Grid { phase: track["phase"].as_f64()? as f32, accents: track["accents"].as_array()?.iter().filter_map(|a| a.as_f64().map(|a| a as f32)).collect::<Vec<_>>() })
                .filter(|g| !g.accents.is_empty())
        }).collect()
    };
    read().unwrap_or_default()
}

/// Where in the file the built-in track sounds when the player is p seconds into it: the intro once, then the loop
/// (8..48 s) again and again.
fn file_time(p: f32) -> f32 {
    if p < LOOP_END { p } else { INTRO + (p - LOOP_END) % (LOOP_END - INTRO) }
}

/// One player for the whole app. tick() keeps it going: the next track, the fades. level(): the beat of what is
/// heard, 0..1, for the pulsing glow.
pub struct Player {
    _device: Option<rodio::MixerDeviceSink>, // the sound stops when it is dropped
    out: rodio::Player,
    queue: Vec<Song>,
    order: Vec<usize>,
    current: Option<usize>,
    length: Option<f32>, // seconds of the track that plays
    pub playing: bool,
    shuffle: bool,
    fade: bool,
    fade_in: f32,
    off: Option<f32>,
    volume: f32,
    errors: usize,            // tracks in a row that failed or were over at once
    started: Option<Instant>, // when the current track was loaded
    seed: u64,
    levels: Arc<Mutex<VecDeque<f32>>>,
    beat: Beat,
    grids: Vec<Grid>, // the beat grids of the built-in tracks
}

impl Player {
    /// The player on the default sound device; an error when the computer has none.
    pub fn new() -> Result<Self, String> {
        let mut device = rodio::DeviceSinkBuilder::open_default_sink().map_err(|e| e.to_string())?;
        device.log_on_drop(false);
        let out = rodio::Player::connect_new(device.mixer());
        Ok(Self::with(out, Some(device)))
    }

    fn with(out: rodio::Player, device: Option<rodio::MixerDeviceSink>) -> Self {
        Player { _device: device, out, queue: Vec::new(), order: Vec::new(), current: None, length: None, playing: false, shuffle: true,
            fade: true, fade_in: 1., off: None, volume: 0.6, errors: 0, started: None, seed: seed(), levels: Arc::default(), beat: Beat::new(), grids: grids() }
    }

    /// What plays now.
    pub fn song(&self) -> Option<&Song> {
        self.queue.get(self.current?).filter(|_| self.playing)
    }

    /// Play the tracks of a folder, or the built-in ones when it has none. fade: start quietly (nothing blares
    /// out of the speakers) and let every track end softly.
    pub fn play(&mut self, folder: &str, shuffle: bool, volume: f32, fade: bool) {
        self.stop(false);
        self.queue = songs(folder);
        (self.playing, self.shuffle, self.volume, self.fade, self.errors) = (true, shuffle, volume, fade, 0);
        self.fade_in = if fade { 0. } else { 1. };
        self.order.clear();
    }

    /// The next track into the player. Returns its (number, of how many, name: None for a built-in one) when it is
    /// another one than before.
    fn next(&mut self) -> Option<(usize, usize, Option<String>)> {
        if self.order.is_empty() {
            self.order = (0..self.queue.len()).collect();
            if self.shuffle {
                shuffle(&mut self.order, &mut self.seed);
            }
            self.order.reverse(); // taken from the end
        }
        let track = self.order.pop()?;
        let levels = self.levels.clone();
        let Ok(source) = self.queue[track].open() else {
            self.errors += 1; // e.g. a file that is no music: skip it
            return None;
        };
        self.length = source.total_duration().map(|d| d.as_secs_f32());
        if let Song::Builtin(_) = self.queue[track] {
            // the intro once and then the loop, as one piece: no gap
            let (channels, rate) = (source.channels(), source.sample_rate());
            let per_second = rate.get() as usize * channels.get() as usize;
            let played = looped(&source.collect::<Vec<f32>>(), per_second);
            self.length = Some(played.len() as f32 / per_second as f32);
            self.out.append(Meter { inner: rodio::buffer::SamplesBuffer::new(channels, rate, played), window: Vec::new(), levels });
        } else {
            self.out.append(Meter { inner: source, window: Vec::new(), levels });
        }
        self.started = Some(Instant::now());
        let name = if let Song::File(p) = &self.queue[track] { Some(p.file_stem().unwrap_or_default().to_string_lossy().replace('_', " ")) } else { None };
        (self.current.replace(track) != Some(track)).then_some((track + 1, self.queue.len(), name)) // one track on repeat is announced once
    }

    /// Call it often (dt: the seconds since the last call): the fades, and the next track when one has ended.
    /// Returns a track that starts now, to announce it (see next).
    pub fn tick(&mut self, dt: f32) -> Option<(usize, usize, Option<String>)> {
        if !self.playing {
            return None;
        }
        self.fade_in = (self.fade_in + dt / FADE_IN).min(1.);
        if let Some(off) = self.off.as_mut() {
            *off -= dt / FADE_OFF;
            if *off <= 0. {
                self.stop(false);
                return None;
            }
        }
        let mut started = None;
        if self.out.empty() {
            if let Some(since) = self.started.take() {
                self.errors = if since.elapsed().as_secs_f32() > 0.5 { 0 } else { self.errors + 1 };
            }
            // two rounds: shuffled, the one good track may come first in one round and last in the next
            if self.errors >= 2 * self.queue.len() {
                self.stop(false); // a row of tracks that failed or were over at once (empty files): nothing plays
                return None;
            }
            started = self.next();
        }
        let left = self.length.filter(|_| self.fade).map(|length| length - self.out.get_pos().as_secs_f32());
        self.out.set_volume(gain(self.volume, self.fade_in, left, self.off));
        started
    }

    pub fn set_volume(&mut self, volume: f32) {
        self.volume = volume;
    }

    /// The beat of what is heard now, or None when no music plays (the pulse then breathes on its own).
    pub fn level(&mut self) -> Option<f32> {
        for db in self.levels.lock().unwrap().drain(..) {
            self.beat.feed(db);
        }
        // a built-in track follows its measured beat grid; music of your own the loudness
        if let Some(grid) = self.song().and_then(|s| if let Song::Builtin(i) = s { self.grids.get(*i) } else { None }) {
            return Some(grid.at(file_time(self.out.get_pos().as_secs_f32())));
        }
        self.playing.then_some(self.beat.value)
    }

    /// Stop at once, or with fade over a second and a half.
    pub fn stop(&mut self, fade: bool) {
        if fade && self.playing {
            self.off.get_or_insert(1.);
            return;
        }
        (self.playing, self.current, self.off, self.length, self.started) = (false, None, None, None, None);
        self.out.skip_one(); // never more than one track is in it. Not clear(): that waits for the sound card
        self.levels.lock().unwrap().clear();
        self.beat = Beat::new();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn built_in_music_loops_without_a_gap() {
        let track: Vec<u32> = (0..60 * 4).collect(); // 60 s, 4 samples a second
        let played = looped(&track, 4);
        assert_eq!(played.len(), (48 + 40) * 4); // intro and loop, then the loop again
        assert_eq!((played[48 * 4 - 1], played[48 * 4], *played.last().unwrap()), (48 * 4 - 1, 8 * 4, 48 * 4 - 1));
        assert_eq!(looped(&track[..20], 4), [&track[..20], &[][..]].concat()); // a track shorter than its intro: once
    }

    #[test]
    fn music_fades() {
        assert_eq!((gain(1., 1., None, None), gain(0.5, 1., None, None), gain(1., 0., None, None)), (1., 0.25, 0.));
        assert!(gain(1., 0.5, None, None) < gain(1., 0.9, None, None)); // it starts quietly
        assert_eq!((gain(1., 1., Some(10.), None), gain(1., 1., Some(1.5), None), gain(1., 1., Some(0.), None)), (1., 0.25, 0.)); // every track ends softly
        assert_eq!(gain(1., 1., None, Some(0.5)), 0.25);
    }

    #[test]
    fn the_pulse_jumps_on_beats_not_on_loudness() {
        assert_eq!((loudness(&[1., -1., 1.]), loudness(&[0.; 8]), loudness(&[])), (0., -60., -60.));
        assert!((loudness(&[0.1; 100]) + 20.).abs() < 0.01);
        // a steady loud tone: one flash at its start, then rest
        let mut beat = Beat::new();
        let tone: Vec<f32> = (0..80).map(|_| beat.feed(-6.)).collect();
        assert!(tone[0] > 0.9 && tone[79] < 0.05, "{tone:?}");
        // a kick every half second over a quiet bed: a pulse on each kick, fading in between
        let mut beat = Beat::new();
        let run: Vec<f32> = (0..200).map(|i| beat.feed(if i % 20 == 0 { -4. } else { -22. })).collect();
        for kick in (40..200).step_by(20) {
            assert!(run[kick] > 0.8 && run[kick + 10] < run[kick] / 2. && run[kick + 19] < 0.1, "{kick}: {:?}", &run[kick..kick + 20]);
        }
        // small rises (the notes of a melody) stay under the threshold: the pulse only fades between the kicks
        let mut beat = Beat::new();
        let melody: Vec<f32> = (0..200).map(|i| beat.feed(if i % 20 == 0 { -4. } else if i % 5 == 0 { -19. } else { -22. })).collect();
        // the same numbers as music.Beat of NfoGlow for Linux gives for this run
        for (i, python) in [(40, 0.9255), (45, 0.4622), (50, 0.2308), (59, 0.0661), (100, 1.0), (105, 0.4994), (199, 0.0714)] {
            assert!((melody[i] - python).abs() < 0.001, "{i}: {} is not {python}", melody[i]);
        }
        // loud and quiet tracks pulse alike
        let mut quiet = Beat::new();
        let soft: Vec<f32> = (0..200).map(|i| quiet.feed(if i % 20 == 0 { -24. } else { -42. })).collect();
        assert!(soft[100] > 0.5);
    }

    /// A tiny ProTracker module: one square-wave sample, a C on the first row of one pattern (64 rows, 7.68 s).
    fn tiny_mod() -> Vec<u8> {
        let mut m = vec![0u8; 20]; // title
        for i in 0..31 {
            let mut sample = vec![0u8; 30];
            if i == 0 {
                sample[22..24].copy_from_slice(&32u16.to_be_bytes()); // 32 words long
                sample[25] = 64; // volume
                sample[28..30].copy_from_slice(&32u16.to_be_bytes()); // looped as a whole
            }
            m.extend(sample);
        }
        m.extend([1, 127]); // one position in the song
        m.extend([0u8; 128]);
        m.extend(b"M.K.");
        let mut pattern = vec![0u8; 64 * 4 * 4];
        pattern[..4].copy_from_slice(&[0x01, 0xac, 0x10, 0x00]); // sample 1, period 428
        m.extend(pattern);
        m.extend((0..64).map(|i| if i < 32 { 100u8 } else { 156 })); // the square wave
        m
    }

    #[test]
    fn tracker_modules_play_in_full() {
        let mut tracker = Tracker::new(&tiny_mod(), ".mod").unwrap();
        assert!((tracker.length - 7.68).abs() < 0.1, "{}", tracker.length);
        assert_eq!((tracker.channels().get(), tracker.sample_rate().get()), (2, 48_000));
        let samples: Vec<f32> = tracker.by_ref().collect(); // it ends: once through, then a short ring-out at most
        let seconds = samples.len() as f32 / 96_000.;
        assert!((7.5..13.).contains(&seconds), "{seconds}");
        assert!(samples.iter().any(|v| v.abs() > 0.05) && samples.iter().all(|v| v.abs() <= 1.)); // a note, not too loud
        // an XM file (from the xmrs crate's examples), and things that are no module
        if let Some(xm) = std::env::var_os("NFOGLOW_TEST_XM").and_then(|p| std::fs::read(p).ok()) {
            assert!(Tracker::new(&xm, ".xm").is_ok());
        }
        assert!(Tracker::new(b"no music at all", ".xm").is_err());
        assert!(Tracker::new(b"no music at all", ".mod").is_err());
        assert!(Tracker::new(&tiny_mod(), ".it").is_err()); // the suffix decides the format
    }

    #[test]
    fn tracks_of_a_folder() {
        let dir = std::env::temp_dir().join(format!("nfoglow-music-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for name in ["b.OGG", "a.mp3", "notes.txt", "c.flac", "d.XM", "e.mod"] {
            std::fs::write(dir.join(name), b"").unwrap();
        }
        assert_eq!(tracks(&dir), [dir.join("a.mp3"), dir.join("b.OGG"), dir.join("c.flac"), dir.join("d.XM"), dir.join("e.mod")]);
        assert!(tracks(&dir.join("missing")).is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn built_in_tracks_pulse_on_their_beat_grid() {
        let grids = grids();
        assert_eq!(grids.len(), BUILTIN.len());
        let grid = &grids[0];
        for beat in [0., 2., 10.5, 47.5] {
            assert!(grid.at(beat) > 0.7 && grid.at(beat + 0.15) < grid.at(beat), "{beat}");
        }
        assert!(grid.at(0.25) < grid.at(0.) * 0.5); // the eighth between two beats is softer
        assert_eq!((file_time(10.), file_time(48.), file_time(50.), file_time(88.)), (10., 8., 10., 8.));
    }

    /// The player without a sound card: what it would send to the speakers is read here instead.
    #[test]
    fn the_player_plays_a_track_fades_it_in_and_goes_on_to_the_next() {
        let (out, mut heard) = rodio::Player::new();
        let mut player = Player::with(out, None);
        assert_eq!((player.level(), player.tick(1.)), (None, None)); // off: nothing
        player.play("", false, 1., true);
        assert_eq!(player.tick(0.), Some((1, 9, None))); // the first built-in track, announced
        assert_eq!(player.length, Some(88.)); // 48 s and the loop of 40 s again
        let (channels, rate) = (heard.channels().get() as usize, heard.sample_rate().get() as usize);
        let mut second = |player: &mut Player| {
            let samples: Vec<f32> = heard.by_ref().take(rate * channels).collect();
            player.started = player.started.map(|_| Instant::now()); // however long a slow computer took
            player.tick(1.);
            loudness(&samples)
        };
        let quiet = second(&mut player);
        let (_, _, loud) = (second(&mut player), second(&mut player), second(&mut player));
        assert!(quiet < -40. && loud > quiet + 15. && loud > -30., "{quiet} {loud}"); // it starts quietly: faded in over 3 s
        assert!(player.level().is_some_and(|l| (0. ..=1.).contains(&l)));
        // a folder without music: the player gives up instead of trying for ever
        let dir = std::env::temp_dir().join(format!("nfoglow-player-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("broken.ogg"), b"no music").unwrap();
        player.play(dir.to_str().unwrap(), true, 1., false);
        for _ in 0..3 {
            second(&mut player); // the track before is dropped as the sound card asks for more
        }
        assert!(!player.playing);
        // nor does it jump from one empty track to the next for ever
        std::fs::remove_file(dir.join("broken.ogg")).unwrap();
        let empty = [&b"RIFF\x24\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0"[..], &44100u32.to_le_bytes(), &88200u32.to_le_bytes(), b"\x02\0\x10\0data\0\0\0\0"].concat();
        std::fs::write(dir.join("empty.wav"), empty).unwrap();
        player.play(dir.to_str().unwrap(), true, 1., false);
        assert!(player.tick(0.).is_some()); // it loads, so it is announced
        for _ in 0..4 {
            second(&mut player);
        }
        assert!(!player.playing);
        // two bad tracks at the end of one round and two at the start of the next: the good one still gets its turn
        std::fs::write(dir.join("broken.ogg"), b"no music").unwrap();
        std::fs::write(dir.join("song.mod"), tiny_mod()).unwrap();
        player.play(dir.to_str().unwrap(), false, 1., false);
        player.errors = 2;
        for _ in 0..4 {
            second(&mut player);
        }
        assert_eq!((player.playing, player.current), (true, Some(2)));
        player.stop(false);
        second(&mut player);
        std::fs::remove_dir_all(dir).unwrap();
        // switching off fades out over a second and a half
        player.play("", true, 1., false);
        assert!(player.tick(0.).is_some());
        player.stop(true);
        player.tick(1.);
        assert!(player.playing);
        player.tick(1.);
        assert!(!player.playing && player.level().is_none());
    }
}
