// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 DigitGram
//! An NFO as a video: the opening effect, then the page rolling by like film credits, with the look of the window and a
//! track of music. The view of the window draws every frame for its moment, in a small egui of its own and into a texture:
//! nothing is recorded from the screen, so a slow computer only needs longer. encode.rs writes the file. Ported from
//! clip.py of NfoGlow for Linux.
use crate::encode::Encoder;
use crate::i18n::{own, NO_SOUND};
use crate::music::{self, Beat, Grid, Song};
use crate::page::Page;
use crate::{core, fx, post, App};
use eframe::egui::{self, Color32, FontId, Pos2, Rect, Vec2};
use eframe::egui_wgpu::{wgpu, Renderer, RenderState, ScreenDescriptor};
use rodio::conversions::{ChannelCountConverter, SampleRateConverter};
use rodio::Source as _;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::{mpsc, Arc};

pub const FPS: u32 = 30;
const HOLD: f32 = 2.; // seconds the page rests before and after it rolls
const STILL: f32 = 8.; // seconds every page is shown at least, also one that fits into the picture
const CREDIT: f32 = 3.; // seconds the name of the musician is shown at the end
const POINTS: Vec2 = Vec2::new(1920., 1080.); // the picture as egui sees it; a smaller video has fewer pixels per point

/// The NFO as it is when the video is asked for: the window may show another one or change its look meanwhile.
#[derive(Clone)]
pub struct Source {
    pub cfg: core::Cfg,
    pub data: Vec<u8>,
    pub name: String,
    pub path: Option<PathBuf>,
    pub text_only: bool,
}

/// How long the page of a video is on show.
#[derive(Clone, Copy, Default)]
pub struct Timing {
    intro: f32, // seconds of the opening effect
    way: f32,   // points to roll
    row: f32,   // the height of a row in points
    pub rows: f32, // how many roll by in a second
}

impl Timing {
    pub fn rolls(&self) -> bool {
        self.way > 0.
    }

    pub fn seconds(&self) -> f32 {
        self.intro + (2. * HOLD + self.way / (self.rows * self.row)).max(STILL)
    }

    /// How far the page has rolled.
    fn rolled(&self, t: f32) -> f32 {
        ((t - self.intro - HOLD).max(0.) * self.rows * self.row).min(self.way)
    }
}

/// The page of the video at any moment, drawn by the view of the window.
pub struct Scene {
    ctx: egui::Context,
    app: App,
    ppp: f32,
    time: Timing,
    credit: String, // the last line of the video
    textures: egui::TexturesDelta, // that the graphics card does not have yet
}

impl Scene {
    /// height: of the picture in pixels; rows: how many roll by in a second.
    pub fn new(source: &Source, height: u32, rows: f32, credit: String, render: Option<RenderState>) -> Self {
        let ctx = egui::Context::default();
        let mut app = App::new(source.cfg.clone(), false, render);
        app.page = Page::fill(&source.data, source.cfg["encoding"].as_str().unwrap_or("auto"), source.text_only);
        (app.data, app.name, app.path) = (source.data.clone(), source.name.clone(), source.path.clone());
        (app.text_only, app.fit, app.in_video) = (source.text_only, true, true);
        crate::set_fonts(&ctx, source.cfg["font"].as_str().unwrap_or(core::FONT), crate::east_asian_font(&app.page));
        let mut scene = Scene { ctx, app, ppp: height as f32 / POINTS.y, time: Timing::default(), credit, textures: Default::default() };
        for _ in 0..2 {
            scene.layout(0.); // the fonts are there after the first frame
        }
        let kind = source.cfg["opening"].as_str().filter(|k| *k != "off" && !source.text_only);
        scene.time = Timing {
            intro: kind.map_or(0., |k| fx::opening_end(k, &source.name, fx::total_chars(&scene.app.page))),
            way: (scene.app.content.y - scene.app.visible.y).max(0.),
            row: scene.app.cell.1,
            rows,
        };
        scene.app.opening = kind.map(|k| (k.to_string(), f64::NAN));
        scene
    }

    pub fn time(&self) -> Timing {
        self.time
    }

