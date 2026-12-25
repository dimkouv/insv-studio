//! Real-time 360° viewer for Insta360 `.insv` files.
//!
//! Space: play/pause the clip · ⇧Space: play/pause the sequence · ←/→: step
//! frame · 1/2/3: perspective / equirect / tiny planet · H: cycle horizon
//! off / level / lock · S: cycle stabilization · R: export frame 9:16 / 16:9 ·
//! I/O: mark segment in/out · Delete: remove segment at playhead ·
//! K / ⇧K: add / remove keyframe · ⇧← / ⇧→: previous / next keyframe ·
//! P: save a photo · ⌘Z / ⇧⌘Z: undo / redo · Tab: sidebar · drag: look
//! around · scroll: zoom.

mod app;
mod edit;
mod editor_ui;
mod export_dialog;
mod help;
mod icons;
mod jobs;
mod keyframe_ui;
mod lane;
mod music;
mod open;
mod prefs;
mod render;
mod snapshot;
mod style;
mod timeline;

use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
    },
    time::{Duration, Instant},
};

use edit::Edit;
use eframe::egui::{self, Color32, Key, Sense};
use insv::{
    Insv,
    motion::{Horizon, Smoothing},
};
use insv_audio::{camera::CameraAudio, mix::Program, output::Output};
use insv_decode::Resolution;
use insv_export::{Layout, Soundtrack, VideoSettings};
use insv_render::{Filter, Projection, Scene, View};
use jobs::Job;
use lane::Lane;
use render::{LaneDraw, ViewCallback};

/// Shortcut text as this platform writes it: the ⌘ / ⌥ / ⇧ glyphs on macOS,
/// Ctrl / Alt / Shift elsewhere (where egui's command modifier is Ctrl).
fn keys(text: &str) -> String {
    if cfg!(target_os = "macos") {
        text.to_string()
    } else {
        text.replace("⇧⌘", "Ctrl+Shift+").replace("⌘Z", "Ctrl+Z").replace('⌘', "Ctrl").replace('⌥', "Alt").replace('⇧', "Shift+")
    }
}

/// The sidebar's width when first shown, and the widths it can be dragged to.
const SIDEBAR_WIDTH: f32 = 330.0;
const SIDEBAR_WIDTHS: std::ops::RangeInclusive<f32> = 280.0..=520.0;

/// Photo sizes: 4K, the largest export size.
const PHOTO_TALL: (u32, u32) = (2160, 3840);
const PHOTO_WIDE: (u32, u32) = (3840, 2160);

/// Without audio output, let the clock run at most this many frames ahead of
/// the decoder before slowing playback down to decoder speed.
const MAX_CLOCK_LEAD: f64 = 3.0;

/// The lenses couldn't be lined up from the footage.
const SEAM_NOTICE: &str = "The two lenses couldn't be lined up from this recording's picture, so the seam between them may show. \
     That's normal when there's little detail along the seam; if the picture is clearly broken there, please report it with your camera model.";
/// Decoding is slower than the clip, on the CPU or in hardware.
const SLOW_CPU_NOTICE: &str = "Playback skips ahead because this computer decodes the video on the CPU, which is too slow for this recording. \
     A VAAPI driver for your graphics card makes it smooth: see Troubleshooting in the README. Exports aren't affected.";
const SLOW_GPU_NOTICE: &str = "Playback skips ahead because this computer can't decode this recording in real time. Exports aren't affected.";

/// Shown in `--version` and the window title.
use insv::VERSION;
/// Desktop application ID (matches the .desktop file and icon names).
const APP_ID: &str = "io.github.dimkouv.InsvStudio";
const USAGE: &str = "usage: insv-studio [file.insv] [--snapshot out.png [--frame N] [--mode perspective|equirect|planet] [--horizon off|level|lock] [--smoothing off|low|medium|high|max] [--supersample] [--enhance] [--filter NAME] [--size WxH] [--fov DEG] [--depth 0..1]]";

