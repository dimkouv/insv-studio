//! The Export dialog: what to export (the whole video, the segments joined
//! or one by one, or lossless .insv cuts) and, for videos, size, quality,
//! frame rate, rendering and transitions. Settings are kept between openings.

use std::path::{Path, PathBuf};

use eframe::egui;
use insv_decode::encode::Codec;
use insv_export::{Quality, Transition, VideoSettings};

use crate::{edit::Segment, jobs, style};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Target {
    /// The whole recording as one video.
    Whole,
    /// The segments joined into one video.
    Joined,
    /// One video per segment.
    Sequences,
    /// Lossless .insv per segment.
    Insv,
}

/// Output size.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Size {
    Hd,
    Qhd,
    Uhd,
}

impl Size {
    /// Width × height, vertical unless `wide`.
    fn dimensions(self, wide: bool) -> (u32, u32) {
        let (w, h) = match self {
            Size::Hd => (1080, 1920),
            Size::Qhd => (1440, 2560),
            Size::Uhd => (2160, 3840),
        };
        if wide { (h, w) } else { (w, h) }
    }
}

pub struct ExportDialog {
    pub open: bool,
    target: Target,
    size: Size,
    quality: Quality,
    codec: Codec,
    /// Keep high-frame-rate clips at their full rate (else at most 60 fps).
    full_rate: bool,
    supersample: bool,
    enhance: bool,
    /// Folder chosen with "Change…"; `None`: next to the recording.
    folder: Option<PathBuf>,
    /// Whether the recording's folder is writable (checked when the dialog opens).
    source_writable: Option<(PathBuf, bool)>,
    /// The target was chosen by the user (not defaulted from the segments).
    target_chosen: bool,
}

/// The soundtrack's state, as far as exporting is concerned.
pub enum MusicStatus {
    None,
    Ready(String),
    Loading,
    Missing,
}

impl Default for ExportDialog {
    fn default() -> Self {
        Self {
            open: false,
            target: Target::Joined,
            size: Size::Hd,
            quality: Quality::High,
            codec: Codec::H264,
            full_rate: false,
            supersample: true,
            enhance: true,
            folder: None,
            source_writable: None,
            target_chosen: false,
        }
    }
}

/// What the dialog needs to know about the recording.
pub struct Source<'a> {
    pub path: &'a Path,
    pub segments: &'a [Segment],
    pub fps: f64,
    /// Length of the recording in frames.
    pub frames: usize,
    /// Length of the sequence (segments joined) in frames.
    pub sequence_frames: usize,
}

