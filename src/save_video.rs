// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 DigitGram
//! Saving the open NFO as a video: a few choices, the name of the file, and the progress with a way to stop. Ported from
//! ui_clip.py of NfoGlow for Linux.
use crate::clip::{Job, Order, Scene, Source, Video};
use crate::i18n::tr;
use crate::music::{self, Song};
use crate::settings::options;
use crate::{export, scroll_rows, stamp, ui, App, Export, NotSaved, Stamp, SCROLL_SPEEDS};
use eframe::egui::{self, RichText};
use std::path::PathBuf;

const SIZES: [(&str, &str, [u32; 2]); 2] = [("1080", "1920 × 1080", [1920, 1080]), ("720", "1280 × 720", [1280, 720])];

pub struct SaveVideo {
    source: Source,
    songs: Vec<Song>, // the best one first
    size: &'static str,
    speed: String,
    music: bool,
    length: Option<(String, bool, f32)>, // for this speed: whether the page rolls, and the seconds of the video
    name: String, // what the file dialog suggests
    path: PathBuf,
    before: Option<Stamp>, // of a file that was there when its name was chosen
    job: Option<Job>,
    video: Option<Video>, // the finished file until it is written
    asked: Option<NotSaved>, // the last question
}

impl SaveVideo {
    pub fn running(&self) -> bool {
        self.job.is_some()
    }

    /// There is a video that is not in its place yet.
    pub fn finished(&self) -> bool {
        self.video.is_some()
    }
}

impl App {
    pub(crate) fn save_video(&mut self) {
        self.crawl = None;
        let mut songs = music::songs(self.cfg["music_dir"].as_str().unwrap_or(""));
        if self.cfg["music_shuffle"] == true {
            music::shuffle(&mut songs, &mut music::seed());
        }
        if let Some(now) = self.player.as_ref().and_then(|p| p.song()) {
            songs.retain(|s| s != now);
            songs.insert(0, now.clone());
        }
        self.video = Some(SaveVideo {
            source: Source { cfg: self.cfg.clone(), data: self.data.clone(), name: self.name.clone(), path: self.path.clone(), text_only: self.text_only },
            songs,
            size: SIZES[0].0,
            speed: self.cfg["scroll_speed"].as_str().unwrap_or("mid").into(),
            music: self.cfg["music"] == true,
            length: None,
            name: export::export_name(&self.name, ".mp4"),
            path: PathBuf::new(),
            before: None,
            job: None,
            video: None,
            asked: None,
        });
    }

    /// Once the video is made: write it to its place, also while the window is minimized.
    pub(crate) fn video_done(&mut self, ctx: &egui::Context) {
        let Some(SaveVideo { job: Some(job), .. }) = &self.video else { return };
        let Some(result) = job.result() else { return ctx.request_repaint_after_secs(0.1) };
        match (result, self.video.as_mut().unwrap()) {
            (Ok(video), save) => {
                (save.job, save.video) = (None, Some(video));
                self.write_video(ctx, false);
            }
            (Err(error), _) => {
                self.video = None;
                self.toast(ctx, tr("Could not save the video: {error}").replace("{error}", &error), 8.);
            }
        }
    }