fn main() -> eframe::Result {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!("INSV Studio {VERSION}: view, cut and export Insta360 .insv 360° video\n\n{USAGE}\n\nWithout a file, shows the start screen.");
        return Ok(());
    }
    if args.iter().any(|a| a == "-V" || a == "--version") {
        println!("insv-studio {VERSION}");
        return Ok(());
    }
    let path = args.first().filter(|a| !a.starts_with('-')).cloned();
    let flag = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1));
    if let Some(out) = flag("--snapshot") {
        let Some(path) = path.clone() else {
            eprintln!("{USAGE}");
            std::process::exit(2);
        };
        let frame = flag("--frame").map_or(Ok(0), |f| f.parse()).unwrap_or_else(|_| {
            eprintln!("{USAGE}");
            std::process::exit(2)
        });
        let (mut view, mut size) = match flag("--mode").map(String::as_str) {
            None | Some("perspective") => (View::NORMAL, (1920, 1080)),
            Some("equirect") => (View::EQUIRECT, (3840, 1920)),
            Some("planet") => (View::PLANET, (1080, 1080)),
            Some(m) => {
                eprintln!("unknown mode {m}\n{USAGE}");
                std::process::exit(2)
            }
        };
        let horizon = match flag("--horizon").map(String::as_str) {
            None | Some("off") => Horizon::Off,
            Some("level") => Horizon::Level,
            Some("lock") => Horizon::Lock,
            Some(h) => {
                eprintln!("unknown horizon mode {h}\n{USAGE}");
                std::process::exit(2)
            }
        };
        let smoothing = match flag("--smoothing") {
            None => Smoothing::default(),
            Some(s) => Smoothing::from_name(s).unwrap_or_else(|| {
                eprintln!("unknown smoothing {s}\n{USAGE}");
                std::process::exit(2)
            }),
        };
        if let Some((w, h)) = flag("--size").and_then(|s| s.split_once('x')) {
            size = (w.parse().unwrap_or(size.0), h.parse().unwrap_or(size.1));
        }
        if let Some(fov) = flag("--fov").and_then(|f| f.parse().ok()) {
            view.fov = fov;
        }
        if let Some(depth) = flag("--depth").and_then(|d| d.parse::<f32>().ok()) {
            view.depth = depth.clamp(0.0, 1.0);
        }
        if let Err(e) = snapshot::run(
            &path,
            out.as_ref(),
            snapshot::Options {
                frame,
                view,
                horizon,
                smoothing,
                supersample: args.iter().any(|a| a == "--supersample"),
                enhance: args.iter().any(|a| a == "--enhance"),
                filter: match flag("--filter") {
                    None => Filter::None,
                    Some(f) => Filter::from_key(f).unwrap_or_else(|| {
                        eprintln!("unknown filter {f}\n{USAGE}");
                        std::process::exit(2)
                    }),
                },
                size,
            },
        ) {
            eprintln!("error: {e:#}");
            std::process::exit(1);
        }
        return Ok(());
    }
    let options = eframe::NativeOptions {
        renderer: eframe::Renderer::Wgpu,
        viewport: egui::ViewportBuilder::default()
            // `INSV_UI_SIZE=WxH` (with INSV_UI_SCREENSHOT) checks the layout at a given size.
            .with_inner_size(
                std::env::var("INSV_UI_SIZE")
                    .ok()
                    .and_then(|s| s.split_once('x').and_then(|(w, h)| Some([w.parse().ok()?, h.parse().ok()?])))
                    .unwrap_or([1400.0, 860.0]),
            )
            .with_maximized(std::env::var("INSV_UI_SIZE").as_deref() == Ok("max"))
            .with_min_inner_size([760.0, 480.0])
            .with_app_id(APP_ID)
            .with_icon(eframe::icon_data::from_png_bytes(include_bytes!("../../../assets/logo.png")).unwrap_or_default())
            .with_title(window_title(None)),
        ..Default::default()
    };
    let path = path.map(PathBuf::from);
    eframe::run_native(
        "INSV Studio",
        options,
        Box::new(move |cc| Ok(Box::new(app::App::new(cc, path).map_err(|e| -> Box<dyn std::error::Error + Send + Sync> { e.into() })?))),
    )
}

fn window_title(path: Option<&Path>) -> String {
    match path.and_then(|p| p.file_name()) {
        Some(name) => format!("{} — INSV Studio", name.to_string_lossy()),
        None => "INSV Studio".into(),
    }
}

#[derive(Default)]
struct Stats {
    shown: u32,
    window_start: Option<Instant>,
    video_fps: f32,
    decode_ms: f32,
}

/// What the play head moves through.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    /// The whole source clip.
    Clip,
    /// The segments back to back, with transitions and music: the export.
    Sequence,
}

struct Viewer {
    file: Arc<Insv>,
    /// Lane 0 plays the clip; sequence playback alternates segments between both.
    lanes: Vec<Lane>,
    frame_count: usize,
    fps: f64,
    /// Shared with exports, which render with it too.
    scene: Arc<Scene>,
    srgb: bool,
    horizon: Horizon,
    smoothing: Smoothing,
    filter: Filter,
    filter_strength: f32,

    mode: Mode,
    playing: bool,
    /// The resolution of the picture while playing (paused, it's always full).
    playback: Resolution,
    /// Clip position in source frames.
    clock: f64,
    /// Sequence position in output frames.
    sequence_clock: f64,
    scrubbing: bool,

    audio: Option<Output>,
    /// Project revision the playing program was built from.
    audio_revision: u64,
    /// Sound waits for the picture after a seek, so they start together.
    audio_waiting: bool,
    music: music::SongSlot,

    /// The view on screen. With keyframes it follows them, except for a
    /// change made by hand at a frame without a keyframe (see `loose`).
    view: View,
    /// Source frame where the view was changed by hand away from the
    /// keyframes; it's kept until the playhead moves, unless keyed with K.
    loose: Option<usize>,
    /// A keyframe whose view is being changed by hand (one undo step), and
    /// when that last happened.
    key_edit: Option<(usize, Instant)>,
    /// Keyframe drags and menus on the timelines.
    keys: keyframe_ui::KeyState,
    /// Export frame: vertical 9:16 or wide 16:9.
    wide: bool,
    edit: Edit,
    layout: (u64, Layout),
    mark_in: Option<usize>,
    job: Option<Job>,
    export: export_dialog::ExportDialog,
    timeline: timeline::TimelineState,
    stats: Stats,
    upload_us: Arc<AtomicU32>,
    error: Option<String>,
    /// Things worth knowing about this recording or computer, shown until dismissed.
    notices: Vec<&'static str>,
    /// Whether slow decoding has been reported (once per recording).
    reported_slow: bool,
    ui_test: Option<UiTest>,
    /// Whether the controls sidebar is shown.
    sidebar: bool,
    /// Its width, as last set by the user (kept between runs).
    sidebar_width: f32,
    /// Performance overlay in the viewport corner.
    show_stats: bool,
    /// For the app shell: open another file.
    request: Option<app::Request>,
    help: help::Help,
}

/// For checking the UI without a screen: `INSV_UI_SCREENSHOT=out.png`
/// saves a screenshot after `INSV_UI_AFTER_MS` (default 3000) and quits;
/// `INSV_UI_PLAY=clip|sequence` starts playback first, `INSV_UI_WIDE=1` starts
/// in the 16:9 export frame, `INSV_UI_DIALOG=export` opens the export dialog,
/// `INSV_UI_FRAME=N` shows frame N, `INSV_UI_EXPORT=dir` exports first.
struct UiTest {
    path: PathBuf,
    after: Duration,
    play: Option<Mode>,
    started: Instant,
    requested: bool,
    /// `INSV_UI_FRAME`: frame to show first.
    frame: Option<usize>,
    /// `INSV_UI_EXPORT=dir`: export the segments as one video with the dialog's
    /// defaults into `dir`, then take the screenshot.
    export: Option<PathBuf>,
    exporting: bool,
}

