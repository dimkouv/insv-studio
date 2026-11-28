//! A mix program (camera clips + one song along an output timeline) and its
//! renderer, shared by exports and live playback so both sound the same.

use std::sync::Arc;

use anyhow::Result;

use crate::{
    CHANNELS, RATE, Song,
    camera::{CameraAudio, CameraReader},
};

/// A stretch of camera audio placed on the output timeline. All positions
/// are frames at [`RATE`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Clip {
    pub out_start: i64,
    pub src_start: i64,
    pub len: i64,
    pub fade_in: i64,
    pub fade_out: i64,
    /// Overlapping clips (cross-fades) need separate decoders; clips with the
    /// same slot never overlap.
    pub slot: usize,
}

/// The song placed on the output timeline.
#[derive(Clone)]
pub struct Music {
    pub song: Arc<Song>,
    pub out_start: i64,
    /// Song frame playing at `out_start`.
    pub song_start: i64,
    pub len: i64,
    pub fade_in: i64,
    pub fade_out: i64,
}

#[derive(Clone, Default)]
pub struct Program {
    pub len: i64,
    pub clips: Vec<Clip>,
    pub camera_gain: f32,
    pub music: Option<Music>,
    /// Includes the song's loudness normalization.
    pub music_gain: f32,
}

/// Equal-power fade envelope at offset `i` of a `len`-frame stretch.
fn envelope(i: i64, len: i64, fade_in: i64, fade_out: i64) -> f32 {
    let mut g = 1.0;
    let half_pi = std::f32::consts::FRAC_PI_2;
    if i < fade_in {
        g *= (half_pi * (i as f32 + 0.5) / fade_in as f32).sin();
    }
    let left = len - i;
    if left <= fade_out {
        g *= (half_pi * (left as f32 - 0.5) / fade_out as f32).sin();
    }
    g
}

/// `[start, start + len)` ∩ `[pos, pos + n)`, as (offset into the stretch,
/// offset into the output, length).
fn overlap(start: i64, len: i64, pos: i64, n: i64) -> Option<(i64, i64, i64)> {
    let (a, b) = (start.max(pos), (start + len).min(pos + n));
    (a < b).then_some((a - start, a - pos, b - a))
}

pub struct Renderer {
    program: Arc<Program>,
    camera: Option<Arc<CameraAudio>>,
    readers: Vec<CameraReader>,
    limiter: Limiter,
    scratch: Vec<f32>,
}

impl Renderer {
    pub fn new(program: Arc<Program>, camera: Option<Arc<CameraAudio>>) -> Self {
        Self { program, camera, readers: Vec::new(), limiter: Limiter::default(), scratch: Vec::new() }
    }

    pub fn program(&self) -> &Arc<Program> {
        &self.program
    }

    pub fn set_program(&mut self, program: Arc<Program>) {
        self.program = program;
    }

    /// Call when the next render doesn't continue the previous one.
    pub fn reset(&mut self) {
        self.limiter = Limiter::default();
    }

    /// Renders output frames `[pos, pos + out.len() / 2)` into `out`.
    pub fn render(&mut self, pos: i64, out: &mut [f32]) -> Result<()> {
        let n = (out.len() / CHANNELS as usize) as i64;
        out.fill(0.0);
        let p = self.program.clone();
        if let Some(camera) = self.camera.as_ref().filter(|_| p.camera_gain > 0.0) {
            for clip in &p.clips {
                let Some((offset, dst, len)) = overlap(clip.out_start, clip.len, pos, n) else { continue };
                while self.readers.len() <= clip.slot {
                    self.readers.push(CameraReader::new(camera.clone())?);
                }
                self.scratch.resize((len * CHANNELS as i64) as usize, 0.0);
                self.readers[clip.slot].read(clip.src_start + offset, &mut self.scratch)?;
                for (i, frame) in self.scratch.as_chunks::<2>().0.iter().enumerate() {
                    let g = p.camera_gain * envelope(offset + i as i64, clip.len, clip.fade_in, clip.fade_out);
                    let o = 2 * (dst as usize + i);
                    out[o] += frame[0] * g;
                    out[o + 1] += frame[1] * g;
                }
            }
        }
        if let Some(m) = p.music.as_ref().filter(|_| p.music_gain > 0.0) {
            let song_len = m.song.frames();
            if let Some((offset, dst, len)) = overlap(m.out_start, m.len, pos, n) {
                for i in 0..len {
                    let s = m.song_start + offset + i;
                    if !(0..song_len).contains(&s) {
                        continue;
                    }
                    let g = p.music_gain * envelope(offset + i, m.len, m.fade_in, m.fade_out);
                    let (o, s) = (2 * (dst + i) as usize, 2 * s as usize);
                    out[o] += m.song.pcm[s] * g;
                    out[o + 1] += m.song.pcm[s + 1] * g;
                }
            }
        }
        self.limiter.run(out);
        Ok(())
    }
}

