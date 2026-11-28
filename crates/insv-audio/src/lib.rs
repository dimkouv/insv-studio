//! Audio for exports and playback (AudioToolbox / CoreAudio on macOS, FFmpeg
//! and cpal elsewhere): decoding songs and
//! the camera's AAC track, analysing songs (loudness, beat grid, waveform),
//! mixing them along a sequence, AAC encoding and real-time output.
//!
//! All PCM here is interleaved stereo f32 at [`RATE`].

pub mod aac;
pub mod analysis;
#[cfg(target_os = "macos")]
mod audiotoolbox;
pub mod camera;
#[cfg(target_os = "macos")]
mod ffi;
#[cfg(not(target_os = "macos"))]
mod ffmpeg;
pub mod mix;
pub mod output;

use std::{path::Path, sync::Arc};

pub use analysis::BeatGrid;
use anyhow::Result;
#[cfg(target_os = "macos")]
pub use audiotoolbox::decode_file;
#[cfg(not(target_os = "macos"))]
pub use ffmpeg::decode_file;

pub const RATE: u32 = 48_000;
pub const CHANNELS: u32 = 2;

/// Seconds → frames at [`RATE`].
pub fn frames(seconds: f64) -> i64 {
    (seconds * RATE as f64).round() as i64
}

/// A decoded, analysed song.
pub struct Song {
    pub path: std::path::PathBuf,
    pub pcm: Vec<f32>,
    /// Integrated loudness (EBU R128 / BS.1770), LUFS.
    pub loudness: f32,
    /// Peak level per [`analysis::PEAK_BIN`] frames, for drawing the waveform.
    pub peaks: Vec<f32>,
    /// Detected beat grid.
    pub grid: BeatGrid,
}

impl Song {
    pub fn load(path: &Path) -> Result<Arc<Self>> {
        let pcm = decode_file(path)?;
        if pcm.is_empty() {
            anyhow::bail!("{} contains no audio", path.display());
        }
        let (loudness, peaks, grid) = std::thread::scope(|s| {
            let loudness = s.spawn(|| analysis::loudness(&pcm));
            let grid = s.spawn(|| analysis::beat_grid(&pcm));
            let peaks = analysis::peaks(&pcm);
            (loudness.join().unwrap(), peaks, grid.join().unwrap())
        });
        Ok(Arc::new(Self { path: path.to_path_buf(), pcm, loudness, peaks, grid }))
    }

    pub fn frames(&self) -> i64 {
        (self.pcm.len() / CHANNELS as usize) as i64
    }

    pub fn duration(&self) -> f64 {
        self.frames() as f64 / RATE as f64
    }

    /// Gain bringing the song to the platforms' −14 LUFS playback level.
    pub fn normalization(&self) -> f32 {
        10f32.powf((-14.0 - self.loudness) / 20.0)
    }
}
