use std::{
    ops::Range,
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::Result;
use clap::ValueEnum;
use insv::{
    Insv,
    motion::{Horizon, Smoothing},
};
use insv_decode::encode::Codec;
use insv_export::{Layout, Progress, Project, Quality, Soundtrack, Transition, VideoSettings, project};
use insv_render::{Filter, Scene, View};

use crate::trim::{parse_range, parse_time};

#[derive(Clone, Copy, ValueEnum)]
enum QualityArg {
    Standard,
    High,
    Max,
}

#[derive(Clone, Copy, ValueEnum)]
enum TransitionArg {
    Cut,
    Crossfade,
    /// Fade through black.
    Fade,
}

#[derive(Clone, Copy, ValueEnum)]
enum Mode {
    Perspective,
    Planet,
}

#[derive(Clone, Copy, ValueEnum)]
enum HorizonArg {
    Off,
    Level,
    Lock,
}

#[derive(Clone, Copy, ValueEnum)]
enum CodecArg {
    H264,
    Hevc,
}

#[derive(clap::Args)]
pub struct Args {
    file: PathBuf,
    /// Segment as START-END in seconds or m:ss. Repeatable; one video per segment unless --merge.
    /// Default: the segments marked in the editor (saved next to the file).
    #[arg(short, long = "range")]
    ranges: Vec<String>,
    /// Look direction in degrees, relative to the camera (or its heading with --horizon level).
    /// Any of the framing options (--yaw, --pitch, --roll, --fov, --depth, --mode) replaces the editor's keyframes with
    /// this fixed view.
    #[arg(long, allow_hyphen_values = true)]
    yaw: Option<f32>,
    /// Look up (positive) or down (negative) in degrees, from the mode's direction (planet looks straight down).
    #[arg(long, allow_hyphen_values = true)]
    pitch: Option<f32>,
    /// Rotation of the picture around the view direction, in degrees.
    #[arg(long, allow_hyphen_values = true)]
    roll: Option<f32>,
    /// Vertical field of view in degrees.
    #[arg(long)]
    fov: Option<f32>,
    /// Virtual camera depth, 0 (normal lens) to 1 (tiny-planet projection).
    #[arg(long)]
    depth: Option<f32>,
    /// perspective (default) or planet.
    #[arg(long, value_enum)]
    mode: Option<Mode>,
    /// Ignore the keyframes set in the editor (a fixed view, as given by the framing options).
    #[arg(long)]
    no_keyframes: bool,
    /// Horizon levelling from the motion sensor: off, level (heading follows the camera) or lock (fixed heading).
    #[arg(long, value_enum, default_value_t = HorizonArg::Off)]
    horizon: HorizonArg,
    /// Camera-shake smoothing: off, low, medium, high or max.
    #[arg(long, default_value = "low", value_parser = parse_smoothing)]
    smoothing: Smoothing,
    /// H.264 plays everywhere; HEVC is about half the size for the same quality.
    #[arg(long, value_enum, default_value_t = CodecArg::H264)]
    codec: CodecArg,
    /// Encoder quality preset (bitrate scales with resolution).
    #[arg(long, value_enum, default_value_t = QualityArg::High)]
    quality: QualityArg,
    /// Explicit bitrate in Mbit/s (overrides --quality).
    #[arg(long)]
    mbps: Option<f64>,
    /// Short side of the output; the long side is 16/9 of it (1080, 1440 or 2160 are typical).
    #[arg(long, default_value_t = 1080)]
    width: u32,
    /// Wide 16:9 output instead of vertical 9:16.
    #[arg(long)]
    wide: bool,
    /// Skip 4× supersampling (faster, slightly more aliasing).
    #[arg(long)]
    no_supersample: bool,
    /// Skip the sharpening / colour post-processing.
    #[arg(long)]
    no_enhance: bool,
    /// Keep the clip's full frame rate. By default high-frame-rate clips (e.g. 100 fps) are exported at 60 fps or
    /// less (100 → 50), which is what video platforms play.
    #[arg(long)]
    full_frame_rate: bool,
    /// Colour filter: vivid, warm, cool, teal-orange, golden-hour, film, moody, dramatic, vintage, black-white.
    #[arg(long, value_parser = parse_filter)]
    filter: Option<Filter>,
    /// Filter strength in percent.
    #[arg(long, default_value_t = 100.0)]
    filter_strength: f32,
    /// How merged segments are joined (default: as set in the editor, else crossfade).
    #[arg(long, value_enum)]
    transition: Option<TransitionArg>,
    /// Transition length in seconds (default: as set in the editor, else 0.5).
    #[arg(long)]
    transition_s: Option<f32>,
    /// Song to play under the sequence (default: the one chosen in the editor).
    #[arg(long, conflicts_with = "no_music")]
    music: Option<PathBuf>,
    /// Song time at the start of the sequence, in seconds or m:ss (negative: the song starts later).
    #[arg(long, allow_hyphen_values = true)]
    music_start: Option<String>,
    /// Music level in percent; 100 = the platforms' playback loudness (−14 LUFS).
    #[arg(long)]
    music_volume: Option<f32>,
    /// Camera audio level in percent (default: as set in the editor; 0 with a song, else 100).
    #[arg(long)]
    original_volume: Option<f32>,
    /// Leave out the editor's song.
    #[arg(long)]
    no_music: bool,
    /// Join all segments, in order, into a single video.
    #[arg(long)]
    merge: bool,
    /// Output directory (default: "exports" next to the input).
    #[arg(short, long)]
    out: Option<PathBuf>,
}

pub fn run(a: Args) -> Result<()> {
    let file = Arc::new(Insv::open(&a.file)?);
    let scene = Scene::calibrated(&file)?;
    let mut view = match a.mode.unwrap_or(Mode::Perspective) {
        Mode::Perspective => View { fov: 90.0, ..View::NORMAL },
        Mode::Planet => View::PLANET,
    };
    view.yaw = a.yaw.unwrap_or(0.0);
    view.pitch += a.pitch.unwrap_or(0.0);
    view.roll = a.roll.unwrap_or(0.0);
    if let Some(depth) = a.depth {
        view = view.with_depth(depth);
    }
    if let Some(fov) = a.fov {
        view.fov = fov;
    }
    let fixed_view = a.no_keyframes || [a.yaw, a.pitch, a.roll, a.fov, a.depth].iter().any(Option::is_some) || a.mode.is_some();
    let horizon = match a.horizon {
        HorizonArg::Off => Horizon::Off,
        HorizonArg::Level => Horizon::Level,
        HorizonArg::Lock => Horizon::Lock,
    };
    let mut settings = VideoSettings::vertical(view, horizon, a.smoothing);
    settings.codec = match a.codec {
        CodecArg::H264 => Codec::H264,
        CodecArg::Hevc => Codec::Hevc,
    };
    settings.width = a.width & !1;
    settings.height = ((a.width as f64 * 16.0 / 9.0).round() as u32) & !1;
    if a.wide {
        (settings.width, settings.height) = (settings.height, settings.width);
    }
    settings.frame_step = if a.full_frame_rate { 1 } else { insv_export::frame_step_for(scene.fps) };
    let out_fps = scene.fps / settings.frame_step as f64;
    settings.bitrate = match a.mbps {
        Some(mbps) => (mbps * 1e6) as u32,
        None => match a.quality {
            QualityArg::Standard => Quality::Standard,
            QualityArg::High => Quality::High,
            QualityArg::Max => Quality::Max,
        }
        .bitrate(settings.width, settings.height, out_fps),
    };
    settings.supersample = !a.no_supersample;
    settings.enhance = !a.no_enhance;
    settings.filter = a.filter.unwrap_or_default();
    settings.filter_strength = a.filter_strength / 100.0;
    // The editor's project supplies anything not given on the command line.
    let mut project = Project::load(&a.file);
    if let Some(t) = a.transition {
        project.transition = match t {
            TransitionArg::Cut => Transition::Cut,
            TransitionArg::Crossfade => Transition::Crossfade,
            TransitionArg::Fade => Transition::FadeBlack,
        };
    }
    if let Some(s) = a.transition_s {
        project.transition_s = s;
    }
    if a.no_music {
        project.music = None;
    }
    if let Some(path) = &a.music
        && project.music.as_ref().is_none_or(|m| m.path != *path)
    {
        if project.music.is_none() {
            // As in the editor: a song replaces the wind noise unless asked otherwise.
            project.original_volume = 0.0;
        }
        project.music = Some(project::Music { path: path.clone(), start: 0.0, volume: 1.0, grid: None });
    }
    if let Some(m) = &mut project.music {
        if let Some(s) = &a.music_start {
            m.start = match s.strip_prefix('-') {
                Some(rest) => -parse_time(rest)?,
                None => parse_time(s)?,
            };
        }
        if let Some(v) = a.music_volume {
            m.volume = v / 100.0;
        }
    }
    if let Some(v) = a.original_volume {
        project.original_volume = v / 100.0;
    }
    settings.transition = project.transition;
    settings.transition_s = project.transition_s;
    if !fixed_view && !project.keyframes.is_empty() {
        println!("framing: {} keyframes from the editor (any framing option or --no-keyframes uses a fixed view instead)", project.keyframes.len());
        settings.keyframes = project.keyframes.clone();
    }
    let song = match &project.music {
        Some(m) => {
            let t = std::time::Instant::now();
            let song = insv_audio::Song::load(&m.path)?;
            println!(
                "music: {} ({:.0} s, {:.1} LUFS, {:.1} BPM) loaded in {:.0?}",
                m.path.display(),
                song.duration(),
                song.loudness,
                song.grid.bpm,
                t.elapsed()
            );
            Some(song)
        }
        None => None,
    };
    let soundtrack = Soundtrack::for_sequence(&project, song);
    let out_dir = a.out.unwrap_or_else(|| a.file.parent().unwrap_or(Path::new(".")).join("exports"));

    let (labels, ranges): (Vec<String>, Vec<Range<usize>>) = if a.ranges.is_empty() {
        if project.segments.is_empty() {
            anyhow::bail!("no --range given and no segments marked in the editor ({})", project::sidecar_path(&a.file).display());
        }
        let time = |f: usize| format!("{:.2}", f as f64 / scene.fps);
        project.segments.iter().map(|s| (format!("{}-{}", time(s.start), time(s.end)), s.start..s.end)).unzip()
    } else {
        let mut ranges = Vec::new();
        for r in &a.ranges {
            let (t0, t1) = parse_range(r)?;
            ranges.push((t0 * scene.fps).round() as usize..(t1 * scene.fps).round() as usize);
        }
        (a.ranges.clone(), ranges)
    };
    let layout = Layout::for_settings(&ranges, &settings, scene.fps);
    let jobs: Vec<(String, Vec<Range<usize>>, Soundtrack, PathBuf)> = if a.merge {
        vec![(labels.join(" + "), ranges.clone(), soundtrack.clone(), insv_export::merged_sequence_path(&file, ranges.len(), &out_dir))]
    } else {
        labels
            .iter()
            .zip(&ranges)
            .enumerate()
            .map(|(i, (label, r))| {
                // Each sequence gets the stretch of song under its segment in the merged layout.
                let i = layout.ranges.iter().position(|lr| lr == r).unwrap_or(i);
                let excerpt = if i < layout.starts.len() { soundtrack.for_excerpt(&layout, i, scene.fps) } else { soundtrack.clone() };
                (label.clone(), vec![r.clone()], excerpt, insv_export::sequence_path(&file, r.start, scene.fps, &out_dir))
            })
            .collect()
    };
    for (label, ranges, soundtrack, path) in jobs {
        let stats = insv_export::export_video(&file, &scene, &ranges, &settings, &soundtrack, &path, &Progress::default())?;
        println!(
            "{label}: {} frames → {} ({:.1} MB) in {:.2?} = {:.0} fps ({:.1}x realtime)",
            stats.frames,
            stats.path.display(),
            stats.bytes as f64 / 1e6,
            stats.elapsed,
            stats.fps(),
            stats.fps() / scene.fps
        );
    }
    Ok(())
}

fn parse_smoothing(s: &str) -> Result<Smoothing, String> {
    Smoothing::from_name(s).ok_or_else(|| format!("expected one of off, low, medium, high, max; got {s}"))
}

fn parse_filter(s: &str) -> Result<Filter, String> {
    Filter::from_key(s).ok_or_else(|| {
        let keys: Vec<String> = Filter::ALL.iter().map(|f| f.key()).collect();
        format!("expected one of {}; got {s}", keys.join(", "))
    })
}