    /// The shapes of this moment.
    fn layout(&mut self, t: f32) -> Vec<egui::epaint::ClippedShape> {
        let info = egui::ViewportInfo { native_pixels_per_point: Some(self.ppp), ..Default::default() };
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, POINTS)),
            time: Some(t as f64),
            viewports: std::iter::once((egui::ViewportId::ROOT, info)).collect(),
            max_texture_side: Some(8192),
            ..Default::default()
        };
        // whole pixels, so the blocks stay sharp
        let y = self.time.rolled(t);
        self.app.scroll_to = Some(Vec2::new(0., (y * self.ppp).round() / self.ppp));
        let alpha = self.credit_alpha(t);
        let out = self.ctx.run_ui(input, |ui| {
            self.app.view_panel(ui);
            if alpha > 0. {
                credit(ui, &self.credit, alpha);
            }
        });
        self.textures.append(out.textures_delta);
        out.shapes
    }

    /// How strongly the name of the musician shows.
    fn credit_alpha(&self, t: f32) -> f32 {
        if self.credit.is_empty() { 0. } else { ((t - self.time.seconds() + CREDIT) / 0.5).clamp(0., 1.) }
    }
}

/// A dark strip along the bottom edge with the name of the musician: the licence of the music asks for it.
fn credit(ui: &egui::Ui, text: &str, alpha: f32) {
    let painter = ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::new("credit")));
    let size = POINTS.y / 40.;
    let text = painter.layout_no_wrap(text.into(), FontId::proportional(size), Color32::WHITE.gamma_multiply(alpha));
    let strip = Rect::from_min_max(Pos2::new(0., POINTS.y - text.size().y - size), POINTS.to_pos2());
    painter.rect_filled(strip, 0, Color32::from_black_alpha((191. * alpha) as u8));
    painter.galley(strip.center() - text.size() / 2., text, Color32::WHITE);
}

/// Draws a scene into a texture and reads its pixels back. The graphics card is the window's, the renderer its own.
pub struct Canvas {
    rs: RenderState,
    size: [u32; 2],
    texture: wgpu::Texture,
    buffer: wgpu::Buffer,
}

impl Canvas {
    pub fn new(window: &RenderState, size: [u32; 2]) -> Self {
        assert_eq!(size[0] * 4 % wgpu::COPY_BYTES_PER_ROW_ALIGNMENT, 0, "rows without padding");
        let format = wgpu::TextureFormat::Bgra8Unorm;
        let renderer = Renderer::new(&window.device, format, Default::default());
        let rs = RenderState { target_format: format, renderer: Arc::new(egui::mutex::RwLock::new(renderer)), ..window.clone() };
        post::setup(&rs);
        let texture = rs.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("video"),
            size: wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let buffer = rs.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("video"),
            size: size[0] as u64 * size[1] as u64 * 4,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        Canvas { rs, size, texture, buffer }
    }

    /// The picture t seconds into the video: blue, green, red and a byte to ignore for every pixel. level: the beat of the
    /// music, or None.
    pub fn draw(&self, scene: &mut Scene, t: f32, level: Option<f32>) -> Result<Vec<u8>, String> {
        scene.app.level = level;
        let mut shapes = scene.layout(t);
        // post.rs draws before the glyphs and images that are new in this frame reach the graphics card: then once more
        for _ in 0..3 {
            if scene.textures.set.is_empty() {
                break;
            }
            let mut renderer = self.rs.renderer.write();
            for (id, image) in scene.textures.set.drain(..) {
                renderer.update_texture(&self.rs.device, &self.rs.queue, id, &image);
            }
            drop(renderer);
            shapes = scene.layout(t);
        }
        self.paint(&scene.ctx.tessellate(shapes, scene.ppp), scene.ppp);
        for id in scene.textures.free.drain(..) {
            self.rs.renderer.write().free_texture(&id);
        }
        self.read()
    }

    fn paint(&self, jobs: &[egui::ClippedPrimitive], ppp: f32) {
        let (device, queue) = (&self.rs.device, &self.rs.queue);
        let screen = ScreenDescriptor { size_in_pixels: self.size, pixels_per_point: ppp };
        let mut renderer = self.rs.renderer.write();
        let mut encoder = device.create_command_encoder(&Default::default());
        let extra = renderer.update_buffers(device, queue, &mut encoder, jobs, &screen);
        let view = self.texture.create_view(&Default::default());
        let pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("video"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                resolve_target: None,
                depth_slice: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
            })],
            ..Default::default()
        });
        renderer.render(&mut pass.forget_lifetime(), jobs, &screen);
        let layout = wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(self.size[0] * 4), rows_per_image: None };
        encoder.copy_texture_to_buffer(self.texture.as_image_copy(), wgpu::TexelCopyBufferInfo { buffer: &self.buffer, layout }, self.texture.size());
        queue.submit(extra.into_iter().chain([encoder.finish()]));
    }

    fn read(&self) -> Result<Vec<u8>, String> {
        let (send, mapped) = mpsc::channel();
        self.buffer.map_async(wgpu::MapMode::Read, .., move |r| drop(send.send(r)));
        self.rs.device.poll(wgpu::PollType::wait_indefinitely()).map_err(|e| e.to_string())?;
        mapped.recv().map_err(|e| e.to_string())?.map_err(|e| e.to_string())?;
        let pixels = self.buffer.get_mapped_range(..).to_vec();
        self.buffer.unmap();
        Ok(pixels)
    }
}

