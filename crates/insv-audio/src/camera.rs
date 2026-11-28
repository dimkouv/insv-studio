//! The camera's own AAC track, decoded on demand from any position.

use std::sync::Arc;

use anyhow::{Result, bail};
use insv::Insv;

use crate::{
    CHANNELS, RATE,
    aac::{AacConfig, AacDecoder},
};

const PACKET_FRAMES: i64 = 1024;
/// Packets decoded (and discarded) before a new position, so the decoder's
/// overlap-add state is warm.
const PREROLL: i64 = 2;

pub struct CameraAudio {
    file: Arc<Insv>,
    /// (offset, size) of each AAC packet.
    packets: Vec<(u64, u32)>,
    pub config: AacConfig,
}

impl CameraAudio {
    /// The file's audio track, or `None` if it has none.
    pub fn new(file: &Arc<Insv>) -> Result<Option<Arc<Self>>> {
        let Some(track) = file.tracks.iter().find(|t| t.handler == *b"soun") else { return Ok(None) };
        let config = AacConfig::from_stsd(&track.stsd)?;
        if config.rate != RATE {
            bail!("camera audio is {} Hz; only {RATE} Hz is supported", config.rate);
        }
        let packets = track.samples.iter().map(|s| (s.offset, s.size)).collect();
        Ok(Some(Arc::new(Self { file: file.clone(), packets, config })))
    }

    pub fn frames(&self) -> i64 {
        self.packets.len() as i64 * PACKET_FRAMES
    }

    fn packet(&self, i: usize) -> &[u8] {
        let (offset, size) = self.packets[i];
        &self.file.bytes()[offset as usize..][..size as usize]
    }
}

/// Sequential reader with its own decoder; cheap to continue, a few packets
/// of pre-roll to jump.
pub struct CameraReader {
    audio: Arc<CameraAudio>,
    decoder: AacDecoder,
    /// Decoded frames starting at frame `start`.
    buf: Vec<f32>,
    start: i64,
    /// Next packet to decode.
    next: usize,
}

impl CameraReader {
    pub fn new(audio: Arc<CameraAudio>) -> Result<Self> {
        let decoder = AacDecoder::new(&audio.config)?;
        Ok(Self { audio, decoder, buf: Vec::new(), start: 0, next: 0 })
    }

    fn buffered_end(&self) -> i64 {
        self.start + (self.buf.len() / CHANNELS as usize) as i64
    }

    /// Fills `out` (interleaved stereo) with the track from frame `pos`;
    /// silence outside the track.
    pub fn read(&mut self, pos: i64, out: &mut [f32]) -> Result<()> {
        let n = (out.len() / CHANNELS as usize) as i64;
        let end = pos + n;
        let total = self.audio.frames();
        let (from, to) = (pos.clamp(0, total), end.clamp(0, total));
        out.fill(0.0);
        if from >= to {
            return Ok(());
        }
        // Jump unless `from` is buffered or a short decode away.
        if from < self.start || from > self.buffered_end() + 8 * PACKET_FRAMES {
            let first = (from / PACKET_FRAMES - PREROLL).max(0);
            self.decoder.reset();
            self.buf.clear();
            self.next = first as usize;
            self.start = first * PACKET_FRAMES;
        }
        self.decode_until(to)?;
        // Drop what's behind `from`.
        let behind = ((from - self.start) * CHANNELS as i64) as usize;
        self.buf.drain(..behind.min(self.buf.len()));
        self.start = from;
        let len = (((to - from) * CHANNELS as i64) as usize).min(self.buf.len());
        let dst = ((from - pos) * CHANNELS as i64) as usize;
        out[dst..dst + len].copy_from_slice(&self.buf[..len]);
        Ok(())
    }

    /// Decodes until the buffer reaches frame `end`.
    fn decode_until(&mut self, end: i64) -> Result<()> {
        while self.buffered_end() < end && self.next < self.audio.packets.len() {
            let batch = (self.audio.packets.len() - self.next).min(16);
            let audio = self.audio.clone();
            let packets: Vec<&[u8]> = (self.next..self.next + batch).map(|i| audio.packet(i)).collect();
            self.decoder.decode(&packets, &mut self.buf)?;
            self.next += batch;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jumping_matches_continuous_decoding() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../sample.insv");
        let Ok(file) = Insv::open(path) else { return };
        let audio = CameraAudio::new(&Arc::new(file)).unwrap().unwrap();
        let mut seq = CameraReader::new(audio.clone()).unwrap();
        let mut continuous = vec![0f32; 2 * 48000 * 3];
        for (i, chunk) in continuous.chunks_mut(2 * 1000).enumerate() {
            seq.read(i as i64 * 1000, chunk).unwrap();
        }
        assert!(continuous.iter().any(|s| s.abs() > 1e-3), "track decodes to silence");
        let mut jumper = CameraReader::new(audio).unwrap();
        for pos in [100_000i64, 5_000, 77_777, 120_000] {
            let mut out = vec![0f32; 2 * 4000];
            jumper.read(pos, &mut out).unwrap();
            let expected = &continuous[2 * pos as usize..][..out.len()];
            let err = out.iter().zip(expected).map(|(a, b)| (a - b).abs()).fold(0f32, f32::max);
            assert!(err < 1e-3, "at {pos}: max error {err}");
        }
    }
}
