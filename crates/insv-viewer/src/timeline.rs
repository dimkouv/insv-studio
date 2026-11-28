//! The sequence timeline under the clip timeline: the segments back to back as
//! the export joins them, with the music lane (waveform, beat grid) below.
//! Boundaries between segments can be dragged (roll, or ripple with ⌥) and
//! snap to the song's bars and beats; the song slides under the sequence.

use std::path::PathBuf;

use eframe::egui::{self, Color32, Sense, Stroke};
use insv_audio::BeatGrid;
use insv_export::Layout;

use crate::{
    Mode, Viewer,
    edit::{Music, Project, Segment},
    export_dialog,
    icons::{self, Icon},
    keyframe_ui::{Lane, Placement},
    style,
};

/// Snap distance in points.
const SNAP_PX: f32 = 8.0;
/// How close to a boundary the pointer must be to grab it.
const GRAB_PX: f32 = 10.0;
const SEQUENCE_HEIGHT: f32 = 30.0;
const MUSIC_HEIGHT: f32 = 46.0;
/// Songs the platform's decoder reads (AudioToolbox on macOS, FFmpeg elsewhere).
#[cfg(target_os = "macos")]
const AUDIO_EXTENSIONS: &[&str] = &["mp3", "m4a", "aac", "wav", "aif", "aiff", "flac", "caf", "mp4"];
#[cfg(not(target_os = "macos"))]
const AUDIO_EXTENSIONS: &[&str] = &["mp3", "m4a", "aac", "wav", "aif", "aiff", "flac", "caf", "mp4", "ogg", "oga", "opus", "webm", "mka", "wma"];

enum Drag {
    Boundary {
        index: usize,
        origin: f64,
    },
    /// Sliding a segment's footage under its fixed place in the sequence.
    Slip {
        index: usize,
        origin_x: f32,
        origin: Segment,
    },
    Slide {
        origin_start: f64,
        origin_x: f32,
    },
    Anchor {
        origin_anchor: f64,
        origin_x: f32,
    },
}

pub struct TimelineState {
    pub snap: bool,
    drag: Option<Drag>,
}

impl TimelineState {
    pub fn new(has_music: bool) -> Self {
        let _ = has_music;
        Self { snap: true, drag: None }
    }
}

/// Maps sequence output frames to x positions.
#[derive(Clone, Copy)]
struct Scale {
    left: f32,
    width: f32,
    total: f64,
    fps: f64,
}

impl Scale {
    fn x(&self, frame: f64) -> f32 {
        self.left + (frame / self.total.max(1.0)) as f32 * self.width
    }

    fn frame(&self, x: f32) -> f64 {
        ((x - self.left) / self.width) as f64 * self.total
    }

    fn px_per_s(&self) -> f64 {
        self.width as f64 / self.total.max(1.0) * self.fps
    }
}

/// Moves the boundary between segments `i` and `i + 1` by `delta` frames.
/// A roll moves both sides (everything later stays put); a ripple moves only
/// segment `i`'s end (everything later shifts).
fn move_boundary(p: &mut Project, i: usize, delta: i64, ripple: bool, frame_count: usize, min_len: usize) {
    let (a, b) = (p.segments[i], p.segments[i + 1]);
    let (a_end, a_min) = (a.end as i64, (a.start + min_len) as i64);
    if ripple {
        p.segments[i].end = (a_end + delta).clamp(a_min.min(a_end), b.start as i64) as usize;
    } else {
        let lo = (a_min - a_end).min(0);
        let hi = (b.end as i64 - min_len as i64 - b.start as i64).min(frame_count as i64 - a_end).max(0);
        let delta = delta.clamp(lo, hi);
        p.segments[i].end = (a_end + delta) as usize;
        p.segments[i + 1].start = (b.start as i64 + delta) as usize;
    }
}

/// Shifts segment `i`'s footage by `delta` source frames, keeping its length
/// (so the sequence's cuts stay put), within its neighbours and the clip.
fn slip(p: &mut Project, i: usize, origin: Segment, delta: i64, frame_count: usize) {
    let lo = if i == 0 { 0 } else { p.segments[i - 1].end } as i64;
    let hi = p.segments.get(i + 1).map_or(frame_count, |s| s.start) as i64;
    let start = (origin.start as i64 + delta).clamp(lo, (hi - origin.len() as i64).max(lo));
    p.segments[i] = Segment { start: start as usize, end: start as usize + origin.len() };
}