impl ExportDialog {
    /// Shows the dialog if open. Returns the job to start and the folder it
    /// saves into when the user confirms. `base` carries the current view,
    /// horizon, stabilization and colour; `transition` (kind, seconds) is the
    /// project's and edited in place.
    pub fn show(
        &mut self,
        ctx: &egui::Context,
        src: Source<'_>,
        base: VideoSettings,
        transition: &mut (Transition, f32),
        music: MusicStatus,
    ) -> Option<(jobs::Kind, PathBuf)> {
        if !self.open {
            self.source_writable = None;
            return None;
        }
        let has_segments = !src.segments.is_empty();
        if !has_segments {
            self.target = Target::Whole;
        } else if !self.target_chosen && self.target == Target::Whole {
            self.target = Target::Joined;
        }
        let mut start = None;
        let frame = egui::Frame::popup(&ctx.style_of(egui::Theme::Dark)).inner_margin(egui::Margin::same(20));
        let modal = egui::Modal::new(egui::Id::unique("export dialog")).frame(frame).show(ctx, |ui| {
            ui.set_width(500.0);
            ui.heading("Export");
            ui.add_space(10.0);
            // The options scroll when the window is short; the footer stays put.
            let max_height = (ctx.content_rect().height() - 230.0).max(160.0);
            egui::ScrollArea::vertical()
                .max_height(max_height)
                .auto_shrink([false, true])
                .show(ui, |ui| self.options(ui, &src, &base, transition, &music));
            ui.add_space(8.0);
            self.folder_row(ui, src.path);
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                if self.target != Target::Insv {
                    let (w, h) = self.size.dimensions(false);
                    let out_fps = src.fps / self.frame_step(src.fps) as f64;
                    let mb = self.quality.bitrate(w, h, out_fps) as f64 / 8.0 * self.seconds(&src) / 1e6;
                    let size = if mb >= 1000.0 { format!("{:.1} GB", mb / 1000.0) } else { format!("{mb:.0} MB") };
                    ui.label(egui::RichText::new(format!("≈ {size}")).color(style::TEXT_WEAK));
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let loading = matches!(music, MusicStatus::Loading) && matches!(self.target, Target::Joined | Target::Sequences);
                    let export =
                        ui.add_enabled(!loading, style::primary_button("Export")).on_disabled_hover_text("Waiting for the song to finish loading.");
                    if export.clicked() {
                        start = Some((self.job(base, src.fps, *transition, has_segments), self.out_dir(src.path)));
                    }
                    if ui.button("Cancel").clicked() {
                        self.open = false;
                    }
                });
            });
        });
        if modal.should_close() || start.is_some() {
            self.open = false;
        }
        start
    }

    /// The scrolling part: what to export and how.
    fn options(&mut self, ui: &mut egui::Ui, src: &Source<'_>, base: &VideoSettings, transition: &mut (Transition, f32), music: &MusicStatus) {
        let wide = base.width > base.height;
        let ratio = if wide { "16:9" } else { "9:16" };
        self.targets(ui, src, ratio);
        if src.segments.is_empty() {
            ui.label(egui::RichText::new("Mark segments with I and O to export just the best parts.").color(style::TEXT_FAINT));
        }
        if self.target == Target::Insv {
            return;
        }
        ui.add_space(8.0);
        self.video_options(ui, src.fps, wide);
        if self.target == Target::Joined {
            transition_rows(ui, transition);
        }
        ui.add_space(2.0);
        ui.label(egui::RichText::new(self.notes(base, music, ratio)).color(style::TEXT_FAINT).small());
    }

    /// A card per export target.
    fn targets(&mut self, ui: &mut egui::Ui, src: &Source<'_>, ratio: &str) {
        let has_segments = !src.segments.is_empty();
        let count = src.segments.len();
        let plural = if count == 1 { "" } else { "s" };
        let time = |frames: usize| style::timecode(frames as f64 / src.fps);
        let segments = src.segments.iter().map(|s| s.len()).sum();
        let options = [
            (Target::Whole, "Whole video", format!("The entire recording ({}) as one {ratio} video with its own sound.", time(src.frames)), true),
            (
                Target::Joined,
                "Segments, joined",
                format!(
                    "Your {count} segment{plural} back to back ({}) as one {ratio} video, with transitions and music.",
                    time(src.sequence_frames)
                ),
                has_segments,
            ),
            (
                Target::Sequences,
                "Segments, one video each",
                format!("A separate {ratio} video for each of the {count} segment{plural} ({} in total).", time(segments)),
                has_segments,
            ),
            (
                Target::Insv,
                "Lossless .insv cuts",
                "Exact copies of each segment that stay fully editable in 360° software. No re-encoding; each starts up to 2 s early, on a keyframe."
                    .to_string(),
                has_segments,
            ),
        ];
        for (target, title, about, enabled) in options {
            if self.target_card(ui, target, title, &about, enabled) {
                self.target = target;
                self.target_chosen = true;
            }
        }
    }

    /// Where the framing comes from, and the colour and music the videos get.
    fn notes(&self, base: &VideoSettings, music: &MusicStatus, ratio: &str) -> String {
        let mut notes = vec![match base.keyframes.len() {
            0 => format!("Framing, horizon and stabilization come from the current view (the bright {ratio} area)"),
            n => format!(
                "The framing follows your {n} keyframe{}; horizon and stabilization come from the current settings",
                if n == 1 { "" } else { "s" }
            ),
        }];
        if base.filter != insv_render::Filter::None {
            notes.push(format!("{} colour ({:.0}%)", base.filter.name(), base.filter_strength * 100.0));
        }
        match (music, self.target) {
            (MusicStatus::Ready(name), Target::Joined | Target::Sequences) => notes.push(format!("music: {name}")),
            (MusicStatus::Missing, Target::Joined | Target::Sequences) => notes.push("the song file is missing, so no music".into()),
            _ => {}
        }
        notes.join(" · ") + "."
    }

    /// Length of what the current target exports, in seconds.
    fn seconds(&self, src: &Source<'_>) -> f64 {
        let frames = match self.target {
            Target::Whole => src.frames,
            Target::Joined => src.sequence_frames,
            Target::Sequences | Target::Insv => src.segments.iter().map(|s| s.len()).sum(),
        };
        frames as f64 / src.fps
    }

    /// A selectable card for one export target; `true` when clicked.
    fn target_card(&self, ui: &mut egui::Ui, target: Target, title: &str, about: &str, enabled: bool) -> bool {
        let selected = self.target == target;
        let response = ui
            .add_enabled_ui(enabled, |ui| {
                egui::Frame::new()
                    .fill(if selected { style::ACCENT.gamma_multiply(0.18) } else { style::RAISED })
                    .stroke(egui::Stroke::new(1.0, if selected { style::ACCENT } else { style::RAISED }))
                    .corner_radius(egui::CornerRadius::same(8))
                    .inner_margin(egui::Margin::symmetric(12, 8))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            let (dot, _) = ui.allocate_exact_size(egui::vec2(14.0, 14.0), egui::Sense::hover());
                            ui.painter().circle_stroke(
                                dot.center(),
                                6.0,
                                egui::Stroke::new(1.5, if selected { style::ACCENT } else { style::TEXT_FAINT }),
                            );
                            if selected {
                                ui.painter().circle_filled(dot.center(), 3.5, style::ACCENT);
                            }
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 1.0;
                                ui.label(style::strong(title).color(if enabled { style::TEXT } else { style::TEXT_FAINT }));
                                ui.label(egui::RichText::new(about).small().color(if enabled { style::TEXT_WEAK } else { style::TEXT_FAINT }));
                            });
                        });
                    })
                    .response
            })
            .inner;
        let clicked = enabled && ui.interact(response.rect, ui.scope_id().with(("target", target as u8)), egui::Sense::click()).clicked();
        ui.add_space(2.0);
        clicked
    }

    /// The frame step for `fps`: at most 60 fps unless full rate is chosen.
    fn frame_step(&self, fps: f64) -> usize {
        if self.full_rate { 1 } else { insv_export::frame_step_for(fps) }
    }

    /// Where exports go: the chosen folder, else the recording's folder when
    /// it's writable (e.g. not a read-only card), else the user's Videos folder.
    fn base_dir(&mut self, source: &Path) -> PathBuf {
        if let Some(folder) = &self.folder {
            return folder.clone();
        }
        let dir = source.parent().map(PathBuf::from).unwrap_or_default();
        let writable = match &self.source_writable {
            Some((d, w)) if *d == dir => *w,
            _ => {
                let w = writable(&dir);
                self.source_writable = Some((dir.clone(), w));
                w
            }
        };
        if writable { dir } else { videos_dir().join("INSV Studio") }
    }

    fn out_dir(&mut self, source: &Path) -> PathBuf {
        if self.target == Target::Insv { self.base_dir(source).join("trimmed") } else { self.exports_dir(source) }
    }

    /// Where rendered videos and photos go.
    pub fn exports_dir(&mut self, source: &Path) -> PathBuf {
        self.base_dir(source).join("exports")
    }

    fn folder_row(&mut self, ui: &mut egui::Ui, source: &Path) {
        let out = self.out_dir(source);
        style::row(ui, "Save to", "The folder the files are written to.", |ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("Change…").on_hover_text("Choose the folder exports are saved in.").clicked()
                    && let Some(folder) = rfd::FileDialog::new().set_title("Save exports in").set_directory(self.base_dir(source)).pick_folder()
                {
                    self.folder = Some(folder);
                }
                if self.folder.is_some() && ui.button("Reset").on_hover_text("Save next to the recording again.").clicked() {
                    self.folder = None;
                }
                ui.add(egui::Label::new(egui::RichText::new(out.display().to_string()).color(style::TEXT_WEAK)).truncate())
                    .on_hover_text(out.display().to_string());
            });
        });
    }

    fn video_options(&mut self, ui: &mut egui::Ui, fps: f64, wide: bool) {
        let dimensions = |s: Size| {
            let (w, h) = s.dimensions(wide);
            format!("{w}×{h}")
        };
        let hd_about = format!("Full HD ({}): what most platforms and screens play. Fastest. Recommended.", dimensions(Size::Hd));
        let qhd_about = format!("2.5K ({}): extra sharpness where platforms keep it.", dimensions(Size::Qhd));
        let uhd_about = format!("4K ({}): maximum detail; slowest and biggest.", dimensions(Size::Uhd));
        style::row(ui, "Size", "Output size. Bigger keeps more detail but takes longer and makes bigger files.", |ui| {
            style::segmented(ui, &mut self.size, &[(Size::Hd, "1080p", &hd_about), (Size::Qhd, "1440p", &qhd_about), (Size::Uhd, "4K", &uhd_about)]);
        });
        let (w, h) = self.size.dimensions(wide);
        let out_fps = fps / self.frame_step(fps) as f64;
        let mbps = |q: Quality| q.bitrate(w, h, out_fps) as f64 / 1e6;
        let (standard, high, max) = (
            format!("Small files (≈{:.0} Mbit/s). Fine on phones; fine detail may smear.", mbps(Quality::Standard)),
            format!("Clean detail in foliage, water and snow (≈{:.0} Mbit/s). Recommended.", mbps(Quality::High)),
            format!("Near-lossless master (≈{:.0} Mbit/s), for archiving or further editing.", mbps(Quality::Max)),
        );
        style::row(ui, "Quality", "Encoder bitrate: more keeps finer detail but makes bigger files.", |ui| {
            style::segmented(
                ui,
                &mut self.quality,
                &[(Quality::Standard, "Standard", &standard), (Quality::High, "High", &high), (Quality::Max, "Max", &max)],
            );
        });
        style::row(ui, "Format", "Video compression format.", |ui| {
            style::segmented(
                ui,
                &mut self.codec,
                &[
                    (Codec::H264, "H.264", "Plays everywhere. Recommended."),
                    (Codec::Hevc, "HEVC", "Same quality in about half the size, but not every app or platform accepts it."),
                ],
            );
        });
        let step = insv_export::frame_step_for(fps);
        if step > 1 {
            let (reduced, full) = (format!("{:.0} fps", fps / step as f64), format!("{fps:.0} fps"));
            style::row(ui, "Frame rate", "Frames per second of the video.", |ui| {
                style::segmented(ui, &mut self.full_rate, &[(false, &reduced, REDUCED_RATE_ABOUT), (true, &full, FULL_RATE_ABOUT)]);
            });
        }
        style::row(ui, "Rendering", "Extra rendering work for a cleaner picture.", |ui| {
            ui.checkbox(&mut self.supersample, "Supersampling").on_hover_text(
                "Renders every pixel from 4 samples of the sphere: removes shimmering on fine detail (grass, wires, thin edges) and smooths the lens seam.",
            );
            ui.checkbox(&mut self.enhance, "Enhance").on_hover_text(
                "Contrast-adaptive sharpening (crisp detail without halos or boosted noise) plus a light vibrance and contrast lift for the flat look of 360° footage.",
            );
        });
    }

    /// The export to run; without segments only the whole video makes sense.
    pub fn job(&self, base: VideoSettings, fps: f64, (transition, transition_s): (Transition, f32), has_segments: bool) -> jobs::Kind {
        let (width, height) = self.size.dimensions(base.width > base.height);
        let frame_step = self.frame_step(fps);
        let settings = VideoSettings {
            width,
            height,
            codec: self.codec,
            bitrate: self.quality.bitrate(width, height, fps / frame_step as f64),
            supersample: self.supersample,
            enhance: self.enhance,
            transition,
            transition_s,
            frame_step,
            ..base
        };
        let target = if has_segments { self.target } else { Target::Whole };
        match target {
            Target::Whole => jobs::Kind::Whole(VideoSettings { transition: Transition::Cut, ..settings }),
            Target::Insv => jobs::Kind::Insv,
            Target::Sequences => jobs::Kind::Video(settings),
            Target::Joined => jobs::Kind::MergedVideo(settings),
        }
    }
}

