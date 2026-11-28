//! Background exports (lossless .insv cuts and rendered sequences), one at a time.

use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    thread::JoinHandle,
};

use insv::Insv;
use insv_export::{Layout, Progress, Soundtrack, VideoSettings};
use insv_render::Scene;

use crate::edit::Segment;

pub enum Kind {
    /// The whole recording rendered as one video, with its own sound.
    Whole(VideoSettings),
    /// Lossless `.insv` per segment.
    Insv,
    /// Rendered video per segment.
    Video(VideoSettings),
    /// All segments rendered back to back into one video.
    MergedVideo(VideoSettings),
}

pub struct Job {
    pub label: &'static str,
    pub progress: Arc<Progress>,
    /// Index of the segment being exported.
    pub segment: Arc<AtomicUsize>,
    pub segments: usize,
    pub log: Arc<Mutex<Vec<String>>>,
    pub out_dir: PathBuf,
    pub started: std::time::Instant,
    thread: Option<JoinHandle<()>>,
}

impl Job {
    /// `soundtrack` is the whole sequence's; per-segment sequences take their stretch of it.
    /// Exports into `out_dir`.
    pub fn spawn(file: Arc<Insv>, segments: Vec<Segment>, kind: Kind, soundtrack: Soundtrack, out_dir: PathBuf) -> Self {
        let label = match kind {
            Kind::Whole(_) => "Rendering the video",
            Kind::Insv => "Saving .insv",
            Kind::Video(_) => "Rendering videos",
            Kind::MergedVideo(_) => "Rendering the video",
        };
        let progress = Arc::new(Progress::default());
        let segment = Arc::new(AtomicUsize::new(0));
        let log = Arc::new(Mutex::new(Vec::new()));
        // A merged export is a single job item.
        let count = if matches!(kind, Kind::MergedVideo(_) | Kind::Whole(_)) { 1 } else { segments.len() };
        let thread = {
            let (progress, segment, log, out_dir) = (progress.clone(), segment.clone(), log.clone(), out_dir.clone());
            std::thread::Builder::new()
                .name("insv-export".into())
                .spawn(move || {
                    let say = |s: String| log.lock().unwrap().push(s);
                    let result = match kind {
                        Kind::Whole(settings) => render_whole(&file, &settings, &out_dir, &progress, &segment, &say),
                        Kind::Insv => trim_all(&file, &segments, &out_dir, &progress, &segment, &say),
                        Kind::Video(settings) => render_all(&file, &segments, &settings, &soundtrack, &out_dir, &progress, &segment, &say),
                        Kind::MergedVideo(settings) => render_merged(&file, &segments, &settings, &soundtrack, &out_dir, &progress, &segment, &say),
                    };
                    if let Err(e) = result {
                        say(format!("✗ {e:#}"));
                    }
                })
                .expect("spawning export thread")
        };
        Self { label, progress, segment, segments: count, log, out_dir, started: std::time::Instant::now(), thread: Some(thread) }
    }

    pub fn is_finished(&self) -> bool {
        self.thread.as_ref().is_none_or(|t| t.is_finished())
    }

    pub fn cancel(&self) {
        self.progress.cancel.store(true, Ordering::Relaxed);
    }

    /// Overall completion in `[0, 1]`.
    pub fn fraction(&self) -> f32 {
        let seg = self.segment.load(Ordering::Relaxed) as f32;
        ((seg + self.progress.fraction()) / self.segments.max(1) as f32).min(1.0)
    }
}

fn trim_all(
    file: &Insv,
    segments: &[Segment],
    out_dir: &std::path::Path,
    progress: &Progress,
    current: &AtomicUsize,
    say: &dyn Fn(String),
) -> anyhow::Result<()> {
    for (i, s) in segments.iter().enumerate() {
        if progress.cancel.load(Ordering::Relaxed) {
            say("cancelled".into());
            break;
        }
        current.store(i, Ordering::Relaxed);
        let t = std::time::Instant::now();
        let o = insv::trim::trim(file, s.start, s.end, out_dir)?;
        say(format!("✓ {} ({:.0} MB, {:.0?})", o.path.file_name().unwrap_or_default().to_string_lossy(), o.bytes as f64 / 1e6, t.elapsed()));
    }
    current.store(segments.len(), Ordering::Relaxed);
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn render_all(
    file: &Arc<Insv>,
    segments: &[Segment],
    settings: &VideoSettings,
    soundtrack: &Soundtrack,
    out_dir: &std::path::Path,
    progress: &Progress,
    current: &AtomicUsize,
    say: &dyn Fn(String),
) -> anyhow::Result<()> {
    let scene = Scene::calibrated(file)?;
    let ranges: Vec<_> = segments.iter().map(|s| s.start..s.end).collect();
    // Where each segment sits in the merged sequence decides its stretch of the song.
    let layout = Layout::for_settings(&ranges, settings, scene.fps);
    for (i, s) in segments.iter().enumerate() {
        if progress.cancel.load(Ordering::Relaxed) {
            say("cancelled".into());
            break;
        }
        current.store(i, Ordering::Relaxed);
        let path = insv_export::sequence_path(file, s.start, scene.fps, out_dir);
        let excerpt = soundtrack.for_excerpt(&layout, i, scene.fps);
        let stats = insv_export::export_video(file, &scene, std::slice::from_ref(&(s.start..s.end)), settings, &excerpt, &path, progress)?;
        say(done_line(&stats));
        progress.done.store(0, Ordering::Relaxed);
    }
    current.store(segments.len(), Ordering::Relaxed);
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn render_merged(
    file: &Arc<Insv>,
    segments: &[Segment],
    settings: &VideoSettings,
    soundtrack: &Soundtrack,
    out_dir: &std::path::Path,
    progress: &Progress,
    current: &AtomicUsize,
    say: &dyn Fn(String),
) -> anyhow::Result<()> {
    let scene = Scene::calibrated(file)?;
    let ranges: Vec<_> = segments.iter().map(|s| s.start..s.end).collect();
    let path = insv_export::merged_sequence_path(file, ranges.len(), out_dir);
    let stats = insv_export::export_video(file, &scene, &ranges, settings, soundtrack, &path, progress)?;
    say(done_line(&stats));
    current.store(1, Ordering::Relaxed);
    progress.done.store(0, Ordering::Relaxed);
    Ok(())
}

fn render_whole(
    file: &Arc<Insv>,
    settings: &VideoSettings,
    out_dir: &std::path::Path,
    progress: &Progress,
    current: &AtomicUsize,
    say: &dyn Fn(String),
) -> anyhow::Result<()> {
    let scene = Scene::calibrated(file)?;
    let frames = file.video_tracks().next().map_or(0, |t| t.samples.len());
    let stem = file.path.file_stem().unwrap_or_default().to_string_lossy();
    let path = out_dir.join(format!("{stem}_full_{}x{}.mp4", settings.width, settings.height));
    let stats = insv_export::export_video(file, &scene, std::slice::from_ref(&(0..frames)), settings, &Soundtrack::original(), &path, progress)?;
    say(done_line(&stats));
    current.store(1, Ordering::Relaxed);
    progress.done.store(0, Ordering::Relaxed);
    Ok(())
}

fn done_line(stats: &insv_export::ExportStats) -> String {
    format!("✓ {} ({:.0} MB, {:.0} fps)", stats.path.file_name().unwrap_or_default().to_string_lossy(), stats.bytes as f64 / 1e6, stats.fps())
}