impl UiTest {
    fn from_env() -> Option<Self> {
        let path = std::env::var_os("INSV_UI_SCREENSHOT")?.into();
        let after = std::env::var("INSV_UI_AFTER_MS").ok().and_then(|s| s.parse().ok()).unwrap_or(3000);
        let play = match std::env::var("INSV_UI_PLAY").as_deref() {
            Ok("clip") => Some(Mode::Clip),
            Ok("sequence") => Some(Mode::Sequence),
            _ => None,
        };
        let frame = std::env::var("INSV_UI_FRAME").ok().and_then(|f| f.parse().ok());
        let export = std::env::var_os("INSV_UI_EXPORT").map(PathBuf::from);
        Some(Self { path, after: Duration::from_millis(after), play, started: Instant::now(), requested: false, frame, export, exporting: false })
    }
}

impl Viewer {
    /// The editor for `file`, already opened and calibrated.
    fn new(rs: &eframe::egui_wgpu::RenderState, file: Arc<Insv>, scene: Scene) -> anyhow::Result<Self> {
        let srgb = render::install(rs, scene.lens_size);
        let playback = prefs::playback_resolution();
        let lane = Lane::new(file.clone(), playback)?;
        let (frame_count, fps) = (lane.player.frame_count, lane.player.fps);
        let camera_audio = CameraAudio::new(&file).unwrap_or_else(|e| {
            eprintln!("camera audio: {e:#}");
            None
        });
        let audio = Output::new(camera_audio).map_err(|e| eprintln!("audio output: {e:#}")).ok();
        let edit = Edit::load(file.path.clone());
        let layout = (u64::MAX, Layout::new(&[], Default::default(), 0));

        let view = View::NORMAL;
        let notices = if scene.seam_fitted { vec![] } else { vec![SEAM_NOTICE] };
        let mut viewer = Self {
            file: file.clone(),
            lanes: vec![lane],
            frame_count,
            fps,
            scene: Arc::new(scene),
            srgb,
            horizon: Horizon::Off,
            smoothing: Smoothing::default(),
            filter: Filter::None,
            filter_strength: 1.0,
            mode: Mode::Clip,
            playing: false,
            playback,
            clock: 0.0,
            sequence_clock: 0.0,
            scrubbing: false,
            audio,
            audio_revision: 0,
            audio_waiting: false,
            music: Default::default(),
            view,
            loose: None,
            key_edit: None,
            keys: Default::default(),
            wide: false,
            edit,
            layout,
            mark_in: None,
            job: None,
            export: Default::default(),
            timeline: Default::default(),
            stats: Stats::default(),
            upload_us: Arc::default(),
            error: None,
            notices,
            reported_slow: false,
            ui_test: UiTest::from_env(),
            sidebar: true,
            sidebar_width: prefs::sidebar_width().map_or(SIDEBAR_WIDTH, |w| w.clamp(*SIDEBAR_WIDTHS.start(), *SIDEBAR_WIDTHS.end())),
            show_stats: false,
            request: None,
            help: Default::default(),
        };
        viewer.wide = std::env::var_os("INSV_UI_WIDE").is_some();
        viewer.music.sync(&mut viewer.edit);
        Ok(viewer)
    }

    /// Source frame on screen (the outgoing side during a cross-fade).
    fn current_index(&self) -> usize {
        match self.mode {
            Mode::Clip => self.lanes[0].index().unwrap_or(self.clock as usize),
            Mode::Sequence => {
                let layout = &self.layout.1;
                if layout.total == 0 {
                    return self.clock as usize;
                }
                let of = layout.frame((self.sequence_clock as usize).min(layout.total - 1));
                self.lanes.get(of.clip % 2).and_then(Lane::index).unwrap_or(of.frame)
            }
        }
    }

    fn mark_out(&mut self) {
        let cur = self.current_index();
        let start = self.mark_in.take().unwrap_or(0);
        self.edit.change(|p| p.add_segment(start, cur + 1));
    }

    /// The sequence layout for the current project (cached per revision).
    fn refresh_layout(&mut self) {
        if self.layout.0 != self.edit.revision {
            let p = &self.edit.project;
            let length = (p.transition_s as f64 * self.fps).round() as usize;
            self.layout = (self.edit.revision, Layout::new(&p.ranges(), p.transition, length));
        }
    }

    fn soundtrack(&self) -> Soundtrack {
        Soundtrack::for_sequence(&self.edit.project, self.music.song().cloned())
    }

    fn start_job(&mut self, kind: jobs::Kind, out_dir: PathBuf) {
        let needs_segments = !matches!(kind, jobs::Kind::Whole(_) | jobs::Kind::Photo { .. });
        if (needs_segments && self.edit.project.segments.is_empty()) || self.job.as_ref().is_some_and(|j| !j.is_finished()) {
            return;
        }
        let soundtrack = self.soundtrack();
        self.job = Some(Job::spawn(self.file.clone(), self.scene.clone(), self.edit.project.segments.clone(), kind, soundtrack, out_dir));
    }

