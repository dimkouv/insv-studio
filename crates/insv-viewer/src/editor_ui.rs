//! The editor's chrome: the header, the transport bar with the clip
//! timeline, and the sidebar sections.

use std::{sync::atomic::Ordering, time::Duration};

use eframe::egui::{self, Color32, CornerRadius, Sense, Stroke};
use insv::motion::{Horizon, Smoothing};
use insv_decode::Resolution;
use insv_render::{Filter, Projection, View};

use crate::{
    Mode, Viewer,
    app::Request,
    icons::{self, Icon},
    keyframe_ui::{Lane, Placement, TrackScale},
    keys, style,
};

/// Height of the clip timeline track.
const TRACK_HEIGHT: f32 = 34.0;

const HORIZONS: [(Horizon, &str, &str); 3] = [
    (
        Horizon::Off,
        "Off",
        "Raw footage: the view tilts, rolls and turns with the camera.\n\nThe most immersive and intense look: banking turns, flips and \
         tumbles are all on screen, but it can be hard to watch for long. (H cycles modes)",
    ),
    (
        Horizon::Level,
        "Level",
        "Keeps the horizon straight using the camera's motion sensors, while the view still follows where you're heading (smoothed).\n\n\
         Best for most footage: riding, driving, skiing, walking. The world stays upright while the view turns with you. (H)",
    ),
    (
        Horizon::Lock,
        "Lock",
        "Keeps the horizon straight and the view pointed in one fixed direction, no matter how the camera turns.\n\nPoint it at a landmark \
         and it stays in frame through turns and spins, while you rotate around inside the picture. Great for showing off rotations and tricks. (H)",
    ),
];

const SMOOTHINGS: [(Smoothing, &str, &str); 5] = [
    (Smoothing::Off, "Off", "No smoothing: the view reacts instantly to every camera movement, including shake."),
    (
        Smoothing::Low,
        "Low",
        "Removes fine jitter and vibration while staying very responsive. Good for fast action where you want to feel every move. The default.",
    ),
    (Smoothing::Medium, "Medium", "Removes the shake from running, bumps and vibration while still following turns closely."),
    (Smoothing::High, "High", "Very smooth, gliding view. Turns are followed gently, with a little delay."),
    (
        Smoothing::Max,
        "Max",
        "Ultra smooth, cinematic camera. Quick turns are followed slowly, so the subject can drift in the frame during sharp moves.",
    ),
];