/// `t` (sequence seconds) snapped to the nearest bar, else beat, within
/// [`SNAP_PX`]; `start` is the song time at sequence 0.
fn snap_to_grid(t: f64, grid: &BeatGrid, start: f64, px_per_s: f64) -> f64 {
    let song_t = start + t;
    for bars in [true, false] {
        let beat = grid.nearest(song_t, bars);
        if ((beat - song_t) * px_per_s).abs() <= SNAP_PX as f64 {
            return beat - start;
        }
    }
    t
}

impl Viewer {
    fn snapping(&self, ui: &egui::Ui) -> Option<(BeatGrid, f64)> {
        let m = self.edit.project.music.as_ref()?;
        let grid = m.grid?;
        (self.timeline.snap && self.music.song().is_some() && !ui.input(|i| i.modifiers.command)).then_some((grid, m.start))
    }

    pub fn set_music(&mut self, path: PathBuf) {
        self.edit.change(|p| match &mut p.music {
            // Same settings, file moved: just point at it.
            Some(m) if !m.path.exists() => m.path = path,
            _ => {
                if p.music.is_none() {
                    // Wind noise rarely belongs under a song.
                    p.original_volume = 0.0;
                }
                p.music = Some(Music { path, start: 0.0, volume: 1.0, grid: None });
            }
        });
    }

    fn pick_music(&mut self) {
        if let Some(path) = rfd::FileDialog::new().set_title("Choose a song").add_filter("Audio", AUDIO_EXTENSIONS).pick_file() {
            self.set_music(path);
        }
    }