    /// Why there can't be a photo now, if there can't.
    fn photo_unavailable(&self) -> Option<&'static str> {
        if self.view.projection == Projection::Equirect {
            Some("Switch to the Normal or Planet view to frame a photo.")
        } else if self.job.as_ref().is_some_and(|j| !j.is_finished()) {
            Some("An export is running; its progress is in the sidebar.")
        } else {
            None
        }
    }

    /// The photo's size: the export frame's shape at 4K.
    fn photo_size(&self) -> (u32, u32) {
        if self.wide { PHOTO_WIDE } else { PHOTO_TALL }
    }

    /// Saves the frame on screen as a photo of the bright frame in the view,
    /// with the colour look, into the exports folder.
    fn save_photo(&mut self) {
        if self.photo_unavailable().is_some() {
            return;
        }
        let mut settings = self.sequence_settings();
        // Exactly the view on screen, also when it was changed by hand between keyframes.
        settings.keyframes = Default::default();
        settings.view = self.view;
        (settings.width, settings.height) = self.photo_size();
        let out_dir = self.export.exports_dir(&self.file.path);
        self.start_job(jobs::Kind::Photo { frame: self.current_index(), settings }, out_dir);
    }

    /// Exports show what's inside the frame drawn over the view (the view's
    /// field of view is the frame's), animated by the keyframes if any.
    fn sequence_settings(&self) -> VideoSettings {
        let mut settings = VideoSettings::vertical(sequence_view(self.view), self.horizon, self.smoothing);
        settings.keyframes = self.edit.project.keyframes.clone();
        if self.wide {
            (settings.width, settings.height) = (settings.height, settings.width);
        }
        settings.filter = self.filter;
        settings.filter_strength = self.filter_strength;
        settings
    }

    /// Stabilization needs motion data and does nothing in Horizon Lock.
    fn smoothing_applies(&self) -> bool {
        self.scene.stabilizer.is_some() && self.horizon != Horizon::Lock
    }

    /// Whether the keyframes set the view: there are some, and the view
    /// isn't the 360° overview (which shows the whole sphere instead).
    fn keyframed(&self) -> bool {
        !self.edit.project.keyframes.is_empty() && self.view.projection != Projection::Equirect
    }

    /// The keyframed view of source frame `frame`, if the keyframes set it.
    fn animated_view(&self, frame: usize) -> Option<View> {
        self.keyframed().then(|| self.edit.project.keyframes.view_at(frame as f64)).flatten()
    }

    /// The keyframe the playhead is on, while paused: the one view changes go to.
    fn current_keyframe(&self) -> Option<usize> {
        (!self.playing && self.keyframed()).then(|| self.edit.project.keyframes.index_at(self.current_index())).flatten()
    }

    /// Shows the keyframed view of the frame on screen, unless the view was
    /// just changed by hand here.
    fn follow_keyframes(&mut self) {
        let frame = self.current_index();
        if !self.keyframed() || (self.loose == Some(frame) && !self.playing) {
            return;
        }
        self.loose = None;
        if let Some(view) = self.animated_view(frame) {
            self.view = view;
        }
    }

    /// Takes a change of the view made by hand this frame (`before` is the view
    /// it started with): it reframes the keyframe under the playhead, or
    /// becomes a loose change kept until the playhead moves. While playing, the
    /// keyframes win. Switching to and from the 360° overview changes nothing.
    fn keep_view_change(&mut self, before: View, ctx: &egui::Context) {
        let changed = self.view != before;
        let reframed = changed && before.projection == Projection::Perspective && self.view.projection == Projection::Perspective;
        if reframed && self.keyframed() && !self.playing {
            match self.current_keyframe() {
                Some(i) => {
                    if self.key_edit.is_some_and(|(k, _)| k != i) {
                        self.end_key_edit();
                    }
                    // Opens the undo step, unless it's open already.
                    self.edit.begin_gesture();
                    let view = self.view;
                    self.edit.live(|p| p.keyframes.set_view(i, view));
                    self.key_edit = Some((i, Instant::now()));
                }
                None => self.loose = Some(self.current_index()),
            }
        }
        // A keyframe edit is one undo step: it ends when the user pauses, presses
        // something else, or the playhead leaves the keyframe.
        if let Some((i, at)) = self.key_edit
            && !changed
            && (self.current_keyframe() != Some(i) || (at.elapsed() > Duration::from_millis(300) && !ctx.input(|i| i.pointer.any_down())))
        {
            self.end_key_edit();
        }
    }

    fn end_key_edit(&mut self) {
        if self.key_edit.take().is_some() {
            self.edit.end_gesture();
        }
    }

    /// Keys the view on screen at the playhead (or re-keys the keyframe there).
    fn add_keyframe(&mut self) {
        if self.view.projection == Projection::Equirect {
            return;
        }
        self.end_key_edit();
        let (frame, view) = (self.current_index(), self.view);
        self.edit.change(|p| {
            p.keyframes.set(frame, view);
        });
        self.loose = None;
    }

    /// Removes keyframe `index`.
    fn remove_keyframe(&mut self, index: usize) {
        self.end_key_edit();
        if index < self.edit.project.keyframes.len() {
            self.edit.change(|p| {
                p.keyframes.remove(index);
            });
        }
    }

    /// Shows source frame `frame`: in the sequence when that's what's shown
    /// and the frame is part of it, else in the clip.
    fn go_to_frame(&mut self, frame: usize) {
        self.set_playing(false);
        self.refresh_layout();
        match (self.mode, self.layout.1.output_of(frame)) {
            (Mode::Sequence, Some(out)) => self.seek_sequence(out as f64),
            _ => {
                self.set_mode(Mode::Clip);
                self.seek(frame);
            }
        }
    }

    /// Jumps to the keyframe before (`-1`) or after (`1`) the playhead.
    fn step_keyframe(&mut self, direction: i32) {
        let k = &self.edit.project.keyframes;
        let frame = self.current_index();
        let target = if direction < 0 { k.before(frame) } else { k.after(frame) };
        if let Some(i) = target {
            let frame = k[i].frame;
            self.go_to_frame(frame);
        }
    }

    /// The mix for the current mode: the whole clip's sound with the song
    /// following source time, or the sequence's soundtrack.
    fn program(&self) -> Program {
        match self.mode {
            Mode::Sequence => self.layout.1.program(self.fps, &self.soundtrack()),
            Mode::Clip => {
                let p = &self.edit.project;
                let len = insv_audio::frames(self.frame_count as f64 / self.fps);
                let mut program = Program {
                    len,
                    clips: vec![insv_audio::mix::Clip { out_start: 0, src_start: 0, len, fade_in: 0, fade_out: 0, slot: 0 }],
                    camera_gain: p.original_volume,
                    ..Default::default()
                };
                if let (Some(m), Some(song)) = (&p.music, self.music.song()) {
                    program.music_gain = m.volume * song.normalization();
                    program.music = Some(insv_audio::mix::Music {
                        song: song.clone(),
                        out_start: 0,
                        song_start: insv_audio::frames(m.start),
                        len,
                        fade_in: 0,
                        fade_out: 0,
                    });
                }
                program
            }
        }
    }

    /// Current position in the mode's timeline, in seconds.
    fn position_s(&self) -> f64 {
        match self.mode {
            Mode::Clip => self.clock,
            Mode::Sequence => self.sequence_clock,
        }
        .floor()
            / self.fps
    }

    fn restart_audio(&mut self) {
        if let Some(audio) = &self.audio {
            audio.stop();
            self.audio_waiting = self.playing;
        }
    }

    /// Starts the sound once the picture is ready at the play position.
    fn start_waiting_audio(&mut self) {
        let ready = match self.mode {
            Mode::Clip => self.lanes[0].index().is_some() && !self.lanes[0].awaiting_seek,
            Mode::Sequence => {
                let layout = &self.layout.1;
                let of = layout.frame((self.sequence_clock as usize).min(layout.total.saturating_sub(1)));
                self.lanes.get(of.clip % 2).is_some_and(|l| l.clip == Some(of.clip) && !l.awaiting_seek)
            }
        };
        if self.audio_waiting
            && ready
            && let Some(audio) = &self.audio
        {
            audio.play(Arc::new(self.program()), insv_audio::frames(self.position_s()));
            self.audio_revision = self.edit.revision;
            self.audio_waiting = false;
        }
    }

    /// Jumps the clip to source frame `index`.
    fn seek(&mut self, index: usize) {
        let index = index.min(self.frame_count - 1);
        self.lanes[0].seek(index);
        self.lanes[0].clip = None;
        self.clock = index as f64;
        if self.playing {
            self.restart_audio();
        }
    }

    /// Jumps the sequence to output frame `frame`.
    fn seek_sequence(&mut self, frame: f64) {
        self.refresh_layout();
        self.sequence_clock = frame.clamp(0.0, self.layout.1.total.saturating_sub(1) as f64);
        for lane in &mut self.lanes {
            lane.clip = None;
        }
        if self.playing {
            self.restart_audio();
        }
    }

    fn set_mode(&mut self, mode: Mode) {
        if self.mode == mode {
            return;
        }
        self.refresh_layout();
        match mode {
            Mode::Sequence => {
                // Continue from the same picture if it's part of the sequence.
                let at = self.layout.1.output_of(self.current_index()).map_or(self.sequence_clock, |o| o as f64);
                self.mode = mode;
                self.seek_sequence(at);
            }
            Mode::Clip => {
                let at = self.current_index();
                self.mode = mode;
                self.seek(at);
            }
        }
    }

    fn set_playing(&mut self, playing: bool) {
        self.refresh_layout();
        if playing && self.mode == Mode::Sequence && self.layout.1.total == 0 {
            return;
        }
        let at_end = match self.mode {
            Mode::Clip => self.clock as usize >= self.frame_count - 1,
            Mode::Sequence => self.sequence_clock as usize + 1 >= self.layout.1.total,
        };
        if playing && at_end {
            match self.mode {
                Mode::Clip => self.seek(0),
                Mode::Sequence => self.seek_sequence(0.0),
            }
        }
        let stopped = self.playing && !playing;
        self.playing = playing;
        for lane in &mut self.lanes {
            lane.set_playing(playing);
            if stopped {
                lane.sharpen();
            }
        }
        if stopped {
            self.show_play_position();
        }
        self.restart_audio();
    }

    /// Paused with the picture behind the clock (decoding was too slow): shows
    /// the frame the clock is at.
    fn show_play_position(&mut self) {
        match self.mode {
            Mode::Clip if self.lanes[0].lags(self.clock as usize) => self.seek(self.clock as usize),
            Mode::Sequence if self.layout.1.total > 0 => {
                let of = self.layout.1.frame((self.sequence_clock as usize).min(self.layout.1.total - 1));
                if self.lanes.get(of.clip % 2).is_some_and(|l| l.lags(of.frame)) {
                    self.seek_sequence(self.sequence_clock);
                }
            }
            _ => {}
        }
    }

    fn set_playback_resolution(&mut self, resolution: Resolution) {
        self.playback = resolution;
        prefs::set_playback_resolution(resolution);
        for lane in &self.lanes {
            lane.player.set_playback_resolution(resolution);
        }
    }

    /// Play / pause `mode`, switching to it if needed.
    fn toggle_play(&mut self, mode: Mode) {
        if self.playing && self.mode == mode {
            self.set_playing(false);
        } else {
            self.set_playing(false);
            self.set_mode(mode);
            self.set_playing(true);
        }
    }

    fn advance(&mut self, dt: f64) {
        self.refresh_layout();
        self.music.poll(&mut self.edit);
        if self.playing && !self.audio_waiting && self.edit.revision != self.audio_revision {
            // Volumes, the song or the sequence changed while playing.
            if let Some(audio) = &self.audio {
                audio.update(Arc::new(self.program()));
            }
            self.audio_revision = self.edit.revision;
        }

        if self.playing {
            let end = match self.mode {
                Mode::Clip => (self.frame_count - 1) as f64,
                Mode::Sequence => self.layout.1.total.saturating_sub(1) as f64,
            };
            // The lane on screen; without a sound card it paces the clock.
            let shown = match self.mode {
                Mode::Clip => 0,
                Mode::Sequence => self.layout.1.frame((self.sequence_clock as usize).min(end as usize)).clip % 2,
            };
            let lane = self.lanes.get(shown);
            let clock = match self.mode {
                Mode::Clip => &mut self.clock,
                Mode::Sequence => &mut self.sequence_clock,
            };
            match &self.audio {
                // The sound card's clock drives the picture.
                Some(_) if self.audio_waiting => {}
                Some(audio) => {
                    if let Some(pos) = audio.position() {
                        *clock = pos as f64 / insv_audio::RATE as f64 * self.fps;
                    }
                }
                None if lane.is_some_and(|l| l.awaiting_seek) => {}
                None => {
                    *clock += dt * self.fps;
                    if self.mode == Mode::Clip
                        && let Some(i) = lane.and_then(Lane::index)
                    {
                        *clock = clock.min(i as f64 + MAX_CLOCK_LEAD);
                    }
                }
            }
            if *clock >= end {
                *clock = end;
                self.set_playing(false);
            }
        }

        match self.mode {
            Mode::Clip => {
                let target = self.clock as usize;
                let pumped = self.lanes[0].pump(target);
                self.note(pumped);
            }
            Mode::Sequence => self.advance_sequence(),
        }
        if !self.reported_slow
            && let Some(lane) = self.lanes.iter().find(|l| l.too_slow())
        {
            self.reported_slow = true;
            let hardware = lane.current.as_ref().is_none_or(|f| f.hardware);
            self.notices.push(if hardware { SLOW_GPU_NOTICE } else { SLOW_CPU_NOTICE });
        }
        if self.playing {
            self.start_waiting_audio();
        }

        let now = Instant::now();
        let start = *self.stats.window_start.get_or_insert(now);
        if now - start >= Duration::from_millis(500) {
            self.stats.video_fps = self.stats.shown as f32 / (now - start).as_secs_f32();
            self.stats.shown = 0;
            self.stats.window_start = Some(now);
        }
    }

    fn note(&mut self, pumped: lane::Pumped) {
        self.stats.shown += pumped.shown;
        if let Some(ms) = pumped.decode_ms {
            self.stats.decode_ms = self.stats.decode_ms * 0.9 + ms * 0.1;
        }
        if let Some(e) = pumped.error {
            self.error = Some(e);
        }
    }

    /// Keeps both lanes on the segments the sequence needs now and next.
    fn advance_sequence(&mut self) {
        let layout = &self.layout.1;
        if layout.total == 0 {
            return;
        }
        if layout.ranges.len() > 1 && self.lanes.len() < 2 {
            match Lane::new(self.file.clone(), self.playback) {
                Ok(mut lane) => {
                    lane.set_playing(self.playing);
                    self.lanes.push(lane);
                }
                Err(e) => {
                    self.error = Some(e.to_string());
                    return;
                }
            }
        }
        let out = (self.sequence_clock as usize).min(layout.total - 1);
        self.clock = layout.frame(out).frame as f64;
        let pumped = lane::follow_sequence(&mut self.lanes, layout, out);
        for p in pumped {
            self.note(p);
        }
    }

    fn handle_keys(&mut self, ctx: &egui::Context) {
        if ctx.egui_wants_keyboard_input() {
            return;
        }
        let pressed = |k| ctx.input(|i| i.key_pressed(k));
        let modifiers = ctx.input(|i| i.modifiers);
        if pressed(Key::Space) {
            self.toggle_play(if modifiers.shift { Mode::Sequence } else { Mode::Clip });
        }
        if modifiers.command && pressed(Key::Z) {
            if modifiers.shift { self.edit.redo() } else { self.edit.undo() }
        }
        if pressed(Key::K) && !modifiers.command {
            if modifiers.shift {
                if let Some(i) = self.edit.project.keyframes.index_at(self.current_index()) {
                    self.remove_keyframe(i);
                }
            } else {
                self.add_keyframe();
            }
        }
        let cur = self.current_index();
        if pressed(Key::I) {
            self.mark_in = Some(cur);
        }
        if pressed(Key::O) {
            self.mark_out();
        }
        if (pressed(Key::Delete) || pressed(Key::Backspace))
            && let Some(i) = self.edit.project.segment_at(cur)
        {
            self.edit.change(|p| {
                p.segments.remove(i);
            });
        }
        if pressed(Key::P) && !modifiers.command {
            self.save_photo();
        }
        if pressed(Key::R) {
            self.wide = !self.wide;
        }
        if pressed(Key::Tab) {
            self.sidebar = !self.sidebar;
        }
        for (key, step) in [(Key::ArrowRight, 1), (Key::ArrowLeft, -1)] {
            if pressed(key) {
                if modifiers.shift {
                    self.step_keyframe(step);
                } else {
                    self.step(step as f64);
                }
            }
        }
        if pressed(Key::Home) {
            self.go_to_start();
        }
        if pressed(Key::H) && self.scene.stabilizer.is_some() {
            self.horizon = match self.horizon {
                Horizon::Off => Horizon::Level,
                Horizon::Level => Horizon::Lock,
                Horizon::Lock => Horizon::Off,
            };
        }
        if pressed(Key::S) && !modifiers.command && self.smoothing_applies() {
            let i = Smoothing::ALL.iter().position(|&s| s == self.smoothing).unwrap_or(0);
            self.smoothing = Smoothing::ALL[(i + 1) % Smoothing::ALL.len()];
        }
        for (key, preset) in [(Key::Num1, View::NORMAL), (Key::Num2, View::EQUIRECT), (Key::Num3, View::PLANET)] {
            if pressed(key) {
                self.view = preset;
            }
        }
    }

    fn viewport(&mut self, ui: &mut egui::Ui) {
        let rect = ui.available_rect_before_wrap();
        let response = ui.allocate_rect(rect, Sense::drag());
        // The export frame, centred. The view's field of view is the frame's:
        // when the frame is shorter than the screen (16:9 in a narrow window),
        // the screen shows that much more around it.
        let guide = (self.view.projection != Projection::Equirect).then(|| {
            let aspect = if self.wide { 16.0 / 9.0 } else { 9.0 / 16.0 };
            let size = if rect.aspect_ratio() > aspect {
                egui::vec2(rect.height() * aspect, rect.height())
            } else {
                egui::vec2(rect.width(), rect.width() / aspect)
            };
            egui::Rect::from_center_size(rect.center(), size)
        });
        let frame_height = guide.map_or(rect.height(), |g| g.height());
        // While playing, keyframes move the view; looking around waits for a pause.
        if !(self.playing && self.keyframed()) {
            let delta = response.drag_delta();
            let degrees_per_point = match self.view.projection {
                // Turning a tiny planet is calmer than looking around a normal view.
                Projection::Perspective => egui::lerp(self.view.fov / frame_height..=0.25, self.view.depth),
                Projection::Equirect => 180.0 / rect.height(),
            };
            self.view.yaw -= delta.x * degrees_per_point;
            self.view.pitch = (self.view.pitch + delta.y * degrees_per_point).clamp(-90.0, 90.0);
            if response.hovered() {
                let scroll = ui.input(|i| i.smooth_scroll_delta.y);
                let range = self.view.fov_range();
                self.view.fov = (self.view.fov * (-scroll * 0.002).exp()).clamp(*range.start(), *range.end());
            }
        } else if response.dragged() {
            response.clone().on_hover_text_at_pointer("The view follows your keyframes while playing. Pause to look around or change them.");
        }

        let aspect = rect.aspect_ratio();
        let on_screen = |view: View| view.scaled_vertically(rect.height() / frame_height);
        let frame_size = guide.map_or([1.0, 1.0], |g| [g.width() / rect.width(), g.height() / rect.height()]);
        let mut lanes: [LaneDraw; 2] = Default::default();
        let (mut primary, mut mix, mut gain) = (0, None, 1.0);
        let sequence = self.mode == Mode::Sequence && self.layout.1.total > 0;
        let of = sequence.then(|| self.layout.1.frame((self.sequence_clock as usize).min(self.layout.1.total - 1)));
        if let Some(of) = of {
            primary = of.clip % 2;
            gain = of.gain;
            if let Some((_, t)) = of.incoming
                && self.lanes.get(1 - primary).is_some_and(|l| l.current.is_some())
            {
                mix = Some(t);
            }
        }
        for i in 0..self.lanes.len() {
            let frame = self.lanes[i].index().unwrap_or(0);
            // Only lanes on screen are drawn (and pay for the seam analysis).
            let shown = i == primary || (mix.is_some() && i == 1 - primary);
            // The incoming side of a cross-fade has its own keyframed view.
            let view = if i == primary { self.view } else { self.animated_view(frame).unwrap_or(self.view) };
            lanes[i] = LaneDraw {
                uniforms: shown.then(|| {
                    self.scene.uniforms(frame, &on_screen(view), self.horizon, self.smoothing, aspect, self.srgb).with_filter(
                        self.filter,
                        self.filter_strength,
                        frame_size,
                    )
                }),
                upload: self.lanes[i].upload.take(),
            };
        }
        let callback = ViewCallback { lanes, primary, mix, upload_us: self.upload_us.clone() };
        ui.painter().add(render::paint_callback(rect, callback));
        if gain < 1.0 {
            ui.painter().rect_filled(rect, 0.0, Color32::from_black_alpha(((1.0 - gain) * 255.0) as u8));
        }
        if let Some(guide) = guide {
            let dim = Color32::from_black_alpha(110);
            let painter = ui.painter();
            painter.rect_filled(egui::Rect::from_x_y_ranges(rect.left()..=guide.left(), rect.y_range()), 0.0, dim);
            painter.rect_filled(egui::Rect::from_x_y_ranges(guide.right()..=rect.right(), rect.y_range()), 0.0, dim);
            painter.rect_filled(egui::Rect::from_x_y_ranges(guide.x_range(), rect.top()..=guide.top()), 0.0, dim);
            painter.rect_filled(egui::Rect::from_x_y_ranges(guide.x_range(), guide.bottom()..=rect.bottom()), 0.0, dim);
            if guide.width() < rect.width() - 1.0 || guide.height() < rect.height() - 1.0 {
                painter.rect_stroke(guide, 0.0, egui::Stroke::new(1.0, Color32::from_white_alpha(140)), egui::StrokeKind::Outside);
            }
        }

        if self.show_stats {
            self.paint_stats(ui, rect);
        }
        self.keyframe_badge(ui, rect);

        // Errors first, then notices, one at a time.
        let banner = match (&self.error, self.notices.first()) {
            (Some(e), _) => Some((e.clone(), Color32::from_rgb(90, 28, 28))),
            (None, Some(n)) => Some((n.to_string(), Color32::from_rgb(74, 56, 20))),
            (None, None) => None,
        };
        if let Some((text, fill)) = banner {
            egui::Area::new(egui::Id::unique("error banner"))
                .fixed_pos(rect.left_top() + egui::vec2(12.0, 12.0))
                .order(egui::Order::Foreground)
                .show(ui.ctx(), |ui| {
                    egui::Frame::popup(ui.style()).fill(fill).show(ui, |ui| {
                        ui.set_max_width((rect.width() - 48.0).min(620.0));
                        ui.add(egui::Label::new(egui::RichText::new(&text).color(Color32::WHITE)).wrap());
                        if ui.button("Dismiss").clicked() && self.error.take().is_none() {
                            self.notices.remove(0);
                        }
                    });
                });
        }
    }
}