impl Viewer {
    /// The top bar: the file on the left; Undo / Redo, help, the sidebar
    /// toggle and Export on the right, laid out first so they always fit.
    pub(crate) fn header(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.set_min_height(40.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let busy = self.job.as_ref().is_some_and(|j| !j.is_finished());
                let export = ui
                    .add_enabled(!busy, style::primary_button("Export…"))
                    .on_hover_text("Export the whole video, your segments as one video or separately, or lossless .insv cuts.")
                    .on_disabled_hover_text("An export is running; its progress is in the sidebar.");
                if export.clicked() {
                    self.export.open = true;
                }
                let unavailable = self.photo_unavailable();
                let (w, h) = self.photo_size();
                let ratio = if self.wide { "16:9" } else { "9:16" };
                let photo = ui
                    .add_enabled_ui(unavailable.is_none(), |ui| icons::labeled_button(ui, Icon::Camera, "Photo", false))
                    .inner
                    .on_hover_text(format!(
                        "Save this frame as a {w}×{h} photo of the bright {ratio} area, with the colour look, in the exports folder. (P)"
                    ))
                    .on_disabled_hover_text(unavailable.unwrap_or_default());
                if photo.clicked() {
                    self.save_photo();
                }
                ui.add_space(4.0);
                if icons::button(ui, Icon::Sidebar, 18.0).on_hover_text("Show or hide the sidebar (Tab)").clicked() {
                    self.sidebar = !self.sidebar;
                }
                if icons::button(ui, Icon::Keyboard, 18.0).on_hover_text("Keyboard shortcuts (?)").clicked() {
                    self.help.shortcuts = true;
                }
                ui.add_space(4.0);
                ui.add_enabled_ui(self.edit.can_redo(), |ui| {
                    if icons::button(ui, Icon::Redo, 18.0).on_hover_text(keys("Redo (⇧⌘Z)")).clicked() {
                        self.edit.redo();
                    }
                });
                ui.add_enabled_ui(self.edit.can_undo(), |ui| {
                    if icons::button(ui, Icon::Undo, 18.0)
                        .on_hover_text(keys("Undo the last change to segments, keyframes, music or volumes (⌘Z)"))
                        .clicked()
                    {
                        self.edit.undo();
                    }
                });
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    if icons::button(ui, Icon::Folder, 18.0).on_hover_text("Open another recording (your edit here is saved)").clicked()
                        && let Some(path) = crate::open::pick_recording()
                    {
                        self.request = Some(Request::Open(path));
                    }
                    ui.add_space(4.0);
                    let name = self.file.path.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
                    ui.add(egui::Label::new(style::strong(&name).size(14.0)).truncate()).on_hover_text(self.file.path.display().to_string());
                    let info = format!(
                        "{} · {:.0} fps · {}×{} per lens",
                        style::timecode(self.frame_count as f64 / self.fps),
                        self.fps,
                        self.scene.lens_size,
                        self.scene.lens_size
                    );
                    ui.add(egui::Label::new(egui::RichText::new(info).color(style::TEXT_FAINT)).truncate());
                });
            });
        });
    }

    /// Transport controls and the clip timeline.
    pub(crate) fn transport(&mut self, ui: &mut egui::Ui) {
        let has_sequence = self.layout.1.total > 0;
        ui.horizontal(|ui| {
            ui.set_min_height(44.0);
            if icons::button(ui, Icon::ToStart, 15.0).on_hover_text("Back to the start (Home)").clicked() {
                self.go_to_start();
            }
            if icons::button(ui, Icon::StepBack, 15.0).on_hover_text("Previous frame (←)").clicked() {
                self.step(-1.0);
            }
            let playing = self.playing;
            let tip = match (playing, self.mode) {
                (true, _) => "Pause (Space)",
                (false, Mode::Clip) => "Play the recording (Space)",
                (false, Mode::Sequence) => "Play the sequence: your segments with transitions and music, like the export (Space)",
            };
            if icons::round_button(ui, if playing { Icon::Pause } else { Icon::Play }, 38.0).on_hover_text(tip).clicked() {
                self.toggle_play(self.mode);
            }
            if icons::button(ui, Icon::StepForward, 15.0).on_hover_text("Next frame (→)").clicked() {
                self.step(1.0);
            }
            ui.add_space(10.0);
            let (now, total) = match self.mode {
                Mode::Clip => (self.clock.floor() / self.fps, (self.frame_count - 1) as f64 / self.fps),
                Mode::Sequence => (self.sequence_clock.floor() / self.fps, self.layout.1.total as f64 / self.fps),
            };
            ui.label(egui::RichText::new(style::timecode(now)).monospace().size(14.0).color(style::TEXT));
            ui.label(egui::RichText::new(format!("/ {}", style::timecode(total))).monospace().size(14.0).color(style::TEXT_FAINT));
            ui.add_space(14.0);
            let mut mode = self.mode;
            let clip_tip = "The whole recording.";
            let sequence_tip = keys("Just your segments, joined with transitions and music, exactly as the export will be. (⇧Space plays it)");
            ui.add_enabled_ui(has_sequence, |ui| {
                style::segmented_sized(ui, 190.0, &mut mode, &[(Mode::Clip, "Clip", clip_tip), (Mode::Sequence, "Sequence", &sequence_tip)]);
            })
            .response
            .on_disabled_hover_text("Mark segments with I and O to build a sequence.");
            if mode != self.mode {
                let was_playing = self.playing;
                self.set_playing(false);
                self.set_mode(mode);
                if was_playing {
                    self.set_playing(true);
                }
            }
            ui.add_space(14.0);
            self.keyframe_controls(ui);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(egui::RichText::new(format!("frame {}", self.current_index())).monospace().color(style::TEXT_FAINT))
                    .on_hover_text("Frame number in the recording.");
                if let Some(i) = self.mark_in {
                    ui.label(egui::RichText::new(format!("In at {}  ·  press O to end", style::timecode(i as f64 / self.fps))).color(style::WARN));
                }
            });
        });
        self.clip_track(ui);
    }

    /// The whole recording as a track: segments, lossless lead-ins, the in
    /// mark, keyframes and the playhead. Click or drag to scrub.
    fn clip_track(&mut self, ui: &mut egui::Ui) {
        let (rect, response) = ui.allocate_exact_size(egui::vec2(ui.available_width(), TRACK_HEIGHT), Sense::click_and_drag());
        let last = (self.frame_count - 1).max(1);
        let pad = 8.0;
        let scale = TrackScale { left: rect.left() + pad, width: rect.width() - 2.0 * pad, last };
        let x_of = |frame: f64| scale.x(frame);
        let frame_at = |x: f32| scale.frame(x);

        let (x, frame) = (|f: usize| Some(scale.x(f as f64)), |x: f32| scale.frame(x));
        let keys = Placement { lane: Lane::Clip, rect: rect.expand(2.0), x: &x, frame: &frame };
        let on_keyframe = self.keyframe_input(ui, &response, &keys);
        if let Some(pos) = response.interact_pointer_pos().filter(|_| !on_keyframe) {
            let target = frame_at(pos.x);
            if response.drag_started() || (response.clicked() && !self.scrubbing) {
                self.scrubbing = response.dragged();
                self.set_playing(false);
                self.set_mode(Mode::Clip);
            }
            if response.dragged() || response.clicked() {
                // While dragging, jump between keyframes so every position decodes instantly.
                let track = self.file.video_tracks().next().unwrap();
                let index = if response.dragged() { track.keyframe_before(target) } else { target };
                self.seek(index);
                self.clock = target as f64;
            }
        }
        if response.drag_stopped() && !on_keyframe {
            self.scrubbing = false;
            self.seek(self.clock as usize);
        }

        let painter = ui.painter();
        let bar = egui::Rect::from_x_y_ranges(rect.left() + pad..=rect.right() - pad, rect.center().y - 7.0..=rect.center().y + 7.0);
        painter.rect_filled(bar, CornerRadius::same(4), style::RAISED);
        for s in &self.edit.project.segments {
            let seg = egui::Rect::from_x_y_ranges(x_of(s.start as f64)..=x_of(s.end as f64).max(x_of(s.start as f64) + 2.0), bar.y_range());
            // Lossless cuts start at the keyframe before the in-point: show the extra lead-in.
            let snapped = insv::trim::snapped_start(&self.file, s.start);
            if snapped < s.start {
                let lead = egui::Rect::from_x_y_ranges(x_of(snapped as f64)..=seg.left(), bar.y_range());
                painter.rect_filled(lead, CornerRadius::same(2), style::SEGMENT.gamma_multiply(0.25));
            }
            painter.rect_filled(seg, CornerRadius::same(3), style::SEGMENT.gamma_multiply(0.85));
        }
        if let Some(i) = self.mark_in {
            painter.vline(x_of(i as f64), rect.y_range(), Stroke::new(2.0, style::WARN));
        }
        if let Some(pos) = response.hover_pos().filter(|_| !on_keyframe) {
            let f = frame_at(pos.x);
            painter.vline(x_of(f as f64), bar.y_range(), Stroke::new(1.0, Color32::from_white_alpha(90)));
            response.clone().on_hover_text_at_pointer(format!(
                "{}  ·  frame {f}\nClick or drag to move the playhead. Teal bars are your segments; their faint lead-in is what a lossless .insv cut also has to include (it starts on a video keyframe). Gold diamonds are view keyframes.",
                style::timecode(f as f64 / self.fps)
            ));
        }
        let at = match self.mode {
            Mode::Clip => self.clock,
            Mode::Sequence => self.current_index() as f64,
        };
        let x = x_of(at);
        painter.vline(x, rect.top() + 4.0..=rect.bottom() - 4.0, Stroke::new(2.0, Color32::WHITE));
        painter.circle_filled(egui::pos2(x, rect.top() + 5.0), 4.5, Color32::WHITE);
        self.paint_keyframes(painter, &response, &keys, bar.center().y, 6.0);
    }

    pub(crate) fn go_to_start(&mut self) {
        match self.mode {
            Mode::Clip => self.seek(0),
            Mode::Sequence => self.seek_sequence(0.0),
        }
    }

    /// Moves `step` frames from the frame on screen, or from the one a step
    /// before is still heading to (holding an arrow key steps faster than
    /// frames arrive).
    pub(crate) fn step(&mut self, step: f64) {
        let from = match self.mode {
            Mode::Clip if self.lanes[0].awaiting_seek => self.clock,
            Mode::Clip => self.current_index() as f64,
            Mode::Sequence => self.sequence_clock.floor(),
        };
        self.set_playing(false);
        match self.mode {
            Mode::Clip => self.seek((from + step).max(0.0) as usize),
            Mode::Sequence => self.seek_sequence(from + step),
        }
    }

    /// The sidebar: export progress, then the sections, scrolling.
    pub(crate) fn sidebar(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            ui.add_space(8.0);
            self.export_progress(ui);
            style::section(ui, "Segments", |ui| self.segments(ui));
            if !self.edit.project.segments.is_empty() {
                style::section(ui, "Sequence", |ui| self.sequence_controls(ui));
            }
            style::section(ui, "Audio", |ui| self.audio_controls(ui));
            style::section(ui, "View", |ui| self.view_controls(ui));
            style::section(ui, "Keyframes", |ui| self.keyframes_section(ui));
            style::section(ui, "Motion", |ui| self.motion_controls(ui));
            style::section(ui, "Picture", |ui| self.picture_controls(ui));
        });
    }

    fn segments(&mut self, ui: &mut egui::Ui) {
        let fps = self.fps;
        let time = |frame: usize| style::timecode(frame as f64 / fps);
        ui.horizontal(|ui| {
            let width = (ui.available_width() - ui.spacing().item_spacing.x) / 2.0;
            let size = egui::vec2(width, 30.0);
            if ui.add(egui::Button::new("Mark in   I").min_size(size)).on_hover_text("Start a segment at the current frame.").clicked() {
                self.mark_in = Some(self.current_index());
            }
            if ui
                .add(egui::Button::new("Mark out   O").min_size(size))
                .on_hover_text("End the segment here. Overlapping segments are merged.")
                .clicked()
            {
                self.mark_out();
            }
        });
        let mut remove = None;
        let mut jump = None;
        let segments = &self.edit.project.segments;
        let total: usize = segments.iter().map(|s| s.len()).sum();
        let current = self.current_index();
        for (i, s) in segments.iter().enumerate() {
            let here = s.contains(current);
            egui::Frame::new()
                .fill(if here { style::ACCENT.gamma_multiply(0.22) } else { style::RAISED })
                .corner_radius(CornerRadius::same(6))
                .inner_margin(egui::Margin::symmetric(6, 3))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        if icons::button(ui, Icon::Play, 11.0).on_hover_text("Go to this segment.").clicked() {
                            jump = Some(s.start);
                        }
                        ui.label(style::strong(format!("{}", i + 1)).color(style::SEGMENT));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if icons::button(ui, Icon::Trash, 13.0)
                                .on_hover_text("Remove this segment (Delete removes the one at the playhead).")
                                .clicked()
                            {
                                remove = Some(i);
                            }
                            ui.label(egui::RichText::new(format!("{:.1} s", s.len() as f64 / fps)).color(style::TEXT_WEAK));
                            ui.add(egui::Label::new(egui::RichText::new(format!("{} – {}", time(s.start), time(s.end))).monospace()).truncate());
                        });
                    });
                });
        }
        if segments.is_empty() {
            ui.label(
                egui::RichText::new(
                    "Mark the parts to keep with I and O while watching. They show up here and on the timeline, and play back to back as a sequence.",
                )
                .color(style::TEXT_WEAK),
            );
        } else {
            ui.label(
                egui::RichText::new(format!(
                    "{} segment{} · {}",
                    segments.len(),
                    if segments.len() == 1 { "" } else { "s" },
                    style::timecode(total as f64 / fps)
                ))
                .color(style::TEXT_WEAK),
            );
        }
        if let Some(i) = remove {
            self.edit.change(|p| {
                p.segments.remove(i);
            });
        }
        if let Some(f) = jump {
            self.set_playing(false);
            self.set_mode(Mode::Clip);
            self.seek(f);
        }
    }

    /// The running (or last) export, at the top of the sidebar.
    fn export_progress(&mut self, ui: &mut egui::Ui) {
        let Some(job) = &self.job else { return };
        let mut dismiss = false;
        style::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            if !job.is_finished() {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(style::strong(format!(
                        "{} {}/{}",
                        job.label,
                        (job.segment.load(Ordering::Relaxed) + 1).min(job.segments),
                        job.segments
                    )));
                });
                let fraction = job.fraction();
                ui.add(egui::ProgressBar::new(fraction).fill(style::ACCENT).corner_radius(CornerRadius::same(4)).desired_height(8.0));
                let elapsed = job.started.elapsed().as_secs_f64();
                let eta = if fraction > 0.02 {
                    format!(" · about {} left", style::timecode(elapsed / fraction as f64 - elapsed).split('.').next().unwrap_or(""))
                } else {
                    String::new()
                };
                ui.label(egui::RichText::new(format!("{:.0}%{eta}", fraction * 100.0)).color(style::TEXT_WEAK));
                if ui.button("Cancel").on_hover_text("Stop the export. Videos already finished are kept.").clicked() {
                    job.cancel();
                }
                ui.ctx().request_repaint_after(Duration::from_millis(100));
            } else {
                let failed = job.log.lock().unwrap().iter().any(|l| l.starts_with('✗'));
                ui.label(style::strong(if failed { "Export failed" } else { "Export finished" }).color(if failed {
                    style::DANGER
                } else {
                    style::SUCCESS
                }));
            }
            for line in job.log.lock().unwrap().iter() {
                ui.add(egui::Label::new(egui::RichText::new(line).small().color(style::TEXT_WEAK)).wrap());
            }
            if job.is_finished() {
                ui.horizontal(|ui| {
                    let tip =
                        if cfg!(target_os = "macos") { "Show the exported files in Finder." } else { "Show the exported files in the file manager." };
                    if ui.button("Show files").on_hover_text(tip).clicked() {
                        let opener = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
                        let _ = std::process::Command::new(opener).arg(&job.out_dir).spawn();
                    }
                    dismiss = ui.button("Dismiss").clicked();
                });
            }
        });
        if dismiss {
            self.job = None;
        }
        ui.add_space(6.0);
    }

    fn view_controls(&mut self, ui: &mut egui::Ui) {
        let mut preset = self.view.preset();
        if style::segmented(
            ui,
            &mut preset,
            &[
                (View::NORMAL, "Normal", "A regular flat camera view. Drag to look around, scroll to zoom. (1)"),
                (View::EQUIRECT, "360°", "The whole sphere unwrapped into one flat 2:1 image, the way 360° players store it. (2)"),
                (
                    View::PLANET,
                    "Planet",
                    "Tiny planet: looks straight down and wraps the ground into a little globe. Zoom out for a rounder planet. (3)",
                ),
            ],
        ) {
            self.view = preset;
        }
        if self.view.projection != Projection::Equirect {
            let range = self.view.fov_range();
            style::slider_row(
                ui,
                "Zoom",
                "Field of view: how wide the view is. Lower zooms in, higher shows more of the scene. The mouse wheel also zooms.",
                &mut self.view.fov,
                range,
                "°",
                0,
            );
            let mut depth = self.view.depth * 100.0;
            style::slider_row(
                ui,
                "Depth",
                "How far back the virtual camera sits inside the sphere. 0% is a normal lens with straight lines; 100% is the tiny-planet projection. In between the picture bends like a wider and wider fisheye. Keyframes can move between them.",
                &mut depth,
                0.0..=100.0,
                "%",
                0,
            );
            if depth != self.view.depth * 100.0 {
                self.view = self.view.with_depth(depth / 100.0);
            }
        }
        style::slider_row(
            ui,
            "Tilt",
            "Rotates the picture around the viewing direction, e.g. to tilt it on purpose or straighten a slanted horizon by hand.",
            &mut self.view.roll,
            -180.0..=180.0,
            "°",
            0,
        );
        style::row(ui, "Frame", "The shape of exported videos; the bright area in the view is what they show. (R)", |ui| {
            style::segmented(
                ui,
                &mut self.wide,
                &[
                    (false, "9:16", "Vertical, for phones and short-form video. (R)"),
                    (true, "16:9", "Wide, for TVs, computer screens and video sites. (R)"),
                ],
            );
        });
        // VideoToolbox's frames reach the GPU without copies, so there's nothing to save there.
        if cfg!(not(target_os = "macos")) {
            let mut playback = self.playback;
            style::row(ui, "Playback", "The resolution of the picture while it plays. Paused, and in exports, it's always full.", |ui| {
                style::segmented(
                    ui,
                    &mut playback,
                    &[
                        (Resolution::Half, "Half", "Plays at half resolution, with a fraction of the CPU. Pause for the full picture."),
                        (Resolution::Full, "Full", "Plays at full resolution: sharper, but takes several times the CPU."),
                    ],
                );
            });
            if playback != self.playback {
                self.set_playback_resolution(playback);
            }
        }
        ui.horizontal(|ui| {
            if ui.button("Reset view").on_hover_text("Back to the default direction, zoom, depth and tilt.").clicked() {
                self.view = self.view.preset();
            }
            ui.checkbox(&mut self.show_stats, "Performance").on_hover_text("Show playback statistics in the corner of the view.");
        });
    }

    fn motion_controls(&mut self, ui: &mut egui::Ui) {
        ui.add_enabled_ui(self.scene.stabilizer.is_some(), |ui| {
            let about = "How the view handles the camera tilting and turning. (H cycles)";
            style::combo_row(ui, "horizon", "Horizon", about, &mut self.horizon, &HORIZONS);
        })
        .response
        .on_disabled_hover_text("This file has no motion-sensor data, so the horizon can't be levelled.");
        ui.add_enabled_ui(self.smoothing_applies(), |ui| {
            let about = "Smooths out camera shake (from running, rough ground, wind or vibration) using the motion sensors. \
                         Higher settings are calmer but follow deliberate turns more slowly. (S cycles)";
            style::combo_row(ui, "smoothing", "Stabilization", about, &mut self.smoothing, &SMOOTHINGS);
        })
        .response
        .on_disabled_hover_text(if self.scene.stabilizer.is_none() {
            "This file has no motion-sensor data, so it can't be stabilized."
        } else {
            "Horizon Lock already keeps the view completely still, so there is nothing left to smooth."
        });
    }

    fn picture_controls(&mut self, ui: &mut egui::Ui) {
        let filters: Vec<(Filter, &str, &str)> = Filter::ALL.iter().map(|&f| (f, f.name(), f.about())).collect();
        style::combo_row(
            ui,
            "filter",
            "Colour",
            "Colour look for exported videos, previewed here. Lossless .insv exports are never changed.",
            &mut self.filter,
            &filters,
        );
        if self.filter != Filter::None {
            let mut percent = self.filter_strength * 100.0;
            style::slider_row(ui, "Strength", "Blend between the original colours (0%) and the full look (100%).", &mut percent, 0.0..=100.0, "%", 0);
            self.filter_strength = percent / 100.0;
        }
    }
}