    pub fn handle_dropped_files(&mut self, ctx: &egui::Context) {
        let dropped = ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).collect::<Vec<_>>());
        if let Some(recording) = dropped.iter().find(|p| crate::open::is_recording(p)) {
            self.request = Some(crate::app::Request::Open(recording.clone()));
            return;
        }
        let audio = dropped
            .into_iter()
            .find(|p| p.extension().and_then(|e| e.to_str()).is_some_and(|e| AUDIO_EXTENSIONS.contains(&e.to_ascii_lowercase().as_str())));
        if let Some(path) = audio {
            self.set_music(path);
        }
    }

    /// The sequence and music lanes under the clip timeline (once there are segments).
    pub fn sequence_timeline(&mut self, ui: &mut egui::Ui) {
        self.refresh_layout();
        if self.layout.1.total > 0 {
            ui.add_space(2.0);
            self.sequence_tracks(ui);
        }
    }

    /// The sidebar's Sequence section: how segments are joined.
    pub fn sequence_controls(&mut self, ui: &mut egui::Ui) {
        let p = &self.edit.project;
        let mut kind = p.transition;
        style::row(ui, "Transition", "How one segment gives way to the next in the sequence and in joined exports.", |ui| {
            ui.spacing_mut().combo_width = ui.available_width();
            export_dialog::transition_combo(ui, &mut kind);
        });
        if kind != p.transition {
            self.edit.change(|p| p.transition = kind);
        }
        if kind != insv_export::Transition::Cut {
            let mut seconds = self.edit.project.transition_s;
            let r = style::slider_row(
                ui,
                "Duration",
                "Length of each transition. Short segments limit it to half their length.",
                &mut seconds,
                0.2..=2.0,
                " s",
                1,
            );
            self.gesture(&r, |p| p.transition_s = seconds);
        }
        ui.label(egui::RichText::new(format!("Sequence length {}", style::timecode(self.layout.1.total as f64 / self.fps))).color(style::TEXT_WEAK));
    }
    /// Applies a slider's change as part of one undo step per drag.
    fn gesture(&mut self, r: &egui::Response, f: impl FnOnce(&mut Project)) {
        if r.changed() {
            self.edit.begin_gesture();
            self.edit.live(f);
        }
        if r.drag_stopped() || (r.changed() && !r.dragged()) {
            self.edit.end_gesture();
        }
    }

    /// The sidebar's Audio section: the song and the levels.
    pub fn audio_controls(&mut self, ui: &mut egui::Ui) {
        let Some(music) = self.edit.project.music.clone() else {
            if ui
                .add(egui::Button::new("Add music…").min_size(egui::vec2(ui.available_width(), 30.0)))
                .on_hover_text(
                    "Choose a song to play under the sequence (mp3, m4a, flac, wav, ogg, …). You can also drop an audio file on the window.",
                )
                .clicked()
            {
                self.pick_music();
            }
            self.volume_slider(ui, false);
            return;
        };
        let name = music.path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        style::card().inner_margin(egui::Margin::symmetric(10, 8)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let (rect, _) = ui.allocate_exact_size(egui::vec2(16.0, 16.0), Sense::hover());
                icons::paint(ui.painter(), rect, Icon::Music, style::ACCENT);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if icons::button(ui, Icon::Close, 11.0).on_hover_text("Remove the song.").clicked() {
                        self.edit.change(|p| p.music = None);
                    }
                    match self.music.problem() {
                        Some((missing, error)) => {
                            let error = error.to_owned();
                            if ui
                                .small_button("Locate…")
                                .on_hover_text("Point to the song's new location; its placement and volume are kept.")
                                .clicked()
                            {
                                self.pick_music();
                            }
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(format!("{name}: {}", if missing { "missing" } else { "can't read" })).color(style::WARN),
                                )
                                .truncate(),
                            )
                            .on_hover_text(error);
                        }
                        None if self.music.loading() => {
                            ui.spinner().on_hover_text("Decoding and analysing the song (loudness, beats)…");
                            ui.add(egui::Label::new(&name).truncate());
                        }
                        None => {
                            let about = self.music.song().map_or(String::new(), |s| {
                                format!("\n{} · {:.1} LUFS (normalized to −14 LUFS)", style::timecode(s.duration()), s.loudness)
                            });
                            if ui
                                .add(egui::Label::new(style::strong(&name)).truncate().sense(Sense::click()))
                                .on_hover_text(format!("{name}{about}\nClick to choose another song."))
                                .clicked()
                            {
                                self.pick_music();
                            }
                        }
                    }
                });
            });
        });

        let mut volume = music.volume * 100.0;
        let r = style::slider_row(
            ui,
            "Music",
            "Song level. 100% is the loudness streaming and social platforms play at (−14 LUFS); the song is normalized automatically.",
            &mut volume,
            0.0..=150.0,
            "%",
            0,
        );
        self.gesture(&r, |p| {
            if let Some(m) = &mut p.music {
                m.volume = volume / 100.0;
            }
        });
        self.volume_slider(ui, true);

        if let Some(grid) = music.grid.filter(|_| self.music.song().is_some()) {
            let mut bpm = grid.bpm;
            style::row(
                ui,
                "Tempo",
                "Detected tempo of the song; the ticks in the music lane follow it. Fix it here if the ticks drift, or drag the yellow marker to move the bars.",
                |ui| {
                    let r = ui.add(egui::DragValue::new(&mut bpm).range(40.0..=250.0).speed(0.05).fixed_decimals(1).suffix(" bpm"));
                    self.gesture(&r, |p| set_bpm(p, bpm));
                    if ui.small_button("×2").on_hover_text("Double the tempo (if the detector found half-time).").clicked() {
                        self.edit.change(|p| set_bpm(p, grid.bpm * 2.0));
                    }
                    if ui.small_button("÷2").on_hover_text("Halve the tempo (if the detector found double-time).").clicked() {
                        self.edit.change(|p| set_bpm(p, grid.bpm / 2.0));
                    }
                },
            );
            ui.horizontal(|ui| {
                ui.checkbox(&mut self.timeline.snap, "Snap cuts to the beat")
                    .on_hover_text(crate::keys("Segment boundaries and the song snap to bars, then beats. Hold ⌘ while dragging to place freely."));
                let differs = |a: BeatGrid, b: BeatGrid| (a.bpm - b.bpm).abs() > 0.005 || (a.anchor - b.anchor).abs() > 0.0005;
                if let Some(detected) = self.music.song().map(|s| s.grid)
                    && differs(detected, grid)
                    && ui.small_button("Re-detect").on_hover_text("Back to the detected tempo and bars.").clicked()
                {
                    self.edit.change(|p| {
                        if let Some(m) = &mut p.music {
                            m.grid = Some(detected);
                        }
                    });
                }
            });
        }
    }

    fn volume_slider(&mut self, ui: &mut egui::Ui, with_music: bool) {
        let mut volume = self.edit.project.original_volume * 100.0;
        let about = if with_music {
            "Level of the camera's own sound (wind, voices) under the song. 0% by default once a song is chosen."
        } else {
            "Level of the camera's own sound in playback and exports."
        };
        let r = style::slider_row(ui, "Camera sound", about, &mut volume, 0.0..=200.0, "%", 0);
        self.gesture(&r, |p| p.original_volume = volume / 100.0);
    }

    fn sequence_tracks(&mut self, ui: &mut egui::Ui) {
        let width = ui.available_width();
        let (sequence_rect, sequence) = ui.allocate_exact_size(egui::vec2(width, SEQUENCE_HEIGHT), Sense::click_and_drag());
        let (music_rect, lane) = ui.allocate_exact_size(egui::vec2(width, MUSIC_HEIGHT), Sense::click_and_drag());
        let layout = self.layout.1.clone();
        let scale = Scale { left: sequence_rect.left(), width: sequence_rect.width(), total: layout.total as f64, fps: self.fps };

        // Keyframes along the top of the sequence lane come first.
        let (key_x, key_frame) = (
            |f: usize| layout.output_of(f).map(|o| scale.x(o as f64)),
            |x: f32| layout.frame((scale.frame(x).max(0.0) as usize).min(layout.total.saturating_sub(1))).frame,
        );
        let keys = Placement { lane: Lane::Sequence, rect: sequence_rect.with_max_y(sequence_rect.top() + 15.0), x: &key_x, frame: &key_frame };
        if !self.keyframe_input(ui, &sequence, &keys) {
            self.sequence_interaction(ui, &sequence, &layout, scale);
        }
        self.music_interaction(ui, &lane, music_rect, &layout, scale);
        // The interactions may have changed the project.
        self.refresh_layout();
        let layout = self.layout.1.clone();

        let painter = ui.painter();
        let boundary = self.hovered_boundary(&sequence, &layout, scale);
        let block = match self.timeline.drag {
            Some(Drag::Slip { index, .. }) => Some(index),
            _ if boundary.is_none() => sequence.hover_pos().and_then(|p| Self::segment_at(p.x, &layout, scale)),
            _ => None,
        };
        paint_sequence(painter, sequence_rect, &layout, scale, boundary, block);
        let key_x = |f: usize| layout.output_of(f).map(|o| scale.x(o as f64));
        let keys = Placement { x: &key_x, ..keys };
        self.paint_keyframes(painter, &sequence, &keys, sequence_rect.top() + 7.0, 4.5);
        self.paint_music(painter, music_rect, &layout, scale);

        // Play head across both lanes.
        let at = match self.mode {
            Mode::Sequence => Some(self.sequence_clock),
            Mode::Clip => layout.output_of(self.current_index()).map(|o| o as f64),
        };
        if let Some(at) = at {
            let x = scale.x(at);
            painter.vline(x, sequence_rect.top()..=music_rect.bottom(), Stroke::new(1.5, Color32::WHITE));
        }
    }

    /// The boundary within reach of `x`, if any.
    fn boundary_at(&self, x: f32, layout: &Layout, scale: Scale) -> Option<usize> {
        (0..layout.ranges.len().saturating_sub(1))
            .map(|i| (i, (scale.x(layout.boundary(i) as f64) - x).abs()))
            .filter(|&(_, d)| d <= GRAB_PX)
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(i, _)| i)
    }

    fn hovered_boundary(&self, r: &egui::Response, layout: &Layout, scale: Scale) -> Option<usize> {
        if let Some(Drag::Boundary { index, .. }) = self.timeline.drag {
            return Some(index);
        }
        self.boundary_at(r.hover_pos()?.x, layout, scale)
    }

    /// The segment whose block is under `x` (the later one in a cross-fade).
    fn segment_at(x: f32, layout: &Layout, scale: Scale) -> Option<usize> {
        let frame = scale.frame(x);
        (0..layout.ranges.len()).rev().find(|&i| (layout.starts[i] as f64..(layout.starts[i] + layout.ranges[i].len()) as f64).contains(&frame))
    }

    fn sequence_interaction(&mut self, ui: &egui::Ui, r: &egui::Response, layout: &Layout, scale: Scale) {
        let boundary = self.hovered_boundary(r, layout, scale);
        match (&self.timeline.drag, boundary) {
            (Some(Drag::Slip { .. }), _) => ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing),
            (_, Some(_)) => ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal),
            _ if r.hovered() => ui.ctx().set_cursor_icon(egui::CursorIcon::Grab),
            _ => {}
        }
        r.clone().on_hover_text(if boundary.is_some() {
            crate::keys("Drag this cut: the left segment gets longer and the right one shorter (later cuts stay put). Hold ⌥ to change only the left segment (later cuts move). Snaps to the music's bars and beats; hold ⌘ to place freely.")
        } else {
            "A segment of the sequence. Click to jump there. Drag it sideways to use an earlier or later part of the footage in the same slot (its length and the cuts stay put). Drag the white lines between segments to move the cuts.".to_string()
        });
        let pointer = r.interact_pointer_pos();
        if r.drag_started() {
            self.set_playing(false);
            // Decide by where the button went down, not where the drag was noticed.
            let x = ui.input(|i| i.pointer.press_origin()).or(pointer).map_or(0.0, |p| p.x);
            if let Some(index) = self.boundary_at(x, layout, scale) {
                self.edit.begin_gesture();
                self.timeline.drag = Some(Drag::Boundary { index, origin: layout.boundary(index) as f64 });
            } else if let Some(index) = Self::segment_at(x, layout, scale) {
                self.edit.begin_gesture();
                self.timeline.drag = Some(Drag::Slip { index, origin_x: x, origin: self.edit.project.segments[index] });
            }
        }
        if r.clicked()
            && let Some(p) = pointer
        {
            self.set_mode(Mode::Sequence);
            self.seek_sequence(scale.frame(p.x).floor());
        }
        match (&self.timeline.drag, pointer) {
            (Some(Drag::Boundary { index, origin }), Some(p)) => {
                let (index, origin) = (*index, *origin);
                let mut target = scale.frame(p.x) / self.fps;
                if let Some((grid, start)) = self.snapping(ui) {
                    target = snap_to_grid(target, &grid, start, scale.px_per_s());
                }
                let delta = (target * self.fps - origin).round() as i64;
                let ripple = ui.input(|i| i.modifiers.alt);
                let min_len = (layout.length * 2 + 2).max((self.fps * 0.5) as usize);
                let frame_count = self.frame_count;
                if let Some(start) = self.edit.gesture_start().cloned() {
                    self.edit.live(|cur| {
                        *cur = start;
                        if index + 1 < cur.segments.len() {
                            move_boundary(cur, index, delta, ripple, frame_count, min_len);
                        }
                    });
                }
                // Show the frame at the cut while dragging.
                self.set_mode(Mode::Sequence);
                self.seek_sequence(target * self.fps);
            }
            (Some(Drag::Slip { index, origin_x, origin }), Some(p)) => {
                let (index, origin) = (*index, *origin);
                // Dragging right brings in earlier footage, like sliding film under a window.
                let delta = -(scale.frame(p.x) - scale.frame(*origin_x)).round() as i64;
                let frame_count = self.frame_count;
                self.edit.live(|cur| {
                    if index < cur.segments.len() {
                        slip(cur, index, origin, delta, frame_count);
                    }
                });
                self.set_mode(Mode::Sequence);
                self.seek_sequence(scale.frame(p.x).floor());
            }
            _ => {}
        }
        if r.drag_stopped() {
            if matches!(self.timeline.drag, Some(Drag::Boundary { .. } | Drag::Slip { .. })) {
                self.edit.end_gesture();
            }
            self.timeline.drag = None;
        }
    }

    /// The bar marker: the first bar inside the lane.
    fn anchor_handle(&self, rect: egui::Rect, scale: Scale) -> Option<egui::Rect> {
        let m = self.edit.project.music.as_ref()?;
        let grid = m.grid?;
        self.music.song()?;
        let sequence_s = scale.total / scale.fps;
        let (t, _) = grid.beats(m.start, m.start + sequence_s).find(|&(t, bar)| bar && scale.x((t - m.start) * scale.fps) >= rect.left() + 4.0)?;
        let x = scale.x((t - m.start) * scale.fps);
        Some(egui::Rect::from_center_size(egui::pos2(x, rect.top() + 6.0), egui::vec2(12.0, 12.0)))
    }

    fn music_interaction(&mut self, ui: &egui::Ui, r: &egui::Response, rect: egui::Rect, layout: &Layout, scale: Scale) {
        let Some(music) = self.edit.project.music.clone() else {
            if r.clicked() {
                self.pick_music();
            }
            r.clone().on_hover_text("Click to add a song, or drop an audio file on the window.");
            return;
        };
        let handle = self.anchor_handle(rect, scale);
        let on_handle = |p: Option<egui::Pos2>| p.zip(handle).is_some_and(|(p, h)| h.expand(3.0).contains(p));
        if on_handle(r.hover_pos()) || matches!(self.timeline.drag, Some(Drag::Anchor { .. })) {
            ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
        } else if r.hovered() && self.music.song().is_some() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
        }
        r.clone().on_hover_text(
            crate::keys("The song under the sequence. Drag to slide it (it snaps so a bar lands on the nearest cut; hold ⌘ to slide freely). Drag the yellow marker to move the bar lines if they're off. Click to jump there."),
        );
        let pointer = r.interact_pointer_pos();
        if r.drag_started()
            && let Some(p) = ui.input(|i| i.pointer.press_origin()).or(pointer)
            && self.music.song().is_some()
        {
            self.edit.begin_gesture();
            self.timeline.drag = Some(if on_handle(Some(p)) {
                Drag::Anchor { origin_anchor: music.grid.map_or(0.0, |g| g.anchor), origin_x: p.x }
            } else {
                Drag::Slide { origin_start: music.start, origin_x: p.x }
            });
        }
        if r.clicked()
            && let Some(p) = pointer
        {
            self.set_mode(Mode::Sequence);
            self.seek_sequence(scale.frame(p.x).floor());
        }
        let px_per_s = scale.px_per_s();
        match (&self.timeline.drag, pointer) {
            (Some(Drag::Slide { origin_start, origin_x }), Some(p)) => {
                let mut start = origin_start - ((p.x - origin_x) as f64) / px_per_s;
                if let (Some((grid, _)), Some(song)) = (self.snapping(ui), self.music.song()) {
                    // Line a bar up with the cut nearest the pointer.
                    let cursor = scale.frame(p.x) / self.fps;
                    let cuts = std::iter::once(0.0).chain((0..layout.ranges.len().saturating_sub(1)).map(|i| layout.boundary(i) as f64 / self.fps));
                    if let Some(cut) = cuts.min_by(|a, b| (a - cursor).abs().total_cmp(&(b - cursor).abs())) {
                        let at = start + cut;
                        let bar = grid.nearest(at, true);
                        if ((bar - at) * px_per_s).abs() <= SNAP_PX as f64 {
                            start = bar - cut;
                        }
                    }
                    start = start.clamp(-song.duration(), song.duration());
                }
                self.edit.live(|p| {
                    if let Some(m) = &mut p.music {
                        m.start = start;
                    }
                });
            }
            (Some(Drag::Anchor { origin_anchor, origin_x }), Some(p)) => {
                let anchor = origin_anchor + ((p.x - origin_x) as f64) / px_per_s;
                self.edit.live(|p| {
                    if let Some(g) = p.music.as_mut().and_then(|m| m.grid.as_mut()) {
                        g.anchor = anchor;
                    }
                });
            }
            _ => {}
        }
        if r.drag_stopped() {
            if matches!(self.timeline.drag, Some(Drag::Slide { .. } | Drag::Anchor { .. })) {
                self.edit.end_gesture();
            }
            self.timeline.drag = None;
        }
    }

    fn paint_music(&self, painter: &egui::Painter, rect: egui::Rect, layout: &Layout, scale: Scale) {
        painter.rect_filled(rect, 5.0, style::BG);
        let text = |s: &str, color| {
            painter.text(rect.left_center() + egui::vec2(8.0, 0.0), egui::Align2::LEFT_CENTER, s, egui::FontId::proportional(12.0), color);
        };
        let Some(m) = &self.edit.project.music else {
            text("♪  Click to add a song, or drop an audio file here", style::TEXT_FAINT);
            return;
        };
        let Some(song) = self.music.song() else {
            let message = if self.music.loading() { "Loading song…" } else { "Song unavailable" };
            text(message, style::TEXT_WEAK);
            return;
        };
        let sequence_s = layout.total as f64 / self.fps;
        let mid = rect.center().y;
        let half = rect.height() * 0.42;

        // Waveform: the loudest 10 ms bin under each column.
        let bins_per_s = insv_audio::RATE as f64 / insv_audio::analysis::PEAK_BIN as f64;
        let wave = Color32::from_rgba_unmultiplied(70, 160, 150, 150);
        let columns = rect.width().max(1.0) as usize;
        for c in 0..columns {
            let t0 = c as f64 / columns as f64 * sequence_s + m.start;
            let t1 = (c + 1) as f64 / columns as f64 * sequence_s + m.start;
            let (b0, b1) = ((t0 * bins_per_s).floor().max(0.0) as usize, ((t1 * bins_per_s).ceil().max(0.0) as usize).min(song.peaks.len()));
            if b0 >= b1 {
                continue;
            }
            let peak = song.peaks[b0..b1].iter().fold(0f32, |a, &b| a.max(b)).min(1.0);
            let x = rect.left() + c as f32 + 0.5;
            painter.line_segment([egui::pos2(x, mid - peak * half), egui::pos2(x, mid + peak * half)], Stroke::new(1.0, wave));
        }

        // Beat grid: bars strong, beats faint (beats hidden when too dense).
        if let Some(grid) = m.grid {
            let beat_px = grid.period() * scale.px_per_s();
            let bars_only = beat_px < 5.0;
            if beat_px * grid.beats_per_bar as f64 >= 4.0 {
                for (t, bar) in grid.beats(m.start.max(0.0), (m.start + sequence_s).min(song.duration())) {
                    if bars_only && !bar {
                        continue;
                    }
                    let x = scale.x((t - m.start) * self.fps);
                    let (y0, stroke) = if bar {
                        (rect.top(), Stroke::new(2.0, Color32::from_rgba_unmultiplied(255, 210, 90, 230)))
                    } else {
                        (rect.bottom() - rect.height() * 0.35, Stroke::new(1.0, Color32::from_white_alpha(170)))
                    };
                    painter.vline(x, y0..=rect.bottom(), stroke);
                }
            }
            if let Some(h) = self.anchor_handle(rect, scale) {
                let pts = vec![h.left_top(), h.right_top(), h.center_bottom()];
                painter.add(egui::Shape::convex_polygon(pts, Color32::from_rgb(255, 210, 90), Stroke::NONE));
            }
        }

        // Where the song starts / ends inside the sequence.
        let marker = |t: f64, label: &str| {
            if (0.0..sequence_s).contains(&t) {
                let x = scale.x(t * self.fps);
                let color = Color32::from_rgb(240, 110, 100);
                painter.vline(x, rect.y_range(), Stroke::new(1.5, color));
                painter.text(egui::pos2(x + 3.0, rect.bottom() - 2.0), egui::Align2::LEFT_BOTTOM, label, egui::FontId::proportional(10.0), color);
            }
        };
        marker(-m.start, "song starts");
        marker(song.duration() - m.start, "song ends");
    }
}