/// A piece of music as it runs under the video, and its beat. One shorter than the video starts over; a built-in one goes
/// round its loop, as in the player.
struct Track {
    samples: Vec<f32>, // left and right in turn
    rate: usize,
    again: usize, // where it goes on after its end (a pair of samples)
    grid: Option<Grid>,
    levels: Vec<f32>,
}

impl Track {
    fn new(song: &Song, seconds: f32, stop: &AtomicBool) -> Result<Self, String> {
        let source = song.open()?;
        let (channels, from) = (source.channels(), source.sample_rate());
        let rate = if from.get() == 44_100 { 44_100 } else { 48_000 }; // the encoder takes these two
        let even = SampleRateConverter::new(source, from, rodio::SampleRate::new(rate).unwrap(), channels);
        let even = ChannelCountConverter::new(even, channels, rodio::ChannelCount::new(2).unwrap());
        let builtin = matches!(song, Song::Builtin(_));
        let most = if builtin { seconds.min(music::LOOP_END) } else { seconds };
        let mut samples: Vec<f32> = even.take((most * rate as f32) as usize * 2 + 2).take_while(|_| !stop.load(Relaxed)).collect();
        samples.truncate(samples.len() / 2 * 2);
        if samples.is_empty() {
            return Err(own(NO_SOUND).into());
        }
        let rate = rate as usize;
        let intro = (music::INTRO * rate as f32) as usize;
        let mut beat = Beat::new();
        let window = (Beat::STEP * rate as f32) as usize * 2;
        Ok(Track {
            again: if builtin && samples.len() / 2 > intro { intro } else { 0 },
            grid: if let Song::Builtin(i) = song { music::grids().into_iter().nth(*i) } else { None },
            levels: samples.chunks(window).map(|w| beat.feed(music::loudness(w))).collect(),
            samples,
            rate,
        })
    }

    /// The first song that can be played, as in the player; without any, the reason of the last one.
    fn first(songs: &[Song], seconds: f32, stop: &AtomicBool) -> Result<Self, String> {
        let mut error = String::new();
        for song in songs.iter().take_while(|_| !stop.load(Relaxed)) {
            match Track::new(song, seconds, stop) {
                Ok(track) => return Ok(track),
                Err(e) => error = format!("{}: {e}", song.name()),
            }
        }
        Err(error)
    }

    /// Where in the track this pair of samples of the video comes from.
    fn at(&self, i: usize) -> usize {
        let end = self.samples.len() / 2;
        if i < end { i } else { self.again + (i - self.again) % (end - self.again) }
    }

    fn level(&self, t: f32) -> f32 {
        let t = self.at((t * self.rate as f32) as usize) as f32 / self.rate as f32;
        match &self.grid {
            Some(grid) => grid.at(t),
            None => self.levels[((t / Beat::STEP) as usize).min(self.levels.len() - 1)],
        }
    }

    /// The sound of one frame, faded in at the start and out at the end of the video.
    fn sound(&self, frame: usize, seconds: f32) -> Vec<i16> {
        let n = self.rate / FPS as usize;
        (frame * n..(frame + 1) * n).flat_map(|i| {
            let (t, at) = (i as f32 / self.rate as f32, self.at(i));
            let loud = (t / 0.5).min((seconds - t) / 2.).clamp(0., 1.);
            [0, 1].map(|side| (self.samples[at * 2 + side] * loud * 32767.) as i16)
        }).collect()
    }
}

#[cfg(test)]
impl Job {
    /// One that has made this video.
    pub fn finished(video: Video) -> Self {
        let (send, result) = mpsc::channel();
        send.send(Ok(video)).unwrap();
        Job { done: Default::default(), stop: Default::default(), result, thread: None }
    }
}