/// Keeps the mix under −1 dBFS: instant attack, smooth release.
struct Limiter {
    gain: f32,
}

impl Default for Limiter {
    fn default() -> Self {
        Self { gain: 1.0 }
    }
}

impl Limiter {
    const CEILING: f32 = 0.891;
    const RELEASE_S: f32 = 0.15;

    fn run(&mut self, pcm: &mut [f32]) {
        let release = 1.0 - (-1.0 / (Self::RELEASE_S * RATE as f32)).exp();
        for frame in pcm.as_chunks_mut::<2>().0 {
            let peak = frame[0].abs().max(frame[1].abs());
            let target = if peak > Self::CEILING { Self::CEILING / peak } else { 1.0 };
            if target < self.gain {
                self.gain = target;
            } else {
                self.gain += (target - self.gain) * release;
            }
            frame[0] *= self.gain;
            frame[1] *= self.gain;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::BeatGrid;

    fn song(value: f32, frames: usize) -> Arc<Song> {
        Arc::new(Song {
            path: Default::default(),
            pcm: vec![value; frames * 2],
            loudness: -14.0,
            peaks: Vec::new(),
            grid: BeatGrid { bpm: 120.0, anchor: 0.0, beats_per_bar: 4 },
        })
    }

    #[test]
    fn music_is_placed_faded_and_limited() {
        let program = Program {
            len: 1000,
            music: Some(Music { song: song(0.5, 600), out_start: 100, song_start: -50, len: 900, fade_in: 0, fade_out: 100 }),
            music_gain: 1.0,
            ..Default::default()
        };
        let mut r = Renderer::new(Arc::new(program), None);
        let mut out = vec![0f32; 2 * 1000];
        r.render(0, &mut out).unwrap();
        // Before out_start and before the song begins (song_start < 0): silence.
        assert_eq!(out[2 * 149], 0.0);
        assert_eq!(out[2 * 150], 0.5);
        // The song (600 frames from out 150) ends at 750.
        assert_eq!(out[2 * 749], 0.5);
        assert_eq!(out[2 * 750], 0.0);

        // Rendering in pieces gives the same result.
        let mut pieces = vec![0f32; 2 * 1000];
        let mut r = Renderer::new(r.program().clone(), None);
        for (i, chunk) in pieces.chunks_mut(2 * 128).enumerate() {
            r.render(i as i64 * 128, chunk).unwrap();
        }
        assert_eq!(out, pieces);

        // Loud input is held at the ceiling.
        let program = Program {
            len: 100,
            music: Some(Music { song: song(2.0, 100), out_start: 0, song_start: 0, len: 100, fade_in: 0, fade_out: 0 }),
            music_gain: 1.0,
            ..Default::default()
        };
        let mut out = vec![0f32; 200];
        Renderer::new(Arc::new(program), None).render(0, &mut out).unwrap();
        assert!(out.iter().all(|s| s.abs() <= Limiter::CEILING + 1e-6));
    }

    #[test]
    fn envelope_fades_both_ends() {
        assert!(envelope(0, 100, 10, 10) < 0.1);
        assert_eq!(envelope(50, 100, 10, 10), 1.0);
        assert!(envelope(99, 100, 10, 10) < 0.1);
        // Equal power across a cross-fade: fade-out² + fade-in² ≈ 1.
        let (a, b) = (envelope(95, 100, 0, 10), envelope(5, 100, 10, 0));
        assert!((a * a + b * b - 1.0).abs() < 0.01);
    }
}