fn set_bpm(p: &mut Project, bpm: f64) {
    if let Some(g) = p.music.as_mut().and_then(|m| m.grid.as_mut()) {
        g.bpm = bpm.clamp(40.0, 250.0);
    }
}

fn paint_sequence(painter: &egui::Painter, rect: egui::Rect, layout: &Layout, scale: Scale, hovered: Option<usize>, block: Option<usize>) {
    painter.rect_filled(rect, 5.0, style::BG);
    // Alternating sky / indigo (the logo's colours); where two overlap (a cross-fade) they blend.
    let colors = [Color32::from_rgba_unmultiplied(56, 189, 248, 165), Color32::from_rgba_unmultiplied(129, 140, 248, 165)];
    let band = rect.shrink2(egui::vec2(0.0, 3.0));
    for (i, r) in layout.ranges.iter().enumerate() {
        let start = layout.starts[i] as f64;
        let clip = egui::Rect::from_x_y_ranges(scale.x(start)..=scale.x(start + r.len() as f64), band.y_range());
        painter.rect_filled(clip.shrink2(egui::vec2(0.5, 0.0)), 4.0, colors[i % 2]);
        if block == Some(i) {
            painter.rect_stroke(clip.shrink(1.0), 2.0, Stroke::new(1.5, Color32::WHITE), egui::StrokeKind::Inside);
        }
        let label = format!("{}", i + 1);
        if clip.width() > 18.0 {
            painter.text(
                clip.left_center() + egui::vec2(7.0, 0.0),
                egui::Align2::LEFT_CENTER,
                label,
                egui::FontId::new(11.5, style::strong_family()),
                Color32::WHITE,
            );
        }
    }
    for i in 0..layout.ranges.len().saturating_sub(1) {
        let x = scale.x(layout.boundary(i) as f64);
        let hot = hovered == Some(i);
        let color = if hot { style::WARN } else { Color32::from_gray(235) };
        painter.vline(x, rect.y_range(), Stroke::new(if hot { 2.5 } else { 1.5 }, color));
        // A grip, so the cut reads as something to drag.
        let grip = egui::Rect::from_center_size(egui::pos2(x, rect.center().y), egui::vec2(if hot { 8.0 } else { 6.0 }, rect.height() * 0.6));
        painter.rect_filled(grip, 3.0, color);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::edit::Segment;

    fn project(segments: &[(usize, usize)]) -> Project {
        Project { segments: segments.iter().map(|&(start, end)| Segment { start, end }).collect(), ..Default::default() }
    }

    #[test]
    fn roll_keeps_later_cuts_and_ripple_shifts_them() {
        let mut p = project(&[(0, 100), (200, 300), (400, 500)]);
        move_boundary(&mut p, 0, 20, false, 1000, 10);
        assert_eq!(p.segments[..2], [Segment { start: 0, end: 120 }, Segment { start: 220, end: 300 }]);
        let mut p = project(&[(0, 100), (200, 300)]);
        move_boundary(&mut p, 0, 20, true, 1000, 10);
        assert_eq!(p.segments, [Segment { start: 0, end: 120 }, Segment { start: 200, end: 300 }]);
        // Ripple can't run into the next segment; roll can't shrink below the minimum.
        move_boundary(&mut p, 0, 500, true, 1000, 10);
        assert_eq!(p.segments[0].end, 200);
        let mut p = project(&[(0, 100), (200, 300)]);
        move_boundary(&mut p, 0, 500, false, 1000, 10);
        assert_eq!(p.segments, [Segment { start: 0, end: 190 }, Segment { start: 290, end: 300 }]);
        move_boundary(&mut p, 0, -500, false, 1000, 10);
        assert_eq!(p.segments, [Segment { start: 0, end: 10 }, Segment { start: 110, end: 300 }]);
    }

    #[test]
    fn slip_keeps_length_and_stays_between_neighbours() {
        let mut p = project(&[(0, 100), (200, 300), (400, 500)]);
        let origin = p.segments[1];
        slip(&mut p, 1, origin, 30, 1000);
        assert_eq!(p.segments[1], Segment { start: 230, end: 330 });
        slip(&mut p, 1, origin, 500, 1000);
        assert_eq!(p.segments[1], Segment { start: 300, end: 400 });
        slip(&mut p, 1, origin, -500, 1000);
        assert_eq!(p.segments[1], Segment { start: 100, end: 200 });
    }

    #[test]
    fn snaps_to_bars_before_beats() {
        let grid = BeatGrid { bpm: 120.0, anchor: 0.0, beats_per_bar: 4 };
        // 100 px per second: bars every 200 px, beats every 50 px.
        assert_eq!(snap_to_grid(2.05, &grid, 0.0, 100.0), 2.0);
        assert_eq!(snap_to_grid(2.55, &grid, 0.0, 100.0), 2.5);
        assert_eq!(snap_to_grid(2.3, &grid, 0.0, 100.0), 2.3);
        // With the song starting 1 s in, sequence 1.0 s is song 2.0 s (a bar).
        assert_eq!(snap_to_grid(1.04, &grid, 1.0, 100.0), 1.0);
    }
}
