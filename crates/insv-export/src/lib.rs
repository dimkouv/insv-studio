//! Rendered exports: reframe a frame range through the GPU stitcher (e.g. a
//! 9:16 perspective view for Sequences), hardware-encode it and mux it with the
//! mixed soundtrack (camera audio and/or a song).

pub mod keyframes;
mod photo;
pub mod project;

use std::{
    collections::VecDeque,
    ops::Range,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc::{self, Receiver},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use insv::{
    Insv,
    motion::{Horizon, Smoothing},
    mux::{AudioSpec, Muxer, VideoSpec},
};
use insv_audio::{
    Song,
    aac::AacEncoder,
    camera::CameraAudio,
    mix::{Clip, Music, Program, Renderer},
};
use insv_decode::{
    Player,
    encode::{Codec, Encoder, EncoderConfig},
};
use insv_render::{Filter, Offscreen, Post, Scene, Uniforms, View, wgpu};
pub use keyframes::{Ease, Keyframe, Keyframes};
pub use photo::{export_photo, photo_path};
pub use project::Project;

#[derive(Debug, Clone)]
pub struct VideoSettings {
    /// The framing, unless there are keyframes.
    pub view: View,
    /// Keyframed framing: when there are any, they set the view of every frame.
    pub keyframes: Keyframes,
    pub horizon: Horizon,
    pub smoothing: Smoothing,
    pub width: u32,
    pub height: u32,
    pub codec: Codec,
    pub bitrate: u32,
    /// 4× supersampled rendering.
    pub supersample: bool,
    /// Post-processing: adaptive sharpening plus a light vibrance/contrast lift.
    pub enhance: bool,
    /// Colour filter and its strength (0..1).
    pub filter: Filter,
    pub filter_strength: f32,
    /// How consecutive ranges of a merged export are joined.
    pub transition: Transition,
    /// Total transition length in seconds.
    pub transition_s: f32,
    /// Keep every `frame_step`-th frame (1: all). High-frame-rate clips are
    /// exported at at most 60 fps by default, see [`frame_step_for`].
    pub frame_step: usize,
}

impl VideoSettings {
    /// The view of source frame `frame`: from the keyframes if there are
    /// any, else the fixed view.
    pub fn view_at(&self, frame: usize) -> View {
        self.keyframes.view_at(frame as f64).unwrap_or(self.view)
    }

    /// What the view shader renders source frame `frame` with, into a
    /// picture of `aspect` (width / height).
    fn uniforms(&self, scene: &Scene, frame: usize, aspect: f32) -> Uniforms {
        scene.uniforms(frame, &self.view_at(frame), self.horizon, self.smoothing, aspect, false).with_supersampling(self.supersample).with_filter(
            self.filter,
            self.filter_strength,
            [1.0, 1.0],
        )
    }

    /// The post-processing, before any cross-fade or fade.
    fn post(&self) -> Post {
        if self.enhance { Post::enhanced() } else { Post::default() }
    }
}

/// The smallest whole-number step that brings `fps` to 60 fps or less
/// (100 → 50, 120 → 60), which is what video platforms play. Frames are
/// dropped evenly, so the result plays at normal speed.
pub fn frame_step_for(fps: f64) -> usize {
    (1..=16).find(|&k| fps / k as f64 <= 60.5).unwrap_or(16)
}

impl VideoSettings {
    /// 1080×1920 H.264 (vertical), best rendering.
    pub fn vertical(view: View, horizon: Horizon, smoothing: Smoothing) -> Self {
        Self {
            view,
            keyframes: Keyframes::default(),
            horizon,
            smoothing,
            width: 1080,
            height: 1920,
            codec: Codec::H264,
            bitrate: Quality::High.bitrate(1080, 1920, 30.0),
            supersample: true,
            enhance: true,
            filter: Filter::None,
            filter_strength: 1.0,
            transition: Transition::Cut,
            transition_s: 0.5,
            frame_step: 1,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Transition {
    #[default]
    Cut,
    /// The outgoing clip dissolves into the incoming one (they overlap).
    Crossfade,
    /// Fade out to black, then in from black.
    FadeBlack,
}

/// Encoder bitrate presets, scaled with resolution and frame rate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Quality {
    /// Small files; fine for phone viewing (≈9 Mbit/s at 1080p30).
    Standard,
    /// Clean detail even in foliage and water (≈19 Mbit/s at 1080p30).
    #[default]
    High,
    /// Near-transparent master quality (≈37 Mbit/s at 1080p30).
    Max,
}

impl Quality {
    pub fn bitrate(self, width: u32, height: u32, fps: f64) -> u32 {
        let bits_per_pixel = match self {
            Quality::Standard => 0.15,
            Quality::High => 0.3,
            Quality::Max => 0.6,
        };
        (width as f64 * height as f64 * fps * bits_per_pixel) as u32
    }
}

/// Shared progress / cancellation for a running export.
#[derive(Default)]
pub struct Progress {
    pub done: AtomicUsize,
    pub total: AtomicUsize,
    pub cancel: AtomicBool,
}

impl Progress {
    pub fn fraction(&self) -> f32 {
        self.done.load(Ordering::Relaxed) as f32 / self.total.load(Ordering::Relaxed).max(1) as f32
    }
}

#[derive(Debug, Clone)]
pub struct ExportStats {
    pub path: PathBuf,
    pub frames: usize,
    pub elapsed: Duration,
    pub bytes: u64,
}

impl ExportStats {
    pub fn fps(&self) -> f64 {
        self.frames as f64 / self.elapsed.as_secs_f64()
    }
}

/// Default output path: `<camera name>_<m>m<ss>s_sequence.mp4` in `out_dir`.
pub fn sequence_path(file: &Insv, start_frame: usize, fps: f64, out_dir: &Path) -> PathBuf {
    let s = (start_frame as f64 / fps) as u64;
    unique_path(out_dir, &format!("{}_{}m{:02}s", camera_stem(file), s / 60, s % 60), "mp4")
}

/// Default output path for several segments joined into one video:
/// `<camera name>_<n>cuts_sequence.mp4` in `out_dir`.
pub fn merged_sequence_path(file: &Insv, segments: usize, out_dir: &Path) -> PathBuf {
    unique_path(out_dir, &format!("{}_{segments}cuts", camera_stem(file)), "mp4")
}

fn camera_stem(file: &Insv) -> &str {
    file.meta.original_path.as_deref().and_then(|p| Path::new(p).file_stem()?.to_str()).or_else(|| file.path.file_stem()?.to_str()).unwrap_or("clip")
}

/// `dir/base.extension`, or `dir/base_<n>.extension` if that exists already.
fn unique_path(dir: &Path, base: &str, extension: &str) -> PathBuf {
    (0..).map(|n| dir.join(if n == 0 { format!("{base}.{extension}") } else { format!("{base}_{n}.{extension}") })).find(|p| !p.exists()).unwrap()
}

/// One output frame: a source frame of clip `clip`, optionally cross-faded
/// with the incoming clip's frame, faded by `gain`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OutFrame {
    pub clip: usize,
    pub frame: usize,
    /// Frame of clip `clip + 1` and its weight.
    pub incoming: Option<(usize, f32)>,
    pub gain: f32,
}

fn ease(t: f32) -> f32 {
    t * t * (3.0 - 2.0 * t)
}

/// Where each segment of a sequence lands when they're joined by a transition.
#[derive(Debug, Clone, PartialEq)]
pub struct Layout {
    pub ranges: Vec<Range<usize>>,
    pub transition: Transition,
    /// Transition length in frames, after limiting to half the shortest clip.
    pub length: usize,
    /// Output frame where each clip's first frame shows.
    pub starts: Vec<usize>,
    /// Output length in frames.
    pub total: usize,
}

impl Layout {
    pub fn new(ranges: &[Range<usize>], transition: Transition, length: usize) -> Self {
        let ranges: Vec<Range<usize>> = ranges.iter().filter(|r| !r.is_empty()).cloned().collect();
        let shortest = ranges.iter().map(|r| r.len()).min().unwrap_or(0);
        let length = if ranges.len() < 2 || transition == Transition::Cut { 0 } else { length.min(shortest / 2) };
        let overlap = if transition == Transition::Crossfade { length } else { 0 };
        let mut starts = Vec::with_capacity(ranges.len());
        let mut at = 0;
        for r in &ranges {
            starts.push(at);
            at += r.len() - overlap;
        }
        let total = at + if ranges.is_empty() { 0 } else { overlap };
        Self { ranges, transition, length, starts, total }
    }

    /// For a sequence with `settings`' transition at `fps`.
    pub fn for_settings(ranges: &[Range<usize>], settings: &VideoSettings, fps: f64) -> Self {
        Self::new(ranges, settings.transition, (settings.transition_s as f64 * fps).round() as usize)
    }

    /// The output frame where clip `i` gives way to clip `i + 1`: the cut,
    /// the middle of a cross-fade, or the black point of a fade.
    pub fn boundary(&self, i: usize) -> usize {
        let next = self.starts[i + 1];
        match self.transition {
            Transition::Crossfade => next + self.length / 2,
            _ => next,
        }
    }

    /// Clip and source frame showing at output frame `out`.
    pub fn locate(&self, out: usize) -> Option<(usize, usize)> {
        let i = self.starts.partition_point(|&s| s <= out).checked_sub(1)?;
        let frame = self.ranges[i].start + (out - self.starts[i]);
        (frame < self.ranges[i].end).then_some((i, frame))
    }

    /// Output frame showing source `frame`, if any clip contains it.
    pub fn output_of(&self, frame: usize) -> Option<usize> {
        let i = self.ranges.iter().position(|r| r.contains(&frame))?;
        Some(self.starts[i] + frame - self.ranges[i].start)
    }

    /// Every output frame, in order.
    pub fn frames(&self) -> Vec<OutFrame> {
        (0..self.total).map(|o| self.frame(o)).collect()
    }

    /// What output frame `out` shows.
    pub fn frame(&self, out: usize) -> OutFrame {
        let length = self.length;
        // During a cross-fade the outgoing clip is primary and the incoming
        // one mixed in, so a clip's own turn starts `length` frames late.
        let primary = |j: usize| self.starts[j] + if self.transition == Transition::Crossfade { length } else { 0 };
        let i = (1..self.ranges.len()).take_while(|&j| primary(j) <= out).count();
        let r = &self.ranges[i];
        let f = (r.start + out - self.starts[i]).min(r.end - 1);
        let last = i + 1 == self.ranges.len();
        match self.transition {
            Transition::Crossfade if length > 0 && !last && f + length >= r.end => {
                let j = f + length - r.end;
                let t = ease((j + 1) as f32 / (length + 1) as f32);
                OutFrame { clip: i, frame: f, incoming: Some((self.ranges[i + 1].start + j, t)), gain: 1.0 }
            }
            Transition::FadeBlack if length > 0 => {
                let half = (length / 2).max(1) as f32;
                // Reaches black on the clip's last frame and rises from it on the next's first.
                let fade_in = if i == 0 { 1.0 } else { (f - r.start) as f32 / half };
                let fade_out = if last { 1.0 } else { (r.end - 1 - f) as f32 / half };
                OutFrame { clip: i, frame: f, incoming: None, gain: ease(fade_in.min(fade_out).min(1.0)) }
            }
            _ => OutFrame { clip: i, frame: f, incoming: None, gain: 1.0 },
        }
    }

    /// Output frames → audio frames.
    fn samples(frames: usize, fps: f64) -> i64 {
        insv_audio::frames(frames as f64 / fps)
    }

    /// The audio mix for this sequence: camera audio cross-faded / faded like the
    /// picture (10 ms fades at hard cuts), and the song running underneath.
    pub fn program(&self, fps: f64, soundtrack: &Soundtrack) -> Program {
        let s = |frames: usize| Self::samples(frames, fps);
        let micro = insv_audio::frames(0.01);
        let last = self.ranges.len().saturating_sub(1);
        let clips = self
            .ranges
            .iter()
            .enumerate()
            .map(|(i, r)| {
                let (fade_in, fade_out) = match self.transition {
                    Transition::Crossfade if self.length > 0 => (s(self.length), s(self.length)),
                    Transition::FadeBlack if self.length > 0 => (s(self.length / 2), s(self.length / 2)),
                    _ => (micro, micro),
                };
                Clip {
                    out_start: s(self.starts[i]),
                    src_start: s(r.start),
                    len: s(r.len()),
                    fade_in: if i == 0 { micro } else { fade_in },
                    fade_out: if i == last { micro } else { fade_out },
                    slot: i % 2,
                }
            })
            .collect();
        let len = s(self.total);
        let music = soundtrack.song.as_ref().map(|song| {
            let song_start = insv_audio::frames(soundtrack.start);
            // Ends with the sequence or the song, whichever comes first.
            let len = len.min(song.frames() - song_start).max(0);
            let (fade_in, fade_out) = match soundtrack.fades {
                Fades::Sequence => (if song_start > 0 { insv_audio::frames(0.3) } else { 0 }, insv_audio::frames(1.5)),
                Fades::Excerpt => (insv_audio::frames(0.3), insv_audio::frames(0.3)),
            };
            Music { song: song.clone(), out_start: 0, song_start, len, fade_in, fade_out }
        });
        Program {
            len,
            clips,
            camera_gain: soundtrack.original_volume,
            music_gain: soundtrack.song.as_ref().map_or(0.0, |s| s.normalization() * soundtrack.music_volume),
            music,
        }
    }
}

/// How the song is faded at the ends of an export.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fades {
    /// The whole sequence: 1.5 s fade-out, and a short fade-in when the song starts mid-way.
    Sequence,
    /// One segment cut out of the sequence: short fades at both ends.
    Excerpt,
}

/// What plays under an export.
#[derive(Clone)]
pub struct Soundtrack {
    pub song: Option<Arc<Song>>,
    /// Song time (seconds) at the start of this export.
    pub start: f64,
    pub music_volume: f32,
    pub original_volume: f32,
    pub fades: Fades,
}

impl Soundtrack {
    /// Camera audio only.
    pub fn original() -> Self {
        Self { song: None, start: 0.0, music_volume: 1.0, original_volume: 1.0, fades: Fades::Sequence }
    }

    /// The project's soundtrack for the whole merged sequence.
    pub fn for_sequence(project: &Project, song: Option<Arc<Song>>) -> Self {
        let m = project.music.as_ref();
        Self {
            song: song.filter(|_| m.is_some()),
            start: m.map_or(0.0, |m| m.start),
            music_volume: m.map_or(1.0, |m| m.volume),
            original_volume: project.original_volume,
            fades: Fades::Sequence,
        }
    }

    /// The stretch of the sequence's soundtrack under segment `i` of `layout`,
    /// for exporting that segment on its own.
    pub fn for_excerpt(&self, layout: &Layout, i: usize, fps: f64) -> Self {
        Self { start: self.start + layout.starts[i] as f64 / fps, fades: Fades::Excerpt, ..self.clone() }
    }
}

/// Source frame `index` from `player`, which plays forwards through it.
/// Frames before it that were already decoded are dropped (with
/// `frame_step > 1` the export skips frames).
fn next_frame(player: &Player, index: usize) -> Result<insv_decode::DecodedFrame> {
    player.skip_until(index);
    loop {
        let frame = player.next().context("decoder stopped")??;
        if frame.index == index {
            return Ok(frame);
        }
        if frame.index > index {
            bail!("decoder returned frame {} instead of {index}", frame.index);
        }
    }
}

/// Exported audio: AAC-LC stereo at 48 kHz.
pub const AUDIO_BITRATE: u32 = 256_000;

/// Batches of encoded AAC packets.
type Packets = Receiver<Result<Vec<Vec<u8>>>>;

/// Renders and encodes `program` on its own thread; packets stream back
/// through the channel while the video renders.
fn spawn_audio(program: Program, camera: Option<Arc<CameraAudio>>, mut encoder: AacEncoder) -> (Packets, std::thread::JoinHandle<()>) {
    let (tx, rx) = mpsc::channel();
    let thread = std::thread::Builder::new()
        .name("insv-export-audio".into())
        .spawn(move || {
            let len = program.len;
            let mut renderer = Renderer::new(Arc::new(program), camera);
            const CHUNK: i64 = 1024 * 32;
            let mut pcm = vec![0f32; CHUNK as usize * 2];
            let mut pos = 0;
            while pos < len {
                let n = CHUNK.min(len - pos);
                let chunk = &mut pcm[..n as usize * 2];
                let result = renderer.render(pos, chunk).and_then(|_| {
                    let mut packets = Vec::new();
                    encoder.encode(chunk, pos + n >= len, &mut packets)?;
                    Ok(packets)
                });
                let failed = result.is_err();
                if tx.send(result).is_err() || failed {
                    return;
                }
                pos += n;
            }
        })
        .expect("spawning audio thread");
    (rx, thread)
}

/// Renders the frame `ranges` (each `[start, end)`) in order, joined by
/// `settings.transition`, with `soundtrack` mixed underneath, into one MP4 at `out`.
pub fn export_video(
    file: &Arc<Insv>,
    scene: &Scene,
    ranges: &[Range<usize>],
    settings: &VideoSettings,
    soundtrack: &Soundtrack,
    out: &Path,
    progress: &Progress,
) -> Result<ExportStats> {
    let started = Instant::now();
    let video_track = file.video_tracks().next().context("no video track")?.clone();
    let ranges: Vec<Range<usize>> = ranges.iter().map(|r| r.start..r.end.min(video_track.samples.len())).filter(|r| !r.is_empty()).collect();
    if ranges.is_empty() {
        bail!("empty frame ranges");
    }
    let layout = Layout::for_settings(&ranges, settings, scene.fps);
    let frames = layout.frames();
    progress.total.store(frames.len(), Ordering::Relaxed);
    progress.done.store(0, Ordering::Relaxed);

    let (w, h) = (settings.width & !1, settings.height & !1);
    let mut gpu = Offscreen::new(scene.lens_size, w, h, wgpu::TextureFormat::Bgra8Unorm)?;
    let step = settings.frame_step.max(1);
    let out_fps = scene.fps / step as f64;
    let mut encoder = Encoder::new(EncoderConfig {
        codec: settings.codec,
        width: w,
        height: h,
        fps: out_fps,
        bitrate: settings.bitrate,
        keyframe_interval: (out_fps * 2.0).round() as u32,
    })?;
    let (sample_entry, config_box) = settings.codec.fourccs();
    if let Some(dir) = out.parent() {
        std::fs::create_dir_all(dir)?;
    }

    // Audio renders and encodes in parallel with the video.
    let camera = CameraAudio::new(file)?;
    let program = layout.program(scene.fps, soundtrack);
    let aac = if camera.is_some() || soundtrack.song.is_some() { Some(AacEncoder::new(AUDIO_BITRATE)?) } else { None };
    let mut mux = Muxer::create(
        out,
        VideoSpec { sample_entry, config_box, width: w, height: h, timescale: video_track.timescale },
        aac.as_ref().map(|aac| AudioSpec {
            stsd: aac.config.stsd(AUDIO_BITRATE),
            timescale: insv_audio::RATE,
            priming: aac.priming,
            length: program.len as u64,
        }),
    )?;
    let mut audio_stream = aac.map(|aac| {
        let priming = aac.priming as i64;
        let (rx, thread) = spawn_audio(program, camera, aac);
        AudioStream { rx, thread: Some(thread), pending: VecDeque::new(), written: 0, priming }
    });

    // Clips alternate between two decoders, so the next clip's seek (and the
    // incoming side of a cross-fade) decodes while the current one plays.
    let mut players: Vec<Player> = (0..ranges.len().min(2)).map(|_| Player::new(file.clone())).collect::<Result<_, _>>()?;
    for (clip, p) in players.iter_mut().enumerate() {
        p.seek(ranges[clip].start);
        p.set_playing(true);
    }
    let decoders = players.len();

    let base_post = settings.post();
    let aspect = w as f32 / h as f32;
    let uniforms = |frame: usize| settings.uniforms(scene, frame, aspect);
    let duration = |i: usize| {
        let s = &video_track.samples;
        s.get(i + 1).map_or(video_track.duration.saturating_sub(s[i].dts), |n| n.dts - s[i].dts) as u32
    };
    let mut pending_durations = VecDeque::new();
    let mut pts = 0i64;
    let mut clip = 0;
    for (o, out_frame) in frames.iter().enumerate() {
        if progress.cancel.load(Ordering::Relaxed) {
            drop(mux);
            bail!("export cancelled");
        }
        if out_frame.clip != clip {
            // Clip `clip` is finished; its decoder can start on the one after next.
            clip = out_frame.clip;
            if let Some(r) = ranges.get(clip + 1).filter(|_| decoders > 1) {
                players[(clip + 1) % decoders].seek(r.start);
            }
        }
        if o % step != 0 {
            progress.done.fetch_add(1, Ordering::Relaxed);
            continue;
        }
        // This frame stands for the dropped ones after it.
        let span: u32 = frames[o..(o + step).min(frames.len())].iter().map(|f| duration(f.frame)).sum();

        gpu.set_frame(Arc::new(next_frame(&players[clip % decoders], out_frame.frame)?));
        let a = uniforms(out_frame.frame);
        let (b, post) = match out_frame.incoming {
            Some((frame, t)) => {
                gpu.set_frame_b(Arc::new(next_frame(&players[(clip + 1) % decoders], frame)?));
                (Some(uniforms(frame)), base_post.mix(t))
            }
            None => (None, base_post),
        };
        let post = post.gain(out_frame.gain);
        gpu.render_read_nv12(&a, b.as_ref(), &post, |p| encoder.encode_nv12(p.y, p.y_row, p.uv, p.uv_row, pts, video_track.timescale as i32))??;
        pending_durations.push_back(span);
        pts += span as i64;

        for s in encoder.take_samples() {
            mux.write_video(&s.data, pending_durations.pop_front().unwrap_or(0), s.keyframe)?;
        }
        if let Some(a) = &mut audio_stream {
            let audio_time = insv_audio::frames(pts as f64 / video_track.timescale as f64);
            a.write_until(&mut mux, audio_time, false)?;
        }
        progress.done.fetch_add(1, Ordering::Relaxed);
    }
    for s in encoder.finish()? {
        mux.write_video(&s.data, pending_durations.pop_front().unwrap_or(0), s.keyframe)?;
    }
    if let Some(a) = &mut audio_stream {
        a.write_until(&mut mux, i64::MAX, true)?;
    }
    let config = encoder.config().context("encoder produced no codec configuration")?;
    let bytes = mux.finish(&config)?;
    Ok(ExportStats { path: out.to_path_buf(), frames: frames.len(), elapsed: started.elapsed(), bytes })
}

/// Encoded audio arriving from the audio thread, interleaved into the file
/// by time.
struct AudioStream {
    rx: Packets,
    thread: Option<std::thread::JoinHandle<()>>,
    pending: VecDeque<Vec<u8>>,
    /// Packets written so far.
    written: i64,
    priming: i64,
}

impl AudioStream {
    const PACKET: i64 = 1024;

    /// Writes packets that start before audio frame `until` (output time).
    /// With `finish`, waits for the audio thread and writes everything.
    fn write_until(&mut self, mux: &mut Muxer, until: i64, finish: bool) -> Result<()> {
        if finish {
            for packets in self.rx.iter() {
                self.pending.extend(packets?);
            }
            if let Some(t) = self.thread.take() {
                t.join().map_err(|_| anyhow::anyhow!("audio thread panicked"))?;
            }
        } else {
            while let Ok(packets) = self.rx.try_recv() {
                self.pending.extend(packets?);
            }
        }
        while self.written * Self::PACKET - self.priming < until {
            let Some(p) = self.pending.pop_front() else { break };
            mux.write_audio(&p, Self::PACKET as u32)?;
            self.written += 1;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crossfade_layout_overlaps() {
        let ranges = [0..20, 100..130, 200..215];
        let layout = Layout::new(&ranges, Transition::Crossfade, 6);
        let frames = layout.frames();
        // Each transition overlaps 6 frames.
        assert_eq!(frames.len(), 20 + 30 + 15 - 2 * 6);
        assert_eq!(layout.starts, vec![0, 14, 38]);
        // Every source frame is shown exactly once, as primary or incoming.
        let mut shown: Vec<usize> = frames.iter().flat_map(|f| std::iter::once(f.frame).chain(f.incoming.map(|i| i.0))).collect();
        shown.sort();
        let expected: Vec<usize> = ranges.iter().flat_map(|r| r.clone()).collect();
        assert_eq!(shown, expected);
        // Clip i's first frame shows at starts[i] (as the incoming side).
        assert_eq!(frames[14].incoming.map(|i| i.0), Some(100));
        // The incoming clip's weight rises through the overlap.
        let weights: Vec<f32> = frames.iter().filter_map(|f| f.incoming.map(|i| i.1)).take(6).collect();
        assert!(weights.windows(2).all(|w| w[0] < w[1]) && weights[0] > 0.0 && weights[5] < 1.0);
        assert_eq!(layout.boundary(0), 17);
        assert_eq!(layout.locate(14), Some((1, 100)));
        assert_eq!(layout.output_of(205), Some(43));
    }

    #[test]
    fn fade_layout_dips_to_black_between_clips_only() {
        let frames = Layout::new(&[0..20, 50..70], Transition::FadeBlack, 8).frames();
        assert_eq!(frames.len(), 40);
        assert_eq!(frames[0].gain, 1.0);
        assert_eq!(frames[39].gain, 1.0);
        assert!(frames[19].gain == 0.0 && frames[20].gain == 0.0 && frames[17].gain > 0.0);
        assert_eq!(frames[10].gain, 1.0);
    }

    #[test]
    fn single_clip_has_no_transition() {
        let layout = Layout::new(std::slice::from_ref(&(5..10)), Transition::Crossfade, 30);
        assert_eq!(layout.length, 0);
        assert_eq!(layout.frames().len(), 5);
    }

    #[test]
    fn audio_follows_the_picture() {
        let fps = 30.0;
        let layout = Layout::new(&[0..30, 60..120], Transition::Crossfade, 10);
        let p = layout.program(fps, &Soundtrack::original());
        assert_eq!(p.len, insv_audio::frames(80.0 / fps));
        // The second clip's audio starts with its picture, cross-fading over the overlap.
        let c = p.clips[1];
        assert_eq!(c.out_start, insv_audio::frames(20.0 / fps));
        assert_eq!(c.src_start, insv_audio::frames(60.0 / fps));
        assert_eq!((c.fade_in, p.clips[0].fade_out), (insv_audio::frames(10.0 / fps), insv_audio::frames(10.0 / fps)));
        assert_ne!(c.slot, p.clips[0].slot);
        // Hard cuts get 10 ms fades.
        let cut = Layout::new(&[0..30, 60..120], Transition::Cut, 10).program(fps, &Soundtrack::original());
        assert_eq!(cut.clips[1].fade_in, insv_audio::frames(0.01));
    }
}
