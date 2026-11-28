//! Background exports (lossless .insv cuts and rendered sequences), one at a time.

use std::{
    ops::Range,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    thread::JoinHandle,
    time::Instant,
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
    /// One source frame as a photo.
    Photo { frame: usize, settings: VideoSettings },
}

pub struct Job {
    pub label: &'static str,
    pub progress: Arc<Progress>,
    /// Index of the segment being exported.
    pub segment: Arc<AtomicUsize>,
    pub segments: usize,
    pub log: Arc<Mutex<Vec<String>>>,
    pub out_dir: PathBuf,
    pub started: Instant,
    thread: Option<JoinHandle<()>>,
}

impl Job {
    /// Exports into `out_dir`, rendering with the editor's `scene`.
    /// `soundtrack` is the whole sequence's; per-segment videos take their stretch of it.
    pub fn spawn(file: Arc<Insv>, scene: Arc<Scene>, segments: Vec<Segment>, kind: Kind, soundtrack: Soundtrack, out_dir: PathBuf) -> Self {
        let label = match kind {
            Kind::Whole(_) | Kind::MergedVideo(_) => "Rendering the video",
            Kind::Insv => "Saving .insv",
            Kind::Video(_) => "Rendering videos",
            Kind::Photo { .. } => "Saving the photo",
        };
        let count = match kind {
            Kind::Insv | Kind::Video(_) => segments.len(),
            Kind::Whole(_) | Kind::MergedVideo(_) | Kind::Photo { .. } => 1,
        };
        let worker = Worker { file, scene, out_dir: out_dir.clone(), progress: Arc::default(), segment: Arc::default(), log: Arc::default() };
        let (progress, segment, log) = (worker.progress.clone(), worker.segment.clone(), worker.log.clone());
        let thread = std::thread::Builder::new()
            .name("insv-export".into())
            .spawn(move || {
                let result = match kind {
                    Kind::Whole(settings) => worker.render_whole(&settings),
                    Kind::Insv => worker.trim(&segments),
                    Kind::Video(settings) => worker.render_each(&segments, &settings, &soundtrack),
                    Kind::MergedVideo(settings) => worker.render_merged(&segments, &settings, &soundtrack),
                    Kind::Photo { frame, settings } => worker.photo(frame, &settings),
                };
                if let Err(e) = result {
                    worker.say(format!("✗ {e:#}"));
                }
            })
            .expect("spawning export thread");
        Self { label, progress, segment, segments: count, log, out_dir, started: Instant::now(), thread: Some(thread) }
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

/// The export thread's side of a [`Job`].
struct Worker {
    file: Arc<Insv>,
    scene: Arc<Scene>,
    out_dir: PathBuf,
    progress: Arc<Progress>,
    segment: Arc<AtomicUsize>,
    log: Arc<Mutex<Vec<String>>>,
}

impl Worker {
    fn say(&self, line: String) {
        self.log.lock().unwrap().push(line);
    }

    /// Whether the job was cancelled before item `i`; marks `i` as the one in progress if not.
    fn start(&self, i: usize) -> bool {
        if self.progress.cancel.load(Ordering::Relaxed) {
            self.say("cancelled".into());
            return false;
        }
        self.segment.store(i, Ordering::Relaxed);
        true
    }

    fn finish(&self, items: usize) {
        self.segment.store(items, Ordering::Relaxed);
    }

    fn trim(&self, segments: &[Segment]) -> anyhow::Result<()> {
        for (i, s) in segments.iter().enumerate() {
            if !self.start(i) {
                break;
            }
            let t = Instant::now();
            let o = insv::trim::trim(&self.file, s.start, s.end, &self.out_dir)?;
            self.say(format!("✓ {} ({:.0} MB, {:.0?})", o.path.file_name().unwrap_or_default().to_string_lossy(), o.bytes as f64 / 1e6, t.elapsed()));
        }
        self.finish(segments.len());
        Ok(())
    }

    fn render_each(&self, segments: &[Segment], settings: &VideoSettings, soundtrack: &Soundtrack) -> anyhow::Result<()> {
        let fps = self.scene.fps;
        let ranges = ranges(segments);
        // Where each segment sits in the merged sequence decides its stretch of the song.
        let layout = Layout::for_settings(&ranges, settings, fps);
        for (i, range) in ranges.iter().enumerate() {
            if !self.start(i) {
                break;
            }
            let path = insv_export::sequence_path(&self.file, range.start, fps, &self.out_dir);
            self.render(std::slice::from_ref(range), settings, &soundtrack.for_excerpt(&layout, i, fps), &path)?;
        }
        self.finish(segments.len());
        Ok(())
    }

    fn render_merged(&self, segments: &[Segment], settings: &VideoSettings, soundtrack: &Soundtrack) -> anyhow::Result<()> {
        let path = insv_export::merged_sequence_path(&self.file, segments.len(), &self.out_dir);
        self.render(&ranges(segments), settings, soundtrack, &path)?;
        self.finish(1);
        Ok(())
    }

    fn render_whole(&self, settings: &VideoSettings) -> anyhow::Result<()> {
        let frames = self.file.video_tracks().next().map_or(0, |t| t.samples.len());
        let stem = self.file.path.file_stem().unwrap_or_default().to_string_lossy();
        let path = self.out_dir.join(format!("{stem}_full_{}x{}.mp4", settings.width, settings.height));
        self.render(std::slice::from_ref(&(0..frames)), settings, &Soundtrack::original(), &path)?;
        self.finish(1);
        Ok(())
    }

    fn photo(&self, frame: usize, settings: &VideoSettings) -> anyhow::Result<()> {
        let path = insv_export::photo_path(&self.file, frame, self.scene.fps, &self.out_dir);
        let bytes = insv_export::export_photo(&self.file, &self.scene, frame, settings, &path)?;
        self.say(format!("✓ {} ({:.1} MB)", path.file_name().unwrap_or_default().to_string_lossy(), bytes as f64 / 1e6));
        self.finish(1);
        Ok(())
    }

    /// Renders `ranges` joined into one video at `path`.
    fn render(&self, ranges: &[Range<usize>], settings: &VideoSettings, soundtrack: &Soundtrack, path: &Path) -> anyhow::Result<()> {
        let stats = insv_export::export_video(&self.file, &self.scene, ranges, settings, soundtrack, path, &self.progress)?;
        let name = stats.path.file_name().unwrap_or_default().to_string_lossy();
        self.say(format!("✓ {name} ({:.0} MB, {:.0} fps)", stats.bytes as f64 / 1e6, stats.fps()));
        self.progress.done.store(0, Ordering::Relaxed);
        Ok(())
    }
}

fn ranges(segments: &[Segment]) -> Vec<Range<usize>> {
    segments.iter().map(|s| s.start..s.end).collect()
}