impl Viewer {
    fn run_ui_test(&mut self, ctx: &egui::Context) {
        let Some(test) = &mut self.ui_test else { return };
        ctx.request_repaint();
        if let Some(frame) = test.frame.take() {
            self.seek(frame);
            return;
        }
        if let Some(mode) = test.play.take() {
            test.started = Instant::now();
            self.toggle_play(mode);
            return;
        }
        if let Some(dir) = test.export.clone() {
            if !test.exporting && test.started.elapsed() > Duration::from_millis(1500) {
                test.exporting = true;
                let p = &self.edit.project;
                let kind = self.export.job(self.sequence_settings(), self.fps, (p.transition, p.transition_s), !p.segments.is_empty());
                self.start_job(kind, dir);
            }
            let Some(test) = &mut self.ui_test else { return };
            if !test.exporting {
                return;
            }
            if !self.job.as_ref().is_some_and(Job::is_finished) {
                test.after = test.started.elapsed() + Duration::from_millis(500);
                return;
            }
        }
        let Some(test) = &mut self.ui_test else { return };
        if test.started.elapsed() < Duration::from_millis(500) {
            match std::env::var("INSV_UI_DIALOG").as_deref() {
                Ok("export") => self.export.open = true,
                Ok("shortcuts") => self.help.shortcuts = true,
                Ok("about") => self.help.about = true,
                _ => {}
            }
        }
        if !test.requested && test.started.elapsed() >= test.after {
            test.requested = true;
            let path = test.path.clone();
            ctx.request_screenshot(move |image| {
                let [w, h] = image.size;
                let rgba: Vec<u8> = image.pixels.iter().flat_map(|c| c.to_array()).collect();
                if let Err(e) = image::save_buffer(&path, &rgba, w as u32, h as u32, image::ExtendedColorType::Rgba8) {
                    eprintln!("screenshot: {e}");
                }
                std::process::exit(0);
            });
        }
    }