/// The finished file in the folder for temporary files, until it is written to its place; removed when it is dropped.
pub struct Video(pub PathBuf);

impl Video {
    fn new() -> Self {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        Video(std::env::temp_dir().join(format!("nfoglow-{}-{}.mp4", std::process::id(), COUNT.fetch_add(1, Relaxed))))
    }
}

impl Drop for Video {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// What to make: the size in pixels, the rows a second, the music to try in this order (none: a silent video) and the line
/// that names the musician of a built-in track.
pub struct Order {
    pub source: Source,
    pub size: [u32; 2],
    pub rows: f32,
    pub songs: Vec<Song>,
    pub credit: String,
}

/// Saves one video in a thread of its own. Dropping it stops the work and leaves no file behind.
pub struct Job {
    done: Arc<AtomicU32>, // thousandths
    stop: Arc<AtomicBool>,
    result: mpsc::Receiver<Result<Video, String>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Job {
    pub fn start(order: Order, window: RenderState) -> Self {
        let (done, stop) = (Arc::new(AtomicU32::new(0)), Arc::new(AtomicBool::new(false)));
        let (send, result) = mpsc::channel();
        let (d, s) = (done.clone(), stop.clone());
        let thread = std::thread::spawn(move || drop(send.send(make(order, &window, &d, &s))));
        Job { done, stop, result, thread: Some(thread) }
    }

    pub fn progress(&self) -> f32 {
        self.done.load(Relaxed) as f32 / 1000.
    }

    /// The end of the work, once it is there.
    pub fn result(&self) -> Option<Result<Video, String>> {
        self.result.try_recv().ok()
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn make(order: Order, window: &RenderState, done: &AtomicU32, stop: &AtomicBool) -> Result<Video, String> {
    let canvas = Canvas::new(window, order.size);
    let mut scene = Scene::new(&order.source, order.size[1], order.rows, String::new(), Some(canvas.rs.clone()));
    let count = (scene.time.seconds() * FPS as f32).round() as usize;
    let seconds = count as f32 / FPS as f32;
    let track = if order.songs.is_empty() { None } else { Some(Track::first(&order.songs, seconds, stop)?) };
    if track.as_ref().is_some_and(|t| t.grid.is_some()) {
        scene.credit = order.credit;
    }
    let video = Video::new();
    let mut encoder = Encoder::new(&video.0, order.size, track.as_ref().map(|t| t.rate as u32))?;
    for i in 0..count {
        if stop.load(Relaxed) {
            return Err(String::new()); // nobody waits for it
        }
        let t = i as f32 / FPS as f32;
        encoder.picture(&nv12(&canvas.draw(&mut scene, t, track.as_ref().map(|m| m.level(t)))?, order.size[0] as usize))?;
        if let Some(track) = &track {
            encoder.sound(&track.sound(i, seconds))?;
        }
        done.store(((i + 1) * 1000 / count) as u32, Relaxed);
        crate::keep_awake();
    }
    encoder.finish()?;
    Ok(video)
}

/// The picture as the encoder wants it: the brightness of every pixel, then the colour of every two by two (BT.709, 16 to 235).
fn nv12(bgra: &[u8], w: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(bgra.len() / 8 * 3);
    out.extend(bgra.chunks_exact(4).map(|p| (16 + ((47 * p[2] as i32 + 157 * p[1] as i32 + 16 * p[0] as i32 + 128) >> 8)) as u8));
    for rows in bgra.chunks_exact(w * 8) {
        let (upper, lower) = rows.split_at(w * 4);
        for (a, b) in upper.chunks_exact(8).zip(lower.chunks_exact(8)) {
            let [blue, green, red] = [0, 1, 2].map(|c| a[c] as i32 + a[c + 4] as i32 + b[c] as i32 + b[c + 4] as i32);
            out.push((128 + ((-26 * red - 86 * green + 112 * blue + 512) >> 10)) as u8);
            out.push((128 + ((112 * red - 102 * green - 10 * blue + 512) >> 10)) as u8);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn source(text: &str) -> Source {
        let mut cfg = core::defaults();
        cfg.insert("opening".into(), json!("off"));
        Source { cfg, data: text.into(), name: "a.nfo".into(), path: Some("a.nfo".into()), text_only: false }
    }

    /// Silence but for the first pair of samples of every second: that is the number of the second.
    fn track(seconds: usize) -> Track {
        let mut samples = vec![0.; seconds * 48_000 * 2];
        (0..seconds).for_each(|s| samples[s * 96_000] = (s + 1) as f32 / 100.);
        Track { samples, rate: 48_000, again: 0, grid: None, levels: vec![0.] }
    }

    #[test]
    fn a_page_rolls_from_its_top_to_its_end_and_a_short_one_stands_still() {
        let mut long = Scene::new(&source(&"line\n".repeat(100)), 720, 3., String::new(), None);
        let time = long.time();
        assert!(time.rolls());
        assert!((time.seconds() - 2. * HOLD - time.way / (3. * time.row)).abs() < 0.01);
        let mut at = |t: f32| {
            long.layout(t);
            long.app.offset.y
        };
        let end = [at(0.), at(HOLD), at(HOLD + 1.), at(1000.)];
        assert!(end[0] == 0. && end[1] == 0. && (end[2] / long.app.cell.1 - 3.).abs() < 0.1 && (end[3] - time.way).abs() < 1., "{end:?}");
        let page = "x".repeat(78) + "\n";
        for rows in [1.5, 3., 6.] {
            let little = Scene::new(&source(&page.repeat(24)), 1080, rows, String::new(), None).time();
            assert!(little.rolls() && little.seconds() == STILL, "{} s", little.seconds()); // it rests longer at its end
        }
        let short = Scene::new(&source("line"), 720, 3., String::new(), None).time();
        assert!(!short.rolls() && short.seconds() == STILL);
        let mut opening = source("line");
        opening.cfg.insert("opening".into(), json!("modem"));
        assert!(Scene::new(&opening, 720, 3., String::new(), None).time.intro > 0.);
    }

    #[test]
    fn a_short_track_starts_over_and_fades_at_both_ends() {
        let track = track(2);
        assert_eq!([0, 95_999, 96_000, 200_000].map(|i| track.at(i)), [0, 95_999, 0, 8_000]);
        let first = |frame| track.sound(frame, 10.)[0];
        assert_eq!(first(0), 0); // silent at the very start
        assert_eq!([first(30), first(60), first(90)], [655, 327, 655]);
        assert_eq!(first(270), 327); // the last second: half as loud
        assert_eq!(track.sound(0, 10.).len(), 3200);
    }

    #[test]
    fn a_stopped_job_does_not_wait_for_the_music() {
        let start = std::time::Instant::now();
        assert!(Track::first(&[Song::Builtin(0), Song::Builtin(1)], 3600., &AtomicBool::new(true)).is_err());
        assert!(Track::new(&Song::Builtin(0), 3600., &AtomicBool::new(true)).is_err());
        assert!(start.elapsed().as_secs_f32() < 1.);
    }

    #[test]
    fn colours_become_nv12() {
        for (bgra, want) in [([0, 0, 0, 255], [16, 128, 128]), ([255, 255, 255, 255], [235, 128, 128]), ([0, 0, 255, 255], [63, 102, 240])] {
            let out = nv12(&bgra.repeat(4), 2);
            assert_eq!(out.len(), 6);
            for (have, want) in [out[0], out[4], out[5]].into_iter().zip(want) {
                assert!((have as i32 - want).abs() <= 1, "{out:?}");
            }
        }
    }

    /// Needs a graphics adapter (a software one will do) and the encoders; prints why and passes without them.
    #[test]
    fn a_whole_video_with_its_music() {
        let window = pollster::block_on(RenderState::create(&Default::default(), &wgpu::Instance::default(), None, Default::default()));
        let Ok(window) = window else { return println!("no graphics adapter") };
        let order = Order { source: source("line"), size: [1280, 720], rows: 3., songs: vec![Song::File("missing.mp3".into()), Song::Builtin(0)], credit: "Music".into() };
        let (done, stop) = (AtomicU32::new(0), AtomicBool::new(false));
        let video = match make(order, &window, &done, &stop) {
            Err(e) if e.contains("Media Feature Pack") => return println!("{e}"),
            video => video.unwrap(),
        };
        assert_eq!(done.load(Relaxed), 1000);
        let sound: Vec<f32> = Song::File(video.0.clone()).open().unwrap().collect();
        let seconds = sound.len() as f32 / 2. / 44_100.;
        assert!((seconds - STILL).abs() < 0.2 && music::loudness(&sound) > -40., "{seconds} s");
        let path = video.0.clone();
        drop(video);
        assert!(!path.exists());
    }
}