const REDUCED_RATE_ABOUT: &str =
    "Plays at normal speed with every other frame (or fewer) dropped: what most platforms show, as they top out at 60 fps. Recommended.";
const FULL_RATE_ABOUT: &str = "Every frame of the recording: smoothest, e.g. for slowing down later in another editor. Bigger, slower to export, and many platforms convert it down.";

/// Transition lengths in seconds, and what the setting does.
pub const TRANSITION_LENGTHS: std::ops::RangeInclusive<f32> = 0.2..=2.0;
pub const TRANSITION_LENGTH_ABOUT: &str = "Length of each transition. Short segments limit it to half their length.";

const TRANSITIONS: [(Transition, &str, &str); 3] = [
    (Transition::Cut, "Cut", "Hard cut: the next segment starts immediately."),
    (
        Transition::Crossfade,
        "Crossfade",
        "The end of one segment dissolves into the start of the next, sound included (they overlap, so the sequence gets slightly shorter).",
    ),
    (
        Transition::FadeBlack,
        "Fade through black",
        "Picture and camera sound fade out to black, then back in. Calm, chapter-like. The music keeps playing.",
    ),
];

/// Transition kind and length rows (the dialog and the sidebar's Sequence section).
pub fn transition_rows(ui: &mut egui::Ui, (kind, seconds): &mut (Transition, f32)) {
    style::combo_row(ui, "transition", "Transition", "How one segment gives way to the next.", kind, &TRANSITIONS);
    if *kind != Transition::Cut {
        style::slider_row(ui, "Duration", TRANSITION_LENGTH_ABOUT, seconds, TRANSITION_LENGTHS, " s", 1);
    }
}