    /// "Stats for nerds" in the viewport's bottom-right corner.
    fn paint_stats(&self, ui: &egui::Ui, area: egui::Rect) {
        let upload = self.upload_us.load(Ordering::Relaxed) as f32 / 1000.0;
        let current = self.lanes[0].current.as_ref();
        let size = current.map_or(0, |f| f.lenses[0].plane_size(0).0);
        let decoder = if current.is_none_or(|f| f.hardware) { "GPU" } else { "CPU" };
        let text = format!(
            "video  {:5.1} fps\ndecode {:5.1} ms {decoder}\nupload {:5.1} ms\nlens   {size:5} px",
            self.stats.video_fps, self.stats.decode_ms, upload
        );
        let galley = ui.painter().layout_no_wrap(text, egui::FontId::monospace(11.0), Color32::from_white_alpha(200));
        let pad = egui::vec2(6.0, 4.0);
        let rect = egui::Rect::from_min_size(area.right_bottom() - galley.size() - pad * 2.0 - egui::vec2(8.0, 8.0), galley.size() + pad * 2.0);
        ui.painter().rect_filled(rect, 4.0, Color32::from_black_alpha(140));
        ui.painter().galley(rect.min + pad, galley, Color32::WHITE);
        ui.interact(rect, ui.scope_id().with("stats"), Sense::hover()).on_hover_text(
            "Stats for nerds: frames shown per second, time to decode both lenses of a frame (and whether the GPU or the CPU does it), time to hand it to the GPU (≈0 with zero-copy), and the size of the lens images.",
        );
    }
}