    /// The questions before the video, or its progress.
    pub(crate) fn video_window(&mut self, ctx: &egui::Context) {
        let Some(save) = self.video.as_mut().filter(|_| self.not_saved.is_none()) else { return };
        if let Some(job) = &save.job {
            let progress = job.progress();
            let stop = egui::Modal::new(egui::Id::new("saving-video")).show(ctx, |ui| {
                ui.set_width(420.);
                ui.label(RichText::new(tr("Saving the video…")).size(18.).strong());
                ui.add_space(12.);
                ui.add(egui::ProgressBar::new(progress).show_percentage());
                ui.add_space(12.);
                ui.button(tr("Cancel")).clicked() || ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
            });
            if stop.inner {
                self.video = None; // the job ends and removes its file
            }
            return;
        }
        if save.length.as_ref().is_none_or(|l| l.0 != save.speed) {
            let scene = Scene::new(&save.source, SIZES[0].2[1], scroll_rows(&save.speed), String::new(), None);
            save.length = Some((save.speed.clone(), scene.rolls(), scene.seconds()));
        }
        let (_, rolls, seconds) = *save.length.as_ref().unwrap();
        let (mut go, mut cancel) = (false, false);
        let modal = egui::Modal::new(egui::Id::new("save-video")).show(ctx, |ui| {
            ui.set_width(460.);
            ui.label(RichText::new(tr("Save as video")).size(18.).strong());
            ui.add_space(8.);
            ui.add(egui::Label::new(tr("The NFO with its look and its opening effect, rolling by like film credits.")).wrap());
            ui.add_space(12.);
            ui::card(ui, |ui| {
                let sizes = SIZES.map(|s| (s.0, s.1.to_string()));
                if let Some(size) = ui::combo_row(ui, &tr("Size"), None, true, save.size, &sizes) {
                    save.size = size;
                }
                if rolls { // a short NFO stands still
                    ui::divider(ui);
                    if let Some(speed) = ui::combo_row(ui, &tr("Speed"), None, true, &save.speed, &options(&SCROLL_SPEEDS)) {
                        save.speed = speed.into();
                    }
                }
                ui::divider(ui);
                if let Some(on) = ui::switch_row(ui, &tr("Music"), Some(&save.songs[0].name()), save.music, true, |_| {}) {
                    save.music = on;
                }
                ui::divider(ui);
                let whole = seconds.round() as u32;
                ui::row(ui, &tr("Length"), None, true, |ui| ui.label(format!("{}:{:02}", whole / 60, whole % 60)));
            });
            ui.add_space(12.);
            ui.horizontal(|ui| {
                cancel = ui.button(tr("Cancel")).clicked();
                go = ui.add(ui::main_button(ui, &tr("Save…"))).clicked();
            });
        });
        if go {
            self.name_video(ctx);
        } else if cancel || modal.should_close() {
            self.video = None;
        }
    }

    /// Ask for the name of the file, then make the video, or write the one that is finished.
    pub(crate) fn name_video(&mut self, ctx: &egui::Context) {
        let Some(save) = &mut self.video else { return };
        let dialog = rfd::FileDialog::new().add_filter("MP4", &["mp4"]).set_file_name(&save.name);
        let path = dialog.save_file();
        self.video_named(ctx, path);
    }

    /// path: None when the file dialog was cancelled.
    fn video_named(&mut self, ctx: &egui::Context, path: Option<PathBuf>) {
        let Some(save) = &mut self.video else { return };
        let Some(path) = path else {
            if save.video.is_some() {
                self.not_saved = save.asked.clone(); // no reason to throw minutes of work away: back to the question
            } else {
                self.video = None;
            }
            return;
        };
        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let source = save.source.path.clone().unwrap_or_default();
        if export::would_overwrite(&path, &source) {
            let body = tr("An export cannot replace NFO, text or archive files. Choose a name ending in {ending}.").replace("{ending}", ".mp4");
            return self.ask_video_again(body, false);
        }
        if !name.to_lowercase().ends_with(".mp4") {
            save.name = with_mp4(&name);
            return self.ask_video_again(tr("Choose a name ending in {ending}.").replace("{ending}", ".mp4"), false);
        }
        save.name = name; // in case it cannot be written
        if let Err(error) = export::writable(&path) { // now, not after minutes of work
            return self.ask_video_again(tr("Could not save the video: {error}").replace("{error}", &error), false);
        }
        (save.before, save.path) = (stamp(&path), path);
        if save.video.is_some() {
            return self.write_video(ctx, false);
        }
        let Some(render) = self.render.clone() else { return };
        save.job = Some(Job::start(Order {
            source: save.source.clone(),
            size: SIZES.iter().find(|s| s.0 == save.size).unwrap().2,
            rows: scroll_rows(&save.speed),
            songs: if save.music { save.songs.clone() } else { Vec::new() },
            credit: format!("{}: Stennish", tr("Music (CC BY 4.0)")),
        }, render));
    }

    /// Write the finished video to its place. replace: also over a file that came or changed while it was made.
    pub(crate) fn write_video(&mut self, ctx: &egui::Context, replace: bool) {
        let Some(SaveVideo { video: Some(video), path, before, .. }) = &self.video else { return };
        let now = stamp(path);
        if now.is_some() && now != *before && !replace {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            let body = tr("“{name}” was created or changed while the video was being made. Replace it?").replace("{name}", &name);
            return self.ask_video_again(body, true);
        }
        if let Err(error) = std::fs::File::open(&video.0).map_err(|e| e.to_string()).and_then(|file| export::write(file, path)) {
            return self.ask_video_again(tr("Could not save the video: {error}").replace("{error}", &error), false);
        }
        let path = path.clone();
        self.video = None;
        self.toast(ctx, tr("Video saved"), 8.);
        self.toast_file = Some(path);
    }