/// The transition dropdown alone, filling the available width.
pub fn transition_combo(ui: &mut egui::Ui, kind: &mut Transition) {
    let (name, tip) = TRANSITIONS.iter().find(|t| t.0 == *kind).map_or(("", ""), |t| (t.1, t.2));
    egui::ComboBox::from_id_salt("sequence transition")
        .width(ui.available_width())
        .selected_text(name)
        .show_ui(ui, |ui| {
            for &(value, name, tip) in &TRANSITIONS {
                ui.selectable_value(kind, value, name).on_hover_text(tip);
            }
        })
        .response
        .on_hover_text(tip);
}

/// Whether files can be created in `dir` (permissions, read-only mounts).
fn writable(dir: &Path) -> bool {
    let probe = dir.join(format!(".insv-studio-write-test-{}", std::process::id()));
    match std::fs::OpenOptions::new().write(true).create_new(true).open(&probe) {
        Ok(_) => {
            let _ = std::fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

/// The user's Videos folder (XDG user dirs), or ~/Videos.
fn videos_dir() -> PathBuf {
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    if let Ok(dirs) = std::fs::read_to_string(home.join(".config/user-dirs.dirs"))
        && let Some(line) = dirs.lines().find(|l| l.starts_with("XDG_VIDEOS_DIR="))
    {
        let value = line["XDG_VIDEOS_DIR=".len()..].trim_matches('"');
        let path = value.replacen("$HOME", &home.to_string_lossy(), 1);
        if !path.is_empty() {
            return PathBuf::from(path);
        }
    }
    home.join("Videos")
}