impl eframe::App for Viewer {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let dt = ctx.input(|i| i.unstable_dt as f64).min(0.1);
        // A new click or key press starts a new undo step for keyframe edits.
        if ctx.input(|i| i.pointer.any_pressed() || i.events.iter().any(|e| matches!(e, egui::Event::Key { pressed: true, .. }))) {
            self.end_key_edit();
        }
        self.advance(dt);
        self.follow_keyframes();
        let view_before = self.view;
        self.handle_keys(&ctx);

        let bar = |margin_x: i8, margin_y: i8| egui::Frame::new().fill(style::PANEL).inner_margin(egui::Margin::symmetric(margin_x, margin_y));
        egui::Panel::top("header").frame(bar(12, 4)).show(ui, |ui| self.header(ui));
        egui::Panel::bottom("timeline").frame(bar(14, 6)).show(ui, |ui| {
            self.transport(ui);
            self.sequence_timeline(ui);
        });
        if self.sidebar {
            let panel = egui::Panel::right("sidebar")
                .frame(bar(16, 0))
                .resizable(true)
                .default_size(self.sidebar_width)
                .size_range(SIDEBAR_WIDTHS)
                .show(ui, |ui| style::column(ui, |ui| self.sidebar(ui)));
            // Remember a new width once the user lets go of the edge.
            let width = panel.response.rect.width();
            if (width - self.sidebar_width).abs() >= 1.0 && !ctx.input(|i| i.pointer.any_down()) {
                self.sidebar_width = width;
                prefs::set_sidebar_width(width);
            }
        }
        egui::CentralPanel::default().frame(egui::Frame::new().fill(style::BG)).show(ui, |ui| self.viewport(ui));
        self.keep_view_change(view_before, &ctx);
        self.handle_dropped_files(&ctx);
        let p = &self.edit.project;
        let mut transition = (p.transition, p.transition_s);
        let source = export_dialog::Source {
            path: &self.file.path,
            segments: &p.segments,
            fps: self.fps,
            frames: self.frame_count,
            sequence_frames: self.layout.1.total,
        };
        let kind = self.export.show(&ctx, source, self.sequence_settings(), &mut transition, self.music.status());
        if transition != (p.transition, p.transition_s) {
            self.edit.change(|p| (p.transition, p.transition_s) = transition);
        }
        if let Some((kind, out_dir)) = kind {
            self.start_job(kind, out_dir);
        }
        help::show(&ctx, &mut self.help);

        if self.playing || self.lanes.iter().any(Lane::busy) || self.music.loading() {
            ctx.request_repaint();
        }
        if self.key_edit.is_some() {
            // To close the keyframe edit's undo step once the user pauses.
            ctx.request_repaint_after(Duration::from_millis(350));
        }
        self.run_ui_test(&ctx);
    }
}

/// The view a 9:16 sequence renders: unchanged, except the 360° unwrap (which
/// can't be reframed vertically) becomes a normal view in the same direction.
fn sequence_view(view: View) -> View {
    match view.projection {
        Projection::Equirect => View { yaw: view.yaw, pitch: view.pitch, roll: view.roll, ..View::NORMAL },
        _ => view,
    }
}