    fn ask_video_again(&mut self, body: String, replace: bool) {
        self.not_saved = Some(NotSaved { body, again: Export::Video, replace });
        if let Some(save) = &mut self.video {
            save.asked = self.not_saved.clone();
        }
    }
}

/// The name with the ending of the video, in place of that of another picture or video. ".v1" is none.
fn with_mp4(name: &str) -> String {
    let low = name.to_ascii_lowercase();
    let old = [".webm", ".mkv", ".avi", ".mov", ".m4v", ".gif", ".png", ".pdf"].into_iter().find(|e| low.ends_with(e));
    format!("{}.mp4", &name[..name.len() - old.map_or(0, str::len)])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core;

    /// An app whose video is just made, for the file out.mp4 in a new folder.
    fn app(name: &str) -> (egui::Context, App, PathBuf) {
        let dir = std::env::temp_dir().join(format!("nfoglow-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("made.mp4"), "video").unwrap();
        let mut app = App::new(core::defaults(), false, None);
        app.save_video();
        let save = app.video.as_mut().unwrap();
        (save.path, save.job) = (dir.join("out.mp4"), Some(Job::finished(Video(dir.join("made.mp4")))));
        (egui::Context::default(), app, dir)
    }

    fn question(ctx: &egui::Context, app: &mut App, events: Vec<egui::Event>) {
        let screen_rect = Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::Vec2::new(800., 600.)));
        let _ = ctx.run_ui(egui::RawInput { screen_rect, events, ..Default::default() }, |ui| app.other_name_window(&ui.ctx().clone()));
    }

    #[test]
    fn a_video_is_written_without_the_window_being_drawn() {
        let (ctx, mut app, dir) = app("written");
        app.video_done(&ctx);
        assert!(app.video.is_none() && app.toast_file == Some(dir.join("out.mp4")));
        assert_eq!(std::fs::read(dir.join("out.mp4")).unwrap(), b"video");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1); // the one in the folder for temporary files is gone
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// One frame of the visible window, as far as the note is concerned.
    fn look(ctx: &egui::Context, app: &mut App, time: f64) {
        let _ = ctx.run_ui(egui::RawInput { time: Some(time), ..Default::default() }, |ui| app.show_toast(&ui.ctx().clone()));
    }

    #[test]
    fn a_message_waits_until_the_window_is_visible_again() {
        let (ctx, mut app, dir) = app("message");
        app.video_done(&ctx); // minimized: nothing is drawn
        for (time, there) in [(100., true), (107.9, true), (108.1, false)] {
            look(&ctx, &mut app, time);
            assert_eq!(app.toast.is_some(), there, "{time} s");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_finished_video_stays_until_there_is_an_answer() {
        let (ctx, mut app, dir) = app("answer");
        std::fs::write(dir.join("out.mp4"), "another").unwrap(); // came while the video was made
        app.video_done(&ctx);
        let asks = |app: &App| app.not_saved.as_ref().is_some_and(|q| q.replace && q.body.contains("out.mp4"));
        assert!(asks(&app));
        // a click outside the question, which takes clicks from its second frame on
        let pos = egui::Pos2::new(5., 5.);
        question(&ctx, &mut app, vec![]);
        question(&ctx, &mut app, vec![egui::Event::PointerMoved(pos)]);
        for pressed in [true, false] {
            question(&ctx, &mut app, vec![egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() }]);
        }
        assert!(asks(&app) && app.video.as_ref().unwrap().finished());
        // "Choose another name", then the file dialog is cancelled: the same question again
        app.not_saved = None;
        app.video_named(&ctx, None);
        assert!(asks(&app));
        app.write_video(&ctx, true);
        assert_eq!(std::fs::read(dir.join("out.mp4")).unwrap(), b"video");
        // Escape is an answer
        app.save_video();
        app.video.as_mut().unwrap().video = Some(Video(dir.join("made.mp4")));
        app.ask_video_again("?".into(), false);
        question(&ctx, &mut app, vec![]);
        question(&ctx, &mut app, vec![egui::Event::Key { key: egui::Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: Default::default() }]);
        assert!(app.not_saved.is_none() && app.video.is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_video_gets_the_right_ending() {
        for (name, want) in [("a", "a.mp4"), ("Game.v1.2-GRP", "Game.v1.2-GRP.mp4"), ("a.webm", "a.mp4"), ("ä.GIF", "ä.mp4")] {
            assert_eq!(with_mp4(name), want);
        }
    }
}
